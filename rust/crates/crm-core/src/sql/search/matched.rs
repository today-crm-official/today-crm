//! Найденное по словам: число записей и страница за один проход.
//! Номера попаданий приходят списками по возрастанию. Кто что видит, решают условия Policy внутри запросов.
use super::{
    global::{COMPANY, CONTACT, DEAL, DEAL_JOINS, Filter},
    terms::{Terms, json_ids, selected},
};
use crate::access::{Record, catalog::SEE_CONTACT_DETAILS, present::Search};
use rusqlite::{Connection, OptionalExtension, Result, types::ValueRef};
use serde_json::Value;
use std::cmp::Ordering;

#[derive(Default)]
pub(super) struct Matched {
    pub deals: Vec<Value>,
    pub contacts: Vec<Value>,
    pub companies: Vec<Value>,
    pub totals: [i64; 3],
}

fn has(ids: &[i64], id: i64) -> bool {
    ids.binary_search(&id).is_ok()
}
fn unique(mut ids: Vec<i64>) -> Vec<i64> {
    ids.sort_unstable();
    ids.dedup();
    ids
}

// Место строки на странице: сначала записи с меньшей группой, потом порядок текста и номера.
#[derive(Clone, Copy, PartialEq)]
enum Order {
    Newest,
    Name,
}
type Key<'a> = (bool, &'a [u8], i64);

// Как COLLATE NOCASE у SQLite: регистр только у латиницы, сравнение до нулевого байта, затем длина.
fn nocase(a: &[u8], b: &[u8]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (x.to_ascii_lowercase(), y.to_ascii_lowercase());
        if x != y {
            return x.cmp(&y);
        }
        if x == 0 {
            break;
        }
    }
    a.len().cmp(&b.len())
}
impl Order {
    fn cmp(self, a: Key<'_>, b: Key<'_>) -> Ordering {
        a.0.cmp(&b.0).then_with(|| match self {
            Self::Newest => b.1.cmp(a.1).then(b.2.cmp(&a.2)),
            Self::Name => nocase(a.1, b.1).then(a.2.cmp(&b.2)),
        })
    }
}

// Считает все строки и хранит только те, что могут попасть на страницу.
struct Top {
    order: Order,
    keep: usize,
    total: i64,
    rows: Vec<(bool, Vec<u8>, i64)>,
    // После первой уборки последняя строка страницы отсекает остальные без копирования текста.
    full: bool,
}
impl Top {
    fn new(order: Order, f: &Filter<'_>) -> Self {
        let keep = f.page.limit.saturating_add(f.page.offset);
        Self {
            order,
            keep: usize::try_from(keep).unwrap_or(usize::MAX),
            total: 0,
            rows: Vec::new(),
            full: false,
        }
    }
    fn add(&mut self, later: bool, text: ValueRef<'_>, id: i64) -> Result<()> {
        self.total += 1;
        let text = text.as_bytes()?;
        if self.full {
            let last = &self.rows[self.keep - 1];
            if self
                .order
                .cmp((later, text, id), (last.0, &last.1, last.2))
                .is_gt()
            {
                return Ok(());
            }
        }
        self.rows.push((later, text.to_vec(), id));
        if self.rows.len() >= self.keep.saturating_mul(2).max(64) {
            self.trim();
            self.full = self.rows.len() == self.keep;
        }
        Ok(())
    }
    fn trim(&mut self) {
        let order = self.order;
        self.rows
            .sort_unstable_by(|a, b| order.cmp((a.0, &a.1, a.2), (b.0, &b.1, b.2)));
        self.rows.truncate(self.keep);
    }
    fn page(mut self, f: &Filter<'_>) -> (i64, String) {
        self.trim();
        let skip = usize::try_from(f.page.offset).unwrap_or(usize::MAX);
        let ids: Vec<_> = self.rows.iter().skip(skip).map(|r| r.2).collect();
        (self.total, json_ids(&ids))
    }
}

// Запросы из одних индексов: ни один не открывает саму запись.
const DEALS_OF_CONTACTS: &str = "SELECT d.id FROM json_each(@ids) hit CROSS JOIN deals d ON d.contact_id=hit.value WHERE d.deleted_at IS NULL";
const DEALS_OF_COMPANIES: &str = "SELECT d.id FROM json_each(@ids) hit CROSS JOIN deals d ON d.company_id=hit.value WHERE d.deleted_at IS NULL";
const DEALS_LINKED: &str = "SELECT dc.deal_id FROM json_each(@ids) hit CROSS JOIN deal_contacts dc ON dc.contact_id=hit.value";
const CONTACTS_OF_COMPANIES: &str =
    "SELECT c.id FROM json_each(@ids) hit CROSS JOIN contacts c ON c.company_id=hit.value";
