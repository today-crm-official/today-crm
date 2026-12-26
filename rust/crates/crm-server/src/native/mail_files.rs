//! Вложение письма от почтового мостика: POST /api/v1/messages/:id/files.
//! Порядок: частота, ключ и его подключение до
//! тела, место под большое тело, приём, письмо, имя, повтор того же файла, пересохранение
//! картинки, диск и строка.
use super::upload::{
    Received, after_body, blocking, clean, crowded, discard, early, encoded, length, put, receive,
    reserve,
};
use super::*;
use axum::extract::Request;
use crm_core::{
    api,
    comms::mail_files::{self as files, Check, Raw, Stored},
    error, uploads,
};
use tokio::sync::Semaphore;

// Тела больше мегабайта: три разом на весь маршрут, как BIG_BODIES_MAX. Ведро ключа пускает
// 30 запросов сразу, и без предела они заняли бы 450 МБ.
const BIG_BODY: usize = 1024 * 1024;
static BIG: Semaphore = Semaphore::const_new(3);

impl Native {
    pub(crate) async fn mail_file(&self, req: &mut Request, access: Access) -> Option<Response> {
        if req.method() != Method::POST {
            return None;
        }
        let path = req.uri().path().to_owned();
        let letter = files::route(&path)?;
        let (readers, writer) = (self.readers.clone(), self.writer.clone());
        let h = req.headers();
        let ip = client_ip(h, access)?;
        let len = length(h);
        let Some(dir) = crm_core::maintenance::upload_dir() else {
            return early(error(500, "Ошибка сервера"));
        };
        if let Some(r) = site(h).or_else(|| encoded(h)) {
            return early(r);
        }
        let (headers, limit) = (h.clone(), self.limit.clone());
        // Проверки ключей идут по одной: место в корзине списано до следующей.
        let probe = self.key_probe.clone().lock_owned().await;
        let checked = readers
            .read(move |db| {
                let (bucket, due, link) = api::mail_file(db, &headers, &path, &ip)?;
                let wait = limit.take(&bucket);
                drop(probe);
                Ok((wait, due, link))
            })
            .await;
        let (wait, due, link) = match checked {
            Ok(checked) => checked,
            Err(e) => return early(e.response()),
        };
        if wait > 0. {
            return early(JsonResponse::too_many(wait));
        }
        // Событие мостика не ждёт конца загрузки: отказ сразу, мостик повторит сам.
        let Some(permit) = self.gate.open.clone().try_read_owned().ok().filter(|v| **v) else {
            return early(self.gate.busy());
        };
        if let Some(key) = due {
            let touched = writer
                .write(move |db, _| crm_core::auth::touch(db, key).map(|()| permit))
                .await;
            if let Err(e) = touched {
                return early(e.response());
            }
        } else {
            drop(permit);
        }
        let link = match link {
            Ok(link) => link,
            Err(r) => return early(r),
        };
        let big = if len.is_none_or(|n| n > BIG_BODY) {
            match BIG.try_acquire() {
                Ok(slot) => Some(slot),
                Err(_) => return early(crowded()),
            }
        } else {
            None
        };
        let Some(memory) = reserve(len, uploads::LIMIT) else {
            return early(crowded());
        };
        if len.is_some_and(|n| n > uploads::LIMIT) {
            return after_body(req, error(413, files::TOO_LARGE)).await;
        }
        let r = match receive(req, uploads::LIMIT, len).await {
            Received::Bytes(bytes) => self
                .take_file(req.headers(), (readers, writer, dir), (letter, link), bytes)
                .await
                .unwrap_or_else(|r| r),
            Received::TooLarge => error(413, files::TOO_LARGE),
            Received::Failed => error(400, "Тело запроса не получено"),
        };
        drop((big, memory));
        Some(reply(r, false))
    }

    async fn take_file(
        &self,
        h: &HeaderMap,
        (readers, writer, dir): (Readers, Writer, std::path::PathBuf),
        (letter, link): (i64, files::Mailbox),
        bytes: Vec<u8>,
    ) -> Result<JsonResponse, JsonResponse> {
        let refused = readers
            .read(move |db| files::find(db, letter, link))
            .await
            .map_err(|e| e.response())?;
        if let Some(r) = refused {
            return Err(r);
        }
        if bytes.is_empty() {
            return Err(error(400, files::EMPTY));
        }
        let filename = uploads::upload_name(uploads::header_text(h, "x-file-name").as_deref())
            .ok_or_else(|| error(400, uploads::BAD_NAME))?;
        // Отпечаток 15 МБ считается заметное время: не на потоке соединений.
        let (raw, bytes) = blocking(move || {
            let raw = Raw {
                letter,
                link,
                key: files::raw_key(&filename, &bytes),
                size: bytes.len(),
                filename,
            };
            (raw, bytes)
        })
        .await
        .ok_or_else(|| error(500, "Ошибка сервера"))?;
        let ask = raw.clone();
        let check = readers
            .read(move |db| files::check(db, &ask))
            .await
            .map_err(|e| e.response())?;
        match check {
            Check::New => {}
            Check::Refused(r) | Check::Known(r, None) => return Ok(r),
            Check::Known(r, Some(file)) => {
                let (permit, _) = self.gate_permit().await?;
                writer
                    .write(move |db, _| files::remember(db, &raw, file).map(|()| permit))
                    .await
                    .map_err(|e| e.response())?;
                return Ok(r);
            }
        }
        let hint = uploads::header_text(h, "x-file-type");
        let file = clean(bytes, hint.as_deref()).await?;
        let (permit, mark) = self.gate_permit().await?;
        let (size, mime) = (file.body.len(), file.mime);
        let stored = put(dir.clone(), file.body, file.preview).await?;
        let (name, live) = (stored.clone(), self.gate.live.clone());
        let written = writer
            .write_then(
                move |db, _| {
                    let stored = Stored {
                        mime: &mime,
                        size,
                        name: &name,
                    };
                    Ok((files::attach(db, &raw, &stored)?, permit))
                },
                // Событие ждущим вкладкам — только после COMMIT.
                move |((r, _), _)| {
                    for event in &r.comms {
                        live.publish(event);
                    }
                },
            )
            .await;
        let (mut r, kept) = match written {
            Ok(((r, kept), _)) => (r, kept),
            Err(e) => (e.response(), false),
        };
        if !kept {
            discard(dir, stored).await;
        }
        if let Some(mark) = mark {
            r.headers.entry("x-writing").or_insert_with(|| mark.into());
        }
        Ok(r)
    }
}
