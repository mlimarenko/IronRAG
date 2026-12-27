//! Real `/v1/mcp` guarded-repair contract (IRG-439).
//!
//! Drives `initialize` plus authenticated `tools/call` through the actual MCP
//! router, with the financial repair offer issued by the product handler. The
//! provider responses and request envelopes are synthetic, not a proof of
//! real-provider compatibility. Sends use the product transport to loopback. The active
//! `RequiredFinancialScope` is bound to the caller identity that the server
//! publishes for this exact MCP session (`get_caller_context`).

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use ::time::SignedDuration;
use anyhow::{Context, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use axum::{
    Router,
    http::{StatusCode, header},
};
use futures::StreamExt;
use ironrag_contracts::assistant::AssistantExecutionDetail;
use serde_json::{Value, json};
use tokio::{sync::Notify, time};
use uuid::Uuid;

use ironrag_backend::{
    app::seed_clean_v1_ai_catalog,
    domains::{ai::AiBindingPurpose, query::SemanticRerankMode},
    infra::{
        knowledge_rows::{KNOWLEDGE_CHUNK_VECTOR_KIND, KnowledgeChunkVectorRow},
        repositories::{
            ai_repository::{
                self, AdmittedCaller, CALLER_BINDING_FORMAT_VERSION, CallerBinding,
                FinancialAdmission, FinancialAdmissionState, FinancialModelAllowance,
                FinancialRequestEnvelope, RequiredFinancialScope,
            },
            catalog_repository,
            content_chunk_repository::{NewContentChunkProjection, replace_chunks_with_projection},
            content_document_repository, iam_repository,
        },
    },
    integrations::{
        llm::{
            ChatCompletionStatus, ChatRequest, ChatResponse, ChatToolCall, EmbeddingBatchRequest,
            EmbeddingBatchResponse, EmbeddingRequest, EmbeddingResponse, LlmGateway,
            ToolUseRequest, ToolUseResponse, VisionRequest, VisionResponse,
        },
        provider_admission::FinancialDispatchAdmission,
    },
    interfaces::http::{auth::hash_token, mcp},
    shared::{
        auth_tokens::mint_plaintext_api_token,
        cancellation::AbortOnDrop,
        provider_http::{
            ProviderSurface, send_provider_http_request, test_runtime_binding_authority,
        },
        provider_send::{current_send_attribution, current_send_id},
        secret_encryption::SecretPurpose,
    },
};

use super::{
    AuthoritativeEvidenceSeed, QueryGroundingAppFixture, StructuredBlockRowSeed,
    sample_structured_block_row,
};
use crate::{
    iam_token_support::mint_api_token,
    mcp_tool_call_support::{initialize_session, post_session_json, terminate_session},
};

const QUESTION: &str = "How do I configure the lantern brightness?";
const FIRST_ANSWER: &str = "1. Open the lantern settings.";
const SECOND_ANSWER: &str = "1. Open the lantern settings.\n2. Set brightness to medium.";
const CONTENT: &str =
    "Lantern brightness is configurable. Open the lantern settings. Set brightness to medium.";
const EMBEDDING: [f32; 3] = [1.0, 0.0, 0.0];
const TOP_K: u64 = 5;
const REPAIR_TOP_K: u64 = 24;
const MCP_PATH: &str = "/v1/mcp";
const REPAIR_META_KEY: &str = "piping.space/grounded-repair";
const OFFER_MARKER: &str = "mcp_repair_offered";
const CONSUMED_MARKER: &str = "mcp_repair_consumed";
const PORTAL_COUNT_WORD: &str = "lantern";
const PORTAL_COUNT_RESULT_TEXT: &str = "Exact count unavailable";
const PORTAL_FINAL_ANSWER: &str = "Synthetic portal answer that must not be streamed.";

#[derive(Clone, Default)]
struct AdmissionLog(Arc<Mutex<Vec<u8>>>);

impl Write for AdmissionLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("admission log").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for AdmissionLog {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

pub(super) async fn check_single_waiter_timeout() -> Result<()> {
    let log = AdmissionLog::default();
    let subscriber =
        tracing_subscriber::fmt().with_ansi(false).without_time().with_writer(log.clone()).finish();
    // Install before any request spans exist, and keep it through fixture cleanup.
    // The MCP handler spawns tasks on this test's single-threaded runtime.
    let _capture = tracing::subscriber::set_default(subscriber);
    let mut fixture = QueryGroundingAppFixture::create_with_settings(|settings| {
        settings.query_turn_max_concurrent = 1;
        settings.query_turn_admission_queue = 1;
        settings.query_turn_admission_timeout_ms = 500;
    })
    .await?;
    let result = Box::pin(observe_single_waiter(&mut fixture, &log)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

async fn observe_single_waiter(
    fixture: &mut QueryGroundingAppFixture,
    log: &AdmissionLog,
) -> Result<()> {
    let timeout = Duration::from_secs(30);
    let (_provider, gateway, gate) = start_gated_loopback(fixture).await?;
    let (profile_key, provider_id) = bind_provider(fixture).await?;
    seed_search(fixture, profile_key).await?;
    *gateway.provider_id.write().map_err(|_| anyhow!("provider lock poisoned"))? =
        Some(provider_id);
    let owner = mint_api_token(
        &fixture.state.persistence.postgres,
        Some(fixture.workspace_id),
        "workspace",
        "Synthetic admission reader",
        &["query_run", "query_read", "library_read", "document_read"],
    )
    .await?;
    let router = Router::new().nest("/v1", mcp::router()).with_state(fixture.state.clone());
    let session =
        initialize_session(router.clone(), MCP_PATH, &owner.plaintext, "queue-init").await?;
    let first = ground(
        router.clone(),
        &owner.plaintext,
        &session.id,
        "queue-first",
        QUESTION,
        TOP_K,
        0,
        None,
        None,
    );
    tokio::pin!(first);
    tokio::time::timeout(timeout, async {
        tokio::select! {
            _ = gate.arrived.notified() => Ok(()),
            _ = &mut first => bail!("first request completed before provider barrier"),
        }
    })
    .await
    .context("first provider request did not reach loopback")??;
    let held_owner = gate
        .owners
        .lock()
        .map_err(|_| anyhow!("fixture gate poisoned"))?
        .first()
        .context("missing held POST")?
        .0;
    let waiter_queries =
        ["How can I set the lantern brightness?", "Where can I adjust the lantern brightness?"];
    let first_wait = observe_queued_timeout(
        log,
        ground(
            router.clone(),
            &owner.plaintext,
            &session.id,
            "queue-first-waiter",
            waiter_queries[0],
            TOP_K,
            0,
            None,
            None,
        ),
    )
    .await?;
    // The permit is still held. A second queued timeout, rather than queue_full,
    // shows the first waiter released the only waiting slot.
    let next_wait = observe_queued_timeout(
        log,
        ground(
            router.clone(),
            &owner.plaintext,
            &session.id,
            "queue-next-waiter",
            waiter_queries[1],
            TOP_K,
            0,
            None,
            None,
        ),
    )
    .await?;
    // Compilation and planning can send concurrently inside the admitted turn.
    // Only its owner may appear on the wire or in the ledger before release.
    let waiting_dispatches = observed_posts(&gate)?;
    let waiting_ledger = ordinary_calls(fixture).await?;
    ensure!(
        waiting_dispatches.len() == 1 && waiting_dispatches.contains_key(&held_owner),
        "unadmitted execution reached loopback during the wait"
    );
    ensure!(
        waiting_ledger.len() == 1 && waiting_ledger.contains_key(&held_owner),
        "unadmitted execution wrote a provider row during the wait"
    );
    gate.release.notify_one();
    let first_reply = tokio::time::timeout(timeout, &mut first)
        .await
        .context("first request did not finish")??;
    let first_result = success(&first_reply)?;
    ensure!(first_result["lifecycleState"] == "completed", "first request did not complete");
    ensure!(uuid_from(&first_result["executionId"])? == held_owner, "held POST owner mismatch");
    let first_dispatches = observed_posts(&gate)?;
    ensure!(
        first_dispatches.len() == 1 && first_dispatches == ordinary_calls(fixture).await?,
        "first request physical POST and durable owner counts differ"
    );
    let cold_reply = tokio::time::timeout(
        timeout,
        ground(
            router,
            &owner.plaintext,
            &session.id,
            "queue-cold",
            "What steps configure the lantern brightness?",
            TOP_K,
            0,
            None,
            None,
        ),
    )
    .await
    .context("cold request did not finish")??;
    let cold_result = success(&cold_reply)?;
    ensure!(cold_result["lifecycleState"] == "completed", "cold request did not complete");
    let cold_owner = uuid_from(&cold_result["executionId"])?;
    ensure!(cold_owner != held_owner, "cold request replayed the first execution");
    let all_dispatches = observed_posts(&gate)?;
    let cold_posts = all_dispatches.get(&cold_owner).copied().context("no cold POST")?;
    ensure!(
        all_dispatches.len() == 2
            && all_dispatches.get(&held_owner) == first_dispatches.get(&held_owner),
        "unexpected physical dispatch or post-completion replay"
    );
    ensure!(all_dispatches == ordinary_calls(fixture).await?, "final POST/ledger owner mismatch");
    let refused_executions: i64 =
        sqlx::query_scalar("select count(*) from query_execution where query_text = any($1)")
            .bind(&waiter_queries[..])
            .fetch_one(&fixture.state.persistence.postgres)
            .await?;
    ensure!(refused_executions == 0, "a timed-out waiter created an execution");
    let (refused_usage, refused_charges): (i64, i64) = sqlx::query_as(
        "with outside as (
             select u.id from billing_usage u
             join billing_provider_call p on p.id = u.provider_call_id
             where p.owning_execution_id <> all($1)
         )
         select (select count(*) from outside),
                (select count(*) from billing_charge c join outside o on o.id = c.usage_id)",
    )
    .bind(&[held_owner, cold_owner][..])
    .fetch_one(&fixture.state.persistence.postgres)
    .await?;
    ensure!((refused_usage, refused_charges) == (0, 0), "unadmitted usage or charge");
    println!(
        "single_waiter wait_ms=[{},{}] held_owner_posts={} first_posts={} cold_posts={cold_posts} refused_executions={refused_executions} refused_posts=0 refused_provider_rows=0 refused_usage={refused_usage} refused_charges={refused_charges}",
        first_wait.as_millis(),
        next_wait.as_millis(),
        waiting_dispatches[&held_owner],
        first_dispatches[&held_owner],
    );
    Ok(())
}

async fn observe_queued_timeout(
    log: &AdmissionLog,
    waiter: impl std::future::Future<Output = Result<Value>>,
) -> Result<Duration> {
    log.0.lock().map_err(|_| anyhow!("admission log poisoned"))?.clear();
    let started = tokio::time::Instant::now();
    let reply = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .context("waiting request did not complete")??;
    let elapsed = started.elapsed();
    ensure!(
        reply["result"]["structuredContent"]["errorKind"] == "query_execution_failed",
        "waiting request did not return the MCP-safe query failure"
    );
    let log =
        String::from_utf8(log.0.lock().map_err(|_| anyhow!("admission log poisoned"))?.clone())?;
    ensure!(
        log.contains("error_kind=\"query_admission_rejected\""),
        "missing internal admission refusal"
    );
    ensure!(
        log.lines().any(|line| line.contains("stage=\"query.admission.completed\"")
            && line.contains("outcome=\"timeout\"")
            && line.contains("queued=true")),
        "missing queued admission timeout"
    );
    ensure!(elapsed >= Duration::from_millis(450), "waiter rejected before its admission timeout");
    Ok(elapsed)
}

fn observed_posts(gate: &DispatchGate) -> Result<BTreeMap<Uuid, i64>> {
    let owners = gate.owners.lock().map_err(|_| anyhow!("fixture gate poisoned"))?;
    let mut counts = BTreeMap::new();
    for &(owner, _) in owners.iter() {
        *counts.entry(owner).or_default() += 1;
    }
    Ok(counts)
}

async fn ordinary_calls(fixture: &QueryGroundingAppFixture) -> Result<BTreeMap<Uuid, i64>> {
    Ok(sqlx::query_as::<_, (Uuid, i64)>(
        "select owning_execution_id, count(*) from billing_provider_call group by owning_execution_id",
    )
    .fetch_all(&fixture.state.persistence.postgres)
    .await?.into_iter().collect())
}

struct GuardGateway {
    primary_child: Mutex<Option<Uuid>>,
    fail_answers: AtomicBool,
    chat_calls: AtomicUsize,
    embedding_calls: AtomicUsize,
    posts: Arc<AtomicUsize>,
    base_url: String,
    provider_id: RwLock<Option<Uuid>>,
    admission: RwLock<Arc<FinancialDispatchAdmission>>,
    client: reqwest::Client,
    dispatch_gate: Option<Arc<DispatchGate>>,
}

#[derive(Default)]
struct DispatchGate {
    owners: Mutex<Vec<(Uuid, Uuid)>>,
    replies: Mutex<Vec<(Uuid, Uuid, Uuid)>>,
    arrived: Notify,
    release: Notify,
}

impl GuardGateway {
    async fn send(&self, embedding: bool) -> Result<()> {
        let (model, path, surface, body) = if embedding {
            (
                "guard-embedding",
                "/v1/embeddings",
                ProviderSurface::Embeddings,
                json!({"model":"guard-embedding", "input":["synthetic"]}),
            )
        } else {
            (
                "guard-chat",
                "/v1/chat/completions",
                ProviderSurface::Chat,
                json!({"model":"guard-chat", "messages":[{"role":"user","content":"synthetic"}],
                    "service_tier":"default", "n":1, "max_completion_tokens":16}),
            )
        };
        let provider_id = self
            .provider_id
            .read()
            .map_err(|_| anyhow!("provider lock poisoned"))?
            .context("fixture provider not configured")?;
        let admission =
            self.admission.read().map_err(|_| anyhow!("admission lock poisoned"))?.clone();
        let context = test_runtime_binding_authority("openai", provider_id, model, &self.base_url)
            .attest(surface, None);
        let mut request = self.client.post(format!("{}{path}", self.base_url)).json(&body);
        let marker = self.dispatch_gate.as_ref().map(|_| Uuid::now_v7());
        if let Some(marker) = marker {
            let attribution = current_send_attribution().context("missing send attribution")?;
            request = request
                .header("x-fixture-owner", attribution.owning_execution_id.to_string())
                .header("x-fixture-send", marker.to_string());
        }
        let send =
            send_provider_http_request(request, &context, admission.as_ref(), "synthetic_fixture")
                .await?;
        let (response, mut permit) = send.into_parts();
        ensure!(response.status().is_success(), "loopback provider failed");
        if let Some(gate) = &self.dispatch_gate {
            response.bytes().await?;
            let owner = current_send_attribution()
                .context("missing reply attribution")?
                .owning_execution_id;
            let row = current_send_id().context("missing admitted reply row")?;
            gate.replies.lock().map_err(|_| anyhow!("fixture reply lock poisoned"))?.push((
                owner,
                row,
                marker.context("missing fixture marker")?,
            ));
        }
        permit.complete_send();
        Ok(())
    }

    fn answer(&self) -> Result<&'static str> {
        if self.fail_answers.load(Ordering::SeqCst) {
            bail!("synthetic transient provider failure");
        }
        let call =
            current_send_attribution().context("fixture answer without execution attribution")?;
        if call.call_kind == "query_agent" {
            return Ok(if self.dispatch_gate.is_some() { SECOND_ANSWER } else { "" });
        }
        ensure!(
            matches!(
                call.call_kind.as_str(),
                "query_answer"
                    | "query_answer_literal_revision"
                    | "query_answer_inventory_revision"
            ),
            "unexpected fixture answer call kind: {}",
            call.call_kind
        );
        if self.dispatch_gate.is_some() {
            return Ok(SECOND_ANSWER);
        }
        let mut primary =
            self.primary_child.lock().map_err(|_| anyhow!("fixture answer state poisoned"))?;
        let first = *primary.get_or_insert(call.owning_execution_id) == call.owning_execution_id;
        Ok(if first { FIRST_ANSWER } else { SECOND_ANSWER })
    }

    fn reset_primary(&self) {
        if let Ok(mut primary) = self.primary_child.lock() {
            *primary = None;
        }
    }

    fn calls(&self) -> (usize, usize) {
        (self.chat_calls.load(Ordering::SeqCst), self.embedding_calls.load(Ordering::SeqCst))
    }
}

#[async_trait]
impl LlmGateway for GuardGateway {
    async fn generate(&self, mut request: ChatRequest) -> Result<ChatResponse> {
        self.chat_calls.fetch_add(1, Ordering::SeqCst);
        self.send(false).await?;
        let schema = request
            .response_format
            .as_ref()
            .and_then(|format| format.pointer("/json_schema/name").and_then(Value::as_str));
        let output_text = match schema {
            Some("query_ir") => json!({
                "act": "configure_how",
                "scope": "single_document",
                "language": "en",
                "target_types": ["procedure"],
                "retrieval_query": "configure lantern brightness",
                "confidence": 0.9
            })
            .to_string(),
            Some("semantic_verification") => verify_fixture_answer(&request.prompt)?,
            None => match current_send_attribution().as_ref().map(|call| call.call_kind.as_str()) {
                Some("query_hyde") => CONTENT.to_string(),
                Some("query_answer") => self.answer()?.to_string(),
                other => bail!("unexpected text call: {other:?}"),
            },
            Some(other) => bail!("unexpected response schema: {other}"),
        };
        Ok(ChatResponse {
            provider_kind: std::mem::take(&mut request.provider_kind),
            model_name: std::mem::take(&mut request.model_name),
            output_text,
            usage_json: json!({}),
            completion_status: ChatCompletionStatus::Complete,
        })
    }

    async fn generate_with_tools(&self, mut request: ToolUseRequest) -> Result<ToolUseResponse> {
        self.chat_calls.fetch_add(1, Ordering::SeqCst);
        self.send(false).await?;
        Ok(ToolUseResponse {
            provider_kind: std::mem::take(&mut request.provider_kind),
            model_name: std::mem::take(&mut request.model_name),
            output_text: self.answer()?.to_string(),
            tool_calls: Vec::new(),
            finish_reason: Some("stop".to_string()),
            completion_status: ChatCompletionStatus::Complete,
            usage_json: json!({}),
            reasoning_content: None,
            responses_replay: None,
        })
    }

    async fn embed(&self, mut request: EmbeddingRequest) -> Result<EmbeddingResponse> {
        self.embedding_calls.fetch_add(1, Ordering::SeqCst);
        self.send(true).await?;
        Ok(EmbeddingResponse {
            provider_kind: std::mem::take(&mut request.provider_kind),
            model_name: std::mem::take(&mut request.model_name),
            dimensions: EMBEDDING.len(),
            embedding: EMBEDDING.to_vec(),
            usage_json: json!({}),
        })
    }

    async fn embed_many(&self, _: EmbeddingBatchRequest) -> Result<EmbeddingBatchResponse> {
        bail!("batch embedding is not used for the guarded-repair fixture")
    }

    async fn vision_extract(&self, _: VisionRequest) -> Result<VisionResponse> {
        bail!("vision is not used for the guarded-repair fixture")
    }
}

/// Synthetic portal agent for the count-preview regression. Its first
/// tool-use response asks the product to run `count_word_occurrences`; its
/// second response waits until the test revokes the document grant and then
/// returns a final answer that must never be streamed.
struct CountLeakGateway {
    library_ref: String,
    agent_calls: AtomicUsize,
    received_partial: Mutex<Option<Value>>,
    count_received: Notify,
    release: Notify,
}

impl CountLeakGateway {
    fn new(library_ref: String) -> Self {
        Self {
            library_ref,
            agent_calls: AtomicUsize::new(0),
            received_partial: Mutex::new(None),
            count_received: Notify::new(),
            release: Notify::new(),
        }
    }

    fn tool_message(request: &ToolUseRequest) -> Result<Value> {
        let content = request
            .messages
            .iter()
            .rev()
            .find(|message| {
                message.role == "tool" && message.name.as_deref() == Some("count_word_occurrences")
            })
            .and_then(|message| message.content.as_deref())
            .context("provider received no count_word_occurrences tool message")?;
        serde_json::from_str(content).context("provider received an unreadable count tool message")
    }
}

#[async_trait]
impl LlmGateway for CountLeakGateway {
    async fn generate(&self, mut request: ChatRequest) -> Result<ChatResponse> {
        let schema = request
            .response_format
            .as_ref()
            .and_then(|format| format.pointer("/json_schema/name").and_then(Value::as_str));
        let output_text = match schema {
            Some("query_ir") => json!({
                "act": "configure_how",
                "scope": "single_document",
                "language": "en",
                "target_types": ["procedure"],
                "retrieval_query": "configure lantern brightness",
                "confidence": 0.9
            })
            .to_string(),
            Some("semantic_verification") => portal_semantic_verdict(&request.prompt)?,
            None => match current_send_attribution().as_ref().map(|call| call.call_kind.as_str()) {
                Some("query_hyde") => CONTENT.to_string(),
                other => bail!("unexpected portal text call: {other:?}"),
            },
            Some(other) => bail!("unexpected portal response schema: {other}"),
        };
        Ok(ChatResponse {
            provider_kind: std::mem::take(&mut request.provider_kind),
            model_name: std::mem::take(&mut request.model_name),
            output_text,
            usage_json: json!({}),
            completion_status: ChatCompletionStatus::Complete,
        })
    }

    async fn generate_with_tools(&self, mut request: ToolUseRequest) -> Result<ToolUseResponse> {
        let call_index = self.agent_calls.fetch_add(1, Ordering::SeqCst);
        if call_index == 0 {
            return Ok(ToolUseResponse {
                provider_kind: std::mem::take(&mut request.provider_kind),
                model_name: std::mem::take(&mut request.model_name),
                output_text: String::new(),
                tool_calls: vec![ChatToolCall {
                    id: "portal-count-call".to_string(),
                    name: "count_word_occurrences".to_string(),
                    arguments_json: json!({
                        "library": self.library_ref,
                        "word": PORTAL_COUNT_WORD,
                    })
                    .to_string(),
                }],
                finish_reason: Some("tool_calls".to_string()),
                completion_status: ChatCompletionStatus::Complete,
                usage_json: json!({}),
                reasoning_content: None,
                responses_replay: None,
            });
        }
        let tool_message = Self::tool_message(&request)?;
        ensure!(
            tool_message["isError"] == json!(false),
            "the provider received a failed count tool result"
        );
        let structured = &tool_message["structuredContent"];
        ensure!(
            structured["complete"] == json!(false) && structured["total"].is_null(),
            "the provider must receive the partial count payload without a certifying total"
        );
        ensure!(
            structured["incompleteDocuments"].as_u64().unwrap_or_default() >= 1,
            "the provider must receive at least one incomplete document"
        );
        ensure!(
            structured["word"] == json!(PORTAL_COUNT_WORD),
            "the provider received a count for a different word"
        );
        *self.received_partial.lock().map_err(|_| anyhow!("count receipt lock poisoned"))? =
            Some(structured.clone());
        self.count_received.notify_one();
        self.release.notified().await;
        Ok(ToolUseResponse {
            provider_kind: std::mem::take(&mut request.provider_kind),
            model_name: std::mem::take(&mut request.model_name),
            output_text: PORTAL_FINAL_ANSWER.to_string(),
            tool_calls: Vec::new(),
            finish_reason: Some("stop".to_string()),
            completion_status: ChatCompletionStatus::Complete,
            usage_json: json!({}),
            reasoning_content: None,
            responses_replay: None,
        })
    }

    async fn embed(&self, mut request: EmbeddingRequest) -> Result<EmbeddingResponse> {
        Ok(EmbeddingResponse {
            provider_kind: std::mem::take(&mut request.provider_kind),
            model_name: std::mem::take(&mut request.model_name),
            dimensions: EMBEDDING.len(),
            embedding: EMBEDDING.to_vec(),
            usage_json: json!({}),
        })
    }

    async fn embed_many(&self, _: EmbeddingBatchRequest) -> Result<EmbeddingBatchResponse> {
        bail!("batch embedding is not used for the portal count fixture")
    }

    async fn vision_extract(&self, _: VisionRequest) -> Result<VisionResponse> {
        bail!("vision is not used for the portal count fixture")
    }
}

fn portal_semantic_verdict(prompt: &str) -> Result<String> {
    let request: Value = serde_json::from_str(prompt)?;
    let units = request["units"].as_array().context("portal verification units")?;
    let verdicts = units
        .iter()
        .map(|unit| {
            json!({
                "unitId": unit["unitId"],
                "support": "no_factual_claims",
                "assertsDocumentAbsence": false,
                "evidence": [],
                "mustPreservePassages": []
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "protocolVersion": request["protocolVersion"],
        "questionSha256": request["questionSha256"],
        "checkedAnswerSha256": request["checkedAnswerSha256"],
        "evidenceManifestSha256": request["evidenceManifestSha256"],
        "units": verdicts,
        "completeness": "undetermined",
        "missingCaveats": [],
        "responseClassification": "unresolved_refusal"
    })
    .to_string())
}

fn verify_fixture_answer(prompt: &str) -> Result<String> {
    let request: Value = serde_json::from_str(prompt)?;
    let sources = request["sources"].as_array().context("fixture verification sources")?;
    let units = request["units"].as_array().context("fixture verification units")?;
    let mut verdicts = Vec::with_capacity(units.len());
    let mut complete = false;
    for unit in units {
        let text = unit["text"].as_str().context("fixture unit text")?.trim();
        // Sentence partitioning can isolate a numbered list marker from its step.
        if text.strip_suffix('.').is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        }) {
            verdicts.push(json!({
                "unitId": unit["unitId"],
                "support": "no_factual_claims",
                "assertsDocumentAbsence": false,
                "evidence": [],
                "mustPreservePassages": []
            }));
            continue;
        }
        let steps: Vec<_> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| {
                line.strip_prefix("1. ").or_else(|| line.strip_prefix("2. ")).unwrap_or(line)
            })
            .collect();
        ensure!(
            !steps.is_empty() && steps.iter().all(|step| CONTENT.contains(step)),
            "fixture unit is not supported by the source: {text:?}"
        );
        complete |= steps.contains(&"Set brightness to medium.");
        let mut passage_ids = std::collections::BTreeSet::new();
        for step in steps {
            let passage_id = sources
                .iter()
                .filter_map(|source| source["passages"].as_array())
                .flatten()
                .find(|passage| passage["text"].as_str().is_some_and(|body| body.contains(step)))
                .and_then(|passage| passage["passageId"].as_str())
                .with_context(|| format!("fixture unit has no exact source passage: {step:?}"))?;
            passage_ids.insert(passage_id);
        }
        let evidence: Vec<_> = passage_ids.into_iter().map(|id| json!({"passageId": id})).collect();
        verdicts.push(json!({
            "unitId": unit["unitId"],
            "support": "supported",
            "assertsDocumentAbsence": false,
            "evidence": evidence,
            "mustPreservePassages": []
        }));
    }
    Ok(json!({
        "protocolVersion": request["protocolVersion"],
        "questionSha256": request["questionSha256"],
        "checkedAnswerSha256": request["checkedAnswerSha256"],
        "evidenceManifestSha256": request["evidenceManifestSha256"],
        "units": verdicts,
        "completeness": if complete { "complete" } else { "undetermined" },
        "missingCaveats": [],
        "responseClassification": "factual_answer"
    })
    .to_string())
}

