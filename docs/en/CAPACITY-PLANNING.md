# Capacity planning

For a small Compose deployment with one worker and filesystem storage, start
with **6 GiB RAM and 4 vCPU**. On a 6 GiB host the installer suggests `micro`.
Select `small` explicitly for the standard Compose memory limits:

```sh
bash install.sh --profile small --non-interactive --plan-only
```

This prints a proposal without writing files or starting containers. Before
an upgrade, allow for the migrator running alongside the old application.
Their combined `small` limits **exceed 6 GiB**.

## Installer profiles

All memory figures below are in MiB. The sums are container limits, not
predicted simultaneous usage.

| Profile | Automatic choice by host RAM | Database | Worker | Steady state | Cold start | Upgrade with old app running |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `micro` | Below 8 GiB | 1024 | 1280 | 3360 | 2208 | 4384 |
| `small` | 8 ≤ RAM < 16 GiB | 2048 | 1536 | 4640 | 4256 | 6688 |
| `medium` | 16 ≤ RAM < 32 GiB | 4096 | 1536 | 6688 | 8352 | 10784 |
| `large` | 32 GiB or more | 8192 | 1536 | 10784 | 16544 | 18976 |

- Steady state includes PostgreSQL, Redis, the API, one worker and nginx.
  Cold start includes PostgreSQL, Redis and the one-shot `startup` migrator,
  which has the same limit as the database.
- The installer warns about upgrade overlap but does not stop the old app
  first. If the combined limits leave too little room, add RAM or schedule
  downtime. Drain work and stop `backend`, `worker` and `frontend` before upgrading.
- Reserve 512 MiB or 12% of RAM for the host, whichever is larger. Add the
  limits of any extra replicas, bundled S4 and other services on the host.
- Use `micro` for trials. Its database hit the cap during an index build.
  An existing `.env` with any pinned plan setting keeps the entire plan.
  `--recompute-resources` replaces it, including manual adjustments. Check
  the settings before [upgrading](./INSTALL.md).

## Container defaults and measured peaks

The first two numeric columns show measured memory in MiB. The other columns
give **vCPU / MiB** per container. Kubernetes uses requests for placement and
as the denominator for utilization-based autoscaling.

| Component | Startup | Run peak | Compose limit | Helm request | Helm limit |
| --- | ---: | ---: | ---: | ---: | ---: |
| PostgreSQL | 177 | 1143 | 2 / 2048 | 0.5 / 512 | 2 / 4096 |
| Migrator `startup` | 31 | 31 | 2 / 2048 | 0.5 / 512 | 2 / 4096 |
| API `backend` | 20 | 221 | 2 / 768 | 0.25 / 256 | 2 / 768 |
| Ingest `worker` | 19 | 319 | 2 / 1536 | 0.5 / 256 | 2 / 1536 |
| Redis | 17 | 109 | 0.5 / 160 | 0.2 / 128 | 1 / 768 |
| nginx `frontend` | 31 | 77 | 0.5 / 128 | 0.1 / 64 | 0.5 / 128 |
| S4 `s4core`, separate run | 29 | 124 | 1 / 512 | 0.25 / 128 | 1 / 512 |

S4 is optional in [Compose](../../docker-compose.yml). The [Helm chart](../../charts/ironrag/values.yaml)
enables S4 and runs two API pods, two web pods and one worker by default.
Size nodes for your overrides, rollout replicas and auxiliary containers.

### Measurements

The isolated Compose run used IronRAG `0.6.6-rc.31955`, PostgreSQL 19.0,
pgvector 0.8.7 and cgroup v2 with swap disabled. `memory.peak` includes the
file cache. Measure your own workload before treating these peaks as limits.

| Workload | Result |
| --- | --- |
| Cold start with an empty database | 18.1 s. No OOM kills or restarts during the main run. |
| 20 files in four libraries, up to four concurrent ingest attempts | Text became readable for all PDF, DOCX, PPTX, XLSX and HTML files. |
| Four clients, 64 name searches and 64 document list requests | p95 was 178 ms for search and 127 ms for lists. PostgreSQL hit its CPU quota in all 21 observed periods. |
| A 24-page scan and a 26-page PDF with embedded rasters (42.7 MiB) | Xberg returned all pages. Both jobs stopped at recognition without `extract_text`. |
| HNSW build over 12,000 vectors with 1536 dimensions | PostgreSQL hit 1024 MiB on `micro` without an OOM kill. With a 2048 MiB limit, it peaked at 1143 MiB. |
| 2400 expiring Redis writes | Redis evicted 674 keys at `maxmemory=96mb`. |
| Repeat with S4 instead of a filesystem volume | The downloaded source matched the original SHA-256. The worker peaked at 360 MiB. |

