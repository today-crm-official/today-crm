use super::*;

impl Context<'_> {
    pub(super) fn pipelines(&self) -> Result<JsonResponse> {
        let scope = self.p.list_sql(Record::Pipeline, "p");
        Ok(ok(self.rows(
            &format!("SELECT p.* FROM pipelines p WHERE {scope} ORDER BY p.sort_order,p.id"),
            &[],
        )?))
    }

    pub(super) fn groups(&self) -> Result<JsonResponse> {
        let filter = if self.p.role().guest() {
            let scope = self.p.list_sql(Record::Pipeline, "p");
            format!("WHERE EXISTS(SELECT 1 FROM pipelines p WHERE p.group_id=g.id AND {scope})")
        } else {
            String::new()
        };
        Ok(ok(self.rows(
            &format!("SELECT g.* FROM pipeline_groups g {filter} ORDER BY g.sort_order,g.id"),
            &[],
        )?))
    }

    pub(super) fn favorites(&self) -> Result<JsonResponse> {
        // Node не сокращает избранное при изменении назначенных воронок.
        let sql = "SELECT pipeline_id FROM pipeline_favorites
                   WHERE user_id=? ORDER BY sort_order,pipeline_id";
        let ids = self
            .db
            .prepare_cached(sql)?
            .query_map([self.p.me()], |r| r.get::<_, i64>(0))?
            .collect::<Result<Vec<_>>>()?;
        Ok(ok(ids))
    }

    pub(super) fn stages(&self) -> Result<JsonResponse> {
        let scope = self.p.row_sql(Record::Pipeline, "p");
        let from = "SELECT s.* FROM stages s JOIN pipelines p ON p.id=s.pipeline_id";
        let id = self.param("pipeline_id");
        if id == "all" {
            let sql = format!(
                "{from} WHERE p.archived_at IS NULL AND {scope}
                               ORDER BY p.sort_order,p.id,s.sort_order,s.id"
            );
            return Ok(ok(self.rows(&sql, &[])?));
        }
        let pid = positive_id(id);
        Ok(ok(self.rows(
            &format!("{from} WHERE s.pipeline_id=@pid AND {scope} ORDER BY s.sort_order,s.id"),
            &[("@pid", &pid)],
        )?))
    }
}