// Порядок выдачи, как у Order. Второй столбец — запись идёт во второй группе.
const NEWEST_DEALS: &str = "SELECT d.id,s.kind<>'active' FROM deals d INDEXED BY idx_deals_updated_live CROSS JOIN stages s ON s.id=d.stage_id WHERE d.deleted_at IS NULL ORDER BY d.updated_at DESC,d.id DESC";
const NAMED_CONTACTS: &str = "SELECT id,0 FROM contacts INDEXED BY idx_contacts_name_live WHERE deleted_at IS NULL ORDER BY name COLLATE NOCASE,id";
const NAMED_COMPANIES: &str = "SELECT id,0 FROM companies INDEXED BY idx_companies_name_live WHERE deleted_at IS NULL ORDER BY name COLLATE NOCASE,id";

// С такого числа найденных записей порядок берём из индекса. Меньше — прочитать сами записи дешевле.
const WIDE: usize = if cfg!(test) { 20 } else { 500 };

/// Индексы порядка создаются вместе. На заполненном диске их может не быть (schema::prepare).
fn ordered(db: &Connection) -> Result<bool> {
    db.prepare_cached(
        "SELECT 1 FROM sqlite_schema WHERE type='index' AND name='idx_deals_updated_live'",
    )?
    .exists([])
}

struct Matches<'a> {
    f: &'a Filter<'a>,
    deals: &'a [i64],
    contacts: &'a [i64],
    companies: &'a [i64],
    // Порядок выдачи берём из индексов schema/search_order.sql: они есть, и фильтров страницы нет.
    indexed: bool,
    // Идти от видимых сотруднику записей, а не от найденных: первых заметно меньше.
    near: bool,
}

pub(super) fn run(f: &Filter<'_>, text: &str) -> Result<(Terms, Matched)> {
    let (db, p) = (f.db, f.p);
    let mut types = Vec::new();
    if f.want("deals") {
        types.push("deal")
    }
    if f.want("deals") || f.want("contacts") {
        types.extend(p.search_types(Search::Contact, false))
    }
    types.extend(p.search_types(Search::Company, false));
    let mut types = selected(&types);
    let terms = Terms::parse(text).typos(db, &types)?;
    let exact = terms.fts().1;
    if exact && f.want("contacts") {
        types.push("contact_name")
    }
    if exact && f.want("companies") {
        types.push("company_name")
    }
    let mut hits = terms.hits(db, &types)?;
    hits.drop_deleted(db)?;
    let (contact, company) = if p.can(SEE_CONTACT_DETAILS) {
        ("contact_details", "company_details")
    } else {
        ("contact", "company")
    };
    let mut m = Matches {
        f,
        deals: hits.ids("deal"),
        contacts: hits.ids(contact),
        companies: hits.ids(company),
        indexed: f.free() && ordered(db)?,
        near: false,
    };
    m.near = m.near()?;
    let mut out = Matched::default();
    if f.want("deals") {
        (out.totals[0], out.deals) = m.deals()?;
    }
    if (f.want("contacts") || f.want("companies"))
        && (!m.contacts.is_empty() || !m.companies.is_empty())
    {
        let companies = m.visible_companies()?;
        let named = |kind| exact.then(|| hits.ids(kind));
        if f.want("contacts") {
            (out.totals[1], out.contacts) = m.contacts(&companies, named("contact_name"))?;
        }
        if f.want("companies") {
            (out.totals[2], out.companies) = m.companies(&companies, named("company_name"))?;
        }
    }
    Ok((terms, out))
}

