# Model costs

For [one answer](#cost-of-an-assistant-turn), check the root query and its
tool calls. For a summary, choose a scope:

- Library: `GET /v1/billing/libraries/{libraryId}/cost-summary`.
- Documents: `GET /v1/billing/libraries/{libraryId}/document-costs`.
- Workspace: `GET /v1/billing/workspaces/{workspaceId}/cost-summary`.

Once the summary shows `costRollupFreshness: "current"`, check `costCoverage`
alongside `totalCost`:

| `costCoverage` | How to interpret the total |
| --- | --- |
| `complete` | All recorded calls have a known cost. The total can be zero |
| `partial` | Only part of the cost is confirmed. The positive total is a lower bound |
| `unknown` | The currency is missing, or pricing is incomplete with no confirmed positive amount |

With `unknown` coverage, `totalCost` and `currencyCode` are `null`. A pending
summary or one without calls has `costCoverage: null`. The API returns `409`
instead of adding amounts in different currencies.

The library list adds up `costSummary.totalCost` before rounding. Display
and filters use `costValue.amount`, rounded to two decimal places. The
Documents column (`documentCount`) counts all current documents, even during
processing or cost updates. `costSummary.documentCount` counts documents
in the billing history, including deleted ones.

## Cost of an assistant turn

`GET /v1/billing/executions/{executionKind}/{executionId}` covers **one**
execution. Start with `query_execution` and the root `executionId`, not
`responseTurnId`. Check `costCoverage` directly: this response has no
`costRollupFreshness`. The server returns `404` both when the execution or its
library is not found and when the execution has no recorded provider calls
(never a fabricated zero amount). Request the first page of
[`provider-calls`](#reconcile-calls-and-charges) without `cursor` to
distinguish a missing resource from an execution with no calls.

On `401`, check your credentials and [workspace permissions](./IAM.md#permission-kinds).
Reading costs requires `ops_read` or `workspace_admin` for the library's workspace.
Snapshots require access to query history. Inspect `iterations[].responseToolCalls[]`
in `GET /v1/query/executions/{executionId}/llm-context`. If no snapshot was
saved, this request returns `404` even when the execution exists.

| Call | What to add |
| --- | --- |
| `grounded_answer` | Each new `query_execution`, including clarifications, rejected answers and failures. |
| `search_documents` | The `knowledge_search` linked in `billingExecutions`, if present. |
| `read_document` | The `mcp_document_read` linked in `billingExecutions` for an image description. |

Within each iteration, pair `childQueryExecutionIds` with `childRuntimeExecutionIds`
in call order. Check each child's costs and tools by query ID, not
`runtimeExecutionId`. Verify `workspaceId` and `libraryId`. Count each
`owningExecutionKind` and `owningExecutionId` pair once.

`replayedQueryExecutionId` identifies a reused result, not a new execution.
On `grounded_answer` errors, only `childStartedBeforeError: false` rules out a child.

For search and read calls, `billingExecutions: []` means no new provider
request. A missing or `null` field or a failed lookup leaves the total
unconfirmed. Keep the known charges. Do not match calls by timestamp or
fill gaps with zero.

## Reconcile calls and charges

- `GET /v1/billing/executions/{executionKind}/{executionId}/provider-calls` for
  dispatch attempts across all `callState` values, newest first.
- `GET /v1/billing/executions/{executionKind}/{executionId}/charges` for
  confirmed charges per usage record, newest first. One call can have several.

The page size (`limit`) defaults to 50 and caps at 500. While `nextCursor`
is present, pass it as `cursor` to the same endpoint. With `includeTotal=true`,
`total` counts rows on that endpoint (not the sum of charges).

Only the **first page without `cursor`** distinguishes a missing execution or
library, an execution with no calls, and recorded calls without confirmed
charges; an empty page after a `cursor` only means there are no more rows
after that cursor:

| `provider-calls` first page (no `cursor`) | `charges` first page (no `cursor`) | `GET .../executions/{executionKind}/{executionId}` | Meaning |
| --- | --- | --- | --- |
| `404` | `404` | `404` | Execution or its library was not found |
| `200`, `items: []` | `200`, `items: []` | `404` | Execution exists, with no recorded provider calls |
| `200`, non-empty `items` | `200`, `items: []` | `200`, `costCoverage: "unknown"` (`totalCost: null`) | Calls were recorded, but no charge was confirmed (unfinished attempt, missing usage or missing rate); never treat as free or `$0.00` |
| `200`, non-empty `items` | `200`, non-empty `items` | `200`, `costCoverage: "complete"`, `"partial"` or `"unknown"` (or `409` on mixed currencies) | Confirmed charges exist; with `partial`, `totalCost` is a lower bound; with `unknown`, `totalCost` is `null` because incomplete pricing has no confirmed positive amount |

Reconcile amounts per execution. A charge has a `usageId`, not a `providerCallId`.
Do not match rows by position or add individual `charges[].totalPrice` values
to `totalCost`: `totalCost` already sums the confirmed charges for that execution.

## Why calls can lack a price

`providerCallCount` counts only `completed` calls. `unpricedProviderCallCount`
includes attempts whose full cost could not be established:

- `started`, `failed` or `canceled`: a provider charge cannot be ruled out;
- `completed` without token usage;
- no charges or a missing rate for some of the tokens used;
- missing required usage: MCP image description requires input and output
  tokens, while knowledge search embedding requires input.

A call counts at most once in each counter but can appear in both.
**Do not subtract one counter from the other.** If the input rate is known
but the rate for a cache read is missing, both the summary and document
details include the input charge. The call stays in `unpricedProviderCallCount`.

## While costs are updating

Wait if `costRollupFreshness` is `reconciling`. Summaries withhold values.
The document cost page returns no rows, cursor or count. One pending library
also delays the workspace summary. Other libraries can still be checked
individually.

On document lists, `scopePending` means the requested result set is not
ready. Cost sorts, cost filters and global text search need current costs.
Metadata can still be listed without them. An empty cell does not mean zero.

## How charges are calculated

Each send, including a retry, starts with a `billing_provider_call` row.
IronRAG records reported units in `billing_usage`, the applied rate and amount
in `billing_charge`, then updates `billing_execution_cost`. Without a rate,
IronRAG records usage without a charge. Editing `ai_model_catalog` does not
reprice past calls.

For each token category, the charge is
`quantity × rate per million × service tier multiplier / 1,000,000`.
For example, OpenAI uses 0.5 for `flex` and 2 for `priority`. Check
`currencyCode` and rates for input, cache reads, cache writes and output.
Above `longContext.thresholdTokens`, long-context rates apply. If the input
length is unknown, IronRAG leaves units that depend on the tier unpriced.

IronRAG subtracts cached input from total input. For example, if DeepSeek
reports `prompt_tokens: 1000`, `prompt_cache_hit_tokens: 700` and
`prompt_cache_miss_tokens: 300`, the ordinary rate applies to 300 tokens
and the cache read rate to 700. Anthropic reports ordinary input, cache
writes and cache reads separately. Their sum determines the context tier.

[OpenAI Responses](https://developers.openai.com/api/docs/guides/prompt-caching)
includes both cache reads and writes in `input_tokens`. With 12,000 input
tokens, 4,000 reads and 7,000 writes, only 1,000 tokens use the ordinary rate.
At [OpenAI rates](https://developers.openai.com/api/docs/pricing), a 12-hour
write costs twice as much as a 30-minute write. Long context doubles both
rates. If the lifetime counts
do not add up to `cache_write_tokens`, IronRAG records the writes without
charging them. A manually configured tariff uses one flat write rate.

`pricing: null` means no rate is configured, as with TypeSafe Jev. Zero is
an explicit rate, as with local Ollama. Leave unpublished cache read and
write rates blank. Do not enter zero for an unknown price.

Startup refreshes built-in rates until you edit or remove a model's price.
In `PATCH`, send `pricing` with the rates or `null` to remove them. Omitting
the field is an error.

After upgrading, check old zero rates: the previous form may have filled them
in automatically. For the unmodified TypeSafe Jev catalog entry, IronRAG keeps
the original zero records but excludes them from charges and updates coverage.
Amounts for other calls stay unchanged.

Creating or updating an account may send a chat request to validate a key
before a binding exists. This probe has no workspace or execution and is not
included in the ledger. An active incident scope blocks it before dispatch.

## Retire a closed financial grant

Set `financial.dispatchMode: ordinary` in Helm or
`IRONRAG_FINANCIAL_DISPATCH_MODE=ordinary` in the environment. Unset all three
`IRONRAG_FINANCIAL_REQUIRED_*` settings. Startup validates the closed grant
and its history. A prepared, active or invalid grant prevents startup.
Omitting the mode requires either no stored policy or a fully configured
required scope.

Ordinary sends are still recorded but do not debit the retired grant. Before
preparing a successor, restart every process sharing the database with the
new required scope. The dispatch mode is read at startup.
