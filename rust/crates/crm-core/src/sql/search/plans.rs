use crate::{
    access::Policy,
    auth::{Principal, User},
    query::Query,
    sql,
};
use rusqlite::{
    Connection, OpenFlags, Result,
    trace::{TraceEvent, TraceEventCodes},
};
use std::{cell::RefCell, collections::BTreeSet};

thread_local! {
    static QUERIES:RefCell<BTreeSet<String>>=const{RefCell::new(BTreeSet::new())};
}

#[test]
#[ignore = "DEALS_SCALE_DB — закрытая база scripts/seed-scale.mjs"]
fn search_plans() -> Result<()> {
    let db = Connection::open_with_flags(
        std::env::var("DEALS_SCALE_DB").unwrap(),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    sql::register(&db, sql::Mode::Main)?;
    db.execute_batch("CREATE VIRTUAL TABLE temp.search_grams USING fts5vocab(main, search_fts, 'row');PRAGMA query_only=ON")?;
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM deals", [], |r| r.get::<_, i64>(0))?,
        200000
    );
    db.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT,
        Some(|e| {
            if let TraceEvent::Stmt(stmt, _) = e {
                QUERIES.with_borrow_mut(|queries| queries.insert(stmt.sql().into_owned()));
            }
        }),
    );
    for (id, scope, assigned) in [
        (1, "all", false),
        (3, "group", false),
        (4, "all", true),
        (10, "own", false),
    ] {
        let user = User {
            id,
            role_id: id,
            name: String::new(),
            email: String::new(),
            rights: vec!["see.notes".into()],
            role_name: String::new(),
            role_kind: if id == 1 { "owner" } else { "staff" }.into(),
            deal_scope: scope.into(),
            pipeline_scope: if assigned { "assigned" } else { "all" }.into(),
            pipeline_ids: assigned.then_some(vec![2, 3]),
            group_id: Some(1),
            access_until: None,
            lang: "ru".into(),
            theme: String::new(),
            skin: String::new(),
            ping_days: 0,
        };
        let p = Policy::load(
            &db,
            &Principal::Employee {
                user: Box::new(user),
                via: None,
                key_id: None,
            },
        )?
        .unwrap();
        for q in ["Сделка", "100435", "Орлво", "я", "91", "Маяк"] {
            let args = Query::parse(&format!("q={q}&pipeline_id=2&per=4&limit=5"));
            assert_eq!(super::run(&db, &p, &args)?.status, 200);
            for h in [crate::deals::Handler::Board, crate::deals::Handler::List] {
                assert_eq!(
                    crate::deals::read(
                        &db,
                        &p,
                        &h,
                        Query::parse(&format!("q={q}&pipeline_id=2&per=4&limit=5"))
                    )?
                    .status,
                    200
                );
            }
        }
        use crate::entities::{Entity, Handler};
        for h in [
            Handler::List,
            Handler::Picker(Entity::Contact),
            Handler::Picker(Entity::Company),
            Handler::Tasks,
            Handler::Counts,
            Handler::Files,
            Handler::FileTargets,
            Handler::Inbox,
            Handler::Chats,
        ] {
            let kind = if matches!(h, Handler::FileTargets) {
                "contact"
            } else {
                "all"
            };
            let term = if matches!(h, Handler::Chats) {
                "Сделка"
            } else {
                "100435"
            };
            let args = Query::parse(&format!("q={term}&kind={kind}&pipeline_id=2&limit=5"));
            let r = crate::entities::read(&db, &p, &h, &args)?;
            assert!(matches!(r.status, 200 | 403));
        }
    }
    db.trace_v2(TraceEventCodes::empty(), None);
    let mut scans = BTreeSet::new();
    let mut count = 0;
    for sql in QUERIES.with(|q| q.take()) {
        if !sql.trim_start().starts_with("SELECT") && !sql.trim_start().starts_with("WITH") {
            continue;
        }
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let steps = stmt
            .raw_query()
            .mapped(|r| r.get(3))
            .collect::<Result<Vec<String>>>()?;
        count += 1;
        println!(
            "{} → {}",
            sql.split_whitespace().collect::<Vec<_>>().join(" "),
            steps.join(" | ")
        );
        for step in steps {
            if step.starts_with("SCAN ") && !step.contains("VIRTUAL TABLE") {
                let table = step.split_whitespace().nth(1).unwrap_or_default();
                // В диалогах t во втором SELECT означает временную страницу,
                // для самого comms_chats обязательна выборка по первичному ключу.
                let page = table == "t" && sql.contains("FROM page t LEFT JOIN deals");
                // Страница широкого слова: проход по индексу в порядке выдачи до полной страницы, сами записи
                // не читает. Худший случай — весь индекс, 8 МБ.
                let ordered = [
                    "idx_deals_updated_live",
                    "idx_contacts_name_live",
                    "idx_companies_name_live",
                ]
                .iter()
                .any(|index| step.ends_with(index));
                assert!(
                    page || ordered
                        || table.starts_with("(subquery-")
                        || table.ends_with("_fts_config")
                        || matches!(
                            table,
                            "CONSTANT"
                                | "sqlite_schema"
                                | "found"
                                | "integration_links"
                                | "n"
                                | "owners"
                                | "page"
                                | "s"
                                | "st"
                                | "users"
                        ),
                    "Неожиданный проход по таблице: {step} в {sql}"
                );
                scans.insert(step);
            }
        }
    }
    println!("Статистика {count} {scans:?}");
    assert!(count > 20);
    Ok(())
}
