//! Функции таблицы без базы. Сравнение строк везде
//! через lower (строчные ru-RU, «ё» = «е»), как ru_lower в SQL потока загрузки.
use super::{Row, SheetError};
use crate::space;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

// Пробелы JavaScript (\s): у Rust \s нет U+FEFF, зато есть U+0085.
pub(crate) const JS_WS: &str = r"[\t\n\x0B\x0C\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}]";

const EMPTY: [&str; 8] = ["", "-", "—", "–", "нет", "не нашла", "не нашли", "n/a"];

pub(crate) fn lower(s: &str) -> String {
    crate::sql::fold(s)
}

// String(value ?? '') для значений из JSON: строки строк плана всегда строки,
// но golden и настройки присылают числа.
pub(crate) fn string(v: &Value) -> String {
    crate::records::values::js(v)
}

// Схлопнуть пробелы JavaScript в один и обрезать края, как .replace(/\s+/g,' ').trim().
pub(crate) fn squash(s: &str) -> String {
    s.split(space)
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

// Невидимые символы уходят: из-за них одинаковые на вид названия не находили
// друг друга. Апостроф перед номером или ником — метка «текст» выгрузки ОМА.
pub(crate) fn clean(s: &str) -> String {
    let s = s.replace(
        [
            '\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}', '\u{ad}',
        ],
        "",
    );
    let s = squash(&s);
    match s.strip_prefix('\'') {
        Some(rest) if rest.starts_with(|c: char| c.is_ascii_digit() || "+@(".contains(c)) => {
            rest.to_owned()
        }
        _ => s,
    }
}

pub(crate) fn is_empty(value: &str, extra: &[String]) -> bool {
    let v = lower(&clean(value));
    EMPTY.contains(&v.as_str()) || extra.iter().any(|x| lower(x) == v)
}

// Значение колонки; колонки нет в плане — ошибка плана с перечнем колонок.
pub(crate) fn cell(row: &Row, column: &str, columns: &[String]) -> Result<String, SheetError> {
    if !columns.iter().any(|c| c == column) {
        return Err(SheetError::new(format!(
            "В таблице нет колонки «{column}». Есть: {}",
            columns.join(", ")
        )));
    }
    Ok(clean(&row.get(column).map(string).unwrap_or_default()))
}

// «{Компания} — {Имя}» → значения колонок; тире по краям убираются.
pub(crate) fn render(template: &str, row: &Row, columns: &[String]) -> Result<String, SheetError> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([^}]+)\}").unwrap());
    static EDGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"^{JS_WS}*[—–-]{JS_WS}*|{JS_WS}*[—–-]{JS_WS}*$")).unwrap()
    });
    let mut out = String::new();
    let mut last = 0;
    for m in NAME.captures_iter(template) {
        let all = m.get(0).unwrap();
        out.push_str(&template[last..all.start()]);
        out.push_str(&cell(row, &m[1], columns)?);
        last = all.end();
    }
    out.push_str(&template[last..]);
    Ok(clean(&EDGE.replace_all(&out, "")))
}

pub(crate) fn match_key(s: &str) -> String {
    crate::sql::match_key(s)
}

pub(crate) fn merge_tag_list(old: &str, extra: &[String]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for raw in old
        .split(',')
        .map(str::to_owned)
        .chain(extra.iter().cloned())
    {
        let tag = clean(&raw);
        if !tag.is_empty() && !out.iter().any(|t| lower(t) == lower(&tag)) {
            out.push(tag)
        }
    }
    out
}

pub(crate) fn merge_tags_strict(old: &str, extra: &[String]) -> Result<String, SheetError> {
    let text = merge_tag_list(old, extra).join(", ");
    if utf16(&text) > 1000 {
        return Err(SheetError::new(
            "Теги сделки не помещаются в 1000 знаков".into(),
        ));
    }
    Ok(text)
}

// Не длиннее n кодовых точек: эмодзи не режется пополам.
pub(crate) fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

pub(crate) fn chars(s: &str) -> usize {
    s.chars().count()
}

pub(crate) fn utf16(s: &str) -> usize {
    s.encode_utf16().count()
}

// .slice(0, n) JavaScript: по единицам UTF-16, разрезанная пара — U+FFFD, как
// её запишет better-sqlite3.
pub(crate) fn slice(s: &str, n: usize) -> String {
    crate::query::truncate(s, n)
}

