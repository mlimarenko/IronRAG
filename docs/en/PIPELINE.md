# Documents: import, search and restore

## Check the result

A successful upload means the server accepted the data. Check text, vectors
and graph readiness separately. In `GET /v1/ingest/attempts/{attemptId}`,
look at `readiness`:

| Field | What is ready |
| --- | --- |
| `textReady` | Revision text |
| `vectorReady` | Search vectors |
| `graphReady` | Graph of facts and relationships |

For example, `attempt.failure_code = graph_degraded` can accompany a
`succeeded` attempt and a `completed` job. The text is readable but the graph
is not ready. Check `readiness.graphState` and `graph_refresh` before
reprocessing the entire document.

For a background operation, request `GET /v1/ops/operations/{operationId}`.
Check `status` and, on failure, `failureCode`. `superseded` with
`publication_withheld` means this replacement was not published.

Before retrying a replacement, compare `revisionAdmission.requestFingerprint`
with the receipt. A `null` value in `revisionAdmission.enrichmentScope` means
the request omitted the plan. Do not send `full` instead under the same key:
the processing is the same, but the requests differ. `text_and_embedding`
skips the summary and graph. Without `revisionAdmission`, the response does
not establish the original plan.

## Import data

| Action | Request |
| --- | --- |
| Create a document from JSON metadata or upload a file as `multipart/form-data` | `POST /v1/content/libraries/{libraryId}/documents` |
| Replace a file or text, or append text | `POST /v1/content/documents/{documentId}/revisions` |
| Change or clear the document hint | `PATCH /v1/content/documents/{documentId}` |
| Reprocess a source | `POST /v1/content/documents/{documentId}/reprocess` |
| Reprocess a batch | `POST /v1/content/documents/batch-reprocess` |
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
for the outcome.

For batches, send `documentIds`. The `202` response includes `batchOperationId`
and `total`. Use that ID to check the parent operation. Its `progress` counts
existing child operations: `total`, `completed`, `failed`, `inFlight`.
While the server creates children, `progress.total` may be smaller than the
batch. Zero active children does not prove completion.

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

Submit questions to `POST /v1/query/sessions/{sessionId}/turns`. The web app
and [MCP](./MCP.md) use the same text, vector and graph search. Follow the
citations to check an answer against its sources.

Both `GET` and `PUT` on `/v1/catalog/libraries/{libraryId}/retrieval-config`
require library write access. `lexical.textSearchConfig` selects a PostgreSQL
full-text search configuration. It defaults to `simple`. For example,
`english` applies English stemming. A name missing from `pg_ts_config`
returns HTTP 400.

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
