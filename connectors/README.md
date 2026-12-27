# IronRAG connectors

Sync BookStack, Confluence, Git repositories or YouTrack with IronRAG.
Connectors use the same release tag as the server. They save progress and
document locations in SQLite, so keep the state volume across restarts.

## Run a connector

Choose a template under [`deploy/`](deploy/). For example, from the repository
root, prepare a new BookStack deployment:

```bash
cd connectors/deploy/bookstack
cp .env.example .env
cp routing.yaml.example routing.yaml
```

In `.env`, set the source credentials, `IRONRAG_BASE_URL` and `IRONRAG_VERSION`
(the server release tag, including `v`). Use separate tokens:

- Give `IRONRAG_API_TOKEN` [`library_write`](../docs/en/IAM.md) on each
  target library. `document_write` alone cannot create a document.
- `ADMIN_BEARER_TOKEN` protects the connector's `/sync/status`, `/sync/run`
  and webhook endpoints.

In `routing.yaml`, map items to `workspace-slug/library-slug`. Check
[who can read the documents](#youtrack-permissions-and-routing) before enabling YouTrack.

```sh
docker compose config --quiet
docker compose up -d
```

Choose `poll`, `webhook` or `both` as supported by the source. The connector
checks `routing.yaml` for changes before a sweep or webhook.

Upgrade the API first. Before listing source items, the connector checks
`GET /v1/version` for `contentVisibilityContract: "visibility-intent/2"`.
It caches a successful check for the client session. For a replacement bound
to a visibility intent, it checks `revisionAdmission` in the
[operation status](ARCHITECTURE.md#replacements-and-retries).

## Check a sweep

`GET /health` reports the source and build version. For progress, call
`GET /sync/status` with `ADMIN_BEARER_TOKEN` as a bearer token. You do not
need to start another sweep.

- `active` shows the current sweep. `in_flight` includes items waiting for
  a slot, so it can exceed `SYNC_CONCURRENCY`. `items_completed` counts
  attempts, including failures.
- `last_report` shows the last finished sweep in this process. Match
  `started_at` to the sweep you want. After a restart, `last_report` is
  `null` until a sweep finishes. For earlier runs, look for `sync.done` in
  the logs by `run_id`.
- `last_report.slo_met` requires both `census_complete` and
  `dependent_census_complete`, zero `errors`, `item_timeouts`, `deferred`
  and `reap_list_failures`, and `duration_seconds` no greater than
  `target_duration_seconds` (default: 7200). Check `sync.slo_breached`
  for the counters if the sweep missed its target.
- `rate_limited_responses` counts HTTP 429 responses from IronRAG, not the
  source. Check the source logs separately. A recovered 429 alone does not
  make `slo_met` false.

### One YouTrack item

Wait for the current sweep to finish. Stop the service before running `--once`
with the same [state volume](#state-volume-permissions), settings and routing
file. Set `ISSUE_ID` or `ARTICLE_ID` to the internal YouTrack ID and run one command:

```bash
ironrag-connector youtrack --once --kind issue --item-id "$ISSUE_ID"
ironrag-connector youtrack --once --kind article --item-id "$ARTICLE_ID"
```

`--once` can change documents. The initial check skips inaccessible,
excluded, restricted or unrouted items without changing their copies.
If the item passes, the connector reads it again before writing. A loss
of access at that point can [require deletion](ARCHITECTURE.md#fetch-outcomes).
Only a full sweep can find items missing from the source listing.

The default plan includes graph processing. Add
`--enrichment-scope text_and_embedding` to process only text and embeddings.
If you lose the response, repeat the command with the same plan. Switching
from `text_and_embedding` to `full` can create another revision.

Exit code 0 means the command returned a result. Check `action`, `detail`
and, when present, `deferred`. Restart the service when done.

### Execute one admitted ingest job

For a deferred `REQUIRED` creation, set `JOB_ID` to the returned
`admission.jobId`. Run that job with the same connector settings:

```bash
ironrag-connector youtrack --execute-ingest-job "$JOB_ID"
```

The command sends one `POST /v1/ops/ingest-queue/jobs/{jobId}/execute` with
`library_write`. It does not list the queue, reread the source or retry.
Do not combine it with `--once`, `--list`, `--kind`, `--item-id` or
`--enrichment-scope`. The job must be `queued`, have a recorded mutation
origin and have no active lease.

The server responds after processing. Check `queueState`, `completedAt`,
`readiness` and `latestAttempt`. HTTP 200 alone does not establish publication
or cost. Check the operation, job and current document revision. Retry only
if the previous attempt finished with `retryable: true` and the job is queued
again. A proxy timeout does not mean the job stopped. An active lease returns
`409`.

This route uses `EXECUTE_INGEST_JOB_TIMEOUT_SECONDS` (default 1800) instead
of `REQUEST_TIMEOUT_SECONDS`. The bundled HTTP and TLS proxies allow 1800 s
between reads on this route. Adjust them and any external ingress together
if you need longer.

## State volume permissions

Run one writer per state volume. By default the service and `--once` use
`ironrag-connector-<source>.pid` beside `STATE_DB_PATH`. If you override
`PIDFILE_PATH`, use the same path on the shared volume for both.

The containers run as UID 10001. The state volume must be writable by that user.
To set ownership on the BookStack volume selected by Compose:

```bash
docker compose run --rm --no-deps --user 0 --cap-add CHOWN --entrypoint chown \
  bookstack-connector -R 10001:10001 /var/lib/ironrag-connector
```

For the Git connector, mount the deploy key under
`/var/lib/ironrag-connector/.ssh/` with UID 10001 as its owner.

Use a local volume that supports `flock`. If you see `PidfileBusyError`,
wait for the other writer to exit. Never delete the lock file while a
writer is running. The file stays on disk after shutdown. A PID left
after a crash does not block a restart.

## Sources

| Source | Reads | Notes |
|---|---|---|
| `bookstack` | pages, attachments, images | [REST and webhooks](ARCHITECTURE.md#authenticated-rest) or [public HTML polling](ARCHITECTURE.md#guest-polling) |
| `confluence` | pages and attachments | [webhook + poll](deploy/confluence/OPERATIONS.md) |
| `gitrepos` | files in Git repositories | [poll selected branches](ARCHITECTURE.md#git-repositories); the image includes `git` and `openssh-client` |
| `youtrack` | articles, issues, comments and related metadata | poll only; check reader permissions below |
| `echo` | an in-memory dictionary | reference adapter only; no image |

### When documents disappear

If a listing fails, the connector processes the items it found but does not
delete documents just because they were missing from that list. Check
`census_complete`. Excluding files, branches or repositories in configuration
changes the scope of the next listing. Check `on_missing` **before** narrowing it.

Attachments and inline images can belong to several pages. Cleanup waits
until `dependent_census_complete` is true, keeps shared copies and applies
each kind's `on_missing` policy. BookStack images default to `ignore`.
See [how the connector tracks ownership](ARCHITECTURE.md#cleanup).

In `webhook` mode, connectors with dependents request a background sweep
after each authenticated, parsed delivery, even if its handler fails. Several
deliveries can share a sweep. The webhook response does not wait for cleanup,
and there is no periodic poll.

### YouTrack permissions and routing

Before enabling a route, verify that every reader of the target library can
read every item routed to it, including comments and attachments. Record that
check. `UnlimitedVisibility` does not override project permissions. If access
can narrow between polls, keep the route disabled unless access is also
enforced at query time. See [visibility rules](ARCHITECTURE.md#visibility-and-target-audience).

1. Give the connector account `Read Project Basic`, `Read Article` and
   `Read Issue` on the selected projects, plus access to the included
   attachment metadata and linked issues.
2. In `routing.yaml`, set `policies.issue.include_comments` and
   `policies.article.include_comments` independently. Both default to `true`.
   Enable `Read Issue Comment` and `Read Article Comment` for the kinds you
   include. YouTrack exposes no independent article comment count, so verify
   that the account can see all intended comments.
3. Use `project_id` for a route that should survive a project rename.
   List the custom fields to read in `YOUTRACK_CUSTOM_FIELDS`. Route by
   `custom_field:<verbatim YouTrack name>` using the exact spelling and case.
   The [example](deploy/youtrack/routing.yaml.example) checks project rules
   first. To route matching issues to the review queue instead, move that
   rule above the project rules and add `Product / Area` to the field list.

The connector checks articles and issues on every sweep. It reuses the
published revision when the source, route, plan, copies and ownership still
match. Moving an item hides the old copies but preserves their history.
A failed or deferred replacement does not advance the cursor.

Both kinds use `REQUIRED`. Even with `on_missing=ignore`, the connector
removes all exact-key copies if the parent disappears from a complete listing,
an indexed child becomes inaccessible, or a valid configuration has neither
a matching rule nor a default. A rejected reload keeps the last valid rules.
Catalog errors do not establish that an item is missing.

## Developing

From the repository root:

```bash
make connectors-test          # all connector tests
make connectors-gates         # tests, Ruff, mypy and lock check
```

All sources share one distribution (`ironrag-connectors`) and lock file. Use
Python 3.15.3 and uv 0.14.0; `uv sync --locked --all-extras` installs the
development environment from `connectors/`, and `uv lock --check` checks the
lock for drift. Production images install the locked runtime dependencies only.
The receipt tests also build a Rust example from the backend.

## Adding a source

1. Put the adapter, settings and source client in `src/ironrag_connector/sources/<name>/`.
2. Export a `PLUGIN = SourcePlugin(...)` from that package's `__init__.py`. Its
   `adapter_factory(settings, policies)` receives the live per-kind policy
   table; keep the reference only if the projection reads a policy field.
3. Add it to `_sources()` in [`registry.py`](src/ironrag_connector/registry.py).
4. Add tests in `tests/sources/test_<name>_*.py` with unique basenames and no `__init__.py`.
5. Add a template in `deploy/<name>/`. If you ship an image, add a target
   in the [`Dockerfile`](Dockerfile) and a row in the release workflow.

## Reference

- [Source mappings, retries and cleanup](ARCHITECTURE.md)
- [Release history](../CHANGELOG.md)
