# Vector lifecycle observability

The worker samples a global, read-only inventory at startup and every 30 minutes.
The total budget is 120 seconds, with a 30-second SQL statement timeout. A
failed observation leaves the previous success timestamp unchanged. The
inventory reports vector state; durable maintenance leases report GC completion.

Lifecycle instruments use the `ironrag.maintenance` meter and require OTLP
metrics export. They are separate from HTTP `/metrics`. Before interpreting a
missing series, check the worker, scheduler and export path. Do not put
credentials, contents, raw identifiers or error text in metric labels.

| Metric prefix `ironrag.maintenance.vector_lifecycle.` | Meaning |
| --- | --- |
| `inventory.vector_rows` | Chunk-vector count by shard and lifecycle category |
| `inventory.logical_embedding_value_bytes` | Logical embedding value bytes by shard and category |
| `inventory.physical_shard_bytes` | Shared physical relation footprint by shard |
| `inventory.last_success_unix_seconds` | Last successful global inventory |
| `gc.runs`, `gc.candidate_documents`, `gc.deleted_vectors`, `gc.skipped_runs`, `gc.errors`, `gc.duration_seconds` | Aggregate GC activity and outcomes |
| `gc.backlog_vectors`, `gc.backlog_oldest_age_seconds`, `gc.last_success_unix_seconds` | Global reclaimable backlog and latest durable completion |

A shard is `(ironrag.vector.kind, ironrag.vector.dimensions)`. Chunk categories
are `currentReadable`, `protectedActiveIngest`, `supersededReadableHistory` and
`inconsistentOrOrphan`; they do not classify entity vectors. No metric has a
library ID label. Use operator SQL and logs for a library drill-down.

Physical relations and indexes are shared: sum physical bytes once per shard,
not per library, and do not add them to logical embedding bytes. Calculate a
superseded share using vector counts in the same shard, not physical bytes.
An orphan is not necessarily reclaimable.

GC last-success is the newest completion of any library, not proof that every
library is drained. No completion leaves the series unset; an empty backlog
sets its age to zero. Evaluate backlog age only when `backlog_vectors > 0`.
`skipped_runs` with `skip.reason="active_ingest"` or `"library_busy"` is a
skip, not a deletion failure. Use the bounded `error.code` to group GC errors.

For triage, check inventory freshness and backlog, distinguish export failure
from maintenance failure, then inspect the durable run and correlated logs or
trace. For `inconsistentOrOrphan`, use the read-only inventory procedure before
planning repair. Do not manually delete vector rows, relations or indexes in
response to an alert. Alert definitions and thresholds are owned by the Grafana
repository; verify they are provisioned before relying on them.
