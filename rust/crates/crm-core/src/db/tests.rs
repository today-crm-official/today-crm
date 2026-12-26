use super::*;

struct File(PathBuf);
impl File {
    fn new(name: &str) -> Self {
        Self(env::temp_dir().join(format!("crm-core-{}-{name}.db", std::process::id())))
    }
    fn create(&self) -> rusqlite::Result<Connection> {
        let db = Connection::open(&self.0)?;
        db.execute_batch("PRAGMA journal_mode=WAL;")?;
        let schema: Schema =
            serde_json::from_str(include_str!("../../fixtures/schema.json")).unwrap();
        for (table, columns) in schema {
            db.execute_batch(&format!("CREATE TABLE {table} ({columns})"))?;
        }
        db.execute_batch(
            "INSERT INTO search_meta(key,value) VALUES ('version','9');
                          INSERT INTO dup_guard_version VALUES (3)",
        )?;
        Ok(db)
    }
}
impl Drop for File {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// Без своей строки в снимке сервер принял бы базу, где новой таблицы нет.
#[test]
fn snapshot_matches_schema() -> rusqlite::Result<()> {
    let db = Connection::open_in_memory()?;
    crate::sql::register(&db, crate::sql::Mode::Main)?;
    crate::schema::prepare(&db)?;
    let actual: std::collections::BTreeMap<_, _> = tables(&db)?.into_iter().collect();
    let text = serde_json::to_string_pretty(&actual).unwrap() + "\n";
    if env::var_os("UPDATE_SCHEMA").is_some() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/schema.json");
        std::fs::write(path, text).unwrap();
        return Ok(());
    }
    assert_eq!(
        include_str!("../../fixtures/schema.json"),
        text,
        "обновить снимок: UPDATE_SCHEMA=1 cargo test -p crm-core snapshot_matches_schema"
    );
    Ok(())
}

#[test]
fn parse_int() {
    for (text, mb) in [
        ("", 256),
        ("-1", 256),
        ("  +10abc", 10),
        ("0", 0),
        ("1.2", 1),
    ] {
        assert_eq!(mmap_bytes(text), mb * 1024 * 1024);
    }
}

#[tokio::test]
async fn fallback() -> Result<()> {
    let file = File::new("missing");
    assert!(matches!(Readers::open(&file.0).await, Err(Error::Missing)));
    assert!(!file.0.exists());
    let db = file.create()?;
    let pool = Readers::open(&file.0).await?;
    for sql in [
        "UPDATE search_meta SET value='10'",
        "UPDATE search_meta SET value='9'; UPDATE dup_guard_version SET version=4",
        "UPDATE dup_guard_version SET version=3; PRAGMA user_version=1",
        "PRAGMA user_version=0; ALTER TABLE users DROP COLUMN skin",
    ] {
        db.execute_batch(sql)?;
        assert!(
            matches!(pool.read(|_| Ok(())).await, Err(Error::UnknownSchema)),
            "{sql}"
        );
    }
    assert!(matches!(
        Readers::open(&file.0).await,
        Err(Error::UnknownSchema)
    ));
    Ok(())
}

#[tokio::test]
async fn extra_tables_and_columns_do_not_stop_the_crm() -> Result<()> {
    let file = File::new("extra");
    let db = file.create()?;
    let pool = Readers::open(&file.0).await?;
    db.execute_batch(
        "CREATE TABLE my_notes (id INTEGER, body); ALTER TABLE users ADD COLUMN old TEXT",
    )?;
    pool.read(|_| Ok(())).await?;
    db.execute_batch("ALTER TABLE deals DROP COLUMN name; ALTER TABLE deals ADD COLUMN name BLOB")?;
    assert!(matches!(
        pool.read(|_| Ok(())).await,
        Err(Error::UnknownSchema)
    ));
    Ok(())
}

