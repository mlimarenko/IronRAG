use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use time::SignedDuration;
use tokio::time::{Instant, timeout_at};

use crate::{
    domains::agent_runtime::RuntimeLifecycleState,
    infra::repositories::{
        ai_repository::RequiredFinancialScope,
        runtime_repository::mcp_repair::{self, McpRepairOffer, McpRepairRoot},
    },
    interfaces::http::mcp::{GROUNDED_REPAIR_META_KEY, tools::McpCallContext},
    shared::secret_encryption::{CredentialCipher, SecretPurpose},
};

use super::*;

const MAX_TOKEN_BYTES: usize = 2048;
const REPAIR_WINDOW: SignedDuration = SignedDuration::minutes(3);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SealedOffer {
    query_execution_id: Uuid,
    offer_id: Uuid,
    expires_at: ironrag_contracts::Timestamp,
    binding: RepairBinding,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct RepairBinding {
    provider_id: Uuid,
    scope_id: Uuid,
    policy_fingerprint: String,
    principal_id: Uuid,
    session_fingerprint: [u8; 32],
    workspace_id: Uuid,
    library_id: Uuid,
    input_digest: [u8; 32],
}

pub(super) struct GuardedRepair<'a> {
    context: ToolCallContext<'a>,
    transport: McpCallContext<'a>,
    scope: &'a RequiredFinancialScope,
    binding: RepairBinding,
}

fn refused() -> ApiError {
    ApiError::invalid_mcp_tool_call("grounded answer repair is not authorized")
}

fn request_digest(request: &PreparedGroundedAnswerRequest) -> [u8; 32] {
    fn frame(hasher: &mut Sha256, value: &[u8]) {
        hasher.update((value.len() as u64).to_be_bytes());
        hasher.update(value);
    }

    let mut hasher = Sha256::new();
    frame(&mut hasher, b"ironrag:grounded-repair-input");
    frame(&mut hasher, request.query.as_bytes());
    for turn in &request.external_prior_turns {
        frame(&mut hasher, turn.turn_kind.as_str().as_bytes());
        frame(&mut hasher, turn.content_text.as_bytes());
    }
    hasher.finalize().into()
}

impl<'a> GuardedRepair<'a> {
    pub(super) fn new(
        context: ToolCallContext<'a>,
        scope: &'a RequiredFinancialScope,
        workspace_id: Uuid,
        library_id: Uuid,
        request: &PreparedGroundedAnswerRequest,
    ) -> Result<Self, ApiError> {
        let transport = context
            .mcp
            .filter(|mcp| mcp.identity.owner_principal_id == context.auth.principal_id)
            .ok_or_else(refused)?;
        Ok(Self {
            context,
            transport,
            scope,
            binding: RepairBinding {
                provider_id: scope.provider_id,
                scope_id: scope.scope_id,
                policy_fingerprint: scope.policy_fingerprint.clone(),
                principal_id: context.auth.principal_id,
                session_fingerprint: transport.identity.session_fingerprint,
                workspace_id,
                library_id,
                input_digest: request_digest(request),
            },
        })
    }

