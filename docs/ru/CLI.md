# Командная строка IronRAG

В образе `backend` есть две программы: `ironrag-cli` для администрирования и
`ironrag-maintenance` для обслуживания БД. Примеры запуска в Compose:

```sh
docker compose exec backend ironrag-cli list-users
docker compose exec -T backend ironrag-maintenance audit storage-summary --json
docker compose exec backend ironrag-maintenance repair --help
```

Для сборки из корня репозитория:

```sh
cargo build --release -p ironrag-backend --bin ironrag-cli --bin ironrag-maintenance
```

Обе программы читают конфигурацию сервера и подключаются к PostgreSQL напрямую.
Проверьте `IRONRAG_DATABASE_URL` перед запуском. Без настроек и БД работают
только `version`, `probe` и `financial-policy-fingerprint` из `ironrag-cli`.
Для полного синтаксиса добавьте `--help` к нужной команде.

## Администрирование

После `ironrag-cli` укажите команду:

| Команда | Результат |
| --- | --- |
| `version` | Версия программы |
| `probe --endpoint ready --port 8080` | Проверка `/v1/ready` на `127.0.0.1`. Без параметров проверяет `/v1/health` на порту 8080 |
| `financial-policy-fingerprint < policy.json` | Отпечаток `sha256:...` одного документа `FinancialAdmission` размером до 1 МиБ |
| `list-users`, `list-tokens` | Пользователи или токены. Вместо секрета виден только префикс |
| `list-workspaces`, `list-libraries <workspace>` | Рабочие пространства или библиотеки пространства по его имени в URL (`slug`) или UUID |
| `create-workspace <slug> [--name <name>]` | Создать рабочее пространство |
| `create-library <workspace> <slug> [--name <name>] [--description <text>]` | Создать библиотеку |
| `backfill-acronym-aliases <library>` | Добавить сокращения из текста сущностей |
| `backfill-document-parents <library>` | Восстановить связи с родительскими документами и роли вложений. Проверьте, остались ли изображения без родителя |

Обе команды `backfill` принимают `slug` библиотеки и допускают повторный
запуск. Пользователей, пароли, права и токены меняйте через [IAM](./IAM.md),
не через прямое подключение к БД.

`probe` не использует прокси, не следует перенаправлениям и не выводит тело.
Код `0` означает успешный HTTP-ответ с полным телом до 64 КиБ за две секунды.

## С чего начать диагностику

Далее приведены подкоманды `ironrag-maintenance`. Проверки `audit` не меняют
данные. С `--json` отчет идет в `stdout`, журнал - в `stderr`. В Compose
используйте `exec -T`, чтобы терминал не объединил эти потоки.

| Что проверить | Команда |
| --- | --- |
| Размер таблиц, индексов и TOAST, число строк, время автоочистки | `audit storage-summary --limit 30` |
| Размер и использование индексов | `audit index-bloat --min-size-mb 10`. Для выбора таблиц добавьте `--tables=table_a,table_b` |
| Документы без опубликованной и активной ревизий | `audit null-head-docs --library <uuid> --limit 50` |
| Неотправленные события | `audit webhook-outbox --state dead-letter --limit 100` |
| Задания, остановленные после повторных ошибок | `lease show --state dead_letter --limit 100` |

## Очистка данных

Проверьте область команды: без `--library` она может затронуть все библиотеки.
Начинайте с `--dry-run`, если он поддерживается. Общего флага подтверждения
нет. Подставьте UUID библиотеки в `LIBRARY_ID`:

```sh
ironrag-maintenance gc superseded-vectors --library "$LIBRARY_ID" --dry-run --json
ironrag-maintenance gc historical-projection-window --library "$LIBRARY_ID" --dry-run --json
```

| Команда | Что удаляет |
| --- | --- |
| `gc superseded-vectors` | Векторы устаревших фрагментов. Сохраняет историю исходников, фрагменты, ссылки запросов и векторы читаемой ревизии или действующей попытки обработки |
| `gc stale-evidence --library <uuid>` | Ссылки `runtime_graph_evidence` на неактуальные ревизии и отсутствующие фрагменты. Пробного режима нет |
| `gc historical-projection-window --library <uuid>` | Старые поисковые ревизии за пределами срока хранения, их векторы и ссылки графа. Затем перестраивает граф одной библиотеки |
| `retention stage-events --older-than-days 90` | Историю этапов загрузки старше указанного числа дней (по умолчанию 90). Удаление идет порциями по 10 000 строк |

