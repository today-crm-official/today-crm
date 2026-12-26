//! Один внешний запрос и независимые обращения к маршрутам от имени владельца ключа.
mod catalog;
mod instructions;
mod io;
mod protocol;
mod query;
#[cfg(test)]
mod tool_tests;
mod tools;

use crate::front::Front;
use axum::{body::Body, extract::Request, http::HeaderMap};
pub(crate) use catalog::{Catalog, catalog};
use crm_core::auth::JsonResponse;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Mutex};
type Result<T> = std::result::Result<T, String>;
fn stringify(v: &Value) -> String {
    String::from_utf8(crm_core::json_bytes(v)).unwrap()
}

// Ноль оставлен для общего счётчика страниц, номера сотрудников положительные.
#[derive(Default)]
pub(crate) struct Calls(Mutex<HashMap<i64, usize>>);
impl Calls {
    fn change(&self, id: i64, enter: bool) -> bool {
        let mut map = self.0.lock().unwrap();
        let count = map.entry(id).or_default();
        if enter {
            if *count >= if id == 0 { 4 } else { 3 } {
                return false;
            }
            *count += 1;
        } else if *count <= 1 {
            map.remove(&id);
        } else {
            *count -= 1;
        }
        true
    }
    fn enter(&self, id: i64) -> Option<Slot<'_>> {
        self.change(id, true).then(|| Slot(self, id))
    }
}
struct Slot<'a>(&'a Calls, i64);
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.change(self.1, false);
    }
}

pub(crate) struct Context<'a> {
    pub(crate) reserved: bool,
    pub(crate) paid: usize,
    pub(crate) front: &'a Front,
    pub(crate) headers: &'a HeaderMap,
    pub(crate) ip: String,
    pub(crate) catalog: &'a Catalog,
    pub(crate) calls: &'a Calls,
    pub(crate) view: catalog::View,
}
pub(crate) enum Input {
    Json(Value),
    Invalid,
    Large,
}
impl Context<'_> {
    pub(crate) async fn respond(&self, input: Input) -> JsonResponse {
        protocol::handle(self, input).await
    }
}

#[test]
fn both_limits() {
    let calls = Calls::default();
    assert!(calls.change(9, true));
    let a = calls.enter(9).unwrap();
    let b = calls.enter(9).unwrap();
    assert!(!calls.change(9, true));
    assert!(calls.enter(10).is_some());
    drop((a, b));
    assert!(calls.change(9, false));
    let held = (0..4).map(|_| calls.enter(0).unwrap()).collect::<Vec<_>>();
    assert!(calls.enter(0).is_none());
    drop(held);
    assert!(calls.enter(0).is_some());
    assert!(calls.0.lock().unwrap().is_empty());
}
