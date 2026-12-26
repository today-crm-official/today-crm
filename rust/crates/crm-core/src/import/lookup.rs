//! Поиск записей для загрузки. Карты строятся один раз
//! на план пачками, а не запросом на строку. Находится только видимое сотруднику:
//! совпадение с чужой записью — «не найдено». Исключение — сделки по внешнему номеру:
//! невидимая сделка с тем же номером всё равно повтор, иначе загрузка завела бы копию.
use super::{R, Scope, query};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};

// Тексты без условия видимости: их планы (SEARCH, а не SCAN) проверяет тест ниже.
pub(crate) const BY_PHONE: &str = "SELECT c.id,c.phone value FROM contacts c WHERE c.deleted_at IS NULL AND c.phone IN (SELECT value FROM json_each(@keys))";
pub(crate) const BY_WORK: &str = "SELECT c.id,c.work_phone value FROM contacts c WHERE c.deleted_at IS NULL AND c.work_phone IN (SELECT value FROM json_each(@keys))";
pub(crate) const BY_EMAIL: &str = "SELECT c.id,lower(c.email) value FROM contacts c WHERE c.deleted_at IS NULL AND lower(c.email) IN (SELECT value FROM json_each(@keys))";
pub(crate) const BY_VALUE: &str = "SELECT v.entity_id id,v.value value FROM custom_field_values v WHERE v.field_id=@field AND v.value IN (SELECT value FROM json_each(@keys))";
pub(crate) const BY_MATCH_KEY: &str = "SELECT v.entity_id id,match_key(v.value) key FROM custom_field_values v WHERE v.field_id=@field AND match_key(v.value) IN (SELECT value FROM json_each(@keys))";
pub(crate) const DEAL_NAMES: &str = "SELECT d.id,ru_lower(d.name) key FROM deals d WHERE d.stage_id IN (SELECT id FROM stages WHERE pipeline_id IN (SELECT value FROM json_each(@pipelines))) AND d.deleted_at IS NULL AND ru_lower(d.name) IN (SELECT value FROM json_each(@keys))";
pub(crate) const DEALS_BY_EXTERNAL: &str = "SELECT m.src_id key,d.id FROM migration_map m JOIN deals d ON d.id=m.crm_id AND d.deleted_at IS NULL WHERE m.kind='deal' AND m.src_id IN (SELECT value FROM json_each(@keys))";
const COMPANY_NAMES: &str = "SELECT co.id,ru_lower(co.name) key FROM companies co WHERE co.deleted_at IS NULL AND ru_lower(co.name) IN (SELECT value FROM json_each(@keys))";

pub(crate) type Found = HashMap<String, Vec<i64>>;

pub(crate) struct Lookup<'a> {
    db: &'a Connection,
    scope: &'a Scope,
}

// Ключи без повторов одним параметром. Пустые отсеивает движок, как в Node.
fn keys<'s>(list: impl IntoIterator<Item = &'s str>) -> String {
    let mut seen = HashSet::new();
    let list: Vec<&str> = list.into_iter().filter(|k| seen.insert(*k)).collect();
    crate::response::stringify(list)
}

fn pair(r: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, String)> {
    Ok((r.get(0)?, r.get(1)?))
}

impl<'a> Lookup<'a> {
    pub(crate) fn new(db: &'a Connection, scope: &'a Scope) -> Self {
        Self { db, scope }
    }

    fn visible(&self, kind: &str, ids: &[i64]) -> R<HashSet<i64>> {
        if ids.is_empty() {
            return Ok(HashSet::new());
        }
        let (table, sql) = if kind == "contact" {
            ("contacts", &self.scope.contact)
        } else {
            ("companies", &self.scope.company)
        };
        let ids = crate::response::stringify(ids.iter().collect::<HashSet<_>>());
        Ok(query(
            self.db,
            &format!("SELECT e.id FROM {table} e WHERE e.id IN (SELECT value FROM json_each(@ids)) AND e.deleted_at IS NULL AND {sql}"),
            Some(self.scope),
            &[("@ids", &ids)],
            |r| r.get(0),
        )?
        .into_iter()
        .collect())
    }

