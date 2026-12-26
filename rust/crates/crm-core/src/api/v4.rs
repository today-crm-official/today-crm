mod aggregate;
mod args;
mod communications;
mod events;
mod history;
mod leads;
mod notes;
mod people;
mod stage_times;
pub mod stages;
mod tasks;
mod unsorted;
use super::*;
use crate::access::catalog::{
    REPORTS_CEO, REPORTS_COMPARE, REPORTS_CONTROL, REPORTS_ROP, Right, SEE_NOTES,
};
pub use args::Arg;
use chrono::{DateTime, NaiveDateTime};
use leads::{num, text};
use url::form_urlencoded::{Serializer, parse};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Route {
    Leads(Option<i64>),
    Entity(Record, Option<i64>),
    Notes(Record, Option<i64>),
    Unsorted,
    Tasks,
    Account,
    Users(Option<i64>),
    Pipelines(Option<i64>),
    Statuses(i64),
    Reasons,
    Fields(&'static str),
    Tags(Record),
    Events,
    History,
    Aggregate,
    Communications,
    StageTimes,
    Report(super::Report),
    // Адрес подходит под шаблон с номером, но номера в нём нет: Express сначала
    // проверяет право маршрута и только потом отвечает 404.
    Missing,
}

// Номер из адреса. У слова вместо номера — None, у несуществующего большого — 0.
fn number(part: &str) -> Option<i64> {
    let part = percent_encoding::percent_decode_str(part)
        .decode_utf8()
        .ok()?;
    crate::query::digits(&part).then(|| positive(&part).unwrap_or_default())
}

impl Route {
    /// Обработчик и права личного ключа сверх области `crm:read`.
    pub(super) fn parse(path: &[&str]) -> Option<(Self, &'static [Right])> {
        use super::Report as R;
        use Route::*;
        const NOTES: &[Right] = &[SEE_NOTES];
        let record = |name: &str| match name {
            "leads" => Some(Record::Deal),
            "contacts" => Some(Record::Contact),
            "companies" => Some(Record::Company),
            _ => None,
        };
        if path.last()?.is_empty() {
            return None;
        }
        // Второе имя раздела осталось от прежнего названия CRM.
        if let ["today" | "opencrm", rest @ ..] = path {
            return Some(match rest {
                ["aggregate"] => (Aggregate, &[]),
                ["stage_times"] => (StageTimes, &[]),
                ["history"] => (History, NOTES),
                ["communications"] => (Communications, NOTES),
                ["report"] => (
                    Report(R::Full),
                    &[REPORTS_CEO, REPORTS_ROP, REPORTS_CONTROL],
                ),
                ["report", "compare"] => (Report(R::Compare), &[REPORTS_COMPARE]),
                ["reaction"] => (Report(R::Reaction), &[REPORTS_ROP]),
                _ => return None,
            });
        }
        let route = match path {
            ["events"] => return Some((Events, NOTES)),
            [name, "notes"] => return Some((Notes(record(name)?, None), NOTES)),
            [name, id, "notes"] if !id.is_empty() => {
                let kind = record(name)?;
                return Some((
                    number(id).map_or(Missing, |id| Notes(kind, Some(id))),
                    NOTES,
                ));
            }
            ["tasks"] => Tasks,
            ["account"] => Account,
            ["users"] => Users(None),
            ["users", id] => Users(Some(crate::routes::id(id)?)),
            ["leads", "unsorted"] => Unsorted,
            ["leads", "pipelines"] => Pipelines(None),
            ["leads", "pipelines", id] => Pipelines(Some(crate::routes::id(id)?)),
            ["leads", "pipelines", id, "statuses"] if !id.is_empty() => {
                Statuses(crate::routes::id(id)?)
            }
            ["leads", "loss_reasons"] => Reasons,
            ["leads", "custom_fields"] => Fields("deal"),
            ["contacts", "custom_fields"] => Fields("contact"),
            ["companies", "custom_fields"] => Fields("company"),
            [name, "tags"] => Tags(record(name)?),
            ["leads"] => Leads(None),
            ["leads", id] => number(id).map_or(Missing, |id| Leads(Some(id))),
            [name] => Entity(record(name)?, None),
            [name, id] => {
                let kind = record(name)?;
                number(id).map_or(Missing, |id| Entity(kind, Some(id)))
            }
            _ => return None,
        };
        Some((route, &[]))
    }

    /// Адреса, которые занимают очередь тяжёлых запросов.
    pub(super) fn heavy(&self) -> bool {
        use Route::*;
        matches!(
            self,
            Events | History | Aggregate | Communications | StageTimes | Report(_)
        )
    }
    /// Список с поиском по параметру `query`.
    pub(super) fn searches(&self) -> bool {
        use Route::*;
        matches!(
            self,
            Leads(None) | Entity(_, None) | Tasks | Tags(_) | Unsorted
        )
    }
}

/// Адрес и разобранные параметры одного запроса v4.
pub(super) struct Input {
    path: String,
    raw: String,
    pub(super) args: Arg,
}

impl Input {
    pub(super) fn new(uri: &Uri) -> Self {
        // URLSearchParams снимает один вопросительный знак в начале строки.
        let raw = uri.query().unwrap_or_default();
        let raw = raw.strip_prefix('?').unwrap_or(raw);
        Self {
            path: uri.path().into(),
            raw: raw.into(),
            args: Arg::parse(raw),
        }
    }
    pub(super) fn with(&self, name: &str) -> bool {
        self.args["with"].strings().iter().any(|s| s == name)
    }
    fn with_total(&self) -> bool {
        self.args["with_total"].string() == "1"
    }
    /// Текст поиска: массив и объект в `query` поиска не задают.
    pub(super) fn search(&self) -> &str {
        self.args["query"].text()
    }
    // Ссылка с заменёнными параметрами. URLSearchParams.set ставит значение
    // на место первого и снимает повторы.
    fn link(&self, set: &[(&str, &str)], delete: &[&str]) -> Value {
        let mut out = Serializer::new(String::new());
        let mut seen = vec![false; set.len()];
        for (k, v) in parse(self.raw.as_bytes()) {
            if delete.contains(&&*k) {
                continue;
            }
            match set.iter().position(|(name, _)| *name == k) {
                Some(i) if std::mem::replace(&mut seen[i], true) => {}
                Some(i) => {
                    out.append_pair(&k, set[i].1);
                }
                None => {
                    out.append_pair(&k, &v);
                }
            }
        }
        for ((k, v), seen) in set.iter().zip(seen) {
            if !seen {
                out.append_pair(k, v);
            }
        }
        json!({"href":format!("{}?{}",self.path,out.finish())})
    }
}

pub fn unix(db: &Connection, v: &Value) -> Option<i64> {
    let s = v.as_str()?;
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d.timestamp());
    }
    if let Ok(d) = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f") {
        return Some(d.and_utc().timestamp());
    }
    // toUnix дописывает Z для даты и времени с пробелом. Только ISO с T
    // без зоны Date.parse читает в часовом поясе процесса, как модификатор utc.
    if !matches!(s.as_bytes(), [_, _, _, _, b'-', _, _, b'-', _, _, ..]) {
        return None;
    }
    let sql = if let Some((_, time)) = s.split_once('T')
        && !time.contains(['Z', '+', '-'])
    {
        "SELECT unixepoch(?,'utc')"
    } else {
        "SELECT unixepoch(?)"
    };
    db.prepare_cached(sql)
        .ok()?
        .query_row([s], |r| r.get(0))
        .ok()
}

