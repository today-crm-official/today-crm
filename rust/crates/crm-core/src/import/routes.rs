//! Маршруты планов загрузки. Запрос меняет
//! план в транзакции писателя и занимает место на расчёт (desk.rs). Саму задачу
//! входной сервер ставит после COMMIT и ждёт её не дольше срока, потом отвечает
//! 202 со статусом плана.
use super::{
    Grant, Job,
    desk::{Desk, Launch},
    plans::{self, Plan, PlanError},
    settings,
};
use crate::{
    access::Policy,
    auth::JsonResponse,
    maintenance::now_ms,
    response::{error, forbidden, ok},
};
use http::HeaderMap;
use rusqlite::{Connection, Error, Result};
use serde_json::{Map, Value, json};
use std::{sync::Arc, time::Duration};

const MAX_BODY: f64 = 900. * 1024.;
const NO_PLAN: &str = "План не найден";
const NO_ROWS: &str = "В плане нет строк: пришлите rows";
const BUSY: &str = "Сервер занят загрузками, повторите через минуту";
const USER_BUSY: &str = "У вас уже идёт расчёт или применение загрузки. Дождитесь его конца";
const FAILED: &str = "Расчёт не удался. Постройте новый план, при повторе пришлите меньше строк";

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Step {
    Create,
    Rows(i64),
    Compute(i64),
    Apply(i64),
    Cancel(i64),
}

impl Step {
    pub fn parse(method: &str, path: &str) -> Option<Self> {
        let rest = path.strip_prefix("import/plans")?;
        if rest.is_empty() {
            return (method == "POST").then_some(Self::Create);
        }
        let mut parts = rest.strip_prefix('/')?.split('/');
        let (id, tail) = (parts.next()?, parts.next());
        if parts.next().is_some() {
            return None;
        }
        // Number(req.params.id) после decodeURIComponent: дробь, слово и число за пределами
        // точных целых означают несуществующий план, то есть 404 после проверки права.
        let id = crate::routes::id(id)?;
        Some(match (method, tail) {
            ("POST", Some("rows")) => Self::Rows(id),
            ("POST", Some("compute")) => Self::Compute(id),
            ("POST", Some("apply")) => Self::Apply(id),
            ("POST", Some("cancel")) | ("DELETE", None) => Self::Cancel(id),
            _ => return None,
        })
    }

    // План и режим, за которым запрос может следить, не дожидаясь ворот записи.
    pub fn watches(self) -> Option<(i64, bool)> {
        match self {
            Self::Compute(id) => Some((id, false)),
            Self::Apply(id) => Some((id, true)),
            _ => None,
        }
    }
}

fn next(status: &str) -> Option<&'static str> {
    Some(match status {
        "collecting" => {
            "Пришлите остальные строки (import_preview с plan_id и rows) и завершите отправку: done: true"
        }
        "computing" => {
            "План считается, вызовите import_preview с этим plan_id ещё раз через несколько секунд"
        }
        "ready" => {
            "План готов. Проверьте сводку и образцы, потом вызовите import_apply с этим plan_id"
        }
        "blocked" => {
            "В плане есть ошибки, применить его нельзя. Исправьте настройки или таблицу и постройте новый план"
        }
        "applying" => {
            "Применение идёт, вызовите import_apply с этим plan_id ещё раз через несколько секунд"
        }
        "applied" => "Загрузка применена",
        "failed" => FAILED,
        _ => return None,
    })
}

fn stored(json: &str) -> Result<Value> {
    serde_json::from_str(json).map_err(|_| Error::InvalidQuery)
}

// План для ответа: статус, сводка, образцы, проблемы, результат.
pub(crate) fn view(plan: &Plan) -> Result<Map<String, Value>> {
    let Value::Object(mut out) = json!({
        "plan_id": plan.id,
        "kind": plan.kind,
        "status": plan.status,
        "rows": plan.rows_count,
        "expires_at": plan.expires_at.div_euclid(1000),
    }) else {
        unreachable!()
    };
    if let Some(next) = next(&plan.status) {
        out.insert("next".into(), next.into());
    }
    if let Some(json) = &plan.summary_json {
        let stored = stored(json)?;
        for key in ["summary", "samples", "problems", "problemTotal", "warnings"] {
            if let Some(v) = stored.get(key) {
                let name = if key == "problemTotal" {
                    "problems_total"
                } else {
                    key
                };
                out.insert(name.into(), v.clone());
            }
        }
    }
    if let Some(json) = &plan.result_json {
        let result = stored(json)?;
        for key in ["summary", "warnings", "samples"] {
            if let Some(v) = result.get(key) {
                out.insert(key.into(), v.clone());
            } else {
                out.shift_remove(key);
            }
        }
        let mut done = json!({
            "applied": true,
            "applied_at": plan.applied_at.unwrap_or_default().div_euclid(1000),
        });
        if let Some(v) = result.get("summary") {
            done["summary"] = v.clone();
        }
        out.insert("result".into(), done);
    }
    Ok(out)
}

