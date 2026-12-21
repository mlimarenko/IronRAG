//! The single owner of IronRAG's operational metric definitions (IRG-204).
//!
//! Every new counter, histogram and gauge is declared here and nowhere else, so
//! the exported names, units and label sets live in one reviewable place. Call
//! sites use the free `record_*` functions, which resolve the process-global
//! meter once.
//!
//! Label discipline: only bounded, low-cardinality values are used. Identifiers
//! (workspace/library/document/attempt/provider-call UUIDs) are never labels;
//! free-form codes pass through `sanitize_label` so no unbounded token can
//! explode the time series.

use std::sync::{Arc, Mutex};

use opentelemetry::{
    KeyValue, global,
    metrics::{Counter, Gauge, Histogram, Meter},
};

use crate::domains::agent_runtime::RuntimeSurfaceKind;

/// Explicit second-scale histogram boundaries for query, provider, GC and
/// outbox durations. Without explicit boundaries the OTel SDK applies its
/// default millisecond buckets (`[0, 5, 10, 25, ...]`), collapsing all sub-5s
/// timings into one bucket.
pub(crate) const DURATION_SECONDS_HISTOGRAM_BUCKETS: &[f64] =
    &[0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 15.0, 25.0, 45.0, 75.0, 120.0, 240.0];

/// Explicit second-scale boundaries for ingest attempt/stage durations,
/// spanning fast sub-second stages through multi-minute document pipelines.
const INGEST_DURATION_SECONDS_HISTOGRAM_BUCKETS: &[f64] =
    &[0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1200.0, 2400.0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueryExecutionKind {
    Agent,
    Grounded,
}

impl QueryExecutionKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Grounded => "grounded",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct QueryMetricContext {
    pub surface: RuntimeSurfaceKind,
    pub execution_kind: QueryExecutionKind,
    pub child: bool,
    pub follow_up: bool,
}

impl QueryMetricContext {
    fn attributes(self) -> Vec<KeyValue> {
        vec![
            KeyValue::new("surface", self.surface.as_str()),
            KeyValue::new("execution_kind", self.execution_kind.as_str()),
            KeyValue::new("execution_scope", if self.child { "child" } else { "turn" }),
            KeyValue::new("attempt", if self.follow_up { "follow_up" } else { "primary" }),
        ]
    }
}

/// Outcome of one terminal ingest attempt, as recorded by the finalizers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IngestOutcome {
    /// The attempt committed its work.
    Succeeded,
    /// The attempt failed and exhausted its retry budget.
    Failed,
    /// The attempt was canceled (operator, deleted document, worker shutdown).
    Canceled,
    /// The attempt failed retryably and its job was pushed back to the queue.
    Requeued,
}

impl IngestOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
            Self::Requeued => "requeued",
        }
    }
}

/// Which stale-lease reaper performed the recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseReaper {
    /// The in-runtime tokio recovery loop.
    Tokio,
    /// The dedicated OS-thread reaper that survives a saturated runtime.
    External,
}

impl LeaseReaper {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tokio => "tokio",
            Self::External => "external",
        }
    }
}

/// What a stale-lease recovery did to a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseRecoveryKind {
    /// The stale job was put back to `queued` for another worker.
    Requeued,
    /// The job was already terminal; only its orphaned leased attempt was failed.
    OrphanedAttempt,
}

impl LeaseRecoveryKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Requeued => "requeued",
            Self::OrphanedAttempt => "orphaned_attempt",
        }
    }
}

/// Semantic-cache lookup result for graph extraction reuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphCacheResult {
    /// A ready extraction record was reused.
    Hit,
    /// No usable record existed and the provider was called.
    Miss,
}

impl GraphCacheResult {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::Miss => "miss",
        }
    }
}

/// How a tracked provider call ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderCallStatus {
    /// A durable reservation was created before the request left the process.
    Started,
    /// The provider returned a response whose usage was recorded.
    Completed,
    /// The call ended without provider usage.
    Failed,
    /// The call was canceled before a response.
    Canceled,
    /// The provider answered with HTTP 429 (rate limited / quota exhausted).
    RateLimited,
}

impl ProviderCallStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
            Self::RateLimited => "rate_limited",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IssueReportOutcome {
    Disabled,
    QueueFull,
    QueueClosed,
    InvalidEnvelope,
    Receiver2xx,
    ReceiverNon2xx,
    RateLimited,
    Timeout,
    TransportError,
}

impl IssueReportOutcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::QueueFull => "queue_full",
            Self::QueueClosed => "queue_closed",
            Self::InvalidEnvelope => "invalid_envelope",
            Self::Receiver2xx => "receiver_2xx",
            Self::ReceiverNon2xx => "receiver_non_2xx",
            Self::RateLimited => "rate_limited",
            Self::Timeout => "timeout",
            Self::TransportError => "transport_error",
        }
    }
}

/// Age bucket of the oldest non-terminal row in an aggregate sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgeBucket {
    Under5Minutes,
    Under1Hour,
    Under24Hours,
    AtLeast24Hours,
}

impl AgeBucket {
    /// Every bucket, in export order. One source for the bounded cross product
    /// the non-terminal sampler expands so a missing group reports `0`.
    pub const ALL: [AgeBucket; 4] =
        [Self::Under5Minutes, Self::Under1Hour, Self::Under24Hours, Self::AtLeast24Hours];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Under5Minutes => "<5m",
            Self::Under1Hour => "<1h",
            Self::Under24Hours => "<24h",
            Self::AtLeast24Hours => ">=24h",
        }
    }
}

/// The five bounded ingest job kinds, in deterministic export order.
pub const INGEST_JOB_KINDS: [&str; 5] = [
    "content_mutation",
    "graph_refresh",
    "web_discovery",
    "web_materialize_page",
    "webhook_delivery",
];

/// The five bounded ingest job kinds. Anything else is reported as `other` so a
/// new kind cannot silently widen the label set.
#[must_use]
pub fn normalize_job_kind(job_kind: &str) -> &'static str {
    match job_kind {
        "content_mutation" => "content_mutation",
        "graph_refresh" => "graph_refresh",
        "web_discovery" => "web_discovery",
        "web_materialize_page" => "web_materialize_page",
        "webhook_delivery" => "webhook_delivery",
        _ => "other",
    }
}

