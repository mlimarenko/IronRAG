# IronRAG documentation

[![Latest release](https://img.shields.io/github/v/release/mlimarenko/IronRAG?style=flat-square&logo=github&color=16855b)](https://github.com/mlimarenko/IronRAG/releases)
[![Docker pulls for pipingspace/ironrag-backend](https://img.shields.io/docker/pulls/pipingspace/ironrag-backend?style=flat-square&logo=docker&logoColor=white&color=2496ed)](https://hub.docker.com/r/pipingspace/ironrag-backend)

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
