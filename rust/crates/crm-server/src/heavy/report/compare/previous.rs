// Эталон из b5cf26d6. Сохраняем старый расчёт для побайтной сверки.
use super::super::regression::{bytes, context, fixture};
use super::*;
use crm_core::auth::Principal;

pub(super) fn compute(
    db: &Connection,
    p: &Policy<'_>,
    c: Context<'_>,
    q: &Query,
) -> Result<Answer> {
    let mut metrics: Vec<Value> = serde_json::from_str(METRICS).unwrap();
    let mut parts = c.drill.split('.');
    let kind = parts.next();
    let who = parts.next().unwrap_or_default();
    if let Some(id) = int(who)
        && !p.may_view_person(id)
    {
        return Ok(Err(error(404, "Сотрудник не найден")));
    }
    let cell = number(who).unwrap_or_default();
    let key = parts.next().unwrap_or_default();
    let title = metrics
        .iter()
        .find(|m| m["key"] == key)
        .and_then(|m| m["title"].as_str());
    if !c.drill.is_empty() && (kind != Some("c") || title.is_none() || cell == 0. || cell.is_nan())
    {
        return Ok(Err(error(400, "Неизвестная цифра отчёта")));
    }
    let period = |t| {
        if c.current(t) {
            Some(0)
        } else if c.previous(t) {
            Some(1)
        } else {
            None
        }
    };
    let mut totals: HashMap<i64, [Period; 2]> = HashMap::new();
    let mut selected = vec![];
    deals::each(db, &c, |d| {
        let mut matched = false;
        let mut order = None;
        let mut mark = |user: i64, k: &str, event: Option<&Event>| {
            if user as f64 == cell && k == key {
                matched = true;
                if let Some(o) = event.and_then(|e| e.order.as_ref())
                    && order.as_ref().is_none_or(|old| o < old)
                {
                    order = Some(o.clone());
                }
            }
        };
        for e in &d.events {
            if e.key == "overdue" {
                totals.entry(e.user).or_default()[0].add(e.key);
                mark(e.user, e.key, None);
                continue;
            }
            let Some(i) = period(Some(e.at)) else {
                continue;
            };
            let s = &mut totals.entry(e.user).or_default()[i];
            s.exists = true;
            s.add(e.key);
            if i == 0 {
                mark(e.user, e.key, Some(e))
            }
            if let Some(timely) = e.timely {
                s.due += 1;
                s.timely += usize::from(timely);
                if i == 0 {
                    mark(e.user, "on_time_pct", None)
                }
            }
        }
        if let Some(id) = d.owner {
            let stats = totals.entry(id).or_default();
            for s in &mut *stats {
                s.exists = true;
            }
            if let Some(i) = period(d.touch) {
                let s = &mut stats[i];
                s.add("first_touches");
                if i == 0 {
                    mark(id, "first_touches", None)
                }
                for (j, hit) in [d.replied, d.proposal, d.meeting, d.won]
                    .into_iter()
                    .enumerate()
                {
                    if hit {
                        s.converted[j] += 1;
                        if i == 0 {
                            mark(id, RATES[j], None)
                        }
                    }
                }
            }
            for (step, at) in STEPS.into_iter().zip(d.reached) {
                if let Some(i) = period(at) {
                    stats[i].add(step);
                    if i == 0 {
                        mark(id, step, None)
                    }
                }
            }
            if d.won
                && let Some(i) = period(d.closed)
            {
                let s = &mut stats[i];
                s.add("won");
                if i == 0 {
                    mark(id, "won", None)
                }
                if let Some(price) = d.price.filter(|&v| v > 0.) {
                    s.revenue += price;
                    s.checks += 1;
                    if i == 0 {
                        mark(id, "revenue", None);
                        mark(id, "avg_check", None)
                    }
                }
            }
            if let (Some(i), Some(t), Some(start)) = (period(d.created), d.touch, d.created)
                && (d.outbound || c.working(start))
            {
                stats[i].reaction.push(t - start);
                if i == 0 {
                    mark(id, "reaction_min", None)
                }
            }
            if !d.won && !d.lost {
                for (k, hit) in [
                    ("open", true),
                    ("no_task", d.no_task),
                    ("abandoned", d.abandoned),
                ] {
                    if hit {
                        stats[0].add(k);
                        mark(id, k, None)
                    }
                }
            }
        }
        if matched {
            selected.push((
                d.id,
                d.date.to_owned(),
                order,
                lists::encode(&json!({
                    "id":d.id,"name":d.name,"owner":c.owner(d.owner),"stage":text(&d.stage.name),
                    "price":d.price.unwrap_or_default(),"created_at":d.date
                })),
            ));
        }
    })?;
    let mut out = Payload::default();
    if let Some(title) = title {
        // События равных дат упорядочены по первому событию, задачи — по номеру сделки.
        let tasks = matches!(key, "tasks_done" | "overdue" | "on_time_pct");
        selected.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| if tasks { a.0.cmp(&b.0) } else { a.2.cmp(&b.2) })
        });
        let mut stmt = db.prepare(&format!(
            "SELECT 1 FROM deals d WHERE d.id=?1 AND {}",
            p.row_sql(Record::Deal, "d")
        ))?;
        p.bind(&mut stmt)?;
        let mut rows = vec![];
        for (id, _, _, bytes) in selected {
            stmt.raw_bind_parameter(1, id)?;
            if stmt.raw_query().next()?.is_some() {
                rows.push((id, bytes))
            }
        }
        let title = format!("{} · {}", c.owner(int(who)), cards::tr(c.lang, title));
        out.extend_from_slice(&crm_core::json_bytes(json!({"key":c.drill,"title":title})));
        out.pop();
        out.extend_from_slice(b",\"deals\":");
        out.list(rows);
        out.push(b'}');
        return Ok(Ok(out));
    }
    let filter = q.string("owner_ids").split(',').any(|v| int(v).is_some())
        || matches!(p.people(), Some([_]));
    let mut managers = vec![];
    let mut stmt = db.prepare("SELECT id,name FROM users")?;
    let mut users = stmt.query([])?;
    while let Some(u) = users.next()? {
        let id: i64 = u.get(0)?;
        if !p.may_view_person(id) {
            continue;
        }
        let [cur, prev] = totals.entry(id).or_default();
        let mut values = json!({});
        let mut data = false;
        for m in &metrics {
            let k = m["key"].as_str().unwrap();
            let now = m["now"] == true;
            let v = cur.value(k);
            data |= (!now || k == "open") && v.as_f64().is_some_and(|x| x > 0.);
            values[k] = json!({"v":v,"prev":(!now).then(||prev.value(k))});
        }
        if if filter {
            !c.bounds.owner_ids.contains(&id)
        } else {
            !data || c.service.contains(&id)
        } {
            continue;
        }
        managers.push(json!({"id":id,"name":u.get::<_,String>(1)?,"values":values,"cohort":cur.count("first_touches"),"due_closed":cur.due}));
    }
    managers.sort_by_key(|m| {
        std::cmp::Reverse(
            m["values"]["first_touches"]["v"].as_u64().unwrap()
                + m["values"]["open"]["v"].as_u64().unwrap(),
        )
    });
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM deal_communications WHERE id>0)",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        metrics.retain(|m| m["key"] != "messages");
    }
    out.extend_from_slice(&crm_core::json_bytes(json!({"period":{"from":q.single("from"),"to":q.single("to"),"working_days":c.days},"settings":c.settings,"metrics":metrics,"managers":managers})));
    Ok(Ok(out))
}

#[test]
fn compare_matches_before_with_price_rounding_and_tied_dates() -> Result<()> {
    let db = fixture()?;
    let p = Policy::load(&db, &Principal::Integration { key_id: 1 })?.unwrap();
    let q = Query::parse("from=2026-11-24&to=2026-11-24");
    // Убеждаемся, что план на малой базе действительно меняет порядок обхода.
    let mut positions = vec![];
    deals::each_batch(&db, &context("", true), 37, |position, _| {
        positions.push(position)
    })?;
    assert!(!positions.is_sorted());
    for all in [true, false] {
        for drill in [
            "",
            "c.1.open",
            "c.2.won",
            "c.1.moves",
            "c.2.messages",
            "c.2.tasks_done",
        ] {
            let old = bytes(compute(&db, &p, context(drill, all), &q)?);
            let new = bytes(super::compute_batch(
                &db,
                &p,
                context(drill, all),
                (false, (q.single("from"), q.single("to"))),
                37,
            )?);
            assert_eq!(old, new, "{drill}, {all}");
        }
    }
    Ok(())
}