pub(crate) fn clean_email(value: &str) -> String {
    static MAIL: LazyLock<Regex> = LazyLock::new(|| {
        let part = format!(r"[^@{}]", &JS_WS[1..JS_WS.len() - 1]);
        Regex::new(&format!(r"^{part}+@{part}+\.{part}+$")).unwrap()
    });
    let v = lower(&clean(value)).replace(' ', "");
    if MAIL.is_match(&v) { v } else { String::new() }
}

// Значение своего поля: дата ДД.ММ.ГГГГ → ГГГГ-ММ-ДД, ссылка на Telegram без пробелов.
pub(crate) fn normalize(value: &str, field_type: &str, name: &str) -> String {
    static RU_DATE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([0-9]{1,2})\.([0-9]{1,2})\.([0-9]{4})$").unwrap());
    static ISO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[0-9]{4}(-[0-9]{2}-[0-9]{2})?$").unwrap());
    if field_type == "date" {
        if let Some(m) = RU_DATE.captures(value) {
            let n = |i: usize| m[i].parse::<u32>().unwrap_or_default();
            return format!("{}-{:02}-{:02}", &m[3], n(2), n(1));
        }
        return if ISO.is_match(value) {
            value.to_owned()
        } else {
            String::new()
        };
    }
    if value.contains("t.me/")
        || value.starts_with('@')
        || ["tg", "telegram", "телеграм", "тг"].contains(&lower(name).as_str())
    {
        return value.chars().filter(|c| !space(*c)).collect();
    }
    value.to_owned()
}

pub(crate) fn format_phone(raw: &str) -> String {
    crate::records::values::format_phone(raw)
}

// Номер по маске: городской — в «Рабочий», прочее — в «Мобильный». → (phone, work_phone)
pub(crate) fn place_phone(raw: &str) -> (String, String) {
    let phone = format_phone(raw);
    if masked(&phone) && phone.chars().nth(4) != Some('9') {
        (String::new(), phone)
    } else {
        (phone, String::new())
    }
}

