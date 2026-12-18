# IronRAG MCP

[Overview](./README.md) | [Русский](../ru/MCP.md) | [IAM](./IAM.md) | [CLI](./CLI.md)

Connect over Streamable HTTP. For a local installation, use:

- Search and answers: `http://127.0.0.1:19000/v1/mcp`.
- Diagnostics and administration: `http://127.0.0.1:19000/v1/mcp/diagnostics`.

For a remote installation, substitute your server address. The protocol server
name is `ironrag-mcp-memory`; the client configuration uses `ironrag`.

Create an API token in `Admin -> Access`, grant only the needed scope, and copy
the client configuration from `Admin -> MCP`. Send
`Authorization: Bearer <token>` on every request. Keep the token out of logs
and model context; use the client's supported secret mechanism.

## Transport and discovery

- Both endpoints use protocol version `2025-11-25`.
  `initialize` returns `Mcp-Session-Id`; all later `POST`, `GET` and `DELETE`
  requests must include it and `Mcp-Protocol-Version: 2025-11-25`. A client that
  cannot use the version returned by `initialize` should disconnect.
- `POST` carries JSON-RPC. With `Accept: application/json` the response is JSON;
  advertising both `application/json, text/event-stream` selects a single SSE
  message. Notifications have no `id` and receive `202 Accepted`.
- `notifications/cancelled` with `params.requestId` and optional `reason`
  requests cancellation of an in-flight tool call owned by the same session and
  principal. `202` acknowledges the notification, not completion or rollback.
  `GET` returns an SSE `: ready` comment, not a replay of a lost result.
  `DELETE` terminates the owned session and requests cancellation of its work;
  repeat cleanup is idempotent while its tombstone remains active.
- Native clients may omit `Origin`. If sent, exactly one normalized ASCII origin
  must match `IRONRAG_FRONTEND_ORIGIN` or `IRONRAG_OPENAPI_PUBLIC_ORIGIN`.
- Use `tools/list` to get the schemas available at this endpoint with your
  permissions. Authenticated HTTP clients can also call `GET /v1/mcp/capabilities`
  for answers or `GET /v1/mcp/diagnostics/capabilities` for diagnostics.

The server also supports `resources/list`, `resources/read`,
`resources/templates/list` and `notifications/initialized`. The resources
`ironrag://manifest` and `ironrag://typescript` describe the tools available
to the caller. Templates and resource subscriptions are not supported. Tool
arguments use camelCase. For `workspace` and `library`, use the `ref` returned
by `list_workspaces` and `list_libraries`: `<workspace>` and `<workspace>/<library>`.

## Check the result

`tools/call` can fail even with HTTP 200. Check the JSON-RPC response for
`error`, then check `result.isError`. If it is `true`, look for the cause in
`result.structuredContent.errorKind`.

