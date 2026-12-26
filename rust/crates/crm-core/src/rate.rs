//! Общие корзины запросов и чтение настроек лимитов.
use hashlink::LinkedHashMap;
use std::{
    env,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy)]
struct Limit {
    burst: f64,
    rps: f64,
}
struct Bucket {
    at: i64,
    tokens: f64,
}
struct State {
    normal: Limit,
    bridge: Limit,
    buckets: LinkedHashMap<String, Bucket>,
}

pub fn setting(key: &str, fallback: f64) -> f64 {
    number(&env::var(key).unwrap_or_default(), fallback)
}

fn number(value: &str, fallback: f64) -> f64 {
    let v = value.trim_matches(crate::space);
    // Прежний сервер разбирал настройку через Number: дробные и 0x… тоже подходят.
    let parsed = match v.get(..2) {
        Some("0x" | "0X") => u64::from_str_radix(&v[2..], 16).ok().map(|n| n as f64),
        Some("0o" | "0O") => u64::from_str_radix(&v[2..], 8).ok().map(|n| n as f64),
        Some("0b" | "0B") => u64::from_str_radix(&v[2..], 2).ok().map(|n| n as f64),
        _ => v.parse::<f64>().ok(),
    };
    parsed
        .filter(|n| n.is_finite() && *n > 0.)
        .unwrap_or(fallback)
}

impl State {
    fn limit(&self, key: &str) -> Limit {
        if key.starts_with("ip:") || key.starts_with("mcp:") {
            Limit {
                burst: self.normal.burst * 3.,
                rps: self.normal.rps * 3.,
            }
        } else if key.starts_with("comms:") {
            self.bridge
        } else {
            self.normal
        }
    }

    fn take(&mut self, key: &str, now: i64) -> f64 {
        let Limit { burst, rps } = self.limit(key);
        // Как Map.delete + Map.set в Node, отказ тоже продлевает жизнь записи.
        if !self.buckets.contains_key(key) {
            if self.buckets.len() == 50_000 {
                self.buckets.pop_front();
            }
            self.buckets.insert(
                key.to_owned(),
                Bucket {
                    at: now,
                    tokens: burst,
                },
            );
        }
        let bucket = self.buckets.to_back(key).unwrap();
        bucket.tokens = burst.min(bucket.tokens + ((now - bucket.at) as f64 / 1000.) * rps);
        bucket.at = now;
        if bucket.tokens >= 1. {
            bucket.tokens -= 1.;
            0.
        } else {
            ((1. - bucket.tokens) / rps).ceil()
        }
    }
}

#[derive(Clone)]
pub struct Limiter(Option<Arc<Mutex<State>>>);

impl Limiter {
    pub fn from_env() -> Self {
        Self::configured(|key| env::var(key).unwrap_or_default())
    }
    fn configured(get: impl Fn(&str) -> String) -> Self {
        let mode = get("RATE_LIMIT");
        if mode == "off" || (mode.is_empty() && get("NODE_ENV") == "test") {
            return Self(None);
        }
        let limit = |prefix: &str| Limit {
            burst: number(&get(&format!("{prefix}_BURST")), 30.),
            rps: number(&get(&format!("{prefix}_RPS")), 10.),
        };
        Self(Some(Arc::new(Mutex::new(State {
            normal: limit("RATE_LIMIT"),
            bridge: limit("COMMS_RATE"),
            buckets: LinkedHashMap::new(),
        }))))
    }
    pub fn enabled(&self) -> bool {
        self.0.is_some()
    }

    /// Ноль разрешает запрос. Остальные значения — Retry-After в секундах.
    pub fn take(&self, key: &str) -> f64 {
        let Some(state) = &self.0 else { return 0. };
        let mut state = state.lock().unwrap();
        state.take(key, now_ms())
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refill_and_separate_bursts() {
        let limiter = Limiter::configured(|k| {
            match k {
                "RATE_LIMIT_RPS" => "0.4",
                "RATE_LIMIT_BURST" => "1",
                "COMMS_RATE_BURST" => "2",
                _ => "",
            }
            .into()
        });
        let mut state = limiter.0.as_ref().unwrap().lock().unwrap();
        for key in ["s:123", "k:5", "u:1"] {
            assert_eq!(state.take(key, 10), 0.);
            assert_eq!(state.take(key, 10), 3.);
            assert_eq!(state.take(key, 1510), 1.);
            assert_eq!(state.take(key, 2510), 0.);
        }
        for key in ["ip:1", "mcp:u:1", "mcp:k:5"] {
            for _ in 0..3 {
                assert_eq!(state.take(key, 0), 0.);
            }
            assert_eq!(state.take(key, 0), 1.);
            assert_eq!(state.take(key, 834), 0.);
        }
        for _ in 0..2 {
            assert_eq!(state.take("comms:5", 0), 0.);
        }
        assert_eq!(state.take("comms:5", 0), 1.);
        assert_eq!(state.take("comms:5", 100), 0.);
    }
    #[test]
    fn disabled_and_invalid_settings() {
        for (mode, env, enabled) in [
            ("", "test", false),
            ("off", "production", false),
            ("on", "test", true),
            ("", "", true),
        ] {
            let l = Limiter::configured(|key| {
                match key {
                    "RATE_LIMIT" => mode,
                    "NODE_ENV" => env,
                    _ => "bad",
                }
                .into()
            });
            assert_eq!(l.enabled(), enabled);
        }
        for bad in ["", "-2", "0", "2ms", "NaN", "Infinity"] {
            assert_eq!(number(bad, 10.), 10.);
        }
    }
    #[test]
    fn evict_least_recently_used() {
        let limiter = Limiter::configured(|_| String::new());
        let mut state = limiter.0.as_ref().unwrap().lock().unwrap();
        for n in 0..50_000 {
            state.take(&n.to_string(), 0);
        }
        state.take("0", 1);
        state.take("next", 1);
        assert!(state.buckets.contains_key("0"));
        assert!(!state.buckets.contains_key("1"));
        assert_eq!(state.buckets.len(), 50_000);
    }
}