    pub(super) async fn authorize(
        &self,
        attempt: u8,
    ) -> Result<GroundedAnswerOrigin<'a>, ApiError> {
        match (attempt, self.transport.repair_token) {
            (0, None) => Ok(GroundedAnswerOrigin::Primary),
            (1, Some(token)) => {
                let (runtime_id, payload) =
                    open_offer(&self.context.state.credential_cipher, token)
                        .filter(|(_, payload)| payload.binding == self.binding)
                        .ok_or_else(refused)?;
                let admission = before_reply_deadline(self.transport.reply_deadline, || {
                    mcp_repair::consume(
                        &self.context.state.persistence.postgres,
                        self.scope,
                        self.binding.session_fingerprint,
                        self.root(payload.query_execution_id, runtime_id),
                        McpRepairOffer { id: payload.offer_id, expires_at: payload.expires_at },
                    )
                })
                .await
                .ok_or_else(refused)?;
                admission.map(GroundedAnswerOrigin::McpRepair).map_err(|error| {
                    log_repair_storage_error(&error);
                    refused()
                })
            }
            _ => Err(refused()),
        }
    }

    pub(super) fn completed_root(
        &self,
        outcome: &QueryTurnExecutionResult,
    ) -> Option<McpRepairRoot> {
        let execution = &outcome.execution;
        // Cache replay returns the cached source execution in the new conversation.
        let fresh_execution = execution.conversation_id == outcome.conversation.id
            && execution.request_turn_id == Some(outcome.request_turn.id)
            && outcome.request_turn.author_principal_id == Some(self.binding.principal_id)
            && execution.workspace_id == self.binding.workspace_id
            && execution.library_id == self.binding.library_id
            && execution.lifecycle_state == RuntimeLifecycleState::Completed
            && execution.failure_code.is_none();
        fresh_execution.then(|| self.root(execution.id, execution.runtime_execution_id))
    }

    pub(super) async fn offer_metadata(
        &self,
        root: McpRepairRoot,
        result: &McpToolResult,
    ) -> Option<Value> {
        if result.is_error
            || !GroundedAnswerCompletionEnvelope::from_structured_content(
                &result.structured_content,
            )
            .is_ok_and(|envelope| envelope.repair_policy.required)
        {
            return None;
        }
        let offer = before_reply_deadline(self.transport.reply_deadline, || {
            mcp_repair::issue(
                &self.context.state.persistence.postgres,
                self.scope,
                self.binding.session_fingerprint,
                root,
                REPAIR_WINDOW,
            )
        })
        .await?;
        let offer = match offer {
            Ok(offer) => offer,
            Err(error) => {
                log_repair_storage_error(&error);
                return None;
            }
        };
        let payload = SealedOffer {
            query_execution_id: root.query_execution_id,
            offer_id: offer.id,
            expires_at: offer.expires_at,
            binding: self.binding.clone(),
        };
        let Some(token) =
            seal_offer(&self.context.state.credential_cipher, root.runtime_execution_id, &payload)
        else {
            tracing::warn!("grounded answer repair offer could not be sealed");
            return None;
        };
        Some(json!({
            (GROUNDED_REPAIR_META_KEY): { "token": token, "expiresAt": offer.expires_at }
        }))
    }

    fn root(&self, query_execution_id: Uuid, runtime_execution_id: Uuid) -> McpRepairRoot {
        McpRepairRoot {
            query_execution_id,
            runtime_execution_id,
            workspace_id: self.binding.workspace_id,
            library_id: self.binding.library_id,
            principal_id: self.binding.principal_id,
        }
    }
}

fn seal_offer(
    cipher: &CredentialCipher,
    runtime_id: Uuid,
    payload: &SealedOffer,
) -> Option<String> {
    let plaintext = serde_json::to_string(payload).ok()?;
    let sealed = cipher.encrypt(SecretPurpose::McpGroundedRepair, runtime_id, &plaintext).ok()?;
    let token = format!("{}.{}", runtime_id.simple(), sealed.as_str());
    (token.len() <= MAX_TOKEN_BYTES).then_some(token)
}

fn open_offer(cipher: &CredentialCipher, token: &str) -> Option<(Uuid, SealedOffer)> {
    if token.len() > MAX_TOKEN_BYTES {
        return None;
    }
    let (runtime, sealed) = token.split_once('.')?;
    let runtime_id = Uuid::parse_str(runtime).ok()?;
    if runtime != runtime_id.simple().to_string() {
        return None;
    }
    let plaintext = cipher.decrypt(SecretPurpose::McpGroundedRepair, runtime_id, sealed).ok()?;
    let payload = serde_json::from_str(plaintext.expose_secret()).ok()?;
    // Expiry is authoritative at consume, after the database locks.
    Some((runtime_id, payload))
}

fn log_repair_storage_error(error: &mcp_repair::McpRepairError) {
    if matches!(error, mcp_repair::McpRepairError::Persistence(_)) {
        tracing::warn!("grounded answer repair admission persistence failed");
    }
}

