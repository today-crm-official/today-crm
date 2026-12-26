//! Клиент входящего вебхука облачного Битрикс24. Вебхук — это
//! и адрес, и секрет, поэтому он не попадает ни в тексты ошибок, ни в выгрузку: из ответов он
//! вычищается. Разрешены только методы чтения из READ. Переходов у API нет, файлы — только со
//! своего портала и его CDN.
use super::{
    amo_client::{PAGE_BYTES, plain},
    disk,
    egress::{Ask, Broken, Miss, Net, Reply},
    error::{Cancel, Error, Result},
    js,
};
use axum::http::{HeaderValue, Method, header};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    path::Path,
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};
use url::{Url, form_urlencoded};

/// Домены порталов, без Bitrix24.Network, сайтов и магазинов.
pub const ZONES: [&str; 22] = [
    "ru", "by", "kz", "uz", "com", "de", "es", "com.br", "cn", "in", "eu", "fr", "it", "pl", "id",
    "com.tr", "jp", "vn", "tr", "uk", "co", "mx",
];
pub const WEBHOOK_HINT: &str = "Вставьте адрес входящего вебхука облачного Битрикс24 вида https://портал.bitrix24.ru/rest/1/ключ/. Коробочные установки и собственные домены не поддерживаются";
const READ: [&str; 17] = [
    "crm.category.list",
    "crm.status.list",
    "user.get",
    "crm.deal.list",
    "crm.lead.list",
    "crm.deal.fields",
    "crm.lead.fields",
    "crm.contact.fields",
    "crm.company.fields",
    "crm.deal.contact.items.get",
    "crm.contact.list",
    "crm.company.list",
    "crm.timeline.comment.list",
    "crm.activity.list",
    "tasks.task.list",
    "disk.file.get",
    "crm.item.get",
];
const DOWNLOAD: Duration = Duration::from_secs(600);
const ATTEMPTS: u32 = 6;
const REDIRECTS: usize = 5;
// Два запроса в секунду на портал.
const SLOT: f64 = 500.;
pub const BATCH: usize = 50;

fn regex(text: &str) -> Regex {
    Regex::new(text).expect("выражение проверено тестами")
}

/// Вебхук → адрес портала https://<портал>.bitrix24.<зона>.
pub fn webhook_origin(token: &str) -> Result<String> {
    static WEBHOOK: LazyLock<Regex> = LazyLock::new(|| {
        regex(
            r"(?i-u)^https://([a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)\.bitrix24\.([a-z.]+)/rest/[1-9][0-9]*/[a-z0-9_-]+/$",
        )
    });
    let bad = || Error::BadUrl(WEBHOOK_HINT.into());
    if token.len() > 4096 {
        return Err(bad());
    }
    let found = WEBHOOK.captures(token).ok_or_else(bad)?;
    if !ZONES.contains(&found[2].to_ascii_lowercase().as_str()) {
        return Err(bad());
    }
    let url = Url::parse(token).map_err(|_| bad())?;
    Ok(url.origin().ascii_serialization())
}

fn readable(method: &str) -> Result<()> {
    if READ.contains(&method) {
        return Ok(());
    }
    Err(Error::source("Переезд разрешает только чтение Битрикс24"))
}

// Команда пакета: только пара [метод, параметры]. Готовых строк и вложенных пакетов нет.
fn command(method: &str, params: &Value) -> Result<String> {
    fn append(query: &mut form_urlencoded::Serializer<'_, String>, key: &str, value: &Value) {
        match value {
            Value::Null => (),
            Value::Array(_) | Value::Object(_) => {
                for (k, v) in js::entries(value) {
                    append(query, &format!("{key}[{k}]"), v);
                }
            }
            value => {
                query.append_pair(key, &js::string(value));
            }
        }
    }
    readable(method)?;
    let mut query = form_urlencoded::Serializer::new(String::new());
    for (key, value) in js::entries(params) {
        append(&mut query, &key, value);
    }
    Ok(format!("{method}?{}", query.finish()))
}

