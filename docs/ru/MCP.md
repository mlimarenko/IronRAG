# IronRAG MCP

[Обзор](./README.md) | [English](../en/MCP.md) | [IAM](./IAM.md) | [CLI](./CLI.md)

Для поиска и ответов подключите клиент Streamable HTTP к
`http://127.0.0.1:19000/v1/mcp`. Для диагностики и управления используйте
`http://127.0.0.1:19000/v1/mcp/diagnostics`.
Замените адрес сервера на доступный клиенту. Имя сервера в протоколе -
`ironrag-mcp-memory`, имя клиента в админке - `ironrag`.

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
- Список возможностей доступен и по HTTP с авторизацией:
  `GET /v1/mcp/capabilities` для ответов и
  `GET /v1/mcp/diagnostics/capabilities` для диагностики. `tools/list` и
  `tools/call` учитывают адрес подключения и права. Получите действующую схему
  через `tools/list` перед вызовом.

Сервер также поддерживает `resources/list`, `resources/read`,
`resources/templates/list` и `notifications/initialized`. Ресурсы
`ironrag://manifest` и `ironrag://typescript` описывают видимый вызывающему
контракт; шаблоны и подписки на ресурсы не поддерживаются. Аргументы
инструментов используют camelCase. Стабильные ref каталога: `workspace` в виде
`<workspace>` и `library` в виде `<workspace>/<library>`; списки возвращают
их в поле `ref`.

## Инструменты и доступ

По обоим адресам могут быть доступны `get_caller_context`, `list_workspaces`,
`list_libraries`, `grounded_answer`, `search_documents`, `read_document`,
`count_word_occurrences`, `list_documents`, `view_document_image`,
`search_entities`, `get_graph_topology`, `list_relations`, `get_communities`,
`get_runtime_execution`, `get_runtime_execution_trace`, `get_web_run` и
`list_web_run_pages`. Видимость и авторизация каждого вызова зависят от прав.
Для `view_document_image` также нужна привязка Agent с поддержкой изображений.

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
или `workspace_admin`. Для повтора и отмены нужны `connector_admin`,
`library_write` или `workspace_admin` и роль с правом записи. Инструменты IAM
доступны системному администратору. Видимость инструмента для одной области не
дает доступ ко всем объектам.

`get_caller_context` не принимает аргументов и возвращает только
`sessionFingerprint` проверенной сессии и `owner.principalId` для допуска в
финансовую область. Инструмент не возвращает токен или чужую идентичность.

## Ответы с источниками

Для `grounded_answer` обязателен `query`. `library` можно опустить, только если
разрешение на выполнение запроса есть ровно на одну библиотеку; иначе передайте
ее полный ref. Политика запроса принимает `query_run`, `library_write` или
`workspace_admin` в нужной области. Для продолжения разговора передавайте
предыдущие `conversationTurns` по порядку либо формулируйте автономный вопрос.

Профиль по умолчанию `responseProfile: "compact"` возвращает ограниченные
ссылки, предупреждения и `answerCandidateSummary.candidates` со счетчиками и
признаками усечения. `maxReferences` применим только к compact.
`responseProfile: "full"` возвращает `executionDetail` и `answerCandidates`
на верхнем уровне; `includeDebug: true` также выбирает full и несовместим с
явным compact. Оба профиля содержат `clarification.required`,
`clarification.question` и ID исполнения. Ориентируйтесь на
`clarification.required`: уточнение может потребоваться и при нуле или одном
кандидате. Кандидаты и результаты поиска помогают найти источники, но не
являются доказательством.

Компактный `semanticVerification`, если он есть, - сводка, а не канонический
отчет. В full `executionDetail.semanticVerification` относится к проверенному
кандидату; сравните `checkedAnswerSha256` и `visibleAnswerSha256`, прежде чем
применять выводы к видимому ответу. Неуспешная или отсутствующая проверка не
подтверждает ответ. Прочитайте доступные источники и составьте итог самостоятельно.

Для дальнейшего разбора `get_runtime_execution` и
`get_runtime_execution_trace` принимают `runtimeExecutionId`. Политика чтения
принимает `query_run`, `document_read`, `library_read` или `workspace_admin` в
нужной области; одного `library_write` достаточно для запроса, но не для
чтения истории. Действуют дополнительные проверки области доступа.

Если соединение оборвалось до ответа, сервер может завершить работу. Без
`executionId` сообщите о неизвестном результате; не отправляйте вопрос заново
как новый вызов или repair. ID JSON-RPC запроса и MCP-сессии не являются ID
исполнения.

Допустимый повтор использует `sequenceAttempt: 1`, только когда это разрешает
`sequenceBudget`. Если требуется финансовая область, завершенный первоначальный
результат должен также содержать `result._meta["piping.space/grounded-repair"]`.
Передайте его `token` в `params._meta["piping.space/grounded-repair"]` для
единственного повтора с той же сессией, библиотекой, вопросом и порядком реплик.
Срок предложения - три минуты или до окончания допуска, что наступит раньше.
Не пишите токен в лог и не передавайте модели. Без предложения защищенный
повтор не разрешен; неизвестный результат не является предложением.

## Работа с источниками

`structuredContent` содержит типизированный результат; некоторые клиенты
передают модели только ограниченные выдержки `content[].text`.
`search_documents` ранжирует источники, но ограниченный поиск не доказывает
отсутствие. Выдержка `document_content` указывает на опубликованный текст;
совпадение `metadata` не подтверждает содержание. Откройте результат через
`read_document`, передав `latestRevisionId` как `expectedRevisionId` и
`suggestedStartOffset` как `startOffset`. `stale_revision` означает смену
опубликованной ревизии; это условие не выбирает историю.

Для продолжения используйте `continuationToken`. Полное чтение подтверждается,
только если окно начинается с нуля, заканчивается на `totalContentLength` и
продолжения нет. Смещения считают символы Unicode канонического опубликованного
текста; `visualDescription` хранится отдельно. При постраничном `list_documents`
сохраняйте библиотеку и фильтры; при конфликте из-за изменения каталога
начните заново.

`count_word_occurrences` считает вхождения целого слова Unicode с простым
приведением регистра, а не документы или сообщения. `total` точен только при
`complete: true`, иначе равен `null`. `evidenceTruncated` относится к
разбиению, а не к итогу. Указывайте вместе с результатом слово и область счета.