    // Пары «номер, ключ» → ключ → видимые номера по возрастанию.
    fn group(&self, kind: &str, mut pairs: Vec<(i64, String)>) -> R<Found> {
        let ids: Vec<i64> = pairs.iter().map(|p| p.0).collect();
        let visible = self.visible(kind, &ids)?;
        pairs.sort_by_key(|p| p.0);
        let mut out = Found::new();
        for (id, key) in pairs {
            if visible.contains(&id) {
                let list = out.entry(key).or_default();
                if !list.contains(&id) {
                    list.push(id)
                }
            }
        }
        Ok(out)
    }

    // Телефон ищется и в «Мобильном», и в «Рабочем».
    pub(crate) fn contacts_by_phone<'s>(
        &self,
        list: impl IntoIterator<Item = &'s str>,
    ) -> R<Found> {
        let keys = keys(list);
        let mut pairs = query(self.db, BY_PHONE, None, &[("@keys", &keys)], pair)?;
        pairs.extend(query(self.db, BY_WORK, None, &[("@keys", &keys)], pair)?);
        self.group("contact", pairs)
    }

    pub(crate) fn contacts_by_email<'s>(
        &self,
        list: impl IntoIterator<Item = &'s str>,
    ) -> R<Found> {
        let pairs = query(self.db, BY_EMAIL, None, &[("@keys", &keys(list))], pair)?;
        self.group("contact", pairs)
    }

    // Своё поле контакта по match_key: ник Telegram без ссылки и @.
    pub(crate) fn contacts_by_match_key<'s>(
        &self,
        field: i64,
        list: impl IntoIterator<Item = &'s str>,
    ) -> R<Found> {
        let args: [(&str, &dyn rusqlite::ToSql); 2] = [("@field", &field), ("@keys", &keys(list))];
        let pairs = query(self.db, BY_MATCH_KEY, None, &args, pair)?;
        self.group("contact", pairs)
    }

    // Точное значение поля записи (ИНН).
    pub(crate) fn entities_by_value<'s>(
        &self,
        kind: &str,
        field: i64,
        list: impl IntoIterator<Item = &'s str>,
    ) -> R<Found> {
        let args: [(&str, &dyn rusqlite::ToSql); 2] = [("@field", &field), ("@keys", &keys(list))];
        let pairs = query(self.db, BY_VALUE, None, &args, pair)?;
        self.group(kind, pairs)
    }

    pub(crate) fn companies_by_name<'s>(
        &self,
        list: impl IntoIterator<Item = &'s str>,
    ) -> R<Found> {
        let pairs = query(
            self.db,
            COMPANY_NAMES,
            None,
            &[("@keys", &keys(list))],
            pair,
        )?;
        self.group("company", pairs)
    }

    // Внешние номера с живой сделкой любой воронки, видимой или нет.
    pub(crate) fn external_taken<'s>(
        &self,
        list: impl IntoIterator<Item = &'s str>,
    ) -> R<HashSet<String>> {
        Ok(query(
            self.db,
            DEALS_BY_EXTERNAL,
            None,
            &[("@keys", &keys(list))],
            |r| r.get(0),
        )?
        .into_iter()
        .collect())
    }

    // Видимые живые сделки воронок по названию (ключ — ru_lower).
    pub(crate) fn deals_by_name<'s>(
        &self,
        pipelines: &[i64],
        list: impl IntoIterator<Item = &'s str>,
    ) -> R<Found> {
        let pipelines = crate::response::stringify(pipelines);
        let args: [(&str, &dyn rusqlite::ToSql); 2] =
            [("@pipelines", &pipelines), ("@keys", &keys(list))];
        let mut out = Found::new();
        for (id, key) in query(
            self.db,
            &format!("{DEAL_NAMES} AND {}", self.scope.deal),
            Some(self.scope),
            &args,
            pair,
        )? {
            out.entry(key).or_default().push(id)
        }
        Ok(out)
    }
}
