//! Резервные копии: create (собрать), verify (проверить), restore (развернуть на пустое место), replace (откат: текущие
//! данные уходят в сторону, на их место ложится копия).
//!
//! Копия — папка с файлом базы, каталогом uploads/ и manifest.json (размер и SHA-256 каждого файла). Формат, имена и
//! права те же, что у прежнего сервера Node: его копии разворачиваются и здесь.
use super::Result;
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf, absolute},
    time::{Duration, Instant, SystemTime},
};

const DB_NAME: &str = "today-crm.db";
// Копии и базы до переименования продукта.
const OLD_DB_NAME: &str = "opencrm.db";
const PREFIXES: [&str; 2] = ["today-crm-", "opencrm-"];
const TMP: &str = ".tmp-";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const USAGE: &str = "Использование: today-crm-server backup create [каталог] | verify <копия> | restore <копия> | replace <копия>";

pub fn run(args: &[String]) -> Result<()> {
    let action = args.first().map_or("", String::as_str);
    let path = args.get(1).map(String::as_str).filter(|p| !p.is_empty());
    let folder = || path.map(Path::new).ok_or("Укажите каталог копии");
    match action {
        "create" => {
            let saved = create(&Data::from_env()?, path.unwrap_or("backups").as_ref())?;
            println!("{}", saved.display());
        }
        "verify" => {
            let checked = verify(folder()?)?;
            println!(
                "{}",
                object(&[
                    ("createdAt", &checked.created),
                    ("files", &checked.files.to_string())
                ])
            );
        }
        "restore" => {
            let copy = verify(folder()?)?;
            let data = Data::from_env()?;
            restore(&copy, &data)?;
            println!(
                "{}",
                object(&[
                    ("database", &quote(&data.database.to_string_lossy())),
                    ("uploads", &quote(&data.uploads.to_string_lossy())),
                ])
            );
        }
        "replace" => {
            let copy = verify(folder()?)?;
            println!("{}", replace(&copy, &Data::from_env()?)?.display());
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

// Вид, в котором console.log печатал результат: его читают скрипты администраторов.
fn object(fields: &[(&str, &str)]) -> String {
    let fields: Vec<String> = fields.iter().map(|(k, v)| format!("{k}: {v}")).collect();
    let width: usize = fields.iter().map(|f| f.encode_utf16().count()).sum();
    // Две части вместе со скобками и отступами занимают 15 знаков, предел строки у Node — 128.
    if width + 15 <= 128 {
        format!("{{ {} }}", fields.join(", "))
    } else {
        format!("{{\n  {}\n}}", fields.join(",\n  "))
    }
}

fn quote(text: &str) -> String {
    let mark = ['\'', '"', '`']
        .into_iter()
        .find(|mark| !text.contains(*mark));
    let escaped = text.replace('\\', "\\\\");
    match mark {
        Some(mark) => format!("{mark}{escaped}{mark}"),
        None => format!("'{}'", escaped.replace('\'', "\\'")),
    }
}

struct Data {
    database: PathBuf,
    uploads: PathBuf,
}

impl Data {
    fn from_env() -> io::Result<Self> {
        let given = |name| env::var_os(name).filter(|v| !v.is_empty());
        let dir = Path::new("data");
        // Без DATABASE_PATH берём today-crm.db. Если лежит только база под прежним именем, остаёмся на ней.
        let old = !dir.join(DB_NAME).exists() && dir.join(OLD_DB_NAME).exists();
        let name = if old { OLD_DB_NAME } else { DB_NAME };
        Ok(Self {
            database: absolute(given("DATABASE_PATH").map_or_else(|| dir.join(name), Into::into))?,
            uploads: absolute(given("UPLOAD_DIR").map_or_else(|| dir.join("uploads"), Into::into))?,
        })
    }
}

// К системной ошибке — путь: «No such file or directory» без него ничего не говорит.
fn at<T>(path: &Path, result: io::Result<T>) -> Result<T> {
    result.map_err(|e| format!("{}: {e}", path.display()).into())
}

// Есть ли что-нибудь по этому пути, в том числе битая ссылка.
fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => at(path, Err(e)),
    }
}

fn mkdir(path: &Path) -> Result<()> {
    at(
        path,
        DirBuilder::new().recursive(true).mode(0o700).create(path),
    )
}

// Каталог, которого ещё не было: занятое место — ошибка.
fn new_dir(path: &Path) -> Result<()> {
    at(path, DirBuilder::new().mode(0o700).create(path))
}

// Обычные файлы под папкой, пути через «/». Ссылки и устройства в данных недопустимы.
fn files(base: &Path) -> Result<Vec<String>> {
    fn walk(base: &Path, sub: &str, out: &mut Vec<String>) -> Result<()> {
        let dir = base.join(sub);
        for item in at(&dir, fs::read_dir(&dir))? {
            let item = at(&dir, item)?;
            let name = item.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| format!("Имя файла не в UTF-8: {}", item.path().display()))?;
            let path = if sub.is_empty() {
                name.to_owned()
            } else {
                format!("{sub}/{name}")
            };
            let kind = at(&item.path(), item.file_type())?;
            if kind.is_dir() {
                walk(base, &path, out)?;
            } else if kind.is_file() {
                out.push(path);
            } else {
                return Err(format!("Неподдерживаемый файл в данных: {path}").into());
            }
        }
        Ok(())
    }
    let mut out = vec![];
    walk(base, "", &mut out)?;
    sort(&mut out);
    Ok(out)
}