async fn bind_provider(fixture: &QueryGroundingAppFixture) -> Result<(String, Uuid)> {
    let state = &fixture.state;
    let pool = &state.persistence.postgres;
    seed_clean_v1_ai_catalog(pool).await?;
    let provider = ai_repository::list_provider_catalog(pool)
        .await?
        .into_iter()
        .find(|row| row.provider_kind == "openai")
        .context("fixture provider catalog")?;
    let models = ai_repository::list_model_catalog(pool, Some(provider.id)).await?;
    let account_id = Uuid::now_v7();
    let credential = state.credential_cipher.encrypt(
        SecretPurpose::AiAccountApiKey,
        account_id,
        "guarded-repair-fixture-not-a-provider-key",
    )?;
    ai_repository::create_account(
        pool,
        ai_repository::NewAiAccount {
            account_id,
            scope_kind: "workspace",
            workspace_id: Some(fixture.workspace_id),
            library_id: None,
            provider_catalog_id: provider.id,
            label: "Guarded repair fixture",
            base_url: None,
            created_by_principal_id: None,
        },
        Some(&credential),
    )
    .await?;

    for purpose in ["agent", "query_compile", "query_answer", "embed_chunk"] {
        let model = models
            .iter()
            .find(|row| row.allowed_binding_purposes.iter().any(|allowed| allowed == purpose))
            .with_context(|| format!("fixture model for {purpose}"))?;
        ai_repository::create_binding(
            pool,
            ai_repository::CreateAiBindingInput {
                scope_kind: "library",
                workspace_id: Some(fixture.workspace_id),
                library_id: Some(fixture.library_id),
                binding_purpose: purpose,
                account_id: account_id,
                provider_catalog_id: provider.id,
                model_catalog_id: model.id,
                system_prompt: None,
                temperature: None,
                top_p: None,
                max_output_tokens_override: None,
                extra_parameters_json: if purpose == "embed_chunk" {
                    json!({"dimensions": EMBEDDING.len()})
                } else {
                    json!({})
                },
                binding_state: "active",
                updated_by_principal_id: None,
            },
        )
        .await?;
    }
    let binding = state
        .application_services
        .ai_catalog
        .resolve_active_runtime_binding(state, fixture.library_id, AiBindingPurpose::EmbedChunk)
        .await?
        .context("fixture embedding binding")?;
    Ok((binding.embedding_execution_profile_key(), provider.id))
}

