//! Звонки, сообщения и письма для агента и ключей API: GET /api/v4/today/communications и
//! with=communications у одной сделки.
//! Адреса записей и файлов, ссылки сервиса и ключ разговора не отдаём никому.
use super::*;
use crate::comms::hmac_sha256;
use aws_lc_rs::cipher::{
    AES_256, DecryptingKey, DecryptionContext, EncryptingKey, UnboundCipherKey,
};
use aws_lc_rs::iv::{FixedLength, IV_LEN_128_BIT};
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};

const DEFAULT: i64 = 50;
const LARGEST: i64 = 100;
const MAX_DAYS: i64 = 31;
/// Строк за один запрос периода. У сотрудника со своими сделками видимых бывает единицы на
/// тысячи чужих, без предела запрос читал бы весь месяц.
const SCAN: i64 = 5000;
/// Лента внутри карточки сделки.
pub(super) const IN_LEAD: i64 = 30;

const COLUMNS: &str = "c.id,c.deal_id,c.inbox_lead_id,c.contact_id,c.user_id,c.kind,c.direction,c.channel,
    c.status,c.created_at,c.duration_sec,c.subject,c.body,c.peer,c.error_text,c.important,c.reply_to_id,c.seen_at,
    c.attachments_json,c.recording_url,c.external_files_json,l.name link_name
    FROM deal_communications c LEFT JOIN integration_links l ON l.id=c.integration_id";

/// Чью переписку просят.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    Lead(i64),
    Contact(i64),
    Unsorted(i64),
    Period,
}

impl Target {
    // По контакту и за период страница идёт по времени: мостик пишет время события, оно
    // бывает раньше номера строки.
    fn by_time(self) -> bool {
        matches!(self, Self::Contact(_) | Self::Period)
    }
    fn sql(self) -> &'static str {
        match self {
            Self::Lead(_) => "c.deal_id=@target",
            Self::Contact(_) => "c.contact_id=@target",
            Self::Unsorted(_) => "c.inbox_lead_id=@target",
            Self::Period => "1",
        }
    }
    // Отбор входит в подпись курсора, чужой курсор не подойдёт.
    fn context(self) -> String {
        match self {
            Self::Lead(id) => format!("lead:{id}"),
            Self::Contact(id) => format!("contact:{id}"),
            Self::Unsorted(id) => format!("unsorted:{id}"),
            Self::Period => "period:0".into(),
        }
    }
    fn id(self) -> Option<i64> {
        match self {
            Self::Lead(id) | Self::Contact(id) | Self::Unsorted(id) => Some(id),
            Self::Period => None,
        }
    }
}

/// Последняя строка прошлой страницы.
struct Cursor {
    id: i64,
    at: Option<String>,
}

struct Keys {
    enc: [u8; 32],
    mac: [u8; 32],
}

fn broken() -> rusqlite::Error {
    rusqlite::Error::InvalidQuery
}

impl Keys {
    fn load(db: &Connection) -> Result<Self> {
        let secret: String = db.query_row(
            "SELECT value FROM app_settings WHERE key='comms_cursor_secret'",
            [],
            |r| r.get(0),
        )?;
        let derive = |name: &str| hmac_sha256(secret.as_bytes(), name.as_bytes());
        Ok(Self {
            enc: derive("comms-cursor-enc"),
            mac: derive("comms-cursor-mac"),
        })
    }
    fn sign(&self, context: &str, body: &[u8]) -> [u8; 32] {
        hmac_sha256(&self.mac, &[context.as_bytes(), b"\n", body].concat())
    }
    fn key(&self) -> Result<UnboundCipherKey> {
        UnboundCipherKey::new(&AES_256, &self.enc).map_err(|_| broken())
    }

    // Чтение за период упирается в предел и на чужой строке. Её номер и время сотруднику
    // не отдаём, поэтому пара зашифрована и подписана.
    fn seal(&self, context: &str, cursor: &Cursor) -> Result<String> {
        let mut data = crate::response::stringify((cursor.id, &cursor.at)).into_bytes();
        let key = EncryptingKey::ctr(self.key()?).map_err(|_| broken())?;
        let iv = match key.encrypt(&mut data).map_err(|_| broken())? {
            DecryptionContext::Iv128(iv) => iv,
            _ => return Err(broken()),
        };
        let body = [&iv.as_ref()[..], &data].concat();
        Ok(format!(
            "{}.{}",
            BASE64_URL_SAFE_NO_PAD.encode(&body),
            BASE64_URL_SAFE_NO_PAD.encode(self.sign(context, &body))
        ))
    }

