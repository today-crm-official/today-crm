use crm_core::sql::{Mode, register};
use rusqlite::{Connection, params_from_iter, types::Value};
use serde_json::Value as Json;

fn sql(v: &Json) -> Value {
    match v {
        Json::Null => Value::Null,
        Json::Number(n) => Value::Real(n.as_f64().unwrap()),
        Json::String(s) => Value::Text(s.clone()),
        _ if v["type"] == "Buffer" => {
            Value::Blob(serde_json::from_value(v["data"].clone()).unwrap())
        }
        _ => panic!("{v}"),
    }
}

#[test]
fn node_corpus() -> rusqlite::Result<()> {
    let db = Connection::open_in_memory()?;
    let import = Connection::open_in_memory()?;
    register(&db, Mode::Main)?;
    register(&import, Mode::Import)?;
    let corpus: Json = serde_json::from_str(include_str!("../fixtures/sql.json")).unwrap();
    let mut failures = vec![];
    for (name, cases) in corpus.as_object().unwrap() {
        let (conn, function) = match name.strip_prefix("import.") {
            Some(f) => (&import, f),
            None => (&db, name.as_str()),
        };
        let cases = cases.as_array().unwrap();
        let parameters = vec!["?"; cases[0][0].as_array().unwrap().len()].join(",");
        let mut stmt = conn.prepare(&format!("SELECT {function}({parameters})"))?;
        for (i, case) in cases.iter().enumerate() {
            let args = case[0].as_array().unwrap().iter().map(sql);
            let result = stmt.query_row(params_from_iter(args), |r| r.get::<_, Value>(0));
            let expected = &case[1];
            let ok = if expected["error"] == true {
                result.is_err()
            } else {
                result.as_ref().ok() == Some(&sql(expected))
            };
            if !ok {
                failures.push(format!("{name}[{i}] {case}: {result:?}"))
            }
        }
        println!("{name} {}", cases.len());
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

// Тот же снимок у скриптов: tests/duplicate-keys-parity.test.js. Разошлись ключи — старая база пропустит дубль.
#[test]
fn duplicate_keys_golden() -> rusqlite::Result<()> {
    let db = Connection::open_in_memory()?;
    register(&db, Mode::Main)?;
    let golden: Json =
        serde_json::from_str(include_str!("../../../../tests/duplicate-keys-golden.json")).unwrap();
    let golden = golden.as_array().unwrap();
    assert_eq!(golden.len(), 46);
    for example in golden {
        let (raw, keys) = (example["raw"].as_str().unwrap(), &example["keys"]);
        let list = |sql: &str| -> Json {
            serde_json::from_str(&db.query_row(sql, [raw], |r| r.get::<_, String>(0)).unwrap())
                .unwrap()
        };
        let text = |f: &str| {
            db.query_row(&format!("SELECT {f}(?)"), [raw], |r| r.get::<_, String>(0))
                .unwrap()
        };
        // Повтор одного ключа в записи не хранится.
        let expected = |kind: &str| {
            let mut out: Vec<String> = vec![];
            for key in keys[kind].as_array().unwrap() {
                let key = format!("{kind}:{}", key.as_str().unwrap());
                if !out.contains(&key) {
                    out.push(key);
                }
            }
            Json::from(out)
        };
        assert_eq!(
            list("SELECT dup_keys('contact',?,NULL,NULL,NULL)"),
            expected("phone"),
            "{raw}"
        );
        assert_eq!(
            list("SELECT dup_keys('contact',NULL,NULL,?,NULL)"),
            expected("email"),
            "{raw}"
        );
        let site = keys["site"].as_str().unwrap();
        let site = (!site.is_empty()).then(|| format!("site:{site}"));
        assert_eq!(
            list("SELECT dup_keys('company',NULL,NULL,NULL,?)"),
            Json::from(site.into_iter().collect::<Vec<_>>()),
            "{raw}"
        );
        for name in ["person", "inn", "company"] {
            assert_eq!(text(&format!("dup_{name}")), keys[name], "{name}: {raw}");
        }
        // Числа функции SQL отдают дробными, как Node.
        let field: f64 = db.query_row("SELECT dup_inn_field(?)", [raw], |r| r.get(0))?;
        assert_eq!(Some(field), keys["inn_field"].as_f64(), "{raw}");
    }
    Ok(())
}
