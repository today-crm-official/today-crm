//! Очередь рассылки по часам. Время такту передаём сами: часы Москвы, паузы,
//! сутки без повторов и срок ответа мостика сервер в тестах по HTTP не
//! перематывает. Права, отбор и сам таймер проверяет tests/comms-mailings.test.js.
use super::*;
use crate::comms::thread_key;
use std::cell::Cell;

const HOUR: i64 = 3600;

struct Bench {
    db: Connection,
    owner: i64,
    stage: i64,
    // 16 декабря 2026, 11:00 по Москве
    start: i64,
    peers: Cell<i64>,
}

struct Link {
    id: i64,
    code: String,
}

struct Chat {
    deal: i64,
    contact: i64,
}

impl Bench {
    fn new() -> Result<Self> {
        let db = Connection::open_in_memory()?;
        crate::sql::register(&db, crate::sql::Mode::Main)?;
        crate::schema::prepare(&db)?;
        db.execute(
            "INSERT INTO users (name,email,password_hash,role_id)
             SELECT 'Owner','owner@example.test','x',id FROM roles WHERE kind='owner'",
            [],
        )?;
        let owner = db.last_insert_rowid();
        db.execute("INSERT INTO pipelines (name) VALUES ('Продажи')", [])?;
        db.execute(
            "INSERT INTO stages (pipeline_id,name,kind) VALUES (?,'Новый','active')",
            [db.last_insert_rowid()],
        )?;
        let stage = db.last_insert_rowid();
        Ok(Self {
            db,
            owner,
            stage,
            start: 1_797_408_000_000,
            peers: Cell::new(0),
        })
    }

    fn link(&self, code: &str, limit: Option<i64>) -> Result<Link> {
        self.db.execute(
            "INSERT INTO webhook_endpoints (name,url,secret,events_json)
             VALUES (?,'https://bridge.example.test/send','s','[\"message.send\"]')",
            [code],
        )?;
        self.db.execute(
            "INSERT INTO integration_links (name,kind,channels_json,webhook_endpoint_id,daily_limit)
             VALUES (?1,'messaging',json_array(?1),?2,?3)",
            params![code, self.db.last_insert_rowid(), limit],
        )?;
        Ok(Link {
            id: self.db.last_insert_rowid(),
            code: code.to_owned(),
        })
    }

    // Сделка с входящим сообщением: этому клиенту можно писать.
    fn chat(&self, link: &Link, contact: Option<i64>) -> Result<Chat> {
        let db = &self.db;
        let contact = match contact {
            Some(id) => id,
            None => {
                db.execute(
                    "INSERT INTO contacts (name,owner_id) VALUES ('Анна',?)",
                    [self.owner],
                )?;
                db.last_insert_rowid()
            }
        };
        db.execute(
            "INSERT INTO deals (name,stage_id,owner_id,contact_id) VALUES ('Счёт',?,?,?)",
            params![self.stage, self.owner, contact],
        )?;
        let deal = db.last_insert_rowid();
        self.peers.set(self.peers.get() + 1);
        let peer = format!("tg@{}", self.peers.get());
        let key = thread_key(db, link.id, Some(&link.code), &peer)?;
        db.execute(
            "INSERT INTO deal_communications (deal_id,kind,direction,source,integration_id,channel,peer,conv_key,body)
             VALUES (?,'message','incoming','integration',?,?,?,?,'Текст')",
            params![deal, link.id, link.code, peer, key],
        )?;
        Ok(Chat { deal, contact })
    }

    fn recipients(&self, mailing: i64, now: i64) -> Result<Vec<Candidate>> {
        let who = auth::internal(&self.db, self.owner, now_ms())?;
        let policy = Policy::load(&self.db, &who)?.expect("владелец");
        select(&self.db, &policy, &self.mailing(mailing)?, now)
    }

    // Запуск, как «start» в records/mailings.rs.
    fn launch(&self, link: &Link) -> Result<i64> {
        self.db.execute(
            "INSERT INTO mailings (creator_id,integration_id,channel,name,text,filters,pause_sec,start_time,end_time)
             VALUES (?,?,?,'Новости','{имя} · {менеджер} · {сделка}','{}',20,'10:00','20:00')",
            params![self.owner, link.id, link.code],
        )?;
        let id = self.db.last_insert_rowid();
        let list = self.recipients(id, now_ms())?;
        for (n, item) in list.iter().enumerate() {
            self.db.execute(
                "INSERT INTO mailing_recipients (mailing_id,seq,deal_id,conv_key,contact_id) VALUES (?,?,?,?,?)",
                params![id, n as i64 + 1, item.deal_id, item.conv_key, item.contact_id],
            )?;
        }
        self.db.execute(
            "UPDATE mailings SET total=? WHERE id=?",
            params![list.len() as i64, id],
        )?;
        self.state(id, "running")?;
        Ok(id)
    }

    fn state(&self, id: i64, state: &str) -> Result<()> {
        self.db.execute(
            "UPDATE mailings SET state=?,reason=NULL WHERE id=?",
            params![state, id],
        )?;
        Ok(())
    }

