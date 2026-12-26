use super::*;
use chrono::Datelike;
use crm_core::{
    access::{Record, present::Kind},
    object,
};
use read::Read;
use std::cmp::Reverse;

pub(super) struct Span {
    kind: &'static str,
    pub start: i64,
    pub end: i64,
    next: i64,
    today: i64,
}

fn day(t: i64) -> String {
    iso(t + MSK)[..10].to_owned()
}
fn sql_time(t: i64) -> String {
    iso(t)[..19].replace('T', " ")
}
pub(super) fn valid(s: &str) -> bool {
    s.len() == 10
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 4 | 7) {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}
impl Span {
    pub fn new(q: &Query, now: i64) -> Option<Self> {
        let today = (now + MSK).div_euclid(DAY) * DAY - MSK;
        let anchor = q.single("date");
        let to = q.single("to");
        let a = if valid(anchor) { date(anchor)? } else { today };
        let (kind, start, end, next) = match q.single("period") {
            "range" if valid(anchor) && valid(to) => {
                let b = date(to)?;
                let start = a.min(b);
                let end = (start + 92 * DAY).min(a.max(b)) + DAY;
                ("range", start, end, end)
            }
            "month" => {
                let d = DateTime::from_timestamp_millis(a + MSK)?
                    .date_naive()
                    .with_day(1)?;
                let month = |n| {
                    (d + chrono::Months::new(n))
                        .and_hms_opt(0, 0, 0)
                        .unwrap()
                        .and_utc()
                        .timestamp_millis()
                        - MSK
                };
                ("month", month(0), month(1), month(2))
            }
            "week" => {
                let start = week(a);
                ("week", start, start + WEEK, start + 2 * WEEK)
            }
            _ => ("day", a, a + DAY, a + 2 * DAY),
        };
        Some(Self {
            kind,
            start,
            end,
            next,
            today,
        })
    }
    fn past(&self) -> bool {
        self.end <= self.today
    }
    fn info(&self) -> Value {
        json!({"kind":self.kind,"from":day(self.start),"to":day(self.end-DAY),"past":self.past()})
    }
}
const LIVE:&str="(t.deal_id IS NULL OR EXISTS (SELECT 1 FROM deals ld WHERE ld.id=t.deal_id AND ld.deleted_at IS NULL))
  AND (t.contact_id IS NULL OR EXISTS (SELECT 1 FROM contacts lc WHERE lc.id=t.contact_id AND lc.deleted_at IS NULL))
  AND (t.company_id IS NULL OR EXISTS (SELECT 1 FROM companies lo WHERE lo.id=t.company_id AND lo.deleted_at IS NULL))";

fn pipes(alias: &str, all: bool) -> String {
    if all && alias != "t" {
        return "1".into();
    }
    let free = if all { "t.deal_id IS NULL OR " } else { "" };
    format!(
        "({free}EXISTS(SELECT 1 FROM deals pd JOIN stages ps ON ps.id=pd.stage_id WHERE pd.id={alias}.deal_id AND ps.pipeline_id IN (SELECT value FROM json_each(@pipes))))"
    )
}
fn parameters<'a>(db: &'a Connection, p: &'a Policy<'a>, c: &Context, span: &Span) -> Read<'a> {
    let mut r = Read::new(db, p);
    r.bind("@pipes", json!(c.bounds.pipeline_ids).to_string());
    r.bind("@now", iso(c.now));
    r.bind("@abandon", c.abandon);
    r.bind("@start", iso(span.start));
    r.bind("@end", iso(span.end));
    r.bind("@lo", sql_time(span.start));
    r.bind("@hi", sql_time(span.end.min(c.now + 1000)));
    let active = c
        .stages
        .values()
        .filter(|s| {
            s.kind == "active"
                && !(c.outbound.contains(&s.pid)
                    && c.first.get(&s.pid).is_some_and(|&n| s.order < n))
        })
        .collect::<Vec<_>>();
    r.bind(
        "@active",
        json!(active.iter().map(|s| s.id).collect::<Vec<_>>()).to_string(),
    );
    r.bind(
        "@outbound",
        json!(
            active
                .iter()
                .filter(|s| c.outbound.contains(&s.pid))
                .map(|s| s.id)
                .collect::<Vec<_>>()
        )
        .to_string(),
    );
    r
}
const IDLE:&str="d.stage_id IN (SELECT value FROM json_each(@active)) AND d.deleted_at IS NULL
    AND NOT EXISTS (SELECT 1 FROM tasks t WHERE t.deal_id=d.id AND t.deleted_at IS NULL AND t.completed_at IS NULL)";
