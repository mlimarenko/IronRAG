use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use ironrag_backend::{
    domains::billing::CostCoverageStatus,
    infra::repositories::billing_repository,
    integrations::llm::{
        ChatRequest, ChatResponse, EmbeddingBatchRequest, EmbeddingBatchResponse, VisionRequest,
        VisionResponse,
    },
    shared::cancellation::IngestVectorFault,
};
use rust_decimal::Decimal;
use tokio::sync::Notify;

#[derive(Clone, Copy)]
enum Outcome {
    Success,
    MissingUsage,
    InvalidUsage,
    ZeroUsage,
    Failure,
    WrongDimensions,
    ChangedProfile,
    Blocked,
}

/// One mock admission the real transport would perform for a mocked gateway.
#[derive(Clone, Copy)]
struct MockSendAdmission<'a> {
    workspace_id: Uuid,
    library_id: Uuid,
    owning_execution_kind: &'a str,
    owning_execution_id: Uuid,
    call_kind: &'a str,
    binding_id: Uuid,
    provider_catalog_id: Uuid,
    model_catalog_id: Uuid,
    model_name: &'a str,
}

/// Simulates the admission the real transport performs, so a mocked gateway can
/// participate in the same send scope a product send would use.
async fn admit_mock_send(pool: &PgPool, send: MockSendAdmission<'_>) -> Result<Uuid> {
    let MockSendAdmission {
        workspace_id,
        library_id,
        owning_execution_kind,
        owning_execution_id,
        call_kind,
        binding_id,
        provider_catalog_id,
        model_catalog_id,
        model_name,
    } = send;
    // Mirror the admission claim: the first send of a scope reuses the
    // reservation's logical id, a later send in the same scope owns a new row.
    let provider_call_id = if ironrag_backend::shared::provider_send::current_send_id().is_some() {
        Uuid::now_v7()
    } else {
        ironrag_backend::shared::provider_send::current_send_scope()
            .map(|scope| scope.logical_id())
            .unwrap_or_else(Uuid::now_v7)
    };
    let attribution = ironrag_backend::shared::provider_send::ProviderSendAttribution {
        workspace_id,
        library_id,
        owning_execution_kind: owning_execution_kind.to_string(),
        owning_execution_id,
        call_kind: call_kind.to_string(),
        binding_id: Some(binding_id),
        provider_catalog_id,
        model_catalog_id,
        runtime_execution_id: None,
        runtime_task_kind: None,
    };
    let body = serde_json::json!({"model": model_name});
    ironrag_backend::infra::repositories::billing_repository::admit_provider_send(
        pool,
        ironrag_backend::infra::repositories::billing_repository::ProviderSendRequest {
            required_scope: None,
            caller: &ironrag_backend::shared::provider_http::DispatchCaller::Unattributed,
            model: model_name,
            endpoint: "https://provider.example/v1/embeddings",
            body: &body,
            attribution: &attribution,
            provider_call_id,
        },
    )
    .await
    .map_err(|error| anyhow::anyhow!("mock admission failed: {error:?}"))?;
    ironrag_backend::shared::provider_send::publish_test_send_row(provider_call_id);
    Ok(provider_call_id)
}

struct RecordingEmbeddingGateway {
    pool: PgPool,
    workspace_id: Uuid,
    library_id: Uuid,
    binding_id: Uuid,
    provider_catalog_id: Uuid,
    model_catalog_id: Uuid,
    outcome: Outcome,
    attempts: AtomicUsize,
    dispatches: AtomicUsize,
    entered: Notify,
    response_returned: Notify,
}

#[async_trait]
impl LlmGateway for RecordingEmbeddingGateway {
    async fn generate(&self, _: ChatRequest) -> Result<ChatResponse> {
        anyhow::bail!("unexpected chat call")
    }

    async fn embed_many(&self, _: EmbeddingBatchRequest) -> Result<EmbeddingBatchResponse> {
        anyhow::bail!("unexpected embedding batch")
    }