struct SourcePin {
    document_id: Uuid,
    revision_id: Uuid,
    chunk_id: Uuid,
}

async fn seed_search(fixture: &QueryGroundingAppFixture, profile_key: String) -> Result<SourcePin> {
    let (document_id, revision_id) = (Uuid::now_v7(), Uuid::now_v7());
    let now = ironrag_contracts::Timestamp::now();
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
    let projection = NewContentChunkProjection {
        workspace_id: fixture.workspace_id,
        library_id: fixture.library_id,
        document_id,
        revision_id,
        chunk_index: 0,
        start_offset: 0,
        end_offset: i32::try_from(CONTENT.chars().count())?,
        token_count: Some(i32::try_from(CONTENT.split_whitespace().count())?),
        chunk_kind: Some("paragraph".to_owned()),
        content_text: CONTENT.to_owned(),
        normalized_text: CONTENT.to_owned(),
        text_checksum: "guarded-repair-fixture-lantern".to_owned(),
        support_block_ids: Vec::new(),
        section_path: Vec::new(),
        heading_trail: Vec::new(),
        literal_digest: None,
        chunk_state: "ready".to_owned(),
        text_generation: Some(1),
        vector_generation: Some(1),
        quality_score: None,
        window_text: None,
        occurred_at: None,
        occurred_until: None,
    };
    let seed = AuthoritativeEvidenceSeed {
        query_text: CONTENT,
        verification_state: "unverified",
        verification_warnings: json!([]),
        chunk_ids: Vec::new(),
        entity_ids: Vec::new(),
        relation_ids: Vec::new(),
        structured_blocks: vec![block],
        technical_facts: Vec::new(),
    };
    fixture.seed_authoritative_document_revisions(&seed, now, 1).await?;
    let chunks = replace_chunks_with_projection(
        &fixture.state.persistence.postgres,
        revision_id,
        &[projection],
    )
    .await?;
    let [chunk] = chunks.as_slice() else { bail!("expected one projected chunk") };
    fixture
        .state
        .search_store
        .upsert_chunk_vectors_bulk(&[KnowledgeChunkVectorRow {
            vector_id: Uuid::now_v7(),
            workspace_id: fixture.workspace_id,
            library_id: fixture.library_id,
            chunk_id: chunk.id,
            revision_id,
            embedding_model_key: profile_key,
            vector_kind: KNOWLEDGE_CHUNK_VECTOR_KIND.to_string(),
            dimensions: i32::try_from(EMBEDDING.len())?,
            vector: EMBEDDING.to_vec(),
            freshness_generation: 1,
            created_at: now,
            occurred_at: None,
            occurred_until: None,
        }])
        .await?;
    Ok(SourcePin { document_id, revision_id, chunk_id: chunk.id })
}

