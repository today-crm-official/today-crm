//! Один бюджет неудач для обеих сторон приватного сокета.
use indexmap::IndexMap;
use std::sync::Mutex;

#[derive(Default)]
pub struct Attempts(Mutex<IndexMap<String, Window>>);

#[derive(Clone, Copy)]
struct Window {
    count: u32,
    until: i64,
}

impl Attempts {
    pub fn blocked(&self, key: &str, now: i64) -> i64 {
        let mut map = self.0.lock().unwrap();
        match map.get(key) {
            Some(w) if w.until <= now => {
                map.shift_remove(key);
                0
            }
            Some(w) if w.count >= 20 => w.until,
            _ => 0,
        }
    }

    pub fn clear(&self, key: &str) {
        self.0.lock().unwrap().shift_remove(key);
    }

    pub fn fail(&self, key: &str, now: i64) {
        let mut map = self.0.lock().unwrap();
        let old = map.get(key).copied().filter(|w| w.until > now);
        if map.len() >= 10_000 {
            map.retain(|_, w| w.until > now);
            if map.len() >= 10_000 {
                map.shift_remove_index(0);
            }
        }
        let mut w = old.unwrap_or(Window {
            count: 0,
            until: now + 900_000,
        });
        w.count += 1;
        map.insert(key.into(), w);
    }
}

#[test]
fn separate_windows_and_success() {
    let a = Attempts::default();
    for key in ["mail", "invite:1", "invite-id:1"] {
        for t in 0..20 {
            assert_eq!(a.blocked(key, t), 0);
            a.fail(key, t);
        }
        assert_eq!(a.blocked(key, 899999), 900000);
    }
    a.clear("mail");
    assert_eq!(a.blocked("mail", 20), 0);
    assert_eq!(a.blocked("invite:1", 900000), 0);
    assert_eq!(a.blocked("invite-id:1", 899999), 900000);
}

#[test]
fn bounded_insertion_order() {
    let a = Attempts::default();
    for n in 0..10_000 {
        a.fail(&n.to_string(), n)
    }
    a.fail("other", 900_000);
    let map = a.0.lock().unwrap();
    assert_eq!(map.len(), 10_000);
    assert!(!map.contains_key("0"));
    assert!(map.contains_key("1"));
    drop(map);
    a.fail("another", 900_000);
    let map = a.0.lock().unwrap();
    assert_eq!(map.len(), 10_000);
    assert!(!map.contains_key("1"));
    assert!(map.contains_key("2"));
}
