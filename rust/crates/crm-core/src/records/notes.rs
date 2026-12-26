use super::*;

impl Write<'_> {
    pub(super) fn deal_event(&self, id: i64, message: &str) -> Result<()> {
        self.deal_event_as(id, self.p.me(), message)
    }
    pub(super) fn deal_event_as(&self, id: i64, author: i64, message: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO activity(deal_id,user_id,event,via) VALUES(?,?,?,?)",
            (id, (author > 0).then_some(author), message, self.p.via()),
        )?;
        Ok(())
    }

    // Размер проверяется до удаления повторов. Задача на сделке и контакте
    // принимает только файлы сделки.
    pub(super) fn attachments(&self, parent: Option<(&str, i64)>) -> Result<Option<Vec<i64>>> {
        let raw = &self.body["attachment_ids"];
        if raw.is_null() {
            return Ok(Some(vec![]));
        }
        let Some(list) = raw.as_array().filter(|a| a.len() <= 10) else {
            return Ok(None);
        };
        let mut ids = Vec::new();
        for v in list {
            let (Some((kind, entity)), Some(id)) = (parent, values::int(v)) else {
                return Ok(None);
            };
            if ids.contains(&id) {
                continue;
            }
            if !self
                .db
                .prepare_cached(
                    "SELECT 1 FROM attachments WHERE id=? AND entity_type=? AND entity_id=?",
                )?
                .exists((id, kind, entity))?
            {
                return Ok(None);
            }
            ids.push(id);
        }
        Ok(Some(ids))
    }

    pub(super) fn entity_note(&self, k: Option<Entity>, id: i64) -> Result<JsonResponse> {
        let Some(k) = k else {
            return Ok(error(404, "Маршрут не найден"));
        };
        if self.p.decide(k.record(), id, Action::AddNote)? != Decision::Allowed {
            return Ok(error(404, "Запись не найдена"));
        }
        if self.body.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let body = text(&self.body["body"]).trim_matches(space);
        if body.is_empty() || body.encode_utf16().count() > 10000 {
            return Ok(error(400, "Введите заметку"));
        }
        self.db.execute(
            "INSERT INTO entity_notes(entity_type,entity_id,user_id,body) VALUES(?,?,?,?)",
            (k.kind(), id, self.p.me(), body),
        )?;
        Ok(JsonResponse::new(
            201,
            stringify(json!({"id":self.db.last_insert_rowid()})),
        ))
    }

    pub(super) fn deal_note(&self, deal: i64, note: Option<i64>) -> Result<JsonResponse> {
        if self.body.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        if let Some(id) = note {
            let Some(pin) = self.body["pinned"].as_bool() else {
                return Ok(error(400, "Укажите, нужно ли закрепить примечание"));
            };
            if self.p.edit_child(Record::Note, deal, id)? != Decision::Allowed {
                return Ok(error(404, "Примечание не найдено"));
            }
            if self.db.execute(
                "UPDATE notes SET pinned=?1 WHERE id=?2 AND pinned<>?1",
                (pin, id),
            )? != 0
            {
                self.deal_event(
                    deal,
                    if pin {
                        "Примечание закреплено"
                    } else {
                        "Примечание откреплено"
                    },
                )?;
            }
            return Ok(ok(json!({"id":id,"pinned":pin})));
        }
        let Some(files) = self.attachments(Some(("deal", deal)))? else {
            return Ok(error(400, "Проверьте файлы примечания"));
        };
        if !files.is_empty() && !self.p.can(FILES_UPLOAD) {
            return Ok(forbidden());
        }
        let body = text(&self.body["body"]).trim_matches(space);
        if body.encode_utf16().count() > 10000 {
            return Ok(error(400, "Слишком длинное примечание"));
        }
        if body.is_empty() && files.is_empty() {
            return Ok(error(400, "Введите примечание или прикрепите файл"));
        }
        self.db.execute(
            "INSERT INTO notes(deal_id,user_id,body,attachments_json) VALUES(?,?,?,?)",
            (deal, self.p.me(), body, stringify(files)),
        )?;
        let id = self.db.last_insert_rowid();
        self.deal_event(deal, "Добавлена заметка")?;
        Ok(JsonResponse::new(201, stringify(json!({"id":id}))))
    }
}
