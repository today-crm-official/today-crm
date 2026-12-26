//! События сделок в формате amo: GET /api/v4/events. Переходы по этапам и правки полей
//! лежат в двух журналах, страница собирается из их объединения. Считает процесс
//! тяжёлых запросов.
use super::*;
use crate::sql::search::lower;
use std::collections::HashMap;

const STAGE_TYPES: [&str; 2] = ["lead_added", "lead_status_changed"];

fn field_sql(kind: &str) -> Option<String> {
    Some(match kind {
        "sale_field_changed" => "f.field='price'".into(),
        "entity_responsible_changed" => "f.field='responsible'".into(),
        "name_field_changed" => "f.field='name'".into(),
        "entity_tag_added" => "f.field='tags' AND tags_diff(f.old_value,f.new_value)=1".into(),
        "entity_tag_deleted" => "f.field='tags' AND tags_diff(f.new_value,f.old_value)=1".into(),
        "loss_reason_changed" => "f.field='loss_reason'".into(),
        "entity_linked" => "f.field IN ('contact','company') AND f.new_value IS NOT NULL".into(),
        "entity_unlinked" => "f.field IN ('contact','company') AND f.old_value IS NOT NULL".into(),
        "lead_deleted" => "f.field='deleted' AND f.new_value IS NOT NULL".into(),
        "lead_restored" => "f.field='deleted' AND f.new_value IS NULL".into(),
        "custom_field_value_changed" => "f.field LIKE 'custom:%'".into(),
        _ => format!(
            "f.field='custom:{}'",
            custom(kind).map(|id| positive(id).unwrap_or_default())?
        ),
    })
}

// Номер поля из custom_field_<id>_value_changed.
fn custom(kind: &str) -> Option<&str> {
    kind.strip_prefix("custom_field_")?
        .strip_suffix("_value_changed")
        .filter(|id| crate::query::digits(id))
}

fn tag_names(v: &Value) -> Vec<&str> {
    text(v)
        .split(',')
        .map(|s| s.trim_matches(crate::space))
        .filter(|s| !s.is_empty())
        .collect()
}

// Number(текст журнала): цена и номера хранятся строками.
fn number(v: &Value) -> Value {
    let n = match v {
        Value::String(s) if s.trim_matches(crate::space).is_empty() => Some(0.),
        Value::String(s) => crate::query::number(s),
        _ => v.as_f64(),
    };
    match n {
        Some(n) if n.fract() == 0. && n.abs() < 9_007_199_254_740_992. => json!(n as i64),
        Some(n) => json!(n),
        None => Value::Null,
    }
}

struct Names {
    reasons: HashMap<String, Value>,
    fields: HashMap<i64, Value>,
    contacts: Shown,
    companies: Shown,
}

// Одна строка журнала полей — от нуля до двух событий.
fn field_events(ctx: &Context<'_>, row: &Value, names: &Names) -> Vec<Value> {
    let (id, field) = (num(&row["id"]), text(&row["field"]));
    let (old, new) = (&row["old_value"], &row["new_value"]);
    let one = |suffix: &str, kind: &str, before: Vec<Value>, after: Vec<Value>| {
        json!({
            "id":format!("fh{id}{suffix}"),"type":kind,"entity_id":row["deal_id"],"entity_type":"lead",
            "created_by":num(&row["user_id"]),"created_at":unix(ctx.db,&row["created_at"]),"account_id":1,
            "value_before":before,"value_after":after,
            "_links":{"self":{"href":format!("/api/v4/events/fh{id}{suffix}")}}
        })
    };
    let both = |kind: &str, wrap: &dyn Fn(&Value) -> Value| {
        let side = |v: &Value| {
            if v.is_null() || v == "" {
                vec![]
            } else {
                vec![wrap(v)]
            }
        };
        vec![one("", kind, side(old), side(new))]
    };
    match field {
        "price" => both(
            "sale_field_changed",
            &|v| json!({"sale_field_value":{"sale":number(v)}}),
        ),
        "responsible" => both(
            "entity_responsible_changed",
            &|v| json!({"responsible_user":{"id":number(v)}}),
        ),
        "name" => both(
            "name_field_changed",
            &|v| json!({"name_field_value":{"name":v}}),
        ),
        "loss_reason" => both("loss_reason_changed", &|v| {
            let id = names
                .reasons
                .get(&lower(text(v).trim_matches(crate::space)));
            json!({"loss_reason":{"id":id,"name":v}})
        }),
        "tags" => {
            let (before, after) = (tag_names(old), tag_names(new));
            let fresh = |list: &[&str], than: &[&str]| {
                let known = than.iter().map(|t| lower(t)).collect::<Vec<_>>();
                list.iter()
                    .filter(|t| !known.contains(&lower(t)))
                    .map(|t| json!({"tag":{"id":null,"name":t}}))
                    .collect::<Vec<_>>()
            };
            let (added, removed) = (fresh(&after, &before), fresh(&before, &after));
            let mut out = vec![];
            if !added.is_empty() {
                out.push(one("a", "entity_tag_added", vec![], added));
            }
            if !removed.is_empty() {
                out.push(one("d", "entity_tag_deleted", removed, vec![]));
            }
            out
        }
        "contact" | "company" => {
            let shown = if field == "contact" {
                &names.contacts
            } else {
                &names.companies
            };
            // Номер чужой записи рядом с видимой сделкой отдаём пустым.
            let link = |v: &Value| {
                let id = number(v);
                let id = if shown.all() || shown.has(num(&id)) {
                    id
                } else {
                    Value::Null
                };
                vec![json!({"link":{"entity":{"type":field,"id":id}}})]
            };
            let mut out = vec![];
            if !old.is_null() {
                out.push(one("u", "entity_unlinked", link(old), vec![]));
            }
            if !new.is_null() {
                out.push(one("l", "entity_linked", vec![], link(new)));
            }
            out
        }
        "deleted" => {
            let kind = if new.is_null() {
                "lead_restored"
            } else {
                "lead_deleted"
            };
            vec![one("", kind, vec![], vec![])]
        }
        _ => {
            let id = field
                .strip_prefix("custom:")
                .and_then(positive)
                .unwrap_or_default();
            both(
                &format!("custom_field_{id}_value_changed"),
                &|v| json!({"custom_field_value":{"field_id":id,"field_type":names.fields.get(&id),"enum_id":null,"text":v}}),
            )
        }
    }
}

