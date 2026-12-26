//! Папка выгрузки. Списки разбираются по одной записи: воронка на десятки тысяч сделок
//! целиком в памяти не нужна ни одному шагу.
use super::{Fail, R, stop};
use serde::de::{DeserializeSeed, Deserializer, Error, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::{
    fmt,
    fs::File,
    io::{self, BufReader},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy)]
pub(super) struct Export<'a>(pub &'a Path);

// Один обход: список целиком или список под ключом объекта (примечания по видам записей).
struct Walk<'a, F> {
    key: Option<&'a str>,
    each: &'a mut F,
    fail: &'a mut Option<Fail>,
}

impl<'de, F: FnMut(Value) -> R<()>> DeserializeSeed<'de> for Walk<'_, F> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de, F: FnMut(Value) -> R<()>> Visitor<'de> for Walk<'_, F> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.key.is_some() {
            "объект списков"
        } else {
            "список"
        })
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        if self.key.is_some() {
            return Err(A::Error::custom("ожидался объект"));
        }
        while let Some(item) = seq.next_element()? {
            if let Err(e) = (self.each)(item) {
                *self.fail = Some(e);
                return Err(A::Error::custom("остановка"));
            }
        }
        Ok(())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let Some(want) = self.key else {
            return Err(A::Error::custom("ожидался список"));
        };
        while let Some(key) = map.next_key::<String>()? {
            if key == want {
                map.next_value_seed(Walk {
                    key: None,
                    each: &mut *self.each,
                    fail: &mut *self.fail,
                })?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

impl Export<'_> {
    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(format!("{name}.json"))
    }

    fn open(&self, name: &str) -> R<Option<BufReader<File>>> {
        match File::open(self.file(name)) {
            Ok(f) => Ok(Some(BufReader::with_capacity(64 * 1024, f))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    // Файл целиком: только для маленьких (воронка, поля, сотрудники). Нет файла — Null.
    pub fn read(&self, name: &str) -> R<Value> {
        let Some(file) = self.open(name)? else {
            return Ok(Value::Null);
        };
        serde_json::from_reader(file).or_else(|e| broken(name, &e))
    }

    pub fn each(&self, name: &str, each: impl FnMut(Value) -> R<()>) -> R<()> {
        self.walk(name, None, each)
    }
    pub fn each_in(&self, name: &str, key: &str, each: impl FnMut(Value) -> R<()>) -> R<()> {
        self.walk(name, Some(key), each)
    }

    fn walk(&self, name: &str, key: Option<&str>, mut each: impl FnMut(Value) -> R<()>) -> R<()> {
        let Some(file) = self.open(name)? else {
            return Ok(());
        };
        let mut json = serde_json::Deserializer::from_reader(file);
        let mut fail = None;
        let done = Walk {
            key,
            each: &mut each,
            fail: &mut fail,
        }
        .deserialize(&mut json)
        .and_then(|()| json.end());
        match (fail, done) {
            (Some(e), _) => Err(e),
            (None, Err(e)) => broken(name, &e),
            (None, Ok(())) => Ok(()),
        }
    }
}

fn broken<T>(name: &str, e: &serde_json::Error) -> R<T> {
    stop(format!("Файл выгрузки {name}.json не читается: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_are_walked_one_by_one() {
        let dir = std::env::temp_dir().join(format!("crm-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let put = |name: &str, text: &str| {
            std::fs::write(dir.join(format!("{name}.json")), text).unwrap();
        };
        put("leads", "[1, {\"id\": 2}, 3]");
        put(
            "notes",
            r#"{"leads":[1,2],"contacts":[3],"companies":null}"#,
        );
        put("bad", "[1, 2");
        let export = Export(&dir);
        let mut seen = vec![];
        let mut walk = |name: &str, key: Option<&str>| {
            seen.clear();
            let done = export.walk(name, key, |v| {
                seen.push(v.to_string());
                if v == 3 { stop("три") } else { Ok(()) }
            });
            (done.map_err(|e| e.to_string()), seen.join(","))
        };
        assert_eq!(
            walk("leads", None),
            (Err("три".into()), "1,{\"id\":2},3".into())
        );
        assert_eq!(walk("notes", Some("leads")), (Ok(()), "1,2".into()));
        assert_eq!(walk("notes", Some("companies")), (Ok(()), String::new()));
        assert_eq!(walk("absent", None), (Ok(()), String::new()));
        assert!(walk("notes", None).0.is_err());
        assert!(walk("bad", None).0.unwrap_err().contains("bad.json"));
        assert!(export.read("absent").unwrap().is_null());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
