//! Команды целиком проверяет tests/backup.test.js. Здесь то, что снаружи не видно: порядок чистки и возврат после сбоя.
use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("crm-backup-{}-{n}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn data(&self, text: &str) -> Data {
        let data = Data {
            database: self.0.join("data/today-crm.db"),
            uploads: self.0.join("data/uploads"),
        };
        fs::create_dir_all(data.uploads.join("deal")).unwrap();
        fs::write(data.uploads.join("deal/смета.txt"), text).unwrap();
        let db = Connection::open(&data.database).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE notes (body TEXT)")
            .unwrap();
        db.execute("INSERT INTO notes VALUES (?)", [text]).unwrap();
        data
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn note(database: &Path) -> String {
    read_only(database)
        .unwrap()
        .query_row("SELECT body FROM notes", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn round_trip() {
    let temp = Temp::new();
    let data = temp.data("до");
    let copy = create(&data, &temp.0.join("backups")).unwrap();
    Connection::open(&data.database)
        .unwrap()
        .execute("UPDATE notes SET body='после'", [])
        .unwrap();
    fs::write(data.uploads.join("deal/смета.txt"), "после").unwrap();
    let copy = verify(&copy).unwrap();
    assert_eq!((copy.files, copy.database.as_str()), (2, DB_NAME));
    assert!(restore(&copy, &data).is_err(), "занятое место");
    let aside = replace(&copy, &data).unwrap();
    assert_eq!(note(&data.database), "до");
    assert_eq!(note(&aside.join(DB_NAME)), "после");
    assert_eq!(
        fs::read_to_string(aside.join("uploads/deal/смета.txt")).unwrap(),
        "после"
    );
}

#[test]
fn failed_rollback_returns_everything() {
    let temp = Temp::new();
    let data = temp.data("текущая");
    let copy = verify(&create(&data, &temp.0.join("backups")).unwrap()).unwrap();
    // Копия пропала между проверкой и разворачиванием.
    fs::remove_file(copy.base.join(DB_NAME)).unwrap();
    assert!(replace(&copy, &data).is_err());
    assert_eq!(note(&data.database), "текущая");
    assert_eq!(
        fs::read_to_string(data.uploads.join("deal/смета.txt")).unwrap(),
        "текущая"
    );
}

#[test]
fn keeps_latest_of_both_names() {
    let temp = Temp::new();
    for name in [
        "opencrm-2026-11-01T00-00-00-000Z-ffffff",
        "today-crm-2026-11-02T00-00-00-000Z-bbbbbb",
        "opencrm-2026-11-03T00-00-00-000Z-aaaaaa",
        ".tmp-today-crm-свежая",
        "чужая",
    ] {
        fs::create_dir(temp.0.join(name)).unwrap();
    }
    let names = || {
        let mut names: Vec<_> = fs::read_dir(&temp.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    prune(&temp.0, 0).unwrap();
    assert_eq!(names().len(), 5);
    prune(&temp.0, 1).unwrap();
    assert_eq!(
        names(),
        [
            ".tmp-today-crm-свежая",
            "opencrm-2026-11-03T00-00-00-000Z-aaaaaa",
            "чужая"
        ]
    );
}

#[test]
fn printed_like_console_log() {
    assert_eq!(
        object(&[("createdAt", "undefined"), ("files", "2")]),
        "{ createdAt: undefined, files: 2 }"
    );
    assert_eq!(quote("it's"), "\"it's\"");
    let long = quote(&"x".repeat(60));
    assert_eq!(
        object(&[("database", &long), ("uploads", &long)]),
        format!("{{\n  database: {long},\n  uploads: {long}\n}}")
    );
}
