//! Общие настройки без истории. Право и строки для проверок читаем под IMMEDIATE.
use crate::{
    access::{Policy, catalog::*},
    auth::JsonResponse,
    boot::{self, Read},
    query::Query,
    response::{error, ok, stringify},
    routes::id,
    space,
};
mod dictionaries;
mod fields;
mod integrations;
pub(crate) use dictionaries::renumber;
pub(crate) use fields::rebuild_inn_keys;
pub use integrations::{allowed_url, expires_at, local_host, media_host, media_url, public_v4};
mod pipelines;
mod references;
mod replies;
mod reports;
pub(crate) use reports::view as report_settings;
pub use reports::{guess_role, service_guess};
mod tags;
mod triggers;
use http::Method;
use rusqlite::{Connection, Result, params};
use serde_json::{Value, json};
use url::Url;

pub(crate) enum Edit {
    Account,
    Reports,
    Layout(i64),
    Shown,
    Tag,
    Form(i64),
    UpdateForm(i64),
    Template(Option<i64>),
    DeleteTemplate(i64),
    Group(Option<i64>),
    CreateReason,
    UpdateReason(i64),
    OrderReasons,
    DeleteReason(i64),
    CreateGroup,
    UpdateGroup(i64),
    DeleteGroup(i64),
    PipelineOrder,
    DealFieldOrder,
    CreateReply,
    UpdateReply(i64),
    DeleteReply(i64),
    CreateField,
    UpdateField(i64),
    RenameTag,
    DeleteTag,
    CreatePipeline,
    UpdatePipeline(i64),
    DeletePipeline(i64),
    StageOrder(i64),
    CreateStage,
    UpdateStage(i64),
    DeleteStage(i64, Option<i64>),
    CreateTrigger(i64),
    UpdateTrigger(i64),
    DeleteTrigger(i64),
    Automation(i64),
    DropAutomation(i64),
    CreateKey,
    RevokeKey(i64),
    CreateHook,
    UpdateHook(i64),
    DeleteHook(i64),
    RotateSecret(i64),
    // «Проверить» и «Повторить» у вебхука.
    TestHook(i64),
    RetryDelivery(i64, i64),
    CreateLink,
    UpdateLink(i64),
    DeleteLink(i64),
    RotateKey(i64),
}