/// Seeds the one active grant, then points the request state at the same scope.
/// Nothing else in the fixture is changed: the real provider bindings and the
/// pipeline stay as the ordinary grounding fixture built them.
async fn seed_active_grant(
    fixture: &mut QueryGroundingAppFixture,
    provider_id: Uuid,
    fingerprint_hex: &str,
    base_url: &str,
) -> Result<RequiredFinancialScope> {
    let pool = &fixture.state.persistence.postgres;
    let mut grant = FinancialAdmission {
        version: 1,
        provider_id,
        scope_id: Uuid::now_v7(),
        policy_fingerprint: String::new(),
        cutoff: ironrag_contracts::Timestamp::now() + SignedDuration::hours(1),
        state: FinancialAdmissionState::Active,
        grant_microusd: 100,
        global_limit: 100,
        global_consumed: 0,
        models: BTreeMap::from([
            (
                "guard-chat".to_string(),
                FinancialModelAllowance {
                    endpoint: format!("{base_url}/v1/chat/completions"),
                    envelope: FinancialRequestEnvelope::Chat {
                        allowed_service_tiers: vec!["default".to_string()],
                        max_input_bytes: 4096,
                        max_output_tokens: 1024,
                        max_input_tokens: 100_000,
                        media: None,
                    },
                    attempt_microusd: 1,
                    limit: 80,
                    consumed: 0,
                },
            ),
            (
                "guard-embedding".to_string(),
                FinancialModelAllowance {
                    endpoint: format!("{base_url}/v1/embeddings"),
                    envelope: FinancialRequestEnvelope::Embeddings {
                        max_inputs: 4,
                        max_input_bytes_each: 1024,
                        max_input_bytes_total: 4096,
                        max_input_tokens: 100_000,
                    },
                    attempt_microusd: 1,
                    limit: 20,
                    consumed: 0,
                },
            ),
        ]),
        caller_binding: Some(CallerBinding {
            format_version: CALLER_BINDING_FORMAT_VERSION,
            generation: 1,
            callers: vec![AdmittedCaller::McpSession {
                fingerprint_hex: fingerprint_hex.to_string(),
            }],
        }),
        history: Vec::new(),
    };
    grant.policy_fingerprint = grant.immutable_fingerprint()?;
    grant.validate().map_err(|reason| anyhow!("invalid fixture grant: {reason}"))?;
    sqlx::query(
        "update ai_provider_catalog set capability_flags_json = \
         jsonb_set(capability_flags_json, '{financialAdmission}', $2::jsonb, true) where id=$1",
    )
    .bind(provider_id)
    .bind(serde_json::to_value(&grant)?)
    .execute(pool)
    .await?;
    let required = RequiredFinancialScope {
        provider_id: grant.provider_id,
        scope_id: grant.scope_id,
        policy_fingerprint: grant.policy_fingerprint.clone(),
    };
    fixture.state.settings.financial_required_provider_id = Some(provider_id.to_string());
    fixture.state.settings.financial_required_scope_id = Some(grant.scope_id.to_string());
    fixture.state.settings.financial_required_policy_fingerprint =
        Some(grant.policy_fingerprint.clone());
    fixture.state.dispatch_admission =
        Arc::new(FinancialDispatchAdmission::new(pool.clone(), Some(required.clone()), false));
    Ok(required)
}

