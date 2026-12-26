//! Время сделок на этапах воронки: GET /api/v4/today/stage_times. Считает процесс тяжёлых
//! запросов: история всех сделок воронки читается подряд.
use super::{
    stages::{History, work_hours},
    *,
};
use std::collections::HashMap;

struct Stage {
    pipeline: i64,
    kind: String,
    order: f64,
}

#[derive(Default)]
struct Bucket {
    now: i64,
    entered: i64,
    closed: Vec<i64>,
    business: Vec<i64>,
    // Дальше по воронке, назад, «успешно», «не реализовано», в другую воронку.
    exits: [i64; 5],
    // Секунды на этапе, место сделки в выборке, вход и рабочие секунды.
    open: Vec<(i64, usize, Option<i64>, Option<i64>)>,
}

const EXITS: [&str; 5] = ["forward", "back", "won", "lost", "other_pipeline"];

fn exit(stages: &HashMap<i64, Stage>, from: i64, to: i64) -> usize {
    let (Some(a), Some(b)) = (stages.get(&from), stages.get(&to)) else {
        return 4;
    };
    match b.kind.as_str() {
        _ if a.pipeline != b.pipeline => 4,
        "won" => 2,
        "lost" => 3,
        _ if b.order > a.order || (b.order == a.order && to > from) => 0,
        _ => 1,
    }
}

// Math.round половину округляет вверх.
fn round(n: f64) -> i64 {
    (n + 0.5).floor() as i64
}
fn median(list: &mut [i64]) -> Option<i64> {
    list.sort_unstable();
    let m = list.len() / 2;
    match list.len() {
        0 => None,
        n if n % 2 == 1 => Some(list[m]),
        _ => Some(round((list[m - 1] + list[m]) as f64 / 2.)),
    }
}
fn average(list: &[i64]) -> Option<i64> {
    (!list.is_empty()).then(|| round(list.iter().sum::<i64>() as f64 / list.len() as f64))
}
fn share(n: i64, total: usize) -> Option<f64> {
    (total > 0).then(|| round(n as f64 / total as f64 * 1000.) as f64 / 10.)
}

