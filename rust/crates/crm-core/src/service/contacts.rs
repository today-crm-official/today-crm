//! Разовые правки контактов: телефоны по маске и имена по словарю. Без записи — только отчёт.
use super::{Result, open};
use crate::{
    import::sheet::{format_phone, masked},
    records::values::split_name,
    space,
};
use std::{io::Write, path::Path};

fn mobile(phone: &str) -> bool {
    masked(phone) && phone.chars().nth(4) == Some('9')
}

// splitPhones из src/phone-mask.ts: (мобильный, рабочий) или None, если строку не разобрать без потерь.
fn split(raw: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = raw
        .split([',', ';', '\n'])
        .map(|s| s.trim_matches(space))
        .filter(|s| !s.is_empty())
        .collect();
    let mut out = (String::new(), String::new());
    for part in &parts {
        let phone = format_phone(part);
        if !masked(&phone) {
            return (parts.len() == 1).then(|| (phone, String::new()));
        }
        let place = if mobile(&phone) {
            &mut out.0
        } else {
            &mut out.1
        };
        if !place.is_empty() && *place != phone {
            return None;
        }
        *place = phone;
    }
    Some(out)
}

// Новые «Мобильный» и «Рабочий» или None: оставить как есть.
fn place(phone: &str, work: &str) -> Option<(String, String)> {
    let (first, town) = split(phone)?;
    let (other, line) = split(work)?;
    // Нераспознанная строка из «Рабочего» остаётся в нём.
    let (from_work, line) = match (mobile(&other), line.is_empty()) {
        (true, _) => (other, line),
        (false, true) => (String::new(), other),
        (false, false) => (String::new(), line),
    };
    if !from_work.is_empty() && !first.is_empty() && first != from_work
        || !town.is_empty() && !line.is_empty() && town != line
    {
        return None;
    }
    Some((
        if first.is_empty() { from_work } else { first },
        if line.is_empty() { town } else { line },
    ))
}

pub fn phones(path: &Path, apply: bool, out: &mut impl Write) -> Result<()> {
    let mut db = open(path, apply)?;
    if !db
        .prepare("SELECT 1 FROM pragma_table_info('contacts') WHERE name='work_phone'")?
        .exists([])?
    {
        return Err(
            "В базе нет колонки work_phone: сначала выпустите новую версию сервера, он её добавит."
                .into(),
        );
    }
    let (mut total, mut same, mut fixed, mut moved) = (0, 0, 0, 0);
    let mut left = vec![];
    let mut changes = vec![];
    {
        let mut rows = db.prepare(
            "SELECT id,phone,work_phone FROM contacts WHERE phone<>'' OR work_phone<>''",
        )?;
        let mut rows = rows.query([])?;
        while let Some(row) = rows.next()? {
            let (id, phone, work): (i64, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
            total += 1;
            match place(&phone, &work) {
                None => left.push(format!("#{id}: {phone} | {work}")),
                Some((p, w)) if p == phone && w == work => same += 1,
                Some((p, w)) => {
                    if !w.is_empty() && work.is_empty() {
                        moved += 1;
                    } else {
                        fixed += 1;
                    }
                    changes.push((p, w, id));
                }
            }
        }
    }
    if apply {
        let tx = db.transaction()?;
        for change in &changes {
            tx.prepare_cached("UPDATE contacts SET phone=?,work_phone=? WHERE id=?")?
                .execute((&change.0, &change.1, change.2))?;
        }
        tx.commit()?;
    }
    writeln!(out, "Контактов с телефоном: {total}")?;
    writeln!(
        out,
        "Без изменений (уже по маске, другая страна, текст): {same}"
    )?;
    writeln!(out, "Приведены к маске: {fixed}")?;
    writeln!(out, "Городской номер перенесён в «Рабочий»: {moved}")?;
    writeln!(out, "Не распознаны, оставлены как есть: {}", left.len())?;
    if !left.is_empty() {
        writeln!(out, "Примеры нераспознанных (id: телефон | рабочий):")?;
        for line in left.iter().take(15) {
            writeln!(out, "{line}")?;
        }
    }
    if apply {
        writeln!(out, "Записано: {}", changes.len())?;
    } else {
        writeln!(out, "Это отчёт: база не менялась. Записать — с --apply.")?;
    }
    Ok(())
}

fn tidy(name: &str) -> String {
    let words: Vec<&str> = name.split(space).filter(|s| !s.is_empty()).collect();
    words.join(" ")
}

pub fn names(path: &Path, apply: bool, out: &mut impl Write) -> Result<()> {
    let mut db = open(path, apply)?;
    let mut total = 0;
    let mut plan = vec![];
    let mut disputed = vec![];
    {
        // Строка целиком лежит в «Имени»: так её оставило добавление колонок.
        let mut rows =
            db.prepare("SELECT id,name FROM contacts WHERE last_name='' AND first_name=name")?;
        let mut rows = rows.query([])?;
        while let Some(row) = rows.next()? {
            let (id, name): (i64, String) = (row.get(0)?, row.get(1)?);
            total += 1;
            match split_name(&name) {
                Some((first, last)) => plan.push((id, tidy(&name), first, last)),
                None if name.trim_matches(space).contains(' ') => disputed.push((id, name)),
                None => (),
            }
        }
    }
    writeln!(
        out,
        "Контактов с именем целиком: {total}; раскладываем: {}; спорных: {}",
        plan.len(),
        disputed.len()
    )?;
    for (_, name, first, last) in plan.iter().take(15) {
        writeln!(out, "  {name} → имя «{first}», фамилия «{last}»")?;
    }
    if plan.len() > 15 {
        writeln!(out, "  … и ещё {}", plan.len() - 15)?;
    }
    if !disputed.is_empty() {
        writeln!(out, "Спорные — остаются целиком в «Имени»:")?;
        for (id, name) in &disputed {
            writeln!(out, "  #{id} {name}")?;
        }
    }
    if !apply {
        writeln!(out, "Ничего не записано: добавьте --apply")?;
        return Ok(());
    }
    // Порядок слов в строке целиком прежний («Енютина Анна»), имя и фамилия — отдельно. Лишние пробелы
    // убираем: с ними триггер базы счёл бы строку другой и вернул всё в «Имя» (в прежнем скрипте так и было).
    let tx = db.transaction()?;
    for (id, name, first, last) in &plan {
        tx.prepare_cached("UPDATE contacts SET name=?,first_name=?,last_name=? WHERE id=?")?
            .execute((name, first, last, id))?;
    }
    tx.commit()?;
    writeln!(out, "Записано: {}", plan.len())?;
    Ok(())
}

#[test]
fn phones_by_place() {
    let work = "+7 (495) 111-22-33";
    let cell = "+7 (916) 123-45-67";
    let pair = |a: &str, b: &str| Some((a.to_owned(), b.to_owned()));
    assert_eq!(place("84951112233, 89161234567", ""), pair(cell, work));
    assert_eq!(place("", "8 916 123-45-67"), pair(cell, ""));
    assert_eq!(place("89161234567", "нет"), pair(cell, "нет"));
    // Два разных мобильных или городских: выбирать за человека нельзя.
    assert_eq!(place("89161234567", "89160000000"), None);
    assert_eq!(place("84951112233", "84950000000"), None);
    assert_eq!(place("89161234567, Анна", ""), None);
}
