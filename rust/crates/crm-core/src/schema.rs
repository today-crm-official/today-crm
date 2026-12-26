//! Подготовка базы при запуске: новая база целиком или обновление базы любой прежней версии.
//!
//! Шаги идут по порядку, у каждого своя транзакция: недостающий столбец и перенос данных в него записываются вместе.
//! Запуск, прерванный посередине, следующий запуск доводит до конца. На готовой базе ни один шаг ничего не пишет.
mod comms;
mod duplicates;
mod roles;
mod search;

use crate::{comms::now_ms, db, query::truncate, response::stringify};
use chrono::DateTime;
use rusqlite::{
    Connection, ErrorCode, OptionalExtension, Result, Transaction, TransactionBehavior::Immediate,
};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf, absolute},
    time::Duration,
};

/// Что сказать в журнал запуска. Работать дальше эти замечания не мешают.
pub type Notes = Vec<String>;

/// Открывает базу по пути, создаёт её при первом запуске и приводит к схеме этой сборки.
pub fn run(path: &Path) -> db::Result<Notes> {
    let path = absolute(path)?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut notes = Notes::new();
    if let Some(old) = adopt(&path)? {
        notes.push(format!("база {} переименована", old.display()));
    }
    let db = open(&path)?;
    notes.extend(prepare(&db)?);
    Ok(notes)
}

// Прежнее имя файла — opencrm.db. Сначала переезжает журнал, потом сама база: если переименование оборвётся, старый файл
// ещё на месте и следующий запуск закончит, а записи из WAL не потеряются.
fn adopt(path: &Path) -> io::Result<Option<PathBuf>> {
    let old = path.with_file_name("opencrm.db");
    if path.file_name().is_none_or(|n| n != "today-crm.db") || path.exists() || !old.exists() {
        return Ok(None);
    }
    let beside = |file: &Path, end: &str| {
        let mut name = file.as_os_str().to_owned();
        name.push(end);
        PathBuf::from(name)
    };
    for end in ["-wal", "-shm"] {
        if beside(&old, end).exists() {
            fs::rename(beside(&old, end), beside(path, end))?;
        }
    }
    fs::rename(&old, path)?;
    Ok(Some(old))
}

fn open(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    // Режим WAL остаётся в файле, остальное действует только для этого соединения. secure_delete=FAST зануляет
    // освобождённое место: стёртый токен переезда не должен лежать в файле.
    db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    db.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA secure_delete=FAST;")?;
    db.pragma_update(None, "mmap_size", db::mmap())?;
    Ok(db)
}

/// Приводит открытую базу к схеме этой сборки. Соединение отдают только под подготовку: функции триггеров
/// регистрируются на нём без автора правки.
pub fn prepare(db: &Connection) -> Result<Notes> {
    // Внутри чужой транзакции PRAGMA foreign_keys молча не действует, и пересборка таблиц стёрла бы связанные строки.
    if !db.is_autocommit() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    crate::sql::register(db, crate::sql::Mode::Main)?;
    let mut notes = Notes::new();
    // DROP TABLE при включённых ключах удаляет строки по ссылкам, поэтому пересборка таблиц идёт без них.
    db.pragma_update(None, "foreign_keys", false)?;
    let done = step(db, |db| tables(db, &mut notes));
    db.pragma_update(None, "foreign_keys", true)?;
    done?;
    step(db, duplicates::guard)?;
    comms::keys(db)?;
    step(db, extras)?;
    step(db, search::index)?;
    while crate::sql::search::pending(db)? {
        step(db, |db| {
            crate::sql::search::refresh(db, crate::sql::search::BATCH)
        })?;
    }
    step(db, search::grams)?;
    order(db, &mut notes)?;
    Ok(notes)
}

// Без этих индексов поиск отвечает то же самое, только дольше. Компания с заполненным диском должна открыть CRM,
// поэтому нехватка места запуск не останавливает: индексы создаст следующий запуск.
fn order(db: &Connection, notes: &mut Notes) -> Result<()> {
    if has(db, "index", "idx_deals_updated_live")? || room(db)? {
        let done = step(db, |db| {
            db.execute_batch(include_str!("schema/search_order.sql"))
        });
        match done {
            Err(e) if e.sqlite_error_code() == Some(ErrorCode::DiskFull) => {}
            done => return done,
        }
    }
    notes.push("на диске мало места для индексов поиска: поиск работает, но медленнее. Освободите место и перезапустите CRM".into());
    Ok(())
}

