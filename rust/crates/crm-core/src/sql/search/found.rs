use super::{terms::Terms, *};
use crate::{
    access::{Policy, Record, messenger},
    sql::mask,
};
use rusqlite::{Connection, Result, params};
use serde_json::json;

fn score<'a>(value: &str, q: &'a Terms) -> (usize, &'a str) {
    let line = index_text(&[value], None);
    let mut count = 0;
    let mut first = "";
    for variants in &q.words {
        if let Some(hit) = variants.iter().find(|s| matches(&line, s)) {
            count += 1;
            if first.is_empty() {
                first = hit
            }
        }
    }
    (count, first)
}

fn span(s: &str, needle: &str) -> (usize, usize) {
    let low = fold(s);
    let pattern = fold(needle);
    let tokens = words(&pattern).collect::<Vec<_>>();
    let mut parts = tokens.into_iter();
    let Some(first) = parts.next() else {
        return (0, 0);
    };
    if low.encode_utf16().count() != s.encode_utf16().count() {
        return (0, 0);
    }
    let symbol = |c| !letter(c) && !number(c);
    'search: for (i, c) in low.char_indices() {
        if !first.starts_with(c) || !low[i..].starts_with(first) {
            continue;
        }
        if !numeric(needle) && low[..i].chars().next_back().is_some_and(|c| !symbol(c)) {
            continue;
        }
        let mut rest = &low[i + first.len()..];
        for part in parts.clone() {
            let after = rest.trim_start_matches(symbol);
            if after.len() == rest.len() || !after.starts_with(part) {
                continue 'search;
            }
            rest = &after[part.len()..];
        }
        return (
            low[..i].encode_utf16().count(),
            low[i..low.len() - rest.len()].encode_utf16().count(),
        );
    }
    (0, 0)
}

fn snippet(value: &str, variant: &str) -> Value {
    let s = value
        .split(space)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let (at, len) = span(&s, variant);
    let text: Vec<_> = s.encode_utf16().collect();
    let from = at.saturating_sub(24);
    let to = (at + len + 48).min(text.len());
    let mut cut = &text[from..to];
    let whitespace = |u: &u16| char::from_u32(u32::from(*u)).is_some_and(space);
    while cut.first().is_some_and(whitespace) {
        cut = &cut[1..];
    }
    while cut.last().is_some_and(whitespace) {
        cut = &cut[..cut.len() - 1];
    }
    let mut units = Vec::with_capacity(cut.len() + 2);
    if from > 0 {
        units.push(0x2026);
    }
    units.extend_from_slice(cut);
    if to < text.len() {
        units.push(0x2026);
    }
    // Одиночная половина пары допустима в JSON, но не в String.
    // Сохраняем единицы до сериализации уже замаскированной выдачи.
    match String::from_utf16(&units) {
        Ok(s) => Value::String(s),
        Err(_) => json!(units),
    }
}

pub(super) fn response(out: Value) -> crate::auth::JsonResponse {
    use std::fmt::Write;
    let mut body = crate::response::stringify(&out);
    for group in ["deals", "contacts", "companies"] {
        for row in out[group].as_array().into_iter().flatten() {
            let Some(units) = row["found"]["text"].as_array() else {
                continue;
            };
            let mut quoted = String::from("\"text\":\"");
            for ch in char::decode_utf16(units.iter().map(|n| n.as_u64().unwrap() as u16)) {
                match ch {
                    Ok(c) => {
                        let json = crate::response::stringify(c);
                        quoted.push_str(&json[1..json.len() - 1]);
                    }
                    Err(e) => write!(quoted, "\\u{:04x}", e.unpaired_surrogate()).unwrap(),
                }
            }
            quoted.push('"');
            // Только поле с массивом чисел. Такой ключ внутри строки
            // экранирован, пользовательский текст под замену не попадает.
            let marker = format!("\"text\":{}", crate::response::stringify(units));
            body = body.replacen(&marker, &quoted, 1);
        }
    }
    crate::auth::JsonResponse::new(200, body)
}

pub(super) fn describe(
    db: &Connection,
    p: &Policy<'_>,
    kind: Record,
    rows: &mut [Value],
    q: &Terms,
) -> Result<()> {
    if rows.is_empty() || q.words.is_empty() {
        return Ok(());
    }
    let (name, fields, phones): (&str, &[&str], &[&str]) = match kind {
        Record::Contact => (
            "contact",
            &["position", "tags"],
            &["phone", "work_phone", "email", "email2", "email3"],
        ),
        Record::Company => (
            "company",
            &["website", "address", "tags"],
            &["phone", "email", "email2", "email3"],
        ),
        Record::Deal => ("deal", &["source", "tags"], &[]),
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    // У сделки нет строки *_details даже у администратора.
    let details = kind != Record::Deal && p.can(crate::access::catalog::SEE_CONTACT_DETAILS);
    let keys: Vec<_> = fields
        .iter()
        .chain(if details { phones } else { &[] })
        .copied()
        .collect();
    let mut record = db.prepare(&format!(
        "SELECT name,{} FROM {} WHERE id=?",
        keys.join(","),
        kind.table()
    ))?;
    let mut custom=db.prepare("SELECT f.id,f.name,v.value FROM custom_field_values v JOIN custom_fields f ON f.id=v.field_id
 WHERE f.entity_type=? AND v.entity_id=? AND v.value<>'' ORDER BY f.sort_order,f.id")?;
    for row in rows {
        if kind == Record::Deal && row["match_by"] != "deal" {
            continue;
        }
        let id = row["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery)?;
        let mut data = record.query([id])?;
        let Some(r) = data.next()? else { continue };
        let mut title: String = r.get(0)?;
        if kind != Record::Deal {
            title = mask(&title)
        }
        if !title.is_empty() && score(&title, q).0 == q.words.len() {
            continue;
        }
        let mut best = 0;
        let mut found = None;
        let mut consider = |field: &str, label: &str, raw: &str| {
            let visible;
            let s = if details {
                raw
            } else {
                visible = mask(raw);
                &visible
            };
            if s.trim_matches(space).is_empty() {
                return;
            }
            let (n, variant) = score(s, q);
            if n > best {
                best = n;
                let mut v = json!({"field":field});
                if !label.is_empty() {
                    v["label"] = json!(label)
                }
                v["text"] = snippet(s, variant);
                found = Some(v)
            }
        };
        for (i, k) in keys.iter().enumerate() {
            if let Some(s) = r.get::<_, Option<String>>(i + 1)? {
                consider(k, "", &s)
            }
        }
        let mut fields = custom.query(params![name, id])?;
        while let Some(f) = fields.next()? {
            let label: String = f.get(1)?;
            if !details && (messenger(&label) || p.hidden_fields().contains(&f.get(0)?)) {
                continue;
            }
            consider("custom", &label, &f.get::<_, String>(2)?)
        }
        if kind == Record::Contact
            && let Some(s) = row["company_name"].as_str()
        {
            consider("company", "", s)
        }
        if let Some(v) = found {
            row["found"] = v
        }
    }
    Ok(())
}
