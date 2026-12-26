use super::*;
use crm_core::access::{
    Record,
    catalog::{SEE_CONTACT_DETAILS, SEE_NOTES},
};
use rusqlite::{Connection, Result, types::ValueRef};

const HEADER: &str = "\u{feff}id,name,stage_name,loss_reason,price,company_name,contact_name,owner_name,source,tags,description";

fn sql(p: &Policy<'_>) -> String {
    // Без NOT INDEXED SQLite сортирует все видимые строки отдела. Диапазон
    // по rowid даёт SEARCH и сразу нужный порядок при любом охвате.
    format!("SELECT d.id,d.name,s.name,d.loss_reason,d.price,{company},{contact},u.name,d.source,d.tags,d.description
    FROM deals d NOT INDEXED JOIN stages s ON s.id=d.stage_id JOIN pipelines p ON p.id=s.pipeline_id
    LEFT JOIN users u ON u.id=d.owner_id
    LEFT JOIN contacts c ON c.id=d.contact_id AND c.deleted_at IS NULL AND {cs}
    LEFT JOIN companies co ON co.id=d.company_id AND co.deleted_at IS NULL AND {co}
    WHERE d.deleted_at IS NULL AND {scope} AND d.id>0 ORDER BY d.id",
    company=p.masked_name_sql("co.name"),contact=p.masked_name_sql("c.name"),
    cs=p.row_sql(Record::Contact,"c"),co=p.row_sql(Record::Company,"co"),scope=p.row_sql(Record::Deal,"d"))
}

const CONTACTS: &str = "\u{feff}id,name,first_name,last_name,company_name,position,phone,work_phone,email,email2,email3,notes,tags,owner_name,created_at";
const COMPANIES: &str =
    "\u{feff}id,name,website,phone,email,email2,email3,notes,tags,owner_name,created_at";

fn entities(p: &Policy<'_>, kind: Record) -> String {
    // В потоке маскируем столбцы до передачи в Rust. У скрытых полей остаются
    // пустые ячейки, включая примечание без права see.notes.
    let masked = |s| p.masked_name_sql(s);
    let details = |s| {
        if p.can(SEE_CONTACT_DETAILS) {
            s
        } else {
            "NULL"
        }
    };
    let notes = if p.can(SEE_NOTES) {
        masked("e.notes")
    } else {
        "NULL".into()
    };
    let (table, extra, join) = if kind == Record::Contact {
        (
            "contacts",
            format!(
                "{},{},{},e.position,{},{}",
                masked("e.first_name"),
                masked("e.last_name"),
                masked("co.name"),
                details("e.phone"),
                details("e.work_phone")
            ),
            format!(
                "LEFT JOIN companies co ON co.id=e.company_id AND co.deleted_at IS NULL AND {}",
                p.row_sql(Record::Company, "co")
            ),
        )
    } else {
        (
            "companies",
            format!("e.website,{}", details("e.phone")),
            String::new(),
        )
    };
    format!(
        "SELECT e.id,{name},{extra},{email},{email2},{email3},{notes},e.tags,u.name,e.created_at
        FROM {table} e NOT INDEXED {join} LEFT JOIN users u ON u.id=e.owner_id
        WHERE e.deleted_at IS NULL AND e.id>0 AND {scope} ORDER BY e.id",
        name = masked("e.name"),
        email = details("e.email"),
        email2 = details("e.email2"),
        email3 = details("e.email3"),
        scope = p.list_sql(kind, "e")
    )
}

fn cell(out: &mut impl Write, text: &str) -> io::Result<()> {
    out.write_all(b"\"")?;
    let trimmed = text.trim_start_matches(crm_core::space);
    let text = if trimmed.starts_with(['=', '+', '-', '@']) {
        out.write_all(b"'")?;
        trimmed
    } else {
        text
    };
    for part in text.split_inclusive('"') {
        out.write_all(part.as_bytes())?;
        if part.ends_with('"') {
            out.write_all(b"\"")?;
        }
    }
    out.write_all(b"\"")
}

pub(super) fn export(
    db: &Connection,
    p: &Policy<'_>,
    out: &mut impl Write,
    head: bool,
    execution: Execution,
) -> Result<io::Result<()>> {
    let (query, header, filename) = match execution {
        Execution::Export => (sql(p), HEADER, "deals"),
        Execution::Contacts => (entities(p, Record::Contact), CONTACTS, "contacts"),
        Execution::Companies => (entities(p, Record::Company), COMPANIES, "companies"),
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    #[cfg(test)]
    crate::heavy::plan(db, &query)?;
    let mut stmt = db.prepare(&query)?;
    let columns = stmt.column_count();
    p.bind(&mut stmt)?;
    let mut response = JsonResponse::new(200, String::new());
    let fields = &mut response.headers;
    fields.remove("etag");
    fields.remove("content-length");
    fields.insert("content-type", "text/csv; charset=utf-8".into());
    fields.insert(
        "content-disposition",
        format!("attachment; filename=\"{filename}.csv\""),
    );
    if let Err(e) = send_header(out, &response) {
        return Ok(Err(e));
    }
    if head {
        return Ok(Ok(()));
    }
    if let Err(e) = out.write_all(header.as_bytes()) {
        return Ok(Err(e));
    }
    let mut rows = stmt.raw_query();
    let mut number = ryu_js::Buffer::new();
    while let Some(row) = rows.next()? {
        for i in 0..columns {
            let value = row.get_ref(i)?;
            let result =
                out.write_all(if i == 0 { b"\r\n" } else { b"," })
                    .and_then(|_| match value {
                        ValueRef::Null => cell(out, ""),
                        ValueRef::Integer(n) => cell(out, number.format(n as f64)),
                        ValueRef::Real(n) => cell(out, number.format(n)),
                        ValueRef::Text(s) | ValueRef::Blob(s) => {
                            cell(out, &String::from_utf8_lossy(s))
                        }
                    });
            if result.is_err() {
                return Ok(result);
            }
        }
    }
    Ok(Ok(()))
}

#[test]
fn quoting() {
    let mut out = Vec::new();
    cell(&mut out, "\u{feff} \t=1\"\r\n").unwrap();
    assert_eq!(out, b"\"'=1\"\"\r\n\"");
}

#[test]
fn quoting_like_node() {
    use serde_json::Value;
    for (args, expected) in crate::node_answers::of("quoteCsvCell") {
        let text = match &args[0] {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        let mut out = Vec::new();
        cell(&mut out, &text).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), expected, "{args:?}");
    }
}
