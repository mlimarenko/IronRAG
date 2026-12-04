//! Text-free query intervals. Execution and stage durations are inclusive:
//! child work and SQL operations must not be added to their enclosing wall time.

use std::future::Future;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::time::Instant;
use tracing::Instrument;

use crate::agent_runtime::tasks::query_answer::QueryProviderCallKind;
use crate::domains::agent_runtime::RuntimeSurfaceKind;
use crate::interfaces::http::router_support::ApiError;
use crate::observability::metrics::{self, QueryExecutionKind, QueryMetricContext};
use crate::shared::provider_send::ProviderSendScope;

struct ExecutionScope {
    context: QueryMetricContext,
    replayed: AtomicBool,
}

tokio::task_local! {
    static EXECUTION: Arc<ExecutionScope>;
    static FOLLOW_UP: bool;
}

fn context(surface: RuntimeSurfaceKind, execution_kind: QueryExecutionKind) -> QueryMetricContext {
    let parent = EXECUTION.try_with(|scope| scope.context).ok();
    QueryMetricContext {
        surface: parent.map_or(surface, |context| context.surface),
        execution_kind,
        child: parent.is_some(),
        follow_up: FOLLOW_UP.try_with(|value| *value).unwrap_or(false),
    }
}

struct ExecutionObservation {
    scope: Arc<ExecutionScope>,
    started: Instant,
    outcome: &'static str,
}

impl Drop for ExecutionObservation {
    fn drop(&mut self) {
        let seconds = self.started.elapsed().as_secs_f64();
        let replayed = self.scope.replayed.load(Ordering::Relaxed);
        metrics::record_query_execution(self.scope.context, self.outcome, replayed, seconds);
        tracing::info!(
            stage = "query.execution.completed",
            outcome = self.outcome,
            result_cache_replay = replayed,
            elapsed_ms = seconds * 1000.0,
            "query execution interval completed"
        );
    }
}

pub(crate) async fn with_execution<F, T>(
    surface: RuntimeSurfaceKind,
    kind: QueryExecutionKind,
    future: F,
) -> Result<T, ApiError>
where
    F: Future<Output = Result<T, ApiError>>,
{
    let context = context(surface, kind);
    let span = tracing::info_span!(
        "query.execution",
        surface = context.surface.as_str(),
        execution_kind = context.execution_kind.as_str(),
        execution_scope = if context.child { "child" } else { "turn" },
        attempt = if context.follow_up { "follow_up" } else { "primary" },
        execution_id = tracing::field::Empty,
        source_execution_id = tracing::field::Empty
    );
    let scope = Arc::new(ExecutionScope { context, replayed: AtomicBool::new(false) });
    EXECUTION
        .scope(scope.clone(), async move {
            let mut observation =
                ExecutionObservation { scope, started: Instant::now(), outcome: "cancelled" };
            let result = future.await;
            observation.outcome = if result.is_ok() { "completed" } else { "failed" };
            result
        })
        .instrument(span)
        .await
}

pub(crate) fn bind_execution(execution_id: uuid::Uuid) {
    tracing::Span::current().record("execution_id", tracing::field::display(execution_id));
}

pub(crate) fn mark_result_cache_replay(source_execution_id: uuid::Uuid) {
    let _ = EXECUTION.try_with(|scope| scope.replayed.store(true, Ordering::Relaxed));
    tracing::Span::current()
        .record("source_execution_id", tracing::field::display(source_execution_id));
}

pub(crate) async fn with_grounded_attempt<F, T>(attempt: u8, future: F) -> T
where
    F: Future<Output = T>,
{
    FOLLOW_UP.scope(attempt == 1, future).await
}

