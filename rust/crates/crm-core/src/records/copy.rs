//! Копия воронки и массовое «Копировать в».
//! Проверки читают снимок и собирают задание. Пишет его дочерний процесс сервера одной
//! транзакцией: у своего подключения молчат вебхуки и история полей.
use super::{enter::Rules, *};
use crate::{access::catalog::DEALS_CREATE, import::Scope};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, time::SystemTime};

// Предел одной копии, как у прочих массовых действий: больше ворота записи держали бы минутами.
const MAX: usize = 10_000;
const BATCH: usize = 500;
const SUFFIX: &str = " (копия)";

#[derive(Clone, Copy)]
pub enum Copy {
    Pipeline(i64),
    Deals,
}

// Готовый допуск из Policy::copy_grant.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Grant {
    actor: i64,
    via: Option<String>,
    owner_id: Option<i64>,
    owners: BTreeMap<String, Option<i64>>,
    fallback_owner: i64,
    field_ids: Vec<i64>,
    loss_reason: String,
}

#[derive(Deserialize, Serialize)]
enum Task {
    Pipeline { id: i64, name: String, assign: bool },
    Deals { ids: Vec<i64>, stage: i64 },
}

#[derive(Deserialize, Serialize)]
pub struct Job {
    path: PathBuf,
    grant: Grant,
    scope: Scope,
    task: Task,
    hold: std::time::Duration,
}

/// Проверенное задание и то, что нужно для ответа после записи.
pub struct Plan {
    pub job: Job,
    /// Сколько сделок прибавится.
    pub count: usize,
    hidden: Vec<Value>,
}

#[derive(Default, Deserialize, Serialize)]
pub struct Done {
    pipeline: i64,
    stage: i64,
    assigned: usize,
    copied: usize,
    first: Option<i64>,
}

/// Ошибка данных идёт человеку как есть, сбой — в журнал сервера.
pub enum Failure {
    Data(String),
    Crash(String),
}
impl From<rusqlite::Error> for Failure {
    fn from(e: rusqlite::Error) -> Self {
        Self::Crash(e.to_string())
    }
}

impl Plan {
    pub fn answer(self, done: &Done) -> JsonResponse {
        match self.job.task {
            Task::Pipeline { name, .. } => JsonResponse::new(
                201,
                stringify(json!({
                    "id": done.pipeline,
                    "name": name,
                    "stage_id": done.stage,
                    "copied": done.copied,
                    "assigned": done.assigned,
                    "hidden": self.hidden,
                })),
            ),
            Task::Deals { .. } => {
                ok(json!({"ok": true, "copied": done.copied, "first_id": done.first}))
            }
        }
    }
}

fn limit_text(count: usize) -> String {
    let show = |n: usize| {
        let s = n.to_string();
        let mut out = String::new();
        for (i, c) in s.char_indices() {
            if i != 0 && (s.len() - i).is_multiple_of(3) {
                out.push('\u{a0}');
            }
            out.push(c);
        }
        out
    };
    format!(
        "Сделок в воронке: {}. Копия воронки берёт не больше {}: создайте воронку и скопируйте сделки частями через «Копировать в»",
        show(count),
        show(MAX)
    )
}

// Живые сделки воронки в пределах видимости: этапы, затем сделки этапа по idx_deals_stage_live.
fn pipeline_deals<T: rusqlite::types::FromSql>(
    db: &Connection,
    scope: &Scope,
    pipeline: i64,
    columns: &str,
    tail: &str,
) -> Result<Vec<T>> {
    let sql = format!(
        "SELECT {columns} FROM stages s CROSS JOIN deals d ON d.stage_id=s.id WHERE s.pipeline_id=@pipeline AND d.deleted_at IS NULL AND {} {tail}",
        scope.deal
    );
    crate::import::query(db, &sql, Some(scope), &[("@pipeline", &pipeline)], |r| {
        r.get(0)
    })
}

