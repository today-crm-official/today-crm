use super::*;
use crate::{
    access::{
        Scope,
        catalog::{SECTION_INBOX, SEE_NOTES},
    },
    deals,
};

impl Read<'_> {
    pub(super) fn inbox(&mut self, q: &Query) -> Result<JsonResponse> {
        let state = q.text("state", 20);
        let status = match state.as_str() {
            "" | "pending" => " AND l.status='pending' AND l.suspicious=''",
            "suspicious" => " AND l.status='pending' AND l.suspicious<>''",
            "accepted" | "rejected" => {
                self.bind("state", state);
                " AND l.status=@state"
            }
            "all" => "",
            _ => return Ok(error(400, "Неверный статус")),
        };
        // В отличие от v4 браузер передаёт ровно одну воронку.
        let pipe = positive(q.single("pipeline_id")).unwrap_or_default();
        if self.policy.decide(Record::Pipeline, pipe, Action::Read)? != Decision::Allowed {
            return Ok(error(400, "Укажите воронку"));
        }
        self.bind("pipe", pipe);
        let mut filter = format!(
            "WHERE l.pipeline_id=@pipe AND {}{status}",
            self.policy.list_sql(Record::Lead, "l")
        );
        for (key, col) in [
            ("created_range", "created_at"),
            ("resolved_range", "resolved_at"),
        ] {
            if let Some((from, to)) = query::range(&q.string(key)) {
                for (value, op, suffix) in [(from, ">=", "From"), (to, "<=", "To")] {
                    if !value.is_empty() {
                        let param = format!("{key}{suffix}");
                        filter
                            .push_str(&format!(" AND julianday(l.{col}) {op} julianday(@{param})"));
                        self.bind(&param, value.to_owned());
                    }
                }
            }
        }
        if !q.string("source").is_empty() {
            filter.push_str(" AND l.source=@source");
            self.bind("source", q.text("source", 200));
        }
        let asked = q.text("q", 200);
        let text = self.policy.search_terms(asked.trim_matches(crate::space));
        if crate::access::present::search_nothing(&asked, &text) {
            return Ok(page_response(vec![], 0, Some(q.page(500, 500))));
        } else if !text.is_empty() {
            self.bind("wanted", text.to_lowercase());
            let columns = self.policy.search_columns(
                true,
                &[
                    "title",
                    "contact_name",
                    "company_name",
                    "email",
                    "phone",
                    "website",
                ],
            );
            let checks = columns
                .iter()
                .map(|name| format!("contains_search(l.{name},@wanted)"))
                .collect::<Vec<_>>();
            filter += &format!(" AND ({})", checks.join(" OR "));
        }
        let total = self.count(&format!("FROM inbox_leads l {filter}"))?;
        let page = q.page(500, 500);
        self.page(page);
        // Второй deal_id затирает номер из l.* даже для уже разобранной заявки.
        let items=self.rows(&format!("SELECT l.*,ld.id deal_id,u.name resolved_by_name,
      CASE WHEN l.peer_key IS NULL THEN NULL ELSE COALESCE(
      (SELECT CASE WHEN c.kind<>'call' THEN c.channel WHEN c.status IN ('missed','busy','failed') THEN 'call-missed'
        WHEN c.direction='incoming' THEN 'call-in' ELSE 'call-out' END
        FROM deal_communications c WHERE c.inbox_lead_id=l.id ORDER BY c.id LIMIT 1),
      CASE WHEN l.title LIKE 'Звонок:%' THEN 'call-in' ELSE 'message' END) END comms_source
      FROM inbox_leads l LEFT JOIN deals ld ON ld.id=l.deal_id AND {}
      LEFT JOIN users u ON u.id=l.resolved_by {filter} ORDER BY l.id DESC LIMIT @limit OFFSET @offset",self.policy.row_sql(Record::Deal,"ld")))?;
        Ok(page_response(
            self.policy.present_all(Kind::Lead, items)?,
            total,
            Some(page),
        ))
    }
    pub(super) fn messages(&mut self, q: &Query, id: i64, record: Record) -> Result<JsonResponse> {
        let (column, extra, missing) = if record == Record::Chat {
            ("chat_id", "", "Диалог не найден")
        } else {
            (
                "inbox_lead_id",
                ",c.peer GLOB 'tg@*.[gs][0-9]*' telegram_group",
                "Заявка не найдена",
            )
        };
        if self.policy.decide(record, id, Action::Read)? != Decision::Allowed {
            return Ok(error(404, missing));
        }
        self.bind("id", id);
        let page = q.page(100, 500);
        self.page(page);
        let total = self.count(&format!("FROM deal_communications WHERE {column}=@id"))?;
        let mut items=self.rows(&format!("SELECT c.*,u.name author,l.name link_name{extra}
      FROM deal_communications c LEFT JOIN users u ON u.id=c.user_id
      LEFT JOIN integration_links l ON l.id=c.integration_id WHERE c.{column}=@id ORDER BY c.id LIMIT @limit OFFSET @offset"))?;
        deals::with_files(self.db, &mut items)?;
        Ok(page_response(
            self.policy.present_all(Kind::Communication, items)?,
            total,
            Some(page),
        ))
    }
}

impl Read<'_> {
    pub(super) fn dialogs(&mut self, q: &Query) -> Result<JsonResponse> {
        let tab = if q.contains("tab") {
            q.single("tab")
        } else {
            "all"
        };
        if !matches!(tab, "all" | "mine" | "waiting") {
            return Ok(error(400, "Проверьте вкладку: all, mine или waiting"));
        }
        let channel = q.string("channel");
        if channel.len() > 32
            || !channel
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_.-".contains(&c))
        {
            return Ok(error(400, "Проверьте канал"));
        }
        let before = if q.contains("before") {
            let Some(n) = positive(q.single("before")) else {
                return Ok(error(400, "Проверьте курсор before"));
            };
            n
        } else {
            9_007_199_254_740_991
        };
        if !self.policy.can(SEE_NOTES) {
            return Ok(ok(json!([])));
        }
        if q.repeated("q") {
            return Ok(error(400, "Проверьте запрос"));
        }
        let asked = q.text("q", 120);
        let searching = !asked.is_empty();
        if searching {
            let hits = self.chat_matches(tab, &asked)?;
            if hits.is_empty() {
                return Ok(ok(json!([])));
            }
            self.bind("matches", json!(hits).to_string());
        }
        let limit = q.page(50, 50).limit;
        self.bind("take", limit + 1);
        self.bind("before", before);
        let mut filter = String::from("t.last_id<@before");
        if !channel.is_empty() {
            filter.push_str(" AND t.channel=@channel");
            self.bind("channel", channel.clone());
        }
        if tab == "waiting" {
            filter.push_str(" AND t.waiting=1");
        }
        let owned = self.policy.scope() == Scope::Own;
        let mine = owned || tab == "mine";
        let leads = tab != "mine" && self.policy.can(SECTION_INBOX);
        let index = match (mine, channel.is_empty(), tab == "waiting") {
            (true, _, _) => "owner",
            (_, true, true) => "waiting",
            (_, false, true) => "channel_waiting",
            (_, false, false) => "channel",
            _ => "last",
        };
        let deal = format!(
            "t.place>0 {} AND EXISTS(SELECT 1 FROM deals d WHERE d.id=t.place AND d.deleted_at IS NULL AND {})",
            if mine { "AND t.owner_id=@me" } else { "" },
            self.policy.row_sql(Record::Deal, "d")
        );
        let other=format!("(t.place<0 AND EXISTS(SELECT 1 FROM inbox_leads l WHERE l.id=-t.place AND l.status='pending' AND {}))
      OR (t.place=0 AND EXISTS(SELECT 1 FROM chat_rooms r JOIN pipelines p ON p.id=r.pipeline_id WHERE r.conv_key=t.conv_key AND {}))",
      self.policy.row_sql(Record::Lead,"l"), self.policy.row_sql(Record::Pipeline,"p"));
        let half = |idx: &str, where_: &str| {
            let from = if searching {
                "json_each(@matches) m CROSS JOIN comms_chats t INDEXED BY sqlite_autoindex_comms_chats_1 ON t.place=json_extract(m.value,'$[0]') AND (json_array_length(m.value)=1 OR t.conv_key=json_extract(m.value,'$[1]'))".to_owned()
            } else {
                format!("comms_chats t INDEXED BY idx_comms_chats_{idx}")
            };
            format!(
                "SELECT t.place,t.conv_key,t.integration_id,t.channel,t.last_id,t.waiting,t.unseen
       FROM {from}
       WHERE {filter} AND ({where_}) ORDER BY t.last_id DESC LIMIT @take"
            )
        };
        // У своих сделок и входящих разные индексы. Склеиваем только две ограниченные страницы.
        let page = if !searching && owned && leads {
            format!(
                "SELECT * FROM ({}) UNION ALL SELECT * FROM ({}) ORDER BY last_id DESC LIMIT @take",
                half(index, &deal),
                half("leads", &format!("t.place<=0 AND ({other})"))
            )
        } else if leads {
            half(index, &format!("({deal}) OR {other}"))
        } else {
            half(index, &deal)
        };
        let mut rows=self.rows(&format!("WITH page AS MATERIALIZED ({page})
      SELECT t.*,d.id deal_id,d.name deal_name,d.owner_id,u.name owner_name,d.stage_id,s.name stage_name,s.color stage_color,
      COALESCE(s.pipeline_id,l.pipeline_id,r.pipeline_id) pipeline_id,dc.name deal_contact,
      l.id lead_id,l.title lead_title,l.contact_name lead_contact,r.id chat_id,r.contact_name chat_contact,
      c.kind,c.source,c.peer,c.peer GLOB 'tg@*.[gs][0-9]*' telegram_group,c.direction,c.body,c.created_at,c.status,c.contact_id,{} peer_contact_name
      FROM page t LEFT JOIN deals d ON t.place>0 AND d.id=t.place LEFT JOIN stages s ON s.id=d.stage_id
      LEFT JOIN users u ON u.id=d.owner_id LEFT JOIN contacts dc ON dc.id=d.contact_id AND dc.deleted_at IS NULL
      LEFT JOIN inbox_leads l ON t.place<0 AND l.id=-t.place LEFT JOIN chat_rooms r ON t.place=0 AND r.conv_key=t.conv_key
      LEFT JOIN deal_communications c ON c.id=t.last_id
      LEFT JOIN contacts ct ON ct.id=c.contact_id AND ct.deleted_at IS NULL AND {}
      ORDER BY t.last_id DESC",self.policy.masked_name_sql("ct.name"),self.policy.row_sql(Record::Contact,"ct")))?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let mut titles = std::collections::HashMap::new();
        for link in
            self.rows("SELECT id,channels_json FROM integration_links WHERE kind='messaging'")?
        {
            for item in visible_channels(&link) {
                titles.insert(
                    (link["id"].as_i64(), item["code"].to_string()),
                    item["title"].clone(),
                );
            }
        }
        let mut out = vec![];
        for row in rows {
            // Маски применяются к каждому источнику до выбора имени и обрезки превью.
            let deal = self.policy.present(
                Kind::Deal,
                json!({"name":row["deal_name"],"contact_name":row["deal_contact"]}),
            )?;
            let lead=self.policy.present(Kind::Lead,json!({"title":row["lead_title"],"contact_name":if row["chat_id"].is_null(){&row["lead_contact"]}else{&row["chat_contact"]}}))?;
            let msg = self.policy.present(Kind::Communication, row.clone())?;
            let name = [
                &msg["peer_contact_name"],
                &deal["contact_name"],
                &lead["contact_name"],
            ]
            .into_iter()
            .filter_map(Value::as_str)
            .find(|s| !s.is_empty())
            .unwrap_or_default();
            let title = titles
                .get(&(row["integration_id"].as_i64(), row["channel"].to_string()))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let mut item = json!({"id":format!("{}:{}",row["place"],row["conv_key"].as_str().unwrap_or_default()),"deal_id":row["deal_id"],"lead_id":row["lead_id"]});
            if !row["chat_id"].is_null() {
                item["chat_id"] = row["chat_id"].clone();
            }
            if msg["telegram_group"] == 1 {
                item["telegram_group"] = true.into();
            }
            let rest = json!({"thread":row["conv_key"],"channel":row["channel"],"channel_title":title,"name":name,
        "deal_name":deal["name"],"lead_title":lead["title"],"stage_id":row["stage_id"],"stage_name":row["stage_name"],
        "stage_color":row["stage_color"],"pipeline_id":row["pipeline_id"],"owner_id":row["owner_id"],"owner_name":row["owner_name"],
        "last_id":row["last_id"],"last_at":msg["created_at"],"last_direction":msg["direction"],"last_text":deals::short(&msg["body"]),
        "waiting":row["waiting"]==1,"unseen":row["unseen"]});
            if let (Value::Object(target), Value::Object(fields)) = (&mut item, rest) {
                target.extend(fields);
            }
            out.push(item);
        }
        let mut res = ok(&out);
        if more && let Some(last) = out.last() {
            res.headers
                .insert("x-next-before", last["last_id"].to_string());
            res.headers
                .insert("access-control-expose-headers", "X-Next-Before".into());
        }
        Ok(res)
    }
}
