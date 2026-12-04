use std::{
    collections::{BTreeMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Request, StatusCode, header},
};
use chrono::Utc;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

use ironrag_backend::{
    app::seed_clean_v1_ai_catalog,
    domains::{ai::AiBindingPurpose, query::SemanticRerankMode},
    infra::{
        knowledge_rows::{KNOWLEDGE_CHUNK_VECTOR_KIND, KnowledgeChunkVectorRow},
        repositories::{
            ai_repository, catalog_repository,
            content_chunk_repository::{NewContentChunkProjection, replace_chunks_with_projection},
            iam_repository,
        },
    },
    integrations::llm::{
        ChatCompletionStatus, ChatRequest, ChatResponse, EmbeddingBatchRequest,
        EmbeddingBatchResponse, EmbeddingRequest, EmbeddingResponse, LlmGateway, ToolUseRequest,
        ToolUseResponse, VisionRequest, VisionResponse,
    },
    interfaces::http::{mcp, query, router_support::ApiError},
    services::query::llm_context_debug::{AgentStopReason, load_snapshot},
    shared::{
        provider_send::{current_send_attribution, current_send_scope},
        secret_encryption::SecretPurpose,
    },
};
use ironrag_contracts::assistant::{
    AssistantAnswerDisposition, AssistantExecutionDetail,
    semantic_verification::{
        SemanticClaimSupport, SemanticCompleteness, SemanticSourceLocator,
        SemanticVerificationOutcome,
    },
};

use super::{
    AuthoritativeEvidenceSeed, QueryGroundingAppFixture, StructuredBlockRowSeed,
    sample_structured_block_row,
};
use crate::{
    iam_token_support::mint_api_token,
    mcp_tool_call_support::{self, initialize_session, post_session_json, terminate_session},
};

const QUESTION: &str = "How do I configure the lantern brightness?";
const FIRST_ANSWER: &str = "1. Open the lantern settings.";
const SECOND_ANSWER: &str = "1. Open the lantern settings.\n2. Set brightness to medium.";
const CONTENT: &str =
    "Lantern brightness is configurable. Open the lantern settings. Set brightness to medium.";
const EMBEDDING: [f32; 3] = [1.0, 0.0, 0.0];
const TOP_K: u64 = 5;

// A supported, procedurally complete draft that omits one essential caveat.
// The caveat lives in the same authorized source, so the completeness revision
// can add it without re-retrieving or widening topK.
const CAVEAT: &str = "The brightness setting applies only in local mode.";
const CAVEAT_CONTENT: &str = "Lantern brightness is configurable. Open the lantern settings. Set brightness to medium. The brightness setting applies only in local mode.";
const CAVEAT_DRAFT_ANSWER: &str = "1. Open the lantern settings.\n2. Set brightness to medium.";
const CAVEAT_REVISED_ANSWER: &str = "1. Open the lantern settings.\n2. Set brightness to medium.\nThe brightness setting applies only in local mode.";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum RepairCase {
    #[default]
    ProcedureStep,
    CompletenessCaveat,
}

#[derive(Clone, Debug)]
struct SendObservation {
    call_kind: String,
    owning_execution_id: Option<Uuid>,
    provider_call_id: Option<Uuid>,
    input_sha256: Option<String>,
}

#[derive(Default)]
struct RepairGateway {
    case: RepairCase,
    primary_child: Mutex<Option<Uuid>>,
    sends: Mutex<Vec<SendObservation>>,
    verifications: Mutex<Vec<VerificationObservation>>,
    revision_prompts: Mutex<Vec<String>>,
}

impl RepairGateway {
    fn for_case(case: RepairCase) -> Self {
        Self { case, ..Self::default() }
    }

    fn records_receipt(&self) -> bool {
        self.case == RepairCase::CompletenessCaveat
    }

    fn record_send(&self, kind: &str, input: Option<&str>) -> Result<()> {
        if self.records_receipt() {
            let attribution = current_send_attribution();
            self.sends.lock().map_err(|_| anyhow!("fixture send log poisoned"))?.push(
                SendObservation {
                    call_kind: kind.to_string(),
                    owning_execution_id: attribution.as_ref().map(|call| call.owning_execution_id),
                    provider_call_id: current_send_scope().map(|scope| scope.logical_id()),
                    input_sha256: input.map(|value| hex::encode(Sha256::digest(value.as_bytes()))),
                },
            );
        }
        Ok(())
    }

    fn record_verification(&self, observation: VerificationObservation) -> Result<()> {
        if self.records_receipt() {
            self.verifications
                .lock()
                .map_err(|_| anyhow!("fixture verification log poisoned"))?
                .push(observation);
        }
        Ok(())
    }

    fn record_revision_prompt(&self, prompt: String) -> Result<()> {
        if self.records_receipt() {
            self.revision_prompts
                .lock()
                .map_err(|_| anyhow!("fixture revision log poisoned"))?
                .push(prompt);
        }
        Ok(())
    }

    fn sends(&self) -> Result<Vec<SendObservation>> {
        Ok(self.sends.lock().map_err(|_| anyhow!("fixture send log poisoned"))?.clone())
    }

