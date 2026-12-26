use super::{index_text, refresh, terms::Terms, typo::distance, words_match};
use crate::{
    schema,
    sql::{self, search::Query},
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

const DETAILS: &[&str] = &["contact_details", "company_details"];

fn base() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    sql::register(&db, sql::Mode::Main).unwrap();
    schema::prepare(&db).unwrap();
    super::grams(&db).unwrap();
    db
}
fn reindex(db: &Connection) {
    let tx = db.unchecked_transaction().unwrap();
    refresh(&tx, 0).unwrap();
    tx.commit().unwrap();
}
fn ids(db: &Connection, terms: &Terms, types: &[&str]) -> Vec<i64> {
    let hits = terms.hits(db, types).unwrap();
    let mut all = types
        .iter()
        .flat_map(|t| hits.ids(t).to_vec())
        .collect::<Vec<_>>();
    all.sort_unstable();
    all.dedup();
    all
}

/// Ответы прежнего поиска на запросах, индексах и сравнениях из его тестов.
#[test]
fn answers_like_node() {
    for line in include_str!("../../../fixtures/search.jsonl").lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let args = case[1].as_array().unwrap();
        let text = |i: usize| args.get(i).and_then(Value::as_str).unwrap_or("");
        let units = |i: usize| text(i).encode_utf16().collect::<Vec<_>>();
        let actual = match case[0].as_str().unwrap() {
            "searchQuery" => {
                let t = Terms::parse(text(0));
                json!({"text":t.text,"digits":t.digits,"words":t.words,"fuzzy":t.fuzzy})
            }
            "queryWords" => json!(Query::new(text(0)).parts),
            "containsSearch" => json!(i32::from(Query::new(text(1)).contains(text(0)))),
            "wordsMatch" => json!(words_match(text(0), &args[1].to_string()).unwrap()),
            "indexText" => {
                let values = args[0].as_array().unwrap();
                let values = values.iter().filter_map(Value::as_str).collect::<Vec<_>>();
                json!(index_text(&values, args.get(1).and_then(Value::as_str)))
            }
            "editDistance" => {
                let limit = usize::try_from(args[2].as_u64().unwrap()).unwrap();
                json!(distance(&units(0), &units(1), limit))
            }
            name => panic!("{name}"),
        };
        assert_eq!(actual, case[2], "{line}");
    }
}

#[test]
fn word_start_and_spelling() {
    let db = base();
    let types = ["contact", "company", "deal", DETAILS[0], DETAILS[1]];
    for (id, name, address, email, phone) in [
        (1, "Тестовая лаборатория", "", "", ""),
        (
            2,
            "Ромашка",
            "Деятельность в области естественных наук и инженерии",
            "",
            "",
        ),
        (3, "Контртест", "Москва", "", ""),
        (
            4,
            "Эко-Ферма",
            "",
            "ivan.petrov@mail.ru",
            "+7 (900) 123-45-67",
        ),
        (5, "Нестле", "", "", ""),
        (6, "Тесты и проверки", "", "", ""),
    ] {
        db.execute(
            "INSERT INTO companies (id,name,address,email,phone) VALUES (?,?,?,?,?)",
            params![id, name, address, email, phone],
        )
        .unwrap();
    }
    reindex(&db);
    for (query, expected) in [
        ("тест", vec![1, 6]),
        ("тестирование", vec![]),
        ("ест", vec![2]),
        ("ферма", vec![4]),
        ("экоферма", vec![4]),
        ("эко ферма", vec![4]),
        ("ivan.petrov@mail.ru", vec![4]),
        ("ivanpetrov", vec![4]),
        ("petrov@mail.ru", vec![4]),
        ("mail.ru", vec![4]),
        ("123-45", vec![4]),
        ("+7 900 123 45 67", vec![4]),
        ("9001234567", vec![4]),
        ("01234", vec![4]),
        ("nestle", vec![5]),
        ("тесты проверки", vec![6]),
        ("лабаратория", vec![1]),
        ("ян", vec![]),
    ] {
        let terms = Terms::parse(query).typos(&db, &types).unwrap();
        assert_eq!(ids(&db, &terms, &types), expected, "{query}");
    }
}

// Одна ошибка в любом месте слова, у слов от 8 букв — ещё и две замены.
#[test]
fn typo_at_every_position() {
    let db = base();
    db.execute("INSERT INTO companies(id,name) VALUES (1,'Горизонт')", [])
        .unwrap();
    for word in ["мост", "гладиус", "горизонт", "гидростанция"] {
        db.execute("UPDATE companies SET name=? WHERE id=1", [word])
            .unwrap();
        reindex(&db);
        let check = |parts: &[&[char]]| {
            let text = parts.concat().iter().collect::<String>();
            let found = Terms::parse(&text).typos(&db, &["company"]).unwrap();
            assert!(
                found.words[0].iter().any(|w| w == word),
                "{text} → {word}: {:?}",
                found.words
            );
        };
        let w = word.chars().collect::<Vec<_>>();
        for i in 0..w.len() {
            check(&[&w[..i], &['щ'], &w[i + 1..]]);
            if i + 1 < w.len() {
                check(&[&w[..i], &['щ'], &w[i..]]);
                check(&[&w[..i], &[w[i + 1], w[i]], &w[i + 2..]]);
                if w.len() > 4 {
                    check(&[&w[..i], &w[i + 1..]]);
                }
            }
            if w.len() >= 8 {
                for j in i + 1..w.len() {
                    check(&[&w[..i], &['щ'], &w[i + 1..j], &['щ'], &w[j + 1..]]);
                }
            }
        }
    }
}

// Строк индекса на подбор — не больше 128, половина с начала и половина с конца: лучшие варианты есть с обоих концов.
#[test]
fn wide_grams_read_both_ends() {
    let db = base();
    let tx = db.unchecked_transaction().unwrap();
    for i in 1..=240 {
        let name = if i == 240 { "Моряк" } else { "Мороз" };
        tx.execute(
            "INSERT INTO companies(name,phone) VALUES (?,?)",
            [format!("{name} {i}"), format!("1230000{i:03}")],
        )
        .unwrap();
    }
    refresh(&tx, 0).unwrap();
    tx.commit().unwrap();
    let find = |q| Terms::parse(q).typos(&db, DETAILS).unwrap();
    let word = find("Морок");
    assert!(word.fuzzy);
    for expected in ["мороз", "моряк"] {
        assert!(
            word.words[0].iter().any(|w| w == expected),
            "{:?}",
            word.words
        );
    }
    // Предел подбора не обрезает выдачу.
    assert_eq!(ids(&db, &word, DETAILS).len(), 240);
    let phone = find("1230000000");
    assert!(phone.fuzzy);
    assert!(phone.words[0].iter().any(|w| w == "1230000001"));
}

// Длинное примечание: слова после предела (4096) не разбираются, найденное до него остаётся.
#[test]
fn long_note_keeps_word_budget() {
    let db = base();
    db.execute(
        "INSERT INTO search_index(entity_type,entity_id,text) VALUES ('note',800001,?)",
        [format!(" абрикос {}абрикот", "сосна ".repeat(5000))],
    )
    .unwrap();
    let found = Terms::parse("абрикор").typos(&db, &["note"]).unwrap();
    let words = &found.words[0];
    assert!(words.iter().any(|w| w == "абрикос"), "{words:?}");
    assert!(!words.iter().any(|w| w == "абрикот"), "{words:?}");
}
