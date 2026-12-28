# Trace a request through logs and metrics

The API and worker write text to stdout; the connector writes JSON.
For OTLP export, set `IRONRAG_OTEL_ENABLED=true` and `OTEL_EXPORTER_OTLP_ENDPOINT`.
For logs, also set `OTEL_LOGS_EXPORTER=otlp`. See [SLOs](SLO.md) and
[vector metrics](VECTOR-LIFECYCLE-OBSERVABILITY.md).

## Correlation

Filter OTLP by `service.name` (`ironrag-api` or `ironrag-worker`), deployment
and instance. The backend image compiles the shared library before applying
`APP_VERSION` to all five executables. A new label can reuse the library but
must rebuild the executables. Setting `APP_VERSION` at runtime has no effect.
Compare `service.version`, `/v1/version` and `ironrag-cli version` with the
release manifest. For an unidentified local build, check `ironrag.build.identity`.

- **HTTP.** Look up the `request_id` from the `x-request-id` response header.
  Use `x-trace-id` to find the trace when available. The access log records
  the route and status, not the error body. If a document lookup by external
  key finds no match, the server returns `404` and logs it at `DEBUG`.
- **MCP.** Find `mcp.tools.call` in the audit log by the same `request_id`.
  Check the tool name and outcome (`succeeded` or `failed`). HTTP 200 on
  `POST /v1/mcp` does not prove [the call succeeded](MCP.md#check-the-result).
- **Ingestion.** Worker `ingest.job` spans identify the attempt and, when
  available, the run.

## Why a YouTrack update was deferred

Check the connector's [sweep report](../../connectors/README.md#check-a-sweep)
at `GET /sync/status`. Match `last_report.started_at` to the sweep. Restarting
the connector clears the report. Equal `items_completed` and `items_seen`
do not prove all changes were published. With `deferred > 0`, `slo_met` is
false even if `errors` is zero.

In the logs, find the sweep by `run_id` and the issue or article by `item_id`.
Use `request_id` to follow one attempt.

| Event | What to check |
| --- | --- |
| `orchestrator.fetch_recheck` | The source changed during the read. The connector checks it once more before writing. For a successful replacement, look for `sync.item.replaced` with `deferred: false`. |
| `orchestrator.fetch_deferred` | Check `reason`. The connector did not write a revision or advance the cursor. |
| `orchestrator.dependents_deferred` | Check `action` and `detail` on the primary document. This event can occur even without attachments. |
| `sync.item.skipped_duplicate_content` | A create request hit `on_duplicate_content: skip`. For YouTrack, the connector checks the exact external key and defers the write. With `fail`, look for `sync.item_error` instead. |
| `sync.item_error` | This counts as an error, not a deferral. For `upstream_status: 503` with `problem_code: database_contention`, find `upstream_request_id` in the API logs. The connector does not immediately retry IronRAG 5xx responses. Check the next sweep. |

Do not add the counters. A `skipped_changed` outcome can count toward both
`skipped` and `deferred`. A `sync.item.source_absent` event with
`exclusion: "limited_visibility"` counts toward both `skipped_empty` and
`skipped_limited_visibility`. It does not mean the source text was empty.
If access is lost, [visibility rules](../../connectors/ARCHITECTURE.md#fetch-outcomes)
may require deleting the copy rather than deferring it.

## Query intervals

Group requests by these labels before comparing latency. A nested call
inherits its parent's `surface`.

| What you are measuring | `surface` | `execution_kind` | `execution_scope` |
| --- | --- | --- | --- |
| Web assistant turn | `ui` | `agent` | `turn` |
| `grounded_answer` inside that turn | `ui` | `grounded` | `child` |
| Direct MCP `grounded_answer` call | `mcp` | `grounded` | `turn` |

- `ironrag.query.turns` and `ironrag.query.turn_duration` cover outer turns,
  including admission, failures, cancellations and cached results.
  `ironrag.query.executions` and `ironrag.query.execution_duration` also
  count child executions. Separate `outcome`, `attempt` (`primary` or
  `follow_up`) and `reuse` (`none` or `result_cache`).
- `ironrag.query.stages` and `ironrag.query.stage_duration` break down the
  work. `stage=mcp_call` measures `grounded_answer` after request validation.
  `model_compile` measures query compilation. Durations in seconds already
  include nested work. Do not add SQL or child execution time to the parent.
- `model_generate` and `model_verify` include retries and reading the provider
  response. `returned` can still mean an error. Without a new dispatch, only
  the `outcome=not_dispatched` counter increases. Use
  [billing records](./BILLING-COSTS.md#cost-of-an-assistant-turn), not stage counts,
  to calculate costs.

In the browser, time the interval from submit to the visible final answer.
For an agent, record when it received the evidence and when it delivered the
final answer. Report these separately from server timings. Include sample
size, errors and timeouts alongside percentiles.

## Errors and redaction

Structured errors use `event="error"`, `error.type`, `error.message`,
`error.fingerprint`, `error.stack` and `error.occurrences`. The fingerprint is
16 lowercase hex characters derived from the fault class and normalized,
redacted message. A fingerprint is suppressed for 60 seconds after emission;
the next record includes the suppressed count. At most 1024 fingerprints are
tracked. Panics use `event="panic"` and are not deduplicated.

The redactor masks known credential and email patterns in messages, stacks
and connector string values. Check logs for secrets and user data before
sharing. Redacted values are truncated after 4,096 characters and error
messages after 512, with a truncation marker.

`ironrag.issue_reports` counts terminal outcomes of eligible issue reports.
`receiver_2xx` means an HTTP response, not confirmed issue storage; a report lost
while queued has no terminal outcome.

For a [Grafana alert](./SLO.md#grafana-alerts), find `error.fingerprint` in
the API and worker logs. Check `request_id`, version and time of the first error.

## Browser telemetry

Browser telemetry is enabled by default when an OTLP endpoint is configured. To
disable it for a deployment, set `IRONRAG_TELEMETRY_ENABLED=false`.
