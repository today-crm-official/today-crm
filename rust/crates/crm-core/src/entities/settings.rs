use super::*;
use crate::access::{catalog::*, present::mask_pipelines};

impl Read<'_> {
    pub(super) fn rights(&self) -> Result<JsonResponse> {
        Ok(ok(RIGHTS.iter().map(|r|json!({"code":r.code,"section":r.section,"title":r.title,"short":r.short,"guest":r.guest})).collect::<Vec<_>>()))
    }
    pub(super) fn access_history(&mut self, q: &Query) -> Result<JsonResponse> {
        let kind = q.single("type");
        let (table, right) = match kind {
            "user" => ("users", SETTINGS_USERS),
            "role" => ("roles", SETTINGS_ROLES),
            _ => return Ok(error(400, "Проверьте вид записи")),
        };
        if !self.policy.can(right) {
            return Ok(forbidden());
        }
        let id = positive(q.single("id")).unwrap_or_default();
        self.bind("id", id);
        self.bind("type", kind.to_owned());
        if self.count(&format!("FROM {table} WHERE id=@id"))? == 0 {
            return Ok(error(404, "Не найдено"));
        }
        if !self.policy.may_read_access_history(kind, id)? {
            return Ok(forbidden());
        }
        let names = self.policy.history_pipeline_names()?;
        let rows=self.rows("SELECT x.id,x.created_at,x.user_id author_id,u.name author_name,x.target_name,x.event
     FROM access_activity x LEFT JOIN users u ON u.id=x.user_id WHERE x.target_type=@type AND x.target_id=@id
     ORDER BY x.created_at DESC,x.id DESC LIMIT 20")?;
        let out=rows.into_iter().map(|r|{
       let event=text(&r["event"]);
       let event=if kind=="user"{event.strip_prefix(&format!("{}: ",text(&r["target_name"]))).unwrap_or(event)}else{event};
       json!({"id":r["id"],"created_at":r["created_at"],"author_id":r["author_id"],"author_name":r["author_name"],"text":mask_pipelines(event,names.as_deref())})
    }).collect::<Vec<_>>();
        Ok(ok(out))
    }
    pub(super) fn invites(&self) -> Result<JsonResponse> {
        if std::env::var("TODAY_CRM_GUESTS")
            .or_else(|_| std::env::var("OPENCRM_GUESTS"))
            .as_deref()
            != Ok("1")
        {
            return Ok(error(404, "Не найдено"));
        }
        let pipes = self.rows("SELECT id,name FROM pipelines")?;
        let rows=self.rows("SELECT i.id,i.note,i.role_id,r.name role_name,i.pipeline_ids_json,i.access_json,i.created_at,i.expires_at,
       i.accepted_at,i.revoked_at,i.user_id,u.name user_name,a.name author_name FROM invites i JOIN roles r ON r.id=i.role_id
       LEFT JOIN users u ON u.id=i.user_id LEFT JOIN users a ON a.id=i.created_by ORDER BY i.created_at DESC,i.id DESC")?;
        let mut out = vec![];
        let now = now_ms() / 1000;
        for r in rows {
            let ids = serde_json::from_str::<Vec<i64>>(text(&r["pipeline_ids_json"]))
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            if !self.policy.see_invite(&ids) {
                continue;
            }
            let visible = ids
                .iter()
                .filter_map(|&id| pipes.iter().find(|p| p["id"] == id))
                .collect::<Vec<_>>();
            let status = if !r["revoked_at"].is_null() {
                "revoked"
            } else if !r["accepted_at"].is_null() {
                "accepted"
            } else if r["expires_at"].as_i64().unwrap_or_default() <= now {
                "expired"
            } else {
                "active"
            };
            out.push(json!({"id":r["id"],"note":r["note"],"role_id":r["role_id"],"role_name":r["role_name"],"pipelines":visible,
        "access":parse(&r["access_json"]),"status":status,"created_at":r["created_at"],"expires_at":r["expires_at"],"accepted_at":r["accepted_at"],
        "user_id":r["user_id"],"user_name":r["user_name"],"author_name":r["author_name"]}));
        }
        Ok(ok(out))
    }
    pub(super) fn pipeline(&mut self, id: i64, h: &Handler, q: &Query) -> Result<JsonResponse> {
        if matches!(h, Handler::CopyPreview(_)) && !self.policy.may_copy_pipeline() {
            return Ok(error(403, "Копировать воронку может только администратор"));
        }
        if self.policy.decide(Record::Pipeline, id, Action::Read)? != Decision::Allowed {
            return Ok(error(404, "Воронка не найдена"));
        }
        self.bind("id", id);
        match h{
      Handler::Forms(_)=>Ok(ok(self.rows("SELECT id,pipeline_id,title,token,active,created_at FROM lead_forms WHERE pipeline_id=@id ORDER BY id DESC")?)),
      Handler::CopyPreview(_)=>{
        let from=format!("FROM stages s CROSS JOIN deals d ON d.stage_id=s.id WHERE s.pipeline_id=@id AND d.deleted_at IS NULL AND {}",self.policy.list_sql(Record::Deal,"d"));
        let count=self.count(&from)?;
        let stage=self.rows("SELECT name FROM stages WHERE pipeline_id=@id AND kind='active' ORDER BY sort_order,id LIMIT 1")?.first().map(|r|r["name"].clone()).unwrap_or(json!(""));
        let ids=match positive(q.single("owner_id")){Some(n)=>vec![n],None=>self.rows(&format!("SELECT DISTINCT d.owner_id {from}"))?.iter().filter_map(|r|r["owner_id"].as_i64()).collect()};
        let hidden=self.policy.copy_hidden_owners(&ids,id,!matches!(q.single("assign"),"false"|"0"))?.into_iter().map(|(id,name)|json!({"id":id,"name":name})).collect::<Vec<_>>();
        Ok(ok(json!({"count":count,"stage":stage,"hidden":hidden})))
      }

      _=>{
        let rows=self.rows("SELECT t.* FROM stage_triggers t JOIN stages s ON s.id=t.stage_id WHERE s.pipeline_id=@id ORDER BY t.stage_id,t.position,t.id")?;
        let mut out=vec![];
        for mut r in rows{
           let mut config=parse(&r["config_json"]);
           if !config.is_object(){config=json!({})}
           if matches!(h,Handler::Automations(_)){
             if r["event"]=="enter"&&r["action"]=="task"{
               let mut item=json!({"id":r["id"],"stage_id":r["stage_id"]});
               for (to,from) in [("task_title","title"),("due_days","due_days")]{if let Some(value)=config.get(from){item[to]=value.clone();}}
               out.push(item);
             }
           }else{
             remove(&mut r,"config_json");
             r["config"]=config;out.push(r);
           }
        }
        Ok(ok(out))
      }
    }
    }
}

impl Read<'_> {
    pub(super) fn report_prefs(&self) -> Result<JsonResponse> {
        let state = self
            .rows("SELECT state_json FROM report_prefs WHERE user_id=@me")?
            .first()
            .map(|r| parse(&r["state_json"]));
        Ok(ok(json!({"state":state})))
    }
    pub(super) fn my_reports(&self) -> Result<JsonResponse> {
        Ok(ok(self.rows("SELECT id,name,tab,filters_json FROM saved_reports WHERE user_id=@me ORDER BY name COLLATE NOCASE,id")?.iter().map(|r|json!({"id":r["id"],"name":r["name"],"tab":r["tab"],"filters":parse(&r["filters_json"])})).collect::<Vec<_>>()))
    }
}
