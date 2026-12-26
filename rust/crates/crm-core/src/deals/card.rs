pub(crate) use chat::short;
mod chat;
mod messages;
use super::{rows::bind, *};
use crate::access::{Action, Decision, present::Kind};
use crate::{
    query::Page,
    response::{object, page_response},
};
use rusqlite::{OptionalExtension, params};

struct Card<'a> {
    db: &'a Connection,
    policy: &'a Policy<'a>,
    id: i64,
}

impl Card<'_> {
    fn rows(&self, sql: &str) -> Result<Vec<Value>> {
        self.select(sql, &[])
    }

    fn select(&self, sql: &str, params: &[(&str, &dyn rusqlite::ToSql)]) -> Result<Vec<Value>> {
        let mut stmt = self.db.prepare_cached(sql)?;
        for (k, v) in params {
            bind(&mut stmt, k, *v)?;
        }
        self.policy.bind(&mut stmt)?;
        bind(&mut stmt, "@id", self.id)?;
        stmt.raw_query().mapped(object).collect()
    }

    fn fields(&self, kind: &str, id: i64) -> Result<Value> {
        let mut stmt = self.db.prepare_cached(
            "SELECT f.*,COALESCE(v.value,'') value FROM custom_fields f
          LEFT JOIN custom_field_values v ON v.field_id=f.id AND v.entity_id=?
          WHERE f.entity_type=? ORDER BY f.sort_order,f.id",
        )?;
        stmt.query_map(params![id, kind], object)?
            .collect::<Result<Vec<_>>>()
            .map(Value::Array)
    }

    fn contacts(&self) -> Result<Value> {
        let contact = self.policy.row_sql(Record::Contact, "c");
        let company = self.policy.row_sql(Record::Company, "co");
        let mut rows=self.rows(&format!("SELECT c.id,c.name,c.first_name,c.last_name,c.position,c.phone,c.work_phone,c.email,c.email2,c.email3,co.id company_id,co.name company_name
          FROM deal_contacts dc JOIN contacts c ON c.id=dc.contact_id AND c.deleted_at IS NULL AND {contact}
          LEFT JOIN companies co ON co.id=c.company_id AND co.deleted_at IS NULL AND {company}
          WHERE dc.deal_id=@id ORDER BY (c.id=(SELECT contact_id FROM deals WHERE id=@id)) DESC,dc.created_at,c.id"))?;
        for contact in &mut rows {
            contact["custom_fields"] = self.fields(
                "contact",
                contact["id"]
                    .as_i64()
                    .ok_or(rusqlite::Error::InvalidQuery)?,
            )?;
        }
        Ok(Value::Array(rows))
    }

    fn history(&self, before: i64, limit: i64) -> Result<(Vec<Value>, i64)> {
        let items = self.select(
            "SELECT a.*,u.name author FROM activity a LEFT JOIN users u ON u.id=a.user_id
            WHERE a.deal_id=@id AND a.id<@before ORDER BY a.id DESC LIMIT @limit",
            &[("@before", &before), ("@limit", &limit)],
        )?;
        // Курсор задаёт старшую строку страницы, счётчик охватывает всю историю.
        let total = self
            .db
            .prepare_cached("SELECT COUNT(*) FROM activity WHERE deal_id=?")?
            .query_row([self.id], |r| r.get(0))?;
        Ok((items, total))
    }

    fn related(&self, page: Page) -> Result<(Vec<Value>, i64)> {
        let scope = self.policy.list_sql(Record::Deal, "d");
        let condition=format!("d.id IN (SELECT id FROM deals WHERE company_id=(SELECT company_id FROM deals WHERE id=@id)
            UNION SELECT candidate.deal_id FROM deal_contacts linked JOIN deal_contacts candidate ON candidate.contact_id=linked.contact_id WHERE linked.deal_id=@id)
            AND d.deleted_at IS NULL AND d.id<>@id AND {scope}");
        let items=self.select(&format!("SELECT d.id,d.name,d.price,d.updated_at,s.name stage_name,s.color stage_color,p.name pipeline_name,u.name owner_name
            FROM deals d JOIN stages s ON s.id=d.stage_id JOIN pipelines p ON p.id=s.pipeline_id LEFT JOIN users u ON u.id=d.owner_id
            WHERE {condition} ORDER BY d.updated_at DESC,d.id DESC LIMIT @limit OFFSET @offset"),&[("@limit",&page.limit),("@offset",&page.offset)])?;
        let mut count = self
            .db
            .prepare_cached(&format!("SELECT COUNT(*) FROM deals d WHERE {condition}"))?;
        self.policy.bind(&mut count)?;
        bind(&mut count, "@id", self.id)?;
        let total = count
            .raw_query()
            .next()?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?
            .get::<_, i64>(0)?;
        Ok((items, total))
    }

    fn links(&self, card: &mut Value) -> Result<()> {
        let scope = self.policy.list_sql(Record::Deal, "d");
        let (items, total) = self.related(Page {
            limit: 100,
            offset: 0,
        })?;
        card["related_deals"] = items.into();
        card["related_total"] = total.into();
        card["open_twin"] = self
            .rows(&format!(
                "SELECT d.id,d.name FROM deal_contacts linked
            CROSS JOIN deal_contacts candidate ON candidate.contact_id=linked.contact_id
            CROSS JOIN deals d ON d.id=candidate.deal_id JOIN stages s ON s.id=d.stage_id
            JOIN stages own ON own.id=(SELECT stage_id FROM deals WHERE id=@id)
            WHERE linked.deal_id=@id AND d.id<>@id AND d.deleted_at IS NULL AND s.kind='active'
            AND own.kind='active' AND s.pipeline_id=own.pipeline_id AND {scope}
            ORDER BY d.updated_at DESC,d.id DESC LIMIT 1"
            ))?
            .pop()
            .unwrap_or_default();
        Ok(())
    }

    fn expand(&self, mut card: Value) -> Result<Value> {
        let since:Option<String>=self.db.prepare_cached("SELECT created_at FROM activity WHERE deal_id=? AND event LIKE 'Этап изменён:%' ORDER BY id DESC LIMIT 1")?
            .query_row([self.id],|r|r.get(0)).optional()?.flatten();
        card["stage_since"] = since
            .filter(|s| !s.is_empty())
            .map_or_else(|| card["created_at"].clone(), Value::String);
        card["contacts"] = self.contacts()?;
        self.links(&mut card)?;
        let mut notes=self.rows("SELECT n.*,u.name author FROM notes n LEFT JOIN users u ON u.id=n.user_id WHERE deal_id=@id ORDER BY n.id DESC")?;
        with_files(self.db, &mut notes)?;
        card["notes"] = Value::Array(notes);
        let (messages, cursor) = self.messages(messages::LAST, 30, None)?;
        card["communications"] = messages.into();
        card["communications_before"] = cursor.into();
        let (items, total) = self.history(i64::MAX, 100)?;
        card["activity"] = items.into();
        card["activity_total"] = total.into();
        let scope = self.policy.row_sql(Record::Task, "t");
        let mut tasks=self.rows(&format!("SELECT t.*,u.name owner_name,
            (SELECT COUNT(*) FROM task_checklist_items ci WHERE ci.task_id=t.id) checklist_total,
            (SELECT COUNT(*) FROM task_checklist_items ci WHERE ci.task_id=t.id AND ci.done_at IS NOT NULL) checklist_done
            FROM tasks t LEFT JOIN users u ON u.id=t.owner_id WHERE t.deal_id=@id AND t.deleted_at IS NULL AND {scope}
            ORDER BY t.completed_at IS NOT NULL,t.due_at"))?;
        with_files(self.db, &mut tasks)?;
        card["tasks"] = Value::Array(tasks);
        card["custom_fields"] = self.fields("deal", self.id)?;
        card["attachments"]=Value::Array(self.rows("SELECT a.id,a.filename,a.mime_type,a.byte_size,a.created_at,u.name author
          FROM attachments a LEFT JOIN users u ON u.id=a.user_id WHERE a.entity_type='deal' AND a.entity_id=@id ORDER BY a.id DESC")?);
        self.present(card)
    }

    fn present(&self, card: Value) -> Result<Value> {
        let mut shown = self.policy.present(Kind::Deal, card)?;
        if shown["communications"]
            .as_array()
            .is_some_and(Vec::is_empty)
        {
            shown["communications_before"] = Value::Null;
        }
        Ok(shown)
    }
}

pub(super) fn load(
    db: &Connection,
    policy: &Policy<'_>,
    id: i64,
    detail: Detail,
    q: &Params,
) -> Result<JsonResponse> {
    match policy.decide(Record::Deal, id, Action::Read)? {
        Decision::NotVisible => return Ok(error(404, "Сделка не найдена")),
        Decision::Forbidden => return Ok(error(403, "Нет прав на это действие")),
        Decision::Allowed => {}
    }
    let ctx = Card { db, policy, id };
    match detail {
        Detail::Communications => return ctx.communications(q),
        Detail::Conversations => return ctx.conversations(),
        Detail::MailingContact => return ctx.mailing_contact(q),
        Detail::Activity => {
            let before = q.decimal("before");
            let (items, total) = ctx.history(
                if before > 0 { before } else { i64::MAX },
                q.page(100, 500).limit,
            )?;
            let mut shown =
                policy.present_page(Kind::Activity, json!({"items":items,"total":total}))?;
            return Ok(page_response(
                std::mem::take(shown["items"].as_array_mut().unwrap()),
                shown["total"].as_i64().unwrap(),
                None,
            ));
        }
        Detail::Related => {
            let page = q.page(100, 500);
            if page.offset == i64::MAX {
                return Ok(error(500, "Ошибка сервера"));
            }
            let (items, total) = ctx.related(page)?;
            return Ok(page_response(
                policy.present_all(Kind::Deal, items)?,
                total,
                Some(page),
            ));
        }
        Detail::Card => (),
    }
    let Some(card) = ctx
        .rows(&format!(
            "{} WHERE d.id=@id AND d.deleted_at IS NULL",
            rows::projection(policy)
        ))?
        .pop()
    else {
        return Ok(error(404, "Сделка не найдена"));
    };
    Ok(reply(&ctx.expand(card)?))
}

pub(crate) fn with_files(db: &Connection, rows: &mut [Value]) -> Result<()> {
    for row in rows {
        let raw = row["attachments_json"].as_str().unwrap_or_default();
        let ids = serde_json::from_str::<Vec<Value>>(raw).unwrap_or_default();
        let files = if ids.is_empty() {
            Vec::new()
        } else {
            db.prepare_cached("SELECT id,filename,byte_size,mime_type FROM attachments WHERE id IN (SELECT value FROM json_each(@ids))")?
                    .query_map([raw],object)?.collect::<Result<_>>()?
        };
        row["attachments"] = Value::Array(files);
    }
    Ok(())
}