// Индексы занимают 3 % базы, и столько же на время создания нужно журналу. Занять последнее место нельзя: с диском без
// единого свободного мегабайта CRM не запустится. Поэтому нужна десятая часть базы.
fn room(db: &Connection) -> Result<bool> {
    let Some(path) = db.path().filter(|path| !path.is_empty()) else {
        return Ok(true);
    };
    let size: i64 = db.query_row(
        "SELECT page_count*page_size FROM pragma_page_count,pragma_page_size",
        [],
        |r| r.get(0),
    )?;
    Ok(rustix::fs::statvfs(path).map_or(true, |disk| {
        disk.f_bavail.saturating_mul(disk.f_frsize) >= size.unsigned_abs() / 10
    }))
}

fn step<T>(db: &Connection, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let tx = Transaction::new_unchecked(db, Immediate)?;
    let out = work(&tx)?;
    tx.commit()?;
    Ok(out)
}

fn has(db: &Connection, kind: &str, name: &str) -> Result<bool> {
    db.prepare_cached("SELECT 1 FROM sqlite_master WHERE type=? AND name=?")?
        .exists([kind, name])
}

fn source(db: &Connection, name: &str) -> Result<Option<String>> {
    db.prepare_cached("SELECT sql FROM sqlite_master WHERE name=?")?
        .query_row([name], |r| r.get(0))
        .optional()
}

fn column(db: &Connection, table: &str, name: &str) -> Result<bool> {
    db.prepare_cached("SELECT 1 FROM pragma_table_info(?) WHERE name=?")?
        .exists([table, name])
}

// Столбцы, которых в базе ещё нет. Порядок важен: новая база проходит тот же путь, что и старая.
fn add(db: &Connection, table: &str, columns: &[(&str, &str)]) -> Result<()> {
    for (name, kind) in columns {
        if !column(db, table, name)? {
            db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {name} {kind}"))?;
        }
    }
    Ok(())
}

// Триггер с этим именем и текстом. Пробелы не сравниваем: в базе может лежать тот же триггер в записи Node.
fn trigger(db: &Connection, name: &str, rest: &str) -> Result<()> {
    let sql = format!("CREATE TRIGGER {name} {rest}");
    let old = source(db, name)?;
    if old.is_some_and(|old| old.split_whitespace().eq(sql.split_whitespace())) {
        return Ok(());
    }
    db.execute_batch(&format!("DROP TRIGGER IF EXISTS {name}; {sql};"))
}

// Имена триггеров по образцу GLOB.
fn trigger_names(db: &Connection, like: &str) -> Result<Vec<String>> {
    db.prepare("SELECT name FROM sqlite_master WHERE type='trigger' AND name GLOB ?")?
        .query_map([like], |r| r.get(0))?
        .collect()
}

fn setting(db: &Connection, key: &str) -> Result<Option<String>> {
    db.prepare_cached("SELECT value FROM app_settings WHERE key=?")?
        .query_row([key], |r| r.get(0))
        .optional()
}

fn mark(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO app_settings (key,value) VALUES (?,?)",
        [key, value],
    )?;
    Ok(())
}