impl Context<'_> {
    pub(super) fn stage_times(&self, r: &Input) -> Result<JsonResponse> {
        let q = &r.args;
        let missing = || Ok(error(404, "Воронка не найдена"));
        let Some(pipeline) = q["pipeline_id"].positive() else {
            return missing();
        };
        let own = self.rows(
            "SELECT id,name,kind FROM stages WHERE pipeline_id=@id ORDER BY sort_order,id",
            &[("@id", &pipeline)],
        )?;
        if own.is_empty() || !self.p.visible(Record::Pipeline, pipeline, Trash::Live)? {
            return missing();
        }
        // Граница не числом (NaN в Node) не пускает в период ни один отрезок.
        let bound = |name: &str| match &q[name] {
            Arg::None => None,
            value => Some(value.number().unwrap_or(f64::NAN)),
        };
        let (from, to) = (bound("from"), bound("to"));
        let within = |at: Option<i64>| {
            let at = at.unwrap_or_default() as f64;
            from.is_none_or(|n| at >= n) && to.is_none_or(|n| at <= n)
        };
        let owners = q["responsible_user_id"]
            .or(&q["filter"]["responsible_user_id"])
            .ids();
        let mut params: Params = vec![("@id".into(), pipeline.into())];
        let mut filter = self.p.row_sql(Record::Deal, "d");
        if !owners.is_empty() {
            filter.push_str(" AND d.owner_id IN (SELECT value FROM json_each(@owners))");
            params.push(("@owners".into(), json!(owners).to_string().into()));
        }
        // Столбцы те же, что в Node: от них зависит план, а от плана — порядок равных сделок.
        let deals = {
            let mut stmt = self.prepare(
                &format!(
                    "SELECT d.id,d.stage_id,d.name,d.owner_id FROM deals d JOIN stages s ON s.id=d.stage_id
                    WHERE d.deleted_at IS NULL AND s.pipeline_id=@id AND {filter}"
                ),
                &params,
                &[],
            )?;
            stmt.raw_query()
                .mapped(|r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
                .collect::<Result<Vec<_>>>()?
        };
        let stages = {
            let mut stmt = self
                .db
                .prepare("SELECT id,pipeline_id,kind,sort_order FROM stages")?;
            stmt.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    Stage {
                        pipeline: r.get(1)?,
                        kind: r.get(2)?,
                        order: r.get(3)?,
                    },
                ))
            })?
            .collect::<Result<HashMap<i64, _>>>()?
        };
        let mut buckets = own
            .iter()
            .map(|s| (num(&s["id"]), Bucket::default()))
            .collect::<HashMap<_, _>>();
        for (_, stage) in &deals {
            if let Some(bucket) = buckets.get_mut(stage) {
                bucket.now += 1;
            }
        }
        let place = deals
            .iter()
            .enumerate()
            .map(|(i, (id, _))| (*id, i))
            .collect::<HashMap<_, _>>();
        let hours = work_hours(self.db)?;
        let history = History::new(&hours);
        let ids = json!(deals.iter().map(|d| d.0).collect::<Vec<_>>()).to_string();
        History::each(self, &ids, |steps| {
            for (i, step) in steps.iter().enumerate() {
                let span = history.span(steps, i);
                let Some(bucket) = buckets.get_mut(&step.stage) else {
                    continue;
                };
                if within(step.at) {
                    bucket.entered += 1;
                }
                if span.left.is_some() && within(span.left) {
                    bucket.closed.push(span.seconds.unwrap_or_default());
                    bucket.business.push(span.business.unwrap_or_default());
                    let next = span.next.unwrap_or_default();
                    bucket.exits[exit(&stages, step.stage, next)] += 1;
                }
            }
            let (Some(last), Some(&i)) = (steps.last(), place.get(&steps[0].deal)) else {
                return;
            };
            if let Some(bucket) = buckets.get_mut(&deals[i].1) {
                let span = history.span(steps, steps.len() - 1);
                bucket
                    .open
                    .push((span.seconds.unwrap_or_default(), i, last.at, span.business));
            }
        })?;
        // Названия нужны только пяти самым долгим сделкам каждого этапа.
        let mut longest = vec![];
        for bucket in buckets.values_mut() {
            bucket.open.sort_unstable_by_key(|&(n, i, ..)| (-n, i));
            bucket.open.truncate(5);
            longest.extend(bucket.open.iter().map(|&(_, i, ..)| deals[i].0));
        }
        let cards = self
            .rows(
                "SELECT id,name,owner_id FROM deals WHERE id IN (SELECT value FROM json_each(@ids))",
                &[("@ids", &json!(longest).to_string())],
            )?
            .into_iter()
            .map(|d| (num(&d["id"]), d))
            .collect::<HashMap<_, _>>();
        let stages = own
            .iter()
            .map(|s| {
                let b = buckets.remove(&num(&s["id"])).unwrap_or_default();
                let (mut closed, mut business) = (b.closed, b.business);
                let passed = closed.len();
                let open = b
                    .open
                    .iter()
                    .map(|(seconds, i, entered, business)| {
                        let deal = cards.get(&deals[*i].0).unwrap_or(&Value::Null);
                        json!({"lead_id":deals[*i].0,"name":deal["name"],"responsible_user_id":deal["owner_id"],
                            "seconds":seconds,"business_seconds":business,"entered_at":entered})
                    })
                    .collect::<Vec<_>>();
                let exits = EXITS.iter().map(|k| k.to_string()).zip(b.exits.map(Value::from));
                json!({
                    "status_id":s["id"],"name":s["name"],"kind":s["kind"],"leads_now":b.now,
                    "entered_in_period":b.entered,"median_seconds":median(&mut closed),"avg_seconds":average(&closed),
                    "median_business_seconds":median(&mut business),"avg_business_seconds":average(&business),
                    "passed_through":passed,"exits":Value::Object(exits.collect()),
                    "forward_pct":share(b.exits[0]+b.exits[2],passed),"lost_pct":share(b.exits[3],passed),
                    "longest_now":open
                })
            })
            .collect::<Vec<_>>();
        Ok(ok(json!({
            "pipeline_id":pipeline,"generated_at":history.now,"from":from,"to":to,
            "responsible_user_id":(!owners.is_empty()).then_some(owners),"work_hours":hours,
            "_embedded":{"stages":stages}
        })))
    }
}