fn empty() -> JsonResponse {
    let mut res = JsonResponse::new(204, String::new());
    for name in ["etag", "content-type", "content-length"] {
        res.headers.remove(name);
    }
    res
}
fn dictionary(key: &str, items: Vec<Value>) -> JsonResponse {
    if items.is_empty() && key != "pipelines" {
        return empty();
    }
    ok(json!({"_total_items":items.len(),"_embedded":{(key):items}}))
}

struct Page<'a> {
    r: &'a Input,
    number: i64,
    limit: i64,
    offset: i64,
}
impl<'a> Page<'a> {
    fn parse(r: &'a Input) -> Option<Self> {
        Self::sized(r, 50, 250)
    }
    fn sized(r: &'a Input, default: i64, max: i64) -> Option<Self> {
        let get = |name: &str, default| match &r.args[name] {
            Arg::None => Some(default),
            value => value.positive(),
        };
        let number = get("page", 1)?;
        let limit = get("limit", default)?.min(max);
        Some(Self {
            r,
            number,
            limit,
            offset: (number - 1).saturating_mul(limit),
        })
    }
    fn link(&self, page: i64) -> Value {
        let (page, limit) = (page.to_string(), self.limit.to_string());
        self.r.link(&[("page", &page), ("limit", &limit)], &[])
    }
    fn list(&self, key: &str, mut rows: Vec<Value>, total: Option<i64>) -> JsonResponse {
        let more = rows.len() > self.limit as usize;
        rows.truncate(self.limit as usize);
        self.page(key, rows, total, more)
    }