/// Bounded ingest queue states exported on queue depth and age gauges.
#[must_use]
pub fn normalize_ingest_queue_state(queue_state: &str) -> &'static str {
    match queue_state {
        "queued" => "queued",
        "leased" => "leased",
        "paused" => "paused",
        _ => "other",
    }
}

/// Bounded canonical ingest pipeline stages.
#[must_use]
pub fn normalize_ingest_stage(stage: &str) -> &'static str {
    match stage {
        "extract_content" => "extract_content",
        "prepare_structure" => "prepare_structure",
        "chunk_content" => "chunk_content",
        "extract_technical_facts" => "extract_technical_facts",
        "embed_chunk" => "embed_chunk",
        "extract_graph" => "extract_graph",
        "finalizing" => "finalizing",
        _ => "other",
    }
}

/// Bounded ingest stage event states.
#[must_use]
pub fn normalize_ingest_stage_state(state: &str) -> &'static str {
    match state {
        "started" => "started",
        "completed" => "completed",
        "failed" => "failed",
        "skipped" => "skipped",
        _ => "other",
    }
}

/// Classifies a finalized attempt from its persisted terminal state and the job
/// state the finalizer derived. A retryable failure leaves the job `queued`.
#[must_use]
pub fn classify_ingest_outcome(attempt_state: &str, next_queue_state: &str) -> IngestOutcome {
    match (attempt_state, next_queue_state) {
        ("succeeded", _) => IngestOutcome::Succeeded,
        ("canceled", _) => IngestOutcome::Canceled,
        (_, "queued") => IngestOutcome::Requeued,
        _ => IngestOutcome::Failed,
    }
}

/// Converts a bounded attempt start/finish pair into non-negative seconds.
#[must_use]
pub fn elapsed_seconds(
    start: chrono::DateTime<chrono::Utc>,
    end: chrono::DateTime<chrono::Utc>,
) -> f64 {
    let millis = (end - start).num_milliseconds();
    if millis <= 0 { 0.0 } else { millis as f64 / 1_000.0 }
}

fn sanitize_label(value: &str) -> String {
    let mut sanitized = String::with_capacity(value.len().min(96));
    for character in value.chars().take(96) {
        if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | '/' | ':') {
            sanitized.push(character);
        } else {
            sanitized.push('_');
        }
    }
    if sanitized.is_empty() {
        sanitized.push_str("unknown");
    }
    sanitized
}

fn failure_code_label(failure_code: Option<&str>) -> String {
    failure_code.map_or_else(|| "none".to_string(), sanitize_label)
}

struct Metrics {
    ingest_attempts: Counter<u64>,
    ingest_attempt_duration: Histogram<f64>,
    ingest_lease_recoveries: Counter<u64>,
    ingest_queue_pending: Gauge<u64>,
    ingest_queue_oldest_age: Gauge<f64>,
    ingest_stages: Counter<u64>,
    ingest_stage_duration: Histogram<f64>,
    reap_stale_leases: Counter<u64>,
    reap_stale_query_executions: Counter<u64>,
    nonterminal_records: Gauge<u64>,
    graph_extraction_cache: Counter<u64>,
    provider_calls: Counter<u64>,
    provider_cost_usd: Counter<f64>,
    provider_http_duration: Histogram<f64>,
    semantic_rerank_degradations: Counter<u64>,
    db_pool_connections: Gauge<u64>,
    query_turns: Counter<u64>,
    query_turn_duration: Histogram<f64>,
    query_executions: Counter<u64>,
    query_execution_duration: Histogram<f64>,
    query_stages: Counter<u64>,
    query_stage_duration: Histogram<f64>,
    issue_reports: Counter<u64>,
}

/// The meters one process needs, grouped so [`Metrics::new`] keeps a stable
/// argument list as scopes are added.
struct Meters {
    ingest: Meter,
    maintenance: Meter,
    graph: Meter,
    provider: Meter,
    retrieval: Meter,
    db: Meter,
    query: Meter,
    reporting: Meter,
}

impl Meters {
    fn global() -> Self {
        Self {
            ingest: global::meter("ironrag.ingest"),
            maintenance: global::meter("ironrag.maintenance"),
            graph: global::meter("ironrag.graph"),
            provider: global::meter("ironrag.provider"),
            retrieval: global::meter("ironrag.retrieval"),
            db: global::meter("ironrag.db"),
            query: global::meter("ironrag.query"),
            reporting: global::meter("ironrag.reporting"),
        }
    }

    #[cfg(test)]
    fn from_meter(meter: &Meter) -> Self {
        Self {
            ingest: meter.clone(),
            maintenance: meter.clone(),
            graph: meter.clone(),
            provider: meter.clone(),
            retrieval: meter.clone(),
            db: meter.clone(),
            query: meter.clone(),
            reporting: meter.clone(),
        }
    }
}

