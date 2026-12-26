//! Копирование сделок и воронок.
//! Проверки читают снимок и ворот не ждут, поэтому второе
//! копирование того же сотрудника получает отказ сразу. Запись идёт в дочернем
//! процессе, на это время Rust закрывает ворота с отметкой «copy».
use crate::{
    child::{self, Stop},
    gate::Gate,
    native::Native,
};
use axum::http::HeaderMap;
use crm_core::{
    auth::JsonResponse,
    copy::{self, Done, Failure, Job, Plan},
    error,
    import::desk::setting,
    personal::Write,
};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;

const BUSY: &str = "Сервер занят копированием, повторите через минуту";
const USER_BUSY: &str = "У вас уже идёт копирование. Дождитесь его конца";
const FAILED: &str = "Копирование не удалось, ничего не записано. Повторите";
const TIMEOUT: &str = "Копирование заняло слишком много времени и остановлено, ничего не записано";

// Память повторов: сутки, до 1000 записей.
const ONCE_TTL: Duration = Duration::from_secs(24 * 3600);
const ONCE_MAX: usize = 1000;

type Reply = Option<(u16, String)>;

#[derive(Default)]
pub struct Copies {
    // Кто копирует или ждёт очереди. Пишет один, порядок держит turn.
    users: Mutex<HashSet<i64>>,
    turn: tokio::sync::Mutex<()>,
    once: Mutex<IndexMap<String, (Instant, watch::Receiver<Reply>)>>,
}

struct Seat<'a>(&'a Copies, i64);
impl Drop for Seat<'_> {
    fn drop(&mut self) {
        self.0.users.lock().unwrap().remove(&self.1);
    }
}

impl Copies {
    fn seat(&self, user: i64) -> Result<Seat<'_>, JsonResponse> {
        let mut users = self.users.lock().unwrap();
        if users.contains(&user) {
            // Без Retry-After: повтор браузера создал бы вторую копию.
            return Err(error(409, USER_BUSY));
        }
        if users.len() > setting("COPY_POOL_WAITING", 2) as usize {
            let mut busy = error(503, BUSY);
            busy.headers.insert("retry-after", "10".into());
            return Err(busy);
        }
        users.insert(user);
        Ok(Seat(self, user))
    }

    // Тот же request_id второй раз не копирует: повтор ждёт итог первого и получает его же
    // с repeated. Отказ не запоминается, повтор после него — новая попытка.
    async fn once(
        &self,
        key: Option<String>,
        work: impl Future<Output = JsonResponse>,
    ) -> JsonResponse {
        let Some(key) = key else {
            return work.await;
        };
        let (done, first) = watch::channel(None);
        let earlier = {
            let mut once = self.once.lock().unwrap();
            let found = once.get(&key).map(|(_, reply)| reply.clone());
            if found.is_none() {
                once.retain(|_, (at, _)| at.elapsed() <= ONCE_TTL);
                while once.len() >= ONCE_MAX {
                    once.shift_remove_index(0);
                }
                once.insert(key.clone(), (Instant::now(), first));
            }
            found
        };
        let Some(mut earlier) = earlier else {
            let reply = work.await;
            if !(200..300).contains(&reply.status) {
                self.once.lock().unwrap().shift_remove(&key);
            }
            done.send_replace(Some((reply.status, reply.body.clone())));
            return reply;
        };
        let reply = earlier
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|r| r.clone());
        let Some((status, mut body)) = reply else {
            // Первый запрос оборвался, не ответив.
            self.once.lock().unwrap().shift_remove(&key);
            return error(500, "Копирование не удалось, повторите");
        };
        if (200..300).contains(&status)
            && let Ok(mut value) = serde_json::from_str::<Value>(&body)
        {
            value["repeated"] = json!(true);
            body = value.to_string();
        }
        JsonResponse::new(status, body)
    }
}

// Ключ повтора из тела. Пустой и отсутствующий request_id — без защиты.
fn request_id(body: &Value) -> Result<Option<&str>, JsonResponse> {
    match &body["request_id"] {
        Value::Null => Ok(None),
        Value::String(s) if s.is_empty() => Ok(None),
        Value::String(s)
            if !s.trim_matches(crm_core::space).is_empty() && s.encode_utf16().count() <= 100 =>
        {
            Ok(Some(s))
        }
        _ => Err(error(400, "request_id: строка до 100 знаков")),
    }
}

