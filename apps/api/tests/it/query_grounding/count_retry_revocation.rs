//! IRG-551 and IRG-548: physical provider retries re-authorize count scope,
//! image publications and reader rights before the body reaches the wire.
//!
//! The portal turns are real: the product runs the selected tool, binds its
//! execution evidence, and sends the following result to a hermetic HTTP
//! provider through the real `UnifiedGateway`. The provider either returns a
//! retryable 503 or answers with the final text; every retry must refuse before
//! the body reaches the loopback when scope, publication or rights changed.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ironrag_contracts::assistant::{
    AssistantAnswerDisposition, AssistantExecutionDetail, AssistantVerificationState,
};
use serde_json::{Value, json};
use tokio::time;
use uuid::Uuid;

use ironrag_backend::{
    app::seed_clean_v1_ai_catalog,
    domains::{
        ai::{AiBindingPurpose, ModelPricing},
        query::SemanticRerankMode,
    },
    infra::repositories::{ai_repository, catalog_repository, iam_repository},
    interfaces::http::auth::hash_token,
    services::query::llm_context_debug::load_snapshot,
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
const IMAGE_QUESTION: &str = "What does the lantern image show?";
const IMAGE_CONTENT: &str = "The lantern diagram labels the brightness switch.";
const IMAGE_CAPTION: &str = "Grounding Detail Revision";
const IMAGE_TOOL: &str = "view_document_image";
const IMAGE_FINAL_ANSWER: &str = "The diagram shows a green lamp.";
const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scenario {
    CountRevocation,
    ImageSuccess,
    ImagePublicationChange,
    ImageRevocation,
    ImageHeadLockConflict,
}

impl Scenario {
    fn is_image(self) -> bool {
        !matches!(self, Self::CountRevocation)
    }

    fn expects_failure(self) -> bool {
        !matches!(self, Self::ImageSuccess)
    }

    fn checks_image_wire(self) -> bool {
        matches!(self, Self::ImageSuccess | Self::ImagePublicationChange | Self::ImageRevocation)
    }

    fn expected_seen(self) -> &'static [&'static str] {
        match self {
            Self::CountRevocation => &["tool_call", "after_count"],
            Self::ImageHeadLockConflict => &["image_tool_call"],
            Self::ImageSuccess | Self::ImagePublicationChange | Self::ImageRevocation => {
                &["image_tool_call", "after_image"]
            }
        }
    }

    fn expected_sends(self) -> &'static [&'static str] {
        match self {
            Self::CountRevocation | Self::ImagePublicationChange | Self::ImageRevocation => {
                &["completed", "failed", "failed"]
            }
            Self::ImageHeadLockConflict => &["completed", "failed"],
            Self::ImageSuccess => &["completed", "completed"],
        }
    }
}

#[derive(Default)]
struct StubObservation {
    seen: Mutex<Vec<&'static str>>,
    revoked: AtomicBool,
    messages: Mutex<Option<Vec<Value>>>,
}

struct ScenarioStub {
    postgres: sqlx::PgPool,
    library_grant: Uuid,
    document_grant: Uuid,
    library_ref: String,
    document_id: Uuid,
    chunk_id: Uuid,
    case: Scenario,
    observation: Arc<StubObservation>,
}

fn tool_call_response(
    case: Scenario,
    library_ref: &str,
    document_id: Uuid,
    chunk_id: Uuid,
) -> Value {
    let (response_id, tool_call_id, tool_name, arguments) = if case.is_image() {
        (
            "synthetic-image-tool",
            "physical-image-view",
            IMAGE_TOOL,
            json!({"documentId": document_id, "chunkId": chunk_id}),
        )
    } else {
        (
            "synthetic-count-retry",
            "physical-retry-count",
            COUNT_TOOL,
            json!({"library": library_ref, "word": COUNT_WORD}),
        )
    };
    json!({
        "id": response_id,
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": tool_call_id,
                    "type": "function",
                    "function": {
                        "name": tool_name,
                        "arguments": arguments.to_string(),
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 12, "completion_tokens": 6, "total_tokens": 18}
    })
}

fn image_final_response() -> Value {
    json!({
        "id": "synthetic-image-final",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": IMAGE_FINAL_ANSWER,
            },
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 17, "completion_tokens": 5, "total_tokens": 22}
    })
}

