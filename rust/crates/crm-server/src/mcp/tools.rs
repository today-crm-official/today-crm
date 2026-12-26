use super::{io::Io, query::*, *};
use chrono::{DateTime, Datelike, SecondsFormat};

pub(super) async fn run(io: &Io<'_>, mut a: Value) -> Result<Value> {
    let name = io.tool.name();
    if let Some(choices) = io.tool.schema["inputSchema"]["properties"]["entity"]["enum"].as_array()
    {
        if a["entity"].is_null() {
            a.as_object_mut().unwrap().remove("entity");
        } else if !choices.contains(&a["entity"]) {
            return Err(format!(
                "entity: одно из {}",
                choices.iter().map(text).collect::<Vec<_>>().join(", ")
            ));
        }
    }
    let entity = a["entity"].as_str().unwrap_or("leads");
    let mut q = Query::default();
    let path = match name {
        "get_account" => {
            q.put("with", "users_groups,task_types");
            "/account".to_owned()
        }
        "list_pipelines" => "/leads/pipelines".into(),
        "list_loss_reasons" => "/leads/loss_reasons".into(),
        "get_pipeline" => format!("/leads/pipelines/{}", number(&a, "pipeline_id")?),
        "get_lead" => {
            q.put(
                "with",
                each(&a["with"])?
                    .iter()
                    .map(text)
                    .collect::<Vec<_>>()
                    .join(","),
            );
            format!("/leads/{}", number(&a, "lead_id")?)
        }
        "get_contact" | "get_company" => {
            let (path, k) = if name == "get_contact" {
                ("contacts", "contact_id")
            } else {
                ("companies", "company_id")
            };
            q.put("with", "leads");
            format!("/{path}/{}", number(&a, k)?)
        }
        "list_custom_fields" => {
            need(&a, "entity")?;
            format!("/{entity}/custom_fields")
        }
        "list_tags" => {
            q.arg("query", &a["query"]);
            return io
                .collect(&format!("/{entity}/tags"), q, "tags", true)
                .await;
        }
        "search" => {
            q.arg("query", need(&a, "query")?);
            q.put("limit", 25);
            let mut out = json!({});
            for k in ["leads", "contacts", "companies"] {
                let data = io.get(&format!("/{k}"), &q).await?;
                out[k] = data["_embedded"]
                    .get(k)
                    .cloned()
                    .unwrap_or_else(|| json!([]));
            }
            return Ok(out);
        }
        "aggregate" => {
            q.aggregate(&a)?;
            "/today/aggregate".into()
        }
        "report" | "compare_managers" | "stage_times" | "reaction" => {
            q.reports(&a, name == "stage_times")?;
            match name {
                "report" => {
                    if truth(&a["with_deals"]) {
                        q.put("with", "deals");
                    }
                    q.put("scope", if a["scope"] == "new" { "new" } else { "all" });
                    "/today/report".into()
                }
                "compare_managers" => "/today/report/compare".into(),
                _ => format!("/today/{name}"),
            }
        }
        "list_communications" => {
            let mut given = ["lead_id", "contact_id", "unsorted_id"]
                .into_iter()
                .filter(|k| !a[*k].is_null());
            if let Some(k) = given.next() {
                if given.next().is_some() {
                    return Err("Укажите что-то одно: lead_id, contact_id или unsorted_id".into());
                }
                q.put(&format!("filter[{k}]"), number(&a, k)?);
            } else if a["date_from"].is_null() {
                return Err("Укажите lead_id, contact_id, unsorted_id или date_from".into());
            }
            q.range(&a, "date", "created_at")?;
            q.filters(&a, &["kind"]);
            if !a["before_id"].is_null() {
                q.put("before_id", number(&a, "before_id")?);
            }
            if truth(&a["cursor"]) {
                q.arg("cursor", &a["cursor"]);
            }
            if !a["limit"].is_null() {
                q.put("limit", number(&a, "limit")?);
            }
            "/today/communications".into()
        }
        _ if name.starts_with("list_") => return list(io, &a, entity).await,
        _ if name.starts_with("import_") => return import(io, &a).await,
        _ => return write(io, &a).await,
    };
    io.get(&path, &q).await
}