#[tokio::test]
async fn independent_snapshots() -> Result<()> {
    let file = File::new("wal");
    let writer = file.create()?;
    let pool = Readers::open(&file.0).await?;
    pool.read(|db| {
        for (setting, expected) in [
            ("busy_timeout", 5000),
            ("foreign_keys", 1),
            ("secure_delete", 2),
            ("query_only", 1),
            (
                "mmap_size",
                mmap_bytes(&env::var("SQLITE_MMAP_MB").unwrap_or_default()),
            ),
        ] {
            assert_eq!(
                db.pragma_query_value(None, setting, |r| r.get::<_, i64>(0))?,
                expected
            );
        }
        assert!(db.execute("DELETE FROM roles", []).is_err());
        Ok(())
    })
    .await?;
    let (started, waiting) = oneshot::channel();
    let (release, hold) = std::sync::mpsc::channel();
    let count =
        |db: &Connection| db.query_row("SELECT count(*) FROM users", [], |r| r.get::<_, i64>(0));
    let slow = pool.read(move |db| {
        started.send(()).unwrap();
        hold.recv_timeout(Duration::from_secs(5)).unwrap();
        count(db)
    });
    let fast = async {
        waiting.await.unwrap();
        writer
            .execute("INSERT INTO users (id) VALUES (1)", [])
            .unwrap();
        assert_eq!(pool.read(count).await.unwrap(), 1);
        release.send(()).unwrap();
    };
    let (result, ()) = tokio::join!(slow, fast);
    assert_eq!(result?, 0);
    Ok(())
}