async fn respond(
    State(stub): State<Arc<ScenarioStub>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let tool_name = if stub.case.is_image() { IMAGE_TOOL } else { COUNT_TOOL };
    if messages.iter().any(|message| message["role"] == "tool" && message["name"] == tool_name) {
        stub.observation.seen.lock().expect("fixture observation").push(if stub.case.is_image() {
            "after_image"
        } else {
            "after_count"
        });
        if stub.case.is_image() {
            *stub.observation.messages.lock().expect("fixture observation") = Some(messages);
        }
        match stub.case {
            Scenario::CountRevocation | Scenario::ImageRevocation => {
                let mut revoked = false;
                for grant in [stub.library_grant, stub.document_grant] {
                    match iam_repository::delete_grant(&stub.postgres, grant).await {
                        Ok(Some(_)) => revoked = true,
                        Ok(None) => {}
                        Err(_) => {
                            return (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(
                                    json!({"error": {"message": "fixture grant revocation failed"}}),
                                ),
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
            Scenario::ImagePublicationChange => {
                let changed = sqlx::query(
                    "update content_document_head set readable_revision_id = null where document_id = $1",
                )
                .bind(stub.document_id)
                .execute(&stub.postgres)
                .await;
                if changed.is_err() {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": {"message": "fixture publication change failed"}})),
                    );
                }
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(
                        json!({"error": {"message": "synthetic retry after image publication change"}}),
                    ),
                );
            }
            Scenario::ImageSuccess => return (StatusCode::OK, Json(image_final_response())),
            Scenario::ImageHeadLockConflict => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(
                        json!({"error": {"message": "fixture lock scenario received an image wire request"}}),
                    ),
                );
            }
        }
    }
    if stub.case.is_image() {
        if !body["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == IMAGE_TOOL))
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(
                    json!({"error": {"message": "fixture expected the view_document_image tool"}}),
                ),
            );
        }
    } else if !body["tools"].as_array().is_some_and(|tools| !tools.is_empty()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {"message": "fixture expected a tool-use request"}})),
        );
    }
    stub.observation.seen.lock().expect("fixture observation").push(if stub.case.is_image() {
        "image_tool_call"
    } else {
        "tool_call"
    });
    (
        StatusCode::OK,
        Json(tool_call_response(stub.case, &stub.library_ref, stub.document_id, stub.chunk_id)),
    )
}

/// Bind one local agent model and a library-level `agent` binding. The
/// provider is the seeded credential-free OpenAI-compatible runtime, so the base
/// URL is allowed to be private and no key is required.
async fn bind_local_agent(fixture: &QueryGroundingAppFixture, base_url: &str) -> Result<()> {
    bind_local_agent_model(
        fixture,
        base_url,
        "physical-retry-agent",
        json!({"modalities": ["text"]}),
        &[AiBindingPurpose::Agent.as_str()],
    )
    .await
}