impl Context<'_> {
    pub(super) fn events(&self, r: &Input) -> Result<JsonResponse> {
        let Some(page) = Page::sized(r, 50, 100) else {
            return Ok(error(400, "Проверьте пагинацию"));
        };
        let f = &r.args["filter"];
        let entities = f["entity"].strings();
        if !entities.is_empty() && !entities.iter().any(|e| matches!(&**e, "lead" | "leads")) {
            return Ok(empty());
        }
        let asked = f["type"].strings();
        let known = asked
            .iter()
            .map(String::as_str)
            .filter(|t| STAGE_TYPES.contains(t) || field_sql(t).is_some())
            .collect::<Vec<_>>();
        if known.is_empty() && !asked.is_empty() {
            return Ok(empty());
        }
        let stages = STAGE_TYPES
            .into_iter()
            .filter(|t| known.is_empty() || known.contains(t))
            .collect::<Vec<_>>();
        let fields = if known.is_empty() {
            vec!["1".to_owned()]
        } else {
            known.iter().filter_map(|t| field_sql(t)).collect()
        };
        let wants = |kind: &str| {
            known.is_empty()
                || known.contains(&kind)
                || (known.contains(&"custom_field_value_changed") && custom(kind).is_some())
        };

        let mut params: Params = vec![];
        let mut common = vec![];
        for (key, name, sql) in [
            (
                "entity_id",
                "@ids",
                "{a}.deal_id IN (SELECT value FROM json_each(@ids))",
            ),
            (
                "created_by",
                "@authors",
                "{a}.user_id IN (SELECT value FROM json_each(@authors))",
            ),
            (
                "pipeline_id",
                "@pipes",
                "d.stage_id IN (SELECT id FROM stages WHERE pipeline_id IN (SELECT value FROM json_each(@pipes)))",
            ),
        ] {
            let list = f[key].ids();
            if !list.is_empty() {
                common.push(sql.to_owned());
                params.push((name.into(), json!(list).to_string().into()));
            }
        }
        let time = &f["created_at"];
        let bounds = if time.is_tree() {
            vec![(">=", "@from", &time["from"]), ("<=", "@to", &time["to"])]
        } else {
            vec![("=", "@at", time)]
        };
        for (op, name, value) in bounds {
            if let Some(at) = value.sql_time() {
                common.push(format!("{{a}}.created_at{op}{name}"));
                params.push((name.into(), at.into()));
            }
        }
        let seen = self.p.row_sql(Record::Deal, "d");
        let mut parts = vec![];
        let mut stage_only = false;
        if !stages.is_empty() {
            let mut filter = vec!["1".to_owned()];
            if let [only] = stages[..] {
                filter.push(
                    if only == "lead_added" {
                        "h.from_stage_id IS NULL"
                    } else {
                        "h.from_stage_id IS NOT NULL"
                    }
                    .into(),
                );
            }
            filter.extend(common.iter().map(|sql| sql.replace("{a}", "h")));
            // filter[value_after][leads_statuses][0][pipeline_id|status_id] и то же для
            // value_before: такие события бывают только у переходов по этапам.
            for (side, prefix) in [("value_after", "to"), ("value_before", "from")] {
                let mut any = vec![];
                for (_, pair) in f[side]["leads_statuses"].entries() {
                    if let Some(id) = pair["status_id"].positive() {
                        any.push(format!("h.{prefix}_stage_id={id}"));
                    } else if let Some(id) = pair["pipeline_id"].positive() {
                        any.push(format!("h.{prefix}_pipeline_id={id}"));
                    }
                }
                if !any.is_empty() {
                    filter.push(format!("({})", any.join(" OR ")));
                    stage_only = true;
                }
            }
            parts.push(format!(
                "SELECT 'sh' src,h.id,h.deal_id,h.user_id,h.created_at,h.from_pipeline_id,h.from_stage_id,h.from_stage_name,
                    h.to_pipeline_id,h.to_stage_id,h.to_stage_name,NULL field,NULL old_value,NULL new_value
                FROM deal_stage_history h JOIN deals d ON d.id=h.deal_id AND d.deleted_at IS NULL AND {seen}
                WHERE {}",
                filter.join(" AND ")
            ));
        }
        if !fields.is_empty() && !stage_only {
            let mut filter = vec![format!("({})", fields.join(" OR "))];
            filter.extend(common.iter().map(|sql| sql.replace("{a}", "f")));
            // Удаление видно и у сделки в корзине, остальные правки — только у живой.
            parts.push(format!(
                "SELECT 'fh' src,f.id,f.deal_id,f.user_id,f.created_at,NULL from_pipeline_id,NULL from_stage_id,NULL from_stage_name,
                    NULL to_pipeline_id,NULL to_stage_id,NULL to_stage_name,f.field,f.old_value,f.new_value
                FROM deal_field_history f JOIN deals d ON d.id=f.deal_id AND (d.deleted_at IS NULL OR f.field='deleted') AND {seen}
                WHERE {}",
                filter.join(" AND ")
            ));
        }
        if parts.is_empty() {
            return Ok(empty());
        }
        let order = r.args["order"].entries();
        let dir = if order.first().is_some_and(|(_, v)| v.text() == "asc") {
            "ASC"
        } else {
            "DESC"
        };
        // Когда фильтр убирает целый журнал, его параметров в запросе нет.
        let sql = format!(
            "SELECT * FROM ({}) ORDER BY created_at {dir},src {dir},id {dir} LIMIT @count OFFSET @offset",
            parts.join(" UNION ALL ")
        );
        let mut rows = self.select(
            &sql,
            &params,
            &[("@count", &(page.limit + 1)), ("@offset", &page.offset)],
        )?;
        let more = rows.len() > page.limit as usize;
        rows.truncate(page.limit as usize);
        let linked = |field: &str| {
            rows.iter()
                .filter(|h| h["field"] == field)
                .flat_map(|h| [number(&h["old_value"]), number(&h["new_value"])])
                .map(|v| num(&v))
                .collect::<Vec<_>>()
                .into_iter()
        };
        let names = Names {
            reasons: self.reasons()?,
            fields: self
                .rows(
                    "SELECT id,field_type FROM custom_fields WHERE entity_type='deal'",
                    &[],
                )?
                .into_iter()
                .map(|mut f| (num(&f["id"]), f["field_type"].take()))
                .collect(),
            contacts: self.shown(Record::Contact, linked("contact"))?,
            companies: self.shown(Record::Company, linked("company"))?,
        };
        let mut items = vec![];
        for h in &rows {
            if h["src"] == "fh" {
                let events = field_events(self, h, &names).into_iter();
                items.extend(events.filter(|e| wants(text(&e["type"]))));
                continue;
            }
            let id = num(&h["id"]);
            let status = |side: &str| {
                json!([{"lead_status":{"id":h[&*format!("{side}_stage_id")],
                    "pipeline_id":h[&*format!("{side}_pipeline_id")],"name":h[&*format!("{side}_stage_name")]}}])
            };
            let added = h["from_stage_id"].is_null();
            items.push(json!({
                "id":format!("sh{id}"),"type":if added{"lead_added"}else{"lead_status_changed"},
                "entity_id":h["deal_id"],"entity_type":"lead","created_by":num(&h["user_id"]),
                "created_at":unix(self.db,&h["created_at"]),"account_id":1,"value_after":status("to"),
                "value_before":if added{json!([])}else{status("from")},
                "_links":{"self":{"href":format!("/api/v4/events/sh{id}")}}
            }));
        }
        Ok(page.page("events", items, None, more))
    }
}
