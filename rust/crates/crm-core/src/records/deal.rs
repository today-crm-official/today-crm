use super::*;
mod batch;
pub(super) use batch::merged_tags;
mod creation;
use crate::{access::Scope, query::number};
pub(super) use creation::placed_phone;
use values::{int, js, value};
const BAD_POSITION: &str = "Неверное место карточки";
const BAD_DEAL: &str = "Проверьте данные сделки";
pub(super) const REQUIRED: &str = "Укажите причину отказа";

fn numeric(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(i32::from(*b) as f64),
        Value::Number(n) => n.as_f64(),
        _ => {
            let s = js(v);
            if s.trim_matches(space).is_empty() {
                Some(0.)
            } else {
                number(&s)
            }
        }
    }
}
fn price(v: &Value) -> Option<i64> {
    numeric(v)
        .filter(|n| n.fract() == 0. && (0.0..9_007_199_254_740_992.).contains(n))
        .map(|n| n as i64)
}
pub(super) fn reason(v: &Value) -> Option<&str> {
    v.as_str()
        .map(|s| s.trim_matches(space))
        .filter(|s| s.encode_utf16().count() <= 120)
}
pub(super) fn missing(s: &str) -> bool {
    s.is_empty() || s == "Без причины"
}
fn rubles(n: i64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.char_indices() {
        if i != 0 && (s.len() - i).is_multiple_of(3) {
            out.push('\u{a0}');
        }
        out.push(c);
    }
    out.push_str(" ₽");
    out
}