For example, `list_documents` can appear in `tools/list` but return
`unauthorized` for a particular library. This is a denial, not an empty list.
Check the `ref` and the scope of the token's `document_read`, `library_read`,
`library_write` or `workspace_admin` grant. `query_run` alone is not enough.
[Find the call in the access and audit logs](./OBSERVABILITY.md#correlation).

## Tools and access

Both endpoints can expose `get_caller_context`, `list_workspaces`,
`list_libraries`, `grounded_answer`, `search_documents`, `read_document`,
`count_word_occurrences`, `list_documents`, `view_document_image`,
`search_entities`, `get_graph_topology`, `list_relations`, `get_communities`,
`get_runtime_execution`, `get_runtime_execution_trace`, `get_web_run` and
`list_web_run_pages`.

`view_document_image` requires a vision-capable Agent binding. Pass `documentId`.
If you supply `chunkId`, it must belong to that document's current readable
revision. External clients receive the original in `data` (Base64) and
`imageUrl` (data URL). `maxBytes` applies before encoding and defaults to
4 MiB, with an 8 MiB ceiling.

The portal assistant sends PNG, JPEG or WebP images to the model as attachments.
The tool's debug history retains metadata without the image bytes. The portal
checks permissions and the revision before each send, including retries.
An image alone cannot verify a text quotation.

Diagnostics additionally exposes, subject to grants:

- Catalog: `create_workspace`, `update_workspace`, `create_library`,
  `update_library`
- Documents: `create_documents`, `create_document_revision`,
  `delete_document`, `get_operation`
- Web ingestion: `submit_web_run`, `cancel_web_run`
- Ingestion: `list_connector_sources`, `list_ingest_jobs`, `get_ingest_job`,
  `retry_ingest_job`, `cancel_ingest_job`
- IAM: `list_iam_tokens`, `mint_iam_token`, `update_iam_token`,
  `revoke_iam_token`, `get_principal_access`

Ingest history requires an applicable library grant of `connector_admin`,
`library_read`, `library_write`, `document_read`, `document_write`, `ops_read`
or `workspace_admin`. Retry and cancel require `connector_admin`,
`library_write` or `workspace_admin`, subject to the caller's write role.
Canceling a web discovery or page job requires `library_write` or `workspace_admin`;
`connector_admin` alone is not enough. IAM tools require a system administrator.

`get_caller_context` takes no arguments and returns only the validated session's
`sessionFingerprint` and `owner.principalId`, for financial-scope admission.
It returns neither a token nor another caller's identity.

## Grounded answers

Pass `query` (up to 4,000 characters) and the full library `ref` as `library`
to `grounded_answer`. Omit `library` only if you can query exactly one library.
Queries require `query_run`, `library_write` or `workspace_admin` in scope.

The tool starts a [separate conversation](./PIPELINE.md#conversations-and-interrupted-answers)
after checking library access and, when required, permission for a follow-up.
To continue a conversation, pass up to 20 prior messages in chronological
order in `conversationTurns`. Each needs `role` (`user` or `assistant`) and
`content` (up to 1,200 characters). Without history, make the question self-contained.

### Interpret the answer

After [checking the call](#check-the-result), read `result.structuredContent`.

| Signal | Action |
| --- | --- |
| `clarification.required: true` | Ask the user `clarification.question`, even with zero or one candidate. |
| `finalAnswerReady: true` | A factual answer is ready (`readiness.answerDisposition: "factual_ready"`). Check `answerBody` against the sources. Keep `mustPreserveSpans` verbatim. |
| `readiness.answerDisposition: "safe_fallback"` | The turn ended without a factual answer. |
| Any other result | Check `readiness.failureCode` and `sequenceBudget`. `readiness.completionRequired: false` alone does not establish readiness. |

The default `responseProfile: "compact"` returns `referenceSummary`, warnings,
`answerCandidateSummary.candidates` and a `semanticVerification` summary when
available. Only this profile accepts `maxReferences` (1 to 8, default 8).
If `preserveSpanSummary.truncated` is `true`, the list of spans to quote
verbatim is incomplete.

For `executionDetail` and `answerCandidates`, request `responseProfile: "full"`
or `includeDebug: true` without explicit `compact` on the first call.
Compare `checkedAnswerSha256` and `visibleAnswerSha256` in
`executionDetail.semanticVerification`. A mismatch means the check covered
different text. A failed or missing check does not confirm the answer.
Compose the final answer from the sources, not the candidate list.

### If the answer never arrives

Use `runtimeExecutionId` with `get_runtime_execution` or `get_runtime_execution_trace`.
Use `executionId` to [check charges](./BILLING-COSTS.md#cost-of-an-assistant-turn).
Reading history requires `query_run`, `document_read`, `library_read` or
`workspace_admin` in scope. `library_write` alone is not enough. The server
also checks access to the data used by the query.

The server may finish after a disconnect. Without `executionId`, report the
outcome as unknown. Do not resubmit the question. JSON-RPC request and MCP
session IDs cannot identify the execution.

Make at most one follow-up with `sequenceAttempt: 1`, only if the original
response allows it in `sequenceBudget.remainingCalls`. If financial scope is
required, you also need `result._meta["piping.space/grounded-repair"]`. Copy
its `token` to `params._meta["piping.space/grounded-repair"]` with the same
session, library, question and ordered turns. The token expires after three
minutes or at the grant cutoff, whichever comes first. Never log it or send
it to a model.

## Working with sources

Use `structuredContent` for the result. `content[].text` may contain only a
preview. `search_documents` returns the best matches. An empty result does
not prove that the text is absent from the library.

With `readabilityState: "readable"`, you can read the document even if vector
indexing or graph extraction failed. In both `search_documents` and `read_document`,
check `graphCoverageKind` and the optional `statusReason`. The value
`readinessKind: "readable"` alone does not mean processing is still running.

1. Check `excerptKind`: `document_content` points to published text, while
   `metadata` matches only the document's metadata.
2. Call `read_document` with `documentId`, `latestRevisionId` as
   `expectedRevisionId` and, if present, `suggestedStartOffset` as `startOffset`.
   On `stale_revision`, search again: the previous revision is no longer published.
3. While `hasMore` is true, use `continuationToken` to read the next window.
   A complete read covers every Unicode character from offset zero to
   `totalContentLength` without gaps.

Both tools return references only with `includeReferences: true`.
`chunkReferences` covers matching chunks in `search_documents` and the entire
revision in `read_document`, not just the current window. Reprocessing can
change the references without changing `latestRevisionId`.

Each of the following lists has up to 8 entries per search hit or 16 per read:

- `technicalFactReferences` lists facts supported by `chunkReferences` first,
  followed by other facts from the revision.
- `evidenceReferences` cover the whole revision. Check claims against the source
  text: the evidence may fall outside the excerpt.
- `entityReferences` identify entities in the selected chunks.
- `relationReferences` identify relations between entities supported by the
  returned evidence. They exclude links to the document itself.

For `list_documents`, keep the same library and filters across pages. Restart
if a changed inventory causes a conflict.

### Why graph references are missing

Check `graphStatus` in `get_graph_topology`. With `stale`, the tool shows
an earlier graph. `search_documents` and `read_document` return revision
evidence but omit `entityReferences` and `relationReferences`. The
`graphReadyDocumentCount` in `list_libraries` measures
[document coverage](./PIPELINE.md#check-the-result), not graph freshness.

In `get_graph_topology`, `limit` caps entities. Even with `limit: 1`,
`documents` can contain hundreds of sources. The default limits are 200
entities and 500 relations. A relation can appear only if both endpoints are
in the selection. Under `truncation`, `entitiesTruncated` and `relationsTruncated`
are `true` for incomplete lists. `totalEntities` and `totalRelations` give
the counts before selection.

### Image descriptions

When reading an image, `read_document` may call the model bound to `extract_text`.
Each call can incur a charge, including when you request the next window.
The description appears in `visualDescription` and does not affect text offsets.
If dispatch is denied, the read fails with `provider_admission_refused`.

### Counting occurrences

`count_word_occurrences` counts Unicode whole-word occurrences with simple
case folding and the distinct documents containing the word. `total` and
`matchingDocuments` are exact only when `complete: true`; otherwise they are
`null`. Each page repeats the totals for all authorized documents. Do not
add them across pages.

For text files and structured records, the tool reads the original UTF-8
text, including syntax. For HTML, office documents, PDFs and images, it
counts words in the extracted text. `complete: true` confirms a full scan
of that text. Words visible on the page but missed by OCR do not count.

`limit` sets the number of matching documents per page (1 to 100, default 100).
For the full list, pass each `continuationToken` with the same `library` and
`word` until the response omits the token. `evidenceTruncated` may be `true`
even on the last page because earlier rows are missing from that page.
Check that `evidenceOffset` starts at zero and advances by the number of rows
returned, with `matchingDocuments` distinct IDs in all. Discard the list if
the snapshot or access scope changes.

Occurrences, matching documents and messages are different metrics; state the
metric, word and scope with the result. The `document: <title or ID>` (`документ:`) scope
applies only to an occurrence count in one document; a document-metric
assertion accepts only the library or authorized-documents total scope.
