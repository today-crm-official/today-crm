//! Ответы прежнего сервера на Node: `fixtures/node.jsonl`, строка — функция, аргументы, ответ или `{"error":…}`.
//! Записаны на его тестах до удаления `server/`, сверяют чистые функции там, где они живут.
use serde_json::Value;

/// Пары «аргументы, ответ» одной функции.
pub(crate) fn of(name: &str) -> Vec<(Vec<Value>, Value)> {
    let cases = include_str!("../fixtures/node.jsonl")
        .lines()
        .filter_map(|line| {
            let mut case: Vec<Value> = serde_json::from_str(line).unwrap();
            let Some(Value::Array(args)) = (case[0] == name).then(|| case[1].take()) else {
                return None;
            };
            Some((args, case[2].take()))
        })
        .collect::<Vec<_>>();
    assert!(!cases.is_empty(), "{name}");
    cases
}
