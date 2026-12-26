//! Время сделки на этапах: отрезки из `deal_stage_history`, календарное время и рабочие
//! часы из «Настройки отчётов». Общие для with=stage_times и /api/v4/today/stage_times.
use super::*;
use indexmap::IndexMap;
use rusqlite::OptionalExtension;
use std::collections::HashMap;

/// Настройки, по которым считается рабочее время, в виде полей ответа.
pub fn work_hours(db: &Connection) -> Result<Value> {
    let saved: Option<String> = db
        .query_row(
            "SELECT value FROM app_settings WHERE key='report_settings'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let saved: Value = serde_json::from_str(saved.as_deref().unwrap_or("")).unwrap_or_default();
    let mut hours = json!({"work_days":[1,2,3,4,5],"work_start":"10:00","work_end":"19:00"});
    for key in ["work_days", "work_start", "work_end"] {
        if let Some(value) = saved.get(key) {
            hours[key] = value.clone();
        }
    }
    Ok(hours)
}

/// Рабочие дни и часы по Москве. Праздников в CRM нет.
pub struct Clock {
    work: [bool; 7],
    start: i64,
    end: i64,
}

impl Clock {
    pub fn new(hours: &Value) -> Self {
        let seconds = |name: &str| {
            let mut parts = text(&hours[name]).split(':');
            let mut next = || {
                parts
                    .next()
                    .and_then(|v| v.parse::<i64>().ok())
                    .unwrap_or_default()
                    .clamp(0, 59)
            };
            next() * 3600 + next() * 60
        };
        let days = hours["work_days"].as_array();
        Self {
            work: std::array::from_fn(|i| {
                days.is_some_and(|days| days.iter().any(|d| d.as_f64() == Some(i as f64)))
            }),
            start: seconds("work_start"),
            end: seconds("work_end"),
        }
    }

    /// Рабочие секунды между двумя моментами.
    pub fn seconds(&self, from: i64, to: i64) -> i64 {
        const DAY: i64 = 86400;
        const MSK: i64 = 10800;
        let mut day = (from + MSK).div_euclid(DAY);
        let mut sum = 0;
        // Unix-эпоха начинается в четверг. Полные недели не зависят
        // от дня входа, даже если сотрудник работает в выходные.
        let weeks = ((to + MSK).div_euclid(DAY) - day - 1).max(0) / 7;
        let mut finish = to;
        if weeks > 0 {
            sum = weeks
                * (self.end - self.start).max(0)
                * self.work.iter().filter(|&&d| d).count() as i64;
            finish -= weeks * 7 * DAY;
        }
        while day * DAY - MSK < finish {
            let at = day * DAY - MSK;
            if self.work[(day + 4).rem_euclid(7) as usize] {
                sum += (finish.min(at + self.end) - from.max(at + self.start)).max(0);
            }
            day += 1;
        }
        sum
    }
}

/// Вход сделки на этап, как он записан в истории.
pub(super) struct Step {
    pub deal: i64,
    pub pipeline: Value,
    pub stage: i64,
    pub name: Value,
    pub at: Option<i64>,
}

/// Отрезок на этапе. У последнего нет выхода, он считается до «сейчас».
pub(super) struct Span {
    pub left: Option<i64>,
    pub seconds: Option<i64>,
    pub business: Option<i64>,
    pub next: Option<i64>,
}

pub(super) struct History {
    pub clock: Clock,
    pub now: i64,
}

impl History {
    pub(super) fn new(hours: &Value) -> Self {
        Self {
            clock: Clock::new(hours),
            now: crate::comms::now_ms().div_euclid(1000),
        }
    }

    /// Шаги сделок по порядку. Отдаём по одной сделке: история всей воронки занимала бы
    /// сотни мегабайт.
    pub(super) fn each(ctx: &Context<'_>, ids: &str, mut deal: impl FnMut(&[Step])) -> Result<()> {
        let sql = "SELECT deal_id,to_pipeline_id,to_stage_id,to_stage_name,created_at
            FROM deal_stage_history WHERE deal_id IN (SELECT value FROM json_each(@ids))
            ORDER BY deal_id,id";
        let mut stmt = ctx.prepare(sql, &vec![], &[("@ids", &ids)])?;
        let mut rows = stmt.raw_query();
        let mut steps: Vec<Step> = vec![];
        while let Some(row) = rows.next()? {
            let id = row.get(0)?;
            if steps.first().is_some_and(|s| s.deal != id) {
                deal(&steps);
                steps.clear();
            }
            steps.push(Step {
                deal: id,
                pipeline: crate::response::cell(row.get_ref(1)?),
                stage: row.get::<_, Option<i64>>(2)?.unwrap_or_default(),
                name: crate::response::cell(row.get_ref(3)?),
                at: unix(ctx.db, &crate::response::cell(row.get_ref(4)?)),
            });
        }
        if !steps.is_empty() {
            deal(&steps);
        }
        Ok(())
    }

    pub(super) fn span(&self, steps: &[Step], i: usize) -> Span {
        let next = steps.get(i + 1);
        let left = next.and_then(|s| s.at);
        let end = left.unwrap_or(self.now);
        Span {
            left,
            seconds: steps[i].at.map(|at| (end - at).max(0)),
            business: steps[i].at.map(|at| self.clock.seconds(at, end)),
            next: next.map(|s| s.stage),
        }
    }

    /// Поля stage_times и stage_path карточки сделки.
    pub(super) fn embedded(&self, steps: &[Step]) -> (Value, Value) {
        let mut path = vec![];
        let mut totals = IndexMap::<i64, Value>::new();
        for (i, step) in steps.iter().enumerate() {
            let span = self.span(steps, i);
            let (status, pipeline, name) = (step.stage, &step.pipeline, &step.name);
            path.push(json!({"status_id":status,"pipeline_id":pipeline,"name":name,"entered_at":step.at,
                "left_at":span.left,"seconds":span.seconds,"business_seconds":span.business,"next_status_id":span.next}));
            let t = totals.entry(status).or_insert_with(|| {
                json!({"status_id":status,"pipeline_id":pipeline,
                "name":name,"seconds":0,"business_seconds":0,"visits":0,"first_entered_at":step.at})
            });
            for (key, n) in [
                ("seconds", span.seconds),
                ("business_seconds", span.business),
                ("visits", Some(1)),
            ] {
                t[key] = (num(&t[key]) + n.unwrap_or_default()).into();
            }
        }
        (totals.into_values().collect(), path.into())
    }
}

/// stage_times и stage_path по номерам сделок страницы.
pub(super) fn load(ctx: &Context<'_>, ids: &str) -> Result<HashMap<i64, (Value, Value)>> {
    let history = History::new(&work_hours(ctx.db)?);
    let mut out = HashMap::new();
    History::each(ctx, ids, |steps| {
        out.insert(steps[0].deal, history.embedded(steps));
    })?;
    Ok(out)
}

#[test]
fn working_time_like_node() {
    for (args, expected) in crate::node_answers::of("workingMs") {
        let ms = |i: usize| args[i].as_i64().unwrap();
        // Секунды: Node считал в миллисекундах, входы — целые секунды или пустой отрезок.
        let actual = Clock::new(&args[2]).seconds(ms(0) / 1000, ms(1) / 1000) * 1000;
        assert_eq!(actual, expected.as_i64().unwrap(), "{args:?}");
    }
}
