# Monitor vector storage and cleanup

The worker checks all vector shards at startup and every 30 minutes. This
read-only check has a 120-second limit and a 30-second timeout per SQL
statement. A failed check leaves the last successful check time unchanged.

Lifecycle instruments use the `ironrag.maintenance` meter and require OTLP
metrics export. They are separate from HTTP `/metrics`. Before interpreting a
missing series, check the worker, scheduler and export path. Do not put
credentials, contents, raw identifiers or error text in metric labels.

| Metric prefix `ironrag.maintenance.vector_lifecycle.` | Meaning |
| --- | --- |
| `inventory.vector_rows` | Chunk-vector count by shard and lifecycle category |
| `inventory.logical_embedding_value_bytes` | Logical embedding value bytes by shard and category |
| `inventory.physical_shard_bytes` | Disk space used by each shard |
| `inventory.last_success_unix_seconds` | Last successful global inventory |
| `gc.runs`, `gc.candidate_documents`, `gc.deleted_vectors`, `gc.skipped_runs`, `gc.errors`, `gc.duration_seconds` | Aggregate GC activity and outcomes |
| `gc.backlog_vectors`, `gc.backlog_oldest_age_seconds`, `gc.last_success_unix_seconds` | Vectors awaiting deletion, age of the oldest and time of the last successful cleanup |

A shard is `(ironrag.vector.kind, ironrag.vector.dimensions)`. Chunk categories
are `currentReadable`, `protectedActiveIngest`, `supersededReadableHistory` and
`inconsistentOrOrphan`; they do not classify entity vectors. No metric has a
library ID label. Use SQL and logs to check a single library.

Physical relations and indexes are shared: sum physical bytes once per shard,
not per library, and do not add them to logical embedding bytes. Calculate a
superseded share using vector counts in the same shard, not physical bytes.
An orphan is not necessarily reclaimable.

For `gc.superseded-vectors`, `gc.last_success_unix_seconds` reports the latest
successful run across all libraries. After a restart, the scheduler reads
`last_success_at` from `maintenance_job_run`. The series may be absent until
the first success after an upgrade: older records cannot distinguish a skip
from a success. An empty backlog has age zero. Check age only when
`backlog_vectors > 0`.

In `gc.skipped_runs`, `skip.reason="active_ingest"` or `"library_busy"` means
the scheduler deferred the job. Check `ironrag-maintenance lease show --json`:
`next_due_at` is five minutes after `last_completed_at`. A skip preserves
`attempts`, `error_code`, `error_text` and `last_success_at`. Success clears
the count and error. Three failures without a success move the job to
`dead_letter`. Group errors by `error.code`.

For `inconsistentOrOrphan`, check the inventory, queue, job history and
[logs](./OBSERVABILITY.md) before planning repairs. Do not delete rows,
tables or indexes based on an alert alone. Check which rules and thresholds
from the Grafana repository are active in your installation.
