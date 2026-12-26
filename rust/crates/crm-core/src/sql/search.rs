use super::{fold, space};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

mod unicode;
use unicode::OTHER;
pub(crate) use unicode::lower;
mod found;
mod global;
mod index;
mod matched;
#[cfg(test)]
mod plans;
#[cfg(test)]
mod previous;
#[cfg(test)]
mod regression;
pub(crate) mod terms;
#[cfg(test)]
mod tests;
mod typo;
pub(crate) use global::run;
pub(crate) use typo::grams;
fn edge(s: &str) -> &str {
    s.trim_matches(|c| !letter(c) && !number(c))
}
pub(crate) use index::TYPES;
pub use index::{BATCH, index_text, pending, refresh, refresh_until};
pub(crate) use unicode::{letter, number};

pub(crate) fn words(s: &str) -> impl Iterator<Item = &str> {
    OTHER.split(s).filter(|s| !s.is_empty())
}

fn plain(s: &str) -> String {
    words(s).collect::<Vec<_>>().join(" ")
}
fn squash(s: &str) -> String {
    OTHER.replace_all(s, "").into_owned()
}
fn numeric(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_digit() || space(c) || "+()-.".contains(c))
}
fn digits(s: &str) -> String {
    s.chars().filter(char::is_ascii_digit).collect()
}
fn local(n: &str) -> &str {
    if n.len() == 11 && n.starts_with(['7', '8']) {
        &n[1..]
    } else {
        n
    }
}

fn digit_variants(raw: &str) -> Vec<String> {
    static PHONE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[0-9+()][0-9[\s\u{feff}--\x85]+().-]{2,}[0-9]").unwrap());
    let mut out = Vec::new();
    for chunk in PHONE.find_iter(raw) {
        let n = digits(chunk.as_str());
        if n.len() >= 4 {
            out.push(n.clone());
            if local(&n) != n {
                out.push(local(&n).to_owned())
            }
        }
    }
    out
}

fn matches(line: &str, word: &str) -> bool {
    if word.starts_with('\x01') {
        line.contains(word)
    } else if numeric(word) {
        line.contains(&plain(word))
    } else {
        line.contains(&format!(" {}", plain(word)))
    }
}

pub(super) fn words_match(raw: &str, json: &str) -> rusqlite::Result<bool> {
    let Ok(Value::Array(words)) = serde_json::from_str(json) else {
        return Ok(false);
    };
    if words.is_empty() {
        return Ok(false);
    }
    let line = index_text(&[raw], None);
    // Вложенные массивы Node проверяет лениво через every/some. Неверный вариант
    // после совпадения не читается, а попавшийся до совпадения прерывает SQL.
    let bad = || rusqlite::Error::UserFunctionError("Неверные варианты слов".into());
    for variants in words {
        let mut found = false;
        for v in variants.as_array().ok_or_else(bad)? {
            if matches(&line, v.as_str().ok_or_else(bad)?) {
                found = true;
                break;
            }
        }
        if !found {
            return Ok(false);
        }
    }
    Ok(true)
}

fn starts_word(text: &str, word: &str) -> bool {
    if numeric(word) {
        return text.contains(word);
    }
    // text[at-1] в JS возвращает одну единицу UTF-16. Младший суррогат даже
    // у буквы за пределами BMP считается разделителем.
    let mut start = 0;
    while let Some(offset) = text[start..].find(word) {
        let at = start + offset;
        if text[..at]
            .chars()
            .next_back()
            .is_none_or(|c| c.len_utf16() == 2 || OTHER.is_match(c.encode_utf8(&mut [0; 4])))
        {
            return true;
        }
        start = at + word.chars().next().unwrap().len_utf8();
    }
    false
}

pub(crate) struct Query {
    query: String,
    phone: String,
    parts: Vec<String>,
    shorts: Vec<String>,
}

impl Query {
    pub(crate) fn new(wanted: &str) -> Self {
        static NICK: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^(?:https?://)?(?:www\.)?(?:t\.me|telegram\.me)/").unwrap()
        });
        let query = fold(wanted.trim_matches(space));
        let digits_query = digits(&query);
        let phone = local(&digits_query).to_string();
        let mut parts = Vec::new();
        for token in query.split(space) {
            let word = edge(&NICK.replace(token, "")).to_owned();
            if !word.is_empty() && !parts.contains(&word) {
                parts.push(word)
            }
            if parts.len() == 8 {
                break;
            }
        }
        let shorts = parts.iter().map(|w| squash(w)).collect();
        Self {
            query,
            phone,
            parts,
            shorts,
        }
    }
    pub(crate) fn contains(&self, raw: &str) -> bool {
        let Self {
            query,
            phone,
            parts,
            shorts,
        } = self;
        if query.is_empty() {
            return false;
        }
        let text = fold(raw);
        if phone.len() >= 4 && numeric(query) && digits(&text).contains(phone) {
            return true;
        }
        if parts.is_empty() {
            return text.contains(query);
        }
        if parts.iter().all(|word| starts_word(&text, word)) {
            return true;
        }
        let flat = squash(&text);
        if shorts.iter().any(|w| !flat.contains(w)) {
            return false;
        }
        let line = index_text(&[&text], None);
        parts.iter().zip(shorts).all(|(word, short)| {
            matches(&line, word) || (short.encode_utf16().nth(1).is_some() && matches(&line, short))
        })
    }
}
