use base64::prelude::{BASE64_STANDARD_NO_PAD, Engine as _};
use serde::Serialize;
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;

#[derive(Serialize)]
pub struct JsonResponse {
    pub status: u16,
    pub body: String,
    pub headers: BTreeMap<&'static str, String>,
    // Set-Cookie нельзя объединять. Сессии также не нужны в сериализации для сверки отказов.
    #[serde(skip)]
    pub cookies: Vec<String>,
    // События переписки для ждущих вкладок. Сервер раздаёт их только после COMMIT.
    #[serde(skip)]
    pub comms: Vec<serde_json::Value>,
    // Автоответ на новое входящее сообщение мостика: сервер ставит его после COMMIT.
    #[serde(skip)]
    pub autoreply: Option<Box<crate::comms::autoreply::Request>>,
    // Событие вебхука записано: очередь доставит его сразу после COMMIT.
    #[serde(skip)]
    pub deliver: bool,
    // Ответ достраивает входной сервер: чтение или запись только проверили право.
    #[serde(skip)]
    pub later: Option<Box<Later>>,
}

/// Чего ждёт ответ. Одно поле вместо трёх: JsonResponse возвращают как ошибку повсюду,
/// и лишние байты копировал бы каждый вызов.
#[expect(clippy::large_enum_variant, reason = "значение всегда лежит в Box")]
pub enum Later {
    // «Обновления»: сначала лента выпусков (true — проверить сейчас).
    Updates(bool),
    // Переезд: число сделок воронки сервер спрашивает у источника сам.
    Count(crate::migration::desk::Count),
    // Загрузка таблиц: задачу сервер ставит после COMMIT, ответ строит после ожидания.
    Import(crate::import::desk::Launch),
}

// Тело ответа может содержать одноразовый секрет.
impl std::fmt::Debug for JsonResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsonResponse")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}
pub type Refusal = JsonResponse;

pub(super) use crate::response::error as refuse;
pub fn etag(body: &str) -> String {
    let hash = BASE64_STANDARD_NO_PAD.encode(Sha1::digest(body.as_bytes()));
    format!("W/\"{:x}-{hash}\"", body.len())
}
impl JsonResponse {
    pub fn too_many(seconds: f64) -> Self {
        let wait = ryu_js::Buffer::new().format(seconds).to_string();
        let number = if seconds.is_finite() { &wait } else { "null" };
        let body = format!(
            r#"{{"error":"Слишком много запросов. Повторите через {wait} с","retry_after":{number}}}"#
        );
        let mut reply = Self::new(429, body);
        reply.headers.insert("retry-after", wait);
        reply
    }

    // Как res.status(...).json(...) в Express. Date и заголовки соединения
    // добавит HTTP-сервер. SHA-1 нужен только для формата слабого ETag Express.
    pub fn new(status: u16, body: String) -> Self {
        const POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data: blob:; font-src 'self'; connect-src 'self'; manifest-src 'self'; worker-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";
        let csp = if std::env::var("CSP_MODE").as_deref() == Ok("report") {
            "content-security-policy-report-only"
        } else {
            "content-security-policy"
        };
        let headers = BTreeMap::from([
            ("x-content-type-options", "nosniff".into()),
            ("referrer-policy", "strict-origin-when-cross-origin".into()),
            (csp, POLICY.into()),
            ("cache-control", "no-store".into()),
            ("content-type", "application/json; charset=utf-8".into()),
            ("content-length", body.len().to_string()),
            ("etag", etag(&body)),
        ]);
        Refusal {
            status,
            body,
            headers,
            cookies: Vec::new(),
            comms: Vec::new(),
            autoreply: None,
            deliver: false,
            later: None,
        }
    }
}
