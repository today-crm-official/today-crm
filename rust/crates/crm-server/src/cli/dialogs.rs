//! Очистка переписки отключённого рабочего аккаунта Telegram. Сначала предпросмотр, потом `--apply` с его отпечатком.
use super::{Result, database};
use std::env;

pub fn run(args: &[String]) -> Result<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let digest = |s: &str| {
        s.len() == 64
            && s.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    };
    let (channel, confirm) = match args[..] {
        [] => ("", None),
        [channel] => (channel, None),
        [channel, "--apply", confirm] if digest(confirm) => (channel, Some(confirm)),
        _ => return Err("Проверьте параметры команды".into()),
    };
    env::var_os("DATABASE_PATH")
        .filter(|v| !v.is_empty())
        .ok_or("Проверьте параметры команды")?;
    println!(
        "{}",
        crm_core::service::clear_dialogs(&database(None)?, channel, confirm)?
    );
    Ok(())
}