pub(crate) fn masked(s: &str) -> bool {
    static MASK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\+7 \([0-9]{3}\) [0-9]{3}-[0-9]{2}-[0-9]{2}( доб\. [0-9]{1,6})?$").unwrap()
    });
    MASK.is_match(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Тот же снимок, что у tests/import-sheet.test.js.
    #[test]
    fn sheet_golden() {
        let golden: Value = serde_json::from_str(include_str!(
            "../../../../../tests/import-sheet-golden.json"
        ))
        .unwrap();
        let s = |v: &Value| string(v);
        for case in golden["clean"].as_array().unwrap() {
            assert_eq!(clean(&s(&case["in"])), s(&case["out"]), "{case}");
        }
        for case in golden["is_empty"].as_array().unwrap() {
            let extra: Vec<String> = case["extra"].as_array().unwrap().iter().map(s).collect();
            assert_eq!(
                json!(is_empty(&s(&case["in"]), &extra)),
                case["out"],
                "{case}"
            );
        }
        if let Some(list) = golden["match_key"].as_array() {
            for case in list {
                assert_eq!(match_key(&s(&case["in"])), s(&case["out"]), "{case}");
            }
        }
        if let Some(list) = golden["clean_email"].as_array() {
            for case in list {
                assert_eq!(clean_email(&s(&case["in"])), s(&case["out"]), "{case}");
            }
        }
        for case in golden["normalize"].as_array().unwrap() {
            let out = normalize(&s(&case["value"]), &s(&case["type"]), &s(&case["name"]));
            assert_eq!(out, s(&case["out"]), "{case}");
        }
        for case in golden["render"].as_array().unwrap() {
            let row: Row = serde_json::from_value(case["row"].clone()).unwrap();
            let cols: Vec<String> = row.keys().cloned().collect();
            match render(&s(&case["template"]), &row, &cols) {
                Ok(v) => assert_eq!(v, s(&case["ok"]), "{case}"),
                Err(e) => assert_eq!(e.text, s(&case["error"]), "{case}"),
            }
        }
        for case in golden["phone"].as_array().unwrap() {
            assert_eq!(format_phone(&s(&case["in"])), s(&case["out"]), "{case}");
        }
        // Неполный городской номер Node, в отличие от прежней загрузки, оставляет в «Мобильном».
        for (i, case) in golden["placement"].as_array().unwrap().iter().enumerate() {
            let (phone, work) = place_phone(&s(&case["input"]));
            let want = if i == 0 {
                (s(&case["input"]), String::new())
            } else {
                (s(&case["phone"]), s(&case["work_phone"]))
            };
            assert_eq!((phone, work), want, "{case}");
        }
        for case in golden["merge_tags"].as_array().unwrap() {
            let extra: Vec<String> = case["new"].as_array().unwrap().iter().map(s).collect();
            let out = slice(&merge_tag_list(&s(&case["old"]), &extra).join(", "), 1000);
            assert_eq!(out, s(&case["out"]), "{case}");
        }
    }

    #[test]
    fn render_strips_edge_dashes() {
        let row: Row = serde_json::from_value(json!({"A":"Ромашка","B":""})).unwrap();
        let cols = vec!["A".to_owned(), "B".to_owned()];
        assert_eq!(render("{A} — {B}", &row, &cols).unwrap(), "Ромашка");
        assert_eq!(render("{B} - {A}", &row, &cols).unwrap(), "Ромашка");
        assert!(render("{C}", &row, &cols).is_err());
    }

    #[test]
    fn phones_and_dates() {
        assert_eq!(place_phone("8 495 123 45 67").1, "+7 (495) 123-45-67");
        assert_eq!(place_phone("89161234567").0, "+7 (916) 123-45-67");
        assert_eq!(normalize("1.2.2024", "date", ""), "2024-02-01");
        assert_eq!(normalize("t.me/ an na", "text", ""), "t.me/anna");
        assert_eq!(cut("😀😀😀", 2), "😀😀");
        assert_eq!(clean("'+7916"), "+7916");
        assert_eq!(clean("'abc"), "'abc");
    }

    // Маска решает, куда встанет номер: «Мобильный» или «Рабочий».
    #[test]
    fn phone_kinds() {
        let golden: Value = serde_json::from_str(include_str!(
            "../../../../../tests/import-sheet-golden.json"
        ))
        .unwrap();
        for case in golden["phone"].as_array().unwrap() {
            let phone = format_phone(&string(&case["in"]));
            assert_eq!(masked(&phone), case["masked"], "{case}");
            assert_eq!(
                masked(&phone) && place_phone(&phone).0 == phone,
                case["mobile"],
                "{case}"
            );
        }
        let none = String::new;
        for (raw, phone, work) in [
            ("8 900 111 22 33", "+7 (900) 111-22-33".into(), none()),
            (
                "+7 495 123-45-67 доб. 12",
                none(),
                "+7 (495) 123-45-67 доб. 12".into(),
            ),
            ("+375 29 123-45-67", "+375 29 123-45-67".into(), none()),
        ] {
            assert_eq!(place_phone(raw), (phone, work), "{raw}");
        }
    }

    // Нет колонки — ошибка плана с перечнем; пустая ячейка в известной колонке — не ошибка.
    #[test]
    fn missing_column_is_named() {
        let row: Row = serde_json::from_value(json!({"A":"1"})).unwrap();
        let cols = ["A".to_owned(), "B".to_owned()];
        let e = cell(&row, "C", &cols).unwrap_err().text;
        assert!(e.contains("нет колонки «C»") && e.contains("A, B"), "{e}");
        assert_eq!(cell(&row, "B", &cols).unwrap(), "");
        assert_eq!(cell(&row, "A", &cols).unwrap(), "1");
    }

    #[test]
    fn case_of_any_letter_is_folded() {
        assert_eq!(match_key("https://t.me/ЯндексБот"), "яндексбот");
        let tags = merge_tag_list("Тег", &["ТЕГ".into(), "Ещё".into()]);
        assert_eq!(tags, ["Тег", "Ещё"]);
    }

    // ОМА выгружает телефоны и ники с апострофом-меткой «текст».
    #[test]
    fn text_mark_is_dropped_only_before_a_number_or_a_nick() {
        for (raw, out) in [
            ("'+79990001575", "+79990001575"),
            ("'@Client120000", "@Client120000"),
            (" '7729714246 ", "7729714246"),
            ("'Ромашка'", "'Ромашка'"),
            ("''+7", "''+7"),
        ] {
            assert_eq!(clean(raw), out);
        }
        assert_eq!(format_phone(&clean("'+79990001575")), "+7 (999) 000-15-75");
    }
}
