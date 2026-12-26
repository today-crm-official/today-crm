//! Пароль считают без замка базы, поэтому до записи всё может измениться:
//! хеш, сессия, права. Проверяем оба шага — password_job и run — с правкой
//! между ними. Обрывы и вход во время загрузки — tests/login-load.test.js.
use super::*;
use crate::{auth::hash, db::Actor, personal::Write};
use http::{Method, header};

const SECRET: &str = "owner-passphrase-1";
const EMAIL: &str = "owner@example.test";

struct Bench {
    db: Connection,
    attempts: Arc<Attempts>,
    cookie: HeaderMap,
}

impl Bench {
    fn new() -> Result<Self> {
        let db = Connection::open_in_memory()?;
        crate::sql::register(&db, crate::sql::Mode::Main)?;
        db.create_scalar_function(
            "crm_actor",
            0,
            rusqlite::functions::FunctionFlags::SQLITE_UTF8,
            |_| Ok(None::<i64>),
        )?;
        crate::schema::prepare(&db)?;
        db.execute(
            "INSERT INTO users (name,email,password_hash,role_id)
             SELECT 'Владелец',?,?,id FROM roles WHERE kind='owner'",
            [EMAIL, &encode(SECRET)?],
        )?;
        db.execute(
            "INSERT INTO sessions(token_hash,user_id,expires_at) VALUES(?,?,?)",
            params![hash("session"), db.last_insert_rowid(), ms() + 1_000_000],
        )?;
        let mut cookie = HeaderMap::new();
        cookie.insert(header::COOKIE, "today_session=session".parse().unwrap());
        Ok(Self {
            db,
            attempts: Arc::default(),
            cookie,
        })
    }

    fn sql(&self, text: &str) -> Result<()> {
        self.db.execute_batch(text)
    }

    /// Первый шаг: чтение и scrypt. Возвращает готовое к записи.
    fn job(&self, path: &str, body: Value) -> Result<(Write, Value)> {
        let write = Write::parse(&Method::POST, &path.parse().unwrap()).unwrap();
        self.again(write, body)
    }

    fn again(&self, write: Write, body: Value) -> Result<(Write, Value)> {
        let attempts = self.attempts.clone();
        write.password_job(&self.db, &self.cookie, "192.0.2.1", body, attempts)?()
    }

    /// Второй шаг: запись. None — данные изменились, считать заново.
    fn write(&self, (write, body): &(Write, Value)) -> Result<Option<u16>> {
        let actor = Actor::detached();
        let (cookie, attempts) = (&self.cookie, &self.attempts);
        let reply = write.run(&self.db, &actor, cookie, "192.0.2.1", body, attempts)?;
        Ok(reply.map(|r| r.status))
    }

    /// Сколько ошибок входа осталось до отказа 429.
    fn left(&self) -> Result<u32> {
        for n in 0..=20 {
            let wrong = self.job("/api/login", json!({"email":EMAIL,"password":null}))?;
            if self.write(&wrong)? == Some(429) {
                return Ok(n);
            }
        }
        panic!("нет предела ошибок входа");
    }
}

fn guess() -> Value {
    json!({"current":"x","next":"new-password-only"})
}

#[test]
fn same_password_with_new_hash_is_checked_again() -> Result<()> {
    let b = Bench::new()?;
    let first = b.job("/api/login", json!({"email":EMAIL,"password":SECRET}))?;
    b.db.execute("UPDATE users SET password_hash=?", [encode(SECRET)?])?;
    assert_eq!(b.write(&first)?, None);
    let second = b.again(first.0, first.1)?;
    assert_eq!(b.write(&second)?, Some(200));
    assert_eq!(b.left()?, 20);
    Ok(())
}

#[test]
fn wrong_password_counts_even_if_session_ends() -> Result<()> {
    let b = Bench::new()?;
    let job = b.job("/api/me/password", guess())?;
    b.sql("UPDATE sessions SET expires_at=1")?;
    assert_eq!(b.write(&job)?, Some(401));
    assert_eq!(b.left()?, 19);
    Ok(())
}

#[test]
fn every_comparison_counts_when_hash_keeps_changing() -> Result<()> {
    let b = Bench::new()?;
    let mut job = b.job("/api/me/password", guess())?;
    for _ in 0..2 {
        b.db.execute("UPDATE users SET password_hash=?", [encode(SECRET)?])?;
        assert_eq!(b.write(&job)?, None);
        job = b.again(job.0, job.1)?;
    }
    assert_eq!(b.write(&job)?, Some(400));
    assert_eq!(b.left()?, 17);
    Ok(())
}

#[test]
fn rights_are_checked_again_before_writing() -> Result<()> {
    let b = Bench::new()?;
    let mut body = json!({"name":"Новый","email":"new@example.test","password":"new-password-only","role_id":0});
    b.sql(
        "INSERT INTO roles (name,kind,rights_json,deal_scope,updated_at)
         VALUES ('Кадры','staff','[]','all','2026-01-01');
         UPDATE users SET role_id=last_insert_rowid();",
    )?;
    let role: i64 =
        b.db.query_row("SELECT role_id FROM users", [], |r| r.get(0))?;
    body["role_id"] = role.into();
    let grant = "UPDATE roles SET rights_json='[\"settings.users\"]' WHERE name='Кадры'";
    let revoke = "UPDATE roles SET rights_json='[]' WHERE name='Кадры'";
    // Право появилось: пароль ещё не посчитан, нужен второй проход.
    let early = b.job("/api/users", body.clone())?;
    b.sql(grant)?;
    assert_eq!(b.write(&early)?, None);
    let ready = b.again(early.0, early.1)?;
    // Право отняли, пока считали: учётку не создаём.
    b.sql(revoke)?;
    assert_eq!(b.write(&ready)?, Some(403));
    b.sql(grant)?;
    assert_eq!(b.write(&ready)?, Some(201));
    Ok(())
}

// Отказ известен без пароля: очередь scrypt ради него не занимаем.
#[test]
fn refusals_do_not_compute_password() -> Result<()> {
    let b = Bench::new()?;
    b.sql("DELETE FROM sessions")?;
    for (path, body, status) in [
        ("/api/setup", json!({"name":""}), 409),
        (
            "/api/login",
            json!({"email":"no@example.test","password":"x"}),
            401,
        ),
        ("/api/me/password", guess(), 401),
        ("/api/users", json!({"password":"new-password-only"}), 401),
        (
            "/api/invite/unknown",
            json!({"password":"new-password-only"}),
            404,
        ),
    ] {
        let job = b.job(path, body)?;
        assert!(job.0.password.checked.is_none() && job.0.password.new.is_none());
        assert_eq!(b.write(&job)?, Some(status), "{path}");
    }
    Ok(())
}
