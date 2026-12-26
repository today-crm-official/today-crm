//! Ответы прежнего сервера на Node: `fixtures/reports/*.sql` — сценарий, рядом `*.jsonl` — его ответы по порядку.
//! Строка `-- NOW` задаёт «сейчас», `-- GET[язык] кто адрес | что проверяем` — запрос к базе, собранной к этой строке.
//! Ответы записаны до удаления `server/`, сверяем каждый целиком. У больших баз вместо тела — его SHA-256.
use super::*;
use axum::http::Method;
use crm_core::{auth::JobAccess, routes::Request};
use sha2::{Digest, Sha256};

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn hash(text: &str) -> String {
    hex(Sha256::digest(text))
}

// Место первого расхождения. Отчёт в сообщении об ошибке занял бы тысячи строк.
fn difference(old: &Value, new: &Value, path: String) -> Option<String> {
    match (old, new) {
        (Value::Object(a), Value::Object(b)) => a
            .keys()
            .chain(b.keys())
            .find_map(|k| difference(&old[k], &new[k], format!("{path}.{k}"))),
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => a
            .iter()
            .zip(b)
            .enumerate()
            .find_map(|(i, (a, b))| difference(a, b, format!("{path}[{i}]"))),
        _ => (old != new).then(|| format!("{path}: было {old}, стало {new}")),
    }
}

fn check(scenario: &str, count: &str, answers: &str) -> Result<()> {
    let db = Connection::open_in_memory()?;
    crm_core::schema::prepare(&db)?;
    let script = [
        include_str!("../../../fixtures/reports/start.sql"),
        scenario,
    ]
    .concat();
    let mut answers = answers.lines();
    let (mut sql, mut now) = (String::new(), 0);
    for line in script.replace("COUNT", count).lines() {
        if let Some(time) = line.strip_prefix("-- NOW ") {
            now = ts(time).unwrap();
        } else if let Some(request) = line.strip_prefix("-- GET") {
            db.execute_batch(&std::mem::take(&mut sql))?;
            // Время по умолчанию ставит база, и это настоящее «сейчас»: ответ зависел бы от часа прогона.
            for table in [
                "deals",
                "tasks",
                "notes",
                "activity",
                "inbox_leads",
                "deal_communications",
            ] {
                let late: i64 = db.query_row(
                    &format!(
                        "SELECT count(*) FROM {table} WHERE julianday(created_at)>julianday(?)"
                    ),
                    [iso(now)],
                    |r| r.get(0),
                )?;
                assert_eq!(late, 0, "{table}: запись позже «сейчас» перед{request}");
            }
            let (request, purpose) = request.split_once(" | ").unwrap();
            let [lang, user, address] = request.split(' ').collect::<Vec<_>>()[..] else {
                panic!("{request}");
            };
            let (path, query) = address.split_once('?').unwrap();
            db.execute(
                "INSERT INTO sessions (token_hash,user_id,expires_at)
                 SELECT ?1,id,1e15 FROM users WHERE email=?1||'@example.test' ON CONFLICT DO NOTHING",
                [user],
            )?;
            let session = db.query_row(
                "SELECT rowid FROM sessions WHERE token_hash=?",
                [user],
                |r| r.get(0),
            )?;
            let job = Job {
                path: path.into(),
                query: query.into(),
                access: JobAccess::Session(session, hash(user)),
                head: false,
                lang: lang.trim_matches(['[', ']']).into(),
            };
            let route = Request::candidate(&Method::GET, &path.parse().unwrap()).unwrap();
            let Ok((execution, policy)) = route.authorize_job(&db, &job.access, &Method::GET)?
            else {
                panic!("{request}: нет прав");
            };
            let (status, body) = match compute_at(&db, &policy, &job, execution, &mut None, now)? {
                Ok(payload) => {
                    let mut out = vec![];
                    payload.send(&mut out, false).unwrap();
                    // Перед телом — длина заголовка и сам заголовок.
                    let head = u32::from_le_bytes(out[..4].try_into().unwrap()) as usize;
                    (200, String::from_utf8(out.split_off(4 + head)).unwrap())
                }
                Err(refusal) => (refusal.status, refusal.body),
            };
            let was: Value = serde_json::from_str(answers.next().expect(request)).unwrap();
            assert_eq!(was[0], status, "{request}: {purpose}");
            if was[1].is_string() {
                assert_eq!(was[1], hash(&body), "{request}: {purpose}");
            } else if let Some(place) = difference(
                &was[1],
                &serde_json::from_str(&body).unwrap(),
                String::new(),
            ) {
                panic!("{request}: {purpose}\n{place}");
            }
        } else {
            sql.push_str(line);
            sql.push('\n');
        }
    }
    assert_eq!(answers.next(), None);
    Ok(())
}

macro_rules! scenario {
    ($($name:ident: $sql:literal, $answers:literal, $count:literal;)+) => {
        $(#[test]
        fn $name() -> Result<()> {
            check(
                include_str!(concat!("../../../fixtures/reports/", $sql, ".sql")),
                $count,
                include_str!(concat!("../../../fixtures/reports/", $answers, ".jsonl")),
            )
        })+
    };
}
scenario! {
    inbound_reaction_funnel_control_and_loss_reasons: "inbound", "inbound", "";
    compare_activity_results_discipline_and_previous_period: "compare", "compare", "";
    sources_stage_times_first_weeks_and_drills: "blocks", "blocks", "";
    outbound_counts_only_people_and_spares_the_base: "outbound", "outbound", "";
    late_sum_and_replies_after_the_first_touch: "replies", "replies", "";
    day_and_team_by_moscow_periods: "day", "day", "";
    day_and_team_of_chosen_pipelines: "day-pipelines", "day-pipelines", "";
    mixed_events_with_equal_dates: "mixed", "mixed-60", "60";
    mixed_events_over_one_batch: "mixed", "mixed-1100", "1100";
    exact_time_thresholds_and_long_lists: "large", "large", "";
}

// Node читал непонятный срок задачи как 1970 год и показывал просрочку на 20 тысяч дней. «Мой день» такие задачи
// просроченными не считал. Здесь их не считает и отчёт.
#[test]
fn unreadable_due_date_is_not_overdue() -> Result<()> {
    let db = regression::fixture()?;
    let answer = || -> Result<Vec<u8>> {
        let c = regression::context("ctl.all.overdue", true);
        let mut detail = drill::Detail::default();
        deals::each(&db, &c, |d| detail.record(&c, d))?;
        Ok(regression::bytes(detail.finish(&c)))
    };
    let before = answer()?;
    db.execute_batch(
        "INSERT INTO tasks (deal_id,owner_id,due_at) SELECT id,1,'не дата' FROM deals",
    )?;
    assert_eq!(before, answer()?);
    Ok(())
}
