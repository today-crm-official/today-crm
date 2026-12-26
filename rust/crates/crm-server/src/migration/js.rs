//! Значения JSON по правилам JavaScript: файлы выгрузки и адреса запросов должны совпадать с Node.
use serde::Serialize;
use serde_json::{
    Map, Value,
    ser::{CompactFormatter, Formatter, PrettyFormatter, Serializer},
};
use std::io::{self, Write};

const NULL: Value = Value::Null;
// Больше этого целые в JavaScript уже не точны: JSON.parse округляет их до double.
const SAFE: u64 = 1 << 53;

pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// a || b || …: первое истинное значение, иначе последнее.
pub fn or<'a>(items: &[&'a Value]) -> &'a Value {
    items
        .iter()
        .find(|v| truthy(v))
        .or(items.last())
        .copied()
        .unwrap_or(&NULL)
}

/// a ?? b
pub fn coalesce<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if a.is_null() { b } else { a }
}

/// String(v)
pub fn string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(_) => "[object Object]".into(),
        Value::Array(a) => join(a.iter(), ","),
        _ => compact(v),
    }
}

/// Array.prototype.join: null и undefined — пустая строка.
pub fn join<'a>(items: impl Iterator<Item = &'a Value>, by: &str) -> String {
    items
        .map(|v| {
            if v.is_null() {
                String::new()
            } else {
                string(v)
            }
        })
        .collect::<Vec<_>>()
        .join(by)
}

/// Number(v). Отсутствующее поле (undefined) вызывающий отличает сам: оно NaN, а null — ноль.
pub fn number(v: &Value) -> f64 {
    let text = |s: &str| {
        if s.trim_matches(crm_core::space).is_empty() {
            0.
        } else {
            crm_core::query::number(s).unwrap_or(f64::NAN)
        }
    };
    match v {
        Value::Null => 0.,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => text(s),
        Value::Array(_) => text(&string(v)),
        Value::Object(_) => f64::NAN,
    }
}

/// Number(obj[key]) с NaN для отсутствующего поля.
pub fn number_at(obj: &Value, key: &str) -> f64 {
    obj.get(key).map_or(f64::NAN, number)
}

/// Числом в JSON, целое — без дробной части.
pub fn json_number(n: f64) -> Value {
    if n.fract() == 0. && n.abs() < SAFE as f64 {
        Value::from(n as i64)
    } else {
        Value::from(n)
    }
}

/// text.slice(0, n) в единицах UTF-16.
pub fn slice(text: &str, n: usize) -> String {
    if text.len() <= n {
        return text.to_owned();
    }
    String::from_utf16_lossy(&text.encode_utf16().take(n).collect::<Vec<_>>())
}

pub fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

pub fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// Object.entries: у массива ключи — номера. PHP отдаёт пустой объект как [].
pub fn entries(v: &Value) -> Vec<(String, &Value)> {
    match v {
        Value::Object(o) => o.iter().map(|(k, v)| (k.clone(), v)).collect(),
        Value::Array(a) => a
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v))
            .collect(),
        _ => vec![],
    }
}

/// Объект без полей undefined: JSON.stringify их опускает.
pub fn object<const N: usize>(fields: [(&str, Option<Value>); N]) -> Value {
    let mut out = Map::with_capacity(N);
    for (key, value) in fields {
        if let Some(value) = value {
            out.insert(key.into(), value);
        }
    }
    Value::Object(out)
}

/// encodeURIComponent
pub fn encode(text: &str) -> String {
    use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
    const KEEP: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'!')
        .remove(b'~')
        .remove(b'*')
        .remove(b'\'')
        .remove(b'(')
        .remove(b')');
    utf8_percent_encode(text, KEEP).to_string()
}

// --- запись ---