impl Metrics {
    fn new(meters: &Meters) -> Self {
        let Meters {
            ingest: ingest_meter,
            maintenance: maintenance_meter,
            graph: graph_meter,
            provider: provider_meter,
            retrieval: retrieval_meter,
            db: db_meter,
            query: query_meter,
            reporting,
        } = meters;
        Self {
            ingest_attempts: ingest_meter
                .u64_counter("ironrag.ingest.attempts")
                .with_description("Terminal outcome of an ingest attempt")
                .with_unit("{attempt}")
                .build(),
            ingest_attempt_duration: ingest_meter
                .f64_histogram("ironrag.ingest.attempt_duration")
                .with_description("Wall-clock duration of an ingest attempt")
                .with_unit("s")
                .with_boundaries(INGEST_DURATION_SECONDS_HISTOGRAM_BUCKETS.to_vec())
                .build(),
            ingest_lease_recoveries: ingest_meter
                .u64_counter("ironrag.ingest.lease_recoveries")
                .with_description("Stale ingest leases recovered by the runtime or external reaper")
                .with_unit("{lease}")
                .build(),
            ingest_queue_pending: ingest_meter
                .u64_gauge("ironrag.ingest.queue.pending")
                .with_description("Pending ingest jobs sampled by job kind and queue state")
                .with_unit("{job}")
                .build(),
            ingest_queue_oldest_age: ingest_meter
                .f64_gauge("ironrag.ingest.queue.oldest_age")
                .with_description(
                    "Age in seconds of the oldest ingest job by job kind and queue state",
                )
                .with_unit("s")
                .build(),
            ingest_stages: ingest_meter
                .u64_counter("ironrag.ingest.stages")
                .with_description("Ingest pipeline stage transitions by stage and state")
                .with_unit("{stage}")
                .build(),
            ingest_stage_duration: ingest_meter
                .f64_histogram("ironrag.ingest.stage_duration")
                .with_description("Elapsed duration of an ingest pipeline stage in seconds")
                .with_unit("s")
                .with_boundaries(INGEST_DURATION_SECONDS_HISTOGRAM_BUCKETS.to_vec())
                .build(),
            reap_stale_leases: maintenance_meter
                .u64_counter("ironrag.maintenance.reap_stale_leases")
                .with_description("Stale maintenance job leases reaped by the scheduler")
                .with_unit("{lease}")
                .build(),
            reap_stale_query_executions: maintenance_meter
                .u64_counter("ironrag.maintenance.reap_stale_query_executions")
                .with_description("Stale query executions canceled by the scheduler")
                .with_unit("{execution}")
                .build(),
            nonterminal_records: maintenance_meter
                .u64_gauge("ironrag.nonterminal_records")
                .with_description("Non-terminal records sampled by table, state and age bucket")
                .with_unit("{record}")
                .build(),
            graph_extraction_cache: graph_meter
                .u64_counter("ironrag.graph_extraction.cache")
                .with_description("Graph extraction semantic-cache lookup result")
                .with_unit("{lookup}")
                .build(),
            provider_calls: provider_meter
                .u64_counter("ironrag.provider.calls")
                .with_description("Tracked provider calls by kind, model and terminal status")
                .with_unit("{call}")
                .build(),
            provider_cost_usd: provider_meter
                .f64_counter("ironrag.provider.cost_usd")
                .with_description("Provider cost recorded by tracked calls, in USD")
                .with_unit("USD")
                .build(),
            provider_http_duration: provider_meter
                .f64_histogram("ironrag.provider.http_duration")
                .with_description("Wall-clock duration of one provider HTTP attempt")
                .with_unit("s")
                .with_boundaries(DURATION_SECONDS_HISTOGRAM_BUCKETS.to_vec())
                .build(),
            semantic_rerank_degradations: retrieval_meter
                .u64_counter("ironrag.semantic_rerank.degradations")
                .with_description(
                    "Optional active semantic rerank fell back to lexical order, by reason",
                )
                .with_unit("{degradation}")
                .build(),
            db_pool_connections: db_meter
                .u64_gauge("ironrag.db.pool.connections")
                .with_description("PostgreSQL pool connections by pool and state")
                .with_unit("{connection}")
                .build(),
            query_turns: query_meter
                .u64_counter("ironrag.query.turns")
                .with_description("Outermost query turns, including failed and canceled turns")
                .with_unit("{turn}")
                .build(),
            query_turn_duration: query_meter
                .f64_histogram("ironrag.query.turn_duration")
                .with_description("Outermost query wall time including admission, never child time")
                .with_unit("s")
                .with_boundaries(DURATION_SECONDS_HISTOGRAM_BUCKETS.to_vec())
                .build(),
            query_executions: query_meter
                .u64_counter("ironrag.query.executions")
                .with_description("Query executions split by turn/child, attempt and reuse")
                .with_unit("{execution}")
                .build(),
            query_execution_duration: query_meter
                .f64_histogram("ironrag.query.execution_duration")
                .with_description(
                    "Inclusive execution wall time; parent and child are not additive",
                )
                .with_unit("s")
                .with_boundaries(DURATION_SECONDS_HISTOGRAM_BUCKETS.to_vec())
                .build(),
            query_stages: query_meter
                .u64_counter("ironrag.query.stages")
                .with_description("Query stage observations, including denied and canceled stages")
                .with_unit("{stage}")
                .build(),
            query_stage_duration: query_meter
                .f64_histogram("ironrag.query.stage_duration")
                .with_description(
                    "Inclusive stage intervals; SQL, stages and executions are not additive",
                )
                .with_unit("s")
                .with_boundaries(DURATION_SECONDS_HISTOGRAM_BUCKETS.to_vec())
                .build(),
            issue_reports: reporting
                .u64_counter("ironrag.issue_reports")
                .with_description("Terminal outcome of an eligible issue report")
                .with_unit("{report}")
                .build(),
        }
    }

    fn record_issue_report_outcome(&self, outcome: IssueReportOutcome) {
        self.issue_reports.add(1, &[KeyValue::new("outcome", outcome.as_str())]);
    }

    fn record_ingest_attempt(
        &self,
        job_kind: &str,
        outcome: IngestOutcome,
        failure_code: Option<&str>,
        duration_seconds: f64,
    ) {
        let job_kind = normalize_job_kind(job_kind);
        let outcome = outcome.as_str();
        self.ingest_attempts.add(
            1,
            &[
                KeyValue::new("job_kind", job_kind),
                KeyValue::new("outcome", outcome),
                KeyValue::new("failure_code", failure_code_label(failure_code)),
            ],
        );
        self.ingest_attempt_duration.record(
            duration_seconds.max(0.0),
            &[KeyValue::new("job_kind", job_kind), KeyValue::new("outcome", outcome)],
        );
    }

    fn record_ingest_attempt_outcome(
        &self,
        job_kind: &str,
        outcome: IngestOutcome,
        failure_code: Option<&str>,
    ) {
        self.ingest_attempts.add(
            1,
            &[
                KeyValue::new("job_kind", normalize_job_kind(job_kind)),
                KeyValue::new("outcome", outcome.as_str()),
                KeyValue::new("failure_code", failure_code_label(failure_code)),
            ],
        );
    }

    fn record_lease_recovery(&self, reaper: LeaseReaper, kind: LeaseRecoveryKind, count: u64) {
        if count == 0 {
            return;
        }
        self.ingest_lease_recoveries.add(
            count,
            &[KeyValue::new("reaper", reaper.as_str()), KeyValue::new("kind", kind.as_str())],
        );
    }

    fn record_reap_stale_leases(&self, reaped: u64) {
        if reaped == 0 {
            return;
        }
        self.reap_stale_leases.add(reaped, &[]);
    }

    fn record_reap_stale_query_executions(&self, reaped: u64) {
        if reaped == 0 {
            return;
        }
        self.reap_stale_query_executions.add(reaped, &[]);
    }

