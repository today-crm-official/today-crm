// Эталон из b5cf26d6. Сохраняем старый расчёт для побайтной сверки.
use super::super::regression::{bytes, context, fixture};
use super::*;
use crm_core::auth::Principal;

pub(super) fn team(db: &Connection, p: &Policy<'_>, c: &Context, s: &Span) -> Result<Answer> {
    let mut r = parameters(db, p, c, s);
    let mut users = db
        .prepare("SELECT id FROM users WHERE disabled_at IS NULL ORDER BY name,id")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<Vec<i64>>>()?;
    users.retain(|&id| !c.service.contains(&id) && p.may_view_person(id));
    users.sort_by_key(|&id| id != p.me());
    r.bind("@users", json!(users).to_string());
    r.bind("@future", iso(s.start.max(c.now)));
    // У выполненных задач команда учитывает и удалённые связи, у открытых — только живые.
    let mut counts = HashMap::new();
    let mut stmt=r.stmt(&format!("SELECT t.owner_id,
      sum(CASE WHEN t.completed_at IS NULL AND due<julianday(@now) THEN 1 ELSE 0 END),
      sum(CASE WHEN t.completed_at IS NULL AND due>=julianday(@future) AND due<julianday(@end) THEN 1 ELSE 0 END),
      count(t.completed_at) FROM
      (SELECT t.owner_id,t.completed_at,julianday(t.due_at) due FROM tasks t INDEXED BY idx_tasks_owner_live
       WHERE t.owner_id IN (SELECT value FROM json_each(@users)) AND t.deleted_at IS NULL AND {} AND {}
       AND ((t.completed_at IS NULL AND t.due_at IS NOT NULL AND {LIVE}) OR (t.completed_at>=@start AND t.completed_at<@end))
       LIMIT -1) t GROUP BY t.owner_id",p.row_sql(Record::Task,"t"),pipes("t",c.bounds.all_pipelines)))?;
    let mut rows = stmt.raw_query();
    while let Some(row) = rows.next()? {
        counts.insert(
            row.get::<_, i64>(0)?,
            (
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ),
        );
    }
    // Без исходящих воронок достаточно покрывающего индекса, updated_at не нужен.
    let stale = if c.outbound.is_empty() { "" } else { STALE };
    let mut idle = HashMap::new();
    let mut stmt=r.stmt(&format!("SELECT d.owner_id,count(*) FROM deals d INDEXED BY idx_deals_stage_live
        WHERE {IDLE}{stale} AND d.owner_id IN (SELECT value FROM json_each(@users)) AND {} GROUP BY d.owner_id",p.history_sql()))?;
    let mut rows = stmt.raw_query();
    while let Some(row) = rows.next()? {
        idle.insert(row.get::<_, i64>(0)?, row.get::<_, i64>(1)?);
    }
    let acts = pipes("a", c.bounds.all_pipelines);
    let mut last = r.stmt(&format!(
        "SELECT a.id,a.deal_id,a.event,a.created_at,d.name deal_name FROM activity a
        LEFT JOIN deals d ON d.id=a.deal_id AND d.deleted_at IS NULL AND {}
        WHERE a.user_id=@user AND {acts} ORDER BY a.created_at DESC LIMIT 1",
        p.row_sql(Record::Deal, "d")
    ))?;
    let mut hours=r.stmt(&format!("SELECT CAST(strftime('%H',a.created_at,'+3 hours') AS INTEGER) h,COUNT(*) n FROM activity a
      WHERE a.user_id=@user AND a.created_at>=@lo AND a.created_at<@hi AND {acts} GROUP BY h"))?;
    let mut result = vec![];
    for id in users {
        last.raw_bind_parameter(last.parameter_index("@user")?.unwrap(), id)?;
        hours.raw_bind_parameter(hours.parameter_index("@user")?.unwrap(), id)?;
        let mut by_hour = [0i64; 24];
        let mut events = hours.raw_query();
        while let Some(row) = events.next()? {
            if let Some(h) = row.get::<_, Option<u8>>(0)? {
                by_hour[h as usize] = row.get(1)?
            }
        }
        let mut item = Value::Null;
        let mut hidden = false;
        if let Some(row) = last.raw_query().next()? {
            item = object(row)?;
            if item["deal_name"].as_str().is_none_or(str::is_empty) {
                item["deal_id"] = Value::Null;
            }
            item = p.present(Kind::Activity, item)?;
            hidden = item.is_null();
        }
        let (overdue, today, done) = counts.get(&id).copied().unwrap_or_default();
        let mut manager = json!({"id":id,"name":c.owner(Some(id)),"last":item,"hours":by_hour,"actions":by_hour.iter().sum::<i64>(),"done":done,"today":today,"overdue":overdue,"no_task":idle.get(&id).copied().unwrap_or_default()});
        // Пустой список после маски даёт undefined в Node, отсутствие события — null.
        if hidden {
            manager.as_object_mut().unwrap().shift_remove("last");
        }
        result.push(manager);
    }
    let mut out = Payload::default();
    out.extend_from_slice(&crm_core::json_bytes(
        json!({"day":day(s.today),"period":s.info(),"rows":result}),
    ));
    Ok(Ok(out))
}

#[test]
fn team_matches_before_for_sparse_and_busy_days() -> Result<()> {
    let db = fixture()?;
    let p = Policy::load(&db, &Principal::Integration { key_id: 1 })?.unwrap();
    let q = Query::parse("date=2026-11-24");
    for n in [0, 19, 100_001] {
        db.execute_batch("DELETE FROM activity")?;
        db.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 WHERE ?1>0 UNION ALL SELECT i+1 FROM n WHERE i<?1)
          INSERT INTO activity SELECT i,1+i%2,1+i%257,'Правка',
              datetime('2026-11-24 03:00:00','+'||(i%360)||' minutes') FROM n",
            [n],
        )?;
        for all in [true, false] {
            let c = context("", all);
            let span = Span::new(&q, c.now).unwrap();
            let old = bytes(team(&db, &p, &c, &span)?);
            let new = bytes(super::team(&db, &p, &c, &span)?);
            assert_eq!(old, new, "{n}, {all}");
        }
    }
    Ok(())
}
