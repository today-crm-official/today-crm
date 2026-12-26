//! Подсчёт записей по группам: GET /api/v4/today/aggregate. Отбор — тот же, что у списка
//! этой сущности. Считает процесс тяжёлых запросов.
use super::*;
use crate::sql::search::lower;
use rusqlite::types::ValueRef;
use std::{cmp::Ordering, collections::HashMap};

const UNITS: [&str; 5] = ["day", "week", "month", "quarter", "year"];
const LARGEST: i64 = 5000;
const PRICES: &str =
    ",COALESCE(SUM(COALESCE(d.price,0)),0) price_sum,AVG(COALESCE(d.price,0)) price_avg,
    MIN(COALESCE(d.price,0)) price_min,MAX(COALESCE(d.price,0)) price_max";

type Columns = Vec<(&'static str, String)>;
// Имя группировки и столбец. None вместо столбца — теги.
type Dimension = (String, Option<String>);
// Страница групп — значения и числа — и сколько групп всего.
type Found = (Vec<(Vec<Value>, Value)>, i64);

struct Spec {
    prices: bool,
    tags: Option<&'static str>,
    dims: Columns,
    times: Columns,
    // Сущность и столбец номера для своих полей.
    custom: Option<(&'static str, &'static str)>,
}

fn columns(list: &[(&'static str, &str)]) -> Columns {
    list.iter().map(|(k, sql)| (*k, sql.to_string())).collect()
}

fn bucket(column: &str, unit: &str, tz: i64) -> String {
    let local = format!("datetime({column},'{tz:+} minutes')");
    match unit {
        "day" => format!("strftime('%Y-%m-%d',{local})"),
        "week" => format!("date({local},'weekday 0','-6 days')"),
        "month" => format!("strftime('%Y-%m',{local})"),
        "quarter" => format!(
            "(strftime('%Y',{local})||'-Q'||((CAST(strftime('%m',{local}) AS INTEGER)+2)/3))"
        ),
        _ => format!("strftime('%Y',{local})"),
    }
}

// Порядок групп с тегами собирает сервер: пустое раньше значения, строки — по UTF-16,
// как сравнивает JavaScript.
fn compare(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::String(a), Value::String(b)) => a.encode_utf16().cmp(b.encode_utf16()),
        _ if a.is_null() || b.is_null() => b.is_null().cmp(&a.is_null()),
        _ => a
            .as_f64()
            .partial_cmp(&b.as_f64())
            .unwrap_or(Ordering::Equal),
    }
}

struct Group {
    keys: Vec<Value>,
    count: i64,
    sum: f64,
    min: f64,
    max: f64,
}

impl Context<'_> {
    fn spec(&self, entity: &str) -> Spec {
        let own = self.p.personal_key();
        match entity {
            "leads" => Spec {
                prices: true,
                tags: Some("d.tags"),
                dims: columns(&[
                    ("status_id", "d.stage_id"),
                    ("pipeline_id", "s.pipeline_id"),
                    ("status_kind", "s.kind"),
                    ("responsible_user_id", "d.owner_id"),
                    ("created_by", "COALESCE(d.created_by,0)"),
                    ("updated_by", "COALESCE(d.updated_by,0)"),
                    ("source", "COALESCE(NULLIF(TRIM(d.source),''),'')"),
                    ("loss_reason", "COALESCE(NULLIF(TRIM(d.loss_reason),''),'')"),
                    ("company_id", "d.company_id"),
                    ("contact_id", "d.contact_id"),
                ]),
                times: columns(&[
                    ("created", "d.created_at"),
                    ("updated", "d.updated_at"),
                    ("closed", crate::deals::query::CLOSED),
                ]),
                custom: Some(("deal", "d.id")),
            },
            "tasks" => Spec {
                prices: false,
                tags: None,
                dims: columns(&[
                    ("responsible_user_id", "t.owner_id"),
                    ("created_by", "COALESCE(t.created_by,0)"),
                    ("task_type", "COALESCE(NULLIF(t.task_type,''),'Связаться')"),
                    ("is_completed", "(t.completed_at IS NOT NULL)"),
                    (
                        "is_overdue",
                        "(t.completed_at IS NULL AND t.due_at IS NOT NULL AND julianday(t.due_at)<julianday('now'))",
                    ),
                    ("is_important", "(COALESCE(t.important,0)<>0)"),
                    // Своя задача на чужой сделке идёт без её номера: у личного ключа
                    // смотрим на видимую связь, общему ключу отдаём столбцы задачи.
                    (
                        "entity_type",
                        if own {
                            "(CASE WHEN dv.id IS NOT NULL THEN 'leads' WHEN c.id IS NOT NULL THEN 'contacts' WHEN co.id IS NOT NULL THEN 'companies' END)"
                        } else {
                            "(CASE WHEN t.deal_id IS NOT NULL THEN 'leads' WHEN t.contact_id IS NOT NULL THEN 'contacts' WHEN t.company_id IS NOT NULL THEN 'companies' END)"
                        },
                    ),
                    ("lead_id", if own { "dv.id" } else { "t.deal_id" }),
                    ("pipeline_id", "s.pipeline_id"),
                    ("status_id", "s.id"),
                ]),
                times: columns(&[
                    ("created", "t.created_at"),
                    ("complete_till", "t.due_at"),
                    ("completed", "t.completed_at"),
                ]),
                custom: None,
            },
            "contacts" | "companies" => {
                let contact = entity == "contacts";
                let mut dims = columns(&[("responsible_user_id", "r.owner_id")]);
                if contact {
                    let scope = self.p.row_sql(Record::Company, "agco");
                    dims.push(("company_id", if own {
                        format!("(SELECT agco.id FROM companies agco WHERE agco.id=r.company_id AND {scope})")
                    } else {
                        "r.company_id".into()
                    }));
                }
                Spec {
                    prices: false,
                    tags: Some("r.tags"),
                    dims,
                    times: columns(&[("created", "r.created_at")]),
                    custom: Some((if contact { "contact" } else { "company" }, "r.id")),
                }
            }
            _ => {
                let scope = self.p.row_sql(Record::Deal, "agd");
                let mut dims = columns(&[
                    ("pipeline_id", "l.pipeline_id"),
                    ("status", "l.status"),
                    ("source", "COALESCE(NULLIF(TRIM(l.source),''),'')"),
                    ("resolved_by", "COALESCE(l.resolved_by,0)"),
                ]);
                dims.push((
                    "lead_id",
                    if own {
                        format!("(SELECT agd.id FROM deals agd WHERE agd.id=l.deal_id AND {scope})")
                    } else {
                        "l.deal_id".into()
                    },
                ));
                Spec {
                    prices: false,
                    tags: None,
                    dims,
                    times: columns(&[("created", "l.created_at"), ("resolved", "l.resolved_at")]),
                    custom: None,
                }
            }
        }
    }

    // Источник `FROM … WHERE …` и его параметры. None — отбор пуст заранее: такого вида
    // записей у задач нет.
    fn source(
        &self,
        r: &Input,
        entity: &str,
    ) -> Result<std::result::Result<Option<(String, Params)>, JsonResponse>> {
        let source = match entity {
            "leads" => {
                let query = match self.deals_query(r, ("", "asc"))? {
                    Ok(query) => query,
                    Err(refusal) => return Ok(Err(refusal)),
                };
                let from = format!(
                    "FROM deals d JOIN stages s ON s.id=d.stage_id JOIN pipelines p ON p.id=s.pipeline_id WHERE {}",
                    query.conditions
                );
                (from, query.params())
            }
            "tasks" => {
                let Some(q) = tasks::params(r) else {
                    return Ok(Ok(None));
                };
                crate::entities::api_task_groups(self.db, self.p, &q)?
            }
            "contacts" | "companies" => {
                let kind = if entity == "contacts" {
                    Record::Contact
                } else {
                    Record::Company
                };
                match self.people_query(r, kind)? {
                    Ok((filter, params)) => {
                        (format!("FROM {} r WHERE {filter}", kind.table()), params)
                    }
                    Err(refusal) => return Ok(Err(refusal)),
                }
            }
            _ => match self.unsorted_query(r)? {
                Ok((filter, params)) => (format!("FROM inbox_leads l WHERE {filter}"), params),
                Err(refusal) => return Ok(Err(refusal)),
            },
        };
        Ok(Ok(Some(source)))
    }

    fn group_columns(
        &self,
        r: &Input,
        tz: i64,
        spec: &Spec,
    ) -> Result<std::result::Result<Vec<Dimension>, JsonResponse>> {
        let names = r.args["group_by"].strings();
        if names.len() > 3 {
            return Ok(Err(error(400, "Не больше трёх группировок")));
        }
        let find = |list: &Columns, name: &str| {
            let found = list.iter().find(|(key, _)| *key == name);
            found.map(|(_, sql)| sql.clone())
        };
        let mut out = vec![];
        for name in names {
            let time = name
                .rsplit_once('_')
                .filter(|(_, unit)| UNITS.contains(unit))
                .and_then(|(key, unit)| Some(bucket(&find(&spec.times, key)?, unit, tz)));
            let field = name
                .strip_prefix("custom_field_")
                .filter(|id| crate::query::digits(id))
                .map(|id| positive(id).unwrap_or_default());
            // Своё поле, скрытое от роли, группировкой не бывает.
            let custom = field
                .filter(|id| !self.p.hidden_fields().contains(id))
                .zip(spec.custom)
                .map(|(id, (kind, row))| {
                    format!("(SELECT v.value FROM custom_field_values v JOIN custom_fields cf ON cf.id=v.field_id AND cf.entity_type='{kind}' WHERE v.entity_id={row} AND v.field_id={id})")
                });
            if name == "tag" && spec.tags.is_some() {
                out.push((name, None));
            } else if let Some(sql) = find(&spec.dims, &name).or(time).or(custom) {
                out.push((name, Some(sql)));
            } else {
                let units = UNITS.join("|");
                let mut known = spec
                    .dims
                    .iter()
                    .map(|(key, _)| key.to_string())
                    .chain(spec.times.iter().map(|(key, _)| format!("{key}_<{units}>")))
                    .collect::<Vec<_>>();
                known.extend(spec.tags.map(|_| "tag".into()));
                known.extend(spec.custom.map(|_| "custom_field_<id>".into()));
                let mut refusal =
                    ok(json!({"error":format!("Нельзя группировать по {name}"),"group_by":known}));
                refusal.status = 400;
                return Ok(Err(refusal));
            }
        }
        Ok(Ok(out))
    }

    pub(super) fn aggregate(&self, r: &Input) -> Result<JsonResponse> {
        let entity = r.args["entity"].string();
        if !matches!(
            &*entity,
            "leads" | "tasks" | "contacts" | "companies" | "unsorted"
        ) {
            return Ok(error(
                400,
                "entity: leads, tasks, contacts, companies или unsorted",
            ));
        }
        let Some(page) = Page::sized(r, 500, LARGEST) else {
            return Ok(error(400, "Проверьте пагинацию"));
        };
        let tz = match &r.args["tz_offset"] {
            Arg::None => Some(180.),
            value => value.number(),
        };
        let Some(tz) = tz.filter(|n| n.fract() == 0. && n.abs() <= 840.) else {
            return Ok(error(400, "tz_offset — минуты от UTC"));
        };
        let spec = self.spec(&entity);
        let dims = match self.group_columns(r, tz as i64, &spec)? {
            Ok(dims) => dims,
            Err(refusal) => return Ok(refusal),
        };
        let source = match self.source(r, &entity)? {
            Ok(Some(source)) => source,
            Ok(None) => {
                return Ok(ok(
                    json!({"_total":{"count":0},"_total_groups":0,"_page":page.number,"_embedded":{"groups":[]}}),
                ));
            }
            Err(refusal) => return Ok(refusal),
        };
        let prices = if spec.prices { PRICES } else { "" };
        let mut totals = self.select(
            &format!("SELECT COUNT(*) count{prices} {}", source.0),
            &source.1,
            &[],
        )?;
        let (groups, count) = if dims.iter().any(|(_, sql)| sql.is_none()) {
            self.tag_groups(&spec, &source, &dims, &page)?
        } else {
            self.sql_groups(&source, &dims, &page, prices)?
        };
        let groups = groups
            .into_iter()
            .map(|(values, mut row)| {
                let keys = dims.iter().map(|(name, _)| name.clone()).zip(values);
                let mut out =
                    json!({"keys":Value::Object(keys.collect()),"count":row["count"].take()});
                if spec.prices {
                    for key in ["price_sum", "price_avg", "price_min", "price_max"] {
                        out[key] = row[key].take();
                    }
                }
                out
            })
            .collect::<Vec<_>>();
        Ok(ok(json!({
            "_page":page.number,"_total_groups":count,"_has_more":page.number.saturating_mul(page.limit)<count,
            "_total":totals.pop(),"tz_offset":tz as i64,"_embedded":{"groups":groups}
        })))
    }

    fn sql_groups(
        &self,
        (from, params): &(String, Params),
        dims: &[Dimension],
        page: &Page<'_>,
        prices: &str,
    ) -> Result<Found> {
        let mut select = String::new();
        let mut names = vec![];
        for (i, (_, sql)) in dims.iter().enumerate() {
            select.push_str(&format!("{} k{i},", sql.as_deref().unwrap_or("NULL")));
            names.push(format!("k{i}"));
        }
        let names = names.join(",");
        let (group, order) = if names.is_empty() {
            (String::new(), String::new())
        } else {
            (format!(" GROUP BY {names}"), format!("ORDER BY {names}"))
        };
        let grouped = format!("SELECT {select}COUNT(*) count{prices} {from}{group}");
        // Число групп считаем вместе со страницей, второй проход нужен только за её концом.
        let rows = self.select(
            &format!("SELECT *,COUNT(*) OVER() total_groups FROM ({grouped}) {order} LIMIT @count OFFSET @offset"),
            params,
            &[("@count", &page.limit), ("@offset", &page.offset)],
        )?;
        let total = match rows.first() {
            Some(row) => num(&row["total_groups"]),
            None if page.offset == 0 => 0,
            None => {
                let sql = format!("SELECT COUNT(*) n FROM ({grouped})");
                num(&self.select(&sql, params, &[])?[0]["n"])
            }
        };
        let split = |mut row: Value| {
            let keys = (0..dims.len()).map(|i| row[&*format!("k{i}")].take());
            (keys.collect(), row)
        };
        Ok((rows.into_iter().map(split).collect(), total))
    }

    // Теги хранятся строкой через запятую. Одна сделка входит в группу каждого своего тега.
    fn tag_groups(
        &self,
        spec: &Spec,
        (from, params): &(String, Params),
        dims: &[Dimension],
        page: &Page<'_>,
    ) -> Result<Found> {
        let tags = spec.tags.unwrap_or("NULL");
        let at = dims.iter().position(|(_, sql)| sql.is_none());
        let at = at.ok_or(rusqlite::Error::InvalidQuery)?;
        let select = dims
            .iter()
            .map(|(_, sql)| sql.as_deref().unwrap_or(tags))
            .collect::<Vec<_>>()
            .join(",");
        let price = if spec.prices {
            "COALESCE(d.price,0)"
        } else {
            "0"
        };
        let mut stmt = self.prepare(&format!("SELECT {select},{price} {from}"), params, &[])?;
        let mut groups = HashMap::<String, Group>::new();
        let mut rows = stmt.raw_query();
        while let Some(row) = rows.next()? {
            let price: f64 = row.get(dims.len())?;
            let mut keys = (0..dims.len())
                .map(|i| row.get_ref(i).map(crate::response::cell))
                .collect::<Result<Vec<_>>>()?;
            let raw = match row.get_ref(at)? {
                ValueRef::Text(raw) => String::from_utf8_lossy(raw).into_owned(),
                _ => String::new(),
            };
            let mut seen = vec![];
            let mut tags = vec![];
            for tag in raw.split(',').map(|s| s.trim_matches(crate::space)) {
                let known = lower(tag);
                if !tag.is_empty() && !seen.contains(&known) {
                    seen.push(known);
                    tags.push(tag);
                }
            }
            if tags.is_empty() {
                tags.push("");
            }
            for tag in tags {
                // Второй раз названная группировка «tag» получает строку тегов целиком.
                keys[at] = json!(tag);
                let group = groups
                    .entry(crate::response::stringify(&keys))
                    .or_insert_with(|| Group {
                        keys: keys.clone(),
                        count: 0,
                        sum: 0.,
                        min: f64::INFINITY,
                        max: f64::NEG_INFINITY,
                    });
                group.count += 1;
                group.sum += price;
                group.min = group.min.min(price);
                group.max = group.max.max(price);
            }
        }
        let total = groups.len() as i64;
        let mut groups = groups.into_values().collect::<Vec<_>>();
        groups.sort_by(|a, b| {
            let pairs = a.keys.iter().zip(&b.keys);
            pairs.fold(Ordering::Equal, |order, (a, b)| {
                order.then_with(|| compare(a, b))
            })
        });
        let page = groups
            .into_iter()
            .skip(page.offset as usize)
            .take(page.limit as usize)
            .map(|g| {
                let row = json!({"count":g.count,"price_sum":g.sum,
                    "price_avg":g.sum/g.count as f64,"price_min":g.min,"price_max":g.max});
                (g.keys, row)
            })
            .collect();
        Ok((page, total))
    }
}