`gc` не запускайте параллельно с импортом. Первые две команды используют
блокировку графа, третья - блокировку библиотеки. Дождитесь завершения заданий
`queued`, `leased` и `paused`. При расхождении опубликованных ревизий
документа и поисковой проекции очистка векторов остановится. Указатель на
активную ревизию без действующего задания и его последней попытки ее не защищает.

`--include-null-head` у `superseded-vectors` затрагивает и документы без
текущей ревизии. Не включайте его, если возможна их последующая обработка.
Число удаленных строк не показывает, сколько места вернулось на диске.
См. [метрики очистки](./VECTOR-LIFECYCLE-OBSERVABILITY.md).

## Восстановление

`repair null-heads` и `repair null-heads-auto` проверяют документы без активной
и доступной для чтения ревизии. `candidates_considered` показывает, сколько
документов с сохраненными фрагментами прошли повторную проверку. Старые
ревизии не публикуются (`promoted: 0`). Для публикации
[обновите документ из источника](./PIPELINE.md).

`null-heads-auto` пропускает документы с `dead_letter_at` и те, для которых
за последний час записана попытка восстановления. Три ошибки подряд с одним
кодом устанавливают `dead_letter_at`. Устраните причину и выполните
`repair clear-recovery-dead-letter --document <uuid>`. Команда снимает отметку
и сбрасывает счетчик, но не сокращает час ожидания.

Для следующих команд `repair` сначала запросите `--dry-run --json`:

| Команда | Действие |
| --- | --- |
| `knowledge-projection-metadata` | Восстановить метаданные существующей поисковой записи по исходному документу в той же библиотеке |
| `orphan-knowledge-documents` | Удалить поисковые записи без `content_document`, их векторы и ссылки, затем перестроить граф. Если перестроение не удалось, код выхода ненулевой |
| `orphan-vector-rows` | Удалить векторы отсутствующих библиотек и восстановить `ON DELETE CASCADE` в одной транзакции. Используйте после соответствующего отказа удаления каталога |
| `terminal-graph-states` | Завершить старые ревизии в `processing`, если `extract_graph` успешно завершился без данных для графа |
| `stranded-fan-out-operations` | Завершить партии документов без активных заданий. Для удаления нужны все задания из сохранённой выборки. Неполная партия повтора по истечении срока получит `failed` с кодом `children_unconfirmed`. Для старых партий без срока нужно хотя бы одно записанное задание |
| `contradicted-fan-out-outcomes` | Исправить ошибочный `failed` из-за графа у партии удаления, все задания которой имеют статус `ready` |

Для `knowledge-projection-metadata` проверьте список строк и полей, затем
передайте `plans[].sha256` выбранной библиотеки как `PLAN_SHA256`:

```sh
ironrag-maintenance repair knowledge-projection-metadata --library "$LIBRARY_ID" --dry-run --json
ironrag-maintenance repair knowledge-projection-metadata --library "$LIBRARY_ID" \
  --expected-plan "$PLAN_SHA256" --json
```

Изменять можно только одну библиотеку за раз. Если данные изменились,
получите новый план. Команда не меняет исходник, опубликованную ревизию,
готовность и фрагменты, не создает отсутствующие записи. Для активного
документа ошибочно удаленная поисковая запись снова станет активной.

Для `webhook-outbox-dead-letter`, `webhook-outbox-dead-letter-resolve`
и `webhook-delivery-abandon` см. [порядок восстановления доставки](./WEBHOOK.md).
Зафиксировать отказ от доставки и повторить ее - разные действия.

## Перестроение и планировщик

Команды `rebuild` запускаются вручную и могут вызвать платные запросы.