fn invalid() -> Error {
    Error::source("Битрикс24 вернул неполный ответ. Проверьте права вебхука")
}
fn denied(status: u16) -> Error {
    Error::Auth {
        text: "Битрикс24 не принимает вебхук. Проверьте адрес и права доступа".into(),
        status: Some(status),
    }
}
fn busy(code: &Value) -> bool {
    code == "QUERY_LIMIT_EXCEEDED" || code == "OPERATION_TIME_LIMIT"
}
fn unauthorized(code: &Value) -> bool {
    [
        "INVALID_CREDENTIALS",
        "NO_AUTH_FOUND",
        "INVALID_TOKEN",
        "expired_token",
        "insufficient_scope",
        "ACCESS_DENIED",
        "ERROR_ACCESS_DENIED",
    ]
    .iter()
    .any(|known| code == known)
}

// Очередь общая для обзора, счёта воронок и фоновой выгрузки одного портала.
static SLOTS: LazyLock<Mutex<HashMap<String, f64>>> = LazyLock::new(Mutex::default);

pub struct BitrixClient {
    /// Адрес портала без пути.
    pub base: String,
    origin: Url,
    token: String,
    // Вебхук, он же в виде параметра адреса и сам ключ, если тот достаточно длинный.
    secrets: Vec<String>,
    net: Net,
    pub cancel: Cancel,
    timeout: Duration,
}

