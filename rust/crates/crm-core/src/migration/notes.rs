//! Примечания, звонки, вложения и задачи. Номер, уже
//! стоящий в карте, второй раз не пишется: у контакта из двух воронок примечания общие.
use super::{
    Ctx, R, cut, deals::Deals, deals::Skipped, first, js, js_order, list, map_get, map_set, moment,
    number, numeric, or, people::People, phones::Phones, time, trim, truthy,
};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{collections::HashMap, fs, io, os::unix::fs::PermissionsExt, path::PathBuf};

const KINDS: [(&str, &str); 3] = [
    ("leads", "deal"),
    ("contacts", "contact"),
    ("companies", "company"),
];

fn mime(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_lowercase()
        .as_str()
    {
        "pdf" => "application/pdf",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "zip" => "application/zip",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "json" => "application/json",
        "html" => "text/html",
        _ => "application/octet-stream",
    }
}

// Файлы, скопированные во вложения. Откат базы их не вернёт: без отметки «оставить»
// они удаляются вместе с этой записью.
#[derive(Default)]
pub(super) struct Copied(Vec<PathBuf>);
impl Copied {
    pub fn keep(&mut self) {
        self.0.clear();
    }
}
impl Drop for Copied {
    fn drop(&mut self) {
        for file in &self.0 {
            let _ = fs::remove_file(file);
        }
    }
}

#[derive(Default)]
pub(super) struct Counts {
    pub notes: usize,
    pub calls: usize,
    pub files: usize,
}

pub(super) struct Targets<'a> {
    pub deals: &'a Deals,
    pub people: &'a People,
}
impl Targets<'_> {
    fn get(&self, entity: &str, src: &Value) -> Option<i64> {
        let ids = match entity {
            "leads" => &self.deals.ids,
            "contacts" => &self.people.contacts,
            _ => &self.people.companies,
        };
        ids.get(&js(src)).copied()
    }
}

