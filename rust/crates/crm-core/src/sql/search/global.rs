use super::{found::describe, matched::Matched, terms::Terms};
use crate::{
    access::{
        Policy, Record,
        present::{Kind, search_nothing},
    },
    auth::JsonResponse,
    object, ok,
    query::{Page, Query, decimal},
};
use chrono::{Duration, NaiveDate};
use rusqlite::{Connection, Result, Row, types::ToSql};
use serde_json::{Value, json};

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

/// Условия страницы поиска, общие для просмотра без слов и для найденного по словам.
pub(super) struct Filter<'a> {
    pub db: &'a Connection,
    pub p: &'a Policy<'a>,
    pub page: Page,
    pub deal_only: bool,
    only: String,
    scope: String,
    owners: Vec<i64>,
    days: i64,
    from: Option<String>,
    to: Option<String>,
}
pub(super) type Binds<'a> = &'a [(&'a str, &'a dyn ToSql)];

fn list(v: &[i64]) -> String {
    v.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

impl Filter<'_> {
    pub fn want(&self, group: &str) -> bool {
        !matches!(self.only.as_str(), "deals" | "contacts" | "companies") || self.only == group
    }
    /// Видимые сделки с фильтрами по воронке, состоянию и компании. Этап — s.
    pub fn deals(&self) -> &str {
        &self.scope
    }
    /// Фильтры по ответственному и датам.
    pub fn extra(&self, alias: &str, col: &str) -> String {
        let mut sql = String::new();
        if !self.owners.is_empty() {
            sql += &format!(" AND {alias}.owner_id IN ({})", list(&self.owners))
        }
        if self.days > 0 {
            sql += &format!(
                " AND {alias}.{col} >= datetime('now','-{} days')",
                self.days
            )
        }
        if let Some(s) = &self.from {
            sql += &format!(" AND {alias}.{col} >= '{s}'")
        }
        if let Some(s) = &self.to {
            sql += &format!(" AND {alias}.{col} < '{s}'")
        }
        sql
    }
    /// Карточки только у подходящих сделок, когда задан фильтр сделок.
    pub fn of_deals(&self, kind: Record) -> String {
        if !self.deal_only {
            return String::new();
        }
        let filter = format!("FROM deals d {}", self.scope);
        if kind == Record::Contact {
            format!(
                " AND c.id IN (SELECT d.contact_id {filter} UNION SELECT dc.contact_id FROM deal_contacts dc WHERE dc.deal_id IN (SELECT d.id {filter}))"
            )
        } else {
            format!(" AND companies.id IN (SELECT d.company_id {filter})")
        }
    }
    /// Число сделок компании в её строке.
    pub fn company_counts(&self) -> String {
        let count = format!(
            "SELECT count(*) FROM deals cd INDEXED BY idx_deals_company_live JOIN stages cs ON cs.id=cd.stage_id WHERE cd.company_id=companies.id AND cd.deleted_at IS NULL AND {}",
            self.p.row_sql(Record::Deal, "cd")
        );
        format!("({count}) deals_total,({count} AND cs.kind='active') deals_open")
    }
    /// Слова без фильтров страницы: число и порядок найденного считаются по индексам, без чтения записей.
    pub fn free(&self) -> bool {
        !self.deal_only
            && self.owners.is_empty()
            && self.days == 0
            && self.from.is_none()
            && self.to.is_none()
    }
    pub fn each(
        &self,
        sql: &str,
        binds: Binds<'_>,
        mut row: impl FnMut(&Row<'_>) -> Result<()>,
    ) -> Result<()> {
        self.until(sql, binds, |r| row(r).map(|()| false))
    }
    /// Читает строки, пока row не ответит true.
    pub fn until(
        &self,
        sql: &str,
        binds: Binds<'_>,
        mut row: impl FnMut(&Row<'_>) -> Result<bool>,
    ) -> Result<()> {
        let mut stmt = self.db.prepare_cached(sql)?;
        self.p.bind(&mut stmt)?;
        for (name, value) in binds {
            if let Some(i) = stmt.parameter_index(name)? {
                stmt.raw_bind_parameter(i, value)?
            }
        }
        let mut rows = stmt.raw_query();
        while let Some(r) = rows.next()? {
            if row(r)? {
                break;
            }
        }
        Ok(())
    }
    pub fn rows(&self, sql: &str, binds: Binds<'_>) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        self.each(sql, binds, |r| {
            out.push(object(r)?);
            Ok(())
        })?;
        Ok(out)
    }
    fn count(&self, sql: &str) -> Result<i64> {
        let mut n = 0;
        self.each(sql, &[], |r| {
            n = r.get(0)?;
            Ok(())
        })?;
        Ok(n)
    }

    /// Просмотр без слов: фильтры страницы поиска или пустой поиск с browse=1.
    fn browse(&self) -> Result<Matched> {
        let mut out = Matched::default();
        let limit = format!("LIMIT {} OFFSET {}", self.page.limit, self.page.offset);
        if self.want("deals") {
            let sql = format!(
                "FROM deals d {}{}",
                self.scope,
                self.extra("d", "updated_at")
            );
            out.totals[0] = self.count(&format!("SELECT count(*) {sql}"))?;
            let order = "ORDER BY s.kind<>'active',d.updated_at DESC,d.id DESC";
            out.deals = self.rows(
                &format!(
                    "WITH page AS MATERIALIZED(SELECT d.id {sql} {order} {limit})
 SELECT {DEAL}
 FROM page CROSS JOIN deals d ON d.id=page.id {DEAL_JOINS} {order}"
                ),
                &[],
            )?;
        }
        if self.want("contacts") {
            let sql = format!(
                "WHERE c.deleted_at IS NULL AND {}{}{}",
                self.p.list_sql(Record::Contact, "c"),
                self.extra("c", "created_at"),
                self.of_deals(Record::Contact)
            );
            out.totals[1] = self.count(&format!("SELECT count(*) FROM contacts c {sql}"))?;
            out.contacts = self.rows(&format!("SELECT {CONTACT} FROM contacts c
 LEFT JOIN companies co ON co.id=c.company_id AND co.deleted_at IS NULL AND {} {sql} ORDER BY c.id DESC {limit}",self.p.row_sql(Record::Company,"co")), &[])?;
        }
        if self.want("companies") {
            let sql = format!(
                "FROM companies WHERE deleted_at IS NULL AND {}{}{}",
                self.p.list_sql(Record::Company, "companies"),
                self.extra("companies", "created_at"),
                self.of_deals(Record::Company)
            );
            out.totals[2] = self.count(&format!("SELECT count(*) {sql}"))?;
            out.companies = self.rows(
                &format!(
                    "SELECT {COMPANY},{} {sql} ORDER BY companies.id DESC {limit}",
                    self.company_counts()
                ),
                &[],
            )?;
        }
        Ok(out)
    }
}

pub(super) const DEAL: &str = "d.id,d.name,d.price,d.company_id,d.updated_at,p.name pipeline_name,s.name stage_name,s.kind stage_kind,s.color stage_color,c.name contact_name,co.name company_name,u.name owner_name";
pub(super) const DEAL_JOINS: &str = "JOIN stages s ON s.id=d.stage_id JOIN pipelines p ON p.id=s.pipeline_id LEFT JOIN users u ON u.id=d.owner_id
 LEFT JOIN contacts c ON c.id=d.contact_id AND c.deleted_at IS NULL LEFT JOIN companies co ON co.id=d.company_id AND co.deleted_at IS NULL";
pub(super) const CONTACT: &str = "c.id,c.name,c.position,c.phone,c.email,co.name company_name";
pub(super) const COMPANY: &str =
    "companies.id,companies.name,companies.phone,companies.email,companies.website";

fn empty() -> JsonResponse {
    ok(
        json!({"deals":[],"contacts":[],"companies":[],"totals":{"deals":0,"contacts":0,"companies":0}}),
    )
}

pub(crate) fn run(db: &Connection, p: &Policy<'_>, q: &Query) -> Result<JsonResponse> {
    let asked = q.text("q", 120);
    let text = p.search_terms(&asked);
    if search_nothing(&asked, &text) {
        return Ok(empty());
    }
    let has = text.encode_utf16().nth(1).is_some();
    let pipelines = ids(&q.string("pipelines"));
    let company = ids(&q.string("company")).first().copied();
    let states = q
        .string("states")
        .split(',')
        .filter(|s| matches!(*s, "active" | "won" | "lost"))
        .map(|s| format!("'{s}'"))
        .collect::<Vec<_>>();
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
    let f = Filter {
        db,
        p,
        page: q.page(8, 50),
        deal_only: !pipelines.is_empty() || !states.is_empty() || company.is_some(),
        only: q.single("kind").to_owned(),
        scope,
        owners: ids(&q.string("owners")),
        days: q.decimal("days").clamp(0, 3650),
        from: day(q.single("from"), false),
        to: day(q.single("to"), true),
    };
    if !has
        && q.single("browse") != "1"
        && !f.deal_only
        && f.owners.is_empty()
        && f.days == 0
        && f.from.is_none()
        && f.to.is_none()
    {
        return Ok(empty());
    }
    let (terms, mut found) = if has {
        super::matched::run(&f, &text)?
    } else {
        (Terms::default(), f.browse()?)
    };
    describe(db, p, Record::Deal, &mut found.deals, &terms)?;
    describe(db, p, Record::Contact, &mut found.contacts, &terms)?;
    describe(db, p, Record::Company, &mut found.companies, &terms)?;
    let [deals, contacts, companies] = found.totals;
    let mut out = json!({"deals":p.present_all(Kind::Deal,found.deals)?,"contacts":p.present_all(Kind::Contact,found.contacts)?,"companies":p.present_all(Kind::Company,found.companies)?,"totals":{"deals":deals,"contacts":contacts,"companies":companies}});
    if terms.fuzzy {
        out["fuzzy"] = Value::Bool(true)
    }
    Ok(super::found::response(out))
}
