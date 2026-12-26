use super::{
    cards::CHECKLIST,
    query::{digits, range, truncate},
    *,
};

const OPEN: &str = "t.completed_at IS NULL";
const OVERDUE: &str =
    "t.completed_at IS NULL AND t.due_at IS NOT NULL AND julianday(t.due_at)<julianday(@now)";
const ORDER: &str = "t.completed_at IS NOT NULL,t.due_at IS NULL,julianday(t.due_at),t.id DESC";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Plan {
    Screen,
    Page,
    First,
    Deep,
    // Подсчёт по группам v4: группировать можно по полям связанных записей.
    Group,
}

struct TaskQuery {
    from: String,
    links: String,
    more: String,
    today: Option<String>,
}

impl Read<'_> {
    fn task_query(
        &mut self,
        q: &Query,
        counts: bool,
        plan: Plan,
    ) -> Result<Result<TaskQuery, JsonResponse>> {
        let state = if counts { "all" } else { q.single("state") };
        let now: String =
            self.db
                .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |row| {
                    row.get(0)
                })?;
        self.bind("now", now);
        // При большом смещении дешевле один раз взять номера удалённых сделок
        // из покрывающего индекса, чем случайно читать сделки всех пропущенных задач.
        let deep = plan == Plan::Deep;
        let scope = match plan {
            Plan::Deep => self.policy.deep_task_sql(),
            Plan::First => self.policy.row_sql(Record::Task, "t"),
            _ => self.policy.list_sql(Record::Task, "t"),
        };
        let mut filters = vec![
            scope,
            if state == "deleted" {
                "t.deleted_at IS NOT NULL"
            } else {
                "t.deleted_at IS NULL"
            }
            .into(),
            if deep {
                "(t.deal_id IS NULL OR t.deal_id NOT IN (SELECT id FROM deals WHERE deleted_at IS NOT NULL))"
            } else {
                "(t.deal_id IS NULL OR d.deleted_at IS NULL)"
            }.into(),
            "(t.contact_id IS NULL OR (cx.id IS NOT NULL AND cx.deleted_at IS NULL))".into(),
            "(t.company_id IS NULL OR (cox.id IS NOT NULL AND cox.deleted_at IS NULL))".into(),
        ];
        let today = range(&q.string("today")).map(|r| self.due("today", r));
        match state {
            "done" => filters.push("t.completed_at IS NOT NULL".into()),
            "deleted" | "all" => (),
            "overdue" => filters.push(OVERDUE.into()),
            "today" => {
                filters.push(OPEN.into());
                filters.extend(today.clone());
            }
            _ => filters.push(OPEN.into()),
        }
        let mut by_id = false;
        let mut linked = plan == Plan::Group;
        for (key, col) in [
            ("owners", "CAST(t.owner_id AS TEXT)"),
            ("authors", "CAST(t.created_by AS TEXT)"),
            ("types", "COALESCE(NULLIF(t.task_type,''),'Связаться')"),
            ("pipelines", "CAST(s.pipeline_id AS TEXT)"),
            ("ids", "t.id"),
            ("deal_ids", "dv.id"),
            ("contact_ids", "c.id"),
            ("company_ids", "co.id"),
        ] {
            let list = q.list(key);
            if list.is_empty() {
                continue;
            }
            // Номера авторов, исполнителей и воронок Node сравнивает как строки, «01» отличается от «1».
            let values = match key {
                "types" => json!(list),
                "owners" | "authors" | "pipelines" => {
                    json!(list.into_iter().filter(|s| digits(s)).collect::<Vec<_>>())
                }
                _ => json!(q.numbers(key)),
            };
            by_id |= key == "ids";
            linked |= matches!(
                key,
                "pipelines" | "deal_ids" | "contact_ids" | "company_ids"
            );
            self.bind(key, values.to_string());
            filters.push(format!("{col} IN (SELECT value FROM json_each(@{key}))"));
        }
        for (key, col) in [
            ("owner", "t.owner_id"),
            ("stage", "s.id"),
            ("pipeline", "s.pipeline_id"),
        ] {
            let v = q.single(key);
            if digits(v) {
                self.bind(key, v.parse::<f64>().unwrap());
                filters.push(format!("{col}=@{key}"));
                linked |= key != "owner";
            }
        }
        if !q.string("type").is_empty() {
            self.bind("type", q.text("type", 120));
            filters.push("t.task_type=@type".into());
        }
        if q.single("important") == "1" {
            filters.push("t.important".into())
        }
        let entity = match q.string("entity").as_str() {
            "deal" => Some("dv"),
            "contact" => Some("c"),
            "company" => Some("co"),
            "__proto__" | "constructor" | "toString" | "valueOf" | "hasOwnProperty" => {
                return Ok(Err(error(500, "Ошибка сервера")));
            }
            _ => None,
        };
        if let Some(a) = entity {
            linked = true;
            filters.push(format!("{a}.id IS NOT NULL"))
        }
        for (key, col) in [
            ("created_range", "t.created_at"),
            ("completed_range", "t.completed_at"),
        ] {
            if let Some((from, to)) = range(&q.string(key)) {
                for (suffix, op, val) in [("From", ">=", from), ("To", "<=", to)] {
                    if !val.is_empty() {
                        self.bind(&format!("{key}{suffix}"), val.to_owned());
                        filters.push(format!("julianday({col}){op}julianday(@{key}{suffix})"));
                    }
                }
            }
        }
        let due = q
            .string("due")
            .split(';')
            .filter_map(range)
            .take(20)
            .enumerate()
            .map(|(i, r)| self.due(&format!("due{i}"), r))
            .collect::<Vec<_>>();
        if !due.is_empty() {
            filters.push(format!("({})", due.join(" OR ")))
        }
        if let Some(win) = range(&q.string("window")) {
            filters.push(self.due("win", win))
        }
        match q.single("preset") {
            "mine" => filters.push("t.owner_id=@me".into()),
            "overdue" => filters.push(OVERDUE.into()),
            _ => (),
        }

        // Для счётчика и номеров страницы достаточно живых связей. Только фильтр по связанной
        // записи требует видимой связи уже на этом шаге. Имена читаем по номерам страницы.
        let links = format!(
            "LEFT JOIN deals dv ON dv.id=t.deal_id AND dv.deleted_at IS NULL AND {}
            LEFT JOIN contacts c ON c.id=t.contact_id AND c.deleted_at IS NULL AND {}
            LEFT JOIN companies co ON co.id=t.company_id AND co.deleted_at IS NULL AND {}
            LEFT JOIN stages s ON s.id=dv.stage_id",
            self.policy.row_sql(Record::Deal, "dv"),
            self.policy.row_sql(Record::Contact, "c"),
            self.policy.row_sql(Record::Company, "co")
        );
        let wanted = q.text("q", 120);
        let wanted = wanted.trim_matches(crate::space);
        let more = format!(
            "LEFT JOIN contacts dc ON dc.id=dv.contact_id AND dc.deleted_at IS NULL AND {}
            LEFT JOIN companies dco ON dco.id=dv.company_id AND dco.deleted_at IS NULL AND {}
            LEFT JOIN companies cco ON cco.id=c.company_id AND cco.deleted_at IS NULL AND {}",
            self.policy.row_sql(Record::Contact, "dc"),
            self.policy.row_sql(Record::Company, "dco"),
            self.policy.row_sql(Record::Company, "cco")
        );
        let join = if !wanted.is_empty() {
            filters.push(self.task_search(wanted)?);
            format!("{links} {more}")
        } else if linked {
            links.clone()
        } else {
            String::new()
        };
        // В v4 порядок по id позволяет остановиться на конце страницы. Перебор владельцев потребовал бы сортировки всех задач.
        let source = self.source(
            Record::Task,
            "t",
            by_id || !matches!(plan, Plan::Screen | Plan::Group),
        );
        let deal = if deep {
            ""
        } else {
            "LEFT JOIN deals d ON d.id=t.deal_id"
        };
        let from = format!(
            "FROM {source} {deal} LEFT JOIN contacts cx ON cx.id=t.contact_id
            LEFT JOIN companies cox ON cox.id=t.company_id {} WHERE {}",
            join,
            filters.join(" AND ")
        );

        Ok(Ok(TaskQuery {
            from,
            links,
            more,
            today,
        }))
    }

    fn due(&mut self, key: &str, (from, to): (&str, &str)) -> String {
        self.bind(
            &format!("{key}From"),
            if from.is_empty() {
                "0000-01-01T00:00:00.000Z"
            } else {
                from
            }
            .to_owned(),
        );
        self.bind(
            &format!("{key}To"),
            if to.is_empty() {
                "9999-12-31T23:59:59.999Z"
            } else {
                to
            }
            .to_owned(),
        );
        format!(
            "(t.due_at IS NOT NULL AND julianday(t.due_at) BETWEEN julianday(@{key}From) AND julianday(@{key}To))"
        )
    }

    pub(super) fn tasks(&mut self, q: &Query, counts: bool) -> Result<JsonResponse> {
        if !self.policy.may_list(Record::Task) {
            return Ok(forbidden());
        }
        let TaskQuery {
            from,
            links,
            more,
            today,
        } = match self.task_query(q, counts, Plan::Screen)? {
            Ok(parts) => parts,
            Err(e) => return Ok(e),
        };
        if counts {
            let due = today.as_deref().unwrap_or("1");
            return Ok(ok(self.one(&format!("SELECT COALESCE(SUM({OPEN}),0) open,COALESCE(SUM({OVERDUE}),0) overdue,
                COALESCE(SUM({OPEN} AND {due}),0) today,COALESCE(SUM(t.completed_at IS NOT NULL),0) done {from}"))?));
        }
        let page = q.page(3000, 3000);
        self.page(page);
        let order = today.map_or_else(
            || ORDER.to_owned(),
            |date| format!("(t.important AND {OPEN} AND {date}) DESC,{ORDER}"),
        );
        // Оконный счётчик экономит второй проход по живым связям. За концом
        // списка строка с числом не придёт, тогда считаем отдельно.
        let (ids, total) = {
            let mut stmt = self.statement(&format!(
                "SELECT t.id,COUNT(*) OVER() {from} ORDER BY {order} LIMIT @limit OFFSET @offset"
            ))?;
            let mut rows = stmt.raw_query();
            let mut ids = Vec::new();
            let mut total = 0;
            while let Some(row) = rows.next()? {
                ids.push(row.get::<_, i64>(0)?);
                total = row.get(1)?;
            }
            (ids, total)
        };
        if ids.is_empty() {
            let total = if page.offset > 0 {
                self.count(&from)?
            } else {
                0
            };
            return Ok(page_response(vec![], total, Some(page)));
        }
        self.bind("pageIds", json!(ids).to_string());
        let mut stmt=self.statement(&format!("SELECT t.*,dv.id deal_id,c.id contact_id,co.id company_id,dv.name deal_name,c.name contact_name,dc.name deal_contact_name,
            COALESCE(NULLIF(c.phone,''),NULLIF(dc.phone,'')) contact_phone,COALESCE(co.name,dco.name,cco.name) company_name,
            s.name stage_name,s.color stage_color,s.id deal_stage_id,s.pipeline_id,p.name pipeline_name,u.name owner_name,
            cu.name author_name,du.name deleted_by_name,{CHECKLIST} FROM tasks t {links}
            {more}
            LEFT JOIN pipelines p ON p.id=s.pipeline_id LEFT JOIN users u ON u.id=t.owner_id
            LEFT JOIN users cu ON cu.id=t.created_by LEFT JOIN users du ON du.id=t.deleted_by
            WHERE t.id IN (SELECT value FROM json_each(@pageIds))"))?;
        // Номера уже упорядочены. Второй ORDER BY над полными строками
        // копировал в сортировку и длинные результаты всех 3000 задач.
        let mut item = crate::response::page_objects(q.searching());
        let mut selected = stmt
            .raw_query()
            .mapped(|row| Ok((row.get::<_, i64>("id")?, item(row)?)))
            .collect::<Result<std::collections::HashMap<_, _>>>()?;
        let rows = ids
            .into_iter()
            .map(|id| {
                selected
                    .remove(&id)
                    .ok_or(rusqlite::Error::QueryReturnedNoRows)
            })
            .collect::<Result<Vec<_>>>()?;
        crate::response::list_page(
            self.policy.present_all(Kind::Task, rows)?,
            total,
            page,
            q.searching(),
        )
    }

    pub(super) fn checklist(&mut self, id: i64) -> Result<JsonResponse> {
        match self.policy.decide(Record::Task, id, Action::Read)? {
            Decision::Allowed => (),
            Decision::NotVisible => return Ok(error(404, "Задача не найдена")),
            Decision::Forbidden => return Ok(forbidden()),
        }
        self.bind("id", id);
        let items=self.rows("SELECT ci.id,ci.text,ci.sort_order,ci.done_at,ci.done_by,u.name done_by_name
            FROM task_checklist_items ci LEFT JOIN users u ON u.id=ci.done_by WHERE ci.task_id=@id ORDER BY ci.sort_order,ci.id")?;
        Ok(ok(
            json!({"items":self.policy.present_all(Kind::Checklist,items)?}),
        ))
    }
    pub(super) fn facets(&self) -> Result<JsonResponse> {
        let tasks = self.source(Record::Task, "t", false);
        let filter = format!(
            "t.deleted_at IS NULL AND {}",
            self.policy.list_sql(Record::Task, "t")
        );
        let types=self.rows(&format!("SELECT DISTINCT COALESCE(NULLIF(t.task_type,''),'Связаться') type FROM {tasks} WHERE {filter} ORDER BY 1"))?
            .into_iter().map(|mut row|row["type"].take()).collect::<Vec<_>>();
        let authors=self.rows(&format!("SELECT DISTINCT t.created_by id,u.name FROM {tasks} LEFT JOIN users u ON u.id=t.created_by
            WHERE t.created_by IS NOT NULL AND {filter} ORDER BY u.name"))?;
        let stages=self.rows(&format!("SELECT DISTINCT s.id,s.name,s.pipeline_id,p.name pipeline_name FROM {tasks}
            JOIN deals d ON d.id=t.deal_id AND d.deleted_at IS NULL AND {}
            JOIN stages s ON s.id=d.stage_id JOIN pipelines p ON p.id=s.pipeline_id WHERE {filter} ORDER BY p.sort_order,s.sort_order",self.policy.row_sql(Record::Deal,"d")))?;
        Ok(ok(json!({"types":types,"authors":authors,"stages":stages})))
    }
    pub(super) fn hints(&mut self, q: &Query) -> Result<JsonResponse> {
        let kind = q.string("type");
        self.bind(
            "type",
            if kind.is_empty() {
                "Связаться".into()
            } else {
                truncate(&kind, 100)
            },
        );
        // Последнее написание результата Node берёт среди всех типов своих задач.
        let rows=self.rows("SELECT lower(trim(completion_result)) k,COUNT(*) n,MAX(completed_at) last,
           (SELECT trim(t2.completion_result) FROM tasks t2 WHERE t2.owner_id=@me AND t2.deleted_at IS NULL
             AND lower(trim(t2.completion_result))=lower(trim(t.completion_result)) ORDER BY t2.completed_at DESC LIMIT 1) text
         FROM tasks t WHERE owner_id=@me AND deleted_at IS NULL AND completed_at IS NOT NULL
           AND julianday(completed_at)>=julianday('now','-90 days') AND trim(completion_result)<>''
           AND COALESCE(NULLIF(task_type,''),'Связаться')=@type
         GROUP BY k HAVING n>=2 ORDER BY n DESC,last DESC LIMIT 3")?;
        Ok(ok(
            json!({"hints":rows.into_iter().map(|mut r|r["text"].take()).collect::<Vec<_>>()}),
        ))
    }
}

/// Источник `FROM … WHERE …` и его параметры: задачи под псевдонимом t, видимые
/// сделка, контакт, компания и этап — dv, c, co и s.
pub(crate) fn api_task_groups(
    db: &Connection,
    policy: &Policy<'_>,
    q: &Query,
) -> Result<(String, Vec<(String, Param)>)> {
    let mut read = Read {
        db,
        policy,
        params: vec![],
    };
    let query = read
        .task_query(q, false, Plan::Group)?
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    Ok((query.from, read.params))
}

pub(crate) fn api_tasks(
    db: &Connection,
    policy: &Policy<'_>,
    q: &Query,
    page: Page,
    with_total: bool,
    simple: bool,
) -> Result<(Vec<Value>, Option<i64>)> {
    let mut read = Read {
        db,
        policy,
        params: vec![],
    };
    // На первой странице отдела без подсчёта итога проверяем видимость по мере
    // чтения. Сбор всех номеров отдела через UNION дороже, чем остановка на limit+1.
    let plan = if page.offset >= 10_000 {
        Plan::Deep
    } else if page.offset == 0
        && simple
        && !with_total
        && policy.people().is_some_and(|team| team.len() > 1)
    {
        Plan::First
    } else {
        Plan::Page
    };
    let TaskQuery { from, links, .. } = read
        .task_query(q, false, plan)?
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let total = if with_total {
        Some(read.count(&from)?)
    } else {
        None
    };
    read.page(page);
    let ids = read.rows(&format!(
        "SELECT t.id {from} ORDER BY t.id LIMIT @limit OFFSET @offset"
    ))?;
    if ids.is_empty() {
        return Ok((vec![], total));
    }
    read.bind(
        "pageIds",
        json!(ids.iter().map(|r| &r["id"]).collect::<Vec<_>>()).to_string(),
    );
    let rows = read.rows(&format!(
        "SELECT t.id,t.title,t.created_by,t.owner_id,t.created_at,t.completed_at,t.deleted_at,
        t.duration_minutes,t.completion_result,t.task_type,t.due_at,t.all_day,t.important,
        dv.id deal_id,c.id contact_id,co.id company_id FROM tasks t {links}
        WHERE t.id IN (SELECT value FROM json_each(@pageIds)) ORDER BY t.id"
    ))?;
    Ok((policy.present_all(Kind::Task, rows)?, total))
}

impl Read<'_> {
    fn task_search(&mut self, asked: &str) -> Result<String> {
        use crate::{
            access::present::{Search, search_nothing},
            sql::search::terms::{Terms, selected},
        };
        let text = self.policy.search_terms(asked);
        if search_nothing(asked, &text) {
            return Ok("t.id IN (SELECT NULL WHERE 0)".into());
        }
        let types = selected(&self.policy.search_types(Search::Task, true));
        let sq = Terms::parse(&text).typos(self.db, &types)?;
        let hits = sq.hits(self.db, &types)?;
        let mut matched = !hits.ids("task").is_empty();
        self.bind("taskHits", hits.get("task"));
        let words = json!(sq.words).to_string();
        // Нахождение по атрибуту связанной карточки не даёт совпадения задачи.
        // Проверяем варианты на имени и оставляем проверку доступа в JOIN страницы.
        for (kind, record, key) in [
            (Search::Deal, Record::Deal, "dealHits"),
            (Search::Contact, Record::Contact, "contactHits"),
            (Search::Company, Record::Company, "companyHits"),
        ] {
            let own = self.policy.search_types(kind, false);
            let column = if record == Record::Deal {
                "x.name".into()
            } else {
                self.policy.masked_name_sql("x.name")
            };
            let found:String=self.db.query_row(&format!("SELECT json_group_array(x.id) FROM {} x WHERE x.id IN (SELECT value FROM json_each(?1)) AND words_match({column},?2)", record.table()),[&hits.get(own.last().unwrap()),&words],|r|r.get(0))?;
            matched |= found != "[]";
            self.bind(key, found)
        }
        let owners: String = self.db.query_row(
            "SELECT json_group_array(id) FROM users WHERE contains_search(name,?)",
            [text],
            |r| r.get(0),
        )?;
        // Если все ветки пусты, ни одна видимая связь не добавит задачу.
        // Иначе SQLite проверяет шесть пустых множеств для каждой строки.
        if !matched && owners == "[]" {
            return Ok("t.id IN (SELECT NULL WHERE 0)".into());
        }
        self.bind("ownerHits", owners);
        Ok("(t.id IN (SELECT value FROM json_each(@taskHits))
 OR dv.id IN (SELECT value FROM json_each(@dealHits))
 OR c.id IN (SELECT value FROM json_each(@contactHits))
 OR dc.id IN (SELECT value FROM json_each(@contactHits))
 OR COALESCE(co.id,dco.id,cco.id) IN (SELECT value FROM json_each(@companyHits))
 OR t.owner_id IN (SELECT value FROM json_each(@ownerHits)))"
            .into())
    }
}
