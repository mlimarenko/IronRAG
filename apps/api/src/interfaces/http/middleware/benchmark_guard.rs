//! Guard for the ordinary benchmark's existing JSON routes.
//!
//! The benchmark marks its own POSTs with a non-`+json` media type. Normal
//! requests never enter this layer's guarded branch. A guarded request must
//! present a system-admin browser session, the current process identity and a
//! per-request nonce; only then is the body normalized back to JSON.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use axum::{
    body::Body,
    extract::{Request, State},
    http::{
        HeaderValue, Method,
        header::{ACCEPT, CACHE_CONTROL, CONTENT_TYPE},
    },
    middleware::Next,
    response::{IntoResponse, Response},
};
use uuid::Uuid;

use crate::{
    app::state::AppState,
    domains::billing::BillingExecutionOwnerKind,
    infra::process_witness::scope_ordinary_guard,
    interfaces::http::{
        authorization::authorize_benchmark_witness, benchmark_witness,
        middleware::auth::RequestAuth, router_support::ApiError,
    },
    shared::release_identity::ReleaseIdentity,
};

pub(crate) const BENCHMARK_IDENTITY_HEADER: &str = "x-ironrag-benchmark-identity";
pub(crate) const BENCHMARK_NONCE_HEADER: &str = "x-ironrag-benchmark-nonce";
pub(crate) const BENCHMARK_MEDIA_TYPE: &str = "application/vnd.ironrag.benchmark";
pub(crate) const BENCHMARK_REFUSED: &str = "The ordinary benchmark does not permit this request";

pub fn apply(router: axum::Router<AppState>, state: AppState) -> axum::Router<AppState> {
    apply_with_identity(router, state, ReleaseIdentity::current())
}

pub(crate) fn apply_with_identity(
    router: axum::Router<AppState>,
    state: AppState,
    release_identity: ReleaseIdentity,
) -> axum::Router<AppState> {
    router.layer(axum::middleware::from_fn_with_state((state, release_identity), benchmark_guard))
}

fn reject(error: ApiError) -> Response {
    let mut response = error.into_response();
    response.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn drift() -> Response {
    reject(ApiError::ServiceUnavailable {
        message: "benchmark witness drifted during the request".to_string(),
        kind: "benchmark_witness_drift",
    })
}

fn content_type(request: &Request<Body>) -> Option<String> {
    request
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(';').next().unwrap_or_default().trim().to_ascii_lowercase())
}

fn accepts_event_stream(request: &Request<Body>) -> bool {
    request
        .headers()
        .get(ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("text/event-stream"))
}

fn allowed_guarded_route(method: &Method, path: &str) -> bool {
    let path = path.strip_prefix("/v1").unwrap_or(path);
    let segments: Vec<&str> = path.split('/').collect();
    let uuid_at =
        |index: usize| segments.get(index).is_some_and(|value| Uuid::parse_str(value).is_ok());
    if method == Method::GET {
        return path == "/version"
            || (segments.len() == 4
                && segments[1] == "ops"
                && segments[2] == "libraries"
                && uuid_at(3))
            || (segments.len() == 5
                && segments[1] == "knowledge"
                && segments[2] == "libraries"
                && uuid_at(3)
                && segments[4] == "summary")
            || (segments.len() == 5
                && segments[1] == "content"
                && segments[2] == "libraries"
                && uuid_at(3)
                && segments[4] == "documents")
            || (segments.len() == 5
                && segments[1] == "content"
                && segments[2] == "documents"
                && uuid_at(3)
                && segments[4] == "source")
            || (segments.len() == 4
                && segments[1] == "query"
                && segments[2] == "executions"
                && uuid_at(3))
            || (segments.len() == 5
                && segments[1] == "query"
                && segments[2] == "executions"
                && uuid_at(3)
                && segments[4] == "llm-context")
            || (segments.len() == 5
                && segments[1] == "billing"
                && segments[2] == "executions"
                && [
                    BillingExecutionOwnerKind::QueryExecution,
                    BillingExecutionOwnerKind::KnowledgeSearch,
                    BillingExecutionOwnerKind::McpDocumentRead,
                ]
                .iter()
                .any(|kind| kind.as_str() == segments[3])
                && uuid_at(4));
    }
    if method == Method::POST {
        return (segments.len() == 5
            && segments[1] == "query"
            && segments[2] == "libraries"
            && uuid_at(3)
            && segments[4] == "sessions")
            || (segments.len() == 5
                && segments[1] == "query"
                && segments[2] == "sessions"
                && uuid_at(3)
                && segments[4] == "turns")
            || (segments.len() == 5
                && segments[1] == "knowledge"
                && segments[2] == "libraries"
                && uuid_at(3)
                && segments[4] == "search");
    }
    false
}

