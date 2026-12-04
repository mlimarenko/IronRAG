<div align="center">

# IronRAG MCP

### Connect Codex, Cursor, VS Code, Claude Code, or any HTTP MCP client to the same knowledge base used by IronRAG

[Overview](./README.md) | [MCP (RU)](../ru/MCP.md) | [IAM](./IAM.md) | [CLI](./CLI.md)

</div>

## Endpoint

- Endpoint URL: `http://127.0.0.1:19000/v1/mcp`
- Transport: **MCP Streamable HTTP, spec `2025-11-25`**. One endpoint handles `POST`, `GET`, and `DELETE` — no separate SSE channel, no stdio proxy.
  - `POST` — every JSON-RPC message. Content negotiated from the `Accept` header:
    - `Accept: application/json` → a plain JSON body (default, curl-friendly).
    - `Accept: application/json, text/event-stream` → a single SSE frame `event: message\ndata: …\n\n`; SDK clients that advertise both formats get the transport they expect.
    - Notification-only requests (no `id`) are acknowledged with a bare `202 Accepted`.
  - `GET` — reserved for server-push streams. IronRAG emits no background notifications today, so it returns `200 OK` + `Content-Type: text/event-stream` with a single `: ready` SSE comment and no further events. Spec 2025-11-25 permits either 405 or an empty SSE stream; we pick the latter because some bundled MCP clients treat any non-200 handshake as fatal and drop the whole MCP server for that agent context.
  - `DELETE` — owned session termination signal. It writes a bounded distributed tombstone, rejects later calls for that session, and cancels in-flight work owned by any API replica. Repeating cleanup for the same owner remains idempotent while the tombstone is active.
- The `initialize` response carries an `Mcp-Session-Id` header (UUIDv7). Every later `POST`, `GET`, and `DELETE` must echo that exact value and send `Mcp-Protocol-Version: 2025-11-25`. Missing, malformed, expired, terminated, or foreign sessions fail closed; unsupported or duplicate protocol headers are rejected. A valid initialize request for another protocol version receives the server's single supported version in the result; clients that do not support it should disconnect.
- Native clients may omit `Origin`. If `Origin` is present, it must contain exactly one HTTP origin in normalized ASCII form and exactly match `IRONRAG_FRONTEND_ORIGIN` or the optional `IRONRAG_OPENAPI_PUBLIC_ORIGIN`; duplicate, malformed, differently serialized, and untrusted values receive HTTP `403` before authentication, session lookup, or JSON parsing.
- Capabilities (for monitoring and UI): `GET http://127.0.0.1:19000/v1/mcp/capabilities` — this is not part of the MCP protocol, just a sidecar probe.
- Auth: `Authorization: Bearer <token>` on every request (including `GET` / `DELETE`).
- Protocol server name: `ironrag-mcp-memory`.
- Default client alias used in the admin UI: `ironragMemory`.

Quick probe (plain JSON):

```bash
export IRONRAG_MCP_TOKEN='inrg_...'

curl -sS -X POST http://127.0.0.1:19000/v1/mcp \
  -H "Authorization: Bearer $IRONRAG_MCP_TOKEN" \
  -H "Content-Type: application/json" \
  -H "Accept: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"manual-probe","version":"1"}}}'
```

Quick probe (SSE frame, matching the SDK client default):

```bash
curl -sS -X POST http://127.0.0.1:19000/v1/mcp \
  -H "Authorization: Bearer $IRONRAG_MCP_TOKEN" \
  -H "Content-Type: application/json" \
  -H "Accept: application/json, text/event-stream" \
  -d '{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"manual-probe","version":"1"}}}'
```

If your IronRAG instance is behind another domain or TLS terminator, replace the origin with the address your client can reach.

## 60-second setup

1. Start IronRAG with Docker Compose.
2. In `Admin -> Access`, create an API token and copy the plaintext secret.
3. Attach grants for the workspace, library, or document the agent should see.
4. In `Admin -> MCP`, copy the ready-made snippet for your client.

