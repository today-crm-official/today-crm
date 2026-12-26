//! Свой скин сотрудника: проверка скина (src/skins/skin-check.ts), разбор тела загрузки
//! и строки user_skins. Картинки
//! пересохраняет и кладёт на диск today-crm-server.
//!
//! Скин приходит в JSON и уходит в ответ и в базу через JSON.stringify.
use crate::{
    access::{Policy, route::Declaration, route::Denial},
    auth::{self, JsonResponse, Principal},
    response::{error, forbidden, json_bytes},
};
use http::{HeaderMap, Method};
use rusqlite::{Connection, OptionalExtension, Result, params};
use serde_json::{Map, Value};
use std::ops::Range;

const MANIFEST_MAX: usize = 64 * 1024;
const PNG_MAX: usize = 1024 * 1024;
const BACKDROP_MAX: usize = 2 * 1024 * 1024;
const BUNDLE_MAX: usize = 10 * 1024 * 1024;
/// express.raw({ limit: BODY_MAX }): 4 байта длины, опись и картинки.
pub const BODY_MAX: usize = BUNDLE_MAX + MANIFEST_MAX + 4;
const FILES_MAX: usize = 16;

pub const BUSY: &str = "Скин ещё загружается";
pub const BAD_IMAGE: &str = "Картинка скина повреждена или слишком большая";
pub const NOT_FOUND: &str = "Файл не найден";
/// Обработчик ошибок Express знает этот адрес только без косой черты в конце.
pub const TOO_LARGE: &str = "Скин с картинками больше 10 МБ";
const BROKEN: &str = "Файл скина повреждён";

const COLOR_TOKENS: [&str; 47] = [
    "--text",
    "--muted",
    "--text-inverse",
    "--accent",
    "--accent-hover",
    "--accent-line",
    "--accent-soft",
    "--success",
    "--success-hover",
    "--success-line",
    "--success-soft",
    "--danger",
    "--danger-line",
    "--danger-soft",
    "--warning",
    "--warning-strong",
    "--warning-line",
    "--warning-soft",
    "--brand",
    "--today",
    "--surface",
    "--line",
    "--bg-soft",
    "--page-bg",
    "--overlay",
    "--overlay-strong",
    "--dark-side",
    "--dark-hero",
    "--dark-line",
    "--dark-text",
    "--dark-muted",
    "--inverse-soft",
    "--chart-1",
    "--chart-2",
    "--chart-3",
    "--chart-4",
    "--chart-5",
    "--chart-6",
    "--chart-7",
    "--chart-8",
    "--chart-9",
    "--chart-10",
    "--badge-ok",
    "--badge-late",
    "--badge-none",
    "--badge-text",
    "--badge-none-text",
];
const SHADOW_TOKENS: [&str; 7] = [
    "--shadow-sm",
    "--shadow-md",
    "--shadow-lg",
    "--bevel-out",
    "--bevel-in",
    "--glow",
    "--badge-glow",
];
const GRADIENT_TOKEN: &str = "--select-fill";
const LENGTH_TOKEN: &str = "--radius";
const FONTS: [&str; 6] = ["default", "tahoma", "mono", "rounded", "serif", "condensed"];
const NAV_ICONS: [&str; 6] = ["deals", "tasks", "search", "lists", "reports", "settings"];
const EFFECT_TYPES: [&str; 2] = ["fall", "sparkle"];
const SHAPES: [&str; 5] = ["snow", "heart", "bill", "star", "dot"];
const READABLE: [(&str, &str); 5] = [
    ("--text", "--surface"),
    ("--text", "--page-bg"),
    ("--dark-text", "--dark-side"),
    ("--dark-text", "--dark-hero"),
    ("--text-inverse", "--accent"),
];