    fn record_nonterminal_records(
        &self,
        table: &str,
        state: &str,
        age_bucket: AgeBucket,
        count: u64,
    ) {
        self.nonterminal_records.record(
            count,
            &[
                KeyValue::new("table", sanitize_label(table)),
                KeyValue::new("state", sanitize_label(state)),
                KeyValue::new("age_bucket", age_bucket.as_str()),
            ],
        );
    }

    fn record_graph_extraction_cache(&self, result: GraphCacheResult) {
        self.graph_extraction_cache.add(1, &[KeyValue::new("result", result.as_str())]);
    }

    fn record_provider_call(&self, call_kind: &str, model: &str, status: ProviderCallStatus) {
        self.provider_calls.add(
            1,
            &[
                KeyValue::new("call_kind", sanitize_label(call_kind)),
                KeyValue::new("model", sanitize_label(model)),
                KeyValue::new("status", status.as_str()),
            ],
        );
    }

    fn record_provider_cost_usd(&self, call_kind: &str, model: &str, usd: f64) {
        if !usd.is_finite() || usd <= 0.0 {
            return;
        }
        self.provider_cost_usd.add(
            usd,
            &[
                KeyValue::new("call_kind", sanitize_label(call_kind)),
                KeyValue::new("model", sanitize_label(model)),
            ],
        );
    }

    fn record_semantic_rerank_degradation(&self, reason: &str) {
        self.semantic_rerank_degradations
            .add(1, &[KeyValue::new("reason", sanitize_label(reason))]);
    }

    fn record_provider_http_duration(
        &self,
        provider: &str,
        operation: &str,
        outcome: &str,
        seconds: f64,
    ) {
        if !seconds.is_finite() || seconds < 0.0 {
            return;
        }
        self.provider_http_duration.record(
            seconds,
            &[
                KeyValue::new("provider", sanitize_label(provider)),
                KeyValue::new("operation", sanitize_label(operation)),
                KeyValue::new("outcome", outcome.to_string()),
            ],
        );
    }

    fn record_db_pool_connections(&self, pool: &str, state: &str, count: u64) {
        self.db_pool_connections.record(
            count,
            &[KeyValue::new("pool", pool.to_string()), KeyValue::new("state", state.to_string())],
        );
    }

    fn record_ingest_queue_state(
        &self,
        job_kind: &str,
        queue_state: &str,
        pending: u64,
        oldest_age_seconds: f64,
    ) {
        let attributes = [
            KeyValue::new("job_kind", normalize_job_kind(job_kind)),
            KeyValue::new("queue_state", normalize_ingest_queue_state(queue_state)),
        ];
        self.ingest_queue_pending.record(pending, &attributes);
        let age = if oldest_age_seconds.is_finite() && oldest_age_seconds >= 0.0 {
            oldest_age_seconds
        } else {
            0.0
        };
        self.ingest_queue_oldest_age.record(age, &attributes);
    }

    fn record_ingest_stage(&self, stage: &str, state: &str, elapsed_ms: Option<i64>) {
        let attributes = [
            KeyValue::new("stage", normalize_ingest_stage(stage)),
            KeyValue::new("state", normalize_ingest_stage_state(state)),
        ];
        self.ingest_stages.add(1, &attributes);
        if let Some(ms) = elapsed_ms.filter(|value| *value >= 0) {
            self.ingest_stage_duration.record(ms as f64 / 1_000.0, &attributes);
        }
    }

    fn record_query_execution(
        &self,
        context: QueryMetricContext,
        outcome: &'static str,
        replayed: bool,
        duration_seconds: f64,
    ) {
        let mut attributes = context.attributes();
        attributes.push(KeyValue::new("outcome", query_outcome_label(outcome)));
        attributes.push(KeyValue::new("reuse", if replayed { "result_cache" } else { "none" }));
        self.query_executions.add(1, &attributes);
        if !context.child {
            self.query_turns.add(1, &attributes);
        }
        if duration_seconds.is_finite() && duration_seconds >= 0.0 {
            self.query_execution_duration.record(duration_seconds, &attributes);
            if !context.child {
                self.query_turn_duration.record(duration_seconds, &attributes);
            }
        }
    }

    fn record_query_stage(
        &self,
        context: QueryMetricContext,
        stage: &'static str,
        outcome: &'static str,
        duration_seconds: Option<f64>,
    ) {
        let mut attributes = context.attributes();
        attributes.push(KeyValue::new("stage", query_stage_label(stage)));
        attributes.push(KeyValue::new("outcome", query_outcome_label(outcome)));
        self.query_stages.add(1, &attributes);
        if let Some(seconds) = duration_seconds.filter(|value| value.is_finite() && *value >= 0.0) {
            self.query_stage_duration.record(seconds, &attributes);
        }
    }
}

fn query_outcome_label(outcome: &str) -> &'static str {
    match outcome {
        "completed" => "completed",
        "returned" => "returned",
        "not_dispatched" => "not_dispatched",
        "failed" => "failed",
        "cancelled" => "cancelled",
        "admitted" => "admitted",
        "queue_full" => "queue_full",
        "timeout" => "timeout",
        "closed" => "closed",
        "denied" => "denied",
        _ => "other",
    }
}

fn query_stage_label(stage: &str) -> &'static str {
    match stage {
        "admission" => "admission",
        "accept" => "accept",
        "retrieve" => "retrieve",
        "compile" => "compile",
        "plan" => "plan",
        "rerank" => "rerank",
        "recovery" => "recovery",
        "answer" => "answer",
        "model_generate" => "model_generate",
        "model_verify" => "model_verify",
        "model_compile" => "model_compile",
        "verify" => "verify",
        "assembling_context" => "assembling_context",
        "extract_graph" => "extract_graph",
        "structured_preparation" => "structured_preparation",
        "technical_fact_extraction" => "technical_fact_extraction",
        "persist" => "persist",
        "sql" => "sql",
        "cache_wait" => "cache_wait",
        "mcp_call" => "mcp_call",
        _ => "other",
    }
}

static METRICS: Mutex<Option<Arc<Metrics>>> = Mutex::new(None);

fn metrics() -> Arc<Metrics> {
    let mut guard = METRICS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(metrics) = guard.as_ref() {
        return Arc::clone(metrics);
    }
    let metrics = Arc::new(Metrics::new(&Meters::global()));
    *guard = Some(Arc::clone(&metrics));
    metrics
}

