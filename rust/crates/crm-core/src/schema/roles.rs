//! Роли в базе и перенос прежних прав сотрудника (role, *_access, permissions_json) в роль.
use super::{Notes, add, column, iso, mark, setting, source};
use crate::{
    access::{
        Scope,
        catalog::{REPORTS_JOURNAL, RIGHTS, Right, TEMPLATES},
    },
    comms::now_ms,
    response::stringify,
};
use rusqlite::{Connection, OptionalExtension, Result, params};
use serde_json::Value;

// Сотрудники переносятся один раз, пока нет этой отметки. Иначе загрузчик, забывший role_id, получил бы при следующем
// запуске широкий доступ по прежним столбцам.
const MIGRATED: &str = "roles_migrated";
// Журнал действий готовой роли «Менеджер» добавляем один раз: снятое администратором право не возвращается.
const JOURNAL: &str = "manager_journal_granted";
// Прежние столбцы со значениями по умолчанию. Перенос добавляет недостающие, чтобы читать базу любой версии одинаково.
const LEGACY: [(&str, &str); 6] = [
    (
        "role",
        "TEXT NOT NULL DEFAULT 'member' CHECK(role IN ('admin','member'))",
    ),
    (
        "deal_access",
        "TEXT NOT NULL DEFAULT 'all' CHECK(deal_access IN ('all','own'))",
    ),
    (
        "task_access",
        "TEXT NOT NULL DEFAULT 'all' CHECK(task_access IN ('all','own'))",
    ),
    (
        "contact_access",
        "TEXT NOT NULL DEFAULT 'all' CHECK(contact_access IN ('all','own'))",
    ),
    (
        "company_access",
        "TEXT NOT NULL DEFAULT 'all' CHECK(company_access IN ('all','own'))",
    ),
    ("permissions_json", "TEXT NOT NULL DEFAULT '{}'"),
];

pub(super) fn migrate(db: &Connection) -> Result<()> {
    tables(db)?;
    for t in TEMPLATES.iter() {
        if !db
            .prepare_cached("SELECT 1 FROM roles WHERE builtin=?")?
            .exists([&t.builtin])?
        {
            insert(
                db,
                &t.name,
                &t.kind,
                Some(&t.builtin),
                &t.rights,
                t.deal_scope,
                &t.pipeline_scope,
            )?;
        }
    }
    if setting(db, JOURNAL)?.is_none() {
        let manager: Option<(i64, String)> = db
            .prepare("SELECT id,rights_json FROM roles WHERE builtin='manager'")?
            .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some((id, raw)) = manager {
            let rights = codes(&raw);
            if !rights.contains(&REPORTS_JOURNAL) {
                let rights = ordered(|r| r == REPORTS_JOURNAL || rights.contains(&r));
                db.execute(
                    "UPDATE roles SET rights_json=?,updated_at=? WHERE id=?",
                    params![stringify(rights), now_ms(), id],
                )?;
            }
        }
        mark(db, JOURNAL, &iso())?;
    }
    if setting(db, MIGRATED)?.is_some() {
        return Ok(());
    }
    if column(db, "users", "role")? {
        add(db, "users", &LEGACY)?;
        let users = db
            .prepare(
                "SELECT id,role,deal_access,contact_access,company_access,permissions_json
                 FROM users WHERE role_id IS NULL ORDER BY id",
            )?
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    User {
                        role: r.get(1)?,
                        deals: r.get(2)?,
                        contacts: r.get(3)?,
                        companies: r.get(4)?,
                        permissions: r.get(5)?,
                    },
                ))
            })?
            .collect::<Result<Vec<(i64, User)>>>()?;
        for (id, user) in users {
            db.prepare_cached("UPDATE users SET role_id=? WHERE id=?")?
                .execute([role(db, &user)?, id])?;
        }
    }
    mark(db, MIGRATED, &iso())
}

fn tables(db: &Connection) -> Result<()> {
    const ACTIVITY: &str = include_str!("access_activity.sql");
    db.execute_batch(include_str!("roles.sql"))?;
    add(
        db,
        "users",
        &[
            ("role_id", "INTEGER REFERENCES roles(id) ON DELETE RESTRICT"),
            ("disabled_at", "INTEGER"),
            ("access_until", "INTEGER"),
        ],
    )?;
    // Ключ без user_id — общий ключ интеграции, такими были все прежние.
    add(
        db,
        "api_keys",
        &[
            ("user_id", "INTEGER REFERENCES users(id) ON DELETE CASCADE"),
            (
                "kind",
                "TEXT NOT NULL DEFAULT 'integration' CHECK(kind IN ('integration','mcp','personal'))",
            ),
        ],
    )?;
    db.execute_batch(ACTIVITY)?;
    if !source(db, "access_activity")?.is_some_and(|sql| sql.contains("'invite'")) {
        // Журнал до приглашений: вид записи в CHECK меняет только пересборка.
        db.execute_batch(
            &ACTIVITY.replace("EXISTS access_activity", "EXISTS access_activity_new"),
        )?;
        db.execute_batch(
            "INSERT INTO access_activity_new SELECT id,target_type,target_id,target_name,user_id,event,created_at FROM access_activity;
             DROP TABLE access_activity;
             ALTER TABLE access_activity_new RENAME TO access_activity;",
        )?;
    }
    db.execute_batch(include_str!("access.sql"))?;
    // via — источник действия: NULL у интерфейса, 'mcp' или 'api' у личного ключа.
    for table in ["activity", "entity_activity", "access_activity"] {
        add(db, table, &[("via", "TEXT")])?;
    }
    Ok(())
}

