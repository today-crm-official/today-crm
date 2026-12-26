use super::*;
use icu_collator::Collator;
use icu_locale_core::locale;
use std::cmp::Reverse;
use summary::{Reaction, median};

#[derive(Default)]
struct Person {
    open: usize,
    no_task: usize,
    overdue: usize,
    abandoned: usize,
}
#[derive(Default)]
struct StageData {
    now: usize,
    reached: usize,
    ages: Vec<i64>,
    passed: Vec<i64>,
    stuck: Vec<(i64, Value)>,
}
#[derive(Default)]
struct Pipe {
    size: usize,
    moved: usize,
    groups: [Reaction; 3],
}
#[derive(Default)]
struct Reason {
    prev: usize,
    amount: f64,
    owners: IndexMap<String, usize>,
    rows: Rows,
}
#[derive(Default)]
pub(super) struct Sources(IndexMap<String, (usize, usize, usize, f64)>);
impl Sources {
    pub fn add(&mut self, d: &Deal) {
        let s = self.0.entry(d.source.clone()).or_default();
        s.0 += 1;
        s.1 += d.replied as usize;
        s.2 += d.won as usize;
        if d.won {
            s.3 += d.price.unwrap_or_default();
        }
    }
    pub fn finish(self) -> Vec<Value> {
        let ru = Collator::try_new(locale!("ru").into(), Default::default()).unwrap();
        let mut sources = self.0.into_iter().collect::<Vec<_>>();
        sources.sort_by(|(a, x), (b, y)| {
            (a == "—")
                .cmp(&(b == "—"))
                .then(y.0.cmp(&x.0))
                .then_with(|| ru.compare(a, b))
        });
        sources
            .into_iter()
            .enumerate()
            .map(|(i, (source, (leads, replied, won, revenue)))| {
                json!({
                    "i": i,
                    "source": source,
                    "leads": leads,
                    "replied": replied,
                    "won": won,
                    "won_pct": pct(won,leads),
                    "revenue": revenue,
                })
            })
            .collect()
    }
}

// Для сортировки достаточно ключа и байтов JSON. Дерево Value на каждую
// строку «Контроля» превысило бы весь бюджет процесса.

