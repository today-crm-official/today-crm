//! Свой скин сотрудника: PUT и DELETE /api/me/custom-skin.
//! Порядок как в Express: вход, одна загрузка за раз, тело, разбор набора, картинки,
//! запись строки, удаление прежних файлов. С ключом скин только читается.
use super::upload::{
    Received, after_body, crowded, early, encoded, length, octet, random_hex, receive, reserve,
    write_new,
};
use super::*;
use crate::picture;
use axum::extract::Request;
use crm_core::{error, skins};
use std::{
    collections::HashSet,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

// Express отвечает так на тело больше предела по всем адресам, кроме точного своего.
const TOO_LARGE: &str = "Запрос больше 1 МБ: сократите текст или отправьте данные частями";

// uploading из маршрута Node: у сотрудника одна загрузка за раз.
static UPLOADING: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Mutex::default);
struct Uploading(i64);
impl Drop for Uploading {
    fn drop(&mut self) {
        UPLOADING.lock().unwrap().remove(&self.0);
    }
}
fn uploading(user: i64) -> bool {
    UPLOADING.lock().unwrap().contains(&user)
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

// removeFiles: файла уже нет — ничего.
async fn remove(dir: PathBuf, names: Vec<String>) {
    let _ = blocking(move || {
        for name in names {
            let _ = std::fs::remove_file(dir.join(name));
        }
    })
    .await;
}

impl Native {
    pub(crate) async fn skin(&self, req: &mut Request, access: Access) -> Option<Response> {
        let path = req.uri().path().to_owned();
        if !matches!(
            path.as_str(),
            "/api/me/custom-skin" | "/api/me/custom-skin/"
        ) {
            return None;
        }
        let put = match *req.method() {
            Method::PUT => true,
            Method::DELETE => false,
            _ => return None,
        };
        let (readers, writer) = (self.readers.clone(), self.writer.clone());
        let h = req.headers();
        let ip = client_ip(h, access)?;
        if let Some(r) = site(h).or_else(|| encoded(h).filter(|_| put)) {
            return early(r);
        }
        let (rate, key) = match self.rate(h, &path, &ip, false).await {
            Ok(choice) => choice,
            Err(response) => return Some(response),
        };
        let wait = self.limit.take(&rate.bucket);
        if wait > 0. {
            return early(JsonResponse::too_many(wait));
        }
        if let Err(r) = self.gate_permit().await {
            return early(r);
        }
        let h = req.headers();
        let octet = octet(h);
        let len = if put { length(h) } else { None };
        let _memory = if put {
            let Some(memory) = reserve(len, skins::BODY_MAX) else {
                return early(crowded());
            };
            Some(memory)
        } else {
            None
        };
        let (headers, at, addr, method) =
            (h.clone(), path.clone(), ip.clone(), req.method().clone());
        let admitted = readers
            .read(move |db| skins::admit(db, &headers, &at, &addr, &method))
            .await;
        if let Some(id) = key
            && let Err(e) = self.touch(id, req.headers()).await
        {
            return early(e);
        }
        let user = match admitted {
            Ok(Ok(user)) => user,
            Ok(Err(r)) => return early(r),
            Err(e) => return early(e.response()),
        };
        let Some(uploads) = crm_core::maintenance::upload_dir() else {
            return early(error(500, "Ошибка сервера"));
        };
        if !put {
            return Some(reply(self.drop_skin(writer, uploads, user).await, false));
        }
        if uploading(user) {
            let mut r = error(429, skins::BUSY);
            r.headers.insert("retry-after", "5".into());
            return early(r);
        }
        let too_large = || {
            error(
                413,
                if path == "/api/me/custom-skin" {
                    skins::TOO_LARGE
                } else {
                    TOO_LARGE
                },
            )
        };
        if len.is_some_and(|n| n > skins::BODY_MAX) {
            return after_body(req, too_large()).await;
        }
        let bytes = match receive(req, skins::BODY_MAX, len).await {
            Received::Bytes(b) => b,
            Received::TooLarge => {
                return Some(reply(too_large(), false));
            }
            Received::Failed => {
                return Some(reply(error(400, "Тело запроса не получено"), false));
            }
        };
        let bytes = if octet { bytes } else { Vec::new() };
        let bundle = match skins::read(&bytes) {
            skins::Read::Bad(message) => return Some(reply(error(400, &message), false)),
            skins::Read::Bundle(b) => b,
        };
        // Вторая проверка — как в Node: две загрузки могли пройти первую разом.
        let _busy = {
            let mut set = UPLOADING.lock().unwrap();
            if !set.insert(user) {
                return Some(reply(error(429, skins::BUSY), false));
            }
            Uploading(user)
        };
        Some(reply(
            self.save_skin(writer, uploads, user, bundle, bytes).await,
            false,
        ))
    }

    async fn drop_skin(
        &self,
        writer: crm_core::db::Writer,
        uploads: PathBuf,
        user: i64,
    ) -> JsonResponse {
        let (permit, mark) = match self.gate_permit().await {
            Ok(p) => p,
            Err(r) => return r,
        };
        let result = writer.write(move |db, _| skins::delete(db, user)).await;
        drop(permit);
        let mut r = match result {
            Ok(old) => {
                remove(dir_of(&uploads, user), old).await;
                JsonResponse::new(200, r#"{"skin":null}"#.into())
            }
            Err(e) => e.response(),
        };
        if let Some(mark) = mark {
            r.headers.entry("x-writing").or_insert_with(|| mark.into());
        }
        r
    }

    // saveSkin: картинки пересохраняются и пишутся под новыми именами; любая ошибка
    // стирает новые файлы. Прежние файлы стираются после записи строки.
    async fn save_skin(
        &self,
        writer: crm_core::db::Writer,
        uploads: PathBuf,
        user: i64,
        bundle: skins::Bundle,
        bytes: Vec<u8>,
    ) -> JsonResponse {
        let dir = dir_of(&uploads, user);
        let mut stored: Vec<(String, String)> = Vec::new();
        let failed = |stored: Vec<(String, String)>, r: JsonResponse| {
            let dir = dir.clone();
            async move {
                remove(dir, stored.into_iter().map(|(_, f)| f).collect()).await;
                r
            }
        };
        let made = {
            let d = dir.clone();
            blocking(move || {
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(d)
            })
            .await
        };
        if !matches!(made, Some(Ok(()))) {
            return error(400, skins::BAD_IMAGE);
        }
        let bytes = Arc::new(bytes);
        for (name, range) in bundle.files {
            let part = Arc::new(bytes[range].to_vec());
            let clean = match picture::clean(part).await {
                Ok(c) => c,
                Err(picture::Failure::Busy) => {
                    let mut r = error(429, picture::BUSY);
                    r.headers.insert("retry-after", "5".into());
                    return failed(stored, r).await;
                }
                Err(picture::Failure::Bad) => {
                    return failed(stored, error(400, skins::BAD_IMAGE)).await;
                }
            };
            // PNG остаётся PNG, JPEG — JPEG: тип определяет имя в скине.
            let want = if skins::image_name(&name) {
                "image/png"
            } else {
                "image/jpeg"
            };
            if clean.mime != want {
                return failed(stored, error(400, skins::BAD_IMAGE)).await;
            }
            let file = random_hex(16);
            let (d, f) = (dir.clone(), file.clone());
            let written = blocking(move || write_new(&d.join(f), &clean.buffer)).await;
            if !matches!(written, Some(Ok(()))) {
                return failed(stored, error(400, skins::BAD_IMAGE)).await;
            }
            stored.push((name, file));
        }
        let (permit, mark) = match self.gate_permit().await {
            Ok(p) => p,
            Err(r) => return failed(stored, r).await,
        };
        let (skin, files) = (bundle.skin.clone(), stored.clone());
        let result = writer
            .write(move |db, _| skins::save(db, user, &skin, &files))
            .await;
        drop(permit);
        let mut r = match result {
            Ok(old) => {
                remove(dir.clone(), old).await;
                skins::saved(&bundle.skin)
            }
            // База не приняла запись — новые файлы не должны остаться на диске.
            Err(e) => failed(stored, e.response()).await,
        };
        if let Some(mark) = mark {
            r.headers.entry("x-writing").or_insert_with(|| mark.into());
        }
        r
    }
}

fn dir_of(uploads: &Path, user: i64) -> PathBuf {
    uploads.join("skins").join(user.to_string())
}
