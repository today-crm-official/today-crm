//! Один проход по сделкам. События живут только до конца текущей сделки.
//! Для точных медиан остаются интервалы, для длинных списков — уже готовые строки.
pub(super) mod api;
mod cards;
mod compare;
mod day;
mod deals;
mod drill;
pub(super) mod journal;
mod lists;
mod read;
#[cfg(test)]
mod recorded;
#[cfg(test)]
mod regression;
mod summary;

use super::{
    Job, error,
    payload::{Payload, Rows},
};
use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, Utc};
use crm_core::routes::Execution;
use crm_core::{
    access::{Policy, ReportBounds},
    auth::JsonResponse,
};
use crm_core::{
    query::{Query, number, positive as int},
    space,
};
use deals::Deal;
use indexmap::{IndexMap, IndexSet};
use rusqlite::{Connection, OptionalExtension, Result};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    time::{SystemTime, UNIX_EPOCH},
};

type Answer = std::result::Result<Payload, JsonResponse>;

const DAY: i64 = 86400000;
const MSK: i64 = 10800000;
const WEEK: i64 = DAY * 7;
fn date(s: &str) -> Option<i64> {
    if s.len() != 10
        || !s.is_ascii()
        || &s[4..5] != "-"
        || &s[7..8] != "-"
        || !s
            .bytes()
            .enumerate()
            .all(|(i, b)| matches!(i, 4 | 7) || b.is_ascii_digit())
    {
        return None;
    }
    let d: u32 = s[8..].parse().ok()?;
    if !(1..=31).contains(&d) {
        return None;
    }
    Some(
        NaiveDate::from_ymd_opt(s[..4].parse().ok()?, s[5..7].parse().ok()?, 1)?
            .and_hms_opt(0, 0, 0)?
            .and_utc()
            .timestamp_millis()
            + i64::from(d - 1) * DAY
            - MSK,
    )
}
fn ts(s: &str) -> Option<i64> {
    // CURRENT_TIMESTAMP преобладает в истории. Здесь нет выделения под замену пробела на T.
    let bytes = s.as_bytes();
    if bytes.len() == 19
        && matches!(bytes[10], b' ' | b'T')
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[13] == b':'
        && bytes[16] == b':'
    {
        let pair = |i: usize| -> Option<u32> {
            let (a, b) = (bytes[i], bytes[i + 1]);
            (a.is_ascii_digit() && b.is_ascii_digit())
                .then(|| u32::from((a - b'0') * 10 + b - b'0'))
        };
        let day = pair(8)?;
        if !(1..=31).contains(&day) {
            return None;
        }
        // Date.parse допускает конец суток в записи 24:00:00.
        if &bytes[11..] == b"24:00:00" {
            return date(s.get(..10)?).map(|d| d + MSK + DAY);
        }
        return Some(
            NaiveDate::from_ymd_opt((pair(0)? * 100 + pair(2)?) as i32, pair(5)?, 1)?
                .and_hms_opt(pair(11)?, pair(14)?, pair(17)?)?
                .and_utc()
                .timestamp_millis()
                + i64::from(day - 1) * DAY,
        );
    }
    if s.len() == 10 {
        return date(s).map(|d| d + MSK);
    }
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.timestamp_millis())
        .or_else(|| {
            NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f")
                .ok()
                .map(|d| d.and_utc().timestamp_millis())
        })
}
fn iso(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}
fn weekday(ms: i64) -> i64 {
    ((ms + MSK).div_euclid(DAY) + 4).rem_euclid(7)
}
fn week(ms: i64) -> i64 {
    ((ms + MSK).div_euclid(DAY) - (weekday(ms) + 6) % 7) * DAY - MSK
}
fn js_round(n: f64) -> f64 {
    let floor = n.floor();
    if n - floor >= 0.5 { floor + 1. } else { floor }
}
fn tenth(n: f64) -> f64 {
    js_round(n * 10.) / 10.
}
fn pct(a: usize, b: usize) -> Option<f64> {
    (b != 0).then(|| tenth_pct(a, b))
}
fn tenth_pct(a: usize, b: usize) -> f64 {
    js_round(a as f64 / b as f64 * 1000.) / 10.
}
fn text(v: &str) -> &str {
    if v.is_empty() { "—" } else { v }
}