fn show(plan: &Plan) -> Result<JsonResponse> {
    Ok(ok(view(plan)?))
}

// { error, ...view(plan) } со статусом 409.
fn refused(text: Value, plan: &Plan) -> Result<JsonResponse> {
    let mut out = Map::new();
    if !text.is_null() {
        out.insert("error".into(), text);
    }
    out.extend(view(plan)?);
    let mut r = ok(out);
    r.status = 409;
    Ok(r)
}

fn rejected(e: PlanError) -> JsonResponse {
    error(e.status, &e.text)
}

fn overloaded() -> JsonResponse {
    let mut r = error(503, BUSY);
    r.headers.insert("retry-after", "10".into());
    r
}

// Тело: только известные поля, не больше 900 КБ.
fn fields<'a>(
    headers: &HeaderMap,
    body: &'a Value,
    allowed: &[&str],
) -> std::result::Result<&'a Map<String, Value>, JsonResponse> {
    let size = headers
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(crate::query::number);
    if size.is_some_and(|n| n > MAX_BODY) {
        return Err(error(
            400,
            "Тело запроса больше 900 КБ: пришлите меньше строк (разумно 100–200 за вызов)",
        ));
    }
    let Value::Object(map) = body else {
        return Err(error(400, "Нужно тело JSON"));
    };
    let extra: Vec<&str> = map
        .keys()
        .map(String::as_str)
        .filter(|k| !allowed.contains(k))
        .collect();
    if !extra.is_empty() {
        return Err(error(
            400,
            &format!(
                "Лишние поля: {}. Допустимые: {}",
                extra.join(", "),
                allowed.join(", ")
            ),
        ));
    }
    Ok(map)
}

pub(crate) struct Call<'a> {
    pub db: &'a Connection,
    pub policy: &'a Policy<'a>,
    pub headers: &'a HeaderMap,
    pub body: &'a Value,
    pub desk: &'a Arc<Desk>,
}

