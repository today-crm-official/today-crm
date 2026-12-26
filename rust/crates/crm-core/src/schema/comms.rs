//! Подключения, лента переписки, ключи разговоров и список «Диалогов».
use super::{LIST, add, column, has, mark, setting, source, step};
use crate::auth::manage::{hex, random};
use rusqlite::{Connection, Result};

const FEED: &str = "deal_communications";

pub(super) fn tables(db: &Connection) -> Result<()> {
    add(
        db,
        FEED,
        &[
            ("attachments_json", LIST),
            (
                "important",
                "INTEGER NOT NULL DEFAULT 0 CHECK(important IN (0,1))",
            ),
        ],
    )?;
    links(db)?;
    db.execute_batch(include_str!("chat_rooms.sql"))?;
    if !column(db, FEED, "inbox_lead_id")? {
        rebuild(db, false)?;
    }
    add(db, FEED, &[("conv_key", "TEXT")])?;
    db.execute_batch(include_str!("communication_indexes.sql"))?;
    add(
        db,
        FEED,
        &[
            ("external_files_json", LIST),
            ("error_text", "TEXT"),
            ("thread_key", "TEXT"),
            ("meta_json", "TEXT"),
        ],
    )?;
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_deal_communications_thread ON deal_communications(integration_id, thread_key)
           WHERE thread_key IS NOT NULL",
    )?;
    if !column(db, FEED, "chat_id")? {
        rebuild(db, true)?;
    }
    add(
        db,
        "inbox_leads",
        &[
            ("peer_key", "TEXT"),
            (
                "contact_id",
                "INTEGER REFERENCES contacts(id) ON DELETE SET NULL",
            ),
        ],
    )?;
    // Повторный звонок ложится в ту же неразобранную заявку, её ищут по peer_key.
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_communications_chat ON deal_communications(chat_id,id) WHERE chat_id IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_inbox_peer_pending ON inbox_leads(peer_key) WHERE status='pending';
         CREATE INDEX IF NOT EXISTS idx_inbox_contact ON inbox_leads(contact_id);",
    )
}

fn links(db: &Connection) -> Result<()> {
    const TABLES: &str = include_str!("links.sql");
    if source(db, "integration_links")?.is_some_and(|sql| !sql.contains("'mail'")) {
        // Подключения до почты: вид в CHECK меняет только пересборка. Номера строк прежние.
        const FIELDS: &str = "id,name,kind,channels_json,pipeline_id,missed_task,webhook_endpoint_id,api_key_id,active,created_at";
        let (table, _) = TABLES
            .split_once(";\n")
            .expect("links.sql начинается с таблицы подключений");
        let own = objects(
            db,
            "tbl_name='integration_links' AND type IN ('index','trigger')",
        )?;
        db.execute_batch(
            &table.replace("EXISTS integration_links", "EXISTS integration_links_new"),
        )?;
        db.execute_batch(&format!(
            "INSERT INTO integration_links_new ({FIELDS}) SELECT {FIELDS} FROM integration_links;
             DROP TABLE integration_links;
             ALTER TABLE integration_links_new RENAME TO integration_links;"
        ))?;
        for o in own {
            db.execute_batch(&o.sql)?;
        }
    }
    db.execute_batch(TABLES)?;
    add(
        db,
        "integration_links",
        &[("daily_limit", "INTEGER CHECK(daily_limit>0)")],
    )?;
    if !has(db, "index", "idx_integration_links_key")? {
        // По ключу мостик находит одно подключение. У лишних строк с тем же ключом ключ снимаем, иначе индекс не создать.
        db.execute_batch(
            "UPDATE integration_links SET api_key_id=NULL WHERE api_key_id IS NOT NULL
               AND id NOT IN (SELECT MIN(id) FROM integration_links WHERE api_key_id IS NOT NULL GROUP BY api_key_id);
             CREATE UNIQUE INDEX idx_integration_links_key ON integration_links(api_key_id) WHERE api_key_id IS NOT NULL;",
        )?;
    }
    Ok(())
}

struct Object {
    kind: String,
    name: String,
    sql: String,
}

fn objects(db: &Connection, which: &str) -> Result<Vec<Object>> {
    db.prepare(&format!(
        "SELECT type,name,sql FROM sqlite_master WHERE sql IS NOT NULL AND {which}"
    ))?
    .query_map([], |r| {
        Ok(Object {
            kind: r.get(0)?,
            name: r.get(1)?,
            sql: r.get(2)?,
        })
    })?
    .collect()
}

