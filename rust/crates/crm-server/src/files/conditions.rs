use axum::http::{HeaderMap, header::*};
use httpdate::parse_http_date;
use std::{ops::Range, time::SystemTime};

pub(crate) enum Selection {
    Full,
    NotModified,
    PreconditionFailed,
    Partial(Range<u64>),
    Unsatisfiable,
}

// Node соединяет дубли через запятую, но у заголовков с датой оставляет первый.
pub(super) fn joined(headers: &HeaderMap, name: HeaderName) -> String {
    headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join(", ")
}

fn matches(value: &str, tag: &str) -> bool {
    value == "*"
        || value.split(',').any(|item| {
            let item = item.trim_matches(' ');
            item == tag
                || Some(item) == tag.strip_prefix("W/")
                || item.strip_prefix("W/") == Some(tag)
        })
}

// Без Last-Modified (lastModified: false у send) If-Unmodified-Since всегда
// проваливает предусловие, а дата в If-Range считается устаревшей.
pub(crate) fn select(
    headers: &HeaderMap,
    tag: &str,
    modified: Option<SystemTime>,
    size: u64,
) -> Selection {
    let date = |key| parse_http_date(headers.get(key)?.to_str().ok()?).ok();
    let required = joined(headers, IF_MATCH);
    let failed = if required.is_empty() {
        date(IF_UNMODIFIED_SINCE).is_some_and(|t| modified.is_none_or(|m| m > t))
    } else {
        !matches(&required, tag)
    };
    if failed {
        return Selection::PreconditionFailed;
    }

    if fresh(headers, tag, modified) {
        return Selection::NotModified;
    }

    let range = joined(headers, RANGE);
    let Some(parts) = range.trim_start_matches(' ').strip_prefix("bytes=") else {
        return Selection::Full;
    };
    let condition = joined(headers, IF_RANGE);
    if !condition.is_empty() {
        let valid = if condition.contains('"') {
            condition.contains(tag)
        } else {
            parse_http_date(&condition).is_ok_and(|t| modified.is_some_and(|m| m <= t))
        };
        if !valid {
            return Selection::Full;
        }
    }
    ranges(parts, size).unwrap_or(Selection::Full)
}

fn number(value: &str) -> Option<u64> {
    // Значения за пределами u64 заведомо больше файла, но синтаксис остаётся верным.
    (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse().unwrap_or(u64::MAX))
}

// range-parser объединяет смежные части. Несколько раздельных частей
// и ошибка синтаксиса дают полный ответ, пустое пересечение — ошибку.
fn ranges(parts: &str, size: u64) -> Option<Selection> {
    let mut ranges = Vec::new();
    for part in parts.split(',') {
        let (start, end) = part.split_once('-')?;
        let (start, end) = (start.trim(), end.trim());
        let range = if start.is_empty() {
            let Some(start) = size.checked_sub(number(end)?) else {
                continue;
            };
            start..size
        } else {
            let end = if end.is_empty() {
                size
            } else {
                number(end)?.saturating_add(1).min(size)
            };
            number(start)?..end
        };
        if !range.is_empty() {
            ranges.push(range);
        }
    }
    ranges.sort_unstable_by_key(|r| r.start);
    let mut iter = ranges.into_iter();
    let Some(mut span) = iter.next() else {
        return Some(Selection::Unsatisfiable);
    };
    for next in iter {
        if next.start > span.end {
            return Some(Selection::Full);
        }
        span.end = span.end.max(next.end);
    }
    Some(Selection::Partial(span))
}

pub(crate) fn fresh(headers: &HeaderMap, tag: &str, modified: Option<SystemTime>) -> bool {
    // В fresh If-None-Match имеет приоритет даже при несовпадении.
    let cached = joined(headers, IF_NONE_MATCH);
    let fresh = if cached.is_empty() {
        modified.is_some_and(|mtime| {
            headers
                .get(IF_MODIFIED_SINCE)
                .and_then(|s| parse_http_date(s.to_str().ok()?).ok())
                .is_some_and(|t| mtime <= t)
        })
    } else {
        matches(&cached, tag)
    };
    fresh
        && !joined(headers, CACHE_CONTROL)
            .split(',')
            .any(|v| v.trim() == "no-cache")
}
