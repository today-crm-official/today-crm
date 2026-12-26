use super::*;
pub(crate) type Hit = (i64, String);
pub(super) fn duplicate(e: &rusqlite::Error) -> bool {
    matches!(e,rusqlite::Error::SqliteFailure(_,Some(msg)) if matches!(msg.as_str(),"DUPLICATE contact"|"DUPLICATE company"|"DUPLICATE inn"))
}
// duplicateErrorText: текст по виду дубля из сообщения триггера.
pub(super) fn answer(e: &rusqlite::Error) -> &'static str {
    match e {
        rusqlite::Error::SqliteFailure(_, Some(msg)) if msg == "DUPLICATE company" => {
            "Такая компания уже есть"
        }
        rusqlite::Error::SqliteFailure(_, Some(msg)) if msg == "DUPLICATE inn" => {
            "Компания с таким ИНН уже есть"
        }
        _ => "Такой контакт уже есть",
    }
}
pub(super) fn message(k: Entity) -> &'static str {
    if k == Contact {
        "Такой контакт уже есть"
    } else {
        "Такая компания уже есть"
    }
}
// findDuplicates: совпадения черновика по телефону, почте, ИНН и сайту. Общая часть
// маршрутов и загрузки таблиц.
pub(crate) fn find(
    db: &Connection,
    kind: &str,
    row: &Value,
    inns: &[String],
    except: Option<i64>,
) -> Result<Vec<Hit>> {
    let emails = ["email", "email2", "email3"]
        .map(|f| text(&row[f]))
        .join(",");
    let office = row["company_id"].as_i64();
    // Повторяем и поведение NULL в исключении общего офиса, и порядок ключей
    // одного кандидата. В ответ попадает только первое новое совпадение.
    db.prepare_cached(
        "WITH keys(key) AS (
    SELECT value FROM json_each(dup_keys(?1,?2,?3,?4,?5))
    UNION ALL SELECT 'inn:'||dup_inn(value) FROM json_each(?6) WHERE dup_inn(value)<>'')
    SELECT k.entity_id,k.key FROM keys j CROSS JOIN entity_keys k ON k.kind=?1 AND k.key=j.key
    WHERE (?7 IS NULL OR k.entity_id<>?7)
      AND NOT (?8 IS NOT NULL AND k.company_id=?8 AND k.person<>dup_person(?9))
    ORDER BY k.entity_id",
    )?
    .query_map(
        params![
            kind,
            text(&row["phone"]),
            text(&row["work_phone"]),
            emails,
            text(&row["website"]),
            stringify(inns),
            except,
            office,
            text(&row["name"])
        ],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?
    .collect()
}

impl Write<'_> {
    pub(super) fn inns(&self, k: Entity, id: i64) -> Result<Vec<String>> {
        let sql =
            "SELECT v.value FROM custom_field_values v JOIN custom_fields f ON f.id=v.field_id
                 WHERE f.entity_type=? AND v.entity_id=? AND dup_inn_field(f.name)=1
                 AND dup_inn(v.value)<>''";
        self.db
            .prepare(sql)?
            .query_map((k.kind(), id), |r| r.get(0))?
            .collect()
    }

    pub(super) fn hits(
        &self,
        k: Entity,
        row: &Value,
        inns: &[String],
        except: Option<i64>,
    ) -> Result<Vec<Hit>> {
        find(self.db, k.kind(), row, inns, except)
    }

    pub(super) fn conflict(&self, k: Entity, (id, key): &Hit) -> Result<JsonResponse> {
        let by = key.split(':').next().unwrap();
        let reason = match by {
            "phone" => "тот же телефон",
            "email" => "та же почта",
            "inn" => "тот же ИНН",
            "site" => "тот же сайт",
            _ => "",
        };
        let hidden = self.p.hidden_duplicate_keys().contains(&by);
        let visible = !hidden && self.p.visible(k.record(), *id, Trash::Live)?;
        let sql = format!(
            "SELECT e.id,e.name,u.name owner_name FROM {} e
                         LEFT JOIN users u ON u.id=e.owner_id WHERE e.id=?",
            k.table()
        );
        let row = self.db.query_row(&sql, [id], object)?;
        let owner = text(&row["owner_name"]);
        let name = if visible {
            self.p.present(
                if k == Contact {
                    Kind::Contact
                } else {
                    Kind::Company
                },
                row.clone(),
            )?["name"]
                .clone()
        } else {
            Value::Null
        };
        Ok(JsonResponse::new(
            409,
            stringify(json!({
                "error":format!("{}: {reason}",message(k)),
                "duplicate":{"kind":k.kind(),"id":visible.then_some(id),"by":by,"reason":reason,"visible":visible,"name":name,
                    "owner_name":(!hidden&&!owner.is_empty()).then_some(owner),"force":self.p.may_force_duplicate()}
            })),
        ))
    }
}
