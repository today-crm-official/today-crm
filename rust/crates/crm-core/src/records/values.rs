use super::*;
use regex::Regex;
use std::sync::LazyLock;
pub(crate) fn js(v: &Value) -> String {
    match v {
        Value::Array(a) => a.iter().map(js).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        _ => stringify(v),
    }
}
// Number(v) в JavaScript; NaN для непригодных значений.
pub(crate) fn number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => *b as i64 as f64,
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::Object(_) => f64::NAN,
        _ => {
            let s = js(v);
            if s.trim_matches(space).is_empty() {
                0.0
            } else {
                crate::query::number(&s).unwrap_or(f64::NAN)
            }
        }
    }
}
pub(crate) fn int(v: &Value) -> Option<i64> {
    if v == true { Some(1) } else { positive(&js(v)) }
}
pub(crate) fn value(v: &Value, max: usize) -> String {
    truncate(text(v).trim_matches(space), max)
}
fn collapse(s: &str) -> String {
    s.split(space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
pub(super) fn phone(v: &Value) -> String {
    format_phone(&value(v, 80))
}
// formatPhone из src/phone-mask.ts: без предела длины, его ставит вызывающий.
pub(crate) fn format_phone(raw: &str) -> String {
    static EXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i) *[,;]? *(?:доб(?:авочный)?|вн(?:утр(?:енний)?)?|ext|x)\.? *:? *([0-9]{1,6})$",
        )
        .unwrap()
    });
    let full = collapse(raw);
    let ext = EXT.captures(&full);
    let main = ext
        .as_ref()
        .map_or(full.as_str(), |m| &full[..m.get(0).unwrap().start()]);
    if !main
        .bytes()
        .all(|c| c.is_ascii_digit() || b" +()-.".contains(&c))
    {
        return full;
    }
    let digits = main
        .chars()
        .filter(char::is_ascii_digit)
        .collect::<String>();
    if main.starts_with('+') && !digits.starts_with('7') {
        return full;
    }
    let d = digits.strip_prefix(['7', '8']).unwrap_or(&digits);
    if d.len() != 10 || !d.starts_with(['3', '4', '8', '9']) {
        return full;
    }
    let suffix = ext.map_or_else(String::new, |m| format!(" доб. {}", &m[1]));
    format!(
        "+7 ({}) {}-{}-{}{suffix}",
        &d[..3],
        &d[3..6],
        &d[6..8],
        &d[8..]
    )
}
pub(super) fn mail(v: &Value, list: bool) -> Option<String> {
    static VALID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[^@]+@[^@.][^@]*\.[^@.]+$").unwrap());
    let s = if list {
        truncate(
            &js(v)
                .split(|c| space(c) || matches!(c, ',' | ';'))
                .filter(|s| !s.is_empty())
                .map(str::to_lowercase)
                .collect::<Vec<_>>()
                .join(", "),
            500,
        )
    } else {
        value(v, 254).replace(space, "").to_lowercase()
    };
    let valid = |s: &str| s.is_empty() || VALID.is_match(s);
    (if list {
        s.split(", ").all(valid)
    } else {
        valid(&s)
    })
    .then_some(s)
}
pub(crate) fn person(b: &Value, old: &Value) -> (String, String, String) {
    if b.get("first_name").is_some() || b.get("last_name").is_some() {
        let first = value(&b["first_name"], 120);
        let last = value(&b["last_name"], 120);
        let reversed = b.get("first_name").is_some()
            && !text(&old["first_name"]).is_empty()
            && !text(&old["last_name"]).is_empty()
            && old["name"] == format!("{} {}", text(&old["last_name"]), text(&old["first_name"]));
        let full = if reversed {
            format!("{last} {first}")
        } else {
            format!("{first} {last}")
        };
        return (full.trim_matches(space).into(), first, last);
    }
    let full = collapse(&value(&b["name"], 255));
    let (first, last) = split_name(&full).unwrap_or_else(|| (full.clone(), String::new()));
    (full, first, last)
}
// Имя и фамилия или None, если словарь не уверен.
pub(crate) fn split_name(full: &str) -> Option<(String, String)> {
    let s = collapse(full);
    static NOT_PERSON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)[@0-9«»"/\\|()\[\]{}:;!?#]| [—–-] |(^| )(ооо|оао|зао|пао|ао|ип|llc|ltd|inc|gmbh)( |$)"#).unwrap()
    });
    static LAST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{L}[\p{L}'’-]*$").unwrap());
    static NAMES: LazyLock<HashSet<&str>> =
        LazyLock::new(|| DICTIONARY.split_whitespace().collect());
    let mut words = s.split(' ').collect::<Vec<_>>();
    if !(2..=3).contains(&words.len()) || NOT_PERSON.is_match(&s) {
        return None;
    }
    let norm = |s: &str| s.to_lowercase().replace('ё', "е");
    let mut hits = words
        .iter()
        .enumerate()
        .filter(|(_, w)| NAMES.contains(norm(w).as_str()));
    let (i, _) = hits.next()?;
    if hits.next().is_some() {
        return None;
    }
    let mut first = words.remove(i).to_owned();
    if let Some(next) = words.get(i) {
        let n = norm(next);
        if n.encode_utf16().count() > 5
            && ["вич", "вна", "ична", "инична", "ьич"]
                .iter()
                .any(|suffix| n.ends_with(suffix))
        {
            if words.len() == 1 {
                return Some((first, next.to_string()));
            }
            first.push(' ');
            first.push_str(words.remove(i));
        }
    }
    (words.len() == 1 && LAST.is_match(words[0])).then(|| (first, words[0].to_owned()))
}