`tools/list` is grant-filtered. If a token cannot do something, the tool is not advertised.
The JSON-RPC surface covers `initialize`, `tools/list`, `tools/call`, `resources/list`, `resources/read`, `resources/templates/list`, and `notifications/initialized`. `initialize` advertises the `tools` and `resources` capabilities; resource subscriptions and change notifications are not supported.
Tool arguments use camelCase fields only.
Catalog targets use stable refs instead of opaque UUIDs: `workspace` is `<workspace>`, and `library` is `<workspace>/<library>`. Discovery responses expose these values as `ref`.

## Tools

Tool text is self-sufficient: `content[].text` carries the full result payload (JSON), and `structuredContent` mirrors it in machine-readable form for clients that consume it directly. Clients that surface only text to the model (opencode, Claude Code, Codex) get the data without reading `structuredContent`.

### Grounded Q&A (prefer this for knowledge questions)

| Tool | Description | Required parameters |
|------|-------------|---------------------|
| `grounded_answer` | Ask a natural-language question and get a grounded answer with evidence references from IronRAG's grounded-answer pipeline (QueryCompiler → hybrid retrieval → graph-aware context → answer generation → verifier). Prefer this over `search_documents` + `read_document` whenever the user expects an answer, not a hit list. | `library`, `query` |

Response shape: tool text contains the answer. The default `compact` structured output carries bounded references, warnings, typed verifier/readiness/completion state, repair policy, and trace identifiers without duplicating the diagnostic execution object. Request `responseProfile: "full"` only when an operational client needs `executionDetail` with chunk, prepared-segment, technical-fact, graph-entity, graph-relation, runtime, request, and response fields. Top-level `runtimeExecutionId`, `executionId`, and `conversationId` remain shortcuts for trace lookup in both profiles. The built-in UI assistant is itself a tool-using agent over this MCP answer surface: it may call `grounded_answer`, inspect raw search/read tools, or answer directly when no library lookup is needed. External MCP clients get the same tool vocabulary, schemas, and grounded-answer result contract.

If the connection drops before `grounded_answer` returns a result, the call may
still finish on the server. Without a query `executionId`, report the outcome as
unknown. Do not resubmit the question as a new call or as a repair.
`GET /v1/mcp` does not replay the result. The JSON-RPC request ID and
`Mcp-Session-Id` are not query execution IDs.

On a server configured to require a financial scope, a completed answer that
allows repair returns an offer in `result._meta["piping.space/grounded-repair"]`
with `token` and `expiresAt`. Copy the token string into
`params._meta["piping.space/grounded-repair"]` on the one allowed
`sequenceAttempt: 1` call. Use the same authenticated session, library, question,
and ordered conversation turns. The offer expires after three minutes or at
the grant cutoff, whichever is earlier. Never log or forward the token to a
model. No offer means no follow-up is authorized, including after an unknown
transport outcome or a timeout. An attempt-0 result that would otherwise allow
repair reports `sequenceBudget.outcome: "repair_unavailable"` if there is no
offer. The follow-up spends the offer even if it reuses a cached answer or fails
after admission.

When a semantic report exists, `full` retains it at `executionDetail.semanticVerification`.
It binds the exact question, checked candidate and authorized evidence manifest.
`visibleAnswerSha256` identifies the final displayed body; when it differs from
`checkedAnswerSha256`, the findings concern the candidate, not the replacement
fallback. Completed judgment, claim support, completeness and refusal
classification are distinct from answer readiness. A failed/not-run check is
not semantic support, and a correct source-bounded abstention does not verify
the unavailable requested fact. Historical executions without a report do not
acquire a fabricated judgment.

The compact `semanticVerification` is explicitly marked `projection: "summary"`.
It preserves exact identity hashes and aggregate outcomes, returns at most eight
unit/caveat findings and the requested bounded source count, and reports totals
and truncation separately. Source text and evidence quotes are omitted; bounded
finding text is marked when shortened. This projection is not a canonical
report or sufficient provenance for reusing a verdict. Use the authorized full
execution detail when exact checked text and validated quotes are required.

**Clarification and answer candidates** — when the pipeline determines that the query is ambiguous across multiple distinct subjects, the response includes two top-level fields in `structuredContent`:

