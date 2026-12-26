use super::*;
use crate::{entities, query::Query};

const BAD_ITEM: &str = "Проверьте пункт чек-листа";
pub(super) fn item(v: &Value) -> Option<&str> {
    let s = v.as_str()?.trim_matches(space);
    (1..=300).contains(&s.encode_utf16().count()).then_some(s)
}

pub(super) fn items(v: &Value) -> Option<Vec<&str>> {
    if v.is_null() {
        return Some(vec![]);
    }
    v.as_array()?
        .iter()
        .map(item)
        .collect::<Option<Vec<_>>>()
        .filter(|v| v.len() <= 50)
}

#[derive(Clone, Copy)]
pub(crate) enum Checklist {
    Add,
    Edit(i64),
    Remove(i64),
}

impl Write<'_> {
    pub(super) fn append_items(&self, task: i64, items: &[&str]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let first: i64 = self.db.query_row(
            "SELECT COALESCE(MAX(sort_order),0)+1 FROM task_checklist_items WHERE task_id=?",
            [task],
            |r| r.get(0),
        )?;
        let mut insert = self.db.prepare_cached(
            "INSERT INTO task_checklist_items(task_id,text,sort_order,created_by) VALUES(?,?,?,?)",
        )?;
        for (i, s) in items.iter().enumerate() {
            insert.execute((task, s, first + i as i64, self.p.me()))?;
        }
        Ok(())
    }

    pub(super) fn checklist(&self, task: i64, action: Checklist) -> Result<JsonResponse> {
        // У пунктов, в отличие от PATCH задачи, не проверяют корзину связанных записей.
        if self.p.decide(Record::Task, task, Action::Read)? != Decision::Allowed {
            return Ok(error(404, "Задача не найдена"));
        }
        if self
            .db
            .prepare_cached("SELECT 1 FROM tasks WHERE id=? AND COALESCE(completed_at,'')<>''")?
            .exists([task])?
        {
            return Ok(error(409, "Задача выполнена"));
        }
        match action {
            Checklist::Add => {
                if !self.p.can(SEE_NOTES) {
                    return Ok(forbidden());
                }
                if self.body.is_null() {
                    return Ok(error(500, "Ошибка сервера"));
                }
                let Some(s) = item(&self.body["text"]) else {
                    return Ok(error(400, BAD_ITEM));
                };
                let n: i64 = self.db.query_row(
                    "SELECT count(*) FROM task_checklist_items WHERE task_id=?",
                    [task],
                    |r| r.get(0),
                )?;
                if n >= 50 {
                    return Ok(error(400, "В чек-листе не больше 50 пунктов"));
                }
                self.append_items(task, &[s])?;
            }
            Checklist::Edit(id) | Checklist::Remove(id) => {
                if !self.p.can(SEE_NOTES) {
                    return Ok(error(404, "Пункт не найден"));
                }
                let Some(old) = self
                    .db
                    .query_row(
                        "SELECT text FROM task_checklist_items WHERE id=? AND task_id=?",
                        (id, task),
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                else {
                    return Ok(error(404, "Пункт не найден"));
                };
                if matches!(action, Checklist::Remove(_)) {
                    self.db
                        .execute("DELETE FROM task_checklist_items WHERE id=?", [id])?;
                } else {
                    if self.body.is_null() {
                        return Ok(error(500, "Ошибка сервера"));
                    }
                    let raw = self.body.get("text");
                    let done = self.body.get("done");
                    if (raw.is_none() && done.is_none()) || done.is_some_and(|v| !v.is_boolean()) {
                        return Ok(error(400, BAD_ITEM));
                    }
                    if let Some(raw) = raw {
                        let Some(s) = item(raw) else {
                            return Ok(error(400, BAD_ITEM));
                        };
                        let s = match self.p.keep_hidden_text(&old, s) {
                            Ok(s) => s,
                            Err(m) => return Ok(error(409, m)),
                        };
                        self.db.execute(
                            "UPDATE task_checklist_items SET text=? WHERE id=?",
                            (s, id),
                        )?;
                    }
                    if let Some(done) = done.and_then(Value::as_bool) {
                        self.db.execute(
                            "UPDATE task_checklist_items SET done_at=?,done_by=? WHERE id=?",
                            (done.then(now_iso), done.then_some(self.p.me()), id),
                        )?;
                    }
                }
            }
        }
        // Тот же SELECT и маски, что у GET, но до COMMIT на том же соединении.
        let mut response = entities::read(
            self.db,
            self.p,
            &entities::Handler::Checklist(task),
            &Query::default(),
        )?;
        if matches!(action, Checklist::Add) {
            response.status = 201
        }
        Ok(response)
    }
}
