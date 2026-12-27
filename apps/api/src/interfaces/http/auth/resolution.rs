use std::collections::BTreeSet;

use axum::{
    extract::FromRequestParts,
    http::{HeaderMap, header, request::Parts},
};

use tracing::warn;
use uuid::Uuid;

use super::context::{AuthContext, AuthGrant, AuthTokenKind, AuthWorkspaceMembership};
use super::tokens::{hash_session_secret, hash_token, parse_session_cookie_value};
use crate::{
    app::state::AppState,
    domains::iam::{PrincipalKind, SessionLifetimeSnapshot, SessionLifetimeState},
    infra::repositories::iam_repository::{self, SystemRole},
    interfaces::http::router_support::ApiError,
    shared::auth_tokens,
};

const AUTH_ACTIVITY_REFRESH_INTERVAL_SECS: i64 = 30;

/// Resolves the optional auth context represented by the incoming request headers.
///
/// # Errors
///
/// Returns an [`ApiError`] when the headers contain an invalid or unverifiable token.
pub async fn resolve_optional_auth_context_from_headers(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<AuthContext>, ApiError> {
    let auth_header = headers.get(header::AUTHORIZATION).cloned();

    if let Some(auth_header) = auth_header {
        let header_value = auth_header.to_str().map_err(|_| ApiError::Unauthorized)?.to_owned();
        let token = header_value.strip_prefix("Bearer ").ok_or(ApiError::Unauthorized)?;

        if !auth_tokens::is_well_formed_api_token(token) {
            return Err(ApiError::Unauthorized);
        }
        let token_hash = hash_token(token);
        let token_row = iam_repository::find_active_api_token_by_secret_hash(
            &state.persistence.postgres,
            &token_hash,
        )
        .await
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?
        .ok_or(ApiError::Unauthorized)?;

        let now = ironrag_contracts::Timestamp::now();
        if auth_activity_refresh_due(token_row.last_used_at, now) {
            let postgres = state.persistence.postgres.clone();
            let stale_before =
                now - time::SignedDuration::seconds(AUTH_ACTIVITY_REFRESH_INTERVAL_SECS);
            let principal_id = token_row.principal_id;
            tokio::spawn(async move {
                if let Err(error) =
                    iam_repository::touch_api_token_if_stale(&postgres, principal_id, stale_before)
                        .await
                {
                    warn!(
                        %principal_id,
                        ?error,
                        "failed to refresh iam api token last_used_at",
                    );
                }
            });
        }

        let context = build_auth_context_for_principal(
            state,
            token_row.principal_id,
            token_row.principal_id,
            AuthTokenKind::Principal(
                parse_principal_kind(&token_row.principal_kind)?,
                token_row.secret_version,
            ),
            token_row.workspace_id,
            token_row.parent_principal_id,
        )
        .await?;
        return Ok(Some(context));
    }

    let Some(cookie_value) = read_cookie(headers, state.ui_session_cookie.name) else {
        return Ok(None);
    };

    let (session_id, session_secret) =
        parse_session_cookie_value(&cookie_value).ok_or(ApiError::Unauthorized)?;
    let session_row = iam_repository::get_session_by_id(&state.persistence.postgres, session_id)
        .await
        .map_err(|e| ApiError::internal_with_log(e, "internal"))?
        .ok_or(ApiError::Unauthorized)?;
    let now = ironrag_contracts::Timestamp::now();
    let lifetime = session_lifetime(state, &session_row, now);
    if !lifetime.is_active() {
        if matches!(
            lifetime,
            SessionLifetimeState::IdleExpired | SessionLifetimeState::AbsoluteExpired
        ) {
            tracing::debug!(
                session_id = %session_row.id,
                reason = ?lifetime,
                "rejected an expired ui session",
            );
        }
        return Err(ApiError::Unauthorized);
    }
    if session_row.session_secret_hash != hash_session_secret(&session_secret) {
        return Err(ApiError::Unauthorized);
    }

    // Only a session that just authenticated may slide its idle window
    // forward; the expiry decision above deliberately runs first.
    if auth_activity_refresh_due(Some(session_row.last_seen_at), now) {
        let postgres = state.persistence.postgres.clone();
        let stale_before = now - time::SignedDuration::seconds(AUTH_ACTIVITY_REFRESH_INTERVAL_SECS);
        tokio::spawn(async move {
            if let Err(error) =
                iam_repository::touch_session_if_stale(&postgres, session_id, stale_before).await
            {
                warn!(
                    %session_id,
                    ?error,
                    "failed to refresh iam session last_seen_at",
                );
            }
        });
    }

    let context = build_auth_context_for_principal(
        state,
        session_row.principal_id,
        session_row.id,
        AuthTokenKind::Session,
        None,
        None,
    )
    .await?;
    Ok(Some(context))
}

fn session_lifetime(
    state: &AppState,
    session: &iam_repository::IamSessionRow,
    now: ironrag_contracts::Timestamp,
) -> SessionLifetimeState {
    state.ui_session_cookie.lifetime.evaluate(
        SessionLifetimeSnapshot {
            expires_at: session.expires_at,
            last_seen_at: session.last_seen_at,
            revoked_at: session.revoked_at,
        },
        now,
    )
}

/// Recheck the read grants behind a scoped observation immediately before commit.
pub(crate) async fn lock_document_read_authority(
    state: &AppState,
    connection: &mut sqlx::PgConnection,
    mut auth: AuthContext,
    workspace_id: Uuid,
    library_id: Uuid,
    documents: impl Iterator<Item = Uuid>,
) -> anyhow::Result<()> {
    use crate::interfaces::http::authorization::{
        POLICY_MCP_MEMORY_READ, POLICY_QUERY_RUN, authorize_document_permission,
        authorize_library_permission,
    };

    let documents = documents.collect::<BTreeSet<_>>();
    auth.grants.retain(|grant| {
        (POLICY_MCP_MEMORY_READ.contains(&grant.permission_kind.as_str())
            || POLICY_QUERY_RUN.contains(&grant.permission_kind.as_str()))
            && (grant.resource_id == workspace_id
                || grant.resource_id == library_id
                || documents.contains(&grant.resource_id))
    });
    let ids = auth.grants.iter().map(|grant| grant.id).collect::<Vec<_>>();
    let locked = iam_repository::lock_request_grants(
        connection,
        auth.principal_id,
        &ids,
        auth.is_system_admin,
    )
    .await?;
    match auth.token_kind {
        AuthTokenKind::Session => {
            let session =
                iam_repository::lock_request_session(connection, auth.token_id, auth.principal_id)
                    .await?;
            anyhow::ensure!(
                session_lifetime(state, &session, ironrag_contracts::Timestamp::now()).is_active(),
                ApiError::Unauthorized
            );
        }
        AuthTokenKind::Principal(_, version) => {
            anyhow::ensure!(auth.token_id == auth.principal_id, ApiError::Unauthorized);
            anyhow::ensure!(
                iam_repository::request_token_is_active(
                    connection,
                    auth.principal_id,
                    auth.workspace_id,
                    version,
                    true
                )
                .await?,
                ApiError::Unauthorized
            );
        }
    }
    let now = ironrag_contracts::Timestamp::now();
    auth.grants.retain(|grant| {
        locked.iter().any(|row| {
            row.id == grant.id
                && row.resource_kind == grant.resource_kind
                && row.resource_id == grant.resource_id
                && row.permission_kind == grant.permission_kind
                && row.expires_at.is_none_or(|expires| expires > now)
        })
    });
    authorize_library_permission(&auth, workspace_id, library_id, POLICY_QUERY_RUN)?;
    for document_id in documents {
        authorize_document_permission(
            &auth,
            workspace_id,
            library_id,
            document_id,
            POLICY_MCP_MEMORY_READ,
        )?;
    }
    Ok(())
}

/// Reload the authority of an already authenticated request before committing a scoped observation.
/// IDs from an unverified caller are not credentials.
pub(crate) async fn reload_request_authority(
    state: &AppState,
    auth: &AuthContext,
) -> Result<AuthContext, ApiError> {
    let pool = &state.persistence.postgres;
    let lookup = |error| ApiError::internal_with_log(error, "request authority lookup failed");
    iam_repository::get_principal_by_id(pool, auth.principal_id)
        .await
        .map_err(lookup)?
        .filter(|principal| principal.status == "active")
        .ok_or(ApiError::Unauthorized)?;
    let now = ironrag_contracts::Timestamp::now();
    let workspace_id = match auth.token_kind {
        AuthTokenKind::Session => {
            let session = iam_repository::get_session_by_id(pool, auth.token_id)
                .await
                .map_err(lookup)?
                .ok_or(ApiError::Unauthorized)?;
            if session.principal_id != auth.principal_id
                || !session_lifetime(state, &session, now).is_active()
            {
                return Err(ApiError::Unauthorized);
            }
            None
        }
        AuthTokenKind::Principal(_, version) => {
            if auth.token_id != auth.principal_id
                || !iam_repository::request_token_is_active(
                    pool,
                    auth.principal_id,
                    auth.workspace_id,
                    version,
                    false,
                )
                .await
                .map_err(lookup)?
            {
                return Err(ApiError::Unauthorized);
            }
            auth.workspace_id
        }
    };
    build_auth_context_for_principal(
        state,
        auth.principal_id,
        auth.token_id,
        auth.token_kind.clone(),
        workspace_id,
        auth.parent_principal_id,
    )
    .await
}

fn auth_activity_refresh_due(
    last_seen_at: Option<ironrag_contracts::Timestamp>,
    now: ironrag_contracts::Timestamp,
) -> bool {
    match last_seen_at {
        Some(last_seen_at) => {
            (now - last_seen_at).whole_seconds() >= AUTH_ACTIVITY_REFRESH_INTERVAL_SECS
        }
        None => true,
    }
}

fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(header::COOKIE).and_then(|value| value.to_str().ok()).and_then(|value| {
        value.split(';').find_map(|pair| {
            let mut parts = pair.trim().splitn(2, '=');
            match (parts.next(), parts.next()) {
                (Some(cookie_name), Some(cookie_value)) if cookie_name == name => {
                    Some(cookie_value.to_string())
                }
                _ => None,
            }
        })
    })
}

