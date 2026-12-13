//! IRG-551: the physical retry of a counted follow-up is re-authorized.
//!
//! The portal turn is real: the product runs `count_word_occurrences`, binds the
//! count scope to the execution, and sends the counted tool result to a
//! hermetic HTTP provider through the real `UnifiedGateway`. That provider
//! removes the reader's `document_read` grant before answering with a retryable
//! 503. The gateway therefore attempts a second physical send; the product's
//! per-send count guard must refuse it before it reaches the wire, and no
//! answer built on the revoked count may be persisted.
//!
//! This covers the physical retry and the revocation between the counted tool
//! result and the retried send. It does not claim sibling-call ordering.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::{net::TcpListener, time};
use uuid::Uuid;

use ironrag_backend::{
    app::seed_clean_v1_ai_catalog,
    domains::{
        ai::{AiBindingPurpose, ModelPricing},
        query::SemanticRerankMode,
    },
    infra::repositories::{ai_repository, catalog_repository, iam_repository},
    interfaces::http::auth::hash_token,
    shared::auth_tokens::mint_plaintext_api_token,
};

use super::{
    AuthoritativeEvidenceSeed, QueryGroundingAppFixture, StructuredBlockRowSeed,
    sample_structured_block_row,
};

const QUESTION: &str = "How many lanterns does the maintenance note count?";
const CONTENT: &str = "The maintenance note counts the lantern in the hall. One lantern is listed.";
const COUNT_WORD: &str = "lantern";
const COUNT_TOOL: &str = "count_word_occurrences";
const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Default)]
struct StubObservation {
    seen: Mutex<Vec<&'static str>>,
    revoked: AtomicBool,
}

struct RevokingCountStub {
    postgres: sqlx::PgPool,
    library_grant: Uuid,
    document_grant: Uuid,
    library_ref: String,
    observation: Arc<StubObservation>,
}

fn tool_call_response(library_ref: &str) -> Value {
    json!({
        "id": "synthetic-count-retry",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "physical-retry-count",
                    "type": "function",
                    "function": {
                        "name": COUNT_TOOL,
                        "arguments": json!({
                            "library": library_ref,
                            "word": COUNT_WORD,
                        })
                        .to_string(),
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 12, "completion_tokens": 6, "total_tokens": 18}
    })
}

/// Answers the first tool-use round with a count call. The next round proves the
/// counted tool result reached the provider, revokes `document_read`, and then
/// answers 503 so the gateway retries the physical send.
async fn respond(
    State(stub): State<Arc<RevokingCountStub>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let counted_result_delivered = body["messages"].as_array().is_some_and(|messages| {
        messages.iter().any(|message| message["role"] == "tool" && message["name"] == COUNT_TOOL)
    });
    if counted_result_delivered {
        stub.observation.seen.lock().expect("fixture observation").push("after_count");
        let mut revoked = false;
        // `library_read` alone already widens the count scope to the whole
        // library, so deleting only the document grant would leave the exact
        // scope unchanged. The reader must lose the library-wide grant too.
        for grant in [stub.library_grant, stub.document_grant] {
            match iam_repository::delete_grant(&stub.postgres, grant).await {
                Ok(Some(_)) => revoked = true,
                Ok(None) => {}
                Err(_) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": {"message": "fixture grant revocation failed"}})),
                    );
                }
            }
        }
        if revoked {
            stub.observation.revoked.store(true, Ordering::SeqCst);
        }
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": {"message": "synthetic retry after revocation"}})),
        );
    }
    if !body["tools"].as_array().is_some_and(|tools| !tools.is_empty()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {"message": "fixture expected a tool-use request"}})),
        );
    }
    stub.observation.seen.lock().expect("fixture observation").push("tool_call");
    (StatusCode::OK, Json(tool_call_response(&stub.library_ref)))
}

