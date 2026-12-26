//! Загрузка таблиц через агента. Агент присылает строки
//! кусками, «план» считает в снимке базы и ничего не пишет, «применить» пишет одной
//! транзакцией. План и применение гоняют один и тот же код (ops.rs, слой памяти у
//! плана), поэтому числа совпадают по построению. Права решаются один раз в запросе:
//! движки получают готовый допуск (Grant) и условия видимости (Scope).
use rusqlite::{Connection, ToSql, types::Value as Sql};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub mod desk;
mod lookup;
mod new_deals;
mod ops;
pub mod plans;
pub mod routes;
mod run;
pub(crate) mod settings;
pub(crate) mod sheet;
mod update_deals;

pub use run::{Job, compute, open};

pub type Row = Map<String, Value>;

// Строки плана лежат текстом JSON и разбираются по одной: готовые объекты 10 000 строк
// занимали впятеро больше памяти, чем сам текст (предел процесса — в budget.rs).
pub(crate) struct Rows(Vec<Box<str>>);

impl Rows {
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn iter(&self) -> impl Iterator<Item = Row> {
        self.0
            .iter()
            .map(|json| serde_json::from_str(json).expect("Строка проверена при чтении плана"))
    }
}

// Ошибка плана: остановка, как SystemExit Python-загрузчика. row — номер строки таблицы.
#[derive(Debug)]
pub struct SheetError {
    pub text: String,
    pub row: Option<i64>,
}

impl SheetError {
    pub(crate) fn new(text: String) -> Self {
        Self { text, row: None }
    }
}

pub(crate) enum Fail {
    Sheet(SheetError),
    // Строка отклонена: проблема уже записана, к следующей строке.
    Skip,
    Db(rusqlite::Error),
    // Обычная ошибка Node (throw new Error): расчёт падает, план становится failed.
    Crash(String),
}

impl From<rusqlite::Error> for Fail {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(e)
    }
}

impl From<SheetError> for Fail {
    fn from(e: SheetError) -> Self {
        Self::Sheet(e)
    }
}

// Всё, что нужно движку: подключение, настройки, допуск и строки.
pub(crate) struct Input<'a> {
    pub db: &'a Connection,
    pub kind: &'a str,
    pub plan_id: Option<i64>,
    pub settings: &'a Value,
    pub grant: &'a Grant,
    pub scope: &'a Scope,
    pub rows: &'a Rows,
    pub columns: &'a [String],
    pub apply: bool,
}

// Итог расчёта: сводка, проблемы, образцы, предупреждения.
pub struct Outcome {
    pub summary: Value,
    pub problems: Vec<Value>,
    pub problem_total: i64,
    pub warnings: Vec<String>,
    pub samples: Value,
}

pub(crate) type R<T> = std::result::Result<T, Fail>;

pub(crate) fn stop<T>(text: String) -> R<T> {
    Err(Fail::Sheet(SheetError::new(text)))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Owner {
    pub id: i64,
    pub email: String,
}

// Допуск importGrant: права считаются в
// запросе, поток получает их данными.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    pub user_id: i64,
    pub via: Option<String>,
    pub deals_import: bool,
    pub contacts_import: bool,
    pub deals_edit: bool,
    pub contacts_edit: bool,
    pub contacts_create: bool,
    pub pipelines_admin: bool,
    pub contact_details: bool,
    pub pipeline_ids: Option<Vec<i64>>,
    pub assignable_owners: Vec<Owner>,
    pub entity_owners: Vec<i64>,
    pub api_only_fields: Vec<i64>,
    pub hidden_fields: Vec<i64>,
}

// Условия видимости dealSqlFor и entitySqlFor с параметрами @me, @team, @scopePipes.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Scope {
    pub deal: String,
    pub contact: String,
    pub company: String,
    pub me: i64,
    pub team: String,
    pub pipes: String,
}

// Запрос с именованными параметрами: привязываются только те, что есть в тексте.
pub(crate) fn query<T>(
    db: &Connection,
    sql: &str,
    scope: Option<&Scope>,
    args: &[(&str, &dyn ToSql)],
    mut f: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    let mut stmt = db.prepare_cached(sql)?;
    for (name, value) in args {
        if let Some(i) = stmt.parameter_index(name)? {
            stmt.raw_bind_parameter(i, value)?
        }
    }
    if let Some(s) = scope {
        for (name, value) in [
            ("@me", Sql::Integer(s.me)),
            ("@team", Sql::Text(s.team.clone())),
            ("@scopePipes", Sql::Text(s.pipes.clone())),
        ] {
            if let Some(i) = stmt.parameter_index(name)? {
                stmt.raw_bind_parameter(i, value)?
            }
        }
    }
    let mut rows = stmt.raw_query();
    let mut out = vec![];
    while let Some(r) = rows.next()? {
        out.push(f(r)?)
    }
    Ok(out)
}

