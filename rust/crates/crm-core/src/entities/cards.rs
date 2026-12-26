use super::*;

pub(super) const CHECKLIST:&str="(SELECT COUNT(*) FROM task_checklist_items ci WHERE ci.task_id=t.id) checklist_total,
    (SELECT COUNT(*) FROM task_checklist_items ci WHERE ci.task_id=t.id AND ci.done_at IS NOT NULL) checklist_done";

impl Read<'_> {
    pub(super) fn card(&mut self, e: Entity) -> Result<JsonResponse> {
        let mut card = self.one(&format!(
            "{} WHERE r.id=@id AND r.deleted_at IS NULL",
            self.entity_select(e)
        ))?;
        let mut history = self.history(0, 100)?;
        if e == Entity::Company {
            card["contacts"]=self.rows(&format!("SELECT c.* FROM contacts c WHERE c.company_id=@id AND c.deleted_at IS NULL AND {} ORDER BY c.id DESC",self.policy.row_sql(Record::Contact,"c")))?.into();
        }
        // У контакта две независимые связи. UNION убирает повтор основной связи
        // без проверки EXISTS для каждой сделки базы.
        let link = match e {
            Entity::Contact => {
                "d.id IN (SELECT id FROM deals WHERE contact_id=@id AND deleted_at IS NULL
                UNION SELECT deal_id FROM deal_contacts WHERE contact_id=@id)"
            }
            Entity::Company => "d.company_id=@id",
        };
        let task = self.policy.row_sql(Record::Task, "t");
        let deal = self.policy.row_sql(Record::Deal, "d");
        let deals=self.rows(&format!("SELECT d.*,s.name stage_name,s.color stage_color,s.pipeline_id,s.kind,p.name pipeline_name,u.name owner_name,c.name contact_name,co.name company_name,co.phone company_phone,co.email company_email,co.website company_website,co.address company_address,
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
            WHERE {link} AND d.deleted_at IS NULL AND {deal} ORDER BY d.id DESC"))?;
        let ids = deals
            .iter()
            .map(|d| d["id"].as_i64().unwrap())
            .collect::<Vec<_>>();
        self.bind("ids", json!(ids).to_string());
        card["deals"] = deals.into();
        if e == Entity::Contact {
            card["comms_chat"] = if ids.is_empty() {
                json!([])
            } else {
                self.chats()?
            };
        }
        // Задача на скрытой сделке видна по прямой связи. Для косвенной
        // достаточно номеров сделок из уже проверенной части карточки.
        let fk = match e {
            Entity::Contact => "contact_id",
            Entity::Company => "company_id",
        };
        let order = match e {
            Entity::Contact => "t.id DESC",
            Entity::Company => "t.completed_at IS NOT NULL,t.due_at,t.id DESC",
        };
        let contact = self.policy.row_sql(Record::Contact, "vc");
        let company = self.policy.row_sql(Record::Company, "vco");
        card["tasks"]=self.rows(&format!("SELECT t.*,d.id deal_id,vc.id contact_id,vco.id company_id,d.name deal_name,u.name owner_name,{CHECKLIST}
            FROM tasks t LEFT JOIN deals d ON d.id=t.deal_id AND d.deleted_at IS NULL AND {deal}
            LEFT JOIN contacts vc ON vc.id=t.contact_id AND vc.deleted_at IS NULL AND {contact}
            LEFT JOIN companies vco ON vco.id=t.company_id AND vco.deleted_at IS NULL AND {company}
            LEFT JOIN users u ON u.id=t.owner_id
            WHERE t.id IN (SELECT id FROM tasks WHERE {fk}=@id UNION SELECT id FROM tasks WHERE deal_id IN (SELECT value FROM json_each(@ids)))
            AND t.deleted_at IS NULL AND (t.deal_id IS NULL OR NOT EXISTS(SELECT 1 FROM deals x WHERE x.id=t.deal_id AND x.deleted_at IS NOT NULL))
            AND {task} ORDER BY {order}"))?.into();
        card["activity"] = history["items"].take();
        card["activity_total"] = history["total"].take();
        card["timeline_notes"] = self
            .rows(
                "SELECT n.*,u.name author FROM entity_notes n LEFT JOIN users u ON u.id=n.user_id
            WHERE n.entity_type=@kind AND n.entity_id=@id ORDER BY n.id DESC",
            )?
            .into();
        card["custom_fields"]=self.rows("SELECT f.*,COALESCE(v.value,'') value FROM custom_fields f LEFT JOIN custom_field_values v ON v.field_id=f.id AND v.entity_id=@id
            WHERE f.entity_type=@kind ORDER BY f.sort_order,f.id")?.into();
        card["attachments"]=self.rows("SELECT a.id,a.filename,a.mime_type,a.byte_size,a.created_at,u.name author FROM attachments a LEFT JOIN users u ON u.id=a.user_id
            WHERE a.entity_type=@kind AND a.entity_id=@id ORDER BY a.id DESC")?.into();
        Ok(ok(self.policy.present(e.kind(), card)?))
    }

    fn chats(&mut self) -> Result<Value> {
        // Порядок каналов как у Map в Node. Если есть новые сообщения,
        // нужна сделка самого раннего из них, иначе — последнего сообщения.
        struct Chat {
            channel: String,
            deal: i64,
            unseen: i64,
            oldest: String,
        }
        let mut chats: Vec<Chat> = vec![];
        let mut unseen=self.statement("SELECT deal_id,channel,COUNT(*),MIN(created_at)
            FROM deal_communications INDEXED BY idx_deal_communications_unseen
            WHERE deal_id IN (SELECT value FROM json_each(@ids)) AND direction='incoming' AND seen_at IS NULL
            AND contact_id=@id AND kind IN ('message','email') AND conv_key IS NOT NULL AND channel IS NOT NULL GROUP BY deal_id,channel")?;
        let mut rows = unseen.raw_query();
        while let Some(row) = rows.next()? {
            let next = Chat {
                deal: row.get(0)?,
                channel: row.get(1)?,
                unseen: row.get(2)?,
                oldest: row.get(3)?,
            };
            if let Some(chat) = chats.iter_mut().find(|c| c.channel == next.channel) {
                chat.unseen += next.unseen;
                if next.oldest < chat.oldest {
                    chat.deal = next.deal;
                    chat.oldest = next.oldest;
                }
            } else {
                chats.push(next)
            }
        }
        let mut last=self.statement("SELECT deal_id FROM deal_communications INDEXED BY idx_deal_communications_contact
            WHERE contact_id=@id AND channel=@channel AND kind IN ('message','email') AND conv_key IS NOT NULL
            AND deal_id IN (SELECT value FROM json_each(@ids)) ORDER BY created_at DESC LIMIT 1")?;
        let index = last.parameter_index("@channel")?.unwrap();
        let mut seen = std::collections::HashSet::new();
        for link in self.rows(
            "SELECT channels_json FROM integration_links WHERE kind IN ('messaging','mail')",
        )? {
            let channels = serde_json::from_str::<Vec<Value>>(
                link["channels_json"].as_str().unwrap_or_default(),
            )
            .unwrap_or_default();
            for entry in channels {
                let Some(code) = entry.as_str().or_else(|| entry["code"].as_str()) else {
                    continue;
                };
                if code.is_empty()
                    || !seen.insert(code.to_owned())
                    || chats.iter().any(|c| c.channel == code)
                {
                    continue;
                }
                last.raw_bind_parameter(index, code)?;
                if let Some(row) = last.raw_query().next()? {
                    chats.push(Chat {
                        channel: code.into(),
                        deal: row.get(0)?,
                        unseen: 0,
                        oldest: String::new(),
                    });
                }
            }
        }
        Ok(Value::Array(
            chats
                .into_iter()
                .map(|c| json!({"channel":c.channel,"deal_id":c.deal,"unseen":c.unseen}))
                .collect(),
        ))
    }
}
