//! Клиент API v4 прежней CRM (ОМА) для переезда: только чтение и
//! скачивание вложений, других методов, кроме GET, здесь нет.
//!
//! Безопасность:
//! - адрес аккаунта — только https://<поддомен>.amocrm.ru | .amocrm.com | .kommo.com;
//! - токен уходит только на свой аккаунт и хосты хранилища ОМА, в тексты ошибок не попадает;
//! - запросы API не идут по переходам: токен не уходит на чужой хост;
//! - файлы — только https с хостов FILE_HOSTS, без токена, адрес каждого перехода проверяется.
//!   Хранилище отдаёт файл переходом в корзину (BUCKETS: точный хост и начало пути), туда — только
//!   по переходу с хоста ОМА;
//! - старое вложение (у примечания нет file_uuid) отдаёт сам аккаунт по /download/<имя>. Токен
//!   уходит только в этот первый запрос; дальше — только корзина. Переход на свой /404 — файл
//!   удалён, страница входа или HTML вместо файла — отказ, страница файлом не станет;
//! - не чаще 7 запросов в секунду; 408, 429, 5xx и обрывы — до 6 попыток с паузами 2, 4, 6, 8, 10 с,
//!   после них — временный сбой, выгрузка его повторит.
use super::{
    disk,
    egress::{Ask, Broken, Miss, Net, Reply},
    error::{Cancel, Error, Result},
    js,
};
use axum::http::{HeaderName, HeaderValue, Method, header};
use regex::Regex;
use serde_json::Value;
use std::{
    path::Path,
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};
use url::Url;

pub const FILE_HOSTS: [&str; 3] = [".amocrm.ru", ".amocrm.com", ".kommo.com"];
/// Корзины, куда ОМА переводит за телом файла (проверено на живой ОМА): S3 — файлы хранилища,
/// VK Cloud — старые вложения.
pub const BUCKETS: [(&str, &str); 2] = [
    ("amocrm-drive-prod.s3.eu-central-1.amazonaws.com", "/"),
    ("hb.bizmrg.com", "/prod_bucket/"),
];
pub const REQUEST: Duration = Duration::from_secs(120);
const DOWNLOAD: Duration = Duration::from_secs(600);
const ATTEMPTS: u32 = 6;
const REDIRECTS: usize = 5;
const RPS: f64 = 7.;
const SNIPPET: usize = 4096;
// Страница API — до 250 записей. Предел не даёт сломанному ответу занять память сервера.
pub const PAGE_BYTES: usize = 64 * 1024 * 1024;

/// Адрес аккаунта → https://<поддомен>.<домен>. Путь, запрос и якорь отбрасываются.
pub fn account_url(raw: &str) -> Result<String> {
    static SCHEME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^[a-z][a-z0-9+.-]*:").unwrap());
    static HOST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[a-z0-9][a-z0-9-]{0,62}\.(amocrm\.ru|amocrm\.com|kommo\.com)$").unwrap()
    });
    let bad = || {
        Error::BadUrl(
            "Адрес аккаунта ОМА: https://<поддомен>.amocrm.ru, .amocrm.com или .kommo.com".into(),
        )
    };
    let text = raw.trim_matches(crm_core::space);
    let url = if SCHEME.is_match(text) {
        Url::parse(text)
    } else {
        Url::parse(&format!("https://{text}"))
    }
    .map_err(|_| bad())?;
    let host = url.host_str().unwrap_or_default();
    if !plain(&url) || !HOST.is_match(host) {
        return Err(bad());
    }
    Ok(format!("https://{host}"))
}

/// https без порта и учётных данных.
pub fn plain(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
}
fn bucket(url: &Url) -> bool {
    BUCKETS
        .iter()
        .any(|(host, path)| url.host_str() == Some(host) && url.path().starts_with(path))
}
/// Ссылка ведёт в хранилище ОМА; после перехода с хоста ОМА годится и корзина.
pub fn file_url(url: &Url, redirected: bool) -> bool {
    let host = url.host_str().unwrap_or_default();
    plain(url)
        && ((redirected && bucket(url))
            || FILE_HOSTS
                .iter()
                .any(|suffix| host.len() > suffix.len() && host.ends_with(suffix)))
}
fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

/// Токен ОМА: только видимые символы ASCII. Кириллица и пробелы — признак неверной вставки.
pub fn token_text(token: &str) -> bool {
    !token.is_empty() && token.len() <= 4096 && token.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

pub struct AmoClient {
    base: Url,
    origin: String,
    token: String,
    secrets: [String; 2],
    net: Net,
    pub cancel: Cancel,
    next_at: Mutex<f64>,
    timeout: Duration,
}

enum Want<'a> {
    Json,
    /// auth — первый запрос за старым вложением со своего аккаунта; first — ещё не переход.
    File {
        to: &'a Path,
        max: u64,
        auth: bool,
        first: bool,
    },
}
enum Got {
    Json(Value),
    File(u64),
    Moved { location: String, status: u16 },
}

