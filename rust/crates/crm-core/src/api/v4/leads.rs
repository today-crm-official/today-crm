use super::*;
use crate::{deals, space};
use std::collections::HashMap;

fn csv(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

fn deal_filter(db: &Connection, f: &Arg) -> Result<Value> {
    let mut out = json!({});
    let statuses = f["statuses"].entries();
    if !statuses.is_empty() {
        let mut stages = vec![];
        for (_, pair) in statuses {
            if let Some(id) = pair["status_id"].positive() {
                stages.push(id)
            } else if let Some(pid) = pair["pipeline_id"].positive() {
                let mut stmt = db.prepare_cached("SELECT id FROM stages WHERE pipeline_id=?")?;
                for id in stmt.query_map([pid], |r| r.get::<_, i64>(0))? {
                    stages.push(id?);
                }
            }
        }
        if stages.is_empty() {
            stages.push(0)
        }
        out["stageIds"] = json!(stages);
    }
    for (src, dst) in [
        ("responsible_user_id", "owners"),
        ("created_by", "createdBy"),
        ("updated_by", "updatedBy"),
    ] {
        let list = f[src].ids();
        if !list.is_empty() {
            out[dst] = json!(list.iter().map(i64::to_string).collect::<Vec<_>>());
        }
    }
    for (src, dst) in [("from", "priceFrom"), ("to", "priceTo")] {
        let value = &f["price"][src];
        if !value.is_none() && value.string() != "" {
            out[dst] = json!(value.string());
        }
    }
    for k in ["tags", "sources"] {
        let values = f[k].strings();
        if !values.is_empty() {
            out[k] = json!(values);
        }
    }
    let fields = &f["custom_fields"];
    if fields.is_tree() && !fields.is_list() {
        let value = |v: &Arg| match v {
            v if v.is_list() => v.values().map(|v| json!(v.string())).collect(),
            v => json!(v.string()),
        };
        let fields = fields.entries().into_iter();
        out["fields"] = Value::Object(fields.map(|(id, v)| (id.into_owned(), value(v))).collect());
    }
    if f["name"].is_text() {
        out["name"] = json!(f["name"].text());
    }
    if matches!(
        f["preset"].text(),
        "open" | "won" | "lost" | "noTasks" | "overdue"
    ) {
        out["preset"] = json!(f["preset"].text());
    }
    if matches!(f["tasks"].text(), "none" | "open" | "overdue") {
        out["tasks"] = json!(f["tasks"].text());
    }
    Ok(out)
}

const FROM: &str =
    "FROM deals d JOIN stages s ON s.id=d.stage_id JOIN pipelines p ON p.id=s.pipeline_id";
const COLUMNS:&str="d.id,d.name,d.price,d.owner_id,d.stage_id,s.pipeline_id,s.kind,d.company_id,d.contact_id,
    d.source,d.tags,d.description,d.loss_reason,d.created_by,d.updated_by,d.created_at,d.updated_at,
    (SELECT MIN(t.due_at) FROM tasks t WHERE t.deal_id=d.id AND t.deleted_at IS NULL
        AND t.completed_at IS NULL AND t.due_at IS NOT NULL) closest_task,
    (SELECT h.created_at FROM deal_stage_history h WHERE h.deal_id=d.id ORDER BY h.id DESC LIMIT 1) entered";

/// Отбор сделок по параметрам запроса: общий для страницы, счётчика и подсчёта по группам.
pub(super) struct Deals {
    pub q: deals::query::Query,
    pub conditions: String,
    links: Vec<(&'static str, String)>,
}

impl Deals {
    pub(super) fn params(&self) -> Params {
        let links = self.links.iter();
        self.q
            .params()
            .chain(links.map(|(name, list)| (name.to_string(), list.clone().into())))
            .collect()
    }
}

impl Context<'_> {
    pub(super) fn deals_query(
        &self,
        r: &Input,
        (sort, dir): (&str, &str),
    ) -> Result<std::result::Result<Deals, JsonResponse>> {
        let f = &r.args["filter"];
        let pipes = f["pipeline_id"].ids();
        let mut params = Serializer::new(String::new());
        params.append_pair(
            "pipeline_id",
            &if pipes.is_empty() {
                "any".into()
            } else {
                csv(&pipes)
            },
        );
        params.append_pair("q", r.search());
        params.append_pair("ids", &csv(&f["id"].ids()));
        if r.with("only_deleted") {
            params.append_pair("deleted", "1");
        }
        for field in ["created", "updated", "closed"] {
            params.append_pair(
                &format!("{field}_range"),
                &f[&*format!("{field}_at")].range(),
            );
        }
        params.append_pair("filter", &deal_filter(self.db, f)?.to_string());
        params.append_pair("sort", sort).append_pair("dir", dir);
        let params = Query::parse(&params.finish());
        let q = match deals::query::parse(self.db, &params, self.p, &deals::Handler::List)? {
            Ok(q) => q,
            Err(e) if e.status == 404 => return Ok(Err(error(400, "Воронка не найдена"))),
            Err(e) => return Ok(Err(e)),
        };
        // Контакт и компания — расширение today CRM: сделки, где контакт основной
        // или привязан, и сделки компании.
        let mut conditions = q.conditions.clone();
        let mut links = vec![];
        for (field, name, sql) in [
            (
                "contact_id",
                "@contacts",
                " AND (d.contact_id IN (SELECT value FROM json_each(@contacts)) OR d.id IN (SELECT dc.deal_id FROM deal_contacts dc WHERE dc.contact_id IN (SELECT value FROM json_each(@contacts))))",
            ),
            (
                "company_id",
                "@companies",
                " AND d.company_id IN (SELECT value FROM json_each(@companies))",
            ),
        ] {
            let ids = f[field].ids();
            if !ids.is_empty() {
                conditions.push_str(sql);
                links.push((name, json!(ids).to_string()));
            }
        }
        Ok(Ok(Deals {
            q,
            conditions,
            links,
        }))
    }

    pub(super) fn leads(&self, r: &Input, id: Option<i64>) -> Result<JsonResponse> {
        if let Some(id) = id {
            let scope = self.p.row_sql(Record::Deal, "d");
            let sql = format!(
                "SELECT {COLUMNS} {FROM} WHERE d.id=@id AND d.deleted_at IS NULL AND {scope}"
            );
            let rows = self.rows(&sql, &[("@id", &id)])?;
            return Ok(match self.leads_out(r, rows)?.pop() {
                Some(mut row) => {
                    if r.with("communications") {
                        let (items, next) = if self.p.can(crate::access::catalog::SEE_NOTES) {
                            self.lead_communications(id)?
                        } else {
                            (vec![], None)
                        };
                        row["_embedded"]["communications"] = items.into();
                        row["communications_next_before_id"] = next.into();
                    }
                    ok(row)
                }
                None if self.p.personal_key() => error(404, "Сделка не найдена"),
                None => empty(),
            });
        }
        let Some(page) = Page::parse(r) else {
            return Ok(error(400, "Проверьте пагинацию"));
        };
        let order = r.args["order"].entries().into_iter().next();
        let dir = if order.as_ref().is_some_and(|(_, v)| v.text() == "desc") {
            "desc"
        } else {
            "asc"
        };
        let key = order.as_ref().map_or("", |(k, _)| k);
        let sort = match key {
            "status_id" => "stage",
            "pipeline_id" => "pipeline",
            "responsible_user_id" => "owner",
            "price" | "name" | "source" | "loss_reason" | "tags" | "contact" | "company" => key,
            _ => "",
        };
        let filter = match self.deals_query(r, (sort, dir))? {
            Ok(filter) => filter,
            Err(e) => return Ok(e),
        };
        let (q, conditions) = (&filter.q, &filter.conditions);
        let order = match key {
            "id" | "created_at" | "updated_at" => format!("d.{key} {dir},d.id"),
            _ if !sort.is_empty() => q.order.clone(),
            _ => "d.id".into(),
        };
        let prepare = |sql: &str| {
            let mut stmt = self.db.prepare_cached(sql)?;
            q.apply(self.p, &mut stmt)?;
            for (name, list) in &filter.links {
                if let Some(i) = stmt.parameter_index(name)? {
                    stmt.raw_bind_parameter(i, list)?;
                }
            }
            Ok::<_, rusqlite::Error>(stmt)
        };
        // При сортировке в дерево попадают только ключи и номера. Время последнего
        // перехода и ближайшую задачу ищем по номерам уже отобранной страницы.
        let sorted = order != "d.id" && key != "id";
        // В полной сортировке SQLite выбирает непокрывающий индекс этапов,
        // хотя последовательное чтение дешевле сотен тысяч случайных обращений.
        // Для updated_at время и номер уже есть в индексе живых сделок доски.
        let full = r.search().is_empty()
            && sorted
            && self.p.sees_all_deals()
            && !r.args["filter"].is_tree()
            && !r.with("only_deleted");
        let from = if full {
            if key == "updated_at" {
                "FROM pipelines p JOIN stages s ON s.pipeline_id=p.id CROSS JOIN deals d INDEXED BY idx_deals_board ON d.stage_id=s.id"
            } else {
                "FROM deals d NOT INDEXED JOIN stages s ON s.id=d.stage_id JOIN pipelines p ON p.id=s.pipeline_id"
            }
        } else {
            FROM
        };
        // Одна воронка, этап или ответственный повторяются во многих сделках.
        // Ключ русской сортировки считаем по числу строк справочника.
        let dictionary = match sort {
            _ if !full => None,
            "stage" => Some(("stages", "s", "id,name,pipeline_id")),
            "pipeline" => Some(("pipelines", "p", "id,name")),
            "owner" => Some(("users", "u", "id,name")),
            _ => None,
        };
        let (prefix, order) = if let Some((table, alias, columns)) = dictionary {
            (
                format!(
                    "WITH {table} AS MATERIALIZED (SELECT {columns},ru_sort_key(name) sort_key FROM main.{table}) "
                ),
                order.replace(
                    &format!("ru_sort_key({alias}.name)"),
                    &format!("{alias}.sort_key"),
                ),
            )
        } else {
            (String::new(), order)
        };
        let columns = if sorted { "d.id" } else { COLUMNS };
        let sql = format!(
            "{prefix}SELECT {columns} {from} {} WHERE {conditions} ORDER BY {order} LIMIT @count OFFSET @offset",
            q.joins
        );
        let mut stmt = prepare(&sql)?;
        for (k, v) in [("@count", page.limit + 1), ("@offset", page.offset)] {
            let i = stmt
                .parameter_index(k)?
                .ok_or(rusqlite::Error::InvalidQuery)?;
            stmt.raw_bind_parameter(i, v)?;
        }
        let mut rows = if sorted {
            let ids = stmt
                .raw_query()
                .mapped(|r| r.get::<_, i64>(0))
                .collect::<Result<Vec<_>>>()?;
            let sql = format!("SELECT {COLUMNS} FROM json_each(@page) item
              CROSS JOIN deals d ON d.id=item.value JOIN stages s ON s.id=d.stage_id ORDER BY item.key");
            self.rows(&sql, &[("@page", &json!(ids).to_string())])?
        } else {
            stmt.raw_query()
                .mapped(object)
                .collect::<Result<Vec<_>>>()?
        };
        let total = if r.with_total() {
            let mut stmt = prepare(&format!(
                "SELECT COUNT(*) {} WHERE {conditions}",
                deals::list::FROM
            ))?;
            Some(
                stmt.raw_query()
                    .next()?
                    .ok_or(rusqlite::Error::QueryReturnedNoRows)?
                    .get(0)?,
            )
        } else {
            None
        };
        let more = rows.len() > page.limit as usize;
        rows.truncate(page.limit as usize);
        let mut items = self.leads_out(r, rows)?;
        if more {
            items.push(Value::Null);
        }
        Ok(page.list("leads", items, total))
    }

    /// Номер причины отказа по названию: в сделке и журнале хранится текст.
    pub(super) fn reasons(&self) -> Result<HashMap<String, Value>> {
        let rows = self.rows("SELECT id,name FROM loss_reasons ORDER BY position,id", &[])?;
        let named = |r: Value| (text(&r["name"]).to_lowercase(), r["id"].clone());
        Ok(rows.into_iter().map(named).collect())
    }

    pub(super) fn custom_values(&self, kind: &str, ids: &str) -> Result<HashMap<i64, Vec<Value>>> {
        let mut fields = HashMap::<i64, Vec<Value>>::new();
        let sql="SELECT v.entity_id,v.value,f.id field_id,f.name,f.field_type FROM custom_field_values v
            JOIN custom_fields f ON f.id=v.field_id WHERE f.entity_type=@kind AND v.entity_id IN
            (SELECT value FROM json_each(@ids)) AND v.value<>'' ORDER BY f.sort_order,f.id";
        for f in self.rows(sql, &[("@ids", &ids), ("@kind", &kind)])? {
            if !self.p.hidden_fields().contains(&num(&f["field_id"])) {
                fields.entry(num(&f["entity_id"])).or_default().push(json!({
                    "field_id":f["field_id"],"field_name":f["name"],"field_code":null,"field_type":f["field_type"],"values":[{"value":f["value"]}]
                }));
            }
        }

        Ok(fields)
    }

    fn leads_out(&self, r: &Input, rows: Vec<Value>) -> Result<Vec<Value>> {
        if rows.is_empty() {
            return Ok(vec![]);
        }
        let rows = self.p.present_all(Kind::Deal, rows)?;
        let ids = Value::Array(rows.iter().map(|r| r["id"].clone()).collect()).to_string();
        let reasons = self.reasons()?;
        let mut fields = self.custom_values("deal", &ids)?;
        let show_contacts = r.with("contacts");
        let show_reason = r.with("loss_reason");
        let mut contacts = HashMap::<i64, Vec<i64>>::new();
        if show_contacts {
            let sql="SELECT dc.deal_id,dc.contact_id FROM deal_contacts dc JOIN contacts c ON c.id=dc.contact_id
                AND c.deleted_at IS NULL WHERE dc.deal_id IN (SELECT value FROM json_each(@ids)) ORDER BY dc.created_at";
            for c in self.rows(sql, &[("@ids", &ids)])? {
                contacts
                    .entry(num(&c["deal_id"]))
                    .or_default()
                    .push(num(&c["contact_id"]));
            }
        }
        let mut history = if r.with("stage_times") {
            Some(stages::load(self, &ids)?)
        } else {
            None
        };
        let mut items = Vec::with_capacity(rows.len());
        for r in rows {
            let id = num(&r["id"]);
            let reason = text(&r["loss_reason"]);
            let reason_id = reasons
                .get(&reason.trim_matches(space).to_lowercase())
                .filter(|_| !reason.is_empty());
            let created = unix(self.db, &r["created_at"]);
            let entered = unix(self.db, &r["entered"]);
            let closed = matches!(r["kind"].as_str(), Some("won" | "lost"))
                .then_some(entered)
                .flatten();
            let tags = text(&r["tags"])
                .split(',')
                .map(|s| s.trim_matches(space))
                .filter(|s| !s.is_empty())
                .map(|name| json!({"id":null,"name":name,"color":null}))
                .collect::<Vec<_>>();
            let companies = if num(&r["company_id"]) != 0 {
                json!([{"id":r["company_id"]}])
            } else {
                json!([])
            };
            let mut embedded = json!({"tags":tags,"companies":companies});
            if show_contacts {
                let main = num(&r["contact_id"]);
                let list = contacts
                    .remove(&id)
                    .unwrap_or_else(|| if main == 0 { vec![] } else { vec![main] });
                let fallback = !list.contains(&main);
                embedded["contacts"]=Value::Array(list.iter().map(|&n|json!({"id":n,"is_main":n==main || (fallback && Some(&n)==list.first())})).collect());
            }
            if show_reason {
                embedded["loss_reason"] = if reason.is_empty() {
                    json!([])
                } else {
                    json!([{"id":reason_id,"name":reason,"_links":{"self":{"href":"/api/v4/leads/loss_reasons"}}}])
                };
            }
            if let Some(history) = history.as_mut() {
                let (times, path) = history.remove(&id).unwrap_or((json!([]), json!([])));
                embedded["stage_times"] = times;
                embedded["stage_path"] = path;
            }
            let mut lead = json!({
                "id":id,"name":r["name"],"price":r["price"],"responsible_user_id":r["owner_id"],"group_id":0,
                "status_id":r["stage_id"],"pipeline_id":r["pipeline_id"],"loss_reason_id":reason_id,
                "loss_reason":nonempty(reason),"created_by":num(&r["created_by"]),"updated_by":num(&r["updated_by"]),
                "created_at":created,"updated_at":unix(self.db,&r["updated_at"]),"closed_at":closed,
                "closest_task_at":unix(self.db,&r["closest_task"]),"is_deleted":false,"status_kind":r["kind"],
                "source":nonempty(text(&r["source"])),"description":nonempty(text(&r["description"])),
                "status_entered_at":if r["entered"].is_null(){created}else{entered},
                "custom_fields_values":fields.remove(&id),"score":null,"account_id":1,
                "_links":{"self":{"href":format!("/api/v4/leads/{id}")}}
            });
            lead["_embedded"] = embedded;
            items.push(lead);
        }
        Ok(items)
    }
}
pub(super) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
pub(super) fn num(v: &Value) -> i64 {
    v.as_i64().unwrap_or_default()
}
fn nonempty(v: &str) -> Option<&str> {
    (!v.is_empty()).then_some(v)
}