async fn list(io: &Io<'_>, a: &Value, entity: &str) -> Result<Value> {
    let key = &io.tool.name()[5..];
    let mut q = Query::default();
    q.paging(a);
    let path = match key {
        "users" => "/users".into(),
        "leads" => {
            q.leads(a, false)?;
            "/leads".into()
        }
        "tasks" => {
            q.tasks(a, false)?;
            "/tasks".into()
        }
        "companies" | "contacts" => {
            q.entities(a, false)?;
            format!("/{key}")
        }
        "unsorted" => {
            q.unsorted(a)?;
            "/leads/unsorted".into()
        }
        "history" => {
            q.arg("query", &a["query"]);
            q.filters(a, &["entity_type"]);
            q.filter_ids(a, &["entity_id", "pipeline_id", "created_by"]);
            q.range(a, "created", "created_at")?;
            "/today/history".into()
        }
        "notes" => {
            q.ids(
                "filter[entity_id]",
                a.get("entity_id").unwrap_or(&a["lead_id"]),
            );
            q.ids("filter[note_type]", &a["note_type"]);
            q.range(a, "created", "updated_at")?;
            format!("/{entity}/notes")
        }
        "events" => {
            if truth(&a["entity"]) {
                q.arg("filter[entity][]", &a["entity"]);
            }
            q.filter_ids(a, &["entity_id"]);
            q.filters(a, &["type", "pipeline_id"]);
            for (k, side) in [("to_status_id", "after"), ("from_status_id", "before")] {
                if truth(&a[k]) {
                    q.arg(
                        &format!("filter[value_{side}][leads_statuses][0][status_id]"),
                        &a[k],
                    );
                }
            }
            q.range(a, "created", "created_at")?;
            "/events".into()
        }
        _ => return Err("Неизвестный список".into()),
    };
    if matches!(key, "events" | "unsorted") && truth(&a["order"]) {
        q.arg("order[created_at]", &a["order"]);
    }
    if matches!(key, "leads" | "tasks" | "contacts" | "companies") && truth(&a["with_total"]) {
        q.put("with_total", 1);
    }
    io.collect(
        &path,
        q,
        key,
        a.get("all_pages").map_or(key == "users", truth),
    )
    .await
}
fn id(v: &Value) -> bool {
    v.as_f64().is_some_and(|n| n > 0. && n.fract() == 0.)
}
fn record<'a>(a: &'a Value, k: &str) -> Result<&'a Value> {
    if id(&a[k]) {
        Ok(&a[k])
    } else {
        Err(format!("{k}: нужен номер записи"))
    }
}
fn nonempty(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| !s.trim_matches(crm_core::space).is_empty())
}
fn request_id(a: &Value) -> Result<&str> {
    nonempty(&a["request_id"])
        .filter(|s| s.encode_utf16().count() <= 100)
        .ok_or_else(|| {
            "request_id: нужна строка до 100 знаков, своя на каждое новое копирование".into()
        })
}
fn optional(a: &Value, b: &mut Value, key: &str) {
    if !a[key].is_null() {
        b[key] = a[key].clone();
    }
}
fn owner(a: &Value) -> Result<&Value> {
    if a["responsible_user_id"].is_null() {
        Ok(&Value::Null)
    } else {
        record(a, "responsible_user_id")
    }
}
// Диапазон Date в JavaScript шире, чем у chrono. В каждом цикле
// григорианского календаря одинаковы месяцы, дни и високосные годы.
fn due_iso(due: f64) -> Result<String> {
    if !(-8_640_000_000_000.0..=8_640_000_000_000.0).contains(&due) {
        return Err("Invalid time value".into());
    }
    const CYCLE: i64 = 146_097 * 86_400;
    let seconds = due as i64;
    let time = DateTime::from_timestamp(seconds.rem_euclid(CYCLE), 0).unwrap();
    let year = i64::from(time.year()) + 400 * seconds.div_euclid(CYCLE);
    let year = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        format!("{year:+07}")
    };
    Ok(year + &time.to_rfc3339_opts(SecondsFormat::Millis, true)[4..])
}

