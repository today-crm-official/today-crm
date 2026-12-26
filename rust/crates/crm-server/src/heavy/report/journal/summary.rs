use super::*;

#[derive(Default)]
struct User {
    actions: usize,
    first: Option<(String, i64)>,
    last: Option<(String, i64)>,
    by_type: [usize; 14],
    hours: [usize; 24],
    // Время паузы и бездействия зависит от минут, а не от числа событий в каждой минуте.
    days: BTreeMap<i64, [u64; 24]>,
}
impl User {
    fn add(&mut self, kind: &str, raw: &str, t: i64) {
        self.actions += 1;
        if self
            .first
            .as_ref()
            .is_none_or(|(key, _)| raw < key.as_str())
        {
            self.first = Some((raw.into(), t));
        }
        if self.last.as_ref().is_none_or(|(key, _)| raw > key.as_str()) {
            self.last = Some((raw.into(), t));
        }
        if let Some(i) = TYPES.iter().position(|&(k, _)| k == kind) {
            self.by_type[i] += 1;
        }
        let local = t + MSK;
        let h = (local.rem_euclid(DAY) / 3600000) as usize;
        self.hours[h] += 1;
        self.days.entry(local.div_euclid(DAY)).or_default()[h] |=
            1 << (local.div_euclid(60000).rem_euclid(60));
    }
    fn busy(&self, t: i64) -> bool {
        let local = t + MSK;
        self.days.get(&local.div_euclid(DAY)).is_some_and(|hours| {
            hours[(local.rem_euclid(DAY) / 3600000) as usize]
                & (1 << (local.div_euclid(60000).rem_euclid(60)))
                != 0
        })
    }
    fn pauses(&self, settings: &Value, now: i64) -> (i64, Option<String>, Option<String>) {
        let minutes = |s: &Value, default| {
            s.as_str()
                .and_then(|v| v.split_once(':'))
                .and_then(|(h, m)| Some(h.parse::<i64>().ok()? * 60 + m.parse::<i64>().ok()?))
                .unwrap_or(default)
        };
        let start = minutes(&settings["work_start"], 600);
        let end = minutes(&settings["work_end"], 1140);
        let mut best = (0, None, None);
        for (&d, hours) in &self.days {
            let wd = (d + 4).rem_euclid(7);
            if !settings["work_days"]
                .as_array()
                .is_some_and(|v| v.contains(&json!(wd)))
            {
                continue;
            }
            let until = if (now + MSK).div_euclid(DAY) == d {
                end.min((now + MSK).rem_euclid(DAY) / 60000)
            } else {
                end
            };
            let mut last = start;
            let mut point = |m| {
                if m - last > best.0 {
                    best = (
                        m - last,
                        Some(iso(d * DAY)[..10].to_owned()),
                        Some(format!("{:02}:{:02}", last / 60, last % 60)),
                    );
                }
                last = m;
            };
            for (h, &mask) in hours.iter().enumerate() {
                let mut bits = mask;
                while bits != 0 {
                    let m = h as i64 * 60 + i64::from(bits.trailing_zeros());
                    if start < m && m < until {
                        point(m);
                    }
                    bits &= bits - 1;
                }
            }
            point(until);
        }
        best
    }
}