async fn benchmark_guard(
    State((state, release_identity)): State<(AppState, ReleaseIdentity)>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let media_type = content_type(&request);
    let benchmark_media_type = media_type.as_deref() == Some(BENCHMARK_MEDIA_TYPE);
    let identity = request.headers().get(BENCHMARK_IDENTITY_HEADER).cloned();
    let nonce = request.headers().get(BENCHMARK_NONCE_HEADER).cloned();
    let guarded = benchmark_media_type || identity.is_some() || nonce.is_some();
    if !guarded {
        return next.run(request).await;
    }

    if request.method() == Method::POST && !benchmark_media_type {
        return reject(ApiError::Forbidden(
            "ordinary benchmark POST requires application/vnd.ironrag.benchmark".to_string(),
        ));
    }
    if request.method() != Method::POST && benchmark_media_type {
        return reject(ApiError::UnsupportedMediaType(
            "ordinary benchmark media type is only valid on POST".to_string(),
        ));
    }
    if accepts_event_stream(&request) {
        return reject(ApiError::UnsupportedMediaType(
            "ordinary benchmark requests are JSON-only".to_string(),
        ));
    }
    if !allowed_guarded_route(request.method(), request.uri().path()) {
        return reject(ApiError::Forbidden(
            "ordinary benchmark does not support this route".to_string(),
        ));
    }
    let (Some(identity), Some(nonce)) = (identity, nonce) else {
        return reject(ApiError::Forbidden(
            "ordinary benchmark requires identity and nonce headers".to_string(),
        ));
    };
    let Ok(identity_value) = identity.to_str() else {
        return reject(ApiError::Forbidden(
            "ordinary benchmark identity header is invalid".to_string(),
        ));
    };
    let Ok(nonce_value) = nonce.to_str() else {
        return reject(ApiError::Forbidden(
            "ordinary benchmark nonce header is invalid".to_string(),
        ));
    };
    let Ok(nonce_id) = Uuid::parse_str(nonce_value) else {
        return reject(ApiError::Forbidden("ordinary benchmark nonce is not a UUID".to_string()));
    };
    if nonce_id.is_nil() {
        return reject(ApiError::Forbidden("ordinary benchmark nonce must not be nil".to_string()));
    }
    let auth = match request.extensions().get::<RequestAuth>() {
        Some(auth) => match auth.required_context() {
            Ok(auth) => auth,
            Err(error) => return reject(error),
        },
        None => return reject(ApiError::Unauthorized),
    };
    if let Err(error) = authorize_benchmark_witness(&auth) {
        return reject(error);
    }
    let before = match benchmark_witness::snapshot_with_identity(&state, release_identity) {
        Ok(snapshot) => snapshot,
        Err(error) => return reject(error),
    };
    if identity_value != before.identity_sha256 {
        return reject(ApiError::Forbidden(
            "ordinary benchmark identity does not match this process".to_string(),
        ));
    }
    if benchmark_media_type {
        request.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    let unobservable = Arc::new(AtomicBool::new(false));
    let mut response = scope_ordinary_guard(Arc::clone(&unobservable), next.run(request)).await;
    if unobservable.load(Ordering::SeqCst) {
        return reject(ApiError::ServiceUnavailable {
            message: "could not verify the Redis connection for this benchmark request".to_string(),
            kind: "benchmark_witness_unobservable",
        });
    }
    let after = match benchmark_witness::snapshot_with_identity(&state, release_identity) {
        Ok(snapshot) => snapshot,
        Err(_) => return drift(),
    };
    if after != before {
        return drift();
    }
    response
        .headers_mut()
        .insert(axum::http::HeaderName::from_static(BENCHMARK_IDENTITY_HEADER), identity);
    response
        .headers_mut()
        .insert(axum::http::HeaderName::from_static(BENCHMARK_NONCE_HEADER), nonce);
    response.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
pub(crate) fn test_auth_context(
    is_system_admin: bool,
    session: bool,
) -> crate::interfaces::http::auth::AuthContext {
    use std::collections::BTreeSet;

    use crate::{
        domains::iam::PrincipalKind,
        infra::repositories::iam_repository::SystemRole,
        interfaces::http::auth::{AuthContext, AuthTokenKind, AuthWorkspaceMembership},
    };

    AuthContext {
        token_id: Uuid::now_v7(),
        principal_id: Uuid::now_v7(),
        parent_principal_id: None,
        workspace_id: None,
        token_kind: if session {
            AuthTokenKind::Session
        } else {
            AuthTokenKind::Principal(PrincipalKind::User, 1)
        },
        scopes: Vec::new(),
        grants: Vec::new(),
        workspace_memberships: Vec::<AuthWorkspaceMembership>::new(),
        visible_workspace_ids: BTreeSet::new(),
        is_system_admin,
        system_role: Some(if is_system_admin { SystemRole::Admin } else { SystemRole::Viewer }),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use axum::{
        Json, Router,
        body::Body,
        extract::State,
        http::{Request, StatusCode, header},
        middleware::{self, Next},
        routing::{get, post},
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde_json::{Value, json};
    use tower::ServiceExt as _;
    use uuid::Uuid;

    use super::{
        BENCHMARK_IDENTITY_HEADER, BENCHMARK_MEDIA_TYPE, BENCHMARK_NONCE_HEADER,
        apply_with_identity, test_auth_context,
    };
    use crate::{
        app::{config::Settings, state::AppState},
        infra::{
            persistence::Persistence,
            process_witness::{PostgresWitness, ProcessWitness, RedisWitness},
        },
        interfaces::http::{
            auth::AuthContext, benchmark_witness, middleware::auth::RequestAuth,
            ops::get_benchmark_witness,
        },
        shared::release_identity::ReleaseIdentity,
    };

    fn identified() -> ReleaseIdentity {
        ReleaseIdentity::resolve(Some("0.6.6-rc.1"))
    }

    fn witness() -> Arc<ProcessWitness> {
        let witness = Arc::new(ProcessWitness::new());
        witness.seed_for_tests(
            PostgresWitness {
                deployment_id: "11111111-1111-4111-8111-111111111111".to_string(),
                instance_discriminator_sha256: "2".repeat(64),
                postmaster_started_at: None,
            },
            RedisWitness { run_id_sha256: "3".repeat(64), logical_db: 0 },
        );
        witness
    }

    fn state(witness: Arc<ProcessWitness>) -> AppState {
        let mut settings = Settings::from_env().expect("test settings");
        settings.discard_credential_master_key();
        settings.credential_master_key = Some(STANDARD.encode([71_u8; 32]));
        settings.credential_master_key_id = None;
        settings.credential_previous_master_keys = None;
        settings.service_name = "ironrag-api".to_string();
        settings.environment = "test".to_string();
        settings.service_role = "api".to_string();
        let postgres =
            sqlx::PgPool::connect_lazy("postgres://127.0.0.1/ironrag").expect("lazy postgres");
        let redis = redis::Client::open("redis://127.0.0.1/").expect("redis client");
        let mut persistence = Persistence::for_tests(postgres, redis);
        persistence.process_witness = witness;
        AppState::from_dependencies(settings, persistence).expect("test state")
    }

    fn guarded_router(
        state: AppState,
        auth: crate::interfaces::http::auth::AuthContext,
        executed: Arc<AtomicBool>,
        drift: Option<Arc<ProcessWitness>>,
    ) -> Router {
        let legacy_executed = Arc::clone(&executed);
        let handler = move |Json(_): Json<Value>| {
            let executed = Arc::clone(&executed);
            let drift = drift.clone();
            async move {
                executed.store(true, Ordering::SeqCst);
                if let Some(witness) = drift {
                    let before = witness.snapshot();
                    let mut redis = before.redis.identity().expect("Redis identity").clone();
                    redis.logical_db += 1;
                    witness.seed_for_tests(
                        before.postgres.identity().expect("PostgreSQL identity").clone(),
                        redis,
                    );
                    assert!(witness.snapshot().redis.drifted());
                }
                Json(json!({"ok": true}))
            }
        };
        let auth_layer = middleware::from_fn(move |mut request: Request<Body>, next: Next| {
            let auth = auth.clone();
            async move {
                request.extensions_mut().insert(RequestAuth::authenticated_for_tests(auth));
                next.run(request).await
            }
        });
        let router = Router::new()
            .route("/query/libraries/{library_id}/sessions", post(handler))
            .route("/billing/executions/{kind}/{id}", get(|| async { StatusCode::NOT_FOUND }))
            .route(
                "/query/sessions/{session_id}/turns",
                post(|| async { (StatusCode::BAD_REQUEST, Json(json!({"error": "rejected"}))) }),
            )
            .route(
                "/knowledge/libraries/{library_id}/graph/preparations",
                post(move || {
                    let legacy_executed = Arc::clone(&legacy_executed);
                    async move {
                        legacy_executed.store(true, Ordering::SeqCst);
                        Json(json!({"ok": true}))
                    }
                }),
            );
        let router = apply_with_identity(router, state.clone(), identified());
        router.layer(auth_layer).with_state(state)
    }

    fn request(identity: &str, nonce: &str) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri("/query/libraries/22222222-2222-4222-8222-222222222222/sessions")
            .header(header::CONTENT_TYPE, BENCHMARK_MEDIA_TYPE)
            .header(BENCHMARK_IDENTITY_HEADER, identity)
            .header(BENCHMARK_NONCE_HEADER, nonce)
            .body(Body::from("{}"))
            .expect("request")
    }

    #[tokio::test]
    async fn only_turn_billing_gets_receive_a_benchmark_receipt() {
        let state = state(witness());
        let identity = benchmark_witness::snapshot_with_identity(&state, identified())
            .expect("identity")
            .identity_sha256;
        let router = guarded_router(
            state,
            test_auth_context(true, true),
            Arc::new(AtomicBool::new(false)),
            None,
        );
        for (kind, allowed) in [
            ("query_execution", true),
            ("knowledge_search", true),
            ("mcp_document_read", true),
            ("ingest_attempt", false),
            ("graph_extraction_attempt", false),
        ] {
            let nonce = Uuid::now_v7().to_string();
            let request = Request::get(format!("/billing/executions/{kind}/{}", Uuid::now_v7()))
                .header(BENCHMARK_IDENTITY_HEADER, &identity)
                .header(BENCHMARK_NONCE_HEADER, &nonce)
                .body(Body::empty())
                .expect("billing request");
            let response = router.clone().oneshot(request).await.expect("response");
            if allowed {
                assert_eq!(response.status(), StatusCode::NOT_FOUND, "{kind}");
                assert_eq!(response.headers()[BENCHMARK_NONCE_HEADER], nonce);
                assert_eq!(response.headers()[BENCHMARK_IDENTITY_HEADER], identity);
            } else {
                assert_eq!(response.status(), StatusCode::FORBIDDEN, "{kind}");
                assert!(!response.headers().contains_key(BENCHMARK_NONCE_HEADER));
            }
        }
    }

    #[tokio::test]
    async fn allowed_admin_request_passes_guard_and_keeps_no_store_headers() {
        let state = state(witness());
        let identity = benchmark_witness::snapshot_with_identity(&state, identified())
            .expect("identity")
            .identity_sha256;
        let nonce = Uuid::now_v7().to_string();
        let executed = Arc::new(AtomicBool::new(false));
        let router =
            guarded_router(state, test_auth_context(true, true), Arc::clone(&executed), None);
        let response = router.oneshot(request(&identity, &nonce)).await.expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        assert!(executed.load(Ordering::SeqCst));
        assert_eq!(
            response.headers().get(BENCHMARK_IDENTITY_HEADER).and_then(|v| v.to_str().ok()),
            Some(identity.as_str())
        );
        assert_eq!(
            response.headers().get(BENCHMARK_NONCE_HEADER).and_then(|v| v.to_str().ok()),
            Some(nonce.as_str())
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
    }

    #[tokio::test]
    async fn normal_unmarked_json_request_is_unchanged() {
        let state = state(witness());
        let executed = Arc::new(AtomicBool::new(false));
        let router =
            guarded_router(state, test_auth_context(true, true), Arc::clone(&executed), None);
        let request = Request::builder()
            .method("POST")
            .uri("/query/libraries/22222222-2222-4222-8222-222222222222/sessions")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .expect("request");
        let response = router.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        assert!(executed.load(Ordering::SeqCst));
        assert!(response.headers().get(BENCHMARK_IDENTITY_HEADER).is_none());
        assert!(response.headers().get(BENCHMARK_NONCE_HEADER).is_none());
    }

    #[tokio::test]
    async fn wrong_role_or_wrong_headers_are_rejected_before_the_json_handler() {
        let state = state(witness());
        let identity = benchmark_witness::snapshot_with_identity(&state, identified())
            .expect("identity")
            .identity_sha256;
        let nonce = Uuid::now_v7().to_string();
        let cases: [(AuthContext, String, String); 4] = [
            (test_auth_context(false, true), identity.clone(), nonce.clone()),
            (test_auth_context(true, false), identity.clone(), nonce.clone()),
            (test_auth_context(true, true), "0".repeat(64), nonce.clone()),
            (test_auth_context(true, true), identity.clone(), "not-a-uuid".to_string()),
        ];
        for (auth, identity, nonce) in cases {
            let executed = Arc::new(AtomicBool::new(false));
            let router = guarded_router(state.clone(), auth, Arc::clone(&executed), None);
            let response = router.oneshot(request(&identity, &nonce)).await.expect("response");
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert!(!executed.load(Ordering::SeqCst));
            assert!(response.headers().get(BENCHMARK_IDENTITY_HEADER).is_none());
            assert!(response.headers().get(BENCHMARK_NONCE_HEADER).is_none());
        }
    }

    #[tokio::test]
    async fn benchmark_media_type_without_guard_headers_does_not_reach_old_json_handler() {
        let state = state(witness());
        let executed = Arc::new(AtomicBool::new(false));
        let router =
            guarded_router(state, test_auth_context(true, true), Arc::clone(&executed), None);
        let request = Request::builder()
            .method("POST")
            .uri("/query/libraries/22222222-2222-4222-8222-222222222222/sessions")
            .header(header::CONTENT_TYPE, BENCHMARK_MEDIA_TYPE)
            .body(Body::from("{}"))
            .expect("request");
        let response = router.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(!executed.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn dispatched_error_response_still_carries_the_matching_receipt() {
        let state = state(witness());
        let identity = benchmark_witness::snapshot_with_identity(&state, identified())
            .expect("identity")
            .identity_sha256;
        let nonce = Uuid::now_v7().to_string();
        let executed = Arc::new(AtomicBool::new(false));
        let router =
            guarded_router(state, test_auth_context(true, true), Arc::clone(&executed), None);
        let request = Request::builder()
            .method("POST")
            .uri("/query/sessions/22222222-2222-4222-8222-222222222222/turns")
            .header(header::CONTENT_TYPE, BENCHMARK_MEDIA_TYPE)
            .header(BENCHMARK_IDENTITY_HEADER, identity.as_str())
            .header(BENCHMARK_NONCE_HEADER, nonce.as_str())
            .body(Body::from("{}"))
            .expect("request");
        let response = router.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response.headers().get(BENCHMARK_IDENTITY_HEADER).and_then(|v| v.to_str().ok()),
            Some(identity.as_str())
        );
        assert_eq!(
            response.headers().get(BENCHMARK_NONCE_HEADER).and_then(|v| v.to_str().ok()),
            Some(nonce.as_str())
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
    }

    #[tokio::test]
    async fn bodyless_graph_preparation_is_not_reachable_under_the_guard() {
        let state = state(witness());
        let identity = benchmark_witness::snapshot_with_identity(&state, identified())
            .expect("identity")
            .identity_sha256;
        let nonce = Uuid::now_v7().to_string();
        let executed = Arc::new(AtomicBool::new(false));
        let router =
            guarded_router(state, test_auth_context(true, true), Arc::clone(&executed), None);
        let request = Request::builder()
            .method("POST")
            .uri("/knowledge/libraries/22222222-2222-4222-8222-222222222222/graph/preparations")
            .header(header::CONTENT_TYPE, BENCHMARK_MEDIA_TYPE)
            .header(BENCHMARK_IDENTITY_HEADER, identity)
            .header(BENCHMARK_NONCE_HEADER, nonce)
            .body(Body::from(""))
            .expect("request");
        let response = router.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(!executed.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn drift_after_dispatch_fails_the_guarded_receipt() {
        let witness = witness();
        let state = state(Arc::clone(&witness));
        let identity = benchmark_witness::snapshot_with_identity(&state, identified())
            .expect("identity")
            .identity_sha256;
        let nonce = Uuid::now_v7().to_string();
        let executed = Arc::new(AtomicBool::new(false));
        let router = guarded_router(
            state,
            test_auth_context(true, true),
            Arc::clone(&executed),
            Some(witness),
        );
        let response = router.oneshot(request(&identity, &nonce)).await.expect("response");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(executed.load(Ordering::SeqCst));
        assert!(response.headers().get(BENCHMARK_IDENTITY_HEADER).is_none());
        assert!(response.headers().get(BENCHMARK_NONCE_HEADER).is_none());
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
    }

    #[tokio::test]
    async fn witness_endpoint_returns_typed_non_secret_no_store_identity() {
        let state = state(witness());
        let body =
            benchmark_witness::snapshot_with_identity(&state, identified()).expect("witness");
        let value = serde_json::to_value(body).expect("json");
        for key in [
            "startupId",
            "identitySha256",
            "service",
            "version",
            "environment",
            "role",
            "binarySha256",
            "resolvedConfigSha256",
            "runtimeResourcesSha256",
            "postgres",
            "redis",
        ] {
            assert!(value.get(key).is_some(), "missing {key}");
        }
        let text = value.to_string();
        for forbidden in ["address", "port", "user", "secret", "probe"] {
            assert!(!text.to_ascii_lowercase().contains(forbidden));
        }
    }

    #[tokio::test]
    async fn witness_refuses_unidentified_release_identity() {
        let state = state(witness());
        assert!(
            benchmark_witness::snapshot_with_identity(&state, ReleaseIdentity::Unidentified)
                .is_err()
        );
    }

    #[tokio::test]
    async fn guarded_request_using_unobservable_notification_waiter_gets_no_receipt() {
        let state = state(witness());
        let identity = benchmark_witness::snapshot_with_identity(&state, identified())
            .expect("identity")
            .identity_sha256;
        let nonce = Uuid::now_v7().to_string();
        let router = Router::new().route(
            "/query/libraries/{library_id}/sessions",
            post(|| async {
                crate::infra::process_witness::mark_ordinary_unobservable();
                Json(json!({"ok": true}))
            }),
        );
        let auth_layer =
            middleware::from_fn(move |mut request: Request<Body>, next: Next| async move {
                request
                    .extensions_mut()
                    .insert(RequestAuth::authenticated_for_tests(test_auth_context(true, true)));
                next.run(request).await
            });
        let router = apply_with_identity(router, state.clone(), identified())
            .layer(auth_layer)
            .with_state(state);
        let response = router.oneshot(request(&identity, &nonce)).await.expect("response");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(response.headers().get(BENCHMARK_IDENTITY_HEADER).is_none());
        assert!(response.headers().get(BENCHMARK_NONCE_HEADER).is_none());
    }

    #[tokio::test]
    async fn guarded_request_with_failed_redis_connect_gets_no_receipt() {
        let witness = witness();
        let state = state(Arc::clone(&witness));
        let identity = benchmark_witness::snapshot_with_identity(&state, identified())
            .expect("identity")
            .identity_sha256;
        let nonce = Uuid::now_v7().to_string();
        let closed = redis::Client::open("redis://127.0.0.1:1/").expect("closed redis client");
        let handler_witness = Arc::clone(&witness);
        let router = Router::new().route(
            "/query/libraries/{library_id}/sessions",
            post(move || {
                let client = closed.clone();
                let witness = Arc::clone(&handler_witness);
                async move {
                    let connection =
                        crate::infra::process_witness::witnessed_multiplexed_connection(
                            &client,
                            Some(&witness),
                            "test guarded redis connect",
                        )
                        .await;
                    assert!(connection.is_err(), "closed Redis port must refuse the connection");
                    Json(json!({"ok": true}))
                }
            }),
        );
        let auth_layer =
            middleware::from_fn(move |mut request: Request<Body>, next: Next| async move {
                request
                    .extensions_mut()
                    .insert(RequestAuth::authenticated_for_tests(test_auth_context(true, true)));
                next.run(request).await
            });
        let router = apply_with_identity(router, state.clone(), identified())
            .layer(auth_layer)
            .with_state(state);
        let response = router.oneshot(request(&identity, &nonce)).await.expect("response");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(response.headers().get(BENCHMARK_IDENTITY_HEADER).is_none());
        assert!(response.headers().get(BENCHMARK_NONCE_HEADER).is_none());
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert!(
            witness.snapshot().ordinary_available(),
            "a one-off connect failure must not poison the process receipt"
        );
    }

    #[tokio::test]
    async fn witness_endpoint_refuses_absent_or_wrong_role() {
        let empty = state(Arc::new(ProcessWitness::new()));
        assert!(get_benchmark_witness(test_auth_context(true, true), State(empty)).await.is_err());
        let state = state(witness());
        assert!(get_benchmark_witness(test_auth_context(false, true), State(state)).await.is_err());
    }
}