    async fn vision_extract(&self, _: VisionRequest) -> Result<VisionResponse> {
        anyhow::bail!("unexpected vision call")
    }

    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        let search_id: Uuid = sqlx::query_scalar(
            "select id from billing_knowledge_search where workspace_id=$1 and library_id=$2 order by id desc limit 1",
        )
        .bind(self.workspace_id)
        .bind(self.library_id)
        .fetch_one(&self.pool)
        .await?;
        admit_mock_send(
            &self.pool,
            MockSendAdmission {
                workspace_id: self.workspace_id,
                library_id: self.library_id,
                owning_execution_kind: "knowledge_search",
                owning_execution_id: search_id,
                call_kind: "knowledge_search_embedding",
                binding_id: self.binding_id,
                provider_catalog_id: self.provider_catalog_id,
                model_catalog_id: self.model_catalog_id,
                model_name: &request.model_name,
            },
        )
        .await?;
        // Observe admission independently at the real HTTP provider I/O boundary.
        let reserved: i64 = sqlx::query_scalar(
            "select count(*) from billing_provider_call c
             join billing_knowledge_search s on s.id=c.owning_execution_id
             where c.owning_execution_kind='knowledge_search'
               and c.call_kind='knowledge_search_embedding' and c.call_state='started'
               and c.workspace_id=$1 and c.library_id=$2
               and s.workspace_id=c.workspace_id and s.library_id=c.library_id
               and c.runtime_execution_id is null and c.runtime_task_kind is null",
        )
        .bind(self.workspace_id)
        .bind(self.library_id)
        .fetch_one(&self.pool)
        .await?;
        assert_eq!(
            reserved, 1,
            "knowledge search provider I/O requires a durable scoped reservation"
        );
        let call_id = ironrag_backend::observability::current_provider_call_id()
            .context("embedding must carry the reserved provider-call identity")?;
        let attributed: bool = sqlx::query_scalar(
            "select exists(select 1 from billing_provider_call c
             join ai_binding b on b.id=c.binding_id
             join ai_model_catalog m on m.id=c.model_catalog_id
             join ai_provider_catalog p on p.id=c.provider_catalog_id
             where c.id=$1 and c.workspace_id=$2 and c.library_id=$3
               and b.binding_purpose='embed_chunk'
               and m.model_name=$4 and p.provider_kind=$5)",
        )
        .bind(Uuid::parse_str(&call_id)?)
        .bind(self.workspace_id)
        .bind(self.library_id)
        .bind(&request.model_name)
        .bind(&request.provider_kind)
        .fetch_one(&self.pool)
        .await?;
        assert!(attributed, "observability identity must select the actual binding/model/scope");

        if matches!(self.outcome, Outcome::Failure) {
            ironrag_backend::integrations::retry::with_retry(
                || async {
                    self.dispatches.fetch_add(1, Ordering::SeqCst);
                    Err::<(), _>(
                        ironrag_backend::integrations::retry::ProviderCallError::http_status(
                            "synthetic",
                            reqwest::StatusCode::SERVICE_UNAVAILABLE,
                            &reqwest::header::HeaderMap::new(),
                            "synthetic embedding transport failure",
                        ),
                    )
                },
                ironrag_backend::integrations::retry::RetryPolicy::idempotent_provider_call(
                    2,
                    Duration::ZERO,
                    Duration::ZERO,
                ),
            )
            .await?;
        }
        self.dispatches.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        if matches!(self.outcome, Outcome::Blocked) {
            std::future::pending::<()>().await;
        }
        if matches!(self.outcome, Outcome::ChangedProfile) {
            sqlx::query(
                "update ai_binding set extra_parameters_json=extra_parameters_json || '{\"dimensions\":4}'::jsonb
                 where library_id=$1 and binding_purpose='embed_chunk'",
            )
            .bind(self.library_id)
            .execute(&self.pool)
            .await?;
        }
        let usage_json = match self.outcome {
            Outcome::MissingUsage => json!({}),
            Outcome::InvalidUsage => json!({"prompt_tokens": -1}),
            Outcome::ZeroUsage => json!({"prompt_tokens": 0}),
            _ => json!({"prompt_tokens": 17, "total_tokens": 17}),
        };
        let embedding = if matches!(self.outcome, Outcome::WrongDimensions) {
            vec![0.9, 0.8]
        } else {
            vec![0.9, 0.8, 0.7]
        };
        self.response_returned.notify_one();
        Ok(EmbeddingResponse {
            provider_kind: request.provider_kind.clone(),
            model_name: request.model_name.clone(),
            dimensions: embedding.len(),
            embedding,
            usage_json,
        })
    }
}

async fn configure_accounting(
    fixture: &mut KnowledgeSearchHttpFixture,
    outcome: Outcome,
) -> Result<Arc<RecordingEmbeddingGateway>> {
    let binding = fixture
        .state
        .application_services
        .ai_catalog
        .resolve_active_runtime_binding(
            &fixture.state,
            fixture.library_id,
            AiBindingPurpose::EmbedChunk,
        )
        .await?
        .context("fixture embedding binding")?;
    sqlx::query("update ai_model_catalog set currency_code='USD', input_price_per_1m=1, cached_input_price_per_1m=3, output_price_per_1m=2, long_context_threshold_tokens=null, long_context_input_price_per_1m=null, long_context_cached_input_price_per_1m=null, long_context_output_price_per_1m=null where id=$1")
        .bind(binding.model_catalog_id).execute(&fixture.state.persistence.postgres).await?;
    let gateway = Arc::new(RecordingEmbeddingGateway {
        pool: fixture.state.persistence.postgres.clone(),
        workspace_id: fixture.workspace_id,
        library_id: fixture.library_id,
        binding_id: binding.binding_id,
        provider_catalog_id: binding.provider_catalog_id,
        model_catalog_id: binding.model_catalog_id,
        outcome,
        attempts: AtomicUsize::new(0),
        dispatches: AtomicUsize::new(0),
        entered: Notify::new(),
        response_returned: Notify::new(),
    });
    fixture.state.llm_gateway = gateway.clone();
    Ok(gateway)
}

async fn assert_receipt(
    fixture: &KnowledgeSearchHttpFixture,
    call_state: &str,
    input_tokens: Option<i64>,
) -> Result<()> {
    let (call_id, owner_id) = assert_single_receipt_owner(fixture, call_state).await?;
    let unpriced =
        assert_receipt_usage(fixture, call_id, owner_id, call_state, input_tokens).await?;
    assert_receipt_cost_rollup(fixture, owner_id, call_state, unpriced, input_tokens).await
}

/// The durable call row a settled knowledge search must own: exactly one provider
/// call and one knowledge-search owner, in the expected state.
async fn assert_single_receipt_owner(
    fixture: &KnowledgeSearchHttpFixture,
    call_state: &str,
) -> Result<(Uuid, Uuid)> {
    let pool = &fixture.state.persistence.postgres;
    let calls: i64 =
        sqlx::query_scalar("select count(*) from billing_provider_call").fetch_one(pool).await?;
    let owners: i64 =
        sqlx::query_scalar("select count(*) from billing_knowledge_search").fetch_one(pool).await?;
    assert_eq!((calls, owners), (1, 1));
    let (call_id, owner_id, actual_state): (Uuid, Uuid, String) = sqlx::query_as(
        "select id, owning_execution_id, call_state::text from billing_provider_call
         where library_id=$1 and owning_execution_kind='knowledge_search'",
    )
    .bind(fixture.library_id)
    .fetch_one(pool)
    .await?;
    assert_eq!(actual_state, call_state);
    Ok((call_id, owner_id))
}

