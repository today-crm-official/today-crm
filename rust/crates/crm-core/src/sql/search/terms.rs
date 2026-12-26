use super::{index::TYPES, *};
use memchr::memmem::Finder;
use rusqlite::{Connection, Result};
use std::fmt::Write;

pub(super) fn variants(word: &str) -> Vec<String> {
    let mut out = vec![word.to_owned()];
    let short = squash(word);
    if short.encode_utf16().nth(1).is_some() && word != short {
        out.push(short)
    }
    for d in digit_variants(word) {
        if !out.contains(&d) {
            out.push(d)
        }
    }
    out
}

pub(super) fn anchored(v: &str) -> String {
    if v.starts_with('\x01') {
        v.into()
    } else if numeric(v) {
        plain(v)
    } else {
        format!(" {}", plain(v))
    }
}

pub(crate) fn code(kind: &str) -> usize {
    TYPES
        .iter()
        .position(|&s| s == kind)
        .expect("тип поискового индекса")
}
pub(super) fn codes(types: &[&str]) -> String {
    types
        .iter()
        .map(|t| code(t).to_string())
        .collect::<Vec<_>>()
        .join(",")
}
pub(crate) fn selected<'a>(types: &[&'a str]) -> Vec<&'a str> {
    types
        .iter()
        .copied()
        .filter(|&t| {
            !matches!(t, "contact" | "company") || !types.contains(&format!("{t}_details").as_str())
        })
        .collect()
}
pub(super) fn by_code() -> String {
    let mut s = "CASE f.rowid&15".to_string();
    for (i, t) in TYPES.iter().enumerate() {
        write!(s, " WHEN {i} THEN '{t}'").unwrap()
    }
    s + " END"
}

#[derive(Clone, Default)]
pub(crate) struct Terms {
    pub text: String,
    pub digits: String,
    pub words: Vec<Vec<String>>,
    pub fuzzy: bool,
}

impl Terms {
    pub fn parse(raw: &str) -> Self {
        let q = Query::new(raw);
        let digits = if q.phone.len() >= 4 && numeric(&q.query) {
            q.phone
        } else {
            String::new()
        };
        Self {
            text: q.query,
            digits,
            words: q.parts.iter().map(|w| variants(w)).collect(),
            fuzzy: false,
        }
    }
    pub fn fts(&self) -> (String, bool) {
        let mut exact = true;
        let mut groups = Vec::new();
        for variants in &self.words {
            let mut phrases = Vec::new();
            for v in variants {
                let s = anchored(v);
                if s.chars().nth(2).is_none() {
                    exact = false;
                    phrases.clear();
                    break;
                }
                phrases.push(format!("\"{}\"", s.replace('"', "\"\"")));
            }
            if !phrases.is_empty() {
                groups.push(format!("({})", phrases.join(" OR ")))
            }
        }
        if groups.is_empty() {
            return (String::new(), false);
        }
        let all = groups.join(" AND ");
        (
            if self.digits.is_empty() {
                all
            } else {
                format!("\"{}\" OR ({all})", self.digits)
            },
            exact,
        )
    }

