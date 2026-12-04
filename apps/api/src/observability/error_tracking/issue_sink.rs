//! Opt-in issue reporting for unexpected HTTP server failures.
//!
//! This is a narrow sink owned by the error boundary, not a log or trace
//! exporter. It starts nothing — no resolver, no worker, no socket — until
//! [`init_issue_sink`] receives a path from `IRONRAG_ERROR_REPORTING_DSN_FILE`.
//!
//! Only the stable code of an allowlisted server fault and the active OTLP
//! trace id leave the process. The request message, response body, caller
//! identity, route, headers and URL never enter the envelope.

use std::{
    fs::File,
    io::Read as _,
    net::SocketAddr,
    num::NonZeroU64,
    path::Path,
    sync::{Arc, OnceLock},
    time::Duration,
};

use hickory_resolver::{TokioResolver, config::LookupIpStrategy};
use http::StatusCode;
use reqwest::{
    dns::{Addrs, Name, Resolve, Resolving},
    header::{CONTENT_TYPE, HeaderValue},
};
use tokio::{sync::mpsc, time::Instant};
use url::Url;

use super::ReportableHttpFault;

const QUEUE_CAPACITY: usize = 8;
const SEND_INTERVAL: Duration = Duration::from_secs(5);
const SEND_TIMEOUT: Duration = Duration::from_secs(2);
const DNS_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_DSN_BYTES: u64 = 2048;
const MAX_ENVELOPE_BYTES: usize = 512;
const DSN_FILE_ENV: &str = "IRONRAG_ERROR_REPORTING_DSN_FILE";

/// Stable codes this API attributes to its own unexpected defects.
///
/// The gate is the explicit [`ReportableHttpFault`] marker, not the status:
/// dependency outages (`502`), readiness (`503`), deadlines (`504`), bare
/// `500`s and generic `Internal`/`InternalMessage` errors keep their OTLP
/// alerting and never become issues.
static REPORTER: OnceLock<Option<Reporter>> = OnceLock::new();

/// Start the reporter when `dsn_file` names a readable DSN file.
///
/// The first configured path wins; repeating `init` never spawns a second
/// worker. Without a path nothing is opened, resolved or spawned. Must run
/// inside the async runtime so the single delivery worker has an executor.
pub(crate) fn init_issue_sink(dsn_file: Option<&str>) {
    init_issue_sink_with_roots(dsn_file, &[]);
}

// `roots` is empty in production. The native TLS fixture passes its ephemeral
// synthetic root so it exercises this exact worker and sender.
fn init_issue_sink_with_roots(dsn_file: Option<&str>, roots: &[reqwest::Certificate]) {
    let Some(path) = dsn_file.filter(|path| !path.is_empty()) else {
        return;
    };
    REPORTER.get_or_init(|| match Transport::from_file_with_roots(Path::new(path), roots) {
        Some(transport) => Reporter::start(transport),
        None => {
            tracing::warn!("error reporting disabled: {DSN_FILE_ENV} is not a usable DSN file");
            None
        }
    });
}

/// Queue one allowlisted server fault for reporting.
///
/// Called from the synchronous completed-request boundary: it never awaits and
/// never blocks. A disabled reporter, an unlisted status or a full queue all
/// drop the report silently, so a product response is unaffected.
pub(crate) fn report_http_server_failure(
    status: StatusCode,
    fault: Option<ReportableHttpFault>,
    trace_id: Option<&str>,
) {
    let Some(reporter) = REPORTER.get().and_then(Option::as_ref) else {
        return;
    };
    if let Some(report) = queued_report(status, fault, trace_id) {
        reporter.report(report);
    }
}

fn queued_report(
    status: StatusCode,
    fault: Option<ReportableHttpFault>,
    trace_id: Option<&str>,
) -> Option<Report> {
    // The marker is attached only to an `ApiError` that maps to an exact 500.
    // Keep the status pinned so a misattached marker can never report a
    // dependency, readiness or deadline failure.
    if status != StatusCode::INTERNAL_SERVER_ERROR {
        return None;
    }
    let fault = fault?;
    Some(Report {
        code: fault.issue_code(),
        trace_id: valid_trace_id(trace_id).map(ToOwned::to_owned),
    })
}

struct Report {
    code: &'static str,
    trace_id: Option<String>,
}

struct Reporter {
    queue: mpsc::Sender<Report>,
}

