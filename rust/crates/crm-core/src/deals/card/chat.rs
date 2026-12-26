use super::*;
use crate::{space, sql::duplicates::emails};
use icu_collator::Collator;
use std::collections::HashMap;

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

pub(crate) fn short(body: &Value) -> String {
    let s = text(body).trim_matches(space);
    let mut units = s.encode_utf16();
    let prefix = units.by_ref().take(160).collect::<Vec<_>>();
    // Эмодзи на границе разрывается: от него остаётся U+FFFD.
    let mut out = String::from_utf16_lossy(&prefix);
    if units.next().is_some() {
        out.push('…');
    }
    out
}

impl Card<'_> {
    pub(super) fn conversations(&self) -> Result<JsonResponse> {
        let Some(deal)=self.rows("SELECT d.id,d.name,d.owner_id,u.name owner_name,s.name stage_name,p.name pipeline_name
           FROM deals d JOIN stages s ON s.id=d.stage_id JOIN pipelines p ON p.id=s.pipeline_id
           LEFT JOIN users u ON u.id=d.owner_id WHERE d.id=@id")?.pop() else{return Ok(error(404,"Сделка не найдена"));};
        let contacts = self.chat_contacts()?;
        Ok(reply(json!({"deal":self.policy.present(Kind::Deal,deal)?,
            "conversations":self.groups(&contacts)?,"contacts":contacts,"senders":self.senders()?})))
    }

    fn groups(&self, contacts: &[Value]) -> Result<Vec<Value>> {
        let groups = self.rows(&format!(
            "SELECT conv_key,MAX(id) last_id,
           SUM(direction='incoming' AND seen_at IS NULL) unseen,
           MIN(CASE WHEN direction='incoming' AND seen_at IS NULL THEN created_at END) oldest
           FROM deal_communications WHERE {} GROUP BY conv_key",
            messages::CONVERSATION
        ))?;
        if groups.is_empty() {
            return Ok(vec![]);
        }
        let ids = groups.iter().map(|g| &g["last_id"]).collect::<Vec<_>>();
        let mut stmt = self.db.prepare_cached(
            "SELECT c.*,l.name link_name,c.peer GLOB 'tg@*.[gs][0-9]*' telegram_group
            FROM deal_communications c LEFT JOIN integration_links l ON l.id=c.integration_id
            WHERE c.id IN (SELECT value FROM json_each(?)) ORDER BY c.id DESC",
        )?;
        let rows = stmt
            .query_map([json!(ids).to_string()], object)?
            .collect::<Result<Vec<_>>>()?;
        let by_id: HashMap<_, _> = groups.iter().map(|g| (g["last_id"].as_i64(), g)).collect();
        let mut out = vec![];
        // Сначала маска сообщения. Вместе с невидимым сообщением исчезает вся вкладка.
        for row in self.policy.present_all(Kind::Communication, rows)? {
            let Some(g) = by_id.get(&row["id"].as_i64()) else {
                continue;
            };
            if row["thread"] != g["conv_key"] {
                continue;
            }
            let contact = contacts.iter().find(|c| c["id"] == row["contact_id"]);
            let files = ["attachments", "external_files"]
                .iter()
                .map(|key| row[*key].as_array().map_or(0, Vec::len))
                .sum::<usize>();
            let mut item = json!({"thread":g["conv_key"],"telegram_group":true,
                "link_id":row["integration_id"],"link_name":text(&row["link_name"]),"channel":row["channel"],
                "contact_id":contact.map(|c|&c["id"]),"contact_name":contact.map_or("",|c|text(&c["name"])),
                "peer":row["peer"],"unseen":g["unseen"],"oldest_unseen_at":g["oldest"],"last_id":row["id"],
                "last_at":row["created_at"],"last_direction":row["direction"],"last_text":short(&row["body"]),"last_files":files});
            if row["telegram_group"] != 1 {
                item.as_object_mut().unwrap().shift_remove("telegram_group");
            }
            out.push(item);
        }
        Ok(out)
    }

    fn chat_contacts(&self) -> Result<Vec<Value>> {
        let scope = self.policy.row_sql(Record::Contact, "c");
        let contacts=self.rows(&format!("SELECT c.id,c.name,c.phone,c.work_phone,c.email,c.email2,c.email3
            FROM deal_contacts dc JOIN contacts c ON c.id=dc.contact_id AND c.deleted_at IS NULL AND {scope}
            WHERE dc.deal_id=@id ORDER BY (c.id=(SELECT contact_id FROM deals WHERE id=@id)) DESC,dc.created_at,c.id"))?;
        if contacts.is_empty() {
            return Ok(vec![]);
        }
        let ids = contacts.iter().map(|r| &r["id"]).collect::<Vec<_>>();
        let mut stmt=self.db.prepare_cached("SELECT contact_id,integration_id,channel,peer FROM channel_peers
            INDEXED BY idx_channel_peers_contact WHERE contact_id IN (SELECT value FROM json_each(?))")?;
        let mut rows = stmt.query([json!(ids).to_string()])?;
        let mut peers = HashMap::<i64, Vec<Value>>::new();
        while let Some(row) = rows.next()? {
            let peer = if self.policy.may_address_peer() {
                row.get::<_, String>(3)?
            } else {
                String::new()
            };
            peers.entry(row.get(0)?).or_default().push(json!({"channel":row.get::<_,String>(2)?,"link_id":row.get::<_,i64>(1)?,"peer":peer}));
        }
        let collator = Collator::try_new(Default::default(), Default::default())
            .expect("Встроенные данные ICU");
        contacts.into_iter().map(|row|{
            let phone=["phone","work_phone"].into_iter().map(|key|text(&row[key])).find(|s|!s.is_empty()).unwrap_or_default();
            let email=["email","email2","email3"].into_iter().flat_map(|key|emails(text(&row[key]))).next().unwrap_or_default().to_lowercase();
            let shown=self.policy.present(Kind::Contact,json!({"id":row["id"],"name":row["name"],"phone":phone,"email":email}))?;
            let mut list=peers.remove(&row["id"].as_i64().unwrap()).unwrap_or_default();
            list.sort_by(|a,b|collator.compare(text(&a["channel"]),text(&b["channel"])));
            Ok(json!({"id":row["id"],"name":shown["name"],"phone":shown["phone"],"has_phone":!phone.is_empty(),
                "email":shown["email"],"has_email":!email.is_empty(),"peers":list}))
        }).collect()
    }

    fn senders(&self) -> Result<Value> {
        let mut out = json!({});
        if self.policy.may_start_comms() {
            let mut stmt=self.db.prepare_cached("SELECT integration_links.name,integration_links.channels_json FROM integration_links
                JOIN webhook_endpoints w ON w.id=integration_links.webhook_endpoint_id AND w.active=1
                WHERE integration_links.kind='messaging' AND integration_links.active=1 AND EXISTS (SELECT 1 FROM json_each(w.events_json) WHERE value='message.send')
                ORDER BY integration_links.id")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let channels: Vec<Value> =
                    serde_json::from_str(&row.get::<_, String>(1)?).unwrap_or_default();
                for channel in channels {
                    let code = channel.as_str().unwrap_or_else(|| text(&channel["code"]));
                    if !code.is_empty() && out[code].is_null() {
                        out[code] = row.get::<_, String>(0)?.into();
                    }
                }
            }
        }
        Ok(out)
    }

    pub(super) fn mailing_contact(&self, q: &Params) -> Result<JsonResponse> {
        if !self.policy.may_contact_client() {
            return Ok(error(
                403,
                "Звонить и писать клиенту можно только из браузера",
            ));
        }
        let key = q.single("thread");
        if !messages::valid_thread(key) {
            return Ok(error(400, "Проверьте разговор"));
        }
        // Отказ действует для контакта последнего входящего, а до него — для контакта сообщения или сделки.
        let scope = self.policy.row_sql(Record::Contact, "c");
        let item=self.select(&format!("SELECT c.id,c.name contact_name,o.contact_id IS NOT NULL blocked
            FROM comms_chats t CROSS JOIN deals d ON d.id=t.place
            CROSS JOIN deal_communications last ON last.id=t.last_id
            LEFT JOIN deal_communications m ON m.id=(SELECT i.id FROM deal_communications i INDEXED BY idx_deal_communications_conv
              WHERE i.deal_id=t.place AND i.conv_key=t.conv_key AND i.integration_id=t.integration_id AND i.channel=t.channel
              AND i.kind='message' AND i.source='integration' AND i.direction='incoming' AND i.peer<>'' ORDER BY i.id DESC LIMIT 1)
            JOIN contacts c ON c.id=COALESCE(m.contact_id,last.contact_id,d.contact_id) AND c.deleted_at IS NULL AND {scope}
            LEFT JOIN mailing_optouts o ON o.contact_id=c.id WHERE t.place=@id AND t.conv_key=@key AND d.deleted_at IS NULL"),&[("@key",&key)])?.pop();
        let Some(r) = item else {
            return Ok(reply(json!({"available":false})));
        };
        Ok(reply(self.policy.present(Kind::Deal,json!({"available":true,"contact_id":r["id"],"contact_name":r["contact_name"],"blocked":r["blocked"]==1}))?))
    }
}

#[test]
fn preview_uses_utf16_units() {
    let prefix = "🙂".repeat(80);
    assert_eq!(short(&json!(format!("  {prefix}  "))), prefix);
    assert_eq!(short(&json!(format!("{prefix}я"))), format!("{prefix}…"));
    let cut = short(&json!(format!("я{prefix}")));
    assert!(cut.ends_with("🙂\u{fffd}…"), "{cut}");
}
