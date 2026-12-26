use super::*;
use crate::query::number;
use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};

pub(crate) fn now_iso() -> String {
    DateTime::<Utc>::from(std::time::SystemTime::now()).to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[derive(Debug, PartialEq)]
pub(super) struct Schedule {
    pub due: Option<String>,
    pub duration: i64,
    pub all_day: bool,
}

// Date.parse трактует день без времени как UTC, а время без зоны как местное
// время сервера. Прочие записи («5/5», «March 8») V8 угадывает по-своему, здесь они
// получают обычный отказ.
fn iso(raw: &str) -> Option<String> {
    let instant = if raw.len() == 10 {
        NaiveDate::parse_from_str(raw, "%Y-%m-%d")
            .ok()?
            .and_hms_opt(0, 0, 0)?
            .and_utc()
    } else if let Ok(exact) = DateTime::parse_from_rfc3339(raw) {
        exact.to_utc()
    } else if let Some(exact) = ["%Y-%m-%dT%H:%M%:z", "%Y-%m-%d %H:%M%:z"]
        .iter()
        .find_map(|f| DateTime::parse_from_str(&raw.replace('Z', "+00:00"), f).ok())
    {
        exact.to_utc()
    } else {
        let bare = [
            "%Y-%m-%dT%H:%M",
            "%Y-%m-%dT%H:%M:%S%.f",
            "%Y-%m-%d %H:%M",
            "%Y-%m-%d %H:%M:%S%.f",
        ]
        .iter()
        .find_map(|f| NaiveDateTime::parse_from_str(raw, f).ok())?;
        zone().from_local_datetime(&bare).earliest()?.to_utc()
    };
    ((0..=9999).contains(&instant.year()) && instant.timestamp_subsec_nanos() < 1_000_000_000)
        .then(|| instant.to_rfc3339_opts(SecondsFormat::Millis, true))
}

// Пояс процесса — переменная TZ, как у Node в контейнере. Без неё там UTC.
fn zone() -> chrono_tz::Tz {
    std::env::var("TZ")
        .ok()
        .and_then(|name| name.parse().ok())
        .unwrap_or(chrono_tz::UTC)
}

impl Schedule {
    pub(super) fn parse(b: &Value, old: &Value) -> Option<Self> {
        let get = |key: &str| b.get(key).unwrap_or(&old[key]);
        let raw = get("due_at");
        let kept = b.get("due_at").is_none();
        let due = if raw.is_null() || raw == "" {
            None
        } else {
            let s = raw.as_str()?;
            match iso(s).filter(|_| s.encode_utf16().count() <= 40) {
                Some(due) => Some(due),
                // Массовая постановка задач хранит срок строкой, как прислали. Правка других
                // полей такой задачи срок не трогает, иначе её нельзя было бы даже переименовать.
                None if kept => Some(s.to_owned()),
                None => return None,
            }
        };
        let duration = match get("duration_minutes") {
            Value::Null | Value::Bool(false) => 0.,
            Value::Bool(true) => 1.,
            v => {
                let s = values::js(v);
                if s.trim_matches(space).is_empty() {
                    0.
                } else {
                    number(&s)?
                }
            }
        };
        let all_day = match get("all_day") {
            Value::Null | Value::Bool(false) => false,
            Value::Bool(true) => true,
            n if n.as_f64() == Some(0.) => false,
            n if n.as_f64() == Some(1.) => true,
            _ => return None,
        };
        if duration.fract() != 0.
            || !(0.0..=1440.).contains(&duration)
            || (due.is_none() && (duration > 0. || all_day))
        {
            return None;
        }
        Some(Self {
            due,
            duration: if all_day { 0 } else { duration as i64 },
            all_day,
        })
    }
}

#[test]
fn task_schedule() {
    let parse = |b| Schedule::parse(&b, &Value::Null);
    assert_eq!(
        parse(
            json!({"due_at":"2026-03-01T04:02:03.4567+03:00","all_day":1,"duration_minutes":"90"})
        ),
        Some(Schedule {
            due: Some("2026-03-01T01:02:03.456Z".into()),
            duration: 0,
            all_day: true
        })
    );
    for (raw, due) in [
        ("2026-03-01T04:02+03:00", "2026-03-01T01:02:00.000Z"),
        ("2026-03-01T04:02Z", "2026-03-01T04:02:00.000Z"),
        ("2026-03-01T04:02", "2026-03-01T04:02:00.000Z"),
        ("2026-03-01 04:02:03", "2026-03-01T04:02:03.000Z"),
    ] {
        assert_eq!(iso(raw).as_deref(), Some(due), "{raw}");
    }
    let odd = json!({"due_at":"02/28/2028"});
    assert_eq!(
        Schedule::parse(&json!({"title":"x"}), &odd).unwrap().due,
        Some("02/28/2028".into())
    );
    assert!(Schedule::parse(&odd, &Value::Null).is_none());
    for b in [
        json!({"due_at":"5/5"}),
        json!({"duration_minutes":1}),
        json!({"all_day":1}),
        json!({"all_day":"0"}),
        json!({"due_at":"2026-03-02","duration_minutes":1441}),
    ] {
        assert!(parse(b).is_none())
    }
}
