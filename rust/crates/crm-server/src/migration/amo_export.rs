//! Выгрузка из ОМА в папку задания. Только чтение. Файлы:
//! account, users, pipeline, custom_fields, leads, contacts, companies, notes, tasks, events
//! (.json), files/<id примечания>, files_failed.json, files_retry.json, summary.json.
//!
//! Продолжение: готовый JSON шага не запрашивается заново, лежащий в files/ файл не качается.
//! Непринятый токен идёт наружу. Сбои скачивания делятся по причине:
//! - окончательные (404 и 410, запрет, чужой хост, предел размера, нет ссылки) → files_failed.json,
//!   при продолжении не спрашиваются (кроме soft и сбоев прежних правил, см. FILES_VERSION);
//! - временные (сеть, срок, 429 и 5xx после всех попыток, обрыв) → files_retry.json, продолжение
//!   качает их снова.
//!
//! 401/403 на одном файле: токен проверяется запросом аккаунта. Аккаунт отвечает — нет доступа к
//! самому файлу; тоже отказывает — это токен, ошибка идёт наружу.
//! Ошибка диска CRM останавливает выгрузку сразу. Место проверяется перед каждым файлом: после него
//! на диске должен остаться запас (disk_reserve). FILE_OUTAGE_AFTER временных сбоев подряд —
//! источник лежит: выгрузка обрывается без summary.json, оба списка остаются на диске.
use super::{
    amo_client::{AmoClient, FileRef, Pages},
    bitrix_client::BitrixClient,
    bitrix_export::file_link,
    disk::{self, ArrayFile, Look},
    error::{Cancel, Error, Failure, Result},
    js,
};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    env, fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const FILE_OUTAGE_AFTER: usize = 20;
/// Её несут files_failed.json и summary.json: сбой прежней версии спрашивается снова.
pub use crm_core::migration::csv::FILES_VERSION;
pub const MAX_FILE_BYTES: u64 = 200 * 1024 * 1024;
const TOKEN_CHECK: Duration = Duration::from_secs(60);
const GB: u64 = 1024 * 1024 * 1024;
const MB: u64 = 1024 * 1024;
pub const ENTITIES: [&str; 3] = ["leads", "contacts", "companies"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Files {
    /// Без вложений закрытых сделок.
    Open,
    All,
    None,
}

/// Ход выгрузки. done и total есть только у шага files.
#[derive(Clone, Copy, Debug)]
pub struct Progress<'a> {
    pub step: &'a str,
    pub done: Option<usize>,
    pub total: Option<usize>,
}

pub struct Options<'a> {
    pub files: Files,
    pub progress: &'a (dyn Fn(Progress<'_>) + Send + Sync),
    /// Свободное место папки, байт (disk::free_space).
    pub free: &'a (dyn Fn(&Path) -> io::Result<u64> + Send + Sync),
    pub max_file_bytes: u64,
    /// Обзор источника из задания. Битрикс24 без него спросит обзор заново.
    pub overview: Option<&'a Value>,
    /// Уже выгруженные контакты и компании (номера записей текстом): выгрузка «без сделок» их
    /// пропускает.
    pub skip_contacts: Option<&'a HashSet<String>>,
    pub skip_companies: Option<&'a HashSet<String>>,
}
impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            files: Files::Open,
            progress: &|_| (),
            free: &disk::free_space,
            max_file_bytes: MAX_FILE_BYTES,
            overview: None,
            skip_contacts: None,
            skip_companies: None,
        }
    }
}

fn size_text(bytes: u64) -> String {
    if bytes >= GB {
        // toFixed(1): половина округляется вверх
        let tenths = (u128::from(bytes) * 20 + u128::from(GB)) / (u128::from(GB) * 2);
        return format!("{},{} ГБ", tenths / 10, tenths % 10);
    }
    format!("{} МБ", bytes.div_ceil(MB))
}

/// Запас места, который выгрузка оставляет на диске (там же база и вложения): 1 ГБ.
/// MIGRATION_DISK_RESERVE_MB — другой запас в МБ.
pub fn disk_reserve() -> u64 {
    reserve(env::var("MIGRATION_DISK_RESERVE_MB").ok().as_deref())
}
// parseInt: пробелы и хвост после цифр не мешают, без цифр и меньше нуля — запас по умолчанию.
fn reserve(raw: Option<&str>) -> u64 {
    let text = raw.unwrap_or_default().trim_start_matches(crm_core::space);
    let text = text.strip_prefix('+').unwrap_or(text);
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    text[..end]
        .parse::<u64>()
        .ok()
        .and_then(|mb| mb.checked_mul(MB))
        .unwrap_or(GB)
}

