use super::*;
use schedule::Schedule;
use values::{int, value};

#[derive(Clone, Copy, PartialEq)]
enum Bulk {
    Create,
    Delete,
    Complete,
    Owner,
    Date,
    Type,
    Important,
}
use Bulk::*;

impl Bulk {
    fn label(self, n: usize, lang: &str) -> String {
        // В словарях русский и сербский различают три формы, английский две.
        let form = match (n % 10, n % 100) {
            (1, 11) | (2..=4, 12..=14) => 2,
            (1, _) => 0,
            (2..=4, _) => 1,
            _ => 2,
        };
        match lang {
            "en" => {
                let noun = if n == 1 { "task" } else { "tasks" };
                match self {
                    Create => format!("{n} {noun} created"),
                    Complete => format!("{n} {noun} completed"),
                    Delete => format!("{n} {noun} deleted"),
                    Owner | Date | Type | Important => {
                        let subject = match self {
                            Owner => "Assignee",
                            Date => "Due date",
                            Type => "Type",
                            _ => "Importance",
                        };
                        format!("{subject} changed for {n} {noun}")
                    }
                }
            }
            "sr" => {
                let noun = ["zadatak", "zadatka", "zadataka"][form];
                let verb = match self {
                    Create => ["Postavljen", "Postavljena", "Postavljeno"][form],
                    Delete => ["Obrisan", "Obrisana", "Obrisano"][form],
                    Complete => ["Završen", "Završena", "Završeno"][form],
                    Date => "Rok promenjen za",
                    Owner => "Izvršilac promenjen za",
                    Type => "Tip promenjen za",
                    Important => "Važnost promenjena za",
                };
                format!("{verb} {n} {noun}")
            }
            _ => {
                let noun = ["задача", "задачи", "задач"][form];
                let verb = match self {
                    Create => ["Поставлена", "Поставлены", "Поставлено"][form],
                    Delete => ["Удалена", "Удалены", "Удалено"][form],
                    Complete => ["Выполнена", "Выполнены", "Выполнено"][form],
                    Owner | Date | Type | Important => {
                        let verb = match self {
                            Owner => "Исполнитель изменён",
                            Date => "Срок изменён",
                            Type => "Тип изменён",
                            _ => "Важность изменена",
                        };
                        return format!(
                            "{verb} у {n} {}",
                            if form == 0 {
                                "задачи"
                            } else {
                                "задач"
                            }
                        );
                    }
                };
                format!("{verb} {n} {noun}")
            }
        }
    }
}

pub(super) fn task_label(n: usize, lang: &str) -> String {
    Create.label(n, lang)
}
pub(super) fn ids(body: &Value, max: usize, parse: fn(&Value) -> Option<i64>) -> Option<Vec<i64>> {
    let raw = body["ids"].as_array()?;
    if raw.is_empty() || raw.len() > max {
        return None;
    }
    let mut seen = HashSet::new();
    raw.iter()
        .map(|v| parse(v).filter(|n| seen.insert(*n)))
        .collect()
}

const COLUMNS: &str = "id,completed_at,completion_result,owner_id,task_type,important,due_at,duration_minutes,all_day,deleted_at,deleted_by";