/// Drops instruments cached before the OTLP meter provider was installed.
///
/// `AppState` construction records startup metrics before
/// `install_otlp_providers` publishes the global provider. Those instruments
/// are bound to the no-op global meter and never export. Resetting the cache
/// after the provider is installed makes the next record call build the
/// instruments from the real provider.
pub(crate) fn reset_after_meter_provider_install() {
    let mut guard = METRICS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = None;
}

pub(crate) fn record_issue_report_outcome(outcome: IssueReportOutcome) {
    metrics().record_issue_report_outcome(outcome);
}

/// Records one terminal ingest attempt and its duration in seconds.
pub fn record_ingest_attempt(
    job_kind: &str,
    outcome: IngestOutcome,
    failure_code: Option<&str>,
    duration_seconds: f64,
) {
    metrics().record_ingest_attempt(job_kind, outcome, failure_code, duration_seconds);
}

/// Records one terminal ingest attempt when its start time is not in scope.
///
/// Used by failure finalizers that finalize directly in the repository without
/// loading the attempt row; [`record_ingest_attempt`] is preferred when the
/// duration is available.
pub fn record_ingest_attempt_outcome(
    job_kind: &str,
    outcome: IngestOutcome,
    failure_code: Option<&str>,
) {
    metrics().record_ingest_attempt_outcome(job_kind, outcome, failure_code);
}

/// Records how many stale ingest leases one reaper recovered, split by kind.
pub fn record_lease_recovery(reaper: LeaseReaper, kind: LeaseRecoveryKind, count: u64) {
    metrics().record_lease_recovery(reaper, kind, count);
}

/// Records how many stale maintenance job leases the scheduler reaped.
pub fn record_reap_stale_leases(reaped: u64) {
    metrics().record_reap_stale_leases(reaped);
}

/// Records how many stale query executions the scheduler canceled.
pub fn record_reap_stale_query_executions(reaped: u64) {
    metrics().record_reap_stale_query_executions(reaped);
}

/// Records the current count of non-terminal records for one table/state/bucket.
pub fn record_nonterminal_records(table: &str, state: &str, age_bucket: AgeBucket, count: u64) {
    metrics().record_nonterminal_records(table, state, age_bucket, count);
}

/// Records the pending job count and oldest job age (seconds) for one bounded
/// `(job_kind, queue_state)` pair in the ingest queue.
pub fn record_ingest_queue_state(
    job_kind: &str,
    queue_state: &str,
    pending: u64,
    oldest_age_seconds: f64,
) {
    metrics().record_ingest_queue_state(job_kind, queue_state, pending, oldest_age_seconds);
}

/// Records one ingest pipeline stage event and, when `elapsed_ms` is present
/// and non-negative, its duration in seconds.
pub fn record_ingest_stage(stage: &str, state: &str, elapsed_ms: Option<i64>) {
    metrics().record_ingest_stage(stage, state, elapsed_ms);
}

/// Records one graph-extraction semantic-cache lookup result.
pub fn record_graph_extraction_cache(result: GraphCacheResult) {
    metrics().record_graph_extraction_cache(result);
}

/// Records one tracked provider call.
pub fn record_provider_call(call_kind: &str, model: &str, status: ProviderCallStatus) {
    metrics().record_provider_call(call_kind, model, status);
}

/// Records provider cost in USD for one tracked call.
pub fn record_provider_cost_usd(call_kind: &str, model: &str, usd: f64) {
    metrics().record_provider_cost_usd(call_kind, model, usd);
}

/// Records one fallback of the optional active semantic rerank, by bounded
/// reason. A permanently degraded binding is visible as a growing series even
/// when no single log line is inspected.
pub fn record_semantic_rerank_degradation(reason: &str) {
    metrics().record_semantic_rerank_degradation(reason);
}

/// Records one provider HTTP attempt. `provider` and `operation` are the
/// bounded integration identity; `outcome` is `ok` or `error`.
pub fn record_provider_http_duration(provider: &str, operation: &str, outcome: &str, seconds: f64) {
    metrics().record_provider_http_duration(provider, operation, outcome, seconds);
}

/// Records the current PostgreSQL pool connection count for one bounded
/// `(pool, state)` pair. `state` is `active`, `idle` or `max`.
pub fn record_db_pool_connections(pool: &str, state: &str, count: u64) {
    metrics().record_db_pool_connections(pool, state, count);
}

pub(crate) fn record_query_execution(
    context: QueryMetricContext,
    outcome: &'static str,
    replayed: bool,
    duration_seconds: f64,
) {
    metrics().record_query_execution(context, outcome, replayed, duration_seconds);
}