fn check_space(options: &Options<'_>, dir: &Path, bytes: u64) -> Result<()> {
    let free = (options.free)(dir)?;
    let need = bytes.saturating_add(disk_reserve());
    if free >= need {
        return Ok(());
    }
    Err(Error::Disk {
        text: format!(
            "Выгрузка остановилась: на диске CRM мало места (свободно {}, для следующего файла с запасом нужно {}). \
             Освободите место и повторите выгрузку: она продолжится с того же места",
            size_text(free),
            size_text(need)
        ),
        code: "ENOSPC".into(),
    })
}

/// Уникальные номера по возрастанию.
fn sorted_unique(ids: impl IntoIterator<Item = Value>) -> Vec<Value> {
    let mut seen = HashSet::new();
    let mut out: Vec<(f64, Value)> = ids
        .into_iter()
        .filter(|id| seen.insert(js::compact(id)))
        .map(|id| {
            (
                Some(js::number(&id)).filter(|n| !n.is_nan()).unwrap_or(0.),
                id,
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out.into_iter().map(|(_, id)| id).collect()
}

// --- шаги ---

/// Папка выгрузки и её шаги: готовый файл читается, иначе шаг считается и сохраняется.
pub struct Steps<'a> {
    pub dir: &'a Path,
    pub options: &'a Options<'a>,
    pub cancel: &'a Cancel,
}
impl<'a> Steps<'a> {
    pub async fn open(dir: &'a Path, options: &'a Options<'a>, cancel: &'a Cancel) -> Result<Self> {
        cancel.check()?;
        disk::prepare(dir).await?;
        Ok(Self {
            dir,
            options,
            cancel,
        })
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.json"))
    }
    /// Отмена проверяется на каждом сообщении о ходе, как в Node.
    fn tell(&self, step: &str, at: Option<(usize, usize)>) -> Result<()> {
        self.cancel.check()?;
        (self.options.progress)(Progress {
            step,
            done: at.map(|x| x.0),
            total: at.map(|x| x.1),
        });
        Ok(())
    }
    pub async fn run(
        &self,
        name: &str,
        work: impl Future<Output = Result<Value>>,
    ) -> Result<Value> {
        if let Some(ready) = disk::read(self.path(name)).await? {
            return Ok(ready);
        }
        self.tell(name, None)?;
        let data = work.await?;
        disk::write(self.path(name), data, Look::Pretty).await
    }
    /// Готовый массив записей; None — его нет, запись начинается.
    pub async fn array<T: Send + 'static>(
        &self,
        name: &str,
        project: fn(Value) -> T,
    ) -> Result<std::result::Result<Vec<T>, ArrayFile>> {
        if let Some(ready) = disk::read_array(self.path(name), project).await? {
            return Ok(Ok(ready));
        }
        self.tell(name, None)?;
        Ok(Err(ArrayFile::create(self.path(name)).await?))
    }
}

fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn embedded<'a>(record: &'a Value, key: &str) -> impl Iterator<Item = Value> + use<'a> {
    items(&record["_embedded"][key])
        .iter()
        .map(|x| x["id"].clone())
}
fn ids(records: &Value) -> Vec<Value> {
    items(records).iter().map(|x| x["id"].clone()).collect()
}
fn field(v: &Value, key: &str) -> Option<Value> {
    v.get(key).cloned()
}

// --- обзор ---

/// Название аккаунта, сотрудники и воронки для экрана выбора.
pub async fn overview(client: &AmoClient) -> Result<Value> {
    let account = client.get("/api/v4/account", &[]).await?;
    let users = list(client.pages("/api/v4/users", "users", vec![], 250)).await?;
    let data = client.get("/api/v4/leads/pipelines", &[]).await?;
    let text = |key: &str| js::coalesce(&account[key], &json!("")).clone();
    let users: Vec<_> = items(&users)
        .iter()
        .map(|u| {
            js::object([
                ("id", field(u, "id")),
                ("name", field(u, "name")),
                ("email", field(u, "email")),
            ])
        })
        .collect();
    let pipelines: Vec<_> = items(&data["_embedded"]["pipelines"])
        .iter()
        .map(|p| {
            js::object([
                ("id", field(p, "id")),
                ("name", field(p, "name")),
                ("archived", Some(js::truthy(&p["is_archive"]).into())),
            ])
        })
        .collect();
    Ok(json!({
        "account": {"name": text("name"), "subdomain": text("subdomain")},
        "users": users,
        "pipelines": pipelines,
    }))
}

