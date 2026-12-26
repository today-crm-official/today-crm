//! Рассылки: черновик и его правка,
//! предпросмотр, запуск, пауза, продолжение и остановка, а также отказ
//! клиента от рассылок в карточке сделки. Отбор получателей и такт очереди —
//! comms/mailings.rs. Чтения уже в Rust: routes.rs и deals/card/chat.rs.
use super::Write;
use crate::{
    access::present::Kind,
    auth::JsonResponse,
    comms::{autoreply::MAX_TEXT, mailings as queue, now_ms, public_demo},
    response::{error, object, ok, stringify},
    space,
};
use regex::Regex;
use rusqlite::{OptionalExtension, Result, named_params, params, types::Value as Sql};
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Mailing {
    Create,
    Update(i64),
    Change(i64, String),
    // Сделка и значение ?thread= (пусто, если его нет или он повторён).
    Contact(i64, String),
}

const COMMS_BROWSER_ONLY: &str = "Звонить и писать клиенту можно только из браузера";
const DEMO_OFF: &str = "В демо звонки и отправка выключены";
const NOT_FOUND: &str = "Рассылка не найдена";
const CHECK_STATE: &str = "Проверьте состояние рассылки";
const CHECK_DRAFT: &str = "Проверьте отбор, текст, часы и паузу рассылки";
const MAX_SAFE: f64 = 9_007_199_254_740_991.;

// Number.isSafeInteger: только число JSON, без строк и дробей.
fn safe_int(v: &Value) -> Option<i64> {
    let n = v.as_f64().filter(|_| v.is_number())?;
    (n.fract() == 0. && n.abs() <= MAX_SAFE).then_some(n as i64)
}

fn positive(v: &Value) -> Option<i64> {
    safe_int(v).filter(|n| *n > 0)
}

// Строка без пробелов по краям, не строка — пусто.
fn clean(v: &Value) -> &str {
    v.as_str().map_or("", |s| s.trim_matches(space))
}

fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

// Объект (не массив), все ключи которого из списка.
fn allowed<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Map<String, Value>> {
    v.as_object()
        .filter(|m| m.keys().all(|k| keys.contains(&k.as_str())))
}

fn valid_time(v: &Value) -> bool {
    static TIME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([01][0-9]|2[0-3]):[0-5][0-9]$").unwrap());
    v.as_str().is_some_and(|s| TIME.is_match(s))
}

struct Draft {
    name: String,
    text: String,
    integration_id: i64,
    channel: Value,
    pause_sec: i64,
    start_time: Value,
    end_time: Value,
    filters: String,
}

// draft: значения по умолчанию подставляются только вместо отсутствующих ключей.
fn draft(body: &Value) -> Option<Draft> {
    let b = allowed(
        body,
        &[
            "integration_id",
            "channel",
            "name",
            "text",
            "pause_sec",
            "start_time",
            "end_time",
            "filters",
        ],
    )?;
    let missing = Value::Null;
    let get = |k: &str| b.get(k).unwrap_or(&missing);
    let or = |k: &str, default: Value| b.get(k).cloned().unwrap_or(default);
    let (pause, start, end) = (
        or("pause_sec", json!(60)),
        or("start_time", json!("10:00")),
        or("end_time", json!("20:00")),
    );
    let filters = or("filters", json!({}));
    let (name, text) = (clean(get("name")), clean(get("text")));
    let pause_sec = positive(&pause).filter(|n| (20..=86400).contains(n))?;
    let integration_id = positive(get("integration_id"))?;
    if name.is_empty()
        || units(name) > 120
        || text.is_empty()
        || units(text) > MAX_TEXT
        || clean(get("channel")).is_empty()
        || get("channel") == "email"
        || !valid_time(&start)
        || !valid_time(&end)
        || start == end
    {
        return None;
    }
    let f = allowed(
        &filters,
        &[
            "pipeline_id",
            "stage_id",
            "owner_id",
            "tag",
            "min_days",
            "max_days",
        ],
    )?;
    for key in ["pipeline_id", "stage_id", "owner_id"] {
        if f.get(key).is_some_and(|v| positive(v).is_none()) {
            return None;
        }
    }
    for key in ["min_days", "max_days"] {
        if f.get(key)
            .is_some_and(|v| safe_int(v).is_none_or(|n| !(0..=36500).contains(&n)))
        {
            return None;
        }
    }
    // Сравнение с отсутствующим ключом в JavaScript ложно.
    let days = |k: &str| f.get(k).and_then(safe_int);
    if days("min_days")
        .zip(days("max_days"))
        .is_some_and(|(min, max)| min > max)
        || f.get("tag")
            .is_some_and(|t| clean(t).is_empty() || t.as_str().is_none_or(|s| units(s) > 120))
    {
        return None;
    }
    Some(Draft {
        name: name.to_owned(),
        text: text.to_owned(),
        integration_id,
        channel: get("channel").clone(),
        pause_sec,
        start_time: start,
        end_time: end,
        filters: stringify(&filters),
    })
}