impl Matches<'_> {
    // У менеджера с доступом «только свои» четыре тысячи сделок, а слово находит пятьдесят тысяч записей. Число
    // видимых сделок узнаём по индексу и не дальше половины найденного.
    fn near(&self) -> Result<bool> {
        let found = self.deals.len() + self.contacts.len() + self.companies.len();
        let indexed = self.indexed && self.f.p.can(SEE_CONTACT_DETAILS);
        if indexed || self.f.p.sees_all_deals() || found < 500 {
            return Ok(false);
        }
        let limit = (found / 2) as i64;
        let mut seen = 0;
        self.f.each(
            &format!(
                "SELECT count(*) FROM (SELECT 1 FROM deals d WHERE d.deleted_at IS NULL AND {} LIMIT @limit)",
                self.f.p.row_sql(Record::Deal, "d")
            ),
            &[("@limit", &limit)],
            |r| {
                seen = r.get(0)?;
                Ok(())
            },
        )?;
        Ok(seen < limit)
    }

    /// Номера, которые запрос находит по списку @ids.
    fn linked(&self, sql: &str, ids: &[i64], out: &mut Vec<i64>) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.f.each(sql, &[("@ids", &json_ids(ids))], |r| {
            out.push(r.get(0)?);
            Ok(())
        })
    }

    /// Номера, которые отдаёт запрос из одних индексов.
    fn listed(&self, sql: &str) -> Result<Vec<i64>> {
        let mut out = Vec::new();
        self.f.each(sql, &[], |r| {
            out.push(r.get(0)?);
            Ok(())
        })?;
        Ok(unique(out))
    }

    /// Все найденные сделки, которые видит сотрудник.
    fn visible_deals(&self) -> Result<Vec<i64>> {
        let p = self.f.p;
        let mut ids = self.deals.to_vec();
        self.linked(DEALS_OF_CONTACTS, self.contacts, &mut ids)?;
        self.linked(DEALS_OF_COMPANIES, self.companies, &mut ids)?;
        ids = unique(ids);
        // В таблице связей нет отметки корзины. Почти все её сделки уже найдены выше, проверяем остальные.
        let mut rest = Vec::new();
        self.linked(DEALS_LINKED, self.contacts, &mut rest)?;
        rest.retain(|&id| !has(&ids, id));
        self.linked(
            "SELECT d.id FROM json_each(@ids) hit CROSS JOIN deals d ON d.id=hit.value WHERE d.deleted_at IS NULL",
            &unique(rest),
            &mut ids,
        )?;
        ids = unique(ids);
        if !p.sees_all_deals() {
            let seen = self.listed(&format!(
                "SELECT d.id FROM deals d WHERE d.deleted_at IS NULL AND {}",
                p.row_sql(Record::Deal, "d")
            ))?;
            ids.retain(|&id| has(&seen, id));
        }
        Ok(ids)
    }

    /// Все найденные контакты, которые видит сотрудник. В самом указателе удалённых записей нет.
    fn visible_contacts(&self, companies: &[i64]) -> Result<Vec<i64>> {
        let mut rest = Vec::new();
        self.linked(CONTACTS_OF_COMPANIES, companies, &mut rest)?;
        rest.retain(|&id| !has(self.contacts, id));
        if !rest.is_empty() {
            let trash = self.listed(
                "SELECT id FROM contacts INDEXED BY idx_contacts_trash WHERE deleted_at>''",
            )?;
            rest.retain(|&id| !has(&trash, id));
        }
        rest.extend(self.contacts);
        self.seen(Record::Contact, unique(rest))
    }

    fn seen(&self, kind: Record, mut ids: Vec<i64>) -> Result<Vec<i64>> {
        if !ids.is_empty()
            && let Some(sql) = self.f.p.entity_ids_sql(kind)
        {
            let seen = self.listed(&sql)?;
            ids.retain(|&id| has(&seen, id));
        }
        Ok(ids)
    }

    /// Страница из найденных номеров: идём по индексу в порядке выдачи, пока она не наберётся.
    /// Запрос отдаёт номер и признак второй группы. first — сколько записей в первой группе, если известно.
    fn walk(&self, sql: &str, ids: &[i64], named: Option<&[i64]>) -> Result<String> {
        let f = self.f;
        let need =
            usize::try_from(f.page.limit.saturating_add(f.page.offset)).unwrap_or(usize::MAX);
        let first = named.map(|named| ids.iter().filter(|&&id| has(named, id)).count());
        let (mut left, mut groups) = (ids.len(), [Vec::new(), Vec::new()]);
        if need > 0 && left > 0 {
            f.until(sql, &[], |r| {
                let id = r.get(0)?;
                if !has(ids, id) {
                    return Ok(false);
                }
                left -= 1;
                let later = r.get::<_, bool>(1)? || named.is_some_and(|named| !has(named, id));
                let group = &mut groups[usize::from(later)];
                if group.len() < need {
                    group.push(id);
                }
                let [a, b] = [groups[0].len(), groups[1].len()];
                Ok(left == 0 || a == need || first == Some(a) && a + b >= need)
            })?;
        }
        let skip = usize::try_from(f.page.offset).unwrap_or(usize::MAX);
        let page: Vec<_> = groups.concat().into_iter().take(need).skip(skip).collect();
        Ok(json_ids(&page))
    }

    fn deals(&self) -> Result<(i64, Vec<Value>)> {
        let f = self.f;
        if self.indexed {
            let ids = self.visible_deals()?;
            if ids.len() >= WIDE {
                let page = self.walk(NEWEST_DEALS, &ids, None)?;
                return Ok((ids.len() as i64, self.deal_rows(&page)?));
            }
            let mut top = Top::new(Order::Newest, f);
            f.each(
                "SELECT d.id,s.kind<>'active',d.updated_at FROM json_each(@ids) hit CROSS JOIN deals d ON d.id=hit.value JOIN stages s ON s.id=d.stage_id",
                &[("@ids", &json_ids(&ids))],
                |r| top.add(r.get(1)?, r.get_ref(2)?, r.get(0)?),
            )?;
            let (total, page) = top.page(f);
            return Ok((total, self.deal_rows(&page)?));
        }
        let mut top = Top::new(Order::Newest, f);
        let scope = f.deals();
        let extra = f.extra("d", "updated_at");
        if self.near {
            let mut links =
                f.db.prepare_cached("SELECT contact_id FROM deal_contacts WHERE deal_id=?")?;
            let mut linked = |deal: i64| -> Result<bool> {
                let mut rows = links.query([deal])?;
                while let Some(r) = rows.next()? {
                    if has(self.contacts, r.get(0)?) {
                        return Ok(true);
                    }
                }
                Ok(false)
            };
            let listed = |ids: &[i64], id: Option<i64>| id.is_some_and(|id| has(ids, id));
            // CROSS JOIN не даёт начать с этапов: тогда прочитались бы сделки всей воронки.
            f.each(
                &format!("SELECT d.id,s.kind<>'active',d.updated_at,d.contact_id,d.company_id FROM deals d CROSS {scope}{extra}"),
                &[],
                |r| {
                    let id = r.get(0)?;
                    if has(self.deals, id)
                        || listed(self.contacts, r.get(3)?)
                        || listed(self.companies, r.get(4)?)
                        || (!self.contacts.is_empty() && linked(id)?)
                    {
                        top.add(r.get(1)?, r.get_ref(2)?, id)?
                    }
                    Ok(())
                },
            )?;
        } else {
            let mut ids = self.deals.to_vec();
            for (sql, from) in [
                (DEALS_OF_CONTACTS, self.contacts),
                (DEALS_LINKED, self.contacts),
                (DEALS_OF_COMPANIES, self.companies),
            ] {
                self.linked(sql, from, &mut ids)?
            }
            let ids = json_ids(&unique(ids));
            f.each(
                &format!("SELECT d.id,s.kind<>'active',d.updated_at FROM json_each(@ids) hit CROSS JOIN deals d ON d.id=hit.value {scope}{extra}"),
                &[("@ids", &ids)],
                |r| top.add(r.get(1)?, r.get_ref(2)?, r.get(0)?),
            )?;
        }
        let (total, page) = top.page(f);
        Ok((total, self.deal_rows(&page)?))
    }

    fn deal_rows(&self, page: &str) -> Result<Vec<Value>> {
        let f = self.f;
        let mut rows = f.rows(
            &format!("SELECT {DEAL},co.id match_by,c.id match_contact FROM json_each(@page) hit CROSS JOIN deals d ON d.id=hit.value {DEAL_JOINS} ORDER BY hit.key"),
            &[("@page", &page)],
        )?;
        for row in &mut rows {
            let listed = |ids: &[i64], key: &str| row[key].as_i64().is_some_and(|id| has(ids, id));
            let by = if listed(self.deals, "id") {
                "deal"
            } else if listed(self.companies, "match_by") {
                "company"
            } else if listed(self.contacts, "match_contact") {
                "contact"
            } else {
                "linked"
            };
            let contact = linked_name(f.db, self.contacts, row["id"].as_i64().unwrap_or(0))?;
            row["match_by"] = by.into();
            row["match_contact"] = contact.into();
        }
        Ok(rows)
    }

    fn visible_companies(&self) -> Result<Vec<i64>> {
        self.seen(Record::Company, self.companies.to_vec())
    }

    // named — записи, где слово стоит в самом имени: они идут первыми.
    fn contacts(&self, companies: &[i64], named: Option<&[i64]>) -> Result<(i64, Vec<Value>)> {
        let (f, p) = (self.f, self.f.p);
        if self.indexed && p.can(SEE_CONTACT_DETAILS) {
            let ids = self.visible_contacts(companies)?;
            if ids.len() >= WIDE {
                let page = self.walk(NAMED_CONTACTS, &ids, named)?;
                return Ok((ids.len() as i64, self.contact_rows(&page)?));
            }
        }
        let mut top = Top::new(Order::Name, f);
        let later = |id| named.is_some_and(|ids| !has(ids, id));
        let name = p.masked_name_sql("c.name");
        let rule = p.row_sql(Record::Contact, "c");
        let filters = format!(
            "{}{}",
            f.extra("c", "created_at"),
            f.of_deals(Record::Contact)
        );
        if self.near && rule != "1" {
            f.each(
                &format!(
                    "SELECT c.id,{name},c.company_id FROM contacts c WHERE c.deleted_at IS NULL AND {}{filters}",
                    p.list_sql(Record::Contact, "c")
                ),
                &[],
                |r| {
                    let id = r.get(0)?;
                    if has(self.contacts, id)
                        || r.get::<_, Option<i64>>(2)?.is_some_and(|id| has(companies, id))
                    {
                        top.add(later(id), r.get_ref(1)?, id)?
                    }
                    Ok(())
                },
            )?;
        } else {
            let mut ids = self.contacts.to_vec();
            self.linked(CONTACTS_OF_COMPANIES, companies, &mut ids)?;
            f.each(
                &format!("SELECT c.id,{name} FROM json_each(@ids) hit CROSS JOIN contacts c ON c.id=hit.value WHERE c.deleted_at IS NULL AND {rule}{filters}"),
                &[("@ids", &json_ids(&unique(ids)))],
                |r| {
                    let id = r.get(0)?;
                    top.add(later(id), r.get_ref(1)?, id)
                },
            )?;
        }
        let (total, page) = top.page(f);
        Ok((total, self.contact_rows(&page)?))
    }

    fn contact_rows(&self, page: &str) -> Result<Vec<Value>> {
        let (f, p) = (self.f, self.f.p);
        f.rows(
            &format!(
                "SELECT {CONTACT} FROM json_each(@page) hit CROSS JOIN contacts c ON c.id=hit.value
 LEFT JOIN companies co ON co.id=c.company_id AND co.deleted_at IS NULL AND {} ORDER BY hit.key",
                p.row_sql(Record::Company, "co")
            ),
            &[("@page", &page)],
        )
    }

    fn companies(&self, visible: &[i64], named: Option<&[i64]>) -> Result<(i64, Vec<Value>)> {
        let f = self.f;
        if self.indexed && f.p.can(SEE_CONTACT_DETAILS) && visible.len() >= WIDE {
            let page = self.walk(NAMED_COMPANIES, visible, named)?;
            return Ok((visible.len() as i64, self.company_rows(&page)?));
        }
        let mut top = Top::new(Order::Name, f);
        f.each(
            &format!(
                "SELECT companies.id,{} FROM json_each(@ids) hit CROSS JOIN companies ON companies.id=hit.value WHERE companies.deleted_at IS NULL{}{}",
                f.p.masked_name_sql("companies.name"),
                f.extra("companies", "created_at"),
                f.of_deals(Record::Company)
            ),
            &[("@ids", &json_ids(visible))],
            |r| {
                let id = r.get(0)?;
                top.add(named.is_some_and(|ids| !has(ids, id)), r.get_ref(1)?, id)
            },
        )?;
        let (total, page) = top.page(f);
        Ok((total, self.company_rows(&page)?))
    }

    fn company_rows(&self, page: &str) -> Result<Vec<Value>> {
        let f = self.f;
        f.rows(
            &format!(
                "SELECT {COMPANY},{} FROM json_each(@page) hit CROSS JOIN companies ON companies.id=hit.value ORDER BY hit.key",
                f.company_counts()
            ),
            &[("@page", &page)],
        )
    }
}

/// Имя первого найденного контакта среди связанных со сделкой.
fn linked_name(db: &Connection, found: &[i64], deal: i64) -> Result<Option<String>> {
    if found.is_empty() {
        return Ok(None);
    }
    let mut stmt = db.prepare_cached(
        "SELECT contact_id FROM deal_contacts WHERE deal_id=? ORDER BY contact_id",
    )?;
    let mut rows = stmt.query([deal])?;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        if has(found, id) {
            return db
                .prepare_cached("SELECT name FROM contacts WHERE id=? AND deleted_at IS NULL")?
                .query_row([id], |r| r.get(0))
                .optional();
        }
    }
    Ok(None)
}