/// Число сделок воронки. Сделки только считаются: воронка бывает на десятки тысяч.
pub async fn count(client: &AmoClient, pipeline: i64) -> Result<u64> {
    let params = vec![("filter[pipeline_id]", pipeline.into())];
    let mut pages = client.pages("/api/v4/leads", "leads", params, 250);
    let mut count = 0;
    while let Some(page) = pages.next().await? {
        count += page.iter().filter(|lead| js::truthy(lead)).count() as u64;
    }
    Ok(count)
}

async fn list(pages: Pages<'_>) -> Result<Value> {
    pages.all().await.map(Value::Array)
}

// --- общие шаги воронки и «без сделок» ---

struct Common {
    drive: Option<String>,
    fields: Value,
}
async fn common(client: &AmoClient, steps: &Steps<'_>) -> Result<Common> {
    let account = steps
        .run("account", async {
            let with = [("with", "task_types,drive_url".into())];
            let a = client.get("/api/v4/account", &with).await?;
            Ok(json!({
                "task_types": js::coalesce(&a["_embedded"]["task_types"], &json!([])),
                "drive_url": a["drive_url"],
            }))
        })
        .await?;
    steps
        .run(
            "users",
            list(client.pages("/api/v4/users", "users", vec![], 250)),
        )
        .await?;
    let fields = steps
        .run("custom_fields", async {
            let mut out = Map::new();
            for entity in ENTITIES {
                let path = format!("/api/v4/{entity}/custom_fields");
                let found = list(client.pages(&path, "custom_fields", vec![], 250)).await?;
                out.insert(entity.into(), found);
            }
            Ok(Value::Object(out))
        })
        .await?;
    let drive = &account["drive_url"];
    Ok(Common {
        drive: js::truthy(drive).then(|| js::string(drive)),
        fields,
    })
}

async fn by_ids(client: &AmoClient, name: &str, ids: &[Value]) -> Result<Value> {
    let mut out = vec![];
    let path = format!("/api/v4/{name}");
    for part in ids.chunks(200) {
        let params = vec![("filter[id][]", part.into())];
        out.extend(client.pages(&path, name, params, 250).all().await?);
    }
    Ok(out.into())
}

async fn notes_and_tasks(
    client: &AmoClient,
    steps: &Steps<'_>,
    ids: [&[Value]; 3],
) -> Result<(Value, Value)> {
    let notes = steps
        .run("notes", async {
            let mut out = Map::new();
            for (entity, ids) in ENTITIES.into_iter().zip(ids) {
                let path = format!("/api/v4/{entity}/notes");
                let mut found = vec![];
                for part in ids.chunks(50) {
                    let params = vec![("filter[entity_id][]", part.into())];
                    found.extend(client.pages(&path, "notes", params, 250).all().await?);
                }
                out.insert(entity.into(), found.into());
            }
            Ok(Value::Object(out))
        })
        .await?;
    let tasks = steps
        .run("tasks", async {
            let mut out = vec![];
            for (entity, ids) in ENTITIES.into_iter().zip(ids) {
                for part in ids.chunks(50) {
                    let params = vec![
                        ("filter[entity_type]", entity.into()),
                        ("filter[entity_id][]", part.into()),
                    ];
                    let pages = client.pages("/api/v4/tasks", "tasks", params, 250);
                    out.extend(pages.all().await?);
                }
            }
            Ok(out.into())
        })
        .await?;
    Ok((notes, tasks))
}

// --- вложения ---

/// Откуда берётся ссылка на файл.
#[derive(Clone, Copy)]
pub enum Storage<'a> {
    Amo {
        client: &'a AmoClient,
        drive: Option<&'a str>,
    },
    Bitrix(&'a BitrixClient),
}

#[derive(Default)]
pub struct Fetched {
    pub got: usize,
    pub failed: Vec<Value>,
    pub retry: Vec<Value>,
}

/// Сбой одного файла: Gone — файла нет и не будет (нет ссылки или доступа).
enum Trouble {
    Gone(String),
    Error(Error),
}
impl From<Error> for Trouble {
    fn from(error: Error) -> Self {
        Self::Error(error)
    }
}
impl From<io::Error> for Trouble {
    fn from(error: io::Error) -> Self {
        Self::Error(error.into())
    }
}
fn gone(text: impl Into<String>) -> Trouble {
    Trouble::Gone(text.into())
}

// имя старого вложения → путь /download/<имя>. U+FFFD на месте битого Юникода — уже не то имя,
// под которым файл лежит в ОМА.
fn legacy_path(name: &Value) -> std::result::Result<String, Trouble> {
    let name = name.as_str().unwrap_or_default();
    if name.is_empty() {
        return Err(gone("у примечания нет файла"));
    }
    if matches!(name, "." | "..") || js::units(name) > 1000 || name.contains('\u{fffd}') {
        return Err(gone("неверное имя файла"));
    }
    Ok(format!("/download/{}", js::encode(name)))
}