struct Stage {
    id: i64,
    pid: i64,
    name: String,
    color: String,
    kind: String,
    order: i64,
    role: String,
}
impl Stage {
    // Правило общее с «Отчёты → Настройка»: crm_core::guess_role.
    fn guess(&self) -> &'static str {
        crm_core::guess_role(&self.name, &self.kind)
    }
}
struct Context<'a> {
    from: i64,
    to: i64,
    now: i64,
    days: usize,
    work: [bool; 7],
    hours: (i64, i64),
    bounds: ReportBounds,
    settings: Value,
    abandon: f64,
    all: bool,
    tab: &'a str,
    drill: &'a str,
    lang: &'a str,
    stages: IndexMap<i64, Stage>,
    pipes: BTreeMap<i64, String>,
    users: HashMap<i64, String>,
    service: HashSet<i64>,
    outbound: HashSet<i64>,
    first: HashMap<i64, i64>,
    late: HashMap<i64, i64>,
}
impl Context<'_> {
    fn current(&self, t: Option<i64>) -> bool {
        t.is_some_and(|t| (self.from..self.to).contains(&t))
    }
    fn previous(&self, t: Option<i64>) -> bool {
        t.is_some_and(|t| (self.from - (self.to - self.from)..self.from).contains(&t))
    }
    fn working(&self, t: i64) -> bool {
        self.work[weekday(t) as usize]
            && (self.hours.0..self.hours.1).contains(&((t + MSK).rem_euclid(DAY) / 60000))
    }
    fn outbound(&self) -> bool {
        self.outbound.len() == self.bounds.pipeline_ids.len()
    }
    fn human(&self, user: Option<i64>) -> bool {
        user.is_some_and(|u| !self.service.contains(&u))
    }
    fn owner(&self, user: Option<i64>) -> &str {
        user.and_then(|id| self.users.get(&id))
            .map_or("—", |s| text(s))
    }
    fn wants(&self, tab: &str) -> bool {
        self.drill.is_empty() && (self.tab.is_empty() || self.tab == tab)
    }
}
fn setting(db: &Connection, key: &str) -> Result<String> {
    Ok(db
        .query_row("SELECT value FROM app_settings WHERE key=?", [key], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or_default())
}

fn settings(db: &Connection) -> Result<Value> {
    let mut settings = json!({
        "work_days": [1,2,3,4,5],
        "work_start": "10:00",
        "work_end": "19:00",
        "abandon_days": 7,
    });
    if let Ok(Value::Object(saved)) = serde_json::from_str(&setting(db, "report_settings")?) {
        settings.as_object_mut().unwrap().extend(saved);
    }
    Ok(settings)
}

pub(super) fn compute(
    db: &Connection,
    p: &Policy<'_>,
    job: &Job,
    execution: Execution,
    snapshot: &mut Option<super::screen::Builder>,
) -> Result<Answer> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    compute_at(db, p, job, execution, snapshot, now)
}

// «Сейчас» приходит снаружи: просрочка, простой и границы дня проверяются на записанных ответах с их временем.
fn compute_at(
    db: &Connection,
    p: &Policy<'_>,
    job: &Job,
    execution: Execution,
    snapshot: &mut Option<super::screen::Builder>,
    now: i64,
) -> Result<Answer> {
    let q = Query::parse(&job.query);
    let get = |key: &str| q.single(key);
    let ids = |key: &str| q.string(key).split(',').filter_map(int).collect::<Vec<_>>();
    let calendar = matches!(execution, Execution::Day | Execution::Team);
    let compare = execution == Execution::Compare;
    let mut tab = if compare { "compare" } else { get("tab") };
    if !calendar && !compare && q.contains("tab") && !matches!(tab, "ceo" | "rop" | "control") {
        return Ok(Err(error(400, "Проверьте вкладку отчёта")));
    }
    let drill = String::from_utf16_lossy(&get("drill").encode_utf16().take(80).collect::<Vec<_>>());
    let allowed = if compare || calendar {
        true
    } else if drill.is_empty() {
        p.report_tab_allowed((!tab.is_empty()).then_some(tab))
    } else {
        tab = "";
        p.may_drill(&drill)
    };
    if !allowed {
        return Ok(Err(error(403, "Нет прав на это действие")));
    }
    let Some(bounds) = p.report_bounds(&ids("pipeline_ids"), &ids("owner_ids"))? else {
        return Ok(Err(error(400, "Выберите воронку")));
    };
    let span = if calendar {
        let Some(span) = day::Span::new(&q, now) else {
            return Ok(Err(error(500, "Ошибка сервера")));
        };
        Some(span)
    } else {
        None
    };
    let (from, to) = if let Some(span) = &span {
        (span.start, span.end)
    } else {
        let (Some(from), Some(end)) = (date(get("from")), date(get("to"))) else {
            return Ok(Err(error(400, "Проверьте период")));
        };
        if get("from") > get("to") {
            return Ok(Err(error(400, "Проверьте период")));
        }
        (from, end + DAY)
    };
    let c = context(
        db,
        bounds,
        (now, from, to),
        number(get("abandon_days")).filter(|v| !calendar && *v > 0.),
        (tab, &drill, &job.lang),
        get("scope") != "new",
    )?;
    if let Some(span) = span {
        if execution == Execution::Team {
            return day::team(db, p, &c, &span);
        }
        return day::compute(db, p, &c, &q, &span);
    }
    let period = (get("from"), get("to"));
    if compare {
        let chosen = q.string("owner_ids").split(',').any(|v| int(v).is_some());
        return compare::compute(db, p, c, (chosen, period));
    }
    if !drill.is_empty() {
        let mut detail = drill::Detail::default();
        deals::each(db, &c, |d| detail.record(&c, d))?;
        return Ok(detail.finish(&c));
    }
    if get("parts") == "1" {
        *snapshot = Some(super::screen::Builder::new(p.me(), tab));
    }
    full(db, &c, period, snapshot, |_| ()).map(Ok)
}

