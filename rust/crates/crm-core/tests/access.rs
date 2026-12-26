//! Один набор ожиданий для действующего сервера и для автономной сборки без Node.
use crm_core::{
    access::{present::Kind, *},
    auth::{Route, authenticate},
    sql,
};
use http::{HeaderMap, header};
use rusqlite::{Connection, OpenFlags, Result, params_from_iter};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Actor {
    name: String,
    id: i64,
    status: u16,
    rights: Option<Vec<String>>,
    grant: Option<Value>,
    copy: Option<Value>,
    people: Option<Value>,
    #[serde(rename = "roleDecisions")]
    role_decisions: Option<Value>,
    guests: Option<Vec<i64>>,
    bounds: Option<Value>,
    cases: Vec<(Record, i64, Action, u16, Option<i64>)>,
    lists: BTreeMap<String, (u16, Vec<Value>)>,
    reports: Vec<(Option<String>, u16)>,
    pages: Vec<(usize, usize)>,
    present: Vec<(Kind, usize, usize)>,
}
fn header(name: &str) -> (&'static str, String) {
    match name {
        "personal" | "mcp" => ("Authorization", format!("Bearer tcrm_{name:0<43}")),
        _ => ("Cookie", format!("today_session=test-{name}")),
    }
}
fn frozen(data: &Value, actors: &[Actor]) -> Result<Connection> {
    let db = Connection::open_in_memory()?;
    let schema: BTreeMap<String, String> =
        serde_json::from_str(include_str!("../fixtures/schema.json")).unwrap();
    for (table, cols) in schema {
        if data.get(&table).is_none() && !matches!(table.as_str(), "sessions" | "api_keys") {
            continue;
        }
        db.execute_batch(&format!("CREATE TABLE {table} ({cols})"))?;
        for row in data[&table].as_array().into_iter().flatten() {
            let row = row.as_object().unwrap();
            let keys = row.keys().cloned().collect::<Vec<_>>().join(",");
            let placeholders = vec!["?"; row.len()].join(",");
            let params = row.values().map(|v| match v {
                Value::String(s) => rusqlite::types::Value::Text(s.clone()),
                Value::Null => rusqlite::types::Value::Null,
                _ => rusqlite::types::Value::Integer(v.as_i64().unwrap()),
            });
            db.prepare_cached(&format!(
                "INSERT INTO {table}({keys}) VALUES({placeholders})"
            ))?
            .execute(params_from_iter(params))?;
        }
    }
    db.execute_batch(
        "CREATE INDEX idx_deals_contact_live ON deals(contact_id) WHERE deleted_at IS NULL;
        CREATE INDEX idx_deals_company_live ON deals(company_id) WHERE deleted_at IS NULL;
        CREATE INDEX idx_deal_contacts_contact ON deal_contacts(contact_id);",
    )?;
    for a in actors {
        let (key, value) = header(&a.name);
        let token = value
            .split_once(if key == "Cookie" { '=' } else { ' ' })
            .unwrap()
            .1;
        let hash = format!("{:x}", Sha256::digest(token));
        if key == "Cookie" {
            db.execute(
                "INSERT INTO sessions(user_id,token_hash,expires_at) VALUES(?,?,4102444800000)",
                (a.id, hash),
            )?;
        } else {
            db.execute(
                "INSERT INTO api_keys(id,user_id,token_hash,kind,scopes_json) VALUES(?,?,?,?,'[]')",
                (a.id, a.id, hash, &a.name),
            )?;
        }
    }
    db.execute_batch("PRAGMA query_only=ON")?;
    Ok(db)
}

const JOURNAL:&str="(SELECT 'a'||id key,'deal' entity_type,deal_id entity_id,user_id FROM activity
    UNION ALL SELECT 'e'||id,entity_type,entity_id,user_id FROM entity_activity
    UNION ALL SELECT 'c'||id,'deal',deal_id,user_id FROM deal_communications WHERE deal_id IS NOT NULL
    UNION ALL SELECT 'x'||id,target_type,target_id,user_id FROM access_activity) j";
