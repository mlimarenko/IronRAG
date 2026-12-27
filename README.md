<p align="center">
  <img src="./docs/assets/ironrag-logo.svg" alt="IronRAG" width="144">
</p>

# IronRAG

<p align="center">
  <a href="https://github.com/mlimarenko/IronRAG/stargazers"><img src="https://img.shields.io/github/stars/mlimarenko/IronRAG?style=flat-square&amp;logo=github&amp;color=e3a008" alt="GitHub stars"></a>
  <a href="https://github.com/mlimarenko/IronRAG/releases"><img src="https://img.shields.io/github/v/release/mlimarenko/IronRAG?style=flat-square&amp;logo=github&amp;color=16855b" alt="Latest release"></a>
  <a href="https://hub.docker.com/r/pipingspace/ironrag-backend"><img src="https://img.shields.io/docker/pulls/pipingspace/ironrag-backend?style=flat-square&amp;logo=docker&amp;logoColor=white&amp;color=2496ed" alt="Docker pulls for pipingspace/ironrag-backend"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-MIT-7654c4?style=flat-square" alt="License: MIT"></a>
</p>

<p align="center">
  <a href="./Cargo.toml"><img src="https://img.shields.io/badge/backend-Rust%201.101.0-b84f2b?style=flat-square&amp;logo=rust" alt="Rust 1.101.0 backend (minimum 1.101)"></a>
  <a href="./docs/en/VECTOR-LIFECYCLE-OBSERVABILITY.md"><img src="https://img.shields.io/badge/PostgreSQL-19.0%20%C2%B7%20pgvector%201.0.0-3178c6?style=flat-square&amp;logo=postgresql" alt="PostgreSQL 19.0 and pgvector 1.0.0"></a>
  <a href="./docker-compose.yml"><img src="https://img.shields.io/badge/Redis-8.12.2-dc382d?style=flat-square&amp;logo=redis&amp;logoColor=white" alt="Redis 8.12.2"></a>
  <a href="./apps/web/package.json"><img src="https://img.shields.io/badge/React-19.3.1-3178c6?style=flat-square&amp;logo=react" alt="React 19.3.1"></a>
  <a href="./docs/en/MCP.md"><img src="https://img.shields.io/badge/API-MCP%202025--11--25-7050ac?style=flat-square&amp;logo=modelcontextprotocol" alt="MCP API 2025-11-25"></a>
  <a href="./docs/en/INSTALL.md"><img src="https://img.shields.io/badge/deploy-Kubernetes%20Helm%203%2B-2496ed?style=flat-square&amp;logo=kubernetes&amp;logoColor=white" alt="Kubernetes deployment with Helm 3 or newer (minimum)"></a>
</p>

Search your documents and ask questions in the web app, over REST or from an
MCP client. Use `grounded_answer` for an answer with citations, or search for
passages and read the originals.

[English documentation](./docs/en/README.md) · [Документация на русском](./docs/ru/README.md) · [Releases](https://github.com/mlimarenko/IronRAG/releases)

## Quick start

For a small installation on one host, start with Docker Compose, **4 vCPU and
6 GiB RAM**. On a 6 GiB host the installer suggests `micro` for trials. Choose
`small` for the standard Compose memory limits. See [capacity planning](./docs/en/CAPACITY-PLANNING.md)
for measured peaks and upgrade headroom.

For a **new** installation, download the installer and review the plan:

```sh
curl -fsSL https://raw.githubusercontent.com/mlimarenko/IronRAG/master/install.sh -o install.sh
bash install.sh --profile small --plan-only --non-interactive
bash install.sh --profile small
```

The installer writes to `./ironrag`. Its [automatic version selection](./docs/en/INSTALL.md#new-installation)
can pick a tag newer than the latest GitHub release. For an [upgrade](./docs/en/INSTALL.md#upgrades),
specify the release tag and keep the original `.env`, encryption key and volumes.

1. Run `docker compose -f ironrag/docker-compose.yml ps -a`. Check that `startup`
   exited with code 0 and the application services are healthy.
2. Open [http://127.0.0.1:19000](http://127.0.0.1:19000). Sign in or create the
   first administrator if you skipped that step in the installer.
3. [Assign models to tasks](./docs/en/AI-BINDINGS.md).
   Check where the models run before uploading private data. Scans and images
   require a Vision model bound to `extract_text`.
4. Upload a document to a library. Check its [processing status](./docs/en/PIPELINE.md),
   then ask a question and follow the citations.

![IronRAG demo: browse the dashboard, libraries and documents, then filter the graph, inspect connections and switch layouts](./docs/assets/readme-flow.gif)

## Deployment and integration

PostgreSQL with pgvector stores documents, vectors and the graph. Original
files live on a volume or in S3-compatible storage. The API handles queries,
workers process imports and Redis caches results.

| Task | English | Русский |
| --- | --- | --- |
| Compose or Kubernetes | [Installation](./docs/en/INSTALL.md) | [Установка](./docs/ru/INSTALL.md) |
| Size a deployment | [Resources](./docs/en/CAPACITY-PLANNING.md) | [Ресурсы](./docs/ru/CAPACITY-PLANNING.md) |
| Import and restore data | [Documents](./docs/en/PIPELINE.md) | [Документы](./docs/ru/PIPELINE.md) |
| Connect an AI client | [MCP](./docs/en/MCP.md) | [MCP](./docs/ru/MCP.md) |
| Configure models | [Bindings](./docs/en/AI-BINDINGS.md) | [Привязки](./docs/ru/AI-BINDINGS.md) |
| Check the cost of an answer | [Model costs](./docs/en/BILLING-COSTS.md#cost-of-an-assistant-turn) | [Стоимость ответа](./docs/ru/BILLING-COSTS.md#стоимость-ответа-ассистента) |
| Manage access | [Permissions](./docs/en/IAM.md) | [Права доступа](./docs/ru/IAM.md) |

Use [connectors](./connectors/README.md) to synchronize BookStack, Confluence,
YouTrack or Git repositories. The [pipeline diagram](./docs/assets/readme-architecture.png)
shows how content reaches search and answers.

## Development

- Use the [Makefile](./Makefile) targets. Point `IRONRAG_DATABASE_URL` at a
  dedicated test instance: integration tests drop and recreate databases.
  `DATABASE_URL` alone does not select the test instance. Check that the
  requested tests ran, not just that the command exited successfully.
- Vector dimensions depend on the library's embedding models. Use
  [the PostgreSQL vector configuration](./apps/api/src/infra/postgres/pg_vector_config.rs)
  for search and restore. Test more than one dimension.
- Keep the assistant and external clients on the [same MCP contract](./apps/api/tests/MCP_PARITY.md).
  Check both clients after changing retrieval or answers.
- Add interface strings in both `apps/web/src/shared/i18n/ru.json` and `en.json`.
  Run `make frontend-i18n-audit`. Record user-visible changes in the
  [changelog](./CHANGELOG.md).

## License

[MIT](./LICENSE)
