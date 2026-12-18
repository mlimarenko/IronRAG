# IronRAG MCP

[Обзор](./README.md) | [English](../en/MCP.md) | [IAM](./IAM.md) | [CLI](./CLI.md)

Подключите клиент по Streamable HTTP. Для локальной установки:

- Поиск и ответы: `http://127.0.0.1:19000/v1/mcp`.
- Диагностика и управление: `http://127.0.0.1:19000/v1/mcp/diagnostics`.

Для удаленной установки укажите адрес сервера. В протоколе сервер называется
`ironrag-mcp-memory`, в настройках клиента - `ironrag`.

Создайте API-токен в `Admin -> Access`, выдайте только необходимые права и
скопируйте конфигурацию клиента в `Admin -> MCP`. В каждом запросе передавайте
`Authorization: Bearer <token>`. Не помещайте токен в логи или контекст модели;
используйте поддерживаемый клиентом способ хранения секретов.

## Транспорт и обнаружение

- Оба адреса используют Streamable HTTP и версию протокола `2025-11-25`.
  `initialize` возвращает `Mcp-Session-Id`; каждый последующий `POST`, `GET` и
  `DELETE` должен содержать его и `Mcp-Protocol-Version: 2025-11-25`. Клиент,
  не поддерживающий версию из ответа `initialize`, должен отключиться.
- `POST` передает JSON-RPC. При `Accept: application/json` ответ приходит в JSON;
  при объявлении обоих форматов `application/json, text/event-stream` - одним
  SSE-сообщением. Уведомления не содержат `id` и получают `202 Accepted`.
- `notifications/cancelled` с `params.requestId` и необязательным `reason`
  запрашивает отмену вызова в той же сессии от имени того же пользователя или токена.
  `202` подтверждает прием уведомления, а не завершение или откат. `GET`
  возвращает SSE-комментарий `: ready`, но не повторяет потерянный ответ.
  `DELETE` завершает принадлежащую клиенту сессию и запрашивает отмену ее работы;
  повторное закрытие допустимо, пока сервер хранит запись о завершенной сессии.
- Клиент вне браузера может не отправлять `Origin`. При наличии ровно один
  нормализованный ASCII origin должен совпадать с `IRONRAG_FRONTEND_ORIGIN` или
  `IRONRAG_OPENAPI_PUBLIC_ORIGIN`.
- Запросите схемы инструментов через `tools/list`. Список зависит от адреса
  подключения и прав. По HTTP с авторизацией доступны `GET /v1/mcp/capabilities`
  для ответов и `GET /v1/mcp/diagnostics/capabilities` для диагностики.

Сервер также поддерживает `resources/list`, `resources/read`,
`resources/templates/list` и `notifications/initialized`. Ресурсы
`ironrag://manifest` и `ironrag://typescript` описывают видимый вызывающему
контракт; шаблоны и подписки на ресурсы не поддерживаются. Аргументы
инструментов используют camelCase. Для `workspace` и `library` берите `ref`
из `list_workspaces` и `list_libraries`: `<workspace>` и `<workspace>/<library>`.

## Как проверить результат

Даже при HTTP 200 вызов `tools/call` может завершиться ошибкой. Сначала
проверьте поле `error` в ответе JSON-RPC, затем `result.isError`. Если оно
равно `true`, причину ищите в `result.structuredContent.errorKind`.

