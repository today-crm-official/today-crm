use super::{query::Query, *};
use icu_collator::Collator;
use icu_locale_core::locale;
use indexmap::{IndexMap, IndexSet};

pub(super) fn load(db: &Connection, p: &Policy<'_>, q: Query) -> Result<JsonResponse> {
    // При равном числе в Node важен порядок первого появления тега. Для полного
    // охвата это порядок idx_deals_board. Ищем в нём только этапы нужной воронки.
    let (from, order) = if p.sees_all_deals() {
        (
            "FROM stages s JOIN pipelines p ON p.id=s.pipeline_id CROSS JOIN deals d INDEXED BY idx_deals_board ON d.stage_id=s.id",
            "ORDER BY s.id,COALESCE(d.board_position,-d.id),d.updated_at DESC,d.id DESC",
        )
    } else {
        (
            "FROM deals d JOIN stages s ON s.id=d.stage_id JOIN pipelines p ON p.id=s.pipeline_id",
            "",
        )
    };
    let mut stmt = db.prepare_cached(&format!(
        "SELECT d.source,d.tags {from} WHERE {}
      AND (COALESCE(d.source,'')<>'' OR COALESCE(d.tags,'')<>'') {order}",
        q.conditions
    ))?;
    q.apply(p, &mut stmt)?;
    let mut rows = stmt.raw_query();
    let mut sources = IndexSet::new();
    let mut tags = IndexMap::<String, i64>::new();
    while let Some(row) = rows.next()? {
        let src = row
            .get_ref(0)?
            .as_str_or_null()?
            .unwrap_or_default()
            .trim_matches(query::space);
        if !src.is_empty() {
            sources.insert(src.to_owned());
        }
        for tag in row
            .get_ref(1)?
            .as_str_or_null()?
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim_matches(query::space))
            .filter(|s| !s.is_empty())
        {
            *tags.entry(tag.to_owned()).or_default() += 1;
        }
    }
    let ru =
        Collator::try_new(locale!("ru").into(), Default::default()).expect("Встроенные данные ICU");
    let mut sources: Vec<_> = sources.into_iter().collect();
    sources.sort_by(|a, b| ru.compare(a, b));
    let mut tags: Vec<_> = tags.into_iter().collect();
    tags.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    let mut counts=db.prepare_cached(&format!("SELECT COALESCE(NULLIF(TRIM(d.source),''),'Без источника'),COUNT(*) {} WHERE {} GROUP BY 1 ORDER BY 2 DESC,1",list::FROM,q.conditions))?;
    q.apply(p, &mut counts)?;
    let counts = counts
        .raw_query()
        .mapped(|r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .collect::<Result<Vec<_>>>()?;
    Ok(reply(
        json!({"sources":sources,"tags":tags,"sourceCounts":counts}),
    ))
}

#[test]
fn ignores_board_filter_and_keeps_tied_tags() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE deals(id,stage_id,deleted_at,source,tags,board_position,updated_at);
    CREATE INDEX idx_deals_board ON deals(stage_id,COALESCE(board_position,-id),updated_at DESC,id DESC) WHERE deleted_at IS NULL;
    CREATE TABLE pipelines(id,archived_at);
    CREATE TABLE stages(id,pipeline_id);
    INSERT INTO pipelines VALUES (1,NULL);
    INSERT INTO stages VALUES(1,1);
    INSERT INTO deals VALUES(1,1,NULL,'Email','А, В',NULL,NULL),(2,1,NULL,'Ёж','Б, В',NULL,NULL);")?;
    let p = Policy::load(&db, &crate::auth::Principal::Integration { key_id: 1 })?.unwrap();
    let q = test_query(
        &db,
        "pipeline_id=1&deleted=1&stage_id=8",
        &p,
        &Handler::Facets,
    )?
    .unwrap();
    let response = load(&db, &p, q)?;
    assert_eq!(
        response.body,
        r#"{"sources":["Ёж","Email"],"tags":[["В",2],["Б",1],["А",1]],"sourceCounts":[["Email",1],["Ёж",1]]}"#
    );
    Ok(())
}
