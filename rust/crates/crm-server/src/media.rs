//! Файлы через API в Rust: вложения записей,
//! запись звонка и вложения сервиса и файл сообщения по
//! подписанной ссылке. Решение по доступу принимает снимок
//! базы (crm_core::media), здесь — диск, поток от сервиса и превью.
use crate::picture as image;
mod relay;
mod send;

use crate::native::{Native, conditional, reply};
use axum::{
    http::{HeaderMap, Method, header::*},
    response::Response,
};
use crm_core::{
    media::{NO_PREVIEW, NOT_FOUND_FILE, NOT_FOUND_RECORDING, Plan, Upload},
    routes::Request,
};
use futures_util::{FutureExt, future::Shared};
use send::{Options, fail, set};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{LazyLock, Mutex},
    time::Duration,
};

const SANDBOX: &str = "default-src 'none'; sandbox";
const PRIVATE: &str = "private, max-age=3600";
const SERVER_ERROR: &str = "Ошибка сервера";

impl Native {
    // Порядок, как у остальных чтений: остаток корзины, снимок, затем списание.
    pub(crate) async fn media(
        &self,
        method: &Method,
        headers: &HeaderMap,
        ip: String,
        request: Request,
        (rate, key): (crm_core::auth::Rate, Option<i64>),
    ) -> Response {
        let head = method == Method::HEAD;
        // Папка создаётся при запуске. Если её убрали на ходу, файлов нет.
        let Some(uploads) = crm_core::maintenance::upload_dir() else {
            return reply(crm_core::error(404, NOT_FOUND_FILE), head);
        };
        let wait = self.limit.take(&rate.bucket);
        if wait > 0. {
            return reply(crm_core::auth::JsonResponse::too_many(wait), head);
        }
        let (h, m) = (headers.clone(), method.clone());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let open = request.open_route();
        let plan = self
            .readers
            .read(move |db| request.media(db, &h, &ip, &m, now))
            .await
            .unwrap_or_else(|e| Plan::Reply(e.response()));
        if !open
            && let Some(id) = key
            && let Err(e) = self.touch(id, headers).await
        {
            return reply(e, head);
        }
        serve(plan, &uploads, headers, head).await
    }
}

async fn serve(plan: Plan, uploads: &Path, req: &HeaderMap, head: bool) -> Response {
    match plan {
        Plan::Reply(json) => reply(conditional(json, req), head),
        Plan::Upload {
            kind,
            stored,
            mime,
            filename,
        } => upload(kind, uploads, stored, mime, filename, req, head).await,
        Plan::Recording { url, user } => {
            if let Some(name) = url.strip_prefix(DEMO) {
                return demo_recording(name, req, head).await;
            }
            let slot = match relay::take(user) {
                Ok(slot) => slot,
                Err(refused) => return busy(refused, head),
            };
            relay::relay(
                slot,
                &url,
                req,
                head,
                relay::Relay {
                    not_found: NOT_FOUND_RECORDING,
                    kind: Box::new(|h| {
                        let ty = h
                            .get(CONTENT_TYPE)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default()
                            .split(';')
                            .next()
                            .unwrap_or_default()
                            .trim_matches(crm_core::space)
                            .to_lowercase();
                        let audio = ty.strip_prefix("audio/").is_some_and(|s| {
                            !s.is_empty()
                                && s.bytes().all(|b| {
                                    b.is_ascii_lowercase()
                                        || b.is_ascii_digit()
                                        || matches!(b, b'.' | b'+' | b'-')
                                })
                        });
                        let ty = if audio {
                            ty
                        } else {
                            "application/octet-stream".into()
                        };
                        (ty, "inline".into())
                    }),
                },
            )
            .await
        }
        Plan::File {
            url,
            mime,
            name,
            user,
        } => {
            if let Some(file) = url.strip_prefix(DEMO) {
                return demo_file(file, req, head).await;
            }
            let slot = match relay::take(user) {
                Ok(slot) => slot,
                Err(refused) => return busy(refused, head),
            };
            let safe = safe_type(&mime);
            relay::relay(
                slot,
                &url,
                req,
                head,
                relay::Relay {
                    not_found: NOT_FOUND_FILE,
                    kind: Box::new(move |_| {
                        let ty = if safe {
                            mime
                        } else {
                            "application/octet-stream".into()
                        };
                        let shown = if safe { "inline" } else { "attachment" };
                        (ty, send::disposition(shown, &name))
                    }),
                },
            )
            .await
        }
        Plan::Preview { url, id, n } => {
            if let Some(file) = url.strip_prefix(DEMO) {
                return demo_file(file, req, head).await;
            }
            comms_preview(uploads, url, id, n, req, head).await
        }
    }
}

