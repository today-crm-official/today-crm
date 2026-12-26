//! Новый поиск отвечает байт в байт как прежний (previous.rs): случайная база, роли с разной видимостью, фильтры, страницы
//! и записи, которые удалили после пересчёта индекса.
use super::{previous, refresh};
use crate::{
    access::Policy,
    auth::{Principal, User},
    query::Query,
    schema, sql,
};
use rusqlite::{Connection, params};

// xorshift: база и запросы одинаковы при каждом запуске.
struct Random(u64);
impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }
    fn some(&mut self, n: usize) -> Option<i64> {
        (self.below(5) > 0).then(|| self.below(n) as i64 + 1)
    }
}

const NAMES: &[&str] = &[
    "Орлов",
    "орлов",
    "Анна",
    "Кедр",
    "кедр",
    "Kedr",
    "KEDR",
    "Алёна",
    "Север",
    "Маяк",
    "Zeta",
    "alpha",
    "Beta",
    "+7 (916) 100-20-30",
    "89161002030",
    "anna@mail.example",
    "Эко-Ферма",
    "Я",
];
const PEOPLE: i64 = 12;
const CARDS: usize = 420;

fn base(rnd: &mut Random) -> Connection {
    let db = Connection::open_in_memory().unwrap();
    sql::register(&db, sql::Mode::Main).unwrap();
    schema::prepare(&db).unwrap();
    super::grams(&db).unwrap();
    // Заготовки нарочно повторяют телефоны и имена.
    let guards: Vec<String> = db
        .prepare("SELECT name FROM sqlite_master WHERE type='trigger' AND sql LIKE '%DUPLICATE%'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    for name in guards {
        db.execute_batch(&format!("DROP TRIGGER {name}")).unwrap();
    }
    db.execute_batch("PRAGMA foreign_keys=OFF; DELETE FROM stages; DELETE FROM pipelines;
 INSERT INTO pipelines(id,name) VALUES (1,'Первая'),(2,'Вторая'),(3,'Третья');
 INSERT INTO stages(id,pipeline_id,name,kind,sort_order) SELECT p.id*10+k.n,p.id,'Этап '||k.n,k.kind,k.n FROM pipelines p,(SELECT 1 n,'active' kind UNION SELECT 2,'active' UNION SELECT 3,'won' UNION SELECT 4,'lost') k;").unwrap();
    let tx = db.unchecked_transaction().unwrap();
    let day = |rnd: &mut Random| format!("2026-0{}-1{} 10:00:00", rnd.below(9) + 1, rnd.below(10));
    for table in ["companies", "contacts"] {
        for id in 1..=CARDS as i64 {
            // Общее слово: широкий поиск у сотрудника с узкой видимостью идёт другим путём.
            let name = format!("{} {} общий", rnd.pick(NAMES), rnd.pick(NAMES));
            tx.execute(
                &format!("INSERT INTO {table}(id,name,phone,email,tags,owner_id,created_at) VALUES (?,?,?,?,?,?,?)"),
                params![id, name, format!("+7916{:07}", rnd.below(3000)), format!("u{}@mail.example", rnd.below(50)),
                    rnd.pick(&["", "опт", "VIP"]), rnd.some(PEOPLE as usize), day(rnd)],
            )
            .unwrap();
            if table == "contacts" {
                tx.execute(
                    "UPDATE contacts SET company_id=?,position=? WHERE id=?",
                    params![rnd.some(CARDS), rnd.pick(&["", "директор", "Север"]), id],
                )
                .unwrap();
            }
        }
    }
    for id in 1..=700 {
        tx.execute("INSERT INTO deals(id,name,stage_id,contact_id,company_id,owner_id,price,tags,updated_at) VALUES (?,?,?,?,?,?,?,?,?)",
            params![id, format!("Сделка {} {}", rnd.pick(NAMES), rnd.pick(&["", "общий"])), (rnd.below(3) * 10 + 11 + rnd.below(4)) as i64,
                rnd.some(CARDS), rnd.some(CARDS), rnd.some(PEOPLE as usize), id, rnd.pick(&["", "опт"]), day(rnd)]).unwrap();
        if rnd.below(2) == 0 {
            tx.execute(
                "INSERT OR IGNORE INTO deal_contacts(deal_id,contact_id) VALUES (?,?)",
                params![id, rnd.below(CARDS) as i64 + 1],
            )
            .unwrap();
        }
    }
    let drop = |rnd: &mut Random, n: usize| {
        for table in ["deals", "contacts", "companies"] {
            for _ in 0..n {
                tx.execute(
                    &format!("UPDATE {table} SET deleted_at='2026-10-01' WHERE id=?"),
                    [rnd.below(CARDS) as i64 + 1],
                )
                .unwrap();
            }
        }
    };
    drop(rnd, 25);
    while super::pending(&tx).unwrap() {
        refresh(&tx, 0).unwrap();
    }
    // Эти записи удалены или исправлены уже после пересчёта: индекс о них ещё не знает.
    drop(rnd, 25);
    for table in ["deals", "contacts", "companies"] {
        tx.execute(
            &format!("UPDATE {table} SET name='Правка без индекса' WHERE id%37=0"),
            [],
        )
        .unwrap();
        tx.execute(&format!("DELETE FROM {table} WHERE id%97=0"), [])
            .unwrap();
    }
    tx.commit().unwrap();
    db
}

fn person(id: i64, kind: &str, scope: &str, pipes: Option<Vec<i64>>, rights: &[&str]) -> Principal {
    Principal::Employee {
        user: Box::new(User {
            id,
            role_id: 1,
            name: String::new(),
            email: String::new(),
            rights: rights.iter().map(|&s| s.to_owned()).collect(),
            role_name: String::new(),
            role_kind: kind.into(),
            deal_scope: scope.into(),
            pipeline_scope: if pipes.is_some() { "assigned" } else { "all" }.into(),
            pipeline_ids: pipes,
            group_id: Some(1),
            access_until: None,
            lang: "ru".into(),
            theme: String::new(),
            skin: String::new(),
            ping_days: 0,
        }),
        via: None,
        key_id: None,
    }
}

#[test]
fn answers_like_previous() {
    let mut rnd = Random(20261223);
    let db = base(&mut rnd);
    compare(&db, &mut rnd);
    // На заполненном диске индексов порядка нет: путь другой, ответ тот же.
    db.execute_batch("DROP INDEX idx_contacts_name_live; DROP INDEX idx_companies_name_live; DROP INDEX idx_deals_updated_live; DROP INDEX idx_deals_owner_cards; DROP INDEX idx_contacts_trash;")
        .unwrap();
    compare(&db, &mut rnd);
}

fn compare(db: &Connection, rnd: &mut Random) {
    let all = ["section.base", "see.contact_details", "see.notes"];
    let people = [
        person(1, "owner", "all", None, &[]),
        person(2, "staff", "all", None, &all[1..]),
        person(3, "staff", "all", None, &["see.notes"]),
        person(4, "staff", "own", None, &all),
        person(5, "staff", "own", None, &all[1..]),
        person(6, "staff", "own", None, &["see.notes"]),
        person(7, "staff", "group", None, &all[1..]),
        person(8, "staff", "all", Some(vec![2]), &all[1..]),
        person(9, "staff", "own", Some(vec![1, 3]), &[]),
        person(10, "guest", "all", Some(vec![2]), &["see.notes"]),
        person(11, "guest", "all", Some(vec![]), &[]),
    ];
    let words = [
        "общий",
        "сделка",
        "Орлов",
        "кедр",
        "Kedr",
        "анна север",
        "орлв",
        "rtlh",
        "916",
        "+7 (91",
        "+7 916 100",
        "91",
        "я",
        "ма",
        "mail.example",
        "u7@mail",
        "экоферма",
        "опт",
        "директор",
        "общий кедр",
        "нет такого",
    ];
    let filters = [
        "",
        "",
        "",
        "",
        "&kind=deals",
        "&kind=contacts",
        "&kind=companies",
        "&pipelines=1,2",
        "&states=active",
        "&states=won,lost",
        "&owners=4,5,6",
        "&company=7",
        "&from=2026-03-01&to=2026-06-15",
        "&days=30",
        "&owners=5&pipelines=2&kind=contacts",
    ];
    let mut wide = 0;
    let mut found = 0;
    for who in &people {
        let p = Policy::load(db, who).unwrap().unwrap();
        for word in words {
            let ways = [
                filters[rnd.below(filters.len())],
                filters[rnd.below(filters.len())],
                "",
            ];
            for filter in ways {
                let page = [
                    "",
                    "",
                    "&limit=50",
                    "&limit=5&offset=5",
                    "&limit=20&offset=130",
                    "&limit=1&offset=100000",
                ][rnd.below(6)];
                let q = format!(
                    "q={}{filter}{page}",
                    word.replace('+', "%2B").replace(' ', "%20")
                );
                let query = Query::parse(&q);
                let old = previous::run(db, &p, &query).unwrap();
                let new = super::run(db, &p, &query).unwrap();
                assert_eq!(new.status, old.status);
                assert_eq!(new.body, old.body, "сотрудник {who:?}, запрос {q}");
                found += usize::from(
                    !new.body
                        .contains("\"deals\":0,\"contacts\":0,\"companies\":0"),
                );
                wide += usize::from(new.body.len() > 4000);
            }
        }
        // Просмотр без слов.
        for filter in &filters[4..] {
            let query = Query::parse(&format!("browse=1&limit=30{filter}"));
            let old = previous::run(db, &p, &query).unwrap();
            assert_eq!(
                super::run(db, &p, &query).unwrap().body,
                old.body,
                "{filter}"
            );
        }
    }
    assert!(
        found > 250 && wide > 50,
        "сверка почти без находок: {found}, {wide}"
    );
}