fn utf16(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

fn trim(s: &str) -> &str {
    s.trim_matches(crate::space)
}

// /^[a-z0-9-]{1,40}\.(png|jpg)$/
fn named(value: &str, ext: &str) -> bool {
    value.strip_suffix(ext).is_some_and(|stem| {
        (1..=40).contains(&stem.len())
            && stem
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}
pub fn image_name(value: &str) -> bool {
    named(value, ".png")
}
pub fn backdrop_name(value: &str) -> bool {
    named(value, ".jpg")
}
fn image_value(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str).is_some_and(image_name)
}

// Вид картинки — по первым байтам.
fn image_kind(b: &[u8]) -> Option<&'static str> {
    if b.len() < 12 {
        return None;
    }
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("png");
    }
    b.starts_with(&[0xff, 0xd8, 0xff]).then_some("jpeg")
}

// Object.entries: сначала целочисленные ключи по возрастанию, затем остальные по порядку.
fn entries(map: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let index = |k: &str| {
        k.parse::<u32>()
            .ok()
            .filter(|n| *n != u32::MAX && n.to_string() == k)
    };
    let mut all: Vec<_> = map.iter().collect();
    all.sort_by_key(|(k, _)| index(k).map_or((1, 0), |n| (0, n)));
    all
}

fn get<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    v?.as_object()?.get(key)
}

// null и undefined для `!= null`.
fn present(v: Option<&Value>) -> bool {
    !matches!(v, None | Some(Value::Null))
}

fn integer(v: Option<&Value>) -> Option<f64> {
    v?.as_f64().filter(|n| n.fract() == 0.)
}

fn num(v: Option<&Value>, min: f64, max: f64) -> bool {
    v.and_then(Value::as_f64)
        .is_some_and(|n| n >= min && n <= max)
}

// text(): строка не длиннее max после trim, иначе пусто.
fn text(v: Option<&Value>, max: usize) -> String {
    v.and_then(Value::as_str)
        .map(trim)
        .filter(|s| utf16(s) <= max)
        .unwrap_or_default()
        .to_owned()
}

fn hex(s: &str, lens: &[usize]) -> bool {
    lens.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_color(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .and_then(|s| s.strip_prefix('#'))
        .is_some_and(|h| hex(h, &[3, 4, 6, 8]))
}

// (?:0|-?\d{1,2}px)
fn px(s: &str) -> bool {
    if s == "0" {
        return true;
    }
    let s = s.strip_prefix('-').unwrap_or(s);
    s.strip_suffix("px")
        .is_some_and(|d| (1..=2).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()))
}

// SHADOW_PART с флагом i: регистр букв ASCII не важен, другие знаки не подходят.
fn shadow_part(part: &str) -> bool {
    let lower = part.to_ascii_lowercase();
    let rest = lower.strip_prefix("inset ").unwrap_or(&lower);
    let words: Vec<&str> = rest.split(' ').collect();
    let Some((color, sizes)) = words.split_last() else {
        return false;
    };
    (2..=4).contains(&sizes.len())
        && sizes.iter().all(|s| px(s))
        && color
            .strip_prefix('#')
            .is_some_and(|h| hex(h, &[3, 4, 6, 8]))
}

fn is_shadow(v: Option<&Value>) -> bool {
    let Some(s) = v.and_then(Value::as_str) else {
        return false;
    };
    s == "none"
        || (utf16(s) <= 200
            && s.split(',').count() <= 4
            && s.split(',').all(|part| shadow_part(trim(part))))
}

fn gradient(v: Option<&Value>) -> Option<String> {
    let angle = integer(get(v, "angle")).filter(|a| (0. ..=360.).contains(a))?;
    let stops = get(v, "stops")?.as_array()?;
    if !(2..=4).contains(&stops.len()) || !stops.iter().all(|s| is_color(Some(s))) {
        return None;
    }
    let stops: Vec<&str> = stops.iter().filter_map(Value::as_str).collect();
    Some(format!(
        "linear-gradient({}deg, {})",
        angle as i64,
        stops.join(", ")
    ))
}

fn is_radius(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .and_then(|s| s.strip_suffix("px"))
        .is_some_and(|d| {
            (d.len() == 1 && d.as_bytes()[0].is_ascii_digit()) || matches!(d, "10" | "11" | "12")
        })
}