impl Reporter {
    fn start(transport: Transport) -> Option<Self> {
        // No runtime means no worker; the caller keeps its own executor.
        tokio::runtime::Handle::try_current().ok()?;
        let (queue, receiver) = mpsc::channel(QUEUE_CAPACITY);
        tokio::spawn(transport.run(receiver));
        Some(Self { queue })
    }

    fn report(&self, report: Report) {
        // A full queue drops the event rather than delaying a product response.
        let _ = self.queue.try_send(report);
    }
}

struct Transport {
    http: reqwest::Client,
    destination: Url,
    auth: HeaderValue,
}

impl Transport {
    fn from_file_with_roots(path: &Path, roots: &[reqwest::Certificate]) -> Option<Self> {
        if !path.metadata().ok()?.is_file() {
            return None;
        }
        // Read at most one byte past the limit: a file that grows after any
        // size check cannot turn into an unbounded read.
        let mut dsn = String::new();
        File::open(path).ok()?.take(MAX_DSN_BYTES + 1).read_to_string(&mut dsn).ok()?;
        if u64::try_from(dsn.len()).ok()? > MAX_DSN_BYTES {
            return None;
        }
        Self::from_dsn_with_trust(dsn.trim_end_matches(['\r', '\n']), roots)
    }

    // `roots` is empty in production; the native fixture passes its ephemeral
    // self-signed test root so it can exercise this exact configured sender
    // over an ordinary TLS loopback listener.
    fn from_dsn_with_trust(dsn: &str, roots: &[reqwest::Certificate]) -> Option<Self> {
        let (destination, auth) = envelope_destination(dsn)?;
        // A reporter-specific resolver keeps the OS configuration and the
        // process-wide DNS path of every other client untouched.
        let mut builder = TokioResolver::builder_tokio().ok()?;
        {
            let options = builder.options_mut();
            options.ip_strategy = LookupIpStrategy::Ipv4AndIpv6;
            options.timeout = DNS_TIMEOUT;
            options.attempts = 1;
        }
        let resolver = builder.build().ok()?;
        let mut client = reqwest::Client::builder()
            .dns_resolver(Arc::new(AsyncDns(Arc::new(resolver))))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connection_verbose(false)
            // The issue sink is a one-way delivery path; HTTP/2 diagnostics can
            // carry receiver-controlled data, so this sender stays HTTP/1.1.
            .http1_only()
            .timeout(SEND_TIMEOUT);
        for root in roots {
            client = client.add_root_certificate(root.clone());
        }
        let http = client.build().ok()?;
        Some(Self { http, destination, auth })
    }

    async fn run(self, mut receiver: mpsc::Receiver<Report>) {
        let mut next_send = Instant::now();
        while let Some(report) = receiver.recv().await {
            // One event per interval: a burst cannot become a request burst.
            tokio::time::sleep_until(next_send).await;
            next_send = Instant::now() + SEND_INTERVAL;
            self.send(&report).await;
        }
    }

    async fn send(&self, report: &Report) {
        let Some(body) = envelope(report.code, report.trace_id.as_deref()) else {
            return;
        };
        // Best effort: the response is dropped unread, and neither delivery
        // failures nor receiver bodies enter application logs. The outer
        // deadline bounds the whole attempt, DNS included.
        let request = self
            .http
            .post(self.destination.clone())
            .header(CONTENT_TYPE, "application/x-sentry-envelope")
            .header("x-sentry-auth", self.auth.clone())
            .body(body);
        let _ = tokio::time::timeout(SEND_TIMEOUT, request.send()).await;
    }
}

// An async resolver keeps a lookup cancellable: the blocking getaddrinfo path
// reqwest otherwise uses cannot be interrupted by the request deadline.
struct AsyncDns(Arc<TokioResolver>);

impl Resolve for AsyncDns {
    fn resolve(&self, name: Name) -> Resolving {
        let resolver = Arc::clone(&self.0);
        Box::pin(async move {
            let lookup =
                tokio::time::timeout(DNS_TIMEOUT, resolver.lookup_ip(name.as_str())).await??;
            let addresses: Addrs = Box::new(lookup.into_iter().map(|ip| SocketAddr::new(ip, 0)));
            Ok(addresses)
        })
    }
}