fn clip(text: &str) -> String {
    js::slice(text, 120)
}

/// Причина для отчёта: коротко, без адресов и ответа источника (их человеку не разобрать).
fn file_reason(trouble: &Trouble, max: u64, bitrix: bool) -> String {
    let failure = match trouble {
        Trouble::Gone(text) => return if bitrix { clip(text) } else { text.clone() },
        Trouble::Error(Error::Source(failure)) => failure,
        Trouble::Error(error) => return clip(&error.to_string()),
    };
    if failure.too_big {
        return format!("файл больше {}", size_text(max));
    }
    if bitrix {
        return clip(&failure.text);
    }
    match failure {
        Failure {
            status: Some(404 | 410),
            ..
        } => "удалён в ОМА".into(),
        Failure {
            soft: true,
            status: None,
            ..
        } => clip(&failure.text),
        Failure {
            soft: true,
            status: Some(403),
            ..
        } => "ссылка ОМА на файл не открылась (403)".into(),
        Failure {
            transient: true,
            status: Some(status),
            ..
        } => format!("ОМА не ответила ({status})"),
        Failure {
            transient: true, ..
        } => "ОМА не ответила".into(),
        Failure {
            status: Some(status),
            ..
        } => format!("ОМА не отдала файл ({status})"),
        _ => clip(&failure.text),
    }
}

struct Loader<'a> {
    steps: &'a Steps<'a>,
    storage: Storage<'a>,
    token_ok: Option<Instant>,
}
impl Loader<'_> {
    // Ссылка на файл — свежая на каждый вызов: подпись корзины живёт недолго.
    async fn fetch(&self, params: &mut Value, target: &Path) -> std::result::Result<(), Trouble> {
        let (href, size, legacy) = match self.storage {
            Storage::Bitrix(client) => {
                let link = file_link(client, params).await?;
                if !js::truthy(&link.href) {
                    return Err(gone("Битрикс24 не дал ссылку на скачивание"));
                }
                if js::truthy(&link.name) {
                    params["original_name"] = link.name;
                }
                (js::string(&link.href), link.size, false)
            }
            // старое вложение отдаёт сам аккаунт по имени файла, с токеном; новое — хранилище
            Storage::Amo { .. } if !js::truthy(&params["file_uuid"]) => {
                (legacy_path(&params["file_name"])?, f64::NAN, true)
            }
            Storage::Amo { client, drive } => {
                let drive = drive.ok_or_else(|| gone("нет адреса хранилища файлов"))?;
                let uuid = js::encode(&js::string(&params["file_uuid"]));
                let info = client
                    .get(&format!("{drive}/v1.0/files/{uuid}"), &[])
                    .await?;
                let links = &info["_links"];
                let href = &js::or(&[&links["download_version"], &links["download"]])["href"];
                if !js::truthy(href) {
                    return Err(gone("нет ссылки на скачивание"));
                }
                (js::string(href), js::number_at(&info, "size"), false)
            }
        };
        let max = self.steps.options.max_file_bytes;
        let known = (size.is_finite() && size >= 0.).then_some(size as u64);
        if known.is_some_and(|size| size > max) {
            return Err(gone(format!("файл больше {}", size_text(max))));
        }
        check_space(self.steps.options, self.steps.dir, known.unwrap_or(max))?;
        let part = disk::tmp(target);
        match self.storage {
            Storage::Bitrix(client) => client.download(&href, max, &part).await?,
            Storage::Amo { client, .. } => {
                let from = if legacy {
                    FileRef::Account(&href)
                } else {
                    FileRef::Storage(&href)
                };
                client.download(from, max, &part).await?
            }
        };
        if let Err(error) = fs::rename(&part, target) {
            let _ = fs::remove_file(&part);
            return Err(error.into());
        }
        Ok(())
    }

    // 401 проверяется всегда: токен мог истечь минуту назад; 403 — не чаще раза в TOKEN_CHECK.
    async fn denied(&mut self, status: Option<u16>) -> Result<Trouble> {
        let fresh = self.token_ok.is_some_and(|at| at.elapsed() <= TOKEN_CHECK);
        if status == Some(401) || !fresh {
            let check = match self.storage {
                Storage::Amo { client, .. } => client.get("/api/v4/account", &[]).await,
                Storage::Bitrix(client) => client.check().await,
            };
            match check {
                Ok(_) => self.token_ok = Some(Instant::now()),
                Err(Error::Source(failure)) => {
                    // проверить токен не вышло (источник не ответил): файл остаётся на повтор
                    return Ok(Trouble::Error(Error::transient(
                        format!("нет ответа при проверке доступа к файлу: {}", failure.text),
                        None,
                    )));
                }
                Err(error) => return Err(error),
            }
        }
        let status = status.map_or(String::new(), |s| format!(" ({s})"));
        Ok(gone(format!("нет доступа к файлу{status}")))
    }
}

