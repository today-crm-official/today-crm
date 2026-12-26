//! Прежний поиск: запросы SQL, которые строили счётчик и страницу по отдельности. Нужен только тесту regression.rs,
//! он сверяет с ним ответы нового.
use super::{
    TYPES,
    found::describe,
    terms::{Terms, anchored, code, codes, selected},
};
use crate::{
    access::{
        Policy, Record,
        present::{Kind, Search, search_nothing},
    },
    auth::JsonResponse,
    object, ok,
    query::{Query, decimal},
};
use chrono::{Duration, NaiveDate};
use rusqlite::{CachedStatement, Connection, Result};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fmt::Write};

fn ids(s: &str) -> Vec<i64> {
    let mut out = Vec::new();
    for n in s.split(',').filter_map(decimal).filter(|n| *n > 0) {
        if !out.contains(&n) {
            out.push(n)
        }
        if out.len() == 200 {
            break;
        }
    }
    out
}
fn day(s: &str, end: bool) -> Option<String> {
    if s.len() != 10
        || !s.bytes().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
    {
        return None;
    }
    let year = s[..4].parse().ok()?;
    let month = s[5..7].parse().ok()?;
    let d: u32 = s[8..].parse().ok()?;
    if !(1..=31).contains(&d) {
        return None;
    }
    let date = NaiveDate::from_ymd_opt(year, month, 1)?
        + Duration::days(i64::from(d) - 1 + i64::from(end))
        - Duration::days(1);
    // У toISOString перед нулевым годом шесть цифр года и знак,
    // sqlText в Node берёт первые 19 символов даже на этой границе.
    if year == 0 && month == 1 && d == 1 && !end {
        return Some("-000001-12-31 21:00".to_string());
    }
    Some(format!("{date} 21:00:00"))
}

struct Params<'a> {
    db: &'a Connection,
    p: &'a Policy<'a>,
    values: BTreeMap<&'static str, &'a str>,
}
impl Params<'_> {
    fn prepare(&self, sql: &str) -> Result<CachedStatement<'_>> {
        let mut stmt = self.db.prepare_cached(sql)?;
        self.p.bind(&mut stmt)?;
        for (name, value) in &self.values {
            if let Some(i) = stmt.parameter_index(name)? {
                stmt.raw_bind_parameter(i, value)?
            }
        }
        Ok(stmt)
    }
    fn rows(&self, sql: &str) -> Result<Vec<Value>> {
        self.prepare(sql)?.raw_query().mapped(object).collect()
    }
    fn one<T: rusqlite::types::FromSql>(&self, sql: &str) -> Result<T> {
        self.prepare(sql)?
            .raw_query()
            .next()?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?
            .get(0)
    }
}

fn empty() -> JsonResponse {
    ok(
        json!({"deals":[],"contacts":[],"companies":[],"totals":{"deals":0,"contacts":0,"companies":0}}),
    )
}

