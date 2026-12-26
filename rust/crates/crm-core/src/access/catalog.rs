use super::Scope;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(into = "&'static str")]
pub struct Right(&'static str);

impl TryFrom<String> for Right {
    type Error = String;
    fn try_from(value: String) -> Result<Self, String> {
        Self::parse(&value)
    }
}
impl From<Right> for &'static str {
    fn from(r: Right) -> Self {
        r.0
    }
}
impl Right {
    pub fn code(self) -> &'static str {
        self.0
    }
    pub fn parse(code: &str) -> Result<Self, String> {
        RIGHTS
            .iter()
            .find(|r| r.code.0 == code)
            .map(|r| r.code)
            .ok_or_else(|| format!("Неизвестное право: {code}"))
    }
}

pub struct Entry {
    pub code: Right,
    pub guest: bool,
    pub section: &'static str,
    pub title: &'static str,
    pub short: &'static str,
}

macro_rules! catalog {
 ($( $name:ident, $code:literal, $guest:literal, $section:literal,$title:literal,$short:literal; )*) => {
  $(pub const $name:Right=Right($code);)*
  pub const RIGHTS:&[Entry]=&[$(Entry{code:$name,guest:$guest,section:$section,title:$title,short:$short},)*];
 };
}
catalog! {
    DEALS_CREATE, "deals.create", false, "Сделки", "Создавать сделки", "Создавать";
    DEALS_EDIT, "deals.edit", false, "Сделки", "Редактировать сделки", "Править";
    DEALS_DELETE, "deals.delete", false, "Сделки", "Удалять сделки", "Удалять";
    DEALS_EXPORT, "deals.export", false, "Сделки", "Выгружать сделки в CSV", "Выгружать";
    DEALS_IMPORT, "deals.import", false, "Сделки", "Загружать сделки из CSV", "Загружать";
    CONTACTS_CREATE, "contacts.create", false, "Контакты и компании", "Создавать контакты и компании", "Создавать";
    CONTACTS_EDIT, "contacts.edit", false, "Контакты и компании", "Редактировать контакты и компании", "Править";
    CONTACTS_DELETE, "contacts.delete", false, "Контакты и компании", "Удалять контакты и компании", "Удалять";
    CONTACTS_EXPORT, "contacts.export", false, "Контакты и компании", "Выгружать контакты и компании в CSV", "Выгружать";
    CONTACTS_IMPORT, "contacts.import", false, "Контакты и компании", "Загружать контакты и компании из CSV", "Загружать";
    TASKS_CREATE, "tasks.create", false, "Задачи и примечания", "Создавать задачи", "Создавать";
    TASKS_EDIT, "tasks.edit", false, "Задачи и примечания", "Редактировать задачи", "Править";
    TASKS_DELETE, "tasks.delete", false, "Задачи и примечания", "Удалять задачи", "Удалять";
    NOTES_CREATE, "notes.create", false, "Задачи и примечания", "Писать примечания", "Создавать";
    FILES_UPLOAD, "files.upload", false, "Задачи и примечания", "Загружать файлы", "Создавать";
    SEE_CONTACT_DETAILS, "see.contact_details", true, "Внутри сделки", "Видеть телефоны и почты контактов", "Контакты: телефоны и почты";
    SEE_FILES, "see.files", true, "Внутри сделки", "Видеть файлы", "Файлы";
    SEE_NOTES, "see.notes", true, "Внутри сделки", "Видеть примечания, задачи и историю", "Примечания и история";
    SECTION_BASE, "section.base", false, "Разделы", "Раздел «База»", "База";
    SECTION_INBOX, "section.inbox", false, "Разделы", "Раздел «Входящие»", "Входящие";
    SECTION_FILES, "section.files", false, "Разделы", "Раздел «Файлы»", "Файлы";
    REPORTS_DAY, "reports.day", false, "Отчёты", "Отчёт «Мой день»", "Мой день";
    REPORTS_CEO, "reports.ceo", true, "Отчёты", "Отчёт «Директору»", "Директору";
    REPORTS_ROP, "reports.rop", true, "Отчёты", "Отчёт «Руководителю продаж»", "Руководителю продаж";
    REPORTS_COMPARE, "reports.compare", true, "Отчёты", "Отчёт «Сравнение менеджеров»", "Сравнение менеджеров";
    REPORTS_CONTROL, "reports.control", true, "Отчёты", "Отчёт «Контроль менеджера»", "Контроль менеджера";
    REPORTS_JOURNAL, "reports.journal", false, "Отчёты", "Журнал действий", "Журнал действий";
    SETTINGS_PIPELINES, "settings.pipelines", false, "Настройки CRM", "Настраивать воронки, поля и автоматизацию", "Воронки, этапы и поля";
    SETTINGS_USERS, "settings.users", false, "Настройки CRM", "Управлять сотрудниками и отделами", "Сотрудники и отделы";
    SETTINGS_ROLES, "settings.roles", false, "Настройки CRM", "Управлять ролями", "Роли";
    SETTINGS_INTEGRATIONS, "settings.integrations", false, "Настройки CRM", "Настраивать общие ключи и вебхуки", "Интеграции";
    SETTINGS_MAINTENANCE, "settings.maintenance", false, "Настройки CRM", "Обслуживание и общие настройки CRM", "Обслуживание";
    API_MCP, "api.mcp", false, "API и MCP", "Подключать своего агента по MCP", "Свой агент по MCP";
    API_PERSONAL, "api.personal", false, "API и MCP", "Личный ключ API", "Личный ключ API";
}

// После установки права шаблона могут измениться. Действующие права берём только из роли в базе.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Template {
    pub builtin: String,
    pub name: String,
    pub kind: String,
    pub deal_scope: Scope,
    pub pipeline_scope: String,
    pub rights: Vec<Right>,
}
pub static TEMPLATES: LazyLock<Vec<Template>> =
    LazyLock::new(|| serde_json::from_str(include_str!("../../fixtures/roles.json")).unwrap());
impl<'de> Deserialize<'de> for Right {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}
