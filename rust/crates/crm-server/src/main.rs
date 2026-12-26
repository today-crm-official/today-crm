mod body;
mod budget;
mod child;
mod cli;
mod copy;
mod files;
mod front;
mod gate;
mod heavy;
mod hooks;
mod import;
mod jobs;
mod leads;
mod mcp;
mod media;
mod migration;
mod native;
#[cfg(test)]
mod node_answers;
mod picture;
mod queue;
mod search;
mod search_worker;
mod telegram;
mod updates;

use crm_core::rate::Limiter;
use front::{Access, Front};
use hyper_util::server::graceful::GracefulShutdown;
use std::{env, process::ExitCode, time::Duration};
use tokio::{
    net::TcpListener,
    process::Command,
    signal::unix::{SignalKind, signal},
    time::{Instant, sleep, timeout},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

// Папка загрузок и схема базы до первого запроса. Обновление старой базы идёт отдельным процессом: память, занятая
// им, возвращается системе, а остановка сервера не ждёт конца — каждый шаг транзакция, следующий запуск продолжит.
async fn prepare() -> Result<()> {
    crm_core::maintenance::create_upload_dir()?;
    let status = Command::new(env::current_exe()?)
        .arg("--schema")
        .arg(crm_core::db::file_path())
        .kill_on_drop(true)
        .status()
        .await?;
    if !status.success() {
        return Err("База не подготовлена".into());
    }
    Ok(())
}

// Опоздавший таймер значит, что поток занят: тяжёлым запросам пора отказывать.
async fn watch_lag(queue: queue::Queue) {
    let tick = Duration::from_millis(250);
    loop {
        let start = Instant::now();
        sleep(tick).await;
        if start.elapsed() > tick + Duration::from_secs(1) {
            queue.lag();
        }
    }
}

async fn work(connections: &GracefulShutdown) -> Result<()> {
    prepare().await?;
    let host = env::var("HOST").unwrap_or_default();
    let host = if host.is_empty() { "127.0.0.1" } else { &host };
    let port = env::var("PORT").unwrap_or_default();
    let port = match port.as_str() {
        "" | "0" => 3001,
        value => value.parse::<u16>()?,
    };
    let access = match env::var("TRUST_PROXY").unwrap_or_default().trim() {
        "" | "0" => Access::Direct,
        value if value.parse::<u32>().is_ok_and(|n| n > 0) => Access::Proxied(value.parse()?),
        _ => return Err("TRUST_PROXY должен быть числом прокси перед CRM".into()),
    };
    let portal = telegram::Portal::from_env()?;
    let listener = TcpListener::bind((host, port)).await?;
    let limit = Limiter::from_env();
    let gate = gate::Gate::default();
    let queue = queue::Queue::new();
    if limit.enabled() {
        tokio::spawn(watch_lag(queue.clone()));
    }
    let native = native::Native::open(limit, gate.clone(), queue, portal)
        .await
        .map_err(|e| format!("База не открылась: {e}"))?;
    if hooks::enabled() {
        hooks::start(native.writer(), gate);
    }
    native.spawn_jobs();
    println!("today CRM (Rust): http://{}", listener.local_addr()?);
    front::serve(listener, Front::new(access, native), connections).await?;
    Ok(())
}

async fn run() -> Result<()> {
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let connections = GracefulShutdown::new();
    let result = tokio::select! {
        biased;
        _ = term.recv() => Ok(()),
        _ = interrupt.recv() => Ok(()),
        result = work(&connections) => result,
    };
    // Даём начатым запросам завершиться, но не ждём весь срок долгого опроса.
    let _ = timeout(Duration::from_millis(500), connections.shutdown()).await;
    result
}

#[tokio::main(flavor = "current_thread")]
async fn serve_main() -> ExitCode {
    if let Err(error) = run().await {
        eprintln!("today-crm-server: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

// Режим --schema: готовит базу и выходит.
fn schema() -> Result<()> {
    let path = env::args_os()
        .nth(2)
        .ok_or("Укажите файл базы: --schema <путь>")?;
    for note in crm_core::schema::run(path.as_ref())? {
        println!("today-crm: {note}");
    }
    Ok(())
}

fn main() -> ExitCode {
    if let Some(
        mode @ ("--heavy" | "--search-worker" | "--import" | "--copy" | "--migrate" | "--image"
        | "--schema"),
    ) = env::args().nth(1).as_deref()
    {
        let result = match mode {
            "--search-worker" => search_worker::serve(),
            "--import" => import::worker(),
            "--copy" => copy::worker(),
            "--migrate" => migration::runner::worker(),
            "--image" => picture::worker(),
            "--schema" => schema().inspect_err(|e| eprintln!("today-crm-server: {e}")),
            _ => heavy::worker(),
        };
        return if result.is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    // Служебные команды словами: backup, healthcheck и другие (cli.rs).
    match cli::run() {
        cli::Next::Done(code) => code,
        cli::Next::Serve => serve_main(),
    }
}