impl Write<'_> {
    fn board_position(&self) -> Option<f64> {
        numeric(self.body.get("board_position")?).filter(|n| n.abs() <= 1e12)
    }
    pub(super) fn owner_denied(&self) -> JsonResponse {
        error(
            403,
            if self.p.scope() == Scope::Own {
                "Можно назначать только себе"
            } else {
                "Можно назначать только сотрудникам своего отдела"
            },
        )
    }
    pub(super) fn stage(&self, stage: i64) -> Result<Option<Value>> {
        if !self.p.visible(Record::Stage, stage, Trash::Live)? {
            return Ok(None);
        }
        self.db.prepare_cached("SELECT s.name,s.kind,s.pipeline_id,p.name pipeline_name FROM stages s JOIN pipelines p ON p.id=s.pipeline_id WHERE s.id=?")?.query_row([stage],object).optional()
    }
    pub(super) fn position(&self, id: i64) -> Result<JsonResponse> {
        let Some(pos) = self.board_position() else {
            return Ok(error(400, BAD_POSITION));
        };
        let snap = self.watch_deal(id)?;
        self.db
            .execute("UPDATE deals SET board_position=? WHERE id=?", (pos, id))?;
        let label = match self.lang {
            "en" => "Deal moved",
            "sr" => "Posao premešten",
            _ => "Сделка перенесена",
        };
        let undo = self.finish_deal(snap, label)?;
        Ok(ok(json!({"ok":true,"board_position":pos,"undo":undo})))
    }
    fn deal_row(&self, id: i64) -> Result<Value> {
        self.db.prepare_cached("SELECT name,stage_id,contact_id,company_id,owner_id,price,source,tags,description,loss_reason FROM deals WHERE id=?")?.query_row([id],object)
    }
    fn log_deal(&self, id: i64, old: &Value) -> Result<()> {
        let saved = self.deal_row(id)?;
        for (f, label) in [
            ("name", "Название"),
            ("owner_id", "Ответственный"),
            ("price", "Бюджет"),
            ("contact_id", "Контакт"),
            ("company_id", "Компания"),
            ("source", "Источник"),
            ("tags", "Теги"),
            ("description", "Описание"),
        ] {
            if old[f] == saved[f] {
                continue;
            }
            let show = |v: &Value| {
                if f == "price" {
                    Ok(rubles(num(v)))
                } else {
                    self.display(f, v)
                }
            };
            self.deal_event(
                id,
                &format!("Поле «{label}»: {} → {}", show(&old[f])?, show(&saved[f])?),
            )?;
        }
        Ok(())
    }
    fn heir(&self, id: i64) -> Result<Option<i64>> {
        self.db.prepare_cached("SELECT contact_id FROM deal_contacts WHERE deal_id=? ORDER BY created_at,contact_id LIMIT 1")?.query_row([id],|r|r.get(0)).optional()
    }
    pub(super) fn edit_deal(&self, id: i64) -> Result<JsonResponse> {
        let old = self.deal_row(id)?;
        let get = |key: &str| self.body.get(key).unwrap_or(&old[key]);
        let stage = int(get("stage_id")).unwrap_or_default();
        let Some(target) = self.stage(stage)? else {
            return Ok(error(400, "Этап не найден"));
        };
        let contact = int(get("contact_id"));
        let company = int(get("company_id"));
        let owner = int(get("owner_id"));
        let (Some(money), Some(raw)) = (price(get("price")), reason(get("loss_reason"))) else {
            return Ok(error(400, BAD_DEAL));
        };
        if !(get("name").is_null() || get("name").is_string())
            || (contact != old["contact_id"].as_i64()
                && !self.link_visible(Record::Contact, contact)?)
            || (company != old["company_id"].as_i64()
                && !self.link_visible(Record::Company, company)?)
            || (if let Some(n) = owner {
                !self.p.entity_owner_exists(n, old["owner_id"].as_i64())?
            } else {
                false
            })
        {
            return Ok(error(400, BAD_DEAL));
        }
        if owner != old["owner_id"].as_i64()
            && !match owner {
                Some(n) => self.p.may_assign_owner(n)?,
                None => self.p.may_clear_owner(),
            }
        {
            return Ok(self.owner_denied());
        }
        let moved = old["stage_id"] != stage;
        let explicit = self.body.get("loss_reason").is_some();
        let saved = if target["kind"] == "lost" {
            if (moved && !explicit) || ((moved || explicit) && missing(raw)) {
                return Ok(error(400, REQUIRED));
            }
            raw
        } else {
            ""
        };
        if self.body.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let position = self.board_position();
        if self.body.get("board_position").is_some() && position.is_none() {
            return Ok(error(400, BAD_POSITION));
        }
        let snap = moved.then(|| self.watch_deal(id)).transpose()?;
        let name = value(get("name"), 255);
        let name = if name.is_empty() {
            format!("#{id}")
        } else {
            name
        };
        self.db.prepare_cached("UPDATE deals SET name=?,stage_id=?,contact_id=?,company_id=?,owner_id=?,price=?,source=?,tags=?,description=?,loss_reason=?,updated_at=CURRENT_TIMESTAMP WHERE id=?")?
            .execute(params![name,stage,contact,company,owner,money,value(get("source"),255),value(get("tags"),1000),value(get("description"),10000),saved,id])?;
        if let Some(pos) = position {
            self.db
                .execute("UPDATE deals SET board_position=? WHERE id=?", (pos, id))?;
        }
        if contact != old["contact_id"].as_i64() {
            if let Some(n) = contact {
                self.db.execute(
                    "INSERT OR IGNORE INTO deal_contacts(deal_id,contact_id) VALUES(?,?)",
                    (id, n),
                )?;
            } else {
                self.db.execute(
                    "DELETE FROM deal_contacts WHERE deal_id=? AND contact_id=?",
                    (id, num(&old["contact_id"])),
                )?;
                self.db.execute(
                    "UPDATE deals SET contact_id=? WHERE id=?",
                    (self.heir(id)?, id),
                )?;
            }
        }
        let name = text(&target["name"]);
        if moved {
            let pipeline: i64 = self.db.query_row(
                "SELECT pipeline_id FROM stages WHERE id=?",
                [num(&old["stage_id"])],
                |r| r.get(0),
            )?;
            let mut msg = format!("Этап изменён: {name}");
            if target["pipeline_id"] != pipeline {
                msg.push_str(&format!(
                    " · Перенос в воронку «{}»",
                    text(&target["pipeline_name"])
                ));
            }
            if !saved.is_empty() {
                msg.push_str(&format!(" · {saved}"));
            }
            self.deal_event(id, &msg)?;
            self.enter(id, stage, self.p.me())?;
        } else if old["loss_reason"] != saved {
            self.deal_event(
                id,
                &format!(
                    "Причина отказа: {}",
                    if saved.is_empty() {
                        "Без причины"
                    } else {
                        saved
                    }
                ),
            )?;
        }
        self.log_deal(id, &old)?;
        let undo = if let Some(snap) = snap {
            let label = match self.lang {
                "en" => format!("Deal moved to “{name}”"),
                "sr" => format!("Posao premešten u „{name}“"),
                _ => format!("Сделка перенесена в «{name}»"),
            };
            self.finish_deal(snap, &label)?
        } else {
            Value::Null
        };
        Ok(ok(json!({"ok":true,"undo":undo})))
    }
    fn link_visible(&self, k: Record, id: Option<i64>) -> Result<bool> {
        match id {
            Some(n) => self.p.visible(k, n, Trash::Live),
            None => Ok(true),
        }
    }
}