// Числа по правилам JavaScript поверх любого вида записи.
struct Js<F>(F);
fn number_text(n: f64) -> String {
    ryu_js::Buffer::new().format(n).to_owned()
}
macro_rules! same {
    ($($name:ident($($arg:ident: $ty:ty),*)),* $(,)?) => {
        $(fn $name<W: ?Sized + Write>(&mut self, w: &mut W $(, $arg: $ty)*) -> io::Result<()> {
            self.0.$name(w $(, $arg)*)
        })*
    };
}
impl<F: Formatter> Formatter for Js<F> {
    fn write_f64<W: ?Sized + Write>(&mut self, w: &mut W, n: f64) -> io::Result<()> {
        w.write_all(number_text(n).as_bytes())
    }
    fn write_u64<W: ?Sized + Write>(&mut self, w: &mut W, n: u64) -> io::Result<()> {
        if n > SAFE {
            return self.write_f64(w, n as f64);
        }
        self.0.write_u64(w, n)
    }
    fn write_i64<W: ?Sized + Write>(&mut self, w: &mut W, n: i64) -> io::Result<()> {
        if n.unsigned_abs() > SAFE {
            return self.write_f64(w, n as f64);
        }
        self.0.write_i64(w, n)
    }
    same!(
        begin_array(),
        end_array(),
        begin_array_value(first: bool),
        end_array_value(),
        begin_object(),
        end_object(),
        begin_object_key(first: bool),
        end_object_key(),
        begin_object_value(),
        end_object_value(),
    );
}

/// JSON.stringify(v)
pub fn write_compact(w: impl Write, v: &impl Serialize) -> io::Result<()> {
    v.serialize(&mut Serializer::with_formatter(w, Js(CompactFormatter)))
        .map_err(io::Error::from)
}
/// JSON.stringify(v, null, 1)
pub fn write_pretty(w: impl Write, v: &impl Serialize) -> io::Result<()> {
    let format = Js(PrettyFormatter::with_indent(b" "));
    v.serialize(&mut Serializer::with_formatter(w, format))
        .map_err(io::Error::from)
}
pub fn compact(v: &impl Serialize) -> String {
    let mut out = vec![];
    // Запись в память не отказывает, а serde_json пишет только UTF-8.
    let _ = write_compact(&mut out, v);
    String::from_utf8(out).unwrap_or_default()
}

// --- чтение ---

/// JSON.parse вместе с порядком ключей.
pub fn parse(bytes: &[u8]) -> Option<Value> {
    crm_core::json::parse(bytes).map(order)
}

// Ключи-номера JavaScript перечисляет первыми, по возрастанию.
fn order(v: Value) -> Value {
    let index = |k: &str| {
        (k == "0" || (!k.starts_with('0') && digits(k)))
            .then(|| k.parse::<u64>().ok())
            .flatten()
            .filter(|n| *n < u64::from(u32::MAX))
    };
    match v {
        Value::Array(a) => Value::Array(a.into_iter().map(order).collect()),
        Value::Object(map) => {
            let mut out: Map<String, Value> = map.into_iter().map(|(k, v)| (k, order(v))).collect();
            if out.keys().any(|k| index(k).is_some()) {
                let mut items: Vec<_> = out.into_iter().collect();
                // сортировка устойчивая: остальные ключи остаются в порядке появления
                items.sort_by_key(|(k, _)| index(k).unwrap_or(u64::MAX));
                out = items.into_iter().collect();
            }
            Value::Object(out)
        }
        v => v,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_is_written_like_javascript() {
        let v = parse(br#"{"b":1.0,"10":1e21,"2":[],"a":{},"n":12345678901234567890,"z":-0.0}"#);
        assert_eq!(
            compact(&v.unwrap()),
            r#"{"2":[],"10":1e+21,"b":1,"a":{},"n":12345678901234567000,"z":0}"#
        );
        let mut out = vec![];
        write_pretty(&mut out, &json!({"a":[1,{"b":0.5}],"c":[],"d":{}})).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "{\n \"a\": [\n  1,\n  {\n   \"b\": 0.5\n  }\n ],\n \"c\": [],\n \"d\": {}\n}"
        );
    }

    #[test]
    fn values_follow_javascript() {
        assert_eq!(number(&json!("")), 0.);
        assert_eq!(number(&json!([])), 0.);
        assert_eq!(number(&json!(["7"])), 7.);
        assert!(number(&json!("7a")).is_nan());
        assert!(number_at(&json!({}), "x").is_nan());
        assert_eq!(string(&json!([1, null, "x"])), "1,,x");
        assert!(truthy(&json!([])) && !truthy(&json!(0)) && !truthy(&json!("")));
        assert_eq!(encode("a b/я'(!)*~"), "a%20b%2F%D1%8F'(!)*~");
        assert_eq!(slice("привет", 3), "при");
    }
}
