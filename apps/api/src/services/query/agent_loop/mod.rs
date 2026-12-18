//! LLM turn helpers used by the assistant answer surfaces.
//!
//! The in-app UI assistant runs the same authorized MCP answer catalogue an
//! external agent sees. Every iteration is a real model request: the model
//! chooses the first knowledge call, searches, reads or refines as it decides,
//! and writes the final answer from the returned evidence. No runtime-owned
//! call, required-tool retry or tool-result passthrough stands in for the model, so a
//! provider guard that forbids the request shape fails closed at admission
//! exactly as any other guarded send.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt,
    time::{Duration, Instant},
};

use futures::{StreamExt as _, stream};
use serde_json::Value;
use tokio::sync::mpsc::Sender;
use uuid::Uuid;

use crate::{
    agent_runtime::tasks::query_answer::{
        QueryProviderCall, QueryProviderCallAttribution, QueryProviderCallKind,
    },
    app::state::AppState,
    domains::provider_profiles::ProviderModelSelection,
    domains::query::{QueryTurnKind, resolve_contextual_grounded_answer_top_k},
    domains::{agent_runtime::RuntimeSurfaceKind, ai::AiBindingPurpose},
    integrations::{
        llm::{ChatMessage, ChatToolCall, ChatToolDef, ToolUseRequest, ToolUseResponse},
        retry::ProviderCallError,
    },
    interfaces::http::{
        auth::AuthContext,
        mcp::{
            McpToolSurface,
            tools::{
                self, ToolCallContext, ToolVisibilityCapabilities,
                documents::{READ_DOCUMENT_TOOL_NAME, SEARCH_DOCUMENTS_TOOL_NAME},
            },
        },
        router_support::ApiError,
    },
    mcp_types::AGENT_READ_WINDOW_CHARS,
    services::ai_catalog_service::ResolvedRuntimeBinding,
    services::query::{
        assistant_grounding::{
            AgentEvidenceManifest, AssistantGroundingDocumentReference, AssistantGroundingEvidence,
        },
        completion_policy::GroundedAnswerCompletionEnvelope,
        error::QueryServiceError,
        llm_context_debug::{
            AgentLoopMetadata, AgentStopReason, LlmIterationDebug, ResponseToolCallDebug,
        },
        provider_billing::QueryProviderExecutionContext,
        service::{ExternalConversationTurn, UiToolInvocation},
    },
};

mod compaction;
mod fixed_context;
mod grounding;
mod iteration;
mod loop_completion;
mod provider_calls;
mod state_failure;
mod state_machine;
mod tool_argument_defaults;
mod tool_arguments;
mod tool_dispatch;
mod tool_result;
mod tool_scope;
mod types;

use compaction::*;
#[cfg(test)]
use fixed_context::*;
use grounding::*;
use iteration::*;
use loop_completion::*;
use provider_calls::*;
use state_failure::*;
use state_machine::*;
use tool_argument_defaults::*;
use tool_arguments::*;
use tool_dispatch::*;
pub(crate) use tool_result::native_document_read_reference;
use tool_result::*;
use tool_scope::*;
use types::*;

pub(crate) use fixed_context::{
    LiteralRevisionRequest, SingleShotTurnRequest, merge_usage_into, run_literal_revision_turn,
    run_single_shot_turn,
};
#[allow(unused_imports, reason = "used by the HTTP binary target")]
pub(crate) use state_machine::answer_surface_tool_defs;
pub(crate) use state_machine::run_mcp_tool_agent_turn;
pub(crate) use types::{
    AgentChildClarification, AgentLoopActivityEvent, AgentTurnFailure, AgentTurnResult,
    McpToolAgentTurnInput, semantic_clarifications_for_verification,
};

#[cfg(test)]
use crate::{
    domains::iam::PrincipalKind,
    interfaces::http::{
        auth::{AuthGrant, AuthTokenKind},
        authorization::{
            POLICY_LIBRARY_READ, POLICY_MCP_MEMORY_READ, POLICY_QUERY_RUN, POLICY_RUNTIME_READ,
        },
    },
};
#[cfg(test)]
mod compaction_tests;
#[cfg(test)]
mod iteration_tests;
#[cfg(test)]
mod loop_completion_tests;
#[cfg(test)]
mod provider_calls_tests;
#[cfg(test)]
mod state_failure_tests;
#[cfg(test)]
mod state_machine_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tool_argument_defaults_tests;
#[cfg(test)]
mod tool_arguments_tests;
#[cfg(test)]
mod tool_dispatch_tests;
#[cfg(test)]
mod tool_result_tests;
#[cfg(test)]
mod tool_scope_tests;
#[cfg(test)]
mod turn_guard_tests;
#[cfg(test)]
use test_support::*;
