//! Запуск CRM компании в облаке. На диске новой компании исполнитель оставляет метку .first-start. Если нет ни базы, ни
//! метки, диск не подключён: сервер создал бы пустую CRM вместо настоящей.
use super::Result;
use std::{fs, path::Path};

pub fn first_start() -> Result<()> {
    check(&crm_core::db::file_path())
}

fn check(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(db) if db.is_file() && db.len() >= 100 => Ok(()),
        Ok(_) => Err("Нет базы CRM".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::remove_file(path.with_file_name(".first-start"))
                .map_err(|e| format!("Нет базы CRM и метки первого запуска: {e}").into())
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_disk_is_not_a_new_company() {
        let dir = std::env::temp_dir().join(format!("crm-first-start-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (base, mark) = (dir.join("crm.db"), dir.join(".first-start"));
        // ни базы, ни метки: диск не подключён
        assert!(check(&base).is_err());
        // метка годится один раз
        fs::write(&mark, "").unwrap();
        assert!(check(&base).is_ok());
        assert!(!mark.exists());
        assert!(check(&base).is_err());
        // огрызок вместо базы, папка и ссылка — не база
        fs::write(&base, "x").unwrap();
        assert!(check(&base).is_err());
        fs::write(&base, [0; 100]).unwrap();
        assert!(check(&base).is_ok());
        let link = dir.join("link.db");
        std::os::unix::fs::symlink(&base, &link).unwrap();
        assert!(check(&link).is_err());
        assert!(check(&dir).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