impl Edit {
    pub(crate) fn parse(method: &Method, path: &str, query: &str) -> Option<(Right, Self)> {
        use Edit::*;
        Some(match (method.as_str(), path) {
            ("PUT", "reports/settings") => (SETTINGS_PIPELINES, Reports),
            ("PATCH", "settings") => (SETTINGS_MAINTENANCE, Account),
            ("POST", "user-groups") => (SETTINGS_USERS, Group(None)),
            ("PUT", "deal-fields-shown") => (SETTINGS_PIPELINES, Shown),
            ("PUT", "tag-colors") => (DEALS_EDIT, Tag),
            ("POST", "settings/message-templates") => (SETTINGS_INTEGRATIONS, Template(None)),
            ("POST", "loss-reasons") => (SETTINGS_PIPELINES, CreateReason),
            ("PUT", "loss-reasons/order") => (SETTINGS_PIPELINES, OrderReasons),
            ("POST", "pipeline-groups") => (SETTINGS_PIPELINES, CreateGroup),
            ("PUT", "pipeline-order") => (SETTINGS_PIPELINES, PipelineOrder),
            ("PUT", "deal-field-order") => (SETTINGS_PIPELINES, DealFieldOrder),
            ("POST", "settings/auto-replies") => (SETTINGS_INTEGRATIONS, CreateReply),
            ("POST", "custom-fields") => (SETTINGS_PIPELINES, CreateField),
            ("POST", "deal-tags/rename") => (SETTINGS_PIPELINES, RenameTag),
            ("POST", "deal-tags/delete") => (SETTINGS_PIPELINES, DeleteTag),
            ("POST", "pipelines") => (SETTINGS_PIPELINES, CreatePipeline),
            ("POST", "stages") => (SETTINGS_PIPELINES, CreateStage),
            ("POST", "integrations/keys") => (SETTINGS_INTEGRATIONS, CreateKey),
            ("POST", "integrations/webhooks") => (SETTINGS_INTEGRATIONS, CreateHook),
            ("POST", "integrations/links") => (SETTINGS_INTEGRATIONS, CreateLink),
            ("POST", _) if path.starts_with("integrations/") && path.matches('/').count() == 3 => {
                let (part, op) = path.split('/').nth(2).zip(path.rsplit('/').next())?;
                match (path.split('/').nth(1)?, op) {
                    ("webhooks", "rotate-secret") => {
                        (SETTINGS_INTEGRATIONS, RotateSecret(id(part)?))
                    }
                    ("webhooks", "test") => (SETTINGS_INTEGRATIONS, TestHook(id(part)?)),
                    ("links", "rotate-key") => (SETTINGS_INTEGRATIONS, RotateKey(id(part)?)),
                    _ => return None,
                }
            }
            ("POST", _)
                if path.starts_with("integrations/webhooks/") && path.matches('/').count() == 5 =>
            {
                match path.split('/').collect::<Vec<_>>().as_slice() {
                    [_, _, hook, "deliveries", delivery, "retry"] => (
                        SETTINGS_INTEGRATIONS,
                        RetryDelivery(id(hook)?, id(delivery)?),
                    ),
                    _ => return None,
                }
            }
            (_, _) if path.starts_with("stages/") && path.matches('/').count() == 2 => {
                let (part, op) = path.strip_prefix("stages/")?.split_once('/')?;
                let sid = id(part)?;
                match (method.as_str(), op) {
                    ("POST", "triggers") => (SETTINGS_PIPELINES, CreateTrigger(sid)),
                    ("PUT", "automation") => (SETTINGS_PIPELINES, Automation(sid)),
                    ("DELETE", "automation") => (SETTINGS_PIPELINES, DropAutomation(sid)),
                    _ => return None,
                }
            }
            ("DELETE", _) => {
                let (base, part) = path.rsplit_once('/')?;
                match base {
                    "settings/message-templates" => {
                        (SETTINGS_INTEGRATIONS, DeleteTemplate(id(part)?))
                    }
                    "loss-reasons" => (SETTINGS_PIPELINES, DeleteReason(id(part)?)),
                    "pipeline-groups" => (SETTINGS_PIPELINES, DeleteGroup(id(part)?)),
                    "settings/auto-replies" => (SETTINGS_INTEGRATIONS, DeleteReply(id(part)?)),
                    "pipelines" => (SETTINGS_PIPELINES, DeletePipeline(id(part)?)),
                    "triggers" => (SETTINGS_PIPELINES, DeleteTrigger(id(part)?)),
                    "integrations/keys" => (SETTINGS_INTEGRATIONS, RevokeKey(id(part)?)),
                    "integrations/webhooks" => (SETTINGS_INTEGRATIONS, DeleteHook(id(part)?)),
                    "integrations/links" => (SETTINGS_INTEGRATIONS, DeleteLink(id(part)?)),
                    // Этап для сделок можно передать и в адресе.
                    "stages" => {
                        let target = crate::query::positive(Query::bulk(query).single("move_to"));
                        (SETTINGS_PIPELINES, DeleteStage(id(part)?, target))
                    }
                    _ => return None,
                }
            }
            ("POST" | "PUT", _) => {
                let (part, op) = path.strip_prefix("pipelines/")?.split_once('/')?;
                let pid = id(part)?;
                match (method.as_str(), op) {
                    ("POST", "forms") => (SETTINGS_PIPELINES, Form(pid)),
                    ("PUT", "card-layout") => (SETTINGS_PIPELINES, Layout(pid)),
                    ("PUT", "stage-order") => (SETTINGS_PIPELINES, StageOrder(pid)),
                    _ => return None,
                }
            }
            ("PATCH", _) => {
                let (base, part) = path.rsplit_once('/')?;
                match base {
                    "forms" => (SETTINGS_PIPELINES, UpdateForm(id(part)?)),
                    "settings/message-templates" => {
                        (SETTINGS_INTEGRATIONS, Template(Some(id(part)?)))
                    }
                    "user-groups" => (SETTINGS_USERS, Group(Some(id(part)?))),
                    "loss-reasons" => (SETTINGS_PIPELINES, UpdateReason(id(part)?)),
                    "pipeline-groups" => (SETTINGS_PIPELINES, UpdateGroup(id(part)?)),
                    "settings/auto-replies" => (SETTINGS_INTEGRATIONS, UpdateReply(id(part)?)),
                    "custom-fields" => (SETTINGS_PIPELINES, UpdateField(id(part)?)),
                    "pipelines" => (SETTINGS_PIPELINES, UpdatePipeline(id(part)?)),
                    "stages" => (SETTINGS_PIPELINES, UpdateStage(id(part)?)),
                    "triggers" => (SETTINGS_PIPELINES, UpdateTrigger(id(part)?)),
                    "integrations/webhooks" => (SETTINGS_INTEGRATIONS, UpdateHook(id(part)?)),
                    "integrations/links" => (SETTINGS_INTEGRATIONS, UpdateLink(id(part)?)),
                    _ => return None,
                }
            }
            _ => return None,
        })
    }

