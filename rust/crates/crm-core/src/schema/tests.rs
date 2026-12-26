use super::*;

fn dump(db: &Connection) -> Vec<(String, String)> {
    db.prepare("SELECT name,coalesce(sql,'') FROM sqlite_master ORDER BY type,name")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_>>()
        .unwrap()
}

#[test]
fn new_database_suits_readers_and_stays_untouched() {
    let dir = std::env::temp_dir().join(format!("crm-schema-{}", std::process::id()));
    let path = dir.join("nested/today-crm.db");
    assert!(run(&path).unwrap().is_empty());
    // Читатель сверяет набор столбцов и версии индексов с этой сборкой.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let stages = runtime.block_on(async {
        db::Readers::open(&path)
            .await
            .unwrap()
            .read(|db| db.query_row("SELECT count(*) FROM stages", [], |r| r.get::<_, i64>(0)))
            .await
            .unwrap()
    });
    assert_eq!(stages, 10);
    let before = fs::read(&path).unwrap();
    assert!(run(&path).unwrap().is_empty());
    assert_eq!(fs::read(&path).unwrap(), before);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn old_file_name_moves_with_its_journal() {
    let dir = std::env::temp_dir().join(format!("crm-adopt-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("today-crm.db");
    for (name, text) in [("opencrm.db", "db"), ("opencrm.db-wal", "wal")] {
        fs::write(dir.join(name), text).unwrap();
    }
    assert!(adopt(&path).unwrap().is_some());
    assert_eq!(fs::read(&path).unwrap(), b"db");
    assert_eq!(fs::read(dir.join("today-crm.db-wal")).unwrap(), b"wal");
    // Если обе базы на месте, старую не трогаем: в новой уже работают.
    fs::write(dir.join("opencrm.db"), "old").unwrap();
    assert!(adopt(&path).unwrap().is_none());
    // База с другим именем (показ, стенд) старый файл не забирает.
    assert!(adopt(&dir.join("demo.db")).unwrap().is_none());
    assert_eq!(fs::read(dir.join("opencrm.db")).unwrap(), b"old");
    // Прошлый запуск оборвался: журнал уже переехал, база ещё нет. Этот доводит дело до конца.
    fs::remove_file(&path).unwrap();
    assert!(adopt(&path).unwrap().is_some());
    assert_eq!(fs::read(&path).unwrap(), b"old");
    assert_eq!(fs::read(dir.join("today-crm.db-wal")).unwrap(), b"wal");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn failed_step_leaves_nothing() {
    let db = Connection::open_in_memory().unwrap();
    // Представление с именем таблицы, которую создаёт последняя часть шага.
    db.execute_batch("CREATE VIEW import_plans AS SELECT 1 id")
        .unwrap();
    let before = dump(&db);
    assert!(prepare(&db).is_err());
    assert_eq!(dump(&db), before);
    let keys: bool = db
        .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
        .unwrap();
    assert!(keys);
}

#[test]
fn full_disk_does_not_stop_the_start() {
    let db = Connection::open_in_memory().unwrap();
    prepare(&db).unwrap();
    let indexes = || -> i64 {
        db.query_row("SELECT count(*) FROM sqlite_schema WHERE name IN ('idx_contacts_name_live','idx_companies_name_live','idx_deals_updated_live','idx_deals_owner_cards','idx_contacts_trash')", [], |r| r.get(0)).unwrap()
    };
    assert_eq!(indexes(), 5);
    db.execute_batch("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<3000) INSERT INTO contacts(name) SELECT 'Контакт с длинным именем '||i FROM n;")
        .unwrap();
    prepare(&db).unwrap();
    db.execute_batch("DROP INDEX idx_contacts_name_live; DROP INDEX idx_companies_name_live; DROP INDEX idx_deals_updated_live; DROP INDEX idx_deals_owner_cards; DROP INDEX idx_contacts_trash; VACUUM")
        .unwrap();
    let pages: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
    let limit = |n: i64| {
        db.query_row(&format!("PRAGMA max_page_count={n}"), [], |_| Ok(()))
            .unwrap()
    };
    limit(pages);
    let notes = prepare(&db).unwrap();
    assert!(
        notes.iter().any(|n| n.contains("индексов поиска")),
        "{notes:?}"
    );
    assert_eq!(indexes(), 0);
    limit(pages * 2);
    assert!(prepare(&db).unwrap().is_empty());
    assert_eq!(indexes(), 5);
}

#[test]
fn deleted_stage_rules_stay_deleted() {
    let db = Connection::open_in_memory().unwrap();
    prepare(&db).unwrap();
    db.execute_batch(
        "INSERT INTO stage_automations (stage_id,task_title,due_days) VALUES (1,'Позвонить',2);",
    )
    .unwrap();
    prepare(&db).unwrap();
    let count = |db: &Connection| -> i64 {
        db.query_row("SELECT count(*) FROM stage_triggers", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(count(&db), 0);
    db.execute_batch("DROP TABLE stage_trigger_runs; DROP TABLE stage_triggers;")
        .unwrap();
    prepare(&db).unwrap();
    assert_eq!(count(&db), 1);
}

#[test]
fn migration_jobs_without_edit_time_are_rebuilt() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE migration_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, owner_id INTEGER,
           account_url TEXT NOT NULL DEFAULT '', account_name TEXT NOT NULL DEFAULT '', token TEXT,
           status TEXT NOT NULL DEFAULT 'connected' CHECK(status IN ('connected','exporting','done')),
           settings_json TEXT NOT NULL DEFAULT '{}', progress_json TEXT NOT NULL DEFAULT '{}',
           report_json TEXT NOT NULL DEFAULT '{}', error TEXT NOT NULL DEFAULT '',
           created_at TEXT NOT NULL DEFAULT (datetime('now')), exported_at TEXT, finished_at TEXT, seen_at TEXT);
         INSERT INTO migration_jobs (id,status,token,progress_json) VALUES (7,'exporting','T','{\"x\":1}');",
    )
    .unwrap();
    prepare(&db).unwrap();
    prepare(&db).unwrap();
    // Новый статус разрешён, данные и токен на месте, номера продолжаются.
    db.execute("UPDATE migration_jobs SET status='failed_export'", [])
        .unwrap();
    let kept: (i64, String, String, bool) = db
        .query_row(
            "SELECT id,token,progress_json,updated_at IS NOT NULL FROM migration_jobs",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(kept, (7, "T".into(), "{\"x\":1}".into(), true));
    db.execute("INSERT INTO migration_jobs (account_url) VALUES ('u')", [])
        .unwrap();
    assert!(db.last_insert_rowid() > 7);
}

#[test]
fn both_inn_fields_guard_the_record() {
    let db = Connection::open_in_memory().unwrap();
    prepare(&db).unwrap();
    let inn = |want: &[&str]| {
        let got = db
            .prepare("SELECT key FROM entity_keys WHERE key LIKE 'inn:%' ORDER BY key")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert_eq!(got, want);
    };
    let run = |sql: &str| db.execute_batch(sql).unwrap();
    let (first, second) = ("inn:7707083893", "inn:7728168971");
    run("INSERT INTO companies(id,name) VALUES (1,'Маяк');
        INSERT INTO custom_fields(id,entity_type,name,field_type) VALUES
          (101,'company','ИНН','text'),(102,'company','ИНН второй','text'),(103,'company','Телеграм','text');
        INSERT INTO custom_field_values VALUES (101,1,'7707083893'),(102,1,'7728168971'),(103,1,'маяк')");
    inn(&[first, second]);
    run("UPDATE custom_field_values SET value='7707083893' WHERE field_id=102");
    inn(&[first]);
    run("UPDATE custom_field_values SET value='7728168971' WHERE field_id=102");
    run("DELETE FROM custom_field_values WHERE field_id=101");
    inn(&[second]);
    // База от Node: номер правил тот же, триггеры прежние.
    run("DROP TRIGGER dup_inn_keys_update; DELETE FROM entity_keys;
        CREATE TRIGGER dup_inn_keys_update AFTER UPDATE OF value ON custom_field_values BEGIN SELECT 1; END");
    prepare(&db).unwrap();
    inn(&[second]);
}
