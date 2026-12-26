//! Заявка во «Входящие»: POST /api/v1/leads.
//! Принимаем любую, проверяется только воронка. Во время загрузки таблицы запрос ждёт
//! ворота, а не уходит в файл, как заявка с формы: клиенту нужны номер заявки и ответ 409
//! на чужой Idempotency-Key, а файл их не знает.
use super::*;
use crate::records::values::{int, value};
use rusqlite::{OptionalExtension, named_params, params};
use sha2::{Digest, Sha256};

// Повтор заголовка Node склеивает через запятую, такой ключ проверку не проходит.
fn idempotency(h: &HeaderMap) -> std::result::Result<Option<String>, JsonResponse> {
    let parts = h.get_all("idempotency-key").iter();
    let key = parts
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .collect::<Vec<_>>()
        .join(", ");
    let known = |b: u8| b.is_ascii_alphanumeric() || b"._~-".contains(&b);
    match key.len() {
        0 => Ok(None),
        1..=128 if key.bytes().all(known) => Ok(Some(key)),
        _ => Err(error(400, "Неверный Idempotency-Key")),
    }
}

pub(super) fn create(
    db: &Connection,
    p: &Policy<'_>,
    h: &HeaderMap,
    body: &Value,
    key: i64,
) -> Result<JsonResponse> {
    let name: String = db.query_row("SELECT name FROM api_keys WHERE id=?", [key], |r| r.get(0))?;
    let field = |name: &str, max| value(&body[name], max);
    let or = |s: String, default: &str| if s.is_empty() { default.into() } else { s };
    let pipeline = int(&body["pipeline_id"]);
    // Порядок полей входит в отпечаток повтора: он хранится в базе с прошлых версий.
    let lead = json!({
        "pipeline_id": pipeline,
        "title": or(field("title", 255), "Заявка"),
        "contact_name": field("contact_name", 255),
        "company_name": field("company_name", 255),
        "phone": field("phone", 80),
        "email": crate::sql::search::lower(&field("email", 254)),
        "website": field("website", 255),
        "source": or(field("source", 255), &format!("API: {name}")),
        "message": field("message", 10000),
    });
    let scope = p.list_sql(Record::Pipeline, "p");
    let mut stmt = db.prepare_cached(&format!(
        "SELECT 1 FROM pipelines p WHERE p.id=@id AND {scope}"
    ))?;
    p.bind(&mut stmt)?;
    let slot = stmt.parameter_index("@id")?;
    stmt.raw_bind_parameter(slot.ok_or(rusqlite::Error::InvalidQuery)?, pipeline)?;
    if stmt.raw_query().next()?.is_none() {
        return Ok(error(400, "Проверьте данные заявки"));
    }
    let idempotency = match idempotency(h) {
        Ok(key) => key,
        Err(refusal) => return Ok(refusal),
    };
    let created = |status, id: i64| {
        let mut r = ok(json!({"id":id,"status":"pending","repeated":status==200}));
        r.status = status;
        r
    };
    let print = format!(
        "{:x}",
        Sha256::digest(crate::response::stringify(&lead).as_bytes())
    );
    if let Some(repeat) = &idempotency {
        let seen = db
            .query_row(
                "SELECT lead_id,request_hash FROM api_idempotency WHERE api_key_id=? AND idempotency_key=?",
                params![key, repeat],
                |r| Ok((r.get(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        match seen {
            Some((id, hash)) if hash == print => return Ok(created(200, id)),
            Some(_) => {
                return Ok(error(
                    409,
                    "Idempotency-Key уже использован с другими данными",
                ));
            }
            None => {}
        }
    }
    let text = |name: &str| lead[name].as_str();
    db.execute(
        "INSERT INTO inbox_leads (pipeline_id,title,contact_name,company_name,phone,email,website,source,message)
         VALUES (:pipeline,:title,:contact,:company,:phone,:email,:website,:source,:message)",
        named_params! {
            ":pipeline": pipeline,
            ":title": text("title"),
            ":contact": text("contact_name"),
            ":company": text("company_name"),
            ":phone": text("phone"),
            ":email": text("email"),
            ":website": text("website"),
            ":source": text("source"),
            ":message": text("message"),
        },
    )?;
    let id = db.last_insert_rowid();
    if let Some(repeat) = idempotency {
        db.execute(
            "INSERT INTO api_idempotency (api_key_id,idempotency_key,request_hash,lead_id) VALUES (?,?,?,?)",
            params![key, repeat, print, id],
        )?;
    }
    Ok(created(201, id))
}
