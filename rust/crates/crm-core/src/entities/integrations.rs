use super::*;

// В выборках нет хеша ключа и секрета подписи вебхука. Даже владельцу
// мостика они доступны только в момент выпуска.
impl Read<'_> {
    pub(super) fn keys(&self, own: bool) -> Result<JsonResponse> {
        if own {
            return Ok(ok(self.rows("SELECT id,kind,name,prefix,created_at,last_used_at,revoked_at FROM api_keys WHERE user_id=@me ORDER BY id DESC")?));
        }
        let mut rows=self.rows("SELECT k.id,k.name,k.prefix,k.created_at,k.last_used_at,k.revoked_at,l.name link_name,k.scopes_json
      FROM api_keys k LEFT JOIN integration_links l ON l.api_key_id=k.id WHERE k.user_id IS NULL ORDER BY k.id DESC")?;
        for r in &mut rows {
            list_field(r, "scopes_json", "scopes");
        }
        Ok(ok(rows))
    }
    pub(super) fn hooks(&self) -> Result<JsonResponse> {
        let mut rows=self.rows("SELECT w.id,w.name,w.url,w.active,w.created_at,l.name link_name,w.events_json FROM webhook_endpoints w
      LEFT JOIN integration_links l ON l.webhook_endpoint_id=w.id ORDER BY w.id DESC")?;
        for r in &mut rows {
            list_field(r, "events_json", "events");
        }
        Ok(ok(rows))
    }
    pub(super) fn deliveries(&mut self, id: i64) -> Result<JsonResponse> {
        self.bind("id", id);
        if self.count("FROM webhook_endpoints WHERE id=@id")? == 0 {
            return Ok(error(404, "Webhook не найден"));
        }
        Ok(ok(self.rows("SELECT d.id,d.status,d.attempts,d.response_status,d.last_error,d.delivered_at,e.event_type,e.created_at
     FROM webhook_deliveries d JOIN webhook_events e ON e.id=d.event_id WHERE d.endpoint_id=@id ORDER BY d.id DESC LIMIT 50")?))
    }
    pub(super) fn links(&self) -> Result<JsonResponse> {
        let rows = self.rows(&format!("{LINK_SQL} ORDER BY l.id"))?;
        Ok(ok(rows.iter().map(link_view).collect::<Vec<_>>()))
    }
    pub(super) fn templates(&mut self, q: &Query, auto: bool) -> Result<JsonResponse> {
        let page = q.page(50, 50);
        self.page(page);
        let (table, fields) = if auto {
            (
                "autoreply_rules",
                "id,integration_id,kind,text,sort_order,enabled,keywords_json",
            )
        } else {
            ("message_templates", "id,name,text,sort_order")
        };
        let mut rows = self.rows(&format!(
            "SELECT {fields} FROM {table} ORDER BY sort_order,id LIMIT @limit OFFSET @offset"
        ))?;
        if auto {
            for r in &mut rows {
                r["enabled"] = (r["enabled"] == 1).into();
                list_field(r, "keywords_json", "keywords");
            }
        }
        Ok(page_response(
            rows,
            self.count(&format!("FROM {table}"))?,
            Some(page),
        ))
    }
    pub(super) fn mail(&mut self, q: &Query, h: &Handler) -> Result<JsonResponse> {
        if !self.policy.may_contact_client() {
            return Ok(error(
                403,
                "Звонить и писать клиенту можно только из браузера",
            ));
        }
        let page = q.page(50, 50);
        self.page(page);
        match *h{
      Handler::BrowserTemplates=>self.templates(q,false),
      Handler::Accounts=>{
        let mut out=vec![];
        for link in self.rows("SELECT l.id,l.name,l.channels_json FROM integration_links l JOIN webhook_endpoints w ON w.id=l.webhook_endpoint_id
          WHERE l.kind='messaging' AND l.active=1 AND w.active=1 AND EXISTS(SELECT 1 FROM json_each(w.events_json) WHERE value='message.send')")?{
          if !self.policy.may_use_messenger(link["id"].as_i64().unwrap_or_default())?{continue}
          for c in visible_channels(&link){
            if c["code"]=="email"{continue}
            let mut item=json!({"integration_id":link["id"],"name":link["name"]});
            if let (Value::Object(target),Value::Object(fields))=(&mut item,c){target.extend(fields);}
            out.push(item);
          }
        }
        Ok(ok(out))
      }
      Handler::Recipients(id)=>{
        self.bind("id",id);
        let Some(m)=self.rows("SELECT total FROM mailings WHERE creator_id=@me AND id=@id")?.pop()else{return Ok(error(404,"Рассылка не найдена"))};
        // У невидимой сделки сохраняется строка с состоянием отправки.
        let rows=self.rows(&format!("SELECT d.name deal_name,d.id deal_id,c.name contact_name,r.status
        FROM mailing_recipients r LEFT JOIN deals d ON d.id=r.deal_id AND d.deleted_at IS NULL AND {}
        LEFT JOIN contacts c ON d.id IS NOT NULL AND c.id=r.contact_id AND c.deleted_at IS NULL AND {}
        WHERE r.mailing_id=@id ORDER BY r.seq LIMIT @limit OFFSET @offset",self.policy.row_sql(Record::Deal,"d"),self.policy.row_sql(Record::Contact,"c")))?;
        Ok(page_response(self.policy.present_all(Kind::Deal,rows)?,m["total"].as_i64().unwrap_or_default(),Some(page)))
      }
      _=>Ok(page_response(self.rows("SELECT * FROM mailings WHERE creator_id=@me ORDER BY id DESC LIMIT @limit OFFSET @offset")?,self.count("FROM mailings WHERE creator_id=@me")?,Some(page)))
    }
    }
}
fn list_field(row: &mut Value, key: &str, name: &str) {
    let v = parse(&row[key]);
    remove(row, key);
    row[name] = if v.is_array() { v } else { json!([]) };
}

// Строка подключения для списка и для ответов на правку.
pub(crate) const LINK_SQL: &str = "SELECT l.id,l.name,l.kind,l.channels_json,l.pipeline_id,l.missed_task,l.active,l.created_at,
      l.mailbox,l.mail_personal,l.mail_owner_id,l.mail_inbox,l.daily_limit,d.sent,
      (SELECT json_group_array(user_id) FROM messenger_senders WHERE integration_id=l.id) senders_json,
      l.webhook_endpoint_id,l.api_key_id,w.url,w.active webhook_active,k.prefix key_prefix,k.last_used_at,k.revoked_at key_revoked_at
      FROM integration_links l LEFT JOIN messenger_daily d ON d.integration_id=l.id AND d.day=date('now','+3 hours')
      LEFT JOIN webhook_endpoints w ON w.id=l.webhook_endpoint_id LEFT JOIN api_keys k ON k.id=l.api_key_id";

pub(crate) fn link_view(r: &Value) -> Value {
    let mut link = json!({"id":r["id"],"name":r["name"],"kind":r["kind"],"pipeline_id":r["pipeline_id"],"missed_task":r["missed_task"],
       "active":r["active"],"created_at":r["created_at"],"mailbox":text(&r["mailbox"]),"webhook_endpoint_id":r["webhook_endpoint_id"],
       "api_key_id":r["api_key_id"],"url":text(&r["url"]),"webhook_active":r["webhook_active"],"key_prefix":r["key_prefix"],
       "last_used_at":r["last_used_at"],"key_revoked_at":r["key_revoked_at"],"channels":visible_channels(r)});
    if r["kind"] == "messaging" {
        link["sender_ids"] = parse(&r["senders_json"]);
        link["daily_limit"] = r["daily_limit"].clone();
        link["remaining"] = json!(
            r["daily_limit"]
                .as_i64()
                .map(|n| (n - r["sent"].as_i64().unwrap_or_default()).max(0))
        );
    }
    link["personal"] = (r["mail_personal"] == 1).into();
    link["owner_id"] = r["mail_owner_id"].clone();
    link["inbox_unknown"] = (r["mail_inbox"] == 1).into();
    link
}
