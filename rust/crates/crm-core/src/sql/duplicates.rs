use super::{arg, fold, space};
use regex::Regex;
use rusqlite::{
    Connection, Result,
    functions::{Context, FunctionFlags},
    types::ValueRef,
};
use std::{collections::HashSet, sync::LazyLock};
use url::Url;

pub(super) fn register(db: &Connection, flags: FunctionFlags) -> Result<()> {
    db.create_scalar_function("dup_keys", 5, flags, |c| Ok(keys(c)))?;
    db.create_scalar_function("dup_person", 1, flags, |c| Ok(person(&arg(c, 0))))?;
    db.create_scalar_function("dup_inn", 1, flags, |c| Ok(inn(&arg(c, 0))))?;
    db.create_scalar_function("dup_inn_field", 1, flags, |c| {
        Ok(f64::from(inn_field(&arg(c, 0))))
    })?;
    db.create_scalar_function("dup_company", 1, flags, |c| Ok(company(&arg(c, 0))))
}

// ИНН — 10 или 12 цифр, иначе пусто.
pub(crate) fn inn(raw: &str) -> String {
    let n = digits(raw);
    if matches!(n.len(), 10 | 12) {
        n
    } else {
        String::new()
    }
}

// isInnField: слово «ИНН» в названии своего поля.
pub(crate) fn inn_field(name: &str) -> bool {
    static INN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(^|[^0-9a-zа-яё])инн([^0-9a-zа-яё]|$)").unwrap());
    INN.is_match(&name.to_lowercase())
}

fn digits(s: &str) -> String {
    s.chars().filter(char::is_ascii_digit).collect()
}

pub(crate) fn phone(s: &str) -> Option<String> {
    // Разделители номеров уже сняты. Цифры добавочного не входят в ключ.
    static EXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:доб(?:авочный)?|вн(?:утр(?:енний)?)?|ext|x)\.?[\s\u{feff}--\x85]*:?[\s\u{feff}--\x85]*[0-9]{1,6}$").unwrap()
    });
    let mut n = digits(&EXT.replace(s.trim_matches(space), ""));
    if n.len() == 11 && n.starts_with('8') {
        n.replace_range(..1, "7")
    }
    if n.len() == 10 && n.starts_with('9') {
        n.insert(0, '7')
    }
    (n.len() >= 7).then_some(n)
}

pub(crate) fn site(raw: &str) -> Option<String> {
    static SCHEME: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[a-z]+://").unwrap());
    let mut text = raw.trim_matches(space).to_lowercase();
    if !SCHEME.is_match(&text) {
        text.insert_str(0, "http://")
    }
    let url = Url::parse(&text).ok()?;
    let host = url.host_str()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    host.contains('.').then(|| host.to_owned())
}

pub(crate) fn emails(raw: &str) -> impl Iterator<Item = &str> {
    static EMAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^@]+@[^@]+\.[^@]+$").unwrap());
    raw.split(|c| space(c) || c == ',' || c == ';')
        .filter(|s| EMAIL.is_match(s))
}

fn keys(c: &Context<'_>) -> String {
    let kind = if c.get_raw(0) == ValueRef::Text(b"company") {
        "company"
    } else {
        "contact"
    };
    let [phones, work, mails, web] = [1, 2, 3, 4].map(|i| arg(c, i));
    serde_json::to_string(&dup_keys(kind, &phones, &work, &mails, &web)).unwrap()
}

pub(crate) fn dup_keys(
    kind: &str,
    phones: &str,
    work: &str,
    mails: &str,
    web: &str,
) -> Vec<String> {
    let mut keys = Vec::new();
    for s in [phones, work] {
        for n in s.split([',', ';', '/', '\n']).filter_map(phone) {
            keys.push(format!("phone:{n}"));
        }
    }
    for email in emails(mails) {
        keys.push(format!("email:{}", email.to_lowercase()));
    }
    if kind == "company"
        && let Some(host) = site(web)
    {
        keys.push(format!("site:{host}"));
    }
    // Set в JavaScript сохраняет порядок вставки.
    let mut seen = HashSet::new();
    keys.retain(|key| seen.insert(key.clone()));
    keys
}

pub(crate) fn person(raw: &str) -> String {
    let s = fold(raw);
    let mut words: Vec<_> = super::search::words(&s).collect();
    words.sort_unstable_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    words.join(" ")
}

pub(crate) fn company(raw: &str) -> String {
    const LEGAL: &[&str] = &[
        "ооо", "оао", "зао", "пао", "нао", "ао", "ип", "чп", "тоо", "нко", "ано", "фгуп", "гуп",
        "муп", "гк", "llc", "ltd", "inc", "gmbh", "llp", "plc", "corp", "co",
    ];
    let key = super::search::words(&fold(raw))
        .filter(|w| !LEGAL.contains(w))
        .collect::<Vec<_>>()
        .join(" ");
    if key.encode_utf16().nth(1).is_some() {
        key
    } else {
        String::new()
    }
}