    fn verifications(&self) -> Result<Vec<VerificationObservation>> {
        Ok(self
            .verifications
            .lock()
            .map_err(|_| anyhow!("fixture verification log poisoned"))?
            .clone())
    }

    fn revision_prompts(&self) -> Result<Vec<String>> {
        Ok(self
            .revision_prompts
            .lock()
            .map_err(|_| anyhow!("fixture revision log poisoned"))?
            .clone())
    }

    fn answer(&self) -> Result<&'static str> {
        let call =
            current_send_attribution().context("fixture answer without execution attribution")?;
        match self.case {
            RepairCase::ProcedureStep => {
                if call.call_kind == "query_agent" {
                    return Ok("");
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
                // Retries and preflight escalation in one child must see the same answer.
                let mut primary = self
                    .primary_child
                    .lock()
                    .map_err(|_| anyhow!("fixture answer state poisoned"))?;
                let first =
                    *primary.get_or_insert(call.owning_execution_id) == call.owning_execution_id;
                Ok(if first { FIRST_ANSWER } else { SECOND_ANSWER })
            }
            RepairCase::CompletenessCaveat => match call.call_kind.as_str() {
                "query_answer" => Ok(CAVEAT_DRAFT_ANSWER),
                "query_answer_literal_revision" => Ok(CAVEAT_REVISED_ANSWER),
                other => bail!("unexpected completeness fixture answer call kind: {other}"),
            },
        }
    }
}

