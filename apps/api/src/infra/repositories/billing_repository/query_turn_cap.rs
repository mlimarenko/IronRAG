use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::{
    agent_runtime::tasks::query_answer::QueryProviderCallKind,
    domains::agent_runtime::RuntimeSurfaceKind,
    infra::repositories::ai_repository::FinancialAdmissionError,
    infra::repositories::runtime_repository::mcp_repair::MCP_REPAIR_CONSUMED_REASON,
    shared::provider_send::ProviderSendAttribution,
};

use super::ProviderSendAdmissionError;

const CHAT_CALL_KINDS: &[&str] = &[
    QueryProviderCallKind::QueryAgent.as_str(),
    QueryProviderCallKind::QueryAnswer.as_str(),
    QueryProviderCallKind::QueryAnswerLiteralRevision.as_str(),
    QueryProviderCallKind::QueryAnswerInventoryRevision.as_str(),
    QueryProviderCallKind::QueryAnswerSemanticVerification.as_str(),
    "query_compile",
    "query_hyde",
    // A reranker may use chat completions. The financial envelope does not
    // admit the separate decision protocol.
    "query_rerank",
];
const EMBEDDING_CALL_KINDS: &[&str] = &["query_embedding"];

pub(super) async fn check(
    transaction: &mut Transaction<'_, Postgres>,
    runtime_id: Uuid,
    surface: RuntimeSurfaceKind,
    attribution: &ProviderSendAttribution,
) -> Result<(), ProviderSendAdmissionError> {
    let kind = attribution.call_kind.as_str();
    let (call_kinds, limit) = if CHAT_CALL_KINDS.contains(&kind) {
        (CHAT_CALL_KINDS, 8_i64)
    } else if EMBEDDING_CALL_KINDS.contains(&kind) {
        (EMBEDDING_CALL_KINDS, 4_i64)
    } else {
        return Err(ProviderSendAdmissionError::Attribution);
    };

    // After the provider lock, serialize all sends of this query turn on its root.
    let root = sqlx::query_scalar::<_, Uuid>(
        "select root.id
         from runtime_execution attempt
         join query_execution attempt_query
           on attempt_query.id = attempt.owner_id and attempt_query.runtime_execution_id = attempt.id
         join runtime_execution root on root.id = coalesce(attempt.parent_execution_id, attempt.id)
         join query_execution root_query
           on root_query.id = root.owner_id and root_query.runtime_execution_id = root.id
         where attempt.id = $1 and attempt_query.id = $2
           and attempt_query.workspace_id = $3 and attempt_query.library_id = $4
           and root_query.workspace_id = $3 and root_query.library_id = $4
           and attempt.owner_kind = 'query_execution' and root.owner_kind = 'query_execution'
           and attempt.task_kind = 'query_answer' and root.task_kind = 'query_answer'
            and attempt.surface_kind = $5::surface_kind and root.surface_kind = attempt.surface_kind
            and root.parent_execution_id is null
            and (attempt.surface_kind <> 'mcp' or attempt.parent_execution_id is null
                 or exists (
                    select 1 from runtime_policy_decision admitted
                    where admitted.id = attempt_query.id and admitted.runtime_execution_id = root.id
                      and admitted.target_kind = 'tool_request' and admitted.decision_kind = 'allow'
                      and admitted.reason_code = $6
                 ))
          for no key update of root",
    )
    .bind(runtime_id)
    .bind(attribution.owning_execution_id)
    .bind(attribution.workspace_id)
    .bind(attribution.library_id)
    .bind(surface.as_str())
    .bind(MCP_REPAIR_CONSUMED_REASON)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(ProviderSendAdmissionError::Persistence)?
    .ok_or(ProviderSendAdmissionError::Attribution)?;

    // A started, failed or canceled send still consumed an attempt. Read in a
    // separate statement after acquiring the lock to include the previous commit.
    let used = sqlx::query_scalar::<_, i64>(
        "select count(*) from (
             select 1
             from (
                 select $1::uuid as id
                 union all
                 select id from runtime_execution where parent_execution_id = $1
             ) as tree
             join billing_provider_call ledger on ledger.runtime_execution_id = tree.id
             where ledger.owning_execution_kind = 'query_execution'
               and ledger.call_kind = any($2::text[])
             limit $3
         ) as attempts",
    )
    .bind(root)
    .bind(call_kinds)
    .bind(limit)
    .fetch_one(&mut **transaction)
    .await
    .map_err(ProviderSendAdmissionError::Persistence)?;
    if used >= limit {
        return Err(ProviderSendAdmissionError::Financial(FinancialAdmissionError::Exhausted));
    }
    Ok(())
}