fn busy((status, text): (u16, &str), head: bool) -> Response {
    let mut h = send::base();
    set(&mut h, RETRY_AFTER, relay::RETRY_AFTER);
    fail(status, text, h, head)
}

// SAFE_FILE_TYPE: что можно показать в браузере. SVG — нет: в нём бывает скрипт.
fn safe_type(mime: &str) -> bool {
    let Some((top, sub)) = mime.split_once('/') else {
        return false;
    };
    let word = |s: &str| {
        !s.is_empty()
            && s.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'+' | b'-')
            })
    };
    match top {
        "image" => matches!(
            sub,
            "png" | "jpeg" | "gif" | "webp" | "avif" | "bmp" | "heic" | "heif"
        ),
        "audio" => word(sub),
        "video" => sub == "mp4",
        "application" => sub == "pdf",
        _ => false,
    }
}

// --- файл из папки загрузок ---

// Чтение диска — вне потока сервера.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok()
}

// Ответ send с обработкой ошибки: обратный вызов маршрута (404 со своим текстом)
// или общий обработчик Express (500 «Ошибка сервера»).
async fn send_file(
    path: PathBuf,
    options: Options,
    h: HeaderMap,
    req: &HeaderMap,
    head: bool,
    on_error: (u16, &'static str),
) -> Response {
    let req = req.clone();
    let preset = h.clone();
    match blocking(move || send::file(&path, &options, h, &req, head)).await {
        Some(Ok(res)) => res,
        Some(Err(send::Failed(h))) => fail(on_error.0, on_error.1, h, head),
        None => fail(on_error.0, on_error.1, preset, head),
    }
}

async fn upload(
    kind: Upload,
    uploads: &Path,
    stored: String,
    mime: String,
    filename: String,
    req: &HeaderMap,
    head: bool,
) -> Response {
    let mut h = send::base();
    let path = uploads.join(&stored);
    let plain = Options {
        last_modified: true,
        deny_dots: false,
        disposition: None,
    };
    let crash = (500, SERVER_ERROR);
    match kind {
        Upload::View => {
            set(&mut h, CONTENT_TYPE, &mime);
            set(
                &mut h,
                CONTENT_DISPOSITION,
                &format!(
                    "inline; filename*=UTF-8''{}",
                    send::uri_component(&filename)
                ),
            );
            set(&mut h, CONTENT_SECURITY_POLICY, SANDBOX);
            set(&mut h, CACHE_CONTROL, PRIVATE);
            send_file(path, plain, h, req, head, crash).await
        }
        Upload::Download => {
            // res.download: имя — basename(filename || путь).
            let name = if filename.is_empty() {
                path.to_string_lossy().into_owned()
            } else {
                filename
            };
            let options = Options {
                disposition: Some(send::attachment(&name)),
                ..plain
            };
            send_file(path, options, h, req, head, crash).await
        }
        // Картинка своего скина: без права что-то исполнять;
        // файл пропал между чтением строки и отдачей — 404 обратного вызова маршрута.
        Upload::Skin => {
            set(&mut h, CONTENT_TYPE, &mime);
            set(&mut h, CONTENT_SECURITY_POLICY, SANDBOX);
            set(&mut h, CACHE_CONTROL, "private, no-cache");
            send_file(path, plain, h, req, head, (404, NOT_FOUND_FILE)).await
        }
        Upload::Public => {
            let ty = if mime.is_empty() {
                "application/octet-stream".into()
            } else {
                send::content_type(&mime)
            };
            set(&mut h, CONTENT_TYPE, &ty);
            set(
                &mut h,
                CONTENT_DISPOSITION,
                &send::disposition("attachment", &filename),
            );
            set(&mut h, CONTENT_SECURITY_POLICY, SANDBOX);
            let options = Options {
                last_modified: false,
                deny_dots: true,
                disposition: None,
            };
            send_file(path, options, h, req, head, (404, NOT_FOUND_FILE)).await
        }
        Upload::Preview => {
            // Превью рядом с оригиналом: у прежних вложений его делает первый показ.
            let preview = uploads.join(format!("{stored}.preview.jpg"));
            let exists = {
                let p = preview.clone();
                blocking(move || p.exists()).await.unwrap_or(false)
            };
            if !exists {
                let source = blocking(move || std::fs::read(path)).await;
                let Some(Ok(bytes)) = source else {
                    return fail(404, NOT_FOUND_FILE, h, head);
                };
                match image::make_preview(bytes).await {
                    Ok(jpeg) => {
                        let p = preview.clone();
                        let written = blocking(move || write_private(&p, &jpeg)).await;
                        if !matches!(written, Some(Ok(()))) {
                            return fail(404, NOT_FOUND_FILE, h, head);
                        }
                    }
                    Err(image::Failure::Busy) => {
                        set(&mut h, RETRY_AFTER, "5");
                        return fail(429, image::BUSY, h, head);
                    }
                    Err(image::Failure::Bad) => return fail(404, NOT_FOUND_FILE, h, head),
                }
            }
            set(&mut h, CONTENT_TYPE, "image/jpeg");
            set(&mut h, CONTENT_SECURITY_POLICY, SANDBOX);
            set(&mut h, CACHE_CONTROL, PRIVATE);
            send_file(preview, plain, h, req, head, crash).await
        }
    }
}

// writeFileSync с mode 0o600: права у нового файла, существующий перезаписывается.
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?
        .write_all(data)
}

