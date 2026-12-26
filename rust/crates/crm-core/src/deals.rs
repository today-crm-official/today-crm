//! Один снимок WAL для входа, проверки прав и всей страницы сделок.
mod board;
mod card;
pub(crate) use card::{short, with_files};
mod facets;
pub(crate) mod list;
#[cfg(test)]
mod plans;
pub(crate) mod query;
mod rows;

use crate::{
    access::{Policy, Record},
    auth::JsonResponse,
    query::Query as Params,
    response::{error, ok as reply},
};
use rusqlite::{Connection, Result};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Clone, Copy)]
pub(crate) enum Detail {
    Card,
    Activity,
    Related,
    Communications,
    Conversations,
    MailingContact,
}

pub(crate) enum Handler {
    Board,
    Detail(i64, Detail),
    List,
    NextNumber,
    Facets,
}

pub(crate) fn read(
    db: &Connection,
    policy: &Policy<'_>,
    handler: &Handler,
    mut params: Params,
) -> Result<JsonResponse> {
    match handler {
        Handler::Detail(id, detail) => card::load(db, policy, *id, *detail, &params),
        Handler::NextNumber => {
            let n: i64 = db.query_row("SELECT COALESCE(MAX(id),0) FROM deals", [], |r| r.get(0))?;
            Ok(reply(json!({"number":n as f64 + 1.})))
        }
        Handler::Board | Handler::List | Handler::Facets => {
            // В этих выборках Node приводит повторяющиеся параметры к строке.
            params.join_repeated();
            let q = match query::parse(db, &params, policy, handler)? {
                Ok(q) => q,
                Err(r) => return Ok(r),
            };
            if matches!(handler, Handler::Facets) {
                facets::load(db, policy, q)
            } else if matches!(handler, Handler::List) {
                list::load(db, policy, q)
            } else {
                let search = q.searching;
                let board = board::load(db, policy, q)?;
                if search && board.wide() {
                    crate::response::wide_json(&board)
                } else {
                    Ok(reply(&board))
                }
            }
        }
    }
}

#[cfg(test)]
fn test_query(
    db: &Connection,
    raw: &str,
    policy: &Policy<'_>,
    handler: &Handler,
) -> Result<Result<query::Query, JsonResponse>> {
    query::parse(db, &Params::parse(raw), policy, handler)
}

// Нужен ровно набор доски без сортировки и страниц. Лишняя строка отличает переполнение.
pub(crate) fn bulk_ids(
    db: &Connection,
    p: &Policy<'_>,
    args: &Params,
) -> Result<Result<Vec<i64>, JsonResponse>> {
    if args.searching() {
        crate::sql::search::grams(db)?;
    }
    let q = match query::parse(db, args, p, &Handler::Board)? {
        Ok(q) => q,
        Err(e) => return Ok(Err(e)),
    };
    let mut stmt = db.prepare_cached(&format!(
        "SELECT d.id {} WHERE {} ORDER BY d.id LIMIT 10001",
        list::FROM,
        q.conditions
    ))?;
    q.apply(p, &mut stmt)?;
    Ok(Ok(stmt
        .raw_query()
        .mapped(|r| r.get(0))
        .collect::<Result<_>>()?))
}
