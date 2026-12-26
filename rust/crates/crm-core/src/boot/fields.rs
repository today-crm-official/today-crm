use super::*;
use std::collections::HashSet;

const DEAL: &[&str] = &[
    "name",
    "contact",
    "company",
    "stage",
    "loss_reason",
    "price",
    "owner",
    "source",
    "tags",
    "created",
    "updated",
    "pipeline",
];
const ENTITY: &[&str] = &[
    "name", "company", "position", "owner", "phone", "email", "website", "tags", "created",
];
const CARD: &[&str] = &[
    "client",
    "updated",
    "owner",
    "price",
    "source",
    "tags",
    "task",
    "last_communication",
];

fn custom_keys(db: &Connection, kind: &str) -> Result<HashSet<String>> {
    db.prepare_cached(
        "SELECT id FROM custom_fields WHERE entity_type=?1 OR
            (?1='all' AND entity_type IN ('company','contact'))",
    )?
    .query_map([kind], |r| Ok(format!("field:{}", r.get::<_, i64>(0)?)))?
    .collect()
}

pub(crate) fn valid_keys(db: &Connection, keys: &Value, card: bool) -> Result<bool> {
    let Some(keys) = keys.as_array() else {
        return Ok(false);
    };
    let standard = if card {
        CARD
    } else {
        &[
            "price",
            "source",
            "tags",
            "description",
            "owner",
            "company",
            "position",
            "contact",
        ]
    };
    if !(if card { 1..=7 } else { 0..=300 }).contains(&keys.len()) {
        return Ok(false);
    }
    let custom = custom_keys(db, "deal")?;
    let mut seen = HashSet::new();
    Ok(keys.iter().all(|key| {
        key.as_str()
            .is_some_and(|s| seen.insert(s) && (standard.contains(&s) || custom.contains(s)))
    }))
}

pub(crate) struct Columns {
    custom: HashSet<String>,
    standard: &'static [&'static str],
}

impl Columns {
    pub(crate) fn load(db: &Connection, kind: &str) -> Result<Self> {
        Ok(Self {
            custom: custom_keys(db, kind)?,
            standard: if kind == "deal" { DEAL } else { ENTITY },
        })
    }
    pub(crate) fn valid(&self, key: &str) -> bool {
        self.standard.contains(&key) || self.custom.contains(key)
    }
    pub(crate) fn widths(&self, input: &Value) -> Value {
        let mut result = json!({});
        if let Some(map) = input.as_object() {
            for (key, value) in map.iter().take(100) {
                if self.valid(key)
                    && let Some(width) = value.as_f64()
                {
                    result[key] = ((width.clamp(70., 900.).round()) as i64).into();
                }
            }
        }
        result
    }
}

impl Context<'_> {
    pub(super) fn fields(&self) -> Result<JsonResponse> {
        let kind = self.param("entity_type").trim_matches(crate::space);
        let mut rows = match kind {
            "" => self.rows(
                "SELECT * FROM custom_fields ORDER BY entity_type,sort_order,id",
                &[],
            )?,
            "deal" | "contact" | "company" => self.rows(
                "SELECT * FROM custom_fields WHERE entity_type=@kind ORDER BY sort_order,id",
                &[("@kind", &kind)],
            )?,
            _ => return Ok(fail(400, "Неизвестный тип записи")),
        };
        rows.retain(|row| {
            row["id"]
                .as_i64()
                .is_some_and(|id| self.p.show_field(row["entity_type"] == "deal", id))
        });
        Ok(ok(rows))
    }

    pub(super) fn field_order(&self, shown: bool) -> Result<JsonResponse> {
        let key = if shown {
            "deal_fields_shown"
        } else {
            "deal_field_order"
        };
        let keys = serde_json::from_str::<Vec<Value>>(&self.setting(key)?).ok();
        if shown {
            return Ok(ok(json!(keys)));
        }
        Ok(ok(keys
            .unwrap_or_default()
            .into_iter()
            .filter(Value::is_string)
            .collect::<Vec<_>>()))
    }

    pub(super) fn layout(&self, id: i64) -> Result<JsonResponse> {
        if !self
            .p
            .visible(Record::Pipeline, id, crate::access::Trash::Live)?
        {
            return Ok(fail(404, "Воронка не найдена"));
        }
        let saved = self
            .db
            .query_row(
                "SELECT fields_json,show_avatar FROM deal_card_layouts WHERE pipeline_id=?",
                [id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
            )
            .optional()?;
        let mut fields = json!(["client", "updated", "tags", "task"]);
        let mut avatar = false;
        if let Some((raw, show)) = saved {
            avatar = show;
            if let Ok(keys) = serde_json::from_str::<Value>(&raw)
                && valid_keys(self.db, &keys, true)?
            {
                fields = keys;
            }
        }
        Ok(ok(
            json!({"pipeline_id":id,"fields":fields,"show_avatar":avatar}),
        ))
    }

    pub(super) fn columns(&self, deal: bool) -> Result<JsonResponse> {
        let kind = if deal {
            "deal"
        } else {
            self.param("kind").trim_matches(crate::space)
        };
        let defaults = match (deal, kind) {
            (true, _) => json!(["name", "contact", "company", "stage", "price"]),
            (false, "contact" | "all") => json!(["name", "company", "owner", "phone", "email"]),
            (false, "company") => json!(["name", "owner", "phone", "email"]),
            _ => return Ok(fail(400, "Проверьте тип списка")),
        };
        let saved: Option<(String, String)> = if deal {
            self.db
                .query_row(
                    "SELECT columns_json,widths_json FROM deal_list_columns WHERE user_id=?",
                    [self.p.me()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
        } else {
            self.db
                .query_row(
                    "SELECT columns_json FROM entity_list_columns WHERE user_id=? AND kind=?",
                    rusqlite::params![self.p.me(), kind],
                    |r| Ok((r.get(0)?, String::new())),
                )
                .optional()?
        };
        let mut result = json!({"columns":defaults});
        if deal {
            result["widths"] = json!({});
        }
        if let Some((raw, widths)) = saved {
            // После удаления своего поля сохранённая раскладка может устареть.
            let allowed = Columns::load(self.db, kind)?;
            if let Ok(mut columns) = serde_json::from_str::<Vec<Value>>(&raw) {
                columns.retain(|v| v.as_str().is_some_and(|k| allowed.valid(k)));
                if columns.iter().any(|v| v == "name") {
                    result["columns"] = columns.into();
                }
            }
            if deal && let Ok(saved) = serde_json::from_str(&widths) {
                result["widths"] = allowed.widths(&saved);
            }
        }
        Ok(ok(result))
    }
}
