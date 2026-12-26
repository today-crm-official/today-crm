//! Воронка с этапами, сделки, история этапов и доступ к воронке.
//! Воронка прошлого переноса не создаётся заново: перенос доливает в неё.
use super::{
    Ctx, R, cut, first, js, list, map_get, map_set, now, number, or, people, people::People, stop,
    time, trim, truthy,
};
use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

const START_PIPELINE: &str = "Воронка — новые лиды";
const COLOR: &str = "#dce7fb";
const SKIPPED_LIMIT: usize = 200;

// Что перенос пропустил: первые записи и счёт по видам.
#[derive(Default)]
pub(super) struct Skipped {
    pub list: Vec<Value>,
    // Порядок ключей — порядок появления: так их показывает отчёт.
    pub count: Map<String, Value>,
}
impl Skipped {
    pub fn add(&mut self, kind: &'static str, src: &str, reason: &str) {
        let count = self.count.entry(kind).or_insert(0.into());
        *count = (count.as_u64().unwrap_or(0) + 1).into();
        if self.list.len() < SKIPPED_LIMIT {
            self.list
                .push(json!({"kind": kind, "srcId": src, "reason": reason}));
        }
    }
}

// Имена воронок сравниваются без краёв и регистра: lower() в SQLite не знает кириллицы.
pub(super) fn name_key(name: &str) -> String {
    trim(name).to_lowercase()
}

pub(super) fn statuses(pipeline: &Value) -> &[Value] {
    list(&pipeline["_embedded"]["statuses"])
}

pub(super) struct Pipeline {
    pub id: i64,
    pub src: Value,
    pub stages: HashMap<String, i64>,
    first: Option<i64>,
    pub reused: bool,
}
impl Pipeline {
    fn stage(&self, status: &Value) -> Option<i64> {
        self.stages.get(&js(status)).copied()
    }
}

