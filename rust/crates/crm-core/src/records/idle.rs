//! Триггер «без движения»: на этапе
//! дольше N суток, без открытых задач и записей за это время. Срабатывает раз
//! за простой. Автора нет. Кандидаты читаются до транзакции правила, как в Node.
use super::{enter::Rules, *};
use crate::db::{self, Steps};
use chrono::{DateTime, Datelike, Utc};

const CANDIDATES: &str = "SELECT d.id,
    MAX(COALESCE((SELECT MAX(h.created_at) FROM deal_stage_history h WHERE h.deal_id=d.id AND h.to_stage_id=d.stage_id),d.created_at),
        d.updated_at,
        COALESCE((SELECT MAX(n.created_at) FROM notes n WHERE n.deal_id=d.id),''),
        COALESCE((SELECT MAX(m.created_at) FROM deal_communications m WHERE m.deal_id=d.id),''),
        COALESCE((SELECT MAX(tk.created_at) FROM tasks tk WHERE tk.deal_id=d.id),''),
        COALESCE((SELECT MAX(replace(substr(tk.completed_at,1,19),'T',' ')) FROM tasks tk WHERE tk.deal_id=d.id),'')) last_move
  FROM deals d WHERE d.stage_id=? AND d.deleted_at IS NULL
    AND NOT EXISTS (SELECT 1 FROM tasks tk WHERE tk.deal_id=d.id AND tk.deleted_at IS NULL AND tk.completed_at IS NULL)";

// Date.prototype.toISOString, включая шестизначный год за пределами 0–9999.
fn iso(ms: f64) -> Result<String> {
    if ms.is_nan() || ms.abs() > 8.64e15 {
        // RangeError в Node останавливает весь такт.
        return Err(rusqlite::Error::InvalidQuery);
    }
    let at =
        DateTime::from_timestamp_millis(ms.trunc() as i64).ok_or(rusqlite::Error::InvalidQuery)?;
    let year = at.year();
    if (0..=9999).contains(&year) {
        return Ok(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    }
    let sign = if year < 0 { '-' } else { '+' };
    Ok(format!(
        "{sign}{:06}-{}",
        year.unsigned_abs(),
        at.format("%m-%dT%H:%M:%S%.3fZ")
    ))
}

/// Один такт: число сработавших правил. Ошибка останавливает такт, как в Node.
pub fn run(steps: &mut Steps<'_>) -> db::Result<i64> {
    let now: DateTime<Utc> = std::time::SystemTime::now().into();
    let mut fired = 0;
    let triggers = steps.outside(|db| {
        db.prepare("SELECT * FROM stage_triggers WHERE event='idle' AND idle_days>0")?
            .query_map([], object)?
            .collect::<Result<Vec<_>>>()
    })?;
    for t in triggers {
        let days = t["idle_days"].as_f64().unwrap_or(f64::NAN);
        let cutoff = iso(now.timestamp_millis() as f64 - days * 86_400_000.)?.replacen('T', " ", 1);
        let cutoff = cutoff.encode_utf16().take(19).collect::<Vec<_>>();
        let stage = t["stage_id"].as_i64();
        let deals = steps.outside(|db| {
            db.prepare_cached(CANDIDATES)?
                .query_map([stage], object)?
                .collect::<Result<Vec<_>>>()
        })?;
        for deal in deals {
            // Сравнение строк JavaScript по единицам UTF-16. NULL и число
            // не меньше строки даты, такие сделки пропускаются.
            let Some(last) = deal["last_move"].as_str() else {
                continue;
            };
            if !last.encode_utf16().lt(cutoff.iter().copied()) {
                continue;
            }
            let id = deal["id"].as_i64().unwrap_or_default();
            let ran = steps.outside(|db| {
                db.prepare_cached(
                    "SELECT 1 FROM stage_trigger_runs WHERE trigger_id=? AND deal_id=? AND fired_at>=?",
                )?
                .exists((t["id"].as_i64(), id, last))
            })?;
            if ran {
                continue;
            }
            let rule = &t;
            if steps.transaction(|db, actor| {
                Rules {
                    db,
                    actor,
                    via: None,
                }
                .fire(rule, id, 0, 0, now)
            })? {
                fired += 1;
            }
        }
    }
    Ok(fired)
}

#[test]
fn javascript_dates() -> Result<()> {
    assert_eq!(iso(0.)?, "1970-01-01T00:00:00.000Z");
    assert_eq!(iso(-62198755200000.)?, "-000001-01-01T00:00:00.000Z");
    assert_eq!(iso(253402300800000.)?, "+010000-01-01T00:00:00.000Z");
    assert!(iso(9e15).is_err());
    Ok(())
}
