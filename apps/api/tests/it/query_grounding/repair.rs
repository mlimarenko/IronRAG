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
        ChatCompletionStatus, ChatRequest, ChatResponse, ChatToolCall, EmbeddingBatchRequest,
        EmbeddingBatchResponse, EmbeddingRequest, EmbeddingResponse, LlmGateway, ToolUseRequest,
        ToolUseResponse, VisionRequest, VisionResponse,
    },
    interfaces::http::{mcp, query, router_support::ApiError},
    services::query::llm_context_debug::{AgentStopReason, ResponseToolCallDebug, load_snapshot},
    shared::{
        provider_send::{current_send_attribution, current_send_scope},
        secret_encryption::SecretPurpose,
    },
};
use ironrag_contracts::assistant::{
    AssistantAnswerDisposition, AssistantExecutionDetail,
    semantic_verification::{
        SemanticClaimSupport, SemanticCompleteness, SemanticSourceEntry, SemanticSourceLocator,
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
    /// The portal model chooses the read-only tools itself and writes the
    /// final answer; no runtime-owned grounded-answer sequence exists.
    PortalToolEvidence,
}

/// Exact source the portal model searches for and then reads.
#[derive(Clone, Debug)]
struct PortalChoice {
    library_ref: String,
    document_id: Uuid,
    revision_id: Uuid,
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
    portal: Option<PortalChoice>,
    primary_child: Mutex<Option<Uuid>>,
    sends: Mutex<Vec<SendObservation>>,
    verifications: Mutex<Vec<VerificationObservation>>,
    revision_prompts: Mutex<Vec<String>>,
}

impl RepairGateway {
    fn for_case(case: RepairCase) -> Self {
        Self { case, ..Self::default() }
    }

    fn for_portal(choice: PortalChoice) -> Self {
        Self { case: RepairCase::PortalToolEvidence, portal: Some(choice), ..Self::default() }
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
            RepairCase::PortalToolEvidence => {
                bail!("the portal evidence fixture answers only the model tool-use turn")
            }
        }
    }

    /// One model-authored tool loop: search for the source, read the exact
    /// revision the search hit published, then answer without another tool
    /// call. The fixture refuses to proceed on a missing or changed result.
    fn portal_tool_response(
        &self,
        request: &ToolUseRequest,
    ) -> Result<(String, Vec<ChatToolCall>, &'static str)> {
        let choice =
            self.portal.as_ref().context("portal evidence answer without a source choice")?;
        let search = latest_tool_message(request, "search_documents");
        let read = latest_tool_message(request, "read_document");
        match (search, read) {
            (None, None) => Ok((
                String::new(),
                vec![ChatToolCall {
                    id: "portal-search".to_string(),
                    name: "search_documents".to_string(),
                    arguments_json: json!({
                        "query": QUESTION,
                        "libraries": [choice.library_ref],
                        "limit": 5,
                        "includeReferences": true
                    })
                    .to_string(),
                }],
                "tool_calls",
            )),
            (Some(search), None) => {
                let result: Value =
                    serde_json::from_str(search).context("unreadable search tool result")?;
                ensure!(
                    result["isError"] == json!(false),
                    "search_documents failed for the portal fixture: {result}"
                );
                let hits = result["structuredContent"]["hits"]
                    .as_array()
                    .with_context(|| format!("search_documents returned no hits: {result}"))?;
                let hit = hits
                    .iter()
                    .find(|hit| hit["documentId"] == json!(choice.document_id))
                    .with_context(|| {
                        format!(
                            "search_documents did not return document {}: {result}",
                            choice.document_id
                        )
                    })?;
                assert_eq!(
                    hit["latestRevisionId"],
                    json!(choice.revision_id),
                    "search hit published an unexpected revision"
                );
                assert_eq!(
                    hit["excerptKind"],
                    json!("document_content"),
                    "search hit is not exact readable content"
                );
                let revision_id =
                    hit["latestRevisionId"].as_str().context("search hit latestRevisionId")?;
                Ok((
                    String::new(),
                    vec![ChatToolCall {
                        id: "portal-read".to_string(),
                        name: "read_document".to_string(),
                        arguments_json: json!({
                            "documentId": choice.document_id,
                            "expectedRevisionId": revision_id,
                            "mode": "full",
                            "includeReferences": true
                        })
                        .to_string(),
                    }],
                    "tool_calls",
                ))
            }
            (Some(_), Some(read)) => {
                let result: Value =
                    serde_json::from_str(read).context("unreadable read tool result")?;
                ensure!(
                    result["isError"] == json!(false),
                    "read_document failed for the portal fixture: {result}"
                );
                let content = &result["structuredContent"];
                assert_eq!(
                    content["documentId"],
                    json!(choice.document_id),
                    "read_document switched documents"
                );
                assert_eq!(
                    content["latestRevisionId"],
                    json!(choice.revision_id),
                    "read_document switched revisions"
                );
                assert_eq!(
                    content["content"],
                    json!(CONTENT),
                    "read_document returned unexpected canonical text"
                );
                Ok((SECOND_ANSWER.to_string(), Vec::new(), "stop"))
            }
            (None, Some(_)) => bail!("read_document ran before search_documents"),
        }
    }
}

