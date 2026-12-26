use super::*;
use leads::{num, text};
use std::collections::HashMap;

#[derive(serde::Serialize)]
struct Card {
    id: i64,
    name: Value,
    responsible_user_id: Value,
    group_id: i64,
    created_by: i64,
    updated_by: i64,
    created_at: Option<i64>,
    updated_at: Option<i64>,
    is_deleted: bool,
    custom_fields_values: Option<Vec<Field>>,
    account_id: i64,
    _embedded: Related,
    #[serde(skip_serializing_if = "Option::is_none")]
    first_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_name: Option<String>,
}

#[derive(serde::Serialize)]
struct Related {
    tags: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    companies: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    leads: Option<Vec<Value>>,
}

#[derive(serde::Serialize)]
#[serde(untagged)]
enum Field {
    Standard {
        field_id: (),
        field_name: &'static str,
        field_code: Option<&'static str>,
        field_type: &'static str,
        values: Vec<Value>,
    },
    Custom(Value),
}

fn standard(row: &Value, contact: bool) -> Vec<Field> {
    let mut fields = Vec::new();
    let mut add =
        |code: Option<&'static str>, name: &'static str, kind: &'static str, values: Vec<Value>| {
            if !values.is_empty() {
                fields.push(Field::Standard {
                    field_id: (),
                    field_name: name,
                    field_code: code,
                    field_type: kind,
                    values,
                });
            }
        };
    let single = |k: &str| {
        if text(&row[k]).is_empty() {
            vec![]
        } else {
            vec![json!({"value":row[k]})]
        }
    };
    if contact {
        add(Some("POSITION"), "Должность", "text", single("position"));
    }
    let mut phones = vec![];
    for (field, code) in [
        ("phone", if contact { "MOB" } else { "WORK" }),
        ("work_phone", "WORK"),
    ] {
        if !text(&row[field]).is_empty() && (contact || field == "phone") {
            phones.push(json!({"value":row[field],"enum_code":code}));
        }
    }
    add(Some("PHONE"), "Телефон", "multitext", phones);
    let emails = ["email", "email2", "email3"]
        .into_iter()
        .flat_map(|k| text(&row[k]).split(|c| crate::space(c) || matches!(c, ',' | ';')))
        .filter(|s| !s.is_empty())
        .map(|s| json!({"value":s,"enum_code":"WORK"}))
        .collect();
    add(Some("EMAIL"), "Email", "multitext", emails);
    if !contact {
        add(Some("WEB"), "Web", "url", single("website"));
        add(Some("ADDRESS"), "Адрес", "textarea", single("address"));
    }
    add(None, "Примечание", "text", single("notes"));
    fields
}

