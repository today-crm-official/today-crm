use super::*;
use rusqlite::{Row, params_from_iter};

pub(super) struct Move {
    pub stage: i64,
    pub at: Option<i64>,
    date: String,
}
pub(super) struct Deal<'a> {
    pub id: i64,
    pub date: &'a str,
    pub events: Vec<compare::Event>,
    pub reached: [Option<i64>; 3],
    pub name: String,
    pub owner: Option<i64>,
    pub stage: &'a Stage,
    pub price: Option<f64>,
    pub source: String,
    // Как записано в сделке: пробелы по краям срезает тот, кто группирует причины.
    pub reason: String,
    pub created: Option<i64>,
    pub moves: Vec<Move>,
    pub closed: Option<i64>,
    pub won: bool,
    pub lost: bool,
    pub outbound: bool,
    pub base: bool,
    pub late: bool,
    pub touch: Option<i64>,
    pub replied: bool,
    pub proposal: bool,
    pub meeting: bool,
    pub step_in: bool,
    pub acted: bool,
    pub replied_in: bool,
    pub pings: usize,
    pub pings_in: usize,
    pub replies: Vec<i64>,
    pub idle: i64,
    pub abandoned: bool,
    pub no_task: bool,
    pub overdue: usize,
    pub due: Option<i64>,
    pub task: Option<String>,
    pub open_task: bool,
}
impl Deal<'_> {
    pub fn spans(&self, mut f: impl FnMut(i64, i64, Option<i64>)) {
        if self.moves.is_empty()
            && let Some(t) = self.created
        {
            f(self.stage.id, t, None)
        }
        for (i, m) in self.moves.iter().enumerate() {
            if let Some(at) = m.at {
                f(m.stage, at, self.moves.get(i + 1).and_then(|n| n.at))
            }
        }
    }
    pub fn last_order(&self, c: &Context) -> i64 {
        std::iter::once(self.stage)
            .chain(self.moves.iter().filter_map(|m| c.stages.get(&m.stage)))
            .filter(|s| s.pid == self.stage.pid && s.kind != "lost")
            .map(|s| s.order)
            .max()
            .unwrap_or(i64::MIN)
    }
}
fn string(r: &Row<'_>, i: usize) -> Result<String> {
    Ok(r.get::<_, Option<String>>(i)?.unwrap_or_default())
}
fn earlier(best: &mut Option<i64>, at: i64) {
    *best = Some(best.map_or(at, |n| n.min(at)))
}

pub(super) fn each(db: &Connection, c: &Context, mut record: impl FnMut(&Deal)) -> Result<()> {
    each_batch(db, c, 1, |_, d| record(d))
}

