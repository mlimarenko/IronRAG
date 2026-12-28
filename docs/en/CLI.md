# IronRAG command line

The `backend` image includes `ironrag-cli` for administration and
`ironrag-maintenance` for database operations. In Compose:

```sh
docker compose exec backend ironrag-cli list-users
docker compose exec -T backend ironrag-maintenance audit storage-summary --json
docker compose exec backend ironrag-maintenance repair --help
```

To build from the repository root:

```sh
cargo build --release -p ironrag-backend --bin ironrag-cli --bin ironrag-maintenance
```

Both programs read server settings and connect directly to PostgreSQL.
Check `IRONRAG_DATABASE_URL` first. In `ironrag-cli`, `version`, `probe` and
`financial-policy-fingerprint` need neither server settings nor a database.
Append `--help` to any command for full syntax.

## Administration

Run these commands after `ironrag-cli`:

| Command | Result |
| --- | --- |
| `version` | Release label baked into the CLI, or `unversioned-local-build` if absent |
| `probe --endpoint ready --port 8080` | Check `/v1/ready` on `127.0.0.1`. Defaults to `/v1/health` on port 8080 |
| `financial-policy-fingerprint < policy.json` | `sha256:...` fingerprint of one `FinancialAdmission` document up to 1 MiB |
| `list-users`, `list-tokens` | Users or tokens. Only the token prefix is visible |
| `list-workspaces`, `list-libraries <workspace>` | Workspaces or libraries for a workspace slug or UUID |
| `create-workspace <slug> [--name <name>]` | Create a workspace |
| `create-library <workspace> <slug> [--name <name>] [--description <text>]` | Create a library |
| `backfill-acronym-aliases <library>` | Add acronyms found in entity evidence |
| `backfill-document-parents <library>` | Restore parent links and attachment roles. Check for unresolved child images |

Both `backfill` commands take a library `slug` and are safe to repeat.
Change users, passwords, grants and tokens through [IAM](./IAM.md), not a
direct database connection.

`probe` does not use proxies, follow redirects or print the response body.
Exit code `0` requires a successful HTTP response with a complete body up
to 64 KiB within two seconds.

## Start with diagnostics

The remaining commands run after `ironrag-maintenance`. `audit` is read-only.
With `--json`, the report goes to `stdout` and logs go to `stderr`.
Use `exec -T` in Compose to keep the two streams separate.

| What to inspect | Command |
| --- | --- |
| Table, index and TOAST size, tuple counts and last autovacuum | `audit storage-summary --limit 30` |
| Index size and scans | `audit index-bloat --min-size-mb 10`. Add `--tables=table_a,table_b` to select tables |
| Documents without readable or active revisions | `audit null-head-docs --library <uuid> --limit 50` |
| Undelivered events | `audit webhook-outbox --state dead-letter --limit 100` |
| Jobs stopped after repeated failures | `lease show --state dead_letter --limit 100` |

## Clean up data

Check the scope: omitting `--library` can affect every library. Start with
`--dry-run` when supported. There is no global confirmation flag. Set
`LIBRARY_ID` to the library UUID:

```sh
ironrag-maintenance gc superseded-vectors --library "$LIBRARY_ID" --dry-run --json
ironrag-maintenance gc historical-projection-window --library "$LIBRARY_ID" --dry-run --json
```

| Command | What it removes |
| --- | --- |
| `gc superseded-vectors` | Obsolete chunk vectors. Preserves source history, chunks, query references and vectors for readable or actively leased revisions |
| `gc stale-evidence --library <uuid>` | `runtime_graph_evidence` references to obsolete revisions and missing chunks. No dry run |
| `gc historical-projection-window --library <uuid>` | Historical knowledge revisions outside the retention window, their vectors and graph evidence. Rebuilds the graph for one library |
| `retention stage-events --older-than-days 90` | Ingest stage events older than the specified number of days (default 90) in batches of 10,000 rows |

Do not run `gc` alongside imports. The first two commands use the graph lock,
the third the library lifecycle lock. Wait for `queued`, `leased` and `paused`
jobs to settle. Vector cleanup stops if content and knowledge heads disagree.
A stale active pointer alone does not protect vectors: the job and its latest
attempt must hold the matching lease.