#[async_trait]
impl LlmGateway for RepairGateway {
    async fn generate(&self, mut request: ChatRequest) -> Result<ChatResponse> {
        let schema = request
            .response_format
            .as_ref()
            .and_then(|format| format.pointer("/json_schema/name").and_then(Value::as_str));
        let output_text = match schema {
            Some("query_ir") => {
                self.record_send("query_compile", None)?;
                json!({
                    "act": "configure_how",
                    "scope": "single_document",
                    "language": "en",
                    "target_types": ["procedure"],
                    "retrieval_query": "configure lantern brightness",
                    "confidence": 0.9
                })
                .to_string()
            }
            Some("semantic_verification") => {
                self.record_send("query_answer_semantic_verification", None)?;
                match verify_fixture_answer(self, &request.prompt) {
                    Ok(verdict) => verdict,
                    Err(error) => {
                        eprintln!("synthetic verifier refused a unit: {error:#}");
                        return Err(error);
                    }
                }
            }
            None => match current_send_attribution().as_ref().map(|call| call.call_kind.as_str()) {
                Some("query_hyde") => {
                    self.record_send("query_hyde", None)?;
                    match self.case {
                        RepairCase::ProcedureStep => CONTENT.to_string(),
                        RepairCase::CompletenessCaveat => CAVEAT_CONTENT.to_string(),
                    }
                }
                Some("query_answer") => {
                    self.record_send("query_answer", Some(&request.prompt))?;
                    self.answer()?.to_string()
                }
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
        let call_kind = current_send_attribution()
            .as_ref()
            .map(|call| call.call_kind.clone())
            .unwrap_or_default();
        let user_input = request
            .messages
            .last()
            .filter(|message| message.role == "user")
            .and_then(|message| message.content.as_deref());
        self.record_send(&call_kind, user_input)?;
        if call_kind == "query_answer_literal_revision" {
            let prompt = request
                .messages
                .iter()
                .filter_map(|message| message.content.as_deref())
                .collect::<Vec<_>>()
                .join("\n");
            self.record_revision_prompt(prompt)?;
        }
        Ok(ToolUseResponse {
            provider_kind: std::mem::take(&mut request.provider_kind),
            model_name: std::mem::take(&mut request.model_name),
            output_text: self.answer()?.to_string(),
            tool_calls: Vec::new(),
            finish_reason: Some("stop".to_string()),
            usage_json: json!({}),
            reasoning_content: None,
        })
    }

    async fn embed(&self, mut request: EmbeddingRequest) -> Result<EmbeddingResponse> {
        self.record_send("query_embedding", Some(&request.input))?;
        Ok(EmbeddingResponse {
            provider_kind: std::mem::take(&mut request.provider_kind),
            model_name: std::mem::take(&mut request.model_name),
            dimensions: EMBEDDING.len(),
            embedding: EMBEDDING.to_vec(),
            usage_json: json!({}),
        })
    }

    async fn embed_many(&self, _: EmbeddingBatchRequest) -> Result<EmbeddingBatchResponse> {
        bail!("batch embedding is not used for the repair fixture")
    }

    async fn vision_extract(&self, _: VisionRequest) -> Result<VisionResponse> {
        bail!("vision is not used for the repair fixture")
    }
}

#[derive(Clone, Debug)]
struct VerificationObservation {
    execution_id: String,
    question_sha256: String,
    manifest_sha256: String,
    answer_sha256: String,
    completeness: String,
}

fn verify_fixture_answer(gateway: &RepairGateway, prompt: &str) -> Result<String> {
    let case = gateway.case;
    let request: Value = serde_json::from_str(prompt)?;
    let sources = request["sources"].as_array().context("fixture verification sources")?;
    let units = request["units"].as_array().context("fixture verification units")?;
    let source_text = match case {
        RepairCase::ProcedureStep => CONTENT,
        RepairCase::CompletenessCaveat => CAVEAT_CONTENT,
    };
    let mut verdicts = Vec::with_capacity(units.len());
    let mut procedure_complete = false;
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
            .map(|line| line.trim())
            .filter(|line| !line.is_empty())
            .map(|line| {
                line.strip_prefix("1. ").or_else(|| line.strip_prefix("2. ")).unwrap_or(line)
            })
            .collect();
        ensure!(
            !steps.is_empty() && steps.iter().all(|step| source_text.contains(step)),
            "fixture unit is not supported by the source: {text:?}"
        );
        procedure_complete |= steps.contains(&"Set brightness to medium.");
        let mut passage_ids = std::collections::BTreeSet::new();
        for step in steps {
            let passage_id = sources
                .iter()
                .filter_map(|source| source["passages"].as_array())
                .flatten()
                .find(|p| p["text"].as_str().is_some_and(|body| body.contains(step)))
                .and_then(|p| p["passageId"].as_str())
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

    let (completeness, caveats) = match case {
        RepairCase::ProcedureStep => {
            (if procedure_complete { "complete" } else { "undetermined" }, json!([]))
        }
        RepairCase::CompletenessCaveat => {
            let caveat_present = units
                .iter()
                .filter_map(|unit| unit["text"].as_str())
                .any(|text| text.contains(CAVEAT));
            if caveat_present {
                ("complete", json!([]))
            } else {
                let caveat_passage = sources
                    .iter()
                    .filter_map(|source| source["passages"].as_array())
                    .flatten()
                    .find(|p| p["text"].as_str().is_some_and(|body| body.contains(CAVEAT)))
                    .and_then(|p| p["passageId"].as_str())
                    .with_context(|| "fixture caveat passage is missing")?;
                (
                    "missing_essential_caveats",
                    json!([{
                        "description": CAVEAT,
                        "evidence": [{"passageId": caveat_passage}]
                    }]),
                )
            }
        }
    };

    if gateway.records_receipt() {
        gateway.record_verification(VerificationObservation {
            execution_id: current_send_attribution()
                .as_ref()
                .map(|call| call.owning_execution_id.to_string())
                .unwrap_or_default(),
            question_sha256: request["questionSha256"].as_str().unwrap_or_default().to_string(),
            manifest_sha256: request["evidenceManifestSha256"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            answer_sha256: request["checkedAnswerSha256"].as_str().unwrap_or_default().to_string(),
            completeness: completeness.to_string(),
        })?;
    }

    Ok(json!({
        "protocolVersion": request["protocolVersion"],
        "questionSha256": request["questionSha256"],
        "checkedAnswerSha256": request["checkedAnswerSha256"],
        "evidenceManifestSha256": request["evidenceManifestSha256"],
        "units": verdicts,
        "completeness": completeness,
        "missingCaveats": caveats,
        "responseClassification": "factual_answer"
    })
    .to_string())
}

async fn bind_provider(fixture: &QueryGroundingAppFixture) -> Result<String> {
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
        "repair-fixture-not-a-provider-key",
    )?;
    let account = ai_repository::create_account(
        pool,
        ai_repository::NewAiAccount {
            account_id,
            scope_kind: "workspace",
            workspace_id: Some(fixture.workspace_id),
            library_id: None,
            provider_catalog_id: provider.id,
            label: "Repair fixture",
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
                account_id: account.id,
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
    Ok(binding.embedding_execution_profile_key())
}

struct SourcePin {
    document_id: Uuid,
    revision_id: Uuid,
    chunk_id: Uuid,
}

async fn seed_search(
    fixture: &QueryGroundingAppFixture,
    profile_key: String,
    content: &str,
    text_checksum: &str,
) -> Result<SourcePin> {
    let (document_id, revision_id) = (Uuid::now_v7(), Uuid::now_v7());
    let now = Utc::now();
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
    let projection = NewContentChunkProjection {
        workspace_id: fixture.workspace_id,
        library_id: fixture.library_id,
        document_id,
        revision_id,
        chunk_index: 0,
        start_offset: 0,
        end_offset: i32::try_from(content.chars().count())?,
        token_count: Some(i32::try_from(content.split_whitespace().count())?),
        chunk_kind: Some("paragraph".to_owned()),
        content_text: content.to_owned(),
        normalized_text: content.to_owned(),
        text_checksum: text_checksum.to_owned(),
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
        query_text: content,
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

pub(super) async fn check_final_repair_readback() -> Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_test_writer()
        .try_init();
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    fixture.state.llm_gateway = Arc::new(RepairGateway::default());
    let result = Box::pin(observe_repair(&fixture)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

async fn observe_repair(fixture: &QueryGroundingAppFixture) -> Result<()> {
    let state = &fixture.state;
    let pool = &state.persistence.postgres;
    let profile_key = bind_provider(fixture).await?;
    let source = seed_search(fixture, profile_key, CONTENT, "repair-fixture-lantern").await?;
    let actor =
        iam_repository::create_principal(pool, "user", "Repair search observer", None).await?;
    let auth = crate::iam_token_support::scoped_workspace_auth(
        actor.id,
        fixture.workspace_id,
        &["query_run", "query_read"],
    );
    let response = Box::pin(query::create_session_turn(
        auth.clone(),
        State(state.clone()),
        Path(fixture.conversation_id),
        HeaderMap::from_iter([(header::ACCEPT, HeaderValue::from_static("text/event-stream"))]),
        axum::Json(serde_json::from_value(json!({"contentText": QUESTION, "topK": TOP_K}))?),
    ))
    .await
    .map_err(|error| anyhow!("{error}"))?;
    ensure!(response.status() == StatusCode::OK, "SSE response status: {}", response.status());
    let parent_id = Uuid::parse_str(
        response
            .headers()
            .get("x-ironrag-query-execution-id")
            .context("SSE response is missing its execution ID")?
            .to_str()?,
    )?;
    let bytes = tokio::time::timeout(
        Duration::from_secs(30),
        axum::body::to_bytes(response.into_body(), 256 * 1024),
    )
    .await??;
    let mut failure = None;
    let mut completion = None;
    let mut finished_children = BTreeMap::new();
    for data in std::str::from_utf8(&bytes)?.lines().filter_map(|line| line.strip_prefix("data: "))
    {
        let event: Value = serde_json::from_str(data)?;
        if event["type"] == "failed" {
            ensure!(failure.replace(event).is_none(), "SSE emitted failure twice");
        } else if event["type"] == "completed" {
            ensure!(completion.replace(event).is_none(), "SSE emitted completion twice");
        } else {
            let activity = &event["event"];
            if event["type"] == "activity"
                && activity["type"] == "tool_call_finished"
                && activity["tool_name"] == "grounded_answer"
            {
                let iteration = usize::try_from(
                    activity["iteration"].as_u64().context("tool activity iteration")?,
                )?;
                ensure!(
                    activity["is_error"] == false,
                    "grounded_answer tool error in iteration {iteration}"
                );
                let child = Uuid::parse_str(
                    activity["child_execution_id"].as_str().with_context(|| {
                        format!("iteration {iteration} has no child ID before evidence admission")
                    })?,
                )?;
                ensure!(
                    finished_children.insert(iteration, child).is_none(),
                    "duplicate grounded_answer activity for iteration {iteration}"
                );
            }
        }
    }
    let parent = load_snapshot(pool, parent_id).await?.context("parent snapshot")?;
    let attempts = parent
        .iterations
        .iter()
        .flat_map(|iteration| {
            iteration.response_tool_calls.iter().filter(|call| call.name == "grounded_answer").map(
                move |call| {
                    (iteration.iteration, iteration.child_query_execution_ids.as_slice(), call)
                },
            )
        })
        .collect::<Vec<_>>();
    ensure!(
        finished_children.len() == 2,
        "expected two pre-admission tool events: {finished_children:?}"
    );
    if attempts.len() != 2 {
        let outcomes: Vec<_> = attempts
            .iter()
            .map(|(iteration, children, call)| {
                let result =
                    call.result_json.as_ref().and_then(|value| value.get("structuredContent"));
                (
                    iteration,
                    children,
                    call.is_error,
                    result.map(|row| &row["completion"]),
                    result.map(|row| &row["answerBody"]),
                )
            })
            .collect();
        bail!("expected a primary and one repair, found {}: {outcomes:?}", attempts.len());
    }
    let mut seen = HashSet::from([parent_id]);
    let mut previous_top_k = 0;
    let mut final_child_id = None;
    for (attempt, (iteration, retained_children, call)) in attempts.into_iter().enumerate() {
        let child_id = finished_children
            .remove(&iteration)
            .with_context(|| format!("missing SSE child ID for iteration {iteration}"))?;
        assert!(seen.insert(child_id), "attempt {attempt} reused an execution ID");
        ensure!(
            retained_children == [child_id],
            "iteration {iteration} did not retain child {child_id} after evidence admission"
        );
        ensure!(!call.is_error, "grounded_answer attempt {attempt} failed: {:?}", call.result_json);
        let arguments: Value = serde_json::from_str(&call.arguments_json)?;
        eprintln!(
            "parent={parent_id} child={child_id} iteration={iteration} sequenceAttempt={} topK={} retained_after_admission={}",
            arguments["sequenceAttempt"],
            arguments["topK"],
            !retained_children.is_empty()
        );
        assert_eq!(arguments["query"], QUESTION);
        assert_eq!(arguments["responseProfile"], "compact");
        assert_eq!(arguments["sequenceAttempt"], attempt);
        let top_k = arguments["topK"].as_u64().context("effective topK")?;
        let result = call
            .result_json
            .as_ref()
            .and_then(|value| value.get("structuredContent"))
            .context("grounded_answer structured result")?;
        eprintln!(
            "child_gate={}",
            json!({
                "child": child_id,
                "attempt": attempt,
                "readiness": result["readiness"],
                "sequenceBudget": result["sequenceBudget"],
                "warningCodes": result["warnings"].as_array().into_iter().flatten()
                    .filter_map(|warning| warning["code"].as_str()).collect::<Vec<_>>(),
                "semanticStatus": result["semanticVerification"]["outcome"]["status"],
                "semanticReason": result["semanticVerification"]["outcome"]["reason"],
                "semanticCode": result["semanticVerification"]["outcome"]["code"],
                "semanticSupport": result["semanticVerification"]["outcome"]["claimSupport"],
                "semanticCompleteness": result["semanticVerification"]["outcome"]["completeness"]
            })
        );
        if attempt == 0 {
            assert_eq!(top_k, TOP_K);
            assert_eq!(result["completion"]["reason"], "procedure_incomplete");
            assert_eq!(result["repairPolicy"]["required"], true);
        } else {
            assert!(top_k > previous_top_k, "repair did not expand topK");
            assert_eq!(result["executionId"], json!(child_id));
            assert_eq!(result["completion"]["complete"], true);
            assert_eq!(result["answerBody"], SECOND_ANSWER);
            final_child_id = Some(child_id);
        }
        previous_top_k = top_k;
        let child = load_snapshot(pool, child_id)
            .await?
            .with_context(|| format!("snapshot for grounded_answer child {child_id}"))?;
        assert_eq!(child.execution_id, child_id);
        assert_eq!(child.library_id, fixture.library_id);
        assert_eq!(child.query_ir.context("child compiled query IR")?["act"], "configure_how");
        for lane in ["retrieve.vector", "retrieve.lexical"] {
            let span = child
                .spans
                .iter()
                .find(|span| span.name == lane && span.kind == "lane")
                .with_context(|| {
                    format!("attempt {attempt} child {child_id}: missing executed {lane} span")
                })?;
            let rows = span.rows.context("executed lane row count")?;
            eprintln!("child={child_id} lane={lane} hydrated_hits={rows}");
            ensure!(rows > 0, "child {child_id}: no hydrated hits from {lane}");
        }
    }
    assert!(finished_children.is_empty());
    ensure!(failure.is_none(), "SSE did not deliver final repair for {parent_id}: {failure:?}");
    let completion = completion.context("SSE never delivered the completed repair")?;
    let streamed: AssistantExecutionDetail = serde_json::from_value(completion["detail"].clone())?;
    let stop = parent.agent_loop.context("parent loop metadata")?;
    assert_eq!(stop.tool_call_count, 2);

    let axum::Json(detail) =
        Box::pin(query::get_execution(auth.clone(), State(state.clone()), Path(parent_id)))
            .await
            .map_err(|error| anyhow!("{error}"))?;
    assert_eq!(detail.execution.id, parent_id);
    assert_eq!(streamed.execution.id, parent_id);
    assert_pinned_answer(&streamed, &source, SECOND_ANSWER, CONTENT)
        .context("SSE repaired answer and evidence")?;
    assert_eq!(detail.execution.conversation_id, fixture.conversation_id);
    assert_eq!(detail.request_turn.as_ref().context("persisted request")?.content_text, QUESTION);
    assert_eq!(detail.response_turn, streamed.response_turn);
    assert_eq!(detail.execution.failure_code, None);
    assert_eq!(detail.runtime_summary.lifecycle_state, "completed");
    let outsider =
        iam_repository::create_principal(pool, "user", "Other workspace reader", None).await?;
    let outsider_auth = crate::iam_token_support::scoped_workspace_auth(
        outsider.id,
        Uuid::now_v7(),
        &["query_read"],
    );
    let denied =
        Box::pin(query::get_execution(outsider_auth, State(state.clone()), Path(parent_id))).await;
    assert!(matches!(denied, Err(ApiError::Unauthorized)));
    eprintln!(
        "accepted={parent_id} stop={:?} owner_get=200 outsider_get=401 response_turn={:?} disposition={:?}",
        stop.stopped_reason,
        detail.response_turn.as_ref().map(|turn| turn.id),
        detail.answer_disposition
    );
    assert_eq!(stop.stopped_reason, AgentStopReason::FinalAnswer);
    assert_eq!(parent.final_answer.as_deref(), Some(SECOND_ANSWER));
    let parent_turn_id = assert_pinned_answer(&detail, &source, SECOND_ANSWER, CONTENT)?;

    let child_id = final_child_id.context("final repair child")?;
    let axum::Json(child) =
        Box::pin(query::get_execution(auth, State(state.clone()), Path(child_id)))
            .await
            .map_err(|error| anyhow!("{error}"))?;
    assert_eq!(child.execution.id, child_id);
    let child_turn_id = assert_pinned_answer(&child, &source, SECOND_ANSWER, CONTENT)?;
    assert_ne!(parent_turn_id, child_turn_id);
    assert_eq!(
        detail.semantic_verification.as_ref().context("parent report")?.sources,
        child.semantic_verification.as_ref().context("final child report")?.sources
    );
    eprintln!(
        "accepted={parent_id} final_child={child_id} stop=final_answer response_turn={parent_turn_id} child_turn={child_turn_id} document={} revision={} chunk={} owner_get=200 outsider_get=401",
        source.document_id, source.revision_id, source.chunk_id
    );
    Ok(())
}

fn assert_pinned_answer(
    detail: &AssistantExecutionDetail,
    expected: &SourcePin,
    expected_body: &str,
    expected_content: &str,
) -> Result<Uuid> {
    assert_eq!(detail.answer_disposition, AssistantAnswerDisposition::FactualReady);
    let turn = detail.response_turn.as_ref().context("persisted response turn")?;
    assert_eq!(turn.execution_id, Some(detail.execution.id));
    assert_eq!(turn.content_text, expected_body);
    let [reference] = detail.chunk_references.as_slice() else {
        bail!("expected one chunk reference: {:?}", detail.chunk_references)
    };
    assert_eq!(reference.document_id, Some(expected.document_id));
    assert_eq!(reference.revision_id, Some(expected.revision_id));
    assert_eq!(reference.chunk_id, expected.chunk_id);
    let report = detail.semantic_verification.as_ref().context("persisted semantic report")?;
    let answer_hash = hex::encode(Sha256::digest(turn.content_text.as_bytes()));
    assert_eq!(report.visible_answer_sha256.as_deref(), Some(answer_hash.as_str()));
    let [source] = report.sources.as_slice() else {
        bail!("expected one selected source in semantic report: {:?}", report.sources)
    };
    assert_eq!(source.document_id, expected.document_id);
    assert_eq!(source.document_revision_id, expected.revision_id);
    assert_eq!(source.locator, SemanticSourceLocator::Chunk { chunk_id: expected.chunk_id });
    assert_eq!(source.text, expected_content);
    let SemanticVerificationOutcome::Completed { assessment } = &report.outcome else {
        bail!("semantic verifier did not complete: {:?}", report.outcome)
    };
    assert_eq!(assessment.claim_support, SemanticClaimSupport::Supported);
    assert_eq!(assessment.completeness, SemanticCompleteness::Complete);
    let mut links = 0;
    for link in assessment.units.iter().flat_map(|unit| &unit.evidence) {
        assert_eq!(link.source_id, source.source_id);
        assert_eq!(source.text.get(link.span.start..link.span.end), Some(link.quote.as_str()));
        links += 1;
    }
    ensure!(links > 0, "verified response has no exact evidence links");
    Ok(turn.id)
}

const MCP_PATH: &str = "/v1/mcp";

pub(super) async fn check_external_repair() -> Result<()> {
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    fixture.state.llm_gateway = Arc::new(RepairGateway::default());
    let result = Box::pin(observe_external_repair(&fixture)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

async fn observe_external_repair(fixture: &QueryGroundingAppFixture) -> Result<()> {
    let profile_key = bind_provider(fixture).await?;
    let source = seed_search(fixture, profile_key, CONTENT, "repair-fixture-lantern").await?;
    let state = &fixture.state;
    let pool = &state.persistence.postgres;
    let owner = mint_api_token(
        pool,
        Some(fixture.workspace_id),
        "workspace",
        "Synthetic external MCP reader",
        &["query_run", "query_read", "library_read", "document_read"],
    )
    .await?;
    let router =
        Router::new().nest("/v1", mcp::router().merge(query::router())).with_state(state.clone());
    let session =
        initialize_session(router.clone(), MCP_PATH, &owner.plaintext, "repair-init").await?;
    let result = Box::pin(async {
        let mut executions = HashSet::new();
        let mut answer_id = None;
        for (attempt, top_k, expected_body, expected_outcome, remaining) in [
            (0, TOP_K, FIRST_ANSWER, "repair", 1),
            (1, 24, SECOND_ANSWER, "confirmed_answer", 0),
        ] {
            let id = format!("grounded-{attempt}");
            let response = post_session_json(
                router.clone(), MCP_PATH, &owner.plaintext, &session.id,
                json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
                    "name":"grounded_answer","arguments":{
                        "query":QUESTION,"responseProfile":"compact","maxReferences":8,
                        "topK":top_k,"sequenceAttempt":attempt
                    }
                }}),
            )
            .await?;
            let reply = rpc_json_ok(response).await?;
            assert_eq!(reply["id"], id);
            let structured = assert_tool_rendering(&reply, expected_body)?;
            assert_eq!(structured["sequenceBudget"], json!({
                "attempt":attempt,"outcome":expected_outcome,"remainingCalls":remaining
            }));
            assert_eq!(structured["completion"]["complete"], attempt == 1);
            let id = Uuid::parse_str(structured["executionId"].as_str().context("execution ID")?)?;
            ensure!(executions.insert(id), "external repair replayed the first execution");
            if attempt == 1 {
                let sources = structured["semanticVerification"]["sourceSummary"]["sources"]
                    .as_array().context("compact repair sources")?;
                let [selected] = sources.as_slice() else { bail!("expected one compact repair source") };
                assert_eq!(selected["documentId"], json!(source.document_id));
                assert_eq!(selected["documentRevisionId"], json!(source.revision_id));
                answer_id = Some(id);
            }
            eprintln!("external_query={id} sequence_attempt={attempt} outcome={expected_outcome}");
        }

        let execution_id = answer_id.context("final external execution")?;
        let response = router.clone().oneshot(
            Request::builder().uri(format!("/v1/query/executions/{execution_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {}", owner.plaintext))
                .body(Body::empty())?
        ).await?;
        let detail: AssistantExecutionDetail = serde_json::from_value(rpc_json_ok(response).await?)?;
        assert_eq!(detail.execution.id, execution_id);
        assert_eq!(detail.request_turn.as_ref().context("external request turn")?.content_text, QUESTION);
        let turn_id = assert_pinned_answer(&detail, &source, SECOND_ANSWER, CONTENT)?;

        let document_args = json!({"documentId":source.document_id,"mode":"full"});
        let opened = post_session_json(router.clone(), MCP_PATH, &owner.plaintext, &session.id,
            json!({"jsonrpc":"2.0","id":"open-source","method":"tools/call","params":{
                "name":"read_document","arguments":document_args
            }})
        ).await?;
        let opened = rpc_json_ok(opened).await?;
        let bytes = &opened["result"]["structuredContent"];
        assert_eq!(opened["result"]["isError"], false);
        assert_eq!(bytes["documentId"], json!(source.document_id));
        assert_eq!(bytes["latestRevisionId"], json!(source.revision_id));
        assert_eq!(bytes["content"], CONTENT);
        assert_eq!(bytes["sliceStartOffset"], 0);
        assert_eq!(bytes["sliceEndOffset"], CONTENT.len());

        let outside = catalog_repository::create_workspace(
            pool, "outside-mcp-readback", "Outside MCP readback", None,
        ).await?;
        let other = mint_api_token(pool, Some(outside.id), "workspace", "Outside MCP reader",
            &["document_read"]).await?;
        let denied = mcp_tool_call_support::call_tool(
            router.clone(), MCP_PATH, &other.plaintext, "denied-source", "read_document", document_args
        ).await?;
        let message = "not found: document not found";
        assert_eq!(
            denied["result"],
            json!({
                "isError": true,
                "content": [{"type": "text", "text": message}],
                "structuredContent": {
                    "errorKind": "not_found",
                    "message": message,
                    "retryable": false
                }
            })
        );
        eprintln!("external_final={execution_id} persisted_turn={turn_id} document={} revision={} exact_source=true outside_read_denied=true",
            source.document_id, source.revision_id);
        Ok(())
    }).await;
    let cleanup = terminate_session(router, MCP_PATH, &owner.plaintext, &session.id).await;
    result.and(cleanup)
}

pub(super) async fn check_completeness_repair_acceptance() -> Result<()> {
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    let gateway = Arc::new(RepairGateway::for_case(RepairCase::CompletenessCaveat));
    fixture.state.llm_gateway = gateway.clone();
    let result = Box::pin(observe_completeness_repair(&fixture, &gateway)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

async fn observe_completeness_repair(
    fixture: &QueryGroundingAppFixture,
    gateway: &RepairGateway,
) -> Result<()> {
    let profile_key = bind_provider(fixture).await?;
    let source = seed_search(fixture, profile_key, CAVEAT_CONTENT, "repair-fixture-caveat").await?;
    let state = &fixture.state;
    let pool = &state.persistence.postgres;
    let owner = mint_api_token(
        pool,
        Some(fixture.workspace_id),
        "workspace",
        "Synthetic completeness repair reader",
        &["query_run", "query_read", "library_read", "document_read"],
    )
    .await?;
    let router =
        Router::new().nest("/v1", mcp::router().merge(query::router())).with_state(state.clone());
    let session =
        initialize_session(router.clone(), MCP_PATH, &owner.plaintext, "completeness-repair-init")
            .await?;
    let result = Box::pin(async {
        let response = post_session_json(
            router.clone(),
            MCP_PATH,
            &owner.plaintext,
            &session.id,
            json!({"jsonrpc":"2.0","id":"completeness-repair","method":"tools/call","params":{
                "name":"grounded_answer","arguments":{
                    "query":QUESTION,"responseProfile":"compact","maxReferences":8,
                    "topK":TOP_K,"sequenceAttempt":0
                }
            }}),
        )
        .await?;
        let reply = rpc_json_ok(response).await?;
        let structured = assert_tool_rendering(&reply, CAVEAT_REVISED_ANSWER)?;
        assert_eq!(structured["completion"]["complete"], json!(true));
        assert_eq!(structured["readiness"]["finalAnswerReady"], json!(true));
        assert_eq!(structured["sequenceBudget"]["outcome"], json!("confirmed_answer"));
        assert_eq!(structured["sequenceBudget"]["remainingCalls"], json!(0));
        let execution_id = Uuid::parse_str(
            structured["executionId"].as_str().context("completeness execution ID")?,
        )?;

        // Attribute every actual provider send. This fixture is the gateway, so
        // one logical send must produce one unique provider call id; duplicate
        // ids would mean the mock double-recorded a call rather than observing
        // two provider dispatches.
        let sends = gateway.sends()?;
        ensure!(!sends.is_empty(), "no attributed gateway sends recorded");
        let mut provider_call_ids = HashSet::new();
        for send in &sends {
            if let Some(provider_call_id) = send.provider_call_id {
                ensure!(
                    provider_call_ids.insert(provider_call_id),
                    "the fixture recorded one provider send more than once: {send:?}"
                );
            }
        }
        for kind in [
            "query_answer",
            "query_embedding",
            "query_answer_literal_revision",
            "query_answer_semantic_verification",
        ] {
            let matching: Vec<_> = sends.iter().filter(|send| send.call_kind == kind).collect();
            ensure!(!matching.is_empty(), "no {kind} send was recorded");
            for send in matching {
                assert_eq!(
                    send.owning_execution_id,
                    Some(execution_id),
                    "gateway send {kind} belongs to another execution: {send:?}"
                );
                ensure!(
                    send.provider_call_id.is_some(),
                    "gateway send {kind} has no provider call id: {send:?}"
                );
            }
        }
        let kinds: Vec<&str> = sends.iter().map(|send| send.call_kind.as_str()).collect();
        let first_assessment = kinds
            .iter()
            .position(|kind| *kind == "query_answer_semantic_verification")
            .context("the initial semantic assessment never ran")?;
        let before_assessment = &kinds[..first_assessment];
        let after_assessment = &kinds[first_assessment + 1..];
        let input_digests = |kind: &str| -> Result<Vec<&str>> {
            sends[..first_assessment]
                .iter()
                .filter(|send| send.call_kind == kind)
                .map(|send| send.input_sha256.as_deref().context("missing provider input digest"))
                .collect()
        };
        let initial_answers = input_digests("query_answer")?;
        let initial_embeddings = input_digests("query_embedding")?;
        for (kind, inputs) in [("answer", &initial_answers), ("embedding", &initial_embeddings)] {
            let [first, second] = inputs.as_slice() else {
                bail!("expected two initial {kind} inputs, got {}", inputs.len());
            };
            ensure!(first != second, "the initial {kind} calls repeated identical input");
        }
        ensure!(
            !before_assessment.contains(&"query_answer_literal_revision"),
            "a revision ran before the initial semantic assessment: {kinds:?}"
        );
        assert_eq!(
            after_assessment,
            ["query_answer_literal_revision", "query_answer_semantic_verification"],
            "unexpected provider send order after the first assessment"
        );

        let verifications = gateway.verifications()?;
        ensure!(
            verifications.len() == 2,
            "expected two verification observations: {verifications:?}"
        );
        let [initial, revised] = verifications.as_slice() else {
            bail!("expected exactly two verification observations")
        };
        assert_eq!(initial.execution_id, execution_id.to_string());
        assert_eq!(revised.execution_id, execution_id.to_string());
        assert_eq!(initial.question_sha256, revised.question_sha256);
        assert_eq!(
            initial.manifest_sha256, revised.manifest_sha256,
            "the completeness revision must keep the same authorized evidence manifest"
        );
        assert_ne!(
            initial.answer_sha256, revised.answer_sha256,
            "the revision must change the visible body"
        );
        assert_eq!(initial.completeness, "missing_essential_caveats");
        assert_eq!(revised.completeness, "complete");

        let revision_prompts = gateway.revision_prompts()?;
        ensure!(
            revision_prompts.len() == 1,
            "expected exactly one literal revision request: {}",
            revision_prompts.len()
        );
        ensure!(
            revision_prompts[0].contains(CAVEAT),
            "the revision request did not carry the missing completeness caveat"
        );

        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/query/executions/{execution_id}"))
                    .header(header::AUTHORIZATION, format!("Bearer {}", owner.plaintext))
                    .body(Body::empty())?,
            )
            .await?;
        let detail: AssistantExecutionDetail =
            serde_json::from_value(rpc_json_ok(response).await?)?;
        assert_eq!(detail.execution.id, execution_id);
        assert_eq!(detail.execution.failure_code, None);
        let turn_id =
            assert_pinned_answer(&detail, &source, CAVEAT_REVISED_ANSWER, CAVEAT_CONTENT)?;
        eprintln!(
            "IRG420_RESULT={}",
            json!({
                "executionId": execution_id,
                "persistedTurnId": turn_id,
                "callKinds": kinds,
                "initialAnswerUserInputSha256": initial_answers,
                "initialEmbeddingInputSha256": initial_embeddings,
                "postAssessmentCalls": after_assessment,
                "attributedSends": sends.len(),
                "uniqueProviderCallIds": provider_call_ids.len(),
                "evidenceManifestReused": initial.manifest_sha256 == revised.manifest_sha256,
                "finalAnswerReady": structured["readiness"]["finalAnswerReady"]
            })
        );
        Ok(())
    })
    .await;
    let cleanup = terminate_session(router, MCP_PATH, &owner.plaintext, &session.id).await;
    result.and(cleanup)
}

async fn rpc_json_ok(response: axum::response::Response) -> Result<Value> {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 128 * 1024).await?;
    ensure!(status == StatusCode::OK, "unexpected test transport status {status}");
    Ok(serde_json::from_slice(&bytes)?)
}

fn assert_tool_rendering<'a>(reply: &'a Value, body: &str) -> Result<&'a Value> {
    let result =
        reply.get("result").with_context(|| format!("JSON-RPC error: {}", reply["error"]))?;
    assert_eq!(result["isError"], false, "unexpected synthetic tool error");
    let structured = result.get("structuredContent").context("structured tool result")?;
    assert_eq!(structured["answerBody"], body);
    let text = result["content"][0]["text"].as_str().context("rendered tool text")?;
    let embedded = text
        .strip_prefix(body)
        .and_then(|tail| tail.strip_prefix('\n'))
        .context("rendered body or JSON delimiter differs")?;
    assert_eq!(serde_json::from_str::<Value>(embedded)?, *structured);
    Ok(structured)
}
