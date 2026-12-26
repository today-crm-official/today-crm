//! Сверка после воронки. Числа выгрузки против записей, стоящих в CRM
//! по карте, и первые десять сделок поле в поле.
use super::{
    Ctx, R, alive, cut, deals::Pipeline, deals::statuses, first, js, list, live_row, map_get,
    number, numeric, or, people, trim,
};
use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

const SAMPLE: usize = 10;

struct Lead {
    status: String,
    deal: Option<i64>,
    stage: Option<i64>,
    history: bool,
}

struct Report<'a> {
    rows: Vec<Value>,
    skipped: &'a Map<String, Value>,
}
impl Report<'_> {
    fn row(&mut self, what: &str, source: usize, crm: usize, kind: &str) {
        let skipped = self.skipped.get(kind).and_then(Value::as_u64).unwrap_or(0) as usize;
        self.rows.push(json!({
            "what": what, "amo": source, "crm": crm, "skipped": skipped, "ok": source == crm + skipped,
        }));
    }
}

// Первые записи по номеру источника. Номера Битрикс24 — строки: остаётся порядок файла.
fn keep_first(sample: &mut Vec<Value>, lead: &Value) {
    let n = |v: &Value| crate::records::values::number(&v["id"]);
    let new = n(lead);
    let at = if new.is_nan() {
        sample.len()
    } else {
        sample.partition_point(|v| n(v) <= new)
    };
    if at < SAMPLE {
        sample.insert(at, lead.clone());
        sample.truncate(SAMPLE);
    }
}

