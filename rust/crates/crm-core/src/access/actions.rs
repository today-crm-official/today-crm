use super::{Record::*, *};
use rusqlite::OptionalExtension;
use serde_json::Value;

#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allowed,
    NotVisible,
    Forbidden,
}
use Decision::*;
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Read,
    Edit,
    Delete,
    Restore,
    Download,
    Upload,
    Reschedule,
    Resolve,
    AddChecklist,
    AddNote,
    AddCommunication,
    Duplicate,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Media {
    Recording,
    File,
}

impl Policy<'_> {
    /// Право на раздел проверяется до выборки. У вложений в карточке и у раздела «Файлы» разные права.
    pub fn may_list(&self, kind: Record) -> bool {
        match kind {
            Attachment => self.can(SECTION_FILES) && self.can(SEE_FILES),
            Lead | Chat => self.can(SECTION_INBOX),
            Pipeline | Stage | Contact | Company | Deal | Task | Note | Communication
            | Checklist => true,
        }
    }
    pub fn may_read_journal(&self) -> bool {
        self.can(REPORTS_JOURNAL) && self.can(SEE_NOTES)
    }
    /// Только первое право на создание. Проверки связей, полей и ответственного зависят от тела.
    pub fn may_create(&self, kind: Record) -> bool {
        match kind {
            Deal => self.can(DEALS_CREATE),
            Contact | Company => self.can(CONTACTS_CREATE),
            Task => self.can(TASKS_CREATE),
            Lead => self.can(SECTION_INBOX) && self.can(DEALS_CREATE),
            Pipeline | Stage => self.can(SETTINGS_PIPELINES),
            // Вложенные маршруты обязаны указать родителя в decide.
            Chat | Note | Communication | Checklist | Attachment => false,
        }
    }
    pub fn report_tab_allowed(&self, tab: Option<&str>) -> bool {
        match tab {
            Some("ceo") => self.can(REPORTS_CEO),
            Some("rop") => self.can(REPORTS_ROP),
            Some("control") => self.can(REPORTS_CONTROL),
            None => [REPORTS_CEO, REPORTS_ROP, REPORTS_CONTROL]
                .iter()
                .all(|&r| self.can(r)),
            Some(_) => false,
        }
    }
    pub fn may_drill(&self, key: &str) -> bool {
        if key.starts_with("ctl.") {
            self.can(REPORTS_CONTROL)
        } else {
            self.can(REPORTS_CEO) || self.can(REPORTS_ROP)
        }
    }
    pub fn may_read_report_list(&self, list: &str) -> bool {
        match list {
            "abandoned" | "reason" => self.can(REPORTS_ROP),
            "control" => self.can(REPORTS_CONTROL),
            _ => false,
        }
    }
    pub fn may_copy_deals_to(&self, stage: i64) -> Result<bool> {
        Ok(self.can(DEALS_CREATE) && self.visible(Stage, stage, Trash::Live)?)
    }
    pub fn key_feeds_comms(&self) -> bool {
        self.source == Source::Integration
    }
    pub fn may_address_peer(&self) -> bool {
        self.can(SEE_CONTACT_DETAILS)
    }
    pub fn may_mark_comms_seen(&self) -> bool {
        self.can(SEE_NOTES)
    }
    pub fn may_contact_client(&self) -> bool {
        !self.personal_key()
    }
    pub fn may_copy_pipeline(&self) -> bool {
        self.role.owner()
    }
    pub fn may_migrate(&self) -> bool {
        self.role.owner() && !self.personal_key()
    }
    pub fn may_force_duplicate(&self) -> bool {
        self.role.owner() && !self.personal_key()
    }
    pub fn may_start_comms(&self) -> bool {
        self.can(DEALS_EDIT) && !self.personal_key()
    }
    pub fn may_send_message(&self) -> bool {
        self.can(SEE_NOTES)
    }
    pub fn may_attach_deal_files(&self) -> bool {
        self.can(FILES_UPLOAD) && self.can(SEE_FILES)
    }
    pub fn may_use_mailbox(&self, personal: bool, owner: Option<i64>) -> bool {
        !personal || owner == Some(self.me)
    }
    pub fn may_use_messenger(&self, link: i64) -> Result<bool> {
        self.db
            .prepare_cached(
                "SELECT NOT EXISTS(SELECT 1 FROM messenger_senders WHERE integration_id=?1)
            OR EXISTS(SELECT 1 FROM messenger_senders WHERE integration_id=?1 AND user_id=?2)",
            )?
            .query_row((link, self.me), |r| r.get(0))
    }
    pub fn see_media(&self, kind: Media, deal: Option<i64>, lead: Option<i64>) -> Result<bool> {
        if !self.can(SEE_CONTACT_DETAILS)
            || !self.can(SEE_NOTES)
            || (kind == Media::File && !self.can(SEE_FILES))
        {
            return Ok(false);
        }
        if let Some(id) = deal {
            return self.visible(Deal, id, Trash::Live);
        }
        self.see_inbox_comms(lead)
    }
    pub fn see_inbox_comms(&self, lead: Option<i64>) -> Result<bool> {
        Ok(self.can(SECTION_INBOX) && self.visible(Lead, lead.unwrap_or_default(), Trash::Live)?)
    }
    pub fn comms_event(&self, mut event: Value) -> Result<Option<Value>> {
        if !self.can(SEE_NOTES) {
            return Ok(None);
        }
        let deal = self.visible(
            Deal,
            event["deal_id"].as_i64().unwrap_or_default(),
            Trash::Live,
        )?;
        let lead = self.see_inbox_comms(event["inbox_lead_id"].as_i64())?;
        if !deal
            && !lead
            && !self.visible(
                Chat,
                event["chat_id"].as_i64().unwrap_or_default(),
                Trash::Live,
            )?
        {
            return Ok(None);
        }
        if !deal {
            event["deal_id"] = Value::Null
        }
        if !lead {
            event["inbox_lead_id"] = Value::Null
        }
        Ok(Some(event))
    }
    pub fn linked_entities_allowed(
        &self,
        contact: Option<i64>,
        company: Option<i64>,
    ) -> Result<bool> {
        for (k, id) in [(Contact, contact), (Company, company)] {
            if let Some(id) = id
                && !self.visible(k, id, Trash::Live)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub fn task_links_live(&self, id: i64) -> Result<bool> {
        self.db.prepare_cached("SELECT EXISTS(SELECT 1 FROM tasks t WHERE t.id=?
         AND (t.deal_id IS NULL OR EXISTS(SELECT 1 FROM deals WHERE id=t.deal_id AND deleted_at IS NULL))
         AND (t.contact_id IS NULL OR EXISTS(SELECT 1 FROM contacts WHERE id=t.contact_id AND deleted_at IS NULL))
         AND (t.company_id IS NULL OR EXISTS(SELECT 1 FROM companies WHERE id=t.company_id AND deleted_at IS NULL)))")?.query_row([id],|r|r.get(0))
    }
    /// Вложенный маршрут сначала проверяет сделку, затем право, затем пару номеров.
    /// Закрепление примечания и отметка важного не требуют чтения текста.
    pub fn edit_child(&self, k: Record, deal: i64, id: i64) -> Result<Decision> {
        let right = match k {
            Note => NOTES_CREATE,
            Communication => DEALS_EDIT,
            _ => return Ok(Forbidden),
        };
        if !self.visible(Deal, deal, Trash::Live)? {
            return Ok(NotVisible);
        }
        if !self.can(right) {
            return Ok(Forbidden);
        }
        let exists: bool = self
            .db
            .prepare_cached(&format!(
                "SELECT EXISTS(SELECT 1 FROM {} WHERE id=? AND deal_id=?)",
                k.table()
            ))?
            .query_row((id, deal), |r| r.get(0))?;
        Ok(if exists { Allowed } else { NotVisible })
    }
    /// Решение для обычного маршрута. Дополнительные ограничения полей и тела запроса проверяются отдельно.
    pub fn decide(&self, k: Record, id: i64, action: Action) -> Result<Decision> {
        use Action::*;
        let rights: &[Right] = match (k, action) {
            (Lead, Read) => &[SECTION_INBOX],
            (Lead, Resolve) => &[SECTION_INBOX, DEALS_CREATE],
            (_, Read) | (Attachment, Download) => &[],
            (Deal, Edit | AddCommunication) => &[DEALS_EDIT],
            (Deal, Delete) => &[DEALS_DELETE],
            (Deal, Restore | Duplicate) => &[DEALS_CREATE],
            (Deal | Contact | Company, AddNote) => &[NOTES_CREATE],
            (Contact | Company, Edit) => &[CONTACTS_EDIT],
            (Contact | Company, Delete) => &[CONTACTS_DELETE],
            (Contact | Company, Restore) => &[CONTACTS_CREATE],
            (Deal | Contact | Company, Upload) => &[FILES_UPLOAD],
            (Task, Edit | Reschedule | AddChecklist) | (Checklist, Edit | Delete) => &[TASKS_EDIT],
            (Task, Delete) => &[TASKS_DELETE],
            (Task, Restore) => &[TASKS_CREATE],
            // Для правки вложенных записей нужен ещё номер родителя.
            _ => return Ok(Forbidden),
        };
        let deal_first = k == Deal && !matches!(action, Restore | Upload);
        if deal_first && !self.visible(k, id, Trash::Live)? {
            return Ok(NotVisible);
        }
        if !rights.iter().all(|&r| self.can(r)) {
            return Ok(Forbidden);
        }
        let trash = if action == Restore {
            Trash::Only
        } else {
            Trash::Live
        };
        if !deal_first && !self.visible(k, id, trash)? {
            return Ok(NotVisible);
        }
        if k == Task && !matches!(action, Read | AddChecklist) && !self.task_links_live(id)? {
            return Ok(NotVisible);
        }
        let ok = match action {
            AddChecklist => self.can(SEE_NOTES),
            Upload => self.can(if k == Deal { DEALS_EDIT } else { CONTACTS_EDIT }),
            Download => {
                let kind: String = self
                    .db
                    .prepare_cached("SELECT entity_type FROM attachments WHERE id=?")?
                    .query_row([id], |r| r.get(0))?;
                self.can(if kind == "deal" {
                    DEALS_EXPORT
                } else {
                    CONTACTS_EXPORT
                })
            }
            Reschedule => self.may_reschedule_task(
                self.db
                    .prepare_cached("SELECT owner_id FROM tasks WHERE id=?")?
                    .query_row([id], |r| r.get(0))?,
            ),
            Restore if matches!(k, Company | Contact) => {
                if self
                    .db
                    .prepare_cached(&format!(
                        "SELECT 1 FROM {} WHERE id=? AND merged_into IS NULL",
                        k.table()
                    ))?
                    .query_row([id], |_| Ok(()))
                    .optional()?
                    .is_none()
                {
                    return Ok(NotVisible);
                }
                true
            }
            _ => true,
        };
        Ok(if ok { Allowed } else { Forbidden })
    }
}