#[derive(Deserialize, Serialize)]
enum Answer {
    Done(Done),
    Refused(String),
    Failed(String),
}

/// Дочерний процесс: задание на входе, итог на выходе.
pub fn worker() -> crate::Result<()> {
    child::worker(
        crate::budget::Work::Copy,
        |job: Job, alive| match copy::run(&job, alive) {
            Ok(done) => Answer::Done(done),
            Err(Failure::Data(text)) => Answer::Refused(text),
            Err(Failure::Crash(text)) => Answer::Failed(text),
        },
    )
}

async fn write(gate: &Gate, job: &Job) -> Result<Done, JsonResponse> {
    let limit = Duration::from_millis(setting("COPY_LIMIT_MS", 600_000));
    gate.lock("gate:copy").await;
    let result = child::run("--copy", job, limit).await;
    gate.unlock().await;
    // Тысячи новых сделок помечены «пересчитать» для поиска.
    gate.drain.notify_one();
    let crash = |text: String| {
        eprintln!("Копирование сделок: {text}");
        FAILED.to_owned()
    };
    let text = match result {
        Ok(Answer::Done(done)) => return Ok(done),
        Ok(Answer::Refused(text)) => text,
        Ok(Answer::Failed(text)) | Err(Stop::Failed(text)) => crash(text),
        Err(Stop::Timeout) => TIMEOUT.into(),
    };
    Err(error(409, &text))
}

impl Native {
    // memory — резерв под разобранное тело, нужен только до задания.
    pub(crate) async fn copy<M>(
        &self,
        action: Write,
        headers: HeaderMap,
        ip: String,
        body: Value,
        key: Option<i64>,
        memory: M,
    ) -> JsonResponse {
        let readers = &self.readers;
        // Отметка ключа, как у чтений: во время чужой записи пропускается.
        if let Some(id) = key
            && let Err(refusal) = self.touch(id, &headers).await
        {
            return refusal;
        }
        let action = Arc::new(action);
        let (check, h, addr) = (action.clone(), headers.clone(), ip.clone());
        let user = match readers.read(move |db| check.copier(db, &h, &addr)).await {
            Ok(Ok(user)) => user,
            Ok(Err(refusal)) => return refusal,
            Err(e) => return e.response(),
        };
        let once = match request_id(&body) {
            Ok(id) => id.map(|id| format!("{user}|{}|{id}", action.path())),
            Err(refusal) => return refusal,
        };
        let copies = &self.gate.copies;
        copies
            .once(once, async {
                let plan = readers
                    .read(move |db| action.copy_plan(db, &headers, &ip, &body))
                    .await;
                drop(memory);
                let plan: Plan = match plan {
                    Ok(Ok(plan)) => plan,
                    Ok(Err(refusal)) => return refusal,
                    Err(e) => return e.response(),
                };
                if let Some(refusal) = self.copy_room(plan.count).await {
                    return refusal;
                }
                let _seat = match copies.seat(user) {
                    Ok(seat) => seat,
                    Err(refusal) => return refusal,
                };
                let _turn = copies.turn.lock().await;
                match write(&self.gate, &plan.job).await {
                    Ok(done) => plan.answer(&done),
                    Err(refusal) => refusal,
                }
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_and_seats() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let copies = Copies::default();
            let key = || Some("1|/api/deals/bulk-copy|x".to_owned());
            let refused = copies.once(key(), async { error(409, FAILED) }).await;
            assert_eq!(refused.status, 409);
            let first = copies
                .once(key(), async { crm_core::ok(json!({"ok": true})) })
                .await;
            assert_eq!(first.body, r#"{"ok":true}"#);
            let again = copies.once(key(), async { unreachable!() }).await;
            assert_eq!(again.body, r#"{"ok":true,"repeated":true}"#);

            let seat = copies.seat(1).ok().unwrap();
            assert_eq!(copies.seat(1).err().unwrap().status, 409);
            let _others = (copies.seat(2).ok().unwrap(), copies.seat(3).ok().unwrap());
            assert_eq!(copies.seat(4).err().unwrap().headers["retry-after"], "10");
            drop(seat);
            assert!(copies.seat(4).is_ok());
        });
    }
}
