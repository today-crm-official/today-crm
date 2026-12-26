//! У этих обработчиков массив и объект вместо скаляра означают неверный тип.
//! Проверяем весь синтаксис, но не сохраняем ни их элементы, ни неизвестные поля.
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::fmt;

pub(crate) struct Fields(pub &'static [&'static str]);
struct Scalar;

impl<'de> Visitor<'de> for Fields {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("объект")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if self.0.contains(&key.as_str()) {
                out.insert(key, map.next_value_seed(Scalar)?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(Value::Object(out))
    }
}
impl<'de> DeserializeSeed<'de> for Scalar {
    type Value = Value;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for Scalar {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("значение JSON")
    }
    fn visit_str<E>(self, s: &str) -> Result<Value, E> {
        Ok(Value::String(s.into()))
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::from(v))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::from(v))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(Value::from(v))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
        while a.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Value::Array(Vec::new()))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Value, A::Error> {
        while m.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Value::Object(serde_json::Map::new()))
    }
}

pub(crate) fn select(text: &str, names: &'static [&'static str]) -> serde_json::Result<Value> {
    use serde::Deserializer;
    let mut de = serde_json::Deserializer::from_str(text);
    let out = de.deserialize_map(Fields(names))?;
    de.end()?;
    Ok(out)
}

// У list_leads лишние аргументы не участвуют ни в запросе, ни в ответе.
// Сохраняем исходную запись остальных полей, включая дубликаты и числа.
// Смещения берём у штатного парсера после проверки всего документа.
fn members<'a>(object: &'a str, mut visit: impl FnMut(&str, &'a str, &'a str)) -> Option<()> {
    let mut rest = object.trim_start().strip_prefix('{')?.trim_start();
    while !rest.starts_with('}') {
        let start = rest;
        let mut keys = serde_json::Deserializer::from_str(rest).into_iter::<String>();
        let key = keys.next()?.ok()?;
        rest = rest[keys.byte_offset()..]
            .trim_start()
            .strip_prefix(':')?
            .trim_start();
        let mut values = serde_json::Deserializer::from_str(rest).into_iter::<IgnoredAny>();
        values.next()?.ok()?;
        let (value, tail) = rest.split_at(values.byte_offset());
        visit(&key, value, &start[..start.len() - tail.len()]);
        rest = tail.trim_start();
        if let Some(after) = rest.strip_prefix(',') {
            rest = after.trim_start();
        }
    }
    Some(())
}
fn member<'a>(object: &'a str, name: &str) -> Option<&'a str> {
    let mut out = None;
    members(object, |k, v, _| {
        if k == name {
            out = Some(v)
        }
    })?;
    out
}

pub(super) fn compact(raw: &[u8], catalog: &crate::mcp::Catalog) -> Option<Vec<u8>> {
    let source = std::str::from_utf8(raw).ok()?;
    let text = source.strip_prefix('\u{feff}').unwrap_or(source);
    serde_json::from_str::<IgnoredAny>(text).ok()?;
    if member(text, "method")? != r#""tools/call""# {
        return None;
    }
    let params = member(text, "params")?;
    if member(params, "name")? != r#""list_leads""# {
        return None;
    }
    let args = member(params, "arguments")?;
    let names = catalog.lead_arguments()?;
    let offset = args.as_ptr() as usize - source.as_ptr() as usize;
    let mut out = source.as_bytes()[..offset].to_vec();
    out.push(b'{');
    members(args, |key, _, entry| {
        if names.contains_key(key) {
            if out.len() > offset + 1 {
                out.push(b',');
            }
            out.extend_from_slice(entry.as_bytes());
        }
    })?;
    out.push(b'}');
    out.extend_from_slice(&raw[offset + args.len()..]);
    (out.len() <= super::SHORT).then_some(out)
}