- `answerCandidates` — array of objects, each with:
  - `label` — human-readable name of the candidate subject
  - `kind` — structural type of the candidate (e.g. `"service"`, `"component"`, `"document"`)
  - `confidence` — optional float [0, 1] (omitted when not applicable)
  - `provenance` — object with optional `entityId`, `documentId`, `chunkId` (camelCase UUIDs); use `entityId` to target a follow-up tool call at the exact graph node
- `clarification` — object with:
  - `required` — `true` when the pipeline could not resolve to a single answer and candidates are present; `false` on unambiguous answers (candidates array is empty)
  - `question` — optional suggested disambiguation question for the agent to relay to the user

On unambiguous answers `clarification.required` is `false`, `clarification.question` is absent, and `answerCandidates` is an empty array. These fields are present in every `grounded_answer` response for contract stability; agents should branch on `clarification.required` rather than checking array length.

### Discovery

| Tool | Description | Required parameters |
|------|-------------|---------------------|
| `list_workspaces` | List workspaces visible to the current token. | (none) |
| `list_libraries` | List visible libraries, optionally filtered to one workspace ref. | `workspace` (optional) |

### Connectors

| Tool | Description | Required parameters |
|------|-------------|---------------------|
| `list_connector_sources` | List the built-in connector sources: kind, display name, run modes, image, and deployment directory. Requires connector read on at least one library. | (none) |

### Admin

| Tool | Description | Required parameters |
|------|-------------|---------------------|
| `create_workspace` | Create a workspace (system-admin only). The request uses the stable workspace ref; `title` is optional display text. | `workspace` |
| `create_library` | Create a library inside one workspace. The request uses the stable library ref; `title` is optional display text. | `library` |

### Documents

| Tool | Description | Required parameters |
|------|-------------|---------------------|
| `search_documents` | Search library memory and return document-level candidates. Optionally scope the search to one or more library refs via `libraries`. | `query` |
| `read_document` | Read one document in full or as an excerpt. | `documentId` |
| `view_document_image` | Fetch the original image bytes (PNG/JPEG/etc.) backing an image-attachment document so a vision-capable model can inspect it directly. Only advertised when the active Agent binding points at a multimodal model. | `documentId` |
| `list_documents` | List documents in a library, optionally filtered by processing status. | `library` (optional) |

`list_documents` and library descriptor counts cover the same authorized document
set, including document-only grants. `statusFilter` uses the document lifecycle
(`queued`, `processing`, `ready`, `failed`, `canceled`, `empty`, `paused`,
`pending_materialization`). Use `readableOnly: true` for current readable
revisions; readability is independent of an enrichment attempt's status.
Descriptors expose every lifecycle bucket in `documentCountsByStatus`, whose sum
is `documentCount`. `ingestionReadiness` describes configured bindings, not corpus
readiness.

Follow `continuationToken` while `hasMore` is true, keeping the library and
filters unchanged. `count` is the page size; `totalCount` covers the matching
authorized set. If the inventory changes, the continuation returns a conflict:
discard it and restart once rather than retrying the same token.

`read_document.content` is an exact window of the published canonical revision
text. `sliceStartOffset`, `sliceEndOffset` and `totalContentLength` count Unicode
characters in that same text, including whitespace. Image descriptions remain
in the separate `visualDescription` field; they do not extend the document's
coordinate space. `mode: "full"` proves a complete read only when the returned
window starts at zero, ends at the total length and has no continuation.

### Diagnostics-only mutations

These tools are advertised only by the diagnostics MCP mount at `/v1/mcp/diagnostics`. They never appear on the answer surface at `/v1/mcp`.

| Tool | Description | Required parameters |
|------|-------------|---------------------|
| `create_documents` | Create one or more new documents in a library. | `library`, `documents` |
| `create_document_revision` | Append to or replace an existing document while preserving its identity. | `library`, `documentId`, `mode` |
| `delete_document` | Delete a document and its revisions, chunks, and graph contributions. | `documentId` |
| `get_operation` | Check a create or revision operation until it reaches a terminal state. | `operationId` |

### Knowledge Graph