// Порядок строк JavaScript: опись получается той же, что у Node.
fn sort(names: &mut [String]) {
    names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
}

fn write_new(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

fn copy_file(from: &mut File, to: &Path) -> Result<()> {
    let mut out = at(to, write_new(to))?;
    at(to, io::copy(from, &mut out))?;
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    mkdir(to)?;
    if !from.exists() {
        return Ok(());
    }
    for name in files(from)? {
        let source = from.join(&name);
        // CRM работает и могла убрать файл после обхода папки. Записи о нём в базе уже нет.
        let mut file = match File::open(&source) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            file => at(&source, file)?,
        };
        let dest = to.join(&name);
        if let Some(dir) = dest.parent() {
            mkdir(dir)?;
        }
        copy_file(&mut file, &dest)?;
    }
    Ok(())
}

fn sha256(path: &Path) -> Result<String> {
    let mut file = at(path, File::open(path))?;
    let mut hash = Sha256::new();
    let mut part = vec![0; 64 * 1024];
    loop {
        let n = at(path, file.read(&mut part))?;
        if n == 0 {
            return Ok(format!("{:x}", hash.finalize()));
        }
        hash.update(&part[..n]);
    }
}

fn read_only(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

fn check(database: &Path, message: &str) -> Result<()> {
    let answer: String =
        read_only(database)?.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if answer != "ok" {
        return Err(message.into());
    }
    Ok(())
}

struct Checked {
    base: PathBuf,
    database: String,
    created: String,
    files: usize,
}

fn verify(folder: &Path) -> Result<Checked> {
    let base = absolute(folder)?;
    let path = base.join("manifest.json");
    let manifest: Value = serde_json::from_slice(&at(&path, fs::read(&path))?)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let Some(entries) = manifest["files"]
        .as_array()
        .filter(|_| manifest["version"].as_f64() == Some(1.))
    else {
        return Err("Неподдерживаемый формат резервной копии".into());
    };
    let safe = |name: &str| {
        name.starts_with("uploads/")
            && !name.contains('\\')
            && name.split('/').all(|part| !matches!(part, "" | "." | ".."))
    };
    let is_db = |name: &str| name == DB_NAME || name == OLD_DB_NAME;
    let mut listed: Vec<String> = entries
        .iter()
        .filter_map(|e| e["path"].as_str())
        .filter(|name| is_db(name) || safe(name))
        .map(str::to_owned)
        .collect();
    sort(&mut listed);
    let databases: Vec<&String> = listed.iter().filter(|name| is_db(name)).collect();
    if listed.len() != entries.len()
        || databases.len() != 1
        || listed.windows(2).any(|pair| pair[0] == pair[1])
    {
        return Err("Некорректный список файлов резервной копии".into());
    }
    let database = databases[0].clone();
    let mut actual = files(&base)?;
    actual.retain(|name| name != "manifest.json");
    if actual != listed {
        return Err("Состав резервной копии изменён".into());
    }
    for entry in entries {
        let name = entry["path"].as_str().unwrap_or_default();
        let file = base.join(name);
        let size = at(&file, file.metadata())?.len();
        if entry["bytes"].as_f64() != Some(size as f64) || entry["sha256"] != sha256(&file)? {
            return Err(format!("Повреждён файл: {name}").into());
        }
    }
    check(
        &base.join(&database),
        "SQLite: проверка целостности не пройдена",
    )?;
    Ok(Checked {
        base,
        database,
        created: match &manifest["createdAt"] {
            Value::String(at) => quote(at),
            Value::Null if manifest.get("createdAt").is_none() => "undefined".into(),
            other => other.to_string(),
        },
        files: entries.len(),
    })
}

// Имя копии без префикса: дальше идёт время, по нему сравниваются копии разных поколений.
fn stamp(name: &str) -> Option<&str> {
    PREFIXES.iter().find_map(|prefix| name.strip_prefix(prefix))
}

// Оставляет keep свежих копий, 0 — все. Недоделанные .tmp-… старше суток убирает всегда.
fn prune(parent: &Path, keep: usize) -> Result<()> {
    let mut copies = vec![];
    let mut unfinished = vec![];
    for item in at(parent, fs::read_dir(parent))? {
        let item = at(parent, item)?;
        let name = item.file_name().to_string_lossy().into_owned();
        if !at(&item.path(), item.file_type())?.is_dir() {
            continue;
        }
        if let Some(at) = stamp(&name) {
            copies.push((at.to_owned(), item.path()));
        } else if name.starts_with(TMP) {
            unfinished.push(item.path());
        }
    }
    copies.sort();
    if keep > 0 {
        copies.truncate(copies.len().saturating_sub(keep));
        for (_, path) in copies {
            at(&path, fs::remove_dir_all(&path))?;
        }
    }
    for path in unfinished {
        let changed = at(&path, path.metadata().and_then(|m| m.modified()))?;
        if SystemTime::now()
            .duration_since(changed)
            .is_ok_and(|idle| idle > DAY)
        {
            at(&path, fs::remove_dir_all(&path))?;
        }
    }
    Ok(())
}

fn keep() -> usize {
    env::var("TODAY_CRM_BACKUP_KEEP")
        .or_else(|_| env::var("OPENCRM_BACKUP_KEEP"))
        .ok()
        .and_then(|v| crm_core::query::number(&v))
        .filter(|n| n.fract() == 0. && *n > 0.)
        .map_or(0, |n| n as usize)
}

// Снимок работающей базы одним проходом. better-sqlite3 копировал по 100 страниц и начинал сначала после каждой чужой
// записи: под нагрузкой копия могла не закончиться. Проход держит снимок WAL и писателям не мешает.
fn snapshot(from: &Path, to: &Path) -> Result<()> {
    let source = read_only(from)?;
    source.busy_timeout(Duration::from_secs(5))?;
    let mut target = Connection::open(to)?;
    let started = Instant::now();
    let backup = Backup::new(&source, &mut target)?;
    loop {
        match backup.step(-1)? {
            StepResult::Done => break,
            // База не в режиме WAL, и в неё пишут.
            StepResult::Busy | StepResult::Locked if started.elapsed().as_secs() < 60 => {
                std::thread::sleep(Duration::from_millis(100));
            }
            StepResult::More => (),
            _ => return Err("База занята, копия не сделана".into()),
        }
    }
    drop(backup);
    // Журнал WAL в копии не нужен: один файл базы.
    target.query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(()))?;
    target.close().map_err(|(_, e)| e)?;
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    version: u8,
    created_at: String,
    files: Vec<Entry>,
}
#[derive(Serialize)]
struct Entry {
    path: String,
    bytes: u64,
    sha256: String,
}

