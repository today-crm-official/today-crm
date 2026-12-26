//! Вход владельца облачной CRM: новый пароль, сессия первой настройки, выход всех.
use super::{Result, open};
use crate::{
    auth::{
        self,
        manage::{self, password},
    },
    comms::now_ms,
};
use rusqlite::{Connection, TransactionBehavior::Immediate};
use serde_json::{Value, json};
use std::path::Path;

// Без похожих знаков: пароль диктуют и перепечатывают.
const ALPHABET: &[u8; 55] = b"ABCDEFGHJKMNPQRSTUVWXYZabcdefghijkmnpqrstuvwxyz23456789";
const LENGTH: usize = 22;

fn password() -> rusqlite::Result<String> {
    let mut out = String::new();
    while out.len() < LENGTH {
        for byte in manage::random::<32>()? {
            // Хвост 220…255 отбрасываем, иначе первые буквы выпадали бы чаще.
            if byte < 220 && out.len() < LENGTH {
                out.push(ALPHABET[usize::from(byte) % ALPHABET.len()].into());
            }
        }
    }
    Ok(out)
}

fn owner(db: &Connection) -> rusqlite::Result<(i64, String)> {
    // Первичная настройка заводит первого пользователя. При смене его роли не трогаем чужой пароль.
    db.query_row(
        "SELECT u.id,u.email FROM users u JOIN roles r ON r.id=u.role_id
         WHERE u.id=(SELECT min(id) FROM users) AND r.kind='owner' AND u.disabled_at IS NULL",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

pub fn account(path: &Path, action: &str) -> Result<Value> {
    let mut db = open(path, true)?;
    let tx = db.transaction_with_behavior(Immediate)?;
    let answer = match action {
        "sessions-end" => {
            tx.execute("DELETE FROM sessions", [])?;
            json!({})
        }
        "owner-password" => {
            let (id, email) = owner(&tx)?;
            let password = password()?;
            tx.execute(
                "UPDATE users SET password_hash=? WHERE id=?",
                (password::encode(&password)?, id),
            )?;
            tx.execute("DELETE FROM sessions WHERE user_id=?", [id])?;
            json!({"email": email, "password": password})
        }
        // Только для ещё закрытой CRM после обрыва /setup. Пароль владельца при повторе не меняется.
        "setup-session" => {
            let (id, email) = owner(&tx)?;
            let token = manage::hex(&manage::random::<32>()?);
            tx.execute("DELETE FROM sessions", [])?;
            tx.execute(
                "INSERT INTO sessions(token_hash,user_id,expires_at) VALUES(?,?,?)",
                (auth::hash(&token), id, now_ms() + 180_000),
            )?;
            json!({"email": email, "token": token})
        }
        _ => return Err("Неизвестное действие".into()),
    };
    tx.commit()?;
    Ok(answer)
}
