//! Большая запись в дочернем процессе: память возвращается системе, а по сроку процесс
//! можно убить. Его незаконченную транзакцию откатит SQLite.
use serde::{Serialize, de::DeserializeOwned};
use std::{env, io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

pub enum Stop {
    Timeout,
    Failed(String),
}
impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Self {
        Self::Failed(e.to_string())
    }
}

pub async fn run<J: Serialize, A: DeserializeOwned>(
    mode: &str,
    job: &J,
    limit: Duration,
) -> Result<A, Stop> {
    let mut child = Command::new(env::current_exe()?)
        .arg(mode)
        // Карта базы съела бы предел памяти процесса.
        .env("SQLITE_MMAP_MB", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let work = async {
        let input = serde_json::to_vec(job)?;
        child.stdin.take().unwrap().write_all(&input).await?;
        let mut out = Vec::new();
        child.stdout.take().unwrap().read_to_end(&mut out).await?;
        let status = child.wait().await?;
        if !status.success() {
            return Err(io::Error::other(format!("дочерний процесс: {status}")));
        }
        Ok::<A, io::Error>(serde_json::from_slice(&out)?)
    };
    match timeout(limit, work).await {
        Ok(done) => Ok(done?),
        Err(_) => {
            // Ждём выхода: до него база заблокирована.
            let _ = child.kill().await;
            Err(Stop::Timeout)
        }
    }
}

/// Сторона дочернего процесса. alive — жив ли сервер, который ждёт итог: без него
/// записывать уже нечего.
pub fn worker<J: DeserializeOwned, A: Serialize>(
    budget: crate::budget::Work,
    work: impl FnOnce(J, Box<dyn FnOnce() -> bool>) -> A,
) -> crate::Result<()> {
    crate::budget::install(budget)?;
    let parent = std::os::unix::process::parent_id();
    let job = serde_json::from_reader(io::stdin().lock())?;
    let alive = move || std::os::unix::process::parent_id() == parent;
    serde_json::to_writer(io::stdout().lock(), &work(job, Box::new(alive)))?;
    Ok(())
}