// A grounded query can finish after its transport has sent a timeout. Only
// the admission I/O is bounded here; the durable query is left to finalize.
async fn before_reply_deadline<T, F: Future<Output = T>>(
    deadline: Instant,
    operation: impl FnOnce() -> F,
) -> Option<T> {
    if Instant::now() >= deadline {
        return None;
    }
    let result = timeout_at(deadline, operation()).await.ok()?;
    (Instant::now() < deadline).then_some(result)
}

#[cfg(test)]
mod tests {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn expired_reply_does_not_start_repair_admission() {
        let deadline = Instant::now() + std::time::Duration::from_secs(1);
        let timely = before_reply_deadline(deadline, || async { 42 }).await;
        assert_eq!(timely, Some(42));
        let incomplete = before_reply_deadline(deadline, std::future::pending::<()>).await;
        assert!(incomplete.is_none());
        let expired = before_reply_deadline(deadline, || -> std::future::Ready<()> {
            panic!("late admission must not begin")
        });
        assert_eq!(expired.await, None);
    }

    #[test]
    fn repair_binding_uses_normalized_question_and_ordered_typed_history() {
        let make = |query: &str, turns: Value, top_k: usize| {
            prepare_grounded_answer_request(&json!({
                "query": query, "conversationTurns": turns, "topK": top_k
            }))
            .expect("valid request")
        };
        let turns = json!([
            {"role":"user","content":" earlier question "},
            {"role":"assistant","content":" earlier answer "}
        ]);
        let original = request_digest(&make(" question ", turns.clone(), 5));
        assert_eq!(original, request_digest(&make("question", turns.clone(), 24)));
        assert_ne!(original, request_digest(&make("another question", turns.clone(), 5)));
        let mut swapped = turns;
        swapped.as_array_mut().expect("history array").swap(0, 1);
        assert_ne!(original, request_digest(&make("question", swapped, 5)));
        assert_ne!(original, request_digest(&make("question", json!([]), 5)));
    }

    #[test]
    fn sealed_repair_offer_is_bound_to_the_runtime_and_purpose() {
        let cipher =
            CredentialCipher::from_base64(&STANDARD.encode([7_u8; 32])).expect("synthetic key");
        let runtime = Uuid::now_v7();
        let payload = SealedOffer {
            query_execution_id: Uuid::now_v7(),
            offer_id: Uuid::now_v7(),
            expires_at: ironrag_contracts::Timestamp::now() + REPAIR_WINDOW,
            binding: RepairBinding {
                provider_id: Uuid::now_v7(),
                scope_id: Uuid::now_v7(),
                policy_fingerprint: format!("sha256:{}", "a".repeat(64)),
                principal_id: Uuid::now_v7(),
                session_fingerprint: [11_u8; 32],
                workspace_id: Uuid::now_v7(),
                library_id: Uuid::now_v7(),
                input_digest: [12_u8; 32],
            },
        };
        let token = seal_offer(&cipher, runtime, &payload).expect("sealed offer");
        let (observed, opened) = open_offer(&cipher, &token).expect("valid sealed offer");
        assert_eq!(observed, runtime);
        assert_eq!(opened.offer_id, payload.offer_id);
        assert!(opened.binding == payload.binding);
        assert_eq!(opened.expires_at, payload.expires_at);

        let (_, sealed) = token.split_once('.').expect("separated runtime identity");
        let foreign = format!("{}.{}", Uuid::now_v7().simple(), sealed);
        assert!(open_offer(&cipher, &foreign).is_none());
        let wrong_purpose = cipher
            .encrypt(SecretPurpose::AiAccountApiKey, runtime, "synthetic")
            .expect("sealed test value");
        let wrong_purpose = format!("{}.{}", runtime.simple(), wrong_purpose.as_str());
        assert!(open_offer(&cipher, &wrong_purpose).is_none());
        assert!(open_offer(&cipher, &format!("{token}=")).is_none());
        assert!(open_offer(&cipher, &"a".repeat(MAX_TOKEN_BYTES + 1)).is_none());
    }
}