    fn mailing(&self, id: i64) -> Result<Value> {
        self.db
            .query_row("SELECT * FROM mailings WHERE id=?", [id], object)
    }

    // Такт через столько секунд от начала: номер сообщения, если оно ушло.
    // Транзакцию держит вызывающий, как писатель сервера.
    fn tick(&self, seconds: i64) -> Result<Option<i64>> {
        let tx = self.db.unchecked_transaction()?;
        let sent = tick(&tx, self.start + seconds * 1000)?;
        tx.commit()?;
        Ok(sent.map(|s| s.comms["communication_id"].as_i64().unwrap()))
    }

    // Ответ мостика о доставке.
    fn delivered(&self, message: i64, status: &str) -> Result<()> {
        self.db.execute(
            "UPDATE deal_communications SET status=? WHERE id=?",
            params![status, message],
        )?;
        Ok(())
    }

    #[track_caller]
    fn waits(&self, seconds: i64, id: i64, reason: &str) {
        assert_eq!(self.tick(seconds).unwrap(), None);
        assert_eq!(self.mailing(id).unwrap()["reason"], reason);
    }
}

#[test]
fn hours_pause_daily_limit_and_stop() -> Result<()> {
    let b = Bench::new()?;
    let link = b.link("schedule", Some(1))?;
    b.chat(&link, None)?;
    b.chat(&link, None)?;
    let item = b.chat(&link, None)?;
    // Второй чат того же клиента места не занимает.
    b.chat(&link, Some(item.contact))?;
    let id = b.launch(&link)?;
    // Клиент, написавший после запуска, в эту рассылку не попадает.
    b.chat(&link, None)?;
    let total = |sql: &str| b.db.query_row(sql, [id], |r| r.get::<_, i64>(0));
    assert_eq!(
        total("SELECT count(*) FROM mailing_recipients WHERE mailing_id=?")?,
        3
    );
    b.waits(-2 * HOUR, id, "hours");
    let first = b.tick(0)?.expect("первое сообщение");
    let next = b.mailing(id)?["next_ms"].as_i64().unwrap() - b.start;
    assert!((20_000..=30_000).contains(&next), "{next}");
    assert_eq!(b.tick(2)?, None);
    b.delivered(first, "sent")?;
    assert_eq!(b.mailing(id)?["sent"], 1);
    b.state(id, "paused")?;
    assert_eq!(b.tick(50)?, None);
    b.state(id, "running")?;
    b.waits(60, id, "limit");
    // Лимит обновится в полночь, писать можно с десяти утра.
    assert_eq!(b.mailing(id)?["next_ms"], b.start + 23 * HOUR * 1000);
    assert_eq!(b.recipients(id, b.start + HOUR * 1000)?.len(), 3);
    assert_eq!(b.tick(22 * HOUR)?, None);
    let second = b.tick(23 * HOUR)?.expect("сообщение на другой день");
    assert_eq!(
        total(
            "SELECT count(DISTINCT conv_key) FROM mailing_recipients WHERE mailing_id=? AND message_id IS NOT NULL"
        )?,
        2
    );
    b.state(id, "stopped")?;
    b.delivered(second, "sent")?;
    assert_eq!(b.tick(48 * HOUR)?, None);
    assert_eq!(b.mailing(id)?["state"], "stopped");
    Ok(())
}

#[test]
fn message_fields_and_five_errors_in_a_row() -> Result<()> {
    let b = Bench::new()?;
    let link = b.link("failures", None)?;
    for _ in 0..6 {
        b.chat(&link, None)?;
    }
    let id = b.launch(&link)?;
    let message = b.tick(0)?.expect("первое сообщение");
    let row = b.db.query_row(
        "SELECT * FROM deal_communications WHERE id=?",
        [message],
        object,
    )?;
    assert_eq!(row["subject"], "mailing");
    assert_eq!(row["user_id"], b.owner);
    assert_eq!(row["status"], "pending");
    assert_eq!(row["body"], "Анна · Owner · Счёт");
    let sent: String = b.db.query_row(
        "SELECT payload_json FROM webhook_events WHERE event_type='message.send'",
        [],
        |r| r.get(0),
    )?;
    let sent: Value = serde_json::from_str(&sent).unwrap();
    assert_eq!(sent["text"], row["body"]);
    assert_eq!(sent["manager"]["id"], b.owner);
    assert_eq!(sent["to"], row["peer"]);
    assert!(sent.get("subject").is_none());
    // Успешный повтор снимает ошибку.
    b.delivered(message, "failed")?;
    assert_eq!(b.mailing(id)?["errors"], 1);
    b.delivered(message, "pending")?;
    b.delivered(message, "sent")?;
    assert_eq!(b.mailing(id)?["errors"], 0);
    for i in 1..=5 {
        let current = b.tick(i * 31)?.expect("очередное сообщение");
        if i == 2 {
            // Не дошёл вебхук: мостик о сообщении даже не знает.
            b.db.execute(
                "UPDATE webhook_deliveries SET status='failed'
                 WHERE event_id=(SELECT event_id FROM mailing_recipients WHERE message_id=?)",
                [current],
            )?;
        } else {
            b.delivered(current, "failed")?;
        }
    }
    let stopped = b.mailing(id)?;
    assert_eq!(stopped["errors"], 5);
    assert_eq!(stopped["state"], "paused");
    assert_eq!(stopped["reason"], "errors");
    assert_eq!(b.tick(300)?, None);
    Ok(())
}