// Объект JS: ключи-индексы массива (0 … 2³²−2 без ведущих нулей) идут первыми по
// возрастанию, остальные — в порядке появления. От порядка зависят JSON.stringify
// строк плана, настроек и сводок, а значит и сверка с Node.
pub(crate) fn js_order(v: Value) -> Value {
    match v {
        Value::Object(map) => {
            let index = |k: &str| {
                (k == "0" || (!k.starts_with('0') && k.bytes().all(|b| b.is_ascii_digit())))
                    .then(|| k.parse::<u64>().ok())
                    .flatten()
                    .filter(|n| *n < u32::MAX as u64)
            };
            let mut nums: Vec<(u64, String, Value)> = vec![];
            let mut rest = Map::new();
            for (k, v) in map {
                match index(&k) {
                    Some(n) => nums.push((n, k, js_order(v))),
                    None => {
                        rest.insert(k, js_order(v));
                    }
                }
            }
            nums.sort_by_key(|x| x.0);
            let mut out = Map::new();
            for (_, k, v) in nums {
                out.insert(k, v);
            }
            out.extend(rest);
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.into_iter().map(js_order).collect()),
        v => v,
    }
}

pub(crate) const MAX_PROBLEMS: usize = 50;
pub(crate) const MAX_SAMPLES: usize = 20;

// Проблемы с номерами строк, образцы, предупреждения.
#[derive(Default)]
pub(crate) struct Report {
    problems: Vec<Value>,
    warnings: Vec<String>,
    samples: Map<String, Value>,
    total: i64,
}

impl Report {
    pub(crate) fn problem(&mut self, row: Option<i64>, text: &str) {
        self.total += 1;
        if self.problems.len() < MAX_PROBLEMS {
            self.problems.push(json!({"row": row, "text": text}))
        }
    }
    pub(crate) fn deny<T>(&mut self, row: i64, text: &str) -> R<T> {
        self.problem(Some(row), text);
        Err(Fail::Skip)
    }
    pub(crate) fn sample(&mut self, kind: &str, item: Value) {
        let list = self
            .samples
            .entry(kind)
            .or_insert_with(|| Value::Array(vec![]));
        let list = list.as_array_mut().unwrap();
        if list.len() < MAX_SAMPLES {
            list.push(item)
        }
    }
    pub(crate) fn warn(&mut self, text: String) {
        if !self.warnings.contains(&text) {
            self.warnings.push(text)
        }
    }
    pub(crate) fn done(self, summary: Value) -> Outcome {
        Outcome {
            summary: js_order(summary),
            problems: self.problems,
            problem_total: self.total,
            warnings: self.warnings,
            samples: Value::Object(self.samples),
        }
    }
}

// Колонки, на которые ссылаются настройки, должны быть в таблице.
pub(crate) fn require_columns(used: &[String], columns: &[String]) -> R<()> {
    for column in used {
        if !columns.contains(column) {
            return stop(format!(
                "В таблице нет колонки «{column}». Есть: {}",
                columns.join(", ")
            ));
        }
    }
    Ok(())
}

pub(crate) const NO_DETAILS: &str = "Роль не видит телефоны и почты контактов: загрузка не заполняет их и не ищет по ним. Уберите из настроек телефон и почту";

// «Только из API»: личный ключ поле не пишет.
pub(crate) fn read_only_field(grant: &Grant, field: &ops::Field, entity: &str) -> R<()> {
    if grant.api_only_fields.contains(&field.id) {
        return stop(format!(
            "Поле «{}» {entity} заполняется только общим ключом интеграции: личный ключ его не пишет",
            field.name
        ));
    }
    Ok(())
}

// Номера строк для сообщения: «3, 7, 9 и ещё 4».
pub(crate) fn row_list(rows: &[i64]) -> String {
    let head = rows
        .iter()
        .take(5)
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if rows.len() > 5 {
        format!("{head} и ещё {}", rows.len() - 5)
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_order_puts_indexes_first() {
        let v: Value = serde_json::from_str(r#"{"b":1,"10":2,"a":3,"2":4,"01":5,"-1":6}"#).unwrap();
        assert_eq!(
            serde_json::to_string(&js_order(v)).unwrap(),
            r#"{"2":4,"10":2,"b":1,"a":3,"01":5,"-1":6}"#
        );
    }

    #[test]
    fn row_list_shortens() {
        assert_eq!(row_list(&[1, 2, 3]), "1, 2, 3");
        assert_eq!(row_list(&[1, 2, 3, 4, 5, 6, 7]), "1, 2, 3, 4, 5 и ещё 2");
    }
}