#[test]
fn masks_and_names() {
    assert_eq!(
        split_name("Енютина Анна Петровна"),
        Some(("Анна Петровна".into(), "Енютина".into()))
    );
    assert_eq!(split_name("Анна Иван"), None);
    assert_eq!(
        phone(&json!("8 495 1234567 ext: 12")),
        "+7 (495) 123-45-67 доб. 12"
    );
    assert_eq!(phone(&json!("+48 123")), "+48 123");
    assert_eq!(mail(&json!("a@.example.com"), false), None);
    assert_eq!(
        mail(&json!("A@B.co; C@D.net"), true).unwrap(),
        "a@b.co, c@d.net"
    );
}
// Словари RU и EN, ё приведена к е.
const DICTIONARY:&str="
авдей авдотья аврора агата агафья агнесса агния ада аделина аделя адриан аза азат азалия алан алевтина александр
александра алексей алена алена алеся али алик алина алиса алия алла альберт альбина альфия амир амина анастасия
анатолий ангелина андрей анжела анжелика анна антон антонина анфиса арина аркадий арсен арсений артем артемий артур
архип асель астрид ася афанасий богдан богдана борис бронислава вадим валентин валентина валерий валерия варвара
василий василиса вениамин вера вероника викентий виктор виктория вилен виолетта виталий виталина влад владимир
владислав владислава владлен всеволод вячеслав гавриил галина геннадий георгий герман глафира глеб гордей григорий
гульнара гульшат давид дамир дана данияр даниил данил дарина дарья демид демьян денис диана дина динара дмитрий
добрыня дорофей ева евгений евгения евдокия егор екатерина елена елизавета елисей емельян ераст ермолай есения ефим
жанна захар зарема петр светлана регина рената луиза камила камилла сабина эмма эльза ильмира гельмира севиль асият лусине асланбек юлина зинаида злата зоя иван игнат игорь илья ильдар ильнур инга инна иннокентий ирина ираида карина
кира кирилл клавдия клим константин корней кристина ксения кузьма лада лариса лев леонид леонтий лиана лидия лика
лилиана лилия лина любовь людмила майя макар максим марат маргарита марианна марина мария марк марта мартин матвей мелания
милана милена мирон мирослав мирослава митрофан михаил мурат надежда назар наиль нариман наталия наталья нелли ника
никита никифор николай нина нинель нонна олег оксана олеся ольга оскар павел платон полина прохор радик раиса рамиль
ринат рамзан ренат ринат роберт родион роза роман ростислав руслан рустам савва савелий самуил святослав севастьян
семен серафима сергей снежана софия софья станислав стелла степан стефания таисия тамара тарас татьяна тимофей тимур
тихон ульяна федор фаина филипп фридрих харитон эвелина эдгар эдуард элеонора элина эльвира эльдар эльмира эмилия
эмиль эрик юлиан юлиана юлия юрий ян яна ярослав ярослава
саша маша миша даша паша наташа таня катя галя валя света лена оля аня ира юля женя жора гоша гриша дима вова володя
костя коля толя толик вася ваня петя сережа серега леша алеша леша боря витя слава стас влад рома тоша тема леня
ника лиза настя надя люда люба вера варя соня поля кира рита зоя тома тома марьяна фатима айгуль гузель лейла лейсан

aaron adam adrian alan albert alex alexander alexandra alice alison amanda amy andrea andrew angela ann anna anne
anthony antonio arthur barbara ben benjamin bill bob brian carl carlos carol caroline catherine charles charlotte
chris christian christina christopher claire daniel david diana diane donald dorothy edward elena elizabeth emily emma
eric eva frank gary george grace hannah harry helen henry ian jack jacob james jane jason jeff jennifer jessica jim joe
john jonathan jose joseph julia julie karen kate kevin laura linda lisa louis lucy maria mark martin mary matthew
michael michelle mike natalie nicholas nick nicole olga oliver patricia paul peter philip rachel richard robert ryan
sam sarah scott sophia sophie stephen steven susan thomas tim tom victoria william
";

#[test]
fn names_like_node() {
    for (args, expected) in crate::node_answers::of("splitName") {
        let actual = split_name(args[0].as_str().unwrap_or(""));
        let sure = expected["sure"] == true;
        assert_eq!(actual.is_some(), sure, "{args:?}");
        if let Some((first, last)) = actual {
            assert_eq!(
                json!([first, last]),
                json!([expected["first"], expected["last"]])
            );
        }
    }
}
