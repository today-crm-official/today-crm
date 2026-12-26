use super::*;
use rusqlite::{
    OpenFlags,
    trace::{TraceEvent, TraceEventCodes},
};
use std::{cell::RefCell, collections::BTreeSet};

#[test]
fn shared_scope_and_revocation() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE api_keys(id,user_id,token_hash,kind,scopes_json,revoked_at,last_used_at);",
    )?;
    let token = format!("tcrm_{}", "a".repeat(43));
    db.execute(
        "INSERT INTO api_keys VALUES(1,NULL,?,'integration','[\"deals:read\"]',NULL,NULL)",
        [auth::hash(&token)],
    )?;
    let mut h = HeaderMap::new();
    h.insert("authorization", format!("Bearer {token}").parse().unwrap());
    let read = Request::parse(&Method::GET, &"/api/v1/deals".parse().unwrap()).unwrap();
    let wrong = Request::parse(&Method::GET, &"/api/v4/leads".parse().unwrap()).unwrap();
    assert_eq!(read.probe(&db, &h, "ip")?, ("k:1".into(), Some(1)));
    assert_eq!(wrong.probe(&db, &h, "ip")?, ("k:1".into(), None));
    assert_eq!(wrong.run(&db, &h, "ip", &Method::GET, None)?.status, 403);
    db.execute_batch("UPDATE api_keys SET revoked_at=1")?;
    read.touch(&db, &h, 1)?;
    assert!(
        !db.prepare("SELECT 1 FROM api_keys WHERE last_used_at IS NOT NULL")?
            .exists([])?
    );
    assert_eq!(read.run(&db, &h, "ip", &Method::GET, None)?.status, 401);
    assert_eq!(read.probe(&db, &h, "ip")?, ("ip:ip".into(), None));
    Ok(())
}

#[test]
fn declarations_match_node() {
    let rules: Value = serde_json::from_str(include_str!("../../fixtures/key-rules.json")).unwrap();
    let declarations: Vec<String> =
        serde_json::from_str(include_str!("../../fixtures/declarations.json")).unwrap();
    let mut count = 0;
    for (name, rights) in rules.as_object().unwrap() {
        let (verb, path) = name.split_once(' ').unwrap();
        let uri = path.replace(":id", "1").parse().unwrap();
        let Some(req) = Request::parse(&verb.parse().unwrap(), &uri) else {
            continue;
        };
        assert!(!matches!(req.route.handler(), Handler::Unknown), "{name}");
        count += 1;
        let auth::Route::ApiKey(scope) = req.route.auth_route() else {
            panic!("{name}")
        };
        assert!(
            declarations.contains(&format!("{name} → key {scope}")),
            "{name}"
        );
        assert_eq!(rights, &json!(req.route.key_rights().unwrap()), "{name}");
    }
    // Все объявления /api/v1 и /api/v4.
    assert_eq!(count, 58);
}

// Сравниваем работу виртуальной машины SQLite. Счётчик накопительный у кэшированных
// запросов, поэтому на каждом запуске вычитаем значение при старте этого оператора.
thread_local! {
    static QUERIES:RefCell<BTreeSet<String>>=const{RefCell::new(BTreeSet::new())};
    static STEPS:std::cell::Cell<i64>=const{std::cell::Cell::new(0)};
}

fn trace(db: &Connection) {
    use rusqlite::StatementStatus::VmStep;
    db.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT | TraceEventCodes::SQLITE_TRACE_PROFILE,
        Some(|event| match event {
            TraceEvent::Stmt(stmt, _) => {
                QUERIES.with_borrow_mut(|queries| queries.insert(stmt.sql().into_owned()));
                STEPS.set(STEPS.get() - i64::from(stmt.get_status(VmStep)));
            }
            TraceEvent::Profile(stmt, _) => {
                STEPS.set(STEPS.get() + i64::from(stmt.get_status(VmStep)))
            }
            _ => {}
        }),
    );
}
fn measure(db: &Connection, p: &Policy<'_>, path: &str, max_steps: i64) -> Result<()> {
    let uri = format!("/api/{path}").parse().unwrap();
    let request = Request::parse(&Method::GET, &uri).unwrap();
    let ctx = Context { db, p };
    STEPS.set(0);
    let start = std::time::Instant::now();
    let response = match request.route.handler() {
        Handler::V4(route, input) => ctx.v4(route, input)?,
        Handler::Deals(id) => ctx.deals(*id, &request.query)?,
        Handler::Pipelines => ctx.pipelines()?,
        _ => unreachable!(),
    };
    let elapsed = start.elapsed();
    let steps = STEPS.get();
    println!("{} {path} {steps} {elapsed:?} {}", p.me(), response.status);
    let hidden = p.personal_key() && path.ends_with("/1") && response.status == 404;
    assert!(matches!(response.status, 200 | 204) || hidden, "{path}");
    assert!(
        (1..=max_steps).contains(&steps),
        "{path}: {steps} > {max_steps}"
    );
    assert!(elapsed.as_secs() < 10, "{path}: {elapsed:?}");
    Ok(())
}