async fn bind_local_agent_model(
    fixture: &QueryGroundingAppFixture,
    base_url: &str,
    model_name: &str,
    metadata_json: Value,
    allowed_binding_purposes: &[&str],
) -> Result<()> {
    let pool = &fixture.state.persistence.postgres;
    seed_clean_v1_ai_catalog(pool).await?;
    let provider = ai_repository::list_provider_catalog(pool)
        .await?
        .into_iter()
        .find(|row| row.provider_kind == "ollama")
        .context("seeded ollama provider")?;
    let purposes: Vec<String> =
        allowed_binding_purposes.iter().map(|purpose| (*purpose).to_string()).collect();
    let model = ai_repository::create_model_catalog(
        pool,
        ai_repository::NewModelCatalog {
            provider_catalog_id: provider.id,
            model_name,
            context_window: Some(8192),
            max_output_tokens: None,
            lifecycle_state: "active",
            metadata_json,
            pricing: Some(&ModelPricing {
                currency_code: "USD".to_string(),
                input_price_per_1m: rust_decimal::Decimal::ZERO,
                cached_input_price_per_1m: Some(rust_decimal::Decimal::ZERO),
                cache_write_input_price_per_1m: None,
                output_price_per_1m: rust_decimal::Decimal::ZERO,
                long_context: None,
            }),
            allowed_binding_purposes: &purposes,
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

struct SeededToolDocument {
    document_id: Uuid,
    revision_id: Uuid,
    chunk_id: Uuid,
}

async fn seed_tool_document(
    fixture: &QueryGroundingAppFixture,
    content: &str,
) -> Result<SeededToolDocument> {
    let (document_id, revision_id) = (Uuid::now_v7(), Uuid::now_v7());
    let chunk_id = Uuid::now_v7();
    let block = sample_structured_block_row(StructuredBlockRowSeed {
        workspace_id: fixture.workspace_id,
        library_id: fixture.library_id,
        document_id,
        revision_id,
        ordinal: 0,
        block_kind: "paragraph",
        text: content,
        heading_trail: Vec::new(),
        section_path: Vec::new(),
    });
    let seed = AuthoritativeEvidenceSeed {
        query_text: content,
        verification_state: "unverified",
        verification_warnings: json!([]),
        chunk_ids: vec![chunk_id],
        entity_ids: Vec::new(),
        relation_ids: Vec::new(),
        structured_blocks: vec![block],
        technical_facts: Vec::new(),
    };
    let revision_document_ids = fixture
        .seed_authoritative_document_revisions(&seed, ironrag_contracts::Timestamp::now(), 1)
        .await?;
    // `resolve_query_readable_content_coverage` only admits a library whose
    // current revision has a ready chunk and a prepared structured artifact.
    // A document and revision alone leave `has_readable_content` false.
    fixture.seed_authoritative_chunks(&seed, &revision_document_ids).await?;
    Ok(SeededToolDocument { document_id, revision_id, chunk_id })
}

fn contains_image_payload(text: &str, encoded: &str) -> bool {
    text.contains("data:image/")
        || text.contains("base64,")
        || text.contains(encoded)
        || text.contains(IMAGE_CAPTION)
        || text.contains(IMAGE_CONTENT)
}

fn assert_image_wire(messages: &[Value], expected_projection: &Value, encoded: &str) -> Result<()> {
    let tool = messages
        .iter()
        .find(|message| message["role"] == "tool" && message["name"] == IMAGE_TOOL)
        .context("wire has no image tool result")?;
    let tool_content = tool["content"].as_str().context("wire image tool result is not text")?;
    let parsed: Value =
        serde_json::from_str(tool_content).context("wire image tool result is not JSON")?;
    ensure!(
        parsed.get("structuredContent") == Some(expected_projection),
        "wire image metadata differs from the published revision"
    );
    ensure!(
        parsed.get("imageUrl").is_none() && parsed.get("data").is_none(),
        "wire image result carries inline image fields"
    );
    let mut sanitized = messages.to_vec();
    let mut attachments = Vec::new();
    for message in &mut sanitized {
        let Some(parts) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        let mut kept = Vec::with_capacity(parts.len());
        for part in parts.drain(..) {
            if part["type"] == "image_url" {
                if let Some(url) = part["image_url"]["url"].as_str() {
                    attachments.push(url.to_string());
                }
            } else {
                kept.push(part);
            }
        }
        *parts = kept;
    }
    ensure!(attachments.len() == 1, "wire image attachment count differs: {}", attachments.len());
    ensure!(
        attachments[0] == format!("data:image/png;base64,{encoded}"),
        "wire image bytes differ from the published original"
    );
    let text = serde_json::to_string(&sanitized)?;
    ensure!(
        !contains_image_payload(&text, encoded),
        "wire text leaked image bytes, caption or OCR"
    );
    Ok(())
}

pub(super) async fn check_retry_after_revocation() -> Result<()> {
    run_scenario(Scenario::CountRevocation).await
}

pub(super) async fn check_image_attachment_wire() -> Result<()> {
    run_scenario(Scenario::ImageSuccess).await?;
    run_scenario(Scenario::ImagePublicationChange).await?;
    run_scenario(Scenario::ImageRevocation).await?;
    run_scenario(Scenario::ImageHeadLockConflict).await
}

async fn run_scenario(case: Scenario) -> Result<()> {
    let (mut fixture, _storage, png) = if case.is_image() {
        let (fixture, storage, png) =
            Box::pin(QueryGroundingAppFixture::create_with_filesystem_image()).await?;
        (fixture, Some(storage), Some(png))
    } else {
        (Box::pin(QueryGroundingAppFixture::create()).await?, None, None)
    };
    let result = Box::pin(run_scenario_inner(&mut fixture, case, png.as_deref())).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

async fn run_scenario_inner(
    fixture: &mut QueryGroundingAppFixture,
    case: Scenario,
    png: Option<&[u8]>,
) -> Result<()> {
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    let (listener, base_url) = crate::provider_listener::bind().await?;
    let source =
        seed_tool_document(fixture, if case.is_image() { IMAGE_CONTENT } else { CONTENT }).await?;
    let pool = &fixture.state.persistence.postgres;
    if case.is_image() {
        bind_local_agent_model(
            fixture,
            &base_url,
            "image-retry-agent",
            json!({"modalities": ["text", "image"]}),
            &[AiBindingPurpose::Agent.as_str(), AiBindingPurpose::ExtractText.as_str()],
        )
        .await?;
    } else {
        bind_local_agent(fixture, &base_url).await?;
    }
    let reader = mint_reader(fixture).await?;
    let library = catalog_repository::get_library_by_id(pool, fixture.library_id)
        .await?
        .context("retry fixture library")?;
    let workspace = catalog_repository::get_workspace_by_id(pool, fixture.workspace_id)
        .await?
        .context("retry fixture workspace")?;
    let library_ref = format!("{}/{}", workspace.slug, library.slug);
    let encoded = png.map(|bytes| STANDARD.encode(bytes));
    let expected_projection = png.map(|bytes| {
        json!({
            "documentId": source.document_id,
            "revisionId": source.revision_id,
            "workspaceId": fixture.workspace_id,
            "libraryId": fixture.library_id,
            "chunkId": source.chunk_id,
            "mediaType": "image/png",
            "byteSize": bytes.len(),
        })
    });
    let observation = Arc::new(StubObservation::default());
    let stub = Arc::new(ScenarioStub {
        postgres: pool.clone(),
        library_grant: reader.library_grant,
        document_grant: reader.document_grant,
        library_ref,
        document_id: source.document_id,
        chunk_id: source.chunk_id,
        case,
        observation: Arc::clone(&observation),
    });
    let provider = Router::new().route("/chat/completions", post(respond)).with_state(stub);
    let provider_server = tokio::spawn(async move { axum::serve(listener, provider).await });
    let server = super::transport::TransportServer::start(fixture, TIMEOUT).await?;
    let mut conflicting_writer = if case == Scenario::ImageHeadLockConflict {
        let mut tx = pool.begin().await?;
        sqlx::query(
            "select document_id from content_document_head where document_id = $1 for update",
        )
        .bind(source.document_id)
        .fetch_one(&mut *tx)
        .await?;
        Some(tx)
    } else {
        None
    };
    let response = server
        .client
        .post(format!("{}/v1/query/sessions/{}/turns", server.base, fixture.conversation_id))
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .bearer_auth(&reader.plaintext)
        .json(&json!({"contentText": if case.is_image() { IMAGE_QUESTION } else { QUESTION }}))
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
    let bytes = time::timeout(TIMEOUT, response.bytes())
        .await
        .context("portal turn stream did not terminate")??;
    provider_server.abort();
    let observed = super::repair::observe_portal_stream(&bytes)?;
    if case == Scenario::ImageHeadLockConflict {
        let readable: Option<Uuid> = sqlx::query_scalar(
            "select readable_revision_id from content_document_head where document_id = $1",
        )
        .bind(source.document_id)
        .fetch_one(pool)
        .await?;
        ensure!(
            readable == Some(source.revision_id),
            "locked publication snapshot must stay readable"
        );
    }
    if let Some(tx) = conflicting_writer.take() {
        tx.rollback().await?;
    }

    let seen = observation.seen.lock().expect("fixture observation").clone();
    ensure!(seen.as_slice() == case.expected_seen(), "unexpected provider requests: {seen:?}");
    if case.is_image() {
        let protected_documents: Value =
            sqlx::query_scalar("select protected_documents from query_execution where id = $1")
                .bind(execution_id)
                .fetch_one(pool)
                .await?;
        ensure!(
            protected_documents == json!([[source.document_id, source.revision_id]]),
            "protected documents differ from the single image revision binding"
        );
    }
    if case.checks_image_wire() {
        let messages = observation
            .messages
            .lock()
            .expect("fixture observation")
            .clone()
            .context("image wire messages missing")?;
        assert_image_wire(
            &messages,
            expected_projection.as_ref().context("image scenario without projection")?,
            encoded.as_deref().context("image scenario without bytes")?,
        )?;
    }
    if case.expects_failure() {
        ensure!(observed.failure.is_some(), "expected a terminal failure event");
        ensure!(observed.completion.is_none(), "unexpected completion after refused send");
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
        ensure!(
            response_turn_id.is_none() && failure_code.is_some(),
            "refused retry persisted an answer or recorded no failure"
        );
        match case {
            Scenario::CountRevocation => {
                ensure!(
                    observation.revoked.load(Ordering::SeqCst),
                    "the fixture never revoked document_read"
                );
                ensure!(
                    scope_principal_id == Some(reader.principal_id) && scope_digest.is_some(),
                    "the counted scope was not bound to the reader before the retry"
                );
            }
            Scenario::ImagePublicationChange => {
                let readable: Option<Uuid> = sqlx::query_scalar(
                    "select readable_revision_id from content_document_head where document_id = $1",
                )
                .bind(source.document_id)
                .fetch_one(pool)
                .await?;
                ensure!(readable.is_none(), "fixture did not change publication before retry");
            }
            Scenario::ImageRevocation => {
                ensure!(
                    observation.revoked.load(Ordering::SeqCst),
                    "fixture did not revoke reader rights before retry"
                );
            }
            Scenario::ImageHeadLockConflict => {
                let current: bool = sqlx::query_scalar(
                    "select query_documents_current(workspace_id, library_id, protected_documents)
                     from query_execution where id = $1",
                )
                .bind(execution_id)
                .fetch_one(pool)
                .await?;
                ensure!(current, "image publication must stay current after releasing the lock");
                let grants: i64 = sqlx::query_scalar(
                    "select count(*) from iam_grant
                     where principal_id = $1
                       and permission_kind in ('document_read', 'library_read')",
                )
                .bind(reader.principal_id)
                .fetch_one(pool)
                .await?;
                ensure!(grants == 2, "reader rights must stay unchanged in the lock scenario");
            }
            Scenario::ImageSuccess => {}
        }
    }
    let sends: Vec<(Uuid, String, String)> = sqlx::query_as(
        "select id, call_state::text, call_kind from billing_provider_call
         where owning_execution_kind = 'query_execution' and owning_execution_id = $1
         order by started_at, id",
    )
    .bind(execution_id)
    .fetch_all(pool)
    .await?;
    assert_eq!(sends.len(), case.expected_sends().len(), "{case:?} physical sends");
    for (index, (id, state, kind)) in sends.iter().enumerate() {
        assert_eq!(kind, "query_agent", "{case:?} send {index}");
        assert_eq!(state, case.expected_sends()[index], "{case:?} send {index}");
        let usage: Vec<(String, rust_decimal::Decimal)> = sqlx::query_as(
            "select usage_kind, quantity from billing_usage where provider_call_id = $1
             order by usage_kind",
        )
        .bind(id)
        .fetch_all(pool)
        .await?;
        let expected: Vec<(String, rust_decimal::Decimal)> = if state == "completed" {
            let (prompt, completion) = if index == 0 { (12, 6) } else { (17, 5) };
            vec![
                ("completion_tokens".into(), completion.into()),
                ("prompt_tokens".into(), prompt.into()),
            ]
        } else {
            Vec::new()
        };
        assert_eq!(usage, expected, "{case:?} send {index} usage");
    }
    if case.expects_failure() {
        return Ok(());
    }
    ensure!(observed.failure.is_none(), "image turn failed");
    let completion = observed.completion.context("image turn did not complete")?;
    let detail: AssistantExecutionDetail = serde_json::from_value(completion["detail"].clone())?;
    assert_eq!(detail.execution.id, execution_id);
    assert_eq!(detail.answer_disposition, AssistantAnswerDisposition::NonTerminal);
    assert_ne!(detail.verification_state, AssistantVerificationState::Verified);
    ensure!(
        detail.chunk_references.is_empty()
            && detail.prepared_segment_references.is_empty()
            && detail.document_window_references.is_empty()
            && detail.technical_fact_references.is_empty()
            && detail.entity_references.is_empty()
            && detail.relation_references.is_empty(),
        "image metadata must not become text or graph evidence"
    );
    let snapshot =
        load_snapshot(pool, execution_id).await?.context("image debug snapshot missing")?;
    let snapshot_json = serde_json::to_string(&snapshot)?;
    let encoded = encoded.as_deref().context("image scenario without bytes")?;
    ensure!(
        !contains_image_payload(&snapshot_json, encoded),
        "persisted debug leaked image bytes, caption or OCR"
    );
    let tool_calls: Vec<&str> = snapshot
        .iterations
        .iter()
        .flat_map(|iteration| iteration.response_tool_calls.iter().map(|call| call.name.as_str()))
        .collect();
    ensure!(tool_calls == vec![IMAGE_TOOL], "unexpected tools in image turn: {tool_calls:?}");
    let next_tool_message = snapshot
        .iterations
        .iter()
        .find_map(|iteration| {
            iteration.request_messages.iter().find_map(|message| {
                (message.role == "tool" && message.name.as_deref() == Some(IMAGE_TOOL))
                    .then_some(message)
            })
        })
        .context("second model request did not see the image tool result")?;
    let content = next_tool_message.content.as_deref().context("image tool message had no text")?;
    ensure!(
        !contains_image_payload(content, encoded),
        "model saw image bytes, caption or OCR as text"
    );
    let parsed: Value = serde_json::from_str(content)?;
    ensure!(
        parsed.get("structuredContent")
            == Some(expected_projection.as_ref().context("image scenario without projection")?),
        "model saw unexpected image projection"
    );
    ensure!(
        parsed.get("imageUrl").is_none() && parsed.get("data").is_none(),
        "model saw forbidden image fields"
    );
    Ok(())
}