impl Call<'_> {
    pub fn run(&self, step: Step) -> Result<JsonResponse> {
        match step {
            Step::Create => self.create(),
            Step::Rows(id) => self.rows(id),
            Step::Compute(id) => self.compute(id),
            Step::Apply(id) => self.apply(id),
            Step::Cancel(id) => self.cancel(id),
        }
    }

    fn me(&self) -> i64 {
        self.policy.me()
    }

    fn plan(&self, id: i64) -> Result<Option<Plan>> {
        plans::get_plan(self.db, id, self.me(), now_ms())
    }

    fn grant(&self) -> Result<Option<Grant>> {
        self.policy
            .import_grant()?
            .map(|v| serde_json::from_value(v).map_err(|_| Error::InvalidQuery))
            .transpose()
    }

    fn create(&self) -> Result<JsonResponse> {
        let body = match fields(
            self.headers,
            self.body,
            &["kind", "settings", "rows", "columns", "done"],
        ) {
            Ok(body) => body,
            Err(r) => return Ok(r),
        };
        let Some(grant) = self.grant()? else {
            return Ok(forbidden());
        };
        let parsed = settings::parse(&self.body["kind"], &self.body["settings"]);
        let Some(settings) = parsed.settings else {
            let mut r = ok(json!({
                "error": parsed.errors.join("; "),
                "errors": parsed.errors,
                "warnings": parsed.warnings,
            }));
            r.status = 400;
            return Ok(r);
        };
        let done = self.body["done"] == true;
        // Очередь полна: отказ до создания плана, иначе остался бы план, который некому считать.
        if done && self.desk.full() {
            return Ok(overloaded());
        }
        let kind = self.body["kind"].as_str().ok_or(Error::InvalidQuery)?;
        let id = match plans::create_plan(self.db, self.me(), kind, &settings, now_ms())? {
            Ok(id) => id,
            Err(e) => return Ok(rejected(e)),
        };
        let mut received = 0;
        if let Some(rows) = body.get("rows") {
            match self.add(id, rows)? {
                Ok(n) => received = n,
                Err(e) => {
                    // Создание плана с первым куском — всё или ничего.
                    plans::delete_plan(self.db, id, self.me())?;
                    return Ok(rejected(e));
                }
            }
        }
        let plan = self.plan(id)?.ok_or(Error::InvalidQuery)?;
        if done {
            if plan.rows_count == 0 {
                plans::delete_plan(self.db, id, self.me())?;
                return Ok(error(400, NO_ROWS));
            }
            return self.launch(&plan, grant, false);
        }
        let mut out = view(&plan)?;
        out.insert("rows_received".into(), received.into());
        if !parsed.warnings.is_empty() {
            out.insert("warnings".into(), json!(parsed.warnings));
        }
        let mut r = ok(out);
        r.status = 201;
        Ok(r)
    }

    fn add(&self, id: i64, rows: &Value) -> Result<std::result::Result<usize, PlanError>> {
        plans::add_rows(
            self.db,
            id,
            self.me(),
            rows,
            &self.body["columns"],
            now_ms(),
        )
    }

    fn rows(&self, id: i64) -> Result<JsonResponse> {
        if self.plan(id)?.is_none() {
            return Ok(error(404, NO_PLAN));
        }
        let body = match fields(self.headers, self.body, &["rows", "columns", "done"]) {
            Ok(body) => body,
            Err(r) => return Ok(r),
        };
        let Some(grant) = self.grant()? else {
            return Ok(forbidden());
        };
        let received = match body
            .get("rows")
            .map(|rows| self.add(id, rows))
            .transpose()?
        {
            None => 0,
            Some(Ok(n)) => n,
            Some(Err(e)) => return Ok(rejected(e)),
        };
        let plan = self.plan(id)?.ok_or(Error::InvalidQuery)?;
        if self.body["done"] == true {
            if plan.rows_count == 0 {
                return Ok(error(400, NO_ROWS));
            }
            return self.launch(&plan, grant, false);
        }
        let mut out = view(&plan)?;
        out.insert("rows_received".into(), received.into());
        let mut r = ok(out);
        r.status = 201;
        Ok(r)
    }

    // Расчёт без новых строк: из collecting запускает расчёт, готовый или
    // заблокированный план просто показывает.
    fn compute(&self, id: i64) -> Result<JsonResponse> {
        let Some(plan) = self.plan(id)? else {
            return Ok(error(404, NO_PLAN));
        };
        let Some(grant) = self.grant()? else {
            return Ok(forbidden());
        };
        match plan.status.as_str() {
            "computing" => {
                if let Some(done) = self.desk.follow(id, false) {
                    return Ok(waiting(Launch::poll(id, self.me(), false, done)));
                }
                // Процесс перезапускали посреди расчёта.
                plans::set_status(self.db, id, "failed")?;
                show(&self.plan(id)?.ok_or(Error::InvalidQuery)?)
            }
            "collecting" if plan.rows_count == 0 => Ok(error(400, NO_ROWS)),
            "collecting" => self.launch(&plan, grant, false),
            _ => show(&plan),
        }
    }

    fn apply(&self, id: i64) -> Result<JsonResponse> {
        let Some(plan) = self.plan(id)? else {
            return Ok(error(404, NO_PLAN));
        };
        let Some(grant) = self.grant()? else {
            return Ok(forbidden());
        };
        match plan.status.as_str() {
            // Повтор: прежний результат, второй раз не пишет.
            "applied" => show(&plan),
            "applying" => {
                if let Some(done) = self.desk.follow(id, true) {
                    return Ok(waiting(Launch::poll(id, self.me(), true, done)));
                }
                // Процесс перезапускали посреди применения: транзакция не завершена.
                plans::set_status(self.db, id, "failed")?;
                Ok(error(409, FAILED))
            }
            "blocked" => refused("В плане есть ошибки, применить его нельзя".into(), &plan),
            "failed" => Ok(error(409, FAILED)),
            "computing" => Ok(error(
                409,
                "План ещё считается, подождите и вызовите import_apply ещё раз",
            )),
            "collecting" => Ok(error(
                409,
                "План ещё не построен: завершите отправку строк (done: true) и проверьте сводку",
            )),
            _ => self.launch(&plan, grant, true),
        }
    }

    fn cancel(&self, id: i64) -> Result<JsonResponse> {
        let Some(plan) = self.plan(id)? else {
            return Ok(error(404, NO_PLAN));
        };
        if matches!(plan.status.as_str(), "computing" | "applying") {
            return Ok(error(
                409,
                "План сейчас считается или применяется, отменить нельзя",
            ));
        }
        plans::delete_plan(self.db, id, self.me())?;
        Ok(ok(json!({"plan_id": id, "deleted": true})))
    }

    fn launch(&self, plan: &Plan, grant: Grant, apply: bool) -> Result<JsonResponse> {
        if self.desk.busy(self.me()) {
            return Ok(error(409, USER_BUSY));
        }
        if self.desk.full() {
            return Ok(overloaded());
        }
        let expect = if apply {
            let summary = plan.summary_json.as_deref().ok_or(Error::InvalidQuery)?;
            stored(summary)?.get("summary").cloned()
        } else {
            None
        };
        let columns = serde_json::from_str(&plan.columns_json).map_err(|_| Error::InvalidQuery)?;
        let job = Job {
            path: self.db.path().ok_or(Error::InvalidQuery)?.into(),
            kind: plan.kind.clone(),
            plan_id: plan.id,
            settings: stored(&plan.settings_json)?,
            grant,
            scope: self.policy.import_scope(),
            columns,
            rows_count: plan.rows_count,
            apply,
            expect,
            hold: hold("IMPORT_TEST_SLEEP_MS"),
        };
        plans::set_status(
            self.db,
            plan.id,
            if apply { "applying" } else { "computing" },
        )?;
        let ticket = self.desk.enter(self.me(), plan.id, apply);
        Ok(waiting(Launch::start(job, ticket)))
    }
}

