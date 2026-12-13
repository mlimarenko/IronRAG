use std::{future::Future, sync::Arc};

use uuid::Uuid;

use crate::{
    app::state::AppState,
    interfaces::http::{auth::AuthContext, authorization::ensure_live_query_count_scope_visible},
    shared::{provider_http::ProviderDispatchRefusal, provider_send::current_send_attribution},
};

/// Durable query and runtime ownership established before provider admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QueryProviderExecutionContext {
    pub(crate) workspace_id: Uuid,
    pub(crate) library_id: Uuid,
    pub(crate) query_execution_id: Uuid,
    pub(crate) runtime_execution_id: Uuid,
}

struct PortalCountDispatch {
    state: AppState,
    auth: AuthContext,
    execution: QueryProviderExecutionContext,
}

tokio::task_local! {
    static PORTAL_COUNT_DISPATCH: Arc<PortalCountDispatch>;
}

/// Keep the portal caller attached to sends from this turn, including tool
/// children and semantic verification. A tool can bind the execution midway.
pub(crate) async fn with_portal_count_dispatch<F: Future>(
    state: &AppState,
    auth: &AuthContext,
    execution: QueryProviderExecutionContext,
    future: F,
) -> F::Output {
    PORTAL_COUNT_DISPATCH
        .scope(
            Arc::new(PortalCountDispatch { state: state.clone(), auth: auth.clone(), execution }),
            future,
        )
        .await
}

pub(crate) async fn authorize_portal_count_dispatch() -> Result<(), ProviderDispatchRefusal> {
    let Ok(scope) = PORTAL_COUNT_DISPATCH.try_with(Arc::clone) else { return Ok(()) };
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
    .map_err(|_| ProviderDispatchRefusal::Caller)
}

pub(crate) fn has_portal_count_dispatch() -> bool {
    PORTAL_COUNT_DISPATCH.try_with(|_| ()).is_ok()
}

/// Capture before spawning, not on the first poll in the new task.
pub(crate) fn inherit_portal_count_dispatch<F: Future>(
    future: F,
) -> impl Future<Output = F::Output> {
    let inherited = PORTAL_COUNT_DISPATCH.try_with(Arc::clone).ok();
    async move {
        match inherited {
            Some(scope) => PORTAL_COUNT_DISPATCH.scope(scope, future).await,
            None => future.await,
        }
    }
}