#[tokio::test]
async fn writer_isolates_actor_and_rollback() -> Result<()> {
    let file = File::new("write");
    assert!(matches!(Writer::open(&file.0).await, Err(Error::Missing)));
    let db = file.create()?;
    db.execute_batch(
        "CREATE TRIGGER who AFTER INSERT ON users BEGIN
        INSERT INTO activity(user_id,event) VALUES(crm_actor(),crm_quiet()); END;",
    )?;
    let writer = Writer::open(&file.0).await?;
    for user in [3, 4, 0, 9] {
        let result = writer
            .write(move |conn, actor| {
                assert!(!conn.is_autocommit());
                assert!(conn.query_row(
                    "SELECT crm_actor() IS NULL AND crm_quiet()=0 AND dup_allowed()=0",
                    [],
                    |r| r.get::<_, bool>(0)
                )?);
                for (key, n) in [
                    ("foreign_keys", 1),
                    ("query_only", 0),
                    ("busy_timeout", 5000),
                    ("synchronous", 1),
                    ("secure_delete", 2),
                ] {
                    assert_eq!(
                        conn.pragma_query_value(None, key, |r| r.get::<_, i64>(0))?,
                        n
                    );
                }
                let allowed =
                    || conn.query_row("SELECT dup_allowed()", [], |r| r.get::<_, bool>(0));
                let failure = actor.allowing(true, || {
                    assert!(allowed()?);
                    actor.allowing(true, || assert!(allowed().unwrap()));
                    assert!(allowed()?);
                    Err::<(), _>(rusqlite::Error::InvalidQuery)
                });
                assert!(failure.is_err());
                assert!(!allowed()?);
                if user > 0 {
                    actor.set(user)
                }
                conn.execute("INSERT INTO users(id) VALUES(?)", [user])?;
                if user == 4 {
                    return Err(rusqlite::Error::InvalidQuery);
                }
                Ok(())
            })
            .await;
        assert_eq!(result.is_err(), user == 4);
    }
    let ids = db
        .prepare("SELECT user_id FROM activity WHERE event='0.0' OR event='0' ORDER BY rowid")?
        .query_map([], |r| r.get::<_, Option<i64>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(ids, [Some(3), None, Some(9)]);
    db.execute_batch("UPDATE search_meta SET value='10'")?;
    assert!(matches!(
        writer.write(|_, _| Ok(())).await,
        Err(Error::UnknownSchema)
    ));
    Ok(())
}

#[tokio::test]
async fn notify_after_commit_only() -> Result<()> {
    let file = File::new("notify");
    let db = file.create()?;
    db.execute_batch(
        "DROP TABLE app_settings;
        CREATE TABLE app_settings(key TEXT PRIMARY KEY, value TEXT
            REFERENCES app_settings(key) DEFERRABLE INITIALLY DEFERRED)",
    )?;
    let writer = Writer::open(&file.0).await?;
    let (send, mut received) = mpsc::unbounded_channel();
    for sql in [
        "INSERT INTO app_settings VALUES('a','b')",
        "INSERT INTO app_settings VALUES('b','b')",
    ] {
        let send = send.clone();
        let other = Connection::open(&file.0)?;
        let result = writer
            .write_then(
                move |db, _| db.execute(sql, []),
                move |_| {
                    let count: i64 = other
                        .query_row("SELECT COUNT(*) FROM app_settings", [], |row| row.get(0))
                        .unwrap();
                    send.send(count).unwrap();
                },
            )
            .await;
        assert_eq!(result.is_err(), sql.contains("'a'"));
    }
    assert_eq!(received.try_recv(), Ok(1));
    assert!(received.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn password_outside_writer() -> Result<()> {
    use crate::{auth::Attempts, personal::Write};
    use http::{HeaderMap, Method};
    let file = File::new("password");
    let other = file.create()?;
    other.busy_timeout(Duration::ZERO)?;
    let writer = Writer::open(&file.0).await?;
    other.execute_batch(
        "INSERT INTO roles(id,kind,name,rights_json,deal_scope,pipeline_scope)
         VALUES(1,'staff','Тест','[]','all','all');
         INSERT INTO users(id,email,role_id,name,lang,theme,skin,ping_days)
         VALUES(1,'example@test.invalid',1,'Тест','','','',3)",
    )?;
    // Пароль и соль вымышленные. Результат эталонного scryptSync из Node.
    let stored = concat!(
        "invented-salt:",
        "a351641363ea26f157e78e90899f521e0bef65671eb53c5ef3f615bf778280a9",
        "59d7683a59f3f48281a077851c21f21ffd59f50ddcf44b3e6a71fc1ec1aeea06"
    );
    let readers = Readers::open(&file.0).await?;
    for (update, expected) in [
        ("UPDATE users SET password_hash='changed'", 401),
        ("UPDATE users SET disabled_at=1", 401),
        ("UPDATE users SET name='Другое имя'", 200),
    ] {
        other.execute(
            "UPDATE users SET password_hash=?,disabled_at=NULL",
            [stored],
        )?;
        let body =
            serde_json::json!({"email":"example@test.invalid","password":"only-test-password"});
        let action = Write::parse(&Method::POST, &"/api/login".parse().unwrap()).unwrap();
        let job = readers
            .read(move |db| {
                action.password_job(db, &HeaderMap::new(), "127.0.0.1", body, Arc::default())
            })
            .await?;
        // Другое соединение без ожидания занимает запись на всё время
        // вычисления и меняет проверенную строку до входа писателя.
        other.execute_batch("BEGIN IMMEDIATE")?;
        let (action, body) = tokio::task::spawn_blocking(job).await.unwrap()?;
        other.execute(update, [])?;
        other.execute_batch("COMMIT")?;
        let (response, action, body) = writer
            .write(move |db, actor| {
                let response = action.run(
                    db,
                    actor,
                    &HeaderMap::new(),
                    "127.0.0.1",
                    &body,
                    &Attempts::default(),
                )?;
                Ok((response, action, body))
            })
            .await?;
        let reply = if let Some(reply) = response {
            reply
        } else {
            assert!(update.contains("password_hash"));
            let job = readers
                .read(move |db| {
                    action.password_job(db, &HeaderMap::new(), "127.0.0.1", body, Arc::default())
                })
                .await?;
            let (action, body) = tokio::task::spawn_blocking(job).await.unwrap()?;
            writer
                .write(move |db, actor| {
                    action.run(
                        db,
                        actor,
                        &HeaderMap::new(),
                        "127.0.0.1",
                        &body,
                        &Attempts::default(),
                    )
                })
                .await?
                .unwrap()
        };
        assert_eq!(reply.status, expected);
        assert_eq!(reply.cookies.is_empty(), expected == 401);
        assert_eq!(
            other.prepare("SELECT 1 FROM sessions")?.exists([])?,
            expected == 200
        );
        if expected == 200 {
            assert!(reply.body.contains("Другое имя"));
        }
    }
    Ok(())
}
