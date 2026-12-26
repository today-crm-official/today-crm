pub(crate) mod duplicates;
pub mod search;
mod trace;

use crate::space;
use regex::{Captures, Regex};
use rusqlite::{
    Connection, Result,
    functions::{Context, FunctionFlags},
    types::{Value, ValueRef},
};
use std::{collections::HashSet, sync::LazyLock};

// В better-sqlite3 числа приходят как Number, BLOB — как Buffer. У строкового
// преобразования через || есть важное отличие от ?? для нулевого числа.
fn string(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Null => String::new(),
        ValueRef::Text(s) | ValueRef::Blob(s) => String::from_utf8_lossy(s).into_owned(),
        ValueRef::Integer(n) => ryu_js::Buffer::new().format(n as f64).to_owned(),
        ValueRef::Real(n) => ryu_js::Buffer::new().format(n).to_owned(),
    }
}

fn arg(ctx: &Context<'_>, i: usize) -> String {
    truthy_string(ctx.get_raw(i))
}

fn truthy_string(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Integer(0) | ValueRef::Real(0.0) => String::new(),
        value => string(value),
    }
}

// Русская локаль использует полное преобразование Unicode, включая конечную сигму.
// Заменять ё можно только в тех функциях, где это делает Node.
pub(crate) fn fold(s: &str) -> String {
    search::lower(s).replace('ё', "е")
}

#[derive(Clone, Copy)]
pub enum Mode {
    Main,
    Import,
}

pub fn register(db: &Connection, mode: Mode) -> Result<()> {
    trace::start(db);
    let flags = FunctionFlags::SQLITE_UTF8;
    // У читателя нет автора, тихого импорта и разрешения на создание дубля.
    db.create_scalar_function("crm_actor", 0, flags, |_| Ok(None::<i64>))?;
    db.create_scalar_function("crm_quiet", 0, flags, |_| Ok(0.0))?;
    db.create_scalar_function("dup_allowed", 0, flags, |_| Ok(0.0))?;
    let flags = flags | FunctionFlags::SQLITE_DETERMINISTIC;
    db.create_scalar_function("ru_lower", 1, flags, move |c| {
        let s = string(c.get_raw(0));
        Ok(match mode {
            Mode::Main => s.to_lowercase(),
            Mode::Import => fold(&s),
        })
    })?;
    db.create_scalar_function("ru_sort_key", 1, flags, |c| {
        Ok(sort_key(&string(c.get_raw(0))))
    })?;
    db.create_scalar_function("has_entity_tag", 2, flags, |c| {
        let want = tag(&arg(c, 1));
        Ok(f64::from(arg(c, 0).split(',').any(|s| tag(s) == want)))
    })?;
    db.create_scalar_function("tags_diff", 2, flags, |c| {
        let had: HashSet<_> = arg(c, 0).split(',').map(tag).collect();
        Ok(f64::from(
            arg(c, 1)
                .split(',')
                .map(tag)
                .any(|s| !s.is_empty() && !had.contains(&s)),
        ))
    })?;
    db.create_scalar_function("starts_search", 2, flags, |c| {
        let q = fold(arg(c, 1).trim_matches(space));
        Ok(f64::from(!q.is_empty() && fold(&arg(c, 0)).starts_with(&q)))
    })?;
    db.create_scalar_function("contains_search", 2, flags, |c| {
        // Второй аргумент постоянен на всём запросе к журналу. SQLite сам сбросит
        // разобранные слова при смене параметра или завершении запроса.
        let query = c.get_or_create_aux(1, |v| {
            Ok::<_, std::convert::Infallible>(search::Query::new(&truthy_string(v)))
        })?;
        Ok(f64::from(query.contains(&arg(c, 0))))
    })?;
    db.create_scalar_function("words_match", 2, flags, |c| {
        search::words_match(&string(c.get_raw(0)), &string(c.get_raw(1))).map(f64::from)
    })?;
    db.create_scalar_function("mask_details", 1, flags, |c| {
        Ok(match c.get::<Value>(0)? {
            Value::Text(s) => Value::Text(mask(&s)),
            Value::Integer(n) => Value::Real(n as f64),
            other => other,
        })
    })?;
    db.create_scalar_function("match_key", 1, flags, |c| {
        Ok(match_key(&string(c.get_raw(0))))
    })?;
    duplicates::register(db, flags)
}

fn tag(s: &str) -> String {
    s.trim_matches(space).to_lowercase()
}

pub(crate) fn match_key(raw: &str) -> String {
    static PREFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(https?://)?(www\.)?(t\.me/|telegram\.me/)?@?").unwrap());
    let clean = raw.replace(
        [
            '\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}', '\u{ad}',
        ],
        "",
    );
    let s = clean.trim_matches(space);
    let s = s
        .strip_prefix('\'')
        .filter(|v| v.starts_with(|c: char| c.is_ascii_digit() || "+@(".contains(c)))
        .unwrap_or(s);
    let lower = fold(&s.replace(space, ""));
    PREFIX.replace(&lower, "").trim_end_matches('/').to_owned()
}

pub(crate) fn mask(s: &str) -> String {
    static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
        let part = r#"[^[\s--\x85]\u{feff}@<>()\[\]",;:]"#;
        Regex::new(&format!(r"{part}+@{part}+\.[{part}--.]+")).unwrap()
    });
    static PHONE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"([0-9]{4}-[0-9]{2}-[0-9]{2}(?:[ T][0-9]{1,2}:[0-9]{2}(?::[0-9]{2})?)?)|\+?\(?[0-9][0-9 \t()-]*[0-9]\)?").unwrap()
    });
    let text = EMAIL.replace_all(s, "скрыто");
    PHONE
        .replace_all(&text, |m: &Captures| {
            if m.get(1).is_some() || m[0].bytes().filter(u8::is_ascii_digit).count() < 7 {
                m[0].to_owned()
            } else {
                "скрыто".into()
            }
        })
        .into_owned()
}

fn sort_key(s: &str) -> String {
    const PUNCT: &str = " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";
    static LETTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{L}").unwrap());
    let lower = fold(s);
    let mut chars = lower.chars().peekable();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            let mut n = c.to_string();
            while let Some(d) = chars.next_if(char::is_ascii_digit) {
                n.push(d)
            }
            out.push('2');
            out.push_str(&format!("{:0>20}", n.trim_start_matches('0')));
        } else if let Some(i) = PUNCT.find(c) {
            out.push('1');
            out.push((48 + i as u8) as char);
        } else {
            out.push_str(match c {
                'а'..='я' => "3",
                'a'..='z' => "4",
                _ if LETTER.is_match(c.encode_utf8(&mut [0; 4])) => "5",
                _ => "1~",
            });
            out.push(c);
        }
    }
    out
}