    fn open(&self, context: &str, cursor: &str) -> Option<Cursor> {
        let (body, mac) = cursor.split_once('.')?;
        if !(24..=200).contains(&body.len()) || mac.len() != 43 {
            return None;
        }
        let mut body = BASE64_URL_SAFE_NO_PAD.decode(body).ok()?;
        let mac = BASE64_URL_SAFE_NO_PAD.decode(mac).ok()?;
        let same: bool =
            subtle::ConstantTimeEq::ct_eq(&mac[..], &self.sign(context, &body)[..]).into();
        if !same || body.len() <= IV_LEN_128_BIT {
            return None;
        }
        let (iv, data) = body.split_at_mut(IV_LEN_128_BIT);
        let iv = FixedLength::<IV_LEN_128_BIT>::try_from(&*iv).ok()?;
        let key = DecryptingKey::ctr(self.key().ok()?).ok()?;
        let plain = key.decrypt(data, DecryptionContext::Iv128(iv)).ok()?;
        let (id, at) = serde_json::from_slice::<(i64, Option<String>)>(plain).ok()?;
        (id > 0).then_some(Cursor { id, at })
    }
}

/// Отбор страницы; видимость записи проверена до чтения строк.
struct Filter {
    target: Target,
    from: Option<String>,
    to: Option<String>,
    kind: Option<String>,
    before: Option<Cursor>,
}

impl Filter {
    fn params(&self) -> Params {
        let mut params: Params = vec![];
        let mut add = |name: &str, value: Option<rusqlite::types::Value>| {
            params.extend(value.map(|v| (name.to_owned(), v)));
        };
        add("@target", self.target.id().map(Into::into));
        add("@from", self.from.clone().map(Into::into));
        add("@to", self.to.clone().map(Into::into));
        add("@kind", self.kind.clone().map(Into::into));
        let before = self.before.as_ref();
        let id = before.map_or(9_007_199_254_740_991, |c| c.id);
        add("@before", Some(id.into()));
        let at = before.and_then(|c| c.at.clone());
        let at = at.unwrap_or_else(|| "9999-12-31 23:59:59".into());
        add("@at", Some(at.into()));
        params
    }
}

fn last(rows: &[Value]) -> Option<Cursor> {
    rows.last().map(|r| Cursor {
        id: num(&r["id"]),
        at: r["created_at"].as_str().map(str::to_owned),
    })
}

type Rows = (Vec<Value>, Option<Cursor>);