| Tool | Description | Required parameters |
|------|-------------|---------------------|
| `search_entities` | Search knowledge graph entities by name or label. | `library`, `query` |
| `get_graph_topology` | Get a support-ranked graph topology slice (entities, relations, document links) with truncation. | `library` |
| `list_relations` | List knowledge graph relations ordered by support count. | `library` |
| `get_communities` | List detected graph communities with summaries and top entities. | `library` |

### Web Crawl

| Tool | Description | Required parameters |
|------|-------------|---------------------|
| `submit_web_run` | Submit a web ingest run for a seed URL. | `library`, `seedUrl`, `mode` |
| `get_web_run` | Load one web ingest run and its current state. | `runId` |
| `list_web_run_pages` | List candidate pages and outcomes for a web ingest run. | `runId` |
| `cancel_web_run` | Request cancellation for an active web ingest run. | `runId` |

### Runtime

| Tool | Description | Required parameters |
|------|-------------|---------------------|
| `get_runtime_execution` | Load the runtime lifecycle summary for one runtime execution. | `runtimeExecutionId` |
| `get_runtime_execution_trace` | Load the full stage, action, and policy trace for one runtime execution. | `runtimeExecutionId` |

### Ingest diagnostics

Diagnostics-only mount. Reading a library's ingest history needs one of `library_read`, `document_read`, `document_write`, `connector_admin`, `ops_read`, `workspace_admin` (role) on that library. Retry and cancel need one of `connector_admin`, `library_write`, `workspace_admin`, so a read-only token sees the two read tools and not the mutations.

| Tool | Description | Required parameters |
|------|-------------|---------------------|
| `list_ingest_jobs` | List ingest jobs for one library, newest first, with an optional queue-state filter and cursor paging. | `library` |
| `get_ingest_job` | Load one ingest job with its recent attempts and the stage timeline of the latest returned attempt. | `jobId` |
| `retry_ingest_job` | Requeue one job that is queued, paused, or holding a stale lease; completed, canceled, and failed jobs are rejected. | `jobId` |
| `cancel_ingest_job` | Cancel one queued or running job; already terminal jobs are rejected. | `jobId` |

### IAM diagnostics

These tools require a caller that resolves as a system administrator; broad library grants alone do not qualify.

| Tool | Description | Required parameters |
|------|-------------|---------------------|
| `list_iam_tokens` | List API tokens, optionally filtered to one workspace. | (none) |
| `mint_iam_token` | Mint an API token with the given grants; the plaintext value is returned once. | `label` |
| `update_iam_token` | Change an API token's label or expiry; `expiresAt: null` clears the expiry, and the grant scope is immutable after minting. | `tokenId` |
| `revoke_iam_token` | Revoke one API token by its principal id. | `tokenId` |
| `get_principal_access` | Resolve one principal's effective grants and workspace memberships. | `principalId` |

Under the hood, MCP calls the same services as the web app: PostgreSQL for control state and knowledge-plane data, plus Redis-backed workers for ingestion.

## Resources

The server advertises the `resources` capability and serves two resources:

| URI | MIME type | Contents |
|-----|-----------|----------|
| `ironrag://manifest` | `application/json` | The server manifest: name and version, JSON-RPC and protocol versions, session headers, the active surface (`answer` or `diagnostics`), the tool contract version and hash, the visible tools, and the resource list. |
| `ironrag://typescript` | `text/typescript` | TypeScript declarations generated from the same contract: `IronRagToolName`, `IronRagManifest`, and one input interface per visible tool. |

Both resources are derived from the same contract as `tools/list`, so a token only sees tools it can call, and the output is deterministic for unchanged grants and schemas. The manifest carries no generation timestamp and no random identifiers. Methods: `resources/list` returns the resource list, `resources/read` with `{ "uri": "..." }` returns the contents, and `resources/templates/list` returns an empty list because there are no templates.

## Graph Tool Quality Contract