/// Файл: ссылка хранилища или путь своего аккаунта (старое вложение, запрос с токеном).
pub enum FileRef<'a> {
    Storage(&'a str),
    Account(&'a str),
}

impl AmoClient {
    pub fn new(base: &str, token: &str, timeout: Duration, cancel: Cancel) -> Result<Self> {
        let origin = account_url(base)?;
        if !token_text(token) {
            return Err(Error::BadToken);
        }
        Ok(Self {
            base: Url::parse(&origin).map_err(|_| Error::BadUrl(String::new()))?,
            origin,
            secrets: [token.to_owned(), js::encode(token)],
            token: token.to_owned(),
            net: Net::default(),
            cancel,
            next_at: Mutex::default(),
            timeout,
        })
    }
    #[cfg(test)]
    pub fn set_net(&mut self, net: Net) {
        self.net = net;
    }

    fn clean(&self, text: &str) -> String {
        self.secrets
            .iter()
            .fold(text.to_owned(), |text, secret| text.replace(secret, "***"))
    }
    // Любой текст об ошибке проходит очистку: источник может вернуть токен в своём ответе.
    fn wipe(&self, mut error: Error) -> Error {
        if let Error::Source(failure) = &mut error {
            failure.text = self.clean(&failure.text);
        }
        error
    }
    fn refused(&self, text: String, status: Option<u16>) -> Error {
        self.wipe(match status {
            Some(status) => Error::answered(text, status),
            None => Error::source(text),
        })
    }
    fn down(&self, text: String, status: Option<u16>) -> Error {
        self.wipe(Error::transient(text, status))
    }
    fn soft(&self, text: String, status: Option<u16>) -> Error {
        self.wipe(Error::soft(text, status))
    }
    fn denied(&self, status: u16, label: &str) -> Error {
        Error::Auth {
            text: format!("ОМА не принимает токен ({status}) на {}", self.clean(label)),
            status: Some(status),
        }
    }

    // Место в очереди назначается сразу, при вызове: и параллельные вызовы идут не чаще RPS.
    async fn throttle(&self) -> Result<()> {
        let now = self.net.pace.now();
        let at = {
            let mut next = self.next_at.lock().unwrap_or_else(PoisonError::into_inner);
            let at = now.max(*next);
            *next = at + 1000. / RPS;
            at
        };
        if at > now {
            self.net.pace.sleep(at - now, &self.cancel).await?;
        }
        Ok(())
    }

    async fn request(&self, url: &Url, want: Want<'_>, label: &str) -> Result<Got> {
        let (json, auth) = match want {
            Want::Json => (true, true),
            Want::File { auth, .. } => (false, auth),
        };
        let mut last = String::new();
        let mut status = None;
        let mut dropped = None;
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                let pause = f64::from(attempt) * 2000.;
                self.net.pace.sleep(pause, &self.cancel).await?;
            }
            self.throttle().await?;
            let mut headers: Vec<(HeaderName, HeaderValue)> = vec![];
            if auth {
                let mut value = HeaderValue::from_str(&format!("Bearer {}", self.token))
                    .map_err(|_| Error::BadToken)?;
                value.set_sensitive(true);
                headers.push((header::AUTHORIZATION, value));
            }
            headers.push((
                header::ACCEPT,
                HeaderValue::from_static(if json { "application/json" } else { "*/*" }),
            ));
            let ask = Ask {
                url,
                method: Method::GET,
                headers,
                body: String::new(),
                file: !json,
                limit: if json { self.timeout } else { DOWNLOAD },
            };
            let reply = match self.net.send(ask, &self.cancel).await {
                Ok(reply) => reply,
                Err(Miss::Stopped(stop)) => return Err(Error::Stopped(stop)),
                Err(Miss::Proxy(status)) => return Err(Error::Proxy(status)),
                // Имя узла файла проверяется один раз, как lookup в Node: без повторов
                Err(Miss::Unknown) if !json => {
                    let host = url.host_str().unwrap_or_default();
                    return Err(self.down(format!("Не найден адрес {host}"), None));
                }
                Err(Miss::Private) => {
                    let host = url.host_str().unwrap_or_default();
                    return Err(self.refused(
                        format!("Адрес {host} ведёт во внутреннюю сеть, файл не скачивается"),
                        None,
                    ));
                }
                Err(Miss::Unknown) => {
                    (last, status, dropped) = ("нет связи: ENOTFOUND".into(), None, None);
                    continue;
                }
                Err(Miss::Lost(code)) => {
                    (last, status, dropped) = (format!("нет связи: {code}"), None, None);
                    continue;
                }
            };
            if matches!(reply.status, 408 | 429) || reply.status >= 500 {
                last = format!("ответ {}", reply.status);
                (status, dropped) = (Some(reply.status), None);
                continue;
            }
            let handled = match &want {
                Want::Json => self.json(reply, label).await,
                Want::File {
                    to,
                    max,
                    auth,
                    first,
                } => self.file(reply, label, to, *max, *auth, *first).await,
            };
            match handled {
                Ok(got) => return Ok(got),
                Err(Broken::Failed(error)) => return Err(error),
                Err(Broken::Lost(code)) => dropped = Some(code),
            }
        }
        Err(match dropped {
            Some(code) => self.down(format!("ОМА: обрыв ответа на {label} ({code})"), None),
            None => self.down(
                format!("ОМА не отвечает на {label} после {ATTEMPTS} попыток ({last})"),
                status,
            ),
        })
    }

    async fn json(&self, mut reply: Reply, label: &str) -> std::result::Result<Got, Broken> {
        let status = reply.status;
        match status {
            204 => return Ok(Got::Json(Value::Null)),
            401 | 403 => return Err(self.denied(status, label).into()),
            300..=399 => {
                let text =
                    format!("ОМА ответила переходом {status} на {label}, переход не выполнен");
                return Err(self.refused(text, Some(status)).into());
            }
            // У аккаунта с истёкшей подпиской ОМА закрывает API и не даёт выпустить токен.
            // Владельцу — что делать, а не код ответа.
            402 => {
                let text = "Подписка ОМА истекла: неоплаченному аккаунту ОМА не отдаёт данные. Продлите подписку на время переезда \
                            или выгрузите сделки таблицей («Экспорт» в списке сделок ОМА)";
                return Err(self.refused(text.into(), Some(402)).into());
            }
            _ => (),
        }
        if !reply.ok() {
            // Запас на длину токена: обрезанный посреди токена ответ очистка бы не узнала.
            let body = match reply
                .bytes(SNIPPET + self.token.len() * 3, &self.cancel)
                .await
            {
                Ok((body, _)) => body,
                Err(Broken::Failed(error)) => return Err(error.into()),
                Err(Broken::Lost(_)) => vec![],
            };
            let snippet = js::slice(&self.clean(&String::from_utf8_lossy(&body)), 200);
            let more = if snippet.is_empty() {
                String::new()
            } else {
                format!(": {snippet}")
            };
            return Err(self
                .refused(format!("ОМА {status} на {label}{more}"), Some(status))
                .into());
        }
        let (body, whole) = reply.bytes(PAGE_BYTES, &self.cancel).await?;
        if !whole {
            return Err(self
                .refused(format!("Ответ ОМА на {label} больше предела"), Some(status))
                .into());
        }
        let text = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&body);
        if text.is_empty() {
            return Ok(Got::Json(Value::Null));
        }
        js::parse(String::from_utf8_lossy(text).as_bytes())
            .map(Got::Json)
            // страница ошибки прокси с кодом 200: повтор позже может пройти
            .ok_or_else(|| {
                self.down(format!("ОМА прислала не JSON на {label}"), None)
                    .into()
            })
    }

    async fn file(
        &self,
        mut reply: Reply,
        label: &str,
        to: &Path,
        max: u64,
        auth: bool,
        first: bool,
    ) -> std::result::Result<Got, Broken> {
        let status = reply.status;
        if auth && matches!(status, 401 | 403) {
            return Err(self.denied(status, label).into());
        }
        if (300..400).contains(&status) {
            let location = reply.location().ok_or_else(|| {
                self.refused(
                    format!("{label}: переход {status} без адреса"),
                    Some(status),
                )
            })?;
            return Ok(Got::Moved { location, status });
        }
        if !reply.ok() {
            // 403 корзины после перехода: чаще всего истекла подпись ссылки
            if !first && status == 403 {
                return Err(self.soft(format!("{label}: ответ 403"), Some(403)).into());
            }
            return Err(self
                .refused(format!("{label}: ответ {status}"), Some(status))
                .into());
        }
        if auth {
            let kind = reply.header(header::CONTENT_TYPE).unwrap_or_default();
            if kind.trim().is_empty() || kind.to_ascii_lowercase().contains("html") {
                return Err(self
                    .soft("ОМА прислала страницу вместо файла".into(), None)
                    .into());
            }
        }
        disk::save(&mut reply, max, to, label, &self.cancel)
            .await
            .map(Got::File)
    }

    // Путь API → полный адрес: только свой аккаунт и хранилище ОМА (drive_url из ответа аккаунта).
    fn api_url(&self, path: &str, params: &[(&str, Value)]) -> Result<Url> {
        let full = path
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("https://"));
        let url = if full {
            Url::parse(path).ok()
        } else if path.starts_with('/') && !path.starts_with("//") {
            self.base.join(path).ok()
        } else {
            None
        };
        let mut url = url
            .filter(|url| (plain(url) && origin(url) == self.origin) || file_url(url, false))
            .ok_or_else(|| Error::source("Адрес запроса вне аккаунта ОМА"))?;
        if !params.is_empty() {
            let mut query = url.query_pairs_mut();
            for (key, value) in params {
                match value {
                    Value::Null => (),
                    Value::Array(items) => {
                        for item in items {
                            query.append_pair(key, &js::string(item));
                        }
                    }
                    value => {
                        query.append_pair(key, &js::string(value));
                    }
                }
            }
        }
        Ok(url)
    }

    /// GET к API. 204 и пустой ответ — Null.
    pub async fn get(&self, path: &str, params: &[(&str, Value)]) -> Result<Value> {
        let url = self.api_url(path, params)?;
        let label = format!("{}{}", url.host_str().unwrap_or_default(), url.path());
        match self.request(&url, Want::Json, &label).await? {
            Got::Json(value) => Ok(value),
            Got::File(_) | Got::Moved { .. } => Ok(Value::Null),
        }
    }

    /// Страницы списка: пока источник обещает следующую и страница не пуста.
    pub fn pages<'a>(
        &'a self,
        path: &'a str,
        key: &'a str,
        params: Vec<(&'a str, Value)>,
        limit: u32,
    ) -> Pages<'a> {
        Pages {
            client: self,
            path,
            key,
            params,
            limit,
            page: 1,
            done: false,
        }
    }

    /// Файл в to, не больше max байт. → число байт.
    pub async fn download(&self, from: FileRef<'_>, max: u64, to: &Path) -> Result<u64> {
        let legacy = matches!(from, FileRef::Account(_));
        let mut current = match from {
            FileRef::Storage(raw) => Url::parse(raw)
                .ok()
                .filter(|url| file_url(url, false))
                .ok_or_else(|| Error::source("Файл не из хранилища ОМА"))?,
            FileRef::Account(path) => Some(path)
                .filter(|p| p.starts_with('/') && !p.starts_with("//"))
                .and_then(|p| self.base.join(p).ok())
                .filter(|url| origin(url) == self.origin)
                .ok_or_else(|| Error::source("Файл с токеном — только со своего аккаунта ОМА"))?,
        };
        // в корзину пускает только переход с хоста ОМА; с самой корзины — только снова к ОМА
        let mut from_amo = false;
        for hop in 0..=REDIRECTS {
            if !file_url(&current, from_amo) {
                // в текст — только хост: в адресе бывает подпись ссылки
                let host = host_port(&current);
                return Err(self.soft(
                    format!("ОМА перевела за файлом на {host}, туда переезд не ходит"),
                    None,
                ));
            }
            let label = format!("файл с {}", host_port(&current));
            let auth = legacy && hop == 0;
            let want = Want::File {
                to,
                max,
                auth,
                first: hop == 0,
            };
            let (location, status) = match self.request(&current, want, &label).await? {
                Got::Moved { location, status } => (location, status),
                Got::File(size) => return Ok(size),
                Got::Json(_) => return Ok(0),
            };
            from_amo = file_url(&current, false);
            let next = current.join(&location).map_err(|_| {
                self.refused(format!("{label}: переход на неверный адрес"), Some(status))
            })?;
            // свой аккаунт переводит в корзину или на свой /404 (файла нет); остальное — страница
            if auth && !bucket(&next) {
                let own = origin(&next) == self.origin;
                if own && matches!(next.path(), "/404" | "/404/") {
                    return Err(self.refused(format!("{label}: ответ 404"), Some(404)));
                }
                let path = if own {
                    js::slice(next.path(), 40)
                } else {
                    String::new()
                };
                return Err(self.soft(
                    format!("ОМА перевела за файлом на {}{path}", host_port(&next)),
                    None,
                ));
            }
            current = next;
        }
        Err(Error::source(format!(
            "Слишком много переходов при скачивании файла (больше {REDIRECTS})"
        )))
    }
}