// Только тесты: подержать запись, чтобы застать ответ «считается» и закрытые ворота.
pub(crate) fn hold(name: &str) -> Duration {
    let env = |name| std::env::var(name).unwrap_or_default();
    if env("NODE_ENV") != "test" {
        return Duration::ZERO;
    }
    Duration::from_millis(env(name).parse().unwrap_or_default())
}

// Тело ответа входной сервер заменит после ожидания (answer).
fn waiting(launch: Launch) -> JsonResponse {
    let mut r = ok(Value::Null);
    r.later = Some(Box::new(crate::auth::Later::Import(launch)));
    r
}

/// Опрос уже идущей задачи без писателя: пока применение держит базу, писатель
/// ждал бы его конца. None — задача успела закончиться, решает обычный путь.
pub(crate) fn follow(
    db: &Connection,
    policy: &Policy<'_>,
    step: Step,
    desk: &Desk,
) -> Result<Option<JsonResponse>> {
    let Some((id, apply)) = step.watches() else {
        return Ok(None);
    };
    let Some(plan) = plans::get_plan(db, id, policy.me(), now_ms())? else {
        return Ok(Some(error(404, NO_PLAN)));
    };
    if policy.import_grant()?.is_none() {
        return Ok(Some(forbidden()));
    }
    let status = if apply { "applying" } else { "computing" };
    Ok(desk
        .follow(id, apply)
        .filter(|_| plan.status == status)
        .map(|done| waiting(Launch::poll(id, policy.me(), apply, done))))
}

/// Ответ после ожидания: done — задача закончилась в срок.
pub fn answer(db: &Connection, launch: &Launch, done: bool) -> Result<JsonResponse> {
    let Some(plan) = plans::get_plan(db, launch.plan, launch.user, now_ms())? else {
        return Ok(error(404, NO_PLAN));
    };
    if done && launch.apply && !launch.polled {
        match plan.status.as_str() {
            "blocked" => {
                let first = plan
                    .summary_json
                    .as_deref()
                    .map(stored)
                    .transpose()?
                    .map(|s| s["problems"][0]["text"].clone())
                    .unwrap_or_default();
                return refused(first, &plan);
            }
            "failed" => return Ok(error(409, FAILED)),
            _ => {}
        }
    }
    let mut r = show(&plan)?;
    if !done {
        r.status = 202;
    }
    Ok(r)
}

/// Итог задачи в статус плана. status — из Verdict::status, None — расчёт упал.
pub fn settle(db: &Connection, plan: i64, status: Option<(&str, &str)>) -> Result<()> {
    let (status, summary) = status.map_or(("failed", None), |(s, json)| (s, Some(json)));
    plans::set_status_if(db, plan, status, summary).map(drop)
}

#[test]
fn plan_paths() {
    use Step::*;
    for (method, path, step) in [
        ("POST", "import/plans", Some(Create)),
        ("GET", "import/plans", None),
        ("POST", "import/plans/7/rows", Some(Rows(7))),
        ("POST", "import/plans/0x10/compute", Some(Compute(16))),
        ("POST", "import/plans/1.5/apply", Some(Apply(0))),
        ("POST", "import/plans/abc/cancel", Some(Cancel(0))),
        ("DELETE", "import/plans/7", Some(Cancel(7))),
        ("DELETE", "import/plans/7/cancel", None),
        ("POST", "import/plans/7", None),
        ("POST", "import/plans/%37/apply", Some(Apply(7))),
        ("POST", "import/plans/%zz/apply", None),
        ("POST", "import/plansx", None),
    ] {
        assert_eq!(Step::parse(method, path), step, "{method} {path}");
    }
}
