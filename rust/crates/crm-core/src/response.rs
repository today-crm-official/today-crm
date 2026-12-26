use crate::{auth::JsonResponse, query::Page};
use rusqlite::{Result, Row, types::ValueRef};
use serde::Serialize;
use serde_json::{Value, json};
use std::io::{self, Write};

pub const SEARCH_BODY_LIMIT: usize = 16 * 1024 * 1024;
pub(crate) const WIDE_ROWS: usize = 256;

#[derive(Debug, thiserror::Error)]
#[error("Широкая страница требует исходного обработчика")]
pub(crate) struct WidePage;

// Помимо текста SQLite в процессе живут карты полей, индекс и растущий JSON.
// Предел кадра проверяем отдельно после маскирования и сериализации.
pub(crate) fn page_objects(search: bool) -> impl FnMut(&Row<'_>) -> Result<Value> {
    let mut left = 12 * 1024 * 1024usize;
    move |row| {
        if search {
            for i in 0..row.as_ref().column_count() {
                let v = row.get_ref(i)?;
                let len = match v {
                    // Один управляющий символ может развернуться в шесть
                    // байт JSON. Кавычки и обратная косая черта удваиваются.
                    ValueRef::Text(s) => {
                        s.len()
                            + s.iter()
                                .map(|b| match b {
                                    b'"' | b'\\' => 1,
                                    0..=31 => 5,
                                    _ => 0,
                                })
                                .sum::<usize>()
                    }
                    ValueRef::Blob(b) => b.len() * 4,
                    _ => 8,
                };
                // До копирования следующего поля оставляем место и для самих
                // колонок. На доске суммарное число карточек зависит от этапов.
                left = left.checked_sub(32 + len).ok_or_else(|| {
                    rusqlite::Error::FromSqlConversionFailure(i, v.data_type(), Box::new(WidePage))
                })?;
            }
        }
        object(row)
    }
}

// Значение столбца, как его видит JavaScript.
pub(crate) fn cell(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) if n.unsigned_abs() < (1 << 53) => Value::from(n),
        ValueRef::Integer(n) => Value::from(n as f64),
        ValueRef::Real(n) => Value::from(n),
        ValueRef::Text(s) => Value::from(String::from_utf8_lossy(s).into_owned()),
        ValueRef::Blob(b) => json!({"type":"Buffer","data":b}),
    }
}

// Порядок столбцов совпадает с better-sqlite3 и определяет ETag.
pub fn object(row: &Row<'_>) -> Result<Value> {
    let mut obj = serde_json::Map::with_capacity(row.as_ref().column_count());
    for (i, key) in row.as_ref().column_names().into_iter().enumerate() {
        obj.insert(key.to_owned(), cell(row.get_ref(i)?));
    }
    Ok(Value::Object(obj))
}

// Content-Length и слабый ETag зависят и от записи чисел (1 вместо 1.0).
struct Js;
impl serde_json::ser::Formatter for Js {
    fn write_f64<W: ?Sized + Write>(&mut self, w: &mut W, n: f64) -> io::Result<()> {
        w.write_all(ryu_js::Buffer::new().format(n).as_bytes())
    }
}
pub fn json_bytes(value: impl Serialize) -> Vec<u8> {
    let mut bytes = Vec::new();
    value
        .serialize(&mut serde_json::Serializer::with_formatter(&mut bytes, Js))
        .expect("Ответ CRM состоит из данных JSON");
    bytes
}

pub(crate) fn stringify(value: impl Serialize) -> String {
    String::from_utf8(json_bytes(value)).expect("JSON в UTF-8")
}
pub fn ok(value: impl Serialize) -> JsonResponse {
    JsonResponse::new(200, stringify(value))
}

pub fn error(status: u16, message: &str) -> JsonResponse {
    JsonResponse::new(status, json!({"error":message}).to_string())
}
pub fn forbidden() -> JsonResponse {
    error(403, "Нет прав на это действие")
}
// При удвоении Vec под жёстким лимитом адресного пространства одновременно
// нужны старый и новый буферы. Для широкой выдачи измеряем тот же JSON
// без копирования и один раз запрашиваем ровно нужное число байт.
pub(crate) fn wide_json(value: &impl Serialize) -> Result<JsonResponse> {
    struct Size(usize);
    impl Write for Size {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0 += data.len();
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut size = Size(0);
    value
        .serialize(&mut serde_json::Serializer::with_formatter(&mut size, Js))
        .expect("Ответ CRM состоит из данных JSON");
    let mut bytes = Vec::new();
    if size.0 > SEARCH_BODY_LIMIT || bytes.try_reserve_exact(size.0).is_err() {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(WidePage),
        ));
    }
    value
        .serialize(&mut serde_json::Serializer::with_formatter(&mut bytes, Js))
        .expect("Ответ CRM состоит из данных JSON");
    Ok(JsonResponse::new(
        200,
        String::from_utf8(bytes).expect("JSON в UTF-8"),
    ))
}

pub(crate) fn list_page(
    items: Vec<Value>,
    total: i64,
    page: Page,
    search: bool,
) -> Result<JsonResponse> {
    if !search || items.len() < WIDE_ROWS {
        return Ok(page_response(items, total, Some(page)));
    }
    Ok(page_headers(
        wide_json(&items)?,
        items.len() as i64,
        total,
        Some(page),
    ))
}

pub fn page_response(items: Vec<Value>, total: i64, page: Option<Page>) -> JsonResponse {
    let n = items.len() as i64;
    page_headers(ok(Value::Array(items)), n, total, page)
}
fn page_headers(mut res: JsonResponse, n: i64, total: i64, page: Option<Page>) -> JsonResponse {
    res.headers.insert("x-total-count", total.to_string());
    res.headers
        .insert("access-control-expose-headers", "X-Total-Count".into());
    if let Some(page) = page
        && page.offset.saturating_add(n) < total
    {
        res.headers
            .insert("x-next-offset", (page.offset + n).to_string());
    }
    res
}

#[test]
fn js_number_and_duplicate_key_order() -> Result<()> {
    let db = rusqlite::Connection::open_in_memory()?;
    let item = db.query_row("SELECT 1.0 a, 1e-7 b, 2.0 a, 1e-6 c, 1e21 d", [], object)?;
    assert_eq!(ok(item).body, r#"{"a":2,"b":1e-7,"c":0.000001,"d":1e+21}"#);
    Ok(())
}
