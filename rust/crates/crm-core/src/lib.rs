//! Общая часть CRM: схема базы, чтение, запись и права. Сеть, процессы и HTTP — в crm-server.

pub mod access;
pub mod api;
pub mod auth;
mod boot;
pub mod db;
mod deals;
mod entities;
pub mod import;
pub mod json;
pub mod maintenance;
mod me;
pub mod media;
/// Переезд из другой CRM: план, перенос и файл выгрузки ОМА.
pub mod migration;
#[cfg(test)]
mod node_answers;
pub mod personal;
pub mod query;
pub mod rate;
mod records;
mod response;
/// Заявки с форм сайта на время загрузки таблицы: проверки до файла и возврат.
pub use records::copy;
pub use records::form::{divert as lead_divert, replay as lead_replay};
/// Такт триггера «без движения». Его ведёт today-crm-server.
pub use records::idle::run as idle_triggers;
pub use response::{SEARCH_BODY_LIMIT, error, json_bytes, object, ok, page_response};
pub use shared::{guess_role, service_guess};
/// Проверка адресов исходящих запросов (вебхуки).
pub mod comms;
pub mod room;
pub mod routes;
pub mod schema;
/// Служебные команды: вход владельца облака, разовые правки контактов и переписки.
pub mod service;
mod shared;
pub mod outbound {
    pub use crate::shared::{
        allowed_url, expires_at, local_host, media_host, media_url, public_v4,
    };
}
pub mod skins;
pub mod sql;
pub mod updates;
pub mod uploads;

// В JavaScript к пробельным символам относится BOM, но не NEXT LINE.
pub fn space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}