// Лента под нынешние правила места строки. Индексы и триггеры ленты уходят вместе со старой таблицей, триггеры и
// представления, которые её читают, мешают переименованию: текст тех и других берём из базы и возвращаем после.
// keep — в ленте уже есть заявки, переносим все столбцы. Иначе это записи, сделанные руками: они считаются прочитанными.
fn rebuild(db: &Connection, keep: bool) -> Result<()> {
    let mut own = objects(
        db,
        "tbl_name='deal_communications' AND type IN ('index','trigger')",
    )?;
    let readers = objects(
        db,
        "type IN ('trigger','view') AND tbl_name<>'deal_communications' AND sql LIKE '%deal_communications%'",
    )?;
    for o in &readers {
        db.execute_batch(&format!("DROP {} \"{}\"", o.kind, o.name))?;
    }
    db.execute_batch(include_str!("communications.sql"))?;
    if keep {
        let columns: String = db.query_row(
            r#"SELECT group_concat('"' || replace(name,'"','""') || '"') FROM pragma_table_info('deal_communications')"#,
            [],
            |r| r.get(0),
        )?;
        db.execute_batch(&format!(
            "INSERT INTO deal_communications_new ({columns}) SELECT {columns} FROM deal_communications;
             DROP INDEX IF EXISTS idx_comms_chats_leads;"
        ))?;
    } else {
        db.execute_batch(
            "INSERT INTO deal_communications_new (id,deal_id,user_id,kind,direction,subject,body,created_at,attachments_json,important,source,seen_at)
             SELECT id,deal_id,user_id,kind,direction,subject,body,created_at,attachments_json,important,'manual',created_at FROM deal_communications",
        )?;
    }
    db.execute_batch(
        "DROP TABLE deal_communications;
         ALTER TABLE deal_communications_new RENAME TO deal_communications;",
    )?;
    if keep {
        // Триггеры списка диалогов до chat_id считают место строки по-старому, их заново создаёт chats.
        own.retain(|o| !o.name.starts_with("comms_chats_"));
    }
    for o in own.iter().chain(&readers) {
        db.execute_batch(&o.sql)?;
    }
    Ok(())
}

// Секреты и ключи разговоров старых сообщений. Сообщений могут быть миллионы, поэтому идём пачками: прерванный запуск
// продолжит со строк без ключа, отметка ставится в конце.
pub(super) fn keys(db: &Connection) -> Result<()> {
    const FILLED: &str = "comms_conv_key_filled";
    step(db, |db| {
        for key in ["comms_thread_secret", "comms_cursor_secret"] {
            if setting(db, key)?.is_none() {
                mark(db, key, &hex(&random::<32>()?))?;
            }
        }
        Ok(())
    })?;
    if setting(db, FILLED)?.as_deref() == Some("1") {
        return Ok(());
    }
    let mut after = 0;
    loop {
        let last = step(db, |db| {
            let rows = db
                .prepare_cached(
                    "SELECT id,integration_id,channel,peer FROM deal_communications
                     WHERE id>? AND conv_key IS NULL AND integration_id IS NOT NULL AND channel IS NOT NULL
                       AND peer IS NOT NULL AND peer<>'' ORDER BY id LIMIT 5000",
                )?
                .query_map([after], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<Result<Vec<(i64, i64, String, String)>>>()?;
            let mut save =
                db.prepare_cached("UPDATE deal_communications SET conv_key=? WHERE id=?")?;
            for (id, link, channel, peer) in &rows {
                save.execute((
                    crate::comms::thread_key(db, *link, Some(channel), peer)?,
                    id,
                ))?;
            }
            Ok(rows.last().map(|r| r.0))
        })?;
        match last {
            Some(id) => after = id,
            None => break,
        }
    }
    step(db, |db| {
        db.execute(
            "INSERT OR REPLACE INTO app_settings (key,value) VALUES (?,'1')",
            [FILLED],
        )
    })?;
    Ok(())
}

pub(super) fn chats(db: &Connection) -> Result<()> {
    let mut fill = !has(db, "table", "comms_chats")?;
    if !fill && !column(db, "comms_chats", "owner_id")? {
        // Список без ответственного собираем заново: это производные данные, первичные — лента.
        for name in super::trigger_names(db, "comms_chats_*")? {
            db.execute_batch(&format!("DROP TRIGGER {name}"))?;
        }
        db.execute_batch("DROP TABLE comms_chats")?;
        fill = true;
    }
    db.execute_batch(include_str!("chats.sql"))?;
    if fill {
        db.execute_batch(include_str!("chats_fill.sql"))?;
    }
    if !has(db, "table", "chat_leads_fts")? {
        db.execute_batch(include_str!("chat_leads.sql"))?;
    }
    Ok(())
}
