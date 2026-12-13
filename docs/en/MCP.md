# IronRAG MCP

[Overview](./README.md) | [Русский](../ru/MCP.md) | [IAM](./IAM.md) | [CLI](./CLI.md)

Connect an MCP Streamable HTTP client to the answer surface at
`http://127.0.0.1:19000/v1/mcp`. Operational clients can use the separate
diagnostics surface at `http://127.0.0.1:19000/v1/mcp/diagnostics`. Replace the
origin with the address reachable by the client. The protocol server name is
`ironrag-mcp-memory`; the admin UI uses the client alias `ironrag`.

Create an API token in `Admin -> Access`, grant only the needed scope, and copy
the client configuration from `Admin -> MCP`. Send
`Authorization: Bearer <token>` on every request. Keep the token out of logs
and model context; use the client's supported secret mechanism.

## Transport and discovery

- Both mounts use Streamable HTTP and protocol version `2025-11-25`.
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
- Authenticated capability snapshots are outside MCP: use
  `GET /v1/mcp/capabilities` for the answer surface and
  `GET /v1/mcp/diagnostics/capabilities` for diagnostics. `tools/list` and
  `tools/call` are filtered by surface, grants and applicable capabilities.
  Discover the live schemas instead of assuming every tool is available.

The server also supports `resources/list`, `resources/read`,
`resources/templates/list` and `notifications/initialized`. The resources
`ironrag://manifest` and `ironrag://typescript` describe the caller-visible
contract; templates and resource subscriptions are not supported. Tool
arguments use camelCase. Catalog refs are `workspace` as `<workspace>` and
`library` as `<workspace>/<library>`, returned as `ref` by discovery.

## Tools and access

Both surfaces can expose `get_caller_context`, `list_workspaces`,
`list_libraries`, `grounded_answer`, `search_documents`, `read_document`,
`count_word_occurrences`, `list_documents`, `view_document_image`,
`search_entities`, `get_graph_topology`, `list_relations`, `get_communities`,
`get_runtime_execution`, `get_runtime_execution_trace`, `get_web_run` and
`list_web_run_pages`. Visibility and per-call authorization still apply.
`view_document_image` also requires a vision-capable Agent binding.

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
`library_write` or `workspace_admin`, subject to the caller's write role. IAM
tools require a system administrator. A tool visible for some scope does not
authorize every target.

`get_caller_context` takes no arguments and returns only the validated session's
`sessionFingerprint` and `owner.principalId`, for financial-scope admission.
It returns neither a token nor another caller's identity.

## Grounded answers

`grounded_answer` requires `query`. `library` may be omitted only when exactly
one library is authorized for query execution; otherwise supply its full ref.
The query policy accepts `query_run`, `library_write` or `workspace_admin` in
the applicable scope. For conversational follow-ups, send prior
`conversationTurns` in chronological order, or make the question self-contained.

The default `responseProfile: "compact"` returns bounded references, warnings
and `answerCandidateSummary.candidates`, with counts and truncation flags.
`maxReferences` applies only to compact. `responseProfile: "full"` returns
`executionDetail` and top-level `answerCandidates`; `includeDebug: true` also
selects full and cannot be combined with explicit compact. Both profiles include
`clarification.required`, `clarification.question` and execution IDs. Branch on
`clarification.required`: clarification can be required even with zero or one
candidate. Candidates and search results are navigation aids, not proof.

When present, compact `semanticVerification` is a summary, not the canonical
report. In full, `executionDetail.semanticVerification` concerns the checked
candidate; compare `checkedAnswerSha256` and `visibleAnswerSha256` before applying
its findings to the visible answer. A failed or absent check does not establish
support. Read the underlying authorized sources and compose the final answer.

For further inspection, `get_runtime_execution` and
`get_runtime_execution_trace` use `runtimeExecutionId`. Their read policy
accepts `query_run`, `document_read`, `library_read` or `workspace_admin` in
the applicable scope; `library_write` alone can permit a query but does not
itself grant history access. Additional scope checks apply.

If the connection drops before a result arrives, the server may still finish.
Without `executionId`, report an unknown outcome; do not resubmit as a new call
or repair. JSON-RPC request and MCP session IDs are not execution IDs.

An allowed follow-up uses `sequenceAttempt: 1` only when `sequenceBudget`
permits it. If financial scope is required, the completed primary result must
also include `result._meta["piping.space/grounded-repair"]`. Copy its `token`
to `params._meta["piping.space/grounded-repair"]` for the single follow-up,
using the same session, library, question and ordered turns. The offer expires
after three minutes or at the grant cutoff, whichever is earlier. Do not log or
send the token to a model. Without an offer, a guarded follow-up is not
authorized; an unknown outcome is not an offer.

## Working with sources

`structuredContent` is the typed result; some clients pass only bounded
`content[].text` previews to the model. `search_documents` ranks evidence, but
a bounded search cannot prove absence. A `document_content` excerpt locates
published text; a `metadata` match does not establish content. Open a hit with
`read_document`, passing `latestRevisionId` as `expectedRevisionId` and
`suggestedStartOffset` as `startOffset`. A `stale_revision` response means the
published revision changed; the precondition does not select history.

Follow `continuationToken` to read more. A full read is complete only if the
returned window starts at zero, ends at `totalContentLength` and has no
continuation. Offsets count Unicode characters in canonical published text;
`visualDescription` is separate. For `list_documents`, retain the same library
and filters across pages; restart if a changed inventory causes a conflict.

`count_word_occurrences` counts Unicode whole-word occurrences with simple
case folding, not documents or messages. `total` is exact only when
`complete: true`; otherwise it is `null`. `evidenceTruncated` concerns the
breakdown, not the total. State the word and scope with the result.