// Светлота по WCAG. Значения pow для 256 уровней канала сверены с V8.
fn luminance(color: &str) -> f64 {
    let mut h = color[1..].to_owned();
    if h.len() <= 4 {
        h = h[..3].chars().flat_map(|c| [c, c]).collect();
    }
    let channel = |i: usize| {
        let c = f64::from(u8::from_str_radix(&h[i..i + 2], 16).unwrap_or(0)) / 255.;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(0) + 0.7152 * channel(2) + 0.0722 * channel(4)
}

fn contrast(a: &str, b: &str) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    let (hi, lo) = if x >= y { (x, y) } else { (y, x) };
    (hi + 0.05) / (lo + 0.05)
}

// authorLink: крейт url следует тому же WHATWG URL, что и new URL в Node.
fn author_link(v: &Value) -> Option<String> {
    let raw = v.as_str().filter(|s| utf16(s) <= 200)?;
    match url::Url::parse(trim(raw)) {
        Ok(u)
            if u.scheme() == "https"
                && u.username().is_empty()
                && u.password().is_none_or(str::is_empty)
                && u.host_str().is_some_and(|h| h.contains('.')) =>
        {
            Some(u.as_str().to_owned())
        }
        _ => None,
    }
}

// ToPropertyKey значения из JSON: массив — join(','), объект — «[object Object]».
// Объект со своим toString в V8 бросает TypeError. None — такого ключа нет.
fn js_key(v: &Value) -> Option<String> {
    Some(match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => ryu_js::Buffer::new()
            .format(n.as_f64().unwrap_or(f64::NAN))
            .to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(match item {
                    Value::Null => String::new(),
                    other => js_key(other)?,
                });
            }
            out.join(",")
        }
        Value::Object(map) if map.contains_key("toString") => return None,
        Value::Object(_) => "[object Object]".into(),
    })
}

pub enum Check {
    Ok(Value),
    Errors(Vec<String>),
}