    fn page<T: serde::Serialize>(
        &self,
        key: &str,
        rows: Vec<T>,
        total: Option<i64>,
        more: bool,
    ) -> JsonResponse {
        // Порядок полей входит в ETag. Сериализуем страницу один раз, включая
        // типизированные карточки, без промежуточного дерева для каждой строки.
        #[derive(serde::Serialize)]
        struct List<'a, T> {
            _page: i64,
            #[serde(skip_serializing_if = "Option::is_none")]
            _total_items: Option<i64>,
            _links: Value,
            _embedded: std::collections::BTreeMap<&'a str, Vec<T>>,
        }
        if rows.is_empty() {
            return empty();
        }
        let mut links = json!({"self":self.link(self.number)});
        if more {
            links["next"] = self.link(self.number + 1);
        }
        if self.number > 1 {
            links["prev"] = self.link(self.number - 1);
        }
        ok(List {
            _page: self.number,
            _total_items: total,
            _links: links,
            _embedded: std::collections::BTreeMap::from([(key, rows)]),
        })
    }
}

/// Параметры запроса, который собирают по частям.
type Params = Vec<(String, rusqlite::types::Value)>;

/// Какие из связанных записей показать номером. Общему ключу — все.
#[derive(Default)]
struct Shown(Option<std::collections::HashSet<i64>>);
impl Shown {
    fn all(&self) -> bool {
        self.0.is_none()
    }
    fn has(&self, id: i64) -> bool {
        id != 0 && self.0.as_ref().is_none_or(|seen| seen.contains(&id))
    }
}