`--include-null-head` on `superseded-vectors` also affects documents without
a current revision. Leave it off if recovery is still possible. Deleted row
counts do not tell you how much disk space was freed. See
[vector metrics](./VECTOR-LIFECYCLE-OBSERVABILITY.md).

## Repair data

`repair null-heads` and `repair null-heads-auto` check documents with neither
an active nor a readable revision. `candidates_considered` counts documents
with stored chunks that still qualify on recheck. Neither command publishes
historical revisions (`promoted: 0`). To publish,
[update the document from its source](./PIPELINE.md).

`null-heads-auto` skips documents marked with `dead_letter_at` or with a
recovery attempt recorded in the last hour. Three consecutive failures with
the same error code set `dead_letter_at`. Fix the cause, then run
`repair clear-recovery-dead-letter --document <uuid>`. This clears the mark
and counter but does not shorten the one-hour cooldown.

Start the following `repair` commands with `--dry-run --json`:

| Command | Action |
| --- | --- |
| `knowledge-projection-metadata` | Restore existing knowledge metadata from the source document in the same library |
| `orphan-knowledge-documents` | Delete knowledge rows without a `content_document`, their vectors and evidence, then rebuild the graph. A failed rebuild exits nonzero |
| `orphan-vector-rows` | Remove vectors of missing libraries and restore `ON DELETE CASCADE` in one transaction. Use after the corresponding catalog deletion error |
| `terminal-graph-states` | Settle historical `processing` revisions whose successful `extract_graph` produced no graph data |
| `stranded-fan-out-operations` | Settle document batches with no active jobs. Deletion requires the recorded number of jobs. An incomplete reprocess batch fails with `children_unconfirmed` after its saved deadline. Older batches without a deadline need at least one recorded job |
| `contradicted-fan-out-outcomes` | Correct a graph-related `failed` status on a deletion batch whose jobs are all `ready` |

For `knowledge-projection-metadata`, review the rows and columns, then set
`PLAN_SHA256` to the selected library's `plans[].sha256`:

```sh
ironrag-maintenance repair knowledge-projection-metadata --library "$LIBRARY_ID" --dry-run --json
ironrag-maintenance repair knowledge-projection-metadata --library "$LIBRARY_ID" \
  --expected-plan "$PLAN_SHA256" --json
```

Apply to one library at a time. If data changed, obtain a fresh plan. The
command does not change sources, published revisions, readiness or chunks,
or create missing projections. It reactivates incorrectly deleted projections
of active documents.

For `webhook-outbox-dead-letter`, `webhook-outbox-dead-letter-resolve` and
`webhook-delivery-abandon`, see [webhook recovery](./WEBHOOK.md).
Recording non-delivery is different from retrying a delivery.

## Rebuilds and scheduled jobs

### Resume a job

`lease summary` counts jobs by class and state: `pending`, `leased` and
`dead_letter`. The scheduler stops picking up a job in `dead_letter`.
For example, to find out why a graph rebuild stopped:

```sh
ironrag-maintenance lease show --class graph.projection --state dead_letter --json
```

1. Find the library UUID in `scope_id`. Save `attempts`, `error_code` and
   `error_text` before resetting the job. By default, `lease show` lists up
   to 100 jobs in `next_due_at` order. Both commands skip historical
   `completed` and `failed` rows.
2. Fix the cause, then run `lease clear-failure --class graph.projection --library <uuid>`.
   This clears the error and attempt count and returns one job to `pending`.
   It does not run the job. Omitting `--library` selects an instance-wide job,
   not every library.
3. Repeat `lease show` without `--state dead_letter`. Increase `--limit` if
   the library is not in the first 100 rows. A reset clears `last_started_at`
   but keeps `last_completed_at` and `last_success_at`. After the next run,
   check that `last_success_at` advanced. A deferral updates the completion
   time, not the success time.