impl Ctx<'_> {
    fn mapped(&self, kind: &str, src: &Value) -> R<Option<i64>> {
        map_get(self.db, kind, &js(src))
    }

    fn mapped_alive(&self, kind: &str, src: &Value) -> R<Option<i64>> {
        Ok(match self.mapped(kind, src)? {
            Some(id) if alive(self.db, kind, id)? => Some(id),
            _ => None,
        })
    }

    pub fn verify(&self, to: Option<&Pipeline>, skipped: &Map<String, Value>) -> R<Value> {
        let db = self.db;
        let pipeline = self.export.read("pipeline")?;
        let mut out = Report {
            rows: vec![],
            skipped,
        };

        let mut leads = vec![];
        let mut sample = vec![];
        self.export.each("leads", |l| {
            keep_first(&mut sample, &l);
            let deal = self.mapped_alive("deal", &l["id"])?;
            let (stage, history) = match deal {
                Some(id) => (
                    db.prepare_cached("SELECT stage_id FROM deals WHERE id=?")?
                        .query_row([id], |r| r.get(0))?,
                    db.prepare_cached("SELECT 1 FROM deal_stage_history WHERE deal_id=?")?
                        .exists([id])?,
                ),
                None => (None, false),
            };
            leads.push(Lead {
                status: js(&l["status_id"]),
                deal,
                stage,
                history,
            });
            Ok(())
        })?;
        let moved = leads.iter().filter(|l| l.deal.is_some()).count();
        out.row("Сделки", leads.len(), moved, "");

        for (kind, file, label) in [
            ("contact", "contacts", "Контакты"),
            ("company", "companies", "Компании"),
        ] {
            let (mut total, mut found, mut cards) = (0, 0, HashSet::new());
            self.export.each(file, |x| {
                total += 1;
                if let Some(id) = self.mapped_alive(kind, &x["id"])? {
                    found += 1;
                    cards.insert(id);
                }
                Ok(())
            })?;
            out.row(label, total, found, "");
            // Склеенные записи источника делят карточку: карточек не больше, чем записей.
            out.rows.push(json!({
                "what": format!("{label}: карточек CRM после склейки"),
                "amo": total, "crm": cards.len(), "ok": cards.len() <= total,
            }));
        }

        // [примечания, вложения]: всего и в CRM.
        let mut notes = [(0, 0); 2];
        for entity in ["leads", "contacts", "companies"] {
            self.export.each_in("notes", entity, |n| {
                if numeric(&n["id"]) {
                    let slot = &mut notes[usize::from(n["note_type"] == "attachment")];
                    slot.0 += 1;
                    slot.1 += usize::from(self.mapped("note", &n["id"])?.is_some());
                }
                Ok(())
            })?;
        }
        let letters = if pipeline["source"].is_null() {
            "Примечания и звонки"
        } else {
            "Примечания, звонки и письма"
        };
        out.row(letters, notes[0].0, notes[0].1, "note");
        out.row("Вложения", notes[1].0, notes[1].1, "file");
        let mut tasks = (0, 0);
        self.export.each("tasks", |t| {
            tasks.0 += 1;
            tasks.1 += usize::from(self.mapped_alive("task", &t["id"])?.is_some());
            Ok(())
        })?;
        out.row("Задачи", tasks.0, tasks.1, "task");
        let history = leads.iter().filter(|l| l.history).count();
        out.row(
            "История этапов (сделок с историей)",
            leads.len(),
            history,
            "",
        );

        // Этап, которого нет в карте («Неразобранное»), переносит сделку на первый этап.
        let src = match &pipeline["id"] {
            Value::Null => to.map(|p| p.id.to_string()).unwrap_or_default(),
            id => js(id),
        };
        let mut stages = HashMap::new();
        for s in statuses(&pipeline) {
            let status = js(&s["id"]);
            if let Some(stage) = map_get(db, "stage", &format!("{src}:{status}"))? {
                stages.insert(status, stage);
            }
        }
        let start = stages.values().min().copied();
        let expected = |status: &str| stages.get(status).copied().or(start);
        for s in statuses(&pipeline) {
            let Some(&stage) = stages.get(&js(&s["id"])) else {
                continue;
            };
            let mine = leads.iter().filter(|l| expected(&l.status) == Some(stage));
            let (mut total, mut there) = (0, 0);
            for l in mine {
                total += 1;
                there += usize::from(l.stage == Some(stage));
            }
            out.row(&format!("Этап «{}»", js(&s["name"])), total, there, "");
        }

        let sample = self.sample(&pipeline, &sample, expected)?;
        Ok(json!({"rows": out.rows, "sample": sample}))
    }

    fn sample(
        &self,
        pipeline: &Value,
        leads: &[Value],
        expected: impl Fn(&str) -> Option<i64>,
    ) -> R<Vec<Value>> {
        let db = self.db;
        let custom = self.export.read("custom_fields")?;
        let names = people::field_names(&custom, "leads");
        let types: HashMap<_, _> = list(&custom["leads"])
            .iter()
            .map(|f| (js(&f["id"]), people::type_of(&f["type"])))
            .collect();
        let mut users = HashMap::new();
        self.export.each("users", |u| {
            users.insert(js(&u["id"]), js(&u["name"]));
            Ok(())
        })?;
        let name_of = |table: &str, id: &Value| -> R<String> {
            Ok(db
                .prepare_cached(&format!("SELECT name FROM {table} WHERE id=?"))?
                .query_row([id.as_i64()], |r| r.get(0))
                .optional()?
                .unwrap_or_default())
        };
        let mut out = vec![];
        for l in leads {
            let src = js(&l["id"]);
            let mut add = |field: &str, source: Value, crm: Value, ok: Option<bool>| {
                let ok = ok.unwrap_or_else(|| trim(&js(&source)) == trim(&js(&crm)));
                out.push(
                    json!({"dealSrcId": src, "field": field, "amo": source, "crm": crm, "ok": ok}),
                );
            };
            let deal = match self.mapped("deal", &l["id"])? {
                Some(id) => live_row(db, "deals", id)?,
                None => None,
            };
            let Some(d) = deal else {
                let system = or(first(&[&pipeline["source"]]), || "ОМА".into());
                add(
                    "сделка",
                    format!("есть в {system}").into(),
                    "нет в CRM".into(),
                    Some(false),
                );
                continue;
            };
            if super::truthy(&l["remoteId"]) {
                add(
                    "Источник",
                    cut(&js(&l["source"]), 255).into(),
                    d["source"].clone(),
                    None,
                );
            }
            let name = or(first(&[&l["name"]]), || format!("Сделка {src}"));
            add("name", cut(&name, 255).into(), d["name"].clone(), None);
            let price = number(&l["price"]).trunc();
            add(
                "price",
                price.into(),
                d["price"].clone(),
                Some(d["price"].as_f64() == Some(price)),
            );
            let status = list(&pipeline["_embedded"]["statuses"])
                .iter()
                .find(|s| s["id"] == l["status_id"]);
            let want = expected(&js(&l["status_id"]));
            add(
                "stage",
                status.map(|s| js(&s["name"])).unwrap_or_default().into(),
                name_of("stages", &d["stage_id"])?.into(),
                Some(want.is_some() && want == d["stage_id"].as_i64()),
            );
            let who = &l["responsible_user_id"];
            let source = if who.is_null() {
                String::new()
            } else {
                users
                    .get(&js(who))
                    .cloned()
                    .unwrap_or_else(|| format!("#{}", js(who)))
            };
            // Без выбора ответственным стал владелец переезда: в выгрузке его нет.
            let ok = match self.mapped("user", who)? {
                Some(id) => d["owner_id"].as_i64() == Some(id),
                None => !d["owner_id"].is_null(),
            };
            add(
                "responsible",
                source.into(),
                name_of("users", &d["owner_id"])?.into(),
                Some(ok),
            );
            for f in list(&l["custom_fields_values"]) {
                let Some(field) = self.mapped("field", &f["field_id"])? else {
                    continue;
                };
                let kind = types.get(&js(&f["field_id"])).copied().unwrap_or("text");
                let value = cut(&people::field_value(f, kind)?, 2000);
                if value.is_empty() {
                    continue;
                }
                let crm: Option<String> = db
                    .prepare_cached(
                        "SELECT value FROM custom_field_values WHERE field_id=? AND entity_id=?",
                    )?
                    .query_row((field, d["id"].as_i64()), |r| r.get(0))
                    .optional()?;
                add(
                    &people::title(f, &names),
                    value.into(),
                    crm.unwrap_or_default().into(),
                    None,
                );
            }
        }
        Ok(out)
    }
}