    pub(crate) fn apply(&self, db: &Connection, p: &Policy<'_>, b: &Value) -> Result<JsonResponse> {
        match self {
            Self::Reports => reports::put(db, b),
            Self::Layout(pid) => references::layout(db, *pid, b),
            Self::Shown => references::shown(db, b),
            Self::Tag => references::tag(db, p, b),
            Self::Form(pid) => references::form(db, *pid, b),
            Self::UpdateForm(id) => references::update_form(db, *id, b),
            Self::Template(id) => references::template(db, *id, b),
            Self::DeleteTemplate(id) => references::delete_template(db, *id),
            Self::Account => account(db, p, b),
            Self::Group(group) => user_group(db, *group, b),
            Self::CreateReason => dictionaries::create_reason(db, b),
            Self::UpdateReason(id) => dictionaries::update_reason(db, p, Some(*id), b),
            Self::OrderReasons => dictionaries::order_reasons(db, p, b),
            Self::DeleteReason(id) => dictionaries::delete_reason(db, Some(*id)),
            Self::CreateGroup => dictionaries::create_group(db, b),
            Self::UpdateGroup(id) => dictionaries::update_group(db, Some(*id), b),
            Self::DeleteGroup(id) => dictionaries::delete_group(db, Some(*id)),
            Self::PipelineOrder => dictionaries::pipeline_order(db, b),
            Self::DealFieldOrder => dictionaries::deal_field_order(db, b),
            Self::CreateReply => replies::create(db, b),
            Self::UpdateReply(id) => replies::update(db, *id, b),
            Self::DeleteReply(id) => replies::delete(db, *id),
            Self::CreateField => fields::create(db, b),
            Self::UpdateField(id) => fields::update(db, *id, b),
            Self::RenameTag => tags::rename(db, p, b),
            Self::DeleteTag => tags::delete(db, p, b),
            Self::CreatePipeline => pipelines::create(db, b),
            Self::UpdatePipeline(id) => pipelines::update(db, *id, b),
            Self::DeletePipeline(id) => pipelines::delete(db, *id),
            Self::StageOrder(id) => pipelines::stage_order(db, *id, b),
            Self::CreateStage => pipelines::create_stage(db, b),
            Self::UpdateStage(id) => pipelines::update_stage(db, *id, b),
            Self::DeleteStage(id, target) => pipelines::delete_stage(db, p, *id, *target, b),
            Self::CreateTrigger(id) => triggers::create(db, *id, b),
            Self::UpdateTrigger(id) => triggers::update(db, *id, b),
            Self::DeleteTrigger(id) => triggers::delete(db, *id),
            Self::Automation(id) => triggers::automation(db, *id, b),
            Self::DropAutomation(id) => triggers::drop_automation(db, *id),
            Self::CreateKey => integrations::create_key(db, b),
            Self::RevokeKey(id) => integrations::revoke_key(db, *id),
            Self::CreateHook => integrations::create_hook(db, b),
            Self::UpdateHook(id) => integrations::update_hook(db, *id, b),
            Self::DeleteHook(id) => integrations::delete_hook(db, *id),
            Self::RotateSecret(id) => integrations::rotate_secret(db, *id),
            Self::TestHook(id) => integrations::test_hook(db, *id),
            Self::RetryDelivery(hook, delivery) => {
                integrations::retry_delivery(db, *hook, *delivery)
            }
            Self::CreateLink => integrations::create_link(db, b),
            Self::UpdateLink(id) => integrations::update_link(db, *id, b),
            Self::DeleteLink(id) => integrations::delete_link(db, *id),
            Self::RotateKey(id) => integrations::rotate_key(db, *id),
        }
    }
}

