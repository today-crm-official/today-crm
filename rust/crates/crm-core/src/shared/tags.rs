//! Переименование и удаление тегов сделок, как POST /api/deal-tags/rename и /delete.
//! Меняются только видимые сделки (тот же отбор, что
//! у списка).
use super::*;
use crate::{access::Record, entities, records::values};

fn key(tag: &str) -> String {
    crate::sql::search::lower(tag)
}

// Теги через запятую.
fn split(raw: &str) -> impl Iterator<Item = &str> {
    raw.split(',')
        .map(|t| t.trim_matches(space))
        .filter(|t| !t.is_empty())
}

// String.prototype.slice по единицам UTF-16: одиночная половина пары в SQLite
// попадает как U+FFFD, так же поступает V8 при записи строки в UTF-8.
fn slice(s: &str, n: usize) -> String {
    String::from_utf16_lossy(&s.encode_utf16().take(n).collect::<Vec<_>>())
}

fn rewrite(db: &Connection, p: &Policy<'_>, from: &str, to: &str) -> Result<i64> {
    let target = key(from);
    let scope = p.row_sql(Record::Deal, "d");
    let mut stmt = db.prepare(&format!(
        "SELECT d.id,d.tags FROM deals d WHERE d.tags<>'' AND {scope}"
    ))?;
    p.bind(&mut stmt)?;
    let rows = stmt
        .raw_query()
        .mapped(|r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .collect::<Result<Vec<_>>>()?;
    let message = if to.is_empty() {
        format!("Тег «{from}» удалён")
    } else {
        format!("Тег «{from}» переименован в «{to}»")
    };
    let mut changed = 0;
    for (id, tags) in rows {
        if !split(&tags).any(|t| key(t) == target) {
            continue;
        }
        let mut next: Vec<&str> = vec![];
        for tag in split(&tags) {
            let value = if key(tag) == target { to } else { tag };
            if !value.is_empty() && !next.iter().any(|item| key(item) == key(value)) {
                next.push(value);
            }
        }
        db.prepare_cached("UPDATE deals SET tags=? WHERE id=?")?
            .execute(params![slice(&next.join(", "), 1000), id])?;
        db.prepare_cached("INSERT INTO activity (deal_id,user_id,event,via) VALUES (?,?,?,?)")?
            .execute(params![id, p.me(), message, p.via()])?;
        changed += 1;
    }
    Ok(changed)
}

// tagLeft: тег остался хотя бы в одной сделке, в том числе в невидимой и в корзине.
fn left(db: &Connection, tag: &str) -> Result<bool> {
    let target = key(tag);
    let mut stmt = db.prepare("SELECT tags FROM deals WHERE tags<>''")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let tags: String = row.get(0)?;
        if split(&tags).any(|t| key(t) == target) {
            return Ok(true);
        }
    }
    Ok(false)
}

// withColors(dealTagCounts(req)): тот же список, что у GET /api/deal-tags.
fn listed(db: &Connection, p: &Policy<'_>) -> Result<Value> {
    let list = entities::read(db, p, &entities::Handler::DealTags, &Query::default())?;
    Ok(serde_json::from_str(&list.body).unwrap_or_default())
}

pub(super) fn rename(db: &Connection, p: &Policy<'_>, b: &Value) -> Result<JsonResponse> {
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let from = values::value(&b["from"], 100);
    let to = values::value(&b["to"], 100);
    if from.is_empty() || to.is_empty() || to.contains(',') {
        return Ok(error(400, "Введите новое название тега без запятых"));
    }
    let changed = rewrite(db, p, &from, &to)?;
    // Цвет переезжает с тегом. При слиянии остаётся цвет того тега, в который сливают.
    let color: Option<String> = db
        .query_row(
            "SELECT color FROM tag_colors WHERE tag_key=?",
            [key(&from)],
            |r| r.get(0),
        )
        .ok();
    if let Some(color) = color
        && key(&from) != key(&to)
        && !left(db, &from)?
    {
        db.execute(
            "INSERT OR IGNORE INTO tag_colors (tag_key,color) VALUES (?,?)",
            params![key(&to), color],
        )?;
        db.execute("DELETE FROM tag_colors WHERE tag_key=?", [key(&from)])?;
    }
    Ok(ok(json!({"changed":changed,"tags":listed(db, p)?})))
}

pub(super) fn delete(db: &Connection, p: &Policy<'_>, b: &Value) -> Result<JsonResponse> {
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let tag = values::value(&b["tag"], 100);
    if tag.is_empty() {
        return Ok(error(400, "Укажите тег"));
    }
    let changed = rewrite(db, p, &tag, "")?;
    if !left(db, &tag)? {
        db.execute("DELETE FROM tag_colors WHERE tag_key=?", [key(&tag)])?;
    }
    Ok(ok(json!({"changed":changed,"tags":listed(db, p)?})))
}
