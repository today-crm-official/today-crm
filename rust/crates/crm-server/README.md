# crm-server: сервер CRM

Крейт собирает `today-crm-server` — единственный процесс CRM. Он принимает HTTP, отдаёт интерфейс из `dist/`, читает
и пишет базу SQLite, ведёт очереди и фоновые задачи. Правила, права и запросы к базе — в
[crm-core](../crm-core/README.md). Устройство, ограничения и отличия от прежнего сервера Node —
в [docs/dev/rust-port.md](../../../docs/dev/rust-port.md).

## Сборка и запуск

Из корня проекта, после `npm ci`:

```sh
npm run build
(cd rust && cargo build --release -p crm-server)
HOST=127.0.0.1 PORT=3001 NODE_ENV=production rust/target/release/today-crm-server
```

Переменные, порядок запуска и остановки, режимы `--schema`, `--heavy`, `--search-worker`, `--import`, `--copy`,
`--migrate` и `--image` — в разделе [«Запуск через Rust»](../../../docs/dev/rust-port.md#запуск-через-rust).

## Где что лежит

| Путь в `src/` | Что делает |
| --- | --- |
| `main.rs` | Выбор режима, запуск и остановка |
| `front.rs`, `front/` | Приём соединений, адрес клиента, срок доставки ответа |
| `native.rs` | Порядок обработчиков: портал Telegram, файлы, чтение, запись |
| `native/write.rs`, `native/write/` | Запись из браузера, по ключу API и через MCP |
| `native/live.rs`, `skin.rs`, `upload.rs`, `mail_files.rs` | Ожидание событий переписки, свой скин, вложения, файлы писем |
| `native/last.rs` | Ответ на адрес, который никто не взял |
| `gate.rs` | Ворота записи и общее состояние сервера |
| `body.rs`, `body/` | Приём JSON и доли памяти, расчёт — в [rust-port.md](../../../docs/dev/rust-port.md#тела-запросов) |
| `files.rs`, `files/` | Файлы интерфейса, условные запросы, перенаправления |
| `queue.rs`, `heavy.rs`, `heavy/` | Очередь и расчёт отчётов и выгрузок |
| `search.rs`, `search_worker.rs` | Очередь поиска и его постоянные процессы |
| `child.rs`, `budget.rs` | Запуск дочернего процесса, предел его памяти |
| `import.rs`, `copy.rs`, `leads.rs` | Загрузка таблиц, копирование сделок, отложенные заявки с форм |
| `migration.rs`, `migration/` | Переезд из amoCRM и Битрикс24 |
| `jobs.rs`, `jobs/`, `hooks.rs`, `updates.rs` | Фоновые задачи, очередь вебхуков, проверка обновлений |
| `media.rs`, `media/`, `picture.rs`, `picture/` | Вложения, записи звонков, превью и сжатие картинок |
| `telegram.rs` | Портал `/telegram/` к коннектору |
| `mcp.rs`, `mcp/` | Протокол и инструменты MCP |

Схемы инструментов MCP лежат в `src/mcp/catalog.json`, его правят руками. Маршруты и права инструментов сверяет
`tests/mcp-tools.test.js`.

## Проверки

```sh
(cd rust && cargo test --release -p crm-core -p crm-server)
npm test
npm run test:speed
```

Тесты в `tests/` поднимают `rust/target/release/today-crm-server` на временной базе, поэтому после правки сначала
соберите сервер. Другую сборку задаёт `TODAY_CRM_TEST_SERVER`. Устройство тестов —
в [docs/dev/testing.md](../../../docs/dev/testing.md), куда делись проверки прежнего сервера —
в [docs/dev/tests-ledger.md](../../../docs/dev/tests-ledger.md).
