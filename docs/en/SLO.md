# IronRAG SLOs and alerts

The targets below describe operating objectives, not a guarantee of availability.
Alert configuration is owned by `piping-space/infrastructure/grafana` in
`grafana/provisioning/alerting/ironrag-rules.yml`; the incident runbook is
[IRG-A-16](https://youtrack.piping.space/articles/IRG-A-16). Configuration in
that repository is not proof that a particular deployment has provisioned it.

| Objective | Indicator | Target | Window |
| --- | --- | --- | --- |
| Availability | non-5xx share of `axum_http_requests_total` | 99.5% | 30 days |
| HTTP latency | p95 `axum_http_requests_duration_seconds` | <= 1 s | 30 days |
| Ingest success | `outcome="succeeded"` share of terminal attempts | 99% | 7 days |
| Provider latency | p95 `ironrag.provider.http_duration` | <= 30 s | 30 days |

The configured alerts are not all direct evaluations of these windows:

| UID | Configured condition |
| --- | --- |
| `ironrag_slo_availability_burn` | 5xx share above 0.5% in both 24h and 7d for 1h |
| `ironrag_slo_latency_p95` | HTTP p95 above 1 s over 5m for 10m |
| `ironrag_ingest_failure_slo` | failed share of succeeded, failed and canceled attempts above 1% over 30m for 15m |
| `ironrag_db_pool_saturation` | active/max above 90% for 10m |
| `ironrag_provider_http_latency_p95` | provider/operation p95 above 30 s over 5m for 10m |

The ingest alert measures failures, not the complement of the success SLI when
attempts are canceled. These rules use `noDataState: OK`; missing series are not
proof of success. Inspect the rule file for other alerts and their conditions.

HTTP request metrics come from the `/metrics` handler; application instruments
such as provider latency and pool connections require OTLP metrics export.
Provider latency measures one HTTP attempt through response headers, not body
streaming. Pool samples are emitted by the worker maintenance scheduler, so an
API-only deployment does not provide them. Library and tenant identifiers are
not metric labels; there is no per-library or per-tenant SLO here.
