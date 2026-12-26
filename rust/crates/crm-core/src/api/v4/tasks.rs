use super::*;
use leads::{num, text};
use std::collections::HashMap;

// None — такого вида записей нет, список пуст.
pub(super) fn params(r: &Input) -> Option<Query> {
    let f = &r.args["filter"];
    let yes = |v: &Arg| v.string() == "1" || v.text() == "true";
    let mut q = Serializer::new(String::new());
    let state = if r.with("only_deleted") {
        "deleted"
    } else {
        match f["state"].text() {
            s @ ("open" | "overdue" | "done" | "all") => s,
            _ if f["is_completed"].is_none() => "all",
            _ if yes(&f["is_completed"]) => "done",
            _ => "open",
        }
    };
    q.append_pair("state", state).append_pair("q", r.search());
    let kind = match &*f["entity_type"].string() {
        "leads" => "deal",
        "contacts" => "contact",
        "companies" => "company",
        _ if f["entity_type"].is_none() => "",
        _ => return None,
    };
    q.append_pair("entity", kind);
    let key = if kind.is_empty() {
        "deal_ids".to_owned()
    } else {
        format!("{kind}_ids")
    };
    for (name, target) in [
        ("entity_id", key.as_str()),
        ("id", "ids"),
        ("responsible_user_id", "owners"),
        ("created_by", "authors"),
        ("pipeline_id", "pipelines"),
    ] {
        q.append_pair(
            target,
            &f[name]
                .ids()
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    if let Some(id) = f["status_id"].ids().first() {
        q.append_pair("stage", &id.to_string());
    }
    q.append_pair("types", &f["task_type"].strings().join(","));
    if yes(&f["is_important"]) {
        q.append_pair("important", "1");
    }
    let created = f["updated_at"].filled(&f["created_at"]);
    q.append_pair("created_range", &created.range())
        .append_pair("completed_range", &f["completed_at"].range())
        .append_pair("due", &f["complete_till"].range());
    Some(Query::parse(&q.finish()))
}

impl Context<'_> {
    pub(super) fn tasks(&self, r: &Input) -> Result<JsonResponse> {
        let Some(page) = Page::parse(r) else {
            return Ok(error(400, "Проверьте пагинацию"));
        };
        let Some(q) = params(r) else {
            return Ok(empty());
        };
        let (mut rows, total) = crate::entities::api_tasks(
            self.db,
            self.p,
            &q,
            crate::query::Page {
                limit: page.limit + 1,
                offset: page.offset,
            },
            r.with_total(),
            r.args["filter"]
                .entries()
                .iter()
                .all(|(k, _)| k == "is_important"),
        )?;
        if rows.is_empty() {
            return Ok(empty());
        }
        let more = rows.len() > page.limit as usize;
        rows.truncate(page.limit as usize);
        let types = self.task_types()?;
        let checklist = r.with("checklist");
        let mut lists = HashMap::<i64, Vec<Value>>::new();
        if checklist && self.p.can(crate::access::catalog::SEE_NOTES) {
            let ids = json!(
                rows.iter()
                    .filter(|t| t["deleted_at"].is_null())
                    .map(|r| &r["id"])
                    .collect::<Vec<_>>()
            )
            .to_string();
            let sql = "SELECT id,task_id,text,done_at,done_by FROM task_checklist_items
               WHERE task_id IN (SELECT value FROM json_each(@ids)) ORDER BY task_id,sort_order,id";
            let items = self.rows(sql, &[("@ids", &ids)])?;
            for c in self.p.present_all(Kind::Checklist, items)? {
                lists.entry(num(&c["task_id"])).or_default().push(json!({
                    "id":c["id"],"text":c["text"],"is_done":!c["done_at"].is_null(),"done_at":unix(self.db,&c["done_at"]),"done_by":c["done_by"]
                }));
            }
        }
        let mut items = Vec::with_capacity(rows.len() + 1);
        for t in rows {
            let target = [
                ("leads", "deal_id"),
                ("contacts", "contact_id"),
                ("companies", "company_id"),
            ]
            .into_iter()
            .find(|(_, col)| num(&t[*col]) != 0);
            let done = !text(&t["completed_at"]).is_empty();
            let created = num(&t["created_by"]);
            let type_id = types.iter().position(|v| v == &t["task_type"]).unwrap_or(0) + 1;
            let result = if done {
                json!({"text":text(&t["completion_result"])})
            } else {
                json!([])
            };
            let mut task = json!({"id":t["id"],"created_by":created,"updated_by":created,
                "created_at":unix(self.db,&t["created_at"]),"updated_at":unix(self.db,&t[if done{"completed_at"}else{"created_at"}]),
                "responsible_user_id":t["owner_id"],"group_id":0,"entity_id":target.map(|(_,col)|&t[col]),"entity_type":target.map(|(kind,_)|kind),
                "duration":num(&t["duration_minutes"])*60,"is_completed":done,"task_type_id":type_id,"task_type_name":t["task_type"],
                "text":t["title"],"result":result,"complete_till":unix(self.db,&t["due_at"]),"completed_at":unix(self.db,&t["completed_at"]),
                "all_day":t["all_day"]==1,"is_important":t["important"]==1,"account_id":1});
            if checklist {
                task["_embedded"] =
                    json!({"checklist":lists.remove(&num(&t["id"])).unwrap_or_default()});
            }
            items.push(task);
        }
        if more {
            items.push(Value::Null);
        }
        Ok(page.list("tasks", items, total))
    }
}