pub(super) fn encode(v: &Value) -> Box<[u8]> {
    crm_core::json_bytes(v).into_boxed_slice()
}
#[derive(Default)]
pub(super) struct Lists {
    people: IndexMap<i64, Person>,
    open: BTreeMap<i64, usize>,
    control: Rows,
    flags: Vec<(i64, i64, u8)>,
    abandoned: Rows,
    stages: HashMap<i64, StageData>,
    pipes: HashMap<i64, Pipe>,
    sources: Sources,
    first: i64,
    cohorts: Vec<[usize; 5]>,
    reasons: IndexMap<String, Reason>,
    lost: usize,
    prev: usize,
}
impl Lists {
    pub fn new(c: &Context) -> Self {
        let last = week(c.to.min(c.now) - 1);
        let mut first = week(c.from);
        if (last - first) / WEEK + 1 < 4 {
            first = last - 7 * WEEK;
        }
        first = first.max(last - 25 * WEEK);
        Self {
            first,
            cohorts: vec![[0; 5]; ((last - first) / WEEK + 1) as usize],
            ..Self::default()
        }
    }
    fn control(&mut self, c: &Context, d: &Deal) {
        let s = d.stage;
        *self.open.entry(s.id).or_default() += 1;
        if let Some(id) = d.owner {
            let x = self.people.entry(id).or_default();
            x.open += 1;
            x.no_task += d.no_task as usize;
            x.overdue += (d.overdue > 0) as usize;
            x.abandoned += d.abandoned as usize;
        }
        if !d.no_task && d.overdue == 0 {
            return;
        }
        let overdue = d.due.map(|t| (c.now - t) / DAY);
        let problem = if d.no_task {
            d.idle
        } else {
            overdue.unwrap_or_default()
        };
        self.flags.push((
            problem,
            s.id,
            u8::from(d.no_task) | (u8::from(d.overdue > 0) * 2),
        ));
        self.control.push((
            problem,
            encode(&json!({
                "id": d.id,
                "name": d.name,
                "owner_id": d.owner,
                "owner": c.owner(d.owner),
                "stage": s.name,
                "stage_id": s.id,
                "stage_order": s.order,
                "pipeline_id": s.pid,
                "idle_days": d.idle,
                "first_touch": d.touch.map(iso),
                "no_task": d.no_task,
                "overdue_count": d.overdue,
                "overdue_days": overdue,
                "overdue_due": d.due.map(iso),
                "overdue_type": d.task,
                "problem_days": problem,
            })),
        ));
    }
    pub fn record(&mut self, c: &Context, d: &Deal) {
        if c.wants("control") && !d.won && !d.lost {
            self.control(c, d)
        }
        if !c.wants("rop") {
            return;
        }
        let st = d.stage;
        let owner = c.owner(d.owner);
        let pipe = self.pipes.entry(st.pid).or_default();
        if c.all || c.current(d.created) {
            pipe.size += 1;
            self.stages.entry(st.id).or_default().now += 1;
            if c.all {
                let mut seen = Vec::new();
                for m in &d.moves {
                    if c.current(m.at)
                        && c.stages.contains_key(&m.stage)
                        && !seen.contains(&m.stage)
                    {
                        seen.push(m.stage);
                        self.stages.entry(m.stage).or_default().reached += 1;
                    }
                }
                pipe.moved += (!seen.is_empty()) as usize;
            } else {
                let last = d.last_order(c);
                for s in c
                    .stages
                    .values()
                    .filter(|s| s.pid == st.pid && s.kind != "lost" && s.order <= last)
                {
                    self.stages.entry(s.id).or_default().reached += 1;
                }
            }
        }
        d.spans(|id, enter, leave| {
            if !c.stages.get(&id).is_some_and(|s| s.kind == "active") {
                return;
            }
            let x = self.stages.entry(id).or_default();
            if let Some(t) = leave {
                if c.current(leave) {
                    x.passed.push(t - enter);
                }
            } else if st.id == id {
                x.ages.push(c.now - enter);
                let pos = x.stuck.partition_point(|(at, _)| *at <= enter);
                if pos < 5 {
                    x.stuck.insert(
                        pos,
                        (
                            enter,
                            json!({
                                "id": d.id,
                                "name": d.name,
                                "owner": owner,
                                "days": (c.now-enter).div_euclid(DAY),
                            }),
                        ),
                    );
                    x.stuck.truncate(5);
                }
            }
        });
        if c.current(d.created) {
            pipe.groups[0].add(d);
            pipe.groups[if c.working(d.created.unwrap()) { 1 } else { 2 }].add(d);
            self.sources.add(d);
        }
        if let Some(t) = d.touch
            && let Some(cohort) = self
                .cohorts
                .get_mut((t - self.first).div_euclid(WEEK) as usize)
        {
            for (n, hit) in cohort
                .iter_mut()
                .zip([true, d.replied, d.proposal, d.meeting, d.won])
            {
                *n += hit as usize;
            }
        }
        if d.abandoned {
            self.abandoned.push((
                d.idle,
                encode(&json!({
                    "id": d.id,
                    "name": d.name,
                    "owner": owner,
                    "stage": st.name,
                    "idle_days": d.idle,
                    "price": d.price,
                })),
            ));
        }
        if d.lost && (c.current(d.closed) || c.previous(d.closed)) {
            let name = match d.reason.trim_matches(space) {
                "" => "Без причины",
                name => name,
            };
            let x = self.reasons.entry(name.into()).or_default();
            if c.current(d.closed) {
                self.lost += 1;
                let price = d.price.unwrap_or_default();
                x.amount += price;
                *x.owners.entry(owner.into()).or_default() += 1;
                x.rows.push((
                    d.closed.unwrap(),
                    encode(&json!({
                        "id": d.id,
                        "name": d.name,
                        "owner": owner,
                        "price": price,
                        "lost_at": d.closed,
                    })),
                ));
            } else {
                self.prev += 1;
                x.prev += 1;
            }
        }
    }