fn iso() -> String {
    DateTime::from_timestamp_millis(now_ms())
        .unwrap_or_default()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

const ID: &str = "INTEGER REFERENCES users(id) ON DELETE SET NULL";
const FLAG: &str = "INTEGER NOT NULL DEFAULT 0";
const TEXT: &str = "TEXT NOT NULL DEFAULT ''";
const LIST: &str = "TEXT NOT NULL DEFAULT '[]'";

fn tables(db: &Connection, notes: &mut Notes) -> Result<()> {
    price(db)?;
    db.execute_batch(include_str!("schema/base.sql"))?;
    add(
        db,
        "inbox_leads",
        &[
            (
                "form_id",
                "INTEGER REFERENCES lead_forms(id) ON DELETE SET NULL",
            ),
            ("suspicious", TEXT),
            ("repeats", FLAG),
            ("last_repeat_at", "TEXT"),
        ],
    )?;
    add(db, "pipelines", &[("archived_at", "TEXT")])?;
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_inbox_form ON inbox_leads(form_id, created_at);
         CREATE TABLE IF NOT EXISTS pipeline_groups (id INTEGER PRIMARY KEY, name TEXT NOT NULL, sort_order INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE IF NOT EXISTS pipeline_favorites (
           user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
           pipeline_id INTEGER NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
           sort_order INTEGER NOT NULL DEFAULT 0,
           PRIMARY KEY (user_id, pipeline_id));",
    )?;
    add(
        db,
        "pipelines",
        &[(
            "group_id",
            "INTEGER REFERENCES pipeline_groups(id) ON DELETE SET NULL",
        )],
    )?;
    add(
        db,
        "deal_list_columns",
        &[("widths_json", "TEXT NOT NULL DEFAULT '{}'")],
    )?;
    add(
        db,
        "deal_card_layouts",
        &[(
            "show_avatar",
            "INTEGER NOT NULL DEFAULT 1 CHECK(show_avatar IN (0,1))",
        )],
    )?;
    if !column(db, "custom_fields", "options_json")? {
        // Проверку вида поля меняет только пересборка таблицы.
        db.execute_batch(
            "CREATE TABLE custom_fields_new (id INTEGER PRIMARY KEY, entity_type TEXT NOT NULL CHECK(entity_type IN ('deal','contact','company')), name TEXT NOT NULL, field_type TEXT NOT NULL CHECK(field_type IN ('text','number','date','url','select')), options_json TEXT NOT NULL DEFAULT '[]', sort_order INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
             INSERT INTO custom_fields_new (id,entity_type,name,field_type,sort_order,created_at) SELECT id,entity_type,name,field_type,sort_order,created_at FROM custom_fields;
             DROP TABLE custom_fields;
             ALTER TABLE custom_fields_new RENAME TO custom_fields;
             CREATE INDEX idx_custom_fields_type ON custom_fields(entity_type,sort_order);",
        )?;
    }
    add(
        db,
        "tasks",
        &[
            ("task_type", "TEXT NOT NULL DEFAULT 'Связаться'"),
            ("completion_result", TEXT),
            (
                "company_id",
                "INTEGER REFERENCES companies(id) ON DELETE CASCADE",
            ),
            ("deleted_at", "TEXT"),
            ("duration_minutes", FLAG),
            ("all_day", FLAG),
        ],
    )?;
    add(
        db,
        "deals",
        &[("deleted_at", "TEXT"), ("loss_reason", TEXT)],
    )?;
    add(
        db,
        "notes",
        &[(
            "pinned",
            "INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1))",
        )],
    )?;
    // Основной контакт сделки обязан быть и в списке её контактов. Скрипты пишут deals.contact_id напрямую,
    // поэтому сверяем при каждом запуске.
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_tasks_company ON tasks(company_id, completed_at);
         CREATE INDEX IF NOT EXISTS idx_tasks_contact_live ON tasks(contact_id,completed_at,deleted_at);
         INSERT OR IGNORE INTO deal_contacts (deal_id,contact_id) SELECT d.id,d.contact_id FROM deals d JOIN contacts c ON c.id=d.contact_id WHERE d.contact_id IS NOT NULL;",
    )?;
    let person = [("deleted_at", "TEXT"), ("tags", TEXT), ("owner_id", ID)];
    let mails = [("email2", TEXT), ("email3", TEXT)];
    add(db, "contacts", &person)?;
    add(db, "contacts", &[("work_phone", TEXT)])?;
    add(db, "contacts", &mails)?;
    add(db, "companies", &person)?;
    add(db, "companies", &[("address", TEXT)])?;
    add(db, "companies", &mails)?;
    add(
        db,
        "custom_fields",
        &[(
            "api_only",
            "INTEGER NOT NULL DEFAULT 0 CHECK(api_only IN (0,1))",
        )],
    )?;
    names(db)?;
    add(
        db,
        "users",
        &[
            (
                "group_id",
                "INTEGER REFERENCES user_groups(id) ON DELETE SET NULL",
            ),
            ("lang", TEXT),
            ("theme", TEXT),
            ("skin", TEXT),
            ("ping_days", "INTEGER NOT NULL DEFAULT 3"),
            ("donate_seen_at", TEXT),
            ("share_seen_at", TEXT),
            ("update_seen_version", TEXT),
        ],
    )?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS user_skins (
           user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
           skin_json TEXT NOT NULL,
           files_json TEXT NOT NULL,
           updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
         );",
    )?;
    roles::migrate(db)?;
    notes.extend(roles::drop_legacy(db)?);
    add(db, "tasks", &[("attachments_json", LIST)])?;
    add(db, "notes", &[("attachments_json", LIST)])?;
    comms::tables(db)?;
    add(
        db,
        "tasks",
        &[
            (
                "important",
                "INTEGER NOT NULL DEFAULT 0 CHECK(important IN (0,1))",
            ),
            ("created_by", ID),
            ("deleted_by", ID),
        ],
    )?;
    add(db, "deals", &[("board_position", "REAL")])?;
    // Доска считает колонки по индексу, не читая сделок, и берёт первые карточки сразу в порядке доски.
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_deals_stage_live ON deals(stage_id, deleted_at, owner_id, price);
         CREATE INDEX IF NOT EXISTS idx_deals_board ON deals(stage_id, COALESCE(board_position, -id), updated_at DESC, id DESC)
           WHERE deleted_at IS NULL;
         CREATE INDEX IF NOT EXISTS idx_contacts_company ON contacts(company_id);
         CREATE INDEX IF NOT EXISTS idx_notes_deal ON notes(deal_id, user_id);",
    )?;
    history(db)?;
    db.execute_batch(include_str!("schema/field_history.sql"))?;
    db.execute_batch(include_str!("schema/import.sql"))
}