async fn write(io: &Io<'_>, a: &Value) -> Result<Value> {
    let mut b = json!({});
    let (method, path) = match io.tool.name() {
        "move_lead_stage" => {
            b["stage_id"] = record(a, "status_id")?.clone();
            optional(a, &mut b, "loss_reason");
            let lead = record(a, "lead_id")?;
            io.call("PATCH", &format!("/api/deals/{}", text(lead)), Some(b))
                .await?;
            return Ok(json!({"ok":true,"lead_id":lead,"status_id":a["status_id"]}));
        }
        "add_task" => {
            b["title"] = json!(
                nonempty(&a["text"])
                    .ok_or("text: нужен текст задачи")?
                    .trim_matches(crm_core::space)
            );
            let due = unix(&a["complete_till"])?.ok_or("complete_till: нужен срок задачи")?;
            b["due_at"] = json!(due_iso(due)?);
            for (field, key) in [
                ("lead_id", "deal_id"),
                ("contact_id", "contact_id"),
                ("company_id", "company_id"),
                ("responsible_user_id", "owner_id"),
            ] {
                if !a[field].is_null() {
                    b[key] = record(a, field)?.clone();
                }
            }
            if truth(&a["task_type"]) {
                b["task_type"] = a["task_type"].clone();
            }
            ("POST", "/api/tasks".into())
        }
        "complete_task" => {
            b["completed"] = json!(true);
            if truth(&a["result"]) {
                b["result"] = a["result"].clone();
            }
            (
                "PATCH",
                format!("/api/tasks/{}", text(record(a, "task_id")?)),
            )
        }
        "add_note" => {
            b["body"] = json!(nonempty(&a["text"]).ok_or("text: нужен текст примечания")?);
            (
                "POST",
                format!("/api/deals/{}/notes", text(record(a, "lead_id")?)),
            )
        }
        "copy_pipeline" => {
            let id = text(record(a, "pipeline_id")?);
            let who = owner(a)?;
            let assign = a["assign"] != false;
            if a["preview"] == true {
                let target = if who.is_null() {
                    "source".to_string()
                } else {
                    text(who)
                };
                return io
                    .call(
                        "GET",
                        &format!(
                            "/api/pipelines/{id}/copy-preview?owner_id={target}&assign={}",
                            u8::from(assign)
                        ),
                        None,
                    )
                    .await;
            }
            b = json!({"owner_id":who,"assign":assign,"request_id":request_id(a)?});
            if !a["name"].is_null() {
                b["name"] = json!(nonempty(&a["name"]).ok_or("name: нужно название копии")?);
            }
            ("POST", format!("/api/pipelines/{id}/copy"))
        }
        "copy_leads" => {
            let ids = &a["lead_ids"];
            let ids = ids
                .as_array()
                .map_or_else(|| std::slice::from_ref(ids), Vec::as_slice);
            if ids.is_empty() || !ids.iter().all(id) {
                return Err("lead_ids: нужны номера сделок".into());
            }
            b = json!({"ids":ids,"stage_id":record(a,"status_id")?,"request_id":request_id(a)?});
            optional(a, &mut b, "loss_reason");
            if !a["responsible_user_id"].is_null() {
                b["owner_id"] = owner(a)?.clone();
            }
            ("POST", "/api/deals/bulk-copy".into())
        }
        _ => return Err("Неизвестный инструмент".into()),
    };
    io.call(method, &path, Some(b)).await
}

async fn import(io: &Io<'_>, a: &Value) -> Result<Value> {
    let root = "/api/import/plans";
    let plan = || number(a, "plan_id").map(|id| format!("{root}/{id}"));
    let fresh = a["plan_id"].is_null();
    match io.tool.name() {
        "import_help" => return io.call("GET", "/api/import/help", None).await,
        "import_apply" => {
            return io
                .call("POST", &format!("{}/apply", plan()?), Some(json!({})))
                .await;
        }
        "import_preview" if truth(&a["cancel"]) => {
            if fresh {
                return Err("plan_id: нужен номер плана, который снять".into());
            }
            return io
                .call("POST", &format!("{}/cancel", plan()?), Some(json!({})))
                .await;
        }
        "import_preview" => {}
        _ => return Err("Неизвестный инструмент".into()),
    }
    let mut b = json!({});
    if fresh {
        if a["kind"].is_null() || a["settings"].is_null() {
            return Err("Для нового плана нужны kind и settings (справка: import_help). Для существующего — plan_id".into());
        }
        b = json!({"kind":a["kind"],"settings":a["settings"]});
    } else if !a["settings"].is_null() || !a["kind"].is_null() {
        return Err("Настройки задаются только в первом вызове: другие настройки — новый план (без plan_id)".into());
    }
    optional(a, &mut b, "rows");
    optional(a, &mut b, "columns");
    if truth(&a["done"]) {
        b["done"] = json!(true);
    }
    if fresh {
        return io.call("POST", root, Some(b)).await;
    }
    let path = plan()?;
    if !a["rows"].is_null() {
        io.call("POST", &format!("{path}/rows"), Some(b)).await
    } else if truth(&b["done"]) {
        io.call("POST", &format!("{path}/compute"), Some(json!({})))
            .await
    } else {
        io.call("GET", &path, None).await
    }
}