pub(super) async fn check_guarded_repair_http() -> Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_test_writer()
        .try_init();
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    let posts = Arc::new(AtomicUsize::new(0));
    let counter = posts.clone();
    let app = Router::new().route(
        "/v1/{*path}",
        axum::routing::post(move || {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({"synthetic": true}))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let gateway = Arc::new(GuardGateway {
        primary_child: Mutex::new(None),
        fail_answers: AtomicBool::new(false),
        chat_calls: AtomicUsize::new(0),
        embedding_calls: AtomicUsize::new(0),
        posts,
        base_url,
        provider_id: RwLock::new(None),
        admission: RwLock::new(Arc::new(FinancialDispatchAdmission::new(
            fixture.state.persistence.postgres.clone(),
            None,
            true,
        ))),
        client: reqwest::Client::builder().no_proxy().build()?,
        dispatch_gate: None,
    });
    fixture.state.llm_gateway = gateway.clone();
    let result = Box::pin(observe(&mut fixture, &gateway)).await;
    server.abort();
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

pub(super) async fn check_dispatched_stream_disconnect() -> Result<()> {
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    let result = Box::pin(run_dispatched_stream_disconnect(&mut fixture)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

/// The portal activity stream must never carry a tool result preview, and a
/// count-bound answer must not complete after the document read grant that
/// authorized the count is revoked while the final model response is in
/// flight.
pub(super) async fn check_portal_count_tool_result_preview() -> Result<()> {
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    let result = Box::pin(run_portal_count_tool_result_preview(&mut fixture)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

async fn run_portal_count_tool_result_preview(
    fixture: &mut QueryGroundingAppFixture,
) -> Result<()> {
    const TIMEOUT: Duration = Duration::from_secs(30);
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    let pool = &fixture.state.persistence.postgres;

    let (profile_key, _provider_id) = bind_provider(&fixture).await?;
    seed_search(&fixture, profile_key).await?;
    // An active document without a readable revision makes the count partial:
    // the provider can receive the evidence rows, but no certifying total or
    // semantic witness exists.
    content_document_repository::create_document(
        pool,
        &content_document_repository::NewContentDocument {
            workspace_id: fixture.workspace_id,
            library_id: fixture.library_id,
            external_key: &format!("portal-count-incomplete-{}", Uuid::now_v7().simple()),
            document_state: "active",
            created_by_principal_id: None,
            parent_external_key: None,
            parent_document_id: None,
            document_role: "primary",
        },
    )
    .await?;

    let library = catalog_repository::get_library_by_id(pool, fixture.library_id)
        .await?
        .context("portal count fixture library")?;
    let workspace = catalog_repository::get_workspace_by_id(pool, fixture.workspace_id)
        .await?
        .context("portal count fixture workspace")?;
    let library_ref = format!("{}/{}", workspace.slug, library.slug);

    let plaintext = mint_plaintext_api_token();
    let principal = iam_repository::create_api_token(
        pool,
        Some(fixture.workspace_id),
        "portal-count-preview",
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
    iam_repository::create_grant(
        pool,
        &iam_repository::NewGrant {
            principal_id: principal.principal_id,
            resource_kind: "workspace",
            resource_id: fixture.workspace_id,
            permission_kind: "query_run",
            granted_by_principal_id: None,
            expires_at: None,
        },
    )
    .await?;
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

    let gateway = Arc::new(CountLeakGateway::new(library_ref));
    fixture.state.llm_gateway = gateway.clone();
    let server = super::transport::TransportServer::start(&fixture, TIMEOUT).await?;
    let response = server
        .client
        .post(format!("{}/v1/query/sessions/{}/turns", server.base, fixture.conversation_id))
        .header(header::ACCEPT, "text/event-stream")
        .bearer_auth(&plaintext)
        .json(&json!({"contentText": QUESTION}))
        .send()
        .await?;
    ensure!(response.status() == StatusCode::OK, "portal SSE POST failed");
    ensure!(
        response.headers()[header::CONTENT_TYPE] == "text/event-stream",
        "portal turn did not return an event stream"
    );
    let execution_id = Uuid::parse_str(
        response
            .headers()
            .get("x-ironrag-query-execution-id")
            .context("portal SSE response omitted the execution handle")?
            .to_str()?,
    )?;

    // The provider reaches its second tool-use request only after the product
    // executed count_word_occurrences and appended the partial payload.
    time::timeout(TIMEOUT, gateway.count_received.notified())
        .await
        .context("the provider never received the count tool result")?;
    let receipt = gateway
        .received_partial
        .lock()
        .map_err(|_| anyhow!("count receipt lock poisoned"))?
        .clone()
        .context("the provider count receipt was empty")?;
    ensure!(
        receipt["complete"] == json!(false) && receipt["total"].is_null(),
        "the provider did not receive a partial count"
    );
    ensure!(
        receipt["incompleteDocuments"].as_u64().unwrap_or_default() >= 1,
        "the provider receipt carried no incomplete document"
    );

    let mut stream = response.bytes_stream();
    let mut observed = String::new();
    time::timeout(TIMEOUT, async {
        loop {
            let Some(chunk) = stream.next().await else {
                bail!("portal SSE ended before the count tool activity");
            };
            observed.push_str(&String::from_utf8_lossy(&chunk?));
            if observed.contains("\"type\":\"tool_call_finished\"")
                && observed.contains("\"tool_name\":\"count_word_occurrences\"")
            {
                return Ok::<(), anyhow::Error>(());
            }
        }
    })
    .await
    .context("portal SSE did not report the count tool activity")??;
    ensure!(
        !observed.contains(PORTAL_COUNT_RESULT_TEXT),
        "the partial count tool result leaked into the portal activity stream: {observed}"
    );
    ensure!(
        !observed.contains("incompleteDocuments") && !observed.contains(PORTAL_COUNT_WORD),
        "the partial count payload leaked into the portal activity stream: {observed}"
    );

    let removed = iam_repository::delete_grant(pool, document_grant.id)
        .await?
        .context("portal count fixture document grant disappeared")?;
    ensure!(removed.id == document_grant.id, "wrong document grant removed");
    gateway.release.notify_one();

    time::timeout(TIMEOUT, async {
        while let Some(chunk) = stream.next().await {
            observed.push_str(&String::from_utf8_lossy(&chunk?));
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("portal SSE did not terminate after the provider was released")??;

    let failed = observed
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|body| serde_json::from_str::<Value>(body).ok())
        .find(|event| event["type"] == "failed")
        .context("portal response lacked a terminal failure")?;
    assert_eq!(
        failed["code"], "not_found",
        "the terminal scope check must refuse the bound result"
    );
    ensure!(
        !observed.contains("\"type\":\"completed\""),
        "revoked count produced a completed portal event: {observed}"
    );
    ensure!(
        !observed.contains(PORTAL_FINAL_ANSWER) && !observed.contains("\"answerBody\""),
        "revoked count leaked the final answer: {observed}"
    );
    ensure!(
        !observed.contains(PORTAL_COUNT_RESULT_TEXT),
        "the partial count tool result leaked in the terminal stream: {observed}"
    );
    println!(
        "portal count preview regression observed; execution_id={execution_id} \
         provider_partial=complete:false,total:null,incompleteDocuments={} stream_has_completed=false",
        receipt["incompleteDocuments"]
    );
    Ok(())
}

async fn run_dispatched_stream_disconnect(fixture: &mut QueryGroundingAppFixture) -> Result<()> {
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    let (_provider, gateway, gate) = start_gated_loopback(fixture).await?;
    Box::pin(observe_dispatched_disconnect(fixture, &gateway, &gate)).await
}

async fn start_gated_loopback(
    fixture: &mut QueryGroundingAppFixture,
) -> Result<(AbortOnDrop<std::io::Result<()>>, Arc<GuardGateway>, Arc<DispatchGate>)> {
    let gate = Arc::new(DispatchGate::default());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    let provider_gate = gate.clone();
    let app = Router::new().route(
        "/v1/{*path}",
        axum::routing::post(move |headers: axum::http::HeaderMap| {
            let gate = provider_gate.clone();
            async move {
                let owner = headers
                    .get("x-fixture-owner")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| Uuid::parse_str(value).ok());
                let Some(owner) = owner else {
                    return StatusCode::BAD_REQUEST;
                };
                let Some(marker) = headers
                    .get("x-fixture-send")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| Uuid::parse_str(value).ok())
                else {
                    return StatusCode::BAD_REQUEST;
                };
                let first = {
                    let mut owners = gate.owners.lock().expect("fixture gate poisoned");
                    owners.push((owner, marker));
                    owners.len() == 1
                };
                if first {
                    gate.arrived.notify_one();
                    gate.release.notified().await;
                }
                StatusCode::OK
            }
        }),
    );
    let provider = AbortOnDrop::new(tokio::spawn(async move { axum::serve(listener, app).await }));
    let gateway = Arc::new(GuardGateway {
        primary_child: Mutex::new(None),
        fail_answers: AtomicBool::new(false),
        chat_calls: AtomicUsize::new(0),
        embedding_calls: AtomicUsize::new(0),
        posts: Arc::new(AtomicUsize::new(0)),
        base_url,
        provider_id: RwLock::new(None),
        admission: RwLock::new(Arc::new(FinancialDispatchAdmission::new(
            fixture.state.persistence.postgres.clone(),
            None,
            true,
        ))),
        client: reqwest::Client::builder().no_proxy().build()?,
        dispatch_gate: Some(gate.clone()),
    });
    fixture.state.llm_gateway = gateway.clone();
    Ok((provider, gateway, gate))
}

async fn observe_dispatched_disconnect(
    fixture: &QueryGroundingAppFixture,
    gateway: &GuardGateway,
    gate: &Arc<DispatchGate>,
) -> Result<()> {
    const TIMEOUT: Duration = Duration::from_secs(30);
    let (profile_key, provider_id) = bind_provider(fixture).await?;
    seed_search(fixture, profile_key).await?;
    *gateway.provider_id.write().map_err(|_| anyhow!("provider lock poisoned"))? =
        Some(provider_id);
    let pool = &fixture.state.persistence.postgres;
    let token = mint_api_token(
        pool,
        Some(fixture.workspace_id),
        "workspace",
        "dispatched disconnect",
        &["query_run", "query_read", "library_read", "document_read"],
    )
    .await?
    .plaintext;
    let conversation = super::query_repository::create_conversation(
        pool,
        &super::query_repository::NewQueryConversation {
            workspace_id: fixture.workspace_id,
            library_id: fixture.library_id,
            created_by_principal_id: None,
            title: Some("Dispatched disconnect"),
            conversation_state: "active",
            request_surface: "ui",
        },
        8,
    )
    .await?;
    let server = super::transport::TransportServer::start(fixture, TIMEOUT).await?;
    let observation = &server.observation;
    let base = &server.base;
    let client = &server.client;
    let response = client
        .post(format!("{base}/v1/query/sessions/{}/turns", conversation.id))
        .header(header::ACCEPT, "text/event-stream")
        .header(header::CONNECTION, "close")
        .bearer_auth(&token)
        .json(&json!({"contentText": QUESTION}))
        .send()
        .await?;
    ensure!(response.status() == StatusCode::OK, "SSE POST failed");
    let execution_id = Uuid::parse_str(
        response
            .headers()
            .get("x-ironrag-query-execution-id")
            .context("SSE response omitted execution ID")?
            .to_str()?,
    )?;
    time::timeout(TIMEOUT, gate.arrived.notified())
        .await
        .context("no admitted loopback dispatch")?;
    let root: Uuid =
        sqlx::query_scalar("select runtime_execution_id from query_execution where id = $1")
            .bind(execution_id)
            .fetch_one(pool)
            .await?;
    let first_send = *gate
        .owners
        .lock()
        .map_err(|_| anyhow!("fixture gate poisoned"))?
        .first()
        .context("missing dispatched owner")?;
    let belongs: bool = sqlx::query_scalar(
        "with recursive subtree as (
             select id from runtime_execution where id = $1
             union all
             select child.id from runtime_execution child
             join subtree parent on child.parent_execution_id = parent.id
         )
         select exists (
             select 1 from query_execution execution
             join subtree on subtree.id = execution.runtime_execution_id
             where execution.id = $2
         )",
    )
    .bind(root)
    .bind(first_send.0)
    .fetch_one(pool)
    .await?;
    ensure!(belongs, "first dispatch owner is outside the accepted runtime subtree");
    drop(response);
    time::timeout(TIMEOUT, observation.response_dropped.notified())
        .await
        .context("server did not observe the disconnected SSE response")?;
    gate.release.notify_one();
    time::timeout(TIMEOUT, async {
        let mut interval = time::interval(Duration::from_millis(25));
        loop {
            interval.tick().await;
            let state: Option<String> = sqlx::query_scalar(
                "select lifecycle_state::text from runtime_execution where id = $1 and completed_at is not null",
            ).bind(root).fetch_optional(pool).await?;
            if let Some(state) = state {
                ensure!(state == "completed", "original execution ended as {state}");
                return Ok::<_, anyhow::Error>(());
            }
        }
    }).await.context("original execution did not complete")??;
    let (answer_text, failure): (Option<String>, Option<String>) = sqlx::query_as(
        "select turn.content_text, execution.failure_code from query_execution execution
         left join query_turn turn on turn.id = execution.response_turn_id where execution.id = $1",
    )
    .bind(execution_id)
    .fetch_one(pool)
    .await?;
    ensure!(
        answer_text.as_deref() == Some(SECOND_ANSWER) && failure.is_none(),
        "original execution did not persist the expected synthetic answer"
    );
    let before = dispatch_snapshot(pool, gate, root, execution_id, conversation.id).await?;
    ensure!(
        before.replies.iter().any(|(owner, _, marker)| (*owner, *marker) == first_send),
        "the original admitted send did not consume its reply"
    );
    ensure!(observation.posts.load(Ordering::SeqCst) == 1, "unexpected client POST count");
    let url = format!("{base}/v1/query/executions/{execution_id}");
    for _ in 0..2 {
        let detail = client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await?
            .error_for_status()?
            .json::<AssistantExecutionDetail>()
            .await?;
        ensure!(detail.execution.id == execution_id, "GET returned another execution");
        ensure!(
            detail.runtime_summary.lifecycle_state == "completed",
            "recovered execution not completed"
        );
        let request = detail.request_turn.context("recovered execution has no request turn")?;
        ensure!(
            request.content_text == QUESTION
                && detail.execution.request_turn_id == Some(request.id),
            "recovered request differs"
        );
        let answer = detail.response_turn.context("recovered execution has no answer")?;
        ensure!(
            answer.content_text == SECOND_ANSWER
                && detail.execution.response_turn_id == Some(answer.id),
            "recovered answer differs from synthetic response"
        );
        ensure!(observation.posts.load(Ordering::SeqCst) == 1, "recovery issued a client POST");
        ensure!(
            dispatch_snapshot(pool, gate, root, execution_id, conversation.id).await? == before,
            "recovery changed the execution tree, turns, replay receipts or provider sends"
        );
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct DispatchSnapshot {
    tree: Vec<(Uuid, Option<Uuid>, String, Uuid)>,
    executions: Vec<(Uuid, Uuid)>,
    rows: Vec<(Uuid, Uuid, Option<Uuid>)>,
    sends: Vec<(Uuid, Uuid)>,
    replies: Vec<(Uuid, Uuid, Uuid)>,
    turns: Vec<(Uuid, i32, String, Option<Uuid>, String, Option<Uuid>)>,
    replays: Vec<(Uuid, Uuid, Uuid, Uuid, String)>,
}

async fn dispatch_snapshot(
    pool: &sqlx::PgPool,
    gate: &DispatchGate,
    root: Uuid,
    execution_id: Uuid,
    conversation_id: Uuid,
) -> Result<DispatchSnapshot> {
    let tree: Vec<(Uuid, Option<Uuid>, String, Uuid)> = sqlx::query_as(
        "with recursive subtree as (
             select id, parent_execution_id, owner_kind, owner_id from runtime_execution where id = $1
             union all
             select child.id, child.parent_execution_id, child.owner_kind, child.owner_id
             from runtime_execution child join subtree parent on child.parent_execution_id = parent.id
         ) select id, parent_execution_id, owner_kind::text, owner_id from subtree order by id",
    ).bind(root).fetch_all(pool).await?;
    ensure!(
        tree.iter().any(|(id, parent, kind, owner)| *id == root
            && parent.is_none()
            && kind == "query_execution"
            && *owner == execution_id),
        "accepted execution is not the root"
    );
    let nodes: BTreeSet<_> = tree.iter().map(|(id, _, _, _)| *id).collect();
    let owners: BTreeSet<_> = tree
        .iter()
        .filter(|(_, _, kind, _)| kind == "query_execution")
        .map(|(_, _, _, owner)| *owner)
        .collect();
    let executions: Vec<(Uuid, Uuid)> =
        sqlx::query_as("select id, runtime_execution_id from query_execution order by id")
            .fetch_all(pool)
            .await?;
    ensure!(
        executions.iter().all(|(id, runtime)| owners.contains(id) && nodes.contains(runtime)),
        "a query execution exists outside the accepted root subtree"
    );
    let rows: Vec<(Uuid, Uuid, Option<Uuid>)> = sqlx::query_as(
        "select id, owning_execution_id, runtime_execution_id from billing_provider_call
         where owning_execution_kind = 'query_execution' order by id",
    )
    .fetch_all(pool)
    .await?;
    ensure!(
        rows.iter().all(|(_, owner, runtime)| owners.contains(owner)
            && runtime.is_some_and(|id| nodes.contains(&id))),
        "ledger row outside accepted subtree"
    );
    let sends = gate.owners.lock().map_err(|_| anyhow!("fixture gate poisoned"))?.clone();
    let mut replies =
        gate.replies.lock().map_err(|_| anyhow!("fixture reply lock poisoned"))?.clone();
    replies.sort();
    ensure!(!sends.is_empty(), "no physical provider sends");
    let observed: BTreeSet<_> = sends.iter().copied().collect();
    let answered: BTreeSet<_> =
        replies.iter().map(|(owner, _, marker)| (*owner, *marker)).collect();
    let ledger: BTreeSet<_> = rows.iter().map(|(id, owner, _)| (*owner, *id)).collect();
    let consumed: BTreeSet<_> = replies.iter().map(|(owner, id, _)| (*owner, *id)).collect();
    ensure!(
        observed.len() == sends.len()
            && answered.len() == replies.len()
            && observed == answered
            && ledger == consumed
            && ledger.len() == replies.len(),
        "physical sends, consumed replies and durable rows differ"
    );
    let turns: Vec<(Uuid, i32, String, Option<Uuid>, String, Option<Uuid>)> = sqlx::query_as(
        "select id, turn_index, turn_kind::text, author_principal_id, content_text, execution_id
         from query_turn where conversation_id = $1 order by turn_index, id",
    )
    .bind(conversation_id)
    .fetch_all(pool)
    .await?;
    let user_turns: Vec<_> = turns.iter().filter(|turn| turn.2 == "user").collect();
    ensure!(
        user_turns.len() == 1 && user_turns[0].4 == QUESTION,
        "conversation does not contain exactly the original user turn"
    );
    let replays: Vec<(Uuid, Uuid, Uuid, Uuid, String)> = sqlx::query_as(
        "select id, request_turn_id, response_turn_id, source_execution_id, cache_key
         from query_execution_replay where conversation_id = $1 order by id",
    )
    .bind(conversation_id)
    .fetch_all(pool)
    .await?;
    ensure!(replays.is_empty(), "conversation contains a cache replay");
    Ok(DispatchSnapshot { tree, executions, rows, sends, replies, turns, replays })
}

async fn observe(
    fixture: &mut QueryGroundingAppFixture,
    gateway: &Arc<GuardGateway>,
) -> Result<()> {
    let (profile_key, provider_id) = bind_provider(fixture).await?;
    let source = seed_search(fixture, profile_key).await?;
    let suffix = Uuid::now_v7().simple();
    let owner = mint_api_token(
        &fixture.state.persistence.postgres,
        Some(fixture.workspace_id),
        "workspace",
        &format!("Synthetic guarded MCP reader {suffix}"),
        &["query_run", "query_read", "library_read", "document_read"],
    )
    .await?;
    // The session is validated by the unconfigured router; the caller identity
    // it publishes is what the grant is bound to.
    let bootstrap_router =
        Router::new().nest("/v1", mcp::router()).with_state(fixture.state.clone());
    let session =
        initialize_session(bootstrap_router.clone(), MCP_PATH, &owner.plaintext, "guard-init")
            .await?;
    let caller = call_tool(
        bootstrap_router,
        &owner.plaintext,
        &session.id,
        "guard-caller",
        "get_caller_context",
        json!({}),
        None,
    )
    .await?;
    let caller = success(&caller)?;
    let fingerprint = caller["sessionFingerprint"]
        .as_str()
        .context("get_caller_context omitted the session fingerprint")?
        .to_string();
    let required = seed_active_grant(fixture, provider_id, &fingerprint, &gateway.base_url).await?;
    *gateway.provider_id.write().map_err(|_| anyhow!("provider lock poisoned"))? =
        Some(provider_id);
    *gateway.admission.write().map_err(|_| anyhow!("admission lock poisoned"))? =
        Arc::new(FinancialDispatchAdmission::new(
            fixture.state.persistence.postgres.clone(),
            Some(required),
            false,
        ));
    // Rebuild the router so every request carries the reconfigured state.
    let router = Router::new().nest("/v1", mcp::router()).with_state(fixture.state.clone());
    let pool = &fixture.state.persistence.postgres;

    let primary = ground(
        router.clone(),
        &owner.plaintext,
        &session.id,
        "primary",
        QUESTION,
        TOP_K,
        0,
        None,
        None,
    )
    .await?;
    let primary_structured = success(&primary)?;
    assert_eq!(primary_structured["lifecycleState"], "completed");
    assert_eq!(primary_structured["answerBody"], FIRST_ANSWER);
    assert_eq!(primary_structured["completion"]["complete"], json!(false));
    assert_eq!(primary_structured["repairPolicy"]["required"], json!(true));
    let offer = repair_offer(&primary).context("the eligible primary published no repair offer")?;
    let token = offer["token"].as_str().context("repair offer token is not a string")?;
    let expires_at =
        offer["expiresAt"].as_str().context("repair offer expiresAt is not a string")?;
    ensure!(
        expires_at.parse::<ironrag_contracts::Timestamp>()? > ironrag_contracts::Timestamp::now(),
        "repair offer does not outlive the request"
    );
    ensure!(!token.is_empty(), "repair offer token is empty");
    ensure!(
        !primary_structured.to_string().contains(token),
        "repair token leaked into structuredContent"
    );
    ensure!(
        !primary["result"]["content"].to_string().contains(token),
        "repair token leaked into display content"
    );
    let primary_execution_id = uuid_from(&primary_structured["executionId"])?;
    let root_runtime_id = uuid_from(&primary_structured["runtimeExecutionId"])?;
    assert_eq!(marker_count(pool, root_runtime_id, OFFER_MARKER).await?, 1);
    assert_eq!(marker_count(pool, root_runtime_id, CONSUMED_MARKER).await?, 0);
    let (surface, parent, completed): (String, Option<Uuid>, Option<ironrag_contracts::Timestamp>) =
        sqlx::query_as(
            "select surface_kind::text, parent_execution_id, completed_at \
             from runtime_execution where id=$1",
        )
        .bind(root_runtime_id)
        .fetch_one(pool)
        .await?;
    assert_eq!(surface, "mcp");
    assert!(parent.is_none(), "the MCP primary must be a runtime root");
    assert!(completed.is_some(), "the MCP primary must be completed before an offer");
    let linked_runtime: Uuid =
        sqlx::query_scalar("select runtime_execution_id from query_execution where id=$1")
            .bind(primary_execution_id)
            .fetch_one(pool)
            .await?;
    assert_eq!(linked_runtime, root_runtime_id);
    let after_primary = snapshot(fixture, gateway, root_runtime_id, provider_id).await?;
    assert!(after_primary.root_ledger_rows > 0);
    assert_eq!(after_primary.child_ledger_rows, 0);
    assert_eq!(after_primary.posts as i64, after_primary.ledger_rows);
    assert_eq!(after_primary.posts as u64, after_primary.grant_global_consumed);

    // Check the bindings while the offer is unspent. With a spent offer, a
    // broken binding check could pass this test by refusing the replay alone.
    let expired = expired_offer(fixture, token)?;
    for (label, query, history, offer) in [
        ("no-token", QUESTION, None, None),
        ("altered-question", "What is the lantern brightness?", None, Some(token)),
        (
            "altered-history",
            QUESTION,
            Some(json!([{"role": "user", "content": "An earlier unrelated question"}])),
            Some(token),
        ),
        ("expired", QUESTION, None, Some(expired.as_str())),
    ] {
        let reply = ground(
            router.clone(),
            &owner.plaintext,
            &session.id,
            label,
            query,
            REPAIR_TOP_K,
            1,
            offer,
            history,
        )
        .await?;
        assert_refused(&reply, label)?;
        assert_eq!(snapshot(fixture, gateway, root_runtime_id, provider_id).await?, after_primary);
    }

    let foreign =
        initialize_session(router.clone(), MCP_PATH, &owner.plaintext, "guard-foreign").await?;
    let outsider = mint_api_token(
        pool,
        Some(fixture.workspace_id),
        "workspace",
        &format!("Second synthetic reader {suffix}"),
        &["query_run", "query_read", "library_read", "document_read"],
    )
    .await?;
    let other =
        initialize_session(router.clone(), MCP_PATH, &outsider.plaintext, "guard-outsider").await?;
    let mut other_scope = fixture.state.clone();
    // A fully formed but different guarded grant: the token was sealed under
    // the active scope, so the offer binding must refuse before any lock.
    other_scope.settings.financial_required_provider_id = Some(Uuid::now_v7().to_string());
    other_scope.settings.financial_required_scope_id = Some(Uuid::now_v7().to_string());
    other_scope.settings.financial_required_policy_fingerprint =
        Some(format!("sha256:{}", "b".repeat(64)));
    let wrong_scope = Router::new().nest("/v1", mcp::router()).with_state(other_scope);
    for (label, target, bearer, session_id) in [
        ("foreign-session", router.clone(), owner.plaintext.as_str(), foreign.id.as_str()),
        ("foreign-principal", router.clone(), outsider.plaintext.as_str(), other.id.as_str()),
        ("foreign-scope", wrong_scope, owner.plaintext.as_str(), session.id.as_str()),
    ] {
        let reply =
            ground(target, bearer, session_id, label, QUESTION, REPAIR_TOP_K, 1, Some(token), None)
                .await?;
        assert_refused(&reply, label)?;
        assert_eq!(snapshot(fixture, gateway, root_runtime_id, provider_id).await?, after_primary);
    }
    terminate_session(router.clone(), MCP_PATH, &owner.plaintext, &foreign.id).await?;
    terminate_session(router.clone(), MCP_PATH, &outsider.plaintext, &other.id).await?;

    sqlx::raw_sql(
        "create function reject_fixture_repair_commit() returns trigger language plpgsql \
           as $$ begin raise exception 'synthetic repair commit failure'; end; $$;
         create constraint trigger reject_fixture_repair_commit after insert on runtime_policy_decision
           deferrable initially deferred for each row when (new.reason_code = 'mcp_repair_consumed')
           execute function reject_fixture_repair_commit();",
    )
    .execute(pool)
    .await?;
    let rollback = ground(
        router.clone(),
        &owner.plaintext,
        &session.id,
        "rollback",
        QUESTION,
        REPAIR_TOP_K,
        1,
        Some(token),
        None,
    )
    .await;
    sqlx::raw_sql(
        "drop trigger reject_fixture_repair_commit on runtime_policy_decision;
         drop function reject_fixture_repair_commit();",
    )
    .execute(pool)
    .await?;
    assert_refused(&rollback?, "rollback")?;
    assert_eq!(snapshot(fixture, gateway, root_runtime_id, provider_id).await?, after_primary);

    // Two distinct JSON-RPC IDs race for the one admission. The commit order
    // decides the winner; the loser must not create a child, offer or debit.
    let (first, second) = tokio::join!(
        ground(
            router.clone(),
            &owner.plaintext,
            &session.id,
            "race-a",
            QUESTION,
            REPAIR_TOP_K,
            1,
            Some(token),
            None,
        ),
        ground(
            router.clone(),
            &owner.plaintext,
            &session.id,
            "race-b",
            QUESTION,
            REPAIR_TOP_K,
            1,
            Some(token),
            None,
        )
    );
    let replies = [first?, second?];
    let winners = replies.iter().filter(|reply| reply["result"]["isError"] == json!(false)).count();
    assert_eq!(winners, 1, "exactly one concurrent consume may win");
    let winner = replies
        .iter()
        .find(|reply| reply["result"]["isError"] == json!(false))
        .context("the race produced no winning reply")?;
    let loser = replies.iter().find(|reply| !std::ptr::eq(*reply, winner)).context("race loser")?;
    assert_refused(loser, "concurrent loser")?;
    let repair_structured = success(winner)?;
    assert_eq!(repair_structured["answerBody"], SECOND_ANSWER);
    assert_eq!(repair_structured["completion"]["complete"], json!(true));
    assert_eq!(repair_structured["sequenceBudget"]["attempt"], json!(1));
    assert!(repair_offer(winner).is_none(), "a consumed repair must not publish another offer");
    let child_execution_id = uuid_from(&repair_structured["executionId"])?;
    ensure!(
        child_execution_id != primary_execution_id,
        "repair reused the primary query execution"
    );
    let child_parent: Option<Uuid> = sqlx::query_scalar(
        "select runtime.parent_execution_id from query_execution execution \
         join runtime_execution runtime on runtime.id = execution.runtime_execution_id \
         where execution.id=$1",
    )
    .bind(child_execution_id)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        child_parent,
        Some(root_runtime_id),
        "the repair execution must attach to the primary runtime"
    );
    let consumed_marker: Uuid = sqlx::query_scalar(
        "select id from runtime_policy_decision where runtime_execution_id=$1 \
         and reason_code=$2",
    )
    .bind(root_runtime_id)
    .bind(CONSUMED_MARKER)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        consumed_marker, child_execution_id,
        "the consumed marker and the repair child must be the same admission"
    );
    assert_eq!(marker_count(pool, root_runtime_id, OFFER_MARKER).await?, 1);
    assert_eq!(marker_count(pool, root_runtime_id, CONSUMED_MARKER).await?, 1);
    let child_count: i64 =
        sqlx::query_scalar("select count(*) from runtime_execution where parent_execution_id=$1")
            .bind(root_runtime_id)
            .fetch_one(pool)
            .await?;
    assert_eq!(child_count, 1, "exactly one repair execution may attach to the root");
    let after_consume = snapshot(fixture, gateway, root_runtime_id, provider_id).await?;
    assert!(after_consume.grant_global_consumed > after_primary.grant_global_consumed);
    assert_eq!(after_consume.posts as i64, after_consume.ledger_rows);
    assert_eq!(after_consume.posts as u64, after_consume.grant_global_consumed);
    assert_eq!(after_consume.root_ledger_rows, after_primary.root_ledger_rows);
    assert!(after_consume.child_ledger_rows > 0);
    assert_eq!(
        after_consume.grant_model_consumed,
        vec![
            ("guard-chat".to_string(), after_consume.chat_calls as u64),
            ("guard-embedding".to_string(), after_consume.embedding_calls as u64),
        ]
    );
    assert!(after_consume.chat_calls <= 8);
    assert!(after_consume.embedding_calls <= 4);
    assert_eq!(after_consume.executions, after_primary.executions + 1);
    assert!(
        after_consume.chat_calls > after_primary.chat_calls,
        "the winning consume must execute exactly one answer"
    );

    let replay = ground(
        router.clone(),
        &owner.plaintext,
        &session.id,
        "second-consume",
        QUESTION,
        REPAIR_TOP_K,
        1,
        Some(token),
        None,
    )
    .await?;
    assert_refused(&replay, "second-consume")?;
    assert_eq!(
        snapshot(fixture, gateway, root_runtime_id, provider_id).await?,
        after_consume,
        "a repeat changed executions, markers, gateway calls or the grant"
    );

    let cached_primary = ground(
        router.clone(),
        &owner.plaintext,
        &session.id,
        "cached-primary",
        QUESTION,
        REPAIR_TOP_K,
        0,
        None,
        None,
    )
    .await?;
    assert_eq!(uuid_from(&success(&cached_primary)?["executionId"])?, child_execution_id);
    assert!(repair_offer(&cached_primary).is_none());
    assert_eq!(snapshot(fixture, gateway, root_runtime_id, provider_id).await?, after_consume);

    gateway.reset_primary();
    let cache_root = ground(
        router.clone(),
        &owner.plaintext,
        &session.id,
        "cache-root",
        QUESTION,
        TOP_K,
        0,
        None,
        None,
    )
    .await?;
    let cache_root_runtime = uuid_from(&success(&cache_root)?["runtimeExecutionId"])?;
    assert_ne!(cache_root_runtime, root_runtime_id);
    let cache_offer = repair_offer(&cache_root)
        .and_then(|offer| offer["token"].as_str())
        .context("fresh cache-repair root did not publish an offer")?;
    let before_cache_repair = snapshot(fixture, gateway, cache_root_runtime, provider_id).await?;
    let cached_repair = ground(
        router.clone(),
        &owner.plaintext,
        &session.id,
        "cached-repair",
        QUESTION,
        REPAIR_TOP_K,
        1,
        Some(cache_offer),
        None,
    )
    .await?;
    assert_eq!(uuid_from(&success(&cached_repair)?["executionId"])?, child_execution_id);
    assert!(repair_offer(&cached_repair).is_none());
    let mut expected = before_cache_repair;
    expected.consumed_markers += 1;
    assert_eq!(expected.children, 0);
    assert_eq!(snapshot(fixture, gateway, cache_root_runtime, provider_id).await?, expected);
    let cached_repeat = ground(
        router.clone(),
        &owner.plaintext,
        &session.id,
        "cached-repeat",
        QUESTION,
        REPAIR_TOP_K,
        1,
        Some(cache_offer),
        None,
    )
    .await?;
    assert_refused(&cached_repeat, "cached-repeat")?;
    assert_eq!(snapshot(fixture, gateway, cache_root_runtime, provider_id).await?, expected);

    // A transient provider failure is never eligible for an offer.
    let markers_before: i64 =
        sqlx::query_scalar("select count(*) from runtime_policy_decision where reason_code=$1")
            .bind(OFFER_MARKER)
            .fetch_one(pool)
            .await?;
    gateway.fail_answers.store(true, Ordering::SeqCst);
    let transient = ground(
        router.clone(),
        &owner.plaintext,
        &session.id,
        "transient",
        "What is the lantern brightness?",
        TOP_K,
        0,
        None,
        None,
    )
    .await;
    gateway.fail_answers.store(false, Ordering::SeqCst);
    let transient = transient?;
    assert_eq!(transient["result"]["isError"], json!(true), "the fixture must fail the answer");
    assert!(repair_offer(&transient).is_none(), "a transient failure published an offer");
    let markers_after: i64 =
        sqlx::query_scalar("select count(*) from runtime_policy_decision where reason_code=$1")
            .bind(OFFER_MARKER)
            .fetch_one(pool)
            .await?;
    assert_eq!(markers_after, markers_before, "a transient failure appended an offer marker");

    // Without a required financial scope the same incomplete turn must publish
    // no offer, and a repair token must be rejected rather than ignored.
    gateway.reset_primary();
    fixture.state.settings.financial_required_provider_id = None;
    fixture.state.settings.financial_required_scope_id = None;
    fixture.state.settings.financial_required_policy_fingerprint = None;
    *gateway.admission.write().map_err(|_| anyhow!("admission lock poisoned"))? =
        Arc::new(FinancialDispatchAdmission::new(pool.clone(), None, true));
    fixture.state.dispatch_admission =
        Arc::new(FinancialDispatchAdmission::new(pool.clone(), None, true));
    let unguarded_router =
        Router::new().nest("/v1", mcp::router()).with_state(fixture.state.clone());
    let unguarded = ground(
        unguarded_router.clone(),
        &owner.plaintext,
        &session.id,
        "unguarded",
        "What is the lantern brightness?",
        TOP_K,
        0,
        None,
        None,
    )
    .await?;
    let unguarded_structured = success(&unguarded)?;
    assert_eq!(
        unguarded_structured["repairPolicy"]["required"],
        json!(true),
        "the unguarded fixture turn must still be incomplete"
    );
    assert!(
        repair_offer(&unguarded).is_none(),
        "an absent required financial scope published a repair offer"
    );
    let before_unguarded_repair = snapshot(fixture, gateway, root_runtime_id, provider_id).await?;
    let unguarded_repair = ground(
        unguarded_router,
        &owner.plaintext,
        &session.id,
        "unguarded-repair",
        QUESTION,
        REPAIR_TOP_K,
        1,
        Some(token),
        None,
    )
    .await?;
    assert_refused(&unguarded_repair, "unguarded-token")?;
    assert_eq!(
        snapshot(fixture, gateway, root_runtime_id, provider_id).await?,
        before_unguarded_repair
    );

    terminate_session(router.clone(), MCP_PATH, &owner.plaintext, &session.id).await?;
    eprintln!(
        "guarded_repair parent_primary={primary_execution_id} root_runtime={root_runtime_id} \
         repair_child={child_execution_id} surface=mcp child_parent={root_runtime_id} \
         markers=offered:1/consumed:1 refused_unchanged=9 unguarded_refused=1 \
         race_winners={winners} cache_repair_consumed_without_child_or_send=1 \
         document={} revision={} chunk={} gateway_chat={} gateway_embedding={} \
         ledger_rows={} grant_consumed={}",
        source.document_id,
        source.revision_id,
        source.chunk_id,
        after_consume.chat_calls,
        after_consume.embedding_calls,
        after_consume.ledger_rows,
        after_consume.grant_global_consumed,
    );
    Ok(())
}

fn expired_offer(fixture: &QueryGroundingAppFixture, token: &str) -> Result<String> {
    let (root, envelope) = token.split_once('.').context("missing repair envelope")?;
    let root_id = Uuid::parse_str(root)?;
    let cipher = &fixture.state.credential_cipher;
    let plaintext = cipher.decrypt(SecretPurpose::McpGroundedRepair, root_id, envelope)?;
    let mut payload: Value = serde_json::from_str(plaintext.expose_secret())?;
    anyhow::ensure!(payload.get("expires_at").is_some(), "missing sealed expiry");
    payload["expires_at"] = json!(ironrag_contracts::Timestamp::now() - SignedDuration::seconds(1));
    let expired =
        cipher.encrypt(SecretPurpose::McpGroundedRepair, root_id, &payload.to_string())?;
    Ok(format!("{root}.{}", expired.as_str()))
}

#[allow(clippy::too_many_arguments)]
async fn ground(
    router: Router,
    token: &str,
    session_id: &str,
    id: &str,
    query: &str,
    top_k: u64,
    sequence_attempt: u8,
    repair_token: Option<&str>,
    history: Option<Value>,
) -> Result<Value> {
    let mut arguments = json!({
        "query": query,
        "responseProfile": "compact",
        "maxReferences": 8,
        "topK": top_k,
        "sequenceAttempt": sequence_attempt,
    });
    if let Some(history) = history {
        arguments["conversationTurns"] = history;
    }
    call_tool(router, token, session_id, id, "grounded_answer", arguments, repair_token).await
}

async fn call_tool(
    router: Router,
    token: &str,
    session_id: &str,
    id: &str,
    name: &str,
    arguments: Value,
    repair_token: Option<&str>,
) -> Result<Value> {
    let mut params = json!({"name": name, "arguments": arguments});
    if let Some(repair_token) = repair_token {
        params["_meta"] = json!({ (REPAIR_META_KEY): repair_token });
    }
    let response = post_session_json(
        router,
        MCP_PATH,
        token,
        session_id,
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params}),
    )
    .await?;
    rpc_json_ok(response).await
}

async fn rpc_json_ok(response: axum::response::Response) -> Result<Value> {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 256 * 1024).await?;
    ensure!(status == StatusCode::OK, "unexpected test transport status {status}");
    Ok(serde_json::from_slice(&bytes)?)
}

fn success(reply: &Value) -> Result<&Value> {
    let result = reply
        .get("result")
        .with_context(|| format!("JSON-RPC error code: {}", reply["error"]["code"]))?;
    ensure!(
        result.get("isError") == Some(&Value::Bool(false)),
        "unexpected synthetic tool error kind: {}",
        result["structuredContent"]["errorKind"]
    );
    result.get("structuredContent").context("tool result has no structuredContent")
}

fn repair_offer(reply: &Value) -> Option<&Value> {
    let offer = &reply["result"]["_meta"][REPAIR_META_KEY];
    (!offer.is_null()).then_some(offer)
}

fn assert_refused(reply: &Value, label: &str) -> Result<()> {
    let is_error = reply["result"]["isError"].as_bool() == Some(true);
    ensure!(is_error || reply.get("error").is_some(), "{label} was not refused");
    ensure!(repair_offer(reply).is_none(), "{label} published a repair offer");
    Ok(())
}

fn uuid_from(value: &Value) -> Result<Uuid> {
    Uuid::parse_str(value.as_str().context("expected a UUID string")?).map_err(Into::into)
}

async fn marker_count(
    pool: &sqlx::PgPool,
    runtime_execution_id: Uuid,
    reason: &str,
) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "select count(*) from runtime_policy_decision where runtime_execution_id=$1 \
         and target_kind='tool_request' and decision_kind='allow' and reason_code=$2",
    )
    .bind(runtime_execution_id)
    .bind(reason)
    .fetch_one(pool)
    .await?)
}