fn latest_tool_message<'a>(request: &'a ToolUseRequest, name: &str) -> Option<&'a str> {
    request
        .messages
        .iter()
        .rev()
        .find(|message| message.role == "tool" && message.name.as_deref() == Some(name))
        .and_then(|message| message.content.as_deref())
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
                        RepairCase::PortalToolEvidence => {
                            bail!("the portal evidence fixture does not synthesize a hyde document")
                        }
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
        let (output_text, tool_calls, finish_reason) = match self.case {
            RepairCase::PortalToolEvidence => self.portal_tool_response(&request)?,
            RepairCase::ProcedureStep | RepairCase::CompletenessCaveat => {
                (self.answer()?.to_string(), Vec::new(), "stop")
            }
        };
        Ok(ToolUseResponse {
            provider_kind: std::mem::take(&mut request.provider_kind),
            model_name: std::mem::take(&mut request.model_name),
            output_text,
            tool_calls,
            finish_reason: Some(finish_reason.to_string()),
            completion_status: ChatCompletionStatus::Complete,
            usage_json: json!({}),
            reasoning_content: None,
            responses_replay: None,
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
        RepairCase::ProcedureStep | RepairCase::PortalToolEvidence => CONTENT,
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
        RepairCase::ProcedureStep | RepairCase::PortalToolEvidence => {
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

pub(super) async fn check_portal_evidence_readback() -> Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_test_writer()
        .try_init();
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    let result = Box::pin(observe_portal_evidence_readback(&mut fixture)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

async fn observe_portal_evidence_readback(fixture: &mut QueryGroundingAppFixture) -> Result<()> {
    let profile_key = bind_provider(fixture).await?;
    let source = seed_search(fixture, profile_key, CONTENT, "repair-fixture-lantern").await?;
    let library_ref = {
        let pool = &fixture.state.persistence.postgres;
        let workspace = catalog_repository::get_workspace_by_id(pool, fixture.workspace_id)
            .await?
            .context("portal evidence workspace")?;
        let library = catalog_repository::get_library_by_id(pool, fixture.library_id)
            .await?
            .context("portal evidence library")?;
        format!("{}/{}", workspace.slug, library.slug)
    };
    // The model chooses both tools; no runtime-owned grounded-answer call exists.
    fixture.state.llm_gateway = Arc::new(RepairGateway::for_portal(PortalChoice {
        library_ref: library_ref.clone(),
        document_id: source.document_id,
        revision_id: source.revision_id,
    }));
    let state = &fixture.state;
    let pool = &state.persistence.postgres;
    let actor =
        iam_repository::create_principal(pool, "user", "Portal evidence reader", None).await?;
    let auth = crate::iam_token_support::scoped_workspace_auth(
        actor.id,
        fixture.workspace_id,
        &["query_run", "query_read", "library_read", "document_read"],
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
        axum::body::to_bytes(response.into_body(), 512 * 1024),
    )
    .await??;
    let observed = observe_portal_stream(&bytes)?;
    let started: Vec<(usize, &str)> =
        observed.tool_started.iter().map(|(iteration, name)| (*iteration, name.as_str())).collect();
    assert_eq!(
        started,
        vec![(1, "search_documents"), (2, "read_document")],
        "portal model tool requests are missing or reordered"
    );
    let finished: Vec<(usize, &str, bool)> = observed
        .tool_finished
        .iter()
        .map(|(iteration, name, is_error)| (*iteration, name.as_str(), *is_error))
        .collect();
    assert_eq!(
        finished,
        vec![(1, "search_documents", false), (2, "read_document", false)],
        "portal tool results must complete for both model-selected calls"
    );
    assert_eq!(
        observed.model_responses,
        vec![(1, 1, false), (2, 1, false), (3, 0, true)],
        "portal stream did not expose the tool-only turns and final model answer in order"
    );
    ensure!(observed.failure.is_none(), "portal turn failed: {:?}", observed.failure);
    let completion = observed.completion.context("SSE never delivered the portal completion")?;
    ensure!(
        !started.iter().any(|(_, name)| *name == "grounded_answer")
            && !finished.iter().any(|(_, name, _)| *name == "grounded_answer"),
        "the portal turn replayed a removed runtime-owned grounded_answer call"
    );

    let parent = load_snapshot(pool, parent_id).await?.context("portal parent snapshot")?;
    let [searched, read, answer, verification] = parent.iterations.as_slice() else {
        bail!(
            "expected three agent rounds and a separate verifier record, got {} records",
            parent.iterations.len()
        );
    };
    assert_eq!(
        [searched.iteration, read.iteration, answer.iteration, verification.iteration],
        [1, 2, 3, 4]
    );
    ensure!(
        parent.iterations.iter().all(|iteration| iteration.child_query_execution_ids.is_empty()),
        "portal tool evidence must not create child query executions: {:?}",
        parent
            .iterations
            .iter()
            .map(|iteration| iteration.child_query_execution_ids.clone())
            .collect::<Vec<_>>()
    );
    let search_call = only_tool_call(&searched.response_tool_calls, "search_documents")?;
    let search_arguments: Value = serde_json::from_str(&search_call.arguments_json)?;
    assert_eq!(search_arguments["query"], QUESTION);
    assert_eq!(search_arguments["libraries"], json!([library_ref]));
    let search_result = tool_structured_content(search_call)?;
    let hits = search_result["hits"].as_array().context("search result hits")?;
    let hit = hits
        .iter()
        .find(|hit| hit["documentId"] == json!(source.document_id))
        .context("search result lost the seeded document")?;
    assert_eq!(hit["latestRevisionId"], json!(source.revision_id));
    assert_eq!(hit["excerptKind"], json!("document_content"));

    let read_call = only_tool_call(&read.response_tool_calls, "read_document")?;
    let read_arguments: Value = serde_json::from_str(&read_call.arguments_json)?;
    assert_eq!(read_arguments["documentId"], json!(source.document_id));
    assert_eq!(
        read_arguments["expectedRevisionId"],
        json!(source.revision_id),
        "read_document must target the search hit's exact revision"
    );
    assert_eq!(read_arguments["mode"], json!("full"));
    let read_result = tool_structured_content(read_call)?;
    assert_eq!(read_result["documentId"], json!(source.document_id));
    assert_eq!(read_result["latestRevisionId"], json!(source.revision_id));
    assert_eq!(read_result["content"], json!(CONTENT));
    assert_eq!(read_result["sliceStartOffset"], json!(0));
    assert_eq!(read_result["sliceEndOffset"], json!(CONTENT.chars().count()));
    ensure!(
        answer.response_tool_calls.is_empty(),
        "the model-authored final answer must not request another tool"
    );
    assert_eq!(answer.response_text.as_deref(), Some(SECOND_ANSWER));
    ensure!(
        verification.response_tool_calls.is_empty(),
        "semantic verification must not extend the agent tool loop"
    );
    let verdict: Value = serde_json::from_str(
        verification.response_text.as_deref().context("semantic verifier response")?,
    )?;
    assert_eq!(verdict["checkedAnswerSha256"], hex::encode(Sha256::digest(SECOND_ANSWER)));
    assert_eq!(verdict["responseClassification"], "factual_answer");
    let stop = parent.agent_loop.context("portal parent loop metadata")?;
    assert_eq!(stop.tool_call_count, 2);
    assert_eq!(stop.stopped_reason, AgentStopReason::FinalAnswer);
    assert_eq!(parent.final_answer.as_deref(), Some(SECOND_ANSWER));

    let streamed: AssistantExecutionDetail = serde_json::from_value(completion["detail"].clone())?;
    let axum::Json(detail) =
        Box::pin(query::get_execution(auth.clone(), State(state.clone()), Path(parent_id)))
            .await
            .map_err(|error| anyhow!("{error}"))?;
    assert_eq!(detail.execution.id, parent_id);
    assert_eq!(streamed.execution.id, parent_id);
    assert_eq!(detail.execution.conversation_id, fixture.conversation_id);
    assert_eq!(detail.request_turn.as_ref().context("persisted request")?.content_text, QUESTION);
    assert_eq!(detail.response_turn, streamed.response_turn);
    assert_eq!(detail.execution.failure_code, None);
    assert_eq!(detail.runtime_summary.lifecycle_state, "completed");
    let parent_turn_id = assert_portal_pinned_answer(&detail, &source, SECOND_ANSWER, CONTENT)?;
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
        "accepted={parent_id} stop={:?} owner_get=200 outsider_get=401 response_turn={parent_turn_id} disposition={:?} document={} revision={}",
        stop.stopped_reason, detail.answer_disposition, source.document_id, source.revision_id
    );
    Ok(())
}

#[derive(Default)]
struct PortalStreamObservation {
    failure: Option<Value>,
    completion: Option<Value>,
    tool_started: Vec<(usize, String)>,
    tool_finished: Vec<(usize, String, bool)>,
    model_responses: Vec<(usize, usize, bool)>,
}

fn observe_portal_stream(bytes: &[u8]) -> Result<PortalStreamObservation> {
    let mut observed = PortalStreamObservation::default();
    for data in std::str::from_utf8(bytes)?.lines().filter_map(|line| line.strip_prefix("data: ")) {
        let event: Value = serde_json::from_str(data)?;
        match event["type"].as_str() {
            Some("failed") => {
                ensure!(observed.failure.replace(event).is_none(), "SSE emitted failure twice");
            }
            Some("completed") => {
                ensure!(
                    observed.completion.replace(event).is_none(),
                    "SSE emitted completion twice"
                );
            }
            Some("activity") => {
                let activity = &event["event"];
                let iteration = || {
                    usize::try_from(activity["iteration"].as_u64().context("activity iteration")?)
                        .context("activity iteration does not fit usize")
                };
                match activity["type"].as_str() {
                    Some("tool_call_started") => observed.tool_started.push((
                        iteration()?,
                        activity["tool_name"]
                            .as_str()
                            .context("tool_call_started tool name")?
                            .to_string(),
                    )),
                    Some("tool_call_finished") => observed.tool_finished.push((
                        iteration()?,
                        activity["tool_name"]
                            .as_str()
                            .context("tool_call_finished tool name")?
                            .to_string(),
                        activity["is_error"].as_bool().context("tool_call_finished is_error")?,
                    )),
                    // The stream also emits an iteration-less turn summary
                    // under this name; it is not a model response.
                    Some("model_response") if activity.get("iteration").is_some() => {
                        observed.model_responses.push((
                            iteration()?,
                            usize::try_from(
                                activity["tool_call_count"]
                                    .as_u64()
                                    .context("model_response tool count")?,
                            )?,
                            activity["has_final_answer"]
                                .as_bool()
                                .context("model_response final answer flag")?,
                        ))
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(observed)
}

fn only_tool_call<'a>(
    calls: &'a [ResponseToolCallDebug],
    expected: &str,
) -> Result<&'a ResponseToolCallDebug> {
    let [call] = calls else { bail!("expected one {expected} tool call, got {calls:?}") };
    assert_eq!(call.name, expected);
    ensure!(!call.is_error, "{expected} failed: {:?}", call.result_json);
    Ok(call)
}

fn tool_structured_content(call: &ResponseToolCallDebug) -> Result<&Value> {
    call.result_json
        .as_ref()
        .and_then(|result| result.get("structuredContent"))
        .with_context(|| format!("{} returned no structured content", call.name))
}

fn assert_portal_pinned_answer(
    detail: &AssistantExecutionDetail,
    expected: &SourcePin,
    expected_body: &str,
    expected_content: &str,
) -> Result<Uuid> {
    assert_eq!(detail.answer_disposition, AssistantAnswerDisposition::FactualReady);
    let turn = detail.response_turn.as_ref().context("persisted response turn")?;
    assert_eq!(turn.execution_id, Some(detail.execution.id));
    assert_eq!(turn.content_text, expected_body);
    ensure!(
        detail.chunk_references.is_empty(),
        "portal tool evidence must not cite child chunk references: {:?}",
        detail.chunk_references
    );
    let report = detail.semantic_verification.as_ref().context("persisted semantic report")?;
    // Prepared segments are retrieved blocks, not model-read document windows.
    // Portal tool evidence belongs to `document_window_references`, which is
    // reconstructed from the published revision and the exact character range.
    let pinned: Vec<_> = detail
        .document_window_references
        .iter()
        .filter(|reference| {
            reference.document_id == expected.document_id
                && reference.revision_id == expected.revision_id
        })
        .collect();
    ensure!(
        !pinned.is_empty(),
        "no document window pins document {} revision {}: {:?}",
        expected.document_id,
        expected.revision_id,
        detail.document_window_references
    );
    let window = pinned
        .iter()
        .find(|reference| {
            reference.slice_start_offset == 0
                && reference.slice_end_offset == expected_content.chars().count()
                && reference.excerpt == expected_content
        })
        .with_context(|| {
            format!("the exact read window is not exposed as document evidence: {pinned:?}")
        })?;
    assert_eq!(window.execution_id, detail.execution.id);
    // The window and the semantic report must identify the same admitted
    // source; a readable excerpt alone cannot detach from the verified answer.
    let report_source = report
        .sources
        .iter()
        .find(|source| {
            source.document_id == expected.document_id
                && source.document_revision_id == expected.revision_id
                && matches!(
                    &source.locator,
                    SemanticSourceLocator::DocumentSlice { start: 0, end }
                        if *end == expected_content.chars().count()
                )
                && source.text == expected_content
        })
        .context("the semantic report does not expose the exact read window")?;
    assert_eq!(
        window.semantic_source_id.as_deref(),
        Some(report_source.source_id.as_str()),
        "the document window is not linked to the semantic source it proves"
    );
    let answer_hash = hex::encode(Sha256::digest(turn.content_text.as_bytes()));
    assert_eq!(report.visible_answer_sha256.as_deref(), Some(answer_hash.as_str()));
    let SemanticVerificationOutcome::Completed { assessment } = &report.outcome else {
        bail!("semantic verifier did not complete: {:?}", report.outcome)
    };
    assert_eq!(assessment.claim_support, SemanticClaimSupport::Supported);
    assert_eq!(assessment.completeness, SemanticCompleteness::Complete);
    for source in &report.sources {
        assert_eq!(source.document_id, expected.document_id);
        assert_eq!(source.document_revision_id, expected.revision_id);
    }
    let sources: BTreeMap<&str, &SemanticSourceEntry> =
        report.sources.iter().map(|source| (source.source_id.as_str(), source)).collect();
    let mut links = 0;
    for link in assessment.units.iter().flat_map(|unit| &unit.evidence) {
        let source = sources
            .get(link.source_id.as_str())
            .with_context(|| format!("evidence links an unknown source: {}", link.source_id))?;
        assert_eq!(source.text.get(link.span.start..link.span.end), Some(link.quote.as_str()));
        links += 1;
    }
    ensure!(links > 0, "verified response has no exact evidence links");
    Ok(turn.id)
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
