use std::{future::Future, sync::Arc};

use uuid::Uuid;

use crate::{
    agent_runtime::tasks::query_answer::QueryProviderCallKind,
    app::state::AppState,
    infra::repositories::query_repository,
    interfaces::http::{
        auth::AuthContext,
        authorization::{
            POLICY_QUERY_RUN, ensure_live_query_admitted_search_visible,
            ensure_live_query_count_scope_visible,
        },
        mcp::tools::document_image::active_vision_agent,
    },
    shared::{
        provider_http::{ProviderDispatchContext, ProviderDispatchRefusal, ProviderHandoff},
        provider_send::current_send_attribution,
    },
};

/// Durable query and runtime ownership established before provider admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QueryProviderExecutionContext {
    pub(crate) workspace_id: Uuid,
    pub(crate) library_id: Uuid,
    pub(crate) query_execution_id: Uuid,
    pub(crate) runtime_execution_id: Uuid,
}

struct PortalDispatch {
    state: AppState,
    auth: AuthContext,
    execution: QueryProviderExecutionContext,
}

tokio::task_local! {
    static PORTAL_DISPATCH: Arc<PortalDispatch>;
}

/// Keep the portal caller attached to sends from this turn, including tool
/// children and semantic verification. A tool can bind the execution midway.
pub(crate) async fn with_portal_dispatch<F: Future>(
    state: &AppState,
    auth: &AuthContext,
    execution: QueryProviderExecutionContext,
    future: F,
) -> F::Output {
    PORTAL_DISPATCH
        .scope(
            Arc::new(PortalDispatch { state: state.clone(), auth: auth.clone(), execution }),
            future,
        )
        .await
}

pub(crate) async fn authorize_portal_dispatch(
    context: &ProviderDispatchContext,
) -> Result<Option<ProviderHandoff>, ProviderDispatchRefusal> {
    use ProviderDispatchRefusal::{Attribution, Caller};
    let Ok(scope) = PORTAL_DISPATCH.try_with(Arc::clone) else {
        return context.agent_images.is_empty().then_some(None).ok_or(Caller);
    };
    let attribution = current_send_attribution().ok_or(ProviderDispatchRefusal::Caller)?;
    if scope.execution.workspace_id != attribution.workspace_id
        || scope.execution.library_id != attribution.library_id
    {
        return Err(ProviderDispatchRefusal::Caller);
    }
    let execution_id = if attribution.owning_execution_kind == "query_execution" {
        attribution.owning_execution_id
    } else {
        scope.execution.query_execution_id
    };
    ensure_live_query_count_scope_visible(
        &scope.auth,
        &scope.state,
        execution_id,
        scope.execution.workspace_id,
        scope.execution.library_id,
    )
    .await
    .map_err(|_| ProviderDispatchRefusal::Caller)?;
    let hidden = super::service::hidden_admitted_search_execution_ids(
        &scope.auth,
        &scope.state,
        scope.execution.workspace_id,
        scope.execution.library_id,
        &[scope.execution.query_execution_id, execution_id],
        POLICY_QUERY_RUN,
    )
    .await
    .map_err(|_| ProviderDispatchRefusal::Caller)?;
    if !hidden.is_empty() {
        return Err(ProviderDispatchRefusal::Caller);
    }
    if context.agent_images.is_empty() {
        return Ok(None);
    }

    let execution = scope.execution;
    if attribution.owning_execution_kind != "query_execution"
        || attribution.owning_execution_id != execution.query_execution_id
        || attribution.runtime_execution_id != Some(execution.runtime_execution_id)
        || attribution.call_kind != QueryProviderCallKind::QueryAgent.as_str()
    {
        return Err(Attribution);
    }

    // Hyper can poll the body outside the originating task. Capture the caller
    // now, but refresh its permissions and lock the publications on first poll.
    let context = context.clone();
    Ok(Some(Box::pin(async move {
        let binding = active_vision_agent(&scope.state, execution.library_id)
            .await
            .map_err(|_| Caller)?
            .ok_or(Caller)?;
        if Some(binding.binding_id) != attribution.binding_id
            || binding.model_catalog_id != attribution.model_catalog_id
            || !context.matches_binding(&binding.dispatch_authority())
        {
            return Err(Attribution);
        }
        ensure_live_query_admitted_search_visible(
            &scope.auth,
            &scope.state,
            execution.query_execution_id,
            execution.workspace_id,
            execution.library_id,
        )
        .await
        .map_err(|_| Caller)?;
        let mut tx = scope.state.persistence.postgres.begin().await.map_err(|_| Caller)?;
        let current = query_repository::lock_agent_image_publications(
            &mut tx,
            execution.query_execution_id,
            execution.workspace_id,
            execution.library_id,
            &context.agent_images,
        )
        .await
        .map_err(|_| Caller)?;
        current.then_some(tx).ok_or(Caller)
    })))
}

pub(crate) fn has_portal_dispatch() -> bool {
    PORTAL_DISPATCH.try_with(|_| ()).is_ok()
}

/// Capture before spawning, not on the first poll in the new task.
pub(crate) fn inherit_portal_dispatch<F: Future>(future: F) -> impl Future<Output = F::Output> {
    let inherited = PORTAL_DISPATCH.try_with(Arc::clone).ok();
    async move {
        match inherited {
            Some(scope) => PORTAL_DISPATCH.scope(scope, future).await,
            None => future.await,
        }
    }
}
