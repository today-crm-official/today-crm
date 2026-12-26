//! Сжатие PNG в JPEG: по одному файлу с паузой 300 мс,
//! «Сжать сейчас» из «Обслуживания» и таймер на заданный день и час по Москве.
//! Новый файл и превью пишутся рядом, строка вложения меняется, старый файл
//! стирается только после этого; при ошибке остаётся как было.
use super::permit;
use crate::{
    gate::Gate,
    native::{random_hex, write_new},
    picture,
};
use crm_core::{
    db::Writer,
    maintenance::{
        self,
        compress::{self, Png, Summary},
    },
};
use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::time::sleep;

const PAUSE: Duration = Duration::from_millis(300);
// Настройки меняет администратор: таймер перечитывает их раз в минуту.
const RECHECK: Duration = Duration::from_secs(60);

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

async fn remove(dir: PathBuf, names: Vec<String>) {
    let _ = blocking(move || {
        for name in names {
            let _ = std::fs::remove_file(dir.join(name));
        }
    })
    .await;
}

// «Сжать сейчас»: место прогона уже занял маршрут (409 «Сжатие уже идёт»).
pub(super) async fn on_demand(writer: Writer, _gate: Gate) {
    loop {
        compress::RUN.notified().await;
        if let Err(e) = run(&writer).await {
            eprintln!("сжатие PNG не прошло: {e}");
        }
    }
}

// scheduleCompress: ближайший запуск по текущим настройкам; в срок — прогон, если
// сжатие включено и не идёт загрузка таблицы, затем следующий срок.
pub(super) async fn weekly(writer: Writer, gate: Gate) {
    loop {
        let settings = writer.write(|db, _| compress::settings(db)).await;
        let Ok(settings) = settings else {
            sleep(RECHECK).await;
            continue;
        };
        let target = compress::next_at(settings, now_ms());
        let wait = Duration::from_millis((target - now_ms()).max(0) as u64).min(RECHECK);
        tokio::select! {
            () = sleep(wait) => {}
            () = compress::REPLAN.notified() => continue,
        }
        if now_ms() < target {
            continue;
        }
        let on = writer
            .write(|db, _| compress::settings(db))
            .await
            .is_ok_and(|s| s.enabled);
        if !on || permit(&gate).is_none() {
            continue;
        }
        if compress::RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            println!(r#"сжатие PNG: {{"busy":true}}"#);
            continue;
        }
        match run(&writer).await {
            Ok(summary) => println!("сжатие PNG: {summary}"),
            Err(e) => eprintln!("сжатие PNG не прошло: {e}"),
        }
    }
}

enum Step {
    Done(u64),
    Alpha,
    Bigger,
    Failed,
}

// compressPngs: место прогона уже занято. Итог — JSON из app_settings.
async fn run(writer: &Writer) -> Result<String, crm_core::db::Error> {
    let started = now_ms();
    let mut summary = Summary::default();
    let rows = writer.write(|db, _| compress::pngs(db)).await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(e) => {
            compress::RUNNING.store(false, Ordering::Release);
            return Err(e);
        }
    };
    let dir = maintenance::upload_dir();
    for png in rows {
        let step = match &dir {
            Some(dir) => one(writer, dir, &png).await,
            None => Step::Failed,
        };
        match step {
            Step::Alpha => {
                summary.skipped_alpha += 1;
                continue;
            }
            Step::Bigger => {
                summary.skipped_bigger += 1;
                continue;
            }
            Step::Done(saved) => {
                summary.files += 1;
                summary.saved_bytes += saved;
            }
            Step::Failed => summary.failed += 1,
        }
        sleep(PAUSE).await;
    }
    compress::RUNNING.store(false, Ordering::Release);
    writer
        .write(move |db, _| compress::finish(db, started, now_ms(), &summary))
        .await
}

async fn one(writer: &Writer, dir: &std::path::Path, png: &Png) -> Step {
    let Some(old) = png.stored.clone() else {
        return Step::Failed;
    };
    let path = dir.join(&old);
    let Some(Ok(source)) = blocking(move || std::fs::read(path)).await else {
        return Step::Failed;
    };
    let size = source.len();
    let Ok(out) = picture::png_to_jpeg(Arc::new(source)).await else {
        return Step::Failed;
    };
    if out.skip_alpha {
        return Step::Alpha;
    }
    if out.buffer.len() >= size {
        return Step::Bigger;
    }
    let stored = format!("{}.jpg", random_hex(16));
    let preview = format!("{stored}.preview.jpg");
    let (d, name, len) = (dir.to_owned(), stored.clone(), out.buffer.len());
    let (p, preview_bytes) = (preview.clone(), out.preview);
    let buffer = out.buffer;
    let written = blocking(move || {
        let mut written = Vec::new();
        if write_new(&d.join(&name), &buffer).is_err() {
            return Err(written);
        }
        written.push(name);
        if !preview_bytes.is_empty() {
            if write_new(&d.join(&p), &preview_bytes).is_err() {
                return Err(written);
            }
            written.push(p);
        }
        Ok(written)
    })
    .await;
    let written = match written {
        Some(Ok(w)) => w,
        Some(Err(w)) => {
            remove(dir.to_owned(), w).await;
            return Step::Failed;
        }
        None => return Step::Failed,
    };
    let (row, file) = (
        Png {
            id: png.id,
            filename: png.filename.clone(),
            stored: png.stored.clone(),
        },
        stored.clone(),
    );
    let changed = writer
        .write(move |db, _| compress::swap(db, &row, &file, len))
        .await;
    if !matches!(changed, Ok(true)) {
        remove(dir.to_owned(), written).await;
        return Step::Failed;
    }
    remove(dir.to_owned(), vec![format!("{old}.preview.jpg"), old]).await;
    Step::Done((size - len) as u64)
}
