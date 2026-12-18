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
    domains::{
        ai::AiBindingPurpose, billing::BillingExecutionOwnerKind, query::SemanticRerankMode,
    },
    infra::{
        knowledge_rows::{KNOWLEDGE_CHUNK_VECTOR_KIND, KnowledgeChunkVectorRow},
        repositories::{
            ai_repository, billing_repository, catalog_repository,
            content_chunk_repository::{NewContentChunkProjection, replace_chunks_with_projection},
            iam_repository, query_repository,
        },
    },
    integrations::llm::{
        ChatCompletionStatus, ChatRequest, ChatResponse, ChatToolCall, EmbeddingBatchRequest,
        EmbeddingBatchResponse, EmbeddingRequest, EmbeddingResponse, LlmGateway, ToolUseRequest,
        ToolUseResponse, VisionRequest, VisionResponse,
    },
    interfaces::http::{auth::AuthContext, billing, mcp, query, router_support::ApiError},
    services::query::llm_context_debug::{AgentStopReason, ResponseToolCallDebug, load_snapshot},
    shared::{
        provider_http::DispatchCaller,
        provider_send::{current_send_attribution, current_send_scope, publish_test_send_row},
        secret_encryption::SecretPurpose,
    },
};
use ironrag_contracts::assistant::{
    AssistantAnswerDisposition, AssistantExecutionDetail, AssistantVerificationState,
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
const RETRY_QUESTION: &str = "Which mode should I use to configure lantern brightness?";
const FIRST_ANSWER: &str = "1. Open the lantern settings.";
const SECOND_ANSWER: &str = "1. Open the lantern settings.\n2. Set brightness to medium.";
const CONTENT: &str =
    "Lantern brightness is configurable. Open the lantern settings. Set brightness to medium.";
const CONTINUATION_PREFIX: &str = "Lantern brightness is configurable. ";
const CONTINUATION_CONTENT: &str = concat!(
    "Lantern brightness is configurable. ",
    "The lantern has a durable housing and a removable cover. ",
    "Before use, inspect the seal and check that the battery is charged. ",
    "Keep the lantern dry and place it on a stable surface. ",
    "The indicator shows whether the local controls are active. ",
    "A café owner may clean the cover with a soft cloth. ",
    "Allow the lamp to cool before removing the cover or storing it. ",
    "Set brightness to medium."
);
const CONTINUATION_LENGTH: usize = 320;
const EMBEDDING: [f32; 3] = [1.0, 0.0, 0.0];
const TOP_K: u64 = 5;
const LOCAL_VARIANT: &str = "Lantern brightness local mode";
const LOCAL_FACT: &str =
    "Lantern brightness local mode is available and configured by opening the lantern settings.";
const LOCAL_ANSWER: &str =
    "Use Lantern brightness local mode; configure it by opening the lantern settings.";
const CRITERION_QUESTION: &str =
    "How do I configure the lantern brightness? I prefer Lantern brightness local mode.";
const PRESERVED_STATEMENT: &str = "Set brightness to medium.";
const PRESERVED_DRAFT_STEP: &str = "Set the lantern brightness to medium.";
const PRESERVED_DRAFT_ANSWER: &str =
    "1. Open the lantern settings.\n2. Set the lantern brightness to medium.";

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
    PortalDeniedSource,
    PortalClarification,
    PortalPreservedPassage,
    PortalPreservedPassageReverificationFails,
    ClarificationEvidenceUnresolved,
    ClarificationEvidenceSelected,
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
    event_window: bool,
    answer_prompts: Mutex<Vec<String>>,
    portal: Option<PortalChoice>,
    omit_search_references: bool,
    continuation: bool,
    primary_child: Mutex<Option<Uuid>>,
    billing_pool: Option<sqlx::PgPool>,
    sends: Mutex<Vec<SendObservation>>,
    verifications: Mutex<Vec<VerificationObservation>>,
    revision_prompts: Mutex<Vec<String>>,
    clarification_verifications: Mutex<Vec<Value>>,
    unpublish_on_verification: Option<(sqlx::PgPool, Uuid)>,
    existing_chunk_on_verification: Option<(sqlx::PgPool, Uuid)>,
}

impl RepairGateway {
    fn for_case(case: RepairCase) -> Self {
        Self { case, ..Self::default() }
    }

    fn for_portal(choice: PortalChoice) -> Self {
        Self { case: RepairCase::PortalToolEvidence, portal: Some(choice), ..Self::default() }
    }

    fn for_denied_portal(choice: PortalChoice) -> Self {
        Self { case: RepairCase::PortalDeniedSource, portal: Some(choice), ..Self::default() }
    }

    fn for_portal_preserved_passage(choice: PortalChoice, reverify_fails: bool) -> Self {
        Self {
            case: if reverify_fails {
                RepairCase::PortalPreservedPassageReverificationFails
            } else {
                RepairCase::PortalPreservedPassage
            },
            portal: Some(choice),
            ..Self::default()
        }
    }

