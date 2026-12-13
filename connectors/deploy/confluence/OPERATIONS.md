# Коннектор Confluence

Подготовьте `.env` и `routing.yaml` по [инструкции запуска](../../README.md#run-a-connector).
В этом каталоге [Compose](./docker-compose.yml) запускает `confluence-connector`
и публикует порт `8088` на `127.0.0.1`. Для приема вебхуков через
`/webhook/confluence` выберите `RUN_MODE=webhook` или `RUN_MODE=both` и
настройте внешний прокси с HTTPS.

```sh
curl -fsS http://127.0.0.1:8088/health
```

Сверьте `connector` и `version` с источником и тегом `IRONRAG_VERSION`.
Если контейнер перезапускается с `sqlite3.OperationalError: attempt to write a readonly database`,
проверьте [права на том состояния](../../README.md#state-volume-permissions).
Вместо `bookstack-connector` укажите `confluence-connector`.

Для ручной проверки API IronRAG используйте [вход по паролю](../../../docs/ru/IAM.md#маршруты-сессии-и-токенов)
и сессионную cookie `ironrag_ui_session`. Для синхронизации коннектору нужен
отдельный `IRONRAG_API_TOKEN`.
