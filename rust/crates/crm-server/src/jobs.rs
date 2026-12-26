//! Фоновые задачи: триггер «без
//! движения» через минуту после запуска и затем раз в час, обслуживание каждую
//! ночь в 03:00 по Москве, сжатие PNG в JPEG раз в неделю ночью, такт рассылок раз
//! в секунду, уборка планов загрузки (import.rs), возврат заявок с форм (leads.rs)
//! и уборка просроченных сессий раз в шесть часов.
use crate::gate::Gate;
use crm_core::db::Writer;
use std::{
    env,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::OwnedRwLockReadGuard,
    time::{Instant, MissedTickBehavior, interval_at, sleep},
};

pub const IDLE: &str = "IDLE_TICK";
pub const MAINTENANCE: &str = "MAINTENANCE_TICK";
pub const PNG_COMPRESS: &str = "PNG_COMPRESS_TICK";
pub const MAILING: &str = "MAILING_TICK";

// Значение с приставкой TODAY_CRM_ или OPENCRM_.
fn setting(name: &str) -> Option<String> {
    env::var(format!("TODAY_CRM_{name}"))
        .or_else(|_| env::var(format!("OPENCRM_{name}")))
        .ok()
}

// Такт во время загрузки таблицы пропускается, как isWriting() в Node.
// Разрешение держим до конца работы: импорт не начнётся посреди неё.
fn permit(gate: &Gate) -> Option<OwnedRwLockReadGuard<bool>> {
    gate.open
        .clone()
        .try_read_owned()
        .ok()
        .filter(|open| **open)
}

pub fn spawn(writer: Writer, gate: Gate) {
    crate::import::spawn(writer.clone(), gate.clone());
    // Только для сверки: в тестовом режиме таймеров нет, такт задаёт тест.
    let every = |name: &str| {
        env::var(name)
            .ok()
            .and_then(|ms| ms.parse::<u64>().ok())
            .filter(|ms| *ms > 0)
            .map(Duration::from_millis)
    };
    let test = env::var("NODE_ENV").as_deref() == Ok("test");
    if setting(crate::import::TICK).as_deref() != Some("0") && !test {
        tokio::spawn(crate::import::purge(writer.clone(), gate.clone()));
    }
    if !test {
        tokio::spawn(sessions(writer.clone(), gate.clone()));
    }
    // Возврат заявок с форм после загрузки таблицы (leads.rs).
    if let Some(file) = crate::leads::file() {
        match crate::leads::Leads::open(file) {
            Ok(leads) => {
                let _ = gate.leads.set(leads.clone());
                let every =
                    every("TODAY_CRM_LEAD_TICK_MS").or((!test).then_some(Duration::from_secs(30)));
                if let Some(every) = every {
                    tokio::spawn(crate::leads::run(
                        leads,
                        writer.clone(),
                        gate.clone(),
                        every,
                    ));
                }
            }
            Err(e) => eprintln!("Очередь заявок: {e}"),
        }
    }
    let idle_every = every("TODAY_CRM_IDLE_TICK_MS");
    if setting(IDLE).as_deref() != Some("0") && (idle_every.is_some() || !test) {
        let (first, period) = idle_every
            .map_or((Duration::from_secs(60), Duration::from_secs(3600)), |n| {
                (n, n)
            });
        tokio::spawn(idle(writer.clone(), gate.clone(), first, period));
    }
    let mailing_every = every("TODAY_CRM_MAILING_TICK_MS");
    if setting(MAILING).as_deref() != Some("0") && (mailing_every.is_some() || !test) {
        let period = mailing_every.unwrap_or(Duration::from_secs(1));
        tokio::spawn(mailings(writer.clone(), gate.clone(), period));
    }
    if setting(MAINTENANCE).as_deref() != Some("0") && !test {
        tokio::spawn(nightly(writer.clone(), gate.clone()));
    }
    // «Сжать сейчас» работает и в тестах, как compressPngs из маршрута Node.
    tokio::spawn(compress::on_demand(writer.clone(), gate.clone()));
    if setting(PNG_COMPRESS).as_deref() != Some("0") && !test {
        tokio::spawn(compress::weekly(writer, gate));
    }
}

async fn sessions(writer: Writer, gate: Gate) {
    let period = Duration::from_secs(6 * 3600);
    // При запуске их уже убрала подготовка базы.
    let mut ticks = interval_at(Instant::now() + period, period);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let Some(permit) = permit(&gate) else {
            continue;
        };
        let done = writer
            .write(move |db, _| {
                let _permit = permit;
                crm_core::schema::drop_expired_sessions(db)
            })
            .await;
        if let Err(e) = done {
            eprintln!("Просроченные сессии: {e}");
        }
    }
}

async fn idle(writer: Writer, gate: Gate, first: Duration, period: Duration) {
    // В Node setTimeout на минуту и setInterval на час идут от запуска независимо.
    let start = Instant::now();
    sleep(first).await;
    idle_tick(&writer, &gate).await;
    let mut ticks = interval_at(start + period, period);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        idle_tick(&writer, &gate).await;
    }
}

async fn idle_tick(writer: &Writer, gate: &Gate) {
    let Some(permit) = permit(gate) else {
        return;
    };
    let result = writer
        .steps(move |steps| {
            let _permit = permit;
            crm_core::idle_triggers(steps)
        })
        .await;
    if let Err(e) = result {
        eprintln!("triggers: {e}");
    }
}

// Рассылки: такт раз в секунду.
// За раз уходит не больше одного сообщения; ворота импорта закрыты — такт
// пропускается, как при isWriting(). После COMMIT событие получают ждущие
// вкладки, а вебхук сразу будит очередь доставки.
async fn mailings(writer: Writer, gate: Gate, every: Duration) {
    let mut ticks = interval_at(Instant::now() + every, every);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if env::var("VITE_PUBLIC_DEMO").as_deref() == Ok("1") {
            continue;
        }
        let Some(permit) = permit(&gate) else {
            continue;
        };
        let live = gate.live.clone();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        let result = writer
            .write_then(
                move |db, _| {
                    let _permit = permit;
                    crm_core::comms::mailings::tick(db, now)
                },
                move |sent| {
                    if let Some(sent) = sent {
                        live.publish(&sent.comms);
                    }
                },
            )
            .await;
        match result {
            Ok(Some(_)) => crate::hooks::soon(),
            Ok(None) => (),
            Err(e) => eprintln!("Ошибка рассылки {e}"),
        }
    }
}

// Ближайшие 03:00 по Москве (UTC+3 без летнего времени) — 00:00 UTC.
fn until_night(now: SystemTime) -> Duration {
    let ms = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let day = 86_400_000;
    Duration::from_millis(ms / day * day + day - ms)
}

async fn nightly(writer: Writer, gate: Gate) {
    loop {
        sleep(until_night(SystemTime::now())).await;
        let Some(permit) = permit(&gate) else {
            eprintln!(
                "обслуживание не прошло: идёт загрузка таблицы, обслуживание пропущено до завтра"
            );
            continue;
        };
        let result = writer
            .steps(move |steps| {
                let _permit = permit;
                crm_core::maintenance::nightly(steps)
            })
            .await;
        match result {
            Ok(summary) => println!("обслуживание: {summary}"),
            Err(e) => eprintln!("обслуживание не прошло: {e}"),
        }
    }
}

mod compress;

#[test]
fn night_is_next_utc_midnight() {
    let at = |s| UNIX_EPOCH + Duration::from_secs(s);
    assert_eq!(until_night(at(86_400)), Duration::from_secs(86_400));
    assert_eq!(until_night(at(86_399)), Duration::from_secs(1));
}