/// Bind one loopback agent model and a library-level `agent` binding. The
/// provider is the seeded credential-free OpenAI-compatible runtime, so the base
/// URL is allowed to be private and no key is required.
async fn bind_loopback_agent(fixture: &QueryGroundingAppFixture, base_url: &str) -> Result<()> {
    let pool = &fixture.state.persistence.postgres;
    seed_clean_v1_ai_catalog(pool).await?;
    let provider = ai_repository::list_provider_catalog(pool)
        .await?
        .into_iter()
        .find(|row| row.provider_kind == "ollama")
        .context("seeded ollama provider")?;
    let model = ai_repository::create_model_catalog(
        pool,
        ai_repository::NewModelCatalog {
            provider_catalog_id: provider.id,
            model_name: "physical-retry-agent",
            context_window: Some(8192),
            max_output_tokens: None,
            lifecycle_state: "active",
            metadata_json: json!({"modalities": ["text"]}),
            pricing: Some(&ModelPricing {
                currency_code: "USD".to_string(),
                input_price_per_1m: rust_decimal::Decimal::ZERO,
                cached_input_price_per_1m: Some(rust_decimal::Decimal::ZERO),
                cache_write_input_price_per_1m: None,
                output_price_per_1m: rust_decimal::Decimal::ZERO,
                long_context: None,
            }),
            allowed_binding_purposes: &[AiBindingPurpose::Agent.as_str().to_string()],
        },
    )
    .await?;
    let account_id = Uuid::now_v7();
    ai_repository::create_account(
        pool,
        ai_repository::NewAiAccount {
            account_id,
            scope_kind: "workspace",
            workspace_id: Some(fixture.workspace_id),
            library_id: None,
            provider_catalog_id: provider.id,
            label: "Physical retry fixture",
            base_url: Some(base_url),
            created_by_principal_id: None,
        },
        None,
    )
    .await?;
    ai_repository::create_binding(
        pool,
        ai_repository::CreateAiBindingInput {
            scope_kind: "library",
            workspace_id: Some(fixture.workspace_id),
            library_id: Some(fixture.library_id),
            binding_purpose: AiBindingPurpose::Agent.as_str(),
            account_id,
            provider_catalog_id: provider.id,
            model_catalog_id: model.id,
            system_prompt: None,
            temperature: None,
            top_p: None,
            max_output_tokens_override: None,
            extra_parameters_json: json!({}),
            binding_state: "active",
            updated_by_principal_id: None,
        },
    )
    .await?;
    Ok(())
}

struct ReaderToken {
    plaintext: String,
    principal_id: Uuid,
    library_grant: Uuid,
    document_grant: Uuid,
}

/// Mint one workspace reader with `query_run`, `library_read` and
/// `document_read`. The library-wide grant is what makes the count scope cover
/// every document, so a retry after revocation must lose that grant as well.
async fn mint_reader(fixture: &QueryGroundingAppFixture) -> Result<ReaderToken> {
    let pool = &fixture.state.persistence.postgres;
    let plaintext = mint_plaintext_api_token();
    let principal = iam_repository::create_api_token(
        pool,
        Some(fixture.workspace_id),
        "count retry",
        "test-token",
        None,
        None,
    )
    .await?;
    iam_repository::create_api_token_secret(pool, principal.principal_id, &hash_token(&plaintext))
        .await?;
    iam_repository::upsert_workspace_membership(
        pool,
        fixture.workspace_id,
        principal.principal_id,
        "active",
    )
    .await?;
    let mut library_grant = None;
    for permission in ["query_run", "library_read"] {
        let grant = iam_repository::create_grant(
            pool,
            &iam_repository::NewGrant {
                principal_id: principal.principal_id,
                resource_kind: "workspace",
                resource_id: fixture.workspace_id,
                permission_kind: permission,
                granted_by_principal_id: None,
                expires_at: None,
            },
        )
        .await?;
        if permission == "library_read" {
            library_grant = Some(grant.id);
        }
    }
    let library_grant = library_grant.context("fixture library_read grant")?;
    let document_grant = iam_repository::create_grant(
        pool,
        &iam_repository::NewGrant {
            principal_id: principal.principal_id,
            resource_kind: "workspace",
            resource_id: fixture.workspace_id,
            permission_kind: "document_read",
            granted_by_principal_id: None,
            expires_at: None,
        },
    )
    .await?;
    Ok(ReaderToken {
        plaintext,
        principal_id: principal.principal_id,
        library_grant,
        document_grant: document_grant.id,
    })
}

