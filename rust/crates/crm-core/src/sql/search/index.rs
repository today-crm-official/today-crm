use super::{digit_variants, fold, letter, plain, space, squash, unicode, words};
use crate::{access::messenger, sql::mask};
use indexmap::IndexSet;
use rusqlite::{Connection, OptionalExtension, Result, params};
use unicode_normalization::UnicodeNormalization;

// Порядок задаёт младшие четыре бита rowid в search_fts. Новые типы только в конец.
pub(crate) const TYPES: [&str; 13] = [
    "contact",
    "company",
    "deal",
    "deal_text",
    "contact_notes",
    "company_notes",
    "note",
    "communication",
    "task",
    "contact_details",
    "company_details",
    "contact_name",
    "company_name",
];

pub(super) fn key(word: &str) -> String {
    const CYR: [&str; 32] = [
        "a", "b", "v", "g", "d", "e", "zh", "z", "i", "i", "k", "l", "m", "n", "o", "p", "r", "s",
        "t", "u", "f", "h", "ts", "ch", "sh", "sh", "", "i", "", "e", "iu", "ia",
    ];
    let mut latin = String::new();
    for c in fold(word).nfd().filter(|&c| !unicode::mark(c)) {
        match c {
            'а'..='я' => latin.push_str(CYR[c as usize - 'а' as usize]),
            'a'..='z' | '0'..='9' => latin.push(c),
            _ => {}
        }
    }
    let s = latin
        .replace("sch", "sh")
        .replace("ch", "%")
        .replace("ph", "f")
        .replace("kh", "h")
        .replace("ck", "k");
    let mut t = String::new();
    for (i, c) in s.char_indices() {
        match c {
            'c' if s[i + 1..].starts_with(['e', 'i', 'y']) => t.push('s'),
            'c' | 'q' => t.push('k'),
            'x' => t.push_str("ks"),
            'w' => t.push('v'),
            _ => t.push(c),
        }
    }
    let mut k = String::new();
    for c in t
        .replace("tz", "ts")
        .replace(['y', 'j'], "i")
        .replace('%', "ch")
        .chars()
    {
        if !k.ends_with(c) {
            k.push(c)
        }
    }
    k
}

pub fn index_text(values: &[&str], name: Option<&str>) -> String {
    let parts = values
        .iter()
        .map(|s| s.trim_matches(space))
        .filter(|s| !s.is_empty());
    let mut all: Vec<_> = parts.clone().map(fold).collect();
    all.extend(parts.flat_map(digit_variants));
    let mut lines: Vec<String> = all
        .iter()
        .map(|s| plain(s))
        .filter(|s| !s.is_empty())
        .collect();
    let mut extra = IndexSet::new();
    for token in all.iter().flat_map(|s| s.split(space)) {
        let short = squash(token);
        if short != token && short.encode_utf16().nth(1).is_some() {
            extra.insert(short);
        }
    }
    if !extra.is_empty() {
        lines.push(extra.into_iter().collect::<Vec<_>>().join(" "))
    }
    if let Some(name) = name {
        let keys: IndexSet<_> = words(&fold(name))
            .filter(|w| w.chars().any(letter))
            .map(key)
            .filter(|k| k.len() >= 3)
            .map(|k| format!("\x01{k}"))
            .collect();
        if !keys.is_empty() {
            lines.push(keys.into_iter().collect::<Vec<_>>().join(" "))
        }
    }
    format!(" {}", lines.join("  "))
}

pub fn pending(db: &Connection) -> Result<bool> {
    db.prepare_cached("SELECT 1 FROM search_dirty LIMIT 1")?
        .exists([])
}

pub const BATCH: u32 = 2000;

// Вызывать только в IMMEDIATE писателя. Снятая метка и триггеры FTS откатываются вместе.
pub fn refresh(db: &Connection, limit: u32) -> Result<usize> {
    refresh_until(db, limit, None).map(|(done, _)| done)
}

