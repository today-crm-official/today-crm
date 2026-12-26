//! Телефоны записи источника. Мобильный — в «Мобильный», городской — в
//! «Рабочий». Номер из чужого места (имя, своё поле, примечание) берётся строгим
//! шаблоном и только в пустое поле: иначе за телефон сошли бы ИНН и суммы.
use super::{first, js, list, trim, truthy};
use crate::{
    import::sheet::{JS_WS, format_phone, masked},
    space,
};
use regex::Regex;
use serde_json::Value;
use std::{collections::HashMap, sync::LazyLock};

pub(super) fn parts(raw: &str) -> impl Iterator<Item = &str> {
    raw.split([',', ';', '\n'])
        .map(trim)
        .filter(|s| !s.is_empty())
}

// Российские номера внутри текста по маске: впереди обязательно +7 или 8.
pub(super) fn in_text(text: &str) -> Vec<String> {
    static CORE: LazyLock<Regex> = LazyLock::new(|| {
        let ws = &JS_WS[1..JS_WS.len() - 1];
        Regex::new(&format!(
            r"^(?:\+7|8)[{ws}(-]*[0-9]{{3}}[{ws})-]*[0-9]{{3}}[{ws}-]*[0-9]{{2}}[{ws}-]*[0-9]{{2}}"
        ))
        .unwrap()
    });
    static EXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)^{JS_WS}*(?:доб|вн|ext)\.?{JS_WS}*[0-9]{{1,6}}"
        ))
        .unwrap()
    });
    let mut out = vec![];
    let mut at = 0;
    while let Some(next) = text[at..].find(['+', '8']) {
        let start = at + next;
        at = start + 1;
        // Продолжение другого числа — не начало номера.
        if text[..start].ends_with(|c: char| c.is_ascii_digit() || c == '+') {
            continue;
        }
        let Some(core) = CORE.find(&text[start..]) else {
            continue;
        };
        let mut end = start + core.end();
        if text[end..].starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        if let Some(ext) = EXT.find(&text[end..]) {
            end += ext.end();
        }
        at = end;
        let phone = format_phone(&text[start..end]);
        if masked(&phone) {
            out.push(phone);
        }
    }
    out
}

#[derive(Default)]
pub(super) struct Phones {
    pub phone: String,
    pub work: String,
    pub extra: Vec<String>,
}

impl Phones {
    fn add(&mut self, raw: &str, strict: bool) {
        let v = format_phone(raw);
        if v.is_empty() || v == self.phone || v == self.work || self.extra.contains(&v) {
            return;
        }
        let slot = if masked(&v) && v.chars().nth(4) != Some('9') {
            &mut self.work
        } else {
            &mut self.phone
        };
        if slot.is_empty() {
            *slot = v;
        } else if !strict {
            self.extra.push(v);
        }
    }

    pub fn add_text(&mut self, text: &str) {
        for v in in_text(text) {
            self.add(&v, true);
        }
    }