| Команда | Когда применять |
| --- | --- |
| `rebuild vector-plane --source-library <uuid>` | После [смены векторной модели](./AI-BINDINGS.md#смена-векторной-модели) |
| `rebuild entity-embeddings --library <uuid>` | Пересчитать векторы сущностей. Нужна активная привязка `embed_chunk` |
| `rebuild runtime-graph --library <uuid>` | Перестроить граф. Без `--library` обрабатываются все библиотеки; при `StateConflict` обработка остальных продолжится, код выхода будет ненулевым |

Фоновое задание `graph.projection` собирает граф по сохраненным данным.
Если за это время изменились источники, планировщик откатывает сборку
и повторяет ее позже. Конфликт записи не расходует попытку.

Чтобы запретить изменения в одной библиотеке на время ручной пересборки,
добавьте `--fence-writers --fence-deadline <UTC>`. Укажите будущий срок в UTC.
Пока действует запрет, прием документа может вернуть `503 database_contention`.
Если срок истечет до публикации, PostgreSQL откатит пересборку.

`lease summary` показывает число заданий в `pending`, `leased` и `dead_letter`
для каждого класса, где есть хотя бы одно такое задание. Имя класса из сводки
можно передать в `lease show`. Например, чтобы увидеть число попыток,
`next_due_at` и последнюю ошибку заданий графа:

```sh
ironrag-maintenance lease show --class graph.projection --state dead_letter --json
```

Обе команды пропускают старые записи `completed` и `failed`. По умолчанию
`lease show` выводит до 100 заданий в порядке `next_due_at`.

- После устранения причины `lease clear-failure --class <class> --library <uuid>`
  возвращает задание из `dead_letter` в `pending`. Без `--library` поиск идет
  на уровне всей установки, а не во всех библиотеках.
- `lease reap-stale --stale-after-secs 300` освобождает задания, которые давно
  не подтверждали активность. Обычно это делает сам планировщик.

## Переходы схемы

Для версии 0.5.x нет обновления на месте до 0.6.0. Нужны новая БД и повторная
загрузка источников. Для 0.6.x сверьте [путь обновления](./INSTALL.md#обновление)
и [историю выпусков](../../CHANGELOG.md). Не запускайте все команды подряд.

`startup` под блокировкой SQLx применяет [миграции](../../apps/api/migrations/)
и проверяет `_sqlx_migrations` и объекты БД. API и воркер их не применяют.
Не редактируйте `0001_init.sql`. Добавляйте следующий `NNNN_<slug>.sql`,
начиная с `0002`. Для `CREATE INDEX CONCURRENTLY IF NOT EXISTS` первая строка
файла - `-- no-transaction`. Проверьте последовательность и контрольную сумму
базового файла командой `make migration-check`.

### Когда требуется `migrate`

Для переходов между прежними версиями `0001_init.sql` нужна команда из
соответствующего выпуска. Сверьте точный SHA-384 исходной схемы с
[перечнем версий](../../apps/api/src/services/maintenance/baseline_delta.rs).
Остановите API, воркеры, коннекторы и другие процессы записи. Проверьте
согласованную копию БД, файлов и ключей и возможность восстановления в изоляции.

Без `--apply` команда проверяет условия перехода. После проверки отчета
выполните ту же команду с `--apply` тем же образом в согласованное окно.
Неизвестная контрольная сумма, частично примененный SQL и расхождение
структуры требуют остановки. Не исправляйте `_sqlx_migrations` вручную,
не запускайте SQL встроенного перехода отдельно и не сбрасывайте БД.
Повтор на целевой схеме проверяет ее и возвращает `alreadyCurrent`.

| Подкоманды `ironrag-maintenance migrate` | Назначение |
| --- | --- |
| `admission-visibility-policy-schema`, `content-visibility-intent-schema` | Условия публикации и видимости |
| `xberg-recognition-schema`, `vision-recognition-schema` | Последовательные переходы распознавания с Docling на Xberg и затем на Vision |
| `decision-catalog-schema`, `query-rerank-binding-purpose` | Типизация сущностей и ранжирование |
| `billing-document-read-schema`, `billing-knowledge-search-schema` | Учет чтения документа и поиска без изменения прежних начислений |
| `provider-source-generation-fence` | Замена триггера: финансовые счетчики не считаются изменением конфигурации |
| `user-preference-schema` | Согласие на телеметрию |
| `ops-failure-disposition-schema` | Классификация ошибок операций |
| `integration-provisioning-schema` | Управление ресурсами интеграций |
| `text-publication-schema` | Публикация текста до готовности векторов и графа |

### `migrate content-visibility-intent-schema`

Для всех читаемых ревизий нужен проверенный JSON-манифест. Если таких ревизий
нет, его можно не передавать. Пропущенные или лишние ревизии недопустимы.
Не определяйте имя файла и источник по изменяемому заголовку документа.

Манифест содержит `recoverySnapshotId`, `sourceBaselineSha384`, `admittedBy`
и `revisions`. Для каждой ревизии укажите `revisionId`, `documentId`,
`workspaceId`, `libraryId`, `storageKey`, полный [объект `replacement`](./PIPELINE.md#видимость-и-замена-исходника)
с явными `null` для отсутствующих метаданных и `sourceEvidence`:

- `kind: source_blob` требует `storageKey` и проверки размера и SHA-256 исходника.
- `kind: snapshot_revision` требует `storageKey: null`. Укажите
  `knowledgeRevisionPresent`, `normalizedTextSha256` (SHA-256 нормализованного
  текста в UTF-8, строчные шестнадцатеричные символы), `textChecksum`,
  `textState` и `textReadableAt` (RFC 3339). Если поисковой записи нет,
  укажите `false` и четыре явных `null`.

Независимо сверьте идентификатор снимка и SHA-256 исходных байтов манифеста
без префикса. Подставьте проверенные значения:

```sh
ironrag-maintenance migrate content-visibility-intent-schema \
  --import-admission-manifest "$MANIFEST" --import-admission-sha256 "$MANIFEST_SHA256" \
  --accepted-recovery-snapshot-id "$SNAPSHOT_ID" --source-baseline-sha384 "$BASELINE_SHA384" \
  --admitted-by "$OPERATOR" --json
```

### `migrate vision-recognition-schema`

Переход разрешает только замену `xberg` на `vision`. Проверка отклонит
неожиданные триггеры, правила и наследование `catalog_library`. Остальные
поля и история извлечения сохраняются. Для `SHARE ROW EXCLUSIVE` действует
`lock_timeout` 5 секунд. Если все библиотеки уже используют Vision,
`policiesChanged` равен нулю. Старые архивы не редактируйте:
см. [восстановление и переход к схеме 6](./PIPELINE.md#резервное-копирование-и-восстановление-библиотеки).

### `migrate text-publication-schema`

```sh
ironrag-maintenance migrate text-publication-schema --json
```

Проверка, применение и запуск приложения требуют одного нового образа
`backend`. Команда заменяет только `content_current_revision`, сохраняя
проверки текущей ревизии, прав на публикацию и соответствия замены.
Она не возвращает историю, не перезапускает импорт и не меняет финансовый
допуск. Старый образ не примет новую контрольную сумму.

### Ограничения выпуска

`apps/api/ops/schema-rollout.pending` блокирует `deploy:gitops` и `public:publish`
независимо от содержимого. Снимайте его отдельным проверенным коммитом только
после сверки всех строк журнала миграций, SHA-384, структуры целевой схемы
и готовности API и воркера на том же артефакте.

Отдельные исторические операции с индексами через `psql` не входят в CLI.
Для [трех индексов](../../scripts/ops/apply-knowledge-structured-block-fk-indexes.sql)
сверьте определения и независимо проверенные SHA-384 исходной и целевой
версий. Условное обновление в скрипте должно затронуть ровно одну строку.

### Миграции данных

- `migrate integration-provisioning-ownership` запускайте до смены учетной
  записи интеграции. Передайте `--authority-principal`, `--workspace` и
  `--library` для каждой [библиотеки](./IAM.md#управление-ресурсами-интеграции).
- `migrate credential-secrets` проверяет записи при [смене главного ключа](./CREDENTIAL-ENCRYPTION.md).
  `--batch-size` принимает 1–1000, по умолчанию 100. Ошибочные записи дают
  ненулевой код.

Обе команды без `--apply` только проверяют данные.
