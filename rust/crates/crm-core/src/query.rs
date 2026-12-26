use crate::space;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
pub struct Page {
    pub limit: i64,
    pub offset: i64,
}
#[derive(Default)]
pub struct Query(HashMap<String, Vec<String>>);

// Number и parseInt в Node по-разному трактуют "1e2" и "10шт".
// Как StringToNumber в JavaScript, кроме пустой строки: её вызывающий решает сам.
// У 0x, 0o и 0b нет знака, из слов допустим только Infinity с регистром.
pub fn number(s: &str) -> Option<f64> {
    let s = s.trim_matches(space);
    let radix = match s.get(..2) {
        Some("0x" | "0X") => Some(16),
        Some("0b" | "0B") => Some(2),
        Some("0o" | "0O") => Some(8),
        _ => None,
    };
    if let Some(radix) = radix {
        let digits = &s[2..];
        if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
            return None;
        }
        return Some(digits.chars().fold(0.0, |n, c| {
            n * radix as f64 + c.to_digit(radix).unwrap() as f64
        }));
    }
    match s {
        "Infinity" | "+Infinity" => return Some(f64::INFINITY),
        "-Infinity" => return Some(f64::NEG_INFINITY),
        _ => {}
    }
    if !s
        .bytes()
        .all(|c| c.is_ascii_digit() || b"+-.eE".contains(&c))
    {
        return None;
    }
    s.parse::<f64>().ok()
}

#[test]
fn number_like_javascript() {
    for (raw, n) in [
        ("0x-5", None),
        ("0x+10", None),
        ("0b+1", None),
        ("inf", None),
        ("NaN", None),
        ("infinity", None),
        ("1_0", None),
        ("", None),
        (" 12 ", Some(12.0)),
        ("+5", Some(5.0)),
        ("-.5", Some(-0.5)),
        ("5.", Some(5.0)),
        ("1e3", Some(1000.0)),
        ("0x1F", Some(31.0)),
        ("0xFFFFFFFFFFFFFFFFF", Some(295147905179352825856.0)),
        ("-Infinity", Some(f64::NEG_INFINITY)),
    ] {
        assert_eq!(number(raw), n, "{raw}");
    }
}

pub fn positive(s: &str) -> Option<i64> {
    let n = number(s)?;
    (n.fract() == 0.0 && n > 0.0 && n < 9_007_199_254_740_992.).then_some(n as i64)
}

pub fn decimal(s: &str) -> Option<i64> {
    let s = s.trim_start_matches(space);
    let sign = usize::from(s.starts_with(['+', '-']));
    let end = sign + s[sign..].bytes().take_while(u8::is_ascii_digit).count();
    (end > sign).then(|| {
        s[..end].parse().unwrap_or(if s.starts_with('-') {
            i64::MIN
        } else {
            i64::MAX
        })
    })
}

impl Query {
    // Express берёт первые 1000 параметров.
    pub fn parse(raw: &str) -> Self {
        let mut query = Self::default();
        for (k, v) in url::form_urlencoded::parse(raw.as_bytes()).take(1000) {
            query
                .0
                .entry(k.into_owned())
                .or_default()
                .push(v.into_owned());
        }
        query
    }

