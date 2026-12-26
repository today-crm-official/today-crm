//! Еженедельное сжатие PNG в JPEG: настройки и итог в
//! app_settings, ближайший запуск, ответ «Обслуживания» (GET /api/maintenance)
//! и шаги прогона. Сами картинки пересобирает today-crm-server, он же ведёт таймер.
use super::{iso, now_ms, sizes, upload_dir};
use crate::{auth::JsonResponse, response::ok};
use rusqlite::{Connection, OptionalExtension, Result, params};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;

/// isCompressing(): идёт ли прогон. Одна CRM — один прогон.
pub static RUNNING: AtomicBool = AtomicBool::new(false);
/// «Сжать сейчас»: прогон ведёт задача today-crm-server.
pub static RUN: Notify = Notify::const_new();
/// Настройки поменяли — таймер пересчитывает следующий запуск (replanCompress).
pub static REPLAN: Notify = Notify::const_new();

const MSK: i64 = 3 * 3_600_000;
const DAY: i64 = 86_400_000;

fn saved(db: &Connection, key: &str) -> Result<Option<String>> {
    db.prepare_cached("SELECT value FROM app_settings WHERE key=?")?
        .query_row([key], |r| r.get(0))
        .optional()
}

// Испорченная запись читается как пустая.
fn parsed(raw: Option<String>) -> Value {
    raw.and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Когда сжимать: день недели (0 — воскресенье) и час по Москве.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct Settings {
    pub enabled: bool,
    pub day: i64,
    pub hour: i64,
}

/// Настройки из базы. Чего нет или что испорчено, берётся по умолчанию.
pub fn settings(db: &Connection) -> Result<Settings> {
    let raw = parsed(saved(db, "png_compress")?);
    let whole = |key: &str, max| raw[key].as_i64().filter(|n| (0..=max).contains(n));
    Ok(Settings {
        enabled: raw["enabled"].as_bool().unwrap_or(true),
        day: whole("day", 6).unwrap_or(0),
        hour: whole("hour", 23).unwrap_or(2),
    })
}

/// nextCompressAt: ближайший заданный день недели и час по Москве (UTC+3 без
/// летнего времени), мс от начала эпохи.
pub fn next_at(settings: Settings, now: i64) -> i64 {
    let msk = now + MSK;
    let midnight = msk.div_euclid(DAY) * DAY;
    // 1970-01-01 — четверг: getUTCDay = (дни + 4) % 7.
    let weekday = (msk.div_euclid(DAY) + 4).rem_euclid(7);
    let days = (settings.day - weekday + 7) % 7;
    let next = midnight + settings.hour * 3_600_000 - MSK + days * DAY;
    if next <= now { next + 7 * DAY } else { next }
}

/// GET /api/maintenance.
pub fn overview(db: &Connection) -> Result<JsonResponse> {
    let dir = upload_dir().ok_or(rusqlite::Error::InvalidQuery)?;
    let now = sizes(db, &dir)?.map_err(|_| rusqlite::Error::InvalidQuery)?;
    let settings = settings(db)?;
    let next = if settings.enabled {
        Value::from(iso(next_at(settings, now_ms()))?)
    } else {
        Value::Null
    };
    Ok(ok(json!({
        "last": parsed(saved(db, "maintenance_last")?),
        "now": now,
        "compress": {
            "settings": settings,
            "last": parsed(saved(db, "png_compress_last")?),
            "running": RUNNING.load(Ordering::Acquire),
            "next": next,
        },
    })))
}

/// saveCompressSettings и ответ compressSettings. Ошибка — текст отказа 400.
pub fn save(
    db: &Connection,
    body: &Value,
) -> Result<std::result::Result<JsonResponse, &'static str>> {
    // req.body || {}: деструктуризация берёт поля и у массива (их там нет).
    let field = |key| body.as_object().and_then(|m| m.get(key));
    let Some(Value::Bool(on)) = field("enabled") else {
        return Ok(Err("Укажите, включено ли сжатие"));
    };
    let whole = |key, max: f64| {
        field(key)
            .and_then(Value::as_f64)
            .filter(|n| n.fract() == 0. && *n >= 0. && *n <= max)
    };
    let Some(day) = whole("day", 6.) else {
        return Ok(Err("Укажите день недели"));
    };
    let Some(hour) = whole("hour", 3.) else {
        return Ok(Err("Укажите час с 0 до 3 ночи"));
    };
    // JSON.stringify пишет -0 как 0.
    let text = json!({ "enabled": on, "day": day as i64, "hour": hour as i64 }).to_string();
    db.prepare_cached("INSERT OR REPLACE INTO app_settings (key,value) VALUES ('png_compress',?)")?
        .execute([text])?;
    Ok(Ok(ok(json!(settings(db)?))))
}