    // Номера контакта: поле PHONE, свои поля с «тел/phone/моб» в названии, имя.
    pub fn of_contact(item: &Value, names: &HashMap<String, String>) -> Self {
        static PHONE_FIELD: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new("(?i)тел|phone|моб|whats|ватсап|вотсап|номер|сотов").unwrap()
        });
        let mut out = Self::default();
        let mut rest = vec![];
        for f in list(&item["custom_fields_values"]) {
            let values = list(&f["values"]);
            if f["field_code"] == "PHONE" {
                // Номер, отмеченный мобильным, первым занимает «Мобильный».
                let mobile = |v: &&Value| v["enum_code"] == "MOB";
                let ordered = values
                    .iter()
                    .filter(mobile)
                    .chain(values.iter().filter(|v| !mobile(v)));
                for v in ordered {
                    for p in parts(&js(&v["value"])) {
                        out.add(p, false);
                    }
                }
            } else if PHONE_FIELD.is_match(&field_name(f, names)) {
                rest.extend(filled(f).map(js));
            }
        }
        for text in rest {
            out.add_text(&text);
        }
        if truthy(&item["name"]) {
            out.add_text(&js(&item["name"]));
        }
        out
    }

    // «Рабочий» вместе с лишними номерами.
    pub fn work_line(&self) -> String {
        std::iter::once(&self.work)
            .chain(&self.extra)
            .filter(|s| !s.is_empty())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

// Непустые значения поля.
pub(super) fn filled(f: &Value) -> impl Iterator<Item = &Value> {
    list(&f["values"])
        .iter()
        .map(|v| &v["value"])
        .filter(|v| !v.is_null() && **v != "")
}

// Название поля из описания полей источника, иначе то, что пришло вместе со значением.
pub(super) fn field_name(f: &Value, names: &HashMap<String, String>) -> String {
    match names.get(&js(&f["field_id"])) {
        Some(name) if !name.is_empty() => name.clone(),
        _ => first(&[&f["field_name"]]),
    }
}

// Все пробельные символы долой, строчными: почта контакта.
pub(super) fn mail(raw: &str) -> String {
    super::cut(&raw.replace(space, "").to_lowercase(), 254)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_like_node() {
        for (args, expected) in crate::node_answers::of("inText") {
            assert_eq!(json!(in_text(args[0].as_str().unwrap())), expected);
        }
    }

    #[test]
    fn numbers_inside_text() {
        assert_eq!(
            in_text("звонить 8 (916) 123-45-67 доб. 12, ИНН 7701234567, счёт 189161234567"),
            ["+7 (916) 123-45-67 доб. 12"]
        );
        assert_eq!(
            in_text("+7 495 123 45 67/89031112233 и 891612345678"),
            ["+7 (495) 123-45-67", "+7 (903) 111-22-33"]
        );
        assert!(in_text("++79161234567 8 916 12").is_empty());
    }

    #[test]
    fn contact_slots() {
        let item = json!({"name": "Анна 8 495 111-22-33", "custom_fields_values": [
            {"field_code": "PHONE", "values": [
                {"value": "+7 903 000-00-01", "enum_code": "WORK"},
                {"value": "8 916 123 45 67; 84951234567", "enum_code": "MOB"},
            ]},
            {"field_id": 5, "values": [{"value": "тел. 8 499 765 43 21"}]},
        ]});
        let names = HashMap::from([("5".to_owned(), "Второй телефон".to_owned())]);
        let p = Phones::of_contact(&item, &names);
        assert_eq!(p.phone, "+7 (916) 123-45-67");
        assert_eq!(p.work_line(), "+7 (495) 123-45-67, +7 (903) 000-00-01");
    }

    // Тот же снимок, что у загрузки таблиц: номер из своего поля и имени — только в пустое место.
    #[test]
    fn golden_contact_and_text() {
        let golden: Value = serde_json::from_str(include_str!(
            "../../../../../tests/import-sheet-golden.json"
        ))
        .unwrap();
        for case in list(&golden["inText"]) {
            assert_eq!(json!(in_text(case["text"].as_str().unwrap())), case["out"]);
        }
        let shown = |p: Phones| json!({"phone": p.phone, "work": p.work, "extra": p.extra});
        let item = json!({"name": "Ольга +7 903 111 22 33", "custom_fields_values": [
            {"field_code": "PHONE", "values": [
                {"value": "8 495 765 43 21", "enum_code": "MOB"},
                {"value": "+7 916 123 45 67, +7 916 000 00 00", "enum_code": "WORK"},
            ]},
            {"field_id": 5, "field_code": null, "values": [{"value": "моб. 8-926-555-44-33"}]},
            {"field_id": 6, "field_code": null, "values": [{"value": "8 999 000 00 00"}]},
        ]});
        let names = HashMap::from([
            ("5".to_owned(), "Телефон сотовый".to_owned()),
            ("6".to_owned(), "Бюджет".to_owned()),
        ]);
        assert_eq!(
            shown(Phones::of_contact(&item, &names)),
            golden["contactPhones"]
        );
        let mut q = Phones {
            phone: "+7 (916) 123-45-67".into(),
            ..Phones::default()
        };
        q.add_text("рабочий 8 495 111 22 33, мобильный 8 916 999 88 77");
        assert_eq!(shown(q), golden["addText"]);
    }
}