// Настройки отчёта, этапы с ролями и сотрудники — общие для раздела «Отчёты» и API.
fn context<'a>(
    db: &Connection,
    bounds: ReportBounds,
    (now, from, to): (i64, i64, i64),
    abandon: Option<f64>,
    (tab, drill, lang): (&'a str, &'a str, &'a str),
    all: bool,
) -> Result<Context<'a>> {
    let mut settings = settings(db)?;
    let abandon = abandon.unwrap_or_else(|| settings["abandon_days"].as_f64().unwrap_or(7.));
    settings["abandon_days"] = json!(abandon);
    let work = std::array::from_fn(|i| {
        settings["work_days"]
            .as_array()
            .is_some_and(|days| days.contains(&json!(i)))
    });
    let minute = |k: &str| {
        settings[k]
            .as_str()
            .and_then(|s| s.split_once(':'))
            .map(|(h, m)| h.parse::<i64>().unwrap_or(0) * 60 + m.parse::<i64>().unwrap_or(0))
            .unwrap_or_default()
    };
    let hours = (minute("work_start"), minute("work_end"));
    let days = (from..to.min(now))
        .step_by(DAY as usize)
        .filter(|t| work[weekday(*t) as usize])
        .count()
        .max(1);
    let pipelines = json!(bounds.pipeline_ids).to_string();
    let pipes = db
        .prepare("SELECT id,name FROM pipelines WHERE id IN (SELECT value FROM json_each(?))")?
        .query_map([&pipelines], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_>>()?;
    let mut stages = db
        .prepare(
            "SELECT s.id,s.pipeline_id,s.name,s.color,s.kind,s.sort_order,coalesce(r.role,'')
         FROM stages s LEFT JOIN report_stage_roles r ON r.stage_id=s.id
         WHERE pipeline_id IN (SELECT value FROM json_each(?))
         ORDER BY pipeline_id,sort_order,s.id",
        )?
        .query_map([&pipelines], |r| {
            Ok((
                r.get(0)?,
                Stage {
                    id: r.get(0)?,
                    pid: r.get(1)?,
                    name: r.get(2)?,
                    color: r.get(3)?,
                    kind: r.get(4)?,
                    order: r.get(5)?,
                    role: r.get(6)?,
                },
            ))
        })?
        .collect::<Result<IndexMap<i64, Stage>>>()?;
    let stored = stages
        .values()
        .filter(|s| !s.role.is_empty())
        .map(|s| s.pid)
        .collect::<HashSet<_>>();
    let mut first = HashMap::new();
    let mut late = HashMap::new();
    let mut outbound = HashSet::new();
    for st in stages.values_mut() {
        if !stored.contains(&st.pid) {
            st.role = st.guess().into();
        }
        let name = st.name.to_lowercase();
        if st.role == "ping" || name.contains("база") || name.contains("холод") {
            outbound.insert(st.pid);
        }
        if st.role == "first_touch" {
            first.entry(st.pid).or_insert(st.order);
        }
        if st.kind == "active" && matches!(st.role.as_str(), "proposal" | "meeting") {
            late.entry(st.pid).or_insert(st.order);
        }
    }
    let mut users = HashMap::new();
    let mut service = HashSet::new();
    let mut stmt = db.prepare("SELECT id,name,email FROM users")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id = row.get(0)?;
        let name: String = row.get(1)?;
        let email: String = row.get(2)?;
        if crm_core::service_guess(&name, &email) {
            service.insert(id);
        }
        users.insert(id, name);
    }
    if let Some(ids) = settings["service_users"].as_array() {
        service = ids
            .iter()
            .filter_map(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
            .collect();
    }
    Ok(Context {
        from,
        to,
        now,
        days,
        work,
        hours,
        bounds,
        settings,
        abandon,
        all,
        tab,
        drill,
        lang,
        stages,
        pipes,
        users,
        service,
        outbound,
        first,
        late,
    })
}