4. Check `graphStatus` in the [library summary](./PIPELINE.md#check-through-the-api).
   A successful check need not publish a new snapshot. The scheduler skips
   the rebuild if the graph is already current.

For jobs stuck in `leased`, `lease reap-stale --stale-after-secs 300` releases
all jobs whose last heartbeat was over 300 seconds ago. The scheduler normally
handles this.

### Choose a manual rebuild

| Command | When to use it |
| --- | --- |
| `rebuild runtime-graph --library <uuid>` | Build the graph from stored extractions without calling a model |
| `rebuild vector-plane --source-library <uuid>` | Recompute chunk and entity vectors after [changing the model](./AI-BINDINGS.md#change-the-embedding-model) |
| `rebuild entity-embeddings --library <uuid>` | Recompute entity vectors only |

Both vector commands use the active `embed_chunk` binding. The provider may
charge for each run, including retries.

Without `--library`, `rebuild runtime-graph` processes **all libraries**.
On `StateConflict` it continues with the next library and exits with a
nonzero status at the end.

### Why the graph did not update

If `error_text` reports `EOF`, check the PostgreSQL log at the time of the
failure. `terminating connection due to transaction timeout` means the whole
transaction ran out of time. In the worker log, find the last
`runtime graph rebuild phase` for that `library_id` during this attempt.
The `phase` field identifies the last stage started. If the initial check
for an up-to-date graph timed out, the attempt has no such entry.

For `refused projection`, check which group fell short in the error message.
Both `graph.projection` and `rebuild runtime-graph` reuse stored data
(`DerivedOnly`). Publication requires at least 90% of the documents in
each group to pass:

| Document group | What IronRAG checks |
| --- | --- |
| Baseline | The rebuilt graph retains the document |
| All readable documents | Extraction completed for the current revision |
| Documents whose extraction produced data | The rebuilt graph includes the document |

An empty group passes. For a `ready` graph, the baseline comes from the
current or previous version, whichever has more readable documents after
excluding confirmed zero results. An empty graph can replace a nonempty
ready graph only if there are readable documents and the current extraction
attempt confirmed a zero result for each one.

If a check fails, IronRAG keeps the published graph and queues no new extractions.
Check `missingCurrentExtractionDocumentCount` with
`GET /v1/knowledge/libraries/{libraryId}/graph/reextract`. A `POST` to the
same endpoint queues extractions and may incur charges.

If sources change before publication, the scheduler rolls back the rebuild
and tries again later. A write conflict does not count as a failed attempt.

To block changes during a manual rebuild, use
`rebuild runtime-graph --library <uuid> --fence-writers --fence-deadline <UTC>`.
Both the library and a future UTC deadline are required.
Document submissions may return `503 database_contention` while the lock is held.
If the deadline expires before publication, PostgreSQL rolls back the rebuild.

## Schema rollout

There is no in-place upgrade from 0.5.x to 0.6.0. Start with a new database
and reimport the sources. For 0.6.x, check the [upgrade path](./INSTALL.md#upgrades)
and [release notes](../../CHANGELOG.md). Do not run every transition in order.

`startup` applies [migrations](../../apps/api/migrations/) under the SQLx lock
and checks `_sqlx_migrations` and database objects. API and worker do not apply
migrations. Leave `0001_init.sql` unchanged. Add the next `NNNN_<slug>.sql`
starting at `0002`. For `CREATE INDEX CONCURRENTLY IF NOT EXISTS`, put
`-- no-transaction` on the first line. Run `make migration-check` to check
the sequence and baseline checksum.

### When to use `migrate`

Transitions between historical versions of `0001_init.sql` require the
matching release command. Compare the exact source SHA-384 with the
[baseline revisions](../../apps/api/src/services/maintenance/baseline_delta.rs).
Before stopping any service, verify the [online backup](./INSTALL.md#upgrades)
and confirm you can restore the database and files in isolation with the saved
keys. Stop the API, workers, connectors and other writers for the migration.

Without `--apply`, the command checks preconditions. Review the report before
running the same command with `--apply` using the same image during the
maintenance window. Stop on unknown checksums, partial DDL or schema drift.
Do not edit `_sqlx_migrations` by hand, run built-in transition SQL separately
or reset the database. A repeat on the target schema validates it and returns
`alreadyCurrent`.

| `ironrag-maintenance migrate` subcommands | Purpose |
| --- | --- |
| `admission-visibility-policy-schema`, `content-visibility-intent-schema` | Publication and visibility rules |
| `xberg-recognition-schema`, `vision-recognition-schema` | Successive raster policy transitions from Docling to Xberg and then Vision |
| `decision-catalog-schema`, `query-rerank-binding-purpose` | Entity classification and reranking |
| `billing-document-read-schema`, `billing-knowledge-search-schema` | Attribute document reads and knowledge searches without changing past charges |
| `provider-source-generation-fence` | Replace the trigger so financial counters no longer count as provider configuration changes |
| `user-preference-schema` | Telemetry consent |
| `ops-failure-disposition-schema` | Classify operation failures |
| `integration-provisioning-schema` | Integration resource management |
| `text-publication-schema` | Publish text before vectors and graph are ready |

### `migrate content-visibility-intent-schema`

Supply a reviewed JSON manifest of every readable revision. Omit it only
if there are none. Missing or extra revisions are rejected. Do not infer the
filename or source identity from a mutable document title.

Include `recoverySnapshotId`, `sourceBaselineSha384`, `admittedBy` and
`revisions`. Each revision needs `revisionId`, `documentId`, `workspaceId`,
`libraryId`, `storageKey`, a complete [`replacement` object](./PIPELINE.md#source-visibility-and-replacement)
with explicit `null` for absent metadata, and `sourceEvidence`:

- `kind: source_blob` requires `storageKey` and verifies the source size and SHA-256.
- `kind: snapshot_revision` requires `storageKey: null`. Set
  `knowledgeRevisionPresent`, `normalizedTextSha256` (lowercase hex SHA-256
  of normalized UTF-8 text), `textChecksum`, `textState` and `textReadableAt`
  (RFC 3339). Without a knowledge row use `false` and four explicit nulls.

Independently verify the snapshot ID and the raw manifest SHA-256 without a
prefix. Supply those reviewed values:

```sh
ironrag-maintenance migrate content-visibility-intent-schema \
  --import-admission-manifest "$MANIFEST" --import-admission-sha256 "$MANIFEST_SHA256" \
  --accepted-recovery-snapshot-id "$SNAPSHOT_ID" --source-baseline-sha384 "$BASELINE_SHA384" \
  --admitted-by "$OPERATOR" --json
```

### `migrate vision-recognition-schema`

The only allowed change is `xberg` to `vision`. Validation rejects unexpected
triggers, rules or inheritance on `catalog_library`. Other fields and extraction
history remain intact. The `SHARE ROW EXCLUSIVE` lock uses a five-second
`lock_timeout`. If every library already uses Vision, `policiesChanged` is
zero. Do not edit old archives. See [restore and upgrade to schema 6](./PIPELINE.md#library-backup-and-restore).

### `migrate text-publication-schema`

```sh
ironrag-maintenance migrate text-publication-schema --json
```

Use the same new `backend` image for validation, application and startup.
The command replaces only `content_current_revision` and preserves current
revision, visibility and replacement identity checks. It does not publish
history, restart ingest or change financial admission. The old image will
reject the new checksum.

### Release restrictions

`apps/api/ops/schema-rollout.pending` blocks `deploy:gitops` and `public:publish`
regardless of its contents. Remove it in a separate reviewed commit only
after verifying the entire migration ledger, SHA-384, target schema and API
and worker readiness on the same artifact.

Historical `psql` index steps are separate from the CLI. For the
[three indexes](../../apps/api/ops/apply-knowledge-structured-block-fk-indexes.sql),
check the definitions and independently verified source and target SHA-384
values. The script's conditional update must affect exactly one row.

### Data migrations

- Run `migrate integration-provisioning-ownership` before switching integration
  credentials. Supply `--authority-principal`, `--workspace` and `--library`
  for each [library](./IAM.md#integration-provisioning-authority).
- `migrate credential-secrets` checks records during [key rotation](./CREDENTIAL-ENCRYPTION.md).
  `--batch-size` accepts 1–1000, default 100. Invalid records produce a
  nonzero exit.

Both commands only validate data without `--apply`.
