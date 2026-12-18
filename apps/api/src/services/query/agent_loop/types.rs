use super::*;
use crate::{
    domains::query::QueryClarification,
    services::query::execution::semantic_verification::{
        SemanticClarification, SemanticClarificationCandidate,
    },
};

pub(super) const RUNTIME_RETRIEVED_CONTEXT_TOOL: &str = "ironrag_retrieved_context";
pub(super) const RUNTIME_LITERAL_REVISION_CONTEXT_TOOL: &str = "ironrag_literal_revision_context";
pub(super) const GROUNDED_ANSWER_TOOL_NAME: &str = "grounded_answer";
pub(super) const TOOL_MODEL_DEFAULT_CONTENT_CHAR_LIMIT: usize = 3_000;
pub(super) const TOOL_MODEL_GROUNDED_ANSWER_CONTENT_CHAR_LIMIT: usize = 12_000;
pub(super) const TOOL_MODEL_STRUCTURED_JSON_CHAR_LIMIT: usize = 8_000;
pub(super) const TOOL_MODEL_GROUNDED_REFERENCE_LIMIT: usize = 8;
pub(super) const TOOL_DEBUG_RESULT_JSON_CHAR_LIMIT: usize = 96_000;
pub(super) const TOOL_GROUNDING_FRAGMENT_CHAR_LIMIT: usize = 20_000;
pub(super) const TOOL_GROUNDING_TOTAL_CHAR_LIMIT: usize = 80_000;
/// Consecutive tool-running iterations that may yield zero successful *new*
/// tool results (every call errored, was suppressed as a duplicate, or
/// replayed an earlier result) before the loop forces a final answer instead
/// of spinning the remaining iteration/deadline budget on a stuck model. Two
/// is the smallest window that tolerates a single transient miss while still
/// catching a genuine no-progress loop early.
pub(super) const NO_PROGRESS_ITERATION_LIMIT: usize = 2;
/// Hard upper bound for a single tool-call wait, independent of how much turn
/// deadline is left. It bounds one call, not the evidence-collection phase.
pub(super) const PER_TOOL_CALL_MAX_WAIT: Duration = Duration::from_secs(35);
// `grounded_answer` uses the remaining assistant-turn deadline instead of a
// separate cap: large libraries can spend most of that budget in
// retrieve→source-context alone, and a fixed sub-deadline aborts before the
// pipeline can finish even though the turn still has time left.
/// A typed clarification requested by a child `grounded_answer`.
///
/// The child identity stays separate from `child_query_execution_ids`: a
/// clarification is not factual evidence and never enters the source manifest,
/// evidence budget or public answer.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AgentChildClarification {
    pub(crate) child_query_execution_id: Uuid,
    pub(crate) clarification: QueryClarification,
}

/// Final result of one assistant turn.
#[derive(Debug, Clone)]
pub(crate) struct AgentTurnResult {
    pub answer: String,
    pub usage_json: serde_json::Value,
    /// One immutable attribution record per actual provider response.
    pub provider_calls: Vec<QueryProviderCall>,
    pub assistant_grounding: AssistantGroundingEvidence,
    /// Typed, already admitted canonical sources for this agent turn.
    pub evidence_manifest: AgentEvidenceManifest,
    pub(crate) evidence_selection_bounded: Option<
        crate::services::query::execution::semantic_verification::SelectedEvidenceMeasurement,
    >,
    /// Collected from actual MCP tool results, not assistant-authored JSON.
    /// Parent verification checks the durable runtime scope before using child evidence.
    pub child_query_execution_ids: Vec<Uuid>,
    /// Typed clarifications declared by current, same-scope child
    /// `grounded_answer` executions. They are carried for the verifier but are
    /// deliberately not part of the evidence manifest or budget.
    pub child_clarifications: Vec<AgentChildClarification>,
    /// Per-iteration capture of the exact LLM request/response chain,
    /// for the assistant debug panel. Populated unconditionally — the
    /// cost is a few clones and the operator toggles the UI to view.
    pub debug_iterations: Vec<super::super::llm_context_debug::LlmIterationDebug>,
    /// Present when a turn was driven by the MCP client-style agent
    /// loop instead of a single fixed-context answer stage.
    pub agent_loop: Option<AgentLoopMetadata>,
}

/// Bind child clarifications to stable, server-generated verifier handles.
/// Child provenance stays outside the provider input; the verifier can name a
/// candidate only through the handle this function assigns.
pub(crate) fn semantic_clarifications_for_verification(
    child_clarifications: &[AgentChildClarification],
) -> Vec<SemanticClarification> {
    let snapshot = child_clarifications
        .iter()
        .map(|child| (child.child_query_execution_id, &child.clarification))
        .collect::<Vec<_>>();
    let serialized = serde_json::to_string(&snapshot).expect("clarification snapshot serializes");
    let digest = crate::services::query::execution::semantic_verification::answer_hash(&serialized);
    child_clarifications
        .iter()
        .enumerate()
        .map(|(clarification_index, child)| {
            let clarification_id = format!("c{clarification_index}_{digest}");
            SemanticClarification {
                clarification_id: clarification_id.clone(),
                child_query_execution_id: child.child_query_execution_id,
                question: child.clarification.question.clone().unwrap_or_default(),
                candidates: child
                    .clarification
                    .answer_candidates
                    .iter()
                    .enumerate()
                    .map(|(candidate_index, candidate)| SemanticClarificationCandidate {
                        candidate_id: format!("{clarification_id}_{candidate_index}"),
                        label: candidate.label.clone(),
                        kind: candidate.kind.clone(),
                    })
                    .collect(),
            }
        })
        .collect()
}

