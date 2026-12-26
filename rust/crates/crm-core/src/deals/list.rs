use super::{query::Query, rows::bind, *};

// Без CROSS JOIN план для одной воронки может обойти все сделки по idx_deals_board.
pub(crate) const FROM: &str =
    "FROM pipelines p JOIN stages s ON s.pipeline_id=p.id CROSS JOIN deals d ON d.stage_id=s.id";

pub(super) fn load(db: &Connection, p: &Policy<'_>, q: Query) -> Result<JsonResponse> {
    // У текстового фильтра уже есть номера сделок. Если начинать с этапов,
    // SQLite повторяет перебор всех совпадений для каждого этапа всех воронок.
    let from = if q.search_ids {
        "FROM deals d CROSS JOIN stages s ON s.id=d.stage_id CROSS JOIN pipelines p ON p.id=s.pipeline_id"
    } else {
        FROM
    };
    let mut count = db.prepare_cached(&format!("SELECT COUNT(*) {from} WHERE {}", q.conditions))?;
    q.apply(p, &mut count)?;
    let total: i64 = count
        .raw_query()
        .next()?
        .ok_or(rusqlite::Error::QueryReturnedNoRows)?
        .get(0)?;
    let mut first = db.prepare_cached(&format!(
        "SELECT d.id {from} {} WHERE {} ORDER BY {} LIMIT @limit OFFSET @offset",
        q.joins, q.conditions, q.order
    ))?;
    q.apply(p, &mut first)?;
    bind(&mut first, "@limit", q.page.limit)?;
    bind(&mut first, "@offset", q.page.offset)?;
    let ids = first
        .raw_query()
        .mapped(|r| r.get(0))
        .collect::<Result<Vec<i64>>>()?;
    let items = rows::page(db, p, &ids, q.searching)?;
    crate::response::list_page(items, total, q.page, q.searching)
}
