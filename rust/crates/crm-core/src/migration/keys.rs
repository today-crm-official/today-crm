//! Сопоставление дублей. Один код на план и на перенос, правило — то же,
//! что у триггеров защиты от дублей: что находит поиск, то отменил бы триггер.
//!
//! Node держит в памяти ключи всей базы. Здесь ключи базы ищутся по индексу entity_keys,
//! в памяти — только то, что добавил сам переезд.
use super::{
    R, cut, first, js, list, or,
    phones::{Phones, field_name, filled, mail, parts},
};
use crate::sql::duplicates::{dup_keys, inn, inn_field, person};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    Contact,
    Company,
}
impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Contact => "contact",
            Self::Company => "company",
        }
    }
    pub fn table(self) -> &'static str {
        match self {
            Self::Contact => "contacts",
            Self::Company => "companies",
        }
    }
}

// Причины по порядку: при нескольких совпадениях в отчёт идёт первая.
const REASONS: [&str; 4] = ["phone", "email", "inn", "site"];

#[derive(Clone, Default)]
pub(super) struct Keys {
    pub keys: Vec<String>,
    pub company: Option<i64>,
    pub person: String,
}

pub(super) struct Hit {
    pub id: i64,
    pub reason: &'static str,
}

type Holder = (Option<i64>, String);

pub(super) struct KeyIndex<'a> {
    db: &'a Connection,
    added: HashMap<(Kind, String), BTreeMap<i64, Holder>>,
    // Компания контакта до правок этого переноса. Триггер переписывает её во всех ключах
    // сразу, а план базу не меняет: без этого он считал бы склейки иначе, чем перенос.
    before: HashMap<i64, Option<i64>>,
}

impl<'a> KeyIndex<'a> {
    pub fn new(db: &'a Connection) -> Self {
        Self {
            db,
            added: HashMap::new(),
            before: HashMap::new(),
        }
    }

    pub fn company_filled(&mut self, contact: i64) {
        self.before.entry(contact).or_insert(None);
    }

    pub fn add(&mut self, kind: Kind, id: i64, info: Keys) {
        for key in info.keys {
            self.added
                .entry((kind, key))
                .or_default()
                .insert(id, (info.company, info.person.clone()));
        }
    }

    // Совпало несколько записей — берётся меньший номер.
    pub fn find(&self, kind: Kind, info: &Keys) -> R<Option<Hit>> {
        let mut hits = BTreeMap::<i64, HashSet<&str>>::new();
        for key in &info.keys {
            let reason = key.split(':').next().unwrap_or_default();
            let mut holders = self.stored(kind, key)?;
            if let Some(added) = self.added.get(&(kind, key.clone())) {
                holders.extend(added.iter().map(|(id, h)| (*id, h.clone())));
            }
            for (id, (company, person)) in holders {
                // Общий телефон или почта офиса у разных людей одной компании — не дубль.
                if kind == Kind::Contact
                    && reason != "inn"
                    && info.company.is_some()
                    && company == info.company
                    && person != info.person
                {
                    continue;
                }
                hits.entry(id).or_default().insert(reason);
            }
        }
        Ok(hits.into_iter().next().and_then(|(id, found)| {
            let reason = REASONS.into_iter().find(|r| found.contains(r))?;
            Some(Hit { id, reason })
        }))
    }

