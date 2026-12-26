//! Отчёты по ключу: /api/v4/today/{report,report/compare,reaction}. Расчёт общий с разделом
//! «Отчёты», здесь — параметры API, построчные сделки и сводка по скорости реакции.
use super::*;
use crate::heavy::payload::Packed;
use crm_core::{
    access::{Record, present::Kind},
    api::{Arg, Clock, Keyed, Report, unix, work_hours},
};
use std::cmp::Reverse;

struct Scope {
    bounds: ReportBounds,
    // Сотрудника назвали в запросе. Без него сравнение показывает всех, у кого есть данные.
    chosen: bool,
    from: String,
    to: String,
}

// День по Москве: ГГГГ-ММ-ДД или unix-секунды.
fn day(value: &Arg) -> Option<String> {
    let text = value.string();
    let text = text.trim_matches(space);
    if date(text).is_some() {
        return Some(text.into());
    }
    let n = number(text).filter(|n| *n > 0. && *n < 4102444800.)?;
    Some(iso((n * 1000.) as i64 + MSK)[..10].into())
}

fn filter<'a>(q: &'a Arg, name: &str) -> &'a Arg {
    q[name].or(&q["filter"][name])
}

fn scope(
    db: &Connection,
    p: &Policy<'_>,
    q: &Arg,
    now: i64,
) -> Result<std::result::Result<Scope, JsonResponse>> {
    let mut pipes = filter(q, "pipeline_id").ids();
    if pipes.is_empty() {
        let r = read::Read::new(db, p);
        let mut stmt = r.stmt(&format!(
            "SELECT p.id FROM pipelines p WHERE p.archived_at IS NULL AND {} ORDER BY p.sort_order,p.id",
            p.list_sql(Record::Pipeline, "p")
        ))?;
        pipes = stmt
            .raw_query()
            .mapped(|r| r.get(0))
            .collect::<Result<_>>()?;
    }
    let owners = filter(q, "responsible_user_id").ids();
    let Some(bounds) = p.report_bounds(&pipes, &owners)? else {
        return Ok(Err(error(404, "Воронка не найдена")));
    };
    let to = if q["to"].is_none() {
        Some(iso(now + MSK)[..10].to_owned())
    } else {
        day(&q["to"])
    };
    let from = if q["from"].is_none() {
        // Тридцать дней вместе с последним. До 1970 года Node период не считает.
        let start = to.as_deref().and_then(date).map(|t| t - 29 * DAY + MSK);
        start.filter(|t| *t >= 0).map(|t| iso(t)[..10].to_owned())
    } else {
        day(&q["from"])
    };
    let (Some(from), Some(to)) = (from, to) else {
        return Ok(Err(bad_period()));
    };
    if from > to {
        return Ok(Err(bad_period()));
    }
    Ok(Ok(Scope {
        bounds,
        chosen: !owners.is_empty(),
        from,
        to,
    }))
}

fn bad_period() -> JsonResponse {
    error(
        400,
        "Проверьте период: from и to — ГГГГ-ММ-ДД или unix-секунды",
    )
}

