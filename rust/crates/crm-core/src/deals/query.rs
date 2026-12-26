use super::{Handler, JsonResponse, Policy, Record, error, rows::bind};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, Result, types::Value as Param};
use serde_json::{Value, json};
use std::sync::LazyLock;

pub(crate) struct Query {
    pub conditions: String,
    pub search_ids: bool,
    pub searching: bool,
    values: Vec<Param>,
    sort_field: Option<i64>,
    pub order: String,
    pub per: i64,
    pub page: Page,
    pub joins: &'static str,
}

use crate::query::{Page, Query as Params, digits, number, positive as int};
pub(super) use crate::space;
fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Array(a) => a.iter().map(text).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
        Value::Number(n) if n.as_f64().is_some_and(|x| x.fract() == 0.) => {
            n.as_f64().unwrap().to_string()
        }
        _ => v.to_string(),
    }
}

pub(crate) const CLOSED: &str = "(CASE WHEN s.kind IN ('won','lost') THEN (SELECT h.created_at FROM deal_stage_history h WHERE h.deal_id=d.id ORDER BY h.id DESC LIMIT 1) END)";

impl Query {
    pub fn apply(&self, p: &Policy<'_>, stmt: &mut rusqlite::Statement<'_>) -> Result<()> {
        p.bind(stmt)?;
        if let Some(id) = self.sort_field
            && let Some(i) = stmt.parameter_index("@sortField")?
        {
            stmt.raw_bind_parameter(i, id)?;
        }
        for (i, v) in self.values.iter().enumerate() {
            bind(stmt, &format!("@arg{}", i + 1), v)?;
        }
        Ok(())
    }
    /// Те же параметры для запроса, который собирают вне этого модуля.
    pub fn params(&self) -> impl Iterator<Item = (String, Param)> + '_ {
        let named = self.values.iter().enumerate();
        named.map(|(i, v)| (format!("@arg{}", i + 1), v.clone()))
    }
    fn and(&mut self, sql: &str) {
        self.conditions.push_str(" AND ");
        self.conditions.push_str(sql);
    }
    fn argument(&mut self, value: impl Into<Param>) -> String {
        self.values.push(value.into());
        format!("@arg{}", self.values.len())
    }
    fn bind(&mut self, sql: &str, value: impl Into<Param>) {
        let arg = self.argument(value);
        self.and(&sql.replace('?', &arg));
    }
    fn list(&mut self, col: &str, items: Value) {
        self.bind(
            &format!("{col} IN (SELECT value FROM json_each(?))"),
            items.to_string(),
        );
    }
    fn range(&mut self, col: &str, range: &str) -> bool {
        static ISO: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]{1,3})?Z$")
                .unwrap()
        });
        let mut valid = false;
        for (value, op) in range.split('~').zip([">=", "<="]) {
            if ISO.is_match(value) {
                self.bind(
                    &format!("julianday({col}) {op} julianday(?)"),
                    value.to_owned(),
                );
                valid = true;
            }
        }
        valid
    }
    fn filter(&mut self, f: &Value, policy: &Policy<'_>, range: &str) -> Result<(), JsonResponse> {
        for (key, col) in [
            ("owners", "CAST(d.owner_id AS TEXT)"),
            ("ids", "CAST(d.id AS TEXT)"),
            ("tags", ""),
            ("sources", "TRIM(COALESCE(d.source,''))"),
            ("createdBy", "CAST(COALESCE(d.created_by,0) AS TEXT)"),
            ("updatedBy", "CAST(COALESCE(d.updated_by,0) AS TEXT)"),
        ] {
            let Some(items) = f[key].as_array() else {
                continue;
            };
            if items.is_empty() && key != "ids" {
                continue;
            }
            let values: Vec<_> = items
                .iter()
                .take(if key == "ids" { 5000 } else { 200 })
                .map(text)
                .filter(|s| key != "ids" || digits(s))
                .collect();
            if key == "tags" {
                self.bind(
                    "EXISTS (SELECT 1 FROM json_each(?) t WHERE has_entity_tag(d.tags,t.value))",
                    json!(values).to_string(),
                );
            } else {
                self.list(col, json!(values))
            }
        }
        if let Some(fields) = f["fields"].as_object() {
            // Object.entries сначала перечисляет целочисленные ключи по возрастанию.
            let mut entries: Vec<_> = fields.iter().collect();
            entries.sort_by_key(|(k, _)| {
                k.parse::<u32>()
                    .ok()
                    .filter(|i| i.to_string() == **k)
                    .unwrap_or(u32::MAX)
            });
            for (id, v) in entries.into_iter().take(50) {
                if v.as_array().map_or_else(
                    || {
                        v == false
                            || v.as_f64() == Some(0.)
                            || text(v).trim_matches(space).is_empty()
                    },
                    Vec::is_empty,
                ) {
                    continue;
                }
                let cell = if let Some(id) = int(id).filter(|_| digits(id)) {
                    let id = self.argument(id);
                    format!(
                        "COALESCE((SELECT v.value FROM custom_field_values v JOIN custom_fields cf ON cf.id=v.field_id AND cf.entity_type='deal' WHERE v.entity_id=d.id AND v.field_id={id}),'')"
                    )
                } else {
                    "''".into()
                };
                if let Some(arr) = v.as_array() {
                    if !arr.is_empty() {
                        self.list(
                            &cell,
                            json!(
                                arr.iter()
                                    .take(200)
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                            ),
                        )
                    }
                } else {
                    self.substring(&cell, v)
                }
            }
        }
        for (key, col) in [
            ("name", "d.name"),
            ("source", "d.source"),
            ("tag", "d.tags"),
        ] {
            self.substring(col, &f[key]);
        }
        let owner = &f["owner"];
        if !owner.is_null() && owner != "" && owner != false && owner != 0 {
            self.bind("CAST(d.owner_id AS TEXT)=?", text(owner));
        }
        for (key, col) in [("stageIds", "d.stage_id"), ("pipelineIds", "s.pipeline_id")] {
            if let Some(arr) = f[key].as_array().filter(|a| !a.is_empty()) {
                let ids: Vec<_> = arr
                    .iter()
                    .filter_map(Value::as_f64)
                    .filter(|n| n.fract() == 0.)
                    .collect();
                self.list(col, json!(ids));
            }
        }
        for (key, op) in [("priceFrom", ">="), ("priceTo", "<=")] {
            let Some(v) = f.get(key).filter(|v| *v != "") else {
                continue;
            };
            let n = match v {
                Value::Bool(b) => Some(i32::from(*b) as f64),
                _ if text(v).trim_matches(space).is_empty() => Some(0.),
                _ => number(&text(v)),
            };
            if let Some(n) = n.filter(|n| n.is_finite()) {
                self.bind(&format!("COALESCE(d.price,0){op}?"), n)
            }
        }
        let col = if f["dateField"] == "updated" {
            "d.updated_at"
        } else {
            "d.created_at"
        };
        if !self.range(col, range) {
            static DAY: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$").unwrap());
            // Без интервала браузера день начинается в полночь по Москве.
            for (key, op, time) in [
                ("createdFrom", ">=", "00:00:00.000"),
                ("createdTo", "<=", "23:59:59.999"),
            ] {
                let day = text(&f[key]);
                if DAY.is_match(&day) {
                    // Date.parse допускает переход 31 февраля в март, но не 32-е число.
                    if !("01"..="12").contains(&&day[5..7]) || !("01"..="31").contains(&&day[8..]) {
                        return Err(error(500, "Ошибка сервера"));
                    }
                    self.bind(
                        &format!("julianday({col}) {op} julianday(?)"),
                        format!("{day}T{time}+03:00"),
                    );
                }
            }
        }
        match f["preset"].as_str() {
            Some("open") => self.and("s.kind='active'"),
            Some("mine") => self.and("s.kind='active' AND d.owner_id=@me"),
            Some("won") => self.and("s.kind='won'"),
            Some("lost") => self.and("s.kind='lost'"),
            _ => {}
        }
        let tasks = format!(
            "SELECT COUNT(*) FROM tasks t WHERE t.deal_id=d.id AND t.deleted_at IS NULL AND t.completed_at IS NULL AND {}",
            policy.row_sql(Record::Task, "t")
        );
        if f["tasks"] == "none" || f["preset"] == "noTasks" {
            self.and(&format!("({tasks})=0"))
        }
        if f["tasks"] == "open" {
            self.and(&format!("({tasks})>0"))
        }
        if f["tasks"] == "overdue" || f["preset"] == "overdue" {
            self.and(&format!(
                "({tasks} AND datetime(t.due_at)<datetime('now'))>0"
            ))
        }
        Ok(())
    }

    fn substring(&mut self, col: &str, v: &Value) {
        let s = text(v).trim_matches(space).to_lowercase();
        if !s.is_empty() && v != false && v.as_f64() != Some(0.) {
            self.bind(&format!("instr(ru_lower({col}),?)>0"), s)
        }
    }
}

