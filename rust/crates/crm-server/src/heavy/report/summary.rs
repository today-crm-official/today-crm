use super::*;

pub(super) fn median(times: &mut [i64]) -> Option<f64> {
    if times.is_empty() {
        return None;
    }
    let n = times.len();
    let (left, x, _) = times.select_nth_unstable(n / 2);
    Some(if n % 2 == 1 {
        *x as f64
    } else {
        (*x + left.iter().max().unwrap()) as f64 / 2.
    })
}

#[derive(Default)]
pub(super) struct Reaction {
    pub leads: usize,
    times: Vec<i64>,
}
impl Reaction {
    pub fn add(&mut self, d: &Deal) {
        self.leads += 1;
        if let Some(t) = d.touch {
            self.times.push(t - d.created.unwrap_or_default());
        }
    }
    pub fn finish(mut self, days: bool) -> Value {
        let leads = self.leads;
        let touched = self.times.len();
        self.times.sort_unstable();
        let within = |ms| {
            if touched == 0 {
                None
            } else {
                pct(self.times.partition_point(|&v| v <= ms), leads)
            }
        };
        let labels = if days {
            [
                "до 1 дня",
                "1–3 дня",
                "3–7 дней",
                "7–14 дней",
                "больше 14 дней",
            ]
        } else {
            [
                "до 15 минут",
                "15–60 минут",
                "1–4 часа",
                "4–24 часа",
                "дольше суток",
            ]
        };
        let limits = if days {
            [DAY, 3 * DAY, 7 * DAY, 14 * DAY, i64::MAX]
        } else {
            [900000, 3600000, 14400000, DAY, i64::MAX]
        };
        let mut before = 0;
        let mut buckets = vec![];
        for (label, bound) in labels.into_iter().zip(limits) {
            let next = self.times.partition_point(|&v| v < bound);
            buckets.push(json!({"label":label,"count":next-before}));
            before = next;
        }
        buckets.push(json!({"label":"нет касания","count":leads-touched}));
        let minutes = (touched > 0).then(|| {
            js_round((self.times[touched / 2] + self.times[(touched - 1) / 2]) as f64 / 120000.)
        });
        json!({
            "leads": leads,
            "touched": touched,
            "not_touched": leads-touched,
            "median_min": minutes,
            "within_15m": within(900000),
            "within_1h": within(3600000),
            "within_1d": within(DAY),
            "buckets": buckets,
        })
    }
}
#[derive(Default)]
struct Summary {
    groups: [Reaction; 5],
    prev: usize,
    won_prev: usize,
    won: usize,
    lost: usize,
    wins: usize,
    prev_wins: usize,
    losses: usize,
    late: usize,
    late_sum: f64,
    late_priced: usize,
    open: usize,
    not_base: usize,
    abandoned: usize,
    waiting: usize,
    revenue: f64,
    priced: usize,
    first: usize,
    steps: usize,
    worked: usize,
    replied: usize,
    pinged: usize,
    pings: usize,
    cycles: Vec<i64>,
    replies: Vec<i64>,
}
impl Summary {
    fn add(&mut self, c: &Context, d: &Deal) {
        let current = c.current(d.created);
        if current {
            self.won += d.won as usize;
            self.lost += d.lost as usize;
            let k = if c.working(d.created.unwrap()) { 1 } else { 2 };
            self.groups[0].add(d);
            self.groups[k].add(d);
            if !d.outbound {
                self.groups[k + 2].add(d)
            }
            self.replies.extend_from_slice(&d.replies);
        } else if c.previous(d.created) {
            self.prev += 1;
            self.won_prev += d.won as usize;
        }
        let price = d.price.unwrap_or(0.);
        if d.won && c.current(d.closed) {
            self.wins += 1;
            if let Some(t) = d.closed
                && t != 0
            {
                self.cycles.push(t - d.created.unwrap_or_default())
            }
            if price > 0. {
                self.priced += 1;
                self.revenue += price;
            }
        }
        self.prev_wins += (d.won && c.previous(d.closed)) as usize;
        self.losses += (d.lost && c.current(d.closed)) as usize;
        if !d.won && !d.lost {
            self.open += 1;
            self.not_base += (!d.base) as usize;
            self.abandoned += d.abandoned as usize;
            self.waiting += (d.outbound && d.touch.is_none()) as usize;
            if d.late {
                self.late += 1;
                if price > 0. {
                    self.late_priced += 1;
                    self.late_sum += price;
                }
            }
        }
        self.first += c.current(d.touch) as usize;
        self.steps += d.step_in as usize;
        let worked = if c.all {
            d.acted
        } else {
            current && d.touch.is_some()
        };
        if worked {
            self.worked += 1;
            self.replied += (if c.all { d.replied_in } else { d.replied }) as usize;
            let n = if c.all { d.pings_in } else { d.pings };
            self.pinged += (n != 0) as usize;
            self.pings += n;
        }
    }
    fn finish(mut self, c: &Context) -> Value {
        let [all, working, off, iw, io] = self.groups;
        let leads = all.leads;
        let touched = all.times.len();
        let closed = self.wins + self.losses;
        let mut s = json!({
            "leads": leads,
            "leads_prev": self.prev,
            "leads_per_day": tenth(leads as f64/c.days as f64),
            "working_days": c.days,
            "reaction_all": all.finish(c.outbound()),
            "reaction_working": working.finish(false),
            "reaction_off": off.finish(false),
            "inbound_reaction_working": iw.finish(false),
            "inbound_reaction_off": io.finish(false),
            "won": self.won,
            "lost": self.lost,
            "open": leads-self.won-self.lost,
            "won_period": self.wins,
            "late": self.late,
            "late_sum": self.late_sum,
            "late_priced": self.late_priced,
            "late_stages": !c.late.is_empty(),
            "won_period_prev": self.prev_wins,
            "open_now": self.open,
            "won_pct": if c.all{pct(self.wins,closed)}else{pct(self.won,leads)},
            "lost_pct": if c.all{pct(self.losses,closed)}else{pct(self.lost,leads)},
            "closed_pct": if c.all{None}else{pct(self.won+self.lost,leads)},
            "won_prev_pct": pct(self.won_prev,self.prev),
            "cycle_days_median": median(&mut self.cycles).map(|v|tenth(v/DAY as f64)),
            "cycle_count": self.cycles.len(),
            "avg_check": (self.priced>0).then(||js_round(self.revenue/self.priced as f64)),
            "avg_check_count": self.priced,
            "revenue": self.revenue,
            "abandoned": self.abandoned,
            "abandoned_pct": pct(self.abandoned,self.not_base),
            "reply_median_min": median(&mut self.replies).map(|v|js_round(v/60000.)),
            "reply_count": self.replies.len(),
            "replied": self.replied,
            "replied_pct": pct(self.replied,self.worked),
            "followup_deals": self.pinged,
            "followup_pct": pct(self.pinged,self.worked),
            "followups": self.pings,
            "touched": touched,
            "first_touches": self.first,
            "steps_period": self.steps,
            "base_waiting": self.waiting,
        });
        if c.all {
            s["worked"] = json!(self.worked);
            s["lost_period"] = json!(self.losses);
            s["closed_period"] = json!(closed);
        }
        s
    }
}
#[derive(Default)]
pub(super) struct Totals {
    total: Summary,
    by_owner: HashMap<i64, Summary>,
    owners: IndexSet<i64>,
    others: IndexSet<i64>,
    months: BTreeMap<i64, (usize, usize)>,
}
impl Totals {
    pub fn record(&mut self, c: &Context, d: &Deal) {
        self.total.add(c, d);
        if c.current(d.created) {
            let key = (d.created.unwrap() + MSK).div_euclid(DAY);
            let x = self.months.entry(key).or_default();
            x.0 += 1;
            x.1 += d.won as usize;
        }
        if let Some(id) = d.owner {
            if c.current(d.created) {
                self.owners.insert(id);
            }
            if d.won && c.current(d.closed) || c.all && d.acted {
                self.others.insert(id);
            }
            self.by_owner.entry(id).or_default().add(c, d);
        }
    }
    pub fn finish(mut self, db: &Connection, c: &Context) -> Result<Value> {
        if c.tab == "control" {
            return Ok(json!({}));
        }
        let total = self.total.finish(c);
        self.owners.extend(self.others);
        let mut managers = vec![];
        for id in self.owners {
            let s = self.by_owner.remove(&id).unwrap();
            let leads = s.groups[0].leads as f64;
            let mut item = json!({"id":id,"name":c.owner(Some(id))});
            if let Value::Object(v) = s.finish(c) {
                item.as_object_mut().unwrap().extend(v);
            }
            item["leads_per_week"] = json!(tenth(leads / (c.days as f64 / 5.).max(1.)));
            item["leads_per_month"] = json!(tenth(leads / (c.days as f64 / 21.).max(1.)));
            managers.push(item);
        }
        managers.sort_by_key(|v| std::cmp::Reverse((v["worked"].as_u64(), v["leads"].as_u64())));
        let mut months = BTreeMap::<String, (usize, usize)>::new();
        for (day, (leads, won)) in self.months {
            let key = iso(day * DAY)[..7].to_string();
            let x = months.entry(key).or_default();
            x.0 += leads;
            x.1 += won;
        }
        let mut result = json!({"by_month":months.into_iter().map(|(month,(leads,won))|json!({"month":month,"leads":leads,"won":won})).collect::<Vec<_>>()});
        if c.wants("ceo") {
            result["ceo"] = cards::view(db, c, &total, &managers)?;
        }
        result["managers"] = Value::Array(managers);
        result["total"] = total;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_boundary_included_only_in_cumulative_percentage() {
        let group = Reaction {
            leads: 5,
            times: vec![0, 900000, 3600000, DAY],
        }
        .finish(false);
        assert_eq!(group["within_15m"], 40.);
        assert_eq!(group["within_1h"], 60.);
        assert_eq!(group["within_1d"], 80.);
        assert_eq!(group["buckets"][0]["count"], 1);
        assert_eq!(group["buckets"][5]["count"], 1);
        assert_eq!(median(&mut [8, 3, 7, 5]), Some(6.));
        assert_eq!(median(&mut []), None);
    }
}