fn now() -> String {
    DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Millis, true)
}
fn file_stamp() -> String {
    now().replace([':', '.'], "-")
}

fn create(data: &Data, destination: &Path) -> Result<PathBuf> {
    if !data.database.exists() {
        return Err(format!("База не найдена: {}", data.database.display()).into());
    }
    let parent = absolute(destination)?;
    mkdir(&parent)?;
    let mut key = [0; 3];
    getrandom::fill(&mut key)?;
    let [a, b, c] = key;
    let name = format!("{}{}-{a:02x}{b:02x}{c:02x}", PREFIXES[0], file_stamp());
    // Собираем в .tmp-…, переименовываем после проверки: ночной restic не увидит недоделанную копию.
    let work = parent.join(format!("{TMP}{name}"));
    new_dir(&work)?;
    let saved = parent.join(name);
    let build = || -> Result<()> {
        snapshot(&data.database, &work.join(DB_NAME))?;
        copy_tree(&data.uploads, &work.join("uploads"))?;
        let mut manifest = Manifest {
            version: 1,
            created_at: now(),
            files: vec![],
        };
        for path in files(&work)? {
            let file = work.join(&path);
            manifest.files.push(Entry {
                bytes: at(&file, file.metadata())?.len(),
                sha256: sha256(&file)?,
                path,
            });
        }
        let path = work.join("manifest.json");
        let text = serde_json::to_string_pretty(&manifest)? + "\n";
        at(
            &path,
            write_new(&path).and_then(|mut f| f.write_all(text.as_bytes())),
        )?;
        verify(&work)?;
        at(&saved, fs::rename(&work, &saved))?;
        prune(&parent, keep())
    };
    if let Err(error) = build() {
        let _ = fs::remove_dir_all(&work);
        return Err(error);
    }
    Ok(saved)
}