    fn stored(&self, kind: Kind, key: &str) -> R<BTreeMap<i64, Holder>> {
        let mut query = self.db.prepare_cached(&format!(
            "SELECT k.entity_id,k.company_id,k.person FROM entity_keys k WHERE k.kind=? AND k.key=?
               AND EXISTS (SELECT 1 FROM {} e WHERE e.id=k.entity_id AND e.deleted_at IS NULL)",
            kind.table()
        ))?;
        let rows = query.query_map([kind.name(), key], |r| {
            let id = r.get(0)?;
            let company = match self.before.get(&id) {
                Some(before) if kind == Kind::Contact => *before,
                _ => r.get(1)?,
            };
            let person = r.get::<_, Option<String>>(2)?.unwrap_or_default();
            Ok((id, (company, person)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

// Значения встроенного поля по коду, все строками.
fn coded(item: &Value, code: &str) -> Vec<String> {
    list(&item["custom_fields_values"])
        .iter()
        .filter(|f| f["field_code"] == code)
        .flat_map(filled)
        .map(js)
        .collect()
}

fn inns(item: &Value, names: &HashMap<String, String>) -> Vec<String> {
    list(&item["custom_fields_values"])
        .iter()
        .filter(|f| !super::truthy(&f["field_code"]) && inn_field(&field_name(f, names)))
        .flat_map(filled)
        .map(|v| inn(&js(v)))
        .filter(|s| !s.is_empty())
        .collect()
}

// Номера как в источнике и по маске: перенос пишет их по маске, а «4951234567» и
// «+7 (495) 123-45-67» — разные ключи. Лишний ключ склеит, пропущенный уронил бы запись.
fn phone_text<'s>(phones: impl Iterator<Item = &'s String>) -> String {
    let mut out = vec![];
    for raw in phones {
        out.push(raw.clone());
        out.extend(parts(raw).map(crate::import::sheet::format_phone));
    }
    out.join("\n")
}

// Почты тоже в двух видах: перенос пишет их без пробелов, «o @x.ru» ляжет как «o@x.ru».
fn mail_text(emails: &[String]) -> String {
    let written = emails.iter().map(|s| mail(s));
    emails
        .iter()
        .cloned()
        .chain(written)
        .collect::<Vec<_>>()
        .join(",")
}

fn unique(keys: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    keys.filter(|k| seen.insert(k.clone())).collect()
}

// Имя, под которым контакт ложится в базу. Поиск дублей сравнивает его же: триггер видит
// «Без имени», и по пустому имени поиск счёл бы двух безымянных из одной компании разными
// людьми, а запись второго отменила бы весь перенос.
pub(super) fn contact_name(name: &Value) -> String {
    cut(&or(first(&[name]), || "Без имени".into()), 255)
}

// Ключи записи источника и её телефоны, почты, сайт как в выгрузке — для записи.
pub(super) struct Source {
    pub info: Keys,
    pub phones: Vec<String>,
    pub emails: Vec<String>,
}

pub(super) fn contact(
    item: &Value,
    names: &HashMap<String, String>,
    found: &Phones,
    company: Option<i64>,
) -> Source {
    let phones = coded(item, "PHONE");
    let emails = coded(item, "EMAIL");
    let written = [&found.phone, &found.work]
        .into_iter()
        .chain(&found.extra)
        .filter(|s| !s.is_empty());
    let keys = dup_keys(
        "contact",
        &phone_text(phones.iter().chain(written)),
        "",
        &mail_text(&emails),
        "",
    );
    let inn = inns(item, names).into_iter().map(|n| format!("inn:{n}"));
    Source {
        info: Keys {
            keys: unique(keys.into_iter().chain(inn)),
            company,
            person: person(&contact_name(&item["name"])),
        },
        phones,
        emails,
    }
}

pub(super) fn company(item: &Value, names: &HashMap<String, String>) -> Source {
    let phones = coded(item, "PHONE");
    let emails = coded(item, "EMAIL");
    let site = coded(item, "WEB").into_iter().next().unwrap_or_default();
    let keys = dup_keys(
        "company",
        &phone_text(phones.iter()),
        "",
        &mail_text(&emails),
        &site,
    );
    let inn = inns(item, names).into_iter().map(|n| format!("inn:{n}"));
    Source {
        info: Keys {
            keys: unique(keys.into_iter().chain(inn)),
            ..Keys::default()
        },
        phones,
        emails,
    }
}

// Правило одно с защитой базы: что находит поиск, то отменяет триггер, и наоборот.
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        crate::schema::prepare(&db).unwrap();
        db
    }
    struct Crm<'a>(&'a Connection);
    impl Crm<'_> {
        fn contact(&self, name: &str, phone: &str, company: Option<i64>) -> rusqlite::Result<i64> {
            self.0.execute(
                "INSERT INTO contacts (name,phone,company_id) VALUES (?,?,?)",
                (name, phone, company),
            )?;
            Ok(self.0.last_insert_rowid())
        }
        fn company(&self, name: &str, phone: &str, site: &str) -> rusqlite::Result<i64> {
            self.0.execute(
                "INSERT INTO companies (name,phone,website) VALUES (?,?,?)",
                (name, phone, site),
            )?;
            Ok(self.0.last_insert_rowid())
        }
        fn inn_field(&self, kind: &str) -> i64 {
            self.0
                .execute(
                    "INSERT INTO custom_fields (entity_type,name,field_type,options_json) VALUES (?,'ИНН','text','[]')",
                    [kind],
                )
                .unwrap();
            self.0.last_insert_rowid()
        }
        fn value(&self, field: i64, id: i64, value: &str) -> rusqlite::Result<usize> {
            self.0.execute(
                "INSERT INTO custom_field_values (field_id,entity_id,value) VALUES (?,?,?)",
                (field, id, value),
            )
        }
    }
    #[track_caller]
    fn refused<T: std::fmt::Debug>(done: rusqlite::Result<T>) {
        let text = done.unwrap_err().to_string();
        assert!(text.starts_with("DUPLICATE "), "{text}");
    }

    fn field(code: &str, values: &[&str]) -> Value {
        let values: Vec<_> = values.iter().map(|v| json!({"value": v})).collect();
        json!({"field_code": code, "values": values})
    }
    fn item(name: &str, fields: &[Value]) -> Value {
        json!({"id": 1, "name": name, "custom_fields_values": fields})
    }
    fn names(list: &[(&str, &str)]) -> HashMap<String, String> {
        list.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }
    fn person_of(name: &str, fields: &[Value], known: &[(&str, &str)]) -> Source {
        let item = item(name, fields);
        let names = names(known);
        contact(&item, &names, &Phones::of_contact(&item, &names), None)
    }
    fn at(source: &Source, company: Option<i64>) -> Keys {
        Keys {
            company,
            ..source.info.clone()
        }
    }
    fn hit(index: &KeyIndex<'_>, kind: Kind, keys: &Keys) -> Option<(i64, &'static str)> {
        index.find(kind, keys).unwrap().map(|h| (h.id, h.reason))
    }
    use Kind::{Company, Contact};

    #[test]
    fn one_number_in_two_spellings() {
        let db = base();
        let mut index = KeyIndex::new(&db);
        let first = person_of("Иван", &[field("PHONE", &["+7 (912) 000-00-01"])], &[]);
        let second = person_of("Иван", &[field("PHONE", &["89120000001"])], &[]);
        assert_eq!(hit(&index, Contact, &first.info), None);
        index.add(Contact, 501, first.info);
        assert_eq!(hit(&index, Contact, &second.info), Some((501, "phone")));
        // Для записи номер остаётся как в источнике.
        assert_eq!(second.phones, ["89120000001"]);
    }

    #[test]
    fn mail_in_any_case() {
        let db = base();
        let mut index = KeyIndex::new(&db);
        let first = person_of("Иван", &[field("EMAIL", &["Ivan@X.ru"])], &[]);
        assert_eq!(first.emails, ["Ivan@X.ru"]);
        assert!(first.info.keys.contains(&"email:ivan@x.ru".to_owned()));
        index.add(Contact, 7, first.info);
        let second = person_of("Иван", &[field("EMAIL", &["ivan@x.ru"])], &[]);
        assert_eq!(hit(&index, Contact, &second.info), Some((7, "email")));
    }

    #[test]
    fn shared_office_phone() {
        let db = base();
        let crm = Crm(&db);
        let office = crm.company("ООО Ромашка", "", "").unwrap();
        let ivan = crm
            .contact("Иван Петров", "+7 (495) 100-20-30", Some(office))
            .unwrap();
        let index = KeyIndex::new(&db);
        let anna = person_of(
            "Анна Сидорова",
            &[field("PHONE", &["8 495 100 20 30"])],
            &[],
        );
        let again = person_of("Петров Иван", &[field("PHONE", &["+74951002030"])], &[]);
        // Разные люди одной компании — не дубль, тот же человек — дубль. База решает так же.
        assert_eq!(hit(&index, Contact, &at(&anna, Some(office))), None);
        assert_eq!(
            hit(&index, Contact, &at(&again, Some(office))),
            Some((ivan, "phone"))
        );
        refused(crm.contact("Петров Иван", "+74951002030", Some(office)));
        // Без компании и в другой компании исключения нет.
        let other = crm.company("ООО Лютик", "", "").unwrap();
        for company in [None, Some(other)] {
            assert_eq!(
                hit(&index, Contact, &at(&anna, company)),
                Some((ivan, "phone"))
            );
        }
        refused(crm.contact("Анна Сидорова", "84951002030", None));
        crm.contact("Анна Сидорова", "84951002030", Some(office))
            .unwrap();
    }

    #[test]
    fn company_by_inn_site_and_phone() {
        let db = base();
        let crm = Crm(&db);
        let romashka = crm
            .company("ООО «Ромашка»", "", "https://romashka.ru")
            .unwrap();
        crm.value(crm.inn_field("company"), romashka, "7701234567")
            .unwrap();
        let index = KeyIndex::new(&db);
        let of = |name, fields: &[Value]| company(&item(name, fields), &HashMap::new());

        let inn =
            json!({"field_id": 900, "field_name": "ИНН", "values": [{"value": "77 0123 4567"}]});
        let same_inn = of("Ромашка и партнёры", &[inn]).info;
        assert_eq!(same_inn.keys, ["inn:7701234567"]);
        assert_eq!(hit(&index, Company, &same_inn), Some((romashka, "inn")));
        // Одно только похожее название — не совпадение.
        let same_name = of("Ромашка", &[]).info;
        assert!(same_name.keys.is_empty());
        assert_eq!(hit(&index, Company, &same_name), None);
        let same_site = of("Другая", &[field("WEB", &["www.romashka.ru/contacts"])]).info;
        assert_eq!(hit(&index, Company, &same_site), Some((romashka, "site")));
        refused(crm.company("Другая", "", "www.romashka.ru/contacts"));
        // Городской номер без +7 и восьмёрки совпадает с записанным по маске.
        let bare = of("Лютик", &[field("PHONE", &["4951234567"])]);
        assert_eq!(bare.phones, ["4951234567"]);
        assert_eq!(hit(&index, Company, &bare.info), None);
        let office = crm.company("ООО Лютик", "+7 (495) 123-45-67", "").unwrap();
        assert_eq!(hit(&index, Company, &bare.info), Some((office, "phone")));
    }

    #[test]
    fn records_in_the_bin_are_not_found() {
        let db = base();
        let crm = Crm(&db);
        let gone = crm.contact("Иван", "+7 (912) 000-00-01", None).unwrap();
        let firm = crm
            .company("ООО Ромашка", "+7 (495) 000-00-01", "")
            .unwrap();
        db.execute_batch(
            "UPDATE contacts SET deleted_at=datetime('now'); UPDATE companies SET deleted_at=datetime('now')",
        )
        .unwrap();
        // Даже забытый ключ записи из корзины ничего не находит.
        db.execute(
            "INSERT INTO entity_keys (kind,key,entity_id,company_id,person) VALUES ('contact','phone:79120000001',?,NULL,''),('company','phone:74950000001',?,NULL,'')",
            [gone, firm],
        )
        .unwrap();
        let index = KeyIndex::new(&db);
        let ivan = person_of("Иван", &[field("PHONE", &["89120000001"])], &[]);
        assert_eq!(hit(&index, Contact, &ivan.info), None);
        let same = company(
            &item("Ромашка", &[field("PHONE", &["84950000001"])]),
            &HashMap::new(),
        );
        assert_eq!(hit(&index, Company, &same.info), None);
    }

    #[test]
    fn lowest_record_and_first_reason_win() {
        let db = base();
        let mut index = KeyIndex::new(&db);
        let keys = |list: &[&str]| Keys {
            keys: list.iter().map(|k| k.to_string()).collect(),
            ..Keys::default()
        };
        index.add(Contact, 30, keys(&["email:a@x.ru"]));
        index.add(Contact, 20, keys(&["phone:79120000001"]));
        index.add(Contact, 10, keys(&["email:b@x.ru", "phone:79120000002"]));
        let all = keys(&[
            "email:a@x.ru",
            "email:b@x.ru",
            "phone:79120000001",
            "phone:79120000002",
        ]);
        assert_eq!(hit(&index, Contact, &all), Some((10, "phone")));
        assert_eq!(hit(&index, Company, &all), None);
    }

    // Номера из имени и своего поля перенос запишет, поэтому они тоже ключи.
    #[test]
    fn numbers_from_the_name_and_own_fields() {
        let db = base();
        let stock = Crm(&db)
            .contact("Склад", "+7 (495) 123-45-67", None)
            .unwrap();
        let index = KeyIndex::new(&db);
        let own = json!({"field_id": 77, "values": [{"value": "звонить +7 495 123-45-67"}]});
        for source in [
            person_of("Пётр", &[own], &[("77", "Доп. телефон")]),
            person_of("Пётр 8 (495) 123-45-67", &[], &[]),
            person_of("Пётр", &[field("PHONE", &["4951234567"])], &[]),
        ] {
            assert_eq!(hit(&index, Contact, &source.info), Some((stock, "phone")));
        }
    }

    // У ИНН исключения для одной компании нет ни в поиске, ни в базе.
    #[test]
    fn contact_inn_has_no_office_exception() {
        let db = base();
        let crm = Crm(&db);
        let office = crm.company("ООО Ромашка", "", "").unwrap();
        let inn = crm.inn_field("contact");
        let ivan = crm.contact("Иван Петров", "", Some(office)).unwrap();
        crm.value(inn, ivan, "500100732259").unwrap();
        let own = json!({"field_id": 5, "values": [{"value": "500100732259"}]});
        let anna = person_of("Анна Сидорова", &[own], &[("5", "ИНН")]);
        let index = KeyIndex::new(&db);
        assert_eq!(
            hit(&index, Contact, &at(&anna, Some(office))),
            Some((ivan, "inn"))
        );
        let anna = crm.contact("Анна Сидорова", "", Some(office)).unwrap();
        refused(crm.value(inn, anna, "500100732259"));
    }

    #[test]
    fn nothing_to_match() {
        let db = base();
        let blank = json!({"id": 1, "name": "Без контактов", "custom_fields_values": null});
        let names = HashMap::new();
        let source = contact(&blank, &names, &Phones::of_contact(&blank, &names), None);
        assert!(source.info.keys.is_empty() && source.phones.is_empty());
        assert!(source.emails.is_empty());
        assert_eq!(source.info.person, person("Без контактов"));
        assert_eq!(hit(&KeyIndex::new(&db), Contact, &source.info), None);
        assert!(company(&blank, &names).info.keys.is_empty());
    }
}