impl Write<'_> {
    pub(super) fn mailing(&self, action: &Mailing) -> Result<JsonResponse> {
        // Слой browser стоит после права маршрута и до проверки демо.
        if !self.p.may_contact_client() {
            return Ok(error(403, COMMS_BROWSER_ONLY));
        }
        if let Mailing::Contact(deal, thread) = action {
            return self.mailing_contact(*deal, thread);
        }
        if public_demo() {
            return Ok(error(403, DEMO_OFF));
        }
        match action {
            Mailing::Create => self.create_mailing(),
            Mailing::Update(id) => self.update_mailing(*id),
            Mailing::Change(id, act) => self.change_mailing(*id, act),
            Mailing::Contact(..) => unreachable!(),
        }
    }

    // checkAccount: ответ с отказом или None, если с аккаунта можно писать.
    fn check_account(
        &self,
        link: &Value,
        channel: &Value,
        active: bool,
    ) -> Result<Option<JsonResponse>> {
        let account = queue::account_for(self.db, self.p.me(), link)?;
        let Some(account) = account.filter(|a| a.can_send) else {
            return Ok(Some(error(403, "Нет прав на отправку с этого аккаунта")));
        };
        if active && (!account.connected || !account.has_channel(channel)) {
            return Ok(Some(error(409, "Аккаунт недоступен")));
        }
        Ok(None)
    }

    fn own_mailing(&self, id: i64) -> Result<Option<Value>> {
        self.db
            .prepare_cached("SELECT * FROM mailings WHERE creator_id=? AND id=?")?
            .query_row(params![self.p.me(), id], object)
            .optional()
    }

    fn preview(&self, row: Value) -> Result<Value> {
        let recipients = queue::select(self.db, self.p, &row, now_ms())?;
        let first: Vec<_> = recipients
            .iter()
            .take(20)
            .map(|r| (Some(r.deal_id), r.contact_id))
            .collect();
        let items = queue::describe(self.db, self.p, &first)?;
        Ok(json!({"mailing": row, "count": recipients.len(), "items": items}))
    }

    fn create_mailing(&self) -> Result<JsonResponse> {
        let Some(row) = draft(self.body) else {
            return Ok(error(400, CHECK_DRAFT));
        };
        if let Some(refusal) = self.check_account(&json!(row.integration_id), &row.channel, true)? {
            return Ok(refusal);
        }
        self.db.execute(
            "INSERT INTO mailings(creator_id,integration_id,channel,name,text,filters,pause_sec,start_time,end_time)
      VALUES (@creator,@integration_id,@channel,@name,@text,@filters,@pause_sec,@start_time,@end_time)",
            named_params! {
                "@creator": self.p.me(),
                "@integration_id": row.integration_id,
                "@channel": queue::sql(&row.channel),
                "@name": row.name,
                "@text": row.text,
                "@filters": row.filters,
                "@pause_sec": row.pause_sec,
                "@start_time": queue::sql(&row.start_time),
                "@end_time": queue::sql(&row.end_time),
            },
        )?;
        let id = self.db.last_insert_rowid();
        let saved = self
            .db
            .query_row("SELECT * FROM mailings WHERE id=?", [id], object)?;
        Ok(JsonResponse::new(201, stringify(self.preview(saved)?)))
    }

    fn update_mailing(&self, id: i64) -> Result<JsonResponse> {
        let Some(old) = self.own_mailing(id)? else {
            return Ok(error(404, NOT_FOUND));
        };
        if old["state"] != "draft" {
            return Ok(error(409, CHECK_STATE));
        }
        let Some(row) = draft(self.body) else {
            return Ok(error(400, CHECK_DRAFT));
        };
        if let Some(refusal) = self.check_account(&json!(row.integration_id), &row.channel, true)? {
            return Ok(refusal);
        }
        self.db.execute(
            "UPDATE mailings SET integration_id=@integration_id,channel=@channel,name=@name,text=@text,filters=@filters,
      pause_sec=@pause_sec,start_time=@start_time,end_time=@end_time WHERE id=@id",
            named_params! {
                "@integration_id": row.integration_id,
                "@channel": queue::sql(&row.channel),
                "@name": row.name,
                "@text": row.text,
                "@filters": row.filters,
                "@pause_sec": row.pause_sec,
                "@start_time": queue::sql(&row.start_time),
                "@end_time": queue::sql(&row.end_time),
                "@id": old["id"].as_i64(),
            },
        )?;
        let row = self
            .own_mailing(id)?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        Ok(ok(self.preview(row)?))
    }

    // change: состояние читаем заново в транзакции. Уникальный частичный индекс страхует
    // от двух запусков на одном канале. Пауза не сбрасывает оставшуюся задержку между отправками.
    fn change_mailing(&self, id: i64, action: &str) -> Result<JsonResponse> {
        let Some(row) = self.own_mailing(id)? else {
            return Ok(error(404, NOT_FOUND));
        };
        let state = row["state"].as_str().unwrap_or_default();
        let starting = matches!(action, "start" | "resume");
        if let Some(refusal) =
            self.check_account(&row["integration_id"], &row["channel"], starting)?
        {
            return Ok(refusal);
        }
        let mailing = row["id"].as_i64().unwrap_or_default();
        match (action, state) {
            ("preview", "draft") => return Ok(ok(self.preview(row)?)),
            ("start", "draft") | ("resume", "paused") => {
                let busy = self
                    .db
                    .prepare_cached(
                        "SELECT 1 FROM mailings WHERE integration_id=? AND channel=? AND state='running'",
                    )?
                    .exists(params![
                        queue::sql(&row["integration_id"]),
                        queue::sql(&row["channel"])
                    ])?;
                if busy {
                    return Ok(error(409, "С этого аккаунта уже идёт рассылка"));
                }
                if state == "draft" {
                    let rows = queue::select(self.db, self.p, &row, now_ms())?;
                    if rows.is_empty() {
                        return Ok(error(409, "Нет получателей"));
                    }
                    let mut insert = self.db.prepare_cached(
                        "INSERT INTO mailing_recipients(mailing_id,seq,deal_id,conv_key,contact_id)
        VALUES (@id,@seq,@deal_id,@conv_key,@contact_id)",
                    )?;
                    for (index, item) in rows.iter().enumerate() {
                        insert.execute(named_params! {
                            "@id": mailing,
                            "@seq": index as i64 + 1,
                            "@deal_id": item.deal_id,
                            "@conv_key": item.conv_key,
                            "@contact_id": item.contact_id,
                        })?;
                    }
                    self.db.execute(
                        "UPDATE mailings SET total=? WHERE id=?",
                        params![rows.len() as i64, mailing],
                    )?;
                }
                self.db.execute(
                    "UPDATE mailings SET state='running',reason=NULL,streak=CASE WHEN streak>=5 THEN 0 ELSE streak END WHERE id=?",
                    [mailing],
                )?;
            }
            ("pause", "running") => {
                self.db.execute(
                    "UPDATE mailings SET state='paused',reason=NULL WHERE id=?",
                    [mailing],
                )?;
            }
            ("stop", "running" | "paused" | "draft") => {
                self.db.execute(
                    "UPDATE mailings SET state='stopped',reason=NULL WHERE id=?",
                    [mailing],
                )?;
            }
            _ => return Ok(error(409, CHECK_STATE)),
        }
        let row = self
            .own_mailing(id)?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        Ok(ok(row))
    }

    // preference для PUT: отказ действует для контакта последнего входящего, а до
    // него — для контакта сообщения или сделки. В карточке можно отказаться и до
    // первого ответа клиента. Демо эту запись не запрещает.
    fn mailing_contact(&self, deal: i64, thread: &str) -> Result<JsonResponse> {
        static THREAD: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{22}$").unwrap());
        if !THREAD.is_match(thread) {
            return Ok(error(400, "Проверьте разговор"));
        }
        let mut stmt = self.db.prepare_cached(&format!(
            "SELECT c.id,c.name contact_name,o.contact_id IS NOT NULL blocked
            FROM comms_chats t CROSS JOIN deals d ON d.id=t.place
            CROSS JOIN deal_communications last ON last.id=t.last_id
            LEFT JOIN deal_communications m ON m.id=(SELECT i.id FROM deal_communications i INDEXED BY idx_deal_communications_conv
              WHERE i.deal_id=t.place AND i.conv_key=t.conv_key AND i.integration_id=t.integration_id AND i.channel=t.channel
              AND i.kind='message' AND i.source='integration' AND i.direction='incoming' AND i.peer<>'' ORDER BY i.id DESC LIMIT 1)
            JOIN contacts c ON c.id=COALESCE(m.contact_id,last.contact_id,d.contact_id) AND c.deleted_at IS NULL AND {}
            LEFT JOIN mailing_optouts o ON o.contact_id=c.id WHERE t.place=@id AND t.conv_key=@key AND d.deleted_at IS NULL",
            self.p.row_sql(crate::access::Record::Contact, "c")
        ))?;
        self.p.bind(&mut stmt)?;
        for (name, value) in [
            ("@id", Sql::Integer(deal)),
            ("@key", Sql::Text(thread.to_owned())),
        ] {
            let i = stmt
                .parameter_index(name)?
                .ok_or(rusqlite::Error::InvalidQuery)?;
            stmt.raw_bind_parameter(i, value)?;
        }
        let found = stmt
            .raw_query()
            .next()?
            .map(|r| Ok::<_, rusqlite::Error>((r.get::<_, i64>(0)?, object(r)?)))
            .transpose()?;
        drop(stmt);
        let Some((contact, row)) = found else {
            return Ok(ok(json!({"available": false})));
        };
        let b = self.body;
        let same = b["contact_id"]
            .as_f64()
            .is_some_and(|n| b["contact_id"].is_number() && n == contact as f64);
        let Some(blocked) = b["blocked"].as_bool().filter(|_| same) else {
            return Ok(error(409, "Проверьте контакт"));
        };
        if blocked {
            self.db.execute(
                "INSERT OR IGNORE INTO mailing_optouts(contact_id) VALUES (?)",
                [contact],
            )?;
        } else {
            self.db
                .execute("DELETE FROM mailing_optouts WHERE contact_id=?", [contact])?;
        }
        Ok(ok(self.p.present(
            Kind::Deal,
            json!({"available": true, "contact_id": contact, "contact_name": row["contact_name"], "blocked": blocked}),
        )?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_follows_express_checks() {
        let base =
            json!({"integration_id": 3.0, "channel": "tg", "name": " Новости ", "text": "Привет"});
        let d = draft(&base).unwrap();
        assert_eq!(
            (d.name.as_str(), d.pause_sec, d.filters.as_str()),
            ("Новости", 60, "{}")
        );
        let with = |extra: Value| {
            let mut b = base.clone();
            b.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            draft(&b)
        };
        assert!(with(json!({"pause_sec": 19})).is_none());
        assert!(with(json!({"pause_sec": null})).is_none());
        assert!(with(json!({"start_time": "24:00"})).is_none());
        assert!(with(json!({"start_time": "10:00", "end_time": "10:00"})).is_none());
        assert!(with(json!({"channel": "email"})).is_none());
        assert!(with(json!({"channel": " "})).is_none());
        assert!(with(json!({"filters": {"min_days": 4, "max_days": 3}})).is_none());
        assert!(with(json!({"filters": {"min_days": 4}})).is_some());
        assert!(with(json!({"filters": {"tag": " "}})).is_none());
        assert!(with(json!({"filters": []})).is_none());
        assert!(with(json!({"recipients": [1]})).is_none());
        assert_eq!(
            with(json!({"filters": {"stage_id": 2.0, "tag": "VIP"}}))
                .unwrap()
                .filters,
            r#"{"stage_id":2,"tag":"VIP"}"#
        );
        assert!(draft(&json!([])).is_none());
        assert!(draft(&Value::Null).is_none());
    }
}
