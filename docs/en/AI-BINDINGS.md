# Model bindings

Open **Models and providers → Bindings**. Choose a provider account and model
for each task. You can also set a system prompt and request parameters here.
A full setup needs the first six rows.

| Purpose | Model requirement |
| --- | --- |
| `extract_text` | Read scans and images using a multimodal Vision model |
| `extract_graph` | Return entities and relationships for each chunk as JSON matching a schema |
| `embed_chunk` | Embed chunks and questions in the same vector space |
| `query_compile` | Convert a question to a structured `QueryIR` |
| `query_answer` | Answer from sources, repair and verify the answer |
| `agent` | Call assistant and MCP tools according to their schemas |
| `query_rerank` | Score search candidates. Without a model, lexical ranking applies |
| `graph_entity_type` | Classify entities. Without a model, rules assign types |

Library ingest readiness checks `extract_graph` and `embed_chunk`. The assistant
needs `embed_chunk`, `query_compile`, `query_answer` and `agent`.
[Native text extraction](./PIPELINE.md)
works without `extract_text`, but scan recognition will fail without it.

## Select and check a model

1. Choose a scope: library, workspace or instance. IronRAG looks for an active
   binding in that order.
2. Select a provider account or create one under **Accounts**. You can also
   [supply keys during setup](./INSTALL.md#provider-api-keys).
3. Choose a model and save the binding. If the provider lists models for
   this account, they appear alongside catalog entries. Saving adds only the
   selected model to the catalog if it is missing.
4. Before the first call, check [currency and rates](./BILLING-COSTS.md) under
   **Catalog**. If the price is unknown, leave **Pricing** off (`pricing: null`).
   Enter zero only for units the provider offers for free.
5. Run the operation in the library. On `503 query_binding_not_configured`,
   check the binding's purpose, scope and state.

`GET /v1/ai/accounts/{account_id}/available-models` asks the provider for a list
without changing the catalog. `GET /v1/ai/bindings` returns bindings for one
scope only. Specify `scopeKind=library&libraryId={uuid}`, `scopeKind=workspace&workspaceId={uuid}`
or `scopeKind=instance`.

Restarts preserve the binding's system prompt, `temperature`, `top_p`,
output limit and extra parameters. Avoid timestamps and per-request IDs in
`extraParametersJson`: changing the prompt prefix can reduce provider cache hits.

## Provider compatibility

See the [catalog](../../apps/api/src/app/catalog_seed.rs) for models and limits.
`provider_cannot` means the integration lacks a capability. `operator_supplies`
means you must select a model. The model's catalog record determines its
capabilities, not its name.

| Provider | Considerations |
| --- | --- |
| OpenAI | Function calls use `/responses` without conversation storage or background execution |
| Anthropic, Google Gemini | The current `Messages` and `generateContent` integrations lack `extract_graph`. Anthropic has no embedding endpoint |
| MiniMax, DeepSeek | Use a different provider for `embed_chunk` |
| Qwen | Select the embedding model yourself |
| OpenRouter, RouterAI | Built-in prices are in USD and RUB respectively |
| GPTunneL | Choose models from the account |
| LiteLLM | Set the server URL and choose models from the account; chat, embeddings and `/v1/systemone` decisions are listed by `/models` |
| NVIDIA NIM | Set the `integrate.api.nvidia.com` key; asymmetric embeddings (`nvidia/nemotron-3.5-embed-*`, `embedqa`, `arctic-embed`) receive `input_type: passage` for indexing and `query` for search. `nvidia/nemotron-3.5-embed-8b` sends `dimensions: 3072` by default (native width 4096 exceeds pgvector's 4000 limit); decision models `nvidia/nemotron-3.5-decision-8b` and `perplexity-ai/pplx-decider-v1.3` call `/v1/systemone` |
| [Ollama](./OLLAMA.md) | Set the server URL. Only embedding models are preconfigured |
| TypeSafe Jev | `jev-latest` supports only `query_rerank` (`Score`) and `graph_entity_type` (`Choice`) |

`agent` requires a `chat` model explicitly cataloged for `agent` and a provider
that supports both `chat` and `tools`. Automatic setup requires an `agent`
preset and never copies `query_answer`. Semantic verification in `query_answer`
requires JSON schema or JSON object output. Generation and verification are
billed separately. A failed check does not disprove a claim.

## Route existing bindings through an inference gateway

To change the transport without changing the model, set `IRONRAG_INFERENCE_GATEWAY`
on the API, worker and startup service. Supply the same secret to all three.
Compose inherits the variable when set. With Helm, include it in
`runtimeSecret.existingSecret`. Leave the variable unset for direct access.

The value is a JSON object with three fields: `base_url` (a public HTTPS API
endpoint without credentials, query or fragment), `token` (the gateway
credential) and `accounts` (a map from provider account UUIDs to arrays of
exact model names). Include every account and model in use. IronRAG rejects
unlisted pairs instead of sending them directly to the provider.

Configure the accounts and bindings before enabling the gateway. While it is
active, IronRAG skips automatic provider setup and disables direct credential
checks and model discovery. Keep the same embedding model and dimensions at
the gateway: changing the route alone preserves the existing vector profile.

## Change the embedding model

Documents and queries use one `embed_chunk` binding. `extraParametersJson.dimensions`
overrides `metadataJson.dimensions`. A catalog-only dimension affects the profile
but is not sent to the provider: to send a default (for example `dimensions: 3072`
for `nvidia/nemotron-3.5-embed-8b` because of pgvector's 4000 limit), the model
record carries `metadataJson.embeddingRequestDefaults` with the same `dimensions`.
An explicit `extraParametersJson.dimensions` on the binding overrides that value.
Both values must be supported positive integers.

For asymmetric embedding models (`embeddingInputTypeMode: asymmetric_passage_query`
in `metadataJson` or `extraParametersJson`), IronRAG adds `input_type: passage`
during indexing and `input_type: query` for a search query. NVIDIA NIM rejects
asymmetric models without this parameter.

When `embedding-profile:v1:<sha256>` changes, rebuild the affected library's
vectors **even if the dimension is unchanged**. The key depends on the provider,
model and parameters, not the secret value or scope.

The command requests new chunk and entity vectors. The provider may charge
again if you repeat it. Set `LIBRARY_ID` to the library UUID:

```sh
docker compose exec backend ironrag-maintenance rebuild vector-plane --source-library "$LIBRARY_ID"
```

Search in a nonempty library requires vectors for the active profile. Check
[vector status](./VECTOR-LIFECYCLE-OBSERVABILITY.md) after rebuilding.

## Rerank search results

`IRONRAG_QUERY_SEMANTIC_RERANK_MODE` controls extra candidate scoring.
`shadow` and `active` require `IRONRAG_QUERY_RERANK_ENABLED=true`. Both send
the question and candidate text with numeric indices, not internal UUIDs,
to the provider. Consider this before using either with private documents.

| Mode | `query_rerank` behavior |
| --- | --- |
| `off` (default) | No call. Rank by lexical match |
| `shadow` | Score in the background on a cache miss without changing result order |
| `active` | Change only the order. Keep lexical ranking on errors or insufficient time |

The provider must return one score from 0 to 1 per index. Duplicates, omissions
and extra fields invalidate the response. Check `reason` on the
`ironrag.semantic_rerank.degradations` metric.

| `IRONRAG_QUERY_SEMANTIC_RERANK_…` setting | Default | Maximum |
| --- | ---: | ---: |
| `TIMEOUT_MS`, including binding lookup | 1000 | 1000 |
| `CANDIDATE_LIMIT` | 16 | 32 |
| `CANDIDATE_TEXT_CHARS` | 1200 | 2400 |
| `TOTAL_TEXT_CHARS` | 18000 | 32000 |

Trailing candidates are removed until the encoded message fits in 96 KiB.
Reranking never uses `query_compile`.

## Reasoning mode

The provider default applies the provider policy and request settings. It is
not the same as **Disabled**. Explicit disabling is stored as
`{"version":1,"mode":"none"}` in `extraParametersJson.reasoningMode`. Use
the reasoning selector instead of editing this key in JSON. For embeddings,
the selector appears only to resolve an existing value.

To disable reasoning, the specific model's `metadataJson.reasoningCapability.confirmed`
must contain `mode: none`, a source in `evidence` and one of two `wire` values:

| `wire` | Request parameter |
| --- | --- |
| `reasoning_effort_none` | `reasoning_effort: "none"` |
| `thinking_disabled` | `thinking: {"type":"disabled"}` |

Remove conflicting parameters from JSON. After changing the model or account,
confirm the setting for that pair or reset it. Without evidence you can only
reset it. The `disable_with_none` policy in the
[OpenAI](https://developers.openai.com/api/docs/guides/reasoning) and
[DeepSeek](https://api-docs.deepseek.com/api/create-chat-completion) profiles
does not guarantee that an individual model accepts `none`.