// Воронка CRM, в которую карта этапов уже ведёт воронку источника.
pub(super) fn mapped_pipeline(
    db: &rusqlite::Connection,
    pipeline: &Value,
    src: &str,
) -> R<Option<i64>> {
    for s in statuses(pipeline) {
        let Some(stage) = map_get(db, "stage", &format!("{src}:{}", js(&s["id"])))? else {
            continue;
        };
        let found = db
            .query_row("SELECT pipeline_id FROM stages WHERE id=?", [stage], |r| {
                r.get(0)
            })
            .optional()?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

fn stage_kind(s: &Value) -> &'static str {
    match s["kind"].as_str() {
        Some("won") => "won",
        Some("lost") => "lost",
        Some("active") => "active",
        _ if s["id"] == 142 => "won",
        _ if s["id"] == 143 || js(&s["name"]).to_lowercase() == "закрыто и не реализовано" => {
            "lost"
        }
        _ => "active",
    }
}

struct Lead {
    src: String,
    deal: i64,
    status: Value,
    created: Value,
    updated: Value,
}

#[derive(Default)]
pub(super) struct Deals {
    pub ids: HashMap<String, i64>,
    // Основной контакт сделки: ему достаются номера из её примечаний.
    pub contact: HashMap<i64, i64>,
    // Взяты по карте: их поля и история не меняются.
    pub reused: HashSet<String>,
    leads: Vec<Lead>,
}

// Событие смены этапа; воронка сравнена при чтении.
struct Event {
    added: bool,
    at: f64,
    time: Value,
    by: Value,
    before: (bool, Option<String>),
    after: (bool, Option<String>),
}

// При равном времени «создана» первой, дальше перевод с этапа, где закончился предыдущий.
fn ordered(mut rest: Vec<Event>) -> Vec<Event> {
    rest.sort_by(|a, b| a.at.total_cmp(&b.at).then(b.added.cmp(&a.added)));
    let mut out = Vec::with_capacity(rest.len());
    let mut last: Option<Option<String>> = None;
    while !rest.is_empty() {
        let same = rest.iter().take_while(|e| e.at == rest[0].at).count();
        let at = rest[..same]
            .iter()
            .position(|e| e.added)
            .or_else(|| {
                let last = last.as_ref()?;
                rest[..same].iter().position(|e| e.before.1 == *last)
            })
            .or_else(|| {
                (0..same)
                    .find(|&i| !(0..same).any(|o| o != i && rest[o].after.1 == rest[i].before.1))
            })
            .unwrap_or(0);
        let pick = rest.remove(at);
        if !pick.added {
            last = Some(pick.after.1.clone());
        }
        out.push(pick);
    }
    out
}

impl Ctx<'_> {
    fn add_stage(&self, pipeline: i64, src: &str, s: &Value, order: f64) -> R<i64> {
        self.db
            .prepare_cached(
                "INSERT INTO stages (pipeline_id,name,color,sort_order,kind) VALUES (?,?,?,?,?)",
            )?
            .execute((
                pipeline,
                js(&s["name"]),
                or(first(&[&s["color"]]), || COLOR.into()),
                order,
                stage_kind(s),
            ))?;
        let id = self.db.last_insert_rowid();
        map_set(
            self.db,
            self.job,
            "stage",
            &format!("{src}:{}", js(&s["id"])),
            id,
            None,
        )?;
        Ok(id)
    }

    pub fn pipeline(&self, source: &Value, target: &super::Target) -> R<Pipeline> {
        let db = self.db;
        let id = if source["id"].is_null() {
            json!(target.id)
        } else {
            source["id"].clone()
        };
        let src = js(&id);
        let mut usable: Vec<_> = statuses(source).iter().filter(|s| s["type"] != 1).collect();
        usable.sort_by(|a, b| number(&a["sort"]).total_cmp(&number(&b["sort"])));
        let mut stages = HashMap::new();
        if let Some(pipeline) = mapped_pipeline(db, source, &src)? {
            let mut order: f64 = db.query_row(
                "SELECT COALESCE(MAX(sort_order),0) FROM stages WHERE pipeline_id=?",
                [pipeline],
                |r| r.get(0),
            )?;
            for s in usable {
                let known = map_get(db, "stage", &format!("{src}:{}", js(&s["id"])))?;
                let stage = match known {
                    Some(stage)
                        if db
                            .prepare_cached("SELECT 1 FROM stages WHERE id=? AND pipeline_id=?")?
                            .exists([stage, pipeline])? =>
                    {
                        stage
                    }
                    _ => {
                        order += 1.0;
                        self.add_stage(pipeline, &src, s, order)?
                    }
                };
                stages.insert(js(&s["id"]), stage);
            }
            return Ok(Pipeline {
                id: pipeline,
                src: id,
                first: stages.values().min().copied(),
                stages,
                reused: true,
            });
        }
        let name = match &target.name {
            Some(name) => trim(name).to_owned(),
            None => trim(&js(&source["name"])).to_owned(),
        };
        if name.is_empty() {
            return stop("У воронки нет названия");
        }
        let names: Vec<String> = db
            .prepare("SELECT name FROM pipelines")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if names.iter().any(|n| name_key(n) == name_key(&name)) {
            return stop(format!(
                "Воронка «{name}» уже есть в CRM: укажите другое название"
            ));
        }
        // Стартовая воронка свежей базы не нужна, пока в ней нет сделок.
        db.execute(
            "DELETE FROM pipelines WHERE name=? AND NOT EXISTS
               (SELECT 1 FROM stages s CROSS JOIN deals d ON d.stage_id=s.id WHERE s.pipeline_id=pipelines.id)",
            [START_PIPELINE],
        )?;
        if usable.is_empty() {
            return stop(format!(
                "В воронке «{name}» нет этапов для переноса: в выгрузке только «Неразобранное» или этапов нет"
            ));
        }
        db.execute(
            "INSERT INTO pipelines (name,sort_order,archived_at)
             VALUES (?,(SELECT COALESCE(MAX(sort_order),-1)+1 FROM pipelines),?)",
            (&name, target.archive.then(|| now(super::SQL_TIME))),
        )?;
        let pipeline = db.last_insert_rowid();
        for s in usable {
            let stage = self.add_stage(pipeline, &src, s, number(&s["sort"]))?;
            stages.insert(js(&s["id"]), stage);
        }
        Ok(Pipeline {
            id: pipeline,
            src: id,
            first: stages.values().min().copied(),
            stages,
            reused: false,
        })
    }

    pub fn deals(&self, to: &Pipeline, people: &People, skipped: &mut Skipped) -> R<Deals> {
        let db = self.db;
        let mut out = Deals::default();
        self.export.each("leads", |l| {
            let src = js(&l["id"]);
            if let Some(id) = map_get(db, "deal", &src)? {
                let old = db
                    .prepare_cached("SELECT contact_id FROM deals WHERE id=? AND deleted_at IS NULL")?
                    .query_row([id], |r| r.get::<_, Option<i64>>(0))
                    .optional()?;
                if let Some(contact) = old {
                    out.ids.insert(src.clone(), id);
                    out.reused.insert(src);
                    if let Some(contact) = contact {
                        out.contact.insert(id, contact);
                    }
                    return Ok(());
                }
            }
            let contacts = list(&l["_embedded"]["contacts"]);
            let contact = |c: &Value| people.contacts.get(&js(&c["id"])).copied();
            let main = contacts
                .iter()
                .find(|c| truthy(&c["is_main"]))
                .or(contacts.first())
                .and_then(contact);
            let company = list(&l["_embedded"]["companies"])
                .first()
                .and_then(|c| people.companies.get(&js(&c["id"])).copied());
            // У записей Битрикс24 свой номер, источник и описание.
            let remote = truthy(&l["remoteId"]);
            let created = time(&l["created_at"])?;
            db.prepare_cached(
                "INSERT INTO deals (name,stage_id,company_id,contact_id,owner_id,price,source,description,tags,created_at,updated_at)
                 VALUES (?,?,?,?,?,?,?,?,?,COALESCE(?,CURRENT_TIMESTAMP),COALESCE(?,CURRENT_TIMESTAMP))",
            )?
            .execute((
                cut(&or(first(&[&l["name"]]), || format!("Сделка {src}")), 255),
                to.stage(&l["status_id"]).or(to.first),
                company,
                main,
                people.user(&l["responsible_user_id"]).or(self.owner),
                number(&l["price"]).trunc(),
                if remote { cut(&js(&l["source"]), 255) } else { String::new() },
                if remote { first(&[&l["description"]]) } else { String::new() },
                people::tags(&l),
                &created,
                time(&l["updated_at"])?,
            ))?;
            let deal = db.last_insert_rowid();
            if !map_set(db, self.job, "deal", &src, deal, None)? {
                return stop(format!(
                    "Сделка ОМА #{src}: в карте переноса уже есть живая сделка CRM, новую не записать"
                ));
            }
            if let Some(contact) = main {
                out.contact.insert(deal, contact);
            }
            for contact in contacts.iter().filter_map(contact) {
                db.prepare_cached(
                    "INSERT OR IGNORE INTO deal_contacts (deal_id,contact_id,created_at) VALUES (?,?,COALESCE(?,CURRENT_TIMESTAMP))",
                )?
                .execute((deal, contact, &created))?;
            }
            for f in list(&l["custom_fields_values"]) {
                let id = js(&f["field_id"]);
                if let Some(field) = people.fields.get(&id) {
                    let value = cut(&people::field_value(f, field.kind)?, 2000);
                    if !value.is_empty() {
                        db.prepare_cached(
                            "INSERT OR REPLACE INTO custom_field_values (field_id,entity_id,value) VALUES (?,?,?)",
                        )?
                        .execute((field.id, deal, value))?;
                    }
                } else if !people::field_value(f, "text")?.is_empty() {
                    skipped.add("field", &format!("{src}:{id}"), "поля нет в выгрузке полей ОМА");
                }
            }
            let event = if remote {
                let kind = if l["kind"] == "lead" { "лид" } else { "сделка" };
                format!("Перенесено из Битрикс24, {kind} #{}", js(&l["remoteId"]))
            } else {
                format!("Перенесено из ОМА, сделка #{src}")
            };
            db.prepare_cached(
                "INSERT INTO activity (deal_id,user_id,event,created_at) VALUES (?,NULL,?,CURRENT_TIMESTAMP)",
            )?
            .execute((deal, event))?;
            out.ids.insert(src.clone(), deal);
            out.leads.push(Lead {
                src,
                deal,
                status: l["status_id"].clone(),
                created: l["created_at"].clone(),
                updated: l["updated_at"].clone(),
            });
            Ok(())
        })?;
        Ok(out)
    }

    pub fn history(&self, to: &Pipeline, people: &People, deals: &mut Deals) -> R<usize> {
        let mut events = HashMap::<String, Vec<Event>>::new();
        self.export.each("events", |e| {
            let lead = js(&e["entity_id"]);
            if deals.reused.contains(&lead) || !deals.ids.contains_key(&lead) {
                return Ok(());
            }
            let status = |v: &Value| {
                let s = &v[0]["lead_status"];
                let id = (!s["id"].is_null()).then(|| js(&s["id"]));
                (s["pipeline_id"] == to.src, id)
            };
            let event = Event {
                added: e["type"] == "lead_added",
                at: number(&e["created_at"]),
                before: status(&e["value_before"]),
                after: status(&e["value_after"]),
                time: e["created_at"].clone(),
                by: e["created_by"].clone(),
            };
            events.entry(lead).or_default().push(event);
            Ok(())
        })?;
        let mut count = 0;
        for l in std::mem::take(&mut deals.leads) {
            // Повтор номера сделки в выгрузке: вторая строка взяла сделку по карте.
            if deals.reused.contains(&l.src) {
                continue;
            }
            self.db
                .prepare_cached("DELETE FROM deal_stage_history WHERE deal_id=?")?
                .execute([l.deal])?;
            let stage = |(here, id): &(bool, Option<String>)| {
                id.as_ref()
                    .filter(|_| *here)
                    .and_then(|id| to.stages.get(id).copied())
            };
            let mut write = |from: Option<i64>,
                             into: Option<i64>,
                             at: &Value,
                             by: &Value|
             -> R<()> {
                self.db
                    .prepare_cached(
                        "INSERT INTO deal_stage_history (deal_id,from_pipeline_id,from_stage_id,from_stage_name,to_pipeline_id,to_stage_id,to_stage_name,user_id,created_at)
                         SELECT ?, fs.pipeline_id, fs.id, fs.name, ts.pipeline_id, ts.id, ts.name, ?, COALESCE(?,CURRENT_TIMESTAMP)
                           FROM stages ts LEFT JOIN stages fs ON fs.id=? WHERE ts.id=?",
                    )?
                    .execute((l.deal, people.user(by), time(at)?, from, into))?;
                count += 1;
                Ok(())
            };
            let mut prev: Option<i64> = None;
            for e in ordered(events.remove(&l.src).unwrap_or_default()) {
                let Some(into) = stage(&e.after) else {
                    continue;
                };
                let from = stage(&e.before);
                if e.added || (prev.is_none() && from.is_none()) {
                    if prev.is_none() {
                        write(None, Some(into), &e.time, &e.by)?;
                        prev = Some(into);
                    }
                    continue;
                }
                if prev.is_none() {
                    // Пришла из этапа этой воронки, а события «создана» нет.
                    write(None, from, &l.created, &Value::Null)?;
                    prev = from;
                }
                if prev != Some(into) {
                    write(prev, Some(into), &e.time, &e.by)?;
                    prev = Some(into);
                }
            }
            let current = to.stage(&l.status).or(to.first);
            if prev.is_none() {
                write(None, current, &l.created, &Value::Null)?;
            } else if prev != current {
                write(prev, current, &l.updated, &Value::Null)?;
            }
        }
        Ok(count)
    }

    // Воронка открывается ответственным, чья роль видит только назначенные воронки.
    pub fn open_pipeline(&self, pipeline: i64, source: &str) -> R<Vec<Value>> {
        let name: String =
            self.db
                .query_row("SELECT name FROM pipelines WHERE id=?", [pipeline], |r| {
                    r.get(0)
                })?;
        let mut query = self.db.prepare(
            "SELECT DISTINCT u.id,u.name FROM deals d JOIN stages s ON s.id=d.stage_id JOIN users u ON u.id=d.owner_id
               JOIN roles r ON r.id=u.role_id WHERE s.pipeline_id=? AND r.pipeline_scope='assigned' AND r.kind<>'guest'
               AND u.disabled_at IS NULL AND (u.access_until IS NULL OR u.access_until>?) ORDER BY u.id",
        )?;
        let users: Vec<(i64, String)> = query
            .query_map((pipeline, crate::maintenance::now_ms() / 1000), |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut opened = vec![];
        for (id, user) in users {
            let added = self.db.execute(
                "INSERT OR IGNORE INTO user_pipelines (user_id,pipeline_id) VALUES (?,?)",
                [id, pipeline],
            )?;
            if added == 0 {
                continue;
            }
            opened.push(json!({"userId": id, "pipelineId": pipeline}));
            self.journal(
                id,
                &user,
                &format!("{user}: воронки: + {name} (перенос из {source})"),
            )?;
        }
        Ok(opened)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_of_one_second_form_a_chain() {
        let event = |added, at, before: Option<&str>, after: &str| Event {
            added,
            at,
            time: Value::Null,
            by: Value::Null,
            before: (true, before.map(str::to_owned)),
            after: (true, Some(after.to_owned())),
        };
        let chain = |events| {
            ordered(events)
                .iter()
                .map(|e| e.after.1.clone().unwrap())
                .collect::<Vec<_>>()
                .join(">")
        };
        assert_eq!(
            chain(vec![
                event(false, 2.0, Some("c"), "d"),
                event(false, 1.0, Some("b"), "c"),
                event(false, 1.0, Some("a"), "b"),
                event(true, 1.0, None, "a"),
            ]),
            "a>b>c>d"
        );
        // Без «создана» цепочку начинает событие, в чей этап никто не приходил.
        assert_eq!(
            chain(vec![
                event(false, 1.0, Some("b"), "c"),
                event(false, 1.0, Some("a"), "b"),
            ]),
            "b>c"
        );
    }
}