pub(super) fn each_batch(
    db: &Connection,
    c: &Context,
    batch_size: usize,
    mut record: impl FnMut(usize, &Deal),
) -> Result<()> {
    let compare = c.tab == "compare";
    let control = c.tab == "control";
    let name = if c.tab == "ceo" || (compare && c.drill.is_empty()) {
        "NULL"
    } else {
        "d.name"
    };
    let fields = if control {
        "NULL,NULL"
    } else {
        "d.price,d.updated_at"
    };
    let extra = if !compare && (c.wants("rop") || c.drill.starts_with("src.")) {
        "d.source,d.loss_reason"
    } else {
        "NULL,NULL"
    };
    let select = format!(
        "SELECT d.id,d.stage_id,d.owner_id,d.created_at,{fields},{name},{extra} FROM deals d"
    );
    let marks = |n| std::iter::repeat_n("?", n).collect::<Vec<_>>().join(",");
    // В сравнении сотрудник мог действовать в чужой сделке. Отбор строк
    // менеджеров и видимость сделок ячейки применяем после подсчёта.
    let owners: &[i64] = if compare { &[] } else { &c.bounds.owner_ids };
    let owner = if owners.is_empty() {
        String::new()
    } else {
        format!(" AND d.owner_id IN ({})", marks(owners.len()))
    };
    let joined = format!(
        "{select} JOIN stages s ON s.id=d.stage_id WHERE d.deleted_at IS NULL AND s.pipeline_id IN ({}){owner}",
        marks(c.bounds.pipeline_ids.len())
    );
    let bind = || params_from_iter(c.bounds.pipeline_ids.iter().chain(owners));
    // Сохраняем путь Node по индексу владельца после ANALYZE. От него зависит
    // порядок равных по дате строк в длинных списках.
    let plan = db
        .prepare(&format!("EXPLAIN QUERY PLAN {joined}"))?
        .query_map(bind(), |r| r.get::<_, String>(3))?
        .collect::<Result<Vec<_>>>()?;
    let indexed = plan.iter().any(|s| s.starts_with("SEARCH d "));
    let order = if plan.iter().any(|s| s == "SCAN d") {
        " ORDER BY d.id"
    } else {
        ""
    };
    // Четыре курсора событий идут по deal_id. В порядке доски они заново
    // читают одни и те же страницы для каждого этапа. Сортируем только
    // номера, сохраняя исходную позицию для выручки и равных дат.
    let reorder_deals = batch_size > 1 && compare && !indexed && order.is_empty();
    let projection = if reorder_deals {
        "SELECT d.id FROM deals d"
    } else {
        &select
    };
    let by_stage = format!(
        "{projection} INDEXED BY idx_deals_board WHERE d.deleted_at IS NULL AND d.stage_id IN (SELECT value FROM json_each(?)){owner}{order}"
    );
    #[cfg(test)]
    crate::heavy::plan(db, if indexed { &joined } else { &by_stage })?;
    let mut stmt = db.prepare(if indexed { &joined } else { &by_stage })?;
    let mut rows = if indexed {
        stmt.query(bind())?
    } else {
        let ids = c
            .stages
            .values()
            .filter(|s| !control || !matches!(s.kind.as_str(), "won" | "lost"))
            .map(|s| s.id)
            .collect::<Vec<_>>();
        stmt.raw_bind_parameter(1, json!(ids).to_string())?;
        for (i, id) in owners.iter().enumerate() {
            stmt.raw_bind_parameter(i + 2, id)?;
        }
        stmt.raw_query()
    };
    let extra = if compare { ",from_stage_id,id" } else { "" };
    let mut history = db.prepare(&format!("SELECT to_stage_id,user_id,created_at{extra} FROM deal_stage_history WHERE deal_id=? ORDER BY id"))?;
    let key = if compare && !c.drill.is_empty() {
        ",id"
    } else {
        ""
    };
    let mut messages=db.prepare(&format!("SELECT direction,user_id,created_at{key} FROM deal_communications WHERE deal_id=? ORDER BY created_at,id"))?;
    let mut tasks = db.prepare(
        "SELECT owner_id,task_type,due_at,created_at,completed_at,deleted_at FROM tasks
         WHERE deal_id=?",
    )?;
    let mut notes =
        db.prepare("SELECT user_id,created_at FROM notes WHERE deal_id=? AND user_id IS NOT NULL")?;
    let mut by_id = if reorder_deals {
        let sql = format!("{select} WHERE d.id=?");
        #[cfg(test)]
        crate::heavy::plan(db, &sql)?;
        Some(db.prepare(&sql)?)
    } else {
        None
    };
    let mut batch = Vec::new();
    let mut offset = 0;
    loop {
        let mut current;
        let (position, r) = if let Some(lookup) = &mut by_id {
            if batch.is_empty() {
                for _ in 0..batch_size {
                    let Some(r) = rows.next()? else { break };
                    batch.push((r.get::<_, i64>(0)?, offset));
                    offset += 1;
                }
                batch.sort_unstable_by_key(|&(id, _)| std::cmp::Reverse(id));
            }
            let Some((id, pos)) = batch.pop() else { break };
            current = lookup.query([id])?;
            (
                pos,
                current
                    .next()?
                    .ok_or(rusqlite::Error::QueryReturnedNoRows)?,
            )
        } else {
            let Some(r) = rows.next()? else { break };
            let pos = offset;
            offset += 1;
            (pos, r)
        };
        let id: i64 = r.get(0)?;
        let stage = &c.stages[&r.get::<_, i64>(1)?];
        let won = stage.kind == "won";
        let lost = stage.kind == "lost";
        if control && (won || lost) {
            continue;
        }
        let pid = stage.pid;
        let outbound = c.outbound.contains(&pid);
        let first = c.first.get(&pid);
        let base = outbound && stage.kind == "active" && first.is_some_and(|&n| stage.order < n);
        let late = stage.kind == "active" && c.late.get(&pid).is_some_and(|&n| stage.order >= n);
        let date = string(r, 3)?;
        let created = ts(&date);
        let mut last = created.unwrap_or(0);
        let mut touch = None;
        let mut acted = false;
        let mut observe = |at: Option<i64>, human: bool, contact: bool| {
            last = last.max(at.unwrap_or(0));
            if human {
                acted |= c.current(at);
                if contact
                    && let Some(t) = at
                    && created.is_none_or(|v| t >= v)
                {
                    earlier(&mut touch, t);
                }
            }
        };
        let mut moves = Vec::<Move>::new();
        let mut reorder = false;
        let mut actions = vec![];
        let mut pings = vec![];
        let mut reply_at = None;
        let mut replied = false;
        let mut replied_in = false;
        let mut proposal = None;
        let mut meeting = None;
        let role = |s: &Stage, k: &str| s.kind == "won" || (s.kind == "active" && s.role == k);
        let mut events = history.query([id])?;
        while let Some(x) = events.next()? {
            let target: i64 = x.get(0)?;
            let user = x.get(1)?;
            let human = c.human(user);
            let d = string(x, 2)?;
            let at = if d == date { created } else { ts(&d) };
            if compare
                && human
                && x.get::<_, Option<i64>>(3)?.is_some()
                && let Some(t) = at
            {
                actions.push(compare::Event::ordered(
                    user,
                    t,
                    "moves",
                    &d,
                    x.get(4)?,
                    c.drill,
                ));
            }
            let s = c.stages.get(&target);
            observe(
                at,
                human,
                s.is_some_and(|s| {
                    s.kind == "won" || (s.kind == "active" && first.is_some_and(|&n| s.order >= n))
                }),
            );
            if let (Some(s), Some(t)) = (s, at) {
                if s.role == "ping" && human {
                    pings.push((t, 0, user))
                }
                if role(s, "proposal") {
                    earlier(&mut proposal, t)
                }
                if role(s, "meeting") {
                    earlier(&mut meeting, t)
                }
                if matches!(s.role.as_str(), "replied" | "proposal" | "meeting") || s.kind == "won"
                {
                    replied_in |= c.current(at);
                    if s.kind == "active" || s.kind == "won" {
                        earlier(&mut reply_at, t);
                    }
                    replied |= s.kind == "active" || s.kind == "won";
                }
            }
            reorder |= moves.last().is_some_and(|m| m.date > d);
            moves.push(Move {
                stage: target,
                at,
                date: d,
            });
        }
        if reorder {
            moves.sort_by(|x, y| x.date.cmp(&y.date))
        }
        let closed = if won || lost {
            moves
                .iter()
                .rev()
                .find(|m| m.stage == stage.id)
                .and_then(|m| m.at)
                .or_else(|| ts(&string(r, 5).ok()?))
        } else {
            None
        };
        let mut incoming = vec![];
        let mut outgoing = vec![];
        let mut comms = messages.query([id])?;
        while let Some(x) = comms.next()? {
            let dir = x.get_ref(0)?.as_str().unwrap_or("");
            let user = x.get(1)?;
            let human = dir == "outgoing" && c.human(user);
            let stamp = x.get_ref(2)?.as_str().unwrap_or_default();
            let at = ts(stamp);
            observe(at, human, true);
            if let Some(t) = at {
                if !control && dir == "incoming" {
                    incoming.push(t)
                }
                if human {
                    if !compare {
                        outgoing.push(t);
                    }
                    if compare {
                        actions.push(compare::Event::ordered(
                            user,
                            t,
                            "messages",
                            stamp,
                            if key.is_empty() { 0 } else { x.get(3)? },
                            c.drill,
                        ));
                    }
                    pings.push((t, 2, user));
                }
            }
        }
        let mut open = false;
        let mut overdue = 0;
        let mut due = None;
        let mut task = None;
        let mut todo = tasks.query([id])?;
        while let Some(x) = todo.next()? {
            let deleted = string(x, 5)?;
            if compare && !deleted.is_empty() {
                continue;
            }
            let done = string(x, 4)?;
            let at = ts(&done);
            observe(ts(&string(x, 3)?), false, false);
            observe(at, false, false);
            if !deleted.is_empty() && ts(&deleted) != Some(0) {
                continue;
            }
            if !done.is_empty() && (compare || at != Some(0)) {
                let user = x.get(0)?;
                let human = c.human(user);
                if compare
                    && human
                    && let Some(t) = at
                {
                    actions.push(compare::Event::task(user, t, &string(x, 2)?));
                }
                observe(at, human, true);
                let kind = string(x, 1)?;
                if let Some(t) = at {
                    if kind == "пинг" && human {
                        pings.push((t, 1, user))
                    }
                    if kind.to_lowercase().starts_with("кп") {
                        earlier(&mut proposal, t)
                    }
                    if kind == "Встреча" {
                        earlier(&mut meeting, t)
                    }
                }
            } else {
                open = true;
                if let Some(t) = ts(&string(x, 2)?)
                    && (compare || t != 0)
                    && t < c.now
                {
                    if compare
                        && let Some(user) = x.get(0)?
                        && c.human(Some(user))
                    {
                        actions.push(compare::Event::new(user, t, "overdue"));
                    }
                    overdue += 1;
                    if due.is_none_or(|v| t < v) {
                        due = Some(t);
                        task = x.get(1)?;
                    }
                }
            }
        }
        let mut memo = notes.query([id])?;
        while let Some(x) = memo.next()? {
            let human = c.human(x.get(0)?);
            let at = ts(x.get_ref(1)?.as_str().unwrap_or_default());
            observe(at, human, true);
            if !compare
                && human
                && let Some(t) = at
            {
                outgoing.push(t)
            }
        }
        let mut replies = vec![];
        let mut ping_count = 0;
        let mut pings_in = 0;
        if let Some(t) = touch {
            let mut first_reply = None;
            for &n in &incoming {
                if n > t {
                    earlier(&mut first_reply, n);
                    earlier(&mut reply_at, n);
                    replied_in |= c.current(Some(n));
                    replied = true;
                }
            }
            // При равном времени Node выбирает переход, затем задачу и сообщение.
            pings.sort_by_key(|&(t, kind, _)| (t, kind));
            let mut day = None;
            for (at, _, user) in pings {
                let key = (at + MSK).div_euclid(DAY);
                if at > t && first_reply.is_none_or(|v| at < v) && day != Some(key) {
                    if compare && let Some(user) = user {
                        actions.push(compare::Event::new(user, at, "pings"));
                    }
                    ping_count += 1;
                    pings_in += usize::from(c.current(Some(at)));
                    day = Some(key);
                }
            }
            if c.wants("rop") && c.current(created) && !incoming.is_empty() {
                outgoing.sort_unstable();
                let mut answered = i64::MIN;
                let mut i = 0;
                for at in incoming {
                    if at < t || at < answered {
                        continue;
                    }
                    while i < outgoing.len() && outgoing[i] <= at {
                        i += 1;
                    }
                    if i == outgoing.len() {
                        break;
                    }
                    answered = outgoing[i];
                    replies.push(answered - at);
                }
            }
        }
        let idle_ms = c.now - last;
        let stale = idle_ms as f64 > c.abandon * DAY as f64;
        let deal = Deal {
            id,
            date: &date,
            events: actions,
            reached: [reply_at, proposal, meeting],
            name: string(r, 6)?,
            owner: r.get(2)?,
            stage,
            price: r.get(4)?,
            source: text(string(r, 7)?.trim_matches(space)).into(),
            reason: string(r, 8)?,
            created,
            moves,
            closed,
            won,
            lost,
            outbound,
            base,
            late,
            touch,
            replied: replied
                || role(stage, "replied")
                || role(stage, "proposal")
                || role(stage, "meeting"),
            proposal: proposal.is_some() || role(stage, "proposal"),
            meeting: meeting.is_some() || role(stage, "meeting"),
            step_in: c.current(proposal) || c.current(meeting),
            acted,
            replied_in,
            pings: ping_count,
            pings_in,
            replies,
            idle: idle_ms.div_euclid(DAY),
            abandoned: stage.kind == "active" && !open && !base && stale,
            no_task: touch.is_some() && !open && (!outbound || stale),
            overdue,
            due,
            task,
            open_task: open,
        };
        record(position, &deal);
    }
    Ok(())
}