fn ordered(has: impl Fn(Right) -> bool) -> Vec<Right> {
    RIGHTS.iter().map(|r| r.code).filter(|&r| has(r)).collect()
}

fn codes(raw: &str) -> Vec<Right> {
    let list: Vec<Value> = serde_json::from_str(raw).unwrap_or_default();
    ordered(|r| list.iter().any(|v| v == r.code()))
}

fn insert(
    db: &Connection,
    name: &str,
    kind: &str,
    builtin: Option<&str>,
    rights: &[Right],
    deals: Scope,
    pipelines: &str,
) -> Result<i64> {
    // Номер больше всех нынешних и всех из журнала: иначе новая роль получила бы номер и историю удалённой.
    db.prepare_cached(
        "INSERT INTO roles (id,name,kind,builtin,rights_json,deal_scope,pipeline_scope,updated_at)
         SELECT 1+max(coalesce((SELECT max(id) FROM roles),0),
           coalesce((SELECT max(target_id) FROM access_activity WHERE target_type='role'),0)),?,?,?,?,?,?,?",
    )?
    .execute(params![
        name,
        kind,
        builtin,
        stringify(rights),
        scope(deals),
        pipelines,
        now_ms()
    ])?;
    Ok(db.last_insert_rowid())
}

fn scope(s: Scope) -> &'static str {
    match s {
        Scope::Own => "own",
        Scope::Group => "group",
        Scope::All => "all",
    }
}

struct User {
    role: String,
    deals: String,
    contacts: String,
    companies: String,
    permissions: String,
}

impl User {
    // oldToRights: у контактов и компаний теперь одно право на двоих, берём меньшее.
    fn rights(&self) -> Vec<Right> {
        let map: Value = serde_json::from_str(&self.permissions).unwrap_or_default();
        let may = |entity: &str, action: &str| map[entity][action] != false;
        let both = |action: &str| may("contact", action) && may("company", action);
        ordered(|r| match r.code() {
            "deals.import" => may("deal", "create"),
            "contacts.import" => both("create"),
            "notes.create" | "files.upload" => may("deal", "edit"),
            "section.base" => self.contacts == "all" && self.companies == "all",
            "reports.compare" => self.deals != "own",
            code => match code.split_once('.') {
                Some(("deals", action)) => may("deal", action),
                Some(("tasks", action)) => may("task", action),
                Some(("contacts", action)) => both(action),
                Some(("see" | "section" | "reports", _)) => true,
                _ => false,
            },
        })
    }
}

fn role(db: &Connection, user: &User) -> Result<i64> {
    if user.role == "admin" {
        return db.query_row("SELECT id FROM roles WHERE kind='owner'", [], |r| r.get(0));
    }
    let rights = user.rights();
    let deals = if user.deals == "own" {
        Scope::Own
    } else {
        Scope::All
    };
    let own = db
        .prepare_cached(
            "SELECT id,rights_json FROM roles WHERE kind='staff' AND builtin IS NULL
             AND deal_scope=? AND pipeline_scope='all'",
        )?
        .query_map([scope(deals)], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<(i64, String)>>>()?;
    if let Some((id, _)) = own.iter().find(|(_, raw)| codes(raw) == rights) {
        return Ok(*id);
    }
    let mut taken = db.prepare_cached("SELECT 1 FROM roles WHERE name=?")?;
    let mut name = "Сотрудник".to_owned();
    let mut n = 1;
    while taken.exists([&name])? {
        n += 1;
        name = format!("Сотрудник {n}");
    }
    insert(db, &name, "staff", None, &rights, deals, "all")
}

// Прежние столбцы удаляем, когда роль есть у всех: права сотрудника без роли ещё могут понадобиться. Уборка
// необязательная: из-за чужого индекса или представления на старом столбце CRM не должна отказаться стартовать.
pub(super) fn drop_legacy(db: &Connection) -> Result<Notes> {
    let mut present = Vec::new();
    for (name, _) in LEGACY {
        if column(db, "users", name)? {
            present.push(name);
        }
    }
    if present.is_empty() {
        return Ok(Notes::new());
    }
    let bare: i64 = db.query_row(
        "SELECT COUNT(*) FROM users WHERE role_id IS NULL",
        [],
        |r| r.get(0),
    )?;
    if bare > 0 {
        return Ok(vec![format!(
            "прежние столбцы прав не удалены: у сотрудников нет роли ({bare})"
        )]);
    }
    db.execute_batch("SAVEPOINT legacy")?;
    let dropped = present
        .iter()
        .try_for_each(|c| db.execute_batch(&format!("ALTER TABLE users DROP COLUMN {c}")));
    if dropped.is_err() {
        db.execute_batch("ROLLBACK TO legacy")?;
    }
    db.execute_batch("RELEASE legacy")?;
    Ok(dropped
        .err()
        .map(|e| format!("прежние столбцы прав не удалены: {e}"))
        .into_iter()
        .collect())
}
