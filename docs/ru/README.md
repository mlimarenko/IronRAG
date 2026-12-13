# Документация IronRAG

[![Последний релиз](https://img.shields.io/github/v/release/mlimarenko/IronRAG?style=flat-square&logo=github&color=16855b)](https://github.com/mlimarenko/IronRAG/releases)
[![Загрузки pipingspace/ironrag-backend](https://img.shields.io/docker/pulls/pipingspace/ironrag-backend?style=flat-square&logo=docker&logoColor=white&color=2496ed)](https://hub.docker.com/r/pipingspace/ironrag-backend)

[О проекте](../../README.md) · [English](../en/README.md)

## Установка и настройка

- [Установить или обновить IronRAG](./INSTALL.md) в Docker Compose или Kubernetes.
- [Выбрать профиль и лимиты](./CAPACITY-PLANNING.md) по нагрузке на БД, API и воркер.
- [Подключить провайдера и выбрать модели](./AI-BINDINGS.md) или [запустить Ollama](./OLLAMA.md).
- [Настроить вход, SSO и права](./IAM.md), [сменить ключ шифрования](./CREDENTIAL-ENCRYPTION.md).
- [Настроить nginx, обратный прокси и оформление](./FRONTEND-TRANSPORT.md).

## Данные и интеграции

- [Загрузить документы, проверить готовность, сохранить или восстановить библиотеку](./PIPELINE.md).
- [Подключить MCP-клиент](./MCP.md) для поиска и ответов с источниками.
- [Синхронизировать источники через коннекторы](../../connectors/README.md) и [принимать вебхуки](./WEBHOOK.md).

## Обслуживание

- [Команды CLI и миграции схемы](./CLI.md).
- [Расходы на модели и полнота учета](./BILLING-COSTS.md).
- [Журналы и диагностика ошибок](./OBSERVABILITY.md).
- [Метрики и восстановление векторов](./VECTOR-LIFECYCLE-OBSERVABILITY.md).
- [Цели качества сервиса и оповещения](./SLO.md).