Например, `list_documents` виден в `tools/list`, но для одной библиотеки
возвращает `unauthorized`. Это отказ в доступе, а не пустой список.
Проверьте `ref` и область прав токена: `document_read`, `library_read`,
`library_write` или `workspace_admin`. Одного `query_run` недостаточно.
[Как найти вызов в журнале и аудите](./OBSERVABILITY.md#как-найти-запрос).

## Инструменты и доступ

По обоим адресам могут быть доступны `get_caller_context`, `list_workspaces`,
`list_libraries`, `grounded_answer`, `search_documents`, `read_document`,
`count_word_occurrences`, `list_documents`, `view_document_image`,
`search_entities`, `get_graph_topology`, `list_relations`, `get_communities`,
`get_runtime_execution`, `get_runtime_execution_trace`, `get_web_run` и
`list_web_run_pages`.

Для `view_document_image` нужна привязка Agent с поддержкой изображений.
Передайте `documentId`. Если указываете `chunkId`, он должен относиться
к текущей читаемой ревизии этого документа. Внешний клиент получает оригинал
в `data` (Base64) и `imageUrl` (data URL). Лимит `maxBytes` применяется
до кодирования: по умолчанию 4 МиБ, максимум 8 МиБ.

Ассистент портала передает модели PNG, JPEG или WebP как вложение.
В отладочной истории вызова остаются метаданные без байтов изображения.
Перед каждой отправкой, включая повторную, портал проверяет права и ревизию.
Изображение само по себе не подтверждает текстовую цитату.

Дополнительно диагностика предоставляет при наличии прав:

- Каталог: `create_workspace`, `update_workspace`, `create_library`,
  `update_library`
- Документы: `create_documents`, `create_document_revision`,
  `delete_document`, `get_operation`
- Загрузка из сети: `submit_web_run`, `cancel_web_run`
- Загрузка: `list_connector_sources`, `list_ingest_jobs`, `get_ingest_job`,
  `retry_ingest_job`, `cancel_ingest_job`
- IAM: `list_iam_tokens`, `mint_iam_token`, `update_iam_token`,
  `revoke_iam_token`, `get_principal_access`

Для истории загрузки нужно применимое право на библиотеку: `connector_admin`,
`library_read`, `library_write`, `document_read`, `document_write`, `ops_read`
или `workspace_admin`. Для повтора и отмены нужна роль с правом записи
и одно из прав: `connector_admin`, `library_write`, `workspace_admin`.
Для отмены задания веб-импорта одного `connector_admin` недостаточно:
нужно `library_write` или `workspace_admin`. Инструменты IAM доступны
системному администратору.

`get_caller_context` не принимает аргументов и возвращает только
`sessionFingerprint` проверенной сессии и `owner.principalId` для допуска в
финансовую область. Инструмент не возвращает токен или чужую идентичность.

## Ответы с источниками

Передайте в `grounded_answer` вопрос `query` (до 4000 символов) и полный
`ref` библиотеки в `library`. Библиотеку можно не указывать, если задавать
вопросы разрешено ровно в одной. Для запроса нужно `query_run`, `library_write`
или `workspace_admin` в соответствующей области.

Инструмент создает [отдельную беседу](./PIPELINE.md#беседы-и-восстановление-ответа)
после проверки доступа к библиотеке и, если требуется, разрешения на повтор.
Для продолжения разговора передайте в `conversationTurns` до 20
предыдущих реплик по порядку: `role` (`user` или `assistant`) и `content`
(до 1200 символов). Без истории включите нужный контекст в сам вопрос.

### Что вернул инструмент

После [проверки вызова](#как-проверить-результат) откройте `result.structuredContent`.

| Признак | Действие |
| --- | --- |
| `clarification.required: true` | Задайте пользователю `clarification.question`, даже если список кандидатов пуст или в нем один вариант. |
| `finalAnswerReady: true` | Фактический ответ готов (`readiness.answerDisposition: "factual_ready"`). Сверьте `answerBody` с источниками. Сохраните `mustPreserveSpans` дословно. |
| `readiness.answerDisposition: "safe_fallback"` | Запрос завершен без фактического ответа. |
| Другой результат | Проверьте `readiness.failureCode` и `sequenceBudget`. Одного `readiness.completionRequired: false` недостаточно для готовности. |

По умолчанию `responseProfile: "compact"` возвращает ссылки в `referenceSummary`,
предупреждения, `answerCandidateSummary.candidates` и сводку `semanticVerification`,
если проверка есть. Только в этом профиле доступен `maxReferences` от 1 до 8
(по умолчанию 8). При `preserveSpanSummary.truncated: true` список фрагментов
для дословного цитирования неполный.

Для `executionDetail` и `answerCandidates` сразу выберите `responseProfile: "full"`
или `includeDebug: true` без явного `compact`.
В `executionDetail.semanticVerification` сравните `checkedAnswerSha256` и
`visibleAnswerSha256`: если они различаются, проверяли другой текст.
При отсутствии или сбое проверки ответ не подтвержден. Составьте итог по
источникам, не по списку кандидатов.

### Если ответ не пришел

Для диагностики передайте `runtimeExecutionId` в `get_runtime_execution` или
`get_runtime_execution_trace`. Для [проверки расходов](./BILLING-COSTS.md#стоимость-ответа-ассистента)
нужен `executionId`. Для чтения истории требуется `query_run`, `document_read`,
`library_read` или `workspace_admin` в нужной области. Одного `library_write`
недостаточно. Сервер также проверяет доступ к данным запроса.

После обрыва связи сервер может закончить работу. Если `executionId` не получен,
сообщите, что результат неизвестен. Не отправляйте вопрос повторно.
ID запроса JSON-RPC и сессии MCP не заменяют ID исполнения.

Единственный повтор с `sequenceAttempt: 1` допустим, если исходный ответ
разрешает его в `sequenceBudget.remainingCalls`. При финансовом контроле нужен
также `result._meta["piping.space/grounded-repair"]`. Передайте его `token`
в `params._meta["piping.space/grounded-repair"]`, сохранив сессию, библиотеку,
вопрос и порядок реплик. Токен действует три минуты или до окончания допуска,
что наступит раньше. Не записывайте его в журнал и не передавайте модели.

## Работа с источниками

Читайте `structuredContent`: в `content[].text` может быть только превью.
`search_documents` возвращает лучшие совпадения. Пустая выдача не доказывает,
что в библиотеке нет нужного текста.

При `readabilityState: "readable"` документ можно читать, даже если не удалось
построить векторы или граф. В результатах `search_documents` и `read_document`
смотрите `graphCoverageKind` и пояснение `statusReason`, если оно есть.
Само значение `readinessKind: "readable"` не означает, что обработка продолжается.

1. Проверьте `excerptKind`: `document_content` указывает на фрагмент
   опубликованного текста, `metadata` - только на совпадение в метаданных.
2. Передайте в `read_document` поле `documentId`, `latestRevisionId` как
   `expectedRevisionId` и, если есть, `suggestedStartOffset` как `startOffset`.
   При `stale_revision` повторите поиск: старая ревизия уже не опубликована.
3. Пока `hasMore: true`, читайте дальше по `continuationToken`. Для полного
   чтения нужны все окна от нуля до `totalContentLength` без пропусков.
   Смещения считаются в символах Unicode.

Оба инструмента возвращают ссылки только при `includeReferences: true`.
В `chunkReferences` поиск показывает найденные фрагменты, а чтение - все
фрагменты ревизии, даже за пределами текущего окна. После повторной обработки
ссылки могут измениться при том же `latestRevisionId`.

В каждом из следующих списков до 8 ссылок на найденный документ или до 16
при чтении:

- В `technicalFactReferences` сначала идут факты, подтвержденные фрагментами
  из `chunkReferences`, затем остальные факты ревизии.
- `evidenceReferences` относятся ко всей ревизии. Сверяйте утверждения с текстом
  источника: доказательство может находиться за пределами показанного фрагмента.
- `entityReferences` указывают на сущности из выбранных фрагментов.
- В `relationReferences` входят только связи между сущностями, подтвержденные
  в `evidenceReferences`. Связи с самим документом сюда не входят.

При постраничном `list_documents` сохраняйте библиотеку и фильтры. Если
каталог изменился и возник конфликт, начните заново.

### Почему нет ссылок на сущности и связи

Проверьте `graphStatus` в `get_graph_topology`. При `stale` вы видите
прежний граф. `search_documents` и `read_document` возвращают доказательства
ревизии без `entityReferences` и `relationReferences`. Счетчик
`graphReadyDocumentCount` в `list_libraries` показывает
[покрытие документов](./PIPELINE.md#как-проверить-результат), а не актуальность графа.

В `get_graph_topology` параметр `limit` ограничивает число сущностей.
Даже при `limit: 1` в `documents` могут быть сотни источников. По умолчанию
в ответе до 200 сущностей и 500 связей. Связь попадет в выборку, только если
в нее вошли обе сущности. В `truncation` проверьте `entitiesTruncated` и
`relationsTruncated`: при `true` соответствующий список неполный.
`totalEntities` и `totalRelations` показывают количество до отбора.

### Описание изображений

При чтении изображения `read_document` может вызвать модель, назначенную для `extract_text`.
Каждый вызов может стоить денег, в том числе при чтении следующего окна.
Описание приходит в `visualDescription` и не влияет на смещения текста.
Если отправка модели запрещена, чтение завершается ошибкой `provider_admission_refused`.

### Подсчет вхождений

`count_word_occurrences` считает вхождения целого слова Unicode с простым
приведением регистра и число разных документов с этим словом. `total` и
`matchingDocuments` точны только при `complete: true`, иначе равны `null`.
На каждой странице указаны итоги по всем доступным документам. Не складывайте
их по страницам.

Для текстовых файлов и структурированных записей инструмент читает оригинал
в UTF-8 вместе с синтаксисом. Для HTML, офисных документов, PDF и изображений
он считает слова в извлеченном тексте. `complete: true` подтверждает полный
обход этого текста. Если распознавание пропустило слово, которое видно на
странице, оно не попадет в итог.

`limit` задает число документов с совпадениями на странице (от 1 до 100,
по умолчанию 100). Для полного списка передавайте каждый `continuationToken`
с теми же `library` и `word`, пока ответ не придет без токена.
`evidenceTruncated` может быть `true` даже на последней странице, поскольку
на ней нет предыдущих строк. Проверьте, что `evidenceOffset` начинается с нуля
и растет на число полученных строк, а число разных ID во всем списке равно
`matchingDocuments`. Если снимок или права доступа изменились, отбросьте список.

Вхождения, документы и сообщения считаются отдельно. Указывайте метрику,
слово и область подсчета. Область
`document: <название или ID>` (`документ:`) относится только к числу вхождений в
одном документе; утверждение о числе документов допускает только общую область
библиотеки или доступных документов.