pub(crate) fn parse(
    db: &Connection,
    args: &Params,
    policy: &Policy<'_>,
    handler: &Handler,
) -> Result<Result<Query, JsonResponse>> {
    let get = |key: &str| {
        if matches!(handler, Handler::Facets) && key != "pipeline_id" {
            ""
        } else {
            args.single(key)
        }
    };
    let mut q = Query {
        conditions: if get("deleted") == "1" {
            "d.deleted_at IS NOT NULL"
        } else {
            "d.deleted_at IS NULL"
        }
        .into(),
        values: vec![],
        search_ids: false,
        searching: args.searching(),
        sort_field: None,
        joins: "",
        order: String::new(),
        page: args.page(3000, 3000),
        per: if args.contains("per") {
            args.decimal("per").clamp(0, 200)
        } else {
            50
        },
    };
    match get("pipeline_id") {
        "all" => q.and("p.archived_at IS NULL"),
        "any" => {}
        v => {
            let ids: Vec<_> = v.split(',').filter_map(int).take(200).collect();
            for &id in &ids {
                if policy.hidden_pipeline(id)? {
                    return Ok(Err(error(404, "Воронка не найдена")));
                }
            }
            match ids.as_slice() {
                [] => return Ok(Err(error(400, "Укажите воронку"))),
                [id] => q.bind("s.pipeline_id=?", *id),
                _ => q.list("s.pipeline_id", json!(ids)),
            }
        }
    }
    let ids: Vec<_> = get("ids").split(',').filter_map(int).take(1000).collect();
    if !ids.is_empty() {
        q.list("d.id", json!(ids))
    }
    for (key, col) in [
        ("created_range", "d.created_at"),
        ("updated_range", "d.updated_at"),
        ("closed_range", CLOSED),
    ] {
        q.range(col, get(key));
    }
    q.and(&policy.list_sql(Record::Deal, "d"));
    for (key, col) in [("owner_id", "d.owner_id"), ("stage_id", "d.stage_id")] {
        if let Some(id) = int(get(key)) {
            q.bind(&format!("{col}=?"), id)
        }
    }
    let raw = get("filter");
    let filter = if raw.encode_utf16().count() <= 20000 {
        serde_json::from_str(raw).unwrap_or_default()
    } else {
        Value::Null
    };
    if let Err(r) = q.filter(&filter, policy, get("range")) {
        return Ok(Err(r));
    }
    if !matches!(handler, Handler::Facets) {
        search(db, policy, &mut q, &args.text("q", 120))?;
    }
    let key = get("sort");
    q.joins = joins(key);
    q.sort_field = key
        .strip_prefix("field:")
        .filter(|s| digits(s))
        .and_then(int);
    q.order = order(
        db,
        key,
        get("dir"),
        policy,
        matches!(handler, Handler::Board) || get("order") == "board",
    )?;
    if matches!(handler, Handler::List) && q.page.offset == i64::MAX {
        return Ok(Err(error(500, "Ошибка сервера")));
    }
    Ok(Ok(q))
}

