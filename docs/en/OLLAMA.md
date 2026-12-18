# Local models with Ollama

1. Pull models on the Ollama host. For example, for embeddings and graph
   extraction:

   ```sh
   ollama pull nomic-embed-text
   ollama pull llama3.1:8b
   ```

2. Create an **Ollama** account in IronRAG. Set the base URL to
   `http://<host>:11434/v1`, reachable from the API and worker. No key is
   required. Inside a container, `localhost` refers to that container.
   Restrict the server to a trusted network.
3. Check `GET /v1/models` on the Ollama server. IronRAG already lists
   `nomic-embed-text` (768 dimensions) and `mxbai-embed-large` (1024).
   A catalog entry does not install a model on the server.
4. In [Bindings](./AI-BINDINGS.md), select an embedding model for `embed_chunk`
   and the local chat model for `extract_graph`. Check that it returns JSON
   with the required structure. Scans require a multimodal `extract_text`
   model. Configure the remaining bindings separately:
   adding Ollama does not move all requests to it.
5. Upload a document and check [text, vector and graph readiness](./PIPELINE.md).
   If you changed an existing embedding model, [rebuild vectors](./AI-BINDINGS.md#change-the-embedding-model)
   only for affected libraries.

## Size the workload

These observations used a warmed RTX 5070 with 12 GB of VRAM and a Rust
snippet for graph extraction. They describe individual calls, not three
models running simultaneously.

| Model | Purpose | Result | VRAM |
| --- | --- | --- | ---: |
| `qwen3-embedding:0.6b` | `embed_chunk` | 59 ms, 1024 dimensions | 1 GB |
| `llama3.1:8b` | `extract_graph` | 3.1 s, 11 entities and 8 relationships | 5.5 GB |
| `qwen3-vl:4b` | `extract_text` | Recognition time not measured | 3.3 GB |

Allow memory for context and request buffers as well as model weights.
On the Ollama host, `OLLAMA_MAX_LOADED_MODELS` limits resident models and
`OLLAMA_NUM_PARALLEL` limits concurrent requests per model. Raise one at a
time and check `ollama ps` and processing time.

## Troubleshoot slow processing

| Symptom | Check |
| --- | --- |
| Slow first request after idle time | Check `ollama ps` for the model. Increase `OLLAMA_KEEP_ALIVE` if memory allows |
| Missing entities near the end of a chunk | Compare the prompt and text length with the context window. Increase context on the Ollama server and check memory use |
| Reasoning text or Markdown instead of JSON | Try the same chunk and output limit. If needed, choose another `extract_graph` model |
| `graph extraction idle timeout: no chunk completed for revision` | Find `extract_graph: chunk progress` in the [worker logs](./OBSERVABILITY.md) for the same `revision_id`. Compare `done` with `total` |

`IRONRAG_RUNTIME_GRAPH_EXTRACT_IDLE_TIMEOUT_SECONDS` limits idle time during
graph extraction (default 300 seconds). The timer pauses while the worker waits
for provider admission or a model response. It starts afresh when the last
active provider call ends or a chunk finishes. Raising this limit does not
extend the HTTP request to Ollama.