pub(crate) fn record_query_stage(
    context: QueryMetricContext,
    stage: &'static str,
    outcome: &'static str,
    duration_seconds: Option<f64>,
) {
    metrics().record_query_stage(context, stage, outcome, duration_seconds);
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry::Value;
    use opentelemetry::metrics::MeterProvider as _;
    use opentelemetry_sdk::metrics::data::{AggregatedMetrics, Metric, MetricData};
    use opentelemetry_sdk::metrics::{InMemoryMetricExporter, PeriodicReader, SdkMeterProvider};

    /// Flattened data point: instrument name, attributes and numeric value.
    struct Point {
        name: String,
        attributes: Vec<(String, String)>,
        value: f64,
    }

    fn kv_pair(kv: &KeyValue) -> (String, String) {
        let value = match &kv.value {
            Value::String(value) => value.as_str().to_string(),
            other => format!("{other:?}"),
        };
        (kv.key.as_str().to_string(), value)
    }

    fn collect(provider: &SdkMeterProvider, exporter: &InMemoryMetricExporter) -> Vec<Point> {
        provider.force_flush().unwrap();
        let finished = exporter.get_finished_metrics().unwrap();
        let mut points = Vec::new();
        for resource in &finished {
            for scope in resource.scope_metrics() {
                for metric in scope.metrics() {
                    append_metric_points(metric, &mut points);
                }
            }
        }
        points
    }

    fn append_metric_points(metric: &Metric, points: &mut Vec<Point>) {
        match metric.data() {
            AggregatedMetrics::U64(MetricData::Sum(sum)) => {
                push_points(metric, sum.data_points(), points, |point| {
                    (point.attributes().map(kv_pair).collect(), point.value() as f64)
                });
            }
            AggregatedMetrics::F64(MetricData::Sum(sum)) => {
                push_points(metric, sum.data_points(), points, |point| {
                    (point.attributes().map(kv_pair).collect(), point.value())
                });
            }
            AggregatedMetrics::F64(MetricData::Histogram(histogram)) => {
                push_points(metric, histogram.data_points(), points, |point| {
                    (point.attributes().map(kv_pair).collect(), point.count() as f64)
                });
            }
            AggregatedMetrics::U64(MetricData::Gauge(gauge)) => {
                push_points(metric, gauge.data_points(), points, |point| {
                    (point.attributes().map(kv_pair).collect(), point.value() as f64)
                });
            }
            AggregatedMetrics::F64(MetricData::Gauge(gauge)) => {
                push_points(metric, gauge.data_points(), points, |point| {
                    (point.attributes().map(kv_pair).collect(), point.value())
                });
            }
            _ => {}
        }
    }

    fn push_points<'a, T: 'a>(
        metric: &Metric,
        data_points: impl Iterator<Item = &'a T>,
        points: &mut Vec<Point>,
        project: impl Fn(&T) -> (Vec<(String, String)>, f64),
    ) {
        for point in data_points {
            let (attributes, value) = project(point);
            points.push(Point { name: metric.name().to_string(), attributes, value });
        }
    }

    fn test_fixture() -> (SdkMeterProvider, InMemoryMetricExporter, Metrics) {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_reader(PeriodicReader::builder(exporter.clone()).build())
            .build();
        let meter = provider.meter("ironrag.metrics.test");
        let metrics = Metrics::new(&Meters::from_meter(&meter));
        (provider, exporter, metrics)
    }

    fn find<'a>(points: &'a [Point], name: &str, key: &str, value: &str) -> &'a Point {
        points
            .iter()
            .find(|point| {
                point.name == name && point.attributes.iter().any(|(k, v)| k == key && v == value)
            })
            .unwrap_or_else(|| panic!("no {name} data point with {key}={value}"))
    }

    #[test]
    fn issue_reports_export_only_the_terminal_outcome_label() {
        let (provider, exporter, metrics) = test_fixture();
        metrics.record_issue_report_outcome(IssueReportOutcome::Receiver2xx);
        metrics.record_issue_report_outcome(IssueReportOutcome::QueueFull);
        metrics.record_issue_report_outcome(IssueReportOutcome::QueueFull);
        let points = collect(&provider, &exporter);
        let accepted = find(&points, "ironrag.issue_reports", "outcome", "receiver_2xx");
        let dropped = find(&points, "ironrag.issue_reports", "outcome", "queue_full");
        assert_eq!(accepted.value, 1.0);
        assert_eq!(dropped.value, 2.0);
        assert_eq!(accepted.attributes, [("outcome".to_string(), "receiver_2xx".to_string())]);
        assert_eq!(dropped.attributes, [("outcome".to_string(), "queue_full".to_string())]);
    }

    #[test]
    fn ingest_attempt_counter_separates_outcome_and_failure_code() {
        let (provider, exporter, metrics) = test_fixture();
        metrics.record_ingest_attempt(
            "content_mutation",
            IngestOutcome::Failed,
            Some("canonical_pipeline_failed"),
            2.5,
        );
        let points = collect(&provider, &exporter);
        let point = find(&points, "ironrag.ingest.attempts", "outcome", "failed");
        assert_eq!(point.value, 1.0);
        assert_eq!(
            point.attributes.iter().find(|(k, _)| k == "job_kind").map(|(_, v)| v.as_str()),
            Some("content_mutation")
        );
        assert_eq!(
            point.attributes.iter().find(|(k, _)| k == "failure_code").map(|(_, v)| v.as_str()),
            Some("canonical_pipeline_failed")
        );
    }

    #[test]
    fn ingest_attempt_duration_is_recorded_as_seconds() {
        let (provider, exporter, metrics) = test_fixture();
        metrics.record_ingest_attempt("graph_refresh", IngestOutcome::Succeeded, None, 3.0);
        let points = collect(&provider, &exporter);
        let point = find(&points, "ironrag.ingest.attempt_duration", "outcome", "succeeded");
        assert_eq!(point.value, 1.0, "one histogram observation");
        assert_eq!(
            point.attributes.iter().find(|(k, _)| k == "job_kind").map(|(_, v)| v.as_str()),
            Some("graph_refresh")
        );
    }

    #[test]
    fn lease_recoveries_split_reaper_and_kind() {
        let (provider, exporter, metrics) = test_fixture();
        metrics.record_lease_recovery(LeaseReaper::External, LeaseRecoveryKind::OrphanedAttempt, 2);
        metrics.record_lease_recovery(LeaseReaper::Tokio, LeaseRecoveryKind::Requeued, 1);
        let points = collect(&provider, &exporter);
        assert_eq!(
            find(&points, "ironrag.ingest.lease_recoveries", "reaper", "external").value,
            2.0
        );
        assert_eq!(find(&points, "ironrag.ingest.lease_recoveries", "kind", "requeued").value, 1.0);
        assert_eq!(find(&points, "ironrag.ingest.lease_recoveries", "reaper", "tokio").value, 1.0);
    }

    #[test]
    fn reaper_counters_are_recorded() {
        let (provider, exporter, metrics) = test_fixture();
        metrics.record_reap_stale_leases(4);
        metrics.record_reap_stale_query_executions(3);
        let points = collect(&provider, &exporter);
        assert_eq!(
            points
                .iter()
                .find(|p| p.name == "ironrag.maintenance.reap_stale_leases")
                .map(|p| p.value),
            Some(4.0)
        );
        assert_eq!(
            points
                .iter()
                .find(|p| p.name == "ironrag.maintenance.reap_stale_query_executions")
                .map(|p| p.value),
            Some(3.0)
        );
    }

    #[test]
    fn nonterminal_gauge_carries_bounded_labels() {
        let (provider, exporter, metrics) = test_fixture();
        metrics.record_nonterminal_records("ingest_job", "queued", AgeBucket::AtLeast24Hours, 7);
        let points = collect(&provider, &exporter);
        let point = find(&points, "ironrag.nonterminal_records", "table", "ingest_job");
        assert_eq!(point.value, 7.0);
        assert_eq!(
            point.attributes.iter().find(|(k, _)| k == "age_bucket").map(|(_, v)| v.as_str()),
            Some(">=24h")
        );
    }

    #[test]
    fn graph_cache_counter_separates_hit_and_miss() {
        let (provider, exporter, metrics) = test_fixture();
        metrics.record_graph_extraction_cache(GraphCacheResult::Hit);
        metrics.record_graph_extraction_cache(GraphCacheResult::Miss);
        let points = collect(&provider, &exporter);
        assert_eq!(find(&points, "ironrag.graph_extraction.cache", "result", "hit").value, 1.0);
        assert_eq!(find(&points, "ironrag.graph_extraction.cache", "result", "miss").value, 1.0);
    }

    #[test]
    fn provider_calls_and_cost_carry_kind_and_model() {
        let (provider, exporter, metrics) = test_fixture();
        metrics.record_provider_call("extract_graph", "gpt-4o", ProviderCallStatus::RateLimited);
        metrics.record_provider_cost_usd("extract_graph", "gpt-4o", 0.25);
        let points = collect(&provider, &exporter);
        let call = find(&points, "ironrag.provider.calls", "status", "rate_limited");
        assert_eq!(call.value, 1.0);
        assert_eq!(
            call.attributes.iter().find(|(k, _)| k == "model").map(|(_, v)| v.as_str()),
            Some("gpt-4o")
        );
        let cost = find(&points, "ironrag.provider.cost_usd", "call_kind", "extract_graph");
        assert!((cost.value - 0.25).abs() < f64::EPSILON);
    }

    #[test]
    fn semantic_rerank_degradations_carry_a_bounded_reason() {
        let (provider, exporter, metrics) = test_fixture();
        metrics.record_semantic_rerank_degradation("missing_binding");
        metrics.record_semantic_rerank_degradation("provider_budget_exceeds_turn_wait");
        let points = collect(&provider, &exporter);
        assert_eq!(
            find(&points, "ironrag.semantic_rerank.degradations", "reason", "missing_binding")
                .value,
            1.0
        );
        assert_eq!(
            find(
                &points,
                "ironrag.semantic_rerank.degradations",
                "reason",
                "provider_budget_exceeds_turn_wait"
            )
            .value,
            1.0
        );
    }

    #[test]
    fn unknown_job_kind_is_bounded_to_other() {
        assert_eq!(normalize_job_kind("brand_new_kind"), "other");
        assert_eq!(normalize_job_kind("content_mutation"), "content_mutation");
    }

    #[test]
    fn provider_http_duration_carries_bounded_identity() {
        let (provider, exporter, metrics) = test_fixture();
        metrics.record_provider_http_duration("anthropic", "chat", "ok", 1.75);
        let points = collect(&provider, &exporter);
        let point = find(&points, "ironrag.provider.http_duration", "provider", "anthropic");
        assert_eq!(point.value, 1.0, "one histogram observation");
        assert_eq!(
            point.attributes.iter().find(|(k, _)| k == "operation").map(|(_, v)| v.as_str()),
            Some("chat")
        );
        assert_eq!(
            point.attributes.iter().find(|(k, _)| k == "outcome").map(|(_, v)| v.as_str()),
            Some("ok")
        );
    }

    #[test]
    fn provider_http_duration_ignores_invalid_seconds() {
        let (provider, exporter, metrics) = test_fixture();
        metrics.record_provider_http_duration("openai", "embeddings", "error", f64::NAN);
        metrics.record_provider_http_duration("openai", "embeddings", "error", -1.0);
        let points = collect(&provider, &exporter);
        assert!(
            points.iter().all(|point| point.name != "ironrag.provider.http_duration"),
            "invalid durations must not create an observation"
        );
    }

    #[test]
    fn db_pool_connections_carry_pool_and_state() {
        let (provider, exporter, metrics) = test_fixture();
        metrics.record_db_pool_connections("main", "active", 9);
        metrics.record_db_pool_connections("main", "max", 20);
        let points = collect(&provider, &exporter);
        assert_eq!(find(&points, "ironrag.db.pool.connections", "state", "active").value, 9.0);
        assert_eq!(find(&points, "ironrag.db.pool.connections", "state", "max").value, 20.0);
        assert_eq!(
            find(&points, "ironrag.db.pool.connections", "state", "active")
                .attributes
                .iter()
                .find(|(k, _)| k == "pool")
                .map(|(_, v)| v.as_str()),
            Some("main")
        );
    }

    #[test]
    fn query_turn_counts_outer_turn_once_and_keeps_children_separate() {
        let (provider, exporter, metrics) = test_fixture();
        let mut context = QueryMetricContext {
            surface: RuntimeSurfaceKind::Ui,
            execution_kind: QueryExecutionKind::Agent,
            child: false,
            follow_up: false,
        };
        metrics.record_query_execution(context, "completed", false, 2.5);
        context.execution_kind = QueryExecutionKind::Grounded;
        context.child = true;
        metrics.record_query_execution(context, "completed", false, 1.0);
        context.follow_up = true;
        metrics.record_query_execution(context, "completed", true, 0.1);
        let points = collect(&provider, &exporter);
        assert_eq!(find(&points, "ironrag.query.turns", "surface", "ui").value, 1.0);
        assert_eq!(
            find(&points, "ironrag.query.turn_duration", "surface", "ui").value,
            1.0,
            "one histogram observation"
        );
        assert_eq!(
            points.iter().filter(|point| point.name == "ironrag.query.executions").count(),
            3
        );
        let replay = find(&points, "ironrag.query.executions", "reuse", "result_cache");
        assert!(replay.attributes.contains(&("attempt".into(), "follow_up".into())));
        assert!(replay.attributes.contains(&("execution_scope".into(), "child".into())));
    }

    #[test]
    fn query_stage_missing_duration_is_not_a_zero_latency_sample() {
        let (provider, exporter, metrics) = test_fixture();
        let context = QueryMetricContext {
            surface: RuntimeSurfaceKind::Mcp,
            execution_kind: QueryExecutionKind::Grounded,
            child: false,
            follow_up: false,
        };
        metrics.record_query_stage(context, "retrieve", "denied", None);
        metrics.record_query_stage(context, "answer", "failed", Some(f64::NAN));
        metrics.record_query_stage(context, "private-stage-sentinel", "private-error", Some(-1.0));
        let points = collect(&provider, &exporter);
        assert!(points.iter().all(|point| point.name != "ironrag.query.stage_duration"));
        assert_eq!(find(&points, "ironrag.query.stages", "stage", "retrieve").value, 1.0);
        assert!(points.iter().flat_map(|point| &point.attributes).all(|(key, value)| {
            ["surface", "execution_kind", "execution_scope", "attempt", "stage", "outcome"]
                .contains(&key.as_str())
                && !value.contains("private")
        }));
    }

    #[test]
    fn query_model_intervals_preserve_return_and_cancellation_as_different_outcomes() {
        let (provider, exporter, metrics) = test_fixture();
        let context = QueryMetricContext {
            surface: RuntimeSurfaceKind::Mcp,
            execution_kind: QueryExecutionKind::Grounded,
            child: false,
            follow_up: true,
        };
        metrics.record_query_stage(context, "model_generate", "returned", Some(0.007));
        metrics.record_query_stage(context, "model_verify", "cancelled", Some(0.013));
        metrics.record_query_stage(context, "model_verify", "not_dispatched", None);
        let points = collect(&provider, &exporter);
        let generation = find(&points, "ironrag.query.stage_duration", "stage", "model_generate");
        let verification = find(&points, "ironrag.query.stage_duration", "stage", "model_verify");
        assert_eq!(generation.value, 1.0);
        assert_eq!(verification.value, 1.0);
        assert!(generation.attributes.contains(&("outcome".into(), "returned".into())));
        assert!(verification.attributes.contains(&("outcome".into(), "cancelled".into())));
        assert!(verification.attributes.contains(&("attempt".into(), "follow_up".into())));
        assert_eq!(find(&points, "ironrag.query.stages", "outcome", "not_dispatched").value, 1.0);
        assert!(
            points.iter().filter(|point| point.name == "ironrag.query.stage_duration").all(
                |point| !point.attributes.contains(&("outcome".into(), "not_dispatched".into()))
            )
        );
    }

    #[test]
    fn query_runtime_extraction_stages_remain_distinct_in_exported_metrics() {
        let (provider, exporter, metrics) = test_fixture();
        let context = QueryMetricContext {
            surface: RuntimeSurfaceKind::Mcp,
            execution_kind: QueryExecutionKind::Grounded,
            child: false,
            follow_up: false,
        };
        let stages = ["extract_graph", "structured_preparation", "technical_fact_extraction"];
        for stage in stages {
            metrics.record_query_stage(context, stage, "completed", Some(0.01));
        }
        metrics.record_query_stage(context, "private-stage-sentinel", "failed", None);
        let points = collect(&provider, &exporter);
        for stage in stages {
            assert_eq!(find(&points, "ironrag.query.stage_duration", "stage", stage).value, 1.0);
            assert_eq!(find(&points, "ironrag.query.stages", "stage", stage).value, 1.0);
        }
        assert_eq!(find(&points, "ironrag.query.stages", "stage", "other").value, 1.0);
        assert!(
            !points
                .iter()
                .flat_map(|point| &point.attributes)
                .any(|(_, value)| value.contains("private"))
        );
    }

    #[test]
    fn sanitize_label_replaces_unbounded_characters() {
        assert_eq!(sanitize_label("a b\tc"), "a_b_c");
        assert_eq!(sanitize_label(""), "unknown");
    }

    #[test]
    fn ingest_queue_and_stage_metrics_export_bounded_labels() {
        let (provider, exporter, metrics) = test_fixture();
        metrics.record_ingest_queue_state("content_mutation", "queued", 14, 912.5);
        metrics.record_ingest_queue_state("unknown-kind", "weird-state", 1, f64::NAN);
        metrics.record_ingest_stage("extract_graph", "completed", Some(2500));
        metrics.record_ingest_stage("unbounded-stage", "started", None);

        let points = collect(&provider, &exporter);
        assert_eq!(
            find(&points, "ironrag.ingest.queue.pending", "job_kind", "content_mutation").value,
            14.0
        );
        assert_eq!(
            find(&points, "ironrag.ingest.queue.oldest_age", "job_kind", "content_mutation").value,
            912.5
        );
        assert_eq!(
            find(&points, "ironrag.ingest.queue.oldest_age", "job_kind", "other").value,
            0.0
        );
        assert_eq!(find(&points, "ironrag.ingest.stages", "stage", "extract_graph").value, 1.0);
        assert_eq!(
            find(&points, "ironrag.ingest.stage_duration", "stage", "extract_graph").value,
            1.0
        );
        assert_eq!(find(&points, "ironrag.ingest.stages", "stage", "other").value, 1.0);
        assert!(
            !points
                .iter()
                .flat_map(|point| &point.attributes)
                .any(|(_, value)| value.contains("unbounded") || value.contains("unknown-kind"))
        );
    }

    #[test]
    fn duration_histograms_use_explicit_second_scale_boundaries() {
        let (provider, exporter, metrics) = test_fixture();
        let context = QueryMetricContext {
            surface: RuntimeSurfaceKind::Mcp,
            execution_kind: QueryExecutionKind::Grounded,
            child: false,
            follow_up: false,
        };
        metrics.record_query_execution(context, "completed", false, 0.35);
        metrics.record_query_stage(context, "retrieve", "completed", Some(0.12));
        metrics.record_provider_http_duration("openai", "chat", "ok", 0.4);
        metrics.record_ingest_attempt("content_mutation", IngestOutcome::Succeeded, None, 1.5);
        metrics.record_ingest_stage("extract_graph", "completed", Some(250));

        provider.force_flush().unwrap();
        let finished = exporter.get_finished_metrics().unwrap();
        let mut seen = std::collections::HashMap::<String, Vec<f64>>::new();
        for resource in &finished {
            for scope in resource.scope_metrics() {
                for metric in scope.metrics() {
                    if let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = metric.data()
                        && let Some(point) = histogram.data_points().next()
                    {
                        seen.insert(metric.name().to_string(), point.bounds().collect());
                    }
                }
            }
        }
        for name in [
            "ironrag.query.turn_duration",
            "ironrag.query.execution_duration",
            "ironrag.query.stage_duration",
            "ironrag.provider.http_duration",
        ] {
            assert_eq!(
                seen.get(name).map(Vec::as_slice),
                Some(DURATION_SECONDS_HISTOGRAM_BUCKETS),
                "histogram {name} must export explicit second-scale bucket boundaries",
            );
        }
        for name in ["ironrag.ingest.attempt_duration", "ironrag.ingest.stage_duration"] {
            assert_eq!(
                seen.get(name).map(Vec::as_slice),
                Some(INGEST_DURATION_SECONDS_HISTOGRAM_BUCKETS),
                "histogram {name} must export explicit ingest second-scale bucket boundaries",
            );
        }
    }
}
