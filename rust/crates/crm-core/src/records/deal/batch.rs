use super::*;
use crate::query::Query;
use schedule::Schedule;

const BAD_IDS: &str = "Выберите от 1 до 10 000 сделок без повторов";

enum Batch<'a> {
    Owner(i64),
    Stage(i64, String, &'a str),
    Delete(&'a str),
    Tags(Vec<String>),
    Field(i64, String, &'a str),
    Task {
        title: &'a str,
        kind: String,
        owners: Vec<i64>,
        plan: Schedule,
    },
}

fn plural(n: usize) -> usize {
    match (n % 10, n % 100) {
        (1, 11) | (2..=4, 12..=14) => 2,
        (1, _) => 0,
        (2..=4, _) => 1,
        _ => 2,
    }
}

impl Batch<'_> {
    fn label(&self, rows: &[Value], lang: &str) -> String {
        let n = match self {
            Self::Stage(stage, ..) => rows.iter().filter(|row| row["stage_id"] != *stage).count(),
            _ => rows.len(),
        };
        let f = plural(n);
        let sr = ["posao", "posla", "poslova"][f];
        let en = if n == 1 { "deal" } else { "deals" };
        let ru = ["сделка", "сделки", "сделок"][f];
        let of = match lang {
            "en" => format!("for {n} {en}"),
            "sr" => format!("za {n} {sr}"),
            _ => format!(
                "у {n} {}",
                if f == 0 {
                    "сделки"
                } else {
                    "сделок"
                }
            ),
        };
        match (self, lang) {
            (Self::Task { .. }, _) => bulk::task_label(n, lang),
            (Self::Stage(_, s, _), "en") => format!("{n} {en} moved to “{s}”"),
            (Self::Stage(_, s, _), "sr") => format!(
                "{} {n} {sr} u „{s}“",
                ["Premešten", "Premeštena", "Premešteno"][f]
            ),
            (Self::Stage(_, s, _), _) => format!(
                "{} {n} {ru} в «{s}»",
                ["Перенесена", "Перенесены", "Перенесено"][f]
            ),
            (Self::Delete(_), "en") => format!("{n} {en} deleted"),
            (Self::Delete(_), "sr") => {
                format!("{} {n} {sr}", ["Obrisan", "Obrisana", "Obrisano"][f])
            }
            (Self::Delete(_), _) => format!("{} {n} {ru}", ["Удалена", "Удалены", "Удалено"][f]),
            (Self::Owner(_), "en") => format!("Owner changed {of}"),
            (Self::Owner(_), "sr") => format!("Odgovorni promenjen {of}"),
            (Self::Owner(_), _) => format!("Ответственный изменён {of}"),
            (Self::Tags(_), "en") => format!("Tags changed {of}"),
            (Self::Tags(_), "sr") => format!("Oznake promenjene {of}"),
            (Self::Tags(_), _) => format!("Теги изменены {of}"),
            (Self::Field(_, s, _), "en") => format!("Field “{s}” changed {of}"),
            (Self::Field(_, s, _), "sr") => format!("Polje „{s}“ promenjeno {of}"),
            (Self::Field(_, s, _), _) => format!("Поле «{s}» изменено {of}"),
        }
    }
}

fn tags(s: &str) -> indexmap::IndexMap<String, &str> {
    let mut out = indexmap::IndexMap::new();
    for tag in s
        .split(',')
        .map(|s| s.trim_matches(space))
        .filter(|s| !s.is_empty())
    {
        out.entry(tag.to_lowercase()).or_insert(tag);
    }
    out
}
pub(in crate::records) fn merged_tags(
    rows: &[Value],
    body: &Value,
) -> std::result::Result<Vec<String>, JsonResponse> {
    let mode = text(&body["mode"]);
    let bad = || error(400, "Проверьте теги");
    let s = body["tags"]
        .as_str()
        .filter(|s| s.encode_utf16().count() <= 1000)
        .ok_or_else(bad)?;
    if !matches!(mode, "replace" | "add" | "remove") {
        return Err(bad());
    }
    let incoming = tags(s);
    if mode != "replace" && incoming.is_empty() {
        return Err(error(400, "Укажите теги"));
    }
    rows.iter()
        .map(|r| {
            let mut old = tags(text(&r["tags"]));
            match mode {
                "replace" => old = incoming.clone(),
                "add" => {
                    for (key, tag) in &incoming {
                        old.entry(key.clone()).or_insert(tag);
                    }
                }
                _ => old.retain(|key, _| !incoming.contains_key(key)),
            }
            let result = old.into_values().collect::<Vec<_>>().join(", ");
            if result.encode_utf16().count() > 1000 {
                return Err(error(400, "Слишком много тегов"));
            }
            Ok(result)
        })
        .collect()
}

impl Write<'_> {
    pub(in crate::records) fn batch_ids(&self) -> Result<Result<Vec<i64>, JsonResponse>> {
        let b = self.body;
        if let Some(raw) = b["query"].as_str() {
            let q = Query::bulk(raw);
            let ids = match crate::deals::bulk_ids(self.db, self.p, &q)? {
                Ok(ids) => ids,
                Err(e) => return Ok(Err(e)),
            };
            if ids.len() > 10000 {
                return Ok(Err(error(
                    400,
                    "За один раз — не больше 10 000 сделок, сузьте фильтр",
                )));
            }
            if b.get("expected").and_then(numeric) != Some(ids.len() as f64) {
                return Ok(Err(error(
                    409,
                    "Список сделок изменился, пока вы выбирали. Проверьте выбор и повторите",
                )));
            }
            if ids.is_empty() {
                return Ok(Err(error(400, BAD_IDS)));
            }
            return Ok(Ok(ids));
        }
        Ok(bulk::ids(b, 10000, int).ok_or_else(|| error(400, BAD_IDS)))
    }

    pub(in crate::records) fn bulk_deals(&self) -> Result<JsonResponse> {
        let b = self.body;
        if b.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let action = text(&b["action"]);
        let right = match action {
            "task" => TASKS_CREATE,
            "delete" => DEALS_DELETE,
            "owner" | "stage" | "tags" | "field" => DEALS_EDIT,
            _ => return Ok(error(400, "Неизвестное действие")),
        };
        if !self.p.can(right) {
            return Ok(forbidden());
        }
        let ids = match self.batch_ids()? {
            Ok(ids) => ids,
            Err(e) => return Ok(e),
        };
        let visible = self.p.seen_ids(Record::Deal, &ids)?;
        if visible.len() != ids.len() {
            return Ok(error(404, "Одна из сделок не найдена"));
        }
        let rows=self.db.prepare_cached("SELECT id,owner_id,stage_id,tags FROM deals WHERE id IN (SELECT value FROM json_each(?)) ORDER BY id")?
            .query_map([stringify(&visible)],object)?.collect::<Result<Vec<_>>>()?;
        let owner = int(&b["owner_id"]);
        let reason = if b["loss_reason"].is_null() {
            Some("")
        } else {
            reason(&b["loss_reason"])
        };
        let batch = match action {
            "owner" => {
                let owner = owner.unwrap_or_default();
                if !self.p.active_user(owner)? {
                    return Ok(error(400, "Проверьте ответственного"));
                }
                if rows.iter().any(|r| r["owner_id"] != owner) && !self.p.may_assign_owner(owner)? {
                    return Ok(self.owner_denied());
                }
                Batch::Owner(owner)
            }
            "stage" => {
                let stage = int(&b["stage_id"]).unwrap_or_default();
                let Some(target) = self.stage(stage)? else {
                    return Ok(error(400, "Этап не найден"));
                };
                let Some(reason) = reason else {
                    return Ok(error(400, "Проверьте причину отказа"));
                };
                let reason = if target["kind"] == "lost" {
                    if missing(reason) {
                        return Ok(error(400, REQUIRED));
                    }
                    reason
                } else {
                    ""
                };
                Batch::Stage(stage, text(&target["name"]).to_owned(), reason)
            }
            "delete" => {
                let Some(reason) = reason.filter(|s| !missing(s)) else {
                    return Ok(error(
                        400,
                        "Укажите причину закрытия: без неё сделку не удалить",
                    ));
                };
                Batch::Delete(reason)
            }
            "field" => {
                let f = int(&b["field_id"]).unwrap_or_default();
                let field = self
                    .db
                    .query_row(
                        "SELECT * FROM custom_fields WHERE id=? AND entity_type='deal'",
                        [f],
                        object,
                    )
                    .optional()?;
                let v = b["value"]
                    .as_str()
                    .map(|s| s.trim_matches(space))
                    .filter(|s| s.encode_utf16().count() <= 1000);
                let (Some(field), Some(v)) = (field, v) else {
                    return Ok(error(400, "Проверьте поле"));
                };
                if num(&field["api_only"]) != 0 {
                    return Ok(error(403, "Это поле заполняется только через API"));
                }
                if let Some(msg) = fields::validate(&field, v) {
                    return Ok(error(400, msg));
                }
                Batch::Field(f, text(&field["name"]).to_owned(), v)
            }
            "tags" => match merged_tags(&rows, b) {
                Ok(v) => Batch::Tags(v),
                Err(e) => return Ok(e),
            },
            "task" => {
                let title = text(&b["title"]).trim_matches(space);
                let kind = value(&b["task_type"], 50);
                let kind = if kind.is_empty() {
                    "Связаться".into()
                } else {
                    kind
                };
                let per_deal = b["owner_mode"] == "deal";
                let assignee = owner.unwrap_or(self.p.me());
                let Some(plan) = Schedule::parse(b, &Value::Null) else {
                    return Ok(error(400, "Проверьте задачу"));
                };
                if title.is_empty()
                    || title.encode_utf16().count() > 500
                    || (!per_deal && !self.p.active_user(assignee)?)
                {
                    return Ok(error(400, "Проверьте задачу"));
                }
                let mut owners = Vec::with_capacity(rows.len());
                let mut off = 0;
                for r in &rows {
                    let n = if per_deal {
                        r["owner_id"].as_i64().unwrap_or(self.p.me())
                    } else {
                        assignee
                    };
                    if per_deal && !r["owner_id"].is_null() && !self.p.active_user(n)? {
                        off += 1;
                    }
                    owners.push(n);
                }
                if off > 0 {
                    let noun = if plural(off) == 0 {
                        "сделки"
                    } else {
                        "сделок"
                    };
                    return Ok(error(
                        400,
                        &format!("У {off} {noun} ответственный отключён — выберите исполнителя"),
                    ));
                }
                for &n in &owners {
                    if !self.p.may_assign_task(n)? {
                        return Ok(self.assignment_denied());
                    }
                }
                Batch::Task {
                    title,
                    kind,
                    owners,
                    plan,
                }
            }
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        // Сначала проверена вся пачка. Ошибка в последней строке не должна оставить первые.
        let field = if let Batch::Field(f, ..) = &batch {
            Some(*f)
        } else {
            None
        };
        let snapshot = self.watch_deals(&visible, field)?;
        for (i, row) in rows.iter().enumerate() {
            self.apply_deal(&batch, i, row)?;
        }
        let undo = self.finish_deal(snapshot, &batch.label(&rows, self.lang))?;
        Ok(ok(json!({"ok":true,"updated":rows.len(),"undo":undo})))
    }
    fn apply_deal(&self, batch: &Batch<'_>, i: usize, row: &Value) -> Result<()> {
        let id = num(&row["id"]);
        match batch {
            Batch::Owner(owner) => {
                self.db
                    .prepare_cached(
                        "UPDATE deals SET owner_id=?,updated_at=CURRENT_TIMESTAMP WHERE id=?",
                    )?
                    .execute((owner, id))?;
                self.deal_event(id, "Ответственный изменён")
            }
            Batch::Stage(stage, name, reason) => {
                if row["stage_id"] == *stage {
                    return Ok(());
                }
                self.db.prepare_cached("UPDATE deals SET stage_id=?,loss_reason=?,updated_at=CURRENT_TIMESTAMP WHERE id=?")?.execute((stage,reason,id))?;
                let suffix = if reason.is_empty() {
                    String::new()
                } else {
                    format!(" · {reason}")
                };
                self.deal_event(id, &format!("Этап изменён: {name}{suffix}"))?;
                self.enter(id, *stage, self.p.me())
            }
            Batch::Tags(tags) => {
                self.db
                    .prepare_cached(
                        "UPDATE deals SET tags=?,updated_at=CURRENT_TIMESTAMP WHERE id=?",
                    )?
                    .execute((&tags[i], id))?;
                self.deal_event(id, "Теги изменены")
            }
            Batch::Delete(reason) => {
                self.deal_event(
                    id,
                    &format!("Сделка перемещена в корзину · причина: {reason}"),
                )?;
                self.db
                    .prepare_cached(
                        "UPDATE deals SET loss_reason=?,deleted_at=CURRENT_TIMESTAMP WHERE id=?",
                    )?
                    .execute((reason, id))?;
                Ok(())
            }
            Batch::Field(f, name, v) => {
                self.upsert(*f, id, v)?;
                self.deal_event(id, &format!("Поле «{name}» изменено"))
            }
            Batch::Task {
                title,
                kind,
                owners,
                plan,
            } => {
                self.db.prepare_cached("INSERT INTO tasks(title,task_type,due_at,duration_minutes,all_day,deal_id,owner_id,created_by,important) VALUES(?,?,?,?,?,?,?,?,?)")?
                    .execute(params![title,kind,plan.due,plan.duration,plan.all_day,id,owners[i],self.p.me(),self.body["important"]==true])?;
                self.deal_event(id, "Задача создана массовым действием")
            }
        }
    }
}

#[test]
fn merge_keeps_first_spelling() {
    assert_eq!(
        tags(" ТЕГ, тег, ,ещё").into_values().collect::<Vec<_>>(),
        ["ТЕГ", "ещё"]
    );
}
