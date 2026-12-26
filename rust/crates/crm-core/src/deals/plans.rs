//! EXPLAIN именно тех запросов, которые выполнили обработчики на seed-scale.
use super::*;
use crate::{
    auth::{Principal, User},
    sql,
};
use rusqlite::{
    OpenFlags, OptionalExtension,
    trace::{TraceEvent, TraceEventCodes},
};
use std::{cell::RefCell, collections::BTreeSet};

thread_local! {
    static QUERIES:RefCell<BTreeSet<String>>=const{RefCell::new(BTreeSet::new())};
}

#[test]
#[ignore = "DEALS_SCALE_DB — закрытая база scripts/seed-scale.mjs"]
fn scale() -> Result<()> {
    let db = Connection::open_with_flags(
        std::env::var("DEALS_SCALE_DB").unwrap(),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    sql::register(&db, sql::Mode::Main)?;
    db.execute_batch("PRAGMA query_only=ON")?;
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
        let deal=db.query_row("SELECT id FROM deals WHERE owner_id=? AND deleted_at IS NULL AND stage_id IN (SELECT id FROM stages WHERE pipeline_id=2) LIMIT 1",[id],|row|row.get(0))?;
        for detail in [
            Detail::Card,
            Detail::Activity,
            Detail::Related,
            Detail::Communications,
            Detail::Conversations,
        ] {
            assert_eq!(
                card::load(&db, &p, deal, detail, &Params::parse("before=15&limit=3"))?.status,
                200
            );
        }
        let key:String=db.query_row("SELECT conv_key FROM deal_communications WHERE deal_id=1 AND conv_key IS NOT NULL LIMIT 1",[],|row|row.get(0)).optional()?.unwrap_or_else(||"x".repeat(22));
        let args = Params::parse(&format!("thread={key}"));
        if id == 1 {
            for page in [Detail::MailingContact, Detail::Communications] {
                assert!(matches!(
                    card::load(&db, &p, 1, page, &args)?.status,
                    200 | 404
                ));
            }
        }
        for h in [
            crate::entities::Handler::EntityTags,
            crate::entities::Handler::DealTags,
        ] {
            crate::entities::read(&db, &p, &h, &Params::parse("kind=all"))?;
        }
        for h in [
            crate::boot::Read::UsedColors,
            crate::boot::Read::TagColors,
            crate::boot::Read::LossReasons,
        ] {
            crate::boot::read(&db, &p, &h, &Params::parse(""))?;
        }
        for extra in [
            "",
            "&sort=owner",
            "&sort=company",
            "&sort=contact",
            "&sort=stage",
            "&sort=pipeline",
            "&deleted=1",
            "&ids=1,2,3",
            "&filter={\"tasks\":\"open\",\"tags\":[\"VIP\"],\"fields\":{\"1\":\"а\"}}&closed_range=2020-01-01T00:00:00Z~",
        ] {
            let args = format!("pipeline_id=2&per=3&limit=5{extra}");
            let parse = |route| test_query(&db, &args, &p, route).map(|r| r.unwrap());
            board::load(&db, &p, parse(&Handler::Board)?)?;
            list::load(&db, &p, parse(&Handler::List)?)?;
        }
        facets::load(
            &db,
            &p,
            test_query(&db, "pipeline_id=2", &p, &Handler::Facets)?.unwrap(),
        )?;
    }
    db.trace_v2(TraceEventCodes::empty(), None);
    let queries = QUERIES.with(|q| q.take());
    println!("Запросов: {}", queries.len());
    let mut scans = BTreeSet::new();
    for sql in queries {
        // теги собираются из всех контактов и компаний: 8–10 мс, разрешено в tests/query-plans.test.js
        let tags = sql.starts_with("SELECT e.tags FROM ");
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let plan = stmt
            .raw_query()
            .mapped(|r| r.get(3))
            .collect::<Result<Vec<String>>>()?;
        println!(
            "{} → {}",
            sql.split_whitespace().collect::<Vec<_>>().join(" "),
            plan.join(" | ")
        );
        for step in plan {
            if let Some(table) = step
                .strip_prefix("SCAN ")
                .and_then(|s| s.split_whitespace().next())
                && !step.contains("VIRTUAL TABLE")
                && !(tags && table == "e")
                && !matches!(
                    table,
                    "s" | "p"
                        | "st"
                        | "stages"
                        | "users"
                        | "custom_fields"
                        | "integration_links"
                        | "tag_colors"
                        | "loss_reasons"
                )
            {
                scans.insert(step);
            }
        }
    }
    assert!(scans.is_empty(), "{scans:?}");
    Ok(())
}