/// checkSkin: проверенный скин с полями в порядке Node или список ошибок.
pub fn check(raw: Option<&Value>) -> Check {
    let Some(raw @ Value::Object(_)) = raw else {
        return Check::Errors(vec!["Не скин".into()]);
    };
    let field = |key: &str| get(Some(raw), key);
    let mut errors: Vec<String> = Vec::new();
    if field("format").and_then(Value::as_f64) != Some(1.) {
        errors.push("Формат скина: нужен 1".into());
    }
    let name = text(field("name"), 40);
    if name.is_empty() {
        errors.push("Нет названия".into());
    }
    let mut skin = Map::new();
    skin.insert("format".into(), 1.into());
    skin.insert("name".into(), name.into());
    skin.insert("author".into(), text(field("author"), 60).into());
    skin.insert("authorUrl".into(), "".into());
    let dark = field("base").and_then(Value::as_str) == Some("dark");
    skin.insert("base".into(), if dark { "dark" } else { "light" }.into());
    let mut tokens = Map::new();
    let mut icons = Map::new();
    let mut font = Value::from("default");
    let (mut logo, mut backdrop) = (String::new(), String::new());
    let mut secret = Value::Null;
    let mut effects = Vec::new();

    let empty = Map::new();
    let raw_tokens = field("tokens").and_then(Value::as_object).unwrap_or(&empty);
    for (key, value) in entries(raw_tokens) {
        let color = COLOR_TOKENS.contains(&key.as_str());
        let shadow = SHADOW_TOKENS.contains(&key.as_str());
        if !color && !shadow && key != GRADIENT_TOKEN && key != LENGTH_TOKEN {
            let shown = if utf16(key) > 40 {
                "с длинным именем"
            } else {
                key
            };
            errors.push(format!("Токен {shown} скину менять нельзя"));
            continue;
        }
        if key == GRADIENT_TOKEN {
            match gradient(Some(value)) {
                Some(css) => {
                    tokens.insert(key.clone(), css.into());
                }
                None => errors.push(format!("Неверное значение {key}")),
            }
            continue;
        }
        let good = if color {
            is_color(Some(value))
        } else if shadow {
            is_shadow(Some(value))
                && !(key == "--glow" && value.as_str().is_some_and(|s| s.contains("inset")))
        } else {
            is_radius(Some(value))
        };
        if good {
            tokens.insert(key.clone(), value.clone());
        } else {
            errors.push(format!("Неверное значение {key}"));
        }
    }
    let url = field("authorUrl");
    if present(url) && url.and_then(Value::as_str) != Some("") {
        match author_link(url.unwrap_or(&Value::Null)) {
            Some(href) => {
                skin.insert("authorUrl".into(), href.into());
            }
            None => errors.push("Ссылка автора: адрес https:// до 200 знаков".into()),
        }
    }
    if present(field("logo")) {
        if image_value(field("logo")) {
            logo = field("logo")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into();
        } else {
            errors.push("Логотип: картинка PNG из папки скина".into());
        }
    }
    if present(field("secret")) {
        let s = field("secret");
        let said = get(s, "text")
            .and_then(Value::as_str)
            .map(trim)
            .unwrap_or_default();
        let hovers = integer(get(s, "hovers")).filter(|h| (2. ..=50.).contains(h));
        if hovers.is_some() && !said.is_empty() && utf16(said) <= 80 {
            let mut out = Map::new();
            out.insert(
                "hovers".into(),
                get(s, "hovers").cloned().unwrap_or_default(),
            );
            out.insert("text".into(), said.into());
            secret = Value::Object(out);
        } else {
            errors.push("Пасхалка: от 2 до 50 наведений и текст до 80 знаков".into());
        }
    }
    if present(field("icons")) {
        match field("icons").and_then(Value::as_object) {
            None => errors.push("Значки: список «раздел → картинка»".into()),
            Some(raw_icons) => {
                for (key, file) in entries(raw_icons) {
                    let known = NAV_ICONS.contains(&key.as_str());
                    if known && image_value(Some(file)) {
                        icons.insert(key.clone(), file.clone());
                    } else {
                        let shown = if known {
                            key
                        } else {
                            "неизвестного раздела"
                        };
                        errors.push(format!("Значок {shown}: картинка PNG из папки скина"));
                    }
                }
            }
        }
    }
    if present(field("backdrop")) {
        match field("backdrop")
            .and_then(Value::as_str)
            .filter(|s| backdrop_name(s))
        {
            Some(b) => backdrop = b.into(),
            None => errors.push("Подложка: фото JPEG из папки скина".into()),
        }
    }
    if let Some(raw_font) = field("font").filter(|v| !v.is_null()) {
        if js_key(raw_font).is_some_and(|key| FONTS.contains(&key.as_str())) {
            font = raw_font.clone();
        } else {
            errors.push("Шрифт не из списка".into());
        }
    }
    let raw_effects = field("effects").and_then(Value::as_array);
    let raw_effects = raw_effects.map_or(&[][..], Vec::as_slice);
    if raw_effects.len() > 2 {
        errors.push("Эффектов больше двух".into());
    }
    for effect in raw_effects.iter().take(2) {
        let e = Some(effect);
        let colors = get(e, "colors").and_then(Value::as_array);
        let colors = colors.map_or(&[][..], Vec::as_slice);
        let kind = get(e, "type").and_then(Value::as_str);
        let shape = get(e, "shape").and_then(Value::as_str);
        let wind = get(e, "wind").filter(|w| !w.is_null());
        let ok = kind.is_some_and(|k| EFFECT_TYPES.contains(&k))
            && shape.is_some_and(|s| SHAPES.contains(&s))
            && num(get(e, "count"), 1., 80.)
            && num(get(e, "speed"), 0.2, 3.)
            && num(get(e, "size"), 4., 40.)
            && (wind.is_none() || num(wind, -1., 1.))
            && (1..=4).contains(&colors.len())
            && colors.iter().all(|c| is_color(Some(c)));
        if !ok {
            errors.push("Неверный эффект".into());
            continue;
        }
        let count = get(e, "count").and_then(Value::as_f64).unwrap_or_default();
        // Math.round: половина — вверх.
        let rounded = (count + 0.5).floor();
        let mut out = Map::new();
        out.insert("type".into(), kind.unwrap_or_default().into());
        out.insert("shape".into(), shape.unwrap_or_default().into());
        out.insert("count".into(), rounded.into());
        out.insert("speed".into(), get(e, "speed").cloned().unwrap_or_default());
        out.insert("size".into(), get(e, "size").cloned().unwrap_or_default());
        out.insert("wind".into(), wind.cloned().unwrap_or_else(|| 0.into()));
        out.insert("colors".into(), Value::Array(colors.to_vec()));
        effects.push(Value::Object(out));
    }
    for (fg, bg) in READABLE {
        let a = tokens.get(fg).and_then(Value::as_str);
        let b = tokens.get(bg).and_then(Value::as_str);
        if let (Some(a), Some(b)) = (a, b)
            && utf16(a) <= 7
            && utf16(b) <= 7
            && contrast(a, b) < 3.
        {
            errors.push(format!("Не читается: {fg} на {bg}"));
        }
    }
    if !errors.is_empty() {
        return Check::Errors(errors);
    }
    skin.insert("tokens".into(), Value::Object(tokens));
    skin.insert("font".into(), font);
    skin.insert("logo".into(), logo.into());
    skin.insert("backdrop".into(), backdrop.into());
    skin.insert("icons".into(), Value::Object(icons));
    skin.insert("secret".into(), secret);
    skin.insert("effects".into(), Value::Array(effects));
    Check::Ok(Value::Object(skin))
}