impl Ctx<'_> {
    fn attachment(
        &self,
        n: &Value,
        entity: (&str, i64),
        by: Option<i64>,
        files: (&Value, &mut Copied),
    ) -> R<Result<i64, &'static str>> {
        let (converted, copied) = files;
        let Some(uploads) = self.uploads else {
            return Ok(Err("папка вложений не настроена"));
        };
        let src = js(&n["id"]);
        let file = self.export.0.join("files").join(&src);
        // Ссылка вместо файла увела бы чтение за пределы выгрузки.
        let size = match fs::symlink_metadata(&file) {
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(_) => return Ok(Err("не обычный файл")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Err("файла нет в выгрузке"));
            }
            Err(e) => return Err(e.into()),
        };
        fs::create_dir_all(uploads)?;
        let stored = crate::auth::manage::hex(&crate::auth::manage::random::<24>()?);
        let dest = uploads.join(&stored);
        copied.0.push(dest.clone());
        fs::copy(&file, &dest)?;
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o600))?;
        let p = &n["params"];
        let name = or(
            first(&[&converted[&src], &p["original_name"], &p["file_name"]]),
            || format!("file-{src}"),
        );
        let name = cut(&name, 255);
        self.db
            .prepare_cached(
                "INSERT INTO attachments (entity_type,entity_id,user_id,filename,mime_type,byte_size,stored_name,created_at)
                 VALUES (?,?,?,?,?,?,?,COALESCE(?,CURRENT_TIMESTAMP))",
            )?
            .execute((
                entity.0,
                entity.1,
                by,
                &name,
                mime(&name),
                size as i64,
                stored,
                time(&n["created_at"])?,
            ))?;
        Ok(Ok(self.db.last_insert_rowid()))
    }

    pub fn notes(&self, to: &Targets<'_>, skipped: &mut Skipped, copied: &mut Copied) -> R<Counts> {
        let db = self.db;
        let mut counts = Counts::default();
        let converted = self.export.read("files_converted")?;
        // Менеджеры пишут телефоны в примечания: номер нужен контакту с пустым полем.
        let mut wants = HashMap::<i64, bool>::new();
        let mut texts = HashMap::<i64, Vec<String>>::new();
        let mut order = vec![];
        for (entity, kind) in KINDS {
            self.export.each_in("notes", entity, |n| {
                let src = js(&n["id"]);
                let file = n["note_type"] == "attachment";
                let what = if file { "file" } else { "note" };
                if !numeric(&n["id"]) {
                    skipped.add(what, &src, "bad id");
                    return Ok(());
                }
                if map_get(db, "note", &src)?.is_some() {
                    return Ok(());
                }
                let Some(target) = to.get(entity, &n["entity_id"]) else {
                    skipped.add(what, &src, "запись, к которой относится примечание, не перенесена");
                    return Ok(());
                };
                let p = &n["params"];
                let at = time(&n["created_at"])?;
                let by = to.people.user(&n["created_by"]);
                let note_type = n["note_type"].as_str().unwrap_or_default();
                let id = if file {
                    match self.attachment(&n, (kind, target), by, (&converted, copied))? {
                        Ok(id) => {
                            counts.files += 1;
                            id
                        }
                        Err(reason) => {
                            skipped.add("file", &src, reason);
                            return Ok(());
                        }
                    }
                } else if entity == "leads"
                    && let Some((channel, way)) = note_type
                        .split_once('_')
                        .filter(|(c, w)| matches!(*c, "call" | "email") && matches!(*w, "in" | "out"))
                {
                    let body = or(first(&[&p["text"]]), || {
                        let seconds = or(first(&[&p["duration"]]), || "0".into());
                        format!("Звонок, {seconds} с")
                    });
                    // Прошлая переписка уже прочитана.
                    db.prepare_cached(
                        "INSERT INTO deal_communications (deal_id,user_id,kind,direction,body,created_at,seen_at)
                         VALUES (?1,?2,?3,?4,?5,COALESCE(?6,CURRENT_TIMESTAMP),COALESCE(?6,CURRENT_TIMESTAMP))",
                    )?
                    .execute((
                        target,
                        by,
                        channel,
                        if way == "in" { "incoming" } else { "outgoing" },
                        cut(&body, 10_000),
                        &at,
                    ))?;
                    if channel == "email" {
                        counts.notes += 1;
                    } else {
                        counts.calls += 1;
                    }
                    db.last_insert_rowid()
                } else {
                    let text = or(first(&[&p["text"], &p["service"]]), || {
                        let p = if p.is_null() { json!({}) } else { p.clone() };
                        crate::response::stringify(js_order(p))
                    });
                    if trim(&text).is_empty() {
                        skipped.add("note", &src, "пустое примечание");
                        return Ok(());
                    }
                    let holder = match entity {
                        "contacts" => Some(target),
                        "leads" => to.deals.contact.get(&target).copied(),
                        _ => None,
                    };
                    if let Some(holder) = holder
                        && !trim(&js(&p["text"])).is_empty()
                    {
                        let wanted = match wants.get(&holder) {
                            Some(wanted) => *wanted,
                            None => {
                                let wanted = self
                                    .phones(holder)?
                                    .is_some_and(|(a, b)| trim(&a).is_empty() || trim(&b).is_empty());
                                wants.insert(holder, wanted);
                                wanted
                            }
                        };
                        if wanted {
                            texts
                                .entry(holder)
                                .or_insert_with(|| {
                                    order.push(holder);
                                    vec![]
                                })
                                .push(js(&p["text"]));
                        }
                    }
                    let body = cut(&text, 10_000);
                    if entity == "leads" {
                        db.prepare_cached(
                            "INSERT INTO notes (deal_id,user_id,body,created_at) VALUES (?,?,?,COALESCE(?,CURRENT_TIMESTAMP))",
                        )?
                        .execute((target, by, body, &at))?;
                    } else {
                        db.prepare_cached(
                            "INSERT INTO entity_notes (entity_type,entity_id,user_id,body,created_at) VALUES (?,?,?,?,COALESCE(?,CURRENT_TIMESTAMP))",
                        )?
                        .execute((kind, target, by, body, &at))?;
                    }
                    counts.notes += 1;
                    db.last_insert_rowid()
                };
                map_set(db, self.job, "note", &src, id, None)?;
                Ok(())
            })?;
        }
        for contact in order {
            self.phones_from_notes(contact, &texts[&contact], skipped)?;
        }
        Ok(counts)
    }

    fn phones(&self, contact: i64) -> R<Option<(String, String)>> {
        Ok(self
            .db
            .prepare_cached("SELECT phone,work_phone FROM contacts WHERE id=?")?
            .query_row([contact], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?)
    }

    // Номер другого контакта триггер не пустит: он пропускается, перенос идёт дальше.
    fn phones_from_notes(&self, contact: i64, texts: &[String], skipped: &mut Skipped) -> R<()> {
        let Some((phone, work)) = self.phones(contact)? else {
            return Ok(());
        };
        let mut found = Phones {
            phone: phone.clone(),
            work: work.clone(),
            extra: vec![],
        };
        for text in texts {
            found.add_text(text);
        }
        for (col, value, old) in [
            ("phone", found.phone, phone),
            ("work_phone", found.work, work),
        ] {
            if value == old {
                continue;
            }
            let done = self
                .db
                .prepare_cached(&format!("UPDATE contacts SET {col}=? WHERE id=?"))?
                .execute((cut(&value, 80), contact));
            match done {
                Ok(_) => {}
                Err(e) if e.to_string().contains("DUPLICATE") => skipped.add(
                    "phone",
                    &contact.to_string(),
                    &format!("номер {value} из примечания уже есть у другого контакта"),
                ),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    pub fn tasks(&self, to: &Targets<'_>, skipped: &mut Skipped) -> R<usize> {
        const TYPE: &str = "Связаться";
        let account = self.export.read("account")?;
        let types: HashMap<String, String> = list(&account["task_types"])
            .iter()
            .map(|t| (js(&t["id"]), or(first(&[&t["name"]]), || TYPE.into())))
            .collect();
        let mut count = 0;
        self.export.each("tasks", |t| {
            let src = js(&t["id"]);
            if map_get(self.db, "task", &src)?.is_some() {
                return Ok(());
            }
            let entity = js(&t["entity_type"]);
            let Some((_, kind)) = KINDS.iter().find(|(e, _)| *e == entity) else {
                skipped.add("task", &src, &format!("неизвестный вид записи {entity}"));
                return Ok(());
            };
            let Some(target) = to.get(&entity, &t["entity_id"]) else {
                skipped.add("task", &src, "запись, к которой относится задача, не перенесена");
                return Ok(());
            };
            let till = &t["complete_till"];
            let due = if truthy(till) {
                Some(moment(till, 0.0)?.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
            } else {
                None
            };
            // Конец суток по Москве — задача на весь день.
            let all_day = truthy(till) && (number(till) + 3.0 * 3600.0) % 86400.0 == 86399.0;
            let minutes = if all_day {
                0.0
            } else {
                (number(&t["duration"]) / 60.0).floor()
            };
            self.db
                .prepare_cached(&format!(
                    "INSERT INTO tasks (title,task_type,due_at,completed_at,completion_result,{kind}_id,owner_id,created_at,duration_minutes,all_day,created_by)
                     VALUES (?,?,?,?,?,?,?,COALESCE(?,CURRENT_TIMESTAMP),?,?,?)"
                ))?
                .execute((
                    cut(&or(first(&[&t["text"]]), || "Задача".into()), 500),
                    types.get(&js(&t["task_type_id"])).map_or(TYPE, String::as_str),
                    due,
                    if truthy(&t["is_completed"]) { time(&t["updated_at"])? } else { None },
                    cut(&first(&[&t["result"]["text"]]), 2000),
                    target,
                    to.people.user(&t["responsible_user_id"]).or(self.owner),
                    time(&t["created_at"])?,
                    minutes,
                    all_day,
                    to.people.user(&t["created_by"]),
                ))?;
            map_set(self.db, self.job, "task", &src, self.db.last_insert_rowid(), None)?;
            count += 1;
            Ok(())
        })?;
        Ok(count)
    }
}