/// A DSN is accepted only in the shape this transport can deliver to safely.
///
/// HTTPS is mandatory, including loopback: the dedicated sender never speaks
/// cleartext. Paths are validated before parsing so a normalized `..` can never
/// select a different project, and the key is built into a sensitive header
/// value.
fn envelope_destination(dsn: &str) -> Option<(Url, HeaderValue)> {
    let (_, raw) = dsn.split_once("://")?;
    let (authority, path) = raw.split_once('/')?;
    if authority.bytes().any(|byte| {
        byte.is_ascii_control() || byte.is_ascii_whitespace() || matches!(byte, b'\\' | b'?' | b'#')
    }) || !path.split('/').all(|segment| {
        !matches!(segment, "" | "." | "..")
            && segment.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~')
            })
    }) {
        return None;
    }
    let mut destination = Url::parse(dsn).ok()?;
    if destination.scheme() != "https"
        || destination.password().is_some()
        || destination.port() == Some(0)
        || destination.query().is_some()
        || destination.fragment().is_some()
    {
        return None;
    }
    let key = destination.username();
    if key.is_empty()
        || key.len() > 128
        || !key.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return None;
    }
    let mut auth =
        HeaderValue::from_str(&format!("Sentry sentry_version=7, sentry_key={key}")).ok()?;
    auth.set_sensitive(true);
    let project = destination.path_segments()?.next_back()?;
    if !project.bytes().all(|byte| byte.is_ascii_digit()) || project.parse::<NonZeroU64>().is_err()
    {
        return None;
    }
    let project = project.to_owned();
    destination.set_username("").ok()?;
    destination.path_segments_mut().ok()?.pop().extend(["api", &project, "envelope", ""]);
    Some((destination, auth))
}

fn valid_trace_id(trace_id: Option<&str>) -> Option<&str> {
    let trace_id = trace_id?;
    let bytes = trace_id.as_bytes();
    let lowercase_hex = |byte: &u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte);
    (bytes.len() == 32 && bytes.iter().all(lowercase_hex) && bytes.iter().any(|byte| *byte != b'0'))
        .then_some(trace_id)
}