/// Проверенный скин и картинки, на которые он ссылается: имя и место в теле.
pub struct Bundle {
    pub skin: Value,
    pub files: Vec<(String, Range<usize>)>,
}

pub enum Read {
    Bundle(Bundle),
    Bad(String),
}

/// readSkinBundle: [4 байта — длина описи][опись JSON][байты файлов подряд].
pub fn read(body: &[u8]) -> Read {
    let bad = |m: &str| Read::Bad(m.to_owned());
    if body.len() < 4 {
        return bad("Пришёл пустой файл скина");
    }
    if body.len() > BODY_MAX {
        return bad(TOO_LARGE);
    }
    let size = u32::from_be_bytes([body[0], body[1], body[2], body[3]]) as usize;
    if size == 0 || size > MANIFEST_MAX || 4 + size > body.len() {
        return bad(BROKEN);
    }
    let Some(manifest) = crate::json::parse(&body[4..4 + size]) else {
        return bad(BROKEN);
    };
    let files = match manifest.get("files").and_then(Value::as_array) {
        Some(f) if manifest.is_object() && f.len() <= FILES_MAX => f,
        _ => return bad(BROKEN),
    };
    let skin = match check(manifest.get("skin")) {
        Check::Ok(skin) => skin,
        Check::Errors(errors) => return Read::Bad(errors[..errors.len().min(5)].join("; ")),
    };
    let mut parts: Vec<(String, Range<usize>)> = Vec::new();
    let mut at = 4 + size;
    for file in files {
        let name = get(Some(file), "name").and_then(Value::as_str);
        let Some(name) = name.filter(|n| image_name(n) || backdrop_name(n)) else {
            return bad(BROKEN);
        };
        if parts.iter().any(|(n, _)| n == name) {
            return bad(BROKEN);
        }
        let Some(len) = integer(get(Some(file), "size")) else {
            return bad(BROKEN);
        };
        if len < 1. || at as f64 + len > body.len() as f64 {
            return bad(BROKEN);
        }
        let len = len as usize;
        parts.push((name.to_owned(), at..at + len));
        at += len;
    }
    if at != body.len() {
        return bad(BROKEN);
    }
    let mut wanted: Vec<String> = Vec::new();
    let logo = skin["logo"].as_str().unwrap_or_default();
    let backdrop = skin["backdrop"].as_str().unwrap_or_default();
    let icons = skin["icons"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values());
    for name in std::iter::once(logo)
        .chain(icons.filter_map(Value::as_str))
        .chain(std::iter::once(backdrop))
    {
        if !name.is_empty() && !wanted.iter().any(|w| w == name) {
            wanted.push(name.to_owned());
        }
    }
    let mut out = Vec::with_capacity(wanted.len());
    for name in wanted {
        let Some((_, range)) = parts.iter().find(|(n, _)| *n == name) else {
            return Read::Bad(format!(
                "Нет картинки {name}: положите её рядом с файлом скина"
            ));
        };
        let bytes = &body[range.clone()];
        let png = image_name(&name);
        if image_kind(bytes) != Some(if png { "png" } else { "jpeg" }) {
            return Read::Bad(if png {
                format!("{name}: нужна картинка PNG")
            } else {
                format!("{name}: подложка — фото JPEG")
            });
        }
        if bytes.len() > if png { PNG_MAX } else { BACKDROP_MAX } {
            return Read::Bad(if png {
                format!("{name}: картинка больше 1 МБ")
            } else {
                format!("{name}: подложка больше 2 МБ")
            });
        }
        out.push((name, range.clone()));
    }
    Read::Bundle(Bundle { skin, files: out })
}