// url.host в JavaScript: узел с портом, если он не по умолчанию.
fn host_port(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

pub struct Pages<'a> {
    client: &'a AmoClient,
    path: &'a str,
    key: &'a str,
    params: Vec<(&'a str, Value)>,
    limit: u32,
    page: u32,
    done: bool,
}
impl Pages<'_> {
    pub async fn next(&mut self) -> Result<Option<Vec<Value>>> {
        if self.done {
            return Ok(None);
        }
        let mut params = self.params.clone();
        params.push(("page", self.page.into()));
        params.push(("limit", self.limit.into()));
        let mut data = self.client.get(self.path, &params).await?;
        if !js::truthy(&data) {
            self.done = true;
            return Ok(None);
        }
        let more = js::truthy(&data["_links"]["next"]);
        let items = match data
            .get_mut("_embedded")
            .and_then(|e| e.get_mut(self.key))
            .map(Value::take)
        {
            None | Some(Value::Null) => vec![],
            Some(Value::Array(items)) => items,
            Some(_) => {
                return Err(Error::source(format!(
                    "ОМА прислала неполный ответ на {}",
                    self.path
                )));
            }
        };
        self.page += 1;
        self.done = !more || items.is_empty();
        Ok(Some(items))
    }
    pub async fn all(mut self) -> Result<Vec<Value>> {
        let mut out = vec![];
        while let Some(items) = self.next().await? {
            out.extend(items);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_like_node() {
        use crate::node_answers::of;
        for (args, expected) in of("normalizeAccountUrl") {
            match account_url(args[0].as_str().unwrap_or("")) {
                Ok(url) => assert_eq!(url, expected, "{args:?}"),
                Err(e) => assert_eq!(e.to_string(), expected["error"], "{args:?}"),
            }
        }
        for (args, expected) in of("isAllowedFileUrl") {
            let redirected = args.get(1).is_some_and(|o| o["afterRedirect"] == true);
            let url = args[0].as_str().and_then(|s| Url::parse(s).ok());
            assert_eq!(
                url.is_some_and(|url| file_url(&url, redirected)),
                expected,
                "{args:?}"
            );
        }
        for (args, expected) in of("isTokenText") {
            assert_eq!(
                token_text(args[0].as_str().unwrap_or("")),
                expected,
                "{args:?}"
            );
        }
    }

    #[test]
    fn account_addresses() {
        for (raw, want) in [
            ("demo.amocrm.ru", "https://demo.amocrm.ru"),
            ("https://Demo.amoCRM.com/", "https://demo.amocrm.com"),
            (
                " https://a-1.kommo.com/leads/list/?x=1#y ",
                "https://a-1.kommo.com",
            ),
        ] {
            assert_eq!(account_url(raw).unwrap(), want);
        }
        for raw in [
            "",
            "http://demo.amocrm.ru",
            "https://amocrm.ru",
            "https://a.b.amocrm.ru",
            "https://demo.amocrm.ru.evil.test",
            "https://demo.amocrm.ru:8443",
            "https://user@demo.amocrm.ru",
            "https://-demo.amocrm.ru",
            "https://127.0.0.1",
            "https://evil.test/demo.amocrm.ru",
            "demo.amocrm.ru:443",
            "ftp://demo.amocrm.ru",
        ] {
            assert!(matches!(account_url(raw), Err(Error::BadUrl(_))), "{raw}");
        }
    }

    #[test]
    fn file_hosts() {
        let ok = |raw: &str, redirected| file_url(&Url::parse(raw).unwrap(), redirected);
        assert!(ok("https://drive-b.amocrm.ru/download/x", false));
        assert!(!ok("https://amocrm.ru/x", false));
        assert!(!ok("https://evilamocrm.ru/x", false));
        assert!(!ok("http://drive-b.amocrm.ru/x", false));
        assert!(!ok("https://drive-b.amocrm.ru:8443/x", false));
        assert!(!ok("https://u@drive-b.amocrm.ru/x", false));
        assert!(!ok("https://hb.bizmrg.com/prod_bucket/x", false));
        assert!(ok("https://hb.bizmrg.com/prod_bucket/x", true));
        assert!(!ok("https://hb.bizmrg.com/prod_bucket/../other/x", true));
        assert!(!ok("https://x.hb.bizmrg.com/prod_bucket/x", true));
    }

    #[test]
    fn api_requests_stay_with_the_account() {
        let client =
            AmoClient::new("demo.amocrm.ru", "secret", REQUEST, Cancel::default()).unwrap();
        for path in [
            "//evil.test/x",
            "/\\evil.test/x",
            "https://evil.test/x",
            "http://demo.amocrm.ru/x",
            "https://user@demo.amocrm.ru/x",
            "api/v4/leads",
            "",
        ] {
            assert!(client.api_url(path, &[]).is_err(), "{path}");
        }
        let url = client
            .api_url(
                "/api/v4/leads",
                &[
                    ("filter[id][]", serde_json::json!([1, 2])),
                    ("no", Value::Null),
                    ("with", "a b".into()),
                ],
            )
            .unwrap();
        assert_eq!(
            url.as_str(),
            "https://demo.amocrm.ru/api/v4/leads?filter%5Bid%5D%5B%5D=1&filter%5Bid%5D%5B%5D=2&with=a+b"
        );
        assert!(
            client
                .api_url("https://drive-b.amocrm.ru/v1.0/files/x", &[])
                .is_ok()
        );
    }

    #[test]
    fn token_is_checked_before_any_request() {
        for token in ["", "два слова", "a b", "a\nb"] {
            let made = AmoClient::new("demo.amocrm.ru", token, REQUEST, Cancel::default());
            assert_eq!(made.err(), Some(Error::BadToken), "{token:?}");
        }
    }

    // --- запросы к источнику на петле ---

    use super::super::egress::fake::{Answer, Source};
    use super::super::error::Failure;
    use serde_json::json;
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

    const TOKEN: &str = "secret-token-abc123";
    const HOME: &str = "https://agency.amocrm.ru";
    const DRIVE: &str = "https://drive-b.amocrm.ru/x";
    const S3: &str =
        "https://amocrm-drive-prod.s3.eu-central-1.amazonaws.com/x?X-Amz-Signature=abc";
    const BIZ: &str = "https://hb.bizmrg.com/prod_bucket/32674066/1yPs_a.png?AWSAccessKeyId=k&Expires=1&Signature=s";

    struct Try {
        source: Source,
        client: AmoClient,
        dir: PathBuf,
    }
    impl Try {
        async fn new(answers: impl IntoIterator<Item = Answer>) -> Self {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("today-crm-amo-{}-{n}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            let source = Source::new(answers).await;
            let mut client = AmoClient::new(HOME, TOKEN, REQUEST, Cancel::default()).unwrap();
            client.net = source.net(&["inner.amocrm.ru"]);
            Self {
                source,
                client,
                dir,
            }
        }
        fn to(&self) -> PathBuf {
            self.dir.join("f.tmp")
        }
        async fn get(&self, path: &str) -> Result<Value> {
            self.client.get(path, &[]).await
        }
        async fn file(&self, url: &str) -> Result<u64> {
            self.load(FileRef::Storage(url), 100).await
        }
        async fn old_file(&self, path: &str) -> Result<u64> {
            self.load(FileRef::Account(path), 100).await
        }
        // Токен не попадает ни в одну ошибку, а от неудачи не остаётся файла.
        async fn load(&self, from: FileRef<'_>, max: u64) -> Result<u64> {
            let got = self.client.download(from, max, &self.to()).await;
            match &got {
                Ok(size) => assert_eq!(fs::metadata(self.to()).unwrap().len(), *size),
                Err(error) => {
                    assert!(!format!("{error:?}").contains(TOKEN), "{error:?}");
                    assert!(!self.to().exists());
                }
            }
            got
        }
        fn pauses(&self) -> Vec<f64> {
            let all = self.client.net.pace.skipped();
            all.into_iter().filter(|ms| *ms >= 2000.).collect()
        }
        fn urls(&self) -> Vec<String> {
            self.source.seen().into_iter().map(|s| s.url).collect()
        }
        // Кому ушёл токен: по одному значению на запрос. Заодно видно, что источник только читают.
        fn signed(&self) -> Vec<bool> {
            let bearer = format!("Bearer {TOKEN}");
            let seen = self.source.seen();
            assert!(seen.iter().all(|s| s.method == "GET" && s.body.is_empty()));
            seen.iter()
                .map(|s| {
                    s.auth
                        .as_deref()
                        .inspect(|a| assert_eq!(*a, bearer))
                        .is_some()
                })
                .collect()
        }
    }
    impl Drop for Try {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
    fn text(status: u16, body: &str) -> Answer {
        Answer::new(status, body)
    }
    fn six(make: impl Fn() -> Answer) -> Vec<Answer> {
        (0..6).map(|_| make()).collect()
    }
    fn broken() -> Answer {
        Answer::new(200, "{\"a\":").promising(100)
    }
    #[track_caller]
    fn failure<T: std::fmt::Debug>(got: Result<T>) -> Failure {
        match got {
            Err(Error::Source(failure)) => {
                assert!(!failure.text.contains(TOKEN), "{}", failure.text);
                failure
            }
            other => panic!("{other:?}"),
        }
    }
    #[track_caller]
    fn refused_token<T: std::fmt::Debug>(got: Result<T>, want: u16) {
        match got {
            Err(Error::Auth { text, status }) => {
                assert_eq!(status, Some(want));
                assert!(!text.contains(TOKEN), "{text}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn api_request_and_empty_answer() {
        let t = Try::new([Answer::json(&json!({"id": 1})), text(204, "")]).await;
        let with = [("with", "task_types,drive_url".into())];
        assert_eq!(
            t.client.get("/api/v4/account", &with).await.unwrap()["id"],
            1
        );
        let ids = [("filter[id][]", json!([1, 2])), ("page", 1.into())];
        assert_eq!(
            t.client.get("/api/v4/contacts", &ids).await,
            Ok(Value::Null)
        );
        assert_eq!(
            t.urls(),
            [
                format!("{HOME}/api/v4/account?with=task_types%2Cdrive_url"),
                format!(
                    "{HOME}/api/v4/contacts?filter%5Bid%5D%5B%5D=1&filter%5Bid%5D%5B%5D=2&page=1"
                ),
            ]
        );
        assert_eq!(t.signed(), [true, true]);
        // Сведения о файле API читает на узле хранилища.
        let t = Try::new([Answer::json(&json!({"b": 2}))]).await;
        let info = "https://drive-b.amocrm.ru/v1.0/files/uuid-1";
        assert_eq!(t.get(info).await.unwrap()["b"], 2);
        assert_eq!(t.urls(), [info]);
    }

    #[tokio::test]
    async fn busy_source_is_asked_again() {
        let ready = || Answer::json(&json!({"a": 1}));
        let t = Try::new([text(429, "{}"), text(429, "{}"), ready()]).await;
        assert_eq!(t.get("/api/v4/leads").await.unwrap()["a"], 1);
        assert_eq!(t.pauses(), [2000., 4000.]);
        let t = Try::new([broken(), ready()]).await;
        assert_eq!(t.get("/api/v4/leads").await.unwrap()["a"], 1);
        assert_eq!(t.pauses(), [2000.]);
    }

    #[tokio::test]
    async fn six_failures_are_a_transient_error() {
        let long = format!("oops {TOKEN} {}", "x".repeat(5000));
        let cases = [
            (six(|| text(500, &long)), Some(500), "ответ 500"),
            (six(|| text(408, "{}")), Some(408), "ответ 408"),
            (six(broken), None, "обрыв ответа"),
            // Соединение закрыто без ответа.
            (vec![], None, "нет связи"),
        ];
        for (answers, status, part) in cases {
            let t = Try::new(answers).await;
            let error = failure(t.get("/api/v4/leads").await);
            assert!(error.transient && error.status == status, "{error:?}");
            assert!(error.text.contains(part), "{error:?}");
            assert!(error.text.chars().count() < 400);
            assert_eq!(t.urls().len(), 6);
            assert_eq!(t.pauses(), [2000., 4000., 6000., 8000., 10000.]);
        }
    }

    #[tokio::test]
    async fn refusals_are_final() {
        for status in [401, 403] {
            let t = Try::new([text(status, &format!("bad token {TOKEN}"))]).await;
            refused_token(t.get("/api/v4/account").await, status);
            assert_eq!((t.urls().len(), t.pauses().len()), (1, 0));
        }
        for (answer, status, part) in [
            (
                text(400, &format!("{{\"title\":\"Bad {TOKEN}\"}}")),
                400,
                "Bad ***",
            ),
            (
                text(402, "{}"),
                402,
                "Подписка ОМА истекла: неоплаченному аккаунту ОМА не отдаёт данные",
            ),
            // Переход не выполняется: токен ушёл бы на чужой узел.
            (
                Answer::to("https://evil.test/steal"),
                302,
                "переход не выполнен",
            ),
        ] {
            let t = Try::new([answer]).await;
            let error = failure(t.get("/api/v4/leads").await);
            assert_eq!((error.status, error.transient), (Some(status), false));
            assert!(error.text.contains(part), "{error:?}");
            assert_eq!(t.urls().len(), 1);
        }
        // Страница прокси с кодом 200: позже источник может ответить как надо.
        let t = Try::new([text(200, "<html>502 от прокси</html>")]).await;
        let error = failure(t.get("/api/v4/leads").await);
        assert!(
            error.transient && error.text.contains("не JSON"),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn foreign_address_is_not_asked() {
        let t = Try::new([]).await;
        for path in [
            "//evil.test/x",
            "https://evil.test/api",
            "@evil.test/x",
            "https://a.amocrm.ru.evil.test/x",
            S3,
        ] {
            failure(t.get(path).await);
        }
        for url in [
            "https://files.evil.test/x",
            "http://drive-b.amocrm.ru/x",
            "https://10.0.0.5/x",
            // Корзина — только переходом с узла ОМА.
            S3,
            BIZ,
        ] {
            failure(t.file(url).await);
        }
        for path in [
            "https://drive-b.amocrm.ru/download/a.png",
            "https://other.amocrm.ru/download/a",
            "//evil.test/x",
            "download/a",
        ] {
            failure(t.old_file(path).await);
        }
        assert!(
            failure(t.file("https://inner.amocrm.ru/x").await)
                .text
                .contains("внутреннюю сеть")
        );
        assert_eq!(t.urls(), [""; 0]);
    }

    #[tokio::test]
    async fn pages_follow_the_next_link() {
        let first = json!({"_embedded": {"leads": [{"id": 1}, {"id": 2}]}, "_links": {"next": {"href": "x"}}});
        let last = json!({"_embedded": {"leads": [{"id": 3}]}, "_links": {}});
        let t = Try::new([Answer::json(&first), Answer::json(&last)]).await;
        let params = vec![("filter[pipeline_id]", 7.into())];
        let pages = t.client.pages("/api/v4/leads", "leads", params, 250);
        assert_eq!(
            Value::from(pages.all().await.unwrap()),
            json!([{"id": 1}, {"id": 2}, {"id": 3}])
        );
        let page = |n| format!("{HOME}/api/v4/leads?filter%5Bpipeline_id%5D=7&page={n}&limit=250");
        assert_eq!(t.urls(), [page(1), page(2)]);
        let t = Try::new([text(204, "")]).await;
        let pages = t.client.pages("/api/v4/events", "events", vec![], 100);
        assert_eq!(pages.all().await, Ok(vec![]));
        assert!(t.urls()[0].ends_with("limit=100"));
    }

    #[tokio::test]
    async fn seven_requests_a_second() {
        let t = Try::new((0..20).map(|_| Answer::json(&json!({})))).await;
        for _ in 0..20 {
            t.get("/api/v4/leads").await.unwrap();
        }
        let total: f64 = t.client.net.pace.skipped().iter().sum();
        assert!((total - 19000. / RPS).abs() < 1., "{total}");
        // Места в очереди раздаются при вызове: параллельные запросы тоже идут не чаще.
        let t = Try::new((0..20).map(|_| Answer::json(&json!({})))).await;
        let asked = (0..20).map(|_| t.get("/api/v4/leads"));
        for got in futures_util::future::join_all(asked).await {
            got.unwrap();
        }
        let slots = *t.client.next_at.lock().unwrap();
        assert!(slots >= 20. * 1000. / RPS - 1., "{slots}");
    }

    #[tokio::test]
    async fn storage_file_goes_without_the_token() {
        for (hops, last) in [
            (vec![], DRIVE),
            (
                vec!["https://drive-c.amocrm.ru/y"],
                "https://drive-c.amocrm.ru/y",
            ),
            (vec!["/z"], "https://drive-b.amocrm.ru/z"),
            (vec![S3], S3),
            (
                vec![S3, "https://drive-a.amocrm.ru/z"],
                "https://drive-a.amocrm.ru/z",
            ),
        ] {
            let mut answers: Vec<_> = hops.iter().map(|at| Answer::to(at)).collect();
            answers.push(Answer::new(200, [7; 10]));
            let t = Try::new(answers).await;
            assert_eq!(t.file(DRIVE).await, Ok(10));
            assert_eq!(t.urls().last().unwrap(), last);
            assert_eq!(t.signed(), vec![false; hops.len() + 1]);
        }
        // Файл своего аккаунта по полной ссылке — тоже без токена.
        let t = Try::new([Answer::new(200, [7; 1])]).await;
        t.file(&format!("{HOME}/download/a.png")).await.unwrap();
        assert_eq!(t.signed(), [false]);
    }

    #[tokio::test]
    async fn file_does_not_leave_the_storage() {
        let far = "https://files.cdn.test/b/x?Signature=SECRET";
        for (hops, asked) in [
            (vec![far], 1),
            (vec!["https://evil.s3.eu-central-1.amazonaws.com/x"], 1),
            (vec!["https://inner.amocrm.ru/y"], 1),
            // Из корзины — только обратно к ОМА.
            (vec![S3, S3], 2),
            (vec![S3, "/other"], 2),
        ] {
            let answers = hops.iter().map(|at| Answer::to(at));
            let t = Try::new(answers.chain([Answer::new(200, [7; 1])])).await;
            let error = failure(t.file(DRIVE).await);
            assert!(!error.transient, "{error:?}");
            assert_eq!(t.urls().len(), asked, "{hops:?}");
            if hops[0] == far {
                // В тексте только узел: в адресе лежит подпись ссылки.
                assert!(error.soft && error.text.contains("files.cdn.test"));
                assert!(!error.text.contains("SECRET") && !error.text.contains("Signature"));
            }
        }
        let t = Try::new((0..20).map(|_| Answer::to("/again"))).await;
        failure(t.file(DRIVE).await);
        assert_eq!(t.urls().len(), REDIRECTS + 1);
    }

    #[tokio::test]
    async fn storage_refusal_is_not_about_the_token() {
        for status in [404, 403] {
            let t = Try::new([text(status, "nope")]).await;
            let error = failure(t.file(DRIVE).await);
            assert_eq!(
                (error.status, error.soft, error.transient),
                (Some(status), false, false)
            );
        }
    }

    // Повтор пишет файл с начала: от прерванной попытки в нём ничего не остаётся.
    #[tokio::test]
    async fn broken_file_is_loaded_again() {
        for first in [text(503, "busy"), Answer::new(200, "abc").promising(100)] {
            let t = Try::new([first, Answer::new(200, [7; 4])]).await;
            assert_eq!(t.file(DRIVE).await, Ok(4));
            assert_eq!(fs::read(t.to()).unwrap(), [7; 4]);
            assert_eq!(t.pauses(), [2000.]);
        }
        let t = Try::new(six(broken)).await;
        assert!(failure(t.file(DRIVE).await).transient);
        assert_eq!(t.urls().len(), 6);
    }

    #[tokio::test]
    async fn file_limit_is_final() {
        for answer in [
            Answer::new(200, [7; 101]),
            Answer::endless(),
            // Обещанной длины хватает: тело не читается.
            Answer::new(200, [7; 10]).promising(999_999),
        ] {
            let endless = answer.is_endless();
            let t = Try::new([answer, Answer::new(200, [7; 1])]).await;
            let error = failure(t.file(DRIVE).await);
            assert!(error.too_big && !error.transient, "{error:?}");
            assert!(error.text.contains("больше предела"));
            assert_eq!(t.urls().len(), 1);
            if endless {
                while t.source.cut() == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        }
    }

    // Источник досылает вторую половину, только когда первая уже на диске: в памяти файл не копится.
    #[tokio::test]
    async fn big_file_is_written_as_it_comes() {
        const HALF: usize = 4 * 1024 * 1024;
        let answers: [Answer; 0] = [];
        let mut t = Try::new(answers).await;
        let at = t.to();
        let half = move || fs::metadata(&at).is_ok_and(|m| m.len() as usize >= HALF - 256 * 1024);
        t.source = Source::new([Answer::new(200, vec![1; HALF]).then(half, vec![2; HALF])]).await;
        t.client.net = t.source.net(&[]);
        let size = 2 * HALF as u64;
        assert_eq!(t.load(FileRef::Storage(DRIVE), size).await, Ok(size));
        let mode = fs::metadata(t.to()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[tokio::test]
    async fn disk_error_is_not_repeated() {
        let t = Try::new([Answer::new(200, [7; 4]), Answer::new(200, [7; 4])]).await;
        let to = t.dir.join("нет-такой-папки/f.tmp");
        match t.client.download(FileRef::Storage(DRIVE), 100, &to).await {
            Err(Error::Disk { code, .. }) => assert_eq!(code, "ENOENT"),
            other => panic!("{other:?}"),
        }
        assert_eq!(t.urls().len(), 1);
    }

    #[tokio::test]
    async fn cancelled_file_is_removed() {
        let t = Try::new([Answer::endless()]).await;
        let stop = async {
            while fs::metadata(t.to()).map_or(0, |m| m.len()) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            t.client.cancel.cancel();
        };
        let (got, ()) = tokio::join!(t.load(FileRef::Storage(DRIVE), u64::MAX), stop);
        assert_eq!(
            got,
            Err(Error::Stopped(super::super::error::Stop::Cancelled))
        );
    }

    // У старых вложений нет file_uuid: файл отдаёт сам аккаунт по токену, переходом в корзину.
    #[tokio::test]
    async fn old_file_shows_the_token_only_to_the_account() {
        let t = Try::new([Answer::to(BIZ), Answer::new(200, [7; 6])]).await;
        assert_eq!(t.old_file("/download/1yPs_a.png").await, Ok(6));
        assert_eq!(
            t.urls(),
            [format!("{HOME}/download/1yPs_a.png"), BIZ.into()]
        );
        assert_eq!(t.signed(), [true, false]);
        // Корзина вернула на свой аккаунт — туда уже без токена.
        let back = format!("{HOME}/download/other.png");
        let t = Try::new([Answer::to(BIZ), Answer::to(&back), Answer::new(200, [7; 2])]).await;
        assert_eq!(t.old_file("/download/a.png").await, Ok(2));
        assert_eq!(t.signed(), [true, false, false]);
        // Аккаунт может отдать файл и сам.
        let image = Answer::new(200, [7; 3]).with("content-type", "image/png");
        let t = Try::new([image]).await;
        assert_eq!(t.old_file("/download/a.png").await, Ok(3));
    }

    #[tokio::test]
    async fn old_file_refusals() {
        for status in [401, 403] {
            let t = Try::new([text(status, "no")]).await;
            refused_token(t.old_file("/download/a.png").await, status);
        }
        // Живая ОМА за удалённым вложением переводит на свой /404, а оттуда на вход.
        for gone in ["/404", "/404/"] {
            let t = Try::new([Answer::to(&format!("{HOME}{gone}")), text(200, "<html>")]).await;
            let error = failure(t.old_file("/download/gone.png").await);
            assert_eq!(
                (error.status, error.soft, error.transient),
                (Some(404), false, false)
            );
            assert_eq!(t.urls().len(), 1);
        }
        // Страница вместо файла и чужой узел — отказ, который спросят снова в следующий проход.
        let page = |kind| text(200, "<html>вход</html>").with("content-type", kind);
        for (answers, part, asked) in [
            (
                vec![Answer::to(&format!("{HOME}/dashboard/"))],
                "agency.amocrm.ru/dashboard",
                1,
            ),
            (vec![Answer::to(DRIVE)], "drive-b.amocrm.ru", 1),
            (vec![page("text/html; charset=utf-8")], "страницу", 1),
            (vec![page("application/xhtml+xml")], "страницу", 1),
            (vec![text(200, "<html/>")], "страницу", 1),
            (
                vec![Answer::to(BIZ), Answer::to("https://hb.bizmrg.com/other/x")],
                "hb.bizmrg.com",
                2,
            ),
        ] {
            let t = Try::new(answers).await;
            let error = failure(t.old_file("/download/a.png").await);
            assert!(error.soft && !error.transient, "{error:?}");
            assert!(error.text.contains(part), "{error:?}");
            assert_eq!(t.urls().len(), asked);
        }
        // Истекла подпись ссылки корзины.
        let t = Try::new([Answer::to(BIZ), text(403, "expired")]).await;
        let error = failure(t.old_file("/download/a.png").await);
        assert_eq!(
            (error.status, error.soft, error.transient),
            (Some(403), true, false)
        );
    }
}
