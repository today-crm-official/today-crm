use super::*;
use values::{int, js, value};

pub(crate) enum Patch {
    Stage(i64),
    Fields {
        kind: Record,
        path: &'static str,
        id: Option<i64>,
    },
}

pub(crate) fn route(parts: &[&str]) -> Option<(Declaration, Patch)> {
    match parts {
        ["v1", "deals", n, "stage"] if !n.is_empty() => Some((
            Declaration::api_key("deals:write", &[DEALS_EDIT]),
            Patch::Stage(id(n)?),
        )),
        ["v4", name, rest @ ..] => {
            let (kind, path, right) = match *name {
                "leads" => (Record::Deal, "leads", DEALS_EDIT),
                "contacts" => (Record::Contact, "contacts", CONTACTS_EDIT),
                "companies" => (Record::Company, "companies", CONTACTS_EDIT),
                _ => return None,
            };
            let id = match rest {
                [] => None,
                [n] if !n.is_empty() => Some(id(n)?),
                _ => return None,
            };
            Some((
                Declaration::api_key("fields:write", &[right]),
                Patch::Fields { kind, path, id },
            ))
        }
        _ => None,
    }
}

fn problem(status: u16, detail: impl AsRef<str>) -> JsonResponse {
    let title = match status {
        404 => "Not Found",
        403 => "Forbidden",
        _ => "Bad Request",
    };
    JsonResponse::new(
        status,
        stringify(json!({"title":title,"status":status,"detail":detail.as_ref()})),
    )
}

impl Patch {
    pub(crate) fn denied(&self) -> JsonResponse {
        match self {
            Self::Stage(_) => forbidden(),
            Self::Fields { .. } => problem(403, "Нет прав на это действие"),
        }
    }

    pub(crate) fn run(
        &self,
        db: &Connection,
        p: &Policy<'_>,
        actor: &Actor,
        body: &Value,
        key: i64,
    ) -> Result<JsonResponse> {
        actor.set(p.me());
        let ctx = Write {
            db,
            p,
            actor,
            body,
            lang: "ru",
            headers: None,
        };
        match self {
            Self::Stage(id) => ctx.move_stage(*id),
            Self::Fields { kind, id, path } => ctx.api_fields(*kind, *id, path, key),
        }
    }
}

struct Change {
    field: Value,
    value: String,
}