    // В массовом действии Object.fromEntries оставляет последнее значение ключа.
    // Строка длиннее 30000 знаков обрезается: дальше условий доски не бывает.
    pub(crate) fn bulk(raw: &str) -> Self {
        let raw = match raw.encode_utf16().count() {
            0..=30000 => raw.to_owned(),
            _ => String::from_utf16_lossy(&raw.encode_utf16().take(30000).collect::<Vec<_>>()),
        };
        let raw = raw.strip_prefix('?').unwrap_or(&raw);
        let mut q = Self::default();
        for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
            q.0.insert(k.into_owned(), vec![v.into_owned()]);
        }
        q
    }
    pub fn string(&self, key: &str) -> String {
        self.0.get(key).map(|v| v.join(",")).unwrap_or_default()
    }
    pub fn decimal(&self, key: &str) -> i64 {
        decimal(&self.string(key)).unwrap_or_default()
    }
    pub(crate) fn repeated(&self, key: &str) -> bool {
        self.0.get(key).is_some_and(|v| v.len() > 1)
    }
    pub fn searching(&self) -> bool {
        ["q", "query"].iter().any(|&k| {
            self.0
                .get(k)
                .is_some_and(|v| v.len() > 1 || !v[0].is_empty())
        })
    }
    pub fn join_repeated(&mut self) {
        for (key, values) in &mut self.0 {
            // value(q,120) отвергает массив, даже если прочие параметры приводятся через String.
            if key == "q" {
                continue;
            }
            if values.len() > 1 {
                *values = vec![values.join(",")];
            }
        }
    }
    pub fn contains(&self, k: &str) -> bool {
        self.0.contains_key(k)
    }
    pub fn page(&self, default: i64, max: i64) -> Page {
        let limit = self.decimal("limit");
        Page {
            limit: if limit == 0 {
                default
            } else {
                limit.clamp(1, max)
            },
            offset: self.decimal("offset").max(0),
        }
    }
    pub fn list(&self, key: &str) -> Vec<String> {
        let mut seen = HashSet::new();
        self.string(key)
            .split(',')
            .map(|s| s.trim_matches(space))
            .filter(|s| !s.is_empty() && seen.insert(*s))
            .take(200)
            .map(str::to_owned)
            .collect()
    }
    pub fn numbers(&self, key: &str) -> Vec<f64> {
        self.list(key)
            .iter()
            .filter(|s| s.bytes().all(|c| c.is_ascii_digit()))
            .filter_map(|s| s.parse().ok())
            .collect()
    }
}

impl Query {
    pub fn single(&self, k: &str) -> &str {
        match self.0.get(k).map(Vec::as_slice) {
            Some([v]) => v,
            _ => "",
        }
    }
    pub fn text(&self, k: &str, max: usize) -> String {
        truncate(self.single(k).trim_matches(space), max)
    }
}
pub(crate) fn truncate(s: &str, n: usize) -> String {
    String::from_utf16_lossy(&s.encode_utf16().take(n).collect::<Vec<_>>())
}
pub(crate) fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())
}

pub(super) fn range(raw: &str) -> Option<(&str, &str)> {
    static ISO: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?-u)^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d{1,3})?Z$").unwrap()
    });
    let mut parts = raw.split('~').map(|s| if ISO.is_match(s) { s } else { "" });
    let from = parts.next().unwrap_or_default();
    let to = parts.next().unwrap_or_default();
    (!from.is_empty() || !to.is_empty()).then_some((from, to))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn query_limits_and_repeated_parameters() {
        let q = Query::parse("ids=01,1,1&state=done&state=all&limit=0&offset=-9");
        assert_eq!(q.single("state"), "");
        assert_eq!(q.string("state"), "done,all");
        assert_eq!(q.list("ids"), ["01", "1"]);
        assert_eq!(q.page(3000, 3000).limit, 3000);
        assert_eq!(q.page(3000, 3000).offset, 0);
        let raw = (1..=201)
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let q = Query::parse(&format!("ids=0,{raw}&limit=4000"));
        assert_eq!(q.list("ids").len(), 200);
        assert_eq!(q.page(50, 500).limit, 500);
        assert_eq!(q.page(3000, 3000).limit, 3000);
    }

    #[test]
    fn half_open_intervals() {
        assert_eq!(
            range("bad~2026-02-01T10:12:34.1Z"),
            Some(("", "2026-02-01T10:12:34.1Z"))
        );
        assert_eq!(
            range("2026-02-01T10:12:34Z~bad"),
            Some(("2026-02-01T10:12:34Z", ""))
        );
        assert_eq!(range("2026-02-01~2026-02-01T10:12:34.1111Z"), None);
    }

    #[test]
    fn express_numbers() {
        let q = Query::parse("ids=3,7,3&ids=x,2&limit=-4&offset=+12foo");
        assert_eq!(q.numbers("ids"), [3., 7., 2.]);
        assert_eq!(q.page(50, 500).limit, 1);
        assert_eq!(q.page(50, 500).offset, 12);
        assert_eq!(positive("0x10"), Some(16));
        assert_eq!(positive("1foo"), None);
        assert!(Query::parse("%71=abc").searching());
    }
}