async fn seed_counted_document(fixture: &QueryGroundingAppFixture) -> Result<()> {
    let (document_id, revision_id) = (Uuid::now_v7(), Uuid::now_v7());
    let chunk_id = Uuid::now_v7();
    let block = sample_structured_block_row(StructuredBlockRowSeed {
        workspace_id: fixture.workspace_id,
        library_id: fixture.library_id,
        document_id,
        revision_id,
        ordinal: 0,
        block_kind: "paragraph",
        text: CONTENT,
        heading_trail: Vec::new(),
        section_path: Vec::new(),
    });
    let seed = AuthoritativeEvidenceSeed {
        query_text: CONTENT,
        verification_state: "unverified",
        verification_warnings: json!([]),
        chunk_ids: vec![chunk_id],
        entity_ids: Vec::new(),
        relation_ids: Vec::new(),
        structured_blocks: vec![block],
        technical_facts: Vec::new(),
    };
    let revision_document_ids =
        fixture.seed_authoritative_document_revisions(&seed, chrono::Utc::now(), 1).await?;
    // `resolve_query_readable_content_coverage` only admits a library whose
    // current revision has a ready chunk and a prepared structured artifact.
    // A document and revision alone leave `has_readable_content` false.
    fixture.seed_authoritative_chunks(&seed, &revision_document_ids).await?;
    Ok(())
}

