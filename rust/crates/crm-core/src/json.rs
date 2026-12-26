//! Чтение JSON по правилам JavaScript там, где serde_json строже.
use serde_json::Value;
use std::borrow::Cow;

/// Половинки суррогатных пар («\ud83d» от обрезанного эмодзи) JSON.parse принимает, serde — нет.
/// Они заменяются знаком U+FFFD: его же записал бы в базу better-sqlite3. Байты вне UTF-8 тоже.
pub fn mend(bytes: &[u8]) -> Cow<'_, [u8]> {
    let text = match String::from_utf8_lossy(bytes) {
        Cow::Borrowed(_) => Cow::Borrowed(bytes),
        Cow::Owned(s) => Cow::Owned(s.into_bytes()),
    };
    match halves(&text) {
        Some(mended) => Cow::Owned(mended),
        None => text,
    }
}

/// JSON.parse. Число за пределом double и вложенность глубже 128 — ошибка, хотя V8 их принимает.
pub fn parse(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice(bytes)
        .or_else(|_| serde_json::from_slice(&mend(bytes)))
        .ok()
}

/// JSON из базы. Node записывал обрезанный эмодзи половинкой пары, и такая строка не должна закрывать весь ответ.
pub fn stored(raw: &str) -> rusqlite::Result<Value> {
    parse(raw.as_bytes()).ok_or(rusqlite::Error::InvalidQuery)
}

/// None — непарных половинок нет.
fn halves(bytes: &[u8]) -> Option<Vec<u8>> {
    let code = |at: usize| -> Option<u16> {
        let part = bytes.get(at..at + 6)?;
        (part.starts_with(b"\\u"))
            .then(|| std::str::from_utf8(&part[2..]).ok())
            .flatten()
            .and_then(|hex| u16::from_str_radix(hex, 16).ok())
    };
    let mut out = Vec::with_capacity(bytes.len());
    let mut changed = false;
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'\\' {
            out.push(bytes[at]);
            at += 1;
            continue;
        }
        match code(at) {
            Some(0xd800..=0xdbff) if matches!(code(at + 6), Some(0xdc00..=0xdfff)) => {
                out.extend(&bytes[at..at + 12]);
                at += 12;
            }
            Some(0xd800..=0xdfff) => {
                out.extend(b"\\ufffd");
                changed = true;
                at += 6;
            }
            // Экранирование берётся парой: в «\\\\ud83d» это обратная черта и обычный текст.
            _ => {
                out.extend(bytes[at..].iter().take(2));
                at += 2;
            }
        }
    }
    changed.then_some(out)
}

#[test]
fn half_of_a_surrogate_pair_is_replaced() {
    let v = parse(br#"["\ud83d!","\ud83d\ude00","\\ud83d","\udc00\ud83d"]"#).unwrap();
    assert_eq!(
        v,
        serde_json::json!(["\u{fffd}!", "😀", "\\ud83d", "\u{fffd}\u{fffd}"])
    );
    assert_eq!(parse(b"\"\xff\""), Some("\u{fffd}".into()));
    assert_eq!(parse(b"{oops"), None);
    assert_eq!(stored(r#""\ud83d""#).unwrap(), "\u{fffd}");
    assert!(stored("").is_err());
}
