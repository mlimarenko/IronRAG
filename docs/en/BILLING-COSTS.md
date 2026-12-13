# Model costs

Check `costRollupFreshness` first. If it is `current`, read `costCoverage`
alongside the sum of recorded charges, `totalCost`:

| `costCoverage` | How to interpret the total |
| --- | --- |
| `complete` | All recorded calls are priced at catalog rates. The total can be zero |
| `partial` | Positive charges and unresolved calls exist. The total is a lower bound |
| `unknown` | Unresolved calls exist without positive charges. Cost is unknown |

With `unknown` coverage, amount and currency are `null`. If the summary is
pending or there were no calls, coverage is also `null`. The execution cost
endpoint returns `404` for an execution without calls. The API returns `409`
instead of adding amounts in different currencies.

In the admin library list, `costSummary.totalCost` holds the exact amount.
The list displays and filters by `costValue.amount`, rounded to two decimal
places. IronRAG adds up the exact amounts before rounding the total.

The Documents column (`documentCount`) counts all documents currently in
the library, including those still processing. It stays visible while costs
update. `costSummary.documentCount` counts documents in the billing history,
including deleted ones.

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
