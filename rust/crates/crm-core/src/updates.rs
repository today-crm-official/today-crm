//! «Обновления» (схема — docs/UPDATES.md).
//! CRM узнаёт о новой версии из ленты выпусков и кладёт заявку в общую папку
//! обновлятора (TODAY_CRM_UPDATER_DIR); ставит версию отдельный контейнер.
//! Здесь — то, что не ходит в сеть: разбор выпуска, память о последней проверке,
//! заявка, красная цифра. Запрос к ленте делает входной сервер (crm-server/src/updates.rs).
use crate::{
    access::{Policy, catalog::SETTINGS_MAINTENANCE},
    records::values::js,
};
use rusqlite::{Connection, OptionalExtension, Result};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

/// Лента открытого репозитория; своя сборка задаёт свою или off.
pub const DEFAULT_FEED: &str =
    "https://api.github.com/repos/today-crm-official/today-crm/releases/latest";
/// Проверка не чаще раза в 6 часов, если её не просят явно.
pub const CACHE_MS: i64 = 6 * 60 * 60 * 1000;
const NOTES_MAX: usize = 8000;

#[derive(Default)]
struct Cache {
    at: i64,
    latest: Option<Value>,
    error: String,
}
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

fn setting(name: &str) -> Option<String> {
    std::env::var(format!("TODAY_CRM_{name}")).ok()
}

/// Номер установленной версии — из package.json приложения, как у Node.
/// Входной сервер запускается из корня приложения.
fn package_version() -> &'static str {
    static VERSION: LazyLock<String> = LazyLock::new(|| {
        std::fs::read_to_string("package.json")
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v["version"].as_str().map(str::to_owned))
            .unwrap_or_default()
    });
    &VERSION
}

pub fn current() -> Value {
    json!({"version": package_version(), "commit": setting("COMMIT").unwrap_or_default()})
}

// String(v ?? '') из JavaScript.
fn string(v: &Value) -> String {
    if v.is_null() { String::new() } else { js(v) }
}

/// «v1.2.3» и «1.2.3» → [1, 2, 3]; всё прочее (в том числе «1.2.3-beta») — None.
pub fn parse_version(value: &str) -> Option<[u32; 3]> {
    let s = value.trim_matches(crate::space);
    let s = s.strip_prefix('v').unwrap_or(s);
    let parts = s.split('.').collect::<Vec<_>>();
    let [a, b, c] = parts.as_slice() else {
        return None;
    };
    let number = |p: &str| {
        (!p.is_empty() && p.len() <= 4 && p.bytes().all(|b| b.is_ascii_digit()))
            .then(|| p.parse().ok())
            .flatten()
    };
    Some([number(a)?, number(b)?, number(c)?])
}

/// a новее b?
pub fn is_newer(a: &str, b: &str) -> bool {
    matches!((parse_version(a), parse_version(b)), (Some(x), Some(y)) if x > y)
}

fn truthy(v: &Value) -> bool {
    crate::comms::bridge::truthy(v)
}

/// Выпуск GitHub → то, что показываем; ссылка — только на github.com.
pub fn normalize(raw: &Value) -> Option<Value> {
    let tag = string(&raw["tag_name"]);
    let version = tag.strip_prefix('v').unwrap_or(&tag).to_owned();
    if parse_version(&version).is_none() || truthy(&raw["draft"]) || truthy(&raw["prerelease"]) {
        return None;
    }
    let name = crate::query::truncate(&string(&raw["name"]), 200);
    let notes = string(&raw["body"]).replace("\r\n", "\n");
    let url = string(&raw["html_url"]);
    Some(json!({
        "version": version,
        "name": if name.is_empty() { version.clone() } else { name },
        "notes": crate::query::truncate(notes.trim_matches(crate::space), NOTES_MAX),
        "published_at": if truthy(&raw["published_at"]) { raw["published_at"].clone() } else { Value::Null },
        "url": if url.starts_with("https://github.com/") { url } else { String::new() },
    }))
}

fn feed_setting() -> String {
    let value = setting("UPDATE_FEED").unwrap_or_else(|| DEFAULT_FEED.into());
    value.trim_matches(crate::space).to_owned()
}

/// Адрес ленты; пусто — проверка выключена.
pub fn feed_url() -> String {
    let value = feed_setting();
    if value == "off" || value == "cloud" {
        String::new()
    } else {
        value
    }
}

/// Проверка ещё свежая: повторять запрос к ленте не нужно.
pub fn fresh() -> bool {
    let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.at != 0 && now_ms() - cache.at < CACHE_MS
}

/// Итог проверки: выпуск из ленты (ещё не разобранный) или текст ошибки.
/// При ошибке прежний известный выпуск остаётся.
pub fn store(result: std::result::Result<Value, String>) {
    let parsed = result.and_then(|raw| {
        normalize(&raw).ok_or_else(|| "В ленте нет выпуска с номером версии".to_owned())
    });
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.at = now_ms();
    match parsed {
        Ok(latest) => {
            cache.latest = Some(latest);
            cache.error.clear();
        }
        Err(error) => {
            cache.error = if error.is_empty() {
                "Не удалось проверить обновления".into()
            } else {
                error
            }
        }
    }
}

/// Сброс памяти о проверке (тесты).
pub fn reset() {
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Cache::default();
}

fn check_view() -> Value {
    if feed_url().is_empty() {
        return json!({"feed": false, "latest": null, "error": "", "checked_at": null});
    }
    let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    json!({
        "feed": true,
        "latest": cache.latest,
        "error": cache.error,
        "checked_at": (cache.at != 0).then(|| iso(cache.at)),
    })
}