/// Read the SSE body to its terminal event and return the observed frames.
async fn drain_stream(
    mut stream: impl futures::Stream<Item = reqwest::Result<axum::body::Bytes>> + Unpin,
) -> Result<String> {
    let mut observed = String::new();
    time::timeout(TIMEOUT, async {
        while let Some(chunk) = stream.next().await {
            observed.push_str(&String::from_utf8_lossy(&chunk?));
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("portal turn stream did not terminate")??;
    Ok(observed)
}

pub(super) async fn check_retry_after_revocation() -> Result<()> {
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    let result = Box::pin(run(&mut fixture)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

async fn run(fixture: &mut QueryGroundingAppFixture) -> Result<()> {
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;

    // The provider stub answers from a routed interface rather than loopback:
    // the runtime rewrites a loopback base URL to the Docker host, while a
    // routed IP is used unchanged by the real gateway.
    let route_probe = std::net::UdpSocket::bind("0.0.0.0:0")?;
    route_probe.connect("192.0.2.1:9")?;
    let host = route_probe.local_addr()?.ip();
    ensure!(!host.is_loopback() && !host.is_unspecified(), "fixture needs a routed IP");
    let listener = TcpListener::bind((host, 0)).await?;
    let base_url = format!("http://{}", listener.local_addr()?);

    seed_counted_document(fixture).await?;
    bind_loopback_agent(fixture, &base_url).await?;
    let reader = mint_reader(fixture).await?;

    let library = catalog_repository::get_library_by_id(
        &fixture.state.persistence.postgres,
        fixture.library_id,
    )
    .await?
    .context("count retry library")?;
    let workspace = catalog_repository::get_workspace_by_id(
        &fixture.state.persistence.postgres,
        fixture.workspace_id,
    )
    .await?
    .context("count retry workspace")?;
    let library_ref = format!("{}/{}", workspace.slug, library.slug);

    let observation = Arc::new(StubObservation::default());
    let stub = Arc::new(RevokingCountStub {
        postgres: fixture.state.persistence.postgres.clone(),
        library_grant: reader.library_grant,
        document_grant: reader.document_grant,
        library_ref,
        observation: Arc::clone(&observation),
    });
    let provider = Router::new().route("/chat/completions", post(respond)).with_state(stub);
    let provider_server = tokio::spawn(async move { axum::serve(listener, provider).await });

    let server = super::transport::TransportServer::start(fixture, TIMEOUT).await?;
    let response = server
        .client
        .post(format!("{}/v1/query/sessions/{}/turns", server.base, fixture.conversation_id))
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .bearer_auth(&reader.plaintext)
        .json(&json!({"contentText": QUESTION}))
        .send()
        .await?;
    ensure!(response.status() == StatusCode::OK, "portal SSE POST failed");
    let execution_id = Uuid::parse_str(
        response
            .headers()
            .get("x-ironrag-query-execution-id")
            .context("portal SSE omitted the execution handle")?
            .to_str()?,
    )?;
    let stream = response.bytes_stream();
    let observed = drain_stream(stream).await?;
    provider_server.abort();

    let seen = observation.seen.lock().expect("fixture observation").clone();
    let failure_code: Option<String> = sqlx::query_scalar(
        "select coalesce(runtime.failure_code, execution.failure_code)
           from query_execution execution
           join runtime_execution runtime on runtime.id = execution.runtime_execution_id
          where execution.id = $1",
    )
    .bind(execution_id)
    .fetch_optional(&fixture.state.persistence.postgres)
    .await?
    .flatten();
    ensure!(
        seen == ["tool_call", "after_count"],
        "the physical retry must be refused before the wire: seen={seen:?} execution={execution_id} failure={failure_code:?} stream={}",
        &observed[..observed.len().min(1200)]
    );
    ensure!(observation.revoked.load(Ordering::SeqCst), "the fixture never revoked document_read");
    ensure!(
        observed.contains("\"type\":\"failed\""),
        "revoked count had no terminal failure: {observed}"
    );
    ensure!(
        !observed.contains("\"type\":\"completed\""),
        "revoked count produced a completed stream: {observed}"
    );

    let pool = &fixture.state.persistence.postgres;
    let (response_turn_id, failure_code, scope_principal_id, scope_digest): (
        Option<Uuid>,
        Option<String>,
        Option<Uuid>,
        Option<String>,
    ) = sqlx::query_as(
        "select execution.response_turn_id,
                coalesce(runtime.failure_code, execution.failure_code),
                execution.count_scope_principal_id,
                execution.count_scope_digest
           from query_execution execution
           join runtime_execution runtime on runtime.id = execution.runtime_execution_id
          where execution.id = $1",
    )
    .bind(execution_id)
    .fetch_one(pool)
    .await?;
    ensure!(response_turn_id.is_none(), "revoked count persisted a terminal answer");
    ensure!(failure_code.is_some(), "the failed turn recorded no failure code");
    ensure!(
        scope_principal_id == Some(reader.principal_id) && scope_digest.is_some(),
        "the counted scope was not bound to the reader before the retry"
    );

    let rows: Vec<(String, String)> = sqlx::query_as(
        "select call_state::text, call_kind from billing_provider_call
          where owning_execution_kind = 'query_execution' and owning_execution_id = $1
          order by started_at, id",
    )
    .bind(execution_id)
    .fetch_all(pool)
    .await?;
    let completed = rows.iter().filter(|(state, _)| state == "completed").count();
    let failed = rows.iter().filter(|(state, _)| state == "failed").count();
    ensure!(
        completed == 1 && failed == 2,
        "expected one answered and two failed query_agent sends, got {rows:?}"
    );
    ensure!(
        rows.iter().all(|(_, kind)| kind == "query_agent"),
        "unexpected provider call kind in the agent retry: {rows:?}"
    );

    println!(
        "physical retry after count revocation observed; execution_id={execution_id} \
         wire_after_count={} durable_sends={completed}+{failed}",
        seen.iter().filter(|entry| **entry == "after_count").count()
    );
    Ok(())
}