pub(super) fn run(db: &Connection, p: &Policy<'_>, q: &Query) -> Result<JsonResponse> {
    let asked = q.text("q", 120);
    let text = p.search_terms(&asked);
    if search_nothing(&asked, &text) {
        return Ok(empty());
    }
    let has = text.encode_utf16().nth(1).is_some();
    let pipelines = ids(&q.string("pipelines"));
    let owners = ids(&q.string("owners"));
    let company = ids(&q.string("company")).first().copied();
    let states = q
        .string("states")
        .split(',')
        .filter(|s| matches!(*s, "active" | "won" | "lost"))
        .map(|s| format!("'{s}'"))
        .collect::<Vec<_>>();
    let days = q.decimal("days").clamp(0, 3650);
    let from = day(q.single("from"), false);
    let to = day(q.single("to"), true);
    let deal_only = !pipelines.is_empty() || !states.is_empty() || company.is_some();
    if !has
        && q.single("browse") != "1"
        && !deal_only
        && owners.is_empty()
        && days == 0
        && from.is_none()
        && to.is_none()
    {
        return Ok(empty());
    }
    let only = q.single("kind");
    let want = |group| !matches!(only, "deals" | "contacts" | "companies") || only == group;
    let mut types = Vec::new();
    if want("deals") {
        types.push("deal")
    }
    if want("deals") || want("contacts") {
        types.extend(p.search_types(Search::Contact, false))
    }
    types.extend(p.search_types(Search::Company, false));
    let mut types = selected(&types);
    let terms = if has {
        Terms::parse(&text).typos(db, &types)?
    } else {
        Terms::default()
    };
    let exact = terms.fts().1;
    if exact && want("contacts") {
        types.push("contact_name")
    }
    if exact && want("companies") {
        types.push("company_name")
    }
    let hits = if has {
        hits(&terms, db, &types)?
    } else {
        hits(&Terms::default(), db, &[])?
    };
    let detail = p.can(crate::access::catalog::SEE_CONTACT_DETAILS);
    let contact = hits.get(if detail { "contact_details" } else { "contact" });
    let company_ids = hits.get(if detail { "company_details" } else { "company" });
    let deal = hits.get("deal");
    let mut args = Params {
        db,
        p,
        values: BTreeMap::from([
            ("@d", deal),
            ("@c", contact),
            ("@co", company_ids),
            ("@cn", hits.get("contact_name")),
            ("@con", hits.get("company_name")),
        ]),
    };
    let list = |v: &[i64]| v.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    let mut scope = format!(
        "JOIN stages s ON s.id=d.stage_id WHERE d.deleted_at IS NULL AND {}",
        p.row_sql(Record::Deal, "d")
    );
    if !pipelines.is_empty() {
        scope += &format!(" AND s.pipeline_id IN ({})", list(&pipelines))
    }
    if !states.is_empty() {
        scope += &format!(" AND s.kind IN ({})", states.join(","))
    }
    if let Some(id) = company {
        scope += &format!(" AND d.company_id={id}")
    }
    let filter = format!("FROM deals d {scope}");
    let extra = |alias: &str, col: &str| {
        let mut sql = String::new();
        if !owners.is_empty() {
            sql += &format!(" AND {alias}.owner_id IN ({})", list(&owners))
        }
        if days > 0 {
            sql += &format!(" AND {alias}.{col} >= datetime('now','-{days} days')")
        }
        if let Some(s) = &from {
            sql += &format!(" AND {alias}.{col} >= '{s}'")
        }
        if let Some(s) = &to {
            sql += &format!(" AND {alias}.{col} < '{s}'")
        }
        sql
    };
    let page = q.page(8, 50);
    let limit = format!("LIMIT {} OFFSET {}", page.limit, page.offset);
    let mut deals = vec![];
    let mut contacts = vec![];
    let mut companies = vec![];
    let mut totals = [0_i64; 3];
    let linked;
    if want("deals") && (!has || deal != "[]" || contact != "[]" || company_ids != "[]") {
        let source = if has {
            // При поиске по названию сделки не строим заново все номера через UNION.
            let all = if contact == "[]" && company_ids == "[]" {
                deal
            } else {
                linked=args.one::<String>("SELECT json_group_array(value) FROM (
 SELECT value FROM json_each(@d)
 UNION SELECT hd.id FROM deals hd JOIN contacts hc ON hc.id=hd.contact_id AND hc.deleted_at IS NULL WHERE hd.contact_id IN (SELECT value FROM json_each(@c))
 UNION SELECT hd.id FROM deals hd JOIN companies hco ON hco.id=hd.company_id AND hco.deleted_at IS NULL WHERE hd.company_id IN (SELECT value FROM json_each(@co))
 UNION SELECT dc.deal_id FROM deal_contacts dc JOIN contacts l ON l.id=dc.contact_id AND l.deleted_at IS NULL WHERE dc.contact_id IN (SELECT value FROM json_each(@c)))")?;
                &linked
            };
            args.values.insert("@all", all);
            // Для одного типа номера уникальны по ключу индекса, для
            // нескольких — благодаря UNION. Два IN ещё раз строили дерево
            // из всех совпадений при подсчёте и чтении страницы.
            format!("FROM json_each(@all) hit CROSS JOIN deals d ON d.id=hit.value {scope}")
        } else {
            filter.clone()
        };
        let sql = source + &extra("d", "updated_at");
        totals[0] = args.one(&format!("SELECT count(*) {sql}"))?;
        let by = if !has {
            ""
        } else if contact == "[]" && company_ids == "[]" {
            ",'deal' match_by,NULL match_contact"
        } else {
            ",CASE WHEN d.id IN (SELECT value FROM json_each(@d)) THEN 'deal' WHEN co.id IN (SELECT value FROM json_each(@co)) THEN 'company'
 WHEN c.id IN (SELECT value FROM json_each(@c)) THEN 'contact' ELSE 'linked' END match_by,
 (SELECT l.name FROM deal_contacts dc CROSS JOIN contacts l ON l.id=dc.contact_id AND l.deleted_at IS NULL WHERE dc.deal_id=d.id AND +l.id IN (SELECT value FROM json_each(@c)) LIMIT 1) match_contact"
        };
        let order = "ORDER BY s.kind<>'active',d.updated_at DESC,d.id DESC";
        deals=args.rows(&format!("WITH page AS MATERIALIZED(SELECT d.id {sql} {order} {limit})
 SELECT d.id,d.name,d.price,d.company_id,d.updated_at,p.name pipeline_name,s.name stage_name,s.kind stage_kind,s.color stage_color,c.name contact_name,co.name company_name,u.name owner_name{by}
 FROM page CROSS JOIN deals d ON d.id=page.id JOIN stages s ON s.id=d.stage_id JOIN pipelines p ON p.id=s.pipeline_id LEFT JOIN users u ON u.id=d.owner_id
 LEFT JOIN contacts c ON c.id=d.contact_id AND c.deleted_at IS NULL LEFT JOIN companies co ON co.id=d.company_id AND co.deleted_at IS NULL {order}"))?;
        describe(db, p, Record::Deal, &mut deals, &terms)?;
    }
    let seen = |k, a: &str| {
        if has {
            p.row_sql(k, a)
        } else {
            p.list_sql(k, a)
        }
    };
    let order = |alias: &str, name: &'static str, param: &str| {
        if !has {
            return format!("{alias}.id DESC");
        }
        let first = if exact {
            format!("({alias}.id IN (SELECT value FROM json_each({param}))) DESC,")
        } else {
            String::new()
        };
        format!(
            "{first}{} COLLATE NOCASE,{alias}.id",
            p.masked_name_sql(name)
        )
    };
    if want("contacts") && (!has || contact != "[]" || company_ids != "[]") {
        let mut sql = format!(
            "WHERE c.deleted_at IS NULL AND {}{}",
            seen(Record::Contact, "c"),
            extra("c", "created_at")
        );
        if deal_only {
            sql += &format!(
                " AND c.id IN (SELECT d.contact_id {filter} UNION SELECT dc.contact_id FROM deal_contacts dc WHERE dc.deal_id IN (SELECT d.id {filter}))"
            )
        }
        if has {
            let by_company = if company_ids != "[]" {
                format!(
                    " UNION SELECT hc.id FROM contacts hc JOIN companies hco ON hco.id=hc.company_id AND hco.deleted_at IS NULL AND {} WHERE hc.company_id IN (SELECT value FROM json_each(@co))",
                    p.row_sql(Record::Company, "hco")
                )
            } else {
                String::new()
            };
            sql += &format!(" AND c.id IN (SELECT value FROM json_each(@c){by_company})")
        }
        totals[1] = args.one(&format!("SELECT count(*) FROM contacts c {sql}"))?;
        contacts=args.rows(&format!("SELECT c.id,c.name,c.position,c.phone,c.email,co.name company_name FROM contacts c
 LEFT JOIN companies co ON co.id=c.company_id AND co.deleted_at IS NULL AND {} {sql} ORDER BY {} {limit}",p.row_sql(Record::Company,"co"),order("c","c.name","@cn")))?;
        describe(db, p, Record::Contact, &mut contacts, &terms)?;
    }
    if want("companies") && (!has || company_ids != "[]") {
        let mut sql = format!(
            "FROM companies WHERE deleted_at IS NULL AND {}{}",
            seen(Record::Company, "companies"),
            extra("companies", "created_at")
        );
        if deal_only {
            sql += &format!(" AND companies.id IN (SELECT d.company_id {filter})")
        }
        if has {
            sql += " AND companies.id IN (SELECT value FROM json_each(@co))"
        }
        totals[2] = args.one(&format!("SELECT count(*) {sql}"))?;
        let count = format!(
            "SELECT count(*) FROM deals cd INDEXED BY idx_deals_company_live JOIN stages cs ON cs.id=cd.stage_id WHERE cd.company_id=companies.id AND cd.deleted_at IS NULL AND {}",
            p.row_sql(Record::Deal, "cd")
        );
        companies=args.rows(&format!("SELECT id,name,phone,email,website,({count}) deals_total,({count} AND cs.kind='active') deals_open {sql} ORDER BY {} {limit}",order("companies","name","@con")))?;
        describe(db, p, Record::Company, &mut companies, &terms)?;
    }
    let mut out = json!({"deals":p.present_all(Kind::Deal,deals)?,"contacts":p.present_all(Kind::Contact,contacts)?,"companies":p.present_all(Kind::Company,companies)?,"totals":{"deals":totals[0],"contacts":totals[1],"companies":totals[2]}});
    if terms.fuzzy {
        out["fuzzy"] = Value::Bool(true)
    }
    Ok(super::found::response(out))
}

fn partial(terms: &Terms, db: &Connection, t: &str, fts: &str) -> Result<String> {
    let mut args = vec![terms.digits.clone()];
    let mut conditions = Vec::new();
    for vars in &terms.words {
        let checks = vars
            .iter()
            .map(|v| {
                args.push(anchored(v));
                format!("instr(text,?{})>0", args.len())
            })
            .collect::<Vec<_>>();
        conditions.push(format!("({})", checks.join(" OR ")));
    }
    if conditions.is_empty() {
        args.push(terms.text.clone());
        conditions.push("instr(text,?2)>0".to_owned())
    }
    let filter = if fts.is_empty() {
        String::new()
    } else {
        args.push(fts.into());
        format!(
            "AND entity_id IN (SELECT rowid>>4 FROM search_fts WHERE search_fts MATCH ?{} AND (rowid&15)={})",
            args.len(),
            code(t)
        )
    };
    let sql = format!(
        "SELECT json_group_array(entity_id) FROM search_index WHERE entity_type='{t}' {filter} AND ((?1<>'' AND instr(text,?1)>0) OR ({})) LIMIT 1",
        conditions.join(" AND ")
    );
    let mut stmt = db.prepare_cached(&sql)?;
    let values = rusqlite::params_from_iter(args);
    stmt.query_row(values, |r| r.get(0))
}
fn hits(terms: &Terms, db: &Connection, types: &[&str]) -> Result<Hits> {
    let (fts, exact) = terms.fts();
    let mut hits = Hits(std::array::from_fn(|_| String::from("[")));
    if exact {
        let mut stmt = db.prepare_cached(&format!(
            "SELECT rowid FROM search_fts WHERE search_fts MATCH ? AND (rowid&15) IN ({})",
            codes(types)
        ))?;
        let mut rows = stmt.query([&fts])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let list = &mut hits.0[(id & 15) as usize];
            if list.len() > 1 {
                list.push(',')
            }
            write!(list, "{}", id >> 4).unwrap();
        }
    }
    for list in &mut hits.0 {
        list.push(']')
    }
    if !exact {
        for t in types {
            if !t.ends_with("_name") {
                hits.0[code(t)] = partial(terms, db, t, &fts)?
            }
        }
    }
    Ok(hits)
}

struct Hits([String; TYPES.len()]);
impl Hits {
    fn get(&self, kind: &str) -> &str {
        &self.0[code(kind)]
    }
}
