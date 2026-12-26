use super::*;
use rusqlite::{params_from_iter, types::Value as Sql};
use values::{int, value};

const LABELS: &[(&str, &str)] = &[
    ("name", "Название"),
    ("owner_id", "Ответственный"),
    ("company_id", "Компания"),
    ("position", "Должность"),
    ("website", "Сайт"),
    ("address", "Адрес"),
    ("phone", "Телефон"),
    ("work_phone", "Рабочий телефон"),
    ("email", "Email"),
    ("email2", "Почта 2"),
    ("email3", "Почта 3"),
    ("tags", "Теги"),
    ("notes", "Примечание"),
];
impl Entity {
    pub(super) fn fields(self) -> &'static [&'static str] {
        match self {
            Contact => &[
                "name",
                "company_id",
                "owner_id",
                "phone",
                "work_phone",
                "email",
                "email2",
                "email3",
                "position",
                "notes",
                "tags",
            ],
            Company => &[
                "name", "owner_id", "website", "address", "phone", "email", "email2", "email3",
                "notes", "tags",
            ],
        }
    }
}
pub(super) fn limit(field: &str) -> usize {
    match field {
        "phone" | "work_phone" => 80,
        "email" | "email2" => 254,
        "email3" | "address" => 500,
        "notes" => 5000,
        "tags" => 1000,
        _ => 255,
    }
}
pub(super) fn shown(s: &str) -> String {
    static BREAK: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"[\r\n\t]+").unwrap());
    if s.is_empty() {
        "—".into()
    } else {
        truncate(&BREAK.replace_all(s, " "), 160)
    }
}
fn args(fields: &[&str], v: &Value) -> Vec<Sql> {
    fields
        .iter()
        .map(|&field| match field {
            "company_id" | "owner_id" => v[field].as_i64().into(),
            _ => Sql::Text(text(&v[field]).to_owned()),
        })
        .collect()
}
impl Write<'_> {
    pub(super) fn update(&self, k: Entity, id: i64, fields: &[&str], v: &Value) -> Result<()> {
        let mut bind = args(fields, v);
        bind.push(id.into());
        let set = fields
            .iter()
            .map(|f| format!("{f}=?"))
            .collect::<Vec<_>>()
            .join(",");
        self.db.execute(
            &format!("UPDATE {} SET {set} WHERE id=?", k.table()),
            params_from_iter(bind),
        )?;
        Ok(())
    }

    pub(super) fn display(&self, f: &str, v: &Value) -> Result<String> {
        let table = match f {
            "contact_id" => "contacts",
            "company_id" => "companies",
            "owner_id" => "users",
            _ => return Ok(shown(text(v))),
        };
        let id = num(v);
        let name: Option<String> = self
            .db
            .query_row(&format!("SELECT name FROM {table} WHERE id=?"), [id], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(name) = name.filter(|s| !s.is_empty()) else {
            return Ok("—".into());
        };
        if (f == "company_id" && !self.p.visible(Record::Company, id, Trash::Include)?)
            || (f == "contact_id" && !self.p.visible(Record::Contact, id, Trash::Include)?)
        {
            return Ok("скрытая запись".into());
        }
        Ok(name)
    }

    pub(super) fn log(&self, k: Entity, id: i64, old: &Value, saved: &Value) -> Result<()> {
        for &(f, common) in LABELS {
            if saved.get(f).is_none() || values::js(&old[f]) == values::js(&saved[f]) {
                continue;
            }
            let label = if k == Contact && f == "phone" {
                "Мобильный телефон"
            } else {
                common
            };
            self.event(
                k,
                id,
                &format!(
                    "Поле «{label}»: {} → {}",
                    self.display(f, &old[f])?,
                    self.display(f, &saved[f])?
                ),
            )?;
        }
        Ok(())
    }

    pub(super) fn force(&self, k: Entity, id: i64) -> Result<()> {
        self.db.execute(
            &format!("UPDATE {} SET duplicate_ok=1 WHERE id=?", k.table()),
            [id],
        )?;
        Ok(())
    }

    pub(super) fn can_force(&self, creating: bool) -> bool {
        self.body["force_duplicate"] == true
            && (!creating || self.body["link_duplicate"] != true)
            && self.p.may_force_duplicate()
    }

    pub(super) fn existing_company(&self, name: &str) -> Result<Option<Value>> {
        let key = crate::sql::duplicates::company(name);
        let lower = name.to_lowercase();
        // По одному лишь названию дубль разрешён. Ключ сужает поиск, затем
        // проверяем точное совпадение, включая форму собственности и ё.
        if key.is_empty() {
            // Для одного символа или одного «ООО» ключа в entity_keys нет.
            let sql = "SELECT id,name FROM companies WHERE deleted_at IS NULL
                     AND ru_lower(name)=? ORDER BY id LIMIT 1";
            return self.db.query_row(sql, [lower], object).optional();
        }
        let sql = "SELECT c.id,c.name FROM entity_keys k JOIN companies c ON c.id=k.entity_id
                 WHERE k.kind='company' AND k.key=? AND c.deleted_at IS NULL
                 AND ru_lower(c.name)=? ORDER BY c.id LIMIT 1";
        self.db
            .query_row(sql, (format!("name:{key}"), lower), object)
            .optional()
    }

    pub(super) fn save(&self, k: Entity, id: Option<i64>) -> Result<JsonResponse> {
        let mut b = self.body.clone();
        let old = if let Some(n) = id {
            if self.p.decide(k.record(), n, Action::Edit)? != Decision::Allowed {
                return Ok(error(
                    404,
                    if k == Contact {
                        "Контакт не найден"
                    } else {
                        "Компания не найдена"
                    },
                ));
            }
            let old = self.row(k, n)?;
            b = self.p.drop_hidden(b, &old);
            if b.is_null() {
                return Ok(error(
                    409,
                    "В тексте есть скрытые контактные данные — правка недоступна",
                ));
            }
            if let Some(notes) = b["notes"].as_str() {
                match self.p.keep_hidden_text(text(&old["notes"]), notes) {
                    Ok(kept) => b["notes"] = kept.to_owned().into(),
                    Err(e) => return Ok(error(409, e)),
                }
            }
            old
        } else {
            if b.is_null() {
                return Ok(error(500, "Ошибка сервера"));
            }
            Value::Null
        };
        let get = |key: &str| b.get(key).unwrap_or(&old[key]);
        let mut saved = json!({});
        let invalid = if k == Contact {
            "Проверьте контакт"
        } else {
            "Проверьте компанию"
        };
        if k == Company {
            let name = text(get("name")).trim_matches(space);
            if name.is_empty() || name.encode_utf16().count() > 255 {
                return Ok(error(
                    400,
                    if id.is_some() {
                        invalid
                    } else {
                        "Укажите компанию"
                    },
                ));
            }
            if id.is_none()
                && b["reuse"] == true
                && let Some(same) = self.existing_company(name)?
                && self
                    .p
                    .visible(Record::Company, num(&same["id"]), Trash::Live)?
            {
                return Ok(ok(
                    json!({"id":same["id"],"name":same["name"],"existing":true}),
                ));
            }
            saved["name"] = name.into();
        } else {
            let company = int(get("company_id"));
            let keep = if let Some(old_id) = old["company_id"].as_i64()
                && int(&b["company_id"]).is_none()
                && !self.p.visible(Record::Company, old_id, Trash::Live)?
            {
                Some(old_id)
            } else {
                None
            };
            if keep.is_none() && !self.p.linked_entities_allowed(None, company)? {
                return Ok(error(400, invalid));
            }
            saved["company_id"] = json!(keep.or(company));
            let (name, first, last) = if id.is_some()
                && ["name", "first_name", "last_name"]
                    .iter()
                    .all(|key| b.get(key).is_none())
            {
                (
                    text(&old["name"]).into(),
                    text(&old["first_name"]).into(),
                    text(&old["last_name"]).into(),
                )
            } else {
                values::person(&b, &old)
            };
            if name.is_empty() && id.is_some() {
                return Ok(error(400, invalid));
            }
            saved["name"] = name.into();
            saved["first_name"] = first.into();
            saved["last_name"] = last.into();
        }
        let raw = get("owner_id");
        let keep = old["owner_id"].as_i64();
        let owner = if id.is_none() && raw.is_null() {
            Some(self.p.me())
        } else {
            int(raw)
        };
        if (!raw.is_null() && owner.is_none())
            || if let Some(n) = owner {
                !self.p.entity_owner_exists(n, keep)?
            } else {
                false
            }
        {
            return Ok(error(
                400,
                if k == Company && id.is_none() {
                    "Ответственный не найден"
                } else {
                    invalid
                },
            ));
        }
        if !self.p.may_place_entity_owner(owner, id.map(|_| keep))? {
            return Ok(error(403, "Можно назначать только себе"));
        }
        saved["owner_id"] = json!(owner);
        let mut bad_email = false;
        for &f in k.fields() {
            if saved.get(f).is_some() {
                continue;
            }
            let raw = get(f);
            saved[f] = match (k, f) {
                (Contact, "phone" | "work_phone" | "email" | "email2" | "email3")
                    if id.is_some() && b.get(f).is_none() =>
                {
                    raw.clone()
                }
                (Contact, "phone" | "work_phone") => values::phone(raw).into(),
                (Contact, "email" | "email2" | "email3") => {
                    match values::mail(raw, f == "email3") {
                        Some(s) => s.into(),
                        None => {
                            bad_email = true;
                            value(raw, limit(f)).into()
                        }
                    }
                }
                _ => value(raw, limit(f)).into(),
            };
        }
        if k == Contact && saved["name"] == "" {
            let company = if let Some(n) = saved["company_id"].as_i64() {
                self.db
                    .query_row("SELECT name FROM companies WHERE id=?", [n], |r| {
                        r.get::<_, String>(0)
                    })?
            } else {
                String::new()
            };
            let Some(name) = [
                text(&saved["phone"]),
                text(&saved["work_phone"]),
                text(&saved["email"]),
                &company,
                text(&saved["position"]),
            ]
            .into_iter()
            .map(|s| s.trim_matches(space))
            .find(|s| !s.is_empty()) else {
                return Ok(error(400, "Заполните хотя бы одно поле контакта"));
            };
            let name = truncate(name, 255);
            saved["name"] = json!(name);
            saved["first_name"] = name.into();
        }
        if bad_email {
            return Ok(error(400, "Проверьте почту"));
        }
        self.persist(k, id, &old, &saved)
    }

    fn persist(
        &self,
        k: Entity,
        id: Option<i64>,
        old: &Value,
        saved: &Value,
    ) -> Result<JsonResponse> {
        let was: HashSet<_> = self.hits(k, old, &[], id)?.into_iter().collect();
        let hit = self
            .hits(k, saved, &[], id)?
            .into_iter()
            .find(|h| !was.contains(h));
        if let Some(h) = &hit
            && !self.can_force(id.is_none())
        {
            return self.conflict(k, h);
        }
        let forced = hit.map(|(n, _)| {
            format!(
                "{} дублем #{n} по решению администратора",
                if k == Contact {
                    "Контакт оставлен"
                } else {
                    "Компания оставлена"
                }
            )
        });
        let mut fields = k.fields().to_vec();
        if k == Contact {
            fields.extend(["first_name", "last_name"])
        }
        if let Some(n) = id {
            self.actor.allowing(forced.is_some(), || {
                if let Some(msg) = &forced {
                    self.force(k, n)?;
                    self.event(k, n, msg)?;
                }
                self.update(k, n, &fields, saved)?;
                self.log(k, n, old, saved)
            })?;
            return Ok(done());
        }
        let mut bind = args(&fields, saved);
        bind.push(i64::from(forced.is_some()).into());
        self.db.execute(
            &format!(
                "INSERT INTO {}({},duplicate_ok) VALUES({}?)",
                k.table(),
                fields.join(","),
                "?,".repeat(fields.len())
            ),
            params_from_iter(bind),
        )?;
        let id = self.db.last_insert_rowid();
        self.event(
            k,
            id,
            if k == Contact {
                "Контакт создан"
            } else {
                "Компания создана"
            },
        )?;
        if let Some(msg) = forced {
            self.event(k, id, &msg)?;
        }
        let mut out = json!({"id":id});
        if k == Company {
            out["name"] = saved["name"].clone()
        }
        Ok(JsonResponse::new(201, stringify(out)))
    }
}