/// signedIn для записи скина: вход сотрудника; гостю запись закрыта.
pub fn admit(
    db: &Connection,
    headers: &HeaderMap,
    path: &str,
    ip: &str,
    method: &Method,
) -> Result<std::result::Result<i64, JsonResponse>> {
    let principal = match auth::authenticate(db, headers, path, ip, auth::Route::SignedIn)?.outcome
    {
        Ok(p) => p,
        Err(r) => return Ok(Err(r)),
    };
    let policy = Policy::load(db, &principal)?;
    let route = Declaration::signed_in().with_handler(());
    Ok(match route.authorize(method, policy.as_ref(), None)? {
        Ok(()) => match principal {
            // Менять скин можно только из браузера, с ключом он лишь читается.
            Principal::Employee { via: Some(_), .. } => Err(error(403, auth::manage::BROWSER)),
            Principal::Employee { user, .. } => Ok(user.id),
            _ => Err(forbidden()),
        },
        Err(Denial::BrowserOnly) => Err(error(403, auth::manage::BROWSER)),
        Err(_) => Err(forbidden()),
    })
}

// Object.values(JSON.parse(files_json)): имена файлов на диске. Испорченная строка —
// ошибка, как исключение в транзакции Node.
fn stored_names(row: Option<String>) -> Result<Vec<String>> {
    let Some(raw) = row else {
        return Ok(Vec::new());
    };
    let value = crate::json::stored(&raw)?;
    Ok(match value {
        Value::Null => return Err(rusqlite::Error::InvalidQuery),
        Value::Object(map) => map
            .values()
            .filter_map(Value::as_str)
            .map(Into::into)
            .collect(),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(Into::into)
            .collect(),
        _ => Vec::new(),
    })
}

fn files_json(db: &Connection, user: i64) -> Result<Option<String>> {
    db.prepare_cached("SELECT files_json FROM user_skins WHERE user_id=?")?
        .query_row([user], |r| r.get(0))
        .optional()
}

/// Замена скина в одной транзакции с чтением прежнего: ответ — прежние файлы.
pub fn save(
    db: &Connection,
    user: i64,
    skin: &Value,
    stored: &[(String, String)],
) -> Result<Vec<String>> {
    let old = stored_names(files_json(db, user)?)?;
    let files: Map<String, Value> = stored
        .iter()
        .map(|(name, file)| (name.clone(), Value::from(file.as_str())))
        .collect();
    db.prepare_cached(
        "INSERT INTO user_skins (user_id, skin_json, files_json, updated_at) VALUES (?,?,?,CURRENT_TIMESTAMP)
         ON CONFLICT(user_id) DO UPDATE SET skin_json=excluded.skin_json, files_json=excluded.files_json,
         updated_at=excluded.updated_at",
    )?
    .execute(params![
        user,
        String::from_utf8(json_bytes(skin)).unwrap_or_default(),
        String::from_utf8(json_bytes(&files)).unwrap_or_default()
    ])?;
    Ok(old)
}

/// Удаление скина; включённый свой скин сотрудник меняет на свою тему.
pub fn delete(db: &Connection, user: i64) -> Result<Vec<String>> {
    let old = stored_names(files_json(db, user)?)?;
    db.prepare_cached("DELETE FROM user_skins WHERE user_id=?")?
        .execute([user])?;
    db.prepare_cached("UPDATE users SET skin='' WHERE id=? AND skin='custom'")?
        .execute([user])?;
    Ok(old)
}

