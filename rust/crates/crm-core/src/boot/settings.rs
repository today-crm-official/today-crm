use super::*;
use std::collections::HashSet;

impl Context<'_> {
    pub(super) fn setting(&self, key: &str) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT value FROM app_settings WHERE key=?", [key], |r| {
                r.get(0)
            })
            .optional()?
            .unwrap_or_default())
    }

    pub(super) fn settings(&self) -> Result<JsonResponse> {
        let name = self.setting("name")?;
        let (lang, default) = match self.setting("lang")?.as_str() {
            "en" => ("en", "USD"),
            "sr" => ("sr", "RSD"),
            _ => ("ru", "RUB"),
        };
        let currency = self.setting("currency")?;
        let guests = std::env::var("TODAY_CRM_GUESTS")
            .or_else(|_| std::env::var("OPENCRM_GUESTS"))
            .as_deref()
            == Ok("1");
        Ok(ok(json!({
            "name": if name.is_empty(){"today CRM"}else{&name},
            "lang":lang,
            "currency":if matches!(currency.as_str(),"RUB"|"EUR"|"RSD"|"USD"){&currency}else{default},
            "guests":guests,
            "public_url":self.setting("public_url")?
        })))
    }

    pub(super) fn skin(&self) -> Result<JsonResponse> {
        let skin: Option<String> = self
            .db
            .query_row(
                "SELECT skin_json FROM user_skins WHERE user_id=?",
                [self.p.me()],
                |r| r.get(0),
            )
            .optional()?;
        let value: Value = crate::json::stored(skin.as_deref().unwrap_or("null"))?;
        Ok(ok(json!({"skin":value})))
    }

    pub(super) fn filters(&self) -> Result<JsonResponse> {
        let mut stmt = self.db.prepare_cached(
            "SELECT id,name,created_at,filter_json FROM deal_saved_filters
            WHERE user_id=? ORDER BY name COLLATE NOCASE,id",
        )?;
        let rows = stmt
            .query_map([self.p.me()], |row| {
                let filter: Value = crate::json::stored(&row.get::<_, String>(3)?)?;
                Ok(json!({
                    "id": row.get::<_, i64>(0)?, "name": row.get::<_, String>(1)?,
                    "created_at": row.get::<_, String>(2)?, "filter": filter
                }))
            })?
            .collect::<Result<Vec<_>>>()?;
        Ok(ok(rows))
    }

    pub(super) fn loss_reasons(&self) -> Result<JsonResponse> {
        let mut rows = self.rows(
            "SELECT id,name,position,hidden FROM loss_reasons ORDER BY position,id",
            &[],
        )?;
        if self.p.can(SETTINGS_PIPELINES) {
            // Как в Node, NOCASE группирует до приведения кириллицы к нижнему регистру.
            // Обязательная связь с этапом позволяет читать живые сделки по idx_deals_stage_live.
            // Нужны все этапы, включая воронки в архиве.
            let counts = self
                .db
                .prepare_cached(
                    "SELECT loss_reason,COUNT(*) FROM deals
                     WHERE stage_id IN (SELECT id FROM stages) AND deleted_at IS NULL
                       AND loss_reason<>'' GROUP BY loss_reason COLLATE NOCASE",
                )?
                .query_map([], |r| {
                    Ok((r.get::<_, String>(0)?.to_lowercase(), r.get::<_, i64>(1)?))
                })?
                .collect::<Result<HashMap<_, _>>>()?;
            for row in &mut rows {
                let key = row["name"].as_str().unwrap_or_default().to_lowercase();
                row["deals"] = counts.get(&key).copied().unwrap_or_default().into();
            }
        }
        Ok(ok(rows))
    }

    pub(super) fn used_colors(&self) -> Result<JsonResponse> {
        let mut list = if self.p.role().guest() {
            let scope = self.p.list_sql(Record::Pipeline, "p");
            let mut stmt=self.db.prepare_cached(&format!("SELECT DISTINCT lower(s.color) FROM stages s JOIN pipelines p ON p.id=s.pipeline_id WHERE {scope}"))?;
            self.p.bind(&mut stmt)?;
            let mut list = stmt
                .raw_query()
                .mapped(|r| r.get::<_, String>(0))
                .collect::<Result<Vec<_>>>()?;
            list.extend(self.visible_colors()?.into_iter().map(|(_, color)| color));
            list.sort();
            list.dedup();
            list
        } else {
            // Палитра сотрудника содержит все цвета, даже если его сделки ограничены воронками.
            self.db.prepare_cached("SELECT DISTINCT lower(color) FROM stages UNION SELECT DISTINCT color FROM tag_colors")?
                .query_map([],|r|r.get::<_,String>(0))?.collect::<Result<Vec<_>>>()?
        };
        list.retain(|s| {
            s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|c| c.is_ascii_hexdigit())
        });
        Ok(ok(list))
    }

    fn visible_colors(&self) -> Result<Vec<(String, String)>> {
        let mut pairs = colors(self.db)?;
        if !self.p.sees_all_deals() && !pairs.is_empty() {
            // Для цветов достаточно проверить наличие тега. Не собираем все строки и счётчики.
            let mut missing: HashSet<_> = pairs.iter().map(|(key, _)| key.clone()).collect();
            let mut stmt = self.db.prepare_cached(&self.p.visible_tags_sql())?;
            self.p.bind(&mut stmt)?;
            let mut rows = stmt.raw_query();
            while let Some(row) = rows.next()? {
                for tag in row
                    .get_ref(0)?
                    .as_str()
                    .map_err(|_| rusqlite::Error::InvalidQuery)?
                    .split(',')
                {
                    missing.remove(tag.trim_matches(crate::space).to_lowercase().as_str());
                }
                if missing.is_empty() {
                    break;
                }
            }
            pairs.retain(|(k, _)| !missing.contains(k));
        }
        Ok(pairs)
    }

    pub(super) fn tag_colors(&self) -> Result<JsonResponse> {
        let mut pairs = self.visible_colors()?;
        // В объекте JavaScript целочисленные ключи идут первыми. У остальных порядок SELECT.
        pairs.sort_by_key(|(k, _)| {
            k.parse::<u32>()
                .ok()
                .filter(|n| n.to_string() == *k)
                .unwrap_or(u32::MAX)
        });
        Ok(ok(Value::Object(
            pairs.into_iter().map(|(k, v)| (k, v.into())).collect(),
        )))
    }
}

pub(crate) fn colors(db: &Connection) -> Result<Vec<(String, String)>> {
    db.prepare_cached("SELECT tag_key,color FROM tag_colors")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}
