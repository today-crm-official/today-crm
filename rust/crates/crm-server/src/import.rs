//! Очередь загрузки таблиц.
//! Задачи идут по одной. План читает снимок базы и никого не держит. Применение
//! берёт ворота записи (gate.rs) на всё время своей транзакции. Упала задача,
//! вышел срок или остановлен процесс — транзакция откатывается, план получает
//! failed, ворота открываются.
use crate::{
    child::{self, Stop},
    gate::Gate,
};
use crm_core::{
    auth::JsonResponse,
    db::Writer,
    import::{
        self, Job,
        desk::{Launch, Ticket, setting},
        plans, routes,
    },
};
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::{
    sync::mpsc,
    time::{Instant, MissedTickBehavior, interval, timeout},
};

pub const TICK: &str = "IMPORT_TICK";
pub type Queue = mpsc::UnboundedSender<(Job, Ticket)>;

fn ms(name: &str, fallback: u64) -> Duration {
    Duration::from_millis(setting(name, fallback))
}

pub fn spawn(writer: Writer, gate: Gate) {
    let (queue, mut jobs) = mpsc::unbounded_channel();
    if gate.imports.set(queue).is_err() {
        return;
    }
    tokio::spawn(async move {
        while let Some((job, ticket)) = jobs.recv().await {
            run(&writer, &gate, job, ticket).await;
            // Ждавшие записи успевают пройти до следующего расчёта.
            if !jobs.is_empty() {
                tokio::time::sleep(ms("IMPORT_POOL_PAUSE_MS", 3000)).await;
            }
        }
    });
}

// Итог процесса расчёта.
#[derive(Serialize, Deserialize)]
enum Answer {
    Applied,
    // Статус и сводка плана в JSON.
    Settled(String, String),
    Failed(String),
}

async fn run(writer: &Writer, gate: &Gate, job: Job, ticket: Ticket) {
    let (plan, apply) = (job.plan_id, job.apply);
    if apply {
        gate.lock("gate:close").await;
    }
    let limit = if apply {
        ms("IMPORT_APPLY_LIMIT_MS", 150_000)
    } else {
        ms("IMPORT_PLAN_LIMIT_MS", 90_000)
    };
    let result = compute(job, limit).await;
    let settled = match result {
        // Отметку «применён» поставила сама транзакция вместе с данными.
        Ok(Answer::Applied) => None,
        Ok(Answer::Settled(status, summary)) => Some(Some((status, summary))),
        Ok(Answer::Failed(e)) | Err(e) => {
            eprintln!("Загрузка таблицы, план {plan}: {e}");
            Some(None)
        }
    };
    if let Some(settled) = settled {
        let saved = writer
            .write(move |db, _| {
                routes::settle(
                    db,
                    plan,
                    settled
                        .as_ref()
                        .map(|(status, summary)| (status.as_str(), summary.as_str())),
                )
            })
            .await;
        if let Err(e) = saved {
            eprintln!("Загрузка таблицы, статус плана {plan} не записан: {e}");
        }
    }
    // Место освобождаем до ворот: запись того же сотрудника, которая ждала у
    // ворот, уже не должна видеть его занятым.
    drop(ticket);
    if apply {
        gate.unlock().await;
        crate::hooks::soon();
        // Тысячи записей помечены «пересчитать» для поиска.
        gate.drain.notify_one();
    }
}

async fn compute(job: Job, limit: Duration) -> Result<Answer, String> {
    child::run("--import", &job, limit)
        .await
        .map_err(|e| match e {
            Stop::Timeout => "вышел предел времени".into(),
            Stop::Failed(text) => text,
        })
}

/// Дочерний процесс: задание на входе, итог на выходе.
pub fn worker() -> crate::Result<()> {
    child::worker(
        crate::budget::Work::Import,
        |job: Job, alive| match import::compute(&job, alive) {
            Err(e) => Answer::Failed(e),
            Ok(verdict) => match verdict.status() {
                Some((status, summary)) => Answer::Settled(status.into(), summary),
                None => Answer::Applied,
            },
        },
    )
}

impl crate::native::Native {
    // Ответ о задаче: ждём её не дольше срока, иначе 202 «считается».
    pub(crate) async fn import_answer(&self, mut launch: Launch) -> JsonResponse {
        let limit = if launch.apply {
            ms("IMPORT_WAIT_APPLY_MS", 40_000)
        } else {
            ms("IMPORT_WAIT_COMPUTE_MS", 20_000)
        };
        let done = timeout(limit, launch.finished()).await.is_ok();
        self.readers
            .read(move |db| routes::answer(db, &launch, done))
            .await
            .unwrap_or_else(|e| e.response())
    }
}

// Уборка планов: при старте и раз в час. Процесс перезапускали посреди расчёта —
// задача умерла вместе с ним, такие планы получают failed.
pub async fn purge(writer: Writer, gate: Gate) {
    let mut ticks = interval(Duration::from_secs(3600));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut started = false;
    loop {
        ticks.tick().await;
        let Some(permit) = gate.permit(Instant::now() + Duration::from_secs(600)).await else {
            continue;
        };
        let first = !std::mem::replace(&mut started, true);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        let result = writer
            .write(move |db, _| {
                let _permit = permit;
                if first {
                    plans::fail_interrupted(db)?;
                }
                plans::purge_expired(db, now)
            })
            .await;
        if let Err(e) = result {
            eprintln!("Уборка планов загрузки: {e}");
        }
    }
}