    fn aggregates(&mut self, c: &Context, v: &mut Value) {
        let mut people = std::mem::take(&mut self.people)
            .into_iter()
            .collect::<Vec<_>>();
        people.sort_by_key(|(_, p)| Reverse((p.no_task + p.overdue + p.abandoned, p.open)));
        v["control_people"] = Value::Array(
            people
                .into_iter()
                .map(|(id, p)| {
                    json!({
                        "id": id,
                        "name": c.owner(Some(id)),
                        "overdue": p.overdue,
                        "no_task": p.no_task,
                        "abandoned": p.abandoned,
                        "open": p.open,
                    })
                })
                .collect(),
        );
        v["control_open"] = json!(self.open);
        if !c.wants("rop") {
            return;
        }
        let mut funnel = vec![];
        let mut reactions = vec![];
        let mut groups = HashMap::new();
        for &pid in &c.bounds.pipeline_ids {
            let pipe = self.pipes.entry(pid).or_default();
            if let Some(group) = groups.get(&pid) {
                reactions.push(Value::clone(group));
            } else if c.pipes.contains_key(&pid) && pipe.groups[0].leads > 0 {
                let [all, working, off] = std::mem::take(&mut pipe.groups);
                let out = c.outbound.contains(&pid);
                let group = json!({
                    "pipeline_id": pid,
                    "name": c.pipes[&pid],
                    "outbound": out,
                    "all": all.finish(out),
                    "working": working.finish(false),
                    "off": off.finish(false),
                });
                groups.insert(pid, group.clone());
                reactions.push(group);
            }
            let mut prev = 0;
            let mut lost = None;
            for s in c.stages.values().filter(|s| s.pid == pid) {
                if !c.all && s.kind == "lost" {
                    lost.get_or_insert(s);
                    continue;
                }
                let x = self.stages.entry(s.id).or_default();
                funnel.push(json!({
                    "pipeline_id": pid,
                    "stage_id": s.id,
                    "name": s.name,
                    "color": s.color,
                    "kind": s.kind,
                    "role": (!s.role.is_empty()).then_some(&s.role),
                    "reached": x.reached,
                    "reached_pct": pct(x.reached, if c.all { pipe.moved } else { pipe.size }),
                    "conversion": if c.all { None } else { pct(x.reached, prev) },
                    "now": x.now,
                    "now_pct": pct(x.now, pipe.size),
                }));
                prev = x.reached;
            }
            if let Some(s) = lost {
                let n = self.stages.entry(s.id).or_default().now;
                funnel.push(json!({
                    "pipeline_id": pid,
                    "stage_id": s.id,
                    "name": s.name,
                    "color": s.color,
                    "kind": "lost",
                    "reached": n,
                    "reached_pct": pct(n,pipe.size),
                    "conversion": null,
                    "now": n,
                    "now_pct": pct(n,pipe.size),
                }));
            }
        }
        let mut times = vec![];
        for s in c.stages.values().filter(|s| s.kind == "active") {
            let mut x = self.stages.remove(&s.id).unwrap_or_default();
            let days = |ms: f64| tenth(ms / DAY as f64);
            times.push(json!({
                "id": s.id,
                "name": s.name,
                "pipeline_id": s.pid,
                "median_days": median(&mut x.passed).map(days),
                "passed": x.passed.len(),
                "now": x.ages.len(),
                "now_median_days": median(&mut x.ages).map(days),
                "stuck": x.stuck.into_iter().map(|(_,v)|v).collect::<Vec<_>>(),
            }));
        }
        v["stage_times"] = Value::Array(times);
        v["funnel"] = Value::Array(funnel);
        v["sources"] = Value::Array(std::mem::take(&mut self.sources).finish());
        v["reaction_by_pipeline"] = Value::Array(reactions);
        v["cohort_weeks"] = Value::Array(
            self.cohorts
                .iter()
                .enumerate()
                .map(|(i, [touched, replied, proposal, meeting, won])| {
                    json!({
                        "week": &iso(self.first+MSK+i as i64*WEEK)[..10],
                        "touched": touched,
                        "replied": replied,
                        "proposal": proposal,
                        "meeting": meeting,
                        "won": won,
                    })
                })
                .collect(),
        );
    }

