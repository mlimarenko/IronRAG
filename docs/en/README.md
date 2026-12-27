# IronRAG documentation

[![Latest release](https://img.shields.io/github/v/release/mlimarenko/IronRAG?style=flat-square&logo=github&color=16855b)](https://github.com/mlimarenko/IronRAG/releases)
[![Docker pulls for pipingspace/ironrag-backend](https://img.shields.io/docker/pulls/pipingspace/ironrag-backend?style=flat-square&logo=docker&logoColor=white&color=2496ed)](https://hub.docker.com/r/pipingspace/ironrag-backend)

[![Rust 1.101.0 backend (minimum 1.101)](https://img.shields.io/badge/backend-Rust%201.101.0-b84f2b?style=flat-square&logo=rust)](../../Cargo.toml)
[![PostgreSQL 19.0 and pgvector 1.0.0](https://img.shields.io/badge/PostgreSQL-19.0%20%C2%B7%20pgvector%201.0.0-3178c6?style=flat-square&logo=postgresql)](./VECTOR-LIFECYCLE-OBSERVABILITY.md)
[![Redis 8.12.2](https://img.shields.io/badge/Redis-8.12.2-dc382d?style=flat-square&logo=redis&logoColor=white)](../../docker-compose.yml)
[![React 19.3.1](https://img.shields.io/badge/React-19.3.1-3178c6?style=flat-square&logo=react)](../../apps/web/package.json)
[![MCP API 2025-11-25](https://img.shields.io/badge/API-MCP%202025--11--25-7050ac?style=flat-square&logo=modelcontextprotocol)](./MCP.md)
[![Kubernetes deployment with Helm 3 or newer (minimum)](https://img.shields.io/badge/deploy-Kubernetes%20Helm%203%2B-2496ed?style=flat-square&logo=kubernetes&logoColor=white)](./INSTALL.md)

[Project overview](../../README.md) · [Русский](../ru/README.md)

## Setup

- [Install or upgrade IronRAG](./INSTALL.md) with Docker Compose or Kubernetes.
- [Choose a profile and resource limits](./CAPACITY-PLANNING.md) for your database, API and workers.
- [Configure providers and models](./AI-BINDINGS.md) or [run Ollama](./OLLAMA.md).
- [Manage sign-in, SSO and permissions](./IAM.md) and [rotate the encryption key](./CREDENTIAL-ENCRYPTION.md).
- [Configure nginx, a reverse proxy and branding](./FRONTEND-TRANSPORT.md).

## Data and integrations

- [Import documents, check readiness, back up or restore a library](./PIPELINE.md).
- [Continue a conversation or recover an interrupted answer](./PIPELINE.md#conversations-and-interrupted-answers).
- [Connect an MCP client](./MCP.md) and [check a tool result](./MCP.md#check-the-result).
- [Set up a connector](../../connectors/README.md), [check a sweep](../../connectors/README.md#check-a-sweep) and [diagnose deferred YouTrack updates](./OBSERVABILITY.md#why-a-youtrack-update-was-deferred).
- [Receive webhooks when IronRAG publishes a revision or deletes a document](./WEBHOOK.md).

## Operations

- [CLI commands](./CLI.md) and [schema migrations](./CLI.md#schema-rollout).
- [Resume a job](./CLI.md#resume-a-job) or [find out why the graph did not update](./CLI.md#why-the-graph-did-not-update).
- [Model costs](./BILLING-COSTS.md) and [the cost of an assistant turn](./BILLING-COSTS.md#cost-of-an-assistant-turn).
- [Find a request in the logs](./OBSERVABILITY.md) and [measure response time](./OBSERVABILITY.md#query-intervals).
- [Vector inventory and cleanup](./VECTOR-LIFECYCLE-OBSERVABILITY.md).
- [Service objectives and alerts](./SLO.md).