impl Write<'_> {
    pub(crate) fn copy(&self, kind: Copy) -> Result<std::result::Result<Plan, JsonResponse>> {
        match kind {
            Copy::Pipeline(id) => self.copy_pipeline(id),
            Copy::Deals => self.copy_deals(),
        }
    }

    // Ответственный копий: номер — один на все, null и "source" — как в исходной.
    fn copy_owner(&self) -> Result<std::result::Result<Option<i64>, JsonResponse>> {
        let raw = &self.body["owner_id"];
        if raw.is_null() || raw == "source" {
            return Ok(Ok(None));
        }
        let owner = values::int(raw).unwrap_or_default();
        Ok(if !self.p.active_user(owner)? {
            Err(error(400, "Проверьте ответственного"))
        } else if !self.p.may_assign_owner(owner)? {
            Err(self.owner_denied())
        } else {
            Ok(Some(owner))
        })
    }

    fn copy_job(
        &self,
        owner: Option<i64>,
        sources: &[Option<i64>],
        reason: &str,
        task: Task,
    ) -> Result<Job> {
        let sources = if owner.is_none() { sources } else { &[] };
        let grant = self.p.copy_grant(owner, sources, reason)?;
        Ok(Job {
            path: self.db.path().ok_or(rusqlite::Error::InvalidQuery)?.into(),
            grant: serde_json::from_value(grant).map_err(|_| rusqlite::Error::InvalidQuery)?,
            scope: self.p.import_scope(),
            task,
            hold: crate::import::routes::hold("COPY_TEST_SLEEP_MS"),
        })
    }

    fn copy_pipeline(&self, id: i64) -> Result<std::result::Result<Plan, JsonResponse>> {
        if !self.p.may_copy_pipeline() {
            return Ok(Err(error(
                403,
                "Копировать воронку может только администратор",
            )));
        }
        let source = if self.p.visible(Record::Pipeline, id, Trash::Live)? {
            self.db
                .query_row("SELECT name FROM pipelines WHERE id=?", [id], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
        } else {
            None
        };
        let Some(source) = source else {
            return Ok(Err(error(404, "Воронка не найдена")));
        };
        let b = self.body;
        if b.is_null() {
            return Ok(Err(error(500, "Ошибка сервера")));
        }
        let name = if b["name"].is_null() {
            truncate(&source, 120 - SUFFIX.chars().count()) + SUFFIX
        } else {
            match b["name"].as_str().map(|s| s.trim_matches(space)) {
                Some(s) if !s.is_empty() && s.encode_utf16().count() <= 120 => s.to_owned(),
                _ => return Ok(Err(error(400, "Укажите название"))),
            }
        };
        let owner = match self.copy_owner()? {
            Ok(owner) => owner,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let scope = self.p.import_scope();
        let count = pipeline_deals::<i64>(self.db, &scope, id, "COUNT(*)", "")?[0] as usize;
        if count > MAX {
            return Ok(Err(error(400, &limit_text(count))));
        }
        let owners = match owner {
            Some(owner) => vec![Some(owner)],
            None => pipeline_deals(self.db, &scope, id, "DISTINCT d.owner_id", "")?,
        };
        let assign = !(b["assign"] == false || b["assign"] == "false" || b["assign"] == "0");
        // Ответственные копий, которые их не увидят: назначить им воронку в «Сотрудниках».
        let ids = owners.iter().flatten().copied().collect::<Vec<_>>();
        let hidden = self
            .p
            .copy_hidden_owners(&ids, id, assign)?
            .into_iter()
            .map(|(id, name)| json!({"id": id, "name": name}))
            .collect();
        let job = self.copy_job(owner, &owners, "", Task::Pipeline { id, name, assign })?;
        Ok(Ok(Plan { job, count, hidden }))
    }

    fn copy_deals(&self) -> Result<std::result::Result<Plan, JsonResponse>> {
        let b = self.body;
        if b.is_null() {
            return Ok(Err(error(500, "Ошибка сервера")));
        }
        let stage = values::int(&b["stage_id"]).unwrap_or_default();
        // Этап невидимой воронки — как несуществующий.
        if !self.p.may_copy_deals_to(stage)? {
            return Ok(Err(error(400, "Этап не найден")));
        }
        let reason = if b["loss_reason"].is_null() {
            Some("")
        } else {
            deal::reason(&b["loss_reason"])
        };
        let Some(reason) = reason else {
            return Ok(Err(error(400, "Проверьте причину отказа")));
        };
        let lost = self
            .db
            .query_row("SELECT kind='lost' FROM stages WHERE id=?", [stage], |r| {
                r.get::<_, bool>(0)
            })
            .optional()?
            .unwrap_or_default();
        if lost && deal::missing(reason) {
            return Ok(Err(error(400, deal::REQUIRED)));
        }
        let ids = match self.batch_ids()? {
            Ok(ids) => ids,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let mut ids_seen = self.p.seen_ids(Record::Deal, &ids)?;
        if ids_seen.len() != ids.len() {
            return Ok(Err(error(404, "Одна из сделок не найдена")));
        }
        ids_seen.sort_unstable();
        let owner = match self.copy_owner()? {
            Ok(owner) => owner,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let owners = if owner.is_none() {
            self.db
                .prepare("SELECT DISTINCT owner_id FROM deals WHERE id IN (SELECT value FROM json_each(?))")?
                .query_map([stringify(&ids_seen)], |r| r.get(0))?
                .collect::<Result<Vec<_>>>()?
        } else {
            vec![]
        };
        let reason = if lost { reason } else { "" };
        let count = ids_seen.len();
        let task = Task::Deals {
            ids: ids_seen,
            stage,
        };
        let job = self.copy_job(owner, &owners, reason, task)?;
        Ok(Ok(Plan {
            job,
            count,
            hidden: vec![],
        }))
    }
}

struct Source {
    id: i64,
    owner: Option<i64>,
    // Название, компания, контакт, бюджет, источник, теги и описание как есть.
    values: [rusqlite::types::Value; 7],
}

struct Copier<'a> {
    db: &'a Connection,
    grant: &'a Grant,
    fields: String,
    rules: Rules<'a>,
}

impl Copier<'_> {
    // Ответственного, который сменился между проверкой и записью, заменяет сам копирующий.
    fn owner(&self, source: Option<i64>) -> Option<i64> {
        if self.grant.owner_id.is_some() {
            return self.grant.owner_id;
        }
        let key = source.map_or_else(|| "null".to_owned(), |id| id.to_string());
        *self
            .grant
            .owners
            .get(&key)
            .unwrap_or(&Some(self.grant.fallback_owner))
    }

    // enter: копия входит в этап как новая сделка и запускает его правила. У копии воронки
    // правил ещё нет.
    fn deals(&self, ids: &[i64], stage: i64, enter: bool, done: &mut Done) -> Result<()> {
        // Контакт и компания из корзины не переносятся.
        let mut read = self.db.prepare("SELECT d.id,d.owner_id,d.name,(SELECT co.id FROM companies co WHERE co.id=d.company_id AND co.deleted_at IS NULL),(SELECT c.id FROM contacts c WHERE c.id=d.contact_id AND c.deleted_at IS NULL),d.price,d.source,d.tags,d.description FROM deals d WHERE d.id IN (SELECT value FROM json_each(?)) AND d.deleted_at IS NULL ORDER BY d.id")?;
        let mut insert = self.db.prepare("INSERT INTO deals (name,company_id,contact_id,price,source,tags,description,stage_id,owner_id,loss_reason) VALUES (?,?,?,?,?,?,?,?,?,?)")?;
        let mut contacts = self.db.prepare("INSERT INTO deal_contacts (deal_id,contact_id,created_at) SELECT ?1,dc.contact_id,dc.created_at FROM deal_contacts dc CROSS JOIN contacts c ON c.id=dc.contact_id WHERE dc.deal_id=?2 AND c.deleted_at IS NULL")?;
        // От списка полей к значению по первичному ключу: индекса по одной записи нет.
        let mut fields = self.db.prepare("INSERT INTO custom_field_values (field_id,entity_id,value) SELECT v.field_id,?1,v.value FROM json_each(?3) f CROSS JOIN custom_field_values v ON v.field_id=f.value AND v.entity_id=?2 WHERE v.value<>''")?;
        let mut event = self
            .db
            .prepare("INSERT INTO activity (deal_id,user_id,event,via) VALUES (?,?,?,?)")?;
        for part in ids.chunks(BATCH) {
            let rows = read
                .query_map([stringify(part)], |r| {
                    Ok(Source {
                        id: r.get(0)?,
                        owner: r.get(1)?,
                        values: [
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                        ],
                    })
                })?
                .collect::<Result<Vec<_>>>()?;
            for Source { id, owner, values } in rows {
                let [name, company, contact, price, source, tags, description] = values;
                let copy = insert.insert(params![
                    name,
                    company,
                    contact,
                    price,
                    source,
                    tags,
                    description,
                    stage,
                    self.owner(owner),
                    self.grant.loss_reason,
                ])?;
                contacts.execute((copy, id))?;
                if !self.grant.field_ids.is_empty() {
                    fields.execute((copy, id, &self.fields))?;
                }
                event.execute((
                    copy,
                    self.grant.actor,
                    format!("Сделка создана как копия #{id}"),
                    self.rules.via,
                ))?;
                if enter {
                    let now = SystemTime::now().into();
                    self.rules.enter_as(copy, stage, self.grant.actor, 0, now)?;
                }
                done.copied += 1;
                done.first.get_or_insert(copy);
            }
        }
        Ok(())
    }

    // Новая воронка рядом с исходной: этапы, их роли в отчётах, вид карточки, доступ
    // тех же сотрудников и живые сделки на первом рабочем этапе.
    fn pipeline(
        &self,
        scope: &Scope,
        id: i64,
        name: &str,
        assign: bool,
    ) -> std::result::Result<Done, Failure> {
        let db = self.db;
        let source = db
            .query_row(
                "SELECT sort_order,group_id,archived_at IS NOT NULL FROM pipelines WHERE id=?",
                [id],
                |r| {
                    Ok((
                        r.get::<_, rusqlite::types::Value>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, bool>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((order, group, archived)) = source else {
            return Err(Failure::Data("Воронка не найдена".into()));
        };
        // Копия архивной встаёт в конец своей группы: renumber ставит 1e9 последним.
        let order = if archived { 1e9.into() } else { order };
        let pipeline = db
            .prepare("INSERT INTO pipelines (name,sort_order,group_id) VALUES (?,?,?)")?
            .insert((name, order, group))?;
        let stages = db
            .prepare("SELECT id,kind FROM stages WHERE pipeline_id=? ORDER BY sort_order,id")?
            .query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<Vec<_>>>()?;
        let mut first = None;
        for (stage, kind) in stages {
            let copy = db
                .prepare_cached("INSERT INTO stages (pipeline_id,name,color,sort_order,kind) SELECT ?,name,color,sort_order,kind FROM stages WHERE id=?")?
                .insert((pipeline, stage))?;
            db.prepare_cached("INSERT INTO report_stage_roles (stage_id,role) SELECT ?,role FROM report_stage_roles WHERE stage_id=?")?
                .execute((copy, stage))?;
            if kind == "active" {
                first.get_or_insert(copy);
            }
        }
        let Some(stage) = first else {
            return Err(Failure::Data("В воронке нет рабочего этапа".into()));
        };
        db.execute("INSERT INTO deal_card_layouts (pipeline_id,fields_json,show_avatar) SELECT ?,fields_json,show_avatar FROM deal_card_layouts WHERE pipeline_id=?", (pipeline, id))?;
        crate::shared::renumber(db)?;
        let mut done = Done {
            pipeline,
            stage,
            ..Done::default()
        };
        if assign {
            let people = db
                .prepare("SELECT up.user_id,u.name FROM user_pipelines up JOIN users u ON u.id=up.user_id WHERE up.pipeline_id=? ORDER BY up.user_id")?
                .query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>>>()?;
            for (user, title) in people {
                let added = db.execute(
                    "INSERT OR IGNORE INTO user_pipelines (user_id,pipeline_id) VALUES (?,?)",
                    (user, pipeline),
                )?;
                if added == 0 {
                    continue;
                }
                db.execute(
                    "INSERT INTO access_activity (target_type,target_id,target_name,user_id,event,via) VALUES ('user',?,?,?,?,?)",
                    (
                        user,
                        &title,
                        self.grant.actor,
                        format!("{title}: воронки: + {name}"),
                        self.rules.via,
                    ),
                )?;
                done.assigned += 1;
            }
        }
        let ids = pipeline_deals::<i64>(db, scope, id, "d.id", "ORDER BY d.id")?;
        // Предел проверен до очереди, но за время ожидания сделок могло прибавиться.
        if ids.len() > MAX {
            return Err(Failure::Data(limit_text(ids.len())));
        }
        self.deals(&ids, stage, false, &mut done)?;
        Ok(done)
    }
}

/// Записать копию. alive спрашивают перед COMMIT: осиротевший процесс не должен
/// записать то, чего уже не ждут. При ошибке транзакцию откатит закрытие подключения.
pub fn run(job: &Job, alive: impl FnOnce() -> bool) -> std::result::Result<Done, Failure> {
    let grant = &job.grant;
    let db = crate::import::open(&job.path, grant.actor, true, true)?;
    // Событие вебхука не вставляется, триггер, который его создавал, идёт дальше.
    db.execute_batch(
        "CREATE TEMP TRIGGER copy_mute_webhooks BEFORE INSERT ON main.webhook_events BEGIN SELECT RAISE(IGNORE); END;
         BEGIN IMMEDIATE",
    )?;
    let actor = Actor::detached();
    let copier = Copier {
        db: &db,
        grant,
        fields: stringify(&grant.field_ids),
        rules: Rules {
            db: &db,
            actor: &actor,
            via: match grant.via.as_deref() {
                Some("mcp") => Some("mcp"),
                Some(_) => Some("api"),
                None => None,
            },
        },
    };
    let done = match &job.task {
        Task::Pipeline { id, name, assign } => copier.pipeline(&job.scope, *id, name, *assign)?,
        Task::Deals { ids, stage } => {
            if !db
                .prepare("SELECT 1 FROM stages WHERE id=?")?
                .exists([stage])?
            {
                return Err(Failure::Data("Этап не найден".into()));
            }
            let mut done = Done::default();
            copier.deals(ids, *stage, true, &mut done)?;
            done
        }
    };
    if !job.hold.is_zero() {
        std::thread::sleep(job.hold);
    }
    if !alive() {
        return Err(Failure::Crash("Сервер остановлен".into()));
    }
    db.execute_batch("COMMIT")?;
    Ok(done)
}

impl Copy {
    pub(crate) fn parse(
        method: &str,
        path: &str,
    ) -> Option<(crate::access::route::Declaration, Self)> {
        let parts = path.split('/').collect::<Vec<_>>();
        Some(match (method, parts.as_slice()) {
            ("POST", ["deals", "bulk-copy"]) => (Declaration::need(&[DEALS_CREATE]), Self::Deals),
            ("POST", ["pipelines", n, "copy"]) => (
                Declaration::need(&[SETTINGS_PIPELINES, DEALS_CREATE]),
                Self::Pipeline(id(n)?),
            ),
            _ => return None,
        })
    }

    pub(crate) fn plan(
        self,
        db: &Connection,
        p: &Policy<'_>,
        headers: &HeaderMap,
        body: &Value,
    ) -> Result<std::result::Result<Plan, JsonResponse>> {
        Write {
            db,
            p,
            actor: &Actor::detached(),
            body,
            lang: "ru",
            headers: Some(headers),
        }
        .copy(self)
    }
}

#[test]
fn limit_is_spaced() {
    assert!(
        limit_text(10_001).starts_with(
            "Сделок в воронке: 10\u{a0}001. Копия воронки берёт не больше 10\u{a0}000: "
        )
    );
}
