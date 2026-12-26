//! Решения маршрутов переезда: что можно сделать с заданием,
//! проверка настроек, тексты отказов. Каждая функция — одна короткая транзакция писателя:
//! состояние проверяется и меняется вместе, второй запрос проскочить не может.
use super::{
    csv,
    jobs::{self, Job},
    js, list, number, trim, truthy, view,
};
use crate::{
    access::{Policy, assign_error},
    auth::JsonResponse,
    import::js_order,
    response::error,
};
use rusqlite::{Connection, OptionalExtension, Result};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

pub const DENIED: &str = "Переезд доступен только владельцу CRM из браузера";
pub const NOTHING_TO_COUNT: &str = "Число сделок считается после подключения и до выгрузки";
const BUSY: &str = "Переезд уже идёт: дождитесь конца или отмените его";
const STOPPED: &str = "Есть остановленная выгрузка: повторите её или отмените";
const TARGET_NAME_MAX: usize = 100;

/// Готовое решение или отказ.
pub type Verdict<T> = Result<std::result::Result<T, JsonResponse>>;

fn refuse<T>(status: u16, text: impl AsRef<str>) -> Verdict<T> {
    Ok(Err(error(status, text.as_ref())))
}

/// Что делает запрос.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Connect,
    // Тело — сам файл, его принимает входной сервер.
    Csv,
    Settings,
    Plan,
    Start,
    Token,
    Cancel,
    Retry,
    Seen,
}
impl Step {
    pub(crate) fn parse(method: &str, path: &str) -> Option<Self> {
        Some(match (method, path.strip_prefix("migration/")?) {
            ("POST", "connect") => Self::Connect,
            ("POST", "csv") => Self::Csv,
            ("PUT", "settings") => Self::Settings,
            ("POST", "plan") => Self::Plan,
            ("POST", "start") => Self::Start,
            ("POST", "token") => Self::Token,
            ("POST", "cancel") => Self::Cancel,
            ("POST", "retry") => Self::Retry,
            ("POST", "seen") => Self::Seen,
            _ => return None,
        })
    }
}

/// Счёт сделок воронки в источнике. Токен внутри, поэтому Debug здесь нет.
pub struct Count {
    pub job: i64,
    pub url: String,
    pub token: String,
    pub pipeline: i64,
}

/// Файл выгрузки уже посчитан при разборе; для остальных источников нужен запрос наружу.
pub(crate) fn count(db: &Connection, id: i64) -> Result<JsonResponse> {
    let job = jobs::blocking(db)?.filter(|j| j.is(jobs::EDITABLE));
    let Some(job) = job else {
        return Ok(error(409, NOTHING_TO_COUNT));
    };
    let known = list(&job.progress["overview"]["pipelines"])
        .iter()
        .find(|p| id > 0 && number(&p["id"]) == id as f64);
    if job.csv() {
        return Ok(match known {
            Some(p) => crate::ok(json!({"id": id, "count": jobs::count(&p["deals"])})),
            None => error(404, "Воронки нет в файле"),
        });
    }
    let Some(token) = jobs::token(db, job.id)?.filter(|t| !t.is_empty()) else {
        return Ok(error(409, NOTHING_TO_COUNT));
    };
    if known.is_none() {
        return Ok(error(404, &format!("Воронки нет в {}", job.source())));
    }
    let mut r = crate::ok(json!({}));
    r.later = Some(Box::new(crate::auth::Later::Count(Count {
        job: job.id,
        url: job.url,
        token,
        pipeline: id,
    })));
    Ok(r)
}

// ── подключение ──

/// Можно ли завести задание.
pub fn vacant(db: &Connection) -> Verdict<()> {
    match jobs::blocking(db)? {
        None => Ok(Ok(())),
        Some(job) if job.status == "failed_export" => refuse(409, STOPPED),
        Some(_) => refuse(409, BUSY),
    }
}