// Цифры и списки вкладок. `each` видит каждую сделку того же прохода.
fn full(
    db: &Connection,
    c: &Context<'_>,
    (from, to): (&str, &str),
    snapshot: &mut Option<super::screen::Builder>,
    mut each: impl FnMut(&Deal),
) -> Result<Payload> {
    let mut sums = summary::Totals::default();
    let mut lists = lists::Lists::new(c);
    deals::each(db, c, |d| {
        if c.tab != "control" {
            sums.record(c, d)
        }
        lists.record(c, d);
        each(d);
    })?;
    let mut result = sums.finish(db, c)?;
    result["period"] = json!({"from":from,"to":to,"working_days":c.days});
    result["settings"] = c.settings.clone();
    result["pipeline_names"] = json!(c.pipes);
    result["scope"] = json!(if c.all { "all" } else { "new" });
    result["outbound"] = json!(c.outbound());
    result["roles"] = json!(
        c.stages
            .values()
            .filter(|s| !s.role.is_empty())
            .map(|s| (s.id, &s.role))
            .collect::<BTreeMap<_, _>>()
    );
    Ok(lists.finish(c, result, snapshot))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn moments_like_node() {
        for (args, expected) in crate::node_answers::of("ts") {
            if let Some(raw) = args[0].as_str() {
                assert_eq!(ts(raw), expected.as_i64(), "{raw}");
            }
        }
    }
    #[test]
    fn sqlite_dates_and_moscow_days() {
        assert_eq!(ts("1970-01-01 00:00:00"), Some(0));
        assert_eq!(ts("2026-02-31 23:59:59"), ts("2026-03-03 23:59:59"));
        assert_eq!(ts("2026-11-30 24:00:00"), ts("2026-12-01 00:00:00"));
        assert_eq!(ts("2026-12-01T04:30:01+03:00"), ts("2026-12-01 01:30:01"));
        assert_eq!(ts("2026-12-01 00:00:00.500").unwrap() % 1000, 500);
        assert_eq!(ts("2026-13-40 29:99:67"), None);
        assert_eq!(date("2026-12-01"), ts("2026-11-30 21:00:00"));
        assert_eq!(
            week(date("2026-12-01").unwrap()),
            date("2026-11-30").unwrap()
        );
    }

    #[test]
    fn repeated_query_values_are_not_a_scalar() {
        let q = Query::parse("tab=ceo&tab=rop&owner_ids=1%2C2&owner_ids=3");
        assert_eq!(q.single("tab"), "");
        assert_eq!(q.string("owner_ids"), "1,2,3");
    }
}

#[test]
#[ignore = "DATABASE_PATH — вымышленная база seed-scale, замер в release"]
fn heavy_costs() {
    use std::{hint::black_box, time::Instant};
    crm_core::db::heavy_read(|db|{
        let mut stmt=db.prepare("SELECT created_at,user_id FROM deal_communications WHERE created_at>='' ORDER BY created_at")?;
        let mut sums=vec![];
        for mode in ["chrono","owned","borrowed","chrono","owned","borrowed","chrono","owned","borrowed"]{
            let start=Instant::now();
            let mut rows=stmt.query([])?;
            let mut sum=0;
            while let Some(row)=rows.next()?{
                let s=row.get_ref(0)?.as_str().unwrap();
                let t=match mode{
                    "chrono"=>NaiveDateTime::parse_from_str(s,"%Y-%m-%d %H:%M:%S").ok().map(|d|d.and_utc().timestamp_millis()).or_else(||ts(s)),
                    "owned"=>ts(&black_box(s.to_owned())),
                    _=>ts(s)
                };
                sum+=t.unwrap_or_default();
            }
            println!("{mode} {:?}",start.elapsed());
            sums.push(sum);
        }
        assert!(sums.iter().all(|n|*n==sums[0]));
        Ok(())
    }).unwrap();
}
