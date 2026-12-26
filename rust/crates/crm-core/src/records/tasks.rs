use super::*;
use crate::access::Scope;
use schedule::Schedule;
use values::{int, value};

pub(super) const RESCHEDULE: &str =
    "Срок и исполнителя меняет администратор или исполнитель задачи";
const BAD_TASK: &str = "Проверьте задачу";

#[derive(Default)]
struct Links {
    deal: Option<i64>,
    contact: Option<i64>,
    company: Option<i64>,
}
impl Links {
    fn parent(&self) -> Option<(&'static str, i64)> {
        self.deal
            .map(|n| ("deal", n))
            .or_else(|| self.contact.map(|n| ("contact", n)))
            .or_else(|| self.company.map(|n| ("company", n)))
    }
}
pub(super) fn task_type(v: &Value) -> String {
    let kind = value(v, 50);
    if kind.is_empty() {
        "Связаться".into()
    } else {
        kind
    }
}

impl Write<'_> {
    pub(super) fn assignment_denied(&self) -> JsonResponse {
        error(
            403,
            if self.p.scope() == Scope::Own {
                "Можно назначать задачи только себе"
            } else {
                "Можно назначать только сотрудникам своего отдела"
            },
        )
    }

    fn task_links(&self, old: &Value) -> Result<Option<Links>> {
        let keys = [
            ("deal_id", Record::Deal),
            ("contact_id", Record::Contact),
            ("company_id", Record::Company),
        ];
        let mut next = keys.map(|(key, _)| int(self.body.get(key).unwrap_or(&old[key])));
        let relinked = keys
            .iter()
            .zip(next)
            .any(|((key, _), n)| n.is_some() && n != old[key].as_i64());
        for ((key, kind), n) in keys.into_iter().zip(&mut next) {
            let before = old[key].as_i64();
            if *n == before {
                continue;
            }
            // Окно отправляет скрытый номер пустым. Только явная новая связь его вытесняет.
            if let Some(id) = *n {
                if !self.p.visible(kind, id, Trash::Live)? {
                    return Ok(None);
                }
            } else if !relinked
                && let Some(id) = before
                && !self.p.visible(kind, id, Trash::Live)?
            {
                *n = before;
            }
        }
        let [deal, contact, company] = next;
        Ok(
            (company.is_none() || (deal.is_none() && contact.is_none())).then_some(Links {
                deal,
                contact,
                company,
            }),
        )
    }

    pub(super) fn task(&self, id: Option<i64>) -> Result<JsonResponse> {
        let old = if let Some(id) = id {
            if self.p.decide(Record::Task, id, Action::Edit)? != Decision::Allowed {
                return Ok(error(404, "Задача не найдена"));
            }
            self.db
                .query_row("SELECT * FROM tasks WHERE id=?", [id], object)?
        } else {
            Value::Null
        };
        let b = self.body;
        if b.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let get = |key: &str| b.get(key).unwrap_or(&old[key]);
        let kind = task_type(get("task_type"));
        let raw = get("title");
        let title = if b.get("title").is_none() {
            text(raw).trim_matches(space)
        } else if raw.is_null() {
            ""
        } else if let Some(s) = raw.as_str() {
            match self.p.keep_hidden_text(text(&old["title"]), s) {
                Ok(t) => t.trim_matches(space),
                Err(m) => return Ok(error(409, m)),
            }
        } else {
            return Ok(error(400, BAD_TASK));
        };
        if title.encode_utf16().count() > 500
            || (title.is_empty() && !matches!(&*kind, "пинг" | "Встреча" | "КП"))
        {
            return Ok(error(400, BAD_TASK));
        }
        let Some(links) = self.task_links(&old)? else {
            return Ok(error(400, BAD_TASK));
        };
        let owner = int(get("owner_id")).or_else(|| id.is_none().then_some(self.p.me()));
        let previous = old["owner_id"].as_i64();
        if let Some(n) = owner
            && !self.p.entity_owner_exists(n, previous)?
        {
            return Ok(error(400, BAD_TASK));
        }
        let changed = owner != previous;
        if changed && !self.p.may_assign_task(owner.unwrap_or_default())? {
            return Ok(self.assignment_denied());
        }
        let important = if b.get("important").is_none() {
            num(&old["important"]) == 1
        } else {
            b["important"] == true
        };
        let completed = &b["completed"];
        let mut result = text(&old["completion_result"]);
        let input = value(&b["result"], 5000);
        if id.is_some() {
            if completed == true {
                if text(&b["result"])
                    .trim_matches(space)
                    .encode_utf16()
                    .count()
                    > 5000
                {
                    return Ok(error(400, "Результат слишком длинный"));
                }
                result = match self.p.keep_hidden_text(result, &input) {
                    Ok(s) => s,
                    Err(m) => return Ok(error(409, m)),
                };
            } else if completed == false {
                result = ""
            }
        }
        let Some(plan) = Schedule::parse(b, &old) else {
            return Ok(error(400, "Проверьте срок задачи"));
        };
        let Links {
            deal,
            contact,
            company,
        } = links;
        let Some(id) = id else {
            let Some(files) = self.attachments(links.parent())? else {
                return Ok(error(400, "Проверьте файлы задачи"));
            };
            if !files.is_empty() && !self.p.can(FILES_UPLOAD) {
                return Ok(forbidden());
            }
            let Some(items) = checklist::items(&b["checklist"]) else {
                return Ok(error(400, "Проверьте чек-лист"));
            };
            if !items.is_empty() && !self.p.can(SEE_NOTES) {
                return Ok(forbidden());
            }
            self.db.execute(
                "INSERT INTO tasks(title,task_type,due_at,duration_minutes,all_day,deal_id,
                 contact_id,company_id,owner_id,attachments_json,created_by,important)
                 VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
                params![
                    title,
                    kind,
                    plan.due,
                    plan.duration,
                    plan.all_day,
                    deal,
                    contact,
                    company,
                    owner,
                    stringify(files),
                    self.p.me(),
                    important
                ],
            )?;
            let task = self.db.last_insert_rowid();
            self.append_items(task, &items)?;
            if let Some(d) = deal {
                self.deal_event(d, "Задача создана")?
            }
            return Ok(JsonResponse::new(201, stringify(json!({"id":task}))));
        };
        let moved = Schedule::parse(&Value::Null, &old).as_ref() != Some(&plan);
        let was = old["completed_at"].as_str();
        if !self.p.may_reschedule_task(previous) {
            if moved || changed {
                return Ok(error(403, RESCHEDULE));
            }
            if completed == false && was.is_some_and(|s| !s.is_empty()) {
                return Ok(error(
                    403,
                    "Вернуть задачу в работу может администратор или исполнитель",
                ));
            }
        }
        let stamp = match completed.as_bool() {
            Some(true) => Some(now_iso()),
            Some(false) => None,
            None => was.map(str::to_owned),
        };
        self.db.execute(
            "UPDATE tasks SET title=?,task_type=?,due_at=?,duration_minutes=?,all_day=?,owner_id=?,
             deal_id=?,contact_id=?,company_id=?,completed_at=?,completion_result=?,important=? WHERE id=?",
            params![
                title, kind, plan.due, plan.duration, plan.all_day, owner,
                deal, contact, company, stamp, result, important, id
            ],
        )?;
        if let Some(d) = deal {
            if important != (old["important"] == 1) {
                self.deal_event(
                    d,
                    if important {
                        "Задача отмечена важной"
                    } else {
                        "Задача больше не важная"
                    },
                )?
            }
            if changed {
                let name: Option<String> = self
                    .db
                    .query_row("SELECT name FROM users WHERE id=?", [owner], |r| r.get(0))
                    .optional()?;
                self.deal_event(
                    d,
                    &format!(
                        "Исполнитель задачи: {}",
                        name.as_deref()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("без исполнителя")
                    ),
                )?;
            }
            if moved {
                self.deal_event(d, "Срок задачи изменён")?
            }
            if b.get("completed").is_some() {
                let event = if stamp.as_deref().is_none_or(str::is_empty) {
                    "Задача возвращена в работу".into()
                } else if result.is_empty() {
                    "Задача выполнена".into()
                } else {
                    format!("Задача выполнена: {result}")
                };
                self.deal_event(d, &event)?;
            }
        }
        Ok(ok(self.p.present(
            Kind::Task,
            json!({"ok":true,"completion_result":result}),
        )?))
    }
}