/// The priced usage rows of that call, returning the unpriced-call count.
async fn assert_receipt_usage(
    fixture: &KnowledgeSearchHttpFixture,
    call_id: Uuid,
    owner_id: Uuid,
    call_state: &str,
    input_tokens: Option<i64>,
) -> Result<i64> {
    let pool = &fixture.state.persistence.postgres;
    let usage: Vec<(String, Decimal, Decimal)> = sqlx::query_as(
        "select u.usage_kind::text, u.quantity, c.total_price from billing_usage u
         join billing_charge c on c.usage_id=u.id where u.provider_call_id=$1",
    )
    .bind(call_id)
    .fetch_all(pool)
    .await?;
    let expected = input_tokens
        .map(|tokens| {
            vec![(
                "prompt_tokens".to_string(),
                Decimal::from(tokens),
                Decimal::from(tokens) / Decimal::from(1_000_000),
            )]
        })
        .unwrap_or_default();
    assert_eq!(usage, expected, "embedding must price observed input without inventing output");
    let unpriced = billing_repository::execution_cost_rollup(pool, "knowledge_search", owner_id)
        .await?
        .unpriced_provider_call_count;
    assert_eq!(unpriced, i64::from(input_tokens.is_none() || call_state != "completed"));
    Ok(unpriced)
}

/// The derived cost rollup must count only a settled observation.
async fn assert_receipt_cost_rollup(
    fixture: &KnowledgeSearchHttpFixture,
    owner_id: Uuid,
    call_state: &str,
    unpriced: i64,
    input_tokens: Option<i64>,
) -> Result<()> {
    let cost = fixture
        .state
        .application_services
        .billing
        .roll_up_execution_cost(&fixture.state, "knowledge_search", owner_id)
        .await?
        .context("knowledge search cost")?;
    // The derived rollup counts settled observations, and only the `completed`
    // state is one. A `failed` or `canceled` reservation keeps its durable ledger
    // row and its unknown liability in `unpriced_provider_call_count`; it must be
    // neither counted as a settled call nor removed from the count.
    let settled = i64::from(call_state == "completed");
    assert_eq!(
        i64::from(cost.provider_call_count),
        settled,
        "a {call_state} attempt is not a settled provider call",
    );
    assert_eq!(i64::from(cost.unpriced_provider_call_count), unpriced);
    if settled == 0 {
        assert_eq!(
            cost.cost_coverage,
            CostCoverageStatus::Unknown,
            "an unsettled attempt is unknown liability, never a measured zero",
        );
    }
    assert_eq!(
        cost.total_cost,
        input_tokens.map(|tokens| Decimal::from(tokens) / Decimal::from(1_000_000))
    );
    Ok(())
}