async fn build_auth_context_for_principal(
    state: &AppState,
    principal_id: Uuid,
    token_id: Uuid,
    token_kind: AuthTokenKind,
    workspace_id: Option<Uuid>,
    parent_principal_id: Option<Uuid>,
) -> Result<AuthContext, ApiError> {
    let mut grants = iam_repository::list_resolved_grants_by_principal(
        &state.persistence.postgres,
        principal_id,
    )
    .await
    .map_err(|e| ApiError::internal_with_log(e, "internal"))?;
    let mut memberships = iam_repository::list_workspace_memberships_by_principal(
        &state.persistence.postgres,
        principal_id,
    )
    .await
    .map_err(|e| ApiError::internal_with_log(e, "internal"))?;

    if let Some(token_workspace_id) = workspace_id {
        grants.retain(|grant| grant.workspace_id == Some(token_workspace_id));
        memberships.retain(|membership| membership.workspace_id == token_workspace_id);
    }

    // System roles belong exclusively to human user principals. API tokens do
    // not inherit a parent user role and therefore cannot administer IAM.
    let system_role =
        iam_repository::get_user_by_principal_id(&state.persistence.postgres, principal_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?
            .map(|user| user.system_role());

    let is_system_admin = system_role == Some(SystemRole::Admin);
    let scopes = collect_permission_kinds(&grants);
    let workspace_memberships = memberships
        .into_iter()
        .filter(|membership| membership.membership_state == "active")
        .map(|membership| AuthWorkspaceMembership {
            workspace_id: membership.workspace_id,
            membership_state: membership.membership_state,
        })
        .collect::<Vec<_>>();
    let auth_grants = grants
        .into_iter()
        .map(|grant| AuthGrant {
            id: grant.id,
            resource_kind: grant.resource_kind,
            resource_id: grant.resource_id,
            permission_kind: grant.permission_kind,
            workspace_id: grant.workspace_id,
            library_id: grant.library_id,
            document_id: grant.document_id,
        })
        .collect::<Vec<_>>();
    let mut visible_workspace_ids = workspace_memberships
        .iter()
        .map(|membership| membership.workspace_id)
        .collect::<BTreeSet<_>>();
    visible_workspace_ids.extend(
        auth_grants
            .iter()
            .filter(|grant| grant.resource_kind == "workspace")
            .filter_map(|grant| grant.workspace_id),
    );

    Ok(AuthContext {
        token_id,
        principal_id,
        parent_principal_id,
        workspace_id,
        token_kind,
        scopes,
        grants: auth_grants,
        workspace_memberships,
        visible_workspace_ids,
        is_system_admin,
        system_role,
    })
}

fn parse_principal_kind(value: &str) -> Result<PrincipalKind, ApiError> {
    match value {
        "user" => Ok(PrincipalKind::User),
        "api_token" => Ok(PrincipalKind::ApiToken),
        "worker" => Ok(PrincipalKind::Worker),
        "bootstrap" => Ok(PrincipalKind::Bootstrap),
        _ => Err(ApiError::Unauthorized),
    }
}

fn collect_permission_kinds(grants: &[iam_repository::ResolvedIamGrantScopeRow]) -> Vec<String> {
    let mut permissions = BTreeSet::new();
    for grant in grants {
        permissions.insert(grant.permission_kind.clone());
    }
    permissions.into_iter().collect()
}

impl FromRequestParts<AppState> for AuthContext {
    type Rejection = ApiError;

    fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> impl std::future::Future<Output = Result<Self, Self::Rejection>> + Send {
        let request_auth = parts
            .extensions
            .get::<crate::interfaces::http::middleware::auth::RequestAuth>()
            .cloned();
        let headers = parts.headers.clone();
        let state = state.clone();

        async move {
            if let Some(request_auth) = request_auth {
                return request_auth.required_context();
            }

            resolve_optional_auth_context_from_headers(&state, &headers)
                .await?
                .ok_or(ApiError::Unauthorized)
        }
    }
}

#[cfg(test)]
mod tests {

    use super::{AUTH_ACTIVITY_REFRESH_INTERVAL_SECS, auth_activity_refresh_due};

    #[test]
    fn auth_activity_refresh_is_skipped_inside_refresh_window() {
        let now =
            ironrag_contracts::Timestamp::UNIX_EPOCH + time::SignedDuration::seconds(1_700_000_000);
        let last_seen_at = now - time::SignedDuration::seconds(29);

        assert!(!auth_activity_refresh_due(Some(last_seen_at), now));
    }

    #[test]
    fn auth_activity_refresh_is_due_at_threshold() {
        let now =
            ironrag_contracts::Timestamp::UNIX_EPOCH + time::SignedDuration::seconds(1_700_000_000);
        let last_seen_at = now - time::SignedDuration::seconds(AUTH_ACTIVITY_REFRESH_INTERVAL_SECS);

        assert!(auth_activity_refresh_due(Some(last_seen_at), now));
    }

    #[test]
    fn auth_activity_refresh_is_due_when_timestamp_missing() {
        let now =
            ironrag_contracts::Timestamp::UNIX_EPOCH + time::SignedDuration::seconds(1_700_000_000);

        assert!(auth_activity_refresh_due(None, now));
    }
}