/// Вложение PNG для прогона.
pub struct Png {
    pub id: i64,
    pub filename: Option<String>,
    pub stored: Option<String>,
}

pub fn pngs(db: &Connection) -> Result<Vec<Png>> {
    db.prepare("SELECT id,filename,stored_name FROM attachments WHERE mime_type='image/png'")?
        .query_map([], |r| {
            Ok(Png {
                id: r.get(0)?,
                filename: r.get(1)?,
                stored: r.get(2)?,
            })
        })?
        .collect()
}

// jpgName: .png в конце (любой регистр) меняется на .jpg, иначе .jpg дописывается.
fn jpg_name(name: Option<&str>) -> String {
    let name = name.unwrap_or("null");
    match name
        .len()
        .checked_sub(4)
        .filter(|&at| name.is_char_boundary(at))
    {
        Some(at) if name[at..].eq_ignore_ascii_case(".png") => format!("{}.jpg", &name[..at]),
        _ => format!("{name}.jpg"),
    }
}

/// Замена файла вложения: false — строка изменилась или удалена.
pub fn swap(db: &Connection, png: &Png, stored: &str, size: usize) -> Result<bool> {
    let changed = db
        .prepare_cached(
            "UPDATE attachments SET filename=?,mime_type='image/jpeg',byte_size=?,stored_name=? WHERE id=? AND stored_name=?",
        )?
        .execute(params![
            jpg_name(png.filename.as_deref()),
            size as i64,
            stored,
            png.id,
            png.stored
        ])?;
    Ok(changed > 0)
}

#[derive(Default)]
pub struct Summary {
    pub files: u64,
    pub saved_bytes: u64,
    pub skipped_alpha: u64,
    pub skipped_bigger: u64,
    pub failed: u64,
}

/// Итог прогона в app_settings: { at, ms, files, saved_bytes, ... }. Ответ — тот же JSON.
pub fn finish(db: &Connection, started: i64, ended: i64, s: &Summary) -> Result<String> {
    let text = json!({
        "at": iso(started)?,
        "ms": ended - started,
        "files": s.files,
        "saved_bytes": s.saved_bytes,
        "skipped_alpha": s.skipped_alpha,
        "skipped_bigger": s.skipped_bigger,
        "failed": s.failed,
    })
    .to_string();
    db.prepare_cached(
        "INSERT OR REPLACE INTO app_settings (key,value) VALUES ('png_compress_last',?)",
    )?
    .execute([&text])?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_settings_fall_back_one_by_one() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE app_settings(key TEXT PRIMARY KEY,value TEXT)")
            .unwrap();
        let read = |text: &str| {
            db.execute(
                "INSERT OR REPLACE INTO app_settings VALUES('png_compress',?)",
                [text],
            )
            .unwrap();
            let s = settings(&db).unwrap();
            (s.enabled, s.day, s.hour)
        };
        assert_eq!(read(r#"{"enabled":false,"day":3,"hour":1}"#), (false, 3, 1));
        assert_eq!(read(r#"{"day":"x","hour":1}"#), (true, 0, 1));
        assert_eq!(read("{oops"), (true, 0, 2));
        assert_eq!(read("\"строка\""), (true, 0, 2));
    }

    #[test]
    fn next_like_node() {
        let at = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .unwrap()
                .timestamp_millis()
        };
        let plan = |day, hour| Settings {
            enabled: true,
            day,
            hour,
        };
        // Среда 2026-12-23 00:30 UTC — 03:30 по Москве.
        let now = at("2026-12-23T00:30:00Z");
        assert_eq!(next_at(plan(0, 2), now), at("2026-12-26T23:00:00Z"));
        assert_eq!(next_at(plan(3, 3), now), at("2026-12-30T00:00:00Z"));
        assert_eq!(next_at(plan(3, 4), now), at("2026-12-23T01:00:00Z"));
        assert_eq!(jpg_name(Some("a.PNG")), "a.jpg");
        assert_eq!(jpg_name(Some("фото")), "фото.jpg");
        assert_eq!(jpg_name(None), "null.jpg");
    }
}
