//! Примечания, переписка и файлы записей одним списком: `/api/v4/leads/notes`,
//! `/api/v4/leads/:id/notes` и то же для контактов и компаний.
use super::*;
use std::collections::HashMap;

// Номера звонков, писем и файлов в общем списке не должны совпасть с номерами примечаний.
const COMM_OFFSET: i64 = 1_000_000_000;
const FILE_OFFSET: i64 = 2_000_000_000;
const COMM_TYPES: [&str; 6] = [
    "call_in",
    "call_out",
    "message_in",
    "message_out",
    "email_in",
    "email_out",
];

/// Имена файлов по спискам номеров в `attachments_json` строк.
pub(super) fn files(ctx: &Context<'_>, rows: &[Value]) -> Result<Vec<Vec<Value>>> {
    let lists = rows
        .iter()
        .map(|row| {
            serde_json::from_str::<Vec<Value>>(text(&row["attachments_json"]))
                .unwrap_or_default()
                .iter()
                .filter_map(Value::as_i64)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let wanted = lists.concat();
    let mut files = HashMap::new();
    if !wanted.is_empty() {
        let sql = "SELECT id,filename original_name,byte_size file_size,mime_type FROM attachments
            WHERE id IN (SELECT value FROM json_each(@ids))";
        for file in ctx.rows(sql, &[("@ids", &json!(wanted).to_string())])? {
            files.insert(num(&file["id"]), file);
        }
    }
    let named = |list: Vec<i64>| {
        list.iter()
            .filter_map(|id| files.get(id).cloned())
            .collect()
    };
    Ok(lists.into_iter().map(named).collect())
}

impl Context<'_> {
    pub(super) fn notes(&self, r: &Input, kind: Record, only: Option<i64>) -> Result<JsonResponse> {
        let Some(page) = Page::parse(r) else {
            return Ok(error(400, "Проверьте пагинацию"));
        };
        if let Some(id) = only
            && self.p.personal_key()
            && !self.p.visible(kind, id, Trash::Live)?
        {
            return Ok(error(404, "Запись не найдена"));
        }
        let f = &r.args["filter"];
        // Номер 0 в адресе Node считал отсутствием номера и отдавал примечания всех записей.
        let ids = only.map_or_else(|| f["entity_id"].ids(), |id| vec![id]);
        let types = f["note_type"].strings();
        let want = |name: &str| types.is_empty() || types.iter().any(|t| t == name);
        let (table, name) = match kind {
            Record::Deal => ("deals", "deal"),
            Record::Contact => ("contacts", "contact"),
            _ => ("companies", "company"),
        };
        let mut params: Params = vec![];
        let mut seen = format!("e.deleted_at IS NULL AND {}", self.p.row_sql(kind, "e"));
        let time = f["updated_at"].filled(&f["created_at"]);
        let bounds = if time.is_tree() {
            vec![(">=", "@from", &time["from"]), ("<=", "@to", &time["to"])]
        } else {
            vec![("=", "@at", time)]
        };
        for (op, param, value) in bounds {
            if let Some(at) = value.sql_time() {
                seen.push_str(&format!(" AND x.created_at{op}{param}"));
                params.push((param.into(), at.into()));
            }
        }
        if !ids.is_empty() {
            params.push(("@ids".into(), json!(ids).to_string().into()));
        }
        // У таблиц разные столбцы номера записи, остальные условия общие.
        let filter = |column: &str| {
            if ids.is_empty() {
                seen.clone()
            } else {
                format!("{seen} AND {column} IN (SELECT value FROM json_each(@ids))")
            }
        };
        let mut parts = vec![];
        if want("common") {
            parts.push(if kind == Record::Deal {
                format!("SELECT x.id,x.deal_id entity_id,x.user_id,x.created_at,'common' note_type,x.body,NULL subject,x.attachments_json,x.pinned flag
                    FROM notes x JOIN deals e ON e.id=x.deal_id WHERE {}", filter("x.deal_id"))
            } else {
                format!("SELECT x.id,x.entity_id,x.user_id,x.created_at,'common' note_type,x.body,NULL subject,NULL attachments_json,0 flag
                    FROM entity_notes x JOIN {table} e ON e.id=x.entity_id WHERE x.entity_type='{name}' AND {}", filter("x.entity_id"))
            });
        }
        let comms = COMM_TYPES
            .into_iter()
            .filter(|t| kind == Record::Deal && want(t))
            .collect::<Vec<_>>();
        if !comms.is_empty() {
            let kind = "CASE x.kind WHEN 'call' THEN 'call_' WHEN 'email' THEN 'email_' ELSE 'message_' END || CASE x.direction WHEN 'incoming' THEN 'in' ELSE 'out' END";
            // Псевдонимы нужны и здесь: без части 'common' имена столбцов даёт эта часть.
            parts.push(format!("SELECT x.id+{COMM_OFFSET} id,x.deal_id entity_id,x.user_id,x.created_at,{kind} note_type,x.body,x.subject,x.attachments_json,x.important flag
                FROM deal_communications x JOIN deals e ON e.id=x.deal_id
                WHERE {} AND ({kind}) IN (SELECT value FROM json_each(@types))", filter("x.deal_id")));
            params.push(("@types".into(), json!(comms).to_string().into()));
        }
        if want("attachment") {
            parts.push(format!("SELECT x.id+{FILE_OFFSET} id,x.entity_id,x.user_id,x.created_at,'attachment' note_type,x.filename body,x.byte_size subject,NULL attachments_json,0 flag
                FROM attachments x JOIN {table} e ON e.id=x.entity_id WHERE x.entity_type='{name}' AND {}", filter("x.entity_id")));
        }
        if parts.is_empty() {
            return Ok(empty());
        }
        let mut rows = self.select(
            &format!(
                "SELECT * FROM ({}) ORDER BY created_at,1 LIMIT @count OFFSET @offset",
                parts.join(" UNION ALL ")
            ),
            &params,
            &[("@count", &(page.limit + 1)), ("@offset", &page.offset)],
        )?;
        let more = rows.len() > page.limit as usize;
        rows.truncate(page.limit as usize);
        let mut shown = Vec::with_capacity(rows.len());
        for row in rows {
            let kind = match text(&row["note_type"]) {
                "common" => Kind::Note,
                "attachment" => Kind::Attachment,
                _ => Kind::Communication,
            };
            let row = self.p.present(kind, row)?;
            if !row.is_null() {
                shown.push(row);
            }
        }
        let files = files(self, &shown)?;
        let items = shown
            .into_iter()
            .zip(files)
            .map(|(mut n, files)| {
                let at = unix(self.db, &n["created_at"]);
                let author = num(&n["user_id"]);
                let kind_of = text(&n["note_type"]).to_owned();
                let body = n["body"].take();
                let mut note = json!({
                    "id":n["id"],"entity_id":n["entity_id"],"created_by":author,"updated_by":author,
                    "created_at":at,"updated_at":at,"responsible_user_id":author,"group_id":0,
                    "note_type":kind_of,"params":{},"account_id":1
                });
                if kind_of == "attachment" {
                    note["params"] =
                        json!({"text":"","original_name":body,"file_size":n["subject"]});
                    return note;
                }
                note["params"] = json!({"text":body});
                if !text(&n["subject"]).is_empty() {
                    note["params"]["subject"] = n["subject"].take();
                }
                if !files.is_empty() {
                    note["params"]["attachments"] = files.into();
                }
                if kind_of != "common" {
                    note["is_important"] = (num(&n["flag"]) != 0).into();
                } else if kind == Record::Deal {
                    note["is_pinned"] = (num(&n["flag"]) != 0).into();
                }
                note
            })
            .collect();
        Ok(page.page("notes", items, None, more))
    }
}
