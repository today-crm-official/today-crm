use super::{people::valid, *};
use rusqlite::Statement;
use serde_json::json;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Record {
    Deal,
    Contact,
    Company,
    Task,
    Lead,
    Pipeline,
    Stage,
    Communication,
    Note,
    Attachment,
    Checklist,
    Chat,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Trash {
    Live,
    Include,
    Only,
}
impl Record {
    pub fn table(self) -> &'static str {
        match self {
            Self::Deal => "deals",
            Self::Contact => "contacts",
            Self::Company => "companies",
            Self::Task => "tasks",
            Self::Lead => "inbox_leads",
            Self::Pipeline => "pipelines",
            Self::Stage => "stages",
            Self::Communication => "deal_communications",
            Self::Note => "notes",
            Self::Attachment => "attachments",
            Self::Checklist => "task_checklist_items",
            Self::Chat => "chat_rooms",
        }
    }
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportBounds {
    pub pipeline_ids: Vec<i64>,
    pub owner_ids: Vec<i64>,
    pub people: Option<Vec<i64>>,
    pub all_pipelines: bool,
}
fn alias(a: &str) {
    assert!(
        a.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && a.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
        "Неверный псевдоним таблицы: {a}"
    )
}
fn and(parts: Vec<String>) -> String {
    match parts.len() {
        0 => "1".into(),
        1 => parts.into_iter().next().unwrap(),
        _ => format!("({})", parts.join(" AND ")),
    }
}
const PIPES: &str = "(SELECT value FROM json_each(@scopePipes))";
impl Policy<'_> {
    /// После привязки дополнительных параметров запроса используйте raw_query.
    pub fn bind(&self, stmt: &mut Statement<'_>) -> Result<()> {
        if let Some(i) = stmt.parameter_index("@me")? {
            stmt.raw_bind_parameter(i, self.me)?
        }
        if let Some(i) = stmt.parameter_index("@team")? {
            stmt.raw_bind_parameter(i, json!(self.team).to_string())?
        }
        if let Some(i) = stmt.parameter_index("@scopePipes")? {
            stmt.raw_bind_parameter(i, json!(self.pipes).to_string())?
        }
        Ok(())
    }
    pub(super) fn owner_sql(&self, col: &str) -> Option<String> {
        match self.scope {
            Scope::All => None,
            Scope::Own => Some(format!("{col}=@me")),
            Scope::Group => Some(format!("{col} IN (SELECT value FROM json_each(@team))")),
        }
    }
    pub fn sees_all_deals(&self) -> bool {
        self.scope == Scope::All && self.pipes.is_none()
    }
    fn deal(&self, a: &str) -> String {
        let mut parts: Vec<_> = self
            .owner_sql(&format!("{a}.owner_id"))
            .into_iter()
            .collect();
        if self.pipes.is_some() {
            parts.push(format!(
                "{a}.stage_id IN (SELECT st.id FROM stages st WHERE st.pipeline_id IN {PIPES})"
            ))
        }
        and(parts)
    }
    fn lead(&self, a: &str) -> String {
        let mut parts = vec![];
        if self.pipes.is_some() {
            parts.push(format!("{a}.pipeline_id IN {PIPES}"))
        }
        if let Some(owner) = self.owner_sql(&format!("{a}.resolved_by")) {
            parts.push(format!("({a}.status='pending' OR {owner})"))
        }
        and(parts)
    }
    pub(crate) fn deep_task_sql(&self) -> String {
        self.task_scope("t", true, true)
    }
    fn task(&self, a: &str, list: bool) -> String {
        self.task_scope(a, list, false)
    }
    fn task_scope(&self, a: &str, list: bool, deep: bool) -> String {
        if !self.can(SEE_NOTES) {
            return if self.role.guest() {
                format!("{a}.id IN (SELECT NULL WHERE 0)")
            } else {
                format!("{a}.owner_id=@me")
            };
        }
        if self.sees_all_deals() {
            return "1".into();
        }
        // В списке начинаем с индекса ответственных, а не с полного перебора задач.
        if list && let Some(owner) = self.owner_sql("lst_o.owner_id") {
            return format!(
                "{a}.id IN (SELECT lst_o.id FROM tasks lst_o WHERE {owner} UNION SELECT lst_dt.id FROM deals lst_d CROSS JOIN tasks lst_dt ON lst_dt.deal_id=lst_d.id WHERE lst_d.deleted_at IS NULL AND {})",
                self.deal("lst_d")
            );
        }
        // Для дальней страницы собираем доступные сделки назначенных воронок
        // один раз. Ветка своих задач и запрет для гостя остаются общими.
        let via = if deep {
            format!(
                "{a}.deal_id IN (SELECT td.id FROM deals td WHERE td.deleted_at IS NULL AND {})",
                self.deal("td")
            )
        } else {
            self.via_deal(a)
        };
        if self.role.guest() {
            return via;
        }
        let owner = self
            .owner_sql(&format!("{a}.owner_id"))
            .unwrap_or_else(|| format!("{a}.owner_id=@me"));
        format!("({owner} OR {via})")
    }
    fn via_deal(&self, a: &str) -> String {
        let d = format!("{a}_d");
        format!(
            "EXISTS(SELECT 1 FROM deals {d} WHERE {d}.id={a}.deal_id AND {d}.deleted_at IS NULL AND {})",
            self.deal(&d)
        )
    }
    /// None означает отсутствие короткого списка. Фильтр строки остаётся обязательным.
    pub fn visible_entity_ids(&self, kind: Record) -> Result<Option<Vec<i64>>> {
        assert!(matches!(kind, Record::Contact | Record::Company));
        if self.can(SECTION_BASE) || self.sees_all_deals() {
            return Ok(None);
        }
        let sql = format!(
            "SELECT e.id FROM {} e WHERE e.deleted_at IS NULL AND {} ORDER BY e.id",
            kind.table(),
            self.list_sql(kind, "e")
        );
        let mut stmt = self.db.prepare_cached(&sql)?;
        self.bind(&mut stmt)?;
        stmt.raw_query()
            .mapped(|r| r.get(0))
            .collect::<Result<_>>()
            .map(Some)
    }
    pub fn entity_ids_sql(&self, kind: Record) -> Option<String> {
        assert!(matches!(kind, Record::Contact | Record::Company));
        (!self.can(SECTION_BASE)).then(|| self.entity_ids(kind))
    }
    pub fn hidden_pipeline(&self, id: i64) -> Result<bool> {
        Ok(self.pipes.is_some() && !self.visible(Record::Pipeline, id, Trash::Live)?)
    }
    fn entity_ids(&self, kind: Record) -> String {
        let field = if kind == Record::Contact {
            "contact_id"
        } else {
            "company_id"
        };
        let mut parts = vec![];
        if !self.role.guest() {
            parts.push(format!(
                "SELECT vis_e.id FROM {} vis_e WHERE vis_e.owner_id=@me",
                kind.table()
            ))
        }
        parts.push(format!("SELECT vis_d.{field} FROM deals vis_d WHERE vis_d.{field} IS NOT NULL AND vis_d.deleted_at IS NULL AND {}",self.deal("vis_d")));
        if kind == Record::Contact {
            parts.push(format!("SELECT vis_dc.contact_id FROM deals vis_d2 CROSS JOIN deal_contacts vis_dc ON vis_dc.deal_id=vis_d2.id WHERE vis_d2.deleted_at IS NULL AND {}",self.deal("vis_d2")))
        }
        parts.join(" UNION ")
    }
    fn entity(&self, kind: Record, a: &str, list: bool) -> String {
        if self.can(SECTION_BASE) {
            return "1".into();
        }
        if list && !self.sees_all_deals() {
            return format!("{a}.id IN ({})", self.entity_ids(kind));
        }
        let name = if kind == Record::Contact {
            "contact"
        } else {
            "company"
        };
        let mut parts = vec![];
        if !self.role.guest() {
            parts.push(format!("{a}.owner_id=@me"))
        }
        parts.push(format!("EXISTS(SELECT 1 FROM deals {a}_d INDEXED BY idx_deals_{name}_live WHERE {a}_d.{name}_id={a}.id AND {a}_d.deleted_at IS NULL AND {})",self.deal(&format!("{a}_d"))));
        if kind == Record::Contact {
            parts.push(format!("EXISTS(SELECT 1 FROM deal_contacts {a}_dc INDEXED BY idx_deal_contacts_contact CROSS JOIN deals {a}_d2 ON {a}_d2.id={a}_dc.deal_id WHERE {a}_dc.contact_id={a}.id AND {a}_d2.deleted_at IS NULL AND {})",self.deal(&format!("{a}_d2"))))
        }
        format!("({})", parts.join(" OR "))
    }
    fn attachment(&self, a: &str) -> String {
        if !self.can(SEE_FILES) {
            return "0".into();
        }
        let mut parts = vec![];
        for (k, name) in [
            (Record::Deal, "deal"),
            (Record::Contact, "contact"),
            (Record::Company, "company"),
        ] {
            let parent = format!("{a}_{name}");
            let scope = self.predicate(k, &parent, false);
            parts.push(format!("({a}.entity_type='{name}' AND EXISTS(SELECT 1 FROM {} {parent} WHERE {parent}.id={a}.entity_id AND {parent}.deleted_at IS NULL AND {scope}))",k.table()))
        }
        format!("({})", parts.join(" OR "))
    }
    fn predicate(&self, k: Record, a: &str, list: bool) -> String {
        use Record::*;
        alias(a);
        match k {
            Deal => self.deal(a),
            Lead => self.lead(a),
            Task => self.task(a, list),
            Contact | Company => self.entity(k, a, list),
            Pipeline => {
                if self.pipes.is_none() {
                    "1".into()
                } else {
                    format!("{a}.id IN {PIPES}")
                }
            }
            Chat if !self.can(SECTION_INBOX) || !self.can(SEE_NOTES) => "0".into(),
            Stage | Chat => format!(
                "EXISTS(SELECT 1 FROM pipelines {a}_p WHERE {a}_p.id={a}.pipeline_id AND {})",
                self.predicate(Pipeline, &format!("{a}_p"), false)
            ),
            Attachment => self.attachment(a),
            Note | Communication | Checklist if !self.can(SEE_NOTES) => "0".into(),
            Note => self.via_deal(a),
            Checklist => format!(
                "EXISTS(SELECT 1 FROM tasks {a}_t WHERE {a}_t.id={a}.task_id AND {a}_t.deleted_at IS NULL AND {})",
                self.task(&format!("{a}_t"), false)
            ),
            Communication => {
                let mut parts = vec![format!(
                    "({a}.deal_id IS NOT NULL AND {})",
                    self.via_deal(a)
                )];
                if self.can(SECTION_INBOX) {
                    parts.push(format!("({a}.inbox_lead_id IS NOT NULL AND EXISTS(SELECT 1 FROM inbox_leads {a}_l WHERE {a}_l.id={a}.inbox_lead_id AND {}))",self.lead(&format!("{a}_l"))))
                }
                format!("({})", parts.join(" OR "))
            }
        }
    }
    // Видимость для потока загрузки: dealSqlFor и entitySqlFor с готовыми параметрами.
    pub fn import_scope(&self) -> crate::import::Scope {
        crate::import::Scope {
            deal: self.row_sql(Record::Deal, "d"),
            contact: self.row_sql(Record::Contact, "e"),
            company: self.row_sql(Record::Company, "e"),
            me: self.me,
            team: json!(self.team).to_string(),
            pipes: json!(self.pipes).to_string(),
        }
    }
    /// Без проверки корзины самой строки. Подходит для JOIN и истории.
    pub fn row_sql(&self, k: Record, a: &str) -> String {
        self.predicate(k, a, false)
    }
    pub fn list_sql(&self, k: Record, a: &str) -> String {
        self.predicate(k, a, true)
    }
    pub fn history_sql(&self) -> &'static str {
        if self.can(SEE_NOTES) { "1" } else { "0" }
    }
    pub fn guest_users_sql(&self) -> String {
        format!(
            "SELECT d.owner_id FROM deals d WHERE d.deleted_at IS NULL AND {} UNION SELECT @me",
            self.deal("d")
        )
    }
    pub fn visible_tags_sql(&self) -> String {
        // При полном охвате Node читает idx_deals_board. Для первого написания тега
        // оставляем тот же порядок, выбирая диапазон каждого этапа отдельно.
        if self.sees_all_deals() {
            return "SELECT d.tags FROM stages s NOT INDEXED CROSS JOIN deals d INDEXED BY idx_deals_board
                ON d.stage_id=s.id WHERE d.deleted_at IS NULL AND d.tags<>'' ORDER BY s.id,
                COALESCE(d.board_position,-d.id),d.updated_at DESC,d.id DESC".into();
        }
        format!(
            "SELECT d.tags FROM deals d WHERE d.deleted_at IS NULL AND d.tags<>'' AND {}",
            self.deal("d")
        )
    }
    pub fn show_field(&self, deal: bool, id: i64) -> bool {
        !self.role.guest() || deal || !self.hidden.contains(&id)
    }
    pub fn visible(&self, k: Record, id: i64, trash: Trash) -> Result<bool> {
        if !valid(id) {
            return Ok(false);
        }
        let live = match (k, trash) {
            (Record::Deal | Record::Task | Record::Contact | Record::Company, Trash::Live) => {
                " AND x.deleted_at IS NULL"
            }
            (Record::Deal | Record::Task | Record::Contact | Record::Company, Trash::Only) => {
                " AND x.deleted_at IS NOT NULL"
            }
            (_, Trash::Only) => return Ok(false),
            _ => "",
        };
        let mut stmt = self.db.prepare_cached(&format!(
            "SELECT 1 FROM {} x WHERE x.id=@id{live} AND {}",
            k.table(),
            self.row_sql(k, "x")
        ))?;
        self.bind(&mut stmt)?;
        stmt.raw_bind_parameter(1, id)?;
        Ok(stmt.raw_query().next()?.is_some())
    }
    pub fn seen_ids(&self, k: Record, ids: &[i64]) -> Result<Vec<i64>> {
        let live = if matches!(
            k,
            Record::Deal | Record::Task | Record::Contact | Record::Company
        ) {
            " AND x.deleted_at IS NULL"
        } else {
            ""
        };
        let mut stmt=self.db.prepare_cached(&format!("SELECT x.id FROM {} x WHERE x.id IN (SELECT value FROM json_each(@ids)){live} AND {} ORDER BY x.id",k.table(),self.row_sql(k,"x")))?;
        self.bind(&mut stmt)?;
        stmt.raw_bind_parameter(
            1,
            json!(
                ids.iter()
                    .copied()
                    .filter(|&id| valid(id))
                    .collect::<Vec<_>>()
            )
            .to_string(),
        )?;
        stmt.raw_query().mapped(|r| r.get(0)).collect()
    }
    /// Отмена массового создания проверяет и связи. Уже исчезнувшие задачи не мешают отмене.
    pub fn see_tasks(&self, ids: &[i64]) -> Result<bool> {
        if ids.iter().any(|&id| !valid(id)) {
            return Ok(false);
        }
        let mut parts = vec![self.task("ut", false)];
        for (k, name) in [
            (Record::Deal, "deal"),
            (Record::Contact, "contact"),
            (Record::Company, "company"),
        ] {
            let a = format!("ut_{name}");
            parts.push(format!("(ut.{name}_id IS NULL OR EXISTS(SELECT 1 FROM {} {a} WHERE {a}.id=ut.{name}_id AND {}))",k.table(),self.row_sql(k,&a)))
        }
        let mut stmt=self.db.prepare_cached(&format!("SELECT 1 FROM tasks ut WHERE ut.id IN (SELECT value FROM json_each(@ids)) AND NOT ({}) LIMIT 1",parts.join(" AND ")))?;
        self.bind(&mut stmt)?;
        stmt.raw_bind_parameter(1, json!(ids).to_string())?;
        Ok(stmt.raw_query().next()?.is_none())
    }
    pub fn narrow_people(&self, asked: &[i64]) -> Vec<i64> {
        let picked: Vec<_> = asked
            .iter()
            .copied()
            .filter(|&id| self.may_view_person(id))
            .collect();
        if picked.is_empty() {
            self.people().unwrap_or_default().to_vec()
        } else {
            picked
        }
    }
    pub fn report_bounds(&self, pipes: &[i64], owners: &[i64]) -> Result<Option<ReportBounds>> {
        if pipes.is_empty() || self.people().is_some_and(<[i64]>::is_empty) {
            return Ok(None);
        }
        for &id in pipes {
            if !self.visible(Record::Pipeline, id, Trash::Live)? {
                return Ok(None);
            }
        }
        let mut stmt = self.db.prepare_cached(&format!(
            "SELECT p.id FROM pipelines p WHERE {}",
            self.row_sql(Record::Pipeline, "p")
        ))?;
        self.bind(&mut stmt)?;
        let mut rows = stmt.raw_query();
        let mut all = true;
        while let Some(row) = rows.next()? {
            if !pipes.contains(&row.get(0)?) {
                all = false;
                break;
            }
        }
        Ok(Some(ReportBounds {
            pipeline_ids: pipes.to_vec(),
            owner_ids: self.narrow_people(owners),
            people: self.people().map(|p| p.to_vec()),
            all_pipelines: all,
        }))
    }
    pub fn history_pipeline_names(&self) -> Result<Option<Vec<String>>> {
        let Some(ids) = self.pipelines() else {
            return Ok(None);
        };
        self.db
            .prepare_cached(
                "SELECT name FROM pipelines WHERE id IN (SELECT value FROM json_each(?))",
            )?
            .query_map([json!(ids).to_string()], |r| r.get(0))?
            .collect::<Result<_>>()
            .map(Some)
    }
    /// Журнал хранит события и после удаления записи. Ограничиваем и автора, и запись.
    pub fn journal_sql(&self) -> String {
        let access = self.see_access_journal();
        if self.sees_all_deals() && self.can(SECTION_BASE) {
            return if access {
                "1"
            } else {
                "j.entity_type NOT IN ('role','user','invite')"
            }
            .into();
        }
        let mut parts = vec![if self.sees_all_deals() {
            "j.entity_type='deal'".into()
        } else {
            format!(
                "(j.entity_type='deal' AND j.entity_id IN (SELECT jv_d.id FROM deals jv_d WHERE {}))",
                self.deal("jv_d")
            )
        }];
        for (k, name, a) in [
            (Record::Contact, "contact", "jv_c"),
            (Record::Company, "company", "jv_co"),
        ] {
            let entity = format!("j.entity_type='{name}'");
            parts.push(if self.can(SECTION_BASE) {
                entity
            } else if self.sees_all_deals() {
                format!(
                    "({entity} AND EXISTS(SELECT 1 FROM {} {a} WHERE {a}.id=j.entity_id AND {}))",
                    k.table(),
                    self.entity(k, a, false)
                )
            } else {
                format!("({entity} AND j.entity_id IN ({}))", self.entity_ids(k))
            });
        }
        if access {
            parts.push("j.entity_type IN ('role','user')".into());
            parts.push(if self.pipes.is_none(){"j.entity_type='invite'".into()}else{format!("(j.entity_type='invite' AND EXISTS(SELECT 1 FROM invites ji WHERE ji.id=j.entity_id AND NOT EXISTS(SELECT 1 FROM json_each(ji.pipeline_ids_json) jp WHERE jp.value NOT IN {PIPES})))")});
        }
        let where_sql = format!("({})", parts.join(" OR "));
        match self.owner_sql("j.user_id") {
            Some(author) => format!("({author} AND {where_sql})"),
            None => where_sql,
        }
    }
}
