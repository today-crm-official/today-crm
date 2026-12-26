//! Заявки «Входящих»: GET /api/v4/leads/unsorted.
use super::*;
use crate::access::present::search_nothing;

const COLUMNS: [&str; 6] = [
    "title",
    "contact_name",
    "company_name",
    "email",
    "phone",
    "website",
];

impl Context<'_> {
    /// Условие над `inbox_leads l` и его параметры.
    pub(super) fn unsorted_query(
        &self,
        r: &Input,
    ) -> Result<std::result::Result<(String, Params), JsonResponse>> {
        let f = &r.args["filter"];
        let clean = |s: &str, max| crate::query::truncate(s.trim_matches(crate::space), max);
        let mut params: Params = vec![];
        let mut filter = self.p.list_sql(Record::Lead, "l");
        match clean(f["state"].text(), 20).as_str() {
            "" | "pending" => filter.push_str(" AND l.status='pending' AND l.suspicious=''"),
            "suspicious" => filter.push_str(" AND l.status='pending' AND l.suspicious<>''"),
            "accepted" => filter.push_str(" AND l.status='accepted'"),
            "rejected" => filter.push_str(" AND l.status='rejected'"),
            "all" => {}
            _ => return Ok(Err(error(400, "Неверный статус"))),
        }
        let mut pipes = f["pipeline_id"].ids();
        pipes.truncate(200);
        for &id in &pipes {
            if !self.p.visible(Record::Pipeline, id, Trash::Live)? {
                return Ok(Err(error(400, "Укажите воронку")));
            }
        }
        if !pipes.is_empty() {
            filter.push_str(" AND l.pipeline_id IN (SELECT value FROM json_each(@pids))");
            params.push(("@pids".into(), json!(pipes).to_string().into()));
        }
        let asked = clean(r.search(), 200);
        let terms = self.p.search_terms(&asked);
        if search_nothing(&asked, &terms) {
            filter.push_str(" AND 0");
        } else if !terms.is_empty() {
            let columns = self.p.search_columns(true, &COLUMNS);
            let checks = columns
                .iter()
                .map(|name| format!("contains_search(l.{name},@wanted)"))
                .collect::<Vec<_>>();
            filter.push_str(&format!(" AND ({})", checks.join(" OR ")));
            params.push(("@wanted".into(), terms.to_lowercase().into()));
        }
        for (key, name) in [("created_at", "created"), ("resolved_at", "resolved")] {
            for (value, (op, edge)) in f[key]
                .range()
                .split('~')
                .zip([(">=", "From"), ("<=", "To")])
            {
                if !value.is_empty() {
                    let param = format!("@{name}{edge}");
                    filter.push_str(&format!(" AND julianday(l.{key}){op}julianday({param})"));
                    params.push((param, value.to_owned().into()));
                }
            }
        }
        if !f["source"].text().is_empty() {
            filter.push_str(" AND l.source=@source");
            params.push(("@source".into(), clean(f["source"].text(), 200).into()));
        }
        Ok(Ok((filter, params)))
    }

    pub(super) fn unsorted(&self, r: &Input) -> Result<JsonResponse> {
        let Some(page) = Page::parse(r) else {
            return Ok(error(400, "Проверьте пагинацию"));
        };
        let (filter, params) = match self.unsorted_query(r)? {
            Ok(query) => query,
            Err(refusal) => return Ok(refusal),
        };
        let dir = if r.args["order"]["created_at"].text() == "asc" {
            "ASC"
        } else {
            "DESC"
        };
        let mut rows = self.select(
            &format!("SELECT l.* FROM inbox_leads l WHERE {filter} ORDER BY l.id {dir} LIMIT @count OFFSET @offset"),
            &params,
            &[("@count", &(page.limit + 1)), ("@offset", &page.offset)],
        )?;
        let more = rows.len() > page.limit as usize;
        rows.truncate(page.limit as usize);
        let rows = self.p.present_all(Kind::Lead, rows)?;
        if rows.is_empty() {
            return Ok(empty());
        }
        let total = self.select(
            &format!("SELECT COUNT(*) n FROM inbox_leads l WHERE {filter}"),
            &params,
            &[],
        )?;
        let shown = self.shown(Record::Deal, rows.iter().map(|l| num(&l["deal_id"])))?;
        let or_null = |v: &Value| {
            if text(v).is_empty() {
                Value::Null
            } else {
                v.clone()
            }
        };
        let items = rows
            .iter()
            .map(|l| {
                let deal = num(&l["deal_id"]);
                let leads = if shown.has(deal) {
                    json!([{"id":deal}])
                } else {
                    json!([])
                };
                json!({
                    "uid":num(&l["id"]).to_string(),"id":l["id"],"source_uid":null,"source_name":or_null(&l["source"]),
                    "category":"forms","pipeline_id":l["pipeline_id"],"status":l["status"],
                    "suspicious":or_null(&l["suspicious"]),"repeats":num(&l["repeats"]),
                    "created_at":unix(self.db,&l["created_at"]),"created_by":num(&l["created_by"]),
                    "resolved_at":unix(self.db,&l["resolved_at"]),"resolved_by":num(&l["resolved_by"]),
                    "metadata":{"title":l["title"],"contact_name":l["contact_name"],"company_name":l["company_name"],
                        "phone":l["phone"],"email":l["email"],"website":l["website"],"message":l["message"]},
                    "account_id":1,"_embedded":{"leads":leads,"contacts":[],"companies":[]}
                })
            })
            .collect();
        Ok(page.page("unsorted", items, Some(num(&total[0]["n"])), more))
    }
}