/// Источник ответил: задание с его обзором.
pub fn connect(
    db: &Connection,
    owner: i64,
    url: &str,
    token: &str,
    overview: &Value,
) -> Verdict<Value> {
    if let Err(refusal) = vacant(db)? {
        return Ok(Err(refusal));
    }
    let name = js(&overview["account"]["name"]);
    let Some(id) = jobs::create(db, owner, url, &name, Some(token), overview)? else {
        return refuse(409, BUSY);
    };
    let job = found(db, id)?;
    let n = |k: &str| list(&overview[k]).len();
    jobs::journal(
        db,
        &job,
        &format!(
            "подключён аккаунт «{name}»: воронок {}, сотрудников {}",
            n("pipelines"),
            n("users")
        ),
    )?;
    Ok(Ok(view::slim(&job)))
}

/// Файл выгрузки разобран. place кладёт его в папку задания: не вышло — задания тоже нет.
pub fn connect_csv(
    db: &Connection,
    owner: i64,
    name: &str,
    overview: &Value,
    place: impl FnOnce(i64) -> std::io::Result<()>,
) -> Verdict<std::io::Result<Value>> {
    if let Err(refusal) = vacant(db)? {
        return Ok(Err(refusal));
    }
    let url = format!("{}{name}", csv::ACCOUNT_PREFIX);
    let Some(id) = jobs::create(db, owner, &url, name, None, overview)? else {
        return refuse(409, BUSY);
    };
    if let Err(e) = place(id) {
        db.execute("DELETE FROM migration_jobs WHERE id=?", [id])?;
        return Ok(Ok(Err(e)));
    }
    let job = found(db, id)?;
    let skipped = &overview["skipped"];
    jobs::journal(
        db,
        &job,
        &format!(
            "загружен файл выгрузки «{name}»: сделок {}, воронок {}, сотрудников {}; строк без номера сделки {}, повторов номера {}",
            jobs::count(&overview["deals"]),
            list(&overview["pipelines"]).len(),
            list(&overview["users"]).len(),
            jobs::count(&skipped["noId"]),
            jobs::count(&skipped["duplicateId"]),
        ),
    )?;
    Ok(Ok(Ok(view::slim(&job))))
}

fn found(db: &Connection, id: i64) -> Result<Job> {
    jobs::get(db, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)
}

// ── настройки ──

// String(value).slice(0, 20): пропущенное поле и null в тексте различаются.
fn short(from: &Value, key: &str) -> String {
    let text = match from.get(key) {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(v) => js(v),
    };
    super::cut(&text, 20)
}

