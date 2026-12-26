# API

[← Документация](../README.md) · [Разработчикам](README.md)

У CRM три слоя HTTP API.

| Слой      | Путь       | Вход                   | Для кого                                                   |
| --------- | ---------- | ---------------------- | ---------------------------------------------------------- |
| Внутренний | `/api/…`  | cookie сессии          | интерфейс CRM                                              |
| Интеграции | `/api/v1/…` | `Authorization: Bearer` | сайты, n8n, Make: заявки, чтение сделок, смена этапа     |
| API v4 | `/api/v4/…` | `Authorization: Bearer`, право `crm:read` | отчёты и скрипты под API v4; только чтение |

Справочники: [INTEGRATIONS.md](../INTEGRATIONS.md) — `/api/v1` и вебхуки, [API_V4.md](../API_V4.md) — `/api/v4`.

## Внутренний API

Обслуживает интерфейс и может меняться вместе с ним без объявления. Для внешних систем — `/api/v1` и `/api/v4`.

**Общие правила:**

- тело запроса и ответа — JSON; ошибка — код 4xx и `{ "error": "текст для человека" }`;
- запросы на изменение принимаются только с того же сайта (`Origin`, `Sec-Fetch-Site`);
- списки отдаются страницами: `limit` и `offset` в запросе, общее число — в заголовке `X-Total-Count`;
- действие, которое можно отменить, возвращает `{ undo: { token, label } }`; отмена — `POST /api/undo/:token`;
- права: объявление на маршруте (`need`, `signed_in`), проверка внутри — `Policy::can`, видимость записей — в выборке.

**Разделы** (`rust/crates/crm-core/src/`):

| Что обслуживает                                                              | Чтение                       | Запись                              |
| ---------------------------------------------------------------------------- | ---------------------------- | ----------------------------------- |
| вход, первая настройка, сотрудники, роли, группы, ключи                      | `auth/`, `boot/people.rs`    | `auth/manage/`                      |
| сделки: доска, список, карточка, примечания, перенос, копия, удаление        | `deals/`                     | `records/deal/`, `records/copy.rs`  |
| контакты и компании, их примечания, корзина                                  | `entities/cards.rs`, `lists.rs` | `records/cards.rs`, `notes.rs`   |
| задачи и чек-листы                                                           | `entities/tasks.rs`          | `records/tasks.rs`, `checklist.rs`  |
| воронки, этапы, триггеры                                                     | `boot/pipelines.rs`          | `shared/pipelines.rs`, `triggers.rs` |
| свои поля, теги, причины отказа, шаблоны                                     | `boot/fields.rs`, `entities/tags.rs` | `shared/`                 |
| Входящие, формы, публичный приём заявок                                      | `entities/inbox.rs`          | `records/inbox.rs`, `form.rs`       |
| массовые действия, дубли и слияние, отмена                                   | `entities/duplicates.rs`     | `records/bulk.rs`, `merge.rs`, `undo.rs` |
| вложения                                                                     | `media.rs`                   | `uploads.rs`                        |
| уведомления и обслуживание                                                   | `entities/notices.rs`        | `maintenance.rs`                    |
| отчёты и выгрузки CSV                                                        | `rust/crates/crm-server/src/heavy/` | —                            |

## Как добавить маршрут

1. Чтение: добавьте путь в разбор `crm-core/src/routes.rs` и обработчик в файл раздела. Запись: `personal.rs`
   и `records/` или `shared/`.
2. Право — в той же строке, где путь: `Declaration::need(&[DEALS_EDIT])`, `need_any`, `signed_in` (запись гостю
   закрыта) или `personal` (личная запись вошедшего: его настройки, фильтры, отчёты; её может и гость). Подробно —
   [access.md](access.md).
3. Проверьте данные функциями из `records/values.rs` и верните `error(400, "Понятный текст")` при ошибке.
4. Видимость — методами `Policy`: `visible`, `seen_ids`, условия SQL `row_sql` и `list_sql`
   (`access/scope.rs`). Чужая запись — 404, без прав на действие — 403.
5. Запись, история и отмена — в одной транзакции `Writer`.
6. Список — страницами: `Query::page` и `page_response`.
7. Допишите маршрут в `tests/access-declarations.json` и сделайте тест в `tests/`: сервер поднимает `tests/api-harness.mjs`
   на временной базе, пример — `tests/contact-phones.test.js`.

## API v4

`rust/crates/crm-core/src/api/v4/`, только чтение. Ответы: `_embedded`, `_links`, `custom_fields_values`,
время в Unix-секундах. Расширения: `GET /api/v4/today/history` (журнал изменений),
`GET /api/v4/today/aggregate` (число и сумма с группировкой) и `GET /api/v4/today/communications` (звонки и переписка,
запросы — `communications.rs`, тесты — `tests/mcp-communications.test.js`). Тесты — `tests/api-v4.test.js`,
`tests/report-api.test.js`.

Телефоны контакта: поле `PHONE`, мобильный с `enum_code: MOB`, рабочий с `WORK`.

## Бюджет сделки

`deals.price` — целое неотрицательное число, рубли без копеек; проверка — `price` в `records/deal.rs`. Имя одно
везде: колонка базы, внутренний API (`price`, фильтр `priceFrom` / `priceTo`, сортировка `sort=price`), `/api/v1`,
вебхуки и `/api/v4` (`price`, фильтр `filter[price][from|to]`). Суммы бюджетов (колонки доски, аналитика, отчёты)
называются `amount`: это отдельные цифры.
