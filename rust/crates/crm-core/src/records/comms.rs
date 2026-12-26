//! Действия из CRM для мостика. «Позвонить»
//! (call.requested), «Написать» в сделке и в диалоге без сделки, «Повторить»
//! неотправленное и привязка переписки к контакту сделки. Письмо
//! (канал email) уходит с ящика подключения почты: send_mail.
//! События ждущим вкладкам и немедленная доставка вебхука — после COMMIT.
use super::{Write, values};
use crate::{
    access::{Record, Trash, present::Kind},
    auth::JsonResponse,
    comms::{
        bridge::{Stop, truthy},
        channels_of, enqueue, link_channels,
        mail::{self, Person},
        now_ms, public_demo, reserve, thread_key,
    },
    query::truncate,
    response::{error, object, ok, stringify},
    space,
    sql::duplicates::{emails, phone},
};
use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use rusqlite::{OptionalExtension, Result, named_params, params};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex},
};

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Comms {
    Call(i64),
    Message(i64),
    Chat(String),
    Retry(i64, i64),
    LinkContact(i64, String),
    // Запись о звонке, письме или сообщении руками и её правка («важное», итог звонка):
    // POST и PATCH /api/deals/:id/communications.
    Manual(i64),
    Edit(i64, i64),
}

const DEMO_OFF: &str = "В демо звонки и отправка выключены";
const BROWSER_ONLY: &str = "Звонить и писать клиенту можно только из браузера";
const DENIED: &str = "Нет прав на это действие";
const NOT_CONNECTED: &str = "Этот мессенджер не подключён";
const MAX_TEXT: usize = 4096;
// Срок подписанной ссылки на файл и запроса «Позвонить» (FILE_LINK_SEC, CALL_REQUEST_TTL_SEC).
const FILE_LINK_SEC: i64 = 3600;
const CALL_REQUEST_TTL_SEC: i64 = 60;

const LINKS_SQL: &str = "SELECT l.id,l.channels_json,l.webhook_endpoint_id,
  (NOT EXISTS (SELECT 1 FROM messenger_senders WHERE integration_id=l.id)
  OR EXISTS (SELECT 1 FROM messenger_senders WHERE integration_id=l.id AND user_id=@user)) can_send
  FROM integration_links l
  JOIN webhook_endpoints w ON w.id=l.webhook_endpoint_id AND w.active=1
  WHERE l.kind=@kind AND l.active=1 AND EXISTS (SELECT 1 FROM json_each(w.events_json) WHERE value=@event)
  ORDER BY l.id";
const DEAL_CONTACTS_SQL: &str =
    "SELECT c.id,c.name,c.phone,c.work_phone,c.email,c.email2,c.email3 FROM deal_contacts dc
  JOIN contacts c ON c.id=dc.contact_id AND c.deleted_at IS NULL
  WHERE dc.deal_id=@deal
  ORDER BY (c.id=(SELECT contact_id FROM deals WHERE id=@deal)) DESC, dc.created_at, c.id";
const DEAL_PEER_SQL: &str = "SELECT id,contact_id FROM deal_communications
  WHERE deal_id=@deal AND peer=@peer ORDER BY id DESC LIMIT 1";
const DEAL_CHANNEL_PEER_SQL: &str = "SELECT cp.contact_id FROM channel_peers cp
  JOIN deal_contacts dc ON dc.deal_id=@deal AND dc.contact_id=cp.contact_id
  WHERE cp.integration_id=@link AND cp.channel=@channel AND cp.peer=@peer";
const CONTACT_PEER_SQL: &str = "SELECT peer FROM channel_peers INDEXED BY idx_channel_peers_contact
  WHERE contact_id=@contact AND integration_id=@link AND channel=@channel ORDER BY peer LIMIT 1";
const COMMUNICATION_SQL: &str =
    "SELECT id,deal_id,kind,direction,channel,peer,contact_id,external_id,attachments_json
  FROM deal_communications WHERE id=@id";
const FEED_ROW_SQL: &str = "SELECT c.*,u.name author,l.name link_name FROM deal_communications c LEFT JOIN users u ON u.id=c.user_id
  LEFT JOIN integration_links l ON l.id=c.integration_id WHERE c.id=?";
const FILES_SQL: &str = "SELECT id,filename,mime_type,byte_size FROM attachments WHERE id IN (SELECT value FROM json_each(?))";
const INSERT_SQL: &str = "INSERT INTO deal_communications
  (deal_id,inbox_lead_id,chat_id,user_id,kind,direction,body,created_at,source,integration_id,channel,peer,conv_key,contact_id,status,
   reply_to_id,attachments_json,seen_at)
  VALUES (@deal,@lead,@chat,@user,'message','outgoing',@body,@created_at,'integration',@link,@channel,@peer,@conv_key,@contact,
   'pending',@reply,@files,@created_at)";
const FAILED_MESSAGE_SQL: &str =
    "SELECT id,deal_id,kind,direction,source,status,channel,peer,body,integration_id,
  reply_to_id,attachments_json,subject,meta_json FROM deal_communications WHERE id=@id";
const LINK_PEER_SQL: &str = "INSERT INTO channel_peers (integration_id,channel,peer,contact_id)
  VALUES (@link,@channel,@peer,@contact)
  ON CONFLICT(integration_id,channel,peer) DO UPDATE SET contact_id=excluded.contact_id";
const LINK_ROWS_SQL: &str = "UPDATE deal_communications SET contact_id=@contact
  WHERE deal_id=@deal AND conv_key=@key AND integration_id IS NOT NULL";
const CONVERSATION_ROWS_SQL: &str = "SELECT id,integration_id,channel,peer FROM deal_communications
  WHERE deal_id=@deal AND conv_key=@key AND kind='message' AND source='integration'
    AND integration_id IS NOT NULL AND channel IS NOT NULL AND peer IS NOT NULL AND peer<>'' ORDER BY id DESC";
const MARK_SEEN_SQL: &str = "UPDATE deal_communications SET seen_at=CURRENT_TIMESTAMP
  WHERE deal_id=@deal AND conv_key=@key AND direction='incoming' AND seen_at IS NULL AND integration_id IS NOT NULL
  RETURNING id";
const MAIL_LINKS_SQL: &str =
    "SELECT l.id,l.name,l.mailbox,l.mail_personal,l.mail_owner_id,l.webhook_endpoint_id
  FROM integration_links l JOIN webhook_endpoints w ON w.id=l.webhook_endpoint_id AND w.active=1
  WHERE l.kind='mail' AND l.active=1 AND l.mailbox IS NOT NULL
    AND EXISTS (SELECT 1 FROM json_each(w.events_json) WHERE value='message.send')
  ORDER BY l.id";
const MAIL_REPLY_SQL: &str =
    "SELECT deal_id,kind,direction,subject,thread_key,meta_json,integration_id,contact_id
  FROM deal_communications WHERE id=@id";
// Письма той же переписки в этой сделке: индекс цепочки, строк единицы.
const THREAD_PEOPLE_SQL: &str = "SELECT meta_json FROM deal_communications
  WHERE integration_id=@link AND thread_key=@key AND deal_id=@deal AND kind='email'";
const DEAL_COMPANY_SQL: &str =
    "SELECT c.id,c.email,c.email2,c.email3 FROM deals d JOIN companies c ON c.id=d.company_id
  AND c.deleted_at IS NULL WHERE d.id=@deal";
const MAIL_INSERT_SQL: &str = "INSERT INTO deal_communications
  (deal_id,user_id,kind,direction,subject,body,created_at,source,integration_id,external_id,channel,peer,conv_key,
   contact_id,status,thread_key,meta_json,reply_to_id,attachments_json,seen_at)
  VALUES (@deal,@user,'email','outgoing',@subject,@body,@created_at,'integration',@link,@external,'email',@peer,
   @conv_key,@contact,'pending',@thread_key,@meta_json,@reply,@files,@created_at)";
const MAILBOX_UNAVAILABLE: &str = "Ящик недоступен";

// --- частота отправки ---