// Время одной строки непредсказуемо. Прерываемся только между метками,
// чтобы текст, его варианты и FTS всегда менялись вместе.
pub fn refresh_until(
    db: &Connection,
    limit: u32,
    deadline: Option<std::time::Instant>,
) -> Result<(usize, bool)> {
    if db.is_autocommit() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let mut take = db.prepare_cached("SELECT entity_type,entity_id FROM search_dirty LIMIT ?")?;
    let mut forget =
        db.prepare_cached("DELETE FROM search_dirty WHERE entity_type=? AND entity_id=?")?;
    let mut drop =
        db.prepare_cached("DELETE FROM search_index WHERE entity_type=? AND entity_id=?")?;
    let mut put = db.prepare_cached(
        "INSERT OR REPLACE INTO search_index(entity_type,entity_id,text) VALUES (?,?,?)",
    )?;
    let mut fields=db.prepare_cached("SELECT f.name,v.value FROM custom_field_values v
        JOIN custom_fields f ON f.id=v.field_id WHERE f.entity_type=? AND v.entity_id=? AND v.value<>''")?;
    let limit = if limit == 0 { BATCH } else { limit.min(BATCH) };
    let batch = take
        .query_map([limit], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<Result<Vec<_>>>()?;
    let selected = batch.len();
    let mut done = 0;
    for (kind, id) in batch {
        if done > 0 && deadline.is_some_and(|end| std::time::Instant::now() >= end) {
            break;
        }
        done += 1;
        forget.execute(params![kind, id])?;
        let base = if TYPES.contains(&kind.as_str()) {
            kind.strip_suffix("_details")
                .or_else(|| kind.strip_suffix("_name"))
                .unwrap_or(&kind)
        } else {
            kind.as_str()
        };
        let (table, cols, main): (&str, &str, &[usize]) = match base {
            "contact" => (
                "contacts",
                "name,phone,work_phone,email,email2,email3,position,tags",
                &[0, 6, 7],
            ),
            "company" => (
                "companies",
                "name,phone,email,email2,email3,website,address,tags",
                &[0, 5, 6, 7],
            ),
            "deal" => ("deals", "name,source,tags", &[0, 1, 2]),
            "deal_text" => ("deals", "description,loss_reason", &[0, 1]),
            "contact_notes" => ("contacts", "notes", &[0]),
            "company_notes" => ("companies", "notes", &[0]),
            "task" => ("tasks", "title", &[0]),
            "note" => ("notes", "body", &[0]),
            "communication" => ("deal_communications", "subject,body", &[0, 1]),
            _ => {
                drop.execute(params![kind, id])?;
                continue;
            }
        };
        let details = matches!(base, "contact" | "company");
        let live = if matches!(base, "task" | "note" | "communication") {
            ""
        } else {
            " AND deleted_at IS NULL"
        };
        let mut stmt =
            db.prepare_cached(&format!("SELECT {cols} FROM {table} WHERE id=?{live}"))?;
        let row = stmt
            .query_row([id], |row| {
                (0..row.as_ref().column_count())
                    .map(|i| Ok(row.get::<_, Option<String>>(i)?.unwrap_or_default()))
                    .collect::<Result<Vec<_>>>()
            })
            .optional()?;
        let Some(row) = row else {
            drop.execute(params![base, id])?;
            if details {
                for suffix in ["_name", "_details"] {
                    drop.execute(params![format!("{base}{suffix}"), id])?;
                }
            }
            continue;
        };
        let own = if details || base == "deal" {
            fields
                .query_map(params![base, id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>>>()?
        } else {
            vec![]
        };
        let mut displayed: Vec<_> = main.iter().map(|&i| row[i].as_str()).collect();
        let masked;
        if details {
            masked = mask(&row[0]);
            displayed[0] = &masked
        }
        displayed.extend(
            own.iter()
                .filter(|(k, _)| !details || !messenger(k))
                .map(|(_, v)| v.as_str()),
        );
        let name = (details || base == "deal").then_some(displayed[0]);
        put.execute(params![base, id, index_text(&displayed, name)])?;
        if details {
            put.execute(params![
                format!("{base}_name"),
                id,
                index_text(&displayed[..1], name)
            ])?;
            let all: Vec<_> = row
                .iter()
                .chain(own.iter().map(|(_, v)| v))
                .map(String::as_str)
                .collect();
            put.execute(params![
                format!("{base}_details"),
                id,
                index_text(&all, Some(&row[0]))
            ])?;
        }
    }
    // Если успели всю короткую выборку, не догоняем метки последующих правок.
    Ok((done, done < selected || selected == limit as usize))
}