fn ids(db: &Connection, p: &Policy<'_>, kind: &str) -> Result<(u16, Vec<Value>)> {
    let query = if kind == "journal" {
        if !p.may_read_journal() {
            return Ok((403, vec![]));
        }
        format!("SELECT key FROM {JOURNAL} WHERE {}", p.journal_sql())
    } else {
        let k: Record = serde_json::from_value(json!(kind)).unwrap();
        if !p.may_list(k) {
            return Ok((403, vec![]));
        }
        let live = if matches!(
            k,
            Record::Deal | Record::Company | Record::Contact | Record::Task
        ) {
            " AND x.deleted_at IS NULL"
        } else {
            ""
        };
        format!(
            "SELECT x.id FROM {} x WHERE {}{live}",
            k.table(),
            p.list_sql(k, "x")
        )
    };
    let mut stmt = db.prepare_cached(&query)?;
    p.bind(&mut stmt)?;
    let mut ids = stmt
        .raw_query()
        .mapped(|r| {
            if kind == "journal" {
                r.get::<_, String>(0).map(Value::from)
            } else {
                r.get::<_, i64>(0).map(Value::from)
            }
        })
        .collect::<Result<Vec<_>>>()?;
    ids.sort_by_key(Value::to_string);
    Ok((200, ids))
}