// --- демо ---

const DEMO: &str = "demo:";

fn setting(name: &str) -> Option<String> {
    std::env::var(format!("TODAY_CRM_{name}"))
        .or_else(|_| std::env::var(format!("OPENCRM_{name}")))
        .ok()
        .filter(|s| !s.is_empty())
}

fn public_demo() -> bool {
    std::env::var("VITE_PUBLIC_DEMO").as_deref() == Ok("1")
}

// Имя по образцу: начало — буква или цифра, дальше до 63 знаков из букв, цифр, _ и -.
fn demo_name(name: &str, extensions: &[&str]) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let first = stem
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric());
    first
        && stem.len() <= 64
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && extensions.iter().any(|e| e.eq_ignore_ascii_case(ext))
}

// Файл есть в списке папки: readdirSync(dir).includes(name).
async fn listed(dir: PathBuf, name: &str) -> Option<PathBuf> {
    let name = name.to_owned();
    blocking(move || {
        let found = std::fs::read_dir(&dir)
            .ok()?
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_str() == Some(name.as_str()));
        found.then(|| dir.join(name))
    })
    .await
    .flatten()
}

fn demo_dir(name: &str, default: &str) -> PathBuf {
    std::path::absolute(setting(name).unwrap_or_else(|| default.into()))
        .unwrap_or_else(|_| default.into())
}

// sendDemo: файл из deploy/demo/recordings/ только в образе демо. Пределы потоков
// к нему не применяются: в демо все посетители — один гость.
async fn demo_recording(name: &str, req: &HeaderMap, head: bool) -> Response {
    let h = send::base();
    if !public_demo() || !demo_name(name, &["mp3", "ogg", "oga", "opus", "m4a", "wav"]) {
        return fail(404, NOT_FOUND_RECORDING, h, head);
    }
    let Some(path) = listed(demo_dir("DEMO_RECORDINGS", "deploy/demo/recordings"), name).await
    else {
        return fail(404, NOT_FOUND_RECORDING, h, head);
    };
    let mut h = h;
    set(&mut h, CACHE_CONTROL, "no-store");
    set(&mut h, CONTENT_SECURITY_POLICY, SANDBOX);
    set(&mut h, CONTENT_DISPOSITION, "inline");
    let options = Options {
        last_modified: true,
        deny_dots: true,
        disposition: None,
    };
    send_file(path, options, h, req, head, (404, NOT_FOUND_RECORDING)).await
}