// Кем станет сотрудник источника. Те же проверки при сохранении, перед планом и перед
// переносом: сотрудники и роли могли измениться.
fn check_user(
    db: &Connection,
    p: &Policy<'_>,
    src: &str,
    choice: &Value,
    person: Option<&Value>,
    source: &str,
) -> Result<std::result::Result<Value, String>> {
    let Some(person) = person else {
        return Ok(Err(format!(
            "Сотрудника {source} #{} нет в аккаунте",
            super::cut(src, 20)
        )));
    };
    let name = js(&person["name"]);
    Ok(match choice["mode"].as_str() {
        Some("me") => Ok(json!({"mode": "me"})),
        Some("user") => {
            let id = number(&choice["userId"]);
            let user: Option<String> = if jobs::is_id(id) {
                db.query_row("SELECT name FROM users WHERE id=?", [id as i64], |r| {
                    r.get(0)
                })
                .optional()?
            } else {
                None
            };
            match user {
                None => Err(format!("Сотрудника CRM #{} нет", short(choice, "userId"))),
                Some(name) if !p.may_assign_owner(id as i64)? => Err(format!(
                    "Сотрудник CRM «{name}» отключён или гость: выберите другого"
                )),
                Some(_) => Ok(json!({"mode": "user", "userId": id as i64})),
            }
        }
        Some("create") => {
            let email = trim(&super::first(&[&person["email"]])).to_lowercase();
            if !email.contains('@') {
                return Ok(Err(format!(
                    "У сотрудника {source} «{name}» нет почты: учётку не завести, выберите сотрудника CRM"
                )));
            }
            let taken: Option<String> = db
                .query_row(
                    "SELECT name FROM users WHERE lower(email)=?",
                    [&email],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(taken) = taken {
                return Ok(Err(format!(
                    "Почта сотрудника {source} «{name}» уже есть в CRM у «{taken}»: выберите этого человека в «Сотрудник CRM»"
                )));
            }
            if choice["roleId"].is_null() {
                return Ok(Ok(json!({"mode": "create"})));
            }
            let id = number(&choice["roleId"]);
            let role = if jobs::is_id(id) {
                db.query_row("SELECT * FROM roles WHERE id=?", [id as i64], crate::object)
                    .optional()?
            } else {
                None
            };
            match role {
                None => Err(format!("Роли #{} нет", short(choice, "roleId"))),
                Some(role) if role["kind"] == "owner" => {
                    Err("Владельца заводите в «Пользователях»".into())
                }
                Some(role) => match assign_error(&role) {
                    Some(why) => Err(format!("Роль «{}»: {why}", js(&role["name"]))),
                    None => Ok(json!({"mode": "create", "roleId": id as i64})),
                },
            }
        }
        _ => Err(format!("Выберите, кем станет сотрудник {source} «{name}»")),
    })
}

fn people(overview: &Value) -> HashMap<String, &Value> {
    list(&overview["users"])
        .iter()
        .map(|u| (js(&u["id"]), u))
        .collect()
}

// Первая ошибка по сотрудникам сохранённых настроек.
fn users_problem(db: &Connection, p: &Policy<'_>, job: &Job) -> Result<Option<String>> {
    let known = people(&job.progress["overview"]);
    let users = js_order(job.settings["users"].clone());
    for (src, choice) in users.as_object().into_iter().flatten() {
        let person = known.get(src).copied();
        if let Err(why) = check_user(db, p, src, choice, person, job.source())? {
            return Ok(Some(why));
        }
    }
    Ok(None)
}

fn check_settings(
    db: &Connection,
    p: &Policy<'_>,
    body: &Value,
    overview: &Value,
) -> Result<std::result::Result<Value, String>> {
    let bad = |text: &str| Ok(Err(text.to_owned()));
    let (csv, source) = match overview["source"].as_str() {
        Some("bitrix24") => (false, "Битрикс24"),
        kind => (kind == Some("amo_csv"), "ОМА"),
    };
    if !body.is_object() {
        return bad("Пришлите настройки переезда");
    }
    let loose = body["loose"] == true;
    let files = match body.get("files") {
        None => "open",
        Some(v) => match v.as_str() {
            Some(s @ ("open" | "all" | "none")) => s,
            _ => return bad("Файлы: open, all или none"),
        },
    };
    let Some(chosen) = body["pipelines"].as_array() else {
        return bad("Воронки — списком");
    };
    if chosen.is_empty() && (!loose || csv) {
        return bad("Выберите хотя бы одну воронку");
    }
    if chosen.len() > 1000 {
        return bad("Слишком много воронок");
    }
    let known: HashMap<i64, &Value> = list(&overview["pipelines"])
        .iter()
        .map(|p| (number(&p["id"]) as i64, p))
        .collect();
    let (mut seen, mut names) = (HashSet::new(), HashSet::new());
    let mut pipelines = vec![];
    for p in chosen {
        let id = number(&p["id"]);
        let found = jobs::is_id(id).then(|| known.get(&(id as i64))).flatten();
        let Some(found) = found else {
            return Ok(Err(format!("Воронки #{} нет в {source}", short(p, "id"))));
        };
        let own = js(&found["name"]);
        if !seen.insert(id as i64) {
            return Ok(Err(format!("Воронка «{own}» выбрана дважды")));
        }
        let mut out = json!({"id": id as i64, "name": own, "archive": p["archive"] == true});
        if !p["targetName"].is_null() {
            let name = trim(p["targetName"].as_str().unwrap_or_default());
            if name.is_empty() || name.encode_utf16().count() > TARGET_NAME_MAX {
                return Ok(Err(format!(
                    "Имя воронки в CRM — от 1 до {TARGET_NAME_MAX} символов"
                )));
            }
            if name.chars().any(|c| c.is_ascii_control()) {
                return Ok(Err(format!(
                    "Имя воронки «{own}» в CRM: без переводов строк и служебных символов"
                )));
            }
            if !names.insert(name.to_lowercase()) {
                return Ok(Err(format!("Имя «{name}» дано двум воронкам")));
            }
            out["targetName"] = name.into();
        }
        pipelines.push(out);
    }
    let raw = match body.get("users") {
        None | Some(Value::Null) => json!({}),
        Some(v @ Value::Object(_)) => js_order(v.clone()),
        Some(_) => return bad("Сотрудники — объектом"),
    };
    let amo = people(overview);
    let mut users = Map::new();
    for (src, choice) in raw.as_object().into_iter().flatten() {
        match check_user(db, p, src, choice, amo.get(src).copied(), source)? {
            Ok(choice) => users.insert(src.clone(), choice),
            Err(why) => return Ok(Err(why)),
        };
    }
    // У файла выгрузки нет ни контактов без сделок, ни вложений.
    let (loose, files) = if csv { (false, "none") } else { (loose, files) };
    Ok(Ok(
        json!({"pipelines": pipelines, "loose": loose, "files": files, "users": users}),
    ))
}

pub fn settings(db: &Connection, p: &Policy<'_>, body: &Value) -> Verdict<Value> {
    let Some(job) = jobs::blocking(db)?.filter(|j| j.is(jobs::EDITABLE)) else {
        return refuse(
            409,
            "Настройки можно менять до переноса, пока выгрузка не идёт",
        );
    };
    let settings = match check_settings(db, p, body, &job.progress["overview"])? {
        Ok(settings) => settings,
        Err(why) => return refuse(400, why),
    };
    jobs::set_settings(db, job.id, &settings)?;
    // План по прежним настройкам устарел.
    if job.status == "planned" && settings != job.settings {
        jobs::patch(db, job.id, |progress| {
            if let Some(p) = progress.as_object_mut() {
                p.shift_remove("plan");
            }
            progress["phase"] = Value::Null;
        })?;
        jobs::set_status(db, job.id, &["planned"], "connected")?;
    }
    Ok(Ok(view::slim(&found(db, job.id)?)))
}

// ── выгрузка, перенос, отмена ──

/// Задание переведено в новое состояние, исполнитель может начинать.
pub struct Go {
    pub job: i64,
    pub view: Value,
}
fn go(job: &Job) -> Go {
    Go {
        job: job.id,
        view: view::slim(job),
    }
}

pub fn plan(db: &Connection, p: &Policy<'_>) -> Verdict<Go> {
    let Some(job) = jobs::active(db)?.filter(|j| j.is(&["connected", "planned"])) else {
        return refuse(409, "План строится после подключения и до переноса");
    };
    let loose = truthy(&job.settings["loose"]);
    if list(&job.settings["pipelines"]).is_empty() && !loose {
        return refuse(400, "Сначала выберите воронки");
    }
    if let Some(why) = users_problem(db, p, &job)? {
        return refuse(409, why);
    }
    jobs::set_status(db, job.id, &["connected", "planned"], "exporting")?;
    let job = found(db, job.id)?;
    let files = match view::files(&job.settings) {
        "all" => "все",
        "none" => "без файлов",
        _ => "только открытых сделок",
    };
    jobs::journal(
        db,
        &job,
        &format!(
            "построение плана. {}; контакты без сделок: {}; файлы: {files}",
            jobs::pipelines_text(&job),
            if loose { "да" } else { "нет" },
        ),
    )?;
    Ok(Ok(go(&job)))
}

fn size_text(bytes: f64) -> String {
    let bytes = bytes.max(0.0);
    let (mb, gb) = (1_048_576.0, 1_073_741_824.0);
    if bytes >= gb {
        format!("{:.1} ГБ", bytes / gb).replace('.', ",")
    } else {
        format!("{} МБ", (bytes / mb).ceil())
    }
}

/// free — свободное место сейчас; не прочиталось — верим плану.
pub fn start(db: &Connection, p: &Policy<'_>, free: Option<u64>) -> Verdict<Go> {
    let Some(job) = jobs::active(db)?.filter(|j| j.status == "planned") else {
        return refuse(409, "Перенос начинается только после готового плана");
    };
    let plan = &job.progress["plan"];
    if !truthy(plan) {
        return refuse(409, "Плана нет: постройте его заново");
    }
    if let Some(why) = users_problem(db, p, &job)? {
        return refuse(409, why);
    }
    // Имя, заданное вручную, занято: перенос этой воронки упал бы.
    let taken = list(&plan["nameConflicts"])
        .iter()
        .find(|c| truthy(&c["explicit"]));
    if let Some(taken) = taken {
        let own = js(&taken["name"]);
        let name = list(&job.settings["pipelines"])
            .iter()
            .find(|p| number(&p["id"]) == number(&taken["id"]))
            .and_then(|p| p["targetName"].as_str())
            .unwrap_or(&own);
        return refuse(
            409,
            format!(
                "Имя «{name}» для воронки «{own}» уже занято: дайте другое имя и пересчитайте план"
            ),
        );
    }
    let mut needed = number(&plan["diskNeeded"]);
    if crate::room::company() {
        // Файлы уже посчитаны планом, записи занимают то же место в хранилище компании.
        let counts = &plan["counts"];
        let rows: f64 = ["deals", "contacts", "companies", "notes", "tasks"]
            .iter()
            .map(|name| number(&counts[name]))
            .sum();
        needed += rows * (crate::room::ROW / 2) as f64;
    }
    let free = free.map_or_else(|| number(&plan["diskFree"]), |n| n as f64);
    if needed > free {
        return refuse(
            409,
            format!(
                "Не хватает места на диске: нужно {}, свободно {}",
                size_text(needed),
                size_text(free)
            ),
        );
    }
    let plan = jobs::plan_text(plan);
    jobs::set_status(db, job.id, &["planned"], "loading")?;
    // Перенос в источник не ходит: токен больше не нужен.
    jobs::wipe_token(db, job.id)?;
    let job = found(db, job.id)?;
    let text = format!(
        "запуск переноса. {}. План: {plan}",
        jobs::pipelines_text(&job)
    );
    jobs::journal(db, &job, &text)?;
    Ok(Ok(go(&job)))
}

/// Задание на паузе, которому нужен новый токен.
pub fn paused(db: &Connection) -> Verdict<Job> {
    match jobs::active(db)?.filter(|j| j.status == "paused_auth") {
        Some(job) => Ok(Ok(job)),
        None => refuse(409, "Новый токен нужен только на паузе выгрузки"),
    }
}
/// Источник принял новый токен. Пока его спрашивали, задание могли отменить или продолжить.
pub fn renew(db: &Connection, id: i64, token: &str) -> Verdict<Go> {
    if !jobs::save_token(db, id, token)?
        || !jobs::set_status(db, id, &["paused_auth"], "exporting")?
    {
        return refuse(
            409,
            "Выгрузка уже продолжается или остановлена: обновите страницу",
        );
    }
    let job = found(db, id)?;
    let what = if job.bitrix() {
        "новый вебхук Битрикс24"
    } else {
        "новый токен ОМА"
    };
    let text = format!(
        "{what}, выгрузка продолжается. {}",
        jobs::pipelines_text(&job)
    );
    jobs::journal(db, &job, &text)?;
    Ok(Ok(go(&job)))
}

pub fn retry(db: &Connection, p: &Policy<'_>) -> Verdict<Go> {
    if jobs::active(db)?.is_some() {
        return refuse(409, BUSY);
    }
    let Some(job) = jobs::stopped(db)? else {
        return refuse(409, "Повторять нечего: остановленной выгрузки нет");
    };
    if let Some(why) = users_problem(db, p, &job)? {
        return refuse(409, why);
    }
    jobs::retry(db, job.id)?;
    let job = found(db, job.id)?;
    let text = format!("повтор выгрузки. {}", jobs::pipelines_text(&job));
    jobs::journal(db, &job, &text)?;
    Ok(Ok(go(&job)))
}

/// Что отменять: задание и строка журнала об этом.
pub fn cancelled(db: &Connection) -> Verdict<(Job, String)> {
    let Some(job) = jobs::blocking(db)? else {
        return refuse(409, "Отменять нечего");
    };
    let text = format!(
        "отмена (статус «{}»). {}",
        job.status,
        jobs::pipelines_text(&job)
    );
    Ok(Ok((job, text)))
}
/// Отмена задания, над которым исполнитель не работает.
pub fn cancel(db: &Connection) -> Verdict<Go> {
    let (job, text) = match cancelled(db)? {
        Ok(found) => found,
        Err(refusal) => return Ok(Err(refusal)),
    };
    jobs::journal(db, &job, &text)?;
    let from: Vec<&str> = jobs::LIVE
        .iter()
        .copied()
        .chain(["failed_export"])
        .collect();
    jobs::set_status(db, job.id, &from, "cancelled")?;
    Ok(Ok(go(&found(db, job.id)?)))
}
