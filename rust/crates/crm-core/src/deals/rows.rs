use super::*;
use crate::access::present::Kind;
use crate::response::page_objects;
use rusqlite::Statement;
use std::collections::HashMap;

pub(super) fn bind(
    stmt: &mut Statement<'_>,
    name: &str,
    value: impl rusqlite::ToSql,
) -> Result<()> {
    let index = stmt
        .parameter_index(name)?
        .ok_or_else(|| rusqlite::Error::InvalidParameterName(name.into()))?;
    stmt.raw_bind_parameter(index, value)
}
// Лента, счётчики и связанные записи нужны только после LIMIT. Набор колонок
// самой сделки совпадает с карточкой даже в короткой строке Node.
pub(super) fn projection(p: &Policy<'_>) -> String {
    let task = p.row_sql(Record::Task, "t");
    format!("SELECT d.*,s.name stage_name,s.color stage_color,s.pipeline_id,s.kind,p.name pipeline_name,u.name owner_name,c.name contact_name,co.name company_name,co.phone company_phone,co.email company_email,co.website company_website,co.address company_address,
  (SELECT group_concat(linked.name,' ') FROM deal_contacts dc JOIN contacts linked ON linked.id=dc.contact_id AND linked.deleted_at IS NULL WHERE dc.deal_id=d.id) contact_names,
  (SELECT COUNT(*) FROM deal_contacts dc JOIN contacts linked ON linked.id=dc.contact_id AND linked.deleted_at IS NULL WHERE dc.deal_id=d.id) contact_count,
  (SELECT json_group_object(cv.field_id,cv.value) FROM custom_field_values cv JOIN custom_fields cf ON cf.id=cv.field_id AND cf.entity_type='deal' WHERE cv.entity_id=d.id) custom_values,
  (SELECT m.kind FROM deal_communications m WHERE m.deal_id=d.id ORDER BY m.id DESC LIMIT 1) last_communication_kind,
  (SELECT substr(COALESCE(NULLIF(m.subject,''),m.body),1,160) FROM deal_communications m WHERE m.deal_id=d.id ORDER BY m.id DESC LIMIT 1) last_communication_text,
  (SELECT COUNT(*) FROM tasks t WHERE t.deal_id=d.id AND t.deleted_at IS NULL AND t.completed_at IS NULL AND {task}) open_tasks_count,
  (SELECT COUNT(*) FROM tasks t WHERE t.deal_id=d.id AND t.deleted_at IS NULL AND t.completed_at IS NULL AND datetime(t.due_at)<datetime('now') AND {task}) overdue_tasks_count,
  (SELECT MIN(t.due_at) FROM tasks t WHERE t.deal_id=d.id AND t.deleted_at IS NULL AND t.completed_at IS NULL AND t.due_at IS NOT NULL AND {task}) next_task_at,
  (SELECT MIN(t.due_at) FROM tasks t WHERE t.deal_id=d.id AND t.deleted_at IS NULL AND t.completed_at IS NULL AND datetime(t.due_at)>=datetime('now') AND {task}) upcoming_task_at
  FROM deals d JOIN stages s ON s.id=d.stage_id JOIN pipelines p ON p.id=s.pipeline_id LEFT JOIN users u ON u.id=d.owner_id LEFT JOIN contacts c ON c.id=d.contact_id AND c.deleted_at IS NULL LEFT JOIN companies co ON co.id=d.company_id AND co.deleted_at IS NULL
")
}
const UNSEEN: &str = "SELECT deal_id,COUNT(*) count,MIN(created_at) oldest,channel
  FROM deal_communications INDEXED BY idx_deal_communications_unseen
  WHERE deal_id IN (SELECT value FROM json_each(@ids)) AND direction='incoming' AND seen_at IS NULL
  GROUP BY deal_id";

pub(super) fn page(
    db: &Connection,
    p: &Policy<'_>,
    ids: &[i64],
    search: bool,
) -> Result<Vec<Value>> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let param = json!(ids).to_string();
    let mut unseen = HashMap::new();
    let mut stmt = db.prepare_cached(UNSEEN)?;
    let mut rows = stmt.query([&param])?;
    while let Some(row) = rows.next()? {
        unseen.insert(
            row.get::<_, i64>(0)?,
            json!({
                "count":row.get::<_,i64>(1)?,
                "oldest":row.get::<_,Option<String>>(2)?,
                "channel":row.get::<_,Option<String>>(3)?
            }),
        );
    }
    let sql = format!(
        "{} WHERE d.id IN (SELECT value FROM json_each(@ids))",
        projection(p)
    );
    let mut stmt = db.prepare_cached(&sql)?;
    p.bind(&mut stmt)?;
    bind(&mut stmt, "@ids", &param)?;
    let mut rows = stmt.raw_query();
    let mut object = page_objects(search);
    let mut cards = HashMap::with_capacity(ids.len());
    while let Some(row) = rows.next()? {
        let id: i64 = row.get("id")?;
        let mut card = object(row)?;
        card["comms_unseen"] = unseen.remove(&id).unwrap_or_default();
        cards.insert(id, card);
    }
    p.present_all(
        Kind::Deal,
        ids.iter().filter_map(|id| cards.remove(id)).collect(),
    )
}
