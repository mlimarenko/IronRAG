# Документация IronRAG

[![Последний релиз](https://img.shields.io/github/v/release/mlimarenko/IronRAG?style=flat-square&logo=github&color=16855b)](https://github.com/mlimarenko/IronRAG/releases)
[![Загрузки pipingspace/ironrag-backend](https://img.shields.io/docker/pulls/pipingspace/ironrag-backend?style=flat-square&logo=docker&logoColor=white&color=2496ed)](https://hub.docker.com/r/pipingspace/ironrag-backend)

[![Бэкенд Rust 1.101.0 (минимум 1.101)](https://img.shields.io/badge/backend-Rust%201.101.0-b84f2b?style=flat-square&logo=rust)](../../Cargo.toml)
[![PostgreSQL 19.0 и pgvector 1.0.0](https://img.shields.io/badge/PostgreSQL-19.0%20%C2%B7%20pgvector%201.0.0-3178c6?style=flat-square&logo=postgresql)](./VECTOR-LIFECYCLE-OBSERVABILITY.md)
[![Redis 8.12.2](https://img.shields.io/badge/Redis-8.12.2-dc382d?style=flat-square&logo=redis&logoColor=white)](../../docker-compose.yml)
[![React 19.3.1](https://img.shields.io/badge/React-19.3.1-3178c6?style=flat-square&logo=react)](../../apps/web/package.json)
[![API MCP 2025-11-25](https://img.shields.io/badge/API-MCP%202025--11--25-7050ac?style=flat-square&logo=modelcontextprotocol)](./MCP.md)
[![Развёртывание в Kubernetes с Helm 3 или новее (минимум)](https://img.shields.io/badge/deploy-Kubernetes%20Helm%203%2B-2496ed?style=flat-square&logo=kubernetes&logoColor=white)](./INSTALL.md)

[О проекте](../../README.md) · [English](../en/README.md)

## Установка и настройка

- [Установить или обновить IronRAG](./INSTALL.md) в Docker Compose или Kubernetes.
- [Выбрать профиль и лимиты](./CAPACITY-PLANNING.md) по нагрузке на БД, API и воркер.
- [Подключить провайдера и выбрать модели](./AI-BINDINGS.md) или [запустить Ollama](./OLLAMA.md).
- [Настроить вход, SSO и права](./IAM.md), [сменить ключ шифрования](./CREDENTIAL-ENCRYPTION.md).
- [Настроить nginx, обратный прокси и оформление](./FRONTEND-TRANSPORT.md).

## Данные и интеграции

- [Загрузить документы, проверить готовность, сохранить или восстановить библиотеку](./PIPELINE.md).
- [Продолжить беседу или получить ответ после обрыва связи](./PIPELINE.md#беседы-и-восстановление-ответа).
- [Подключить MCP-клиент](./MCP.md) и [проверить результат вызова](./MCP.md#как-проверить-результат).
- [Настроить коннектор](../../connectors/README.md), [проверить обход](../../connectors/README.md#check-a-sweep) и [разобрать отсрочку YouTrack](./OBSERVABILITY.md#почему-youtrack-отложил-обновление).
- [Получать уведомления IronRAG о публикации и удалении документов](./WEBHOOK.md).

## Обслуживание

- [Команды CLI](./CLI.md) и [миграции схемы](./CLI.md#переходы-схемы).
- [Возобновить задание](./CLI.md#как-возобновить-задание) или [выяснить, почему не обновился граф](./CLI.md#почему-граф-не-обновился).
- [Расходы на модели](./BILLING-COSTS.md) и [стоимость ответа ассистента](./BILLING-COSTS.md#стоимость-ответа-ассистента).
- [Найти запрос в журнале](./OBSERVABILITY.md) и [измерить время ответа](./OBSERVABILITY.md#интервалы-запроса).
- [Состояние и очистка векторов](./VECTOR-LIFECYCLE-OBSERVABILITY.md).
- [Цели качества сервиса и оповещения](./SLO.md).
