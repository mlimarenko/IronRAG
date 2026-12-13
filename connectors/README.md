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

Set `IRONRAG_BASE_URL`, `IRONRAG_API_TOKEN`, `ADMIN_BEARER_TOKEN`, source
credentials and `IRONRAG_VERSION` in `.env`. Use the exact release tag,
including the leading `v`. In `routing.yaml`, map source items to
`workspace-slug/library-slug`. Check the [reader permissions](#youtrack-production-admission)
before enabling YouTrack.

```sh
docker compose config --quiet
docker compose up -d
```

`GET /health` reports the source and build version. To check a sweep, call
`GET /sync/status` with `ADMIN_BEARER_TOKEN` as a bearer token. `active` shows
progress; `last_report` describes the last finished sweep. Check
`census_complete` and `dependent_census_complete` before relying on the counts.

Choose `poll`, `webhook` or `both` as supported by the source. The connector
reloads `routing.yaml` before a sweep or webhook. When upgrading, start the
API first: the connector needs `revisionAdmission` to
[verify accepted replacements](ARCHITECTURE.md#replacements-and-retries).

### One YouTrack item

Stop the service before running `--once` against its state volume. Use the
same settings and routing file. Set `ISSUE_ID` or `ARTICLE_ID` to the internal
YouTrack ID and run one command:

```bash
ironrag-connector youtrack --once --kind issue --item-id "$ISSUE_ID"
ironrag-connector youtrack --once --kind article --item-id "$ARTICLE_ID"
```

The command checks scope, access and related content for one item. It skips
inaccessible, excluded or restricted items without removing existing copies.
Use a full sweep to reconcile access changes.

The default plan includes graph processing. Add
`--enrichment-scope text_and_embedding` to process only text and embeddings.
If you lose the response, repeat the command with the same plan. Switching
to `full` can create another revision.

Exit code 0 means the command returned a result. Check the JSON `action` and
`detail` for skipped, unrouted or deferred work. Restart the service when done.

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

The containers run as UID 10001. The state volume must be writable by that user.
To set ownership on the BookStack volume selected by Compose:

```bash
docker compose run --rm --no-deps --user 0 --cap-add CHOWN --entrypoint chown \
  bookstack-connector -R 10001:10001 /var/lib/ironrag-connector
```

For the Git connector, a mounted deploy key must be owned by 10001 and
belongs at `/var/lib/ironrag-connector/.ssh/` — the connector user's home.

## Sources

| Source | Reads | Notes |
|---|---|---|
| `bookstack` | pages, books, shelves, attachments, images | webhook + poll; multimodal |
| `confluence` | pages and attachments | [webhook + poll](deploy/confluence/OPERATIONS.md) |
| `gitrepos` | files in git repositories | poll; shells out to the `git` CLI, so its image carries `git` and `openssh-client` |
| `youtrack` | Knowledge Base articles, issues, comments and safe related metadata | poll only; deployment requires a source/target reader-set proof |
| `echo` | an in-memory dict | the reference adapter; not shipped as an image |

A sweep may delete a previously indexed document only after a complete
census. An adapter that cannot enumerate part of its source (a git repo that
fails to fetch, a listing record it cannot parse) still pushes what it did
enumerate, then ends the sweep with `IncompleteCensusError`; the report shows
`census_complete: false` and nothing is reaped until a later sweep proves the
absence. Files an operator excludes by configuration (patterns, size ceiling,
repo or branch lists) are outside the census scope and follow `on_missing`.

Dependents (a page's attachments and inline images) are proven by their
parent, not by the census: a complete parent fetch claims its dependent set
durably and releases what it omitted. Released copies are deleted only by the
dependent reaper after a complete sweep proves every enumerated owning parent;
a legacy owner without claims can still reference a shared copy. Deleting a
page releases its membership, but its dependents await the same gate, each
still obeying its own kind's
`on_missing` (BookStack images default to `ignore` and survive). The report's
`dependent_census_complete` says whether every enumerated parent that owns
copies was proven; until then dependent kinds are not reaped. A dependent the
server proves is unsupported (`failureDisposition=content_unsupported`, from a
failed operation or a synchronous 400 admission problem) is
terminally accounted -- claimed, not materialized, kept against the reaper --
so it neither errors nor withholds the phase; any other dependent failure stays
an error and withholds it.

A validated, identity-bound terminal operation failure of a POLICY primary
does not prevent applying its actual fetched dependent set. Only a settled
dependent phase records that real census (including a genuinely empty set);
dependent failure or deferral records none. The primary still counts as an
error and webhooks still fail. Its cursor is not advanced, so a later sweep
retries the primary without changing historical failed operations. Unvalidated
failures, incomplete fetches and REQUIRED materializations remain fail-closed.

In `webhook` mode, connectors with dependents automatically request a background
canonical sweep after each authenticated, parsed webhook delivery, including a
handler failure. Requests coalesce; the webhook response does not wait for the
sweep. Cleanup uses the same complete-census gate and waits behind any active
manual sweep. A sweep never requests another sweep itself: an unproven owner
keeps its copies until a later delivery or manual sweep proves it. The periodic
poller remains disabled in this mode.

### YouTrack production admission

The YouTrack connector embeds fully paginated comments, attachment metadata and
eligible issue links in each article or issue document. It reads related
collections twice consecutively, orders comments by `(created, id)`, and puts
the normalized related state into the parent change token. Comment sync is
switched per kind in `routing.yaml` -- `policies.issue.include_comments` and
`policies.article.include_comments`, both default `true` and independent, and
hot-reloaded with the file. A disabled kind never requests its comment
endpoint, its documents carry no comment section, and its change tokens move so
the next sweep rematerializes it. There is no environment counterpart.
`YOUTRACK_CUSTOM_FIELDS` is the only custom-field allowlist; requesting all
project fields is not supported. Each admitted field can route by the exact
fact name `custom_field:<verbatim YouTrack name>`. There are no fixed field
aliases or case/slug normalization, and the adapter discards an unconfigured
field before inspecting or copying its value.

The token account needs `Read Project Basic`, `Read Article` and `Read Issue`
throughout the admitted scope, `Read Article Comment` / `Read Issue Comment`
for each kind whose comments are enabled, plus access to every included
attachment descriptor and linked issue target. Issue comment completeness is
checked against `Issue.commentsCount` while issue comments are enabled. The
article-comments endpoint promises only all comments accessible to that account
and articles expose no independent comment count, so article-comment
completeness also requires an explicit permission/audience admission.

The connector rechecks articles and issues on every sweep, even when their
tokens match. If the original revision is still current and the source, plan
and copies are unchanged, the check does not create another revision.

Both kinds use `REQUIRED`. A missing parent, loss of a previously indexed
child or an access check that cannot establish safe visibility requires
removing all exact-key copies, even with `on_missing=ignore`. A route change
instead makes old copies unreadable and keeps their history. If the new
revision fails or is deferred, the source cursor does not advance.

With a valid routing file, no matching rule and no default is an intentional
absence for these `REQUIRED` kinds: every exact-key copy is removed, including
under `on_missing=ignore`. Catalog resolution failures and rejected routing
reloads are not absence decisions; they preserve indexed content and the last
valid routing snapshot.

`UnlimitedVisibility` alone does not prove that an IronRAG reader may see the
same data: it is evaluated underneath YouTrack project permissions. Before
enabling a production route, record evidence that the target library's readers
are a subset of the readers for the projected YouTrack corpus, or provide an
IAM/ACL mapping. That containment must hold through every permitted ACL change,
because polling cannot make the final YouTrack read and the IronRAG mutation
one transaction. If an item can become narrower than the target audience, the
route is inadmissible without an ACL-aware query-time authorization boundary;
`REQUIRED` cleanup only bounds stale persistence after detection. An unproven
public-corpus assumption is not acceptable.
The full field, visibility, deletion and request-cost contracts are in
[`ARCHITECTURE.md`](ARCHITECTURE.md#youtrack).

Complete replacements synchronize title and citation-hint metadata as well as
the indexed bytes. Optional fields are normalized from the complete replacement,
never inherited from an older revision. Synchronization requires the fixed
`contentVisibilityContract: "visibility-intent/2"` capability before source
enumeration. REQUIRED success requires a matching READY operation, current
readable revision and intent, together with public denial of every historical
route copy. Mutation-item identity records immutable admission lineage, not
continued readability.

## Developing

From the repository root:

```bash
make connectors-test          # the whole suite
make connectors-gates         # local ruff lint and format checks, mypy, lock check and the suite
```

or directly:

```bash
uv sync --directory connectors --all-extras
uv run --directory connectors pytest -q
```

Everything is one distribution (`ironrag-connectors`) with one lock file, one
Ruff/mypy/pytest configuration and one test run. A change to the framework is
verified against every source that uses it, in the same pipeline, before it
can merge.

## Adding a source

1. `src/ironrag_connector/sources/<name>/` — an adapter, a settings class, and
   whatever vendor client it needs.
2. Export a `PLUGIN = SourcePlugin(...)` from that package's `__init__.py`. Its
   `adapter_factory(settings, policies)` receives the live per-kind policy
   table; keep the reference only if the projection reads a policy field.
3. Add it to `_sources()` in [`registry.py`](src/ironrag_connector/registry.py).
4. Tests in `tests/sources/test_<name>_*.py` — unique basenames, no `__init__.py`.
5. A deployment template in `deploy/<name>/` and, if it ships as an image, a
   target in the [`Dockerfile`](Dockerfile) and a row in the release workflow.

The registry is a dict rather than a packaging entry point on purpose: a
string-keyed plugin registry is invisible to type checking and to the dead-code
gates, so a deleted registration would leave code that only looks used.

## Reference

- [`ARCHITECTURE.md`](ARCHITECTURE.md) — how each source maps its vendor's model onto IronRAG, and the invariants that must hold.
- [`CHANGELOG.md`](../CHANGELOG.md) — release history.
