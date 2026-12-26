//! Node 26 использует Unicode 17. У regex-syntax 0.8.12 таблицы 16, у Rust 1.100 — 18.
//! Разности получены сравнением всех скалярных значений.
use super::{LazyLock, Regex};
const L: &str = r"\u{88f}\u{c5c}\u{cdc}\u{a7ce}-\u{a7cf}\u{a7d2}\u{a7d4}\u{a7f1}\u{10940}-\u{10959}\u{10ec5}-\u{10ec7}\u{11db0}-\u{11ddb}\u{16ea0}-\u{16eb8}\u{16ebb}-\u{16ed3}\u{16ff2}-\u{16ff3}\u{187f8}-\u{187ff}\u{18d09}-\u{18d1e}\u{18d80}-\u{18df2}\u{1e6c0}-\u{1e6de}\u{1e6e0}-\u{1e6e2}\u{1e6e4}-\u{1e6e5}\u{1e6e7}-\u{1e6ed}\u{1e6f0}-\u{1e6f4}\u{1e6fe}-\u{1e6ff}\u{2b73a}-\u{2b73f}\u{2cea2}-\u{2cead}\u{323b0}-\u{33479}";
const N: &str = r"\u{11de0}-\u{11de9}\u{16ff4}-\u{16ff6}";
const M: &str = r"\u{1acf}-\u{1add}\u{1ae0}-\u{1aeb}\u{10efa}-\u{10efb}\u{11b60}-\u{11b67}\u{1e6e3}\u{1e6e6}\u{1e6ee}-\u{1e6ef}\u{1e6f5}";
const CASED: &str =
    r"\u{a7ce}-\u{a7cf}\u{a7d2}\u{a7d4}\u{a7f1}\u{16ea0}-\u{16eb8}\u{16ebb}-\u{16ed3}";
const CASE_IGNORABLE: &str = r"\u{1acf}-\u{1add}\u{1ae0}-\u{1aeb}\u{a7f1}\u{10ec5}\u{10efa}-\u{10efb}\u{11b60}\u{11b62}-\u{11b64}\u{11b66}\u{11dd9}\u{16ff2}-\u{16ff3}\u{1e6e3}\u{1e6e6}\u{1e6ee}-\u{1e6ef}\u{1e6f5}\u{1e6ff}";

pub(super) static OTHER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"[^\p{{L}}\p{{N}}{L}{N}]+")).unwrap());
fn has(r: &Regex, c: char) -> bool {
    r.is_match(c.encode_utf8(&mut [0; 4]))
}
pub(crate) fn letter(c: char) -> bool {
    static R: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"[\p{{L}}{L}]")).unwrap());
    has(&R, c)
}
pub(crate) fn number(c: char) -> bool {
    static R: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"[\p{{N}}{N}]")).unwrap());
    has(&R, c)
}
pub(super) fn mark(c: char) -> bool {
    static R: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"[\p{{M}}{M}]")).unwrap());
    has(&R, c)
}
fn cased(mut chars: impl Iterator<Item = char>) -> bool {
    static IGNORE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"[\p{{Case_Ignorable}}{CASE_IGNORABLE}]")).unwrap());
    static CASE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"[\p{{Cased}}{CASED}--\u{{295}}]")).unwrap());
    chars
        .find(|&c| !has(&IGNORE, c))
        .is_some_and(|c| has(&CASE, c))
}
pub(crate) fn lower(s: &str) -> String {
    if !s.contains(['Σ', '\u{a7dd}', '\u{a7e2}', '\u{ab6c}', '\u{ab6d}'])
        && !s.chars().any(|c| ('\u{1df40}'..='\u{1df7f}').contains(&c))
    {
        return s.to_lowercase();
    }
    let mut out = String::new();
    for (i, c) in s.char_indices() {
        match c {
            'Σ' if cased(s[..i].chars().rev()) && !cased(s[i + c.len_utf8()..].chars()) => {
                out.push('ς')
            }
            '\u{a7dd}' | '\u{a7e2}' | '\u{ab6c}' | '\u{ab6d}' | '\u{1df40}'..='\u{1df7f}' => {
                out.push(c)
            }
            _ => out.extend(c.to_lowercase()),
        }
    }
    out
}