// Лёгкая выборка номеров соединяет только таблицу ключа сортировки.
// Для этапа и воронки достаточно уже присоединённых s и p.
fn joins(key: &str) -> &'static str {
    match key {
        "contact" => "LEFT JOIN contacts c ON c.id=d.contact_id AND c.deleted_at IS NULL",
        "company" => "LEFT JOIN companies co ON co.id=d.company_id AND co.deleted_at IS NULL",
        "owner" => "LEFT JOIN users u ON u.id=d.owner_id",
        _ => "",
    }
}

fn order(
    db: &Connection,
    key: &str,
    direction: &str,
    policy: &Policy<'_>,
    board: bool,
) -> Result<String> {
    let dir = if direction == "desc" { "DESC" } else { "ASC" };
    let tie = "d.updated_at DESC,d.id DESC";
    let column = match key {
        "price" => return Ok(format!("COALESCE(d.price,0) {dir},{tie}")),
        "funnel" => {
            return Ok(format!(
                "s.sort_order ASC,s.id ASC,COALESCE(d.board_position,-d.id) ASC,{tie}"
            ));
        }
        "created" | "updated" => {
            return Ok(format!(
                "(d.{key}_at IS NULL OR d.{key}_at='') ASC,d.{key}_at {dir},{tie}"
            ));
        }
        "name" => "d.name",
        "contact" => "c.name",
        "company" => "co.name",
        "stage" => "s.name",
        "loss_reason" => "d.loss_reason",
        "owner" => "u.name",
        "source" => "d.source",
        "tags" => "d.tags",
        "pipeline" => "p.name",
        _ => {
            if let Some(field) = key.strip_prefix("field:").filter(|s| digits(s)) {
                let Some(id) = int(field) else {
                    return Ok(tie.into());
                };
                let kind: Option<String> = db
                    .query_row(
                        "SELECT field_type FROM custom_fields WHERE id=? AND entity_type='deal'",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(kind) = kind else {
                    return Ok(tie.into());
                };
                let cell = "(SELECT v.value FROM custom_field_values v WHERE v.entity_id=d.id AND v.field_id=@sortField)";
                let value = if kind == "number" {
                    format!("COALESCE(CAST({cell} AS REAL),0)")
                } else {
                    format!("ru_sort_key({cell})")
                };
                return Ok(format!(
                    "({cell} IS NULL OR {cell}='') ASC,{value} {dir},{tie}"
                ));
            }
            return Ok(if board {
                format!("COALESCE(d.board_position,-d.id) ASC,{tie}")
            } else {
                tie.into()
            });
        }
    };
    let column = match key {
        "contact" | "company" => policy.masked_name_sql(column),
        _ => column.to_owned(),
    };
    Ok(format!(
        "({column} IS NULL OR {column}='') ASC,ru_sort_key({column}) {dir},{tie}"
    ))
}

// Номера из FTS нужны счётчику и каждой колонке доски. Собираем один раз
// и передаём списком, иначе каждый этап повторяет проход по триграммам.
fn search(db: &Connection, p: &Policy<'_>, q: &mut Query, asked: &str) -> Result<()> {
    use crate::access::present::{Search, search_nothing};
    use crate::sql::search::terms::{Terms, selected};
    let asked = asked.trim_matches(space);
    if asked.is_empty() {
        return Ok(());
    }
    let text = p.search_terms(asked);
    let only_id = search_nothing(asked, &text);
    let id = if only_id { asked } else { &text };
    let exact = id.parse::<i64>().ok().filter(|n| n.to_string() == id);
    if only_id {
        if let Some(n) = exact {
            q.bind("d.id=?", n)
        } else {
            q.and("d.id IN (SELECT NULL WHERE 0)")
        }
        return Ok(());
    }
    let types = selected(
        &[Search::Deal, Search::Contact, Search::Company]
            .into_iter()
            .flat_map(|k| p.search_types(k, true))
            .collect::<Vec<_>>(),
    );
    let terms = Terms::parse(&text).typos(db, &types)?;
    let hits = terms.hits(db, &types)?;
    let mut branches = Vec::new();
    let mut params = Vec::new();
    if let Some(n) = exact {
        params.push(n.to_string());
        branches.push("SELECT CAST(?1 AS INTEGER) id".to_string())
    }
    for kind in types {
        if hits.ids(kind).is_empty() {
            continue;
        }
        params.push(hits.get(kind));
        let list = format!("SELECT value FROM json_each(?{})", params.len());
        match kind{
 "deal"|"deal_text"=>branches.push(list),
 "contact"|"contact_details"|"contact_notes"=>{
 branches.push(format!("SELECT id FROM deals WHERE contact_id IN ({list})"));
 branches.push(format!("SELECT deal_id FROM deal_contacts WHERE contact_id IN ({list})"));
 }
 "company"|"company_details"|"company_notes"=>branches.push(format!("SELECT id FROM deals WHERE company_id IN ({list})")),
 "note"=>branches.push(format!("SELECT deal_id FROM notes WHERE id IN ({list})")),
 "communication"=>branches.push(format!("SELECT deal_id FROM deal_communications WHERE id IN ({list}) AND deal_id IS NOT NULL")),
 _=>return Err(rusqlite::Error::InvalidQuery)
 }
    }
    if branches.is_empty() {
        q.and("d.id IN (SELECT NULL WHERE 0)");
        return Ok(());
    }
    let ids = if branches.len() == 1 && branches[0].starts_with("SELECT value") {
        params.remove(0)
    } else {
        db.query_row(
            &format!(
                "WITH found(id) AS ({}) SELECT json_group_array(id) FROM found",
                branches.join(" UNION ")
            ),
            rusqlite::params_from_iter(params),
            |r| r.get(0),
        )?
    };
    q.search_ids = true;
    q.bind("d.id IN (SELECT value FROM json_each(?))", ids);
    Ok(())
}