fn restore(copy: &Checked, data: &Data) -> Result<()> {
    if exists(&data.database)? || exists(&data.uploads)? {
        return Err("Путь восстановления уже существует. Остановите CRM и сначала переместите текущие данные в безопасное место.".into());
    }
    for path in [&data.database, &data.uploads] {
        if let Some(dir) = path.parent() {
            mkdir(dir)?;
        }
    }
    new_dir(&data.uploads)?;
    let build = || -> Result<()> {
        copy_tree(&copy.base.join("uploads"), &data.uploads)?;
        let source = copy.base.join(&copy.database);
        copy_file(&mut at(&source, File::open(&source))?, &data.database)?;
        at(
            &data.database,
            fs::set_permissions(&data.database, Permissions::from_mode(0o600)),
        )?;
        check(&data.database, "Восстановленная база повреждена")
    };
    if let Err(error) = build() {
        // Обоих путей до нас не было, поэтому всё, что по ним лежит, — недоделанное.
        let _ = fs::remove_file(&data.database);
        let _ = fs::remove_dir_all(&data.uploads);
        return Err(error);
    }
    Ok(())
}

// Откат неудачного обновления (deploy/updater/updater.mjs). База и файлы уходят в before-restore-<время> рядом с базой,
// ничего не стирается. Если копия не развернулась, всё возвращается обратно.
fn replace(copy: &Checked, data: &Data) -> Result<PathBuf> {
    let dir = data.database.parent().ok_or("Нет каталога базы")?;
    let aside = dir.join(format!("before-restore-{}", file_stamp()));
    new_dir(&aside)?;
    let beside = |end: &str| {
        let mut name = data.database.as_os_str().to_owned();
        name.push(end);
        PathBuf::from(name)
    };
    let mut moved: Vec<(PathBuf, PathBuf)> = vec![];
    let mut build = || -> Result<()> {
        for path in [data.database.clone(), beside("-wal"), beside("-shm")] {
            if exists(&path)? {
                let target = aside.join(path.file_name().ok_or("Нет имени базы")?);
                at(&path, fs::rename(&path, &target))?;
                moved.push((path, target));
            }
        }
        if exists(&data.uploads)? {
            let target = aside.join("uploads");
            at(&data.uploads, fs::rename(&data.uploads, &target))?;
            moved.push((data.uploads.clone(), target));
        }
        restore(copy, data)
    };
    if let Err(error) = build() {
        for (path, target) in moved.into_iter().rev() {
            let _ = fs::rename(target, path);
        }
        return Err(error);
    }
    Ok(aside)
}

#[cfg(test)]
mod tests;