// sendDemoFile: фото переписки из deploy/demo/files/ — и оригинал, и превью.
async fn demo_file(name: &str, req: &HeaderMap, head: bool) -> Response {
    let h = send::base();
    if !public_demo() || !demo_name(name, &["png", "jpg", "jpeg"]) {
        return fail(404, NOT_FOUND_FILE, h, head);
    }
    let Some(path) = listed(demo_dir("DEMO_FILES", "deploy/demo/files"), name).await else {
        return fail(404, NOT_FOUND_FILE, h, head);
    };
    let mut h = h;
    let png = name.to_ascii_lowercase().ends_with(".png");
    set(
        &mut h,
        CONTENT_TYPE,
        if png { "image/png" } else { "image/jpeg" },
    );
    set(&mut h, CONTENT_SECURITY_POLICY, SANDBOX);
    set(&mut h, CACHE_CONTROL, PRIVATE);
    let options = Options {
        last_modified: true,
        deny_dots: true,
        disposition: None,
    };
    send_file(path, options, h, req, head, (404, NOT_FOUND_FILE)).await
}

// --- превью фото от клиента ---
// Первый показ скачивает оригинал (до 15 МБ в память, свой предел на всю CRM:
// 4 скачивания разом, остальные ждут до 20 с), считает превью и кладёт его в
// <UPLOAD_DIR>/comms-previews/<запись>-<n>-<отпечаток>.jpg. Несколько первых показов
// одного фото разом — один запрос к сервису. Дальше — с диска.

const SOURCE_MAX: u64 = 15 * 1024 * 1024;
const DOWNLOADS: usize = 4;
const QUEUE_MAX: usize = 200;
const WAIT: Duration = Duration::from_secs(20);
// Скачивание оригинала целиком: место не держится минутами.
const DOWNLOAD: Duration = Duration::from_secs(60);
const BUSY_PREVIEW: &str = "Сервер занят подготовкой превью, повторите";

#[derive(Clone)]
struct Refused(u16, &'static str, bool);

type Job = Shared<Pin<Box<dyn Future<Output = Result<(), Refused>> + Send>>>;
static JOBS: LazyLock<Mutex<HashMap<PathBuf, Job>>> = LazyLock::new(Mutex::default);

struct Downloads {
    slots: std::sync::Arc<tokio::sync::Semaphore>,
    waiting: std::sync::atomic::AtomicUsize,
}
static DOWNLOAD_SLOTS: LazyLock<Downloads> = LazyLock::new(|| Downloads {
    slots: std::sync::Arc::new(tokio::sync::Semaphore::new(DOWNLOADS)),
    waiting: std::sync::atomic::AtomicUsize::new(0),
});

// takePreviewSlot: сразу, если свободно, иначе очередь до WAIT, дальше 503.
async fn download_slot() -> Result<tokio::sync::OwnedSemaphorePermit, Refused> {
    use std::sync::atomic::Ordering::AcqRel;
    let busy = Refused(503, BUSY_PREVIEW, true);
    let d = &*DOWNLOAD_SLOTS;
    if let Ok(permit) = d.slots.clone().try_acquire_owned() {
        return Ok(permit);
    }
    if d.waiting.fetch_add(1, AcqRel) >= QUEUE_MAX {
        d.waiting.fetch_sub(1, AcqRel);
        return Err(busy);
    }
    let got = tokio::time::timeout(WAIT, d.slots.clone().acquire_owned()).await;
    d.waiting.fetch_sub(1, AcqRel);
    match got {
        Ok(Ok(permit)) => Ok(permit),
        _ => Err(busy),
    }
}

// smallOriginal: оригинал в память, не больше SOURCE_MAX.
async fn small_original(raw: String) -> Result<Vec<u8>, Refused> {
    let _permit = download_slot().await?;
    let unavailable = Refused(502, relay::UNAVAILABLE, false);
    let late = Refused(504, relay::LATE, false);
    let no_preview = Refused(404, NO_PREVIEW, false);
    let work = async {
        let mut upstream = match relay::open(&raw, None).await {
            Ok(u) => u,
            Err(relay::Refused::Late) => return Err(late.clone()),
            Err(relay::Refused::Unavailable) => return Err(unavailable.clone()),
        };
        let status = upstream.status;
        let length = upstream
            .headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(crm_core::query::number);
        if status != 200 || length.is_some_and(|n| n.is_finite() && n > SOURCE_MAX as f64) {
            return Err(if matches!(status, 200 | 404 | 410) {
                no_preview.clone()
            } else {
                unavailable.clone()
            });
        }
        let mut data = Vec::new();
        loop {
            match tokio::time::timeout(relay::OUTBOUND, relay::chunk(&mut upstream.body)).await {
                Ok(None) => return Ok(data),
                Ok(Some(Ok(part))) => {
                    if (data.len() + part.len()) as u64 > SOURCE_MAX {
                        return Err(no_preview.clone());
                    }
                    data.extend_from_slice(&part);
                }
                Ok(Some(Err(()))) => return Err(unavailable.clone()),
                Err(_) => return Err(late.clone()),
            }
        }
    };
    // Срок скачивания обрывает запрос, как AbortController в Node: это 502.
    tokio::time::timeout(DOWNLOAD, work)
        .await
        .unwrap_or(Err(unavailable))
}

// savePreview: сначала во временный файл, потом переименование — соседний
// запрос не прочтёт половину файла.
async fn save_preview(raw: String, path: PathBuf) -> Result<(), Refused> {
    let source = small_original(raw).await?;
    let jpeg = match image::make_preview(source).await {
        Ok(jpeg) => jpeg,
        Err(image::Failure::Busy) => return Err(Refused(429, image::BUSY, true)),
        Err(image::Failure::Bad) => return Err(Refused(404, NO_PREVIEW, false)),
    };
    let saved = blocking(move || -> std::io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        let dir = path.parent().unwrap_or(Path::new("."));
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let mut temporary = path.clone().into_os_string();
        temporary.push(format!(".{}.{stamp}.tmp", std::process::id()));
        let temporary = PathBuf::from(temporary);
        write_private(&temporary, &jpeg)?;
        std::fs::rename(&temporary, &path)
    })
    .await;
    match saved {
        Some(Ok(())) => Ok(()),
        // Ошибка записи у Node уходит общему обработчику.
        _ => Err(Refused(500, SERVER_ERROR, false)),
    }
}