// Бюджет сделки назывался amount. Прежнее имя могло остаться и в сохранённых настройках: порядок полей,
// карточка, колонки, фильтры.
fn price(db: &Connection) -> Result<()> {
    if column(db, "deals", "amount")? && !column(db, "deals", "price")? {
        db.execute_batch(
            "DROP TRIGGER IF EXISTS trg_webhook_deal_created;
             DROP TRIGGER IF EXISTS trg_webhook_deal_stage_changed;
             DROP TRIGGER IF EXISTS trg_deal_field_price;
             ALTER TABLE deals RENAME COLUMN amount TO price;",
        )?;
    }
    for (table, column, rows) in [
        (
            "app_settings",
            "value",
            "key IN ('deal_field_order','deal_fields_shown')",
        ),
        ("deal_card_layouts", "fields_json", "1"),
        ("deal_list_columns", "columns_json", "1"),
        ("deal_saved_filters", "filter_json", "1"),
    ] {
        if !has(db, "table", table)? {
            continue;
        }
        let old: Vec<(i64, String)> = db
            .prepare(&format!(
                "SELECT rowid,{column} FROM {table} WHERE {rows} AND instr({column},'amount')>0"
            ))?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_>>()?;
        let mut save = db.prepare(&format!("UPDATE {table} SET {column}=? WHERE rowid=?"))?;
        for (id, raw) in old {
            // Испорченную настройку оставляем как есть: её заменит следующее сохранение.
            let Ok(mut v) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            match &mut v {
                Value::Array(list) => {
                    for item in list.iter_mut().filter(|v| *v == "amount") {
                        *item = json!("price");
                    }
                }
                Value::Object(filter) => {
                    for (from, to) in [("amountFrom", "priceFrom"), ("amountTo", "priceTo")] {
                        if let Some(v) = filter.shift_remove(from) {
                            filter.insert(to.into(), v);
                        }
                    }
                }
                _ => {}
            }
            save.execute((stringify(&v), id))?;
        }
    }
    Ok(())
}