Xberg extracts native text and structure and renders pages without running a
local OCR model. These measurements exclude Vision inference, model-backed
answers and large graph rebuilds.

## What to scale first

Compare the same workload before and after each change. Record latency, age of
the oldest queued job and container counters. For example, on cgroup v2:

```sh
docker compose exec -T worker cat /sys/fs/cgroup/memory.current /sys/fs/cgroup/memory.peak \
  /sys/fs/cgroup/memory.events /sys/fs/cgroup/cpu.stat
```

`memory.current` shows current usage. Compare increases in `max`, `oom_kill`
and `nr_throttled` over the test interval, not totals since startup.

| Symptom | First check or change |
| --- | --- |
| PostgreSQL hits its memory limit during indexing or graph reads | Raise `IRONRAG_DB_MEMORY_LIMIT`. In Helm, adjust `dependencies.postgres.resources`; `startup.resources` is separate. |
| Queries slow down | Raise `IRONRAG_DB_CPUS` for database CPU throttling. Check storage and caches for read stalls. More API cores will not shorten provider calls. |
| `PoolTimedOut` with free RAM | Reduce simultaneous uploads or [resize the pool](#connections-and-concurrency) before changing server `max_connections`. |
| The import queue grows | Raise `IRONRAG_WORKER_CPUS` for CPU throttling. For `xberg_insufficient_memory`, increase `IRONRAG_WORKER_MEMORY_LIMIT` or reduce concurrency. Test large PDFs separately. |
| The API runs short of resources | Raise `IRONRAG_BACKEND_CPUS` for CPU throttling or `IRONRAG_BACKEND_MEMORY_LIMIT` for upload and query memory spikes. Ingest workers do not serve API requests. |
| Redis evictions and cache misses increase | Raise `IRONRAG_REDIS_MAXMEMORY` and `IRONRAG_CACHE_MEMORY_LIMIT` together. Leave room for client buffers and the allocator. The defaults are 96/160 MiB in Compose and 512/768 MiB in Helm. |
| Source transfers slow down | Check nginx temporary disk space, network and storage throughput. Bundled S4 uses `IRONRAG_S4CORE_MEMORY_LIMIT` and `IRONRAG_S4CORE_CPUS`. |

## Connections and concurrency

Divide the deployment budget `IRONRAG_DATABASE_MAX_CONNECTIONS` by the sum of
`IRONRAG_API_REPLICAS` and `IRONRAG_WORKER_REPLICAS`, rounding down. Each
process needs at least four connections, including control connections.
Leave room on the server for four separate `startup` connections and other clients.

- Unmodified Compose uses a budget of 20. The installer sets 20, 25, 30 and 32
  for `micro`, `small`, `medium` and `large` respectively. In a separate test,
  some requests from eight upload clients timed out at 20. At 40 with the same CPU and memory
  limits, all 20 files published text.
- Helm adds one API replica for rollouts. When autoscaling is on, use each
  scaled role's maximum replica count. For 10 API and 10 worker pods the
  minimum `app.databaseMaxConnections` is `4 × (10 + 1 + 10) = 84`.
- Set `IRONRAG_WORKER_REPLICAS` in Compose or `worker.replicaCount` in Helm.
  Budget for each worker. Concurrency also depends on worker memory and database
  capacity.

The current admission limits are higher than the concurrency measured above.
Do not size for 20 simultaneous imports using peaks from four attempts.
Start with lower limits on a small host and measure with your largest files.

| Import limit | Default |
| --- | ---: |
| `IRONRAG_INGESTION_MAX_PARALLEL_JOBS_GLOBAL` | 20 |
| `IRONRAG_INGESTION_MAX_PARALLEL_JOBS_PER_WORKSPACE` | 15 |
| `IRONRAG_INGESTION_MAX_PARALLEL_JOBS_PER_LIBRARY` | 10 |

Provider limits apply per endpoint **per process**. Standard Compose reserves
4 of 16 concurrent slots for queries and allows 8 requests/s with a burst of 16.
Check the combined rate across replicas against your provider quota. For
`query_admission_rejected` (HTTP 503), check the API queue: Compose defaults to
32 concurrent turns, 80 waiting and a 15 s admission timeout.

## PostgreSQL memory and storage

Bundled Compose defaults to `max_connections=100`, `shared_buffers=128MB`,
`work_mem=4MB` and 256 MiB of `/dev/shm`. Raising the container limit does not
change those settings. Command-line values take precedence over `ALTER SYSTEM`.
Check the running database:

```sql
SELECT name, setting, unit, source FROM pg_settings
WHERE name IN ('shared_buffers', 'work_mem', 'max_connections', 'maintenance_work_mem',
               'io_method', 'effective_io_concurrency', 'maintenance_io_concurrency');

SELECT round(100.0 * sum(heap_blks_hit)
             / nullif(sum(heap_blks_hit + heap_blks_read), 0), 1) AS hit_pct
FROM pg_statio_user_tables;
```

- A `shared_buffers` miss can still hit the OS cache. Compare the hit rate
  with `pg_stat_io` and disk latency. Enable `track_io_timing` for read times.
  Leave room for the OS and database processes when tuning `IRONRAG_POSTGRES_SHARED_BUFFERS`.
- `IRONRAG_POSTGRES_WORK_MEM` applies per sort or hash operation. Account for
  concurrent operations and `maintenance_work_mem` during index builds.
  For `could not resize shared memory segment`, check `IRONRAG_POSTGRES_SHM_SIZE`.
  Used shared memory counts against the container limit.
- PostgreSQL 19 uses `io_min_workers` and `io_max_workers` for `io_method=worker`,
  not `io_workers`. After `REINDEX INDEX CONCURRENTLY` on an expression index,
  run `ANALYZE` on its table and compare estimated and actual row counts.
- pgvector 1.0 supports asynchronous index reads. For bundled PostgreSQL, set
  `IRONRAG_POSTGRES_EFFECTIVE_IO_CONCURRENCY` in Compose or
  `dependencies.postgres.effectiveIoConcurrency` in Helm (0–1000). Leave it
  unset to use the server default. Zero disables prefetching. Measure on the
  target disks with an index larger than the cache; a warm run does not
  establish the best value. Configure external servers separately.

For vector storage, multiply rows by dimensions and by 4 bytes for `vector`
up to 2000 dimensions or 2 bytes for `halfvec` above 2000. One million
`vector(1536)` or `halfvec(3072)` rows use 6.144 GB for components alone.
Budget separately for indexes, text, graphs, WAL, sources, backups and rebuilds.

Graph rebuilds read batches but retain node and edge indexes for validation
and publication. Graph preparation needs temporary space for both raw and
compressed files. API graph prewarming is off by default. If first queries are
slow, measure memory on the largest libraries before enabling
`IRONRAG_RUNTIME_GRAPH_PROJECTION_PREWARM_ENABLED`. Limit the number of libraries
with `IRONRAG_RUNTIME_GRAPH_PROJECTION_PREWARM_MAX_LIBRARIES`.

### Filtered HNSW query bounds

`IRONRAG_PG_HNSW_BUILD_BUDGET_BYTES` (3,000,000,000 bytes) guides neighbor
selection during index construction. It does not cap PostgreSQL memory.
Queries filtered by library and model have separate settings:

| Setting | Default | Range |
| --- | ---: | ---: |
| `IRONRAG_PG_HNSW_EF_SEARCH` | 400 | 1–1000 |
| `IRONRAG_PG_HNSW_MAX_SCAN_TUPLES` | 50000 | 1–1000000 |
| `IRONRAG_PG_HNSW_SCAN_MEM_MULTIPLIER` | 2 | 1–64 |
| `IRONRAG_PG_HNSW_EXACT_FALLBACK_MAX_ROWS` | 10000 | 0–100000 |

An approximate search that returns too few results can retry with an exact
search on small sets. The last setting caps eligibility by manifest row count;
`0` disables the retry. Compare recall, latency and memory together.

Use `EXPLAIN (ANALYZE, BUFFERS, SETTINGS)` on representative read queries.
Check the index name, rows removed by filters and actual versus estimated
rows. IronRAG sets `hnsw.iterative_scan = strict_order` locally. That
maintains distance order, not an exact result set. Compare the top-k IDs
against exact search with the same library, model, time and visibility
filters. Record p95, p99 and CPU on the same query set. A full result page
alone does not prove recall.
