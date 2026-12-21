use std::time::{Duration, Instant};

use axum::{
    Router,
    body::Body,
    extract::MatchedPath,
    http::{HeaderName, HeaderValue, Request, Response, StatusCode},
    middleware::{self, Next},
};
use opentelemetry::trace::TraceContextExt as _;
use tower_http::{classify::ServerErrorsFailureClass, trace::TraceLayer};
use tracing::{Span, debug, error, field, info, warn};
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

use crate::{
    interfaces::http::router_support::{self, ProblemLogFields},
    observability::{Tracer, error_tracking::ReportableHttpFault},
};

/// Carries the W3C trace id of the request's OpenTelemetry span back to the
/// caller, so a reported error can be joined to its trace and log lines.
pub const TRACE_ID_HEADER: &str = "x-trace-id";

/// Layer order is load-bearing: `inject_request_id` is outermost so the
/// `TraceLayer` span already carries the real request id;
/// `log_completed_request` is innermost so it runs inside the span (trace id is
/// current) and still sees the matched route from the request extensions.
///
/// State-generic so the native fixture can exercise this exact boundary with a
/// bare router; production passes `Router<AppState>`.
pub fn apply<S>(router: Router<S>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    router
        .layer(middleware::from_fn(log_completed_request))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(|request: &Request<_>| {
                    let matched_path = matched_path_of(request);
                    let span = tracing::info_span!(
                        "http_request",
                        otel.kind = "server",
                        "http.request.method" = %request.method(),
                        "http.route" = %matched_path,
                        "http.response.status_code" = field::Empty,
                        method = %request.method(),
                        matched_path = %matched_path,
                        request_id = request_id_of(request),
                        error.kind = field::Empty,
                    );
                    Tracer::set_span_parent_from_headers(&span, request.headers());
                    span
                })
                .on_request(())
                .on_eos(())
                .on_response(|response: &Response<Body>, _: Duration, span: &Span| {
                    let status = response.status();
                    span.record("http.response.status_code", i64::from(status.as_u16()));
                    if status.is_server_error() {
                        span.context().span().set_status(opentelemetry::trace::Status::error(
                            format!("HTTP {}", status.as_u16()),
                        ));
                    }
                })
                .on_failure(
                    |failure_class: ServerErrorsFailureClass, latency: Duration, span: &Span| {
                        if let ServerErrorsFailureClass::Error(_) = failure_class {
                            log_transport_failure(latency, span);
                        }
                    },
                ),
        )
        .layer(middleware::map_request(inject_request_id))
}

fn log_transport_failure(latency: Duration, span: &Span) {
    error!(
        parent: span,
        latency_ms = latency.as_millis(),
        "error.kind" = "transport",
        "http transport failed"
    );
}

fn matched_path_of<B>(request: &Request<B>) -> String {
    request
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(|| "<unmatched>".to_string(), |path| path.as_str().to_string())
}

fn request_id_of<B>(request: &Request<B>) -> String {
    request
        .extensions()
        .get::<router_support::RequestId>()
        .map_or_else(|| "-".to_string(), |request_id| request_id.0.clone())
}

/// Logs the completed response and copies the correlation headers onto it.
/// Runs inside the `http_request` span, so the event also carries the trace id.
async fn log_completed_request(request: Request<Body>, next: Next) -> Response<Body> {
    let started = Instant::now();
    let request_id = request_id_of(&request);
    let matched_path = matched_path_of(&request);
    let mut response = next.run(request).await;
    let reportable_fault = response.extensions().get::<ReportableHttpFault>().copied();
    let problem = response.extensions().get::<ProblemLogFields>().copied();
    attach_response_headers(response.headers_mut(), &request_id);
    log_completed_response(
        response.status(),
        started.elapsed().as_millis(),
        &request_id,
        &matched_path,
        problem,
        reportable_fault,
    );
    response
}