#[test]
fn first_task_page_stops_before_sorting_all_tasks() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE users(id INTEGER PRIMARY KEY);
    INSERT INTO users VALUES(1),(2);
    CREATE TABLE tasks(id INTEGER PRIMARY KEY,title,created_by,owner_id,created_at,completed_at,deleted_at,duration_minutes,completion_result,task_type,due_at,all_day,important,deal_id,contact_id,company_id);
    CREATE INDEX idx_tasks_owner_live ON tasks(owner_id,deleted_at);
    CREATE TABLE deals(id INTEGER PRIMARY KEY,deleted_at,stage_id);
    CREATE TABLE stages(id INTEGER PRIMARY KEY);
    CREATE TABLE contacts(id INTEGER PRIMARY KEY,deleted_at);
    CREATE TABLE companies(id INTEGER PRIMARY KEY,deleted_at);
    WITH RECURSIVE seq(id) AS (SELECT 1 UNION ALL SELECT id+1 FROM seq WHERE id<10000)
    INSERT INTO tasks(id,title,owner_id,task_type) SELECT id,'Задача',1+id%2,'Встреча' FROM seq;")?;
    let p = Policy::load(&db, &Principal::Integration { key_id: 1 })?.unwrap();
    trace(&db);
    // Включая проход по словарю типов. Второй проход по задачам в этот бюджет не помещается.
    measure(&db, &p, "v4/tasks?limit=5", 100_000)
}

#[test]
#[ignore = "DEALS_SCALE_DB — база seed-scale с 200000 сделок и задач, 50 сотрудниками"]
fn scale() -> Result<()> {
    let db = Connection::open_with_flags(
        std::env::var("DEALS_SCALE_DB").unwrap(),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    crate::sql::register(&db, crate::sql::Mode::Main)?;
    for table in ["deals", "tasks"] {
        assert_eq!(
            db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))?,
            200000
        );
    }
    // Для личных ключей добавляем право только во временную копию ролей.
    db.execute_batch("CREATE TEMP TABLE roles AS SELECT * FROM main.roles;
      UPDATE roles SET rights_json=json_insert(rights_json,'$[#]','api.personal');
      CREATE TEMP TABLE api_keys(id INTEGER PRIMARY KEY,user_id,token_hash,kind,scopes_json,revoked_at,last_used_at);")?;
    let mut keys = vec![];
    for (i, (user, page)) in [
        (None, 601),
        (Some("load06"), 20),
        (Some("load03"), 180),
        (Some("load04"), 50),
    ]
    .into_iter()
    .enumerate()
    {
        let token = format!("tcrm_{i:043}");
        let uid = if let Some(name) = user {
            Some(db.query_row(
                "SELECT id FROM users WHERE email=?",
                [format!("{name}@load.test")],
                |r| r.get::<_, i64>(0),
            )?)
        } else {
            None
        };
        db.execute("INSERT INTO api_keys(user_id,token_hash,kind,scopes_json) VALUES(?,?,?,'[\"crm:read\",\"deals:read\"]')",(uid,auth::hash(&token),if user.is_some(){"personal"}else{"integration"}))?;
        let mut h = HeaderMap::new();
        h.insert("authorization", format!("Bearer {token}").parse().unwrap());
        let actor = auth::authenticate(
            &db,
            &h,
            "/api/v4/tasks",
            "ip",
            auth::Route::ApiKey("crm:read"),
        )?
        .outcome
        .ok()
        .unwrap();
        keys.push((actor, page));
    }
    trace(&db);
    for (actor, page) in keys {
        let p = Policy::load(&db, &actor)?.unwrap();
        let wide = p.sees_all_deals();
        let first = if wide { 250_000 } else { 6_000_000 };
        for path in [
            "v1/deals?limit=100",
            "v1/deals/1",
            "v1/pipelines",
            "v4/users",
            "v4/leads/1",
            "v4/contacts/1",
            "v4/companies/1",
            "v4/leads?limit=250",
            "v4/contacts?limit=250",
            "v4/companies?limit=250",
        ] {
            measure(&db, &p, path, first)?;
        }
        for path in [
            "v4/tasks?with=checklist&limit=5&with_total=1",
            "v4/account?with=task_types,users_groups",
            "v4/leads?with=stage_times,contacts,loss_reason&limit=5&with_total=1",
            "v4/leads?order[company]=asc&filter[pipeline_id]=2&limit=5",
            "v4/contacts?with=leads&limit=5&with_total=1",
            "v4/companies?with=leads&limit=5&with_total=1",
            "v4/leads/tags",
            "v4/contacts/tags",
            "v4/companies/tags",
        ] {
            measure(&db, &p, path, 20_000_000)?;
        }
        measure(
            &db,
            &p,
            "v4/tasks?limit=250",
            if wide { 1_800_000 } else { 6_000_000 },
        )?;
        measure(
            &db,
            &p,
            "v4/tasks?limit=250&filter[is_important]=1",
            if wide { 2_000_000 } else { 7_000_000 },
        )?;
        measure(
            &db,
            &p,
            &format!("v4/tasks?limit=250&page={page}"),
            12_000_000,
        )?;
        for entity in ["leads", "contacts", "companies"] {
            for query in ["page=601", "filter[tags]=not-present"] {
                measure(
                    &db,
                    &p,
                    &format!("v4/{entity}?limit=250&{query}"),
                    15_000_000,
                )?;
            }
        }
        for key in [
            "id",
            "created_at",
            "updated_at",
            "price",
            "name",
            "status_id",
            "pipeline_id",
            "responsible_user_id",
            "source",
            "loss_reason",
            "tags",
            "contact",
            "company",
        ] {
            for dir in ["asc", "desc"] {
                measure(
                    &db,
                    &p,
                    &format!("v4/leads?order[{key}]={dir}"),
                    if key == "id" { first } else { 14_000_000 },
                )?;
            }
        }
    }
    db.trace_v2(TraceEventCodes::empty(), None);
    for sql in QUERIES.with_borrow_mut(std::mem::take) {
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let plan = stmt
            .raw_query()
            .mapped(|r| r.get::<_, String>(3))
            .collect::<Result<Vec<_>>>()?;
        println!(
            "{} => {}",
            sql.split_whitespace().collect::<Vec<_>>().join(" "),
            plan.join(" | ")
        );
    }
    Ok(())
}