/// Вложения из примечаний → files/<id примечания>. closed — номера закрытых сделок: с Files::Open
/// их вложения не качаются. Имя файла, которое знает только Битрикс24, вписывается в примечание.
pub async fn download_files(
    steps: &Steps<'_>,
    storage: Storage<'_>,
    notes: &mut Value,
    closed: &HashSet<String>,
) -> Result<Fetched> {
    let options = steps.options;
    let mut out = Fetched::default();
    if options.files == Files::None {
        return Ok(out);
    }
    let mut todo = vec![];
    for entity in ENTITIES {
        for (i, note) in items(&notes[entity]).iter().enumerate() {
            if wanted(note, entity, options.files, closed) && note["note_type"] == "attachment" {
                todo.push((entity, i));
            }
        }
    }
    // окончательные сбои прошлых проходов второй раз не спрашиваются
    let known: IndexMap<String, Value> = disk::read(steps.path("files_failed"))
        .await
        .ok()
        .flatten()
        .map(|list| {
            items(&list)
                .iter()
                .filter(|f| {
                    js::number_at(f, "v") == FILES_VERSION as f64 && !js::truthy(&f["soft"])
                })
                .map(|f| (js::compact(&f["note_id"]), f.clone()))
                .collect()
        })
        .unwrap_or_default();
    let mut loader = Loader {
        steps,
        storage,
        token_ok: None,
    };
    let bitrix = matches!(storage, Storage::Bitrix(_));
    let total = todo.len();
    let mut in_row = 0;
    for (done, (entity, i)) in todo.into_iter().enumerate() {
        let tell = || steps.tell("files", Some((done + 1, total)));
        let note = &mut notes[entity][i];
        let id = note["id"].clone();
        let number = js::string(&id);
        if !js::truthy(&note["params"]) {
            note["params"] = json!({});
        }
        let params = &mut note["params"];
        // номер примечания идёт в имя файла: только цифры
        if !js::digits(&number) {
            out.failed.push(js::object([
                ("note_id", Some(js::slice(&number, 40).into())),
                ("name", field(params, "original_name")),
                ("error", Some("неверный номер примечания".into())),
                ("v", Some(FILES_VERSION.into())),
            ]));
            tell()?;
            continue;
        }
        let target = steps.dir.join("files").join(&number);
        if let Some(old) = known.get(&js::compact(&id)) {
            out.failed.push(old.clone());
            tell()?;
            continue;
        }
        if target.exists() {
            out.got += 1;
            tell()?;
            continue;
        }
        let mut result = loader.fetch(params, &target).await;
        // 403 корзины — чаще всего истекла подпись ссылки: сразу один повтор с новой ссылкой
        if matches!(&result, Err(Trouble::Error(Error::Source(f))) if f.soft && f.status == Some(403))
        {
            result = loader.fetch(params, &target).await;
        }
        let trouble = match result {
            Ok(()) => {
                out.got += 1;
                in_row = 0;
                tell()?;
                continue;
            }
            // Запрет конкретного хранилища относится к файлу. Сбой самого прокси останавливает всё.
            Err(Trouble::Error(Error::Proxy(Some(403)))) => gone(
                "Прокси облака запретил доступ к файлу (403). Обратитесь к администратору облака",
            ),
            Err(Trouble::Error(Error::Auth { status, .. })) => loader.denied(status).await?,
            Err(Trouble::Error(
                error @ (Error::Proxy(_) | Error::Disk { .. } | Error::Stopped(_)),
            )) => return Err(error),
            Err(trouble) => trouble,
        };
        let (transient, soft) = match &trouble {
            Trouble::Error(Error::Source(f)) => (f.transient, f.soft),
            Trouble::Error(_) | Trouble::Gone(_) => (false, false),
        };
        let name = if js::truthy(&params["original_name"]) {
            field(params, "original_name")
        } else {
            field(params, "file_name")
        };
        let entry = js::object([
            ("note_id", Some(id)),
            ("name", name),
            (
                "error",
                Some(file_reason(&trouble, options.max_file_bytes, bitrix).into()),
            ),
            ("v", Some(FILES_VERSION.into())),
            ("soft", soft.then_some(true.into())),
        ]);
        if transient {
            out.retry.push(entry);
            in_row += 1;
        } else {
            out.failed.push(entry);
            in_row = 0;
        }
        if in_row >= FILE_OUTAGE_AFTER {
            let mut keep = known;
            for f in out.failed {
                keep.insert(js::compact(&f["note_id"]), f);
            }
            write_lists(steps, keep.into_values().collect(), out.retry).await?;
            let text = match &trouble {
                Trouble::Gone(text) => clip(text),
                Trouble::Error(error) => clip(&error.to_string()),
            };
            return Err(Error::transient(
                format!(
                    "Хранилище файлов {} не отвечает: {in_row} файлов подряд не скачались ({text})",
                    if bitrix { "Битрикс24" } else { "ОМА" }
                ),
                None,
            ));
        }
        tell()?;
    }
    Ok(out)
}