#[test]
fn card_numbers() {
    assert_eq!(price(&json!(["0x10"])), Some(16));
    assert_eq!(price(&json!(null)), Some(0));
    assert_eq!(price(&json!(9007199254740992i64)), None);
    assert_eq!(rubles(1234567), "1\u{a0}234\u{a0}567 ₽");
}

impl Write<'_> {
    pub(super) fn create_deal(&self) -> Result<JsonResponse> {
        let b = self.body;
        if b.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let stage = int(&b["stage_id"]).unwrap_or_default();
        let Some(target) = self.stage(stage)? else {
            return Ok(error(400, "Этап не найден"));
        };
        let contact = int(&b["contact_id"]);
        let company = int(&b["company_id"]);
        let owner = int(&b["owner_id"]).unwrap_or(self.p.me());
        let Some(money) = price(&b["price"]) else {
            return Ok(error(400, BAD_DEAL));
        };
        let raw = &b["loss_reason"];
        let reason = if raw.is_null() { Some("") } else { reason(raw) };
        let Some(reason) = reason else {
            return Ok(error(400, BAD_DEAL));
        };
        if !(b["name"].is_null() || b["name"].is_string())
            || !self.link_visible(Record::Contact, contact)?
            || !self.link_visible(Record::Company, company)?
            || !self.p.active_user(owner)?
        {
            return Ok(error(400, BAD_DEAL));
        }
        if !self.p.may_assign_owner(owner)? {
            return Ok(self.owner_denied());
        }
        let saved = if target["kind"] == "lost" {
            if missing(reason) {
                return Ok(error(400, REQUIRED));
            }
            reason
        } else {
            ""
        };
        let id = self.insert_deal(stage, owner, contact, company, money, saved)?;
        self.deal_event(id, "Сделка создана")?;
        self.enter(id, stage, self.p.me())?;
        Ok(JsonResponse::new(201, stringify(json!({"id":id}))))
    }
    pub(super) fn delete_deal(&self, id: i64) -> Result<JsonResponse> {
        let reason = value(&self.body["reason"], 255);
        if missing(&reason) {
            return Ok(error(
                400,
                "Укажите причину закрытия: без неё сделку не удалить",
            ));
        }
        let snap = self.watch_deal(id)?;
        self.deal_event(
            id,
            &format!("Сделка перемещена в корзину · причина: {reason}"),
        )?;
        // Два UPDATE определяют порядок строк истории причины и удаления.
        self.db
            .execute("UPDATE deals SET loss_reason=? WHERE id=?", (&reason, id))?;
        self.db.execute(
            "UPDATE deals SET deleted_at=CURRENT_TIMESTAMP WHERE id=?",
            [id],
        )?;
        let label = match self.lang {
            "en" => "1 deal deleted",
            "sr" => "Obrisan 1 posao",
            _ => "Удалена 1 сделка",
        };
        let undo = self.finish_deal(snap, label)?;
        Ok(ok(json!({"ok":true,"undo":undo})))
    }
    pub(super) fn restore_deal(&self, id: i64) -> Result<JsonResponse> {
        if !self.p.visible(Record::Deal, id, Trash::Only)? {
            return Ok(error(404, "Сделка не найдена в корзине"));
        }
        self.db.execute(
            "UPDATE deals SET deleted_at=NULL,updated_at=CURRENT_TIMESTAMP WHERE id=?",
            [id],
        )?;
        self.deal_event(id, "Сделка восстановлена")?;
        Ok(done())
    }
    pub(super) fn add_contact(&self, id: i64) -> Result<JsonResponse> {
        if self.body.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let contact = int(&self.body["contact_id"]).unwrap_or_default();
        if !self.p.visible(Record::Contact, contact, Trash::Live)? {
            return Ok(error(400, "Контакт не найден"));
        }
        if self
            .db
            .prepare_cached("SELECT 1 FROM deal_contacts WHERE deal_id=? AND contact_id=?")?
            .exists((id, contact))?
        {
            return Ok(error(409, "Контакт уже связан со сделкой"));
        }
        let name: String =
            self.db
                .query_row("SELECT name FROM contacts WHERE id=?", [contact], |r| {
                    r.get(0)
                })?;
        self.attach(id, contact)?;
        self.deal_event(id, &format!("Контакт добавлен: {name}"))?;
        Ok(JsonResponse::new(201, stringify(json!({"ok":true}))))
    }
    pub(super) fn remove_contact(&self, id: i64, contact: i64) -> Result<JsonResponse> {
        if !self.p.visible(Record::Contact, contact, Trash::Live)?
            || self.db.execute(
                "DELETE FROM deal_contacts WHERE deal_id=? AND contact_id=?",
                (id, contact),
            )? == 0
        {
            return Ok(error(404, "Контакт не связан со сделкой"));
        }
        self.db.execute("UPDATE deals SET contact_id=?,updated_at=CURRENT_TIMESTAMP WHERE id=? AND contact_id=?",(self.heir(id)?,id,contact))?;
        // Имя проверяется после удаления последней связи, которая могла давать доступ.
        let name = self.display("contact_id", &json!(contact))?;
        self.deal_event(id, &format!("Контакт удалён из сделки: {name}"))?;
        Ok(done())
    }
}