async fn check_http_outcome(
    outcome: Outcome,
    status: StatusCode,
    input: Option<i64>,
) -> Result<()> {
    Box::pin(async move {
        let mut fixture = Box::pin(KnowledgeSearchHttpFixture::create()).await?;
        let result = async {
            let gateway = configure_accounting(&mut fixture, outcome).await?;
            let response = fixture.app().oneshot(fixture.search_request("orion", 5)?).await?;
            assert_eq!(response.status(), status);
            assert_eq!(gateway.attempts.load(Ordering::SeqCst), 1);
            assert_eq!(
                gateway.dispatches.load(Ordering::SeqCst),
                1,
                "one reservation cannot hide retries"
            );
            assert_receipt(
                &fixture,
                if matches!(outcome, Outcome::Failure) { "failed" } else { "completed" },
                input,
            )
            .await
        }
        .await;
        fixture.cleanup().await?;
        result
    })
    .await
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn knowledge_search_embedding_reserves_before_dispatch_and_prices_input() -> Result<()> {
    check_http_outcome(Outcome::Success, StatusCode::OK, Some(17)).await
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn knowledge_search_embedding_missing_usage_is_unknown() -> Result<()> {
    check_http_outcome(Outcome::MissingUsage, StatusCode::OK, None).await
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn knowledge_search_embedding_invalid_usage_is_unknown() -> Result<()> {
    check_http_outcome(Outcome::InvalidUsage, StatusCode::OK, None).await
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn knowledge_search_embedding_explicit_zero_is_priced() -> Result<()> {
    check_http_outcome(Outcome::ZeroUsage, StatusCode::OK, Some(0)).await
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn knowledge_search_embedding_failure_is_durable_without_replay() -> Result<()> {
    check_http_outcome(Outcome::Failure, StatusCode::BAD_GATEWAY, None).await
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn knowledge_search_embedding_dimension_rejection_retains_paid_usage() -> Result<()> {
    check_http_outcome(Outcome::WrongDimensions, StatusCode::INTERNAL_SERVER_ERROR, Some(17)).await
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn knowledge_search_embedding_profile_rejection_retains_paid_usage() -> Result<()> {
    check_http_outcome(Outcome::ChangedProfile, StatusCode::CONFLICT, Some(17)).await
}

/// More than one embedding batch at the fixed 64-item batch size, so the
/// accounting checks cover every real dispatch instead of one whole revision.
const BATCH_TEST_CHUNK_COUNT: usize = 65;

/// One recorded physical embedding batch: its durable provider-call id and the
/// exact chunk texts it sent.
struct RecordedBatchCall {
    id: Uuid,
    inputs: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BatchFault {
    None,
    SecondReservation,
    SecondRequest,
    RetryThenLoseCommitAck,
    WrongDimensions,
}

struct IngestBatchGateway {
    pool: PgPool,
    workspace_id: Uuid,
    library_id: Uuid,
    attempt_id: std::sync::Mutex<Uuid>,
    binding_id: Uuid,
    provider_catalog_id: Uuid,
    model_catalog_id: Uuid,
    calls: std::sync::Mutex<Vec<RecordedBatchCall>>,
    fault: BatchFault,
    dimensions: usize,
    /// The sequential dimension-learning path must settle a batch before the
    /// next dispatch starts. Parallel batches deliberately overlap.
    assert_previous_settled: bool,
    block_remainder: AtomicBool,
    entered: Notify,
}

impl IngestBatchGateway {
    fn call_ids(&self) -> Vec<Uuid> {
        self.calls.lock().unwrap().iter().map(|call| call.id).collect()
    }

    fn recorded_inputs(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().iter().map(|call| call.inputs.clone()).collect()
    }
}

#[async_trait]
impl LlmGateway for IngestBatchGateway {
    async fn generate(&self, _: ChatRequest) -> Result<ChatResponse> {
        anyhow::bail!("unexpected chat call")
    }

    async fn embed(&self, _: EmbeddingRequest) -> Result<EmbeddingResponse> {
        anyhow::bail!("unexpected single embedding")
    }

    async fn vision_extract(&self, _: VisionRequest) -> Result<VisionResponse> {
        anyhow::bail!("unexpected vision call")
    }

    async fn embed_many(&self, request: EmbeddingBatchRequest) -> Result<EmbeddingBatchResponse> {
        let attempt_id = *self.attempt_id.lock().unwrap();
        let send = MockSendAdmission {
            workspace_id: self.workspace_id,
            library_id: self.library_id,
            owning_execution_kind: "ingest_attempt",
            owning_execution_id: attempt_id,
            call_kind: "embed_chunk",
            binding_id: self.binding_id,
            provider_catalog_id: self.provider_catalog_id,
            model_catalog_id: self.model_catalog_id,
            model_name: &request.model_name,
        };
        let mut id = admit_mock_send(&self.pool, send).await?;
        assert_eq!(
            ironrag_backend::observability::current_provider_call_id().as_deref(),
            Some(id.to_string().as_str()),
        );
        if self.fault == BatchFault::RetryThenLoseCommitAck {
            assert!(
                billing_repository::finish_provider_call_without_usage(&self.pool, id, "failed")
                    .await?
            );
            id = admit_mock_send(&self.pool, send).await?;
            billing_repository::arm_lost_commit_ack(id);
        }
        let started: bool = sqlx::query_scalar(
            "select exists(select 1 from billing_provider_call
             where id=$1 and workspace_id=$2 and library_id=$3
             and owning_execution_kind='ingest_attempt' and owning_execution_id=$4
             and call_kind='embed_chunk' and call_state='started')",
        )
        .bind(id)
        .bind(self.workspace_id)
        .bind(self.library_id)
        .bind(attempt_id)
        .fetch_one(&self.pool)
        .await?;
        assert!(started, "the exact batch reservation must precede provider dispatch");
        let previous = self.calls.lock().unwrap().last().map(|call| call.id);
        if self.assert_previous_settled
            && let Some(previous) = previous
        {
            let completed: bool = sqlx::query_scalar(
                "select exists(select 1 from billing_provider_call
                 where id=$1 and call_state='completed')",
            )
            .bind(previous)
            .fetch_one(&self.pool)
            .await?;
            assert!(completed, "the dimension-learning batch must settle before the next batch");
            let tokens: i64 = sqlx::query_scalar(
                "select quantity::bigint from billing_usage
                 where provider_call_id=$1 and usage_kind='prompt_tokens'",
            )
            .bind(previous)
            .fetch_one(&self.pool)
            .await?;
            assert_eq!(tokens, 17);
        }
        let ordinal = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(RecordedBatchCall { id, inputs: request.inputs.clone() });
            calls.len()
        };
        if self.fault == BatchFault::SecondRequest && ordinal == 2 {
            return Err(ironrag_backend::integrations::retry::ProviderCallError::protocol(
                "synthetic batch failure",
            )
            .into());
        }
        if self.fault == BatchFault::SecondReservation && ordinal == 1 {
            IngestVectorFault::Reserve.install(attempt_id);
        }
        if request.inputs.len() == 1 && self.block_remainder.load(Ordering::SeqCst) {
            self.entered.notify_one();
            std::future::pending::<()>().await;
        }
        let tokens = if ordinal == 1 { 17 } else { 29 };
        Ok(EmbeddingBatchResponse {
            provider_kind: request.provider_kind.clone(),
            model_name: request.model_name.clone(),
            dimensions: self.dimensions + usize::from(self.fault == BatchFault::WrongDimensions),
            embeddings: vec![vec![0.5; self.dimensions]; request.inputs.len()],
            usage_json: json!({"prompt_tokens": tokens, "total_tokens": tokens}),
        })
    }
}

async fn prepare_ingest_batch_fixture(
    fixture: &mut KnowledgeSearchHttpFixture,
    chunk_count: usize,
    parallelism: usize,
    fault: BatchFault,
) -> Result<(Uuid, Uuid, Uuid, i64, Arc<IngestBatchGateway>)> {
    let seed = crate::ingest_publication::seed_published_embedding_revision(
        &fixture.state.persistence.postgres,
        fixture.workspace_id,
        fixture.library_id,
        chunk_count,
    )
    .await?;
    fixture.state.settings.ingestion_embedding_parallelism = parallelism;
    let binding = fixture
        .state
        .application_services
        .ai_catalog
        .resolve_active_runtime_binding(
            &fixture.state,
            fixture.library_id,
            AiBindingPurpose::EmbedChunk,
        )
        .await?
        .context("fixture embedding binding")?;
    let dimensions = usize::try_from(
        binding.effective_embedding_dimensions.context("fixture embedding dimension")?.get(),
    )?;
    let gateway = Arc::new(IngestBatchGateway {
        pool: fixture.state.persistence.postgres.clone(),
        workspace_id: fixture.workspace_id,
        library_id: fixture.library_id,
        attempt_id: std::sync::Mutex::new(seed.attempt_id),
        binding_id: binding.binding_id,
        provider_catalog_id: binding.provider_catalog_id,
        model_catalog_id: binding.model_catalog_id,
        calls: std::sync::Mutex::new(Vec::new()),
        fault,
        dimensions,
        assert_previous_settled: parallelism == 1,
        block_remainder: AtomicBool::new(false),
        entered: Notify::new(),
    });
    fixture.state.llm_gateway = gateway.clone();
    Ok((seed.revision_id, seed.attempt_id, seed.job_id, seed.source_truth_version, gateway))
}

async fn run_ingest_batch_case(fault: BatchFault, refuse_reservation: bool) -> Result<()> {
    use ironrag_backend::services::query::search::EmbedRevisionChunksInput;
    use tokio_util::sync::CancellationToken;

    let mut fixture = Box::pin(KnowledgeSearchHttpFixture::create_with_sources(false)).await?;
    let result = async {
        let (revision_id, attempt_id, _job_id, source_version, gateway) =
            prepare_ingest_batch_fixture(
                &mut fixture,
                BATCH_TEST_CHUNK_COUNT,
                1,
                fault,
            )
            .await?;
        let submitted_attempt = if refuse_reservation { Uuid::now_v7() } else { attempt_id };
        // Settlement owns the only connection while rechecking the embedding profile.
        let mut state = fixture.state.clone();
        state.persistence.postgres =
            crate::postgres_activity::single_connection_pool(&fixture.state.persistence.postgres).await?;
        let cancellation = CancellationToken::new();
        let result = state.application_services.search.embed_chunks_for_revision(
            EmbedRevisionChunksInput {
                state: &state,
                library_id: fixture.library_id,
                revision_id,
                attempt_id: submitted_attempt,
                vector_write_source_truth_version: source_version,
                cancellation_token: &cancellation,
            },
        ).await;
        state.persistence.postgres.close().await;
        let calls = gateway.call_ids();
        if refuse_reservation {
            let error = result.expect_err("an unknown attempt must not reserve");
            assert_eq!(error.kind(), "QueryServiceError::NotFound");
            assert!(error.to_string().contains("ingest_attempt"));
            assert!(calls.is_empty(), "reservation refusal must precede every dispatch");
            let rows: i64 = sqlx::query_scalar(
                "select count(*) from billing_provider_call where owning_execution_id=$1",
            )
            .bind(submitted_attempt)
            .fetch_one(&fixture.state.persistence.postgres)
            .await?;
            assert_eq!(rows, 0);
            return Ok(());
        }
        assert_eq!(calls.len(), 2, "each real embedding batch reserves a distinct provider call");
        assert_ne!(calls[0], calls[1]);
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "select id, call_state::text from billing_provider_call
             where owning_execution_kind='ingest_attempt' and owning_execution_id=$1",
        ).bind(attempt_id).fetch_all(&fixture.state.persistence.postgres).await?;
        assert!(rows.contains(&(calls[0], "completed".to_string())));
        let tokens: i64 = sqlx::query_scalar(
            "select quantity::bigint from billing_usage where provider_call_id=$1 and usage_kind='prompt_tokens'",
        ).bind(calls[0]).fetch_one(&fixture.state.persistence.postgres).await?;
        assert_eq!(tokens, 17);
        if fault == BatchFault::SecondRequest {
            let error = result.expect_err("the second batch fails");
            assert_eq!(error.provider_call_id(), Some(calls[1]));
            assert!(error.provider_failure().is_some());
            assert!(rows.contains(&(calls[1], "failed".to_string())));
        } else {
            let outcome = result.expect("both batches complete before success");
            assert_eq!(outcome.chunks_embedded, BATCH_TEST_CHUNK_COUNT);
            assert!(rows.contains(&(calls[1], "completed".to_string())));
            let tokens: i64 = sqlx::query_scalar(
                "select quantity::bigint from billing_usage where provider_call_id=$1 and usage_kind='prompt_tokens'",
            ).bind(calls[1]).fetch_one(&fixture.state.persistence.postgres).await?;
            assert_eq!(tokens, 29);
        }
        Ok(())
    }.await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with vector extensions and redis"]
async fn ingest_batch_accounting_reserves_and_settles_each_real_batch() -> Result<()> {
    Box::pin(run_ingest_batch_case(BatchFault::None, false)).await
}

#[tokio::test]
#[ignore = "requires local postgres with vector extensions and redis"]
async fn ingest_batch_accounting_preserves_prior_receipt_and_failed_identity() -> Result<()> {
    Box::pin(run_ingest_batch_case(BatchFault::SecondRequest, false)).await
}

#[tokio::test]
#[ignore = "requires local postgres with vector extensions and redis"]
async fn ingest_batch_accounting_reservation_refusal_never_dispatches() -> Result<()> {
    Box::pin(run_ingest_batch_case(BatchFault::None, true)).await
}

#[tokio::test]
#[ignore = "requires local postgres with vector extensions and redis"]
async fn ingest_batch_settles_only_the_reply_even_if_result_commit_is_uncertain_or_rejected()
-> Result<()> {
    use ironrag_backend::services::query::search::EmbedRevisionChunksInput;
    for fault in [BatchFault::RetryThenLoseCommitAck, BatchFault::WrongDimensions] {
        let mut fixture = Box::pin(KnowledgeSearchHttpFixture::create_with_sources(false)).await?;
        let result = async {
            let (revision_id, attempt_id, _, version, gateway) =
                prepare_ingest_batch_fixture(&mut fixture, 1, 1, fault).await?;
            let outcome = fixture
                .state
                .application_services
                .search
                .embed_chunks_for_revision(EmbedRevisionChunksInput {
                    state: &fixture.state,
                    library_id: fixture.library_id,
                    revision_id,
                    attempt_id,
                    vector_write_source_truth_version: version,
                    cancellation_token: &tokio_util::sync::CancellationToken::new(),
                })
                .await;
            let sent = gateway.call_ids();
            assert_eq!(sent.len(), 1);
            let rows: Vec<(Uuid, String, Option<i64>)> = sqlx::query_as(
                "select c.id, c.call_state::text, u.quantity::bigint
                 from billing_provider_call c left join billing_usage u
                   on u.provider_call_id=c.id and u.usage_kind='prompt_tokens'
                 where c.owning_execution_id=$1 order by c.started_at, c.id",
            )
            .bind(attempt_id)
            .fetch_all(&fixture.state.persistence.postgres)
            .await?;
            assert_eq!(rows.last(), Some(&(sent[0], "completed".into(), Some(17))));
            if fault == BatchFault::RetryThenLoseCommitAck {
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[0].1, "failed");
                assert_eq!(rows[0].2, None);
                assert_eq!(outcome?.chunks_embedded, 1);
                assert_eq!(count_revision_vectors(&fixture, revision_id).await?, 1);
            } else {
                assert_eq!(rows.len(), 1);
                assert!(outcome.is_err());
                assert_eq!(count_revision_vectors(&fixture, revision_id).await?, 0);
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        fixture.cleanup().await?;
        result?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires local postgres with vector extensions and redis"]
async fn ingest_batch_reuses_committed_vectors_after_reservation_or_coverage_read_failure()
-> Result<()> {
    check_batch_recovery(BatchFault::SecondReservation).await?;
    check_batch_recovery(BatchFault::None).await
}

async fn check_batch_recovery(fault: BatchFault) -> Result<()> {
    use ironrag_backend::services::query::{
        error::QueryServiceError, search::EmbedRevisionChunksInput,
    };
    use tokio_util::sync::CancellationToken;

    let mut fixture = Box::pin(KnowledgeSearchHttpFixture::create_with_sources(false)).await?;
    let result = async {
        let (revision_id, attempt_id, job_id, version, gateway) =
            prepare_ingest_batch_fixture(&mut fixture, BATCH_TEST_CHUNK_COUNT, 1, fault).await?;
        let token = CancellationToken::new();
        let embed = |attempt_id| {
            fixture.state.application_services.search.embed_chunks_for_revision(
                EmbedRevisionChunksInput {
                    state: &fixture.state,
                    library_id: fixture.library_id,
                    revision_id,
                    attempt_id,
                    vector_write_source_truth_version: version,
                    cancellation_token: &token,
                },
            )
        };
        let before_second = fault == BatchFault::SecondReservation;
        if !before_second {
            IngestVectorFault::Count.install(revision_id);
        }
        let error = embed(attempt_id).await.expect_err("cannot publish unverified coverage");
        if before_second {
            anyhow::ensure!(matches!(error, QueryServiceError::Internal(_)));
        } else {
            anyhow::ensure!(matches!(
                error,
                QueryServiceError::Repository(sqlx::Error::PoolTimedOut)
            ));
        }
        let calls = gateway.call_ids();
        let missing = usize::from(before_second);
        anyhow::ensure!(calls.len() == 2 - missing);
        let vectors = count_revision_vectors(&fixture, revision_id).await?;
        anyhow::ensure!(
            vectors == BATCH_TEST_CHUNK_COUNT - missing,
            "failure after {} batches left {vectors} paid vectors",
            calls.len()
        );
        let retry = crate::ingest_publication::resume_published_embedding(
            &fixture.state.persistence.postgres,
            job_id,
            attempt_id,
        )
        .await?;
        *gateway.attempt_id.lock().unwrap() = retry;
        let outcome = embed(retry).await?;
        assert_eq!(outcome.chunks_embedded, missing);
        assert_eq!(outcome.chunks_reused, vectors);
        assert_eq!(gateway.call_ids().len(), 2);
        let inputs = gateway.recorded_inputs();
        assert_eq!(inputs[0].len(), 64);
        assert_eq!(inputs[1].len(), 1);
        assert!(!inputs[0].contains(&inputs[1][0]));
        Ok::<_, anyhow::Error>(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

/// Enough chunks for two full parallel batches plus a one-chunk remainder, so
/// the first parallel response can be persisted while the second is blocked.
const PARALLEL_BATCH_TEST_CHUNK_COUNT: usize = 129;

/// A paid response is committed with its vectors before a sibling returns, and
/// an interrupted worker never re-buys the batches it already saved.
#[tokio::test]
#[ignore = "requires local postgres with vector extensions and redis"]
async fn ingest_batch_accounting_keeps_a_settled_batch_while_a_sibling_is_blocked() -> Result<()> {
    use ironrag_backend::services::query::error::QueryServiceError;
    use ironrag_backend::services::query::search::EmbedRevisionChunksInput;
    use tokio_util::sync::CancellationToken;

    let mut fixture = Box::pin(KnowledgeSearchHttpFixture::create_with_sources(false)).await?;
    let result = async {
        let (revision_id, attempt_id, job_id, source_version, gateway) =
            prepare_ingest_batch_fixture(
                &mut fixture,
                PARALLEL_BATCH_TEST_CHUNK_COUNT,
                2,
                BatchFault::None,
            )
            .await?;
        // The two parallel requests can reach admission in either order.
        gateway.block_remainder.store(true, Ordering::SeqCst);
        let cancellation = CancellationToken::new();
        let library_id = fixture.library_id;
        let embedding = fixture.state.application_services.search.embed_chunks_for_revision(
            EmbedRevisionChunksInput {
                state: &fixture.state,
                library_id,
                revision_id,
                attempt_id,
                vector_write_source_truth_version: source_version,
                cancellation_token: &cancellation,
            },
        );
        tokio::pin!(embedding);
        tokio::select! {
            outcome = &mut embedding => anyhow::bail!("blocked batch returned early: {outcome:?}"),
            result = timeout(SEARCH_WAIT_TIMEOUT, async {
                gateway.entered.notified().await;
                wait_until_parallel_batch_settled(&fixture, revision_id, gateway.call_ids()[0]).await
            }) => result??,
        }
        let calls = gateway.call_ids();
        assert_eq!(calls.len(), 3);
        let inputs = gateway.recorded_inputs();
        let blocked = inputs.iter().position(|batch| batch.len() == 1).context("missing remainder")?;
        let settled = (1..3).find(|index| *index != blocked).unwrap();
        let vectors = count_revision_vectors(&fixture, revision_id).await?;
        assert_eq!(vectors, 128, "the dimension-learning and second batch are durable");
        let (second_state, second_tokens): (String, i64) = sqlx::query_as(
            "select c.call_state::text, u.quantity::bigint
             from billing_provider_call c
             join billing_usage u on u.provider_call_id=c.id and u.usage_kind='prompt_tokens'
             where c.id=$1",
        )
        .bind(calls[settled])
        .fetch_one(&fixture.state.persistence.postgres)
        .await?;
        assert_eq!(second_state, "completed");
        assert_eq!(second_tokens, 29);

        cancellation.cancel();
        let interrupted = timeout(SEARCH_WAIT_TIMEOUT, embedding).await?;
        assert!(
            matches!(interrupted, Err(QueryServiceError::Cancelled)),
            "an interrupted worker reports cancellation, not a silent success"
        );
        wait_until_call_terminal(&fixture, calls[blocked]).await?;

        let retry_attempt = crate::ingest_publication::resume_published_embedding(
            &fixture.state.persistence.postgres,
            job_id,
            attempt_id,
        )
        .await?;
        *gateway.attempt_id.lock().unwrap() = retry_attempt;
        gateway.block_remainder.store(false, Ordering::SeqCst);
        let retry = fixture
            .state
            .application_services
            .search
            .embed_chunks_for_revision(EmbedRevisionChunksInput {
                state: &fixture.state,
                library_id: fixture.library_id,
                revision_id,
                attempt_id: retry_attempt,
                vector_write_source_truth_version: source_version,
                cancellation_token: &CancellationToken::new(),
            })
            .await
            .expect("the missing remainder embeds on retry");
        assert_eq!(retry.chunks_embedded, 1);
        assert_eq!(retry.chunks_reused, 128);

        let chunks = fixture.state.document_store.list_chunks_by_revision(revision_id).await?;
        assert_eq!(chunks.len(), PARALLEL_BATCH_TEST_CHUNK_COUNT);
        let settled_texts = chunks[..128]
            .iter()
            .map(|chunk| chunk.normalized_text.clone())
            .collect::<BTreeSet<_>>();
        let dispatched = gateway.recorded_inputs();
        assert_eq!(dispatched.len(), 4, "only the missing remainder is dispatched on retry");
        assert_eq!(dispatched[3], vec![chunks[128].normalized_text.clone()]);
        assert!(
            dispatched[3].iter().all(|text| !settled_texts.contains(text)),
            "a settled batch must never be paid for again"
        );
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

async fn wait_until_parallel_batch_settled(
    fixture: &KnowledgeSearchHttpFixture,
    revision_id: Uuid,
    learning_call_id: Uuid,
) -> Result<()> {
    let deadline = Instant::now() + SEARCH_WAIT_TIMEOUT;
    loop {
        let vectors = count_revision_vectors(fixture, revision_id).await?;
        let settled_learning: bool = sqlx::query_scalar(
            "select exists(select 1 from billing_provider_call
             where id=$1 and call_state='completed')",
        )
        .bind(learning_call_id)
        .fetch_one(&fixture.state.persistence.postgres)
        .await?;
        if vectors == 128 && settled_learning {
            return Ok(());
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "parallel batch did not settle while its sibling was blocked: vectors={vectors}"
            );
        }
        sleep(SEARCH_POLL_INTERVAL).await;
    }
}

async fn count_revision_vectors(
    fixture: &KnowledgeSearchHttpFixture,
    revision_id: Uuid,
) -> Result<usize> {
    let revision = fixture
        .state
        .document_store
        .get_revision(revision_id)
        .await?
        .context("fixture revision")?;
    let binding = fixture
        .state
        .application_services
        .ai_catalog
        .resolve_active_runtime_binding(
            &fixture.state,
            fixture.library_id,
            AiBindingPurpose::EmbedChunk,
        )
        .await?
        .context("fixture embedding binding")?;
    fixture
        .state
        .search_store
        .count_chunk_vectors_by_revision(
            revision_id,
            &binding.embedding_execution_profile_key(),
            KNOWLEDGE_CHUNK_VECTOR_KIND,
            revision.revision_number,
        )
        .await
        .context("failed to count fixture revision vectors")
}

async fn wait_until_call_terminal(
    fixture: &KnowledgeSearchHttpFixture,
    call_id: Uuid,
) -> Result<()> {
    let deadline = Instant::now() + SEARCH_WAIT_TIMEOUT;
    loop {
        let state: String =
            sqlx::query_scalar("select call_state::text from billing_provider_call where id=$1")
                .bind(call_id)
                .fetch_one(&fixture.state.persistence.postgres)
                .await?;
        if state != "started" {
            assert!(matches!(state.as_str(), "canceled" | "failed"));
            return Ok(());
        }
        if Instant::now() >= deadline {
            anyhow::bail!("blocked provider call {call_id} was not terminalized");
        }
        sleep(SEARCH_POLL_INTERVAL).await;
    }
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn knowledge_search_embedding_authorization_denial_does_not_admit_spend() -> Result<()> {
    let mut fixture = Box::pin(KnowledgeSearchHttpFixture::create()).await?;
    let result = async {
        let gateway = configure_accounting(&mut fixture, Outcome::Success).await?;
        let mut request = fixture.search_request("orion", 5)?;
        request.headers_mut().remove(header::AUTHORIZATION);
        assert_eq!(fixture.app().oneshot(request).await?.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(gateway.attempts.load(Ordering::SeqCst), 0);
        let owners: i64 = sqlx::query_scalar("select count(*) from billing_knowledge_search")
            .fetch_one(&fixture.state.persistence.postgres)
            .await?;
        assert_eq!(owners, 0);
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn knowledge_search_embedding_empty_inventory_stays_lexical_without_admission() -> Result<()>
{
    let mut fixture = Box::pin(KnowledgeSearchHttpFixture::create_with_sources(false)).await?;
    let result = async {
        let gateway = configure_accounting(&mut fixture, Outcome::Success).await?;
        let body = fixture.search_document_hit("orion").await?;
        assert_eq!(body["embeddingProviderKind"], json!("lexical_only"));
        assert_eq!(gateway.attempts.load(Ordering::SeqCst), 0);
        let owners: i64 = sqlx::query_scalar("select count(*) from billing_knowledge_search")
            .fetch_one(&fixture.state.persistence.postgres)
            .await?;
        assert_eq!(owners, 0);
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn knowledge_search_embedding_unindexed_profile_does_not_admit_spend() -> Result<()> {
    let mut fixture = Box::pin(KnowledgeSearchHttpFixture::create()).await?;
    let result = async {
        let gateway = configure_accounting(&mut fixture, Outcome::Success).await?;
        // Vectors remain indexed for the old profile, never for this new one.
        sqlx::query("update ai_binding set extra_parameters_json=extra_parameters_json || '{\"dimensions\":4}'::jsonb where library_id=$1 and binding_purpose='embed_chunk'")
            .bind(fixture.library_id)
            .execute(&fixture.state.persistence.postgres)
            .await?;
        let response = fixture.app().oneshot(fixture.search_request("orion", 5)?).await?;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(gateway.attempts.load(Ordering::SeqCst), 0);
        let owners: i64 = sqlx::query_scalar("select count(*) from billing_knowledge_search")
            .fetch_one(&fixture.state.persistence.postgres)
            .await?;
        assert_eq!(owners, 0);
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

async fn check_canceled_request(after_response: bool) -> Result<()> {
    Box::pin(async move {
    let mut fixture = Box::pin(KnowledgeSearchHttpFixture::create()).await?;
    let result = async {
        let gateway = configure_accounting(&mut fixture, if after_response { Outcome::Success } else { Outcome::Blocked }).await?;
        let pool = &fixture.state.persistence.postgres;
        sqlx::raw_sql("create function irg311_terminal_notice() returns trigger language plpgsql as $$ begin perform pg_notify('irg311_terminal',new.id::text); return new; end $$; create trigger irg311_terminal_notice after update on billing_provider_call for each row when (new.call_state in ('completed','canceled')) execute function irg311_terminal_notice();")
            .execute(pool).await?;
        let mut listener = sqlx::postgres::PgListener::connect_with(pool).await?;
        listener.listen("irg311_terminal").await?;
        // Hold usage persistence after the gateway returns, then cancel the
        // caller. The shared reservation must own and reconcile that receipt.
        let mut blocker = pool.begin().await?;
        if after_response {
            sqlx::query("lock table billing_usage in access exclusive mode")
                .execute(&mut *blocker).await?;
        }
        let request = tokio::spawn(fixture.app().oneshot(fixture.search_request("orion", 5)?));
        timeout(SEARCH_WAIT_TIMEOUT, async {
            if after_response {
                gateway.response_returned.notified().await;
            } else {
                gateway.entered.notified().await;
            }
        }).await?;
        request.abort();
        assert!(request.await.expect_err("request must be canceled").is_cancelled());
        blocker.rollback().await?;
        timeout(SEARCH_WAIT_TIMEOUT, listener.recv()).await??;
        assert_eq!(gateway.dispatches.load(Ordering::SeqCst), 1);
        assert_receipt(&fixture, if after_response { "completed" } else { "canceled" }, after_response.then_some(17)).await
    }.await;
    fixture.cleanup().await?;
    result
    }).await
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn knowledge_search_embedding_cancellation_before_response_is_unknown() -> Result<()> {
    check_canceled_request(false).await
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn knowledge_search_embedding_cancellation_after_response_retains_usage() -> Result<()> {
    check_canceled_request(true).await
}
