# Тесты сервера Node: куда перешла каждая проверка

Сервер Node удаляется из репозитория. В таблице — файлы `tests/`, которые от него зависели: что с ними сделано и где
проверка живёт теперь. Пути Rust — от `rust/crates/crm-core/src`, если не сказано иное. Имена `…_like_node` — тесты
с ответами Node, записанными до удаления (`rust/crates/*/fixtures`).

| Прежний файл | Решение | Где проверяется теперь |
| --- | --- | --- |
| `search-typos.test.js` | HTTP, часть перенесена в Rust | HTTP: опечатки, раскладка, права, точный ответ, планы запросов. Ошибка в каждом месте слова, 128 строк триграмм, предел 4096 слов, сравнение слов — `sql/search/tests.rs`. Удалено: повторное использование номеров находок (`hitParams`) — устройство Node, Rust передаёт находки одним JSON без предела |
| `search-words.test.js` | HTTP, часть перенесена в Rust | Разбор запроса и расстояние между словами — `sql/search/tests.rs` (`answers_like_node`) |
| `search-word-start.test.js` | перенесён в Rust | `sql/search/tests.rs`: `word_start_and_spelling`, `answers_like_node` (все сочетания строк и запросов) |
| `search-fts-rollback.test.js` | программа `--schema` | тот же файл: старые триггеры и индекс готовит тест, обновляет `today-crm-server --schema` |
| `search-details.test.js` | HTTP | тот же файл. Удалено сравнение с указателем версии 6: это была проверка одной переделки, поиск по телефону и почте с правом и без него проверяют остальные тесты файла |
| `search-where.test.js` | HTTP | тот же файл |
| `comms-chat-list.test.js` | HTTP | тот же файл; планы — по запросам, которые выполнил сервер |
| `api-v4-checklist.test.js` | HTTP | тот же файл; правила ролей — личным ключом сотрудника |
| `deal-query.test.js` | HTTP | тот же файл; эталон поиска написан в тесте |
| `import-new-deals.test.js` | HTTP | тот же файл, планы загрузки через `/api/import/plans` |
| `import-update-deals.test.js` | HTTP | тот же файл, планы загрузки через `/api/import/plans` |
| `import-grant.test.js` | удалён | Допуск к загрузке — `compare_access` в `crm-core/tests/access.rs` (14 сотрудников, точное сравнение); маршруты загрузки — import-new-deals, import-update-deals |
| `mcp-instructions.test.js` | HTTP | тот же файл |
| `comms-db.test.js` | программа `--schema` | тот же файл |
| `comms-conv-key.test.js` | HTTP | тот же файл; перенос ключей — копия базы через `--schema`, планы — по запросам сервера. Размер пачки и число заполненных строк больше не проверяются: это внутренности переноса |
| `comms-inbox-accept.test.js` | HTTP | тот же файл; сообщения приходят через `POST /api/v1/messages` |
| `comms-accounts.test.js` | HTTP, часть перенесена в Rust | Дневной лимит: пачка целиком, полночь по Москве, откат — `crm-core/src/comms.rs` (`daily_limit_takes_whole_batch_and_turns_at_moscow_midnight`) |
| `comms-mail.test.js` | HTTP | тот же файл |
| `mcp-communications.test.js` | HTTP | тот же файл; каталог инструментов — `crm-server/src/mcp/catalog.json`. Число просмотренных строк снаружи не видно: предел 5000 проверяет место курсора |
| `contact-emails.test.js` | HTTP, часть перенесена в Rust | Сложение адресов — `migration/people.rs` (`emails_like_node`) |
| `contact-names.test.js` | HTTP, часть перенесена в Rust | Разбор имени — `records/values.rs` (`names_like_node`) |
| `csv-stream.test.js` | HTTP | тот же файл |
| `security.test.js` | HTTP, часть перенесена в Rust | Ячейки CSV — `crm-server/src/heavy/csv.rs` (`quoting_like_node`) |
| `api-v4-analytics.test.js` | HTTP, часть перенесена в Rust | Рабочее время — `api/v4/stages.rs` (`working_time_like_node`) |
| `attachment-preview.test.js` | HTTP, часть перенесена в Rust | Размер превью — `crm-server/src/picture.rs`; уборка — `POST /api/maintenance/run` |
| `custom-skin.test.js` | HTTP | тот же файл; уборка — `POST /api/maintenance/run` |
| `task-checklist.test.js` | HTTP | тот же файл; план счётчика — по запросам сервера |
| `journal.test.js` | HTTP | тот же файл. Пауза до начала рабочего дня ещё не перенесена в тест Rust |
| `import-external-id.test.js` | HTTP | тот же файл. Разбор настройки — `import/settings.rs` (`external_id_is_a_column_of_new_deals`) |
| `duplicates.test.js` | HTTP, часть перенесена в Rust | Ключи — `crm-core/tests/sql.rs` (`node_corpus`), группы — `entities/duplicates.rs` |
| `maintenance-disk.test.js` | HTTP, часть перенесена в Rust | Пороги и тексты — `entities/notices.rs` (`disk_thresholds_and_text`) |
| `access-policy.test.js` | HTTP, часть перенесена в Rust | Разбор прав роли — `access.rs` (`corrupted_roles`), видимость — `crm-core/tests/access.rs` `compare_access`. Кеш разбора прав был только в Node |
| `access-stage2.test.js` | HTTP | тот же файл. Удалён отказ функции поиска дублей без сведений о видимости: это внутренняя защита Node |
| `access-stage3.test.js` | HTTP | тот же файл; целый отчёт сверяется с ответами вкладок |
| `access-stage1.test.js` | HTTP | тот же файл |
| `access-roles.test.js` | HTTP | тот же файл |
| `access-guest-writes.test.js` | HTTP | тот же файл; список маршрутов — `tests/access-declarations.json` |
| `access-deny-sweep.test.js` | HTTP | тот же файл; список маршрутов — `tests/access-declarations.json` |
| `access-canary.test.js` | HTTP | тот же файл |
| `access-stage4.test.js` | HTTP, часть перенесена в Rust | Счётчик попыток считает по адресу посетителя. Срок доступа гостя — `access.rs` (`term_of_guest`), кто может звать гостя — HTTP и `access/boundaries.rs` |
| `access-stage5.test.js` | HTTP, часть перенесена в Rust | Ключи счётчиков частоты — `auth/headers.rs` (`rate_buckets_follow_owner_session_and_address`), объявления ключа — `api/tests.rs` (`declarations_match_node`) |
| `access-migrate.test.js` | HTTP | тот же файл: старую базу обновляет сама программа. Текст пробного запуска `scripts/roles-dry-run.mjs` не проверяется: скрипт был нужен только при переходе на роли |
| `access-migrate-parity.test.js` | HTTP | тот же файл: ответы до и после перехода на роли, известные отличия перечислены явно |
| `access-client.test.js` | браузер | тот же файл; сверка с сервером — `access-mirror.test.js` |
| `role-form.test.js` | браузер | тот же файл; сверка с сервером — `access-mirror.test.js` |
| `invite-form.test.js` | браузер | тот же файл; сверка с сервером — `access-mirror.test.js` |
| `access-catalog.test.js` | HTTP | тот же файл: каталог прав — из `GET /api/rights` |
| `access-scope.test.js` | HTTP | тот же файл; неверный псевдоним таблицы — `access/boundaries.rs` `invalid_alias`, пустой отдел — там же `empty_department_sees_nothing`; заморозка объектов видимости была устройством Node |
| `access-present.test.js` | тесты Rust | `access/present.rs` `answers_like_node` (152 случая); имена в мессенджере — `access-mirror.test.js` |
| `access-routes.test.js` | HTTP | тот же файл; маршрут без объявления прав не собирается: тип `Declared<H>` в `crm-server` |
| `access-declarations.test.js` | HTTP | тот же файл: каждый маршрут снимка с правом и без него, число объявлений в исходниках Rust |
| `access-no-legacy.test.js` | HTTP и исходники | тот же файл: прежние поля прав ищутся в исходниках Rust |
| `api-legacy-schema.test.js` | HTTP | тот же файл |
| `auth-log.test.js` | HTTP | тот же файл; чистка адреса — `auth/manage/log.rs` `log_address`, `addresses_like_node` |
| `board-plan.test.js` | HTTP | тот же файл: запросы доски берутся из записи SQL сервера, планы проверяются на них |
| `csv-parse.test.js` | тесты Rust | `records/csv.rs` `tables_like_node` (25 таблиц), `crm-server/src/heavy/csv.rs` `quoting_like_node` |
| `csv-speed.test.js` | HTTP | тот же файл |
| `db-legacy-name.test.js` | HTTP и тесты Rust | тот же файл; оборванное переименование и база с другим именем — `schema/tests.rs` `old_file_name_moves_with_its_journal` |
| `deal-card-speed.test.js` | HTTP | тот же файл: запросы карточки — из записи SQL сервера |
| `donate-reminder.test.js` | HTTP | тот же файл |
| `share-reminder.test.js` | слит | `donate-reminder.test.js`; отметки показа — `boot/reminders.rs` `marks_like_node` |
| `embed-reports.test.js` | HTTP и тесты Rust | тот же файл; разбор разрешённых сайтов — `crm-server/src/files/tests.rs` `embed_sites_like_node` |
| `heavy-channel.test.js` | удалён | канал между потоками Node; отказ и падение расчёта — `rate-limit.speed.js` |
| `heavy-rows.test.js` | HTTP | тот же файл; отличие: события v4 занимают место в очереди и у сотрудника «только свои» (`rust-port.md`) |
| `image-clean.test.js` | HTTP | тот же файл |
| `journal-bounds.test.js` | HTTP | тот же файл; пауза до начала дня — `crm-server/src/heavy/report/journal/summary.rs` `pause_starts_with_the_working_day` |
| `msk-day.test.js` | слит | `journal-bounds.test.js`; границы суток — `crm-server/src/heavy/report.rs` `sqlite_dates_and_moscow_days` |
| `maintenance.test.js` | HTTP | тот же файл; кривые строки — `maintenance.rs` `odd_items_are_skipped` |
| `png-compress.test.js` | HTTP | тот же файл; время следующего запуска — `maintenance/compress.rs` `next_like_node` |
| `triggers.test.js` | HTTP | тот же файл; срок задачи (`dueFrom`) — `records/enter.rs` на записанных ответах Node |
| `undo-labels-i18n.test.js` | HTTP | тот же файл |
| `deal-copy.test.js` | HTTP | тот же файл |
| `write-gate.test.js` | HTTP | тот же файл; порядок и сроки ворот — `crm-server/src/gate.rs` |
| `rust-rate.test.js` | удалён | сверка счётчиков Node и Rust; сам предел — `rate-limit.speed.js`, `rate.rs` |
| `shared-reader.test.js` | удалён | общий читатель был потоком Node; снимки читателей — `db/tests.rs` `independent_snapshots` |
| `write-state-channel.test.js` | удалён | канал состояния записи между Node и Rust |
| `write-transaction.test.js` | тесты Rust | `db/tests.rs` `writer_isolates_actor_and_rollback`, `notify_after_commit_only` |
| `rate-limit.speed.js` | HTTP | тот же файл: частота, очередь тяжёлых, поиски сеанса; порядок очереди — `crm-server/src/queue.rs` `fifo_counts_waiters_and_releases_cancelled` |
| `heavy-pool.speed.js` | слит | `rate-limit.speed.js`: место в очереди, свежие данные, гибель расчёта, карточка не ждёт; охват «только свои» — `crm-server/src/heavy/report/recorded.rs`; неизвестная цифра — `report-speed.test.js` |
| `search-limits.speed.js` | слит | `rate-limit.speed.js` |
| `search-thread.speed.js` | HTTP | тот же файл: очередь, вытеснение по вкладке, гибель процесса поиска |
| `search-speed.speed.js` | HTTP | тот же файл: вместо копии прежнего кода — независимый перебор в тесте; планы — ещё `sql/search/plans.rs` |
| `cloud.test.js` | HTTP | тот же файл: CRM компании — программа Rust, команды исполнителя — `today-crm-server cloud-account` и `backup create` |
| `cloud-telegram-crm.test.js` | HTTP | тот же файл; очередь вебхуков отправляет сам сервер, адрес мостика задаёт `TODAY_CRM_TELEGRAM_HOOKS` |
| `cloud-telegram-bridge.test.js` | HTTP, часть перенесена в Rust | Адрес мостика — не телефон: `comms.rs` (`peers_follow_thread_key_js`) |
| `company-disk.test.js` | HTTP, часть перенесена в Rust | Пороги уведомления — `entities/notices.rs`, отказ до записи файла — `crm-server/src/native/upload.rs` (`full_company_disk_refuses_before_writing`) |
| `updates.test.js` | HTTP, часть перенесена в Rust | Раздел и заявка — тот же файл; версии и разбор выпуска — `updates.rs` |
| `load-run.test.js` | HTTP | тот же файл |
| `load-metrics.test.js` | удалён | Маршрутов `/api/_load/metrics` и `/api/_load/reset` в Rust нет: они мерили цикл событий и кучу Node |
| `demo-checklists.test.js`, `demo-groups.test.js`, `seed-scale.test.js` | программа `--schema` | те же файлы, база через `scripts/lib/sqlite.mjs` |
| `compare-service.mjs`, запуск компании | перенесён в Rust | Метка первого запуска — `crm-server/src/cli/cloud.rs` (`lost_disk_is_not_a_new_company`) |
| `compare-service.mjs`, команды | программа | `service-commands.test.js`: телефоны, имена, вход владельца облака, healthcheck, запуск без диска |
| `body-clients.mjs` | HTTP | `body-load.speed.js`: перегрузка телами запросов, медленные и брошенные клиенты |
| `compare-worker.mjs` | HTTP | `search-process.speed.js`: падение, зависание и перезапуск процесса поиска |
| `compare-delivery.mjs` | HTTP | `slow-client.speed.js`: клиент медленно читает большой ответ |
| `list-limits.test.js` | исходники Rust | тот же файл: каждый `LIMIT` без страницы в `rust/crates/*/src` — в списке с причиной |
| `donate-license.test.js` | браузер и исходники Rust | тот же файл; предупреждение о лицензии теперь и в `boot/reminders.rs` |
| `webhook-worker.test.js` | HTTP | тот же файл |
| `sqlite-mmap.test.js` | тесты Rust | `db/tests.rs` `parse_int`, `independent_snapshots` |
| `http-harness.test.mjs` | HTTP | `http-harness.test.js` |
| `node-listen.mjs` | удалён | запуск сервера Node для тестов |
| `comms-api.test.js` | HTTP | тот же файл |
| `comms-actions.test.js` | HTTP | тот же файл. Гонка немедленной доставки с тактом очереди — несколько событий сразу, каждое доставлено один раз |
| `comms-recording.test.js` | HTTP, часть перенесена в Rust | Имя, ведущее на внутренний адрес, — `crm-server/src/hooks.rs` (`resolved_address_is_checked`). Удалено: второй ответ DNS (Rust соединяется с уже проверенным адресом) и срок ответа DNS — вместо него молчащая служба (504) |
| `comms-resolve.test.js` | HTTP | тот же файл, через API моста; менеджер — по полю `manager`, слияние — через `/merge` |
| `comms-live.test.js` | HTTP, часть перенесена в Rust | Ожидание 25 секунд — `crm-server/src/native/live.rs` (`wait_is_held_for_25_seconds`). Счётчики `liveStats` были устройством Node: вместо них ответы и запросы к базе |
| `comms-seen.test.js` | HTTP | тот же файл |
| `comms-load.test.js` | HTTP, часть перенесена в Rust | Предел за минуту — `comms/resolve.rs` (`flood_counts_one_minute`), отказ во время загрузки — `crm-server/src/native/contention.rs` (`bridge_is_refused_at_once_during_import`). Карточка сверяется со строками, написанными в тесте, а не с прежним кодом |
| `comms-thread-key.test.js` | HTTP | тот же файл. База только для чтения заменена вторым запуском: после него ключи те же |
| `comms-autoreply.test.js` | HTTP | тот же файл; планы — по запросам сервера. `autoreply-test-db.js` удалён |
| `comms-autoreply.speed.js` | HTTP | тот же файл, замер по запросу (`AUTOREPLY_SCALE`) |
| `comms-mailings.test.js` | HTTP, часть перенесена в Rust | HTTP: права, отбор, отправка по таймеру, планы. Часы, паузы, дневной предел, ошибки подряд, откат — `comms/mailings/queue_tests.rs` |
| `comms-mailings.speed.js` | HTTP | тот же файл, замер по запросу (`MAILING_SCALE`). Удалены сравнение двух индексов и время такта внутри процесса: такт измеряется снаружи |
| `clear-telegram-dialogs.test.js` | команда сервера | тот же файл, `today-crm-server clear-telegram-dialogs` |
| `telegram-connector.test.js` | HTTP, часть перенесена в Rust | Плохие адреса коннектора — `crm-server/src/telegram.rs` (`connector_address_has_no_path_or_tls`) |
| `telegram-menu.test.js` | HTTP | тот же файл |
| `mail-view.test.js` | общие примеры | тот же файл проверяет браузер; темы ответа для обоих языков — `crm-core/fixtures/reply-subjects.json`, в Rust — `comms/mail.rs` (`subjects_and_cuts`) |
| `integrations.test.js` | HTTP | тот же файл; очередь разбирает второй запуск сервера с включённым обработчиком |
| `duplicate-guard.test.js` | HTTP | тот же файл: отказ 409; обновление старой базы — `--schema` |
| `duplicate-keys-parity.test.js` | общие примеры | тот же файл проверяет браузер, сервер — `crm-core/tests/sql.rs` (`duplicate_keys_golden`) |
| `merge-duplicates.test.js` | HTTP | Слияние, отказ от слияния и отмена. Удалены проверки `scripts/merge-duplicates.mjs` (`--apply`, `--user`, разбор групп, вторая почта в «Почта 2»): разовый скрипт удаляется вместе с Node |
| `mcp-tools.test.js` | HTTP, часть перенесена в Rust | HTTP: каталог и права. Запросы инструментов, тексты ответов, страницы, сроки, четыре сбора сразу — `crm-server/src/mcp/tool_tests.rs`. Удалены ошибки запуска `bindToolRights` на выдуманных маршрутах: устройство Node |
| `mcp-route.test.js` | HTTP, часть перенесена в Rust | Внутренние запросы и сроки — `crm-server/src/mcp/tool_tests.rs`. Удалена проверка журнала при теле больше 1 МБ: след ошибки писал Express |
| `mcp-protocol.test.js` | HTTP | тот же файл. Голые значения JSON (`42`, `null`) дают −32700, как и в Node через HTTP: прежний тест вызывал модуль в обход разбора тела |
| `mcp-import-tools.test.js` | HTTP | тот же файл; долгая загрузка — второй запуск сервера с `IMPORT_TEST_SLEEP_MS` |
| `password-checks.mjs` | HTTP и Rust | Обрывы, медленное тело, вход во время загрузки — `login-load.test.js`; правки базы между проверкой и записью — `auth/manage/password/races.rs`. Выход во время загрузки ждёт ворота, в Node не ждал |
| `compare-keys.mjs`, `mcp-limits.mjs`, `compare-hooks.mjs`, `webhook-ticker.mjs`, `comms-wait.mjs`, `compare-telegram.mjs` | удалены | Те же случаи — `access-stage5`, `mcp-rate`, `integrations`, `webhook-worker`, `comms-live`, `telegram-connector`, `triggers` и `mcp/tool_tests.rs` |
| `duplicate-routes.test.js`, `public-demo-guard.test.js` | HTTP | те же файлы: сторожа читают `rust/crates` |
| `import-parity.test.js` | HTTP | тот же файл: снимок прежних загрузчиков на трёх ролях, каждая на своём сервере |
| `import-plans.test.js` | перенесён в Rust | `import/plans.rs`: нумерация строк, пределы, чужой план, срок, применённый и упавший план, индексы |
| `import-settings.test.js` | перенесён в Rust | `import/settings.rs`: примеры справки, имена ключей в ошибках, размеры |
| `import-sheet.test.js` | перенесён в Rust | `import/sheet.rs` на том же снимке `tests/import-sheet-golden.json`; календарная дата — `records/fields.rs` (`calendar_dates`) |
| `import-pool.test.js` | HTTP | тот же файл: сбой, срок и гибель процесса — на настоящем дочернем процессе. Удалено опоздание таймера: расчёт вышел из процесса сервера, чтение во время применения меряет import-speed |
| `import-speed.speed.js` | HTTP | тот же файл; память — у процесса расчёта |
| `migration-load.test.js` | программа `--migrate` | тот же файл: папку выгрузки делает сам сервер, воронку переносит тот же дочерний процесс, что и в работе (`tests/migration-kit.mjs`) |
| `migration-load-people.test.js` | программа `--migrate` | тот же файл |
| `migration-parity.test.js` | программа `--migrate` | тот же файл, прежний снимок |
| `migration-plan.test.js` | программа `--migrate` | тот же файл. Испорченные записи для сверки готовит триггер посреди переноса: отдельно сверку не вызвать |
| `migration-amo-csv.test.js` | HTTP | тот же файл; разбор файла — программа `--migrate` |
| `migration-match.test.js` | перенесён в Rust | `migration/keys.rs`: все десять случаев; где поиск находит дубль, там же проверен отказ триггера базы |
| `migration-jobs.test.js` | перенесён в Rust | `migration/jobs.rs`: одно живое задание, статусы, срок хранения, новый токен, токена нет на диске. Пересборка старой таблицы — `schema/tests.rs`. Удалено: запрет статуса в `updateJob` и папка по нечисловому номеру — в Rust это задают типы |
| `migration-phones.test.js` | перенесён в Rust | `migration/phones.rs` (`golden_contact_and_text`) на том же снимке; маска номера — `import/sheet.rs` |
| `migration-amo-client.test.js` | перенесён в Rust | `crm-server/src/migration/amo_client.rs`: клиент ходит настоящими запросами к источнику на петле (`egress.rs`, `fake`). Удалено: `readOnlyFetch` — другого метода, кроме GET, у клиента нет, а полную выгрузку на GET проверяет migration-runner |
| `migration-export.test.js` | HTTP | тот же файл: выгружает сам сервер, источник — `tests/fixtures/amo`. Предел размера и место на диске до скачивания — `crm-server/src/migration/amo_export.rs`; большой файл пишется на диск по мере чтения — `amo_client.rs` (`big_file_is_written_as_it_comes`) |
| `migration-runner.test.js` | HTTP | тот же файл: обрывы — перезапуском сервера на копии папки данных, остановка посреди воронки — чтением файла выгрузки. Новое задание при остановленной выгрузке — `migration/jobs.rs` (`stopped_export_can_be_repeated`). Удалено: сбой слушателя `idle` и флаг записи на время расчёта загрузки — устройство Node, в Rust расчёт ворот не занимает |
| `migration-routes.test.js` | HTTP | тот же файл. Немедленный 503 подключения при занятом замке заменён: в Rust подключение ждёт у ворот, как любая запись. Удалено: 500 от взорвавшейся фабрики клиентов — подменить её в программе нельзя |
| `migration-bitrix.test.js` | HTTP, часть перенесена в Rust | HTTP: переезд и повтор, вебхука нет в ответах, выгрузке, журналах и базе; обе CRM через настоящий прокси с CONNECT. Вебхуки, запрет записи, страницы, паузы, переходы файлов, ошибки без вебхука — `crm-server/src/migration/bitrix_client.rs`. Портал — `tests/fixtures/bitrix`. Подмена DNS заменена: в тесте прямое соединение не находит ни одного имени |
| `migration-bitrix.speed.js` | HTTP | тот же файл: путь целиком вместе с запросами к порталу; память — у дочернего процесса |
| `migration-speed.speed.js` | HTTP | тот же файл; память — у дочернего процесса, срок — весь перенос |
| `query-plans.test.js` | HTTP, часть перенесена в Rust | тот же файл: все GET-маршруты у пяти ролей, теперь и v1/v4 по ключу, и события подключений; склейки переезда — `migration/people.rs` `merged_sources_go_by_index`; отдельные страницы переписки — `comms-chat-list`, `comms-conv-key`, `comms-mailings` |
| `reports.test.js` | перенесён в Rust | `crm-server/src/heavy/report/recorded.rs` `inbound_reaction_funnel_control_and_loss_reasons`: сценарий `fixtures/reports/inbound.sql`, ответы Node целиком; роли по названиям — `shared/reports.rs` |
| `report-blocks.test.js` | перенесён в Rust | `crm-server/src/heavy/report/recorded.rs` `sources_stage_times_first_weeks_and_drills` |
| `report-compare.test.js` | перенесён в Rust | `crm-server/src/heavy/report/recorded.rs` `compare_activity_results_discipline_and_previous_period` |
| `report-day.test.js` | перенесён в Rust | `crm-server/src/heavy/report/recorded.rs` `day_and_team_by_moscow_periods`, `day_and_team_of_chosen_pipelines` |
| `report-rules.test.js` | перенесён в Rust | `crm-server/src/heavy/report/recorded.rs` `outbound_counts_only_people_and_spares_the_base`, `late_sum_and_replies_after_the_first_touch`; правила порознь проверяются сделками 31–34 первого сценария |
| `report-parity.test.js` | перенесён в Rust | `crm-server/src/heavy/report/recorded.rs` `mixed_events_with_equal_dates` (60 сделок, ответы целиком), `mixed_events_over_one_batch` (1100), `exact_time_thresholds_and_long_lists` (2305) — SHA-256 ответов; даты — `crm-server/src/heavy/report.rs` `moments_like_node`. Срок «не дата» — намеренное отличие, `unreadable_due_date_is_not_overdue` |
| `report-screen.test.js` | HTTP | тот же файл |
| `report-tabs.test.js` | HTTP | тот же файл: компонент вкладки сверяется с ответом сервера; право на цифру по её ключу — `access-stage3.test.js` |
| `report-memory.test.js` | HTTP | тот же файл: процессу отчёта — 48 МБ |
| `report-speed.test.js` | HTTP | тот же файл |
| `backup.test.js` | HTTP и команды программы | тот же файл: `today-crm-server backup create/verify/restore/replace`; обрыв отката — `crm-server/src/cli/backup/tests.rs` |