/// Вложение входит в выгрузку при этом выборе файлов; остальные примечания входят всегда.
pub fn wanted(note: &Value, entity: &str, files: Files, closed: &HashSet<String>) -> bool {
    note["note_type"] != "attachment"
        || match files {
            Files::All => true,
            Files::None => false,
            Files::Open => entity != "leads" || !closed.contains(&js::string(&note["entity_id"])),
        }
}

async fn write_lists(steps: &Steps<'_>, failed: Vec<Value>, retry: Vec<Value>) -> Result<()> {
    disk::write(steps.path("files_failed"), failed.into(), Look::Pretty).await?;
    disk::write(steps.path("files_retry"), retry.into(), Look::Pretty).await?;
    Ok(())
}

/// Списки сбоев и summary.json: с ним воронка считается выгруженной.
pub async fn finish(
    steps: &Steps<'_>,
    mut summary: Map<String, Value>,
    counts: Value,
    fetched: Fetched,
    fields: &Value,
) -> Result<Value> {
    let soft = fetched.failed.iter().filter(|f| js::truthy(&f["soft"]));
    let numbers = json!({
        "files": fetched.got,
        "files_failed": fetched.failed.len(),
        "files_retry": fetched.retry.len(),
        "files_soft": soft.count(),
        "files_version": FILES_VERSION,
        "custom_fields": ENTITIES
            .iter()
            .map(|e| ((*e).to_owned(), items(&fields[*e]).len().into()))
            .collect::<Map<String, Value>>(),
    });
    write_lists(steps, fetched.failed, fetched.retry).await?;
    let now = chrono::DateTime::from(std::time::SystemTime::now()).to_utc();
    summary.insert(
        "exported_at".into(),
        now.format("%Y-%m-%dT%H:%M:%S").to_string().into(),
    );
    for part in [counts, numbers] {
        if let Value::Object(part) = part {
            summary.extend(part);
        }
    }
    disk::write(steps.path("summary"), summary.into(), Look::Pretty).await
}

pub fn note_counts(notes: &Value) -> Value {
    ENTITIES
        .iter()
        .map(|e| ((*e).to_owned(), items(&notes[*e]).len().into()))
        .collect::<Map<String, Value>>()
        .into()
}

// --- выгрузки ---

/// Одна воронка в папку dir. Возвращает то же, что лежит в summary.json.
pub async fn export_pipeline(
    client: &AmoClient,
    pipeline: i64,
    dir: &Path,
    options: &Options<'_>,
) -> Result<Value> {
    const CLOSED: [i64; 2] = [142, 143];
    let steps = Steps::open(dir, options, &client.cancel).await?;
    let common = common(client, &steps).await?;
    steps
        .run("pipeline", async {
            client
                .get(&format!("/api/v4/leads/pipelines/{pipeline}"), &[])
                .await
        })
        .await?;
    let leads = steps
        .run("leads", async {
            let params = vec![
                ("filter[pipeline_id]", pipeline.into()),
                ("with", "contacts".into()),
            ];
            list(client.pages("/api/v4/leads", "leads", params, 250)).await
        })
        .await?;
    let lead_ids = ids(&leads);
    let contact_ids = sorted_unique(items(&leads).iter().flat_map(|l| embedded(l, "contacts")));
    let contacts = steps
        .run("contacts", by_ids(client, "contacts", &contact_ids))
        .await?;
    let company_ids = sorted_unique(
        items(&leads)
            .iter()
            .chain(items(&contacts))
            .flat_map(|x| embedded(x, "companies")),
    );
    let companies = steps
        .run("companies", by_ids(client, "companies", &company_ids))
        .await?;
    let (contacts, companies) = (items(&contacts).len(), items(&companies).len());
    let (mut notes, tasks) =
        notes_and_tasks(client, &steps, [&lead_ids, &contact_ids, &company_ids]).await?;
    let events = steps
        .run("events", async {
            let mut out = vec![];
            for part in lead_ids.chunks(10) {
                for kind in ["lead_status_changed", "lead_added"] {
                    let params = vec![
                        ("filter[type]", kind.into()),
                        ("filter[entity]", "lead".into()),
                        ("filter[entity_id][]", part.into()),
                    ];
                    let pages = client.pages("/api/v4/events", "events", params, 100);
                    out.extend(pages.all().await?);
                }
            }
            Ok(out.into())
        })
        .await?;
    let closed = items(&leads)
        .iter()
        .filter(|l| l["status_id"].as_i64().is_some_and(|s| CLOSED.contains(&s)))
        .map(|l| js::string(&l["id"]))
        .collect();
    let storage = Storage::Amo {
        client,
        drive: common.drive.as_deref(),
    };
    let fetched = download_files(&steps, storage, &mut notes, &closed).await?;
    let counts = json!({
        "leads": lead_ids.len(),
        "contacts": contacts,
        "companies": companies,
        "notes": note_counts(&notes),
        "tasks": items(&tasks).len(),
        "events": items(&events).len(),
    });
    let head = Map::from_iter([("pipeline_id".to_owned(), pipeline.into())]);
    finish(&steps, head, counts, fetched, &common.fields).await
}