#[test]
fn account_state_pauses() -> Result<()> {
    let b = Bench::new()?;
    let link = b.link("offline", None)?;
    b.chat(&link, None)?;
    let id = b.launch(&link)?;
    // «online» пятнадцатиминутной давности — связи с мостиком тоже нет.
    for (status, reason) in [
        ("offline", "offline"),
        ("reauth", "reauth"),
        ("online", "offline"),
    ] {
        b.db.execute(
            "UPDATE integration_links SET channels_json=? WHERE id=?",
            params![
                json!([{"code": link.code, "status": status, "status_at": "2026-12-16 07:45:00"}])
                    .to_string(),
                link.id
            ],
        )?;
        b.waits(0, id, reason);
        assert_eq!(b.mailing(id)?["state"], "paused");
        b.state(id, "running")?;
    }
    Ok(())
}

#[test]
fn client_gets_one_message_a_day_from_all_accounts() -> Result<()> {
    let b = Bench::new()?;
    let (first, second) = (b.link("contact1", None)?, b.link("contact2", None)?);
    let item = b.chat(&first, None)?;
    b.chat(&second, Some(item.contact))?;
    let (one, two) = (b.launch(&first)?, b.launch(&second)?);
    let sent = b.tick(0)?.expect("сообщение с первого аккаунта");
    assert_eq!(b.tick(0)?, None);
    assert_eq!(b.mailing(two)?["skipped"], 1);
    b.delivered(sent, "sent")?;
    assert_eq!(b.mailing(one)?["state"], "done");
    assert_eq!(b.recipients(two, b.start + DAY - 1)?.len(), 0);
    assert_eq!(b.recipients(two, b.start + DAY)?.len(), 1);
    Ok(())
}

#[test]
fn removed_chats_rollback_and_late_answer() -> Result<()> {
    let b = Bench::new()?;
    let link = b.link("draft", None)?;
    b.chat(&link, None)?;
    b.chat(&link, None)?;
    let (stale, removed) = (b.chat(&link, None)?, b.chat(&link, None)?);
    let id = b.launch(&link)?;
    b.db.execute(
        "UPDATE deals SET deleted_at=CURRENT_TIMESTAMP WHERE id=?",
        [removed.deal],
    )?;
    b.db.execute(
        "DELETE FROM deal_communications WHERE deal_id=?",
        [stale.deal],
    )?;
    assert_eq!((b.tick(0)?, b.tick(1)?), (None, None));
    assert_eq!(b.mailing(id)?["skipped"], 2);
    b.db.execute_batch(
        "CREATE TRIGGER fail_mailing BEFORE INSERT ON webhook_events
         WHEN NEW.event_type='message.send' BEGIN SELECT RAISE(ABORT,'тест отката'); END",
    )?;
    let failed = b.tick(2).unwrap_err().to_string();
    assert!(failed.contains("тест отката"), "{failed}");
    b.db.execute_batch("DROP TRIGGER fail_mailing")?;
    // Ни расхода лимита, ни сообщения без вебхука.
    for sql in [
        "SELECT count(*) FROM messenger_daily",
        "SELECT count(*) FROM deal_communications WHERE subject='mailing'",
    ] {
        assert_eq!(b.db.query_row(sql, [], |r| r.get::<_, i64>(0))?, 0, "{sql}");
    }
    let sent = b.tick(3)?.expect("сообщение после сбоя");
    b.waits(60, id, "pending");
    b.delivered(sent, "sent")?;
    b.tick(66)?.expect("следующее сообщение");
    b.waits(1900, id, "timeout");
    Ok(())
}

#[test]
fn refusal_and_lost_right_are_checked_before_sending() -> Result<()> {
    let b = Bench::new()?;
    let link = b.link("rights", None)?;
    let chat = b.chat(&link, None)?;
    let id = b.launch(&link)?;
    b.db.execute_batch(
        "INSERT INTO users (name,email,password_hash) VALUES ('Другой','other@example.test','x')",
    )?;
    b.db.execute(
        "INSERT INTO messenger_senders (integration_id,user_id) VALUES (?,?)",
        [link.id, b.db.last_insert_rowid()],
    )?;
    b.waits(0, id, "access");
    b.db.execute("DELETE FROM messenger_senders", [])?;
    b.state(id, "running")?;
    b.db.execute(
        "INSERT INTO mailing_optouts (contact_id) VALUES (?)",
        [chat.contact],
    )?;
    assert_eq!(b.tick(0)?, None);
    let done = b.mailing(id)?;
    assert_eq!(
        (&done["skipped"], &done["state"]),
        (&json!(1), &json!("done"))
    );
    Ok(())
}