pub(crate) async fn with_stage<F, T, E>(stage: &'static str, future: F) -> Result<T, E>
where
    F: Future<Output = Result<T, E>>,
{
    let mut observation = StageObservation::start(stage);
    let result = future.await;
    observation.complete(result.is_ok());
    result
}

pub(crate) fn record_stage(stage: &'static str, outcome: &'static str, seconds: Option<f64>) {
    let _ = EXECUTION.try_with(|scope| {
        metrics::record_query_stage(scope.context, stage, outcome, seconds);
    });
}

/// The guard records a cancellation if its future is dropped before completion.
pub(crate) struct StageObservation {
    context: Option<QueryMetricContext>,
    stage: &'static str,
    started: Instant,
    outcome: &'static str,
    provider_sends: Option<(ProviderSendScope, usize)>,
}

impl StageObservation {
    pub(crate) fn start(stage: &'static str) -> Self {
        Self {
            context: EXECUTION.try_with(|scope| scope.context).ok(),
            stage,
            started: Instant::now(),
            outcome: "cancelled",
            provider_sends: None,
        }
    }

    pub(crate) fn grounded_call(surface: RuntimeSurfaceKind, attempt: u8) -> Self {
        let mut context = context(surface, QueryExecutionKind::Grounded);
        context.follow_up = attempt == 1;
        Self {
            context: Some(context),
            stage: "mcp_call",
            started: Instant::now(),
            outcome: "cancelled",
            provider_sends: None,
        }
    }

    pub(crate) fn provider_call(scope: &ProviderSendScope) -> Option<Self> {
        let attribution = scope.attribution();
        if attribution.owning_execution_kind != "query_execution" {
            return None;
        }
        let kind = attribution.call_kind.as_str();
        let stage = if kind == QueryProviderCallKind::QueryAnswerSemanticVerification.as_str() {
            "model_verify"
        } else if kind == "query_compile" {
            "model_compile"
        } else if [
            QueryProviderCallKind::QueryAgent,
            QueryProviderCallKind::QueryAnswer,
            QueryProviderCallKind::QueryAnswerLiteralRevision,
            QueryProviderCallKind::QueryAnswerInventoryRevision,
        ]
        .iter()
        .any(|candidate| candidate.as_str() == kind)
        {
            "model_generate"
        } else {
            return None;
        };
        let mut observation = Self::start(stage);
        observation.provider_sends = Some((scope.clone(), scope.published_send_ids().len()));
        Some(observation)
    }

    pub(crate) fn complete(&mut self, succeeded: bool) {
        self.outcome = if succeeded { "completed" } else { "failed" };
    }

    // The ambient provider scope is generic over its output. A returned future
    // may contain an error; ledger status and verification own that distinction.
    pub(crate) fn returned(&mut self) {
        self.outcome = "returned";
    }
}

impl Drop for StageObservation {
    fn drop(&mut self) {
        if let Some(context) = self.context {
            // A reused scope may already contain settled sends. Only a new,
            // durably published row confirms dispatch during this invocation.
            let dispatched = self
                .provider_sends
                .as_ref()
                .is_none_or(|(scope, before)| scope.published_send_ids().len() > *before);
            let seconds = dispatched.then(|| self.started.elapsed().as_secs_f64());
            let outcome = if dispatched { self.outcome } else { "not_dispatched" };
            metrics::record_query_stage(context, self.stage, outcome, seconds);
            tracing::info!(
                stage = self.stage,
                outcome,
                measured = seconds.is_some(),
                elapsed_ms = seconds.map(|value| value * 1000.0),
                "query stage interval completed"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        sync::{Mutex, atomic::AtomicUsize},
        time::Duration,
    };
    use tracing::instrument::WithSubscriber;

    use crate::shared::provider_http::{
        DispatchAuthority, DispatchRequestEvidence, ProviderDispatchAdmission,
        ProviderDispatchContext, ProviderDispatchPermit, ProviderDispatchRefusal, ProviderSurface,
        send_provider_http_request,
    };
    use crate::shared::provider_send::{
        ProviderSendAttribution, claim_current_send_row, finish_current_send_row,
        publish_current_send_row, with_provider_send,
    };

    #[derive(Default)]
    struct ExhaustedAdmission(AtomicUsize);

    #[async_trait::async_trait]
    impl ProviderDispatchAdmission for ExhaustedAdmission {
        async fn admit(
            &self,
            _context: &ProviderDispatchContext,
            _evidence: &DispatchRequestEvidence<'_>,
        ) -> Result<ProviderDispatchPermit, ProviderDispatchRefusal> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Err(ProviderDispatchRefusal::Exhausted)
        }
    }

    #[derive(Clone, Default)]
    struct ObservationLog(Arc<Mutex<Vec<u8>>>);

    impl Write for ObservationLog {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for ObservationLog {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    async fn capture(future: impl Future<Output = ()>) -> String {
        let log = ObservationLog::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_writer(log.clone())
            .finish();
        future.with_subscriber(subscriber).await;
        String::from_utf8(log.0.lock().unwrap().clone()).unwrap()
    }

    fn provider_scope(
        kind: QueryProviderCallKind,
    ) -> crate::shared::provider_send::ProviderSendScope {
        let id = uuid::Uuid::nil();
        crate::shared::provider_send::ProviderSendScope::new(
            ProviderSendAttribution {
                workspace_id: id,
                library_id: id,
                owning_execution_kind: "query_execution".into(),
                owning_execution_id: id,
                call_kind: kind.as_str().into(),
                binding_id: None,
                provider_catalog_id: id,
                model_catalog_id: id,
                runtime_execution_id: Some(id),
                runtime_task_kind: Some("query_answer"),
            },
            id,
        )
    }

    fn confirm_test_send() -> uuid::Uuid {
        let id = claim_current_send_row().unwrap();
        publish_current_send_row(id);
        id
    }

    #[tokio::test(start_paused = true)]
    async fn dispatch_refusals_do_not_create_model_duration_samples() {
        let admission = ExhaustedAdmission::default();
        let context = DispatchAuthority::runtime_binding(
            "synthetic",
            uuid::Uuid::nil(),
            None,
            "synthetic-model",
            "http://127.0.0.1:9/v1",
            Some("synthetic-token"),
        )
        .attest(
            ProviderSurface::Chat,
            Some((reqwest::header::AUTHORIZATION, "Bearer synthetic-token".into())),
        );
        let client = reqwest::Client::new();
        let log = capture(async {
            with_execution(RuntimeSurfaceKind::Mcp, QueryExecutionKind::Grounded, async {
                for (route, token, refusal) in [
                    ("v2", "synthetic-token", ProviderDispatchRefusal::RouteMismatch),
                    ("v1", "mismatched-token", ProviderDispatchRefusal::CredentialMismatch),
                    ("v1", "synthetic-token", ProviderDispatchRefusal::Exhausted),
                ] {
                    let scope =
                        provider_scope(QueryProviderCallKind::QueryAnswerSemanticVerification);
                    let request = client
                        .post(format!("http://127.0.0.1:9/{route}/chat/completions"))
                        .bearer_auth(token)
                        .json(&serde_json::json!({}));
                    let error = with_provider_send(scope.clone(), async {
                        tokio::time::advance(Duration::from_millis(7)).await;
                        send_provider_http_request(request, &context, &admission, "chat").await
                    })
                    .await
                    .err()
                    .expect("dispatch must be refused before HTTP");
                    assert_eq!(error.refusal(), Some(&refusal));
                    assert!(scope.published_send_ids().is_empty());
                    assert_eq!(scope.current_send_id(), None);
                    assert!(!scope.has_uncertain_admission());
                }
                Ok(())
            })
            .await
            .unwrap();
        })
        .await;
        assert_eq!(admission.0.load(Ordering::Relaxed), 1);
        let stages: Vec<_> =
            log.lines().filter(|line| line.contains("query stage interval completed")).collect();
        assert_eq!(stages.len(), 3);
        for stage in stages {
            assert!(stage.contains("outcome=\"not_dispatched\""), "{stage}");
            assert!(!stage.contains("elapsed_ms="), "{stage}");
        }
        assert!(!log.contains("synthetic-token"));
        assert!(!log.contains("mismatched-token"));
    }

    #[tokio::test(start_paused = true)]
    async fn gateway_intervals_separate_generation_and_verification_without_reading_results() {
        let log = capture(async {
            with_execution(RuntimeSurfaceKind::Mcp, QueryExecutionKind::Grounded, async {
                let generation = provider_scope(QueryProviderCallKind::QueryAnswer);
                let error = with_provider_send(generation.clone(), async {
                    let id = confirm_test_send();
                    tokio::time::advance(Duration::from_millis(7)).await;
                    finish_current_send_row(id);
                    Err::<(), _>("private-result-sentinel")
                })
                .await;
                assert_eq!(error, Err("private-result-sentinel"));
                assert_eq!(generation.published_send_ids(), vec![generation.logical_id()]);
                let verification =
                    provider_scope(QueryProviderCallKind::QueryAnswerSemanticVerification);
                with_provider_send(verification.clone(), async {
                    let id = confirm_test_send();
                    tokio::time::advance(Duration::from_millis(11)).await;
                    finish_current_send_row(id);
                })
                .await;
                assert_eq!(verification.published_send_ids(), vec![verification.logical_id()]);
                Ok(())
            })
            .await
            .unwrap();
        })
        .await;
        let stages: Vec<_> =
            log.lines().filter(|line| line.contains("query stage interval completed")).collect();
        assert_eq!(stages.len(), 2);
        assert!(stages[0].contains("stage=\"model_generate\""));
        assert!(stages[0].contains("elapsed_ms=7.0"));
        assert!(stages[1].contains("stage=\"model_verify\""));
        assert!(stages[1].contains("elapsed_ms=11.0"));
        assert!(stages.iter().all(|line| line.contains("outcome=\"returned\"")));
        assert!(!log.contains("private-result-sentinel"));
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_verifier_after_confirmed_send_keeps_a_cancelled_duration() {
        let scope = provider_scope(QueryProviderCallKind::QueryAnswerSemanticVerification);
        let log = capture(async {
            with_execution(RuntimeSurfaceKind::Ui, QueryExecutionKind::Grounded, async {
                let result = tokio::time::timeout(
                    Duration::from_millis(13),
                    with_provider_send(scope.clone(), async {
                        confirm_test_send();
                        std::future::pending::<()>().await;
                    }),
                )
                .await;
                assert!(result.is_err());
                assert_eq!(scope.published_send_ids(), vec![scope.logical_id()]);
                assert!(!scope.has_uncertain_admission());
                Ok(())
            })
            .await
            .unwrap();
        })
        .await;
        let stages: Vec<_> =
            log.lines().filter(|line| line.contains("query stage interval completed")).collect();
        assert_eq!(stages.len(), 1);
        assert!(stages[0].contains("stage=\"model_verify\""));
        assert!(stages[0].contains("outcome=\"cancelled\""));
        assert!(stages[0].contains("elapsed_ms=13.0"));
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_unconfirmed_admission_does_not_create_a_model_duration() {
        let scope = provider_scope(QueryProviderCallKind::QueryAnswer);
        let log = capture(async {
            with_execution(RuntimeSurfaceKind::Mcp, QueryExecutionKind::Grounded, async {
                let result = tokio::time::timeout(
                    Duration::from_millis(13),
                    with_provider_send(scope.clone(), async {
                        claim_current_send_row().unwrap();
                        std::future::pending::<()>().await;
                    }),
                )
                .await;
                assert!(result.is_err());
                assert!(scope.published_send_ids().is_empty());
                assert!(scope.has_uncertain_admission());
                Ok(())
            })
            .await
            .unwrap();
        })
        .await;
        let stages: Vec<_> =
            log.lines().filter(|line| line.contains("query stage interval completed")).collect();
        assert_eq!(stages.len(), 1);
        assert!(stages[0].contains("outcome=\"not_dispatched\""));
        assert!(!stages[0].contains("elapsed_ms="));
    }

    #[tokio::test(start_paused = true)]
    async fn a_previous_send_does_not_measure_a_later_undispatched_scope() {
        let scope = provider_scope(QueryProviderCallKind::QueryAnswer);
        let log = capture(async {
            with_execution(RuntimeSurfaceKind::Mcp, QueryExecutionKind::Grounded, async {
                with_provider_send(scope.clone(), async {
                    let id = confirm_test_send();
                    tokio::time::advance(Duration::from_millis(7)).await;
                    finish_current_send_row(id);
                })
                .await;
                with_provider_send(scope.clone(), async {
                    tokio::time::advance(Duration::from_millis(11)).await;
                })
                .await;
                assert_eq!(scope.published_send_ids(), vec![scope.logical_id()]);
                Ok(())
            })
            .await
            .unwrap();
        })
        .await;
        let stages: Vec<_> =
            log.lines().filter(|line| line.contains("query stage interval completed")).collect();
        assert_eq!(stages.len(), 2);
        assert!(stages[0].contains("elapsed_ms=7.0"));
        assert!(stages[1].contains("outcome=\"not_dispatched\""));
        assert!(!stages[1].contains("elapsed_ms="));
    }

    #[tokio::test]
    async fn nested_follow_up_keeps_ui_surface_and_restores_parent_context() {
        with_execution(RuntimeSurfaceKind::Ui, QueryExecutionKind::Agent, async {
            assert!(!EXECUTION.with(|scope| scope.context.child));
            with_grounded_attempt(
                1,
                with_execution(RuntimeSurfaceKind::Mcp, QueryExecutionKind::Grounded, async {
                    let context = EXECUTION.with(|scope| scope.context);
                    assert_eq!(context.surface, RuntimeSurfaceKind::Ui);
                    assert!(context.child);
                    assert!(context.follow_up);
                    mark_result_cache_replay(uuid::Uuid::nil());
                    assert!(EXECUTION.with(|scope| scope.replayed.load(Ordering::Relaxed)));
                    Ok(())
                }),
            )
            .await?;
            assert!(!EXECUTION.with(|scope| scope.context.child));
            assert!(!EXECUTION.with(|scope| scope.replayed.load(Ordering::Relaxed)));
            assert!(FOLLOW_UP.try_with(|value| *value).is_err());
            Ok(())
        })
        .await
        .unwrap();
        assert!(EXECUTION.try_with(|_| ()).is_err());
    }

    #[tokio::test]
    async fn mcp_follow_up_is_not_miscounted_as_a_nested_execution() {
        with_grounded_attempt(
            1,
            with_execution(RuntimeSurfaceKind::Mcp, QueryExecutionKind::Grounded, async {
                let context = EXECUTION.with(|scope| scope.context);
                assert_eq!(context.surface, RuntimeSurfaceKind::Mcp);
                assert!(!context.child);
                assert!(context.follow_up);
                Err::<(), _>(ApiError::Internal)
            }),
        )
        .await
        .unwrap_err();
        assert!(EXECUTION.try_with(|_| ()).is_err());
        assert!(FOLLOW_UP.try_with(|_| ()).is_err());
    }
}