impl Write<'_> {
    pub(super) fn watched_task(&self, id: i64) -> Result<Option<Value>> {
        self.db
            .prepare_cached(&format!("SELECT {COLUMNS} FROM tasks WHERE id=?"))?
            .query_row([id], object)
            .optional()
    }

    pub(super) fn create_tasks(&self) -> Result<JsonResponse> {
        let b = self.body;
        if b.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let invalid = || error(400, "Проверьте задачи и выбранные записи");
        let (Some(k), Some(ids)) = (Entity::parse(text(&b["kind"])), ids(b, 500, int)) else {
            return Ok(invalid());
        };
        let title = text(&b["title"]).trim_matches(space);
        let owner = int(&b["owner_id"]).unwrap_or(self.p.me());
        if title.is_empty() || title.encode_utf16().count() > 500 || !self.p.active_user(owner)? {
            return Ok(invalid());
        }
        if !self.p.may_assign_task(owner)? {
            return Ok(self.assignment_denied());
        }
        let rows = self.p.seen_ids(k.record(), &ids)?;
        if rows.len() != ids.len() {
            return Ok(error(404, "Одна из записей не найдена"));
        }
        // В массовой постановке из базы Node сохраняет срок строкой и не указывает автора.
        let due = value(&b["due_at"], 40);
        let kind = tasks::task_type(&b["task_type"]);
        let mut insert=self.db.prepare_cached("INSERT INTO tasks(title,task_type,due_at,contact_id,company_id,owner_id) VALUES(?,?,?,?,?,?)")?;
        let mut created = Vec::new();
        for row in rows {
            insert.execute((
                title,
                &kind,
                (!due.is_empty()).then_some(&due),
                (k == Contact).then_some(row),
                (k == Company).then_some(row),
                owner,
            ))?;
            created.push(self.db.last_insert_rowid());
        }
        let n = created.len();
        let undo = self.snapshot(
            &Create.label(n, self.lang),
            json!([{"table":"tasks","created":created}]),
        )?;
        Ok(JsonResponse::new(
            201,
            stringify(json!({"ok":true,"created":n,"undo":undo})),
        ))
    }

    pub(super) fn restore_task(&self, id: i64) -> Result<JsonResponse> {
        if self.p.decide(Record::Task, id, Action::Restore)? != Decision::Allowed {
            return Ok(error(404, "Задача не найдена в корзине"));
        }
        let deal: Option<i64> = self.db.query_row(
            "UPDATE tasks SET deleted_at=NULL,deleted_by=NULL WHERE id=? RETURNING deal_id",
            [id],
            |r| r.get(0),
        )?;
        if let Some(d) = deal {
            self.deal_event(d, "Задача восстановлена")?
        }
        Ok(done())
    }

    pub(super) fn change_tasks(&self, single: Option<i64>) -> Result<JsonResponse> {
        let b = self.body;
        let (action, ids) = if let Some(id) = single {
            (Delete, vec![id])
        } else {
            if b.is_null() {
                return Ok(error(500, "Ошибка сервера"));
            }
            let bad = || error(400, "Проверьте выбранные задачи");
            let action = match text(&b["action"]) {
                "owner" => Owner,
                "date" => Date,
                "complete" => Complete,
                "delete" => Delete,
                "type" => Type,
                "important" => Important,
                _ => return Ok(bad()),
            };
            let Some(ids) = ids(b, 1000, |v| {
                v.as_f64()
                    .filter(|n| *n >= 1. && n.fract() == 0.)
                    .map(|n| n as i64)
            }) else {
                return Ok(bad());
            };
            (action, ids)
        };
        if !self.p.can(if action == Delete {
            TASKS_DELETE
        } else {
            TASKS_EDIT
        }) {
            return Ok(forbidden());
        }
        let missing = || {
            error(
                404,
                if single.is_some() {
                    "Задача не найдена"
                } else {
                    "Одна из задач не найдена"
                },
            )
        };
        let rows = self.p.seen_ids(Record::Task, &ids)?;
        if rows.len() != ids.len() {
            return Ok(missing());
        }
        let mut before = Vec::with_capacity(rows.len());
        for &id in &rows {
            if !self.p.task_links_live(id)? {
                return Ok(missing());
            }
            before.push(
                self.watched_task(id)?
                    .ok_or(rusqlite::Error::QueryReturnedNoRows)?,
            );
        }
        if matches!(action, Owner | Date)
            && before
                .iter()
                .any(|r| !self.p.may_reschedule_task(r["owner_id"].as_i64()))
        {
            return Ok(error(403, tasks::RESCHEDULE));
        }
        let owner = int(&b["owner_id"]).unwrap_or_default();
        let kind = value(&b["task_type"], 50);
        let result = value(&b["result"], 5000);
        let plan = Schedule::parse(b, &Value::Null);
        if (action == Owner && !self.p.active_user(owner)?)
            || (action == Type && kind.trim_matches(space).is_empty())
            || (action == Date && plan.as_ref().is_none_or(|p| p.due.is_none()))
            || (action == Complete && before.iter().any(|r| !text(&r["completed_at"]).is_empty()))
            || (action == Important && !b["important"].is_boolean())
        {
            return Ok(error(400, "Проверьте массовое действие"));
        }
        if action == Owner
            && before.iter().any(|r| r["owner_id"] != owner)
            && !self.p.may_assign_task(owner)?
        {
            return Ok(self.assignment_denied());
        }
        let n = rows.len();
        let mut changes = vec![];
        for (id, old) in rows.into_iter().zip(before) {
            match action {
                Delete | Complete => {
                    let deal: Option<i64> = if action == Delete {
                        self.db.prepare_cached("UPDATE tasks SET deleted_at=CURRENT_TIMESTAMP,deleted_by=? WHERE id=? RETURNING deal_id")?.query_row((self.p.me(),id),|r|r.get(0))?
                    } else {
                        self.db.prepare_cached("UPDATE tasks SET completed_at=?,completion_result=? WHERE id=? RETURNING deal_id")?.query_row((now_iso(),result.trim_matches(space),id),|r|r.get(0))?
                    };
                    if let Some(d) = deal {
                        if action == Delete {
                            self.deal_event(d, "Задача перемещена в корзину")?
                        } else {
                            self.deal_event(
                                d,
                                &format!("Задача выполнена: {}", result.trim_matches(space)),
                            )?
                        }
                    }
                }
                Date => {
                    let p = plan.as_ref().ok_or(rusqlite::Error::InvalidQuery)?;
                    self.db
                        .prepare_cached(
                            "UPDATE tasks SET due_at=?,duration_minutes=?,all_day=? WHERE id=?",
                        )?
                        .execute((&p.due, p.duration, p.all_day, id))?;
                }
                Owner => {
                    self.db
                        .prepare_cached("UPDATE tasks SET owner_id=? WHERE id=?")?
                        .execute((owner, id))?;
                }
                Type => {
                    self.db
                        .prepare_cached("UPDATE tasks SET task_type=? WHERE id=?")?
                        .execute((kind.trim_matches(space), id))?;
                }
                Important => {
                    self.db
                        .prepare_cached("UPDATE tasks SET important=? WHERE id=?")?
                        .execute((b["important"] == true, id))?;
                }
                Create => unreachable!(),
            }
            let after = self
                .watched_task(id)?
                .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            if old != after {
                changes.push(json!({"table":"tasks","id":id,"before":old,"after":after}))
            }
        }
        let undo = if changes.is_empty() {
            Value::Null
        } else {
            self.snapshot(&action.label(n, self.lang), Value::Array(changes))?
        };
        Ok(ok(if single.is_some() {
            json!({"ok":true,"undo":undo})
        } else {
            json!({"ok":true,"count":n,"undo":undo})
        }))
    }
}