pub(in crate::heavy) fn compute(
    db: &Connection,
    p: &Policy<'_>,
    api: &Keyed,
    report: Report,
) -> Result<Answer> {
    let q = api.args();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let s = match scope(db, p, q, now)? {
        Ok(s) => s,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let (pipes, owners) = (s.bounds.pipeline_ids.clone(), s.bounds.owner_ids.clone());
    let (Some(start), Some(end)) = (date(&s.from), date(&s.to)) else {
        return Ok(Err(bad_period()));
    };
    let c = context(
        db,
        s.bounds,
        (now, start, end + DAY),
        q["abandon_days"].number().filter(|n| *n > 0.),
        // Отбор строк сравнения зависит от имени вкладки. Язык ответа API — русский.
        (
            if report == Report::Compare {
                "compare"
            } else {
                ""
            },
            "",
            "",
        ),
        // API по умолчанию считает лиды периода, экран — все сделки.
        report == Report::Full && q["scope"].text() == "all",
    )?;
    let period = (s.from.as_str(), s.to.as_str());
    match report {
        Report::Full => {
            let mut rows = api.with("deals").then(Packed::default);
            let mut out = full(db, &c, period, &mut None, |d| {
                if let Some(rows) = &mut rows
                    && c.current(d.created)
                {
                    rows.push(&crm_core::json_bytes(detail(&c, d)));
                }
            })?;
            out.prefix(json!({"pipeline_id":pipes,"responsible_user_id":owners}));
            if let Some(rows) = rows {
                out.pop();
                out.extend_from_slice(b",\"deals\":");
                out.packed(rows);
                out.push(b'}');
            }
            Ok(Ok(out))
        }
        Report::Compare => {
            let answer = compare::compute(db, p, c, (s.chosen, period))?;
            Ok(answer.map(|mut out| {
                out.prefix(json!({"pipeline_id":pipes}));
                out
            }))
        }
        Report::Reaction => {
            let mut out = Payload::default();
            out.extend_from_slice(&crm_core::json_bytes(reaction(db, p, &c, period)?));
            Ok(Ok(out))
        }
    }
}

fn seconds(ms: Option<i64>) -> Option<i64> {
    ms.map(|t| t.div_euclid(1000))
}

// Первое касание, исход и простой одной сделки: из этого собраны цифры отчёта.
fn detail(c: &Context, d: &Deal) -> Value {
    let mut replies = d.replies.clone();
    json!({
        "id": d.id,
        "name": d.name,
        "pipeline_id": d.stage.pid,
        "status_id": d.stage.id,
        "responsible_user_id": d.owner,
        "price": d.price,
        "created_at": seconds(d.created),
        "created_in_working_hours": d.created.is_some_and(|t| c.working(t)),
        "first_touch_at": seconds(d.touch),
        "won": d.won,
        "lost": d.lost,
        "loss_reason": (d.lost && !d.reason.is_empty()).then_some(&d.reason),
        "closed_at": seconds(d.closed),
        "replied": d.replied,
        "followups": d.pings,
        "reply_median_seconds": summary::median(&mut replies).map(|ms| js_round(ms / 1000.)),
        "overdue_tasks": d.overdue,
        "has_open_task": d.open_task,
        "abandoned": d.abandoned,
        "idle_days": d.idle,
    })
}

#[derive(Default)]
struct Speed {
    leads: usize,
    calendar: Vec<i64>,
    business: Vec<i64>,
}
impl Speed {
    fn add(&mut self, wait: Option<(i64, i64)>) {
        self.leads += 1;
        if let Some((calendar, business)) = wait {
            self.calendar.push(calendar);
            self.business.push(business);
        }
    }
    fn finish(mut self) -> Value {
        let within = |limit| {
            let hits = self.business.iter().filter(|&&s| s <= limit).count();
            pct(hits, self.leads)
        };
        let (quarter, hour) = (within(900), within(3600));
        json!({
            "leads": self.leads,
            "touched": self.calendar.len(),
            "not_touched": self.leads - self.calendar.len(),
            "median_seconds": middle(&mut self.calendar),
            "median_business_seconds": middle(&mut self.business),
            "within_15m_business_pct": quarter,
            "within_1h_business_pct": hour,
        })
    }
}
fn middle(times: &mut [i64]) -> Option<f64> {
    summary::median(times).map(js_round)
}

// В ответ идут 500 самых новых лидов. Держим не больше двух таких порций, а не весь период.
const LEADS: usize = 500;
fn newest(rows: &mut Rows) {
    rows.sort_by_key(|r| Reverse(r.0));
    rows.truncate(LEADS);
}

fn reaction(
    db: &Connection,
    p: &Policy<'_>,
    c: &Context<'_>,
    (from, to): (&str, &str),
) -> Result<Value> {
    let hours = work_hours(db)?;
    let clock = Clock::new(&hours);
    let now = c.now.div_euclid(1000);
    let [mut total, mut working, mut off] = [(); 3].map(|()| Speed::default());
    let mut people = IndexMap::<i64, Speed>::new();
    let mut busy = HashSet::new();
    let mut leads = Rows::new();
    deals::each(db, c, |d| {
        let Some(start) = d.created.filter(|t| c.current(Some(*t))) else {
            return;
        };
        let (created, touch) = (start.div_euclid(1000), seconds(d.touch));
        let wait = touch.map(|t| (t - created, clock.seconds(created, t)));
        let in_hours = c.working(start);
        busy.insert(d.stage.pid);
        total.add(wait);
        if in_hours { &mut working } else { &mut off }.add(wait);
        people
            .entry(d.owner.unwrap_or_default())
            .or_default()
            .add(wait);
        let row = json!({
            "id": d.id,
            "name": d.name,
            "pipeline_id": d.stage.pid,
            "status_id": d.stage.id,
            "responsible_user_id": d.owner,
            "created_at": created,
            "created_in_working_hours": in_hours,
            "first_touch_at": touch,
            "reaction_seconds": wait.map(|w| w.0),
            "reaction_business_seconds": wait.map(|w| w.1),
            "waiting_seconds": (touch.is_none() && !d.won && !d.lost).then(|| now - created),
        });
        leads.push((created, lists::encode(&row)));
        if leads.len() >= 2 * LEADS {
            newest(&mut leads);
        }
    })?;
    newest(&mut leads);
    let leads = leads
        .iter()
        .map(|(_, row)| serde_json::from_slice::<Value>(row))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?;
    let name = |id: i64| c.users.get(&id).filter(|n| !n.is_empty());
    let outbound = c.bounds.pipeline_ids.iter();
    let outbound = outbound.filter(|id| busy.contains(id) && c.outbound.contains(id));
    Ok(json!({
        "pipeline_id": c.bounds.pipeline_ids,
        // У исходящих воронок реакция — от загрузки в базу до первого сообщения.
        "outbound_pipeline_id": outbound.collect::<Vec<_>>(),
        "period": {"from": from, "to": to},
        "work_hours": hours,
        "total": total.finish(),
        "working_hours": working.finish(),
        "off_hours": off.finish(),
        "by_responsible": people.into_iter().map(|(id, speed)| {
            let mut row = json!({"responsible_user_id": (id != 0).then_some(id), "name": name(id)});
            if let Value::Object(v) = speed.finish() {
                row.as_object_mut().unwrap().extend(v);
            }
            row
        }).collect::<Vec<_>>(),
        "inbox": inbox(db, p, c, (from, to), &clock)?,
        "overdue_tasks": overdue(db, p, c, now, name)?,
        "_embedded": {"leads": leads},
    }))
}

// Сколько заявки периода ждали разбора.
fn inbox(
    db: &Connection,
    p: &Policy<'_>,
    c: &Context<'_>,
    (from, to): (&str, &str),
    clock: &Clock,
) -> Result<Value> {
    let mut r = read::Read::new(db, p);
    r.bind("@pipes", json!(c.bounds.pipeline_ids).to_string());
    r.bind("@from", from.to_owned());
    r.bind("@to", to.to_owned());
    let mut stmt = r.stmt(&format!(
        "SELECT l.created_at,l.resolved_at,l.status FROM inbox_leads l
         WHERE l.pipeline_id IN (SELECT value FROM json_each(@pipes))
         AND date(l.created_at,'+3 hours') BETWEEN @from AND @to AND {}",
        p.list_sql(Record::Lead, "l")
    ))?;
    let mut rows = stmt.raw_query();
    let (mut received, mut pending) = (0, 0);
    let (mut waits, mut business) = (vec![], vec![]);
    while let Some(row) = rows.next()? {
        received += 1;
        pending += usize::from(row.get_ref(2)?.as_str().unwrap_or_default() == "pending");
        let time =
            |i| -> Result<Option<i64>> { Ok(unix(db, &json!(row.get::<_, Option<String>>(i)?))) };
        let resolved = row.get::<_, Option<String>>(1)?;
        if resolved.is_some_and(|s| !s.is_empty()) {
            let (start, end) = (time(0)?.unwrap_or_default(), time(1)?.unwrap_or_default());
            waits.push(end - start);
            business.push(clock.seconds(start, end));
        }
    }
    Ok(json!({
        "received": received,
        "resolved": waits.len(),
        "pending": pending,
        "median_seconds": middle(&mut waits),
        "median_business_seconds": middle(&mut business),
    }))
}

// Просроченные сейчас задачи по ответственным. Личный ключ видит номер сделки, контакта
// и компании только у доступных записей.
fn overdue<'a>(
    db: &Connection,
    p: &Policy<'_>,
    c: &Context<'_>,
    now: i64,
    name: impl Fn(i64) -> Option<&'a String>,
) -> Result<Vec<Value>> {
    let mut r = read::Read::new(db, p);
    let owners = if c.bounds.owner_ids.is_empty() {
        ""
    } else {
        r.bind("@owners", json!(c.bounds.owner_ids).to_string());
        "AND t.owner_id IN (SELECT value FROM json_each(@owners))"
    };
    let mut stmt = r.stmt(&format!(
        "SELECT t.id,t.title,t.owner_id,t.due_at,dv.id deal_id,c.id contact_id,co.id company_id FROM tasks t
         LEFT JOIN deals d ON d.id=t.deal_id
         LEFT JOIN deals dv ON dv.id=t.deal_id AND {}
         LEFT JOIN contacts c ON c.id=t.contact_id AND {}
         LEFT JOIN companies co ON co.id=t.company_id AND {}
         WHERE t.deleted_at IS NULL AND t.completed_at IS NULL AND t.due_at IS NOT NULL
         AND datetime(t.due_at)<datetime('now')
         AND (t.deal_id IS NULL OR d.deleted_at IS NULL) AND {} {owners}
         ORDER BY t.due_at,t.id",
        p.row_sql(Record::Deal, "dv"),
        p.row_sql(Record::Contact, "c"),
        p.row_sql(Record::Company, "co"),
        p.list_sql(Record::Task, "t"),
    ))?;
    let mut rows = stmt.raw_query();
    // Первые двадцать задач сотрудника и счётчик остальных.
    let mut groups = IndexMap::<i64, (usize, Vec<Value>)>::new();
    while let Some(row) = rows.next()? {
        let owner = row.get::<_, Option<i64>>(2)?.unwrap_or_default();
        let (count, tasks) = groups.entry(owner).or_default();
        *count += 1;
        if tasks.len() < 20 {
            tasks.push(p.present(Kind::Task, crm_core::object(row)?)?);
        }
    }
    Ok(groups
        .into_iter()
        .map(|(owner, (count, tasks))| {
            let tasks = tasks
                .iter()
                .map(|t| {
                    let due = unix(db, &t["due_at"]);
                    let link = [
                        ("leads", "deal_id"),
                        ("contacts", "contact_id"),
                        ("companies", "company_id"),
                    ]
                    .into_iter()
                    .find(|(_, key)| t[key].as_i64().is_some_and(|id| id != 0));
                    json!({
                        "id": t["id"],
                        "text": t["title"],
                        "complete_till": due,
                        "overdue_seconds": now - due.unwrap_or_default(),
                        "entity_type": link.map(|(kind, _)| kind),
                        "entity_id": link.map(|(_, key)| &t[key]),
                    })
                })
                .collect::<Vec<_>>();
            json!({
                "responsible_user_id": (owner != 0).then_some(owner),
                "name": name(owner),
                "count": count,
                "oldest_due_at": tasks[0]["complete_till"],
                "tasks": tasks,
            })
        })
        .collect())
}