const SENDS_PER_MINUTE: usize = 30;
const SEND_WINDOW_MS: i64 = 60_000;
// Сотрудник → время принятых звонков, сообщений и писем за минуту. В памяти
// процесса, как в Node.
static SENDS: LazyLock<Mutex<HashMap<i64, Vec<i64>>>> = LazyLock::new(Mutex::default);

fn recent(map: &mut HashMap<i64, Vec<i64>>, user: i64, now: i64) -> Vec<i64> {
    let list = map
        .get(&user)
        .map(|l| {
            l.iter()
                .copied()
                .filter(|at| now - at < SEND_WINDOW_MS)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if list.is_empty() {
        map.remove(&user);
    } else {
        map.insert(user, list.clone());
    }
    list
}

// Место под отправку: None — можно, иначе секунды до освобождения места.
fn send_wait(user: i64) -> Option<i64> {
    let now = now_ms();
    let list = recent(&mut SENDS.lock().unwrap(), user, now);
    (list.len() >= SENDS_PER_MINUTE).then(|| {
        ((list[0] + SEND_WINDOW_MS - now) as f64 / 1000.)
            .ceil()
            .max(1.) as i64
    })
}

fn count_send(user: i64) {
    let now = now_ms();
    let mut map = SENDS.lock().unwrap();
    let mut list = recent(&mut map, user, now);
    list.push(now);
    map.insert(user, list);
}

fn too_many_sends(seconds: i64) -> JsonResponse {
    let mut r = error(
        429,
        &format!("Слишком много звонков и сообщений подряд. Повторите через {seconds} с"),
    );
    r.headers.insert("retry-after", seconds.to_string());
    r
}

// --- значения тела ---

fn body_of(v: &Value) -> &Value {
    static EMPTY: LazyLock<Value> = LazyLock::new(|| json!({}));
    if v.is_object() { v } else { &EMPTY }
}

// optionalId: число или строка цифр, безопасное целое от 1. Иначе 400 с текстом.
fn optional_id(v: &Value, message: &str) -> std::result::Result<Option<i64>, Stop> {
    if v.is_null() {
        return Ok(None);
    }
    let n = values::number(v);
    let digits = v.is_number() || {
        let s = values::js(v);
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
    };
    if !(n >= 1. && n.fract() == 0. && n <= 9_007_199_254_740_991.) || !digits {
        return Err(Stop::refuse(400, message));
    }
    Ok(Some(n as i64))
}

fn sql_time(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

fn iso(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

// randomUUID: версия 4.
fn uuid() -> Result<String> {
    let mut b = crate::auth::manage::random::<16>()?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex = b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

// Телефоны контакта ключами дублей: основной, потом рабочий.
fn contact_phones(c: &Contact) -> Vec<String> {
    [&c.phone, &c.work_phone]
        .into_iter()
        .flat_map(|raw| {
            raw.as_deref()
                .unwrap_or("")
                .split([',', ';', '/', '\n'])
                .filter_map(phone)
                .collect::<Vec<_>>()
        })
        .collect()
}

#[derive(Clone)]
struct Contact {
    id: i64,
    name: Option<String>,
    phone: Option<String>,
    work_phone: Option<String>,
    // «Почта», «Почта 2» и «Почта 3» через запятую, как emailsOf.
    mails: String,
}

// emailsOf: три поля почты подряд, начиная с колонки at.
fn mails(r: &rusqlite::Row<'_>, at: usize) -> Result<String> {
    let mut out = Vec::new();
    for i in at..at + 3 {
        out.extend(r.get::<_, Option<String>>(i)?.filter(|s| !s.is_empty()));
    }
    Ok(out.join(","))
}

// Письмо, на которое отвечают.
struct Reply {
    id: i64,
    deal: Option<i64>,
    kind: Option<String>,
    incoming: bool,
    subject: Option<String>,
    thread: Option<String>,
    raw_meta: Option<String>,
    meta: Value,
    link: Option<i64>,
    contact: Option<i64>,
}

// parseMeta: сведения письма, испорченные — пустые.
fn parse_meta(raw: Option<&str>) -> Value {
    crate::json::parse(raw.unwrap_or("null").as_bytes())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

// Собеседники из сведений письма: только с адресом.
fn people(v: &Value) -> Vec<Person> {
    let one = |v: &Value| {
        let address = v["address"].as_str().filter(|a| !a.is_empty())?;
        Some(Person {
            name: v["name"].as_str().unwrap_or_default().to_owned(),
            address: address.to_owned(),
        })
    };
    match v {
        Value::Array(list) => list.iter().filter_map(one).collect(),
        v => one(v).into_iter().collect(),
    }
}

struct Link {
    id: i64,
    channels: Option<String>,
    endpoint: i64,
    can_send: bool,
}

struct Mailbox {
    id: i64,
    mailbox: Value,
    endpoint: i64,
}

struct Target {
    to: String,
    contact: Option<i64>,
}

// Строка, на которую отвечают, и строка ленты для «Повторить».
#[derive(Default)]
struct Row {
    deal: Option<i64>,
    kind: Option<String>,
    channel: Option<String>,
    peer: Option<String>,
    contact: Option<i64>,
    external: Option<String>,
}

impl Write<'_> {
    pub(super) fn comms(&self, action: &Comms) -> Result<JsonResponse> {
        // Ошибки проверки — ответ браузеру, запись откатывает точка сохранения.
        self.db.execute_batch("SAVEPOINT comms_action")?;
        let result = match action {
            Comms::Call(deal) => self.call(*deal),
            Comms::Message(deal) => self.deal_message(*deal),
            Comms::Chat(thread) => self.chat_message(thread),
            Comms::Retry(deal, id) => self.retry_message(*deal, *id),
            Comms::LinkContact(deal, thread) => self.link_contact(*deal, thread),
            Comms::Manual(deal) => self.manual(*deal).map_err(Stop::Sql),
            Comms::Edit(deal, id) => self.edit_record(*deal, *id).map_err(Stop::Sql),
        };
        match result {
            Ok(response) => {
                self.db.execute_batch("RELEASE comms_action")?;
                Ok(response)
            }
            Err(Stop::Refuse(status, message)) => {
                self.db
                    .execute_batch("ROLLBACK TO comms_action; RELEASE comms_action")?;
                Ok(error(status, &message))
            }
            Err(Stop::Sql(e)) => Err(e),
        }
    }

    // Общие проверки «Написать» и «Повторить»: ключ, право, демо, частота.
    fn may_send(&self, message: bool) -> Option<JsonResponse> {
        if !self.p.may_contact_client() {
            return Some(error(403, BROWSER_ONLY));
        }
        if message && !self.p.may_send_message() {
            return Some(error(403, DENIED));
        }
        if public_demo() {
            return Some(error(403, DEMO_OFF));
        }
        send_wait(self.p.me()).map(too_many_sends)
    }

    fn manager(&self) -> Result<Value> {
        self.db
            .prepare_cached("SELECT id,email,name FROM users WHERE id=?")?
            .query_row([self.p.me()], object)
    }

    fn links(&self, kind: &str, event: &str, user: Option<i64>) -> Result<Vec<Link>> {
        self.db
            .prepare_cached(LINKS_SQL)?
            .query_map(
                named_params! {"@kind": kind, "@event": event, "@user": user},
                |r| {
                    Ok(Link {
                        id: r.get(0)?,
                        channels: r.get(1)?,
                        endpoint: r.get(2)?,
                        can_send: r.get::<_, Option<i64>>(3)?.is_some_and(|v| v != 0),
                    })
                },
            )?
            .collect()
    }

    // activeLink: подключение вида с вебхуком на событие; у сообщения — с каналом.
    fn active_link(
        &self,
        kind: &str,
        event: &str,
        channel: Option<&str>,
        user: Option<i64>,
    ) -> Result<Option<Link>> {
        let links = self.links(kind, event, user)?;
        let Some(channel) = channel else {
            return Ok(links.into_iter().next());
        };
        let mut matching = links
            .into_iter()
            .filter(|l| {
                link_channels(l.channels.as_deref())
                    .iter()
                    .any(|c| c == channel)
            })
            .collect::<Vec<_>>();
        let pick = matching.iter().position(|l| l.can_send).unwrap_or(0);
        Ok((!matching.is_empty()).then(|| matching.swap_remove(pick)))
    }

    fn check_sender(link: &Link, channel: &str) -> std::result::Result<(), Stop> {
        if !link.can_send {
            return Err(Stop::refuse(
                403,
                "Вам не разрешено писать с этого аккаунта",
            ));
        }
        let reauth = channels_of(link.channels.as_deref().unwrap_or(""))
            .iter()
            .find(|c| c.get("code").and_then(Value::as_str) == Some(channel))
            .is_some_and(|c| c.get("status").is_some_and(|s| s == "reauth"));
        if reauth {
            return Err(Stop::refuse(
                409,
                "Нужен повторный вход. Попросите владельца подключить аккаунт заново на /telegram/.",
            ));
        }
        Ok(())
    }

    fn deal_contacts(&self, deal: i64) -> Result<Vec<Contact>> {
        let all = self
            .db
            .prepare_cached(DEAL_CONTACTS_SQL)?
            .query_map(named_params! {"@deal": deal}, |r| {
                Ok(Contact {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    phone: r.get(2)?,
                    work_phone: r.get(3)?,
                    mails: mails(r, 4)?,
                })
            })?
            .collect::<Result<Vec<_>>>()?;
        let mut seen = Vec::new();
        for c in all {
            if self.p.visible(Record::Contact, c.id, Trash::Live)? {
                seen.push(c);
            }
        }
        Ok(seen)
    }

    // recipient: получатель только из сделки. Звонок (channel None) по умолчанию —
    // основной контакт или первый с телефоном; сообщение — номер руками, контакт сделки
    // или собеседник сообщения, на которое отвечают.
    fn recipient(
        &self,
        deal: i64,
        link: &Link,
        channel: Option<&str>,
        to: &Value,
        contact: Option<i64>,
        reply: Option<&Row>,
    ) -> std::result::Result<Target, Stop> {
        let contacts = self.deal_contacts(deal)?;
        let visible = |id: Option<i64>| id.filter(|id| contacts.iter().any(|c| c.id == *id));
        let chosen = match contact {
            Some(id) => Some(
                contacts
                    .iter()
                    .find(|c| c.id == id)
                    .cloned()
                    .ok_or_else(|| Stop::refuse(400, "Контакт не найден в сделке"))?,
            ),
            None => None,
        };
        if !to.is_null() && to != "" {
            // Номер руками — только тому, кто видит контактные данные.
            if !self.p.may_address_peer() {
                return Err(Stop::refuse(403, DENIED));
            }
            let raw = to.as_str().unwrap_or("").trim_matches(space);
            let peer = truncate(raw, 255);
            if peer.is_empty() || !to.is_string() || raw.encode_utf16().count() > 255 {
                return Err(Stop::refuse(400, "Проверьте получателя"));
            }
            let candidates = match &chosen {
                Some(c) => vec![c.clone()],
                None => contacts.clone(),
            };
            let mismatch = if chosen.is_some() {
                "Номер не этого контакта"
            } else {
                "Получатель не из этой сделки"
            };
            let phones = crate::comms::peer_phones(channel, &peer);
            let phone_of = |c: &Contact| contact_phones(c).into_iter().find(|k| phones.contains(k));
            if let Some((c, key)) = candidates.iter().find_map(|c| phone_of(c).map(|k| (c, k))) {
                return Ok(Target {
                    to: format!("+{key}"),
                    contact: Some(c.id),
                });
            }
            if let Some(channel) = channel {
                let ids = self
                    .db
                    .prepare_cached(DEAL_CHANNEL_PEER_SQL)?
                    .query_map(
                        named_params! {"@deal": deal, "@link": link.id, "@channel": channel, "@peer": peer},
                        |r| r.get::<_, i64>(0),
                    )?
                    .collect::<Result<Vec<_>>>()?;
                if let Some(id) = ids
                    .into_iter()
                    .filter_map(|id| visible(Some(id)))
                    .find(|id| chosen.as_ref().is_none_or(|c| c.id == *id))
                {
                    return Ok(Target {
                        to: peer,
                        contact: Some(id),
                    });
                }
            }
            let seen: Option<Option<i64>> = self
                .db
                .prepare_cached(DEAL_PEER_SQL)?
                .query_row(named_params! {"@deal": deal, "@peer": peer}, |r| r.get(1))
                .optional()?;
            let Some(seen) = seen.filter(|s| chosen.as_ref().is_none_or(|c| *s == Some(c.id)))
            else {
                return Err(Stop::refuse(400, mismatch));
            };
            return Ok(Target {
                to: peer,
                contact: chosen.map(|c| c.id).or(visible(seen)),
            });
        }
        if let Some(reply) = reply
            && chosen.is_none()
            && let Some(peer) = reply.peer.as_ref().filter(|p| !p.is_empty())
        {
            return Ok(Target {
                to: peer.clone(),
                contact: visible(reply.contact),
            });
        }
        let Some(channel) = channel else {
            let contact = chosen.clone().or_else(|| {
                contacts
                    .iter()
                    .find(|c| !contact_phones(c).is_empty())
                    .cloned()
            });
            let found = contact
                .as_ref()
                .and_then(|c| contact_phones(c).into_iter().next());
            let (Some(contact), Some(phone)) = (contact, found) else {
                return Err(Stop::refuse(
                    400,
                    if chosen.is_some() {
                        "У контакта нет телефона"
                    } else {
                        "У контактов сделки нет телефона"
                    },
                ));
            };
            return Ok(Target {
                to: format!("+{phone}"),
                contact: Some(contact.id),
            });
        };
        let Some(chosen) = chosen else {
            return Err(Stop::refuse(
                400,
                "Укажите получателя: контакт сделки или номер",
            ));
        };
        let known: Option<String> = self
            .db
            .prepare_cached(CONTACT_PEER_SQL)?
            .query_row(
                named_params! {"@contact": chosen.id, "@link": link.id, "@channel": channel},
                |r| r.get(0),
            )
            .optional()?
            .filter(|k: &String| !k.is_empty());
        static GROUP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^tg@\d+\.[gs]\d+$").unwrap());
        // Нельзя подставлять группу вместо личного адресата по умолчанию.
        if known.as_deref().is_some_and(|k| GROUP.is_match(k)) {
            return Err(Stop::refuse(400, "Для ответа в группу откройте её диалог."));
        }
        let to = match (known, contact_phones(&chosen).into_iter().next()) {
            (Some(k), _) => k,
            (None, Some(p)) => format!("+{p}"),
            (None, None) => return Err(Stop::refuse(400, "У контакта нет номера в этом канале")),
        };
        Ok(Target {
            to,
            contact: Some(chosen.id),
        })
    }

    // Начало адреса CRM: «Публичный адрес CRM» из настроек, иначе адрес запроса
    // (req.protocol и Host, как их видит Express за входным сервером).
    fn public_origin(&self) -> Result<String> {
        let configured: Option<String> = self
            .db
            .prepare_cached("SELECT value FROM app_settings WHERE key='public_url'")?
            .query_row([], |r| r.get(0))
            .optional()?
            .flatten();
        if let Some(url) = configured.filter(|u| !u.is_empty()) {
            return Ok(url);
        }
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            eprintln!(
                "Ссылки на файлы сообщений: «Публичный адрес CRM» не задан, берётся адрес запроса"
            )
        });
        let header = |name: &str| {
            self.headers
                .and_then(|h| h.get(name))
                .and_then(|v| v.to_str().ok())
        };
        let proxied = !matches!(
            std::env::var("TRUST_PROXY").unwrap_or_default().trim(),
            "" | "0"
        );
        let proto = header("x-forwarded-proto")
            .filter(|_| proxied)
            .map_or("http", |p| p.split(',').next().unwrap_or("").trim());
        Ok(format!("{proto}://{}", header("host").unwrap_or("")))
    }

    // Свой секрет подписи ссылок, создаётся при первой ссылке.
    fn file_secret(&self) -> Result<String> {
        let read = || -> Result<Option<String>> {
            self.db
                .prepare_cached("SELECT value FROM app_settings WHERE key='comms_file_secret'")?
                .query_row([], |r| r.get(0))
                .optional()
                .map(Option::flatten)
        };
        if let Some(s) = read()?.filter(|s| !s.is_empty()) {
            return Ok(s);
        }
        let hex = crate::auth::manage::random::<32>()?
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        self.db.execute(
            "INSERT OR IGNORE INTO app_settings (key,value) VALUES ('comms_file_secret',?)",
            [hex],
        )?;
        Ok(read()?.unwrap_or_default())
    }

    // Файлы сообщения — свежими подписанными ссылками.
    fn file_links(&self, id: i64, files: &[i64]) -> Result<Vec<Value>> {
        if files.is_empty() {
            return Ok(Vec::new());
        }
        let stored = self
            .db
            .prepare_cached(FILES_SQL)?
            .query_map([stringify(files)], |r| {
                let row = object(r)?;
                Ok((
                    row["id"].as_i64().unwrap_or_default(),
                    (
                        row["filename"].clone(),
                        row["mime_type"].clone(),
                        row["byte_size"].clone(),
                    ),
                ))
            })?
            .collect::<Result<HashMap<_, _>>>()?;
        let (origin, secret) = (self.public_origin()?, self.file_secret()?);
        let exp = now_ms().div_euclid(1000) + FILE_LINK_SEC;
        Ok(files
            .iter()
            .filter_map(|file| {
                let (name, mime, size) = stored.get(file)?.clone();
                let sig = crate::comms::hmac_sha256(
                    secret.as_bytes(),
                    format!("{id}.{file}.{exp}").as_bytes(),
                )
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>();
                let url =
                    format!("{origin}/api/public/comms-files/{file}?m={id}&exp={exp}&sig={sig}");
                Some(json!({"name": name, "mime": mime, "size": size, "url": url}))
            })
            .collect())
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_message(
        &self,
        link: &Link,
        id: i64,
        channel: &str,
        to: &str,
        text: &str,
        deal: Option<i64>,
        reply: Value,
        files: &[i64],
    ) -> Result<i64> {
        let payload = json!({
            "id": id, "channel": channel, "to": to, "text": text, "manager": self.manager()?,
            "deal_id": deal, "reply_to": reply, "attachments": self.file_links(id, files)?,
        });
        enqueue(self.db, "message.send", &payload, link.endpoint)
    }

    // Строка ленты в том виде, что лента карточки сделки.
    fn feed_row(&self, id: i64) -> Result<Value> {
        let mut rows = vec![
            self.db
                .prepare_cached(FEED_ROW_SQL)?
                .query_row([id], object)?,
        ];
        crate::deals::with_files(self.db, &mut rows)?;
        let row = &mut rows[0];
        if row["kind"] == "email"
            && let (Some(link), Some(key)) = (
                row["integration_id"].as_i64(),
                row["thread_key"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            )
        {
            let (count, first, subject) = self.db.prepare_cached(
                "SELECT COUNT(*),MIN(id),COALESCE(subject,'') FROM deal_communications WHERE integration_id=? AND thread_key=? AND deal_id IS ?",
            )?
            .query_row(params![link, key, row["deal_id"].as_i64()], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
            })?;
            row["thread_count"] = count.into();
            row["thread_subject"] = subject.into();
            row["thread_first"] = (row["id"] == first).into();
        }
        Ok(self.p.present_all(Kind::Communication, rows)?.remove(0))
    }

    fn comm_row(&self, id: i64) -> Result<Option<Row>> {
        self.db
            .prepare_cached(COMMUNICATION_SQL)?
            .query_row(named_params! {"@id": id}, |r| {
                Ok(Row {
                    deal: r.get(1)?,
                    kind: r.get(2)?,
                    channel: r.get(4)?,
                    peer: r.get(5)?,
                    contact: r.get(6)?,
                    external: r.get::<_, Option<rusqlite::types::Value>>(7)?.and_then(
                        |v| match v {
                            rusqlite::types::Value::Text(s) => Some(s),
                            rusqlite::types::Value::Integer(n) => Some(n.to_string()),
                            _ => None,
                        },
                    ),
                })
            })
            .optional()
    }

    // markThreadSeen: ответ из CRM гасит новые своего разговора у всех.
    fn mark_seen(&self, deal: i64, key: Option<&str>) -> Result<Option<i64>> {
        let Some(key) = key else { return Ok(None) };
        let ids = self
            .db
            .prepare_cached(MARK_SEEN_SQL)?
            .query_map(named_params! {"@deal": deal, "@key": key}, |r| {
                r.get::<_, i64>(0)
            })?
            .collect::<Result<Vec<_>>>()?;
        Ok(ids.into_iter().max())
    }

    fn sent(&self, status: u16, id: i64, comms: Vec<Value>) -> Result<JsonResponse> {
        let mut response = ok(self.feed_row(id)?);
        response.status = status;
        response.comms = comms;
        response.deliver = true;
        count_send(self.p.me());
        Ok(response)
    }

    fn call(&self, deal: i64) -> std::result::Result<JsonResponse, Stop> {
        // Первым делом: по ключу клиенту не звонят, ничего не пишется и не уходит.
        if !self.p.may_contact_client() {
            return Ok(error(403, BROWSER_ONLY));
        }
        if public_demo() {
            return Ok(error(403, DEMO_OFF));
        }
        if let Some(wait) = send_wait(self.p.me()) {
            return Ok(too_many_sends(wait));
        }
        let Some(link) = self.active_link("telephony", "call.requested", None, None)? else {
            return Ok(error(409, "Телефония не подключена"));
        };
        let b = body_of(self.body);
        let contact = optional_id(&b["contact_id"], "Контакт не найден в сделке")?;
        let target = self.recipient(deal, &link, None, &b["to"], contact, None)?;
        let request = uuid()?;
        let now = now_ms();
        let payload = json!({
            "request_id": request, "manager": self.manager()?, "to": target.to, "deal_id": deal,
            "contact_id": target.contact, "requested_at": iso(now),
            "expires_at": iso(now + CALL_REQUEST_TTL_SEC * 1000),
        });
        enqueue(self.db, "call.requested", &payload, link.endpoint)?;
        count_send(self.p.me());
        let mut response = ok(json!({"request_id": request}));
        response.status = 202;
        response.deliver = true;
        Ok(response)
    }

    // Ответ без сделки. Адрес и подключение — из показанного сообщения.
    fn chat_message(&self, thread: &str) -> std::result::Result<JsonResponse, Stop> {
        if let Some(refusal) = self.may_send(true) {
            return Ok(refusal);
        }
        let b = body_of(self.body);
        if b.as_object().is_some_and(|m| {
            m.keys()
                .any(|k| !matches!(k.as_str(), "text" | "message_id" | "chat_id" | "lead_id"))
        }) {
            return Err(Stop::refuse(400, "Получателя определяет диалог"));
        }
        let text = b["text"]
            .as_str()
            .map_or("", |s| s.trim_matches(space))
            .to_owned();
        if text.is_empty() || text.encode_utf16().count() > MAX_TEXT {
            return Err(Stop::refuse(400, "Введите сообщение до 4096 знаков"));
        }
        let chat = optional_id(&b["chat_id"], "Неверный диалог")?;
        let lead = optional_id(&b["lead_id"], "Неверная заявка")?;
        if chat.is_some() == lead.is_some() {
            return Err(Stop::refuse(400, "Укажите один диалог"));
        }
        let visible = match (chat, lead) {
            (Some(chat), _) => self.p.visible(Record::Chat, chat, Trash::Live)?,
            (_, Some(lead)) => self.p.visible(Record::Lead, lead, Trash::Live)?,
            _ => false,
        };
        if !visible {
            return Ok(error(404, "Диалог не найден"));
        }
        let message = optional_id(&b["message_id"], "Проверьте сообщение")?;
        let row = self
            .db
            .prepare_cached(
                "SELECT c.id,c.channel,c.peer,c.conv_key,c.contact_id,c.integration_id FROM deal_communications c
      WHERE c.id=? AND c.conv_key=? AND c.kind='message'
      AND c.source='integration' AND c.peer<>'' AND c.deal_id IS NULL AND c.chat_id IS ? AND c.inbox_lead_id IS ?
      AND (c.chat_id IS NOT NULL OR EXISTS (SELECT 1 FROM inbox_leads WHERE id=c.inbox_lead_id AND status='pending'))",
            )?
            .query_row(params![message, thread, chat, lead], |r| {
                Ok((
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                ))
            })
            .optional()?;
        let Some((channel, peer, conv, contact, integration)) = row else {
            return Ok(error(404, "Диалог не найден"));
        };
        let Some(link) = self.retry_link(integration, &channel)? else {
            return Ok(error(409, NOT_CONNECTED));
        };
        Self::check_sender(&link, &channel)?;
        let now = now_ms();
        reserve(self.db, link.id, 1, now)?;
        self.db.prepare_cached(INSERT_SQL)?.execute(named_params! {
            "@deal": None::<i64>, "@lead": lead, "@chat": chat, "@user": self.p.me(), "@body": text,
            "@created_at": sql_time(now), "@link": link.id, "@channel": channel, "@peer": peer,
            "@conv_key": conv, "@contact": contact, "@reply": None::<i64>, "@files": "[]",
        })?;
        let id = self.db.last_insert_rowid();
        self.enqueue_message(&link, id, &channel, &peer, &text, None, Value::Null, &[])?;
        let event =
            json!({"what": "new", "communication_id": id, "inbox_lead_id": lead, "chat_id": chat});
        Ok(self.sent(201, id, vec![event])?)
    }

    // retryLink: только своё подключение сообщения, пока оно может писать в этот канал.
    fn retry_link(&self, integration: Option<i64>, channel: &str) -> Result<Option<Link>> {
        let Some(integration) = integration else {
            return Ok(None);
        };
        Ok(self
            .links("messaging", "message.send", Some(self.p.me()))?
            .into_iter()
            .find(|l| {
                l.id == integration
                    && link_channels(l.channels.as_deref())
                        .iter()
                        .any(|c| c == channel)
            }))
    }

    fn files_of(&self, deal: i64, raw: &Value) -> Result<Option<Vec<i64>>> {
        // Вложения сообщения: до 10 вложений этой сделки, без повторов.
        if raw.is_null() {
            return Ok(Some(Vec::new()));
        }
        let Some(list) = raw.as_array().filter(|l| l.len() <= 10) else {
            return Ok(None);
        };
        let mut ids: Vec<i64> = Vec::new();
        for v in list {
            let n = values::number(v);
            if !(n >= 1. && n.fract() == 0. && n <= 9_007_199_254_740_991.) {
                return Ok(None);
            }
            if !ids.contains(&(n as i64)) {
                ids.push(n as i64);
            }
        }
        for id in &ids {
            if !self
                .db
                .prepare_cached(
                    "SELECT 1 FROM attachments WHERE id=? AND entity_type='deal' AND entity_id=?",
                )?
                .exists(params![id, deal])?
            {
                return Ok(None);
            }
        }
        Ok(Some(ids))
    }

    fn deal_message(&self, deal: i64) -> std::result::Result<JsonResponse, Stop> {
        if let Some(refusal) = self.may_send(true) {
            return Ok(refusal);
        }
        static CHANNEL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[a-z0-9_.-]{1,32}$").unwrap());
        let b = body_of(self.body);
        let channel = b["channel"].as_str().map_or("", |s| s.trim_matches(space));
        if !CHANNEL.is_match(channel) {
            return Err(Stop::refuse(400, "Укажите канал"));
        }
        if channel == "email" {
            return self.send_mail(deal, b);
        }
        let Some(link) = self.active_link(
            "messaging",
            "message.send",
            Some(channel),
            Some(self.p.me()),
        )?
        else {
            return Ok(error(409, NOT_CONNECTED));
        };
        Self::check_sender(&link, channel)?;
        if !b["text"].is_null() && !b["text"].is_string() {
            return Err(Stop::refuse(400, "text — строка"));
        }
        let text = b["text"]
            .as_str()
            .map_or("", |s| s.trim_matches(space))
            .to_owned();
        if text.encode_utf16().count() > MAX_TEXT {
            return Err(Stop::refuse(400, "Сообщение длиннее 4096 знаков"));
        }
        let Some(files) = self.files_of(deal, &b["attachment_ids"])? else {
            return Err(Stop::refuse(
                400,
                "Проверьте файлы сообщения: до 10 файлов этой сделки",
            ));
        };
        if text.is_empty() && files.is_empty() {
            return Err(Stop::refuse(400, "Пустое сообщение"));
        }
        if !files.is_empty() && !self.p.may_attach_deal_files() {
            return Err(Stop::refuse(403, DENIED));
        }
        let reply_id = optional_id(&b["reply_to_id"], "Сообщение для ответа не найдено")?;
        let reply = match reply_id {
            Some(id) => self.comm_row(id)?,
            None => None,
        };
        if reply_id.is_some()
            && reply.as_ref().is_none_or(|r| {
                r.deal != Some(deal)
                    || r.kind.as_deref() != Some("message")
                    || r.channel.as_deref().unwrap_or(channel) != channel
            })
        {
            return Err(Stop::refuse(400, "Сообщение для ответа не найдено"));
        }
        let contact = optional_id(&b["contact_id"], "Контакт не найден в сделке")?;
        let target = self.recipient(
            deal,
            &link,
            Some(channel),
            &b["to"],
            contact,
            reply.as_ref(),
        )?;
        let now = now_ms();
        reserve(self.db, link.id, 1, now)?;
        let conv = thread_key(self.db, link.id, Some(channel), &target.to)?;
        self.db.prepare_cached(INSERT_SQL)?.execute(named_params! {
            "@deal": deal, "@lead": None::<i64>, "@chat": None::<i64>, "@user": self.p.me(), "@body": text,
            "@created_at": sql_time(now), "@link": link.id, "@channel": channel, "@peer": target.to,
            "@conv_key": conv, "@contact": target.contact, "@reply": reply_id, "@files": stringify(&files),
        })?;
        let id = self.db.last_insert_rowid();
        let reply_to = reply
            .and_then(|r| r.external)
            .map_or(Value::Null, Value::String);
        self.enqueue_message(
            &link,
            id,
            channel,
            &target.to,
            &text,
            Some(deal),
            reply_to,
            &files,
        )?;
        let mut events = vec![json!({"what": "new", "communication_id": id, "deal_id": deal})];
        if let Some(seen) = self.mark_seen(deal, conv.as_deref())? {
            events.push(json!({"what": "seen", "communication_id": seen, "deal_id": deal}));
        }
        Ok(self.sent(201, id, events)?)
    }

    // Почты, на которые из сделки можно писать руками: видимые контакты сделки и её
    // компания. Адрес → контакт (у компании None). Адреса, которые только пришли в
    // письмах, сюда не входят: им — «Ответить» и «Ответить всем».
    fn deal_addresses(
        &self,
        deal: i64,
        contacts: &[Contact],
    ) -> Result<HashMap<String, Option<i64>>> {
        let mut out = HashMap::new();
        let mut add = |raw: &str, contact: Option<i64>| {
            for address in emails(&raw.to_lowercase()) {
                out.entry(address.to_owned()).or_insert(contact);
            }
        };
        for c in contacts {
            add(&c.mails, Some(c.id));
        }
        let company = self
            .db
            .prepare_cached(DEAL_COMPANY_SQL)?
            .query_row(named_params! {"@deal": deal}, |r| {
                Ok((r.get::<_, i64>(0)?, mails(r, 1)?))
            })
            .optional()?;
        if let Some((id, raw)) = company
            && self.p.visible(Record::Company, id, Trash::Live)?
        {
            add(&raw, None);
        }
        Ok(out)
    }

    fn mail_reply(&self, id: i64) -> Result<Option<Reply>> {
        self.db
            .prepare_cached(MAIL_REPLY_SQL)?
            .query_row(named_params! {"@id": id}, |r| {
                let raw_meta: Option<String> = r.get(5)?;
                Ok(Reply {
                    id,
                    deal: r.get(0)?,
                    kind: r.get(1)?,
                    incoming: r.get::<_, Option<String>>(2)?.as_deref() == Some("incoming"),
                    subject: r.get(3)?,
                    thread: r.get::<_, Option<String>>(4)?.filter(|t| !t.is_empty()),
                    meta: parse_meta(raw_meta.as_deref()),
                    raw_meta,
                    link: r.get(6)?,
                    contact: r.get(7)?,
                })
            })
            .optional()
    }

    // Адреса писем той же переписки в этой сделке. Письмо без номера цепочки — только его.
    fn thread_addresses(&self, reply: &Reply, deal: i64) -> Result<HashSet<String>> {
        let metas = match (&reply.thread, reply.link) {
            (Some(key), Some(link)) => self
                .db
                .prepare_cached(THREAD_PEOPLE_SQL)?
                .query_map(
                    named_params! {"@link": link, "@key": key, "@deal": deal},
                    |r| r.get::<_, Option<String>>(0),
                )?
                .collect::<Result<Vec<_>>>()?,
            _ => vec![reply.raw_meta.clone()],
        };
        Ok(metas
            .iter()
            .flat_map(|raw| {
                let meta = parse_meta(raw.as_deref());
                ["from", "to", "cc"].map(|k| people(&meta[k]))
            })
            .flatten()
            .map(|p| p.address.to_lowercase())
            .collect())
    }

    // Письмо из CRM: «Ответить», «Ответить всем» (reply_to_id, reply_all), новое письмо
    // контакту сделки (contact_id) или адресам руками (to, cc). Ящик — ящик письма, на
    // которое отвечают, иначе выбранный (link_id), иначе первый доступный.
    fn send_mail(&self, deal: i64, b: &Value) -> std::result::Result<JsonResponse, Stop> {
        const NO_REPLY: &str = "Письмо для ответа не найдено";
        const NO_RECIPIENT: &str = "Укажите получателя";
        let bad = |message: &str| Err(Stop::refuse(400, message));
        let reply = match optional_id(&b["reply_to_id"], NO_REPLY)? {
            Some(id) => match self.mail_reply(id)? {
                Some(r) if r.deal == Some(deal) && r.kind.as_deref() == Some("email") => Some(r),
                _ => return bad(NO_REPLY),
            },
            None => None,
        };
        let links = self.mail_links()?;
        if links.is_empty() {
            return Ok(error(409, "Почта не подключена"));
        }
        let wanted = optional_id(&b["link_id"], MAILBOX_UNAVAILABLE)?;
        // Ответ уходит с ящика письма. Чужой личный ящик — 409 без запасного: иначе
        // клиент получил бы ответ с другого адреса, чем писал.
        let reply_box = reply
            .as_ref()
            .and_then(|r| r.link)
            .filter(|_| wanted.is_none());
        let link = match wanted.or(reply_box) {
            Some(id) => links.into_iter().find(|l| l.id == id),
            None => links.into_iter().next(),
        };
        let Some(link) = link else {
            let status = if reply_box.is_some() { 409 } else { 400 };
            return Err(Stop::refuse(status, MAILBOX_UNAVAILABLE));
        };
        let own = link.mailbox.as_str().unwrap_or_default().to_lowercase();

        if !b["text"].is_null() && !b["text"].is_string() {
            return bad("text — строка");
        }
        let text = mail::unix_lines(b["text"].as_str().unwrap_or_default())
            .trim_matches(space)
            .to_owned();
        if text.encode_utf16().count() > mail::MAX_TEXT {
            return bad(&format!("Письмо длиннее {} знаков", mail::MAX_TEXT));
        }
        let Some(files) = self.files_of(deal, &b["attachment_ids"])? else {
            return bad("Проверьте файлы письма: до 10 файлов этой сделки");
        };
        if !files.is_empty() && !self.p.may_attach_deal_files() {
            return Err(Stop::refuse(403, DENIED));
        }
        if text.is_empty() && files.is_empty() {
            return bad("Пустое письмо");
        }
        if !b["subject"].is_null() && !b["subject"].is_string() {
            return bad("subject — строка");
        }

        let contacts = self.deal_contacts(deal)?;
        let allowed = self.deal_addresses(deal, &contacts)?;
        let (mut to, mut cc, mut contact) = (Vec::new(), Vec::new(), None);
        if !b["to"].is_null() || !b["cc"].is_null() {
            // Адреса руками — тому, кто видит контактные данные, и только адреса этой
            // сделки; в ответе — ещё и адреса этой переписки.
            if !self.p.may_address_peer() {
                return Err(Stop::refuse(403, DENIED));
            }
            to = mail::address_list(&b["to"], "Кому", mail::MAX_ADDRESSES)?;
            cc = mail::address_list(&b["cc"], "Копия", mail::MAX_ADDRESSES)?;
            let thread = match &reply {
                Some(r) => self.thread_addresses(r, deal)?,
                None => HashSet::new(),
            };
            if let Some(stranger) = to.iter().chain(&cc).find(|p| {
                !allowed.contains_key(&p.address)
                    && !thread.contains(&p.address)
                    && p.address != own
            }) {
                let place = if reply.is_some() {
                    "не из этой сделки и не из этой переписки"
                } else {
                    "не из этой сделки"
                };
                return bad(&format!(
                    "Адрес {} {place}: добавьте его контакту или компании",
                    stranger.address
                ));
            }
        } else if let Some(reply) = &reply {
            to = people(&reply.meta[if reply.incoming { "from" } else { "to" }]);
            if b["reply_all"] == true {
                if reply.incoming {
                    cc = people(&reply.meta["to"]);
                }
                cc.extend(people(&reply.meta["cc"]));
            }
            contact = reply.contact;
        } else {
            const NO_CONTACT: &str = "Контакт не найден в сделке";
            let Some(chosen) = optional_id(&b["contact_id"], NO_CONTACT)? else {
                return bad(NO_RECIPIENT);
            };
            let Some(chosen) = contacts.iter().find(|c| c.id == chosen) else {
                return bad(NO_CONTACT);
            };
            let mails = chosen.mails.to_lowercase();
            let Some(address) = emails(&mails).next() else {
                return bad("У контакта нет почты");
            };
            to.push(Person {
                name: chosen.name.clone().unwrap_or_default(),
                address: address.to_owned(),
            });
            contact = Some(chosen.id);
        }
        // Свой ящик и повторы убираем: письмо себе не уходит.
        let mut taken = HashSet::from([own.clone()]);
        let mut clean = |list: Vec<Person>| {
            list.into_iter()
                .map(|p| Person {
                    name: mail::cut(&p.name, 200).to_owned(),
                    address: p.address.to_lowercase(),
                })
                .filter(|p| taken.insert(p.address.clone()))
                .collect::<Vec<_>>()
        };
        let (to, cc) = (clean(to), clean(cc));
        let Some(first) = to.first() else {
            return bad(NO_RECIPIENT);
        };
        if to.len() + cc.len() > mail::MAX_ADDRESSES {
            return bad(&format!("Не больше {} получателей", mail::MAX_ADDRESSES));
        }
        let contact = contact.or_else(|| to.iter().find_map(|p| *allowed.get(&p.address)?));

        let subject = match (b["subject"].as_str(), &reply) {
            (Some(typed), _) => {
                let line = mail::one_line(typed);
                mail::cut(line.trim_matches(space), mail::MAX_SUBJECT).to_owned()
            }
            (None, Some(r)) => mail::reply_subject(r.subject.as_deref().unwrap_or_default()),
            (None, None) => String::new(),
        };
        let message = format!(
            "{}@{}",
            uuid()?,
            own.split('@').nth(1).unwrap_or("localhost")
        );
        let (mut answers, mut references) = (Value::Null, Vec::new());
        if let Some(r) = &reply {
            let id = &r.meta["message_id"];
            references = r.meta["references"].as_array().cloned().unwrap_or_default();
            if truthy(id) {
                answers = id.clone();
                references.push(id.clone());
            }
        }
        let user = self.manager()?;
        let meta = json!({
            "from": {"name": user["name"].as_str().unwrap_or_default(), "address": own},
            "to": to, "cc": cc, "message_id": message, "in_reply_to": answers,
            "references": mail::id_list(&Value::Array(references)),
        });
        let conv = mail::conv_key(self.db, link.id, &own)?;
        let thread = reply.as_ref().and_then(|r| r.thread.as_ref());
        self.db
            .prepare_cached(MAIL_INSERT_SQL)?
            .execute(named_params! {
                "@deal": deal, "@user": self.p.me(), "@subject": subject, "@body": text,
                "@created_at": sql_time(now_ms()), "@link": link.id, "@external": message,
                "@peer": first.address, "@conv_key": conv, "@contact": contact,
                "@thread_key": thread.unwrap_or(&message), "@meta_json": stringify(&meta),
                "@reply": reply.as_ref().map(|r| r.id), "@files": stringify(&files),
            })?;
        let id = self.db.last_insert_rowid();
        let fields = meta.as_object().cloned().unwrap_or_default();
        self.enqueue_mail(
            &link,
            id,
            &subject.into(),
            &text.into(),
            &fields,
            deal,
            &files,
        )?;
        let mut events = vec![json!({"what": "new", "communication_id": id, "deal_id": deal})];
        // Ответ гасит новые письма ящика у всех: клиенту ответили.
        if let Some(seen) = self.mark_seen(deal, conv.as_deref())? {
            events.push(json!({"what": "seen", "communication_id": seen, "deal_id": deal}));
        }
        Ok(self.sent(201, id, events)?)
    }

    fn mail_links(&self) -> Result<Vec<Mailbox>> {
        let rows = self
            .db
            .prepare_cached(MAIL_LINKS_SQL)?
            .query_map([], |r| {
                Ok((
                    Mailbox {
                        id: r.get(0)?,
                        mailbox: r
                            .get::<_, Option<String>>(2)?
                            .map_or(Value::Null, Value::String),
                        endpoint: r.get(5)?,
                    },
                    r.get::<_, Option<i64>>(3)?.is_some_and(|v| v != 0),
                    r.get::<_, Option<i64>>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>>>()?;
        Ok(rows
            .into_iter()
            .filter(|(_, personal, owner)| self.p.may_use_mailbox(*personal, *owner))
            .map(|(m, ..)| m)
            .collect())
    }

    // enqueueMail: событие письма мостику его ящика. Номера писем — без угловых скобок.
    #[allow(clippy::too_many_arguments)]
    fn enqueue_mail(
        &self,
        link: &Mailbox,
        id: i64,
        subject: &Value,
        text: &Value,
        meta: &Map<String, Value>,
        deal: i64,
        files: &[i64],
    ) -> Result<i64> {
        let falsy = |v: Option<&Value>| v.is_none_or(|v| !truthy(v));
        let from = meta.get("from").filter(|f| f.is_object());
        let field = |name: &str| {
            from.and_then(|f| f.get(name))
                .filter(|v| truthy(v))
                .cloned()
        };
        let addresses = |key: &str| {
            meta.get(key)
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .map(|item| {
                            item.get("address")
                                .filter(|a| !falsy(Some(*a)))
                                .map_or(String::new(), values::js)
                        })
                        .filter(|a| !a.is_empty())
                        .map(Value::String)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let mut payload = Map::new();
        payload.insert("id".into(), id.into());
        payload.insert("channel".into(), "email".into());
        payload.insert(
            "from".into(),
            field("address").unwrap_or_else(|| link.mailbox.clone()),
        );
        payload.insert(
            "from_name".into(),
            field("name").unwrap_or_else(|| "".into()),
        );
        payload.insert("to".into(), addresses("to").into());
        payload.insert("cc".into(), addresses("cc").into());
        payload.insert("subject".into(), subject.clone());
        payload.insert("text".into(), text.clone());
        // undefined JSON.stringify пропускает: ключа нет, если номера письма нет.
        if let Some(m) = meta.get("message_id") {
            payload.insert("message_id".into(), m.clone());
        }
        payload.insert(
            "in_reply_to".into(),
            meta.get("in_reply_to").cloned().unwrap_or(Value::Null),
        );
        payload.insert(
            "references".into(),
            meta.get("references")
                .filter(|r| r.is_array())
                .cloned()
                .unwrap_or(json!([])),
        );
        payload.insert("manager".into(), self.manager()?);
        payload.insert("deal_id".into(), deal.into());
        let files = self.file_links(id, files)?;
        payload.insert("attachments".into(), files.into());
        enqueue(
            self.db,
            "message.send",
            &Value::Object(payload),
            link.endpoint,
        )
    }

    // «Повторить» у неотправленного: статус снова pending, мостик получает то же событие.
    fn retry_message(&self, deal: i64, id: i64) -> std::result::Result<JsonResponse, Stop> {
        if let Some(refusal) = self.may_send(true) {
            return Ok(refusal);
        }
        let row = self
            .db
            .prepare_cached(FAILED_MESSAGE_SQL)?
            .query_row(named_params! {"@id": (id > 0).then_some(id)}, object)
            .optional()?;
        let text = |v: &Value| v.as_str().map(str::to_owned);
        let Some(row) = row.filter(|r| {
            r["deal_id"] == deal
                && matches!(r["kind"].as_str(), Some("message" | "email"))
                && r["direction"] == "outgoing"
                && r["source"] == "integration"
                && r["channel"].as_str().is_some_and(|c| !c.is_empty())
        }) else {
            return Ok(error(404, "Сообщение не найдено"));
        };
        const ONLY_FAILED: &str = "Повторить можно только неотправленное сообщение";
        if row["status"] != "failed" {
            return Ok(error(409, ONLY_FAILED));
        }
        let email = row["kind"] == "email";
        let channel = text(&row["channel"]).unwrap_or_default();
        let integration = row["integration_id"].as_i64();
        let (link, mailbox) = if email {
            (
                None,
                self.mail_links()?
                    .into_iter()
                    .find(|m| Some(m.id) == integration),
            )
        } else {
            (self.retry_link(integration, &channel)?, None)
        };
        if link.is_none() && mailbox.is_none() {
            return Ok(error(
                409,
                if email {
                    "Этот ящик не подключён"
                } else {
                    NOT_CONNECTED
                },
            ));
        }
        if let Some(link) = &link {
            Self::check_sender(link, &channel)?;
        }
        let files =
            serde_json::from_str::<Value>(row["attachments_json"].as_str().unwrap_or("null"))
                .ok()
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
        if !files.is_empty() && !self.p.may_attach_deal_files() {
            return Err(Stop::refuse(403, DENIED));
        }
        let reply = match row["reply_to_id"].as_i64() {
            Some(r) if r != 0 => self.comm_row(r)?,
            _ => None,
        };
        let changed = self.db.execute(
            "UPDATE deal_communications SET status='pending',error_text=NULL WHERE id=? AND status='failed'",
            [&row["id"].as_i64()],
        )?;
        if changed == 0 {
            return Ok(error(409, ONLY_FAILED));
        }
        let rid = row["id"].as_i64().unwrap_or_default();
        let files = files
            .iter()
            .map(|f| values::number(f) as i64)
            .collect::<Vec<_>>();
        if let Some(link) = &link {
            reserve(self.db, link.id, 1, now_ms())?;
            let reply_to = reply
                .and_then(|r| r.external)
                .map_or(Value::Null, Value::String);
            self.enqueue_message(
                link,
                rid,
                &channel,
                &text(&row["peer"]).unwrap_or_default(),
                &text(&row["body"]).unwrap_or_default(),
                Some(deal),
                reply_to,
                &files,
            )?;
        } else if let Some(mailbox) = &mailbox {
            let meta = serde_json::from_str::<Value>(
                row["meta_json"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("null"),
            )
            .ok()
            .and_then(|v| match v {
                Value::Object(m) => Some(m),
                _ => None,
            })
            .unwrap_or_default();
            self.enqueue_mail(
                mailbox,
                rid,
                &row["subject"],
                &row["body"],
                &meta,
                deal,
                &files,
            )?;
        }
        let event = json!({"what": "status", "communication_id": rid, "deal_id": deal});
        Ok(self.sent(200, rid, vec![event])?)
    }

    // Привязка переписки мессенджера к контакту сделки руками.
    fn link_contact(&self, deal: i64, thread: &str) -> std::result::Result<JsonResponse, Stop> {
        if !self.p.may_contact_client() {
            return Ok(error(403, BROWSER_ONLY));
        }
        let Some(contact) = optional_id(
            &body_of(self.body)["contact_id"],
            "Контакт не найден в сделке",
        )?
        else {
            return Err(Stop::refuse(400, "Укажите контакт сделки"));
        };
        let rows = self
            .db
            .prepare_cached(CONVERSATION_ROWS_SQL)?
            .query_map(named_params! {"@deal": deal, "@key": thread}, |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>>>()?;
        let Some((last, link, channel, _)) = rows.first().cloned() else {
            return Ok(error(404, "Переписка не найдена"));
        };
        let mut peers: Vec<String> = Vec::new();
        for (.., peer) in rows {
            if !peers.contains(&peer) {
                peers.push(peer);
            }
        }
        let Some(person) = self
            .deal_contacts(deal)?
            .into_iter()
            .find(|c| c.id == contact)
        else {
            return Err(Stop::refuse(400, "Контакт не найден в сделке"));
        };
        let raw: Option<String> = self
            .db
            .prepare_cached("SELECT channels_json FROM integration_links WHERE id=?")?
            .query_row([link], |r| r.get(0))
            .optional()?
            .flatten();
        let title = channels_of(raw.as_deref().unwrap_or(""))
            .into_iter()
            .find(|c| c.get("code").and_then(Value::as_str) == Some(&channel))
            .and_then(|c| c.get("title").and_then(Value::as_str).map(str::to_owned))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| channel.clone());
        for peer in &peers {
            self.db.prepare_cached(LINK_PEER_SQL)?.execute(
                named_params! {"@link": link, "@channel": channel, "@peer": peer, "@contact": contact},
            )?;
        }
        let changed = self
            .db
            .prepare_cached(LINK_ROWS_SQL)?
            .execute(named_params! {"@deal": deal, "@key": thread, "@contact": contact})?;
        // Контакт виден автору: имя пишется как есть.
        let name = person.name.unwrap_or_else(|| "null".into());
        self.db
            .prepare_cached("INSERT INTO activity (deal_id,user_id,event,via) VALUES (?,?,?,?)")?
            .execute(params![
                deal,
                self.p.me(),
                format!("Переписка {title} привязана к контакту: {name}"),
                self.p.via()
            ])?;
        let mut response = ok(json!({"ok": true, "changed": changed}));
        response.comms = vec![json!({"what": "status", "communication_id": last, "deal_id": deal})];
        Ok(response)
    }
}

// Запись в ленте руками и её правка. Видимость сделки уже проверил слой
// /deals/:id (personal.rs): seeDeal в самих маршрутах Node ничего не меняет.
impl Write<'_> {
    fn manual(&self, deal: i64) -> Result<JsonResponse> {
        let b = self.body;
        let kind = b["kind"].as_str().unwrap_or_default();
        let direction = b["direction"].as_str().unwrap_or_default();
        let subject = values::value(&b["subject"], 255);
        let text = values::value(&b["body"], 10000);
        if !matches!(kind, "call" | "email" | "message")
            || !matches!(direction, "incoming" | "outgoing")
            || text.is_empty()
        {
            return Ok(error(400, "Заполните запись о коммуникации"));
        }
        if !subject.is_empty() && kind != "email" {
            return Ok(error(400, "Тема доступна только для письма"));
        }
        let Some(files) = self.files_of(deal, &b["attachment_ids"])? else {
            return Ok(error(400, "Проверьте файлы записи"));
        };
        if !files.is_empty() && !self.p.can(crate::access::catalog::FILES_UPLOAD) {
            return Ok(error(403, DENIED));
        }
        // Запись руками уже прочитана: новыми бывают только входящие из подключений.
        self.db.execute(
            "INSERT INTO deal_communications (deal_id,user_id,kind,direction,subject,body,important,attachments_json,seen_at) VALUES (?,?,?,?,?,?,?,?,CURRENT_TIMESTAMP)",
            params![
                deal,
                self.p.me(),
                kind,
                direction,
                subject,
                text,
                b["important"] == true,
                stringify(json!(files)),
            ],
        )?;
        let id = self.db.last_insert_rowid();
        let mut response = ok(json!({"id": id}));
        response.status = 201;
        response.comms = vec![json!({"what": "new", "communication_id": id, "deal_id": deal})];
        Ok(response)
    }

    // «Важное» у любой записи, у звонка ещё «Итог звонка»: текст и файлы целиком.
    // У письма и сообщения текст не правится и молча пропускается.
    fn edit_record(&self, deal: i64, id: i64) -> Result<JsonResponse> {
        // Ключ со значением null — тоже «передан»: в Node это не undefined.
        let field = |key: &str| self.body.as_object().and_then(|o| o.get(key));
        let (important, body, files) = (field("important"), field("body"), field("attachment_ids"));
        if important.is_some_and(|v| !v.is_boolean()) {
            return Ok(error(400, "Укажите important: true или false"));
        }
        let Some((kind, old)) = self
            .db
            .query_row(
                "SELECT kind,body FROM deal_communications WHERE id=? AND deal_id=?",
                [id, deal],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()?
        else {
            return Ok(error(404, "Запись не найдена"));
        };
        let summary = kind == "call" && (body.is_some() || files.is_some());
        if important.is_none() && !summary {
            return Ok(error(
                400,
                if kind == "call" {
                    "Укажите итог звонка"
                } else {
                    "Укажите important: true или false"
                },
            ));
        }
        let old = old.unwrap_or_default();
        let mut text = old.as_str();
        if summary && let Some(raw) = body {
            let Some(s) = raw
                .as_str()
                .map(|s| s.trim_matches(space))
                .filter(|s| s.encode_utf16().count() <= 10000)
            else {
                return Ok(error(400, "Итог звонка — текст до 10 000 знаков"));
            };
            // Показанный роли текст со «скрыто» не стирает номер в базе.
            text = match self.p.keep_hidden_text(&old, s) {
                Ok(t) => t,
                Err(m) => return Ok(error(409, m)),
            };
        }
        let mut list = None;
        if summary && let Some(raw) = files {
            let Some(ids) = self.files_of(deal, raw)? else {
                return Ok(error(400, "Проверьте файлы итога звонка"));
            };
            if !ids.is_empty() && !self.p.can(crate::access::catalog::FILES_UPLOAD) {
                return Ok(error(403, DENIED));
            }
            list = Some(stringify(json!(ids)));
        }
        if let Some(v) = important {
            self.db.execute(
                "UPDATE deal_communications SET important=? WHERE id=?",
                params![v == true, id],
            )?;
        }
        let mut response = ok(match important {
            Some(v) => json!({"ok": true, "important": v}),
            None => json!({"ok": true}),
        });
        if summary {
            self.db.execute(
                "UPDATE deal_communications SET body=?,attachments_json=COALESCE(?,attachments_json) WHERE id=?",
                params![text, list, id],
            )?;
            self.deal_event(deal, "Итог звонка записан")?;
            response.comms =
                vec![json!({"what": "status", "communication_id": id, "deal_id": deal})];
        }
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_ids_follow_js() {
        let id = |v: Value| optional_id(&v, "x").ok().flatten();
        assert_eq!(id(json!(5)), Some(5));
        assert_eq!(id(json!("7")), Some(7));
        assert_eq!(id(json!(["8"])), Some(8));
        assert!(optional_id(&json!("1e1"), "x").is_err());
        assert!(optional_id(&json!(true), "x").is_err());
        assert!(optional_id(&json!(0), "x").is_err());
        assert_eq!(id(json!(null)), None);
        assert_eq!(uuid().unwrap().len(), 36);
    }
}