/// Файл картинки своего скина.
pub enum File {
    Found(String),
    Missing,
}
pub fn file(db: &Connection, user: i64, name: &str) -> Result<File> {
    if !(image_name(name) || backdrop_name(name)) {
        return Ok(File::Missing);
    }
    let Some(raw) = files_json(db, user)? else {
        return Ok(File::Missing);
    };
    // Имена пишет только сервер (save). Чужое имя с путём означает правку базы руками, такого файла у скина нет.
    let value = serde_json::from_str::<Value>(&raw).unwrap_or_default();
    Ok(match value.get(name).and_then(Value::as_str) {
        Some(s) if !s.is_empty() && !s.contains(['/', '\\', '\0']) && !s.starts_with('.') => {
            File::Found(s.to_owned())
        }
        _ => File::Missing,
    })
}

/// Ответ { skin }.
pub fn saved(skin: &Value) -> JsonResponse {
    let mut out = Map::new();
    out.insert("skin".into(), skin.clone());
    JsonResponse::new(200, String::from_utf8(json_bytes(&out)).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn errors(raw: Value) -> Vec<String> {
        match check(Some(&raw)) {
            Check::Errors(e) => e,
            _ => vec![],
        }
    }

    #[test]
    fn checks_like_node() {
        let base = json!({"format": 1, "name": " Ночь ", "tokens": {"--text": "#fff", "--surface": "#000"}});
        let Check::Ok(skin) = check(Some(&base)) else {
            panic!("скин не прошёл");
        };
        assert_eq!(
            String::from_utf8(json_bytes(&skin)).unwrap(),
            r##"{"format":1,"name":"Ночь","author":"","authorUrl":"","base":"light","tokens":{"--text":"#fff","--surface":"#000"},"font":"default","logo":"","backdrop":"","icons":{},"secret":null,"effects":[]}"##
        );
        assert_eq!(errors(json!([])), ["Не скин"]);
        assert_eq!(
            errors(json!({"format": 1, "name": "a", "tokens": {"b": 1, "2": 1, "1": 1}})),
            [
                "Токен 1 скину менять нельзя",
                "Токен 2 скину менять нельзя",
                "Токен b скину менять нельзя"
            ]
        );
        assert_eq!(
            errors(
                json!({"format": 1, "name": "a", "tokens": {"--text": "#777", "--surface": "#888"}})
            ),
            ["Не читается: --text на --surface"]
        );
        assert!(shadow_part("INSET 1PX -2px 3px #ABC"));
        assert!(!shadow_part("inſet 1px 2px #abc"));
        assert!(!shadow_part("1px #abc"));
        // Шрифт-массив Node принимает и хранит как есть.
        let Check::Ok(skin) = check(Some(&json!({"format": 1, "name": "a", "font": [["mono"]]})))
        else {
            panic!("шрифт-массив");
        };
        assert_eq!(skin["font"], json!([["mono"]]));
        assert_eq!(
            errors(json!({"format": 1, "name": "a", "font": {"toString": 1}})),
            ["Шрифт не из списка"]
        );
        let Check::Ok(skin) = check(Some(&json!({"format": 1.0, "name": "a", "effects": [
            {"type": "fall", "shape": "dot", "count": 2.5, "speed": 1, "size": 4, "wind": -0.0, "colors": ["#fff"]}
        ]}))) else {
            panic!("эффект");
        };
        assert_eq!(
            String::from_utf8(json_bytes(&skin["effects"])).unwrap(),
            r##"[{"type":"fall","shape":"dot","count":3,"speed":1,"size":4,"wind":0,"colors":["#fff"]}]"##
        );
        assert_eq!(
            gradient(Some(&json!({"angle": 90.0, "stops": ["#fff", "#000"]}))).as_deref(),
            Some("linear-gradient(90deg, #fff, #000)")
        );
        assert!(author_link(&json!(" https://a.b/x ")).as_deref() == Some("https://a.b/x"));
        assert_eq!(author_link(&json!("https://u@a.b")), None);
        assert_eq!(author_link(&json!("https://localhost")), None);
    }
}