/// Writes the request id and the current trace id onto the response. The
/// request id was attached to the request headers by `inject_request_id`;
/// a response is a separate object, so it must be copied explicitly.
fn attach_response_headers(headers: &mut axum::http::HeaderMap, request_id: &str) {
    router_support::attach_request_id_header(headers, request_id);
    if let Some(trace_id) = crate::observability::current_trace_id()
        && let Ok(value) = HeaderValue::from_str(&trace_id)
    {
        headers.insert(HeaderName::from_static(TRACE_ID_HEADER), value);
    }
}

/// Routes the completed-request log line to its level. Kept as separate
/// single-macro helpers because a tracing macro's expansion is itself counted
/// as cognitive complexity: one macro per leaf keeps every function below the
/// threshold while preserving the exact level, fields and message.
fn log_completed_response(
    status: StatusCode,
    latency_ms: u128,
    request_id: &str,
    matched_path: &str,
    problem: Option<ProblemLogFields>,
    reportable_fault: Option<ReportableHttpFault>,
) {
    let error_kind = problem.map_or("http_status", |problem| problem.code);
    if status.is_server_error() {
        log_response_server_error(
            status,
            latency_ms,
            request_id,
            matched_path,
            error_kind,
            reportable_fault,
        );
    } else if status == StatusCode::NOT_FOUND
        && problem.is_some_and(|problem| problem.expected_lookup_miss)
    {
        log_expected_lookup_miss(status, latency_ms, request_id, matched_path);
    } else if status.is_client_error() {
        log_response_client_error(status, latency_ms, request_id, matched_path, error_kind);
    } else if matches!(matched_path, "/v1/health" | "/v1/ready" | "/health" | "/ready") {
        log_probe_success(status, latency_ms, request_id, matched_path);
    } else {
        log_response_success(status, latency_ms, request_id, matched_path);
    }
}

fn log_response_server_error(
    status: StatusCode,
    latency_ms: u128,
    request_id: &str,
    matched_path: &str,
    error_kind: &'static str,
    reportable_fault: Option<ReportableHttpFault>,
) {
    // The status lives in the fingerprint kind, not the message: message
    // normalisation folds numbers, and a 500 must not group with a 502.
    let fingerprint = crate::observability::error_tracking::fingerprint(
        &format!("http.server_error.{}", status.as_u16()),
        matched_path,
    );
    error!(
        %status,
        latency_ms,
        request_id,
        matched_path,
        "error.kind" = error_kind,
        "error.type" = "http.server_error",
        "error.fingerprint" = %fingerprint,
        "http request completed with server error",
    );
    // The one issue-sink invocation: the same completed-response boundary that
    // owns the OTLP error record. It passes only the explicit app-owned fault
    // marker and the active trace id; the request, route and response never
    // reach the sink.
    crate::observability::error_tracking::report_http_server_failure(
        status,
        reportable_fault,
        crate::observability::current_trace_id().as_deref(),
    );
}

fn log_response_client_error(
    status: StatusCode,
    latency_ms: u128,
    request_id: &str,
    matched_path: &str,
    error_kind: &'static str,
) {
    warn!(
        %status,
        latency_ms,
        request_id,
        matched_path,
        "error.kind" = error_kind,
        "http request completed with client error"
    );
}

fn log_expected_lookup_miss(
    status: StatusCode,
    latency_ms: u128,
    request_id: &str,
    matched_path: &str,
) {
    debug!(%status, latency_ms, request_id, matched_path, "http request completed with expected miss");
}

fn log_probe_success(
    status: StatusCode,
    latency_ms: u128,
    request_id: &str,
    matched_path: &str,
) {
    debug!(%status, latency_ms, request_id, matched_path, "http probe completed");
}

fn log_response_success(
    status: StatusCode,
    latency_ms: u128,
    request_id: &str,
    matched_path: &str,
) {
    info!(%status, latency_ms, request_id, matched_path, "http request completed");
}