fn required(v: &Value, max: usize) -> Option<&str> {
    let s = v.as_str()?.trim_matches(space);
    (!s.is_empty() && s.encode_utf16().count() <= max).then_some(s)
}

fn created(v: Value) -> JsonResponse {
    JsonResponse::new(201, stringify(v))
}

fn public_url(v: &Value) -> Option<String> {
    let raw = v.as_str()?;
    if raw.is_empty() {
        return Some(String::new());
    }
    if raw.encode_utf16().count() > 200
        || raw.contains(space)
        || raw.contains(['\\', '?', '#', '@'])
    {
        return None;
    }
    let (scheme, host) = raw.split_once("://")?;
    let host = host.strip_suffix('/').unwrap_or(host);
    if !matches!(scheme.to_ascii_lowercase().as_str(), "https" | "http")
        || host.contains('/')
        || host.ends_with(':')
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    let name = url.host_str()?;
    if !name.starts_with('[')
        && name.split('.').any(|part| {
            part.is_empty() || !part.bytes().all(|c| c == b'-' || c.is_ascii_alphanumeric())
        })
    {
        return None;
    }
    let origin = url.origin().ascii_serialization();
    (origin.len() <= 200).then_some(origin)
}

fn save(db: &Connection, key: &str, v: &str) -> Result<()> {
    db.execute("INSERT INTO app_settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[key,v])?;
    Ok(())
}

fn account(db: &Connection, p: &Policy<'_>, b: &Value) -> Result<JsonResponse> {
    let name = required(&b["name"], 120);
    if b.get("name").is_some() && name.is_none() {
        return Ok(error(400, "Укажите название аккаунта"));
    }
    if b.get("lang").is_some() && !matches!(b["lang"].as_str(), Some("ru" | "en" | "sr")) {
        return Ok(error(400, "Проверьте язык"));
    }
    if b.get("currency").is_some()
        && !matches!(b["currency"].as_str(), Some("RUB" | "EUR" | "RSD" | "USD"))
    {
        return Ok(error(400, "Проверьте валюту"));
    }
    let url = public_url(&b["public_url"]);
    if b.get("public_url").is_some() && url.is_none() {
        return Ok(error(400, "Проверьте адрес CRM: https://crm.example.ru"));
    }
    for (key, value) in [
        ("name", name),
        ("public_url", url.as_deref()),
        ("lang", b["lang"].as_str()),
        ("currency", b["currency"].as_str()),
    ] {
        if let Some(v) = value {
            save(db, key, v)?
        }
    }
    boot::read(db, p, &Read::Settings, &Query::default())
}

fn user_group(db: &Connection, group: Option<i64>, b: &Value) -> Result<JsonResponse> {
    // При неподходящем Content-Type в Node чтение req.body.name предшествует поиску группы.
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    if let Some(id) = group
        && !db
            .prepare_cached("SELECT 1 FROM user_groups WHERE id=?")?
            .exists([id])?
    {
        return Ok(error(404, "Группа не найдена"));
    }
    let Some(name) = required(&b["name"], 120) else {
        return Ok(error(400, "Укажите название группы"));
    };
    if db
        .prepare_cached("SELECT 1 FROM user_groups WHERE lower(name)=lower(?) AND id IS NOT ?")?
        .exists(params![name, group])?
    {
        return Ok(error(409, "Такая группа уже есть"));
    }
    if let Some(id) = group {
        db.execute(
            "UPDATE user_groups SET name=? WHERE id=?",
            params![name, id],
        )?;
        Ok(ok(json!({"id":id,"name":name})))
    } else {
        db.execute("INSERT INTO user_groups(name) VALUES(?)", [name])?;
        Ok(created(
            json!({"id":db.last_insert_rowid(),"name":name,"members":0}),
        ))
    }
}

#[test]
fn origin_only() {
    for raw in [
        "https://a:/",
        "http://a/..",
        "http://a?",
        "http://user@a",
        "https://a_b",
        "http:////a",
    ] {
        assert_eq!(public_url(&json!(raw)), None);
    }
    assert_eq!(
        public_url(&json!("HTTPS://ПРИМЕР.РФ:443/")).as_deref(),
        Some("https://xn--e1afmkfd.xn--p1ai")
    );
}