#[derive(Debug, PartialEq, Eq)]
struct GuardSnapshot {
    chat_calls: usize,
    embedding_calls: usize,
    posts: usize,
    ledger_rows: i64,
    root_ledger_rows: i64,
    child_ledger_rows: i64,
    executions: i64,
    children: i64,
    offered_markers: i64,
    consumed_markers: i64,
    grant_global_consumed: u64,
    grant_model_consumed: Vec<(String, u64)>,
}

async fn snapshot(
    fixture: &QueryGroundingAppFixture,
    gateway: &GuardGateway,
    root_runtime_id: Uuid,
    provider_id: Uuid,
) -> Result<GuardSnapshot> {
    let pool = &fixture.state.persistence.postgres;
    let (chat_calls, embedding_calls) = gateway.calls();
    let ledger_rows: i64 = sqlx::query_scalar(
        "select count(*) from billing_provider_call where runtime_execution_id in \
         (select id from runtime_execution where id=$1 or parent_execution_id=$1)",
    )
    .bind(root_runtime_id)
    .fetch_one(pool)
    .await?;
    let root_ledger_rows: i64 = sqlx::query_scalar(
        "select count(*) from billing_provider_call where runtime_execution_id=$1",
    )
    .bind(root_runtime_id)
    .fetch_one(pool)
    .await?;
    let executions: i64 =
        sqlx::query_scalar("select count(*) from query_execution").fetch_one(pool).await?;
    let children: i64 =
        sqlx::query_scalar("select count(*) from runtime_execution where parent_execution_id=$1")
            .bind(root_runtime_id)
            .fetch_one(pool)
            .await?;
    let grant = load_grant(pool, provider_id).await?;
    let mut grant_model_consumed: Vec<_> =
        grant.models.into_iter().map(|(model, allowance)| (model, allowance.consumed)).collect();
    grant_model_consumed.sort();
    Ok(GuardSnapshot {
        chat_calls,
        embedding_calls,
        posts: gateway.posts.load(Ordering::SeqCst),
        ledger_rows,
        root_ledger_rows,
        child_ledger_rows: ledger_rows - root_ledger_rows,
        executions,
        children,
        offered_markers: marker_count(pool, root_runtime_id, OFFER_MARKER).await?,
        consumed_markers: marker_count(pool, root_runtime_id, CONSUMED_MARKER).await?,
        grant_global_consumed: grant.global_consumed,
        grant_model_consumed,
    })
}

async fn load_grant(pool: &sqlx::PgPool, provider_id: Uuid) -> Result<FinancialAdmission> {
    let value: Option<Value> = sqlx::query_scalar(
        "select capability_flags_json -> 'financialAdmission' from ai_provider_catalog where id=$1",
    )
    .bind(provider_id)
    .fetch_one(pool)
    .await?;
    serde_json::from_value(value.context("fixture grant disappeared")?).map_err(Into::into)
}
