use super::*;

impl Read<'_> {
    fn file_filter(&mut self, q: &Query) -> bool {
        let asked = q.text("q", 100);
        let text = self.policy.search_terms(&asked);
        if crate::access::present::search_nothing(&asked, &text) {
            return false;
        }
        let mut pattern = String::from("%");
        for c in text.to_lowercase().chars() {
            if matches!(c, '%' | '_' | '\\') {
                pattern.push('\\')
            }
            pattern.push(c)
        }
        pattern.push('%');
        self.bind("pattern", pattern);
        true
    }
    fn file_name(&self, k: Record) -> String {
        if k == Record::Deal {
            "e.name".to_string()
        } else {
            self.policy.masked_name_sql("e.name")
        }
    }
    pub(super) fn files(&mut self, q: &Query) -> Result<JsonResponse> {
        let page = positive(q.single("page")).unwrap_or(1);
        let size = positive(q.single("page_size"))
            .filter(|n| matches!(n, 25 | 50 | 100))
            .unwrap_or(50);
        if !self.file_filter(q) {
            return Ok(ok(
                json!({"items":[],"total":0,"page":page,"page_size":size,"pages":1}),
            ));
        }
        let kind = q.text("kind", 20);
        if !matches!(kind.as_str(), "" | "all" | "deal" | "contact" | "company") {
            return Ok(error(400, "Неизвестный тип файла"));
        }
        let mut sources = vec![];
        for (name, k) in [
            ("deal", Record::Deal),
            ("contact", Record::Contact),
            ("company", Record::Company),
        ] {
            if !kind.is_empty() && kind != "all" && kind != name {
                continue;
            }
            let scope = self.policy.list_sql(k, "e");
            sources.push(format!("SELECT a.id,a.filename,a.mime_type,a.byte_size,a.created_at,a.entity_type,a.entity_id,u.name author,e.name entity_name
        FROM attachments a INDEXED BY idx_attachments_entity CROSS JOIN {} e ON e.id=a.entity_id AND e.deleted_at IS NULL AND {scope}
        LEFT JOIN users u ON u.id=a.user_id WHERE a.entity_type='{name}' AND (lower(a.filename) LIKE @pattern ESCAPE '\\'
            OR lower({}) LIKE @pattern ESCAPE '\\')",k.table(),self.file_name(k)));
        }
        let from = format!("FROM ({})", sources.join(" UNION ALL "));
        let total = self.count(&from)?;
        self.bind("limit", size);
        self.bind("offset", (page - 1) * size);
        let rows = self.rows(&format!(
            "SELECT * {from} ORDER BY id DESC LIMIT @limit OFFSET @offset"
        ))?;
        let items = self.policy.present_all(Kind::Attachment, rows)?;
        Ok(ok(
            json!({"items":items,"total":total,"page":page,"page_size":size,"pages":((total+size-1)/size).max(1)}),
        ))
    }
    pub(super) fn file_targets(&mut self, q: &Query) -> Result<JsonResponse> {
        let (record, kind) = match q.text("kind", 20).as_str() {
            "deal" => (Record::Deal, Kind::Deal),
            "contact" => (Record::Contact, Kind::Contact),
            "company" => (Record::Company, Kind::Company),
            _ => return Ok(error(400, "Неизвестный тип записи")),
        };
        if !self.file_filter(q) {
            return Ok(ok(json!([])));
        }
        let name = self.file_name(record);
        let rows=self.rows(&format!("SELECT e.id,e.name FROM {} e WHERE e.id>0 AND e.deleted_at IS NULL AND {} AND lower({name}) LIKE @pattern ESCAPE '\\' ORDER BY e.id DESC LIMIT 30",record.table(),self.policy.list_sql(record,"e")))?;
        Ok(ok(self.policy.present_all(kind, rows)?))
    }
}
