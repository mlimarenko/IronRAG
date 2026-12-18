# Documents: import, search and restore

## Check the result

Open **Readiness** on the library dashboard:

- **Answer-ready** groups all documents by status. Its count can differ from
  **Available to read**: during reprocessing (`status: "processing"`) the
  previous text may still be readable.
- **Graph-ready** appears once a document is ready. It counts documents, not
  relationships. Full coverage requires ready vectors and graph data, plus a
  document node backed by evidence from the current readable revision. Other
  answer-ready documents appear under **Missing some or all relationships**.

Hover over a segment for its count and percentage. Click the bar and select
a status to list matching documents. Click a row to open a document or a
column header to change the sort order.

### Check through the API

For document counts and graph coverage, call
`GET /v1/knowledge/libraries/{libraryId}/summary`. Check `graphStatus` and
`graphReadyDocumentCount`. The dashboard requires [different permissions](./IAM.md#check-library-access).

| Question | Request | What to check |
| --- | --- | --- |
| How many ready documents lack full graph coverage? | `GET /v1/ops/libraries/{libraryId}/dashboard` | In `documentMetrics`, subtract `graphReady` from `ready`. Unlike `graphSparse`, this difference includes documents still awaiting graph processing. |
| Which documents are they? | `GET /v1/content/libraries/{libraryId}/documents?indexing=graph_gap` | `readableRevisionId` identifies the published revision. `status` describes processing; `readiness` describes what you can use. |
| Did the replacement go live? | `GET /v1/ops/operations/{operationId}` | `ready` confirms text publication, not vector or graph readiness. `superseded` with `failureCode: "publication_withheld"` means the replacement was not published. |
| What did the worker finish? | `GET /v1/ingest/attempts/{attemptId}` | Check `textReady`, `vectorReady` and `graphReady` separately under `readiness`. |

Check `graph.status` in the same dashboard response. Even with full document
coverage, the library graph can lag behind (`stale`). In that case,
[MCP search and read](./MCP.md#working-with-sources) omit entity and relation
references.

`attempt.failure_code = graph_degraded` can accompany a `succeeded`
attempt and a `completed` job. The text is readable. Check `readiness.graphState`
and the `graph_refresh` job before reprocessing the document.

If a retry is already scheduled, do not upload the file again. For the current
readable revision, the worker requests only missing vectors for the active
profile. If the worker could not save a response, the provider may charge again.

Before retrying a replacement, compare `revisionAdmission.requestFingerprint`
with the receipt. A `null` value in `revisionAdmission.enrichmentScope` means
the request omitted the plan. Do not send `full` instead under the same key:
the processing is the same, but the requests differ. `text_and_embedding`
skips the summary and graph. Without `revisionAdmission`, the response does
not establish the original plan.

### Graph size

In `GET /v1/ops/libraries/{libraryId}/dashboard`, `graph.nodeCount` includes
document nodes. `graph.edgeCount` counts directed edges and
`graph.relationCount` counts distinct edge types. Three edges of one type give
`edgeCount: 3` and `relationCount: 1`. The dashboard does not load the edge list.

When `graph.status` is `stale`, the counts include only data backed by current
sources. The graph may be incomplete. `graph.updatedAt` tells you when the graph
snapshot was saved (`null` if none exists). `graph.readinessSummary.updatedAt`
tells you when the summary was calculated.

## Import data

| Action | Request |
| --- | --- |
| Create a document from JSON metadata or upload a file as `multipart/form-data` | `POST /v1/content/libraries/{libraryId}/documents` |
| Replace a file or text, or append text | `POST /v1/content/documents/{documentId}/revisions` |
| Change or clear the document hint | `PATCH /v1/content/documents/{documentId}` |
| Reprocess a source | `POST /v1/content/documents/{documentId}/reprocess` |
| Import a page or crawl a site | `POST /v1/content/web-runs` |

JSON document creation accepts metadata only. To write text, create a revision:

- `mode: "append"`: send `baseRevisionId` and `appendedText`. The server
  copies the current hint. Do not send it in the request.
- `mode: "replace"`: send `fileName` and `markdown`. To check for concurrent
  edits, include `baseRevisionId` and the current `documentHint` (or `null`).
  Without `baseRevisionId`, the server does not compare versions.

Change the hint separately. `PATCH` requires `documentHint`: a string sets
the hint and `null` clears it. To avoid overwriting another edit, include
the `revisionId` and `documentHint` you read in the `base` object.
For protected replacements, the visibility intent determines the metadata.
You cannot change it with `PATCH`.

You can edit a stored UTF-8 text file. When you save, the editor sends
`baseRevisionId`, the file name, MIME type, title, language, source URI and
saved hint. If there is a conflict, copy your edits from the draft
and reopen the document.
Extracted text from PDFs, office documents and web pages is read-only.

Starting a web import or requesting cancellation with
`POST /v1/content/web-runs/{runId}/cancel` returns `202` and a `runId`.
This confirms acceptance. Check `runState` with `GET /v1/content/web-runs/{runId}`
for the outcome. Canceling discovery in the queue does not stop page jobs
already queued. Canceling one page leaves the others alone. To stop the entire
import, cancel it by `runId`. Documents already admitted are preserved.

### Batch commands

The header checkbox selects documents on the current page. Your selection
persists across pages and clears when you change the search or filters.
After a partial cancellation, documents with failed or unconfirmed results
remain selected.

- If the status request fails or pauses, click **Try again**. This checks
  the status without resending the command.
- If the response does not confirm the result, for example because the counts
  disagree, only **Dismiss** is available. Check the document status before
  sending the command again.

In the API, send 1 to 100,000 IDs in `documentIds`. For deletion and
reprocessing, select documents from one library.

| Action | Request | Response |
| --- | --- | --- |
| Cancel processing | `POST /v1/content/documents/batch-cancel` | `200`: result for each document |
| Delete documents | `POST /v1/content/documents/batch-delete` | `202`: request accepted |
| Reprocess documents | `POST /v1/content/documents/batch-reprocess` | `202`: request accepted |

For cancellation, match `results` by `documentId`, not by position.
`cancelledCount` and `failedCount` count documents. A row with `success: true`
can have `jobsCancelled: 0`, meaning no jobs were canceled.

After a `202`, use `batchOperationId` in `GET /v1/ops/operations/{operationId}`.
The batch succeeded if `status: "ready"` and `progress.completed` equals
`total` from the `POST` response. Check `progress.failed` for failures.
`progress.total` counts only child operations created so far, so `inFlight: 0`
does not prove completion. If the status check fails, retry the `GET`.

### When to retry

Check `code` in the `application/problem+json` response. Keep the same
idempotency key and payload on retries.

| Response | Action |
| --- | --- |
| `503 database_contention` | Wait before retrying. |
| `409 conflicting_mutation` | Wait for the previous operation to finish. Check that the base revision and visibility intent are still current. |
| `409 visibility_binding_conflict` | Read the document again and check the revision and hint. For a protected replacement, also check the file and metadata against the visibility intent. |
| `409 idempotency_conflict` | Compare the request with the original. A different plan or payload needs a new key. |
| `409 conflict` | Check whether the library is archived. For web imports, also check whether another request used the same key. |
| `503 source_unavailable` | Restore the stored source or resync it from the upstream system. |
| `503 web_source_unavailable` | Reprocessing could not fetch the page. Retry later. |
| `503 document_projection_converging` | Wait for the document projection to update, then retry. |

For document and web import requests, PostgreSQL waits up to 2 seconds per
admission lock, including the storage lock before a file write. A shorter
`lock_timeout` still applies. This is not a deadline for the entire request.

If the first replacement request returns `503 database_contention` or
`409 conflicting_mutation`, the server did not accept it. If the first
response was lost, a rejected retry cannot rule out earlier acceptance.

If an external key points to an incomplete record without a source, uploading
the file again can preserve the document ID. The server checks stored metadata,
type and file bytes. A `storageKey` or claimed checksum alone is insufficient.
On `409 document_admission_incomplete`, retain the pending request. This is
not a confirmed duplicate.

## Formats and recognition

IronRAG accepts text, Markdown, RST, code, JSON, JSONL/NDJSON, YAML, TOML,
PDF, DOCX, PPTX, images, CSV, TSV, XLS, XLSX, XLSB, ODS and web pages.
Video is unsupported. Files live on a volume or in object storage. PostgreSQL
with pgvector stores search data and the graph.

- Xberg extracts native text and structure, converts HTML and renders pages.
  IronRAG selects the main web content and images. Calamine preserves the
  boundaries of named XLSX tables.
- The worker saves completed PDF batches and reuses matching batches after
  an interruption. `IRONRAG_XBERG_PAGE_BATCH_SIZE` defaults to 10 pages
  (maximum 64). `IRONRAG_XBERG_TIMEOUT_SECS` limits one request to the
  extraction process (default and maximum 300 s).
- Native text needs no Vision model. For scanned pages and rasters,
  configure [the `extract_text` binding](./AI-BINDINGS.md). Xberg runs no
  local OCR model. `IRONRAG_RECOGNITION_DEFAULT_RASTER_IMAGE_ENGINE` accepts
  only `vision`. Send `{"rasterImageEngine":"vision"}` to
  `PUT /v1/catalog/libraries/{libraryId}/recognition-policy`.

## Search

The assistant and [MCP](./MCP.md#working-with-sources) search text, vectors
and the graph. Follow the citations to check an answer against its sources.

Both `GET` and `PUT` on `/v1/catalog/libraries/{libraryId}/retrieval-config`
require library write access. `lexical.textSearchConfig` selects a PostgreSQL
full-text search configuration. It defaults to `simple`. For example,
`english` applies English stemming. A name missing from `pg_ts_config`
returns HTTP 400.

### Conversations and interrupted answers

1. Choose a conversation from `GET /v1/query/libraries/{libraryId}/sessions`
   or send `POST` to the same URL with `{}` to create one. Use the `id`
   from the `201` response.
2. Send `POST /v1/query/sessions/{sessionId}/turns` with `contentText`.
   Keep the same `sessionId` for follow-up questions.
3. The default response is JSON. To stream it, set `Accept: text/event-stream`.
   Save the `x-ironrag-query-execution-id` header and read `assistant_turn`
   events until `completed` or `failed`.

If the stream breaks, use the header ID in `GET /v1/query/executions/{executionId}`.
Do not repeat the `POST`: resubmitting the question can [incur charges](./BILLING-COSTS.md#cost-of-an-assistant-turn).
Without the execution ID, do not assume the last message is your answer.

- Retry a `404` on the `GET` only before the first successful read. While
  `execution.lifecycleState` is `accepted` or `running`, the reply is pending.
- On `failed` or `canceled`, stop. Check `execution.failureCode`.
- On `completed` or `recovered`, match `execution.id` to the header and
  `conversationId` on the execution and both turns to `sessionId`. In `execution`,
  match `requestTurnId` and `responseTurnId` to `requestTurn.id` and `responseTurn.id`.
  Check that `responseTurn.executionId` matches `execution.id`.

Use the nonempty `responseTurn.contentText` only if all IDs match. It may be
a clarification or a refusal. Check `answerDisposition` and `verificationState`.

The list shows up to five recently updated conversations per library, not
per user. Creating a conversation, including in Golden, can delete older ones
and their messages. Save important answers first. `grounded_answer` conversations
count separately and never appear in the list, even when the web assistant
calls the tool.

## Source visibility and replacement

Ordinary reprocessing keeps the published revision visible until its
replacement succeeds. The worker checks source size and SHA-256. Appending
text requires the current `baseRevisionId`. To hide the old version
immediately, submit a separate visibility intent:

1. Check for `contentVisibilityContract: "visibility-intent/2"` in
   `GET /v1/version`. Do not submit visibility-dependent work without it.
2. Send `POST /v1/content/documents/{documentId}/visibility-intents`.
   Include `idempotencyKey`, `sourceIdentity`, the required
   `materializationToken` field (`null` is valid) and the full `replacement`
   object: `checksum`, `byteSize`, `mimeType`, `fileName`, `title`,
   `languageCode`, `sourceUri`, `documentHint`. Metadata does not carry over
   from the previous revision.
3. Acceptance hides the published revision. Send the returned `visibilityIntentId`
   with the matching replacement. The server publishes the text once it is
   readable, provided the revision is bound to this intent and its number
   exceeds the recorded floor. Publication does not wait for vectors or the graph.

To resume a pending file replacement, reread the source and check all copies.
Send `visibility_intent_id`, `idempotency_key` and `pending_intent_operation_id`
(the receipt's `asyncOperationId`) in the multipart request. Only the original
caller can submit a new replacement this way. The operation must be `ready`,
the intent must still be current, the document must have no active or readable
revision, and no other active copy in the workspace may share its external key.

If the response was lost, retry with the same key and payload. An exact retry
returns the original receipt. Changing the condition or enrichment plan
while reusing the key causes a conflict.

The fingerprint is `v1:sha256:` followed by the SHA-256 of the normalized
identity encoded as compact UTF-8 JSON. Object keys are sorted by UTF-8 bytes
at each level, arrays keep their order and numbers are integers.
`visibilityPolicy` and `visibility_policy` are rejected.

Public reads and search use `content_current_revision`, not revision history.
The filename comes from the published source descriptor. Protected metadata
changes require a replacement. `DELETE` accepts `Idempotency-Key`. An exact
retry returns the original operation; reusing the key for another document
causes a conflict.

## Library backup and restore

Only system administrators can export and restore libraries and workspaces.
An archive with `blobs` includes restricted and pending source files. Protect
it like the original storage.

A snapshot preserves text visibility and the state of vectors and the graph,
but not the ingest queue. Import does not resume unfinished jobs. If you need
vectors or the graph, wait until they are ready before exporting.

```http
GET /v1/content/libraries/{libraryId}/snapshot?include=library_data,blobs
```

Save the `.tar.zst` containing `manifest.json`, database rows and files.
To restore, submit the archive as the raw request body, not `multipart`:

```http
POST /v1/content/libraries/{libraryId}/snapshot?overwrite=reject
Content-Type: application/zstd
```

`reject` protects a populated library from overwrite. Use `replace` only
to replace existing data intentionally. Restoring to a second library while
the source exists in the same deployment fails with `snapshot_source_already_present`.

The `202` response contains `operationId`. Wait for `ready` or `failed` at
`GET /v1/ops/operations/{operationId}`. On success check
`resultJson.postgresRowsByTable`, `blobsRestored`, `blobsVerified` and
`unverifiableBlobs`. On failure inspect `failureCode`.

The reader accepts archive schema **6**. It checks the inventory, references,
revision ownership, fingerprints and visibility rules before writing.
Restore does not expose restricted sources. On `snapshot_unsupported_schema_version`,
keep the original archive and the application version that created it.
Restore with that version in isolation, apply the relevant
[schema transitions](./CLI.md#schema-rollout) including `vision-recognition-schema`,
then export schema 6 with the current version.
