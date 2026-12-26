//! Параметры v4 вида `filter[price][from]=1`, `filter[id][]=2`. Разбор повторяет
//! `parseV4Query`: ответ зависит от порядка ключей и от смены формы значения, а
//! приведение массива к строке и числу — как в JavaScript.
use crate::{query::number, space};
use chrono::{DateTime, SecondsFormat};
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::{borrow::Cow, collections::BTreeMap, ops::Index};
use url::form_urlencoded::parse;

const SAFE: f64 = 9_007_199_254_740_992.;
/// Самое позднее время фильтров: 1 января 2100 года.
const LAST_TIME: f64 = 4_102_444_800.;
/// Массив с дыркой `a[]=1&a[4000000000]=2` Node превращает в строку из миллиардов
/// запятых и падает. Число и дата из такого значения всё равно не получаются.
const LONGEST: u32 = 10_000;

#[derive(Default)]
pub enum Arg {
    #[default]
    None,
    Text(String),
    Tree(Tree),
}

#[derive(Default)]
pub struct Tree {
    list: bool,
    // Числовые ключи объект JavaScript перебирает первыми и по возрастанию.
    items: BTreeMap<u32, Arg>,
    named: IndexMap<String, Arg>,
}

static NONE: Arg = Arg::None;

fn slot(key: &str) -> Option<u32> {
    let n = key.parse::<u32>().ok().filter(|n| *n < u32::MAX)?;
    (n.to_string() == key).then_some(n)
}

impl Tree {
    fn entry(&mut self, key: &str) -> &mut Arg {
        match slot(key) {
            Some(n) => self.items.entry(n).or_default(),
            None => self.named.entry(key.to_owned()).or_default(),
        }
    }
    fn push(&mut self, value: Arg) {
        let next = self.items.last_key_value().map_or(0, |(n, _)| n + 1);
        self.items.insert(next, value);
    }
    fn values(&self) -> impl Iterator<Item = &Arg> {
        let named = self.named.values().filter(|_| !self.list);
        self.items.values().chain(named)
    }
}

// Имя и части в квадратных скобках; любая другая форма ключа не читается.
fn path(key: &str) -> Option<Vec<&str>> {
    let at = key.find(['[', ']']).unwrap_or(key.len());
    let (name, mut rest) = key.split_at(at);
    let mut parts = vec![name];
    while !rest.is_empty() {
        let (part, tail) = rest.strip_prefix('[')?.split_once(']')?;
        if part.contains('[') {
            return None;
        }
        parts.push(part);
        rest = tail;
    }
    let reserved = |part: &&str| matches!(*part, "__proto__" | "constructor" | "prototype");
    (!name.is_empty() && parts.len() <= 6 && !parts.iter().any(reserved)).then_some(parts)
}

