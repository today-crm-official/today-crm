use super::*;
mod translations;
pub(super) use translations::tr;

fn money(v: f64, lang: &str, code: &str) -> String {
    let symbol = match (code, lang) {
        ("RUB", "ru") => "₽",
        ("USD", "sr") => "US$",
        ("USD", _) => "$",
        ("EUR", _) => "€",
        _ => code,
    };
    let separator = match lang {
        "en" => ",",
        "sr" => ".",
        _ => "\u{a0}",
    };
    let n = js_round(v).to_string();
    let mut formatted = String::new();
    for (i, ch) in n.chars().enumerate() {
        if i != 0 && (n.len() - i).is_multiple_of(3) {
            formatted.push_str(separator)
        }
        formatted.push(ch);
    }
    if lang == "en" {
        format!(
            "{symbol}{}{formatted}",
            if symbol.len() == 3 && symbol.is_ascii() {
                "\u{a0}"
            } else {
                ""
            }
        )
    } else {
        format!("{formatted}\u{a0}{symbol}")
    }
}

fn plural(lang: &str, n: i64, forms: &str) -> String {
    let k = if lang == "en" {
        usize::from(n != 1)
    } else if n % 10 == 1 && n % 100 != 11 {
        0
    } else if (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)) {
        1
    } else {
        2
    };
    tr(lang, forms).split('|').nth(k).unwrap_or_default().into()
}
pub(super) fn view(db: &Connection, c: &Context, t: &Value, managers: &[Value]) -> Result<Value> {
    let lang = match c.lang {
        "en" | "sr" => c.lang,
        _ => "ru",
    };
    let currency = setting(db, "currency")?;
    let code = match currency.as_str() {
        "RUB" | "EUR" | "RSD" | "USD" => &currency,
        _ => match setting(db, "lang")?.as_str() {
            "en" => "USD",
            "sr" => "RSD",
            _ => "RUB",
        },
    };
    let l = |key: &str, args: &[String]| {
        let mut s = tr(lang, key).to_owned();
        for (i, a) in args.iter().enumerate() {
            s = s.replace(&format!("{{{i}}}"), a);
        }
        s
    };
    let num = |n: f64| {
        let v = ryu_js::Buffer::new().format(n).to_owned();
        if lang == "en" { v } else { v.replace('.', ",") }
    };
    let val = |key: &str| t[key].as_i64().unwrap_or_default();
    let f = |key: &str| t[key].as_f64().unwrap_or_default();
    let min = |m: Option<f64>| match m {
        None => "—".into(),
        Some(m) if m < 60. => l("{0} мин", &[num(m)]),
        Some(m) if m < 1440. => l("{0} ч", &[num(js_round(m / 6.) / 10.)]),
        Some(m) => l("{0} дн", &[num(js_round(m / 144.) / 10.)]),
    };
    let out = c.outbound();
    let rw = t[if out {
        "reaction_working"
    } else {
        "inbound_reaction_working"
    }]["median_min"]
        .as_f64();
    let ro = t[if out {
        "reaction_off"
    } else {
        "inbound_reaction_off"
    }]["median_min"]
        .as_f64();
    let rb = t["reaction_all"]["median_min"].as_f64();
    let grade = |n: Option<f64>, good: f64, warn: f64| match n {
        None => "neutral",
        Some(n) if n <= good => "good",
        Some(n) if n <= warn => "warn",
        _ => "bad",
    };
    let mut cards = vec![];
    let mut card =
        |key: &str, title: &str, value: String, hint: String, status: &str, drill: &str| {
            cards.push(json!({
                "key": key,
                "title": tr(lang,title),
                "value": value,
                "hint": hint,
                "status": status,
                "drill": drill,
            }));
        };
    if out {
        card(
            "touches",
            "Первых касаний",
            val("first_touches").to_string(),
            l("сколько контактов получили первое сообщение за период", &[]),
            "none",
            "m.all.first_touches",
        );
        card(
            "replied",
            "Ответили",
            val("replied").to_string(),
            l(
                if c.all {
                    "{0}% сделок, по которым работали за период"
                } else {
                    "{0}% контактов, кому написали"
                },
                &[num(f("replied_pct"))],
            ),
            "none",
            "m.all.replied",
        );
        card(
            "steps",
            "Встречи и КП",
            val("steps_period").to_string(),
            l("сделок дошли до встречи или КП за период", &[]),
            "none",
            "m.all.steps",
        );
    }
    let prev = val("leads_prev");
    let change =
        (prev != 0).then(|| js_round((val("leads") - prev) as f64 / prev as f64 * 100.) as i64);
    let hint = match change {
        None => l(
            if out {
                "сколько контактов добавили в базу за период"
            } else {
                "Сколько новых обращений пришло за период"
            },
            &[],
        ),
        Some(0) => l(
            "столько же, сколько в прошлом таком же периоде ({0})",
            &[prev.to_string()],
        ),
        Some(n) => l(
            "{0}{1}% к прошлому такому же периоду (было {2})",
            &[
                if n > 0 { "+".into() } else { "".into() },
                n.to_string(),
                prev.to_string(),
            ],
        ),
    };
    let neutral = if val("leads") != 0 { "none" } else { "neutral" };
    card(
        "leads",
        if out {
            "Загружено в базу"
        } else {
            "Новые лиды"
        },
        val("leads").to_string(),
        hint,
        if out || change.is_none() {
            neutral
        } else {
            grade(change.map(|n| -n as f64), 10., 30.)
        },
        "m.all.leads",
    );
    if out {
        card(
            "reaction",
            "Первое касание базы",
            min(rb),
            l(
                "сколько контакт ждёт первого сообщения после загрузки в базу, у половины быстрее",
                &[],
            ),
            grade(rb, 2880., 7200.),
            "m.all.leads",
        );
    } else {
        card(
            "reaction",
            "Отвечаем на новый лид",
            min(rw),
            l(
                "в рабочее время, у половины лидов быстрее · ночью и в выходные: {0}",
                &[min(ro)],
            ),
            grade(rw, 15., 60.),
            "m.all.leads",
        );
    }
    let won = val("won_period");
    let prior = val("won_period_prev");
    card(
        "won",
        "Успешные сделки",
        won.to_string(),
        l(
            "закрыты успешно за период · в прошлом таком же периоде {0}",
            &[prior.to_string()],
        ),
        if won == 0 && prior == 0 {
            "none"
        } else if won >= prior {
            "good"
        } else if won as f64 >= prior as f64 * 0.7 {
            "warn"
        } else {
            "bad"
        },
        "m.all.won_period",
    );
    let abandoned = val("abandoned");
    let pct = f("abandoned_pct");
    let days = ryu_js::Buffer::new().format(c.abandon).to_owned();
    card(
        "abandoned",
        "Брошенные лиды",
        abandoned.to_string(),
        l(
            "{0}% открытых: больше {1} дней без движения и без задачи",
            &[num(pct), days.clone()],
        ),
        if t["abandoned_pct"].is_null() {
            "neutral"
        } else if pct < 10. {
            "good"
        } else if pct < 25. {
            "warn"
        } else {
            "bad"
        },
        "m.all.abandoned",
    );
    if let Some(avg) = t["avg_check"].as_f64() {
        card(
            "check",
            "Средний чек",
            money(avg, lang, code),
            l(
                "по {0} успешным сделкам, всего {1}",
                &[
                    val("avg_check_count").to_string(),
                    money(f("revenue"), lang, code),
                ],
            ),
            "good",
            "ceo.check",
        );
    } else {
        card(
            "check",
            "Средний чек",
            l("нет данных", &[]),
            l(
                if won > 0 {
                    "У успешных сделок не заполнен бюджет"
                } else {
                    "Успешных сделок за период нет"
                },
                &[],
            ),
            "neutral",
            "ceo.check",
        );
    }
    let cycle = t["cycle_days_median"].as_f64();
    card(
        "cycle",
        "Сделка длится",
        cycle.map_or_else(|| "—".into(), |n| l("{0} дн", &[num(n)])),
        l(
            "от первого обращения до оплаты, у половины сделок быстрее",
            &[],
        ),
        grade(cycle, 21., 45.),
        "m.all.won_period",
    );
    let mut q = vec![];
    if (won as f64) < prior as f64 * 0.7 {
        q.push(l(
            "Успешных сделок {0} против {1} в прошлом периоде. Что пошло не так?",
            &[won.to_string(), prior.to_string()],
        ));
    }
    let leads = |n| plural(lang, n, "лид|лида|лидов");
    if pct >= 10. {
        q.push(l("{0} {1} ({2}% открытых) больше {3} дней без движения и без задачи. Кто и когда их разберёт?",&[abandoned.to_string(),leads(abandoned),num(pct),days]));
    }
    if !out && rw > Some(15.) {
        q.push(l("Половина новых лидов в рабочее время ждёт ответа дольше {0}. Что мешает отвечать за 15 минут?",&[min(rw)]));
    }
    if !out && ro > Some(720.) {
        q.push(l(
            "Лиды ночью и в выходные ждут ответа {0}. Нужно ли дежурство или автоответ?",
            &[min(ro)],
        ));
    }
    if out && rb > Some(7200.) {
        q.push(l(
            "Контакты из базы ждут первого сообщения {0}. Хватает ли рук на базу?",
            &[min(rb)],
        ));
    }
    let untouched = t["inbound_reaction_working"]["not_touched"]
        .as_i64()
        .unwrap()
        + t["inbound_reaction_off"]["not_touched"].as_i64().unwrap();
    let waiting = val("base_waiting");
    if out && waiting > 0 {
        q.push(l(
            "{0} {1} из базы ещё не получили первого сообщения. Когда до них дойдём?",
            &[
                waiting.to_string(),
                plural(lang, waiting, "контакт|контакта|контактов"),
            ],
        ));
    } else if !out && untouched > 0 {
        q.push(l(
            "{0} {1} так и не получили первого касания. Почему?",
            &[untouched.to_string(), leads(untouched)],
        ));
    }
    if !out
        && let Some(n) = change
        && n < -10
    {
        q.push(l(
            "Лидов стало меньше на {0}% к прошлому периоду. Что изменилось в источниках?",
            &[(-n).to_string()],
        ));
    }
    if let Some(n) = t["followup_pct"].as_f64()
        && n < 50.
        && val(if c.all { "worked" } else { "touched" }) > 10
    {
        let label = if c.all {
            "Пинговали только {0}% сделок, по которым работали за период. Почему не пингуем?"
        } else {
            "Только {0}% молчащих лидов получили повторное сообщение от менеджера. Почему не пингуем?"
        };
        q.push(l(label, &[num(n)]));
    }
    let mut rated = managers.iter().filter(|v| {
        v[if c.all { "closed_period" } else { "leads" }].as_i64() >= Some(10)
            && !v["won_pct"].is_null()
    });
    if let Some(first) = rated.next() {
        let (mut best, mut worst) = (first, first);
        let score = |v: &Value| v["won_pct"].as_f64().unwrap();
        for m in rated {
            if score(m) > score(best) {
                best = m
            }
            if score(m) < score(worst) {
                worst = m
            }
        }
        if score(best) - score(worst) >= 3. {
            let label = if c.all {
                "У {0} успешно {1}% закрытых за период сделок, у {2} — {3}%. В чём разница в работе?"
            } else {
                "{0} доводит до сделки {1}% лидов, {2} — {3}%. В чём разница в работе?"
            };
            q.push(l(
                label,
                &[
                    best["name"].as_str().unwrap().into(),
                    num(score(best)),
                    worst["name"].as_str().unwrap().into(),
                    num(score(worst)),
                ],
            ));
        }
    }
    if t["avg_check"].is_null() && won > 0 {
        q.push(l(
            "У успешных сделок не заполнен бюджет. Когда команда начнёт его вносить?",
            &[],
        ));
    }
    q.truncate(5);
    Ok(json!({"cards":cards,"questions":q}))
}