#[test]
fn compare_access() -> Result<()> {
    let path = std::env::var("CRM_COMPARE_PATH")
        .map(|db| format!("{db}.jsonl"))
        .unwrap_or_else(|_| {
            concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/access.jsonl").to_owned()
        });
    let raw = std::fs::read_to_string(path).unwrap();
    let mut lines = raw.lines();
    let header_data: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    let data = &header_data["data"];
    let opt = &header_data["options"];
    let actors: Vec<Actor> = serde_json::from_str(lines.next().unwrap()).unwrap();
    let rows: Vec<Value> = lines.map(|s| serde_json::from_str(s).unwrap()).collect();
    let db = if let Some(path) = std::env::var_os("CRM_COMPARE_PATH") {
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?
    } else {
        frozen(data, &actors)?
    };
    sql::register(&db, sql::Mode::Main)?;
    let db = &db.unchecked_transaction()?;
    let creds: Value =
        serde_json::from_str(&std::env::var("CRM_COMPARE_HEADERS").unwrap_or_else(|_| "{}".into()))
            .unwrap();
    let mut counts = BTreeMap::<String, usize>::new();
    let mut diffs = vec![];
    for a in &actors {
        let name = &a.name;
        let mut h = HeaderMap::new();
        let (key, value) = header(name);
        let value = creds[name][key].as_str().unwrap_or(&value);
        h.insert(
            header::HeaderName::from_bytes(key.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
        let auth = authenticate(db, &h, "/api/me", "127.0.0.1", Route::SignedIn)?;
        let status = auth.outcome.as_ref().map_or_else(|e| e.status, |_| 200);
        assert_eq!(a.status, status, "{name}");
        let policy = auth
            .outcome
            .as_ref()
            .ok()
            .map(|actor| Policy::load(db, actor))
            .transpose()?
            .flatten();
        if let Some(p) = &policy {
            assert_eq!(
                a.rights.as_ref().unwrap(),
                &p.role()
                    .rights()
                    .iter()
                    .map(|r| r.code())
                    .collect::<Vec<_>>(),
                "{name}"
            );
            assert_eq!(p.import_grant()?, a.grant, "{name}");
            for (i, row) in data["roles"].as_array().unwrap().iter().enumerate() {
                let role = Role::from_row(
                    row["id"].as_i64().unwrap(),
                    row["kind"].as_str().unwrap(),
                    row["rights_json"].as_str().unwrap(),
                    row["deal_scope"].as_str().unwrap(),
                    row["pipeline_scope"].as_str().unwrap(),
                );
                assert_eq!(
                    json!([
                        p.may_change_role(&role),
                        p.may_assign_role(&role),
                        p.may_move_role_holders(role.id)?,
                        role.assignable()
                    ]),
                    a.role_decisions.as_ref().unwrap()[i],
                    "{name} role {}",
                    role.id
                );
            }
            if p.role().guest() {
                let mut stmt = db.prepare(&format!(
                    "SELECT id FROM users WHERE id IN ({}) ORDER BY id",
                    p.guest_users_sql()
                ))?;
                p.bind(&mut stmt)?;
                let shown = stmt
                    .raw_query()
                    .mapped(|r| r.get(0))
                    .collect::<Result<Vec<i64>>>()?;
                assert_eq!(Some(shown), a.guests, "{name}");
            }
            let users = data["users"].as_array().unwrap();
            let sources = std::iter::once(None)
                .chain(opt["owners"].as_array().unwrap().iter().map(Value::as_i64))
                .collect::<Vec<_>>();
            assert_eq!(Some(p.copy_grant(None, &sources, "")?), a.copy, "{name}");
            for (i, u) in users.iter().enumerate() {
                let id = u["id"].as_i64().unwrap();
                assert_eq!(
                    json!([
                        p.may_assign_owner(id)?,
                        p.may_assign_task(id)?,
                        p.may_own_entity(id)?,
                        p.may_view_person(id),
                        p.may_manage_user(id)?
                    ]),
                    a.people.as_ref().unwrap()[i],
                    "{name} user {id}"
                );
            }
            let pipes = data["pipelines"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v["id"].as_i64().unwrap())
                .collect::<Vec<_>>();
            let bounds = std::iter::once(pipes.clone())
                .chain(pipes.iter().map(|&id| vec![id]))
                .map(|ids| p.report_bounds(&ids, &[opt["other"].as_i64().unwrap(), 9999]))
                .collect::<Result<Vec<_>>>()?;
            assert_eq!(json!(bounds), *a.bounds.as_ref().unwrap(), "{name}");
            for &(input, expected) in &a.pages {
                *counts.entry("page/Activity".to_owned()).or_default() += 1;
                let actual = p.present_page(Kind::Activity, rows[input].clone())?;
                if actual != rows[expected] {
                    diffs.push(format!("{name} page {input} expected {expected}: {actual}"))
                }
            }
            for &(k, input, expected) in &a.present {
                *counts.entry(format!("present/{k:?}")).or_default() += 1;
                let actual = p.present(k, rows[input].clone())?;
                if actual != rows[expected] {
                    diffs.push(format!(
                        "{name} {k:?} row {input} expected {expected}: {actual}"
                    ))
                }
            }
        }
        for (tab, expected) in &a.reports {
            *counts
                .entry(format!("Report/{}", tab.as_deref().unwrap_or("all")))
                .or_default() += 1;
            let actual = policy.as_ref().map_or(status, |p| {
                if p.report_tab_allowed(tab.as_deref()) {
                    200
                } else {
                    403
                }
            });
            if actual != *expected {
                diffs.push(format!("{name} tab {tab:?} Node {expected} Rust {actual}"))
            }
        }
        for &(kind, id, action, expected, deal) in &a.cases {
            *counts.entry(format!("{kind:?}/{action:?}")).or_default() += 1;
            let actual = if let Some(p) = &policy {
                let decision = if let Some(parent) = deal {
                    p.edit_child(kind, parent, id)?
                } else {
                    p.decide(kind, id, action)?
                };
                match decision {
                    Decision::Allowed
                        if matches!(action, Action::AddChecklist | Action::AddNote) =>
                    {
                        201
                    }
                    Decision::Allowed => 200,
                    Decision::NotVisible => 404,
                    Decision::Forbidden => 403,
                }
            } else {
                status
            };
            if actual != expected {
                diffs.push(format!(
                    "{name} {kind:?} {id} {action:?} Node {expected} Rust {actual}"
                ))
            }
        }
        for (kind, expected) in &a.lists {
            *counts.entry(format!("list/{kind}")).or_default() += 1;
            let actual = if let Some(p) = &policy {
                ids(db, p, kind)?
            } else {
                (status, vec![])
            };
            if actual != *expected {
                diffs.push(format!("{name} {kind} Node {expected:?} Rust {actual:?}"))
            }
        }
    }
    for (key, n) in counts {
        println!("{key} {n}")
    }
    for diff in &diffs {
        eprintln!("{diff}")
    }
    assert!(diffs.is_empty(), "{} расхождений", diffs.len());
    Ok(())
}
