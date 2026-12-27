# Grounded query benchmarks

**A live run sends every selected question again, including preceding turns.**
[Check the question history](#choose-questions) to avoid repeat charges.

| What you want to check | Where to start |
|---|---|
| Answers, sources, search rank, latency and cost on one deployment | [Run Golden](#run-golden) |
| Regressions between two TLS-pinned HTTP runs | [Compare runs](#compare-runs) |
| A saved full `grounded_answer` exchange | [Replay native MCP](#replay-native-mcp) |
| What users saw in the UI and an external MCP client | [Compare visible answers](#compare-visible-answers) |

Only the live runner calls IronRAG. Run commands from the repository root.
Keep credentials, captures and results outside Git.

Use Python 3.15.3 and the locked dependencies in this directory.

## Choose questions

1. Check both `question` and every `precedingTurns[].question` against saved
   results, audit events and billing records. Each case opens a session, which
   can evict older conversations in the same library and request surface.
   Missing history does not prove a question was free or never asked.
2. Compare the full text after collapsing whitespace and lowercasing. Audit
   previews may end after 160 characters. If a paid preview could match, or a
   preceding turn was already paid for, exclude the whole case.
3. For a subset, copy the selected suites outside Git. Keep the original case
   definitions, `suiteId`, `strictBlocking`, `rank_relevance.json` and relative
   `corpus/` paths. The combined `documents` lists must match **all active
   documents** in the library. Each must be `ready` with a readable revision.
   The runner checks the workspace, library, count, unique document and revision
   IDs, and file names. An incomplete listing, repeated cursor or change in
   `snapshotAt` stops the run. The runner requests each original by its listed
   `readableRevisionId` and compares its bytes before asking any questions.
   Keep the library unchanged: these requests do not lock it.
4. Pass one `--suite` per file to [run_live_benchmark.py](run_live_benchmark.py).
   Without `--suite` the CLI runs **all** `golden_*_suite.json` files in
   filename order. With Make, set `IRONRAG_BENCHMARK_SUITES` to a nonempty
   list of paths. It defaults to `IRONRAG_GOLDEN_SUITES`, the full registry.

Make rejects an empty selection. Before contacting the API, the runner rejects
missing or duplicate `suiteId` values, suites without questions in a measurement
and conflicting output paths. Outputs must not overwrite suites, corpus files,
rank annotations or other run inputs. Use distinct file stems in a shared
output directory: `a/check.json` and `b/check.json` both produce `check.result.json`.
Report a subset separately from the full registry.

## Run Golden

Use the authorized endpoint and an independently verified API certificate
SHA-256. Set exactly one of `IRONRAG_SESSION_COOKIE_FILE` (a private file with
the cookie value) and `IRONRAG_SESSION_COOKIE`.

```sh
export IRONRAG_BENCHMARK_BASE_URL="https://<authorized-host>/v1"
export IRONRAG_BENCHMARK_TLS_CERTIFICATE_SHA256="<trusted-lowercase-sha256>"
export IRONRAG_SESSION_COOKIE_FILE="/path/to/private/session-cookie"
export IRONRAG_BENCHMARK_WORKSPACE_ID="<workspace-id>"
```

Choose the deployment mode before starting. In `/version`, the four dependency
fields are `redisEndpointSha256`, `redisServiceSha256`, `databaseTlsLeafSha256`
and `redisTlsLeafSha256`.

| `runtimeIdentity.attestationMode` | Dependencies | Library |
|---|---|---|
| `tls-pinned` | All four digests required | Seed once with `make benchmark-golden-seed` if needed |
| `ordinary` | All four fields present and `null`; verify PostgreSQL and Redis independently | Existing seeded library and system administrator session only |

For `ordinary`, first [verify the deployment](#ordinary-runtime-attestation).
Use canonical lowercase UUIDs. With `IRONRAG_BENCHMARK_LIBRARY_ID`, the Make
command below skips uploads. On the CLI, pass both flags shown after the ID.
With `--library-id` alone, `tls-pinned` uploads files and `ordinary` refuses to run.

```sh
make benchmark-grounded \
  IRONRAG_BENCHMARK_LIBRARY_ID="<library-id>" \
  IRONRAG_BENCHMARK_SUITES="/path/to/selected/golden_hardening_suite.json" \
  IRONRAG_BENCHMARK_OUTPUT_DIR="/path/to/results"
```

The equivalent CLI command is:

```sh
uv run --locked --python 3.15.3 --project apps/api/benchmarks/grounded_query \
  python apps/api/benchmarks/grounded_query/run_live_benchmark.py \
  --strict --library-id "<library-id>" --skip-upload --canonicalize-reused-library \
  --suite /path/to/selected/golden_hardening_suite.json \
  --output-dir /path/to/results
```

Use one command, not both. Give each run its own `--output-dir` to save the
matrix, suite results and rank history. `--output` alone saves only the matrix.
Without either option, the CLI prints JSON to stdout without saving files.

For the full registry, use `make benchmark-golden IRONRAG_BENCHMARK_LIBRARY_ID="<library-id>"`
with no suite overrides. Keep the deployment unchanged throughout the run.
`--round-id` determines case order within a suite. `--cache-policy` records
how you prepared the cache; it does not change it.

### Ordinary runtime attestation

1. Get the original `release:bundle` manifest from the deployment's GitLab
   pipeline. Extract the executable from the backend `digest_ref` without
   running the image. Hash the manifest bytes and the executable separately.
2. Independently identify the running service, PostgreSQL instance and Redis
   process. Store exactly these fields in an owner-only JSON file:

   | Object | Fields |
   |---|---|
   | Root | `baseUrl`, `service`, `environment`, `role`, `releaseBundleSha256`, `executableSha256`, `postgres`, `redis` |
   | `postgres` | `deploymentId`, `instanceFingerprintSha256` |
   | `redis` | `runIdSha256`, `logicalDb` (nonnegative integer) |

3. Verify the file against those observations before trusting its SHA-256.
   Supply all three inputs:

   | CLI | Environment variable |
   |---|---|
   | `--ordinary-target` | `IRONRAG_BENCHMARK_ORDINARY_TARGET` |
   | `--ordinary-target-sha256` | `IRONRAG_BENCHMARK_ORDINARY_TARGET_SHA256` |
   | `--ordinary-release-bundle` | `IRONRAG_BENCHMARK_ORDINARY_RELEASE_BUNDLE` |

The runner reads the commit, pipeline, version and backend digest from the
manifest. Before measurement and again before writing results, it checks
`GET /ops/benchmark-witness` and the guarded `/version` against the target,
including the running executable, resolved configuration and resources.
Each guarded request carries `x-ironrag-benchmark-identity` and a fresh UUID
in `x-ironrag-benchmark-nonce`. The server accepts JSON POSTs as
`application/vnd.ironrag.benchmark` and converts them to `application/json`
after validation. A missing or mismatched receipt aborts the run. A valid
receipt on an API error preserves the failure.

Guarded GETs cover `/version`, `/ops/libraries/{id}`,
`/knowledge/libraries/{id}/summary`, `/content/libraries/{id}/documents`,
`/content/documents/{id}/source`, `/query/executions/{id}`, its `/llm-context`
and [execution billing](#query-execution-cost). POSTs create sessions, submit
synchronous turns and search the library. Ordinary mode uses the graph summary
without preparing a graph or streaming NDJSON. The topology breakdown is
unavailable. Ordinary mode leaves documents untouched and does not use SSE.

## Read the results

Start with `matrix.result.json`, then open the relevant `*_suite.result.json`.
The runner appends document and chunk ranking metrics (`hit@k`, `mrr`) to
`rank_metrics_trend.jsonl`.

| Strict exit | Check |
|---|---|
| `0` | The run was eligible and all blocking suites passed. Inspect nonblocking cases separately. |
| `1` | Check `measurementProtocol.releaseEvidenceEligible`. If true, a blocking suite failed. |
| `2` | Check stderr for invalid inputs, client identity, host load, runtime changes or corpus mismatch. An abort during measurement may follow paid requests. |

Strict mode checks machine ID, boot ID and resource limits before contacting
the API. Check the preflight, midflight and postflight host samples, including
pressure and swap I/O. `--allow-busy-host` excludes a run from release evidence.

- `answerPass` requires a completed turn, nonempty text, the required facts
  and caveats, and any expected clarification. `answer_terminal` in `failedChecks`
  means the turn did not finish successfully, returned a fallback or inconsistent
  answer, or the POST and execution detail disagree about the outcome.
- `strictCasePass` also checks retrieval, references, graph use and verification.
  A clarification can ask the right question and still fail `verification_state`:
  `not_run` does not count as verification.
- For a conversation, each verdict requires all turns to pass that check.
  HTTP probes search only after the final turn; earlier turns have no search observation.
  A missing search probe on an earlier MCP turn fails `strictCasePass`,
  not `answerPass`. An incomplete conversation fails both.
- `answerLatencyMs` times the final synchronous turn POST.
  `conversationLatencyMs` includes all turns, execution and billing reads,
  evaluation and the separate search after the final answer. That search
  measures rank, not the model's internal retrieval. Neither clock measures
  browser rendering or a direct MCP call.
- Check `sampleCount` alongside failed requests and timeouts. Percentiles use
  finite nonnegative samples. Keep failures in the report even when no
  duration was recorded.

### Query execution cost

`executionCost` covers the final query, its descendants and their linked tools
(`final_turn_query_execution_tree`). `conversationCost` includes preceding
turns (`conversation_query_execution_union`). Each summary counts a given
execution kind and ID once. Do not add these two totals. They exclude ingestion,
standalone MCP calls, web search, the separate rank probe and host costs.

Follow the [server's billing links](../../../../docs/en/BILLING-COSTS.md#cost-of-an-assistant-turn),
not IDs in tool output. A replay must identify an earlier successful call.
For search and read calls, `billingExecutions` must contain zero or one
reference, even on error. Other tools must omit the field or return `null`.

`status: measured` carries `{rootExecutionId, components}`. Each query component
has `billing`, `executionDetail`, `llmContext` and, for linked tools,
`toolBillings`. Validate workspace, library, kind, ID, call counts and timestamps.
Children must fit inside the parent's execution window. Limits per root are
64 distinct queries and tools combined, depth 8 and 256 references, with at
most 256 iterations per snapshot.

| Coverage | Meaning |
|---|---|
| `complete` | All calls are priced. Zero requires observed calls with confirmed zero cost. |
| `partial` | The confirmed amount is a positive lower bound. |
| `unknown` | No positive amount is confirmed and pricing is incomplete. `totalCost` and `currencyCode` are `null`. |
| `unavailable` | A receipt is missing, malformed or inconsistent. Keep the evidence, but exclude the unverified chain from totals. |
| `not_measured` | No cost observation was collected, including in older files without this field. |

The runner requests each billing receipt once per execution tree. A failed
GET, including `404` for no observed calls, is not a measured zero. The runner
keeps collecting other known receipts unless attestation fails.
If a failed or canceled child has valid detail and billing but its `/llm-context`
returns `404`, retain confirmed charges as `partial`, or report `unknown` if
none are positive. Cycles, duplicate roots, missing or extra components and
conflicting receipts invalidate the affected costs. A mismatch between the case
and its final `turnExecutions` entry invalidates both scopes.

Read `coverageCounts`, `invalidCaseIds` and `complete` before using
`observedTotalsByCurrency`. These decimal strings sum confirmed component
amounts. A free parent and an unpriced child can produce a confirmed subtotal
of zero with `unknown` coverage for the turn. Never convert currencies,
reprice history or infer a total from an older single-execution receipt.

## Compare runs

[compare_benchmarks.py](compare_benchmarks.py) accepts only `tls-pinned`
HTTP matrices. Keep the client quiet, use matching cases, cache conditions and
model settings (`temperature` 0.0, `top_p` 1.0), and compare failing case IDs,
not just counts. `code_change` requires distinct builds. For `data_lifecycle`,
use one build and distinct verified vector states collected with `--data-state-file`.

```sh
uv run --locked --python 3.15.3 --project apps/api/benchmarks/grounded_query \
  python apps/api/benchmarks/grounded_query/compare_benchmarks.py \
  /path/to/baseline /path/to/candidate
```

The default latency limits are a 10% increase at each of p50, p95 and p99,
plus candidate limits of 12,000 ms at p50 and 30,000 ms at p95. Review
`coverageDowngrades` and cost changes by currency. To enforce a cost limit,
add `--max-cost-regression-percent` with a nonnegative decimal percentage.
This requires complete paired observations with matching case keys and currencies.
Multi-turn cases must pass for both the final query and the conversation. A
zero baseline permits only zero; an increase from zero has `regressionPercent: null`.

## Registry and case definitions

The registry is the set of [suite files](.) named `golden_<name>_suite.json`.
Use the file name to select a suite and its `suiteId` to identify results.
Suites block `--strict` by default. `compound_search` sets `strictBlocking`
to `false`; its failures still appear in the report. Use a JSON boolean,
not a string or `null`.

| File name component | `suiteId` | Coverage |
|---|---|---|
| `api_baseline` | `golden_api_baseline` | Wikipedia and Wikimedia sources |
| `code` | `golden_code_domain` | Declarations, structure and literals |
| `compound_search` | `golden_compound_search` | Multiple sources, ambiguity and follow-up questions |
| `graph_multihop` | `golden_graph_multihop` | Paths across entities and relations |
| `hardening` | `golden_hardening` | Units, configuration, tables, near matches and cross-document facts |
| `infrastructure` | `golden_infrastructure_domain` | Infrastructure and operations |
| `layout_noise` | `golden_layout_noise` | Lists and literals in noisy layouts |
| `multiformat` | `golden_multiformat_domain` | DOCX, PDF, PPTX and XLSX |
| `programming` | `golden_programming_domain` | Programming documentation and examples |
| `protocols` | `golden_protocols_domain` | Protocol specifications |
| `technical_contract` | `golden_technical_contract` | API contracts and exact identifiers |
| `upload_surface` | `golden_upload_surface` | DOCX, PDF, PPTX, PNG and JPG uploads |
| `workflow_strict` | `golden_workflow_strict` | Ordered procedures |

List every new [corpus](corpus/) file in a suite. Use identifiers and literals
from those files rather than a language-specific keyword list.

- `expectedDocumentsContains` checks the **first** result's file name or
  external key. `searchRequiredAll` checks combined chunk text across results.
- Use `answerRequiredAll` and `answerRequiredAny` for source literals.
  `answerOpeningRequiredAny` checks the first sentence. `answerForbiddenAny`
  respects word boundaries. `answerRequiredRegexAny` and `answerForbiddenRegexAny`
  run case-insensitively on the raw answer, including inline Markdown.
- Set `expectedClarification` to `true` or `false` to check `clarification.required`.
  A missing or different value fails `answer_clarification`. Omit the expectation
  or use `null` to skip this check.
- Every turn defaults to `allowedVerificationStates: ["verified"]`. If set,
  the list must be nonempty and contain only `verified` or `partially_supported`.
  The runner rejects invalid expectations before sending requests. Replay
  applies the same checks to the saved policy.

### Facts and caveats

Each item in `expectedFacts` or `mandatoryCaveats` needs all of these fields:

| Field | Requirement |
|---|---|
| `id` | Nonempty and unique across both arrays in the case |
| `fixture` | Relative path under `corpus/`, listed in `documents`; no traversal or symlink escape |
| `sourceExcerpt` | Exact nonempty UTF-8 excerpt, including whitespace |
| `sourceSha256` | SHA-256 of the entire file's bytes |
| `requiredAll` | Every listed literal must match |
| `requiredAny` | At least one literal must match if the array is nonempty |
| `requiredRegexAny` | At least one pattern must match if the array is nonempty |

At least one matcher array must be nonempty. Use nonempty literals and valid
patterns that cannot match empty text. Binary files need no annotations.
The excerpt identifies the source; matchers check the answer.

`source-backed-inline-markdown-v2` decodes HTML entities, unwraps paired inline
emphasis and code, and uses link labels. It normalizes case, whitespace and
Unicode dashes while preserving line boundaries and identifier underscores.
All nonempty groups must pass. These checks measure literal coverage, not
whether a citation supports a claim.

`answerCompleteness` reports matched and missing IDs, counts and fractions
separately for facts and caveats. Missing items fail `answer_facts` or
`answer_caveats`. Unannotated cases have `not_annotated` and null fractions;
failed executions report `unavailable`. Summaries show `annotationCoverage`
and item-weighted fractions for available annotated cases.

The comparator rescores raw answers only against matching definitions and
provenance. `answerCompleteness.policy` hashes the evaluator version and
annotations. Change the version if normalization changes. Annotations, turns
and clarification expectations affect definition hashes, not `corpusSha256`.
Keep offline scores and their policy IDs separate from the original captures.

### Multi-turn cases

Give each `precedingTurns` entry a unique `id` distinct from the final case ID,
a nonempty `question` and at least one answer matcher, fact or caveat.
Earlier turns do not inherit final retrieval or reference
requirements. For example, `inventory_wsdl` asks about checkout REST before
switching to the inventory SOAP WSDL.

The HTTP runner opens one conversation per case. Every turn, even a single
question, must match its `querySessionId` and have a distinct execution ID.
The runner checks the reply against `/query/executions/{id}`. It rejects
answers and charges from other conversations.

A failed expectation allows the next turn. A malformed response or a reused
session ID fails the case without retrying it. The runner keeps confirmed
answers and costs and moves to the next case. A broken runtime attestation
stops the entire run. Check `turnExecutions` for individual turns and
`conversationHistoryComplete` for gaps.

## Replay native MCP

[native_surface_evidence.py](native_surface_evidence.py) scores saved full
JSON-RPC exchanges with the HTTP answer and search checks. It never retries
or repairs an answer.

```sh
uv run --locked --python 3.15.3 --project apps/api/benchmarks/grounded_query \
  python apps/api/benchmarks/grounded_query/native_surface_evidence.py \
  --suite apps/api/benchmarks/grounded_query/golden_hardening_suite.json \
  --case aurora_quorum_fixed_size \
  --capture /path/to/preserved-native-case.json \
  --output /path/to/native-case-result.json
```

The capture contains exactly `schemaVersion: 1`, `suiteId`, `caseId`,
`caseDefinitionSha256` from `case_definition_sha256(case)`, `workspaceId` and
`libraryId` UUIDs, the explicit `library` reference and ordered `turns`.
Include all preceding turns and the final exchange. Each turn has three fields:

- `request`: JSON-RPC `2.0` with `id`, `method: tools/call` and
  `params: {name: grounded_answer, arguments: ...}`. Pass `library`, unchanged
  `query` and `responseProfile: full`. Only `conversationTurns`, `topK` and
  `includeDebug` are optional. Omit `maxReferences`.
- `response`: the matching raw result with `content` and `structuredContent`.
  Preserve the text block's answer and appended JSON. The appended JSON must
  match `structuredContent`, including `queryLanguage`. `executionDetail`, `answerBody`,
  IDs, completion and readiness must agree. Errors, compact responses,
  clarifications and answers requiring repair cannot serve as final answers.
- `observation`: include `timing`, `cost` and `search`. Set unavailable fields
  to `null`. `timing` needs `source: captured` and finite nonnegative
  `answerLatencyMs`; add `searchLatencyMs` only for an observed search.
  [Cost](#query-execution-cost) needs the matching root execution and both
  request and response turns. `search` contains `workspaceId`, `libraryId`,
  `queryText` and `responsePayload` for the separate rank probe. Without that
  probe there are no ranks and strict scoring fails.
  To check chunk ownership independently of search, include
  `observation.verifiedChunkDocuments` from `compact_verified_catalog`
  using the verified corpus for that turn and its `chunkReferences`.
  A filename counts only for a matching document ID and revision with an
  unambiguous name. Never derive the catalog from response titles.

For `conversationTurns`, repeat each prior user `query` and assistant
`answerBody` in order, without the appended JSON. Do not truncate. Execution
IDs must be unique; transient MCP conversation IDs may differ. Limits:
16 MiB, 64 JSON levels, 11 exchanges, 20 history entries, 1,200 characters
per history entry and 4,000 per question. Omit duplicate keys, headers and
credentials. The result retains `rawNativeEvidence`, per-turn scores, timing
and cost. Exit `0` requires every turn to pass; `1` means failure or rejection.

## Compare visible answers

[visible_surface_comparison.py](visible_surface_comparison.py) compares
single-turn rendered UI answers and external MCP captures, including compact
responses. It does not score retrieval or open links.

```sh
make benchmark-visible-compare \
  IRONRAG_BENCHMARK_VISIBLE_SUITE=/path/to/frozen-suite.json \
  IRONRAG_BENCHMARK_VISIBLE_MANIFEST=/path/to/trusted-manifest.json \
  IRONRAG_BENCHMARK_VISIBLE_RECEIPTS=/path/to/receipts \
  IRONRAG_BENCHMARK_VISIBLE_OUTPUT=/path/to/comparison.json
```

Freeze the manifest independently of the receipts. Record the Git revision,
build digest and each selected case's definition and question hashes, scope,
execution IDs and, per surface, `verifiedCatalog`: compact trusted records with
`documentId`, `revisionId`, `fileName` and `ambiguousFileName`, plus separate hashes
for the capture and visible text. List only referenced revisions, once each in order
of first reference, even if the answer is absent. Chunk and window references must match a catalog
document–revision pair; other references must have a catalog revision and any
document ID must match it. Distinct chunk IDs count once, and ambiguous filenames
cannot establish relevance by name. For a subset, use a separately identified suite. `validate_manifest`
and `validate_receipt` define the exact fields.

Store one receipt per `(caseId, surface)` for `ui` or `external_mcp`:

- Capture the exact visible answer and its UTF-8 SHA-256. For UI use rendered
  text, excluding the source panel. Keep exact preserve spans, warnings and
  readiness separate from answer quality.
- Record primary, visible, child and repair IDs. The UI parent owns the turn;
  repairs are ordered children, not direct MCP calls. For external MCP the last
  repair owns the visible answer if one occurred.
- Record links and revisions. A `document_window` uses `documentId`,
  `revisionId`, `sliceStartOffset` and `sliceEndOffset` instead of `id`.
  The half-open range counts Unicode scalar values. Windows count toward
  `documentWindowReferenceCount`, not chunk or prepared-segment minimums.
- Keep timing, billing references, replay and recovery observations. Recover
  interrupted captures by reading the original execution, not repeating a POST.
  Use `present`, `none` (observed empty), `absent` (missing) or `not_applicable`.
  Unknown workspace: `workspaceId: null, workspaceStatus: absent`.

Set `opened` on each `links.answer` or `links.sourcePanel` item only from an
observed attempt. Any `false` fails `linkOpening.pass`; all `true` with at
least one link pass. Otherwise it is `null`. Empty groups are valid. Missing
observations on existing links are gaps. Opening a link alone does not verify
the revision. Keep `answerPass` separate.

Exit `0` requires both surfaces, complete evidence and no failed checks.
Missing evidence takes precedence over failures (`incomplete`), but
`failedChecks` still lists observed failures. A required verification marked
`not_applicable` is a gap; a disallowed state is a failure. Failed, incomplete
or rejected evidence exits `1`.

### Paired timing plan

Use the candidate as the main input and supply all three extra Make variables:
`IRONRAG_BENCHMARK_VISIBLE_PERFORMANCE_PLAN`,
`IRONRAG_BENCHMARK_VISIBLE_BASELINE_MANIFEST` and
`IRONRAG_BENCHMARK_VISIBLE_BASELINE_RECEIPTS`. Freeze the plan before scoring:

```json
{
  "schemaVersion": 1,
  "kind": "visible-performance-plan/1",
  "suiteId": "<suite id>",
  "caseSetSha256": "<frozen case set>",
  "baseline": {"manifestSha256": "<sha>", "requestProfileSha256": "<sha>"},
  "candidate": {"manifestSha256": "<sha>", "requestProfileSha256": "<sha>"},
  "minimumPairs": {"ui": 10, "external_mcp": 10},
  "uiClock": "ui_monotonic_submit_to_first_useful_dom_sse"
}
```

Use different source revisions and binaries, but the same observed request
profile, case set, declared `(caseId, surface)` pairs, definitions, questions
and scope. Query and runtime IDs must be unique across both runs. Missing
captures remain in the denominator. Verify cache conditions, opened revisions
and actual charges separately.

Each pair needs a ready, passing answer, positive finite `lineage.latency`
matching the manifest's `latencyMs` and `latencySource`, and
`replay: {"status": "none", "executionIds": []}` in both receipts and manifests.

| Clock | Additional requirement |
|---|---|
| `ui_monotonic_submit_to_first_useful_dom_sse` | `recovery: none` |
| `ui_monotonic_submit_to_first_useful_dom_exact_readback` | `recovery: present` with only `GET /v1/query/executions/{primaryExecutionId}` |
| `external_mcp_client_primary_call_wall` | The primary call owns the answer, not a repair |

Use one UI clock throughout. Manifest and receipt recovery must match.
The `performance` section lists pairs, exclusions and nearest-rank p90 by
surface. Each surface needs all declared pairs, at least `minimumPairs`
(10 to 1,000) and both p90 values above rounding resolution. Otherwise its
result is incomplete. Exit `0` requires `candidateP90 <= 0.75 * baselineP90`
on both surfaces. The minimum pair count alone does not establish statistical
confidence.