/// Ответ раздела «Обновления»: установленная версия, лента, обновлятор.
pub fn view() -> Value {
    let current = current();
    let mut out = json!({"current": current});
    let check = check_view();
    for (k, v) in check.as_object().into_iter().flatten() {
        out[k] = v.clone();
    }
    let available = check["latest"]["version"]
        .as_str()
        .is_some_and(|v| is_newer(v, current["version"].as_str().unwrap_or_default()));
    out["available"] = available.into();
    // облако: версию меняет сервис, проверять и ставить компании нечего
    out["managed"] = (feed_setting() == "cloud").into();
    out["updater"] = updater_state();
    out
}

/// Выпуск новее установленного, уже известный без похода в сеть.
pub fn known() -> Option<Value> {
    let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .latest
        .clone()
        .filter(|l| is_newer(l["version"].as_str().unwrap_or_default(), package_version()))
}

fn updater_dir() -> Option<PathBuf> {
    let dir = setting("UPDATER_DIR").unwrap_or_default();
    let dir = dir.trim_matches(crate::space);
    (!dir.is_empty()).then(|| PathBuf::from(dir))
}

fn read_json(path: &Path) -> Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}

/// Состояние обновлятора: пульс не старше минуты — запущен.
pub fn updater_state() -> Value {
    let Some(dir) = updater_dir() else {
        return json!({"enabled": false});
    };
    let status = read_json(&dir.join("status.json"));
    let pending = dir.join("request.json").exists() || dir.join("request.processing").exists();
    let beat = read_json(&dir.join("heartbeat.json"));
    let alive = truthy(&beat["at"])
        && beat["at"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .is_some_and(|at| now_ms() - at.timestamp_millis() < 60_000);
    json!({"enabled": true, "alive": alive, "pending": pending, "status": status})
}

/// Заявка на обновление: только на версию из ленты, новее установленной, одна за раз.
/// Ошибка — статус и текст ответа.
pub fn request(version: &Value, user: &str) -> std::result::Result<Value, (u16, &'static str)> {
    let Some(dir) = updater_dir() else {
        return Err((400, "Обновление из CRM на этом сервере выключено"));
    };
    let wanted = string(version);
    let wanted = wanted.strip_prefix('v').unwrap_or(&wanted);
    let Some(latest) = known().filter(|l| l["version"] == wanted) else {
        return Err((
            409,
            "Этой версии нет среди доступных обновлений. Проверьте обновления ещё раз",
        ));
    };
    let state = updater_state();
    if state["pending"] == true || state["status"]["state"] == "running" {
        return Err((409, "Обновление уже идёт"));
    }
    if state["alive"] != true {
        return Err((
            503,
            "Обновлятор не запущен. Проверьте на сервере сервис updater",
        ));
    }
    let id = crate::auth::manage::random::<8>()
        .map(|b| crate::auth::manage::hex(&b))
        .map_err(|_| (500, "Ошибка сервера"))?;
    let request = json!({
        "id": id,
        "version": latest["version"],
        "from_version": package_version(),
        "requested_by": user,
        "at": iso(now_ms()),
    });
    let tmp = dir.join(format!(".request-{id}.json"));
    let written = std::fs::write(&tmp, request.to_string())
        .and_then(|()| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644))
        })
        .and_then(|()| std::fs::rename(&tmp, dir.join("request.json")));
    if written.is_err() {
        return Err((500, "Ошибка сервера"));
    }
    Ok(request)
}

/// Новая версия для меню. available — пока её не установили: значок у «Настроек».
/// due — пока сотрудник не открыл раздел с этой версией: настройки сами открываются на нём.
/// Тем, кому раздел закрыт, — всегда {due:false}.
pub fn badge(db: &Connection, p: &Policy<'_>) -> Result<Value> {
    let Some(latest) = known().filter(|_| p.can(SETTINGS_MAINTENANCE)) else {
        return Ok(json!({"due": false}));
    };
    let seen = db
        .query_row(
            "SELECT update_seen_version v FROM users WHERE id=?",
            [p.me()],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let version = latest["version"].as_str().unwrap_or_default();
    Ok(json!({"due": seen.as_deref() != Some(version), "available": true, "version": version}))
}

/// Раздел открыт: известная версия отмечается просмотренной.
pub fn seen(db: &Connection, user: i64) -> Result<Value> {
    if let Some(latest) = known() {
        db.execute(
            "UPDATE users SET update_seen_version=? WHERE id=?",
            rusqlite::params![latest["version"].as_str(), user],
        )?;
    }
    Ok(json!({"due": false}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versions_are_plain_releases() {
        assert_eq!(parse_version("v1.10.2"), Some([1, 10, 2]));
        assert_eq!(parse_version(" 1.2.3 "), Some([1, 2, 3]));
        assert_eq!(parse_version("1.2.3-beta"), None);
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(parse_version("12345.0.0"), None);
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(!is_newer("0.3.0", "0.3.0"));
        assert!(!is_newer("мусор", "0.1.0"));
    }
    #[test]
    fn release_from_feed() {
        assert_eq!(
            normalize(&json!({"tag_name": "v1.0.0", "draft": true})),
            None
        );
        assert_eq!(normalize(&json!({"tag_name": "v1.0.0-rc1"})), None);
        let r = normalize(&json!({
            "tag_name": "v1.2.0",
            "body": " Новое\r\n- пункт ",
            "html_url": "https://evil.example/x",
        }))
        .unwrap();
        assert_eq!(r["version"], "1.2.0");
        assert_eq!(r["name"], "1.2.0");
        assert_eq!(r["notes"], "Новое\n- пункт");
        assert_eq!(r["url"], "");
        assert_eq!(r["published_at"], Value::Null);
    }
}
