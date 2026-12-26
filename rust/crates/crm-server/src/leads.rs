//! Заявки с форм сайта на время загрузки таблицы.
//! Пока применение держит базу, тело заявки уходит в файл (строка JSON с fsync),
//! посетитель получает успех. Когда ворота открыты, заявки проходят обычный
//! маршрут формы. В файле нет ключей и заголовков авторизации. Доставленная
//! запись удаляется, недоставленная живёт не дольше суток.
//!
//! Формат файла прежний: очередь, которую оставил Node до обновления, разберёт Rust.
use crate::gate::Gate;
use crm_core::db::Writer;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    env, fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_ENTRIES: usize = 5000;
const MAX_BYTES: u64 = 20 * 1024 * 1024;
const TTL_MS: i64 = 24 * 3600 * 1000;

#[derive(Clone)]
pub struct Leads(Arc<Inner>);

struct Inner {
    file: PathBuf,
    // Число и объём строк в файле. Замок держим на время записи и смены файла.
    size: Mutex<(usize, u64)>,
}

/// Файл очереди: рядом с папкой загрузок. Сама папка на первом запуске ещё не создана.
pub fn file() -> Option<PathBuf> {
    let set = |name| env::var_os(name).filter(|p| !p.is_empty());
    if let Some(path) = set("LEAD_QUEUE_FILE") {
        return Some(path.into());
    }
    let dir = set("UPLOAD_DIR").unwrap_or_else(|| "data/uploads".into());
    let dir = std::path::absolute(PathBuf::from(dir)).ok()?;
    Some(dir.parent()?.join("lead-queue.jsonl"))
}

pub fn beside(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn lines(path: &Path) -> io::Result<Vec<String>> {
    match fs::read(path) {
        Ok(raw) => Ok(String::from_utf8_lossy(&raw)
            .split('\n')
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn append(path: &Path, text: &str) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

enum Sent {
    Done,
    Refused,
    Later,
}

impl Leads {
    pub fn open(file: PathBuf) -> io::Result<Self> {
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        let count = lines(&file)?.len();
        let size = fs::metadata(&file).map_or(0, |m| m.len());
        Ok(Self(Arc::new(Inner {
            file,
            size: Mutex::new((count, size)),
        })))
    }

    fn pending(&self) -> bool {
        self.0.size.lock().unwrap().0 > 0
    }

    /// true — заявка на диске, false — очередь полна или диск отказал.
    pub async fn enqueue(&self, path: String, agent: String, body: Value) -> bool {
        let line =
            json!({"path": path, "headers": {"user-agent": agent}, "body": body, "at": now()})
                .to_string()
                + "\n";
        let inner = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut size = inner.size.lock().unwrap();
            if size.0 >= MAX_ENTRIES || size.1 + line.len() as u64 > MAX_BYTES {
                return false;
            }
            if let Err(e) = append(&inner.file, &line) {
                eprintln!("Очередь заявок: {e}");
                return false;
            }
            size.0 += 1;
            size.1 += line.len() as u64;
            true
        })
        .await
        .unwrap_or(false)
    }

    // Забрать очередь в рабочий файл. Недоделанный до перезапуска разбор идёт первым.
    fn take(&self) -> io::Result<(Vec<String>, HashSet<usize>)> {
        let mut size = self.0.size.lock().unwrap();
        let working = beside(&self.0.file, ".processing");
        if self.0.file.exists() {
            if working.exists() {
                append(&working, &fs::read_to_string(&self.0.file)?)?;
                fs::remove_file(&self.0.file)?;
            } else {
                fs::rename(&self.0.file, &working)?;
            }
            *size = (0, 0);
        }
        drop(size);
        let done = lines(&beside(&self.0.file, ".done"))?
            .iter()
            .filter_map(|n| n.parse().ok())
            .collect();
        Ok((lines(&working)?, done))
    }

    // Остаток возвращается в очередь, и только потом рабочий файл удаляется.
    fn finish(&self, keep: &[String]) -> io::Result<()> {
        if !keep.is_empty() {
            let text = keep.join("\n") + "\n";
            let mut size = self.0.size.lock().unwrap();
            append(&self.0.file, &text)?;
            size.0 += keep.len();
            size.1 += text.len() as u64;
        }
        remove(&beside(&self.0.file, ".processing"))?;
        remove(&beside(&self.0.file, ".done"))
    }

    async fn replay(&self, writer: &Writer, gate: &Gate) -> io::Result<()> {
        let (todo, finished) = self.take()?;
        if todo.is_empty() {
            return Ok(());
        }
        let done = beside(&self.0.file, ".done");
        let (mut keep, mut sent, mut gone) = (Vec::new(), 0, 0);
        for (i, line) in todo.into_iter().enumerate() {
            if finished.contains(&i) {
                continue;
            }
            // Оборванную строку и заявку старше суток отбрасываем.
            let entry = serde_json::from_str::<Value>(&line).ok().filter(|e| {
                e["at"]
                    .as_f64()
                    .is_none_or(|at| now() as f64 - at <= TTL_MS as f64)
            });
            let verdict = match entry {
                Some(entry) => deliver(writer, gate, entry).await,
                None => Sent::Refused,
            };
            match verdict {
                Sent::Later => {
                    keep.push(line);
                    continue;
                }
                Sent::Done => sent += 1,
                Sent::Refused => gone += 1,
            }
            // Отметка до следующей записи: падение процесса повторит не больше одной.
            append(&done, &format!("{i}\n"))?;
        }
        self.finish(&keep)?;
        if sent > 0 || gone > 0 {
            println!(
                "очередь заявок: возвращено в CRM {sent}, отброшено {gone}, осталось {}",
                keep.len()
            );
        }
        Ok(())
    }
}

async fn deliver(writer: &Writer, gate: &Gate, entry: Value) -> Sent {
    // Ворота закрылись посреди разбора: остаток ждёт следующего раза.
    let Ok(permit) = gate.open.clone().try_read_owned() else {
        return Sent::Later;
    };
    if !*permit {
        return Sent::Later;
    }
    let result = writer
        .write(move |db, _| {
            let _permit = permit;
            let path = entry["path"].as_str().unwrap_or_default();
            // Тело без JSON в файле — null, при отправке Node превращал его в {}.
            let empty = json!({});
            let body = if entry["body"].is_null() {
                &empty
            } else {
                &entry["body"]
            };
            crm_core::lead_replay(db, path, body)
        })
        .await;
    match result {
        Ok(r) if (200..300).contains(&r.status) => Sent::Done,
        Ok(r) if r.status == 429 || r.status >= 500 => Sent::Later,
        Ok(_) => Sent::Refused,
        Err(e) => {
            eprintln!("Очередь заявок: {e}");
            Sent::Later
        }
    }
}

// Возврат: при старте, после открытия ворот и раз в 30 секунд, пока файл не пуст.
pub async fn run(leads: Leads, writer: Writer, gate: Gate, every: Duration) {
    let mut again = true;
    loop {
        if again || leads.pending() {
            // После сбоя диска рабочий файл цел: разбор продолжится в следующий раз.
            again = match leads.replay(&writer, &gate).await {
                Ok(()) => false,
                Err(e) => {
                    eprintln!("Очередь заявок: {e}");
                    true
                }
            };
        }
        tokio::select! {
            () = gate.reopened() => tokio::time::sleep(Duration::from_millis(500).min(every)).await,
            () = tokio::time::sleep(every) => {}
        }
    }
}
