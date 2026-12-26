use super::*;
use chrono::{DateTime, Datelike, Duration, NaiveTime, Utc};
use regex::Regex;
use std::sync::LazyLock;

// Одно московское «сегодня» на весь каскад, включая переход через полночь.
fn due(c: &Value, now: DateTime<Utc>) -> Result<String> {
    let msk = Duration::hours(3);
    let mut day = (now + msk).date_naive();
    let mut left = num(&c["due_days"]);
    if !(0..=365).contains(&left) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if c["due_mode"] == "workdays" {
        while left > 0 || day.weekday().number_from_monday() > 5 {
            day += Duration::days(1);
            if day.weekday().number_from_monday() <= 5 && left > 0 {
                left -= 1;
            }
        }
    } else {
        day += Duration::days(left);
    }
    let time = text(&c["due_time"]);
    let time = NaiveTime::parse_from_str(if time.is_empty() { "23:59" } else { time }, "%H:%M")
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    Ok((day.and_time(time) - msk)
        .format("%Y-%m-%dT%H:%M:00.000Z")
        .to_string())
}

fn fill(row: &Value, title: &str) -> String {
    static KEY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\{(контакт|компания|сделка|ответственный)\}").unwrap());
    static SPACES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\t-\r\p{Zs}\u{2028}\u{2029}\u{FEFF}]{2,}").unwrap());
    let filled = KEY.replace_all(title, |caps: &regex::Captures<'_>| {
        text(
            &row[match caps[1].to_lowercase().as_str() {
                "контакт" => "contact",
                "компания" => "company",
                "сделка" => "deal",
                _ => "owner",
            }],
        )
    });
    let flat = SPACES.replace_all(&filled, " ");
    let result = flat.trim_matches(space);
    if result.is_empty() { title } else { result }.to_owned()
}

// Исполнитель правил этапа. Политика не нужна: у простоя сделки автора нет,
// а источник (via) остаётся только у правил, запущенных запросом.
pub(super) struct Rules<'a> {
    pub(super) db: &'a Connection,
    pub(super) actor: &'a Actor,
    pub(super) via: Option<&'static str>,
}

impl Write<'_> {
    pub(super) fn enter(&self, id: i64, stage: i64, author: i64) -> Result<()> {
        let rules = Rules {
            db: self.db,
            actor: self.actor,
            via: self.p.via(),
        };
        rules.enter_as(id, stage, author, 0, std::time::SystemTime::now().into())
    }
}