- `get_graph_topology` is not a raw full-graph dump. When `limit` truncates the response, IronRAG keeps the highest-support entities first, then keeps only relations whose endpoints remain visible, then keeps only document links and documents that still support that visible slice.
- `search_entities` reads from the same admitted runtime graph snapshot as `get_graph_topology`. If an entity is visible in the current runtime graph, `search_entities` should discover that same runtime vocabulary instead of relying on a parallel stale index.
- `list_relations` is ranked by relation support, not by insertion order.
- The goal is a coherent subgraph for agents, not an alphabetical or arbitrary fragment that leaks orphaned edges and unrelated documents.
- When validating a client integration, check result usefulness as well as JSON shape: top entities should be stable across runs, the strongest relations should appear first, linked documents should still support the returned nodes or edges, and `list_relations` should resolve real endpoint labels instead of falling back to `unknown`.
- A healthy graph slice should not return duplicate normalized entity labels or duplicate `(source, relationType, target)` relation signatures inside one ranked response. Those are quality regressions, not harmless formatting noise.

## Access model

- Tokens can be scoped to specific workspaces and libraries.
- Read-only tokens are useful for assistants that should only search and read.
- Write-enabled tokens can upload documents or update existing content when you want an agent to maintain the knowledge base.
- Tool visibility follows grants, so clients only see the operations they are allowed to use.
- When a token is scoped to exactly one workspace or library, MCP tools can infer the `workspace` or `library` ref from the token scope instead of forcing the agent to pass it every time.

## What the client gets

- The same searchable documents and grounded retrieval used by the built-in assistant UI.
- The same document state used by uploads, updates, search, and graph-backed exploration.
- A practical way to connect internal bots, support assistants, or personal agents to a controlled knowledge base without building a separate adapter layer.

## OpenAI Codex CLI

```bash
export IRONRAG_MCP_TOKEN='inrg_...'

codex mcp add ironragMemory \
  --url http://127.0.0.1:19000/v1/mcp \
  --bearer-token-env-var IRONRAG_MCP_TOKEN
```

`~/.codex/config.toml`:

```toml
[mcp_servers.ironragMemory]
url = "http://127.0.0.1:19000/v1/mcp"
bearer_token_env_var = "IRONRAG_MCP_TOKEN"
```

## Claude Code (remote MCP)

```bash
claude mcp add ironrag http://127.0.0.1:19000/v1/mcp \
  --transport http \
  --header "Authorization: Bearer $IRONRAG_MCP_TOKEN"
```

`claude` talks Streamable HTTP directly — no separate stdio proxy required.

## Claude Desktop

`~/Library/Application Support/Claude/claude_desktop_config.json` (macOS) or the equivalent on your OS:

```json
{
  "mcpServers": {
    "ironragMemory": {
      "url": "http://127.0.0.1:19000/v1/mcp",
      "headers": {
        "Authorization": "Bearer ${IRONRAG_MCP_TOKEN}"
      }
    }
  }
}
```

## Cursor

`.cursor/mcp.json`:

```json
{
  "mcpServers": {
    "ironragMemory": {
      "url": "http://127.0.0.1:19000/v1/mcp",
      "headers": {
        "Authorization": "Bearer ${env:IRONRAG_MCP_TOKEN}"
      }
    }
  }
}
```

## VS Code or any generic HTTP MCP client

`.vscode/mcp.json`:

```json
{
  "servers": {
    "ironragMemory": {
      "type": "http",
      "url": "http://127.0.0.1:19000/v1/mcp",
      "headers": {
        "Authorization": "Bearer ${env:IRONRAG_MCP_TOKEN}"
      }
    }
  }
}
```

## OpenClaw

`~/.openclaw/openclaw.json`:

```json
{
  "mcp": {
    "servers": {
      "ironrag": {
        "url": "http://127.0.0.1:19000/v1/mcp",
        "headers": {
          "Authorization": "Bearer inrg_..."
        }
      }
    }
  }
}
```

Or via the CLI:

```bash
openclaw mcp set ironrag '{"url":"http://127.0.0.1:19000/v1/mcp","headers":{"Authorization":"Bearer inrg_..."}}'
```

## Hermes

`~/.hermes/mcp.json`:

```json
{
  "mcpServers": {
    "ironrag": {
      "url": "http://127.0.0.1:19000/v1/mcp",
      "headers": {
        "Authorization": "Bearer ${IRONRAG_MCP_TOKEN}"
      }
    }
  }
}
```

If your client accepts raw HTTP MCP configuration, the endpoint URL plus the bearer token header is enough — Streamable HTTP is the standard remote transport and no adapter layer is required.