impl Context<'_> {
    // Отбор называет больше параметров, чем нужно счётчику или одной части
    // объединения: лишние пропускаем.
    fn prepare(
        &self,
        sql: &str,
        params: &Params,
        extra: &[(&str, &dyn ToSql)],
    ) -> Result<rusqlite::CachedStatement<'_>> {
        let mut stmt = self.db.prepare_cached(sql)?;
        self.p.bind(&mut stmt)?;
        let named = params
            .iter()
            .map(|(name, v)| (name.as_str(), v as &dyn ToSql));
        for (name, value) in named.chain(extra.iter().copied()) {
            if let Some(i) = stmt.parameter_index(name)? {
                stmt.raw_bind_parameter(i, value)?;
            }
        }
        Ok(stmt)
    }
    fn select(
        &self,
        sql: &str,
        params: &Params,
        extra: &[(&str, &dyn ToSql)],
    ) -> Result<Vec<Value>> {
        self.prepare(sql, params, extra)?
            .raw_query()
            .mapped(object)
            .collect()
    }

    // Личному ключу номер чужой записи рядом с видимой отдаём пустым. Удалённые записи
    // остаются: их видимость та же.
    fn shown(&self, kind: Record, ids: impl Iterator<Item = i64>) -> Result<Shown> {
        if !self.p.personal_key() {
            return Ok(Shown(None));
        }
        let ids = ids.filter(|id| *id > 0).collect::<Vec<_>>();
        if ids.is_empty() {
            return Ok(Shown(Some(Default::default())));
        }
        let sql = format!(
            "SELECT x.id FROM {} x WHERE x.id IN (SELECT value FROM json_each(@ids)) AND {}",
            kind.table(),
            self.p.row_sql(kind, "x")
        );
        let rows = self.rows(&sql, &[("@ids", &json!(ids).to_string())])?;
        Ok(Shown(Some(rows.iter().map(|r| num(&r["id"])).collect())))
    }

    pub(super) fn v4(&self, route: &Route, r: &Input) -> Result<JsonResponse> {
        use Route::*;
        match route {
            Notes(kind, id) => self.notes(r, *kind, *id),
            Unsorted => self.unsorted(r),
            Events => self.events(r),
            History => self.history(r),
            Aggregate => self.aggregate(r),
            Communications => self.communications(r),
            StageTimes => self.stage_times(r),
            Missing => Ok(error(404, "Маршрут не найден")),
            // Отчёт считает сервер: Keyed::report.
            Report(_) => Err(rusqlite::Error::InvalidQuery),
            Entity(kind, id) => self.people(r, *kind, *id),
            Leads(id) => self.leads(r, *id),
            Tasks => self.tasks(r),
            Account => self.account(r),
            Users(id) => self.users(r, *id),
            Pipelines(id) => self.v4_pipelines(*id, false),
            Statuses(id) => self.v4_pipelines(Some(*id), true),
            Reasons => {
                let rows = self.rows(
                    "SELECT id,name,hidden,created_at FROM loss_reasons ORDER BY position,id",
                    &[],
                )?;
                let items=rows.into_iter().enumerate().map(|(i,r)|{
                    let time=unix(self.db,&r["created_at"]);
                    json!({"id":r["id"],"name":r["name"],"sort":i+1,"is_hidden":r["hidden"]==1,
                        "created_at":time,"updated_at":time,"_links":{"self":{"href":format!("/api/v4/leads/loss_reasons/{}",r["id"])}}})
                }).collect();
                Ok(dictionary("loss_reasons", items))
            }
            Fields(kind) => {
                let rows = self.rows(
                    "SELECT id,name,field_type,options_json,sort_order FROM custom_fields
                    WHERE entity_type=@kind ORDER BY sort_order,id",
                    &[("@kind", kind)],
                )?;
                let mut out = vec![];
                for f in rows {
                    if !self
                        .p
                        .show_field(*kind == "deal", f["id"].as_i64().unwrap_or_default())
                    {
                        continue;
                    }
                    let opts: Vec<Value> =
                        serde_json::from_str(f["options_json"].as_str().unwrap_or(""))
                            .unwrap_or_default();
                    let enums = (!opts.is_empty()).then(|| {
                        opts.into_iter()
                            .enumerate()
                            .map(|(i, value)| json!({"id":i+1,"value":value,"sort":i}))
                            .collect::<Vec<_>>()
                    });
                    // В проекции v4 нет api_only, даже когда в таблице он установлен.
                    out.push(json!({"id":f["id"],"name":f["name"],"type":f["field_type"],"sort":f["sort_order"],
                        "code":null,"is_api_only":false,"enums":enums}));
                }
                Ok(dictionary("custom_fields", out))
            }
            Tags(kind) => {
                let Some(page) = Page::parse(r) else {
                    return Ok(error(400, "Проверьте пагинацию"));
                };
                let tags = crate::entities::api_tags(self.db, self.p, *kind)?;
                let needle = r.search().trim_matches(crate::space).to_lowercase();
                let items = tags
                    .into_iter()
                    .filter(|tag| needle.is_empty() || tag.to_lowercase().contains(&needle))
                    .skip(page.offset as usize)
                    .take(page.limit as usize + 1)
                    .map(|name| json!({"id":null,"name":name,"color":null}))
                    .collect();
                Ok(page.list("tags", items, None))
            }
        }
    }

    fn task_types(&self) -> Result<Vec<Value>> {
        // Сортируем только уникальные типы. ORDER BY внутри DISTINCT построил бы дерево на все задачи.
        let mut types = self
                .rows(
                    "SELECT task_type FROM (SELECT DISTINCT task_type FROM tasks WHERE task_type<>'') ORDER BY task_type",
                    &[],
                )?
                .into_iter()
                .map(|r| r["task_type"].clone())
                .collect::<Vec<_>>();
        let base = ["Связаться", "Встреча"];
        for name in base {
            if !types.iter().any(|v| v == name) {
                types.insert(0, json!(name));
            }
        }

        Ok(types)
    }
    fn account(&self, r: &Input) -> Result<JsonResponse> {
        let name:String=self.db.query_row("SELECT COALESCE(NULLIF((SELECT value FROM app_settings WHERE key='name'),''),'today CRM')",[],|r|r.get(0))?;
        let mut info = json!({});
        if r.with("task_types") {
            // Для общих номеров нужны в том числе типы удалённых задач.

            let types = self.task_types()?;
            let base = ["Связаться", "Встреча"];
            let mut seen = std::collections::HashSet::new();
            if self.p.personal_key() {
                let scope = self.p.list_sql(Record::Task, "t");
                let sql = format!(
                    "SELECT DISTINCT t.task_type FROM tasks t WHERE t.deleted_at IS NULL AND t.task_type<>'' AND {scope}"
                );
                for row in self.rows(&sql, &[])? {
                    seen.insert(row["task_type"].clone());
                }
            }
            info["task_types"] = Value::Array(
                types
                    .into_iter()
                    .enumerate()
                    .filter(|(_, name)| {
                        !self.p.personal_key()
                            || base.iter().any(|v| name == v)
                            || seen.contains(name)
                    })
                    .map(|(i, name)| json!({"id":i+1,"name":name}))
                    .collect(),
            );
        }
        if r.with("users_groups") {
            info["users_groups"] = self
                .rows("SELECT id,name FROM user_groups ORDER BY id", &[])?
                .into();
        }
        Ok(ok(
            json!({"id":1,"name":name,"subdomain":null,"currency":"RUB","country":"RU","is_today_crm":true,"_embedded":info}),
        ))
    }

    fn users(&self, r: &Input, id: Option<i64>) -> Result<JsonResponse> {
        let scope = if self.p.role().guest() {
            format!("u.id IN ({})", self.p.guest_users_sql())
        } else {
            "1".into()
        };
        let sql = format!(
            "SELECT u.id,u.name,u.email,u.group_id,coalesce(r.kind='owner',0) is_admin
            FROM users u LEFT JOIN roles r ON r.id=u.role_id WHERE {scope}"
        );
        let user = |u: Value| {
            let mut row = json!({"id":u["id"],"name":u["name"]});
            if let Some(email) = u.get("email") {
                row["email"] = email.clone();
            }
            row["rights"] =
                json!({"is_admin":u["is_admin"]==1,"is_active":true,"group_id":u["group_id"]});
            row
        };
        if let Some(id) = id {
            let rows = self.rows(&format!("{sql} AND u.id=@id"), &[("@id", &id)])?;
            return Ok(match rows.into_iter().next() {
                Some(row) => ok(user(self.p.present(Kind::User, row)?)),
                None => error(404, "Пользователь не найден"),
            });
        }
        let Some(page) = Page::parse(r) else {
            return Ok(error(400, "Проверьте пагинацию"));
        };
        let rows = self.rows(
            &format!("{sql} ORDER BY u.id LIMIT @count OFFSET @offset"),
            &[("@count", &(page.limit + 1)), ("@offset", &page.offset)],
        )?;
        Ok(page.list(
            "users",
            self.p
                .present_all(Kind::User, rows)?
                .into_iter()
                .map(user)
                .collect(),
            None,
        ))
    }

    fn v4_pipelines(&self, id: Option<i64>, only_stages: bool) -> Result<JsonResponse> {
        let scope = self.p.list_sql(Record::Pipeline, "p");
        let pipes=self.rows(&format!("SELECT p.id,p.name,p.sort_order,p.archived_at FROM pipelines p WHERE {scope} ORDER BY p.sort_order,p.id"),&[])?;
        let stages=self.rows(&format!("SELECT s.id,s.pipeline_id,s.name,s.color,s.kind,s.sort_order
            FROM stages s JOIN pipelines p ON p.id=s.pipeline_id WHERE {scope} ORDER BY s.pipeline_id,s.sort_order,s.id"),&[])?;
        let mut items = vec![];
        let mut first = true;
        for p in pipes {
            let archived = p["archived_at"].as_str().is_some_and(|v| !v.is_empty());
            let main = first && !archived;
            first &= archived;
            if id.is_some_and(|id| p["id"] != id) {
                continue;
            }
            let statuses=stages.iter().filter(|s|s["pipeline_id"]==p["id"]).map(|s|json!({
                "id":s["id"],"name":s["name"],"sort":s["sort_order"],"pipeline_id":s["pipeline_id"],
                "color":s["color"],"type":0,"is_editable":true,"kind":s["kind"]
            })).collect::<Vec<_>>();
            if only_stages {
                return Ok(dictionary("statuses", statuses));
            }
            items.push(
                json!({"id":p["id"],"name":p["name"],"sort":p["sort_order"],"is_main":main,
                "is_archive":archived,"is_unsorted_on":true,"_embedded":{"statuses":statuses}}),
            );
        }
        Ok(if only_stages {
            empty()
        } else if id.is_some() {
            items
                .pop()
                .map(ok)
                .unwrap_or_else(|| error(404, "Воронка не найдена"))
        } else {
            dictionary("pipelines", items)
        })
    }
}