// Все записи списка, кроме уже выгруженных: на диск — целиком, в память — только номера.
async fn rest(
    client: &AmoClient,
    steps: &Steps<'_>,
    name: &str,
    skip: Option<&HashSet<String>>,
) -> Result<Vec<Value>> {
    let mut file = match steps.array(name, |x| x["id"].clone()).await? {
        Ok(ready) => return Ok(sorted_unique(ready)),
        Err(file) => file,
    };
    let path = format!("/api/v4/{name}");
    let mut pages = client.pages(&path, name, vec![], 250);
    let mut ids = vec![];
    while let Some(page) = pages.next().await? {
        for item in page {
            let id = &item["id"];
            if skip.is_some_and(|skip| skip.contains(&js::string(id))) {
                continue;
            }
            file.push(&item).await?;
            ids.push(id.clone());
        }
    }
    file.finish().await?;
    Ok(sorted_unique(ids))
}

/// Все контакты и компании аккаунта, кроме уже выгруженных.
pub async fn export_loose(client: &AmoClient, dir: &Path, options: &Options<'_>) -> Result<Value> {
    let steps = Steps::open(dir, options, &client.cancel).await?;
    let common = common(client, &steps).await?;
    let contacts = rest(client, &steps, "contacts", options.skip_contacts).await?;
    let companies = rest(client, &steps, "companies", options.skip_companies).await?;
    let (mut notes, tasks) = notes_and_tasks(client, &steps, [&[], &contacts, &companies]).await?;
    let storage = Storage::Amo {
        client,
        drive: common.drive.as_deref(),
    };
    let fetched = download_files(&steps, storage, &mut notes, &HashSet::new()).await?;
    let counts = json!({
        "contacts": contacts.len(),
        "companies": companies.len(),
        "notes": note_counts(&notes),
        "tasks": items(&tasks).len(),
    });
    let head = Map::from_iter([("loose".to_owned(), true.into())]);
    finish(&steps, head, counts, fetched, &common.fields).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_reserve() {
        assert_eq!(size_text(0), "0 МБ");
        assert_eq!(size_text(MB + 1), "2 МБ");
        assert_eq!(size_text(GB + GB / 4), "1,3 ГБ");
        assert_eq!(size_text(200 * MB + GB), "1,2 ГБ");
        assert_eq!(reserve(None), GB);
        assert_eq!(reserve(Some("0")), 0);
        assert_eq!(reserve(Some(" 512МБ")), 512 * MB);
        for bad in ["-5", "много", ""] {
            assert_eq!(reserve(Some(bad)), GB, "{bad}");
        }
    }

    #[test]
    fn ids_are_unique_and_numeric() {
        let ids = [json!(10), json!(9), json!(10), json!(100)];
        assert_eq!(sorted_unique(ids), [json!(9), json!(10), json!(100)]);
    }

    #[test]
    fn legacy_names() {
        let path = |v: Value| match legacy_path(&v) {
            Ok(path) => path,
            Err(Trouble::Gone(text)) => text,
            Err(Trouble::Error(error)) => error.to_string(),
        };
        assert_eq!(path(json!("a b?.png")), "/download/a%20b%3F.png");
        assert_eq!(path(json!(null)), "у примечания нет файла");
        for bad in ["..", ".", "x\u{fffd}.png", &"я".repeat(1001)] {
            assert_eq!(path(json!(bad)), "неверное имя файла", "{bad}");
        }
    }

    // --- пределы, которые сервер задаёт не из настроек ---

    use super::super::egress::fake::{Answer, Source};
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

    // Два вложения, 5 и 7. sizes — размеры из сведений хранилища (Null — размера нет), тело каждого файла — body.
    async fn load(
        dir: &Path,
        sizes: [Value; 2],
        body: usize,
        options: &Options<'_>,
    ) -> (Result<Fetched>, usize) {
        let info = |size: &Value| {
            let href = json!({"href": "https://drive-b.amocrm.ru/download/x"});
            let mut info = json!({"_links": {"download_version": href}});
            if !size.is_null() {
                info["size"] = size.clone();
            }
            Answer::json(&info)
        };
        let max = options.max_file_bytes;
        let answers = sizes.iter().flat_map(|size| {
            let refused = size.as_u64().is_some_and(|n| n > max);
            let file = (!refused).then(|| Answer::new(200, vec![7; body]));
            [Some(info(size)), file].into_iter().flatten()
        });
        let source = Source::new(answers).await;
        let mut client = AmoClient::new(
            "agency.amocrm.ru",
            "token",
            Duration::from_secs(60),
            Cancel::default(),
        )
        .unwrap();
        client.set_net(source.net(&[]));
        let steps = Steps::open(dir, options, &client.cancel).await.unwrap();
        let note = |id| json!({"id": id, "note_type": "attachment", "params": {"file_uuid": "u"}});
        let mut notes = json!({"leads": [note(5), note(7)]});
        let drive = Some("https://drive-b.amocrm.ru");
        let storage = Storage::Amo {
            client: &client,
            drive,
        };
        let got = download_files(&steps, storage, &mut notes, &HashSet::new()).await;
        let loads = source
            .seen()
            .iter()
            .filter(|s| s.url.contains("/download/"))
            .count();
        (got, loads)
    }
    fn files(dir: &Path) -> Vec<String> {
        let names = fs::read_dir(dir.join("files")).unwrap();
        let mut names: Vec<_> = names
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let n = N.fetch_add(1, Relaxed);
            Self(env::temp_dir().join(format!("today-crm-files-{}-{n}", std::process::id())))
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn file_over_the_limit_leaves_nothing() {
        let options = Options {
            files: Files::All,
            max_file_bytes: MB,
            free: &|_| Ok(u64::MAX),
            ..Options::default()
        };
        // Размер известен заранее — файл не качается; неизвестен — обрывается на пределе.
        for (size, loads) in [(json!(3 * MB), 0), (Value::Null, 2)] {
            let dir = Scratch::new();
            let body = 3 * MB as usize;
            let (got, asked) = load(&dir.0, [size.clone(), size], body, &options).await;
            let got = got.unwrap();
            assert_eq!((got.got, got.failed.len(), got.retry.len()), (0, 2, 0));
            for failed in got.failed {
                assert_eq!(failed["error"], "файл больше 1 МБ");
                assert!(failed.get("soft").is_none());
            }
            assert_eq!(asked, loads);
            assert_eq!(files(&dir.0), [""; 0]);
        }
    }

    // Запас 1 ГБ. Первый файл (100 МБ по сведениям) с запасом помещается, после него свободно
    // 1,1 ГБ; у второго размера нет, считается предел 200 МБ — уже не помещается.
    #[tokio::test]
    async fn full_disk_stops_before_the_file() {
        let dir = Scratch::new();
        let asked = AtomicU64::new(0);
        let free = |_: &Path| {
            let first = asked.fetch_add(1, Relaxed) == 0;
            Ok(if first { GB * 13 / 10 } else { GB * 11 / 10 })
        };
        let options = Options {
            files: Files::All,
            free: &free,
            ..Options::default()
        };
        let sizes = [json!(100 * MB), Value::Null];
        let (got, loads) = load(&dir.0, sizes.clone(), 10, &options).await;
        match got.err() {
            Some(Error::Disk { text, code }) => {
                assert_eq!(code, "ENOSPC");
                assert_eq!(
                    text,
                    "Выгрузка остановилась: на диске CRM мало места (свободно 1,1 ГБ, для следующего файла с запасом нужно 1,2 ГБ). \
                     Освободите место и повторите выгрузку: она продолжится с того же места"
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!((loads, files(&dir.0)), (1, vec!["5".to_owned()]));
        // Место освободили: первый файл уже на диске, спрашивается только второй.
        let options = Options {
            files: Files::All,
            free: &|_| Ok(5 * GB),
            ..Options::default()
        };
        let (got, loads) = load(&dir.0, [Value::Null, Value::Null], 10, &options).await;
        assert_eq!((got.unwrap().got, loads), (2, 1));
    }
}