    // Если у слова есть короткий вариант, MATCH оставляет лишь кандидатов.
    // В полном условии все слова по-прежнему должны встретиться в одной строке.
    // Текст сверяем здесь, а не функцией instr: на двух буквах запрос читает весь индекс, и сравнение
    // занимало две трети его времени.
    fn partial(&self, db: &Connection, t: &str, fts: &str, first: bool) -> Result<Vec<i64>> {
        let filter = if fts.is_empty() {
            String::new()
        } else {
            format!(
                "AND entity_id IN (SELECT rowid>>4 FROM search_fts WHERE search_fts MATCH ?1 AND (rowid&15)={})",
                code(t)
            )
        };
        let words: Vec<Vec<_>> = if self.words.is_empty() {
            vec![vec![self.text.clone()]]
        } else {
            let anchors = |vars: &Vec<String>| vars.iter().map(|v| anchored(v)).collect();
            self.words.iter().map(anchors).collect()
        };
        let finders: Vec<Vec<_>> = words
            .iter()
            .map(|vars| vars.iter().map(|v| Finder::new(v.as_bytes())).collect())
            .collect();
        let digits = (!self.digits.is_empty()).then(|| Finder::new(self.digits.as_bytes()));
        let mut stmt = db.prepare_cached(&format!(
            "SELECT entity_id,text FROM search_index WHERE entity_type='{t}' {filter}"
        ))?;
        let mut rows = if fts.is_empty() {
            stmt.query([])?
        } else {
            stmt.query([fts])?
        };
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let text = row.get_ref(1)?.as_bytes()?;
            if digits.as_ref().is_some_and(|d| d.find(text).is_some())
                || finders
                    .iter()
                    .all(|vars| vars.iter().any(|v| v.find(text).is_some()))
            {
                found.push(row.get(0)?);
                if first {
                    break;
                }
            }
        }
        found.sort_unstable();
        Ok(found)
    }
    pub fn any(&self, db: &Connection, types: &[&str]) -> Result<bool> {
        let (fts, exact) = self.fts();
        if exact {
            return db.prepare_cached(&format!("SELECT 1 FROM search_fts WHERE search_fts MATCH ? AND (rowid&15) IN ({}) LIMIT 1",codes(types)))?.exists([fts]);
        }
        for t in types {
            if !self.partial(db, t, &fts, true)?.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub fn hits(&self, db: &Connection, types: &[&str]) -> Result<Hits> {
        let (fts, exact) = self.fts();
        let mut hits = Hits::default();
        if exact {
            let mut stmt = db.prepare_cached(&format!(
                "SELECT rowid FROM search_fts WHERE search_fts MATCH ? AND (rowid&15) IN ({})",
                codes(types)
            ))?;
            let mut rows = stmt.query([&fts])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                hits.0[(id & 15) as usize].push(id >> 4);
            }
            for list in &mut hits.0 {
                list.sort_unstable();
            }
        } else {
            for t in types {
                if !t.ends_with("_name") {
                    hits.0[code(t)] = self.partial(db, t, &fts, false)?
                }
            }
        }
        Ok(hits)
    }
}

/// Номера найденных записей по типам строк индекса, каждый список по возрастанию.
#[derive(Default)]
pub(crate) struct Hits([Vec<i64>; TYPES.len()]);
impl Hits {
    pub fn ids(&self, kind: &str) -> &[i64] {
        &self.0[code(kind)]
    }
    /// Список для json_each в запросах SQL.
    pub fn get(&self, kind: &str) -> String {
        json_ids(self.ids(kind))
    }
    /// Между пересчётом индекса и чтением запись могли удалить. Её строка ещё в индексе, но метка уже стоит,
    /// поэтому проверяем только помеченные, а не каждую найденную.
    pub fn drop_deleted(&mut self, db: &Connection) -> Result<()> {
        for (kind, table) in [
            ("deal", "deals"),
            ("contact", "contacts"),
            ("company", "companies"),
        ] {
            let gone = db
                .prepare_cached(&format!(
                    "SELECT m.entity_id FROM search_dirty m WHERE m.entity_type=? AND NOT EXISTS(SELECT 1 FROM {table} r WHERE r.id=m.entity_id AND r.deleted_at IS NULL) ORDER BY m.entity_id"
                ))?
                .query_map([kind], |r| r.get(0))?
                .collect::<Result<Vec<i64>>>()?;
            if gone.is_empty() {
                continue;
            }
            for (name, list) in TYPES.iter().zip(&mut self.0) {
                if name.split('_').next() == Some(kind) {
                    list.retain(|id| gone.binary_search(id).is_err());
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn json_ids(ids: &[i64]) -> String {
    let mut out = String::with_capacity(ids.len() * 8 + 2);
    out.push('[');
    for (i, id) in ids.iter().enumerate() {
        if i > 0 {
            out.push(',')
        }
        write!(out, "{id}").unwrap();
    }
    out.push(']');
    out
}
