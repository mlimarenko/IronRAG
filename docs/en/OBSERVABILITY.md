# Logs and query observability

The API and worker write formatted text to stdout. Structured OTLP export
requires `IRONRAG_OTEL_ENABLED=true` and `OTEL_EXPORTER_OTLP_ENDPOINT`; logs
also require `OTEL_LOGS_EXPORTER=otlp`. The connector instead writes JSON
records to stdout. See [SLOs](SLO.md) and
[vector lifecycle observability](VECTOR-LIFECYCLE-OBSERVABILITY.md) for metrics
and alert interpretation.

## Correlation

OTLP resources identify `service.name` (`ironrag-api` or `ironrag-worker`),
deployment and instance. `service.version`, when available, is the baked
`APP_VERSION`; `ironrag.build.identity` distinguishes identified from
unidentified builds. The version is an opaque label, not proof of source SHA:
compare it with `/v1/version` and the publication receipt.

HTTP requests carry `request_id`, returned in `x-request-id`; when a trace ID
is available, `x-trace-id` supports correlation with it. Records in an active span carry trace and
span IDs. The access log records route and status, not the problem body. A
document lookup miss by external key remains a 404 and is logged at DEBUG.
Worker `ingest.job` spans identify the leased attempt and, when available, run.
Connector records include sweep `run_id` and item `request_id`; sweep failures
record a fingerprint and exception class, not the exception message or body.

## Query intervals

`ironrag.query.turns` and `ironrag.query.turn_duration` measure outer service
turns, including admission, failure, cancellation and result-cache replay.
`ironrag.query.executions` and `ironrag.query.execution_duration` also include
child executions. Their bounded labels distinguish surface, execution kind and
scope, attempt, outcome and reuse; `follow_up` can be a repair or retry, not
necessarily new provider work.

`ironrag.query.stages` and `ironrag.query.stage_duration` add a stage label.
Durations are inclusive seconds: do not add a child execution or SQL interval
to its parent to estimate wall time. A denied stage increments its counter
without a duration. `model_generate` and `model_verify` cover the gateway future
including retries and response consumption; `returned` can still mean an error.
A duration requires a newly admitted send; refusal before admission records
`not_dispatched` without duration. `model_compile` covers query compilation.
`mcp_call` covers the validated `grounded_answer` invocation through completion,
not time to first text. Browser observation is needed for user-visible timing.
Identifiers and content are not metric labels.

## Errors and redaction

Structured errors use `event="error"`, `error.type`, `error.message`,
`error.fingerprint`, `error.stack` and `error.occurrences`. The fingerprint is
16 lowercase hex characters derived from the fault class and normalized,
redacted message. A fingerprint is suppressed for 60 seconds after emission;
the next record includes the suppressed count. At most 1024 fingerprints are
tracked. Panics use `event="panic"` and are not deduplicated.

The redactor applies pattern-based scrubbing to error messages and stacks, and
to connector string values. It recognizes specified credential and email
patterns; it is not a guarantee that every secret or other business field is
removed. Scrubbed values are truncated after 4096 characters and error
messages after 512, with a truncation marker.

`ironrag.issue_reports` counts terminal outcomes of eligible issue reports.
`receiver_2xx` means an HTTP response, not confirmed issue storage; a report lost
while queued has no terminal outcome.

The Grafana repository configures `ironrag_error_fingerprints` in
`grafana/provisioning/alerting/ironrag-log-rules.yml`: it counts emitted error
records by fingerprint over five minutes, not `error.occurrences`, and fires
above three for ten minutes. Verify provisioning in the target deployment.
Runbook: <https://youtrack.piping.space/articles/OPS-A-28>.