impl Write<'_> {
    fn move_stage(&self, id: i64) -> Result<JsonResponse> {
        let missing = || error(404, "Сделка не найдена");
        if !self.p.visible(Record::Deal, id, Trash::Live)? {
            return Ok(missing());
        }
        let sql = "SELECT d.stage_id,d.owner_id,s.pipeline_id FROM deals d JOIN stages s ON s.id=d.stage_id WHERE d.id=?";
        let Some(deal) = self
            .db
            .prepare_cached(sql)?
            .query_row([id], object)
            .optional()?
        else {
            return Ok(missing());
        };
        let target = int(&self.body["stage_id"]).unwrap_or_default();
        let Some(stage) = self
            .stage(target)?
            .filter(|s| s["pipeline_id"] == deal["pipeline_id"])
        else {
            return Ok(error(400, "Выберите этап этой воронки"));
        };
        if deal["stage_id"] == target {
            return Ok(ok(json!({"id":id,"stage_id":target,"unchanged":true})));
        }
        let lost = stage["kind"] == "lost";
        let reason = value(&self.body["loss_reason"], 120);
        if lost && reason.is_empty() {
            return Ok(error(400, "Укажите причину отказа"));
        }
        // При подготовке UPDATE SQLite компилирует и триггеры истории,
        // поиска и вебхуков. Писатель использует один и тот же оператор.
        let sql =
            "UPDATE deals SET stage_id=?,loss_reason=?,updated_at=CURRENT_TIMESTAMP WHERE id=?";
        self.db.prepare_cached(sql)?.execute((
            target,
            if lost { reason.as_str() } else { "" },
            id,
        ))?;
        let via = if self.p.personal_key() {
            ""
        } else {
            " через API"
        };
        self.deal_event(id, &format!("Этап изменён{via}: {}", text(&stage["name"])))?;
        // Автор перехода общего ключа — система. Только правила получают
        // ответственного как резервного автора, если он ещё назначен.
        let author = if self.p.personal_key() {
            self.p.me()
        } else {
            num(&deal["owner_id"])
        };
        self.enter(id, target, author)?;
        Ok(ok(json!({"id":id,"stage_id":target})))
    }

    fn changes(
        &self,
        kind: &str,
        item: &Value,
        prefix: &str,
    ) -> Result<Result<Vec<Change>, JsonResponse>> {
        let bad = |detail: String| Ok(Err(problem(400, format!("{prefix}{detail}"))));
        let Some(list) = item["custom_fields_values"]
            .as_array()
            .filter(|v| !v.is_empty())
        else {
            return bad("Нужен custom_fields_values: [{ field_id, values: [{ value }] }]".into());
        };
        if list.len() > 100 {
            return bad("Не больше 100 полей за раз".into());
        }
        let mut changes = Vec::with_capacity(list.len());
        let mut stmt = self
            .db
            .prepare_cached("SELECT * FROM custom_fields WHERE id=?")?;
        for (i, c) in list.iter().enumerate() {
            let at = format!("custom_fields_values[{i}]");
            let field = stmt.query_row([int(&c["field_id"])], object).optional()?;
            let Some(field) = field.filter(|f| f["entity_type"] == kind) else {
                let id = match c.get("field_id") {
                    None => "undefined".to_owned(),
                    Some(Value::Null) => "null".to_owned(),
                    Some(v) => js(v),
                };
                return bad(format!("{at}: поля {id} у этой сущности нет"));
            };
            let values = &c["values"];
            if !values.is_null() && !values.is_array() {
                return bad(format!("{at}.values — массив"));
            }
            let raw = &values[0]["value"];
            if raw.is_array() || raw.is_object() {
                return bad(format!("{at}: значение — строка или число"));
            }
            let value = js(raw).trim_matches(space).to_owned();
            let name = text(&field["name"]);
            if value.encode_utf16().count() > 1000 {
                return bad(format!("«{name}»: значение длиннее 1000 знаков"));
            }
            if let Some(reason) = fields::validate(&field, &value) {
                return bad(format!("«{name}»: {reason}"));
            }
            changes.push(Change { field, value });
        }
        Ok(Ok(changes))
    }

    fn api_fields(
        &self,
        kind: Record,
        id: Option<i64>,
        path: &str,
        key: i64,
    ) -> Result<JsonResponse> {
        let entity = match kind {
            Record::Deal => "deal",
            Record::Contact => "contact",
            Record::Company => "company",
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        let batch = id.is_none();
        let items = if batch {
            let Some(list) = self.body.as_array().filter(|v| !v.is_empty()) else {
                return Ok(problem(
                    400,
                    "Нужен массив записей [{ id, custom_fields_values }]",
                ));
            };
            if list.len() > 50 {
                return Ok(problem(400, "Не больше 50 записей за раз"));
            }
            list.as_slice()
        } else {
            std::slice::from_ref(self.body)
        };
        let mut parsed = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            let Some(id) = id.or_else(|| int(&item["id"])).filter(|n| *n > 0) else {
                return Ok(if batch {
                    problem(400, format!("[{i}]: нужен id"))
                } else {
                    problem(404, "Запись не найдена")
                });
            };
            let prefix = if batch {
                format!("[{i}] ")
            } else {
                String::new()
            };
            match self.changes(entity, item, &prefix)? {
                Ok(changes) => parsed.push((id, changes)),
                Err(e) => return Ok(e),
            }
        }
        let by = if self.p.personal_key() {
            String::new()
        } else {
            let name: String =
                self.db
                    .query_row("SELECT name FROM api_keys WHERE id=?", [key], |r| r.get(0))?;
            format!(" через API («{name}»)")
        };
        let mut done = Vec::with_capacity(items.len());
        // Отказ на второй строке пакета не должен зафиксировать первую.
        // Видимость и старое значение проверяем после предыдущих правок пакета.
        self.db.execute_batch("SAVEPOINT api_fields")?;
        for (id, changes) in parsed {
            let failure = if !self.p.visible(kind, id, Trash::Live)? {
                Some(problem(404, format!("Запись {id} не найдена")))
            } else {
                match self.apply_fields(id, entity, changes, &by) {
                    Ok(()) => None,
                    Err(e) if duplicates::duplicate(&e) => {
                        Some(error(409, "Компания с таким ИНН уже есть"))
                    }
                    Err(e) => return Err(e),
                }
            };
            if let Some(e) = failure {
                self.db
                    .execute_batch("ROLLBACK TO api_fields; RELEASE api_fields")?;
                return Ok(e);
            }
            let now = std::time::UNIX_EPOCH
                .elapsed()
                .unwrap_or_default()
                .as_secs();
            done.push(json!({"id":id,"updated_at":now}));
        }
        self.db.execute_batch("RELEASE api_fields")?;
        Ok(if batch {
            ok(json!({"_embedded":{(path):done}}))
        } else {
            ok(&done[0])
        })
    }

    fn apply_fields(&self, id: i64, entity: &str, changes: Vec<Change>, by: &str) -> Result<()> {
        for Change { field, value } in changes {
            let fid = num(&field["id"]);
            let prev = self.previous(fid, id)?;
            if prev == value
                || !self.p.may_write_field(fid, Some(&prev))
                || !self.p.may_write_field_api(num(&field["api_only"]) != 0)
            {
                continue;
            }
            if value.is_empty() {
                self.db.execute(
                    "DELETE FROM custom_field_values WHERE field_id=? AND entity_id=?",
                    (fid, id),
                )?;
            } else {
                self.upsert(fid, id, &value)?;
            }
            let name = text(&field["name"]);
            if entity == "deal" {
                self.deal_event(id, &format!("Поле «{name}» изменено{by}"))?;
                self.db.execute(
                    "UPDATE deals SET updated_at=CURRENT_TIMESTAMP WHERE id=?",
                    [id],
                )?;
            } else {
                let message = format!(
                    "Поле «{name}»{by}: {} → {}",
                    cards::shown(&prev),
                    cards::shown(&value)
                );
                self.db.execute("INSERT INTO entity_activity(entity_type,entity_id,user_id,event,via) VALUES(?,?,?,?,?)",
                    (entity,id,self.p.personal_key().then_some(self.p.me()),message,self.p.via()))?;
            }
        }
        Ok(())
    }
}
