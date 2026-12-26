use super::*;
use query::digits;
use std::sync::LazyLock;

fn number(q: &Query, k: &str, fallback: i64) -> Option<i64> {
    let s = q.string(k);
    if s.is_empty() {
        Some(fallback)
    } else {
        positive(&s)
    }
}

impl Read<'_> {
    pub(super) fn list(&mut self, q: &Query) -> Result<JsonResponse> {
        let invalid = || error(400, "Проверьте параметры списка");
        let entities: &[Entity] = match q.text("kind", 20).as_str() {
            "contact" => &[Entity::Contact],
            "company" => &[Entity::Company],
            "all" => &[Entity::Contact, Entity::Company],
            _ => return Ok(invalid()),
        };
        let (Some(page @ 1..=100000), Some(size @ (25 | 50 | 100))) =
            (number(q, "page", 1), number(q, "page_size", 50))
        else {
            return Ok(invalid());
        };
        self.page(Page {
            limit: size,
            offset: (page - 1) * size,
        });
        let mut filters = vec!["r.deleted_at IS NULL"];
        let owner = q.string("owner_id");
        match owner.as_str() {
            "" => (),
            "unassigned" => filters.push("r.owner_id IS NULL"),
            s if digits(s) => {
                self.bind("owner", s.parse::<f64>().unwrap());
                filters.push("r.owner_id=@owner")
            }
            _ => return Ok(invalid()),
        }
        if !q.string("tag").is_empty() {
            self.bind("tag", q.text("tag", 120));
            filters.push("has_entity_tag(r.tags,@tag)");
        }
        static DAY: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"(?-u)^\d{4}-\d{2}-\d{2}$").unwrap());
        let from = q.string("created_from");
        let to = q.string("created_to");
        if (!from.is_empty() && !DAY.is_match(&from))
            || (!to.is_empty() && (!DAY.is_match(&to) || from > to))
        {
            return Ok(invalid());
        }
        if !from.is_empty() {
            self.bind("from", from);
            filters.push("date(r.created_at)>=@from")
        }
        if !to.is_empty() {
            self.bind("to", to);
            filters.push("date(r.created_at)<=@to")
        }
        let preset = q.string("preset");
        if !matches!(preset.as_str(), "" | "no_deals" | "no_tasks" | "overdue") {
            return Ok(invalid());
        }
        let mut total = 0;
        let mut keys = vec![];
        let mut projections = vec![];
        for &e in entities {
            let k = e.record();
            if !self.policy.may_list(k) {
                return Ok(forbidden());
            }
            let search = self.search_entity(e, &q.text("q", 120))?;
            let source = self.source(k, "r", !owner.is_empty() || !search.is_empty());
            let name = e.name();
            let from = format!(
                "FROM {source} WHERE {} AND {} {}{search}",
                filters.join(" AND "),
                self.policy.list_sql(k, "r"),
                self.preset(e, &preset)
            );
            total += self.count(&from)?;
            keys.push(format!(
                "SELECT r.id AS id,r.created_at AS created_at,'{name}' _kind {from}"
            ));
            let (company, fields, join) = match e {
                Entity::Contact => (
                    "co.id company_id,COALESCE(co.name,'') company_name",
                    "r.phone || CASE WHEN r.phone<>'' AND r.work_phone<>'' THEN ', ' ELSE '' END || r.work_phone phone,r.email,'' website,r.position",
                    format!(
                        "LEFT JOIN companies co ON co.id=r.company_id AND co.deleted_at IS NULL AND {}",
                        self.policy.row_sql(Record::Company, "co")
                    ),
                ),
                Entity::Company => (
                    "NULL company_id,'' company_name",
                    "r.phone,r.email,r.website,'' position",
                    String::new(),
                ),
            };
            projections.push(format!("SELECT r.id,r.name,{company},r.owner_id,COALESCE(u.name,'') owner_name,{fields},r.tags,r.created_at,
                (SELECT json_group_object(v.field_id,v.value) FROM custom_field_values v JOIN custom_fields f ON f.id=v.field_id AND f.entity_type='{name}' WHERE v.entity_id=r.id) custom_values,
                '{name}' _kind FROM {} r {join} LEFT JOIN users u ON u.id=r.owner_id WHERE r.id IN (SELECT id FROM page WHERE _kind='{name}')",k.table()));
        }
        // При одинаковых дате и номере UNION ALL в Node ставит контакт первым.
        // Свои поля и компанию присоединяем только к видимой странице.
        let order = "ORDER BY created_at DESC,id DESC,_kind DESC";
        let sql = format!(
            "WITH page AS MATERIALIZED ({} {order} LIMIT @limit OFFSET @offset) SELECT * FROM ({}) {order}",
            keys.join(" UNION ALL "),
            projections.join(" UNION ALL ")
        );
        let items = self
            .page_rows(&sql, q)?
            .into_iter()
            .map(|item| {
                let kind = if item["_kind"] == "contact" {
                    Kind::Contact
                } else {
                    Kind::Company
                };
                self.policy.present(kind, item)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(ok(
            json!({"items":items,"total":total,"page":page,"page_size":size,"pages":((total+size-1)/size).max(1)}),
        ))
    }

    fn preset(&self, e: Entity, preset: &str) -> String {
        if preset.is_empty() {
            return String::new();
        }
        let d = self.policy.row_sql(Record::Deal, "d");
        let t = self.policy.row_sql(Record::Task, "t");
        let name = e.name();
        let due = if preset == "overdue" {
            "AND t.due_at IS NOT NULL AND julianday(t.due_at)<julianday('now')"
        } else {
            ""
        };
        let open = format!("t.deleted_at IS NULL AND t.completed_at IS NULL AND {t} {due}");
        let mut paths = vec![format!("deals d INDEXED BY idx_deals_{name}_live")];
        if e == Entity::Contact {
            paths.push("deal_contacts dc INDEXED BY idx_deal_contacts_contact CROSS JOIN deals d ON d.id=dc.deal_id".into())
        }
        let mut conditions = vec![];
        if preset != "no_deals" {
            conditions.push(format!(
                "EXISTS(SELECT 1 FROM tasks t WHERE t.{name}_id=r.id AND {open})"
            ))
        }
        for (i, path) in paths.iter().enumerate() {
            let alias = if i == 0 { "d" } else { "dc" };
            let filter = format!("{alias}.{name}_id=r.id AND d.deleted_at IS NULL AND {d}");
            conditions.push(if preset=="no_deals"{format!("EXISTS(SELECT 1 FROM {path} WHERE {filter})")}else{
                format!("EXISTS(SELECT 1 FROM {path} CROSS JOIN tasks t ON t.deal_id=d.id WHERE {filter} AND {open})")
            });
        }
        format!(
            "AND {} ({})",
            if preset == "overdue" { "" } else { "NOT" },
            conditions.join(" OR ")
        )
    }

    pub(super) fn trash(&mut self, q: &Query, task: bool) -> Result<JsonResponse> {
        let (k, kind, select, scope) = if task {
            (
                Record::Task,
                Kind::Task,
                format!(
                    "SELECT r.id,r.title name,r.deleted_at,r.owner_id,dv.id deal_id,u.name owner_name FROM tasks r LEFT JOIN users u ON u.id=r.owner_id LEFT JOIN deals dv ON dv.id=r.deal_id AND dv.deleted_at IS NULL AND {}",
                    self.policy.row_sql(Record::Deal, "dv")
                ),
                self.policy.list_sql(Record::Task, "r"),
            )
        } else {
            let e = match q.text("kind", 20).as_str() {
                "contact" => Entity::Contact,
                "company" => Entity::Company,
                _ => return Ok(error(400, "Неизвестный тип записи")),
            };
            let k = e.record();
            (
                k,
                e.kind(),
                format!("SELECT r.id,r.name,r.deleted_at FROM {} r", k.table()),
                format!("r.merged_into IS NULL AND {}", self.policy.row_sql(k, "r")),
            )
        };
        let page = q.page(500, 500);
        self.page(page);
        let source = if task {
            self.source(k, "r", false)
        } else {
            format!(
                "(SELECT id FROM users UNION ALL SELECT NULL) owners CROSS JOIN {} r ON r.owner_id IS owners.id",
                k.table()
            )
        };
        let from = format!("FROM {source} WHERE r.deleted_at IS NOT NULL AND {scope}");
        let total = self.count(&from)?;
        let rows=self.rows(&format!("{select} WHERE r.id IN (SELECT r.id {from} ORDER BY r.deleted_at DESC,r.id DESC LIMIT @limit OFFSET @offset) ORDER BY r.deleted_at DESC,r.id DESC"))?;
        Ok(page_response(
            self.policy.present_all(kind, rows)?,
            total,
            Some(page),
        ))
    }
}

pub(crate) fn api_preset(
    db: &Connection,
    policy: &Policy<'_>,
    kind: Record,
    preset: &str,
) -> String {
    let read = Read {
        db,
        policy,
        params: vec![],
    };
    read.preset(
        if kind == Record::Contact {
            Entity::Contact
        } else {
            Entity::Company
        },
        preset,
    )
}

pub(crate) fn api_search(
    db: &Connection,
    policy: &Policy<'_>,
    kind: Record,
    text: &str,
    condition: &mut String,
) -> Result<Vec<(String, Param)>> {
    let mut read = Read {
        db,
        policy,
        params: vec![],
    };
    let e = if kind == Record::Contact {
        Entity::Contact
    } else {
        Entity::Company
    };
    condition.push_str(&read.search_entity(e, text)?);
    // В обычном списке @wanted нужен ещё и для ранжирования, в v4 порядок по id.
    read.params.retain(|(name, _)| name != "@wanted");
    Ok(read.params)
}

impl Read<'_> {
    pub(super) fn search_entity(&mut self, e: Entity, asked: &str) -> Result<String> {
        use crate::{
            access::present::{Search, search_nothing},
            sql::search::terms::{Terms, selected},
        };
        let asked = asked.trim_matches(crate::space);
        if asked.is_empty() {
            return Ok(String::new());
        }
        let text = self.policy.search_terms(asked);
        self.bind("wanted", text.clone());
        if search_nothing(asked, &text) {
            return Ok(" AND r.id IN (SELECT NULL WHERE 0)".into());
        }
        let mut types = self.policy.search_types(Search::Company, false);
        if e == Entity::Contact {
            types.extend(self.policy.search_types(Search::Contact, false))
        }
        let types = selected(&types);
        let sq = Terms::parse(&text).typos(self.db, &types)?;
        let hits = sq.hits(self.db, &types)?;
        let companies = hits.get(types[0]);
        if e == Entity::Company {
            self.bind("companiesFound", companies);
            return Ok(" AND r.id IN (SELECT value FROM json_each(@companiesFound))".into());
        }
        self.bind("contactsFound", hits.get(types[1]));
        // При пустой выборке компаний UNION только дублирует временное
        // дерево, которое SQLite уже строит для IN.
        if companies == "[]" {
            return Ok(" AND r.id IN (SELECT value FROM json_each(@contactsFound))".into());
        }
        self.bind("companyCandidates", companies);
        self.bind("contactWords", json!(sq.words).to_string());
        // Сначала триграммы компании, затем проверка по самому имени. Сайт,
        // тег или своё поле компании сами по себе не должны найти её контакт.
        Ok(format!(
            " AND r.id IN (SELECT value FROM json_each(@contactsFound)
 UNION SELECT hc.id FROM contacts hc WHERE hc.company_id IN (
 SELECT sco.id FROM companies sco WHERE sco.id IN (SELECT value FROM json_each(@companyCandidates))
 AND sco.deleted_at IS NULL AND {} AND words_match({},@contactWords)))",
            self.policy.list_sql(Record::Company, "sco"),
            self.policy.masked_name_sql("sco.name")
        ))
    }
}