impl Write<'_> {
    fn insert_deal(
        &self,
        stage: i64,
        owner: i64,
        contact: Option<i64>,
        company: Option<i64>,
        money: i64,
        saved: &str,
    ) -> Result<i64> {
        let b = self.body;
        let mut name = value(&b["name"], 255);
        if name.is_empty() {
            // Подсказка до запроса могла устареть. Здесь IMMEDIATE уже исключает второго писателя.
            let next: i64 =
                self.db
                    .query_row("SELECT COALESCE(MAX(id),0)+1 FROM deals", [], |row| {
                        row.get(0)
                    })?;
            name = format!("#{next}");
        }
        self.db.prepare_cached(
            "INSERT INTO deals(name,stage_id,contact_id,company_id,owner_id,price,source,tags,description,loss_reason)
             VALUES(?,?,?,?,?,?,?,?,?,?)"
        )?.execute(params![
            name,stage,contact,company,owner,money,value(&b["source"],255),
            value(&b["tags"],1000),value(&b["description"],10000),saved
        ])?;
        let id = self.db.last_insert_rowid();
        if let Some(n) = contact {
            self.db.execute(
                "INSERT OR IGNORE INTO deal_contacts(deal_id,contact_id) VALUES(?,?)",
                (id, n),
            )?;
        }
        Ok(id)
    }
}

impl Write<'_> {
    fn attach(&self, id: i64, contact: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO deal_contacts(deal_id,contact_id) VALUES(?,?)",
            (id, contact),
        )?;
        self.db.execute("UPDATE deals SET contact_id=?,updated_at=CURRENT_TIMESTAMP WHERE id=? AND contact_id IS NULL",(contact,id))?;
        Ok(())
    }
}