impl Arg {
    pub fn parse(raw: &str) -> Self {
        let mut out = Tree::default();
        for (key, value) in parse(raw.strip_prefix('?').unwrap_or(raw).as_bytes()) {
            let Some(parts) = path(&key) else {
                continue;
            };
            let mut node = &mut out;
            for (i, part) in parts.iter().enumerate() {
                if part.is_empty() {
                    break;
                }
                let next = node.entry(part);
                if i + 1 == parts.len() {
                    *next = Arg::Text(value.into_owned());
                    break;
                }
                if parts[i + 1].is_empty() && i + 2 == parts.len() {
                    if !matches!(next, Arg::Tree(tree) if tree.list) {
                        let mut list = Tree {
                            list: true,
                            ..Tree::default()
                        };
                        match std::mem::take(next) {
                            Arg::None => {}
                            old => list.push(old),
                        }
                        *next = Arg::Tree(list);
                    }
                    if let Arg::Tree(tree) = next {
                        tree.push(Arg::Text(value.into_owned()));
                    }
                    break;
                }
                if !matches!(next, Arg::Tree(_)) {
                    *next = Arg::Tree(Tree::default());
                }
                let Arg::Tree(tree) = next else { break };
                node = tree;
            }
        }
        Self::Tree(out)
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
    pub fn is_tree(&self) -> bool {
        matches!(self, Self::Tree(_))
    }
    pub fn is_list(&self) -> bool {
        matches!(self, Self::Tree(tree) if tree.list)
    }
    /// Только строка: массив и объект — не текст фильтра.
    pub fn text(&self) -> &str {
        match self {
            Self::Text(s) => s,
            _ => "",
        }
    }
    pub fn is_text(&self) -> bool {
        matches!(self, Self::Text(_))
    }
    /// Первое заданное из двух, как `??`.
    pub fn or<'a>(&'a self, other: &'a Arg) -> &'a Arg {
        if self.is_none() { other } else { self }
    }
    /// Первое непустое из двух, как `||`.
    pub fn filled<'a>(&'a self, other: &'a Arg) -> &'a Arg {
        match self {
            Self::None => other,
            Self::Text(s) if s.is_empty() => other,
            _ => self,
        }
    }

    /// `String(value)`.
    pub fn string(&self) -> Cow<'_, str> {
        match self {
            Self::None => "undefined".into(),
            Self::Text(s) => s.into(),
            Self::Tree(tree) if tree.list => {
                let length = tree.items.last_key_value().map_or(0, |(n, _)| n + 1);
                if length > LONGEST {
                    return "NaN".into();
                }
                (0..length)
                    .map(|n| match tree.items.get(&n) {
                        None | Some(Self::None) => "".into(),
                        Some(item) => item.string(),
                    })
                    .collect::<Vec<_>>()
                    .join(",")
                    .into()
            }
            Self::Tree(_) => "[object Object]".into(),
        }
    }

    /// `Number(value)`; `None` — NaN.
    pub fn number(&self) -> Option<f64> {
        if self.is_none() {
            return None;
        }
        let s = self.string();
        let s = s.trim_matches(space);
        if s.is_empty() { Some(0.) } else { number(s) }
    }

    /// Целое от 1 до 2^53, как номера записей и страниц.
    pub fn positive(&self) -> Option<i64> {
        self.number()
            .filter(|n| n.fract() == 0. && *n > 0. && *n < SAFE)
            .map(|n| n as i64)
    }

    /// Номер одной записи: только строка из цифр.
    pub fn one_id(&self) -> Option<i64> {
        crate::query::digits(self.text())
            .then(|| self.positive())
            .flatten()
    }

    fn list(&self) -> Vec<Cow<'_, str>> {
        match self {
            Self::None => vec![],
            Self::Text(s) => s.split(',').map(Cow::from).collect(),
            Self::Tree(tree) => tree.values().map(Self::string).collect(),
        }
    }
    pub fn strings(&self) -> Vec<String> {
        self.list()
            .iter()
            .map(|s| s.trim_matches(space).to_owned())
            .filter(|s| !s.is_empty())
            .collect()
    }
    pub fn ids(&self) -> Vec<i64> {
        self.list()
            .iter()
            .filter_map(|s| crate::query::positive(s))
            .collect()
    }
    pub fn values(&self) -> impl Iterator<Item = &Arg> {
        self.tree().into_iter().flat_map(Tree::values)
    }
    fn tree(&self) -> Option<&Tree> {
        match self {
            Self::Tree(tree) => Some(tree),
            _ => None,
        }
    }
    /// `Object.entries`: у массива ключи — номера строк и имена.
    pub fn entries(&self) -> Vec<(Cow<'_, str>, &Arg)> {
        let Some(tree) = self.tree() else {
            return vec![];
        };
        let items = tree.items.iter().map(|(n, v)| (n.to_string().into(), v));
        let named = tree.named.iter().map(|(k, v)| (k.as_str().into(), v));
        items.chain(named).collect()
    }

    fn time(&self) -> Option<DateTime<chrono::Utc>> {
        let n = self.number().filter(|n| (0. ..=LAST_TIME).contains(n))?;
        DateTime::from_timestamp_millis((n * 1000.) as i64)
    }
    /// Время фильтра в виде столбцов базы.
    pub fn sql_time(&self) -> Option<String> {
        Some(self.time()?.format("%Y-%m-%d %H:%M:%S").to_string())
    }
    /// Промежуток `от~до` для общих построителей списков.
    pub fn range(&self) -> String {
        let iso = |v: &Self| {
            v.time()
                .map(|t| t.to_rfc3339_opts(SecondsFormat::Millis, true))
                .unwrap_or_default()
        };
        let (from, to) = if self.is_tree() {
            (iso(&self["from"]), iso(&self["to"]))
        } else {
            (iso(self), iso(self))
        };
        if from.is_empty() && to.is_empty() {
            String::new()
        } else {
            format!("{from}~{to}")
        }
    }

    pub fn json(&self) -> Value {
        match self {
            Self::None => Value::Null,
            Self::Text(s) => json!(s),
            Self::Tree(tree) if tree.list => tree.values().map(Self::json).collect(),
            Self::Tree(_) => Value::Object(
                self.entries()
                    .into_iter()
                    .map(|(k, v)| (k.into_owned(), v.json()))
                    .collect(),
            ),
        }
    }
}