    pub fn finish(
        mut self,
        c: &Context,
        mut v: Value,
        snapshot: &mut Option<super::super::screen::Builder>,
    ) -> Payload {
        self.aggregates(c, &mut v);
        let keys: &[&str] = match c.tab {
            "ceo" => &[
                "period",
                "settings",
                "pipeline_names",
                "scope",
                "outbound",
                "ceo",
                "by_month",
            ],
            "rop" => &[
                "period",
                "settings",
                "pipeline_names",
                "scope",
                "outbound",
                "total",
                "managers",
                "funnel",
                "by_month",
                "reaction_by_pipeline",
                "lost_reasons",
                "abandoned",
                "sources",
                "stage_times",
                "cohort_weeks",
            ],
            "control" => &[
                "period",
                "settings",
                "pipeline_names",
                "scope",
                "outbound",
                "control",
                "control_people",
                "control_open",
            ],
            _ => &[
                "lost_reasons",
                "reaction_by_pipeline",
                "control",
                "period",
                "settings",
                "roles",
                "total",
                "by_month",
                "funnel",
                "scope",
                "managers",
                "abandoned",
                "sources",
                "stage_times",
                "pipeline_names",
                "cohort_weeks",
                "control_people",
                "control_open",
                "outbound",
                "ceo",
            ],
        };
        let mut out = Payload::default();
        out.push(b'{');
        for (i, &key) in keys.iter().enumerate() {
            if i > 0 {
                out.push(b',')
            }
            out.extend_from_slice(format!("\"{key}\":").as_bytes());
            match key {
                "control" | "abandoned" => {
                    let mut rows = std::mem::take(if key == "control" {
                        &mut self.control
                    } else {
                        &mut self.abandoned
                    });
                    rows.sort_by_key(|r| Reverse(r.0));
                    if let Some(screen) = snapshot {
                        if key == "control" {
                            self.flags.sort_by_key(|r| Reverse(r.0));
                        } else {
                            v["abandoned_total"] = json!(rows.len());
                        }
                        screen.pack(
                            key,
                            &mut rows,
                            if key == "control" { &self.flags } else { &[] },
                        );
                    }
                    out.list(rows);
                }
                "lost_reasons" => self.write_reasons(&mut out, snapshot),
                _ => out.extend_from_slice(&encode(&v[key])),
            }
        }
        if let Some(screen) = snapshot {
            out.extend_from_slice(format!(",\"rows_token\":\"{}\"", screen.token()).as_bytes());
            if c.wants("rop") {
                out.extend_from_slice(
                    format!(",\"abandoned_total\":{}", v["abandoned_total"]).as_bytes(),
                );
            }
            if c.wants("control") {
                let mut facets = json!({});
                for (mode, mask) in [("no_task", 1), ("overdue", 2), ("both", 3)] {
                    let mut counts = IndexMap::<i64, usize>::new();
                    for &(_, id, flags) in &self.flags {
                        if flags & mask != 0 {
                            *counts.entry(id).or_default() += 1;
                        }
                    }
                    let total = counts.values().sum::<usize>();
                    let mut stages = counts
                        .into_iter()
                        .map(|(id, count)| {
                            let s = &c.stages[&id];
                            json!({"id":id,"name":s.name,"order":s.order,"count":count})
                        })
                        .collect::<Vec<_>>();
                    stages.sort_by_key(|s| s["order"].as_i64());
                    facets[mode] = json!({"total":total,"stages":stages});
                }
                out.extend_from_slice(b",\"control_facets\":");
                out.extend_from_slice(&encode(&facets));
            }
        }
        out.push(b'}');
        out
    }
    fn write_reasons(
        &mut self,
        out: &mut Payload,
        snapshot: &mut Option<super::super::screen::Builder>,
    ) {
        let ru = Collator::try_new(locale!("ru").into(), Default::default()).unwrap();
        let mut reasons = std::mem::take(&mut self.reasons)
            .into_iter()
            .collect::<Vec<_>>();
        reasons.sort_by(|(a, x), (b, y)| {
            (a == "Без причины")
                .cmp(&(b == "Без причины"))
                .then(y.rows.len().cmp(&x.rows.len()))
                .then(y.prev.cmp(&x.prev))
                .then_with(|| ru.compare(a, b))
        });
        out.extend_from_slice(
            format!(
                "{{\"total\":{},\"prev_total\":{},\"items\":[",
                self.lost, self.prev
            )
            .as_bytes(),
        );
        for (i, (reason, mut x)) in reasons.into_iter().enumerate() {
            if i != 0 {
                out.push(b',')
            }
            let count = x.rows.len();
            let mut owners = x.owners.into_iter().collect::<Vec<_>>();
            owners.sort_by_key(|(name, n)| (Reverse(*n), name.parse::<u32>().unwrap_or(u32::MAX)));
            let owners = owners
                .into_iter()
                .map(|(name, count)| json!({"name":name,"count":count}))
                .collect::<Vec<_>>();
            out.extend_from_slice(&encode(&json!({
                "reason": reason,
                "count": count,
                "amount": x.amount,
                "prev": x.prev,
                "owners": owners,
            })));
            out.pop();
            out.extend_from_slice(b",\"deals\":");
            x.rows.sort_by_key(|r| Reverse(r.0));
            if let Some(screen) = snapshot {
                screen.pack(&format!("reason:{reason}"), &mut x.rows, &[]);
            }
            out.list(x.rows);
            out.extend_from_slice(b",\"share\":");
            out.extend_from_slice(&encode(&json!(pct(count, self.lost))));
            if snapshot.is_some() {
                out.extend_from_slice(format!(",\"deals_total\":{count}").as_bytes());
            }
            out.push(b'}');
        }
        out.extend_from_slice(b"]}");
    }
}
