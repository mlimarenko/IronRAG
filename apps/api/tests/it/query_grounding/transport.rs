use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{Method, StatusCode, header},
    middleware::{Next, from_fn_with_state},
    response::Response,
};
use http_body_util::BodyExt;
use ironrag_backend::{interfaces::http::query, shared::cancellation::AbortOnDrop};
use ironrag_contracts::assistant::{AssistantExecutionDetail, AssistantTurnRole};
use serde_json::json;
use tokio::{net::TcpListener, sync::Notify, time};
use uuid::Uuid;

use super::{QueryGroundingAppFixture, query_repository};

const QUERY: &str = "What is the request latency budget?";
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct TransportObservation {
    pub(super) posts: AtomicUsize,
    pub(super) response_dropped: Notify,
}

struct ResponseDrop(Arc<TransportObservation>);

impl Drop for ResponseDrop {
    fn drop(&mut self) {
        self.0.response_dropped.notify_one();
    }
}

pub(super) async fn observe_post(
    State(observation): State<Arc<TransportObservation>>,
    request: Request,
    next: Next,
) -> Response {
    if request.method() != Method::POST {
        return next.run(request).await;
    }
    observation.posts.fetch_add(1, Ordering::Relaxed);
    let dropped = ResponseDrop(observation);
    next.run(request).await.map(|body| {
        Body::new(body.map_frame(move |frame| {
            let _ = &dropped;
            frame
        }))
    })
}

pub(super) struct TransportServer {
    pub(super) observation: Arc<TransportObservation>,
    pub(super) base: String,
    pub(super) client: reqwest::Client,
    _server: AbortOnDrop<std::io::Result<()>>,
}

impl TransportServer {
    pub(super) async fn start(
        fixture: &QueryGroundingAppFixture,
        timeout: Duration,
    ) -> Result<Self> {
        let observation = Arc::new(TransportObservation::default());
        let app = Router::new()
            .nest("/v1", query::router())
            .route_layer(from_fn_with_state(Arc::clone(&observation), observe_post))
            .with_state(fixture.state.clone());
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let base = format!("http://{}", listener.local_addr()?);
        let server =
            AbortOnDrop::new(tokio::spawn(async move { axum::serve(listener, app).await }));
        let client = reqwest::Client::builder()
            .no_proxy()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .build()?;
        Ok(Self { observation, base, client, _server: server })
    }
}

pub(super) async fn check_disconnected_stream_recovery(
    fixture: &QueryGroundingAppFixture,
) -> Result<()> {
    let postgres = &fixture.state.persistence.postgres;
    let token = crate::iam_token_support::mint_api_token(
        postgres,
        Some(fixture.workspace_id),
        "workspace",
        "SSE recovery test",
        &["query_run"],
    )
    .await?
    .plaintext;
    let conversation = query_repository::create_conversation(
        postgres,
        &query_repository::NewQueryConversation {
            workspace_id: fixture.workspace_id,
            library_id: fixture.library_id,
            created_by_principal_id: None,
            title: Some("SSE recovery"),
            conversation_state: "active",
            request_surface: "ui",
        },
        8,
    )
    .await?;
    let session_id = conversation.id;
    let mut gate = postgres.begin().await?;
    // The server can authorize against this row, but creating the user turn
    // updates it. Hold that write until the HTTP server observes the drop.
    sqlx::query_scalar::<_, Uuid>("select id from query_conversation where id = $1 for update")
        .bind(session_id)
        .fetch_one(&mut *gate)
        .await?;

    let server = TransportServer::start(fixture, HTTP_TIMEOUT).await?;
    let TransportServer { observation, base, client, .. } = &server;
    let stream = client
        .post(format!("{base}/v1/query/sessions/{session_id}/turns"))
        .header(header::ACCEPT, "text/event-stream")
        .header(header::CONNECTION, "close")
        .bearer_auth(&token)
        .json(&json!({"contentText": QUERY}))
        .send()
        .await?;
    assert_eq!(stream.status(), StatusCode::OK);
    assert_eq!(stream.headers()[header::CONTENT_TYPE], "text/event-stream");
    let execution_id = Uuid::parse_str(stream.headers()["x-ironrag-query-execution-id"].to_str()?)?;
    drop(stream);
    time::timeout(HTTP_TIMEOUT, observation.response_dropped.notified())
        .await
        .context("the server retained the SSE response after client disconnect")?;

    let get_url = format!("{base}/v1/query/executions/{execution_id}");
    let before = client.get(&get_url).bearer_auth(&token).send().await?;
    let before_status = before.status();
    if before_status != StatusCode::NOT_FOUND {
        assert_eq!(before_status, StatusCode::OK);
        let detail = before.error_for_status()?.json::<AssistantExecutionDetail>().await?;
        assert_eq!(detail.execution.id, execution_id);
        assert!(detail.runtime_summary.completed_at.is_none());
    }
    gate.rollback().await?;

    let detail = time::timeout(HTTP_TIMEOUT, async {
        let mut recovery = time::interval(Duration::from_millis(25));
        recovery.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        loop {
            recovery.tick().await;
            let response = client.get(&get_url).bearer_auth(&token).send().await?;
            if response.status() == StatusCode::NOT_FOUND {
                continue;
            }
            assert_eq!(response.status(), StatusCode::OK);
            let detail = response.json::<AssistantExecutionDetail>().await?;
            assert_eq!(detail.execution.id, execution_id);
            if detail.runtime_summary.completed_at.is_some() {
                return Ok::<_, reqwest::Error>(detail);
            }
        }
    })
    .await
    .context("GET did not return a terminal execution after disconnect")??;
    let request = detail.request_turn.context("the recovered execution must link its request")?;
    assert_eq!(detail.execution.conversation_id, session_id);
    assert_eq!(detail.execution.request_turn_id, Some(request.id));
    assert_eq!(request.conversation_id, session_id);
    assert_eq!(request.turn_kind, AssistantTurnRole::User);
    assert_eq!(request.content_text, QUERY);
    assert_eq!(detail.execution.lifecycle_state, "failed");
    assert_eq!(detail.execution.failure_code.as_deref(), Some("query_binding_not_configured"));
    assert!(detail.execution.response_turn_id.is_none());
    assert!(detail.response_turn.is_none());

    let (executions, user_turns, provider_rows): (i64, i64, i64) = sqlx::query_as(
        "select
            (select count(*) from query_execution where conversation_id = $1),
            (select count(*) from query_turn where conversation_id = $1 and turn_kind = 'user'),
            (select count(*) from billing_provider_call
             where owning_execution_kind = 'query_execution' and owning_execution_id = $2)",
    )
    .bind(session_id)
    .bind(execution_id)
    .fetch_one(postgres)
    .await?;
    let posts = observation.posts.load(Ordering::Relaxed);
    assert_eq!((posts, executions, user_turns, provider_rows), (1, 1, 1, 0));
    println!(
        "SSE disconnect observed before release; execution_id={execution_id} session_id={session_id} \
         get_before_release={before_status} get_after_release=200 terminal={} failure={} \
         posts={posts} executions={executions} user_turns={user_turns} provider_rows={provider_rows}",
        detail.execution.lifecycle_state,
        detail.execution.failure_code.as_deref().unwrap_or_default(),
    );
    Ok(())
}
