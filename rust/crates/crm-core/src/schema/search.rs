//! Строки поиска, триграммы и отметки «пересчитать». Сами строки собирает sql/search/index.rs.
use super::{source, trigger};
use crate::sql::search::TYPES;
use rusqlite::{Connection, OptionalExtension, Result};

// Номер устройства индекса, его же проверяет db.rs. При смене весь индекс строится заново.
const VERSION: &str = "9";
// Записи, у которых есть свои отметки. Остальные типы (данные, имя) пересчитываются вместе со своей записью.
const MARKED: [(&str, &str); 9] = [
    ("contact", "contacts"),
    ("company", "companies"),
    ("deal", "deals"),
    ("deal_text", "deals"),
    ("contact_notes", "contacts"),
    ("company_notes", "companies"),
    ("note", "notes"),
    ("communication", "deal_communications"),
    ("task", "tasks"),
];

pub(super) fn index(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("search.sql"))?;
    let version: Option<String> = db
        .query_row(
            "SELECT value FROM search_meta WHERE key='version'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if version.as_deref() != Some(VERSION) {
        // Триггеры снимаем до очистки: иначе триграммы удалялись бы по одной строке, на большой базе — больше миллиона раз.
        // Собирает их заново grams, когда все строки уже пересчитаны.
        drop_grams(db)?;
        db.execute("DELETE FROM search_index", [])?;
        for (kind, table) in MARKED {
            db.execute(
                &format!("INSERT OR IGNORE INTO search_dirty (entity_type,entity_id) SELECT '{kind}',id FROM {table}"),
                [],
            )?;
        }
        db.execute(
            "INSERT OR REPLACE INTO search_meta (key,value) VALUES ('version',?)",
            [VERSION],
        )?;
    }
    marks(db)
}

fn drop_grams(db: &Connection) -> Result<()> {
    db.execute_batch(
        "DROP TRIGGER IF EXISTS trg_search_fts_insert;
         DROP TRIGGER IF EXISTS trg_search_fts_update;
         DROP TRIGGER IF EXISTS trg_search_fts_delete;
         DROP TABLE IF EXISTS search_fts;",
    )
}

/// Триграммы и их триггеры. Вызывается после пересчёта отмеченных строк: одна вставка всех строк
/// втрое быстрее, чем триггер на каждую. Нет триггеров — значит, прошлый запуск сюда не дошёл, и триграммы собираем с нуля.
pub(super) fn grams(db: &Connection) -> Result<()> {
    let grams = gram_triggers();
    // Текст сверяем дословно: триггеры с прежним набором типов писали бы строки под чужими номерами.
    let mut current = true;
    for (name, sql) in &grams {
        current &= source(db, name)?.as_ref() == Some(sql);
    }
    if !current {
        drop_grams(db)?;
        db.execute_batch(&format!(
            "CREATE VIRTUAL TABLE search_fts USING fts5(text, tokenize='trigram case_sensitive 1', content='', contentless_delete=1);
             INSERT INTO search_fts (rowid,text) SELECT {}, text FROM search_index;",
            rowid("search_index")
        ))?;
        for (_, sql) in &grams {
            db.execute_batch(sql)?;
        }
    }
    Ok(())
}

// Номер строки в search_fts: номер записи * 16 + код типа.
fn rowid(row: &str) -> String {
    let codes: Vec<_> = TYPES
        .iter()
        .enumerate()
        .map(|(code, kind)| format!("WHEN '{kind}' THEN {code}"))
        .collect();
    format!(
        "{row}.entity_id*16 + CASE {row}.entity_type {} END",
        codes.join(" ")
    )
}

// INSERT OR REPLACE не вызывает триггер удаления заменённой строки, поэтому вставка сама убирает прежние триграммы.
fn gram_triggers() -> [(&'static str, String); 3] {
    let (old, new) = (rowid("OLD"), rowid("NEW"));
    let put = format!(
        "DELETE FROM search_fts WHERE rowid={new}; INSERT INTO search_fts (rowid,text) VALUES ({new}, NEW.text);"
    );
    let make = |name, event: &str, body: String| {
        (
            name,
            format!("CREATE TRIGGER {name} AFTER {event} ON search_index BEGIN {body} END"),
        )
    };
    [
        make("trg_search_fts_insert", "INSERT", put.clone()),
        make(
            "trg_search_fts_update",
            "UPDATE",
            format!("DELETE FROM search_fts WHERE rowid={old}; {put}"),
        ),
        make(
            "trg_search_fts_delete",
            "DELETE",
            format!("DELETE FROM search_fts WHERE rowid={old};"),
        ),
    ]
}

// Отметку ставит чистый SQL, она срабатывает и у скриптов в обход сервера. «Уже отмечено» проверяем сами: политика
// конфликта внешнего запроса (OR REPLACE) перебивает политику внутри триггера.
fn marks(db: &Connection) -> Result<()> {
    const EVENTS: [(&str, &str); 3] = [("insert", "NEW"), ("update", "NEW"), ("delete", "OLD")];
    for (kind, table) in MARKED {
        for (event, row) in EVENTS {
            trigger(
                db,
                &format!("trg_search_{kind}_{event}"),
                &format!(
                    "AFTER {} ON {table} BEGIN INSERT INTO search_dirty (entity_type,entity_id) SELECT '{kind}',{row}.id WHERE NOT EXISTS (SELECT 1 FROM search_dirty WHERE entity_type='{kind}' AND entity_id={row}.id); END",
                    event.to_uppercase()
                ),
            )?;
        }
    }
    for (event, row) in EVENTS {
        trigger(
            db,
            &format!("trg_search_custom_{event}"),
            &format!(
                "AFTER {} ON custom_field_values BEGIN INSERT INTO search_dirty (entity_type,entity_id) SELECT f.entity_type,{row}.entity_id FROM custom_fields f WHERE f.id={row}.field_id
  AND NOT EXISTS (SELECT 1 FROM search_dirty WHERE entity_type=f.entity_type AND entity_id={row}.entity_id); END",
                event.to_uppercase()
            ),
        )?;
    }
    // Поле переименовали в «Telegram» или обратно: его значения переходят между строкой записи и строкой данных.
    trigger(
        db,
        "trg_search_custom_rename",
        "AFTER UPDATE OF name ON custom_fields WHEN NEW.name IS NOT OLD.name AND NEW.entity_type IN ('contact','company') BEGIN INSERT INTO search_dirty (entity_type,entity_id) SELECT NEW.entity_type,v.entity_id FROM custom_field_values v WHERE v.field_id=NEW.id
  AND NOT EXISTS (SELECT 1 FROM search_dirty WHERE entity_type=NEW.entity_type AND entity_id=v.entity_id); END",
    )
}