impl Rules<'_> {
    pub(super) fn enter_as(
        &self,
        id: i64,
        stage: i64,
        author: i64,
        depth: u8,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let rules = self.db.prepare_cached("SELECT id,action,config_json FROM stage_triggers WHERE stage_id=? AND event='enter' ORDER BY position,id")?
            .query_map([stage],object)?.collect::<Result<Vec<_>>>()?;
        // В быстром добавлении автор правил — назначенный ответственный, автор вставки — пользователь.
        if !rules.is_empty() {
            self.actor.set(author);
        }
        for rule in rules {
            self.fire(&rule, id, author, depth, now)?;
        }
        Ok(())
    }

    // Одно правило для одной сделки. false — правило пропущено без записи,
    // как return false в fireTrigger.
    pub(super) fn fire(
        &self,
        rule: &Value,
        id: i64,
        author: i64,
        depth: u8,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        // После вложенного переноса остаются правила исходного этапа. Они видят уже новую сделку.
        let Some(d) = self
            .db
            .prepare_cached(
                "SELECT owner_id,stage_id,tags FROM deals WHERE id=? AND deleted_at IS NULL",
            )?
            .query_row([id], object)
            .optional()?
        else {
            return Ok(false);
        };
        let c = crate::json::stored(text(&rule["config_json"]))?;
        let user = num(&c["user_id"]);
        let message = match text(&rule["action"]) {
            "task" => {
                let owner = match text(&c["assignee"]) {
                    "user" => user,
                    "actor" if author > 0 => author,
                    _ => d["owner_id"].as_i64().unwrap_or(author),
                };
                if !self.assignable(owner)? {
                    return Ok(false);
                }
                let row = self.db.prepare_cached("SELECT d.name deal,c.name contact,co.name company,u.name owner FROM deals d
                        LEFT JOIN contacts c ON c.id=d.contact_id LEFT JOIN companies co ON co.id=COALESCE(d.company_id,c.company_id)
                        LEFT JOIN users u ON u.id=d.owner_id WHERE d.id=?")?.query_row([id],object)?;
                let title = fill(&row, text(&c["title"]));
                let kind = text(&c["task_type"]);
                self.db.prepare_cached("INSERT INTO tasks(title,task_type,due_at,duration_minutes,all_day,deal_id,owner_id,created_by,important) VALUES(?,?,?,0,?,?,?,?,?)")?
                        .execute(params![title,if kind.is_empty() {"Связаться"} else {kind},due(&c,now)?,text(&c["due_time"]).is_empty(),id,owner,(author>0).then_some(author),c["important"]==true])?;
                format!("Триггер: задача «{title}»")
            }
            "tag" => {
                let add = text(&c["tags"]);
                let mut seen = HashSet::new();
                let tags = text(&d["tags"])
                    .split(',')
                    .chain(add.split(','))
                    .map(|t| t.trim_matches(space))
                    .filter(|t| !t.is_empty() && seen.insert(t.to_lowercase()))
                    .collect::<Vec<_>>()
                    .join(", ");
                self.db.execute(
                    "UPDATE deals SET tags=?,updated_at=CURRENT_TIMESTAMP WHERE id=?",
                    (truncate(&tags, 1000), id),
                )?;
                format!("Триггер: тег «{add}»")
            }
            "owner" => {
                if num(&d["owner_id"]) == user || !self.assignable(user)? {
                    return Ok(false);
                }
                self.db.execute(
                    "UPDATE deals SET owner_id=?,updated_at=CURRENT_TIMESTAMP WHERE id=?",
                    (user, id),
                )?;
                "Триггер: ответственный изменён".to_owned()
            }
            "stage" => {
                let target = num(&c["stage_id"]);
                if depth >= 3 || target == num(&d["stage_id"]) {
                    return Ok(false);
                }
                let Some(name) = self
                    .db
                    .query_row(
                        "SELECT name FROM stages WHERE id=? AND kind<>'lost'",
                        [target],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                else {
                    return Ok(false);
                };
                self.db.execute("UPDATE deals SET stage_id=?,loss_reason='',updated_at=CURRENT_TIMESTAMP WHERE id=?",(target,id))?;
                self.event(id, author, &format!("Триггер: этап изменён: {name}"))?;
                self.enter_as(id, target, author, depth + 1, now)?;
                String::new()
            }
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        if !message.is_empty() {
            self.event(id, author, &message)?;
        }
        self.db.execute(
            "INSERT INTO stage_trigger_runs(trigger_id,deal_id) VALUES(?,?)",
            (num(&rule["id"]), id),
        )?;
        Ok(true)
    }

    fn event(&self, id: i64, author: i64, message: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO activity(deal_id,user_id,event,via) VALUES(?,?,?,?)",
            (id, (author > 0).then_some(author), message, self.via),
        )?;
        Ok(())
    }

    // Отключённый сотрудник может получить задачу, гость — нет (assignableUser в Node).
    fn assignable(&self, id: i64) -> Result<bool> {
        self.db
            .prepare_cached(
                "SELECT 1 FROM users u WHERE u.id=? AND NOT EXISTS(SELECT 1 FROM roles r WHERE
                r.id=u.role_id AND r.kind='guest')",
            )?
            .exists([id])
    }
}

#[test]
fn moscow_weekend() -> Result<()> {
    let now = DateTime::from_timestamp(1735939800, 0).unwrap();
    let mut c = json!({"due_mode":"workdays","due_days":0});
    assert_eq!(due(&c, now)?, "2025-01-06T20:59:00.000Z");
    c["due_time"] = json!("01:30");
    assert_eq!(due(&c, now)?, "2025-01-05T22:30:00.000Z");
    assert_eq!(
        fill(&json!({"deal":"{контакт}"}), " {СДЕЛКА}  {контакт} "),
        "{контакт}"
    );
    Ok(())
}

impl Write<'_> {
    // «Применить к текущим»: правило разово выполняется для всех сделок,
    // которые сейчас на его этапе. Вся пачка — одна транзакция писателя,
    // время для сроков задач — одно на пачку, как в applyToCurrent.
    pub(super) fn apply_trigger(&self, trigger: i64) -> Result<JsonResponse> {
        let Some(rule) = self
            .db
            .query_row(
                "SELECT id,stage_id,action,config_json FROM stage_triggers WHERE id=?",
                [trigger],
                object,
            )
            .optional()?
        else {
            return Ok(error(404, "Триггер не найден"));
        };
        let ids = self
            .db
            .prepare("SELECT id FROM deals WHERE stage_id=? AND deleted_at IS NULL ORDER BY id")?
            .query_map([num(&rule["stage_id"])], |r| r.get::<_, i64>(0))?
            .collect::<Result<Vec<_>>>()?;
        let rules = Rules {
            db: self.db,
            actor: self.actor,
            via: self.p.via(),
        };
        let author = self.p.me();
        let now: DateTime<Utc> = std::time::SystemTime::now().into();
        let mut done = 0;
        for id in &ids {
            if rules.fire(&rule, *id, author, 0, now)? {
                done += 1;
            }
        }
        Ok(ok(json!({"total": ids.len(), "done": done})))
    }
}

#[test]
fn due_like_node() {
    for (args, expected) in crate::node_answers::of("dueFrom") {
        let now = args[1]["$date"].as_str().unwrap().parse().unwrap();
        assert_eq!(due(&args[0], now).unwrap(), expected["due_at"], "{args:?}");
    }
}
