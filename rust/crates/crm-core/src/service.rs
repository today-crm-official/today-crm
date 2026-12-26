//! Работа с базой для служебных команд today-crm-server: прежде это были отдельные скрипты Node (scripts/).
//! Каждая команда открывает базу сама, рядом с работающей CRM, и меняет её одной транзакцией.
mod account;
mod contacts;
mod dialogs;

pub use account::account;
pub use contacts::{names as contact_names, phones as contact_phones};
pub use dialogs::clear as clear_dialogs;

use crate::sql::{self, Mode};
use rusqlite::{Connection, OpenFlags, functions::FunctionFlags};
use std::{error::Error, path::Path, time::Duration};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn open(path: &Path, write: bool) -> rusqlite::Result<Connection> {
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, flags)?;
    // CRM работает: очередь на запись ждём дольше, чем обычный запрос.
    db.busy_timeout(Duration::from_secs(10))?;
    db.pragma_update(None, "foreign_keys", true)?;
    // Триггеры зовут эти функции. Правка не от сотрудника, в историю карточек она не пишется.
    sql::register(&db, Mode::Main)?;
    db.create_scalar_function("crm_quiet", 0, FunctionFlags::SQLITE_UTF8, |_| Ok(1))?;
    Ok(db)
}