/// Agent-loop failure with the partial provider transcript preserved
/// for the debug panel.
#[derive(Debug)]
pub(crate) struct AgentTurnFailure {
    pub error: QueryServiceError,
    /// Provider responses completed before the loop failed.
    pub provider_calls: Box<[QueryProviderCall]>,
    pub debug_iterations: Vec<LlmIterationDebug>,
    /// Boxed so the `Err` side of every `Result<_, AgentTurnFailure>` stays small
    /// under `clippy::result_large_err`: the metadata would otherwise push the
    /// struct past the 128-byte default threshold.
    pub agent_loop: Option<Box<AgentLoopMetadata>>,
}

impl AgentTurnFailure {
    pub(super) fn empty(error: impl Into<QueryServiceError>) -> Self {
        Self {
            error: error.into(),
            provider_calls: Box::default(),
            debug_iterations: Vec::new(),
            agent_loop: None,
        }
    }

    pub(super) fn with_loop(
        error: impl Into<QueryServiceError>,
        provider_calls: Vec<QueryProviderCall>,
        debug_iterations: Vec<LlmIterationDebug>,
        agent_loop: AgentLoopMetadata,
    ) -> Self {
        Self {
            error: error.into(),
            provider_calls: provider_calls.into(),
            debug_iterations,
            agent_loop: Some(Box::new(agent_loop)),
        }
    }
}

impl fmt::Display for AgentTurnFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.error)
    }
}

impl Error for AgentTurnFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.error)
    }
}

/// Inputs for the UI assistant's MCP-backed tool loop.
#[derive(Clone)]
pub(crate) struct McpToolAgentTurnInput<'a> {
    pub state: &'a AppState,
    pub execution_context: QueryProviderExecutionContext,
    pub auth: &'a AuthContext,
    pub library_id: Uuid,
    pub library_ref: &'a str,
    pub user_question: &'a str,
    pub contextual_follow_up: bool,
    pub conversation_history: &'a [ChatMessage],
    pub follow_up_context_messages: &'a [ChatMessage],
    pub prior_evidence_manifest: &'a AgentEvidenceManifest,
    pub grounded_answer_tool_history: &'a [ExternalConversationTurn],
    pub request_id: &'a str,
    pub grounded_answer_top_k: usize,
    pub iteration_cap: usize,
    pub max_parallel_actions: usize,
    pub deadline: Duration,
    pub activity_tx: Option<Sender<AgentLoopActivityEvent>>,
}

#[derive(Debug, Clone)]
pub enum AgentLoopActivityEvent {
    ModelRequest {
        iteration: usize,
        provider_kind: String,
        model_name: String,
    },
    ModelResponse {
        iteration: usize,
        provider_kind: String,
        model_name: String,
        tool_call_count: usize,
        has_final_answer: bool,
    },
    ToolCallStarted {
        iteration: usize,
        tool_name: String,
    },
    ToolCallFinished {
        iteration: usize,
        tool_name: String,
        elapsed_ms: u64,
        is_error: bool,
        child_execution_id: Option<Uuid>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::query::{
        QueryAnswerCandidate, QueryAnswerCandidateProvenance, QueryClarification,
    };

    #[test]
    fn child_clarifications_map_to_stable_verifier_input() {
        let entries = vec![AgentChildClarification {
            child_query_execution_id: Uuid::from_u128(70),
            clarification: QueryClarification {
                required: true,
                question: Some("Which route should I use?".to_string()),
                answer_candidates: vec![QueryAnswerCandidate {
                    label: "route-a".to_string(),
                    kind: "document".to_string(),
                    confidence: None,
                    provenance: QueryAnswerCandidateProvenance::default(),
                }],
            },
        }];
        let mapped = semantic_clarifications_for_verification(&entries);
        assert_eq!(mapped.len(), 1);
        assert!(mapped[0].clarification_id.starts_with("c0_"));
        assert_eq!(mapped[0].child_query_execution_id, Uuid::from_u128(70));
        assert_eq!(mapped[0].question, "Which route should I use?");
        assert_eq!(mapped[0].candidates.len(), 1);
        assert_eq!(
            mapped[0].candidates[0].candidate_id,
            format!("{}_0", mapped[0].clarification_id)
        );
        assert_eq!(mapped[0].candidates[0].label, "route-a");
        assert_eq!(mapped[0].candidates[0].kind, "document");
        let mut changed = entries.clone();
        changed[0].clarification.answer_candidates[0].provenance.document_id =
            Some(Uuid::from_u128(71));
        assert_ne!(
            mapped[0].clarification_id,
            semantic_clarifications_for_verification(&changed)[0].clarification_id
        );
        changed = entries.clone();
        changed[0].child_query_execution_id = Uuid::from_u128(72);
        assert_ne!(
            mapped[0].clarification_id,
            semantic_clarifications_for_verification(&changed)[0].clarification_id
        );
        changed = entries.clone();
        changed.push(changed[0].clone());
        changed[1].child_query_execution_id = Uuid::from_u128(73);
        let forward = semantic_clarifications_for_verification(&changed);
        changed.reverse();
        let reverse = semantic_clarifications_for_verification(&changed);
        assert_ne!(forward[0].clarification_id, reverse[1].clarification_id);
    }
}