const STALE: &str = " AND (d.stage_id NOT IN (SELECT value FROM json_each(@outbound)) OR julianday(@now)-julianday(d.updated_at)>@abandon)";

// Полное число строк нужно и после заполнения первой страницы.
// Номера всех сделок оставляем только для явно запрошенной детализации.
fn list(
    r: &Read,
    sql: &str,
    kind: Kind,
    limit: usize,
    mut ids: Option<&mut IndexSet<i64>>,
) -> Result<Value> {
    let mut stmt = r.stmt(sql)?;
    let mut rows = stmt.raw_query();
    let mut total = 0;
    let mut items = vec![];
    while let Some(row) = rows.next()? {
        if total < limit {
            items.push(object(row)?)
        }
        if let Some(ids) = ids.as_mut() {
            ids.insert(row.get(0)?);
        }
        total += 1;
    }
    Ok(json!({"total":total,"items":r.policy.present_all(kind,items)?}))
}

#[derive(Default)]
struct Top<K> {
    rows: Vec<(K, i64)>,
    total: usize,
}
impl<K: Ord> Top<K> {
    fn add(&mut self, key: K, id: i64, limit: usize) {
        self.total += 1;
        let i = self.rows.partition_point(|(k, _)| *k <= key);
        if i < limit {
            self.rows.insert(i, (key, id));
            if self.rows.len() > limit {
                self.rows.pop();
            }
        }
    }
    fn ids(&self) -> impl Iterator<Item = i64> + '_ {
        self.rows.iter().map(|x| x.1)
    }
    fn page(&self, items: &HashMap<i64, Value>) -> Value {
        json!({"total":self.total,"items":self.ids().take(50).map(|id|&items[&id]).collect::<Vec<_>>()})
    }
}

