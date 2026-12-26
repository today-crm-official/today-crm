//! Вход владельца для службы облака: `docker exec` в проверенном контейнере компании. Ответ идёт в stdout одной строкой
//! JSON, её читает исполнитель (rust/crates/cloud-provision). При любом отказе вывод пуст и код 1.
use super::Result;
use std::env;

pub fn run(args: &[String]) -> Result<()> {
    // Пути обязаны прийти из контейнера компании: база по умолчанию здесь означала бы чужой каталог.
    for name in ["DATABASE_PATH", "UPLOAD_DIR"] {
        env::var_os(name).filter(|v| !v.is_empty()).ok_or(name)?;
    }
    let path = super::database(None)?;
    let action = args.first().map_or("", String::as_str);
    println!("{}", crm_core::service::account(&path, action)?);
    Ok(())
}