pub(super) fn compute(
    r: &Read,
    filters: &[String],
    q: &Query,
    from: &str,
    to: &str,
) -> Result<JsonResponse> {
    let settings = settings(r.db)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let mut users = HashMap::<i64, User>::new();
    let mut stmt=r.stmt(&format!("SELECT j.user_id,j.type,j.created_at FROM {} WHERE {} AND j.user_id IS NOT NULL AND j.type<>'system'",source(false),filters.join(" AND ")))?;
    let mut cursor = stmt.raw_query();
    while let Some(row) = cursor.next()? {
        let raw = row.get_ref(2)?.as_str().unwrap_or_default();
        let Some(t) = ts(raw) else {
            return Ok(error(500, "Ошибка сервера"));
        };
        users
            .entry(row.get(0)?)
            .or_default()
            .add(row.get_ref(1)?.as_str().unwrap(), raw, t);
    }
    let wanted = ids(q, "user_ids")
        .into_iter()
        .filter(|&id| r.policy.may_view_person(id))
        .collect::<Vec<_>>();
    let forced = !wanted.is_empty() || matches!(r.policy.people(), Some([_]));
    let presence = date(from).zip(date(to)).map(|(from, to)| {
        let key = |ms| iso(ms)[..16].replace('T', " ");
        (key(from), key(to + DAY - 1000))
    });
    let mut minutes = r
        .db
        .prepare("SELECT minute FROM user_presence WHERE user_id=? AND minute>=? AND minute<=?")?;
    let mut stmt =
        r.db.prepare("SELECT id,name FROM users ORDER BY name COLLATE NOCASE")?;
    let mut cursor = stmt.query([])?;
    let mut result = vec![];
    while let Some(row) = cursor.next()? {
        let id: i64 = row.get(0)?;
        if !r.policy.may_view_person(id) || (!wanted.is_empty() && !wanted.contains(&id)) {
            continue;
        }
        let user = users.remove(&id).unwrap_or_default();
        let mut seen = 0;
        let mut idle = 0;
        let mut hours = [0; 24];
        if let Some((lo, hi)) = &presence {
            let mut times = minutes.query(rusqlite::params![id, lo, hi])?;
            while let Some(time) = times.next()? {
                let Some(t) = ts(&format!("{}:00", time.get_ref(0)?.as_str().unwrap())) else {
                    return Ok(error(500, "Ошибка сервера"));
                };
                seen += 1;
                hours[((t + MSK).rem_euclid(DAY) / 3600000) as usize] += 1;
                if !(0..=4).any(|k| user.busy(t - k * 60000)) {
                    idle += 1;
                }
            }
        }
        if !forced && user.actions == 0 && seen == 0 {
            continue;
        }
        let (longest, day, at) = user.pauses(&settings, now);
        let mut by_type = json!({});
        for ((key, _), n) in TYPES.iter().zip(user.by_type) {
            by_type[*key] = json!(n);
        }
        let stamp = |v: Option<(String, i64)>| v.filter(|(_, t)| *t != 0).map(|(_, t)| iso(t));
        let active = user.days.values().flatten().filter(|&&m| m != 0).count();
        let mut summary = json!({
            "user_id":id,"name":row.get::<_,String>(1)?,"actions":user.actions,
            "first_at":stamp(user.first),"last_at":stamp(user.last),"days":user.days.len(),"active_hours":active,
            "longest_pause_min":longest,"longest_pause_day":day,"longest_pause_from":at,
            "by_type":by_type,"presence_min":seen,"idle_min":idle
        });
        if !from.is_empty() && from == to {
            summary["hours"] = json!(
                (0..24)
                    .map(|h| json!({"h":h,"actions":user.hours[h],"presence":hours[h]}))
                    .collect::<Vec<_>>()
            );
        }
        result.push(summary);
    }
    Ok(crm_core::ok(
        json!({"types":TYPES,"work":{"start":settings["work_start"],"end":settings["work_end"],"days":settings["work_days"]},"users":result}),
    ))
}

#[test]
fn pause_starts_with_the_working_day() {
    // 23.12.2026, среда. События — по Москве.
    let at = |h: i64, m: i64| ts("2026-12-23 00:00:00").unwrap() - MSK + (h * 60 + m) * 60000;
    let settings = json!({"work_start":"10:00","work_end":"19:00","work_days":[1,2,3,4,5]});
    let mut user = User::default();
    user.add("note", "2026-12-23 07:05:00", at(10, 5));
    // До начала дня паузы ещё нет, даже отрицательной.
    assert_eq!(user.pauses(&settings, at(9, 30)), (0, None, None));
    let day = Some("2026-12-23".to_owned());
    assert_eq!(
        user.pauses(&settings, at(12, 5)),
        (120, day.clone(), Some("10:05".into()))
    );
    // После конца дня пауза дальше не растёт.
    assert_eq!(
        user.pauses(&settings, at(23, 0)),
        (535, day, Some("10:05".into()))
    );
}