impl Context<'_> {
    /// Лента одной сделки: строки и номер, с которого читать дальше.
    pub(super) fn lead_communications(&self, id: i64) -> Result<(Vec<Value>, Option<i64>)> {
        let filter = Filter {
            target: Target::Lead(id),
            from: None,
            to: None,
            kind: None,
            before: None,
        };
        let (rows, next) = self.comms_rows(&filter, IN_LEAD)?;
        Ok((rows, next.map(|c| c.id)))
    }

    fn comms_rows(&self, f: &Filter, limit: i64) -> Result<Rows> {
        if f.target == Target::Period {
            return self.comms_period(f, limit);
        }
        let mut filter = vec![f.target.sql().to_owned()];
        for (sql, given) in [
            ("c.created_at>=@from", f.from.is_some()),
            ("c.created_at<=@to", f.to.is_some()),
            ("c.kind=@kind", f.kind.is_some()),
        ] {
            filter.extend(given.then(|| sql.to_owned()));
        }
        let order = if f.target.by_time() {
            filter.push("c.created_at<=@at AND (c.created_at<@at OR c.id<@before)".into());
            filter.push(self.p.row_sql(Record::Communication, "c"));
            "c.created_at DESC,c.id DESC"
        } else {
            filter.push("c.id<@before".into());
            "c.id DESC"
        };
        let mut rows = self.select(
            &format!(
                "SELECT {COLUMNS} WHERE {} ORDER BY {order} LIMIT @count",
                filter.join(" AND ")
            ),
            &f.params(),
            &[("@count", &(limit + 1))],
        )?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let next = last(&rows).filter(|_| more);
        let items = self.comms_out(rows)?;
        let next = next.filter(|_| !items.is_empty());
        Ok((items, next))
    }

    // Видимость и вид стоят в столбце, а не в WHERE: иначе чужие строки проходили бы мимо
    // предела чтения.
    fn comms_period(&self, f: &Filter, limit: i64) -> Result<Rows> {
        let mut seen = self.p.row_sql(Record::Communication, "c");
        if f.kind.is_some() {
            seen = format!("(c.kind=@kind AND {seen})");
        }
        let sql = format!(
            "SELECT c.id,c.created_at,{seen} seen FROM deal_communications c
            WHERE c.created_at>=@from AND c.created_at<=@to AND c.created_at<=@at AND (c.created_at<@at OR c.id<@before)
            ORDER BY c.created_at DESC,c.id DESC LIMIT @count"
        );
        let mut stmt = self.prepare(&sql, &f.params(), &[("@count", &SCAN)])?;
        let mut rows = stmt.raw_query();
        let mut picked = vec![];
        let (mut read, mut end) = (0, None);
        while let Some(row) = rows.next()? {
            let row = object(row)?;
            read += 1;
            if num(&row["seen"]) != 0 {
                picked.push(row.clone());
            }
            end = Some(row);
            if picked.len() > limit as usize {
                break;
            }
        }
        let next = if picked.len() > limit as usize {
            picked.pop();
            last(&picked)
        } else if read >= SCAN {
            last(end.as_slice())
        } else {
            None
        };
        let ids = json!(picked.iter().map(|r| &r["id"]).collect::<Vec<_>>()).to_string();
        let rows = self.rows(
            &format!("SELECT {COLUMNS} WHERE c.id IN (SELECT value FROM json_each(@ids)) ORDER BY c.created_at DESC,c.id DESC"),
            &[("@ids", &ids)],
        )?;
        Ok((self.comms_out(rows)?, next))
    }

    fn comms_out(&self, rows: Vec<Value>) -> Result<Vec<Value>> {
        let rows = self.p.present_all(Kind::Communication, rows)?;
        let files = notes::files(self, &rows)?;
        let contacts = self.shown(Record::Contact, rows.iter().map(|r| num(&r["contact_id"])))?;
        let or_null = |v: &Value| {
            if text(v).is_empty() {
                Value::Null
            } else {
                v.clone()
            }
        };
        let id = |v: &Value| Some(num(v)).filter(|n| *n != 0);
        Ok(rows
            .iter()
            .zip(files)
            .map(|(r, files)| {
                let outer = r["external_files"].as_array().into_iter().flatten();
                let files = outer
                    .map(|f| json!({"name":f["name"],"mime":f["mime"],"size":f["size"]}))
                    .chain(files.iter().map(|f| {
                        json!({"name":f["original_name"],"mime":f["mime_type"],"size":f["file_size"]})
                    }))
                    .collect::<Vec<_>>();
                json!({
                    "id":r["id"],"kind":r["kind"],"direction":r["direction"],"channel":or_null(&r["channel"]),
                    "status":or_null(&r["status"]),"created_at":unix(self.db,&r["created_at"]),
                    "duration_sec":r["duration_sec"],"subject":or_null(&r["subject"]),"text":r["body"],
                    "peer":or_null(&r["peer"]),"error":or_null(&r["error_text"]),"has_recording":r["has_recording"]==true,
                    "files":files,"is_important":num(&r["important"])!=0,"created_by":num(&r["user_id"]),
                    "reply_to_id":id(&r["reply_to_id"]),"seen_at":unix(self.db,&r["seen_at"]),
                    "integration_name":or_null(&r["link_name"]),"lead_id":id(&r["deal_id"]),
                    "unsorted_id":id(&r["inbox_lead_id"]),
                    "contact_id":id(&r["contact_id"]).filter(|n|contacts.has(*n))
                })
            })
            .collect())
    }

    // Проверки параметров идут в порядке Node: первый отказ и есть ответ.
    fn comms_filter(&self, q: &Arg) -> std::result::Result<Filter, JsonResponse> {
        let bad = |message: &str| error(400, message);
        let f = &q["filter"];
        let given = ["lead_id", "contact_id", "unsorted_id"]
            .into_iter()
            .filter(|key| !f[key].is_none())
            .collect::<Vec<_>>();
        let target = match given[..] {
            [] => Target::Period,
            [key] => {
                let id = f[key].one_id();
                let id = id.ok_or_else(|| bad(&format!("Проверьте filter[{key}]")))?;
                match key {
                    "lead_id" => Target::Lead(id),
                    "contact_id" => Target::Contact(id),
                    _ => Target::Unsorted(id),
                }
            }
            _ => {
                return Err(bad(
                    "Укажите что-то одно: filter[lead_id], filter[contact_id] или filter[unsorted_id]",
                ));
            }
        };
        let range = &f["created_at"];
        if range.is_text() {
            return Err(bad("Проверьте filter[created_at]: from и to"));
        }
        let edge = |name: &str| match &range[name] {
            Arg::None => Ok(None),
            value => value
                .sql_time()
                .map(Some)
                .ok_or_else(|| bad(&format!("Проверьте filter[created_at][{name}]"))),
        };
        let (from, mut to) = (edge("from")?, edge("to")?);
        if target == Target::Period {
            if from.is_none() {
                return Err(bad(
                    "Укажите filter[lead_id], filter[contact_id], filter[unsorted_id] или filter[created_at][from]",
                ));
            }
            // Период по умолчанию кончается сейчас.
            let now = (crate::comms::now_ms().div_euclid(1000)) as f64;
            let start = range["from"].number().unwrap_or_default();
            let end = range["to"].number().unwrap_or(now);
            if to.is_none() {
                to = DateTime::from_timestamp(end as i64, 0)
                    .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string());
            }
            if start > end {
                return Err(bad("Проверьте период: начало позже конца"));
            }
            if end - start > (MAX_DAYS * 86400) as f64 {
                return Err(bad(&format!(
                    "Период — не длиннее {MAX_DAYS} дня: сузьте filter[created_at][from] и [to]"
                )));
            }
        }
        let kind = match &f["kind"] {
            Arg::None => None,
            value if matches!(value.text(), "call" | "message" | "email") => {
                Some(value.text().to_owned())
            }
            _ => return Err(bad("filter[kind]: call, message или email")),
        };
        Ok(Filter {
            target,
            from,
            to,
            kind,
            before: None,
        })
    }

    pub(super) fn communications(&self, r: &Input) -> Result<JsonResponse> {
        let q = &r.args;
        let mut filter = match self.comms_filter(q) {
            Ok(filter) => filter,
            Err(refusal) => return Ok(refusal),
        };
        let target = filter.target;
        let bad = |message: &str| Ok(error(400, message));
        let (sealed, before) = (&q["cursor"], &q["before_id"]);
        if !sealed.is_none() && !before.is_none() {
            return bad("Укажите что-то одно: cursor или before_id");
        }
        if !sealed.is_none() {
            let cursor = Keys::load(self.db)?.open(&target.context(), sealed.text());
            let Some(cursor) = cursor else {
                return bad(
                    "Проверьте cursor: передайте _page.next_cursor прошлого ответа как есть, с тем же отбором",
                );
            };
            if target.by_time() && cursor.at.is_none() {
                return bad("Проверьте cursor");
            }
            filter.before = Some(cursor);
        }
        if !before.is_none() {
            let Some(id) = before.one_id() else {
                return bad("Проверьте курсор before_id");
            };
            filter.before = Some(Cursor { id, at: None });
        }
        let limit = match &q["limit"] {
            Arg::None => Some(DEFAULT),
            value => value.one_id(),
        };
        let Some(limit) = limit else {
            return bad("Проверьте limit");
        };
        let limit = limit.min(LARGEST);
        // Чужая и несуществующая запись отвечают одинаково.
        let (seen, missing) = match target {
            Target::Lead(id) => (
                self.p.visible(Record::Deal, id, Trash::Live)?,
                "Сделка не найдена",
            ),
            Target::Unsorted(id) => (self.p.see_inbox_comms(Some(id))?, "Заявка не найдена"),
            Target::Contact(id) => (
                self.p.visible(Record::Contact, id, Trash::Live)?,
                "Контакт не найден",
            ),
            Target::Period => (true, ""),
        };
        if !seen {
            return Ok(if self.p.personal_key() {
                error(404, missing)
            } else {
                empty()
            });
        }
        // Время строки по её номеру берём только у видимой строки того же отбора.
        if target.by_time() && filter.before.as_ref().is_some_and(|c| c.at.is_none()) {
            let rows = self.select(
                &format!(
                    "SELECT c.id,c.created_at FROM deal_communications c WHERE c.id=@before AND {} AND {}",
                    target.sql(),
                    self.p.row_sql(Record::Communication, "c")
                ),
                &filter.params(),
                &[],
            )?;
            if rows.is_empty() {
                return bad(
                    "Проверьте before_id: подходит только номер своей строки; следующая страница — cursor из _page.next_cursor",
                );
            }
            filter.before = last(&rows);
        }
        let (items, next) = self.comms_rows(&filter, limit)?;
        // За период страница бывает пустой, но с курсором: чтение упёрлось в предел.
        if items.is_empty() && next.is_none() {
            return Ok(empty());
        }
        let mut links = json!({"self":r.link(&[],&[])});
        let mut page = json!({"limit":limit,"next_cursor":null,"next_before_id":null});
        if let Some(next) = next {
            let sealed = Keys::load(self.db)?.seal(&target.context(), &next)?;
            links["next"] = r.link(
                &[("cursor", &sealed), ("limit", &limit.to_string())],
                &["before_id"],
            );
            page["next_cursor"] = sealed.into();
            if target != Target::Period {
                page["next_before_id"] = next.id.into();
            }
        }
        Ok(ok(
            json!({"_page":page,"_links":links,"_embedded":{"communications":items}}),
        ))
    }
}