    fn records_receipt(&self) -> bool {
        matches!(
            self.case,
            RepairCase::CompletenessCaveat
                | RepairCase::PortalPreservedPassage
                | RepairCase::PortalPreservedPassageReverificationFails
        )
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
            RepairCase::PortalToolEvidence
            | RepairCase::PortalDeniedSource
            | RepairCase::PortalClarification
            | RepairCase::PortalPreservedPassage
            | RepairCase::PortalPreservedPassageReverificationFails
            | RepairCase::ClarificationEvidenceUnresolved
            | RepairCase::ClarificationEvidenceSelected => {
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
                        "includeReferences": !self.omit_search_references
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
                if self.continuation {
                    ensure!(
                        !hit.to_string().contains("Set brightness to medium."),
                        "the search hit exposed the continuation fact"
                    );
                }
                let revision_id =
                    hit["latestRevisionId"].as_str().context("search hit latestRevisionId")?;
                let mut arguments = json!({
                    "documentId": choice.document_id,
                    "expectedRevisionId": revision_id,
                    "mode": "full",
                    "includeReferences": true
                });
                if self.continuation {
                    arguments["mode"] = json!("excerpt");
                    arguments["startOffset"] = json!(0);
                    arguments["length"] = json!(CONTINUATION_LENGTH);
                }
                Ok((
                    String::new(),
                    vec![ChatToolCall {
                        id: "portal-read".to_string(),
                        name: "read_document".to_string(),
                        arguments_json: arguments.to_string(),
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
                if self.continuation {
                    let reads = request
                        .messages
                        .iter()
                        .filter(|message| {
                            message.role == "tool"
                                && message.name.as_deref() == Some("read_document")
                        })
                        .count();
                    if reads == 1 {
                        let first = content["content"].as_str().context("first read content")?;
                        ensure!(
                            !first.contains("Set brightness to medium."),
                            "fact leaked into first window"
                        );
                        let token = content["continuationToken"]
                            .as_str()
                            .context("missing real continuation token")?;
                        return Ok((
                            String::new(),
                            vec![ChatToolCall {
                                id: "portal-continuation".to_string(),
                                name: "read_document".to_string(),
                                arguments_json: json!({
                                    "continuationToken": token,
                                    "expectedRevisionId": choice.revision_id,
                                    "includeReferences": true
                                })
                                .to_string(),
                            }],
                            "tool_calls",
                        ));
                    }
                    ensure!(reads == 2, "unexpected read count: {reads}");
                    ensure!(
                        content["content"]
                            .as_str()
                            .is_some_and(|text| text.contains("Set brightness to medium.")),
                        "continuation omitted fact"
                    );
                    return Ok(("Set brightness to medium.".to_string(), Vec::new(), "stop"));
                }
                let expected_content =
                    if self.clarification_evidence_case() { LOCAL_FACT } else { CONTENT };
                assert_eq!(
                    content["content"],
                    json!(expected_content),
                    "read_document returned unexpected canonical text"
                );
                let answer = if self.clarification_evidence_case() {
                    LOCAL_ANSWER
                } else if self.preserved_passage_case() {
                    PRESERVED_DRAFT_ANSWER
                } else {
                    SECOND_ANSWER
                };
                Ok((answer.to_string(), Vec::new(), "stop"))
            }
            (None, Some(_)) => bail!("read_document ran before search_documents"),
        }
    }

    fn clarification_evidence_case(&self) -> bool {
        matches!(
            self.case,
            RepairCase::ClarificationEvidenceUnresolved | RepairCase::ClarificationEvidenceSelected
        )
    }

    fn preserved_passage_case(&self) -> bool {
        matches!(
            self.case,
            RepairCase::PortalPreservedPassage
                | RepairCase::PortalPreservedPassageReverificationFails
        )
    }

    fn portal_denied_tool_response(
        &self,
        request: &ToolUseRequest,
    ) -> Result<(String, Vec<ChatToolCall>, &'static str)> {
        let choice = self.portal.as_ref().context("denied portal source")?;
        if let Some(read) = latest_tool_message(request, "read_document") {
            let result: Value = serde_json::from_str(read).context("denied read result")?;
            ensure!(result["isError"] == json!(true), "inaccessible source was read: {result}");
            return Ok(("I cannot access that source.".to_string(), Vec::new(), "stop"));
        }
        ensure!(
            request.tools.iter().any(|tool| tool.name == "read_document"),
            "fixture must be allowed to invoke read_document for another document"
        );
        Ok((
            String::new(),
            vec![ChatToolCall {
                id: "denied-read".to_string(),
                name: "read_document".to_string(),
                arguments_json: json!({
                    "documentId": choice.document_id,
                    "expectedRevisionId": choice.revision_id,
                    "mode": "full",
                    "includeReferences": true
                })
                .to_string(),
            }],
            "tool_calls",
        ))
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
                // Send-count checks need distinct inputs in the shared embedding cache.
                let retrieval = match self.case {
                    RepairCase::CompletenessCaveat => "set lantern brightness to medium",
                    RepairCase::PortalClarification if self.billing_pool.is_some() => {
                        "lantern brightness mode selection"
                    }
                    _ => "configure lantern brightness",
                };
                let mut ir = json!({
                    "act": "configure_how",
                    "scope": "single_document",
                    "language": "en",
                    "target_types": ["procedure"],
                    "retrieval_query": retrieval,
                    "confidence": 0.9
                });
                if self.event_window {
                    ir["act"] = json!("enumerate");
                    ir["scope"] = json!("multi_document");
                    ir["temporal_constraints"] = json!([{
                        "surface": "the selected day",
                        "start": "2025-01-02T03:00:00+03:00",
                        "end": "2025-01-03T03:00:00+03:00"
                    }]);
                }
                if self.case == RepairCase::PortalClarification
                    || self.clarification_evidence_case()
                {
                    ir["needs_clarification"] = json!({
                        "reason": "multiple_interpretations",
                        "suggestion": "Choose a lantern."
                    });
                    ir["confidence"] = json!(0.4);
                }
                ir.to_string()
            }
            Some("semantic_verification") => {
                self.record_send("query_answer_semantic_verification", None)?;
                if self.clarification_evidence_case() {
                    let output_text = verify_clarification_evidence(self, &request.prompt)?;
                    return Ok(ChatResponse {
                        provider_kind: std::mem::take(&mut request.provider_kind),
                        model_name: std::mem::take(&mut request.model_name),
                        output_text,
                        usage_json: json!({}),
                        completion_status: ChatCompletionStatus::Complete,
                    });
                }
                match verify_fixture_answer(self, &request.prompt) {
                    Ok(verdict) => {
                        if let Some((pool, chunk_id)) = &self.existing_chunk_on_verification {
                            let execution_id = current_send_attribution()
                                .context("verification without execution attribution")?
                                .owning_execution_id;
                            let result = sqlx::query(
                                "insert into knowledge_bundle_chunk
                                     (bundle_id, chunk_id, library_id, rank, score, inclusion_reason, created_at)
                                 select b.bundle_id, $2, b.library_id, 97, 0.25, 'child_retrieval', now()
                                 from knowledge_context_bundle b
                                 join query_execution e on e.id = b.query_execution_id
                                   and e.context_bundle_id = b.bundle_id
                                 where e.id = $1",
                            )
                            .bind(execution_id)
                            .bind(chunk_id)
                            .execute(pool)
                            .await?;
                            ensure!(result.rows_affected() == 1, "missing parent bundle");
                        }
                        if let Some((pool, document_id)) = &self.unpublish_on_verification {
                            sqlx::query(
                                "update content_document_head set readable_revision_id = null
                                 where document_id = $1",
                            )
                            .bind(document_id)
                            .execute(pool)
                            .await?;
                        }
                        verdict
                    }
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
                        RepairCase::ProcedureStep
                        | RepairCase::PortalClarification
                        | RepairCase::PortalPreservedPassage
                        | RepairCase::PortalPreservedPassageReverificationFails
                        | RepairCase::ClarificationEvidenceUnresolved
                        | RepairCase::ClarificationEvidenceSelected => CONTENT.to_string(),
                        RepairCase::CompletenessCaveat => CAVEAT_CONTENT.to_string(),
                        RepairCase::PortalToolEvidence | RepairCase::PortalDeniedSource => {
                            bail!("the portal evidence fixture does not synthesize a hyde document")
                        }
                    }
                }
                Some("query_answer") => {
                    self.record_send("query_answer", Some(&request.prompt))?;
                    if self.event_window {
                        self.answer_prompts
                            .lock()
                            .map_err(|_| anyhow!("prompt log poisoned"))?
                            .push(request.prompt.clone());
                    }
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
        if self.event_window && call_kind == "query_answer"
            || call_kind == "query_answer_literal_revision"
        {
            let prompt = request
                .messages
                .iter()
                .filter_map(|message| message.content.as_deref())
                .collect::<Vec<_>>()
                .join("\n");
            if call_kind == "query_answer_literal_revision" {
                self.record_revision_prompt(prompt)?;
            } else {
                self.answer_prompts
                    .lock()
                    .map_err(|_| anyhow!("prompt log poisoned"))?
                    .push(prompt);
            }
        }
        let (output_text, tool_calls, finish_reason) = match self.case {
            RepairCase::PortalToolEvidence => self.portal_tool_response(&request)?,
            RepairCase::PortalDeniedSource => self.portal_denied_tool_response(&request)?,
            RepairCase::PortalPreservedPassage
            | RepairCase::PortalPreservedPassageReverificationFails => {
                if call_kind == "query_answer_literal_revision" {
                    (SECOND_ANSWER.to_string(), Vec::new(), "stop")
                } else {
                    self.portal_tool_response(&request)?
                }
            }
            RepairCase::PortalClarification => {
                let results = request
                    .messages
                    .iter()
                    .filter(|message| {
                        message.role == "tool" && message.name.as_deref() == Some("grounded_answer")
                    })
                    .count();
                if results > usize::from(self.billing_pool.is_some()) {
                    let result = latest_tool_message(&request, "grounded_answer")
                        .context("missing notice")?;
                    ensure!(
                        result.contains("requested clarification")
                            && !result.contains("Choose a lantern."),
                        "expected the clarification notice without the child draft"
                    );
                    ("Use local mode.".to_owned(), Vec::new(), "stop")
                } else {
                    let choice = self.portal.as_ref().context("clarification library")?;
                    let question =
                        if self.billing_pool.is_some() { RETRY_QUESTION } else { QUESTION };
                    (String::new(), vec![ChatToolCall {
                        id: format!("clarify-grounded-{results}"),
                        name: "grounded_answer".to_owned(),
                        arguments_json: json!({"library": choice.library_ref, "query": question, "topK": TOP_K}).to_string(),
                    }], "tool_calls")
                }
            }
            RepairCase::ClarificationEvidenceUnresolved
            | RepairCase::ClarificationEvidenceSelected => {
                if let Some(result) = latest_tool_message(&request, "grounded_answer") {
                    ensure!(
                        result.contains("requested clarification")
                            && !result.contains("Choose a lantern."),
                        "expected the child clarification notice without the draft"
                    );
                    self.portal_tool_response(&request)?
                } else {
                    let choice = self.portal.as_ref().context("clarification library")?;
                    (String::new(), vec![ChatToolCall {
                        id: "clarify-grounded".to_owned(),
                        name: "grounded_answer".to_owned(),
                        arguments_json: json!({"library": choice.library_ref, "query": QUESTION, "topK": TOP_K}).to_string(),
                    }], "tool_calls")
                }
            }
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
        let mut embedding = EMBEDDING.to_vec();
        if let Some(pool) = &self.billing_pool {
            let id = admit_fixture_send(
                pool,
                &request.model_name,
                "embeddings",
                json!({"model": request.model_name, "input": request.input}),
            )
            .await?;
            if self.case == RepairCase::PortalClarification {
                // Charge the response before rejecting the first child's wrong dimension.
                let mut first = self
                    .primary_child
                    .lock()
                    .map_err(|_| anyhow!("fixture child state poisoned"))?;
                if *first.get_or_insert(id) == id {
                    embedding.pop();
                }
            }
        }
        Ok(EmbeddingResponse {
            provider_kind: std::mem::take(&mut request.provider_kind),
            model_name: std::mem::take(&mut request.model_name),
            dimensions: embedding.len(),
            embedding,
            usage_json: json!({"prompt_tokens": 127, "total_tokens": 127}),
        })
    }

    async fn embed_many(&self, _: EmbeddingBatchRequest) -> Result<EmbeddingBatchResponse> {
        bail!("batch embedding is not used for the repair fixture")
    }

    async fn vision_extract(&self, request: VisionRequest) -> Result<VisionResponse> {
        let pool = self.billing_pool.as_ref().context("unexpected vision call")?;
        admit_fixture_send(
            pool,
            &request.model_name,
            "chat/completions",
            json!({"model": request.model_name}),
        )
        .await?;
        Ok(VisionResponse {
            provider_kind: request.provider_kind.clone(),
            model_name: request.model_name.clone(),
            output_text: "A lantern.".into(),
            usage_json: json!({"prompt_tokens": 17, "completion_tokens": 5, "total_tokens": 22}),
        })
    }
}

async fn admit_fixture_send(
    pool: &sqlx::PgPool,
    model: &str,
    path: &str,
    body: Value,
) -> Result<Uuid> {
    let scope = current_send_scope().context("provider scope")?;
    let attribution = scope.attribution();
    let provider_call_id = scope.logical_id();
    billing_repository::admit_provider_send(
        pool,
        billing_repository::ProviderSendRequest {
            required_scope: None,
            caller: &DispatchCaller::Unattributed,
            model,
            endpoint: &format!("https://provider.example/v1/{path}"),
            body: &body,
            attribution: &attribution,
            provider_call_id,
        },
    )
    .await
    .map_err(|error| anyhow!("provider admission: {error:?}"))?;
    publish_test_send_row(provider_call_id);
    Ok(attribution.owning_execution_id)
}

#[derive(Clone, Debug)]
struct VerificationObservation {
    execution_id: String,
    question_sha256: String,
    manifest_sha256: String,
    answer_sha256: String,
    completeness: String,
    support: String,
    must_preserve_links: usize,
}

fn verify_clarification_evidence(gateway: &RepairGateway, prompt: &str) -> Result<String> {
    let request: Value = serde_json::from_str(prompt)?;
    let expected_question = if gateway.case == RepairCase::ClarificationEvidenceSelected {
        CRITERION_QUESTION
    } else {
        QUESTION
    };
    ensure!(request["question"] == expected_question, "unexpected verifier question");
    let clarifications = request["clarifications"].as_array().context("missing clarifications")?;
    let [clarification] = clarifications.as_slice() else {
        bail!("expected one bound child clarification: {clarifications:?}");
    };
    let candidates = clarification["candidates"].as_array().context("clarification candidates")?;
    let local = candidates
        .iter()
        .find(|candidate| candidate["label"] == LOCAL_VARIANT)
        .context("local candidate missing from child clarification")?;
    ensure!(candidates.len() >= 2, "child clarification must offer multiple choices");
    let passage = request["sources"]
        .as_array()
        .context("verifier sources")?
        .iter()
        .filter_map(|source| source["passages"].as_array())
        .flatten()
        .find(|passage| passage["text"].as_str().is_some_and(|text| text.contains(LOCAL_FACT)))
        .context("read source absent from semantic verifier input")?;
    let passage_id = passage["passageId"].as_str().context("source passage handle")?;
    let units = request["units"].as_array().context("verifier units")?;
    let mut verdicts = Vec::new();
    for unit in units {
        let text = unit["text"].as_str().context("answer unit text")?.trim();
        ensure!(text == LOCAL_ANSWER, "unexpected answer unit: {text:?}");
        verdicts.push(json!({
            "unitId": unit["unitId"],
            "support": "supported",
            "assertsDocumentAbsence": false,
            "evidence": [{"passageId": passage_id}],
            "mustPreservePassages": []
        }));
    }
    let [unit] = units.as_slice() else { bail!("expected one factual unit: {units:?}") };
    let resolution = if gateway.case == RepairCase::ClarificationEvidenceSelected {
        json!({
            "clarificationId": clarification["clarificationId"],
            "decision": "user_criterion",
            "candidateId": local["candidateId"],
            "selection": {
                "criterionContextSha256": request["questionSha256"],
                "selectionUnitId": unit["unitId"],
                "confirmed": true
            },
            "evidence": []
        })
    } else {
        json!({
            "clarificationId": clarification["clarificationId"],
            "decision": "unresolved",
            "candidateId": null,
            "selection": null,
            "evidence": []
        })
    };
    let attribution = current_send_attribution().context("semantic execution attribution")?;
    gateway
        .clarification_verifications
        .lock()
        .map_err(|_| anyhow!("clarification verification log poisoned"))?
        .push(json!({
            "executionId": attribution.owning_execution_id,
            "request": request,
            "resolution": resolution,
        }));
    Ok(json!({
        "protocolVersion": request["protocolVersion"],
        "questionSha256": request["questionSha256"],
        "checkedAnswerSha256": request["checkedAnswerSha256"],
        "evidenceManifestSha256": request["evidenceManifestSha256"],
        "units": verdicts,
        "completeness": "complete",
        "missingCaveats": [],
        "responseClassification": "factual_answer",
        "clarificationResolutions": [resolution]
    })
    .to_string())
}

fn verify_fixture_answer(gateway: &RepairGateway, prompt: &str) -> Result<String> {
    let case = gateway.case;
    let preserved_passage_case = gateway.preserved_passage_case();
    let request: Value = serde_json::from_str(prompt)?;
    let sources = request["sources"].as_array().context("fixture verification sources")?;
    let units = request["units"].as_array().context("fixture verification units")?;
    let source_text = match case {
        RepairCase::ProcedureStep
        | RepairCase::PortalToolEvidence
        | RepairCase::PortalDeniedSource
        | RepairCase::PortalClarification
        | RepairCase::PortalPreservedPassage
        | RepairCase::PortalPreservedPassageReverificationFails
        | RepairCase::ClarificationEvidenceUnresolved
        | RepairCase::ClarificationEvidenceSelected => CONTENT,
        RepairCase::CompletenessCaveat => CAVEAT_CONTENT,
    };
    let reverify_failure = case == RepairCase::PortalPreservedPassageReverificationFails
        && units
            .iter()
            .filter_map(|unit| unit["text"].as_str())
            .any(|text| text.contains(PRESERVED_STATEMENT));
    let mut verdicts = Vec::with_capacity(units.len());
    let mut procedure_complete = false;
    let mut must_preserve_links = 0usize;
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
        if reverify_failure {
            verdicts.push(json!({
                "unitId": unit["unitId"],
                "support": "insufficient_evidence",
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
            !steps.is_empty()
                && steps.iter().all(|step| {
                    let expected = if preserved_passage_case && *step == PRESERVED_DRAFT_STEP {
                        PRESERVED_STATEMENT
                    } else {
                        *step
                    };
                    source_text.contains(expected)
                }),
            "fixture unit is not supported by the source: {text:?}"
        );
        procedure_complete |= steps.contains(&"Set brightness to medium.")
            || (preserved_passage_case && steps.contains(&PRESERVED_DRAFT_STEP));
        let mut passage_ids = std::collections::BTreeSet::new();
        let mut preserved_passage_id = None;
        for step in steps {
            let expected = if preserved_passage_case && step == PRESERVED_DRAFT_STEP {
                PRESERVED_STATEMENT
            } else {
                step
            };
            let passage_id = sources
                .iter()
                .filter(|source| {
                    !gateway.continuation
                        || source["textSha256"]
                            == json!(hex::encode(Sha256::digest(CONTINUATION_CONTENT)))
                })
                .filter_map(|source| source["passages"].as_array())
                .flatten()
                .find(|p| p["text"].as_str().is_some_and(|body| body.contains(expected)))
                .and_then(|p| p["passageId"].as_str())
                .with_context(|| {
                    format!("fixture unit has no exact source passage: {expected:?}")
                })?;
            if preserved_passage_case && expected == PRESERVED_STATEMENT {
                preserved_passage_id = Some(passage_id);
            }
            passage_ids.insert(passage_id);
        }
        let evidence: Vec<_> = passage_ids.into_iter().map(|id| json!({"passageId": id})).collect();
        let must_preserve = if let Some(passage_id) = preserved_passage_id
            && !text.contains(PRESERVED_STATEMENT)
        {
            ensure!(
                evidence.iter().any(|link| link["passageId"] == json!(passage_id)),
                "mustPreservePassages must reference already bound evidence"
            );
            must_preserve_links += 1;
            json!([{"passageId": passage_id}])
        } else {
            json!([])
        };
        verdicts.push(json!({
            "unitId": unit["unitId"],
            "support": "supported",
            "assertsDocumentAbsence": false,
            "evidence": evidence,
            "mustPreservePassages": must_preserve
        }));
    }

    let (completeness, caveats) = match case {
        RepairCase::ProcedureStep
        | RepairCase::PortalToolEvidence
        | RepairCase::PortalDeniedSource
        | RepairCase::PortalClarification
        | RepairCase::PortalPreservedPassage
        | RepairCase::PortalPreservedPassageReverificationFails
        | RepairCase::ClarificationEvidenceUnresolved
        | RepairCase::ClarificationEvidenceSelected => (
            if procedure_complete && !reverify_failure { "complete" } else { "undetermined" },
            json!([]),
        ),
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
            support: if reverify_failure {
                "insufficient_evidence".to_string()
            } else {
                "supported".to_string()
            },
            must_preserve_links,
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

async fn bind_provider(
    fixture: &QueryGroundingAppFixture,
    other_library: Option<Uuid>,
) -> Result<String> {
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

    let vision = fixture.source_png.as_ref().map(|_| "extract_text");
    for purpose in
        ["agent", "query_compile", "query_answer", "embed_chunk"].into_iter().chain(vision)
    {
        let model = models
            .iter()
            .find(|row| row.allowed_binding_purposes.iter().any(|allowed| allowed == purpose))
            .with_context(|| format!("fixture model for {purpose}"))?;
        for library_id in std::iter::once(fixture.library_id).chain(other_library) {
            ai_repository::create_binding(
                pool,
                ai_repository::CreateAiBindingInput {
                    scope_kind: "library",
                    workspace_id: Some(fixture.workspace_id),
                    library_id: Some(library_id),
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

pub(super) async fn check_parent_clarification_readback(paid_retry: bool) -> Result<()> {
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    let result = Box::pin(observe_parent_clarification_readback(&mut fixture, paid_retry)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)?;
    if paid_retry {
        return Ok(());
    }
    for selected in [false, true] {
        let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
        fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
        let result = Box::pin(observe_clarification_with_evidence(&mut fixture, selected)).await;
        let cleanup = fixture.cleanup().await;
        result.and(cleanup)?;
    }
    Ok(())
}

async fn observe_clarification_with_evidence(
    fixture: &mut QueryGroundingAppFixture,
    selected: bool,
) -> Result<()> {
    let profile = bind_provider(fixture, None).await?;
    let mut local = None;
    for (title, content, checksum) in [
        (LOCAL_VARIANT, LOCAL_FACT, "clarification-evidence-local"),
        (
            "Lantern brightness remote mode",
            "Lantern brightness remote mode is available.",
            "clarification-evidence-remote",
        ),
    ] {
        let source = seed_search(fixture, profile.clone(), content, checksum).await?;
        sqlx::query("update knowledge_document set title = $2 where document_id = $1")
            .bind(source.document_id)
            .bind(title)
            .execute(&fixture.state.persistence.postgres)
            .await?;
        sqlx::query("update knowledge_revision set title = $2 where revision_id = $1")
            .bind(source.revision_id)
            .bind(title)
            .execute(&fixture.state.persistence.postgres)
            .await?;
        if title == LOCAL_VARIANT {
            local = Some(source);
        }
    }
    let local = local.context("local source")?;
    let pool = &fixture.state.persistence.postgres;
    let workspace = catalog_repository::get_workspace_by_id(pool, fixture.workspace_id)
        .await?
        .context("workspace")?;
    let library = catalog_repository::get_library_by_id(pool, fixture.library_id)
        .await?
        .context("library")?;
    let gateway = Arc::new(RepairGateway {
        case: if selected {
            RepairCase::ClarificationEvidenceSelected
        } else {
            RepairCase::ClarificationEvidenceUnresolved
        },
        portal: Some(PortalChoice {
            library_ref: format!("{}/{}", workspace.slug, library.slug),
            document_id: local.document_id,
            revision_id: local.revision_id,
        }),
        ..RepairGateway::default()
    });
    fixture.state.llm_gateway = gateway.clone();
    let state = &fixture.state;
    let pool = &state.persistence.postgres;
    let token = mint_api_token(
        pool,
        Some(fixture.workspace_id),
        "workspace",
        "Clarification evidence reader",
        &["query_run", "query_read", "library_read", "document_read"],
    )
    .await?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {}", token.plaintext))?,
    );
    let auth = ironrag_backend::interfaces::http::auth::resolve_optional_auth_context_from_headers(
        state, &headers,
    )
    .await
    .map_err(|error| anyhow!("{error}"))?
    .context("clarification evidence authentication")?;
    let question = if selected { CRITERION_QUESTION } else { QUESTION };
    let response = Box::pin(query::create_session_turn(
        auth.clone(),
        State(state.clone()),
        Path(fixture.conversation_id),
        HeaderMap::from_iter([(header::ACCEPT, HeaderValue::from_static("text/event-stream"))]),
        axum::Json(serde_json::from_value(json!({"contentText": question, "topK": TOP_K}))?),
    ))
    .await
    .map_err(|error| anyhow!("{error}"))?;
    ensure!(response.status() == StatusCode::OK, "unexpected response status");
    let parent_id = Uuid::parse_str(
        response
            .headers()
            .get("x-ironrag-query-execution-id")
            .context("parent execution")?
            .to_str()?,
    )?;
    let bytes = tokio::time::timeout(
        Duration::from_secs(30),
        axum::body::to_bytes(response.into_body(), 512 * 1024),
    )
    .await??;
    let observed = observe_portal_stream(&bytes)?;
    ensure!(observed.failure.is_none(), "parent failed: {:?}", observed.failure);
    let tool_names: Vec<_> = observed
        .tool_finished
        .iter()
        .map(|(_, name, error)| {
            assert!(!error, "tool {name} failed");
            name.as_str()
        })
        .collect();
    assert_eq!(tool_names, ["grounded_answer", "search_documents", "read_document"]);
    let completion = observed.completion.context("missing completed event")?;
    let streamed: AssistantExecutionDetail = serde_json::from_value(completion["detail"].clone())?;
    let axum::Json(readback) =
        Box::pin(query::get_execution(auth.clone(), State(state.clone()), Path(parent_id)))
            .await
            .map_err(|error| anyhow!("{error}"))?;
    assert_eq!(streamed.execution.id, parent_id);
    assert_eq!(readback.answer_disposition, streamed.answer_disposition);
    assert_eq!(readback.clarification, streamed.clarification);
    assert_eq!(readback.response_turn, streamed.response_turn);
    let body = &streamed.response_turn.as_ref().context("parent response")?.content_text;
    if selected {
        assert_eq!(streamed.answer_disposition, AssistantAnswerDisposition::FactualReady);
        assert!(!streamed.clarification.required);
        assert_eq!(body, LOCAL_ANSWER);
        let report = readback.semantic_verification.as_ref().context("semantic report")?;
        let SemanticVerificationOutcome::Completed { assessment } = &report.outcome else {
            bail!("semantic verification did not complete: {:?}", report.outcome);
        };
        assert_eq!(assessment.claim_support, SemanticClaimSupport::Supported);
        assert!(assessment.units.iter().all(|unit| !unit.evidence.is_empty()));
        assert_eq!(report.checked_answer_sha256, hex::encode(Sha256::digest(LOCAL_ANSWER)));
        assert!(
            report.sources.iter().any(|source| {
                source.document_id == local.document_id
                    && source.document_revision_id == local.revision_id
                    && source.text.contains(LOCAL_FACT)
            }),
            "semantic report must retain the exact read source"
        );
    } else {
        assert_eq!(streamed.answer_disposition, AssistantAnswerDisposition::Clarification);
        assert!(streamed.clarification.required);
        let clarification =
            streamed.clarification.question.as_deref().context("parent question")?;
        ensure!(!clarification.trim().is_empty(), "empty parent clarification");
        assert_eq!(body, clarification);
        assert_ne!(body, LOCAL_ANSWER);
    }
    let (child_id, failed) = check_clarification_lineage(pool, parent_id).await?;
    assert!(failed.is_none());
    let axum::Json(child) =
        Box::pin(query::get_execution(auth, State(state.clone()), Path(child_id)))
            .await
            .map_err(|error| anyhow!("{error}"))?;
    assert_eq!(child.answer_disposition, AssistantAnswerDisposition::Clarification);
    assert!(child.clarification.required);
    let receipts = gateway
        .clarification_verifications
        .lock()
        .map_err(|_| anyhow!("clarification verification log poisoned"))?;
    let [receipt] = receipts.as_slice() else {
        bail!("expected one parent semantic call: {receipts:?}")
    };
    assert_eq!(receipt["executionId"], json!(parent_id));
    let request = &receipt["request"];
    assert_eq!(request["question"], question);
    let clarification = &request["clarifications"][0];
    assert_eq!(clarification["question"], json!(child.clarification.question));
    let expected_labels: HashSet<_> = child
        .clarification
        .answer_candidates
        .iter()
        .map(|candidate| candidate.label.as_str())
        .collect();
    let actual_labels: HashSet<_> = clarification["candidates"]
        .as_array()
        .context("semantic candidates")?
        .iter()
        .map(|candidate| candidate["label"].as_str().context("candidate label"))
        .collect::<Result<_>>()?;
    assert_eq!(actual_labels, expected_labels);
    assert_eq!(receipt["resolution"]["clarificationId"], clarification["clarificationId"]);
    assert_eq!(
        receipt["resolution"]["decision"],
        if selected { "user_criterion" } else { "unresolved" }
    );
    Ok(())
}

async fn check_clarification_lineage(
    pool: &sqlx::PgPool,
    parent_id: Uuid,
) -> Result<(Uuid, Option<Uuid>)> {
    let children: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "select child.id, child.runtime_execution_id from query_execution child
         join runtime_execution child_runtime on child_runtime.id = child.runtime_execution_id
         join query_execution parent on parent.runtime_execution_id = child_runtime.parent_execution_id
         where parent.id = $1 order by child.started_at, child.id",
    )
    .bind(parent_id)
    .fetch_all(pool)
    .await?;
    let parent = load_snapshot(pool, parent_id).await?.context("missing parent snapshot")?;
    let mut iterations = parent.iterations.iter();
    let (&(child_id, runtime_id), attempts) = children.split_last().context("missing child")?;
    let failed = match attempts {
        [] => None,
        &[(failed_id, failed_runtime)] => {
            let step = iterations.next().context("missing failed iteration")?;
            let [call] = step.response_tool_calls.as_slice() else {
                bail!("expected one failed call")
            };
            assert_eq!(call.name, "grounded_answer");
            assert!(call.is_error);
            assert_eq!(call.child_started_before_error, Some(true));
            assert_eq!(step.child_query_execution_ids, [failed_id]);
            assert_eq!(step.child_runtime_execution_ids, [failed_runtime]);
            Some(failed_id)
        }
        _ => bail!("unexpected child attempts: {attempts:?}"),
    };
    let success = iterations.next().context("missing tool iteration")?;
    let call = only_tool_call(&success.response_tool_calls, "grounded_answer")?;
    assert!(call.result_json.is_none());
    assert!(call.replayed_query_execution_id.is_none());
    assert!(call.child_started_before_error.is_none());
    assert_eq!(success.child_query_execution_ids, [child_id]);
    assert_eq!(success.child_runtime_execution_ids, [runtime_id]);
    assert!(iterations.all(|step| {
        step.child_query_execution_ids.is_empty() && step.child_runtime_execution_ids.is_empty()
    }));
    Ok((child_id, failed))
}

async fn usage_reader(fixture: &QueryGroundingAppFixture) -> Result<AuthContext> {
    let state = &fixture.state;
    let pool = &state.persistence.postgres;
    let ops = mint_api_token(
        pool,
        Some(fixture.workspace_id),
        "workspace",
        "Usage reader",
        &["ops_read"],
    )
    .await?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {}", ops.plaintext))?,
    );
    ironrag_backend::interfaces::http::auth::resolve_optional_auth_context_from_headers(
        state, &headers,
    )
    .await
    .map_err(|error| anyhow!("{error}"))?
    .context("usage authentication")
}

async fn check_paid_retry(
    fixture: &QueryGroundingAppFixture,
    reader: AuthContext,
    failed: Uuid,
    retry: Uuid,
) -> Result<()> {
    let state = &fixture.state;
    let usage = usage_reader(fixture).await?;
    let axum::Json(detail) =
        Box::pin(query::get_execution(reader.clone(), State(state.clone()), Path(failed))).await?;
    assert!(detail.response_turn.is_none());
    assert_eq!(json!(detail.execution.lifecycle_state), "failed");
    assert!(matches!(
        Box::pin(query::get_execution_llm_context(
            reader.clone(),
            State(state.clone()),
            Path(failed)
        ))
        .await,
        Err(ApiError::NotFound(_))
    ));
    let axum::Json(retried) = Box::pin(query::get_execution_llm_context(
        reader.clone(),
        State(state.clone()),
        Path(retry),
    ))
    .await?;
    assert_eq!(retried.execution_id, retry);
    for id in [failed, retry] {
        let owner = (BillingExecutionOwnerKind::QueryExecution, id);
        assert!(matches!(
            billing::get_execution_cost(reader.clone(), State(state.clone()), Path(owner)).await,
            Err(ApiError::Unauthorized)
        ));
        assert!(matches!(
            Box::pin(query::get_execution(usage.clone(), State(state.clone()), Path(id))).await,
            Err(ApiError::Unauthorized)
        ));
        assert!(matches!(
            Box::pin(query::get_execution_llm_context(
                usage.clone(),
                State(state.clone()),
                Path(id)
            ))
            .await,
            Err(ApiError::Unauthorized)
        ));
        let axum::Json(cost) =
            billing::get_execution_cost(usage.clone(), State(state.clone()), Path(owner)).await?;
        assert_eq!(cost.owning_execution_id, id);
        ensure!(
            cost.total_cost.is_some_and(|amount| amount > Default::default()),
            "no positive charge: {cost:?}"
        );
        assert_eq!(cost.currency_code.as_deref(), Some("USD"));
    }
    Ok(())
}

async fn observe_parent_clarification_readback(
    fixture: &mut QueryGroundingAppFixture,
    paid_retry: bool,
) -> Result<()> {
    let profile = bind_provider(fixture, None).await?;
    for (title, content, checksum) in [
        (
            "Lantern brightness local mode",
            "Configure lantern brightness in local mode.",
            "clarification-local",
        ),
        (
            "Lantern brightness remote mode",
            "Configure lantern brightness in remote mode.",
            "clarification-remote",
        ),
    ] {
        let source = seed_search(fixture, profile.clone(), content, checksum).await?;
        sqlx::query("update knowledge_document set title = $2 where document_id = $1")
            .bind(source.document_id)
            .bind(title)
            .execute(&fixture.state.persistence.postgres)
            .await?;
        sqlx::query("update knowledge_revision set title = $2 where revision_id = $1")
            .bind(source.revision_id)
            .bind(title)
            .execute(&fixture.state.persistence.postgres)
            .await?;
    }
    let pool = &fixture.state.persistence.postgres;
    let workspace = catalog_repository::get_workspace_by_id(pool, fixture.workspace_id)
        .await?
        .context("workspace")?;
    let library = catalog_repository::get_library_by_id(pool, fixture.library_id)
        .await?
        .context("library")?;
    fixture.state.llm_gateway = Arc::new(RepairGateway {
        case: RepairCase::PortalClarification,
        billing_pool: paid_retry.then(|| pool.clone()),
        portal: Some(PortalChoice {
            library_ref: format!("{}/{}", workspace.slug, library.slug),
            document_id: Uuid::nil(),
            revision_id: Uuid::nil(),
        }),
        ..RepairGateway::default()
    });
    let state = &fixture.state;
    let pool = &state.persistence.postgres;
    let token = mint_api_token(
        pool,
        Some(fixture.workspace_id),
        "workspace",
        "Clarification reader",
        &["query_run", "library_read", "document_read"],
    )
    .await?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {}", token.plaintext))?,
    );
    let auth = ironrag_backend::interfaces::http::auth::resolve_optional_auth_context_from_headers(
        state, &headers,
    )
    .await
    .map_err(|error| anyhow!("{error}"))?
    .context("clarification authentication")?;
    let question = if paid_retry { RETRY_QUESTION } else { QUESTION };
    let response = Box::pin(query::create_session_turn(
        auth.clone(),
        State(state.clone()),
        Path(fixture.conversation_id),
        HeaderMap::from_iter([(header::ACCEPT, HeaderValue::from_static("text/event-stream"))]),
        axum::Json(serde_json::from_value(json!({"contentText": question, "topK": TOP_K}))?),
    ))
    .await
    .map_err(|error| anyhow!("{error}"))?;
    ensure!(response.status() == StatusCode::OK, "unexpected response status");
    let parent_id = Uuid::parse_str(
        response
            .headers()
            .get("x-ironrag-query-execution-id")
            .context("parent execution")?
            .to_str()?,
    )?;
    let bytes = tokio::time::timeout(
        Duration::from_secs(30),
        axum::body::to_bytes(response.into_body(), 512 * 1024),
    )
    .await??;
    let observed = observe_portal_stream(&bytes)?;
    ensure!(observed.failure.is_none(), "parent failed: {:?}", observed.failure);
    ensure!(
        observed.tool_finished.iter().any(|(_, name, error)| name == "grounded_answer" && !error),
        "child tool did not complete"
    );
    let completion = observed.completion.context("missing completed event")?;
    let streamed: AssistantExecutionDetail = serde_json::from_value(completion["detail"].clone())?;
    let axum::Json(readback) =
        Box::pin(query::get_execution(auth.clone(), State(state.clone()), Path(parent_id)))
            .await
            .map_err(|error| anyhow!("{error}"))?;
    assert_eq!(streamed.answer_disposition, AssistantAnswerDisposition::Clarification);
    assert!(streamed.clarification.required);
    let question =
        streamed.clarification.question.as_deref().context("parent clarification question")?;
    ensure!(!question.trim().is_empty(), "parent question is empty");
    assert_ne!(question, "Use local mode.");
    assert_eq!(streamed.response_turn.as_ref().context("parent response")?.content_text, question);
    assert_eq!(readback.answer_disposition, streamed.answer_disposition);
    assert_eq!(readback.clarification, streamed.clarification);
    assert_eq!(readback.response_turn, streamed.response_turn);

    let (child_id, failed) = check_clarification_lineage(pool, parent_id).await?;
    assert_eq!(failed.is_some(), paid_retry);
    if let Some(failed) = failed {
        return Box::pin(check_paid_retry(fixture, auth, failed, child_id)).await;
    }
    let axum::Json(child) =
        Box::pin(query::get_execution(auth, State(state.clone()), Path(child_id)))
            .await
            .map_err(|error| anyhow!("{error}"))?;
    assert_eq!(child.answer_disposition, AssistantAnswerDisposition::Clarification);
    assert!(child.clarification.required);
    ensure!(
        child.clarification.question.as_deref().is_some_and(|q| !q.trim().is_empty()),
        "child question missing"
    );
    let router = Router::new().nest("/v1", mcp::router()).with_state(state.clone());
    let reply = mcp_tool_call_support::call_tool(
        router,
        MCP_PATH,
        &token.plaintext,
        "external-clarification",
        "grounded_answer",
        json!({
            "library": format!("{}/{}", workspace.slug, library.slug),
            "query": QUESTION, "topK": TOP_K, "responseProfile": "full"
        }),
    )
    .await?;
    assert_eq!(reply["result"]["isError"], false);
    let full = &reply["result"]["structuredContent"];
    assert_eq!(full["responseProfile"], "full");
    assert_eq!(full["libraryId"], json!(fixture.library_id));
    let external = Uuid::parse_str(full["executionId"].as_str().context("MCP execution")?)?;
    assert_ne!(external, parent_id);
    assert_ne!(external, child_id);
    assert_eq!(full["executionDetail"]["answerDisposition"], "clarification");
    assert_eq!(full["clarification"]["required"], true);
    assert_eq!(full["readiness"]["clarificationRequired"], true);
    assert_eq!(full["finalAnswerReady"], false);
    assert_eq!(full["finalizable"], false);
    assert_eq!(full["repairPolicy"]["required"], false);
    let prompt = full["clarification"]["question"].as_str().context("MCP question")?;
    ensure!(!prompt.trim().is_empty(), "empty MCP question");
    assert_eq!(full["executionDetail"]["clarification"]["question"], prompt);
    ensure!(full["answerBody"].as_str().is_some_and(|body| body.starts_with(prompt)));
    Ok(())
}

async fn seed_search(
    fixture: &QueryGroundingAppFixture,
    profile_key: String,
    content: &str,
    text_checksum: &str,
) -> Result<SourcePin> {
    seed_search_at(fixture, profile_key, content, text_checksum, None, None).await
}

async fn seed_search_at(
    fixture: &QueryGroundingAppFixture,
    profile_key: String,
    content: &str,
    text_checksum: &str,
    occurred_at: Option<chrono::DateTime<Utc>>,
    search_text: Option<&str>,
) -> Result<SourcePin> {
    let search_text = search_text.unwrap_or(content);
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
        end_offset: i32::try_from(search_text.chars().count())?,
        token_count: Some(i32::try_from(search_text.split_whitespace().count())?),
        chunk_kind: Some("paragraph".to_owned()),
        content_text: search_text.to_owned(),
        normalized_text: search_text.to_owned(),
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
        occurred_at,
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
            occurred_at,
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
    let result =
        Box::pin(observe_portal_evidence_readback(&mut fixture, PortalPersistenceCase::Normal))
            .await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)?;
    check_portal_persistence_case(PortalPersistenceCase::Continuation).await
}

pub(super) async fn check_portal_tool_costs() -> Result<()> {
    let (mut fixture, _storage, _png) =
        Box::pin(QueryGroundingAppFixture::create_with_filesystem_image()).await?;
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    let result =
        Box::pin(observe_portal_evidence_readback(&mut fixture, PortalPersistenceCase::PaidImage))
            .await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PortalPersistenceCase {
    Normal,
    Continuation,
    Reprepared { include_references: bool },
    PaidImage,
    FailSecondInsert,
    Unpublish,
    ExistingChildChunk,
    RevisionLockConflict,
    GrantLockConflict,
}

async fn check_portal_persistence_case(case: PortalPersistenceCase) -> Result<()> {
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    let result = Box::pin(observe_portal_evidence_readback(&mut fixture, case)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

pub(super) async fn check_portal_existing_child_chunk() -> Result<()> {
    check_portal_persistence_case(PortalPersistenceCase::ExistingChildChunk).await
}

pub(super) async fn check_portal_reprepared_chunk() -> Result<()> {
    for include_references in [true, false] {
        check_portal_persistence_case(PortalPersistenceCase::Reprepared { include_references })
            .await?;
    }
    Ok(())
}

pub(super) async fn check_portal_revision_lock_conflict() -> Result<()> {
    check_portal_persistence_case(PortalPersistenceCase::RevisionLockConflict).await
}

pub(super) async fn check_portal_grant_lock_conflict() -> Result<()> {
    check_portal_persistence_case(PortalPersistenceCase::GrantLockConflict).await
}

pub(super) async fn check_portal_atomic_persistence(fail_second_insert: bool) -> Result<()> {
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    let case = if fail_second_insert {
        PortalPersistenceCase::FailSecondInsert
    } else {
        PortalPersistenceCase::Unpublish
    };
    let result = Box::pin(observe_portal_evidence_readback(&mut fixture, case)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

pub(super) async fn check_portal_denied_source_has_no_chunk_reference() -> Result<()> {
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    let result = Box::pin(observe_portal_denied_source(&mut fixture)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

async fn observe_portal_denied_source(fixture: &mut QueryGroundingAppFixture) -> Result<()> {
    use ironrag_backend::interfaces::http::auth::AuthGrant;

    let profile = bind_provider(fixture, None).await?;
    let denied_source = seed_search(fixture, profile.clone(), CONTENT, "denied-source").await?;
    let allowed_source = seed_search(fixture, profile, CONTENT, "allowed-source").await?;
    let pool = &fixture.state.persistence.postgres;
    let workspace = catalog_repository::get_workspace_by_id(pool, fixture.workspace_id)
        .await?
        .context("workspace")?;
    let library = catalog_repository::get_library_by_id(pool, fixture.library_id)
        .await?
        .context("library")?;
    let library_ref = format!("{}/{}", workspace.slug, library.slug);
    fixture.state.llm_gateway = Arc::new(RepairGateway::for_denied_portal(PortalChoice {
        library_ref,
        document_id: denied_source.document_id,
        revision_id: denied_source.revision_id,
    }));
    let state = &fixture.state;
    let pool = &state.persistence.postgres;
    let actor =
        iam_repository::create_principal(pool, "user", "Limited source reader", None).await?;
    let mut auth = crate::iam_token_support::scoped_workspace_auth(
        actor.id,
        fixture.workspace_id,
        &["query_run"],
    );
    auth.scopes.push("document_read".to_string());
    auth.grants.push(AuthGrant {
        id: Uuid::now_v7(),
        resource_kind: "document".to_string(),
        resource_id: allowed_source.document_id,
        permission_kind: "document_read".to_string(),
        workspace_id: Some(fixture.workspace_id),
        library_id: Some(fixture.library_id),
        document_id: Some(allowed_source.document_id),
    });
    assert_denied_source(fixture, auth, &denied_source).await
}

async fn assert_denied_source(
    fixture: &QueryGroundingAppFixture,
    auth: AuthContext,
    denied_source: &SourcePin,
) -> Result<()> {
    let state = &fixture.state;
    let pool = &state.persistence.postgres;
    let response = Box::pin(query::create_session_turn(
        auth,
        State(state.clone()),
        Path(fixture.conversation_id),
        HeaderMap::from_iter([(header::ACCEPT, HeaderValue::from_static("text/event-stream"))]),
        axum::Json(serde_json::from_value(json!({"contentText": QUESTION, "topK": TOP_K}))?),
    ))
    .await
    .map_err(|error| anyhow!("{error}"))?;
    ensure!(response.status() == StatusCode::OK, "denied-source portal status");
    let execution_id = Uuid::parse_str(
        response.headers().get("x-ironrag-query-execution-id").context("execution ID")?.to_str()?,
    )?;
    let bytes = tokio::time::timeout(
        Duration::from_secs(30),
        axum::body::to_bytes(response.into_body(), 512 * 1024),
    )
    .await??;
    let observed = observe_portal_stream(&bytes)?;
    ensure!(
        observed
            .tool_finished
            .iter()
            .any(|(_, name, is_error)| name == "read_document" && *is_error),
        "read_document must reject the inaccessible document: started={:?}, finished={:?}, failure={:?}",
        observed.tool_started,
        observed.tool_finished,
        observed.failure
    );
    let snapshot = load_snapshot(pool, execution_id).await?.context("denied-source snapshot")?;
    let call = snapshot
        .iterations
        .iter()
        .flat_map(|iteration| &iteration.response_tool_calls)
        .find(|call| call.name == "read_document")
        .context("denied source read was not executed")?;
    assert_eq!(call.billing_executions.as_deref(), Some([].as_slice()));
    let arguments: Value = serde_json::from_str(&call.arguments_json)?;
    assert_eq!(arguments["documentId"], json!(denied_source.document_id));
    let bundle_count: i64 = sqlx::query_scalar(
        "select count(*) from knowledge_bundle_chunk edge
         join knowledge_context_bundle bundle on bundle.bundle_id = edge.bundle_id
         where bundle.query_execution_id = $1 and edge.chunk_id = $2",
    )
    .bind(execution_id)
    .bind(denied_source.chunk_id)
    .fetch_one(pool)
    .await?;
    let query_count: i64 = sqlx::query_scalar(
        "select count(*) from query_chunk_reference where execution_id = $1 and chunk_id = $2",
    )
    .bind(execution_id)
    .bind(denied_source.chunk_id)
    .fetch_one(pool)
    .await?;
    assert_eq!((bundle_count, query_count), (0, 0));
    Ok(())
}

async fn observe_portal_evidence_readback(
    fixture: &mut QueryGroundingAppFixture,
    case: PortalPersistenceCase,
) -> Result<()> {
    let other = if case == PortalPersistenceCase::PaidImage {
        Some(
            catalog_repository::create_library(
                &fixture.state.persistence.postgres,
                fixture.workspace_id,
                "other",
                "Other",
                None,
                None,
            )
            .await?
            .id,
        )
    } else {
        None
    };
    let profile_key = bind_provider(fixture, other).await?;
    let content =
        if case == PortalPersistenceCase::Continuation { CONTINUATION_CONTENT } else { CONTENT };
    let source = seed_search_at(
        fixture,
        profile_key.clone(),
        content,
        "repair-fixture-lantern",
        None,
        (case == PortalPersistenceCase::Continuation).then_some(CONTINUATION_PREFIX),
    )
    .await?;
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
    let mut gateway = RepairGateway::for_portal(PortalChoice {
        library_ref: library_ref.clone(),
        document_id: source.document_id,
        revision_id: source.revision_id,
    });
    if case == PortalPersistenceCase::Continuation {
        gateway.continuation = true;
        gateway.omit_search_references = true;
    }
    let reprepare = if let PortalPersistenceCase::Reprepared { include_references } = case {
        gateway.omit_search_references = !include_references;
        Some(
            fixture
                .state
                .runtime_graph_projection_cache
                .pause_next_graph_read(fixture.library_id)
                .await,
        )
    } else {
        None
    };
    if case == PortalPersistenceCase::PaidImage {
        gateway.billing_pool = Some(fixture.state.persistence.postgres.clone());
    }
    if case == PortalPersistenceCase::Unpublish {
        gateway.unpublish_on_verification =
            Some((fixture.state.persistence.postgres.clone(), source.document_id));
    }
    if case == PortalPersistenceCase::ExistingChildChunk {
        gateway.existing_chunk_on_verification =
            Some((fixture.state.persistence.postgres.clone(), source.chunk_id));
    }
    fixture.state.llm_gateway = Arc::new(gateway);
    let state = &fixture.state;
    let pool = &state.persistence.postgres;
    let mut conflicting_writer = if case == PortalPersistenceCase::RevisionLockConflict {
        let mut tx = pool.begin().await?;
        sqlx::query("select revision_id from knowledge_revision where revision_id = $1 for update")
            .bind(source.revision_id)
            .fetch_one(&mut *tx)
            .await?;
        Some(tx)
    } else {
        None
    };
    if case == PortalPersistenceCase::FailSecondInsert {
        sqlx::query("create sequence test_second_insert_reached").execute(pool).await?;
        sqlx::query(
            "create function test_reject_query_chunk_reference() returns trigger
             language plpgsql as $$ begin
                 if exists (
                     select 1 from knowledge_bundle_chunk edge
                     join knowledge_context_bundle bundle on bundle.bundle_id = edge.bundle_id
                     where bundle.query_execution_id = new.execution_id
                       and edge.chunk_id = new.chunk_id
                 ) then
                     perform nextval('test_second_insert_reached');
                     raise exception 'test rejection of query chunk reference';
                 end if;
                 return new;
             end $$",
        )
        .execute(pool)
        .await?;
        sqlx::query(
            "create trigger test_reject_query_chunk_reference
             before insert on query_chunk_reference for each row
             execute function test_reject_query_chunk_reference()",
        )
        .execute(pool)
        .await?;
    }
    let token = mint_api_token(
        pool,
        Some(fixture.workspace_id),
        "workspace",
        "Portal evidence reader",
        &["query_run", "library_read", "document_read"],
    )
    .await?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {}", token.plaintext))?,
    );
    let auth = ironrag_backend::interfaces::http::auth::resolve_optional_auth_context_from_headers(
        state, &headers,
    )
    .await
    .map_err(|error| anyhow!("{error}"))?
    .context("portal evidence authentication")?;
    if case == PortalPersistenceCase::GrantLockConflict {
        let mut tx = pool.begin().await?;
        sqlx::query(
            "delete from iam_grant where principal_id = $1
               and permission_kind in ('document_read', 'library_read')
             returning id",
        )
        .bind(auth.principal_id)
        .fetch_one(&mut *tx)
        .await?;
        conflicting_writer = Some(tx);
    }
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
    let replace = async {
        if let Some((reached, release)) = reprepare {
            reached.await?;
            let change = match case {
                PortalPersistenceCase::Reprepared { include_references: true } => {
                    "update knowledge_chunk set span_end = span_end - 1 where chunk_id = $1"
                }
                _ => {
                    "update knowledge_chunk set content_text = 'Changed source' where chunk_id = $1"
                }
            };
            let updated = sqlx::query(change).bind(source.chunk_id).execute(pool).await?;
            assert_eq!(updated.rows_affected(), 1);
            release.send(()).map_err(|()| anyhow!("search reader dropped"))?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let (bytes, ()) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::try_join!(
            async {
                Ok::<_, anyhow::Error>(
                    axum::body::to_bytes(response.into_body(), 512 * 1024).await?,
                )
            },
            replace,
        )
    })
    .await??;
    if let Some(tx) = conflicting_writer {
        tx.rollback().await?;
    }
    let observed = observe_portal_stream(&bytes)?;
    if matches!(
        case,
        PortalPersistenceCase::FailSecondInsert
            | PortalPersistenceCase::Unpublish
            | PortalPersistenceCase::RevisionLockConflict
            | PortalPersistenceCase::GrantLockConflict
    ) {
        let parent = load_snapshot(pool, parent_id).await?.context("portal parent snapshot")?;
        let searched = parent.iterations.first().context("missing search iteration")?;
        let search_result = tool_structured_content(only_tool_call(
            &searched.response_tool_calls,
            "search_documents",
        )?)?;
        assert!(
            search_result["hits"]
                .as_array()
                .context("search hits")?
                .iter()
                .any(|hit| hit["documentId"] == json!(source.document_id))
        );
        let bundle_count: i64 = sqlx::query_scalar(
            "select count(*) from knowledge_bundle_chunk edge
             join knowledge_context_bundle bundle on bundle.bundle_id = edge.bundle_id
             where bundle.query_execution_id = $1 and edge.chunk_id = $2",
        )
        .bind(parent_id)
        .bind(source.chunk_id)
        .fetch_one(pool)
        .await?;
        let query_count: i64 = sqlx::query_scalar(
            "select count(*) from query_chunk_reference where execution_id = $1 and chunk_id = $2",
        )
        .bind(parent_id)
        .bind(source.chunk_id)
        .fetch_one(pool)
        .await?;
        assert_eq!((bundle_count, query_count), (0, 0));
        if case == PortalPersistenceCase::FailSecondInsert {
            ensure!(observed.failure.is_some(), "second insert did not fail the turn");
            let reached: bool =
                sqlx::query_scalar("select is_called from test_second_insert_reached")
                    .fetch_one(pool)
                    .await?;
            assert!(reached, "the second insert was not attempted after the first projection");
        } else if matches!(
            case,
            PortalPersistenceCase::RevisionLockConflict | PortalPersistenceCase::GrantLockConflict
        ) {
            ensure!(observed.failure.is_some(), "conflicting writer did not fail the turn");
            let failed =
                ironrag_backend::infra::repositories::query_repository::get_execution_by_id(
                    pool, parent_id,
                )
                .await?
                .context("missing failed portal execution")?;
            assert_eq!(failed.failure_code.as_deref(), Some("query_agent_grounding_failed"));
        } else {
            // Removing the publication head makes the execution stale: the
            // detail read correctly refuses it, so the turn must fail with the
            // exact not-found code rather than complete with stale evidence.
            let failure =
                observed.failure.as_ref().context("the stale-execution turn was not refused")?;
            assert_eq!(
                failure["code"].as_str(),
                Some("not_found"),
                "unexpected stale-execution failure: {failure}"
            );
            assert!(
                observed
                    .tool_finished
                    .iter()
                    .any(|(_, name, error)| name == "read_document" && !error)
            );
            let readable_revision: Option<Uuid> = sqlx::query_scalar(
                "select readable_revision_id from content_document_head where document_id = $1",
            )
            .bind(source.document_id)
            .fetch_one(pool)
            .await?;
            assert!(readable_revision.is_none(), "the admitted publication head was not removed");
        }
        return Ok(());
    }
    if case == PortalPersistenceCase::Continuation {
        ensure!(observed.failure.is_none(), "portal turn failed: {:?}", observed.failure);
        let completion = observed.completion.context("missing portal completion")?;
        let parent = load_snapshot(pool, parent_id).await?.context("portal snapshot")?;
        let [searched, first, second, answer, _verification] = parent.iterations.as_slice() else {
            bail!("unexpected portal iteration count: {}", parent.iterations.len());
        };
        let search = only_tool_call(&searched.response_tool_calls, "search_documents")?;
        let search_result = tool_structured_content(search)?;
        let hit = search_result["hits"]
            .as_array()
            .context("search hits")?
            .iter()
            .find(|hit| hit["documentId"] == json!(source.document_id))
            .context("search hit")?;
        assert_eq!(hit["latestRevisionId"], json!(source.revision_id));
        ensure!(!hit.to_string().contains("Set brightness to medium."), "search hit exposed fact");
        let first_call = only_tool_call(&first.response_tool_calls, "read_document")?;
        let first_args: Value = serde_json::from_str(&first_call.arguments_json)?;
        assert_eq!(first_args["expectedRevisionId"], json!(source.revision_id));
        let first_result = tool_structured_content(first_call)?;
        assert_eq!(first_result["sliceStartOffset"], json!(0));
        let second_call = only_tool_call(&second.response_tool_calls, "read_document")?;
        let second_args: Value = serde_json::from_str(&second_call.arguments_json)?;
        assert_eq!(second_args["continuationToken"], first_result["continuationToken"]);
        assert!(second_args["continuationToken"].is_string());
        assert_eq!(second_args["expectedRevisionId"], json!(source.revision_id));
        let second_result = tool_structured_content(second_call)?;
        assert_eq!(second_result["documentId"], json!(source.document_id));
        assert_eq!(second_result["latestRevisionId"], json!(source.revision_id));
        assert_eq!(first_result["sliceEndOffset"], second_result["sliceStartOffset"]);
        let second_text = second_result["content"].as_str().context("continuation content")?;
        assert!(second_text.contains("Set brightness to medium."));
        assert_eq!(answer.response_text.as_deref(), Some("Set brightness to medium."));
        let streamed: AssistantExecutionDetail =
            serde_json::from_value(completion["detail"].clone())?;
        let axum::Json(detail) =
            Box::pin(query::get_execution(auth, State(state.clone()), Path(parent_id)))
                .await
                .map_err(|error| anyhow!("{error}"))?;
        assert_eq!(detail.response_turn, streamed.response_turn);
        assert_eq!(detail.answer_disposition, AssistantAnswerDisposition::FactualReady);
        let report = detail.semantic_verification.as_ref().context("semantic report")?;
        let SemanticVerificationOutcome::Completed { assessment } = &report.outcome else {
            bail!("semantic verification did not complete");
        };
        assert_eq!(assessment.claim_support, SemanticClaimSupport::Supported);
        let second_start =
            second_result["sliceStartOffset"].as_u64().context("second start")? as usize;
        let second_end = second_result["sliceEndOffset"].as_u64().context("second end")? as usize;
        let window = detail
            .document_window_references
            .iter()
            .find(|window| {
                window.document_id == source.document_id
                    && window.revision_id == source.revision_id
                    && window.slice_start_offset <= second_start
                    && window.slice_end_offset >= second_end
            })
            .context("continuation window missing after GET")?;
        let semantic_source = assert_portal_window_source(
            &detail,
            &source,
            window.slice_start_offset,
            window.slice_end_offset,
            &window.excerpt,
            CONTINUATION_CONTENT,
        )?;
        ensure!(
            assessment.units.iter().flat_map(|unit| &unit.evidence).any(|link| {
                link.source_id == semantic_source.source_id
                    && semantic_source.text.get(link.span.start..link.span.end)
                        == Some(link.quote.as_str())
                    && second_text.contains(&link.quote)
                    && link.quote.contains("Set brightness to medium.")
                    && semantic_source.text.get(..link.span.start).is_some_and(|prefix| {
                        let start = window.slice_start_offset + prefix.chars().count();
                        start >= second_start && start + link.quote.chars().count() <= second_end
                    })
            }),
            "no exact semantic evidence from the continuation linked to the persisted window"
        );
        return Ok(());
    }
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
    let admitted_search = read
        .request_messages
        .iter()
        .find(|message| {
            message.role == "tool" && message.name.as_deref() == Some("search_documents")
        })
        .and_then(|message| message.content.as_deref())
        .context("search result was not admitted to the next model request")?;
    let admitted_search: Value = serde_json::from_str(admitted_search)?;
    let admitted_hit = admitted_search["structuredContent"]["hits"]
        .as_array()
        .context("admitted search hits")?
        .iter()
        .find(|hit| hit["documentId"] == json!(source.document_id))
        .context("seeded search window was not admitted")?;
    assert_eq!(admitted_hit["latestRevisionId"], json!(source.revision_id));
    assert_eq!(admitted_hit["excerpt"], json!(CONTENT));
    assert_eq!(admitted_hit["excerptStartOffset"], json!(0));
    assert_eq!(admitted_hit["excerptEndOffset"], json!(CONTENT.chars().count()));
    if let PortalPersistenceCase::Reprepared { include_references } = case {
        assert_eq!(hit.get("chunkReferences").is_some(), include_references);
        assert_eq!(parent.final_answer.as_deref(), Some(SECOND_ANSWER));
        let persisted: bool = sqlx::query_scalar(
            "select exists(select from query_chunk_reference where execution_id = $1)
              or exists(select from knowledge_bundle_chunk edge
                 join knowledge_context_bundle bundle on bundle.bundle_id = edge.bundle_id
                 where bundle.query_execution_id = $1)",
        )
        .bind(parent_id)
        .fetch_one(pool)
        .await?;
        assert!(!persisted, "a changed chunk must not replace the exact document slice");
        return Ok(());
    }
    // Prove this fixture exercises a complete selected chunk, rather than
    // attributing an arbitrary overlapping search window after the fact.
    assert_eq!(hit["excerpt"], json!(CONTENT));
    assert_eq!(hit["excerptStartOffset"], json!(0));
    assert_eq!(hit["excerptEndOffset"], json!(CONTENT.chars().count()));
    assert!(
        hit["chunkReferences"]
            .as_array()
            .context("search hit chunk references")?
            .iter()
            .any(|reference| reference["chunkId"] == json!(source.chunk_id)),
        "the selected search hit did not retrieve the seeded chunk"
    );
    let prepared: (Uuid, Uuid, Option<i32>, Option<i32>, String, String, String) =
        sqlx::query_as(
            "select document_id, revision_id, span_start, span_end, content_text, normalized_text, chunk_state
             from knowledge_chunk where chunk_id = $1",
        )
        .bind(source.chunk_id)
        .fetch_one(pool)
        .await?;
    assert_eq!(
        prepared,
        (
            source.document_id,
            source.revision_id,
            Some(0),
            Some(i32::try_from(CONTENT.chars().count())?),
            CONTENT.to_string(),
            CONTENT.to_string(),
            "ready".to_string(),
        )
    );

    let read_call = only_tool_call(&read.response_tool_calls, "read_document")?;
    if case == PortalPersistenceCase::PaidImage {
        Box::pin(assert_tool_costs(fixture, &auth, parent_id, &source)).await?;
    } else {
        assert_eq!(read_call.billing_executions.as_deref(), Some([].as_slice()));
    }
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
    let report = detail.semantic_verification.as_ref().context("portal semantic report")?;
    let same_text_sources: Vec<_> = report
        .sources
        .iter()
        .filter(|entry| {
            entry.document_id == source.document_id
                && entry.document_revision_id == source.revision_id
                && entry.text == CONTENT
        })
        .collect();
    assert_eq!(
        same_text_sources.len(),
        1,
        "the same admitted full chunk and document window must be counted once in semantic evidence: {same_text_sources:?}"
    );
    let parent_turn_id = assert_portal_pinned_answer(&detail, &source, SECOND_ANSWER, CONTENT)?;
    let bundle_chunks: Vec<Uuid> = sqlx::query_scalar(
        "select edge.chunk_id from knowledge_bundle_chunk edge
         join knowledge_context_bundle bundle on bundle.bundle_id = edge.bundle_id
         where bundle.query_execution_id = $1 order by edge.chunk_id",
    )
    .bind(parent_id)
    .fetch_all(pool)
    .await?;
    let query_chunks: Vec<Uuid> = sqlx::query_scalar(
        "select chunk_id from query_chunk_reference where execution_id = $1 order by chunk_id",
    )
    .bind(parent_id)
    .fetch_all(pool)
    .await?;
    assert_eq!(bundle_chunks, vec![source.chunk_id]);
    assert_eq!(query_chunks, vec![source.chunk_id]);
    let reason: Option<String> = sqlx::query_scalar(
        "select edge.inclusion_reason from knowledge_bundle_chunk edge
         join knowledge_context_bundle bundle on bundle.bundle_id = edge.bundle_id
         where bundle.query_execution_id = $1 and edge.chunk_id = $2",
    )
    .bind(parent_id)
    .bind(source.chunk_id)
    .fetch_one(pool)
    .await?;
    assert_eq!(reason.as_deref(), Some("admitted_search_chunk"));
    let protected_documents: Value =
        sqlx::query_scalar("select protected_documents from query_execution where id = $1")
            .bind(parent_id)
            .fetch_one(pool)
            .await?;
    assert_eq!(protected_documents, json!([[source.document_id, source.revision_id]]));
    let (current, wrong_revision, metadata_only): (bool, bool, bool) = sqlx::query_as(
        "select query_documents_current(workspace_id, library_id, protected_documents),
                query_documents_current(workspace_id, library_id,
                    jsonb_build_array(jsonb_build_array($2::uuid, $3::uuid))),
                query_documents_current(workspace_id, library_id,
                    jsonb_build_array(jsonb_build_array($2::uuid, null)))
         from query_execution where id = $1",
    )
    .bind(parent_id)
    .bind(source.document_id)
    .bind(Uuid::now_v7())
    .fetch_one(pool)
    .await?;
    assert_eq!((current, wrong_revision, metadata_only), (true, false, false));
    if case == PortalPersistenceCase::ExistingChildChunk {
        let (rank, score): (i32, f64) = sqlx::query_as(
            "select edge.rank, edge.score from knowledge_bundle_chunk edge
             join knowledge_context_bundle bundle on bundle.bundle_id = edge.bundle_id
             where bundle.query_execution_id = $1 and edge.chunk_id = $2",
        )
        .bind(parent_id)
        .bind(source.chunk_id)
        .fetch_one(pool)
        .await?;
        assert_eq!((rank, score), (97, 0.25));
        let revoked =
            iam_repository::revoke_active_api_token_secrets(pool, auth.principal_id).await?;
        assert_eq!(revoked.len(), 1);
        let replacement = ironrag_backend::shared::auth_tokens::mint_plaintext_api_token();
        iam_repository::create_api_token_secret(
            pool,
            auth.principal_id,
            &ironrag_backend::interfaces::http::auth::hash_token(&replacement),
        )
        .await?;
        assert!(matches!(
            Box::pin(query::get_execution(auth.clone(), State(state.clone()), Path(parent_id)))
                .await,
            Err(ApiError::Unauthorized)
        ));
    }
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
    if case == PortalPersistenceCase::Normal {
        let removed = sqlx::query(
            "delete from iam_grant where principal_id = $1
             and permission_kind in ('document_read', 'library_read')",
        )
        .bind(auth.principal_id)
        .execute(pool)
        .await?;
        assert_eq!(removed.rows_affected(), 2);
        // Keep the original request context: the boundary must refresh it.
        assert!(matches!(
            Box::pin(query::get_execution(auth.clone(), State(state.clone()), Path(parent_id)))
                .await,
            Err(ApiError::NotFound(_))
        ));
        assert!(matches!(
            Box::pin(query::get_execution_llm_context(
                auth.clone(),
                State(state.clone()),
                Path(parent_id)
            ))
            .await,
            Err(ApiError::NotFound(_))
        ));
        let axum::Json(turns) = Box::pin(query::list_session_turns(
            auth.clone(),
            State(state.clone()),
            Path(fixture.conversation_id),
        ))
        .await
        .map_err(|error| anyhow!("{error}"))?;
        let axum::Json(session) =
            Box::pin(query::get_session(auth, State(state.clone()), Path(fixture.conversation_id)))
                .await
                .map_err(|error| anyhow!("{error}"))?;
        let turns = serde_json::to_value(turns)?;
        assert_eq!(turns["total"], 1);
        assert!(!turns.to_string().contains(SECOND_ANSWER));
        assert!(!serde_json::to_string(&session)?.contains(SECOND_ANSWER));
    } else if let Some(other_id) = other {
        Box::pin(check_other_library_read(
            fixture,
            auth,
            &source,
            other_id,
            library_ref,
            profile_key,
        ))
        .await?;
    }
    eprintln!(
        "accepted={parent_id} stop={:?} owner_get=200 outsider_get=401 response_turn={parent_turn_id} disposition={:?} document={} revision={}",
        stop.stopped_reason, detail.answer_disposition, source.document_id, source.revision_id
    );
    Ok(())
}

async fn assert_tool_costs(
    fixture: &QueryGroundingAppFixture,
    reader: &AuthContext,
    parent: Uuid,
    source: &SourcePin,
) -> Result<()> {
    let state = &fixture.state;
    let usage = usage_reader(fixture).await?;
    let axum::Json(snapshot) = Box::pin(query::get_execution_llm_context(
        reader.clone(),
        State(state.clone()),
        Path(parent),
    ))
    .await?;
    for (iteration, tool, kind) in [
        (0, "search_documents", BillingExecutionOwnerKind::KnowledgeSearch),
        (1, "read_document", BillingExecutionOwnerKind::McpDocumentRead),
    ] {
        let call = only_tool_call(&snapshot.iterations[iteration].response_tool_calls, tool)?;
        let Some([link]) = call.billing_executions.as_deref() else {
            bail!("expected a single billing owner for {tool}");
        };
        assert_eq!(link.owning_execution_kind, kind);
        let id = link.owning_execution_id;
        let owner = (kind, id);
        assert!(matches!(
            billing::get_execution_cost(reader.clone(), State(state.clone()), Path(owner)).await,
            Err(ApiError::Unauthorized)
        ));
        let axum::Json(cost) =
            billing::get_execution_cost(usage.clone(), State(state.clone()), Path(owner)).await?;
        assert_eq!((cost.owning_execution_kind, cost.owning_execution_id), owner);
        assert_eq!(
            (cost.workspace_id, cost.library_id),
            (fixture.workspace_id, fixture.library_id)
        );
        assert_eq!((cost.provider_call_count, cost.unpriced_provider_call_count), (1, 0));
        assert_eq!(cost.currency_code.as_deref(), Some("USD"));
        ensure!(
            cost.total_cost.is_some_and(|amount| amount > Default::default()),
            "{tool} not charged: {cost:?}"
        );
        if kind == BillingExecutionOwnerKind::McpDocumentRead {
            let document: (Uuid, Uuid) = sqlx::query_as(
                "select document_id, revision_id from billing_document_read where id=$1",
            )
            .bind(id)
            .fetch_one(&state.persistence.postgres)
            .await?;
            assert_eq!(document, (source.document_id, source.revision_id));
        }
    }
    Ok(())
}

async fn check_other_library_read(
    fixture: &mut QueryGroundingAppFixture,
    auth: AuthContext,
    source: &SourcePin,
    other_id: Uuid,
    library_ref: String,
    profile_key: String,
) -> Result<()> {
    fixture.library_id = other_id;
    fixture.source_png = None;
    // An empty library rejects the turn before the model can request the foreign image.
    seed_search(fixture, profile_key, "Local text only.", "other-library-text").await?;
    fixture.conversation_id = query_repository::create_conversation(
        &fixture.state.persistence.postgres,
        &query_repository::NewQueryConversation {
            workspace_id: fixture.workspace_id,
            library_id: other_id,
            created_by_principal_id: None,
            title: None,
            conversation_state: "active",
            request_surface: "ui",
        },
        8,
    )
    .await?
    .id;
    fixture.state.llm_gateway = Arc::new(RepairGateway::for_denied_portal(PortalChoice {
        library_ref,
        document_id: source.document_id,
        revision_id: source.revision_id,
    }));
    assert_denied_source(fixture, auth, source).await?;
    let reads: i64 = sqlx::query_scalar("select count(*) from billing_document_read")
        .fetch_one(&fixture.state.persistence.postgres)
        .await?;
    assert_eq!(reads, 1, "cross-library call reserved another image description");
    Ok(())
}

#[derive(Default)]
pub(super) struct PortalStreamObservation {
    pub(super) failure: Option<Value>,
    pub(super) completion: Option<Value>,
    tool_started: Vec<(usize, String)>,
    tool_finished: Vec<(usize, String, bool)>,
    model_responses: Vec<(usize, usize, bool)>,
}

pub(super) fn observe_portal_stream(bytes: &[u8]) -> Result<PortalStreamObservation> {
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
    let [reference] = detail.chunk_references.as_slice() else {
        bail!("expected the admitted full search chunk: {:?}", detail.chunk_references)
    };
    assert_eq!(reference.chunk_id, expected.chunk_id);
    assert_eq!(reference.document_id, Some(expected.document_id));
    assert_eq!(reference.revision_id, Some(expected.revision_id));
    let report = detail.semantic_verification.as_ref().context("persisted semantic report")?;
    assert_portal_window_source(
        detail,
        expected,
        0,
        expected_content.chars().count(),
        expected_content,
        expected_content,
    )?;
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

fn assert_portal_window_source<'a>(
    detail: &'a AssistantExecutionDetail,
    expected: &SourcePin,
    start: usize,
    end: usize,
    expected_content: &str,
    canonical_content: &str,
) -> Result<&'a SemanticSourceEntry> {
    let byte_offset = |offset| {
        canonical_content
            .char_indices()
            .map(|(index, _)| index)
            .chain(std::iter::once(canonical_content.len()))
            .nth(offset)
    };
    let byte_start = byte_offset(start).context("window start exceeds canonical text")?;
    let byte_end = byte_offset(end).context("window end exceeds canonical text")?;
    assert_eq!(canonical_content.get(byte_start..byte_end), Some(expected_content));
    let report = detail.semantic_verification.as_ref().context("persisted semantic report")?;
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
            reference.slice_start_offset == start
                && reference.slice_end_offset == end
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
                    SemanticSourceLocator::DocumentSlice { start: source_start, end: source_end }
                        if *source_start == byte_start && *source_end == byte_end
                )
                && source.text == expected_content
        })
        .context("the semantic report does not expose the exact read window")?;
    assert_eq!(
        window.semantic_source_id.as_deref(),
        Some(report_source.source_id.as_str()),
        "the document window is not linked to the semantic source it proves"
    );
    Ok(report_source)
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

pub(super) async fn check_event_window_boundaries() -> Result<()> {
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    let gateway = Arc::new(RepairGateway { event_window: true, ..RepairGateway::default() });
    fixture.state.llm_gateway = gateway.clone();
    let result = Box::pin(observe_event_window_boundaries(&fixture, &gateway)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

async fn observe_event_window_boundaries(
    fixture: &QueryGroundingAppFixture,
    gateway: &RepairGateway,
) -> Result<()> {
    let profile = bind_provider(fixture, None).await?;
    let cases = [
        ("beforeleft", Some("2025-01-01T23:59:59.999Z"), false),
        ("leftedge", Some("2025-01-02T00:00:00.000Z"), true),
        ("beforeright", Some("2025-01-02T23:59:59.999Z"), true),
        ("rightedge", Some("2025-01-03T00:00:00.000Z"), false),
        ("undated", None, false),
    ];
    let mut sources = Vec::new();
    for (marker, timestamp, included) in cases {
        let timestamp = timestamp
            .map(chrono::DateTime::parse_from_rfc3339)
            .transpose()?
            .map(|value| value.with_timezone(&Utc));
        let content = format!("{CONTENT} Event marker {marker}.");
        let source =
            seed_search_at(fixture, profile.clone(), &content, marker, timestamp, None).await?;
        let stored: (Option<chrono::DateTime<Utc>>,) =
            sqlx::query_as("select occurred_at from knowledge_chunk where chunk_id = $1")
                .bind(source.chunk_id)
                .fetch_one(&fixture.state.persistence.postgres)
                .await?;
        ensure!(stored.0 == timestamp, "canonical timestamp differs for {marker}");
        sources.push((marker, included, source));
    }

    use ironrag_backend::{
        domains::agent_runtime::RuntimeSurfaceKind,
        services::query::service::{ExecuteConversationTurnCommand, GroundedAnswerOrigin},
    };
    let result = fixture
        .state
        .application_services
        .query
        .execute_grounded_answer_turn(
            &fixture.state,
            ExecuteConversationTurnCommand {
                conversation_id: fixture.conversation_id,
                author_principal_id: None,
                surface_kind: RuntimeSurfaceKind::Mcp,
                content_text: "List lantern events during the selected day.".to_owned(),
                external_prior_turns: Vec::new(),
                top_k: 24,
                include_debug: false,
            },
            GroundedAnswerOrigin::Primary,
            None,
        )
        .await
        .map_err(|error| anyhow!("grounded answer failed: {error}"))?;
    let ir = result.query_ir.as_ref().context("missing typed query IR")?;
    let (start, end) = ir.resolved_temporal_bounds();
    ensure!(
        start
            == Some(
                chrono::DateTime::parse_from_rfc3339("2025-01-02T00:00:00Z")?.with_timezone(&Utc)
            )
            && end
                == Some(
                    chrono::DateTime::parse_from_rfc3339("2025-01-03T00:00:00Z")?
                        .with_timezone(&Utc)
                ),
        "typed event window did not resolve with timezone offset"
    );
    let report =
        result.semantic_verification.as_ref().context("missing semantic source manifest")?;
    let prompts = gateway.answer_prompts.lock().map_err(|_| anyhow!("prompt log poisoned"))?;
    let prompt = prompts.first().context("answer context not reached")?;
    for (marker, included, source) in &sources {
        ensure!(
            prompt.contains(marker) == *included,
            "answer context has wrong event membership for {marker}"
        );
        let matches: Vec<_> = report
            .sources
            .iter()
            .filter(|entry| {
                entry.document_id == source.document_id
                    && entry.document_revision_id == source.revision_id
                    && entry.locator == (SemanticSourceLocator::Chunk { chunk_id: source.chunk_id })
                    && entry.text.contains(marker)
            })
            .collect();
        ensure!(
            matches.len() == usize::from(*included),
            "source manifest has wrong event membership for {marker}"
        );
    }
    Ok(())
}

pub(super) async fn check_external_repair() -> Result<()> {
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    fixture.state.llm_gateway = Arc::new(RepairGateway::default());
    let result = Box::pin(observe_external_repair(&fixture)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

async fn observe_external_repair(fixture: &QueryGroundingAppFixture) -> Result<()> {
    let profile_key = bind_provider(fixture, None).await?;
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
    let profile_key = bind_provider(fixture, None).await?;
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
                    "query":"How do I set the lantern brightness to medium?",
                    "responseProfile":"compact","maxReferences":8,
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

pub(super) async fn check_ui_agent_preserved_passage_repair() -> Result<()> {
    Box::pin(check_ui_agent_preserved_passage_case(false)).await?;
    Box::pin(check_ui_agent_preserved_passage_case(true)).await
}

async fn check_ui_agent_preserved_passage_case(reverify_fails: bool) -> Result<()> {
    let mut fixture = Box::pin(QueryGroundingAppFixture::create()).await?;
    fixture.state.retrieval_intelligence.semantic_rerank.mode = SemanticRerankMode::Off;
    let result = Box::pin(observe_ui_agent_preserved_passage(&mut fixture, reverify_fails)).await;
    let cleanup = fixture.cleanup().await;
    result.and(cleanup)
}

async fn observe_ui_agent_preserved_passage(
    fixture: &mut QueryGroundingAppFixture,
    reverify_fails: bool,
) -> Result<()> {
    let profile_key = bind_provider(fixture, None).await?;
    let source =
        seed_search(fixture, profile_key, CONTENT, "repair-fixture-lantern-preserved-passage")
            .await?;
    let library_ref = {
        let pool = &fixture.state.persistence.postgres;
        let workspace = catalog_repository::get_workspace_by_id(pool, fixture.workspace_id)
            .await?
            .context("preserved passage workspace")?;
        let library = catalog_repository::get_library_by_id(pool, fixture.library_id)
            .await?
            .context("preserved passage library")?;
        format!("{}/{}", workspace.slug, library.slug)
    };
    let gateway = Arc::new(RepairGateway::for_portal_preserved_passage(
        PortalChoice {
            library_ref,
            document_id: source.document_id,
            revision_id: source.revision_id,
        },
        reverify_fails,
    ));
    fixture.state.llm_gateway = gateway.clone();
    let state = &fixture.state;
    let pool = &state.persistence.postgres;
    let token = mint_api_token(
        pool,
        Some(fixture.workspace_id),
        "workspace",
        if reverify_fails {
            "UI preserved passage failure reader"
        } else {
            "UI preserved passage reader"
        },
        &["query_run", "library_read", "document_read"],
    )
    .await?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {}", token.plaintext))?,
    );
    let auth = ironrag_backend::interfaces::http::auth::resolve_optional_auth_context_from_headers(
        state, &headers,
    )
    .await
    .map_err(|error| anyhow!("{error}"))?
    .context("preserved passage authentication")?;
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
    ensure!(
        observed.failure.is_none(),
        "preserved passage portal turn failed: {:?}",
        observed.failure
    );
    let completion = observed.completion.context("SSE never delivered completion")?;
    let streamed: AssistantExecutionDetail = serde_json::from_value(completion["detail"].clone())?;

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
    let flow: Vec<&str> = sends
        .iter()
        .filter_map(|send| {
            matches!(
                send.call_kind.as_str(),
                "query_agent"
                    | "query_answer_literal_revision"
                    | "query_answer_semantic_verification"
            )
            .then_some(send.call_kind.as_str())
        })
        .collect();
    assert_eq!(
        flow,
        [
            "query_agent",
            "query_agent",
            "query_agent",
            "query_answer_semantic_verification",
            "query_answer_literal_revision",
            "query_answer_semantic_verification",
        ],
        "unexpected preserved-passage provider call order: {sends:?}"
    );
    for send in sends.iter().filter(|send| {
        matches!(
            send.call_kind.as_str(),
            "query_agent" | "query_answer_literal_revision" | "query_answer_semantic_verification"
        )
    }) {
        assert_eq!(
            send.owning_execution_id,
            Some(parent_id),
            "preserved-passage call {} belongs to another execution: {send:?}",
            send.call_kind
        );
        ensure!(
            send.provider_call_id.is_some(),
            "preserved-passage call {} has no provider call id: {send:?}",
            send.call_kind
        );
    }

    let verifications = gateway.verifications()?;
    ensure!(verifications.len() == 2, "expected two verification observations: {verifications:?}");
    let [initial, revised] = verifications.as_slice() else {
        bail!("expected exactly two verification observations")
    };
    assert_eq!(initial.execution_id, parent_id.to_string());
    assert_eq!(revised.execution_id, parent_id.to_string());
    assert_eq!(initial.question_sha256, revised.question_sha256);
    assert_eq!(
        initial.manifest_sha256, revised.manifest_sha256,
        "the preserved-statements revision must keep the same authorized evidence manifest"
    );
    assert_eq!(initial.answer_sha256, hex::encode(Sha256::digest(PRESERVED_DRAFT_ANSWER)));
    assert_eq!(revised.answer_sha256, hex::encode(Sha256::digest(SECOND_ANSWER)));
    assert_eq!(initial.support, "supported");
    assert_eq!(initial.completeness, "complete");
    assert_eq!(
        initial.must_preserve_links, 1,
        "the initial verifier must bind mustPreservePassages to existing evidence"
    );
    if reverify_fails {
        assert_eq!(revised.support, "insufficient_evidence");
        assert_eq!(revised.completeness, "undetermined");
        assert_eq!(revised.must_preserve_links, 0);
    } else {
        assert_eq!(revised.support, "supported");
        assert_eq!(revised.completeness, "complete");
        assert_eq!(
            revised.must_preserve_links, 0,
            "the re-verifier confirms the verbatim wording instead of asking for it again"
        );
    }

    let revision_prompts = gateway.revision_prompts()?;
    ensure!(
        revision_prompts.len() == 1,
        "expected exactly one preserved-statements revision request: {}",
        revision_prompts.len()
    );
    ensure!(
        revision_prompts[0].contains(PRESERVED_STATEMENT),
        "the revision request did not carry the exact required statement"
    );
    ensure!(
        revision_prompts[0].contains(PRESERVED_DRAFT_ANSWER),
        "the revision request did not carry the draft answer"
    );

    let snapshot = load_snapshot(pool, parent_id).await?.context("preserved passage snapshot")?;
    assert_eq!(
        snapshot.iterations.len(),
        6,
        "the persisted snapshot must keep tool, verifier, revision, and re-verifier calls"
    );
    assert_eq!(snapshot.iterations[2].response_text.as_deref(), Some(PRESERVED_DRAFT_ANSWER));
    assert_eq!(
        snapshot.iterations[4].response_text.as_deref(),
        Some(SECOND_ANSWER),
        "the revised answer iteration must remain in the persisted transcript"
    );
    ensure!(
        snapshot.iterations[3].response_text.is_some()
            && snapshot.iterations[5].response_text.is_some(),
        "both semantic verifier responses must remain in the persisted transcript"
    );
    let expected_final = if reverify_fails { PRESERVED_DRAFT_ANSWER } else { SECOND_ANSWER };
    assert_eq!(snapshot.final_answer.as_deref(), Some(expected_final));

    let axum::Json(detail) =
        Box::pin(query::get_execution(auth.clone(), State(state.clone()), Path(parent_id)))
            .await
            .map_err(|error| anyhow!("{error}"))?;
    assert_eq!(detail.execution.id, parent_id);
    assert_eq!(streamed.execution.id, parent_id);
    assert_eq!(streamed.answer_disposition, detail.answer_disposition);
    assert_eq!(streamed.response_turn, detail.response_turn);
    assert_eq!(detail.execution.failure_code, None);
    assert_eq!(detail.runtime_summary.lifecycle_state, "completed");
    let turn = detail.response_turn.as_ref().context("persisted response turn")?;
    if reverify_fails {
        assert_eq!(detail.answer_disposition, AssistantAnswerDisposition::NonTerminal);
        assert_eq!(detail.verification_state, AssistantVerificationState::PartiallySupported);
        assert!(
            detail
                .verification_warnings
                .iter()
                .any(|warning| warning.code == "exact_wording_omitted"),
            "missing verbatim wording must block factual readiness: {:?}",
            detail.verification_warnings
        );
        assert_eq!(turn.content_text, PRESERVED_DRAFT_ANSWER);
        let report = detail.semantic_verification.as_ref().context("initial semantic report")?;
        assert_eq!(
            report.checked_answer_sha256,
            hex::encode(Sha256::digest(PRESERVED_DRAFT_ANSWER))
        );
    } else {
        assert_portal_pinned_answer(&detail, &source, SECOND_ANSWER, CONTENT)?;
        let report = detail.semantic_verification.as_ref().context("revised semantic report")?;
        assert_eq!(report.checked_answer_sha256, hex::encode(Sha256::digest(SECOND_ANSWER)));
        let required = report
            .required_verbatim
            .iter()
            .find_map(|passage| {
                let source =
                    report.sources.iter().find(|source| source.source_id == passage.source_id)?;
                source.text.get(passage.span.start..passage.span.end)
            })
            .context("revised semantic report lost the required verbatim passage")?;
        assert_eq!(required, PRESERVED_STATEMENT);
        assert!(
            !detail
                .verification_warnings
                .iter()
                .any(|warning| warning.code == "exact_wording_omitted"),
            "confirmed revision must not retain the omission warning"
        );
    }
    Ok(())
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