fn fingerprint(url: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(url.as_bytes())
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn comms_preview(
    uploads: &Path,
    url: String,
    id: i64,
    n: usize,
    req: &HeaderMap,
    head: bool,
) -> Response {
    let path = uploads
        .join("comms-previews")
        .join(format!("{id}-{n}-{}.jpg", fingerprint(&url)));
    let exists = {
        let p = path.clone();
        blocking(move || p.exists()).await.unwrap_or(false)
    };
    if !exists {
        let job = {
            let mut jobs = JOBS.lock().unwrap();
            jobs.entry(path.clone())
                .or_insert_with(|| {
                    // Работа идёт до конца и без ждущих: её результат нужен следующему показу.
                    // Запись снимается самой работой: при уходе всех ждущих она не застрянет.
                    let (key, target) = (path.clone(), path.clone());
                    let task = tokio::spawn(async move {
                        let result = save_preview(url, target).await;
                        JOBS.lock().unwrap().remove(&key);
                        result
                    });
                    async move { task.await.unwrap_or(Err(Refused(500, SERVER_ERROR, false))) }
                        .boxed()
                        .shared()
                })
                .clone()
        };
        if let Err(Refused(status, text, retry)) = job.await {
            let mut h = send::base();
            if retry {
                set(&mut h, RETRY_AFTER, relay::RETRY_AFTER);
            }
            return fail(status, text, h, head);
        }
    }
    let mut h = send::base();
    set(&mut h, CONTENT_TYPE, "image/jpeg");
    set(&mut h, CONTENT_SECURITY_POLICY, SANDBOX);
    set(&mut h, X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(&mut h, CACHE_CONTROL, PRIVATE);
    let options = Options {
        last_modified: true,
        deny_dots: true,
        disposition: None,
    };
    send_file(path, options, h, req, head, (404, NOT_FOUND_FILE)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_types_follow_node() {
        assert!(demo_name("call-1.MP3", &["mp3"]));
        assert!(!demo_name("-call.mp3", &["mp3"]));
        assert!(!demo_name("a.b.mp3", &["mp3"]));
        assert!(!demo_name(&format!("{}.mp3", "a".repeat(65)), &["mp3"]));
        assert!(safe_type("audio/ogg"));
        assert!(safe_type("application/pdf"));
        assert!(!safe_type("image/svg+xml"));
        assert!(!safe_type("audio/"));
        assert_eq!(fingerprint("x").len(), 12);
    }
}
