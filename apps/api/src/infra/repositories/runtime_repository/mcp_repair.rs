use chrono::{DateTime, Duration, Utc};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::infra::repositories::ai_repository::pricing::{
    FinancialAdmissionError, RequiredFinancialScope, lock_active_financial_scope,
};
use crate::shared::provider_http::DispatchCaller;

pub(crate) const MCP_REPAIR_OFFER_REASON: &str = "mcp_repair_offered";
pub(crate) const MCP_REPAIR_CONSUMED_REASON: &str = "mcp_repair_consumed";

#[derive(Debug, Clone, Copy)]
pub(crate) struct McpRepairRoot {
    pub query_execution_id: Uuid,
    pub runtime_execution_id: Uuid,
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub principal_id: Uuid,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct McpRepairOffer {
    pub id: Uuid,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug)]
pub struct McpRepairAdmission {
    query_execution_id: Uuid,
    parent_runtime_execution_id: Uuid,
}

impl McpRepairAdmission {
    pub(crate) fn query_execution_id(&self) -> Uuid {
        self.query_execution_id
    }

    pub(crate) fn parent_runtime_execution_id(&self) -> Uuid {
        self.parent_runtime_execution_id
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum McpRepairError {
    #[error("repair refused")]
    Refused,
    #[error("financial admission failed")]
    Financial(#[from] FinancialAdmissionError),
    #[error("repair persistence failed")]
    Persistence(#[from] sqlx::Error),
}

async fn begin_repair_transaction(pool: &PgPool) -> Result<Transaction<'_, Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    // Unlike debit, issue and consume leave the locked grant and root rows
    // unchanged. A fixed transaction snapshot could miss a committed marker.
    sqlx::query("set transaction isolation level read committed").execute(&mut *tx).await?;
    Ok(tx)
}

// Retention locks the conversation before cascading to its query rows. Take
// that lock before the runtime root, then validate the binding under both.
// The caller holds the grant lock first, as in provider send admission.
async fn lock_root(
    tx: &mut Transaction<'_, Postgres>,
    root: McpRepairRoot,
) -> Result<(), McpRepairError> {
    let conversation: Option<Uuid> = sqlx::query_scalar(
        "select c.id from query_execution e
         join query_conversation c on c.id = e.conversation_id
         where e.id = $1 and e.runtime_execution_id = $2
           and c.workspace_id = $3 and c.library_id = $4
           and c.created_by_principal_id = $5 and c.request_surface = 'mcp'
         for share of c",
    )
    .bind(root.query_execution_id)
    .bind(root.runtime_execution_id)
    .bind(root.workspace_id)
    .bind(root.library_id)
    .bind(root.principal_id)
    .fetch_optional(&mut **tx)
    .await?;
    let conversation = conversation.ok_or(McpRepairError::Refused)?;
    let bound: Option<Uuid> = sqlx::query_scalar(
        "select e.id
         from runtime_execution r
         join query_execution e on e.id = r.owner_id and e.runtime_execution_id = r.id
         join query_conversation c on c.id = e.conversation_id
         join query_turn t on t.id = e.request_turn_id and t.conversation_id = c.id
         where r.id = $1 and r.owner_kind = 'query_execution'
           and r.task_kind = 'query_answer' and r.surface_kind = 'mcp'
           and r.parent_execution_id is null
            and r.lifecycle_state = 'completed' and r.completed_at is not null
            and r.failure_code is null
            and e.id = $2 and e.workspace_id = $3 and e.library_id = $4
            and e.failure_code is null
           and c.workspace_id = $3 and c.library_id = $4
           and c.id = $6 and c.created_by_principal_id = $5 and c.request_surface = 'mcp'
           and t.author_principal_id = $5 and t.turn_kind = 'user'
           and t.content_text = e.query_text
           for no key update of r
           for share of e, t",
    )
    .bind(root.runtime_execution_id)
    .bind(root.query_execution_id)
    .bind(root.workspace_id)
    .bind(root.library_id)
    .bind(root.principal_id)
    .bind(conversation)
    .fetch_optional(&mut **tx)
    .await?;
    bound.ok_or(McpRepairError::Refused)?;
    Ok(())
}

async fn marker_exists(
    tx: &mut Transaction<'_, Postgres>,
    root: Uuid,
    reason: &str,
    id: Option<Uuid>,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "select exists(select 1 from runtime_policy_decision
         where runtime_execution_id = $1 and target_kind = 'tool_request'
           and decision_kind = 'allow' and reason_code = $2
           and ($3::uuid is null or id = $3))",
    )
    .bind(root)
    .bind(reason)
    .bind(id)
    .fetch_one(&mut **tx)
    .await
}

async fn append_marker(
    tx: &mut Transaction<'_, Postgres>,
    root: Uuid,
    id: Uuid,
    reason: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into runtime_policy_decision
         (id, runtime_execution_id, target_kind, decision_kind, reason_code, reason_summary_redacted)
         values ($1, $2, 'tool_request', 'allow', $3, 'MCP repair')",
    )
    .bind(id)
    .bind(root)
    .bind(reason)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn issue(
    pool: &PgPool,
    scope: &RequiredFinancialScope,
    session_fingerprint: [u8; 32],
    root: McpRepairRoot,
    window: Duration,
) -> Result<McpRepairOffer, McpRepairError> {
    if window <= Duration::zero() {
        return Err(McpRepairError::Refused);
    }
    let mut tx = begin_repair_transaction(pool).await?;
    let grant = lock_active_financial_scope(
        &mut tx,
        scope,
        &DispatchCaller::McpSession(session_fingerprint),
    )
    .await?;
    lock_root(&mut tx, root).await?;
    if marker_exists(&mut tx, root.runtime_execution_id, MCP_REPAIR_OFFER_REASON, None).await?
        || marker_exists(&mut tx, root.runtime_execution_id, MCP_REPAIR_CONSUMED_REASON, None)
            .await?
    {
        return Err(McpRepairError::Refused);
    }
    let now: DateTime<Utc> =
        sqlx::query_scalar("select clock_timestamp()").fetch_one(&mut *tx).await?;
    let expires_at =
        now.checked_add_signed(window).ok_or(McpRepairError::Refused)?.min(grant.cutoff);
    if expires_at <= now {
        return Err(McpRepairError::Refused);
    }
    let offer = McpRepairOffer { id: Uuid::now_v7(), expires_at };
    append_marker(&mut tx, root.runtime_execution_id, offer.id, MCP_REPAIR_OFFER_REASON).await?;
    tx.commit().await?;
    Ok(offer)
}

pub(crate) async fn consume(
    pool: &PgPool,
    scope: &RequiredFinancialScope,
    session_fingerprint: [u8; 32],
    root: McpRepairRoot,
    offer: McpRepairOffer,
) -> Result<McpRepairAdmission, McpRepairError> {
    let mut tx = begin_repair_transaction(pool).await?;
    let grant = lock_active_financial_scope(
        &mut tx,
        scope,
        &DispatchCaller::McpSession(session_fingerprint),
    )
    .await?;
    lock_root(&mut tx, root).await?;
    if !marker_exists(&mut tx, root.runtime_execution_id, MCP_REPAIR_OFFER_REASON, Some(offer.id))
        .await?
        || marker_exists(&mut tx, root.runtime_execution_id, MCP_REPAIR_CONSUMED_REASON, None)
            .await?
    {
        return Err(McpRepairError::Refused);
    }
    let now: DateTime<Utc> =
        sqlx::query_scalar("select clock_timestamp()").fetch_one(&mut *tx).await?;
    if offer.expires_at <= now || grant.cutoff <= now || offer.expires_at > grant.cutoff {
        return Err(McpRepairError::Refused);
    }
    let admission = McpRepairAdmission {
        query_execution_id: Uuid::now_v7(),
        parent_runtime_execution_id: root.runtime_execution_id,
    };
    append_marker(
        &mut tx,
        root.runtime_execution_id,
        admission.query_execution_id,
        MCP_REPAIR_CONSUMED_REASON,
    )
    .await?;
    tx.commit().await?;
    Ok(admission)
}
