//! Журнал изменений сделок, контактов и компаний: GET /api/v4/today/history.
//! Считает процесс тяжёлых запросов.
use super::*;

// Повторы убираем, от длинного списка берём тысячу: так же поступает historyQuery.
fn unique(list: Vec<i64>) -> Vec<i64> {
    let unique = list.into_iter().collect::<indexmap::IndexSet<_>>();
    unique.into_iter().take(1000).collect()
}

impl Context<'_> {
    pub(super) fn history(&self, r: &Input) -> Result<JsonResponse> {
        let Some(page) = Page::parse(r) else {
            return Ok(error(400, "Проверьте пагинацию"));
        };
        let f = &r.args["filter"];
        let only = match &*f["entity_type"].string() {
            _ if f["entity_type"].is_none() => None,
            "leads" => Some("deal"),
            "contacts" => Some("contact"),
            "companies" => Some("company"),
            _ => {
                return Ok(error(
                    400,
                    "filter[entity_type]: leads, contacts или companies",
                ));
            }
        };
        let ids = unique(f["entity_id"].ids());
        if !ids.is_empty() && only.is_none() {
            return Ok(error(400, "Укажите тип записи"));
        }
        let pipes = unique(f["pipeline_id"].ids());
        let users = f["created_by"]
            .strings()
            .iter()
            .filter(|s| crate::query::digits(s))
            .filter_map(|s| s.parse().ok())
            .collect();
        let users = unique(users);
        let mut params: Params = vec![];
        for (name, list) in [("@ids", &ids), ("@pipes", &pipes), ("@users", &users)] {
            if !list.is_empty() {
                params.push((name.into(), json!(list).to_string().into()));
            }
        }
        let within = |column: &str, list: &[i64], name: &str| {
            if list.is_empty() {
                String::new()
            } else {
                format!(" AND {column} IN (SELECT value FROM json_each({name}))")
            }
        };
        let wants = |name: &str| only.is_none_or(|kind| kind == name);
        let mut parts = vec![];
        if wants("deal") {
            parts.push(format!(
                "SELECT 'deal' entity_type,a.id,a.deal_id entity_id,a.user_id,a.event,a.created_at,d.name entity_name,s.pipeline_id
                FROM activity a JOIN deals d ON d.id=a.deal_id JOIN stages s ON s.id=d.stage_id
                WHERE d.deleted_at IS NULL AND {}{}{}",
                self.p.row_sql(Record::Deal, "d"),
                within("a.deal_id", &ids, "@ids"),
                within("s.pipeline_id", &pipes, "@pipes"),
            ));
        }
        // Воронка есть только у сделки: с фильтром воронки журнал контактов и компаний пуст.
        for (kind, name) in [(Record::Contact, "contact"), (Record::Company, "company")] {
            if pipes.is_empty() && wants(name) {
                parts.push(format!(
                    "SELECT '{name}' entity_type,ea.id,ea.entity_id,ea.user_id,ea.event,ea.created_at,x.name entity_name,NULL pipeline_id
                    FROM entity_activity ea JOIN {} x ON x.id=ea.entity_id AND x.deleted_at IS NULL
                    WHERE ea.entity_type='{name}' AND {}{}",
                    kind.table(),
                    self.p.row_sql(kind, "x"),
                    within("ea.entity_id", &ids, "@ids"),
                ));
            }
        }
        if parts.is_empty() {
            return Ok(empty());
        }
        let mut filter = String::from("1");
        for (value, (op, name)) in f["created_at"]
            .range()
            .split('~')
            .zip([(">=", "@from"), ("<=", "@to")])
        {
            if !value.is_empty() {
                filter.push_str(&format!(
                    " AND julianday(h.created_at){op}julianday({name})"
                ));
                params.push((name.into(), value.to_owned().into()));
            }
        }
        filter.push_str(&within("COALESCE(h.user_id,0)", &users, "@users"));
        let wanted = crate::query::truncate(r.search().trim_matches(crate::space), 200);
        let wanted = wanted.trim_matches(crate::space);
        if !wanted.is_empty() {
            filter.push_str(" AND contains_search(h.event,@wanted)");
            params.push(("@wanted".into(), wanted.to_owned().into()));
        }
        let from = format!("FROM ({}) h WHERE {filter}", parts.join(" UNION ALL "));
        let mut rows = self.select(
            &format!("SELECT h.* {from} ORDER BY h.created_at DESC,h.entity_type,h.id DESC LIMIT @count OFFSET @offset"),
            &params,
            &[("@count", &(page.limit + 1)), ("@offset", &page.offset)],
        )?;
        let more = rows.len() > page.limit as usize;
        rows.truncate(page.limit as usize);
        let rows = self.p.present_all(Kind::Journal, rows)?;
        if rows.is_empty() {
            return Ok(empty());
        }
        // На короткой первой странице число строк уже известно, второй проход не нужен.
        let total = if !more && page.offset == 0 {
            rows.len() as i64
        } else {
            num(&self.select(&format!("SELECT COUNT(*) n {from}"), &params, &[])?[0]["n"])
        };
        let items = rows
            .iter()
            .map(|h| {
                let kind = match text(&h["entity_type"]) {
                    "deal" => "lead",
                    kind => kind,
                };
                json!({
                    "id":format!("{kind}:{}",num(&h["id"])),"entity_type":kind,"entity_id":h["entity_id"],
                    "entity_name":h["entity_name"],"pipeline_id":h["pipeline_id"],"created_by":num(&h["user_id"]),
                    "created_at":unix(self.db,&h["created_at"]),"text":h["event"]
                })
            })
            .collect();
        Ok(page.page("history", items, Some(total), more))
    }
}
