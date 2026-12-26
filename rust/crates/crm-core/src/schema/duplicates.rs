//! Ключи дублей и триггеры, которые не дают завести второго такого же контакта или компанию.
use super::{add, trigger_names};
use rusqlite::{Connection, OptionalExtension, Result};

// Номер правил, общий с Node. Поднять при любой правке ключей (sql/duplicates.rs) или триггеров (duplicates.sql).
const RULES: i64 = 3;
// Триггеры ИНН базы от Node забывают ключ второго поля. Номер правил у них тот же, чтобы возврат на прежний выпуск
// не пересчитывал ключи, поэтому узнаём их по тексту.
const NODE_INN: &str = "SELECT EXISTS (SELECT 1 FROM sqlite_master
    WHERE type='trigger' AND name='dup_inn_keys_update' AND sql NOT LIKE '%SELECT DISTINCT%')";

pub(super) fn guard(db: &Connection) -> Result<()> {
    for table in ["contacts", "companies"] {
        add(
            db,
            table,
            &[(
                "duplicate_ok",
                "INTEGER NOT NULL DEFAULT 0 CHECK(duplicate_ok IN (0,1))",
            )],
        )?;
    }
    db.execute_batch("CREATE TABLE IF NOT EXISTS dup_guard_version (version INTEGER NOT NULL)")?;
    let version: Option<i64> = db
        .query_row("SELECT version FROM dup_guard_version", [], |r| r.get(0))
        .optional()?;
    let stale = version != Some(RULES) || db.query_row(NODE_INN, [], |r| r.get(0))?;
    if stale {
        for name in trigger_names(db, "dup_*")? {
            db.execute_batch(&format!("DROP TRIGGER {name}"))?;
        }
    }
    db.execute_batch(include_str!("duplicates.sql"))?;
    if stale {
        db.execute("DELETE FROM entity_keys", [])?;
        fill(db)?;
        db.execute("DELETE FROM dup_guard_version", [])?;
        db.execute(
            "INSERT INTO dup_guard_version (version) VALUES (?)",
            [RULES],
        )?;
    }
    Ok(())
}

// Ключи всех живых записей. Всё считает сама SQLite, строка за строкой: памяти нужно столько же, сколько на одну запись.
// Накопленные дубли остаются, их склеивают отдельно.
fn fill(db: &Connection) -> Result<()> {
    db.execute_batch(
        "INSERT INTO entity_keys (kind,key,entity_id,company_id,person)
           SELECT 'contact', j.value, c.id, c.company_id, dup_person(c.name) FROM contacts c
           CROSS JOIN json_each(dup_keys('contact', c.phone, c.work_phone, c.email || ',' || c.email2 || ',' || c.email3, NULL)) j
           WHERE c.deleted_at IS NULL;
         INSERT INTO entity_keys (kind,key,entity_id,company_id,person)
           SELECT 'company', j.value, c.id, NULL, '' FROM companies c
           CROSS JOIN json_each(dup_keys('company', c.phone, NULL, c.email || ',' || c.email2 || ',' || c.email3, c.website)) j
           WHERE c.deleted_at IS NULL;
         INSERT INTO entity_keys (kind,key,entity_id,company_id,person)
           SELECT 'company', 'name:' || dup_company(name), id, NULL, '' FROM companies
           WHERE deleted_at IS NULL AND dup_company(name)<>'';",
    )?;
    for kind in ["contact", "company"] {
        crate::shared::rebuild_inn_keys(db, kind)?;
    }
    Ok(())
}