// Имя и фамилия отдельно; name остаётся для списков, поиска и API. Старое имя целиком уходит в first_name.
// Триггеры ловят запись одного name в обход двух столбцов, чтобы все три не расходились.
fn names(db: &Connection) -> Result<()> {
    if !column(db, "contacts", "first_name")? {
        add(db, "contacts", &[("first_name", TEXT), ("last_name", TEXT)])?;
        db.execute("UPDATE contacts SET first_name=name", [])?;
    }
    for (name, event) in [
        ("trg_contact_name_insert", "INSERT"),
        (
            "trg_contact_name_update",
            "UPDATE OF name,first_name,last_name",
        ),
    ] {
        trigger(
            db,
            name,
            &format!(
                "AFTER {event} ON contacts
  WHEN NEW.name NOT IN (trim(NEW.first_name || ' ' || NEW.last_name), trim(NEW.last_name || ' ' || NEW.first_name))
  BEGIN UPDATE contacts SET first_name=NEW.name,last_name='' WHERE id=NEW.id; END"
            ),
        )?;
    }
    Ok(())
}

fn history(db: &Connection) -> Result<()> {
    let fresh = !has(db, "table", "deal_stage_history")?;
    db.execute_batch(include_str!("schema/history.sql"))?;
    if !has(db, "table", "loss_reasons")? {
        db.execute_batch(
            "CREATE TABLE loss_reasons (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE COLLATE NOCASE, position REAL NOT NULL DEFAULT 0,
  hidden INTEGER NOT NULL DEFAULT 0 CHECK(hidden IN (0,1)), created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)",
        )?;
        // Сделка хранит причину текстом, поэтому уже записанные причины становятся строками справочника.
        let used = db
            .prepare(
                "SELECT DISTINCT trim(loss_reason) name FROM deals WHERE trim(loss_reason)<>'' AND trim(loss_reason)<>'Без причины'",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<String>>>()?;
        let mut insert =
            db.prepare("INSERT OR IGNORE INTO loss_reasons (name,position) VALUES (?,?)")?;
        let seed = [
            "Не устроили условия",
            "Дорого",
            "Выбрали других",
            "Долго не отвечает",
        ];
        for (i, name) in seed
            .into_iter()
            .chain(used.iter().map(String::as_str))
            .enumerate()
        {
            insert.execute((truncate(name, 120), i as i64 + 1))?;
        }
    }
    if !column(db, "deals", "created_by")? || !column(db, "deals", "updated_by")? {
        add(db, "deals", &[("created_by", ID), ("updated_by", ID)])?;
        // Авторов старых сделок берём из истории этапов и ленты событий.
        db.execute_batch(
            "UPDATE deals SET created_by=(SELECT h.user_id FROM deal_stage_history h WHERE h.deal_id=deals.id AND h.from_stage_id IS NULL AND h.user_id IS NOT NULL AND EXISTS(SELECT 1 FROM users u WHERE u.id=h.user_id) ORDER BY h.id LIMIT 1) WHERE created_by IS NULL;
             UPDATE deals SET updated_by=(SELECT x.user_id FROM (
                 SELECT a.user_id, a.created_at, a.id FROM activity a WHERE a.deal_id=deals.id AND a.user_id IS NOT NULL
                 UNION ALL SELECT h.user_id, h.created_at, h.id FROM deal_stage_history h WHERE h.deal_id=deals.id AND h.user_id IS NOT NULL
               ) x WHERE EXISTS(SELECT 1 FROM users u WHERE u.id=x.user_id) ORDER BY x.created_at DESC, x.id DESC LIMIT 1) WHERE updated_by IS NULL;
             UPDATE deals SET updated_by=created_by WHERE updated_by IS NULL;",
        )?;
    }
    db.execute_batch(include_str!("schema/authors.sql"))?;
    if fresh {
        // У базы без истории каждая сделка получает одну строку: нынешний этап с даты создания.
        db.execute(
            "INSERT INTO deal_stage_history (deal_id,to_pipeline_id,to_stage_id,to_stage_name,created_at)
             SELECT d.id, s.pipeline_id, s.id, s.name, d.created_at FROM deals d JOIN stages s ON s.id=d.stage_id
             WHERE NOT EXISTS (SELECT 1 FROM deal_stage_history h WHERE h.deal_id=d.id)",
            [],
        )?;
    }
    Ok(())
}

