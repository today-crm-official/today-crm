use super::*;
use cards::tr;
use lists::{Sources, encode};

#[derive(Default)]
pub(super) struct Detail {
    rows: Rows,
    sources: Sources,
    names: Vec<String>,
}

fn metric(kind: &str, b: &str, all: bool) -> Option<&'static str> {
    Some(match (kind, b) {
        ("ctl", "overdue") => "просроченные задачи",
        ("ctl", "no_task") => "без задачи после касания",
        ("ctl", "abandoned") => "брошенные",
        ("ctl", "open") => "открытые сделки",
        ("m", "leads") => "новые лиды периода",
        ("m", "worked") => "сделки в работе за период",
        ("m", "first_touches") => "первое касание за период",
        ("m", "steps") => "дошли до встречи или КП за период",
        ("m", "replied") => {
            if all {
                "откликнулись за период"
            } else {
                "ответили"
            }
        }
        ("m", "followup") => {
            if all {
                "пинговали за период"
            } else {
                "пинговали"
            }
        }
        ("m", "won") => {
            if all {
                "закрыты за период"
            } else {
                "успешные из лидов периода"
            }
        }
        ("m", "lost") => "закрытые из лидов периода",
        ("m", "open") => "в работе из лидов периода",
        ("m", "won_period") => "успешные за период",
        ("m", "abandoned") => "брошенные сейчас",
        ("m", "late") => "в работе на этапе КП и дальше",
        _ => return None,
    })
}
fn key<'a>(c: &Context<'a>) -> [&'a str; 3] {
    let mut parts = c.drill.split('.');
    std::array::from_fn(|_| parts.next().unwrap_or_default())
}
impl Detail {
    pub fn record(&mut self, c: &Context, d: &Deal) {
        let [kind, a, b] = key(c);
        let current = c.current(d.created);
        let active = !d.won && !d.lost;
        let mut push = |sort| {
            self.rows.push((
                sort,
                encode(&json!({
                    "id": d.id,
                    "name": d.name,
                    "owner": c.owner(d.owner),
                    "stage": d.stage.name,
                    "price": d.price.unwrap_or_default(),
                    "created_at": d.created.filter(|&t|t!=0).map(iso),
                })),
            ))
        };
        let hit =
            match kind {
                "ctl" | "m" if a == "all" || int(a).is_some_and(|id| Some(id) == d.owner) => {
                    match (kind, b) {
                        ("ctl", "overdue") => active && d.overdue > 0,
                        ("ctl", "no_task") => active && d.no_task,
                        ("ctl", "open") => active,
                        (_, "abandoned") => d.abandoned,
                        ("m", "leads") => current,
                        ("m", "worked") => d.acted,
                        ("m", "first_touches") => c.current(d.touch),
                        ("m", "steps") => d.step_in,
                        ("m", "replied") => {
                            if c.all {
                                d.acted && d.replied_in
                            } else {
                                current && d.touch.is_some() && d.replied
                            }
                        }
                        ("m", "followup") => {
                            if c.all {
                                d.acted && d.pings_in > 0
                            } else {
                                current && d.touch.is_some() && d.pings > 0
                            }
                        }
                        ("m", "won") => {
                            if c.all {
                                !active && c.current(d.closed)
                            } else {
                                current && d.won
                            }
                        }
                        ("m", "lost") => current && d.lost,
                        ("m", "open") => current && active,
                        ("m", "won_period") => d.won && c.current(d.closed),
                        ("m", "late") => d.late,
                        _ => false,
                    }
                }
                "ceo" => {
                    a == "check" && d.won && c.current(d.closed) && d.price.unwrap_or_default() > 0.
                }
                "src" if current => {
                    self.sources.add(d);
                    let found = b == "leads" || b == "won" && d.won || b == "replied" && d.replied;
                    if found {
                        self.names.push(d.source.clone())
                    }
                    found
                }
                "coh" => {
                    date(a).is_some_and(|start| {
                        d.touch.is_some_and(|t| (start..start + WEEK).contains(&t))
                    }) && match b {
                        "touched" => true,
                        "replied" => d.replied,
                        "proposal" => d.proposal,
                        "meeting" => d.meeting,
                        "won" => d.won,
                        _ => false,
                    }
                }
                "st" => {
                    let stage = int(a);
                    d.spans(|id, enter, leave| {
                        if Some(id) == stage {
                            if b == "now" && leave.is_none() && d.stage.id == id && active {
                                push(enter)
                            }
                            if b == "passed" && c.current(leave) {
                                push(0)
                            }
                        }
                    });
                    false
                }
                "funnel" if c.all || current => int(b)
                    .and_then(|id| c.stages.get(&id))
                    .is_some_and(|s| match a {
                        "now" => d.stage.id == s.id,
                        "reached" if c.all => {
                            d.moves.iter().any(|m| m.stage == s.id && c.current(m.at))
                        }
                        "reached" => s.pid == d.stage.pid && d.last_order(c) >= s.order,
                        _ => false,
                    }),
                _ => false,
            };
        if hit {
            push(d.created.filter(|&t| t != 0).unwrap_or(i64::MAX));
        }
    }
    fn title(&mut self, c: &Context) -> Option<String> {
        let [kind, a, b] = key(c);
        let t = |s| tr(c.lang, s);
        let (prefix, label) = match kind {
            "m" | "ctl" => (
                if a == "all" {
                    t("Все менеджеры").into()
                } else {
                    c.owner(int(a)).to_owned()
                },
                metric(kind, b, c.all)?,
            ),
            "ceo" if a == "check" => return Some(t("успешные за период с бюджетом").into()),
            "funnel" => (
                c.stages.get(&int(b)?)?.name.clone(),
                match a {
                    "now" => "сейчас на этапе",
                    "reached" if c.all => "пришли на этап за период",
                    "reached" => "дошли до этапа",
                    _ => return None,
                },
            ),
            "st" => (
                c.stages.get(&int(a)?)?.name.clone(),
                match b {
                    "now" => "сейчас на этапе, дольше всех сверху",
                    "passed" => "ушли с этапа за период",
                    _ => return None,
                },
            ),
            "src" => {
                let sources = std::mem::take(&mut self.sources).finish();
                let source = sources.get(a.parse::<usize>().ok()?)?["source"].as_str()?;
                let mut names = self.names.iter();
                self.rows.retain(|_| names.next().unwrap() == source);
                (
                    if source == "—" {
                        t("без источника")
                    } else {
                        source
                    }
                    .into(),
                    match b {
                        "leads" => "новые лиды периода",
                        "replied" => "ответили",
                        "won" => "успешные",
                        _ => return None,
                    },
                )
            }
            "coh"
                if a.len() == 10
                    && a.as_bytes()[4] == b'-'
                    && a.as_bytes()[7] == b'-'
                    && a.split('-').all(|s| s.bytes().all(|b| b.is_ascii_digit())) =>
            {
                (
                    t("неделя с {date}")
                        .replace("{date}", &a.split('-').rev().collect::<Vec<_>>().join(".")),
                    match b {
                        "touched" => "первое касание",
                        "replied" => "ответили",
                        "proposal" => "дошли до КП",
                        "meeting" => "дошли до встречи",
                        "won" => "успешные",
                        _ => return None,
                    },
                )
            }
            _ => return None,
        };
        Some(format!("{prefix} · {}", t(label)))
    }
    pub fn finish(mut self, c: &Context) -> Answer {
        let Some(title) = self.title(c) else {
            return Err(error(400, "Неизвестная цифра отчёта"));
        };
        let [kind, _, b] = key(c);
        if kind != "st" {
            self.rows.sort_by_key(|r| std::cmp::Reverse(r.0))
        } else if b == "now" {
            self.rows.sort_by_key(|r| r.0)
        }
        let mut out = Payload::default();
        out.extend_from_slice(&encode(&json!({"key":c.drill,"title":title})));
        out.pop();
        out.extend_from_slice(b",\"deals\":");
        out.list(self.rows);
        out.push(b'}');
        Ok(out)
    }
}
