use rusqlite::{Connection, OptionalExtension, Result, Row};
use serde::Serialize;
use serde_json::Value;
use std::sync::LazyLock;

#[derive(Debug, Serialize)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub rights: Vec<String>,
    pub role_id: i64,
    pub role_name: String,
    pub role_kind: String,
    pub deal_scope: String,
    pub pipeline_scope: String,
    pub pipeline_ids: Option<Vec<i64>>,
    pub group_id: Option<i64>,
    pub access_until: Option<i64>,
    pub lang: String,
    pub theme: String,
    pub skin: String,
    pub ping_days: i64,
}

// Порядок прав в req.user задаёт каталог, а не порядок кодов в базе.
// Каталог один и тот же у сервера и у окна роли: tests/access-catalog.test.js.
fn rights(kind: &str, raw: &str) -> Vec<String> {
    static CATALOG: LazyLock<Vec<(String, bool)>> =
        LazyLock::new(|| serde_json::from_str(include_str!("../../fixtures/rights.json")).unwrap());
    let list = serde_json::from_str::<Vec<Value>>(raw).unwrap_or_default();
    CATALOG
        .iter()
        .filter(|(code, guest)| {
            kind == "owner"
                || ((kind != "guest" || *guest) && list.iter().any(|value| value == code))
        })
        .map(|(code, _)| code.clone())
        .collect()
}

fn user(db: &Connection, row: &Row<'_>) -> Result<User> {
    let id = row.get("id")?;
    let role_kind: String = row.get("kind")?;
    let owner = role_kind == "owner";
    let guest = role_kind == "guest";
    let scope: String = row.get("deal_scope")?;
    let deal_scope = if owner || guest {
        "all".into()
    } else if matches!(scope.as_str(), "all" | "group") {
        scope
    } else {
        "own".into()
    };
    let all = owner || (!guest && row.get::<_, String>("pipeline_scope")? == "all");
    let pipeline_ids = if all {
        None
    } else {
        Some(
            db.prepare_cached(
                "SELECT pipeline_id FROM user_pipelines WHERE user_id=? ORDER BY pipeline_id",
            )?
            .query_map([id], |r| r.get(0))?
            .collect::<Result<_>>()?,
        )
    };
    Ok(User {
        id,
        name: row.get("name")?,
        email: row.get("email")?,
        rights: rights(&role_kind, &row.get::<_, String>("rights_json")?),
        role_id: row.get("role_id")?,
        role_name: row.get("role_name")?,
        role_kind,
        deal_scope,
        pipeline_scope: if all { "all" } else { "assigned" }.into(),
        pipeline_ids,
        group_id: row.get("group_id")?,
        access_until: row.get("access_until")?,
        lang: row.get("lang")?,
        theme: row.get("theme")?,
        skin: row.get("skin")?,
        ping_days: row.get("ping_days")?,
    })
}

pub(super) enum Credential<'a> {
    Session(&'a str),
    Employee(i64),
}

pub(super) fn read(db: &Connection, who: Credential<'_>, ms: i64) -> Result<Option<User>> {
    const SELECT: &str = "SELECT u.id,u.name,u.email,u.group_id,u.lang,u.theme,u.skin,u.ping_days,
        u.access_until,u.role_id,r.name role_name,r.kind,r.rights_json,r.deal_scope,r.pipeline_scope
        FROM users u JOIN roles r ON r.id=u.role_id ";
    const ACTIVE: &str =
        " AND u.disabled_at IS NULL AND (u.access_until IS NULL OR u.access_until>?)";
    // Срок сессии задан в миллисекундах, срок доступа — в секундах. Сравнения строгие.
    match who {
        Credential::Session(hash) => {
            let from_session =
                "JOIN sessions s ON u.id=s.user_id WHERE s.token_hash=? AND s.expires_at>?";
            db.prepare_cached(&format!("{SELECT}{from_session}{ACTIVE}"))?
                .query_row((hash, ms, ms / 1000), |row| user(db, row))
                .optional()
        }
        Credential::Employee(id) => db
            .prepare_cached(&format!("{SELECT} WHERE u.id=? {ACTIVE}"))?
            .query_row((id, ms / 1000), |row| user(db, row))
            .optional(),
    }
}