impl Index<&str> for Arg {
    type Output = Arg;
    fn index(&self, key: &str) -> &Arg {
        let Self::Tree(tree) = self else {
            return &NONE;
        };
        match slot(key) {
            Some(n) => tree.items.get(&n),
            None => tree.named.get(key),
        }
        .unwrap_or(&NONE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Ожидания записаны с ответов прежнего сервера Node.
    #[test]
    fn shapes_match_node() {
        for (raw, out) in [
            ("a=1&a=2", json!({"a":"2"})),
            ("a=1&a[]=2", json!({"a":["1","2"]})),
            ("a[]=1&a=2", json!({"a":"2"})),
            ("a=1&a[b]=2", json!({"a":{"b":"2"}})),
            ("a[b]=1&a[]=2", json!({"a":[{"b":"1"},"2"]})),
            ("a[]=1&a[0]=2&a[2]=3", json!({"a":["2","3"]})),
            ("a[][b]=1", json!({"a":{}})),
            (
                "a[z]=1&a[10]=2&a[9]=3&a[01]=4",
                json!({"a":{"9":"3","10":"2","z":"1","01":"4"}}),
            ),
            ("a[b=1&]=2&=3&[a]=4&a]=5&a[b]c=6", json!({})),
            ("a[__proto__][x]=1&a[constructor]=1", json!({})),
            (
                "a[1][2][3][4][5]=x&a[1][2][3][4][5][6]=y",
                json!({"a":{"1":{"2":{"3":{"4":{"5":"x"}}}}}}),
            ),
            ("?a=1", json!({"a":"1"})),
        ] {
            assert_eq!(Arg::parse(raw).json().to_string(), out.to_string(), "{raw}");
        }
    }

    #[test]
    fn conversions_match_javascript() {
        let a = Arg::parse("n[]=5&s=1, 2,x,,-3&o[b]=7&o[1]=8&e=&t[to]=0&l[]=1&l[]=2&h[]=1&h[2]=3");
        assert_eq!(a["n"].number(), Some(5.));
        assert_eq!(a["s"].ids(), [1, 2]);
        assert_eq!(a["s"].strings(), ["1", "2", "x", "-3"]);
        assert_eq!(a["o"].ids(), [8, 7]);
        assert_eq!(a["o"].number(), None);
        assert_eq!(a["e"].number(), Some(0.));
        assert_eq!(a["нет"].number(), None);
        assert_eq!(a["t"].range(), "~1970-01-01T00:00:00.000Z");
        assert_eq!(a["l"].string(), "1,2");
        assert_eq!(a["h"].string(), "1,,3");
        assert_eq!(a["l"].range(), "");
        let wide = Arg::parse("a[]=1&a[4000000000]=2");
        assert_eq!(wide["a"].number(), None);
    }
}
