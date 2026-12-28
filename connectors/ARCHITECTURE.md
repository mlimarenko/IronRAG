# Connector architecture

[Run a connector](README.md) · [BookStack](#bookstack) ·
[Git repositories](#git-repositories) · [YouTrack](#youtrack) ·
[Confluence](#confluence)

## Framework

The adapter reads the source. The framework routes each item, applies the
sync policy, sends requests to IronRAG and records progress in SQLite.

### Lifecycle of one item

Before enumeration the connector requires
`contentVisibilityContract: "visibility-intent/2"`. `Router.resolve` selects
the target library for each `SourceItemRef`. Catalog errors preserve content
and cursors. A rejected routing reload leaves the last valid rules in effect.

| Decision | `POLICY` | `REQUIRED` |
|---|---|---|
| No matching rule or default (`UnroutedError`) | Return `unrouted`. | Remove all exact-key copies without fetching the item. |
| Unchanged source token | May skip `fetch` after checking the route, dependent census and readable revision. | Fetch the complete item again, including visibility. |
| `SourceFetchMaterialized` | Apply `on_new` or `on_changed`. | Honor `on_new` for a missing target. Replace unsafe or outdated copies even under `on_changed=skip`. |
| `SourceFetchDelete` | Apply `on_missing`. | Remove all exact-key copies even under `on_missing=ignore`. |
| `SourceFetchDeferred` | Keep content and cursor. | Keep both unless the source offers a [new snapshot to confirm](#fetch-outcomes). |

#### Confirming a `REQUIRED` creation

SQLite records the create receipt before the connector waits for publication.
After a timeout the connector checks the same operation. Once it reports
`READY`, the connector verifies the readable revision, visibility intent and
every copy. It commits the receipt, cursor and verified set of retired copies
together. A matching terminal failure discards the receipt.

The receipt must belong to the current observation. Older journals could
lose the receipt or record the assigned document ID in a separate episode.
Matching tokens and bytes cannot rule out an intervening change. In those
cases the connector runs the full `REQUIRED` check, which can create a
revision on the first sweep after an upgrade.

On the next sweep, `noop_unchanged` requires the same source identity and
non-null token, route, payload, enrichment plan and set of copies. The connector
checks the current revision and visibility intent against the receipt again.
Every copy on a former route must still be unreadable under the recorded
intent. If one reappears, the connector checks and retires all old copies
independently. If all checks pass without a change, it sends neither a new
visibility intent nor a replacement.

#### Replacements and retries

Before a `REQUIRED` replacement, the connector requests a visibility intent
for each exact-key copy, even if another copy failed. It sends the payload
only to the current route and only after all intents are confirmed. Old copies
keep their history but cannot serve reads. An earlier operation that finishes
later cannot publish over a newer intent. If the target disappears, the next
sweep discovers the copies again before creating a document.

SQLite stores the adapter, kind, item ID, external key, target, source token
and replacement descriptor. A→B→A produces three observation episodes.
If the response was lost, retry the same request with its original key,
intent and base revision. A different intent takes precedence until the
source observation changes. A confirmed terminal failure allows a fresh
payload key.

If the server restores the original pending intent before the first upload,
the connector rereads the source. It checks every configured and recorded
location before and after verifying the original operation. Only the same
unreadable target with no other copy can resume. Cached items cannot resume it.

The connector keeps both keys and the revision floor. It saves the admission
condition `pending_intent_operation_id` with the multipart request before
sending it. The API checks the owner, pending head and absence of another copy
in the admission transaction. After a lost response, an exact replay can
return the accepted receipt, but cannot replace an already readable revision.

With a `REQUIRED` replacement receipt, the connector polls
`GET /v1/ops/operations/{operationId}` instead of uploading the file again.
It matches the operation, workspace, library, mutation and
`revisionAdmission.requestFingerprint` against the saved receipt. `READY`
alone is not enough: the revision must still own the readable head and the
old copies must still be unreadable. For an already committed receipt, a
directly succeeding public revision can instead yield `noop_unchanged` when
its content, metadata and enrichment plan match, its successful job binds it
to the current mutation, and two head reads and the exact copy set agree. The
cursor and original receipt remain unchanged; the successor is not adopted.
The connector also rechecks the complete saved attempt and observation after
the remote reads. A pending submission or plan change cannot use this exception.

If a different revision is readable before the cursor commits, the connector
checks `GET /v1/content/documents/{documentId}/revisions`. It stops polling
the old operation only if the published revision is its direct child under
the same intent and a second check confirms the head and all copies. It keeps
the original keys and receipts, leaves the cursor unchanged and waits for
the source observation to change. Matching bytes alone prove no ownership.

Changing the enrichment plan keeps the intent but requires a new payload key.
For an accepted replacement, the connector first verifies `READY` and ownership
of the public head. New requests omit `enrichment_scope` for both the default
plan and `full`.

If the first submission returns `503 database_contention` or
`409 conflicting_mutation`, IronRAG did not accept it. The connector keeps
the last `READY` receipt separately. After rechecking it, the next sweep can
retry the new plan with its original key or keep the published plan without
another upload. If the first response was lost, a rejected retry cannot rule
out earlier acceptance. Repeat the original request until its outcome is known.

The cursor transaction records which receipt was applied. The first commit
of a replacement counts as `replaced`, even after a timeout or restart.
`noop_unchanged` requires a previously committed receipt, not just the same
source token and library.

Older journals may lack the plan. With a receipt, the connector recovers it
from the matching operation. `revisionAdmission.enrichmentScope: null` means
the field was omitted, which differs from an explicit `full` under the same
key. Without either a plan or a receipt, the connector reports an error and
leaves the cursor unchanged. Specifying a plan now cannot prove what was sent.

`POLICY` replacements use the same journal without requesting a new intent.
The payload identity includes the target, operation, checksum, byte size,
file name, MIME type and applicable metadata, intent and base revision.
The caller's `idempotency_key` identifies a namespace, not the transport key.
An accepted intent keeps its first binding even if the caller changes that
namespace. The server supplies the request fingerprint. An idempotency
conflict is an error, not a busy document.

The cursor transaction checks the observation, attempt phases, keys, receipts
and expected copy set. It cannot lock a remote head. IronRAG determines which
operation owns the readable revision.

### Cleanup

Only a normal return from `iter_items` establishes a complete census.
If a repository is unreadable or a listing record cannot be parsed, the
adapter yields what it can and then raises `IncompleteCensusError`. This
or any other enumeration error leaves `census_complete=false`. The connector
counts one error, finishes the items already queued and skips cleanup.

After a complete census, the reaper reads every IronRAG list page under each
primary kind's external-key prefix. For an unseen `(kind, item_id)`, including
an item excluded by configuration, the adapter's `missing_enforcement(kind)`
decides what happens. `POLICY` follows `on_missing`; `REQUIRED` deletes all
exact-key copies even under `ignore`.

Attachments and inline images come from the parent fetch (`dependents`).
The orchestrator records each claim in `dependent_membership` before pushing
the copy. When all dependents are accounted for, one transaction saves the
parent's `change_token` and `dependents_token` and releases omitted claims.
A deleted parent releases all claims. A parent retained by policy keeps them.

If a failed operation or an HTTP 400 admission response reports
`failureDisposition=content_unsupported`, the dependent still belongs to
the parent. The connector keeps its claim and any existing copy, records it
in the census and skips materialization. A deferred push or any other failure
records no census and releases nothing.

`SourceItemRef.dependents_token` comes from a separate per-sweep index.
Even for an unchanged parent, the connector refetches the dependent set if
the census is missing, either token changed or `dependents_token` is absent.
It can confirm the primary copy without rewriting it.

After a terminal `POLICY` failure, the connector can still apply the fetched
dependents if the fetch was complete and the failed operation matches the
parent. A missing list never counts as an empty one. This exception does not
apply to `REQUIRED`. `OrchestrationFailedError` carries the parent error,
completed dependent outcomes and any dependent error. The sweep counts each
outcome, the webhook fails and the parent cursor stays unchanged. A retry
does not rewrite the failed operation.

After primary cleanup, every listed parent with a cursor or a claim must
have a census. One missing census blocks dependent cleanup for the whole
sweep: an apparently unclaimed image may still belong to that parent.
`sync.dependent_census_incomplete` identifies the blockers. Otherwise
`dependent_census_complete` is true and the reaper applies each dependent
kind's `on_missing` only to copies with no remaining claims.

If a parent disappears from a complete listing, release its claims even if
it never finished a fetch. When a library disappears, `StateStore.delete_by_library`
removes its claims and the corresponding censuses together. Losing a library
does not prove that the parent dropped those attachments.

### Sweep scheduling and timeouts

One process runs one sweep at a time. During a sweep, `POST /sync/run`
returns HTTP 409 and the scheduler skips its turn. Cancelling a
sweep stops its item tasks before the next sweep can start.

In [webhook mode](README.md#when-documents-disappear), background cleanup
uses `SyncManager.run_once` and waits for an active manual sweep. Deliveries
during a sweep request one follow-up. A sweep never schedules its own retry.

`SYNC_TARGET_DURATION_SECONDS` sets the target for the [sweep report](README.md#check-a-sweep).
It does not cancel a slow sweep. `items_completed` can equal `items_seen`
even when enumeration stopped early.

The item timeout starts when a slot opens. `SYNC_ITEM_TIMEOUT_SECONDS` covers
fetch, push and dependents. On timeout, the connector cancels the task,
increments `item_timeouts`, logs `sync.item_timeout` and continues the sweep.
Retries use the shorter `SYNC_ITEM_RETRY_TIMEOUT_SECONDS`. The first attempt
and the next attempt after each group of `FULL_BUDGET_ESCALATION_ATTEMPTS`
consecutive timeouts get the full budget. Any other result resets the count.

Push, listed-document reap and exact-absence confirmation for the same
`(kind, item_id)` also share one process-local identity lock. Reaping compares
the pre-sweep cursor and location evidence before a mutation, so a webhook or
item push that changes the identity after listing makes the reap defer instead
of deleting fresh state. Run one replica with `Recreate`. The
[process lock](README.md#state-volume-permissions) does not coordinate replicas
on different hosts.

#### IronRAG requests and timeouts

The HTTP client uses `REQUEST_TIMEOUT_SECONDS` except for revision admission
(`REVISION_CREATE_TIMEOUT_SECONDS`) and [executing a named ingest job](README.md#execute-one-admitted-ingest-job)
(`EXECUTE_INGEST_JOB_TIMEOUT_SECONDS`). Job execution shares the client's
rate limit but gets only one attempt.

Connection failures before sending (`ConnectError`, `ConnectTimeout`) and
HTTP 429 share `IRONRAG_RETRY_MAX` retries. Document creation, revision submission
and visibility intents also use this budget for `503 database_contention` with
a matching body status. They resend the same payload and keys after a randomized
delay between half and all of the current backoff. Backoff starts at
`IRONRAG_RETRY_BACKOFF_SECONDS` and doubles per attempt. A 429 can specify
`Retry-After` instead. `IRONRAG_RETRY_MAX_SLEEP_SECONDS` caps either delay.
Only 429 pauses other requests from the same client, even on the last attempt.

The client rejects redirects and does not retry other 5xx responses or read, write
and protocol failures. An interrupted write may have reached IronRAG. The
connector reports the error and checks the remote state on the next sweep
before advancing the cursor.

For admitted operations the connector reads `GET /v1/ops/operations/{operationId}`
every `OPERATION_POLL_INTERVAL_SECONDS`. `OPERATION_POLL_BUDGET_SECONDS`
covers all reads, retries and waits. If this budget expires:

- A creation or revision is `deferred`. The connector keeps its receipt and
  does not apply the new source token. Dependents wait. A deferred dependent
  restores the primary cursor and prevents a parent census.
- A delete counts as an error. The connector retains the location for the
  next exact-key check.

A request timeout before the poll budget expires counts as an error, not
`deferred`.

After enumeration, the reaper has `REAPER_LIST_TIMEOUT_SECONDS` to list each
library and prefix. A timeout or request failure increments `reap_list_failures`
and skips that list without deleting its documents. A confirmed missing
library is not a listing failure.

### SQLite state

The connector uses WAL with `synchronous=NORMAL`. Each transaction commits
atomically, but SQLite does not sync every commit to disk.

- `cursor` records the last applied token and route for each `(kind, item_id)`.
  A matching token alone cannot prove that a required copy is readable.
- `document_location` records the external key, document ID and observation
  time for each copy in each library. When IronRAG accepts a request to hide
  an old copy, `move_pending` gives the interrupted move priority even if the
  source token changes. This flag never authorizes reuse of an earlier request
  or receipt. Committing the move, superseding the request, or removing or
  replacing the copy clears the flag.
- `parent_census` stores the `change_token` and `dependents_token` of the last
  verified set. `dependent_membership` records which parents still reference
  each dependent copy in each library.

`cursor.current_library_id` tells the connector where to look. It does not
identify a document. Only a verified create, revision or exact match on both
library and external key can add a `document_location`.

Before listing items, the connector snapshots each kind's cursor routes and
locations. Cleanup also checks current routing targets. `REQUIRED` writes and
deletes check the live cursor and locations as well. If a webhook changes a
row after the snapshot, cleanup defers rather than deleting the newer copy.

Moving a document preserves the old location. Under `POLICY`, `on_missing`
determines whether to keep that copy. A failed delete leaves the location for
retry. A scan that confirms absence clears only that location and a cursor
still pointing there. It cannot remove a cursor that has already moved.
For dependents, `on_missing=ignore` keeps the unclaimed copy, not the claim.

### Failure modes

| Symptom | Framework behaviour |
|---------|---------------------|
| `sync.census_incomplete` | `IncompleteCensusError` names the failed scopes. Finish queued work and skip cleanup. |
| `sync.enumeration_error` | Another listing error. Finish queued work and skip cleanup. |
| `sync.dependent_census_incomplete` | Skip dependent cleanup only. Refetch the affected parents on the next sweep. |
| A dependent is deferred | Restore the primary cursor. Keep the claim and record no new parent census. |
| A `REQUIRED` write fails or is deferred | Keep the accepted intents and cursor. [Check the receipt or retry the original request](#replacements-and-retries). |
| `exclusion=limited_visibility` | Count the decision in `skipped_limited_visibility` as well as `reaped` or `skipped_empty`. A later sweep can count the same exclusion without another deletion. |
| IronRAG returns 5xx or [runs out of retries](#ironrag-requests-and-timeouts) | Count the item in `errors` and continue. |
| A failed operation or HTTP 400 on upload admission carries `failureDisposition=content_unsupported` | Keep the item and increment `skipped_unsupported` (`sync.item_content_unsupported`). No other HTTP status qualifies. `failureCode` alone never permits a skip. |
| One of several deletes fails | Keep the outstanding locations and any relevant cursor. Cache absence only after all deletes succeed. |
| `409 duplicate_content` on create | `fail` reports an error. `skip` never adopts the conflicting document. Under `POLICY` it saves the cursor without a document ID. Under `REQUIRED` it checks the exact key, defers the item and leaves the cursor unchanged. |
| Source returns HTTP 429, 502, 503 or 504 | BookStack, Confluence and YouTrack apply their own retry limits and honor `Retry-After`. YouTrack also retries HTTP 500. |
| `PidfileBusyError` | The service, `--once` and `seed_cursor` take the same [exclusive lock](README.md#state-volume-permissions) before opening SQLite. The second writer exits. |

For a failed operation, a missing or unknown disposition, `retry_exhausted`
or `operational_terminal` counts as an error.

### Webhook handlers

In `webhook` and `both` modes, send a JSON object to `POST /webhook/{name}`.
The connector requires `ADMIN_BEARER_TOKEN` as a bearer token. A configured
source signature is an additional check, not an alternative to the bearer.
Malformed JSON or a value other than an object returns HTTP 400 before the
handler runs. An empty body is treated as `{}`.

The handler uses `Orchestrator.push_ref` for creates and updates and
`Orchestrator.delete_by_ref` for deletes. A delete event still follows the
kind's `on_missing` policy, even if the current route no longer resolves.
On HTTP 202 check `result.action`: the handler can ignore an event.
[Background cleanup](README.md#when-documents-disappear) runs separately.

### Adapter responsibilities

Implement the `SourceAdapter` protocol. The adapter handles source access,
retries and pagination and exposes routing fields through `routing_facts`.

- `parse_external_key(external_key(kind, id))` must return `(kind, id)`.
  Return `None` for another source's keys. The framework checks both directions
  before routing, fetching or mutating a document.
- Derive `change_token` from the source, never the sweep time.
- Set `SourceFetchDeferred.recheck_ref` only for a new `REQUIRED` snapshot
  of the same item. Its `change_token` must change and its `dependents_token`
  must stay the same. Never request a recheck instead of a required deletion.
- List primary items in `iter_items`. Return dependents with their parent,
  not as primary items. If the set is incomplete, defer the parent rather
  than dropping a member. See [cleanup](#cleanup).
- Use synthetic test data only. Do not copy hostnames, customer names or text
  from a real corpus.

## BookStack

Pages keep the key `bookstack:page:<id>` across renames. Attachments use
`bookstack:attachment:<id>` and inline images use `bookstack:image:<digest>`
with the first 16 hex digits of the content SHA-256. Shelves, books and chapters
provide routing context, not separate documents.

### Authenticated REST

Set `BOOKSTACK_TOKEN_ID` and `BOOKSTACK_TOKEN_SECRET`. The adapter uses
`/api/pages` summaries for routing and fetches more context for rules such as
`shelf`, `shelf_ids` and `tag`. Other routing fields include `page_id`,
`page_slug`, `name`, `book_id`, `book`, `chapter_id` and `chapter`.

The page token is `updated_at`. Before listing pages, the adapter reads
`/api/attachments` and hashes each page's attachment IDs and update times.
A changed attachment set triggers a fetch even if the page token is unchanged.
If the index fails, the sweep stops before processing pages or deleting copies.

`BOOKSTACK_PAGE_FORMAT` accepts `markdown` (default), `html`, `plaintext` or
`pdf`. All formats include attachments as dependents. Only the Markdown
export also supplies inline images. An unreadable attachment or image defers
the whole page. A successful response with non-image content does too.
BookStack's own 404 for an uploaded image excludes that image; a 404 for
the page export applies the page's `on_missing` policy.

`POST /webhook/bookstack` accepts `page_create`, `page_update` and
`page_delete` with a positive integer `related_item.id`. Other events or
invalid page IDs return `result.action=ignored`. When `BOOKSTACK_WEBHOOK_SECRET` is set,
send `X-BookStack-Signature` in addition to the [required bearer](#webhook-handlers).
Check the page's `on_missing` before relying on a delete notification.
Removing the page releases its claims; [cleanup](#cleanup) handles its
attachments and images separately.

### Guest polling

Set `BOOKSTACK_GUEST_POLLING=true`, `BOOKSTACK_PAGE_FORMAT=html` and
`RUN_MODE=poll`. Leave BookStack API credentials and webhook settings unset.
An API authentication failure never switches the connector to guest mode.

The adapter follows the public catalog and book contents. Each sweep reads
the public HTML, images and attachments again: the catalog provides neither
a change token nor an attachment index. A listed page that returns 404 is
deferred. Only a later complete listing can establish that it disappeared.
Unreadable books and rules that require `shelf`, `shelf_ids` or `tag` prevent
a complete census and block cleanup.

## Git repositories

`repos.yaml` selects repositories, branches and files. The adapter reloads
changes at the next sweep. `routing.yaml` maps admitted files to libraries
using `repo`, `branch`, `path`, `dir`, `ext`, `top_dir`, `repo_url` when
available, and fields from the repository's `facts` map.

1. For a remote, the Git CLI makes a bare clone with `--filter=blob:none`,
   then fetches `+refs/heads/*:refs/heads/*` with pruning on later sweeps.
   The per-repository lock protects clone and fetch. Persist
   `GITREPOS_CLONE_ROOT` (default `./repo-cache`) to reuse clones. For
   custom SSH ports, mount `/var/lib/ironrag-connector/.ssh/config`.
   A `local_path` uses local refs without fetching or reading uncommitted edits.
2. `git ls-tree -r -l -z` lists each branch. The adapter applies `include`,
   `exclude` and the smaller of `max_file_bytes` and `GITREPOS_MAX_FILE_BYTES`.
3. The [file ID](src/ironrag_connector/sources/gitrepos/mapping.py) is
   `<repo>:<branch>:<path>`. Each component is percent-encoded separately.
   Prefix the ID with `gitrepos:file:` for the external key. For example,
   `docs` on `main` at `guide/start.md` maps to
   `gitrepos:file:docs:main:guide%2Fstart.md`.
4. The change token is the blob SHA. An unrelated commit leaves it unchanged.
   When a fetch is needed, `git cat-file blob <sha>` reads the listed bytes.

### When a file disappears

| Condition | Result |
|---|---|
| Clone or fetch fails (`gitrepos.repo.ensure_failed`) | Mark all configured branches of that repository incomplete. |
| A configured branch is missing or `ls-tree` cannot be parsed (`gitrepos.branch.list_failed`) | Mark that branch incomplete. |
| A branch or repository is removed from `repos.yaml`, a glob excludes a file, or the file exceeds the size limit | Apply the `file` kind's `on_missing` policy after the next complete sweep. |
| A path is not UTF-8 | Log `gitrepos.tree.path_not_utf8`. The adapter cannot form a key. |
| A listed blob cannot be read | Defer the file and retain its copy. |
| A blob contains a NUL in its first 8000 bytes | Treat it as binary. Remove previously indexed text even under `on_missing=ignore`. |

Any incomplete branch blocks cleanup for the whole sweep. Other branches
can still publish updates. If a branch was intentionally deleted upstream,
remove it from `repos.yaml` to allow cleanup.

## YouTrack

YouTrack supports `RUN_MODE=poll` only. The connector lists articles before
issues and checks for missing IDs separately for each kind, only after both
lists are complete. A comment, attachment descriptor or issue link belongs
to its parent's Markdown document. It has no separate IronRAG key.

Set [comment policies](README.md#youtrack-permissions-and-routing) in
`routing.yaml`. The adapter reads the active policy during listing and fetch.
An unknown kind prevents startup or rejects the reload.

Disabling comments skips that kind's comment endpoint and omits comments
and their attachments. Unknown attachment ownership still blocks publication.
For issues, the adapter stops checking the comment count and hashes it as
`null` instead of an integer. Toggling the setting therefore changes every
issue token. For articles, it changes only tokens whose inputs change.

### Stable snapshots

The adapter checks the YouTrack account before listing articles and again
after yielding the issues. If the account changes or the sweep stops early,
already yielded items may have been processed. The incomplete list cannot
justify deleting unseen documents.

The client uses `$top` and `$skip` until it receives an empty page. Duplicate
IDs or a page that makes no progress abort the sweep. Each of the
`YOUTRACK_SNAPSHOT_VALIDATION_PASSES` passes (default: two) must return the
same article IDs and listing tokens, or the same set of immutable `Issue.id`
values for issues. `/api/issues` uses `sort by: created asc, {issue id} asc`
so ordinary edits do not move issues between pages. A project move can still
change the readable issue ID.

During enumeration, two consecutive normalized reads of comments, attachments,
links and link targets must match. If none match within the pass limit, the
adapter skips only that article or issue. After verifying the account, it
reports the skipped IDs in `sync.census_incomplete` as
`article:<id>` or `issue:<id>`. The sweep keeps unseen copies and reports
`census_complete=false` and `slo_met=false`. A single-item read still raises
`YouTrackRelatedSnapshotError`.

If enumeration stops early, check `error_type` in `sync.enumeration_error`:

| Error | What to check |
|---|---|
| `YouTrackArticleSnapshotError` | An article appeared, disappeared or changed between passes. |
| `YouTrackIssueSnapshotError` | The set of issue IDs changed between passes. |
| `YouTrackPaginationError` | A page repeated IDs or made no progress. |
| `YouTrackHttpError` | YouTrack returned an HTTP error. |
| `YouTrackTransportError` | The client exhausted its retries without a response. |

After validating the issue list, the adapter checks new issues first. It then
resumes interrupted moves where the old copy is hidden but the new one has
not been confirmed. All other issues follow. Within each group, the oldest
check comes first, using the latest `document_location.observed_at` across
libraries. Ties keep the listing order. A restart changes the order, not
which issues are checked. An observation alone does not prove publication.

The adapter rechecks each item before writing. Access can still change
between a YouTrack read and an IronRAG write. Cleanup cannot replace
authorization at query time.

The article list supplies the initial ancestry. During `fetch()`, the adapter
reads `id,parentArticle(id),visibility($type)` for each ancestor again. Only
`parentArticle: null` marks the root. A missing ancestor, wrong ID, malformed
descriptor, unknown visibility or cycle requires deletion. Transport and
server errors leave the decision for a later sweep.

### Identity and diff

|                | article                                     | issue                                |
| -------------- | -------------------------------------------- | ------------------------------------- |
| Source identity | YouTrack database `Article.id`               | YouTrack database `Issue.id`          |
| IronRAG identity | `youtrack:article:<Article.id>`             | `youtrack:issue:<Issue.id>`           |
| Citation URL   | `<YOUTRACK_BASE_URL>/articles/<idReadable>`  | `<YOUTRACK_BASE_URL>/issue/<idReadable>` |
| MIME           | `text/markdown`                              | `text/markdown`                       |

`youtrack-composite-v<projection-version>:<sha256>` hashes source timestamps,
summary, project and user metadata, tags, access decisions, related items
and projection version. Issues also include configured fields and
`commentsCount`. The digest does not include the parent body itself.
Comments sort by `(created, id)` so response order does not affect the token.
Bump the version when field selection, visibility rules or Markdown change.
This changes every article and issue token.

The Markdown starts with a heading and source metadata. Issue fields precede
the description. Attachments, links and comments follow the body. Clearing
the body leaves the heading and metadata, so the new revision replaces the
old text. Replacement metadata comes from the current request, not the
previous revision.

### Field admission

Each requested REST field needs an exact entry in
[`field_contract.py`](src/ironrag_connector/sources/youtrack/field_contract.py).
The contract test checks the actual field selectors. `SourceItemRef.raw`
keeps only `_ironrag_projection` for access and child comparisons during
`fetch()`, not the parent body or custom-field values.

The client requests only names from `YOUTRACK_CUSTOM_FIELDS` through
`customFields`. The adapter discards other fields before reading their values.
In `routing.yaml`, use the exact name, for example `"custom_field:Product / Area"`.
There are no aliases. Scalars become strings, lists become sorted lists of strings
and identity objects use `login`, then `name`, then `id`. A null field adds
no routing fact. An unexpected shape raises an error.

- Comments include ID, author login, timestamps, pinned state and text.
  The parent attachment list includes comment attachments. `attachment.comment.id`
  places each descriptor under its comment or the parent, never both.
- Each eligible attachment contributes its ID, name, MIME type, size and
  timestamps. The connector omits drafts, removed or restricted attachments,
  binary content, thumbnails and download URLs.
- The connector skips user profiles and email, reactions, voters, watchers,
  work items, previews, rendered HTML and external integration records.
  Tag names can affect scope and routing. Tag sharing does not prove access.

### Scope: project filters and the tag gate

`YOUTRACK_PROJECTS`, `YOUTRACK_EXCLUDE_PROJECTS` and
`YOUTRACK_INCLUDE_ARCHIVED_PROJECTS` apply to articles, issues and linked
issues. If `YOUTRACK_REQUIRE_TAG` is set, each must also carry that exact
tag. The adapter checks scope during listing and fetch. It omits links to
out-of-scope issues even when the connector account can read them.

Use `project_id` for routes that should survive a project rename. `project`
and `project_short_name` use the current short name; `project_name` uses
the current display name.

### Visibility and target audience

Verify [source and target permissions](README.md#youtrack-permissions-and-routing)
before enabling the route. Every parent and every article ancestor must have
`UnlimitedVisibility`. Project and field permissions still apply.

The adapter omits restricted comments, link targets and attachments, and
deleted issue comments. Missing, malformed or unknown visibility in the
parent chain or related collections requires deletion of the parent document.
When issue comments are enabled, `Issue.commentsCount` must be a nonnegative
integer and match the number of comments returned. Articles have no independent
count. Two identical reads cannot prove the account sees every comment.

### Fetch outcomes

| Result | Meaning |
| ------ | ------- |
| `SourceFetchMaterialized(REQUIRED)` | Recheck the [creation receipt](#confirming-a-required-creation) or [replacement](#replacements-and-retries) before advancing the cursor. An accepted intent keeps the previous revision hidden if publication fails. |
| `SourceFetchDelete(REQUIRED)` | A listed parent became unreadable, a previously readable child disappeared or became restricted during fetch, or the issue comment count no longer matches. Delete even under `on_missing=ignore`. |
| `SourceFetchDeferred` | Keep the document and cursor if the item leaves scope, routing changes or the source cannot confirm the snapshot. |

If an issue or article changes after listing, the connector can read it
once more before writing (`orchestrator.fetch_recheck`). Both snapshots must
identify the same item and have different nonempty `change_token` values.
The route, policy and `dependents_token` must match. The connector rechecks
access and related content. A second change defers the item. Loss of access
still requires deletion.

Only a complete census can establish absence from the listing. For example,
if an issue lost its required tag during fetch, the next complete sweep
confirms its absence and removes all exact-key copies. [Single-item runs](README.md#one-youtrack-item)
skip this cleanup but still recheck access before writing.

### Request cost and signals

After the census passes, the connector reads each eligible parent's related
collections at least twice. Each non-empty issue link bucket adds a request.
Size `YOUTRACK_PAGE_SIZE`, `YOUTRACK_MIN_REQUEST_INTERVAL_SECONDS` and
`SYNC_INTERVAL_SECONDS` against the full sweep, not a single page.

`rate_limited_responses` counts IronRAG responses, not YouTrack responses.
Check the source logs for 429 and `youtrack.retry` for retries. A 429 pauses
other calls to the same source, even if the request has no retries left.
For slow sweeps, check deferred parents, unstable reads, rendered bytes and
comment counts before tuning the interval. Keep the consecutive-read check.

## Confluence

The [Confluence connector](deploy/confluence/OPERATIONS.md) uses
`confluence:<kind>:<id>` for pages and attachments. A page's change token
tracks its version. Its `dependents_token` tracks attachment IDs and versions
grouped by `container` page. Once per sweep, the adapter lists `type=attachment`
in the selected spaces without applying the custom page CQL. An index failure
stops enumeration.

- `CONFLUENCE_INCLUDE_ATTACHMENTS=false` skips the index and gives every page
  an empty attachment set. Files over `CONFLUENCE_ATTACHMENT_MAX_BYTES` are
  excluded when attachments are enabled.
- An unreadable attachment list, a failed download or an empty download defers
  the page and preserves its previous set.
- A page with attachments but no body gets an HTML attachment index.
  If neither body nor eligible attachments remain, deletion is `REQUIRED`.
  A missing page instead follows `on_missing`.
