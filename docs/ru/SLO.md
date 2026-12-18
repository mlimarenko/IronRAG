# Целевые показатели и оповещения IronRAG

Собирайте HTTP-метрики с `/metrics` у API. Встроенный nginx на `frontend`
отвечает на этот путь `404`. Для метрик загрузки, провайдера и пула PostgreSQL
настройте [экспорт OTLP](./OBSERVABILITY.md).

| Цель | Показатель | Значение | Окно |
| --- | --- | --- | --- |
| Доступность | доля ответов без 5xx в `axum_http_requests_total` | 99,5% | 30 суток |
| Задержка HTTP | p95 `axum_http_requests_duration_seconds` | ≤ 1 с | 30 суток |
| Успех загрузки | доля `outcome="succeeded"` в `ironrag.ingest.attempts` | 99% | 7 суток |
| Задержка провайдера | p95 `ironrag.provider.http_duration` | ≤ 30 с | 30 суток |

Задержка провайдера измеряется до получения заголовков ответа, без чтения
тела. [Время до ответа ассистента](./OBSERVABILITY.md#интервалы-запроса)
измеряйте отдельно. Цели относятся к сервису, не к отдельным библиотекам.

## Оповещения Grafana

Это примеры правил для Grafana. Сверьте условия и интервалы со своей установкой.

| UID | Условие в конфигурации |
| --- | --- |
| `ironrag_slo_availability_burn` | Доля 5xx за сутки и за 7 дней выше 0,5% в течение часа |
| `ironrag_slo_latency_p95` | p95 HTTP за 5 минут выше 1 с в течение 10 минут |
| `ironrag_ingest_failure_slo` | Доля `failed` среди `succeeded`, `failed` и `canceled` за 30 минут выше 1% в течение 15 минут |
| `ironrag_db_pool_saturation` | Занято более 90% соединений в течение 10 минут |
| `ironrag_provider_http_latency_p95` | p95 по провайдеру и операции за 5 минут выше 30 с в течение 10 минут |
| `ironrag_query_retrieve_failed` | За 5 минут в API вырос счетчик `ironrag.query.stages` с `stage="retrieve"` и `outcome="failed"` для `ui` или `mcp` |
| `ironrag_error_fingerprints` | Более трех записей уровня `ERROR` с `event="error"` и одним `error.fingerprint` за 5 минут в течение 10 минут. Считаются записи API и воркера, не `error.occurrences` |

Отмена снижает долю успешных загрузок, но сама по себе не считается ошибкой.
При `noDataState: OK` оповещения не будет и при отсутствии метрик.

`ironrag.db.pool.connections` публикует планировщик воркера. Сравнивайте
`state="active"` и `state="max"` для одного `pool`: `main`, `heartbeat`
или `scheduler`. Если работает только API, этой метрики нет.