async fn inject_request_id(mut request: Request<Body>) -> Request<Body> {
    let request_id = router_support::ensure_or_generate_request_id(request.headers());
    router_support::attach_request_id_header(request.headers_mut(), &request_id);
    request.extensions_mut().insert(router_support::RequestId(request_id));
    request
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use axum::{body::to_bytes, routing::get};
    use opentelemetry::trace::{SpanKind, Status, TracerProvider as _};
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
    use serde_json::Value;
    use tower::ServiceExt as _;
    use tracing_subscriber::prelude::*;

    use super::*;
    use crate::interfaces::http::router_support::{ApiError, REQUEST_ID_HEADER};

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn logs_one_completion_per_response_without_exposing_problem_detail() {
        let captured = Capture::default();
        let writer = captured.clone();
        let logs = tracing_subscriber::fmt::layer()
            .json()
            .with_ansi(false)
            .with_writer(move || writer.clone());
        let exported = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder().with_simple_exporter(exported.clone()).build();
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::registry()
                .with(logs)
                .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("test"))),
        );
        let router = apply(
            Router::new()
                .route("/ok", get(|| async { StatusCode::NO_CONTENT }))
                .route(
                    "/lookup/{id}",
                    get(|| async {
                        Err::<StatusCode, _>(ApiError::ExternalKeyLookupMiss(
                            "private-lookup-key".to_string(),
                        ))
                    }),
                )
                .route(
                    "/missing",
                    get(|| async {
                        Err::<StatusCode, _>(ApiError::NotFound("private-detail".to_string()))
                    }),
                )
                .route(
                    "/failed",
                    get(|| async {
                        Err::<StatusCode, _>(ApiError::InternalMessage(
                            "private-detail".to_string(),
                        ))
                    }),
                ),
        );

        for (uri, request_id, status) in [
            ("/ok", "request-ok", StatusCode::NO_CONTENT),
            ("/lookup/private-path", "request-miss", StatusCode::NOT_FOUND),
            ("/missing", "request-not-found", StatusCode::NOT_FOUND),
            ("/failed", "request-fail", StatusCode::INTERNAL_SERVER_ERROR),
        ] {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header(REQUEST_ID_HEADER, request_id)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), status);
            assert_eq!(response.headers()[REQUEST_ID_HEADER], request_id);
            assert!(response.headers().contains_key(TRACE_ID_HEADER));
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            if request_id == "request-miss" {
                let problem: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(problem["code"], "not_found");
                assert_eq!(problem["detail"], "not found: document private-lookup-key not found");
            }
        }

        let captured = captured.0.lock().unwrap();
        let text = std::str::from_utf8(&captured).unwrap();
        assert!(!text.contains("private-"), "{text}");
        let lines: Vec<Value> =
            text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(lines.len(), 4, "{text}");
        for (event, level, request_id) in [
            (&lines[0], "INFO", "request-ok"),
            (&lines[1], "DEBUG", "request-miss"),
            (&lines[2], "WARN", "request-not-found"),
            (&lines[3], "ERROR", "request-fail"),
        ] {
            assert_eq!(event["level"], level);
            assert_eq!(event["fields"]["request_id"], request_id);
        }
        assert_eq!(lines[1]["fields"]["matched_path"], "/lookup/{id}");
        assert_eq!(lines[2]["fields"]["error.kind"], "not_found");
        assert_eq!(lines[3]["fields"]["error.type"], "http.server_error");
        assert_eq!(lines[3]["fields"]["error.kind"], "internal");

        let spans = exported.get_finished_spans().unwrap();
        let lookup = spans
            .iter()
            .find(|span| {
                span.attributes.iter().any(|kv| {
                    kv.key.as_str() == "http.route" && kv.value.as_str() == "/lookup/{id}"
                })
            })
            .expect("lookup server span");
        assert_eq!(lookup.span_kind, SpanKind::Server);
        assert_eq!(lookup.status, Status::Unset);
        assert!(lookup.attributes.iter().any(|kv| {
            kv.key.as_str() == "http.response.status_code" && kv.value == 404_i64.into()
        }));
        assert!(spans.iter().any(|span| matches!(span.status, Status::Error { .. })));
    }
}
