# Исходящие вебхуки

IronRAG отправляет подписанный HTTP POST при публикации ревизии или удалении
документа. Для загрузки данных из сторонней системы используйте
[коннектор](../../connectors/README.md) или [API документов](./PIPELINE.md).

## Создать подписку

Нужно право `workspace_admin` в рабочем пространстве. Пример подписки на
все библиотеки (`libraryId: null`):

```http
POST /v1/webhooks/workspaces/{workspaceId}/subscriptions
Content-Type: application/json

{
  "libraryId": null,
  "displayName": "Поисковый индекс",
  "targetUrl": "https://hooks.example.com/ironrag-events",
  "secret": "<ключ подписи из защищенного хранилища>",
  "eventTypes": ["revision.ready", "document.deleted"]
}
```

Для одной библиотеки укажите ее UUID. Передайте ключ HMAC-SHA256 длиной
не менее 32 байт и от 1 до 8 разных поддерживаемых имен событий.
В `customHeaders` можно передать до 32 строковых заголовков. Служебные
заголовки транспорта, подписи и трассировки зарезервированы. Ключ и значения
заголовков [хранятся зашифрованными](./CREDENTIAL-ENCRYPTION.md).

Новая подписка активна. На рабочее пространство допускается 100 активных
и 1000 подписок всего. Неактивные подписки не удаляются автоматически.

| Действие | Запрос |
| --- | --- |
| Список подписок | `GET /v1/webhooks/workspaces/{workspaceId}/subscriptions` |
| Настройки подписки | `GET /v1/webhooks/subscriptions/{subscriptionId}` |
| Изменить или приостановить (`active: false`) | `PATCH /v1/webhooks/subscriptions/{subscriptionId}` |
| Попытки доставки | `GET /v1/webhooks/subscriptions/{subscriptionId}/attempts` |
| Удалить | `DELETE /v1/webhooks/subscriptions/{subscriptionId}` |

Списки возвращают `items`. Для следующей страницы передайте
`cursor=<nextCursor>` без изменений. Подписки идут от старых к новым
(по умолчанию 100), попытки - от новых к старым (200). Максимум `limit` - 200.
Для отсутствующей или недоступной подписки сервер отвечает `404`.

## Принять событие

`revision.ready` означает, что ревизия опубликована для чтения. При
`publication_withheld` это событие не отправляется. Готовность векторов и
графа [проверяйте отдельно](./PIPELINE.md).

```json
{
  "event_type": "revision.ready",
  "event_id": "revision.ready:<revision_uuid>",
  "occurred_at": "2026-04-25T12:30:42Z",
  "workspace_id": "<uuid>",
  "library_id": "<uuid>",
  "document_id": "<uuid>",
  "revision_id": "<uuid>"
}
```

`document.deleted` отправляется после фиксации удаления в БД. Состав полей
тот же, кроме `revision_id`. Формат `event_id`:
`document.deleted:<document_uuid>:<deleted_at_unix_microseconds>`.

```http
Content-Type: application/json
X-Ironrag-Signature: t=<unix_seconds>,v1=<hex_hmac_sha256>
X-Ironrag-Event-Type: revision.ready
X-Ironrag-Event-Id: revision.ready:<uuid>
```

Проверяйте подпись **до разбора JSON**. Вход HMAC - метка времени в секундах,
точка и исходные байты тела. Отклоняйте запросы с отклонением времени более
пяти минут. [Пример проверки на Python](../en/WEBHOOK.md#verify-the-signature).

Доставка может повториться, даже если получатель уже обработал POST.
Используйте подписанный `event_id` для защиты от повторной обработки.
Он совпадает с `X-Ironrag-Event-Id`. Возвращайте успешный статус и для уже
обработанного события.

| Ответ получателя | Что делает IronRAG |
| --- | --- |
| HTTP 2xx | Отмечает доставку как `delivered` |
| HTTP 408, 429, 5xx, сетевая ошибка или таймаут | Повторяет через 2, 4, 8, 16, 32, 64 и 128 минут. После восьмой неудачи ставит `abandoned` |
| Другой статус, включая 3xx и остальные 4xx | Ставит `failed` без повтора |

## Удалить подписку или библиотеку

Если отправка еще идет, `DELETE` подписки вернет `202`. Повторяйте тот же
запрос до `204`. Возобновить такую подписку через `PATCH` нельзя. Если
воркер аварийно завершился, проверьте состояние отправки у получателя.
Истекший срок аренды задания не доказывает, что запрос не дошел.
Только после проверки и с учетом риска дубля используйте
`ironrag-maintenance repair webhook-delivery-abandon --subscription <uuid> --acknowledge-duplicate-delivery-risk`.

Удаление библиотеки или рабочего пространства блокируют:

- события `webhook_lifecycle_outbox` в `pending`, `dispatching` или `dead_letter`;
- задания `webhook_delivery` в любом состоянии, кроме `completed` и `canceled`;
- попытки `pending`, `delivering` или повторяемые `failed` без активного задания.

Синхронный конфликт дает `409`. Если REST API уже принял удаление (`202`),
проверьте итог операции: при блокировке она завершится с `failed`.
Сначала завершите доставку или разберите очередь, затем повторите удаление.
`abandoned` относится к попытке доставки, не к заданию.

## Операции с dead-letter lifecycle outbox

Проверьте события без чтения секретов и тел запросов:

```sh
ironrag-maintenance audit webhook-outbox --state dead-letter --limit 100 --json
```

Доступны `pending`, `dispatching`, `dispatched`, `dead-letter` (по умолчанию)
и `resolved`. Можно указать `--library <uuid>` и `--limit` от 1 до 500.
Если `has_more=true`, сохраните фильтры и передайте оба значения:
`--before-created-at <next_cursor.created_at> --before-id <next_cursor.id>`.

Если событие нужно отправить, устраните причину сбоя и верните запись
с конкретным UUID из `dead_letter` в `pending`:

```sh
ironrag-maintenance repair webhook-outbox-dead-letter --outbox "$OUTBOX_ID" --json
```

Команда сбрасывает счетчик попыток, ошибку и аренду. Отправкой занимается
воркер. Если запись отсутствует или состояние изменилось, команда ничего
не меняет и завершается с ненулевым кодом.

Если доставка больше не нужна, зафиксируйте решение **без отправки**:

```sh
ironrag-maintenance repair webhook-outbox-dead-letter-resolve \
  --outbox "$OUTBOX_ID" --reason-code receiver_retired \
  --acknowledge-not-delivered --json
```

Укажите причину в `snake_case` (1–64 байта ASCII). Запись получает состояние
`resolved`, в журнале появляется `webhook.lifecycle_outbox.dead_letter_resolved`.
Это не подтверждение получения. `resolved` и `dispatched` не блокируют удаление.

При задержках проверьте попытки доставки и [общую очередь воркеров](./CAPACITY-PLANNING.md#соединения-и-параллелизм).
Метрики с префиксом `ironrag.webhook.lifecycle_outbox.`: `event_age_seconds`,
`drain_duration_seconds`, `lease_conflicts`, `lease_renewals`, `outcomes`.