// Всё, что стоит на готовых таблицах и ленте: списки диалогов, рассылки, правила, отмена, переезд.
fn extras(db: &Connection) -> Result<()> {
    first_pipeline(db)?;
    comms::chats(db)?;
    db.execute_batch(include_str!("schema/mailing.sql"))?;
    // Старое правило «задача на этапе» переносим один раз, вместе с созданием таблицы. По пустой таблице судить нельзя:
    // администратор мог удалить все правила, и перезапуск вернул бы их.
    let rules = !has(db, "table", "stage_triggers")?;
    db.execute_batch(include_str!("schema/actions.sql"))?;
    if rules {
        automations(db)?;
    }
    for table in ["contacts", "companies"] {
        let kind = format!("INTEGER REFERENCES {table}(id) ON DELETE SET NULL");
        add(db, table, &[("merged_into", &kind)])?;
    }
    migration(db)?;
    crate::maintenance::start_policy(db)?;
    crate::records::form::create_secret(db)?;
    drop_expired_sessions(db)
}

/// Просроченные сессии не копятся: уборка при запуске и раз в шесть часов.
pub fn drop_expired_sessions(db: &Connection) -> Result<()> {
    db.execute("DELETE FROM sessions WHERE expires_at<=?", [now_ms()])?;
    Ok(())
}

fn first_pipeline(db: &Connection) -> Result<()> {
    if db.prepare("SELECT 1 FROM pipelines")?.exists([])? {
        return Ok(());
    }
    db.execute(
        "INSERT INTO pipelines (name) VALUES ('Воронка — новые лиды')",
        [],
    )?;
    let pipeline = db.last_insert_rowid();
    let mut stage = db.prepare(
        "INSERT INTO stages (pipeline_id,name,color,sort_order,kind) VALUES (?,?,?,?,?)",
    )?;
    for (i, (name, color, kind)) in [
        ("Новый лид", "#f6ef9c", "active"),
        ("Взят в работу", "#f5e768", "active"),
        ("Лид квалифицирован", "#ecd679", "active"),
        ("Встреча назначена", "#bcd3f6", "active"),
        ("Встреча проведена + КП отправлено", "#a8d8e4", "active"),
        ("Переговоры", "#b9d5ef", "active"),
        ("Отправлен счёт", "#cdbfe9", "active"),
        ("Согласование договора", "#b7d9b1", "active"),
        ("Успешно реализовано", "#a9ddb1", "won"),
        ("Закрыто и не реализовано", "#e8b7b7", "lost"),
    ]
    .into_iter()
    .enumerate()
    {
        stage.execute((pipeline, name, color, i as i64, kind))?;
    }
    Ok(())
}

fn automations(db: &Connection) -> Result<()> {
    let rules = db
        .prepare("SELECT stage_id,task_title,due_days FROM stage_automations")?
        .query_map([], |r| {
            let config = json!({
                "title": r.get::<_, String>(1)?,
                "task_type": "Связаться",
                "due_days": r.get::<_, i64>(2)?,
                "due_mode": "days",
                "due_time": "",
                "assignee": "deal_owner",
                "important": false,
            });
            Ok((r.get::<_, i64>(0)?, stringify(&config)))
        })?
        .collect::<Result<Vec<_>>>()?;
    let mut insert = db.prepare(
        "INSERT INTO stage_triggers (stage_id,event,action,config_json) VALUES (?,'enter','task',?)",
    )?;
    for rule in rules {
        insert.execute(rule)?;
    }
    Ok(())
}

fn migration(db: &Connection) -> Result<()> {
    const TABLES: &str = include_str!("schema/migration.sql");
    db.execute_batch(TABLES)?;
    add(db, "migration_jobs", &[("updated_at", "TEXT")])?;
    let sql = source(db, "migration_jobs")?.unwrap_or_default();
    if !sql.contains("'failed_export'") {
        // Список статусов в CHECK меняет только пересборка. У самых старых заданий времени правки нет.
        const FIELDS: &str = "id, owner_id, account_url, account_name, token, status, settings_json, progress_json, report_json, error, created_at, exported_at, finished_at, seen_at";
        db.execute_batch(&format!(
            "ALTER TABLE migration_jobs RENAME TO migration_jobs_old;
             {TABLES}
             INSERT INTO migration_jobs ({FIELDS}, updated_at)
               SELECT {FIELDS}, COALESCE(updated_at, datetime('now')) FROM migration_jobs_old;
             DROP TABLE migration_jobs_old;"
        ))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
