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