fn tasks(r: &Read, c: &Context, s: &Span, drill: &str, ids: &mut IndexSet<i64>) -> Result<Value> {
    let p = r.policy;
    let mut overdue = Top::default();
    let mut important = Top::default();
    let mut today = Top::default();
    let mut next = Top::default();
    let mut done = Top::default();
    let mut plan = Top::default();
    let mut untimed = 0;
    let mut left = 0;
    let mut buckets = json!({"today":0,"yesterday":0,"week":0,"older":0});
    let mut days = (s.start..s.end)
        .step_by(DAY as usize)
        .map(|t| json!({"day":day(t),"done":0,"open":0}))
        .collect::<Vec<_>>();
    let mut yesterday = (s.kind == "day" && (s.start..s.end).contains(&c.now)).then_some(0);
    let (start, end, prev, until) = (
        iso(s.start),
        iso(s.end),
        iso(s.start - DAY),
        iso(c.now - DAY),
    );
    let age = |due| {
        if due >= s.today {
            "today"
        } else if due >= s.today - DAY {
            "yesterday"
        } else if due >= s.today - WEEK {
            "week"
        } else {
            "older"
        }
    };
    // Порядок индекса при одинаковых сроках совпадает с исходными запросами SQLite.
    // Дорогие связи и следующий срок нужны только у строк, которые попадут на экран.
    let mut stmt=r.stmt(&format!("SELECT t.id,t.important,t.all_day,round(unixepoch(t.due_at,'subsec')*1000),t.completed_at,d.id,t.due_at IS NULL
        FROM tasks t INDEXED BY idx_tasks_owner_live LEFT JOIN deals d ON d.id=t.deal_id AND d.deleted_at IS NULL AND {}
        WHERE t.owner_id=@owner AND t.deleted_at IS NULL AND {} AND {LIVE} AND {}",p.row_sql(Record::Deal,"d"),p.row_sql(Record::Task,"t"),pipes("t",c.bounds.all_pipelines)))?;
    let mut cursor = stmt.raw_query();
    let mut drill_rows = vec![];
    while let Some(row) = cursor.next()? {
        let id: i64 = row.get(0)?;
        let star: bool = row.get(1)?;
        let all: bool = row.get(2)?;
        let due = row.get::<_, Option<f64>>(3)?.map(|t| t as i64);
        let completed = row.get_ref(4)?.as_str().ok();
        let open = completed.is_none();
        if !drill.is_empty() {
            if let (Some(t), Some(deal)) = (due, row.get::<_, Option<i64>>(5)?) {
                let rank = if drill == "overdue" && open && t < c.now {
                    Some((false, -t, false))
                } else if drill == "today"
                    && (s.start..s.end).contains(&t)
                    && (s.past() || (open && t >= c.now))
                {
                    Some((if s.past() { !open } else { !star }, t, all))
                } else {
                    None
                };
                if let Some(rank) = rank {
                    drill_rows.push((rank, deal));
                }
            }
            continue;
        }
        if let Some(at) = completed {
            if let Some(n) = &mut yesterday
                && at >= prev.as_str()
                && at < until.as_str()
            {
                *n += 1;
            }
            if at >= start.as_str() && at < end.as_str() {
                done.add(Reverse((at.to_owned(), id)), id, 50);
                if let Some(i) = ts(at).map(|t| (t - s.start).div_euclid(DAY) as usize)
                    && let Some(d) = days.get_mut(i)
                {
                    d["done"] = json!(d["done"].as_i64().unwrap() + 1);
                }
            }
        }
        if open && star {
            important.add((row.get::<_, bool>(6)?, due), id, 50);
        }
        let Some(t) = due else { continue };
        if open && t < c.now {
            overdue.add(Reverse(t), id, 1000);
            let k = age(t);
            buckets[k] = json!(buckets[k].as_i64().unwrap() + 1);
        }
        if (s.start..s.end).contains(&t) {
            if open {
                left += 1;
                if all {
                    untimed += 1;
                }
                let i = ((t - s.start) / DAY) as usize;
                days[i]["open"] = json!(days[i]["open"].as_i64().unwrap() + 1);
            }
            if !all && s.kind == "day" {
                plan.add(t, id, 60);
            }
            if s.past() || (open && t >= c.now) {
                today.add((if s.past() { !open } else { !star }, t, all), id, 50);
            }
        }
        if !s.past() && open && (s.end..s.next).contains(&t) {
            next.add((t, all), id, 50);
        }
    }
    if !drill.is_empty() {
        drill_rows.sort_by_key(|row| row.0);
        ids.extend(drill_rows.into_iter().map(|(_, deal)| deal));
        return Ok(Value::Null);
    }
    let wanted = important
        .ids()
        .chain(overdue.ids().take(50))
        .chain(today.ids())
        .chain(done.ids())
        .chain(next.ids())
        .chain(plan.ids())
        .collect::<IndexSet<_>>();
    let mut detail=r.stmt(&format!("SELECT t.id,t.title,t.task_type,t.due_at,t.all_day,t.important,t.owner_id,t.duration_minutes,t.completed_at,d.id deal_id,
      (SELECT MIN(x.due_at) FROM tasks x WHERE x.deal_id=d.id AND x.id<>t.id AND x.deleted_at IS NULL AND x.completed_at IS NULL) deal_next_due,c.id contact_id,co.id company_id,
      d.name deal_name,c.name contact_name,co.name company_name,dc.name deal_contact_name,dco.name deal_company_name,
      COALESCE(NULLIF(c.phone,''),NULLIF(dc.phone,'')) contact_phone
      FROM tasks t LEFT JOIN deals d ON d.id=t.deal_id AND d.deleted_at IS NULL AND {}
      LEFT JOIN contacts c ON c.id=t.contact_id AND c.deleted_at IS NULL AND {}
      LEFT JOIN companies co ON co.id=t.company_id AND co.deleted_at IS NULL AND {}
      LEFT JOIN contacts dc ON dc.id=d.contact_id AND dc.deleted_at IS NULL AND {}
      LEFT JOIN companies dco ON dco.id=d.company_id AND dco.deleted_at IS NULL AND {}
      WHERE t.id IN (SELECT value FROM json_each(@wanted))",p.row_sql(Record::Deal,"d"),p.row_sql(Record::Contact,"c"),p.row_sql(Record::Company,"co"),p.row_sql(Record::Contact,"dc"),p.row_sql(Record::Company,"dco")))?;
    detail.raw_bind_parameter(
        detail.parameter_index("@wanted")?.unwrap(),
        json!(wanted.into_iter().collect::<Vec<_>>()).to_string(),
    )?;
    let mut items = HashMap::new();
    let mut rows = detail.raw_query();
    while let Some(row) = rows.next()? {
        items.insert(row.get(0)?, p.present(Kind::Task, object(row)?)?);
    }
    let mut late = overdue.page(&items);
    late["buckets"] = buckets;
    let mut ordered = json!({"total":late["total"],"buckets":late["buckets"],"items":late["items"],"ids":overdue.ids().collect::<Vec<_>>()});
    for (row, (Reverse(t), _)) in ordered["items"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(overdue.rows)
    {
        row["age"] = json!(age(t));
    }
    let timeline = if s.kind == "day" {
        let rows = plan
            .ids()
            .map(|id| {
                let task = &items[&id];
                let mut item = json!({});
                for key in [
                    "id",
                    "title",
                    "task_type",
                    "due_at",
                    "all_day",
                    "duration_minutes",
                    "important",
                    "completed_at",
                    "deal_id",
                    "deal_name",
                ] {
                    item[key] = task[key].clone();
                }
                item["done"] = json!(!task["completed_at"].is_null());
                item
            })
            .collect::<Vec<_>>();
        json!({"kind":"hours","items":rows,"untimed":untimed})
    } else {
        json!({"kind":"days","days":days})
    };
    Ok(
        json!({"done":done.page(&items),"left":left,"yesterday":yesterday,"important":important.page(&items),"overdue":ordered,"today":today.page(&items),"next":next.page(&items),"timeline":timeline}),
    )
}

pub(super) fn compute(
    db: &Connection,
    p: &Policy<'_>,
    c: &Context,
    q: &Query,
    s: &Span,
) -> Result<Answer> {
    let owner = int(q.single("owner_id"))
        .filter(|&id| p.may_view_person(id))
        .unwrap_or(p.me());
    let Some(name) = c.users.get(&owner) else {
        return Ok(Err(error(400, "Сотрудник не найден")));
    };
    let mut r = parameters(db, p, c, s);
    r.bind("@owner", owner);
    let mut ids = IndexSet::new();
    let mut parts = c.drill.split('.');
    let what = if c.drill.is_empty() {
        ""
    } else if parts.next() == Some("day") {
        parts.nth(1).unwrap_or("?")
    } else {
        "?"
    };
    let label = match what {
        "overdue" => "сделки с просроченными задачами",
        "today" => "сделки с задачами на сегодня",
        "no_task" => "открытые сделки без задач",
        "changes" => "сделки, где за сутки что-то изменилось",
        "" if c.drill.is_empty() => "",
        _ => return Ok(Err(error(400, "Неизвестная цифра отчёта"))),
    };
    let t = if matches!(what, "" | "overdue" | "today") {
        tasks(&r, c, s, what, &mut ids)?
    } else {
        Value::Null
    };
    let no_task = if matches!(what, "" | "no_task") {
        list(&r,&format!("SELECT d.id,d.name,d.price,d.created_at,d.updated_at,s.name stage,dc.name contact_name
        FROM deals d JOIN stages s ON s.id=d.stage_id
        LEFT JOIN contacts dc ON dc.id=d.contact_id AND dc.deleted_at IS NULL AND {}
        WHERE d.owner_id=@owner AND {} AND {IDLE}{STALE} ORDER BY julianday(d.updated_at),d.id",
        p.row_sql(Record::Contact,"dc"),p.history_sql()),Kind::Deal,50,(what=="no_task").then_some(&mut ids))?
    } else {
        Value::Null
    };
    let from = if s.kind == "day" && !s.past() && s.start <= c.now {
        c.now - DAY
    } else {
        s.start
    };
    r.bind("@from", iso(from));
    r.bind("@to", iso(s.end.min(c.now + 1000)));
    r.bind("@service", json!(c.service).to_string());
    let mut changes = Value::Null;
    if matches!(what, "" | "changes") {
        let mut stmt=r.stmt(&format!("SELECT a.id,a.deal_id,a.event,a.created_at,d.name deal_name,u.name author FROM deals d
          JOIN stages s ON s.id=d.stage_id CROSS JOIN activity a ON a.deal_id=d.id
          LEFT JOIN users u ON u.id=a.user_id
          WHERE d.deleted_at IS NULL AND d.owner_id=@owner AND s.pipeline_id IN (SELECT value FROM json_each(@pipes)) AND {}
          AND (a.user_id IS NULL OR (a.user_id<>@owner AND a.user_id NOT IN (SELECT value FROM json_each(@service))))
          AND julianday(a.created_at)>=julianday(@from) AND julianday(a.created_at)<julianday(@to)
          ORDER BY julianday(a.created_at) DESC,a.id DESC",p.history_sql()))?;
        let mut cursor = stmt.raw_query();
        let mut total = 0;
        let mut rows = vec![];
        while let Some(row) = cursor.next()? {
            ids.insert(row.get(1)?);
            if total < 50 {
                rows.push(object(row)?)
            }
            total += 1;
        }
        changes = json!({"span":if from==s.start{"period"}else{"day"},"total":total,"deals":ids.len(),"items":p.present_all(Kind::Activity,rows)?});
    }
    let mut out = Payload::default();
    if !what.is_empty() {
        let title = format!("{} · {}", text(name), cards::tr(c.lang, label));
        out.extend_from_slice(&crm_core::json_bytes(json!({"key":c.drill,"title":title})));
        out.pop();
        out.extend_from_slice(b",\"deals\":");
        // json_each сохраняет порядок первого появления сделки в списке.
        let mut stmt=db.prepare("SELECT d.id,d.name,coalesce(d.price,0) price,d.created_at,s.name stage,coalesce(nullif(u.name,''),'—') owner
            FROM json_each(?) j CROSS JOIN deals d ON d.id=j.value JOIN stages s ON s.id=d.stage_id
            LEFT JOIN users u ON u.id=d.owner_id WHERE d.deleted_at IS NULL ORDER BY j.key")?;
        let rows = stmt
            .query_map(
                [json!(ids.into_iter().collect::<Vec<_>>()).to_string()],
                |r| Ok((0, lists::encode(&object(r)?))),
            )?
            .collect::<Result<_>>()?;
        out.list(rows);
        out.push(b'}');
        return Ok(Ok(out));
    }
    let requests=list(&r,&format!("SELECT i.id,i.title,i.contact_name,i.company_name,i.source,i.created_at,i.pipeline_id,p.name pipeline FROM inbox_leads i
      JOIN pipelines p ON p.id=i.pipeline_id WHERE i.status='pending' AND i.pipeline_id IN (SELECT value FROM json_each(@pipes)) AND {}
      ORDER BY julianday(i.created_at) DESC,i.id DESC",p.row_sql(Record::Lead,"i")),Kind::Lead,50,None)?;
    let mut hours = [0usize; 24];
    let mut first = None;
    let mut last = None;
    let mut actions = vec![];
    let mut total = 0;
    let mut count = 0;
    let single = s.kind == "day";
    let mut stmt=r.stmt(&format!("SELECT a.id,a.deal_id,a.event,a.created_at,d.name deal_name,cast(strftime('%H',a.created_at,'+3 hours') as integer)
      FROM activity a LEFT JOIN deals d ON d.id=a.deal_id AND d.deleted_at IS NULL AND {}
      WHERE a.user_id=@owner AND a.created_at>=@lo AND a.created_at<@hi AND {} ORDER BY a.created_at DESC,a.id DESC",p.row_sql(Record::Deal,"d"),pipes("a",c.bounds.all_pipelines)))?;
    let mut rows = stmt.raw_query();
    while let Some(row) = rows.next()? {
        count += 1;
        if !single {
            continue;
        }
        if let Some(h) = row.get::<_, Option<u8>>(5)? {
            hours[h as usize] += 1;
        }
        let at = row.get_ref(3)?.as_str().unwrap_or_default();
        first = Some(format!("{}Z", at.replace(' ', "T")));
        if last.is_none() {
            last = first.clone()
        }
        if p.history_sql() == "1" && row.get_ref(4)?.as_str().is_ok() {
            if total < 500 {
                actions.push(json!({"id":row.get::<_,i64>(0)?,"deal_id":row.get::<_,i64>(1)?,"event":row.get::<_,String>(2)?,"created_at":at,"deal_name":row.get::<_,String>(4)?}));
            }
            total += 1;
        }
    }
    let work = single.then(|| json!({"first":first,"last":last,"hours":hours}));
    out.extend_from_slice(&crm_core::json_bytes(json!({
        "owner":{"id":owner,"name":name},"day":day(s.today),"period":s.info(),
        "summary":{"done":t["done"]["total"],"left":t["left"],"actions":count,"yesterday":t["yesterday"]},
        "important":t["important"],"overdue":t["overdue"],"today":t["today"],"done":t["done"],"next":t["next"],"timeline":t["timeline"],
        "actions":{"total":total,"items":p.present_all(Kind::Activity,actions)?},"work":work,"no_task":no_task,"requests":requests,"changes":changes
    })));
    Ok(Ok(out))
}

pub(super) fn team(db: &Connection, p: &Policy<'_>, c: &Context, s: &Span) -> Result<Answer> {
    let mut r = parameters(db, p, c, s);
    let mut users = db
        .prepare("SELECT id FROM users WHERE disabled_at IS NULL ORDER BY name,id")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<Vec<i64>>>()?;
    users.retain(|&id| !c.service.contains(&id) && p.may_view_person(id));
    users.sort_by_key(|&id| id != p.me());
    r.bind("@users", json!(users).to_string());
    r.bind("@future", iso(s.start.max(c.now)));
    // У выполненных задач команда учитывает и удалённые связи, у открытых — только живые.
    let mut counts = HashMap::new();
    // Отдельные диапазоны по completed_at отсекают старые задачи до проверки
    // связей. LIMIT в подзапросе оставляет один разбор due_at на открытую задачу.
    let scope = p.row_sql(Record::Task, "t");
    let filter = pipes("t", c.bounds.all_pipelines);
    let mut stmt = r.stmt(&format!(
        "SELECT owner_id,
          sum(CASE WHEN due<julianday(@now) THEN 1 ELSE 0 END),
          sum(CASE WHEN due>=julianday(@future) AND due<julianday(@end) THEN 1 ELSE 0 END),
          sum(done) FROM (
            SELECT t.owner_id,julianday(t.due_at) due,0 done FROM tasks t INDEXED BY idx_tasks_owner_live
            WHERE t.owner_id IN (SELECT value FROM json_each(@users)) AND t.deleted_at IS NULL
              AND t.completed_at IS NULL AND t.due_at IS NOT NULL AND {scope} AND {filter} AND {LIVE}
            UNION ALL
            SELECT t.owner_id,NULL,1 FROM tasks t INDEXED BY idx_tasks_owner_live
            WHERE t.owner_id IN (SELECT value FROM json_each(@users)) AND t.deleted_at IS NULL
              AND t.completed_at>=@start AND t.completed_at<@end AND {scope} AND {filter}
            LIMIT -1
          ) GROUP BY owner_id"
    ))?;
    let mut rows = stmt.raw_query();
    while let Some(row) = rows.next()? {
        counts.insert(
            row.get::<_, i64>(0)?,
            (
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ),
        );
    }
    // Без исходящих воронок достаточно покрывающего индекса, updated_at не нужен.
    let stale = if c.outbound.is_empty() { "" } else { STALE };
    let mut idle = HashMap::new();
    let mut stmt=r.stmt(&format!("SELECT d.owner_id,count(*) FROM deals d INDEXED BY idx_deals_stage_live
        WHERE {IDLE}{stale} AND d.owner_id IN (SELECT value FROM json_each(@users)) AND {} GROUP BY d.owner_id",p.history_sql()))?;
    let mut rows = stmt.raw_query();
    while let Some(row) = rows.next()? {
        idle.insert(row.get::<_, i64>(0)?, row.get::<_, i64>(1)?);
    }
    let acts = pipes("a", c.bounds.all_pipelines);
    let mut last = r.stmt(&format!(
        "SELECT a.id,a.deal_id,a.event,a.created_at,d.name deal_name FROM activity a
        LEFT JOIN deals d ON d.id=a.deal_id AND d.deleted_at IS NULL AND {}
        WHERE a.user_id=@user AND {acts} ORDER BY a.created_at DESC LIMIT 1",
        p.row_sql(Record::Deal, "d")
    ))?;
    let hours = team_hours(&r, c.bounds.all_pipelines, &acts)?;
    let mut result = vec![];
    for id in users {
        last.raw_bind_parameter(last.parameter_index("@user")?.unwrap(), id)?;
        let by_hour = hours.get(&id).copied().unwrap_or_default();
        let mut item = Value::Null;
        let mut hidden = false;
        if let Some(row) = last.raw_query().next()? {
            item = object(row)?;
            if item["deal_name"].as_str().is_none_or(str::is_empty) {
                item["deal_id"] = Value::Null;
            }
            item = p.present(Kind::Activity, item)?;
            hidden = item.is_null();
        }
        let (overdue, today, done) = counts.get(&id).copied().unwrap_or_default();
        let mut manager = json!({"id":id,"name":c.owner(Some(id)),"last":item,"hours":by_hour,"actions":by_hour.iter().sum::<i64>(),"done":done,"today":today,"overdue":overdue,"no_task":idle.get(&id).copied().unwrap_or_default()});
        // Пустой список после маски даёт undefined в Node, отсутствие события — null.
        if hidden {
            manager.as_object_mut().unwrap().shift_remove("last");
        }
        result.push(manager);
    }
    let mut out = Payload::default();
    out.extend_from_slice(&crm_core::json_bytes(
        json!({"day":day(s.today),"period":s.info(),"rows":result}),
    ));
    Ok(Ok(out))
}

// При малом числе действий дешевле искать сделки по одной. Для большого
// диапазона читаем действия по номерам, а сделки — по покрывающему индексу.
// В историю входят и удалённые сделки, поэтому фильтра deleted_at здесь нет.
fn team_hours(r: &Read, all: bool, acts: &str) -> Result<HashMap<i64, [i64; 24]>> {
    let range =
        "user_id IN (SELECT value FROM json_each(@users)) AND created_at>=@lo AND created_at<@hi";
    let bulk = !all
        && r.stmt(&format!(
            "SELECT 1 FROM activity WHERE {range} LIMIT 1 OFFSET 99999"
        ))?
        .raw_query()
        .next()?
        .is_some();
    let filter = if bulk {
        format!("a.id IN (SELECT id FROM activity WHERE {range})
            AND a.deal_id IN (SELECT id FROM deals INDEXED BY idx_deals_stage
                WHERE stage_id IN (SELECT id FROM stages WHERE pipeline_id IN (SELECT value FROM json_each(@pipes))))")
    } else {
        format!("{range} AND {acts}")
    };
    let mut stmt = r.stmt(&format!(
        "SELECT a.user_id,CAST(strftime('%H',a.created_at,'+3 hours') AS INTEGER) h
        FROM activity a WHERE {filter}"
    ))?;
    let mut hours = HashMap::new();
    let mut rows = stmt.raw_query();
    while let Some(row) = rows.next()? {
        if let Some(h) = row.get::<_, Option<u8>>(1)? {
            hours.entry(row.get(0)?).or_insert([0; 24])[h as usize] += 1;
        }
    }
    Ok(hours)
}

#[cfg(test)]
mod previous;
