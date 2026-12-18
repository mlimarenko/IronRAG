# IronRAG SLOs and alerts

Scrape `/metrics` from the API. The bundled `frontend` nginx returns `404`
for that path. Configure [OTLP export](./OBSERVABILITY.md) for ingestion,
provider and PostgreSQL pool metrics.

| Objective | Indicator | Target | Window |
| --- | --- | --- | --- |
| Availability | non-5xx share of `axum_http_requests_total` | 99.5% | 30 days |
| HTTP latency | p95 `axum_http_requests_duration_seconds` | <= 1 s | 30 days |
| Ingest success | `outcome="succeeded"` share of `ironrag.ingest.attempts` | 99% | 7 days |
| Provider latency | p95 `ironrag.provider.http_duration` | <= 30 s | 30 days |

Provider latency ends at the response headers, before reading the body.
Measure [time to the assistant's answer](./OBSERVABILITY.md#query-intervals)
separately. These targets apply to the service, not individual libraries.

## Grafana alerts

These are example Grafana rules. Check the conditions and windows in your deployment.

| UID | Configured condition |
| --- | --- |
| `ironrag_slo_availability_burn` | 5xx share above 0.5% in both 24h and 7d for 1h |
| `ironrag_slo_latency_p95` | HTTP p95 above 1 s over 5m for 10m |
| `ironrag_ingest_failure_slo` | failed share of succeeded, failed and canceled attempts above 1% over 30m for 15m |
| `ironrag_db_pool_saturation` | active/max above 90% for 10m |
| `ironrag_provider_http_latency_p95` | provider/operation p95 above 30 s over 5m for 10m |
| `ironrag_query_retrieve_failed` | Increase in the API's `ironrag.query.stages` with `stage="retrieve"` and `outcome="failed"` on `ui` or `mcp` over 5m |
| `ironrag_error_fingerprints` | More than three `ERROR` records with `event="error"` and the same `error.fingerprint` over 5m for 10m. Counts API and worker records, not `error.occurrences` |

Cancellation lowers the ingest success rate but does not count as a failure.
With `noDataState: OK`, missing metrics do not trigger an alert.

Only the worker scheduler reports `ironrag.db.pool.connections`. Compare
`state="active"` with `state="max"` for the same `pool`: `main`, `heartbeat`
or `scheduler`. API-only deployments do not report this metric.