impl Context<'_> {
    pub(super) fn people(&self, r: &Input, kind: Record, id: Option<i64>) -> Result<JsonResponse> {
        let contact = kind == Record::Contact;
        let table = kind.table();
        if let Some(id) = id {
            let scope = self.p.row_sql(kind, "r");
            let sql = format!(
                "SELECT r.* FROM {table} r WHERE r.id=@id AND r.deleted_at IS NULL AND {scope}"
            );
            let rows = self.rows(&sql, &[("@id", &id)])?;
            return Ok(match self.people_out(r, contact, rows)?.pop() {
                Some(row) => ok(row),
                None if self.p.personal_key() => error(
                    404,
                    if contact {
                        "Контакт не найден"
                    } else {
                        "Компания не найдена"
                    },
                ),
                None => empty(),
            });
        }
        let Some(page) = Page::parse(r) else {
            return Ok(error(400, "Проверьте пагинацию"));
        };
        let (condition, bind) = match self.people_query(r, kind)? {
            Ok(query) => query,
            Err(refusal) => return Ok(refusal),
        };
        let total = if r.with_total() {
            let sql = format!("SELECT COUNT(*) n FROM {table} r WHERE {condition}");
            Some(num(&self.select(&sql, &bind, &[])?[0]["n"]))
        } else {
            None
        };
        let sql = format!(
            "SELECT r.* FROM {table} r WHERE {condition} ORDER BY r.id LIMIT @count OFFSET @offset"
        );
        let mut rows = self.select(
            &sql,
            &bind,
            &[("@count", &(page.limit + 1)), ("@offset", &page.offset)],
        )?;
        let more = rows.len() > page.limit as usize;
        rows.truncate(page.limit as usize);
        let items = self.people_out(r, contact, rows)?;
        Ok(page.page(table, items, total, more))
    }

    /// Условие над таблицей под псевдонимом r и его параметры.
    pub(super) fn people_query(
        &self,
        r: &Input,
        kind: Record,
    ) -> Result<std::result::Result<(String, Params), JsonResponse>> {
        let f = &r.args["filter"];
        let preset = f["preset"].text();
        if !matches!(preset, "" | "no_tasks" | "no_deals" | "overdue") {
            return Ok(Err(error(400, "Проверьте фильтр")));
        }
        let mut condition = format!(
            "r.deleted_at IS {}NULL AND {} {}",
            if r.with("only_deleted") { "NOT " } else { "" },
            self.p.list_sql(kind, "r"),
            crate::entities::api_preset(self.db, self.p, kind, preset)
        );
        let mut bind: Params = vec![];
        for (src, name, column) in [
            ("id", "@ids", "id"),
            ("responsible_user_id", "@owners", "owner_id"),
        ] {
            if src == "responsible_user_id" && f[src].strings().contains(&"unassigned".to_owned()) {
                condition.push_str(" AND r.owner_id IS NULL");
                continue;
            }
            let values = f[src]
                .ids()
                .into_iter()
                .collect::<indexmap::IndexSet<_>>()
                .into_iter()
                .take(200)
                .collect::<Vec<_>>();
            if !values.is_empty() {
                condition.push_str(&format!(
                    " AND r.{column} IN (SELECT value FROM json_each({name}))"
                ));
                bind.push((name.into(), json!(values).to_string().into()));
            }
        }
        let tags = f["tags"].strings().join(",");
        let tags = tags
            .split(",")
            .map(|s| s.trim_matches(crate::space))
            .filter(|s| !s.is_empty())
            .collect::<indexmap::IndexSet<_>>()
            .into_iter()
            .take(200)
            .collect::<Vec<_>>();
        if !tags.is_empty() {
            condition.push_str(" AND EXISTS (SELECT 1 FROM json_each(@tags) t WHERE has_entity_tag(r.tags,t.value))");
            bind.push(("@tags".into(), json!(tags).to_string().into()));
        }
        for (value, (op, key)) in f["created_at"]
            .range()
            .split('~')
            .zip([(">=", "@from"), ("<=", "@to")])
        {
            if !value.is_empty() {
                condition.push_str(&format!(" AND julianday(r.created_at){op}julianday({key})"));
                bind.push((key.into(), value.to_owned().into()));
            }
        }
        let search = crate::entities::api_search(
            self.db,
            self.p,
            kind,
            &crate::query::truncate(
                crate::query::truncate(r.search(), 200).trim_matches(crate::space),
                120,
            ),
            &mut condition,
        )?;
        bind.extend(search);
        Ok(Ok((condition, bind)))
    }

    fn people_out(&self, r: &Input, contact: bool, rows: Vec<Value>) -> Result<Vec<Card>> {
        if rows.is_empty() {
            return Ok(vec![]);
        }
        let rows = self.p.present_all(
            if contact {
                Kind::Contact
            } else {
                Kind::Company
            },
            rows,
        )?;
        let ids = Value::Array(rows.iter().map(|r| r["id"].clone()).collect()).to_string();
        let mut custom = self.custom_values(if contact { "contact" } else { "company" }, &ids)?;
        // Номер компании, которой сотрудник не видит, рядом с контактом не отдаём.
        let targets = rows.iter().map(|r| num(&r["company_id"]));
        let companies = if contact {
            self.shown(Record::Company, targets)?
        } else {
            Shown::default()
        };
        let include = r.with("leads");
        let mut deals = HashMap::<i64, Vec<Value>>::new();
        if include {
            let scope = self.p.row_sql(Record::Deal, "d");
            let sql = if contact {
                format!(
                    "SELECT dc.contact_id eid,d.id FROM deal_contacts dc INDEXED BY idx_deal_contacts_contact CROSS JOIN deals d ON d.id=dc.deal_id WHERE dc.contact_id IN (SELECT value FROM json_each(@ids)) AND d.deleted_at IS NULL AND {scope}"
                )
            } else {
                format!(
                    "SELECT d.company_id eid,d.id FROM deals d INDEXED BY idx_deals_company_live WHERE d.company_id IN (SELECT value FROM json_each(@ids)) AND d.deleted_at IS NULL AND {scope}"
                )
            };
            for r in self.rows(&sql, &[("@ids", &ids)])? {
                deals
                    .entry(num(&r["eid"]))
                    .or_default()
                    .push(json!({"id":r["id"]}));
            }
        }
        Ok(rows
            .into_iter()
            .map(|mut r| {
                let id = num(&r["id"]);
                let mut fields = standard(&r, contact);
                fields.extend(
                    custom
                        .remove(&id)
                        .unwrap_or_default()
                        .into_iter()
                        .map(Field::Custom),
                );
                let created = unix(self.db, &r["created_at"]);
                let tags = text(&r["tags"])
                    .split(',')
                    .map(|s| s.trim_matches(crate::space))
                    .filter(|s| !s.is_empty())
                    .map(|name| json!({"id":null,"name":name,"color":null}))
                    .collect::<Vec<_>>();
                let company = num(&r["company_id"]);
                let related = contact.then(|| {
                    if companies.has(company) {
                        vec![json!({"id":company})]
                    } else {
                        vec![]
                    }
                });
                Card {
                    id,
                    name: r["name"].take(),
                    responsible_user_id: r["owner_id"].take(),
                    group_id: 0,
                    created_by: 0,
                    updated_by: 0,
                    created_at: created,
                    updated_at: created,
                    is_deleted: false,
                    custom_fields_values: (!fields.is_empty()).then_some(fields),
                    account_id: 1,
                    _embedded: Related {
                        tags,
                        companies: related,
                        leads: include.then(|| deals.remove(&id).unwrap_or_default()),
                    },
                    first_name: contact.then(|| text(&r["first_name"]).to_owned()),
                    last_name: contact.then(|| text(&r["last_name"]).to_owned()),
                }
            })
            .collect())
    }
}