enum Want<'a> {
    Call(&'a str),
    File { to: &'a Path, max: u64 },
}
enum Got {
    Data(Value),
    File(u64),
    Moved(String),
}

/// Страница списка: записи и признак продолжения.
pub struct Reading {
    pub rows: Value,
    pub next: Value,
}

impl BitrixClient {
    pub fn new(base: &str, token: &str, timeout: Duration, cancel: Cancel) -> Result<Self> {
        let origin = webhook_origin(token)?;
        if !base.is_empty() && base != origin {
            return Err(Error::BadUrl(
                "Нужен вебхук того же портала Битрикс24".into(),
            ));
        }
        let mut secrets = vec![token.to_owned(), js::encode(token)];
        // Короткий ключ встретился бы в обычном тексте и испортил бы данные.
        if let Some(key) = token.split('/').rev().nth(1).filter(|key| key.len() >= 8) {
            secrets.push(key.to_owned());
        }
        Ok(Self {
            origin: Url::parse(&origin).map_err(|_| Error::BadUrl(WEBHOOK_HINT.into()))?,
            base: origin,
            token: token.to_owned(),
            secrets,
            net: Net::default(),
            cancel,
            timeout,
        })
    }
    async fn throttle(&self) -> Result<()> {
        let now = self.net.pace.now();
        let at = {
            let mut slots = SLOTS.lock().unwrap_or_else(PoisonError::into_inner);
            slots.retain(|_, at| *at > now);
            let at = slots.get(&self.base).copied().unwrap_or(now);
            slots.insert(self.base.clone(), at + SLOT);
            at
        };
        if at > now {
            self.net.pace.sleep(at - now, &self.cancel).await?;
        }
        self.cancel.check()
    }

    async fn request(&self, url: &Url, body: &str, want: Want<'_>) -> Result<Got> {
        let call = matches!(want, Want::Call(_));
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                let pause = f64::from(attempt) * 2000.;
                self.net.pace.sleep(pause, &self.cancel).await?;
            }
            self.throttle().await?;
            let mut headers = vec![(header::ACCEPT, HeaderValue::from_static("*/*"))];
            if call {
                headers.push((
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                ));
            }
            let ask = Ask {
                url,
                method: if call { Method::POST } else { Method::GET },
                headers,
                body: body.to_owned(),
                file: !call,
                limit: if call { self.timeout } else { DOWNLOAD },
            };
            let reply = match self.net.send(ask, &self.cancel).await {
                Ok(reply) => reply,
                Err(Miss::Stopped(stop)) => return Err(Error::Stopped(stop)),
                Err(Miss::Proxy(status)) => return Err(Error::Proxy(status)),
                Err(Miss::Private) => return Err(foreign()),
                Err(Miss::Unknown) if !call => {
                    return Err(Error::transient(
                        "Не найден адрес хранилища Битрикс24",
                        None,
                    ));
                }
                Err(Miss::Unknown | Miss::Lost(_)) => continue,
            };
            if matches!(reply.status, 408 | 429) || reply.status >= 500 {
                continue;
            }
            let handled = match &want {
                Want::Call(method) => self.answer(reply, method).await,
                Want::File { to, max } => self.file(reply, to, *max).await,
            };
            match handled {
                Ok(Some(got)) => return Ok(got),
                Err(Broken::Failed(error)) => return Err(error),
                // Лимит портала внутри ответа или обрыв: новая попытка
                Ok(None) | Err(Broken::Lost(_)) => (),
            }
        }
        Err(Error::transient(
            "Битрикс24 не ответил после шести попыток. Повторите выгрузку позже",
            None,
        ))
    }

    // Наверх не идут тело ошибки, адрес и ошибки разбора: в них бывает вебхук.
    async fn answer(
        &self,
        mut reply: Reply,
        method: &str,
    ) -> std::result::Result<Option<Got>, Broken> {
        let status = reply.status;
        if matches!(status, 401 | 403) {
            return Err(denied(status).into());
        }
        let ok = reply.ok();
        let data = match reply.bytes(PAGE_BYTES, &self.cancel).await {
            Ok((body, true)) => {
                let text = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&body);
                js::parse(String::from_utf8_lossy(text).as_bytes())
            }
            Err(Broken::Failed(error)) => return Err(error.into()),
            Ok(_) | Err(Broken::Lost(_)) => None,
        };
        let Some(mut data) = data else {
            return if ok { Ok(None) } else { Err(invalid().into()) };
        };
        self.clean(&mut data, "", method);
        let mut errors: Vec<&Value> = js::entries(&data["result"]["result_error"])
            .into_iter()
            .map(|(_, e)| &e["error"])
            .collect();
        errors.push(&data["error"]);
        errors.retain(|e| js::truthy(e));
        if errors.iter().any(|e| busy(e)) {
            return Ok(None);
        }
        if errors.iter().any(|e| unauthorized(e)) {
            return Err(denied(status).into());
        }
        if !ok || !errors.is_empty() || data["result"].is_null() {
            return Err(Error::answered(
                format!("Битрикс24 отклонил запрос {method}. Проверьте права вебхука"),
                status,
            )
            .into());
        }
        Ok(Some(Got::Data(data)))
    }

    // Вебхук стирается из всех строк ответа, кроме самой ссылки на файл: она без ключа не
    // откроется и на диск не пишется.
    fn clean(&self, v: &mut Value, key: &str, method: &str) {
        match v {
            Value::String(text) => {
                let link = matches!(
                    (method, key),
                    ("crm.item.get", "urlMachine") | ("disk.file.get", "DOWNLOAD_URL")
                );
                if !link {
                    for secret in &self.secrets {
                        if text.contains(secret.as_str()) {
                            *text = text.replace(secret.as_str(), "***");
                        }
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|v| self.clean(v, "", method)),
            Value::Object(map) => map.iter_mut().for_each(|(k, v)| self.clean(v, k, method)),
            _ => (),
        }
    }

    async fn send(&self, method: &str, params: &Value) -> Result<Value> {
        let url = Url::parse(&format!("{}{method}.json", self.token))
            .map_err(|_| Error::BadUrl(WEBHOOK_HINT.into()))?;
        match self
            .request(&url, &js::compact(params), Want::Call(method))
            .await?
        {
            Got::Data(data) => Ok(data),
            Got::File(_) | Got::Moved(_) => Err(invalid()),
        }
    }

    pub async fn call(&self, method: &str, params: &Value) -> Result<Value> {
        readable(method)?;
        self.send(method, params).await
    }

    /// Вебхук принят.
    pub async fn check(&self) -> Result<Value> {
        self.call("crm.category.list", &json!({"entityTypeId": 2}))
            .await
    }

    /// До 50 команд одним запросом, ответы — в том же порядке.
    pub async fn batch(&self, commands: &[(&str, Value)]) -> Result<Vec<Reading>> {
        if commands.is_empty() || commands.len() > BATCH {
            return Err(Error::source("В пакете должно быть от 1 до 50 команд"));
        }
        let mut cmd = Map::new();
        for (i, (method, params)) in commands.iter().enumerate() {
            cmd.insert(format!("q{i}"), command(method, params)?.into());
        }
        let mut data = self.send("batch", &json!({"halt": 0, "cmd": cmd})).await?;
        let result = &mut data["result"];
        (0..commands.len())
            .map(|i| {
                let key = format!("q{i}");
                let mut take = |part: &str| {
                    result
                        .get_mut(part)
                        .and_then(|part| part.get_mut(&key))
                        .map(Value::take)
                        .unwrap_or_default()
                };
                let rows = take("result");
                if rows.is_null() {
                    return Err(invalid());
                }
                Ok(Reading {
                    rows,
                    next: take("result_next"),
                })
            })
            .collect()
    }

    pub fn pages<'a>(&'a self, method: &'a str, params: Value) -> Pages<'a> {
        Pages {
            client: self,
            method,
            params,
            key: None,
            by_id: false,
            at: Some(0),
        }
    }

    /// Файл со своего портала (или его CDN после перехода) в to. → число байт.
    pub async fn download(&self, link: &str, max: u64, to: &Path) -> Result<u64> {
        static OWN: LazyLock<Regex> = LazyLock::new(|| {
            regex(
                r"(?i-u)^/(?:rest/(?:download|crm\.controller\.item\.getfile)\.json|disk/downloadFile/[0-9]+/?)$",
            )
        });
        static CDN: LazyLock<Regex> =
            LazyLock::new(|| regex(r"^[a-z0-9-]+\.bitrix24-cdn\.(ru|com)$"));
        let mut url = self.origin.clone();
        let mut link = link.to_owned();
        for hop in 0..=REDIRECTS {
            url = url.join(&link).map_err(|_| foreign())?;
            // Ссылка с ключом — только с этого портала и только на обработчик скачивания.
            let portal =
                url.origin().ascii_serialization() == self.base && OWN.is_match(url.path());
            let cdn = hop > 0 && CDN.is_match(url.host_str().unwrap_or_default());
            if !plain(&url) || !(portal || cdn) {
                return Err(foreign());
            }
            match self.request(&url, "", Want::File { to, max }).await? {
                Got::File(size) => return Ok(size),
                Got::Moved(next) => link = next,
                Got::Data(_) => return Err(foreign()),
            }
        }
        Err(foreign())
    }

    async fn file(
        &self,
        mut reply: Reply,
        to: &Path,
        max: u64,
    ) -> std::result::Result<Option<Got>, Broken> {
        let has = |name, words: &[&str]| {
            let text = reply.header(name).unwrap_or_default().to_ascii_lowercase();
            words.iter().any(|word| text.contains(word))
        };
        // Страница входа или JSON с ошибкой вместо файла
        let page = !has(header::CONTENT_DISPOSITION, &["attachment"])
            && has(header::CONTENT_TYPE, &["html", "json"]);
        if !reply.ok() || page {
            if (300..400).contains(&reply.status)
                && let Some(location) = reply.location()
            {
                return Ok(Some(Got::Moved(location)));
            }
            return Err(Error::answered("Битрикс24 не отдал файл", reply.status).into());
        }
        disk::save(&mut reply, max, to, "Файл", &self.cancel)
            .await
            .map(|size| Some(Got::File(size)))
    }
}

fn foreign() -> Error {
    Error::source("Ссылка не ведёт в файловое хранилище Битрикс24")
}

/// Страницы списка. by_id — для больших таблиц CRM: по возрастанию ID и без подсчёта всех записей.
pub struct Pages<'a> {
    client: &'a BitrixClient,
    method: &'a str,
    params: Value,
    key: Option<&'a str>,
    by_id: bool,
    // Начало следующей страницы (или последний ID), None — страниц больше нет.
    at: Option<u64>,
}
impl<'a> Pages<'a> {
    pub fn by_id(mut self) -> Self {
        self.by_id = true;
        self
    }
    /// Записи лежат в result[key].
    pub fn key(mut self, key: &'a str) -> Self {
        self.key = Some(key);
        self
    }
    pub async fn next(&mut self) -> Result<Option<Vec<Value>>> {
        let Some(at) = self.at else {
            return Ok(None);
        };
        let mut params = self.params.clone();
        if self.by_id {
            if !params["filter"].is_object() {
                params["filter"] = json!({});
            }
            params["filter"][">ID"] = at.into();
            params["order"] = json!({"ID": "ASC"});
            params["start"] = json!(-1);
        } else {
            params["start"] = at.into();
        }
        let mut data = self.client.call(self.method, &params).await?;
        let result = &mut data["result"];
        let rows = match self.key {
            Some(key) => result.get_mut(key).map(Value::take).unwrap_or_default(),
            None => result.take(),
        };
        let Value::Array(rows) = rows else {
            return Err(invalid());
        };
        // Источник, который не двигается вперёд, крутил бы выгрузку вечно.
        let forward = |n: f64| {
            (n.fract() == 0. && n > at as f64 && n < 9_007_199_254_740_992.).then_some(n as u64)
        };
        self.at = if self.by_id {
            match rows.last() {
                Some(last) if rows.len() >= BATCH => {
                    Some(forward(js::number_at(last, "ID")).ok_or_else(invalid)?)
                }
                _ => None,
            }
        } else if data["next"].is_null() {
            None
        } else {
            Some(forward(js::number(&data["next"])).ok_or_else(invalid)?)
        };
        Ok(Some(rows))
    }
    pub async fn all(mut self) -> Result<Vec<Value>> {
        let mut out = vec![];
        while let Some(rows) = self.next().await? {
            out.extend(rows);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::super::egress::fake::{Answer, Source};
    use super::*;
    use std::fs;

    const HOOK: &str = "https://test-migration.bitrix24.ru/rest/7/test_only_984392/";

    #[test]
    fn webhooks_like_node() {
        for (args, expected) in crate::node_answers::of("webhookOrigin") {
            match webhook_origin(args[0].as_str().unwrap_or("")) {
                Ok(url) => assert_eq!(url, expected, "{args:?}"),
                Err(e) => assert_eq!(e.to_string(), expected["error"], "{args:?}"),
            }
        }
    }

    #[test]
    fn only_cloud_webhooks() {
        assert_eq!(
            webhook_origin(HOOK).unwrap(),
            "https://test-migration.bitrix24.ru"
        );
        for zone in ZONES {
            assert!(webhook_origin(&HOOK.replace(".ru/", &format!(".{zone}/"))).is_ok());
        }
        for host in [
            "bitrix24.ru.evil.test",
            "test.bitrix24.ru:443",
            "test.bitrix24.ru:8443",
            "u@test.bitrix24.ru",
            "127.0.0.1",
            "[::1]",
            "crm.example.org",
            "bitrix24.ru",
            "test.bitrix24.net",
            "a.b.bitrix24.com",
        ] {
            assert!(webhook_origin(&format!("https://{host}/rest/7/key/")).is_err());
        }
        for bad in [
            format!("{HOOK}?key=x"),
            format!("{HOOK}#x"),
            format!("{HOOK}\n"),
            HOOK.replace("https", "http"),
            format!("{HOOK}crm.deal.add.json"),
            HOOK.replace("/7/", "/../"),
            String::new(),
        ] {
            assert!(webhook_origin(&bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn writing_methods_never_reach_the_network() {
        let client =
            BitrixClient::new("", HOOK, Duration::from_secs(1), Cancel::default()).unwrap();
        for method in [
            "crm.deal.add",
            "crm.deal.delete",
            "crm.deal.list?x",
            "crm.deal.update",
            "batch",
            "unknown.get",
        ] {
            let text = "Переезд разрешает только чтение Битрикс24";
            let one = client.call(method, &json!({})).await;
            assert_eq!(one.err(), Some(Error::source(text)));
            let many = client
                .batch(&[("user.get", json!({})), (method, json!({}))])
                .await;
            assert_eq!(many.err(), Some(Error::source(text)));
        }
        let many = vec![("user.get", json!({})); 51];
        assert!(client.batch(&many).await.is_err());
        let to = Path::new("/nowhere");
        for link in [
            "http://test-migration.bitrix24.ru/rest/download.json",
            "https://test-migration.bitrix24.ru:8443/rest/download.json",
            "https://other.bitrix24.ru/rest/download.json",
            &format!("{HOOK}crm.deal.delete.json"),
            "https://files.bitrix24-cdn.com/f",
            "https://evil.test/file",
        ] {
            assert_eq!(client.download(link, 9, to).await, Err(foreign()), "{link}");
        }
        let other = BitrixClient::new(
            "https://other.bitrix24.ru",
            HOOK,
            Duration::from_secs(1),
            Cancel::default(),
        );
        assert!(other.is_err());
    }

    #[test]
    fn batch_command_is_a_query() {
        let params =
            json!({"filter": {"BINDINGS": [{"ID": "9"}], "X": null}, "select": ["*"], "start": 0});
        assert_eq!(
            command("crm.activity.list", &params).unwrap(),
            "crm.activity.list?filter%5BBINDINGS%5D%5B0%5D%5BID%5D=9&select%5B0%5D=*&start=0"
        );
    }

    #[test]
    fn webhook_is_wiped_from_answers() {
        let client =
            BitrixClient::new("", HOOK, Duration::from_secs(1), Cancel::default()).unwrap();
        let mut data = json!({
            "a": [HOOK, js::encode(HOOK)],
            "file": {"id": 9, "urlMachine": format!("{HOOK}x")},
        });
        client.clean(&mut data, "", "crm.item.get");
        assert_eq!(data["a"], json!(["***", "***"]));
        assert_eq!(data["file"]["urlMachine"], format!("{HOOK}x"));
        client.clean(&mut data, "", "crm.deal.list");
        assert_eq!(data["file"]["urlMachine"], "***x");
    }

    // У каждого теста свой портал: очередь запросов у портала одна на весь процесс.
    async fn portal(
        name: &str,
        answers: impl IntoIterator<Item = Answer>,
    ) -> (BitrixClient, Source) {
        let source = Source::new(answers).await;
        let hook = HOOK.replace("test-migration", name);
        let mut client =
            BitrixClient::new("", &hook, Duration::from_secs(5), Cancel::default()).unwrap();
        client.net = source.net(&["inner.bitrix24-cdn.com"]);
        (client, source)
    }

    #[tokio::test]
    async fn pages_go_by_id_and_limits_are_waited_out() {
        let ids = |ids: std::ops::RangeInclusive<u32>| {
            let rows: Vec<_> = ids.map(|id| json!({"ID": id})).collect();
            Answer::json(&json!({"result": rows}))
        };
        let limit = json!({"q0": {"error": "QUERY_LIMIT_EXCEEDED"}});
        let (client, source) = portal(
            "test-pages",
            [
                Answer::new(429, ""),
                Answer::new(502, ""),
                ids(1..=50),
                ids(52..=52),
                Answer::json(&json!({"result": {"result_error": limit}})),
                Answer::json(&json!({"result": {"result": {"q0": []}}})),
            ],
        )
        .await;
        let pages = client.pages("crm.deal.list", json!({})).by_id();
        assert_eq!(pages.all().await.unwrap().len(), 51);
        let asked = |n: usize| serde_json::from_str::<Value>(&source.seen()[n].body).unwrap();
        // Без подсчёта всех записей (start = -1) и дальше последнего полученного номера.
        assert_eq!(
            asked(3),
            json!({"filter": {">ID": 50}, "order": {"ID": "ASC"}, "start": -1})
        );
        let got = client.batch(&[("user.get", json!({}))]).await.unwrap();
        assert_eq!(got[0].rows, json!([]));
        assert_eq!(source.seen().len(), 6);
        // Повторы — через 2 и 4 секунды, обычные запросы — не чаще двух в секунду.
        assert_eq!(client.net.pace.skipped(), [2000., 4000., 500., 500., 2000.]);
    }

    #[tokio::test]
    async fn webhook_never_reaches_errors_or_data() {
        let error = json!({"error": "OTHER", "error_description": HOOK}).to_string();
        let moved = format!("{HOOK}crm.deal.update.json");
        // Отказ и переход не повторяются; молчащий портал спрашивают шесть раз.
        for (name, answers, asked) in [
            ("test-refused", vec![Answer::new(400, error)], 1),
            ("test-moved", vec![Answer::to(&moved)], 1),
            ("test-silent", vec![], 6),
        ] {
            let (client, source) = portal(name, answers).await;
            let error = client.call("crm.deal.list", &json!({})).await.unwrap_err();
            assert!(
                !format!("{error} {error:?}").contains("test_only"),
                "{name}"
            );
            let seen = source.seen();
            assert_eq!(seen.len(), asked, "{name}");
            for ask in seen {
                assert_eq!(ask.method, "POST");
                assert!(ask.url.ends_with("/crm.deal.list.json"), "{name}");
            }
        }
        let hook = HOOK.replace("test-migration", "test-echo");
        let row = json!({"NAME": hook, "EMAIL": js::encode(&hook)});
        let (client, _source) =
            portal("test-echo", [Answer::json(&json!({"result": [row]}))]).await;
        let data = client.call("user.get", &json!({})).await.unwrap();
        assert_eq!(data["result"][0], json!({"NAME": "***", "EMAIL": "***"}));
    }

    #[tokio::test]
    async fn file_is_checked_on_every_hop() {
        const LINK: &str = "/rest/download.json?auth=test";
        let to = std::env::temp_dir().join(format!("today-crm-b24-{}", std::process::id()));
        let (client, source) = portal(
            "test-files",
            [
                Answer::new(200, "123456"),
                Answer::to("https://bad.example/file"),
                // Имя из CDN портала, которое ведёт во внутреннюю сеть.
                Answer::to("https://inner.bitrix24-cdn.com/file"),
                Answer::to("https://files.bitrix24-cdn.com/file"),
                Answer::new(200, "12345"),
            ],
        )
        .await;
        match client.download(LINK, 5, &to).await {
            Err(Error::Source(failure)) => assert!(failure.too_big, "{failure:?}"),
            other => panic!("{other:?}"),
        }
        assert!(!to.exists());
        for asked in [2, 3] {
            assert_eq!(client.download(LINK, 5, &to).await, Err(foreign()));
            assert_eq!(source.seen().len(), asked);
        }
        assert!(!to.exists());
        assert_eq!(client.download(LINK, 5, &to).await, Ok(5));
        assert_eq!(fs::read(&to).unwrap(), b"12345");
        fs::remove_file(&to).unwrap();
        let last = source.seen().pop().unwrap();
        assert_eq!(
            (last.method.as_str(), last.url.as_str()),
            ("GET", "https://files.bitrix24-cdn.com/file")
        );
    }
}