/// Build the bounded v4 envelope: one event, no message and no request data.
fn envelope(code: &str, trace_id: Option<&str>) -> Option<String> {
    let event_id = uuid::Uuid::new_v4().simple().to_string();
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX));
    let mut event = serde_json::json!({
        "event_id": &event_id,
        "timestamp": timestamp,
        "platform": "rust",
        "level": "error",
        "logentry": { "formatted": code },
        "fingerprint": [code],
    });
    if let Some(trace_id) = valid_trace_id(trace_id) {
        event["tags"] = serde_json::json!({ "trace_id": trace_id });
    }
    let event = serde_json::to_string(&event).ok()?;
    let header = serde_json::json!({ "event_id": &event_id }).to_string();
    let item = serde_json::json!({ "type": "event", "length": event.len() }).to_string();
    let body = format!("{header}\n{item}\n{event}\n");
    (body.len() <= MAX_ENVELOPE_BYTES).then_some(body)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeSet,
        net::{IpAddr, Ipv4Addr},
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicU32, Ordering},
        },
    };

    use axum::{Router, routing::get};
    use opentelemetry::trace::TracerProvider as _;
    use rustls::{
        ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    };
    use serde_json::{Value, json};
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::TcpListener,
        sync::{Notify, mpsc},
        time::timeout,
    };
    use tokio_rustls::TlsAcceptor;
    use tracing_subscriber::layer::SubscriberExt as _;

    use super::*;
    use crate::interfaces::http::middleware::tracing_layer;
    use crate::interfaces::http::router_support::ApiError;

    const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";

    #[test]
    fn only_stable_server_faults_are_queued() {
        let marker = ReportableHttpFault::PersistedRetrievalConfigInvalid;
        let queued = queued_report(StatusCode::INTERNAL_SERVER_ERROR, Some(marker), Some(TRACE))
            .expect("allowlisted 500");
        assert_eq!(queued.code, "http_internal_server_error");
        assert_eq!(queued.trace_id.as_deref(), Some(TRACE));

        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::UNAUTHORIZED,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            assert!(queued_report(status, Some(marker), Some(TRACE)).is_none(), "{status}");
        }

        let untraced =
            queued_report(StatusCode::INTERNAL_SERVER_ERROR, Some(marker), Some("not-a-trace"))
                .expect("allowlisted 500");
        assert!(untraced.trace_id.is_none());

        // A bare 500 without the app-owned marker is not queued.
        assert!(queued_report(StatusCode::INTERNAL_SERVER_ERROR, None, Some(TRACE)).is_none());
    }

    #[test]
    fn a_dsn_cannot_redirect_to_a_normalized_project_path() {
        let (destination, auth) =
            envelope_destination("https://fixturekey@errors.example.org/sentry/42")
                .expect("valid https DSN");
        assert_eq!(destination.as_str(), "https://errors.example.org/sentry/api/42/envelope/");
        assert!(auth.is_sensitive());

        for dsn in [
            "",
            "http://fixturekey@errors.example.org/42",
            "https://fixturekey@errors.example.org/0",
            "https://fixturekey@errors.example.org/sentry/../42",
            "https://fixturekey@errors.example.org/sentry/%2E%2E/42",
            "https://fixturekey@errors.example.org/42?fixture=1",
            "https://fixturekey@errors.example.org/42#fixture",
        ] {
            assert!(envelope_destination(dsn).is_none(), "{dsn}");
        }
        // HTTPS is mandatory even for loopback; cleartext is never accepted.
        assert!(envelope_destination("https://fixturekey@127.0.0.1:8080/42").is_some());
        assert!(envelope_destination("https://fixturekey@[::1]:8080/42").is_some());
        for dsn in ["http://fixturekey@127.0.0.1:8080/42", "http://fixturekey@[::1]:8080/42"] {
            assert!(envelope_destination(dsn).is_none(), "{dsn}");
            assert!(Transport::from_dsn_with_trust(dsn, &[]).is_none(), "{dsn}");
        }
    }

    #[test]
    fn absent_dsn_file_does_not_build_a_transport() {
        assert!(
            Transport::from_file_with_roots(
                std::path::Path::new("/nonexistent/ironrag-error-reporting-dsn"),
                &[],
            )
            .is_none()
        );
    }

    #[test]
    fn envelope_is_bounded_and_carries_only_the_stable_projection() {
        let body = envelope("http_internal_server_error", Some(TRACE)).expect("bounded envelope");
        assert!(body.len() <= MAX_ENVELOPE_BYTES);

        let lines: Vec<_> = body.lines().collect();
        assert_eq!(lines.len(), 3);
        let item: Value = serde_json::from_str(lines[1]).expect("item JSON");
        let mut event: Value = serde_json::from_str(lines[2]).expect("event JSON");
        assert_eq!(item, json!({ "type": "event", "length": lines[2].len() }));
        assert_eq!(event["logentry"]["formatted"], "http_internal_server_error");
        assert_eq!(event["fingerprint"], json!(["http_internal_server_error"]));
        assert_eq!(event["tags"], json!({ "trace_id": TRACE }));

        // A request without a valid OTel trace id keeps the event but adds no tags.
        event = serde_json::from_str(
            envelope("http_internal_server_error", None)
                .expect("untraced envelope")
                .lines()
                .nth(2)
                .expect("event"),
        )
        .expect("event JSON");
        assert!(event.get("tags").is_none());
    }

    enum Observed {
        Post { alpn: Option<Vec<u8>>, request: Vec<u8> },
        Released,
    }

    async fn unmarked_fail() -> (StatusCode, &'static str) {
        (StatusCode::INTERNAL_SERVER_ERROR, "synthetic-body")
    }

    // The marked fault keeps the generic `internal` problem shape; only its
    // response extension names the owning app defect.
    async fn marked_fail() -> Result<StatusCode, ApiError> {
        Err(ApiError::InternalReported(ReportableHttpFault::PersistedRetrievalConfigInvalid))
    }

    async fn client_error() -> (StatusCode, &'static str) {
        (StatusCode::BAD_REQUEST, "synthetic-body")
    }

    async fn start_api() -> String {
        let router = Router::new()
            .route("/v1/fail", get(marked_fail))
            .route("/v1/unmarked", get(unmarked_fail))
            .route("/v1/client", get(client_error));
        let router = tracing_layer::apply(router);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.expect("api bind");
        let addr = listener.local_addr().expect("api address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("http://{addr}")
    }

    // The one TLS fixture: a normal loopback listener offering both ALPN
    // protocols. It reports the received HTTP/1.1 request before holding its
    // response, so the boundary test proves real in-flight delivery.
    async fn start_tls_receiver(
        cert_der: Vec<u8>,
        key_der: Vec<u8>,
    ) -> (u16, mpsc::UnboundedReceiver<Observed>, Arc<Notify>) {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("tls protocol versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(cert_der)],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der)),
            )
            .expect("tls server config");
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.expect("tls bind");
        let port = listener.local_addr().expect("tls address").port();
        let (posts, observed) = mpsc::unbounded_channel();
        let release = Arc::new(Notify::new());
        let task_release = Arc::clone(&release);
        tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let Ok(mut tls) = acceptor.accept(stream).await else {
                return;
            };
            let alpn = tls.get_ref().1.alpn_protocol().map(ToOwned::to_owned);
            let request = read_http1_request(&mut tls).await;
            let _ = posts.send(Observed::Post { alpn, request });
            task_release.notified().await;
            let _ = posts.send(Observed::Released);
            let _ = tls
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            let _ = tls.shutdown().await;
        });
        (port, observed, release)
    }

    async fn read_http1_request<S>(stream: &mut S) -> Vec<u8>
    where
        S: tokio::io::AsyncRead + Unpin,
    {
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let Ok(read) = stream.read(&mut chunk).await else {
                break;
            };
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
            let Some(headers_end) = request.windows(4).position(|window| window == b"\r\n\r\n")
            else {
                continue;
            };
            let body_start = headers_end + 4;
            if request.len() >= body_start + content_length(&request[..headers_end]) {
                break;
            }
        }
        request
    }

    fn content_length(headers: &[u8]) -> usize {
        String::from_utf8_lossy(headers)
            .lines()
            .skip(1)
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0)
    }

    fn synthetic_tls_identity() -> (Vec<u8>, Vec<u8>) {
        let key = rcgen::KeyPair::generate().expect("ephemeral key");
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).expect("cert params");
        params.subject_alt_names = vec![rcgen::SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST))];
        let certificate = params.self_signed(&key).expect("self-signed certificate");
        (certificate.der().to_vec(), key.serialize_der())
    }

    struct TempDsn(PathBuf);

    impl TempDsn {
        fn new(port: u16) -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "ironrag-issue-sink-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::write(&path, format!("https://fixturekey@127.0.0.1:{port}/42"))
                .expect("fixture DSN file");
            Self(path)
        }

        fn as_str(&self) -> &str {
            self.0.to_str().expect("fixture DSN path")
        }
    }

    impl Drop for TempDsn {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    async fn expect_no_post(posts: &mut mpsc::UnboundedReceiver<Observed>, phase: &str) {
        match timeout(Duration::from_millis(200), posts.recv()).await {
            Err(_) => {}
            Ok(None) => panic!("receiver channel closed early ({phase})"),
            Ok(Some(_)) => panic!("sink emitted an event it must not report ({phase})"),
        }
    }

    fn into_post(observed: Observed) -> (Option<Vec<u8>>, Vec<u8>) {
        match observed {
            Observed::Post { alpn, request } => (alpn, request),
            Observed::Released => panic!("receiver released before a POST was delivered"),
        }
    }

    fn response_trace_id(response: &reqwest::Response) -> Option<String> {
        response
            .headers()
            .get("x-trace-id")
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned)
    }

    fn response_request_id(response: &reqwest::Response) -> Option<String> {
        response
            .headers()
            .get("x-request-id")
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned)
    }

    // One test owns the process-wide reporter: the disabled phase must run
    // before the single `init`, and a second test could not reset it.
    #[tokio::test]
    async fn disabled_then_enabled_http_boundary_reports_one_minimal_event() {
        // A subscriber with a tracer but no exporter makes `current_trace_id`
        // real without installing a global dispatcher or any outbound span
        // traffic. The guard is thread-local, so parallel tests are unaffected.
        let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder().build();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("issue-sink-test")));
        let _subscriber = tracing::subscriber::set_default(subscriber);

        let (cert_der, key_der) = synthetic_tls_identity();
        let (port, mut posts, release) = start_tls_receiver(cert_der.clone(), key_der).await;
        let root = reqwest::Certificate::from_der(&cert_der).expect("test root");
        let api = start_api().await;
        let client = reqwest::Client::builder().no_proxy().build().expect("fixture client");

        // Disabled: a marked app-owned 500 reaches the boundary and emits nothing.
        let disabled = client.get(format!("{api}/v1/fail")).send().await.expect("fixture request");
        let disabled_status = disabled.status();
        assert_eq!(disabled_status, StatusCode::INTERNAL_SERVER_ERROR);
        let disabled_body = disabled.text().await.expect("response body");
        expect_no_post(&mut posts, "disabled").await;

        // Enabled through the native DSN-file setting; only the synthetic test
        // root is injected, production keeps standard verification.
        let dsn = TempDsn::new(port);
        init_issue_sink_with_roots(Some(dsn.as_str()), &[root]);

        // A bare 500 has no app-owned marker: it stays out of the issue sink.
        // This is the first request after opt-in, so a status-only gate would
        // deliver it immediately and fail the next assertion.
        let unmarked =
            client.get(format!("{api}/v1/unmarked")).send().await.expect("fixture request");
        assert_eq!(unmarked.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(unmarked.text().await.expect("response body"), "synthetic-body");
        expect_no_post(&mut posts, "bare 500").await;

        let response = client.get(format!("{api}/v1/fail")).send().await.expect("fixture request");
        let status = response.status();
        let trace_id =
            response_trace_id(&response).expect("middleware attaches the active trace id");
        let request_id = response_request_id(&response).expect("middleware attaches a request id");
        assert_eq!(request_id.len(), 36);
        // The marked fault keeps the generic internal problem shape.
        assert_eq!(response.text().await.expect("response body"), disabled_body);
        assert_eq!(disabled_status, status);

        // The worker's TLS POST arrives here and the receiver holds its
        // response. The negotiated protocol is observable and must be HTTP/1.1
        // even though the listener offers h2 first.
        let (alpn, request) = into_post(
            timeout(Duration::from_secs(5), posts.recv())
                .await
                .expect("one issue event within the delivery deadline")
                .expect("receiver stays open"),
        );
        assert_eq!(alpn.as_deref(), Some(&b"http/1.1"[..]));
        let request = String::from_utf8(request).expect("utf-8 http/1.1 request");
        assert!(request.starts_with("POST /api/42/envelope/ HTTP/1.1\r\n"));
        let lower = request.to_ascii_lowercase();
        assert!(lower.contains("\r\ncontent-type: application/x-sentry-envelope\r\n"));
        assert!(
            lower.contains("\r\nx-sentry-auth: sentry sentry_version=7, sentry_key=fixturekey\r\n")
        );
        let (_, text) = request.split_once("\r\n\r\n").expect("http envelope body");
        assert!(text.len() <= MAX_ENVELOPE_BYTES);

        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        let header: Value = serde_json::from_str(lines[0]).expect("header JSON");
        let item: Value = serde_json::from_str(lines[1]).expect("item JSON");
        let event: Value = serde_json::from_str(lines[2]).expect("event JSON");
        assert_eq!(header["event_id"], event["event_id"]);
        assert_eq!(item, json!({ "type": "event", "length": lines[2].len() }));

        // The event carries the stable code and the active trace id only.
        assert_eq!(event["level"], "error");
        assert_eq!(event["platform"], "rust");
        assert_eq!(event["logentry"], json!({ "formatted": "http_internal_server_error" }));
        assert_eq!(event["fingerprint"], json!(["http_internal_server_error"]));
        assert_eq!(event["tags"], json!({ "trace_id": trace_id.as_str() }));
        assert!(valid_trace_id(Some(&trace_id)).is_some());
        let event_keys = event
            .as_object()
            .expect("event object")
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        assert_eq!(
            event_keys,
            BTreeSet::from([
                "event_id",
                "timestamp",
                "platform",
                "level",
                "logentry",
                "fingerprint",
                "tags",
            ])
        );
        assert_eq!(
            event["logentry"]
                .as_object()
                .expect("logentry object")
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["formatted"]
        );
        assert_eq!(
            event["tags"]
                .as_object()
                .expect("tags object")
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["trace_id"]
        );

        // No request data of any kind reaches the issue tracker.
        for leaked in [
            "internal server error",
            "/v1/fail",
            "x-request-id",
            request_id.as_str(),
            "http_request",
            "fingerprint(",
        ] {
            assert!(!text.contains(leaked), "envelope leaked {leaked}");
        }

        // The first POST response is still held by the receiver. A second
        // product 500 must return without waiting; its report is deferred by the
        // worker interval throttle, not folded away.
        let started = std::time::Instant::now();
        let second = timeout(Duration::from_secs(1), client.get(format!("{api}/v1/fail")).send())
            .await
            .expect("product response must not wait for delivery")
            .expect("fixture request");
        assert_eq!(second.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(started.elapsed() < Duration::from_secs(1));
        expect_no_post(&mut posts, "deferred second marked 500").await;

        // Excluded client failures are never queued while the first POST is
        // still held.
        let client_failure =
            client.get(format!("{api}/v1/client")).send().await.expect("fixture request");
        assert_eq!(client_failure.status(), StatusCode::BAD_REQUEST);
        expect_no_post(&mut posts, "client error").await;

        // Release the held POST and observe the receiver complete.
        release.notify_one();
        let released = timeout(Duration::from_secs(2), posts.recv())
            .await
            .expect("receiver completes after release")
            .expect("receiver stays open");
        assert!(matches!(released, Observed::Released));
    }
}
