//! План перед переносом. База только читается. Склейки считает тот же
//! поиск дублей и в том же порядке, что перенос; записям, которые перенос создал бы,
//! даются временные номера, поэтому вторая воронка видит «созданное» первой.
use super::{
    R,
    deals::{mapped_pipeline, name_key},
    export::Export,
    first, js,
    keys::{self, Hit, KeyIndex, Keys, Kind},
    live_row, map_get, number,
    people::{company_src, field_names},
    phones::Phones,
    trim, truthy,
};
use crate::sql::duplicates::person;
use indexmap::{IndexMap, IndexSet};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

// Временные номера выше любых настоящих.
const SYNTH: i64 = 1_000_000_000_000;
const MARGIN: f64 = 50.0 * 1024.0 * 1024.0;

#[derive(Clone, Deserialize, Serialize)]
pub struct PlanPipeline {
    pub id: i64,
    pub dir: PathBuf,
}

#[derive(Deserialize, Serialize)]
pub struct PlanJob {
    // Порядок — тот же, в каком воронки переносятся.
    pub pipelines: Vec<PlanPipeline>,
    pub loose: Option<PathBuf>,
    pub settings: Value,
    // Куда лягут вложения: место считается там.
    pub disk: PathBuf,
}

// Запись, которую перенос создал бы.
struct Synth {
    name: String,
    company: Option<i64>,
    src: IndexSet<String>,
}
struct Merge {
    src: IndexSet<String>,
    reason: &'static str,
}

struct Simulation<'a> {
    db: &'a Connection,
    index: KeyIndex<'a>,
    placed: HashMap<(Kind, String), i64>,
    names: HashMap<(Kind, String), String>,
    synth: Vec<Synth>,
    merges: IndexMap<(Kind, i64), Merge>,
}

fn at(id: i64) -> Option<usize> {
    (id >= SYNTH).then(|| (id - SYNTH) as usize)
}

impl Simulation<'_> {
    // Имя и компания карточки, настоящей или будущей. None — карточки нет или она в корзине.
    fn card(&self, kind: Kind, id: i64) -> R<Option<(String, Option<i64>)>> {
        if let Some(i) = at(id) {
            let s = &self.synth[i];
            return Ok(Some((s.name.clone(), s.company)));
        }
        Ok(live_row(self.db, kind.table(), id)?
            .map(|row| (js(&row["name"]), row["company_id"].as_i64())))
    }

    fn mapped(&self, kind: Kind, src: &str) -> R<Option<i64>> {
        if let Some(id) = self.placed.get(&(kind, src.to_owned())) {
            return Ok(Some(*id));
        }
        Ok(match map_get(self.db, kind.name(), src)? {
            Some(id) if self.card(kind, id)?.is_some() => Some(id),
            _ => None,
        })
    }

    fn place(&mut self, kind: Kind, item: &Value, keys: Keys) -> R<()> {
        let src = js(&item["id"]);
        let key = (kind, src.clone());
        self.names.insert(key.clone(), js(&item["name"]));
        if let Some(id) = self.mapped(kind, &src)? {
            let (name, company) = self.card(kind, id)?.unwrap_or_default();
            self.placed.insert(key, id);
            let person = person(&keys::contact_name(&name.into()));
            self.index.add(
                kind,
                id,
                Keys {
                    company,
                    person,
                    ..keys
                },
            );
            return Ok(());
        }
        if let Some(Hit { id, reason }) = self.index.find(kind, &keys)?
            && let Some((name, company)) = self.card(kind, id)?
        {
            let company = company.or(keys.company);
            let merge = self.merges.entry((kind, id)).or_insert_with(|| Merge {
                src: IndexSet::new(),
                reason,
            });
            merge.src.insert(src.clone());
            if let Some(i) = at(id) {
                let card = &mut self.synth[i];
                card.company = company;
                merge.src.extend(card.src.iter().cloned());
                card.src.insert(src);
            }
            self.placed.insert(key, id);
            let person = person(&keys::contact_name(&name.into()));
            self.index.add(
                kind,
                id,
                Keys {
                    company,
                    person,
                    ..keys
                },
            );
            return Ok(());
        }
        let id = SYNTH + self.synth.len() as i64;
        self.synth.push(Synth {
            name: js(&item["name"]),
            company: keys.company,
            src: IndexSet::from([src]),
        });
        self.placed.insert(key, id);
        self.index.add(kind, id, keys);
        Ok(())
    }

    fn run(&mut self, export: Export<'_>) -> R<()> {
        let custom = export.read("custom_fields")?;
        let names = field_names(&custom, "companies");
        export.each("companies", |c| {
            self.place(Kind::Company, &c, keys::company(&c, &names).info)
        })?;
        let names = field_names(&custom, "contacts");
        export.each("contacts", |c| {
            let company = match company_src(&c) {
                Some(src) => self.mapped(Kind::Company, &src)?,
                None => None,
            };
            let found = Phones::of_contact(&c, &names);
            self.place(
                Kind::Contact,
                &c,
                keys::contact(&c, &names, &found, company).info,
            )
        })
    }

    fn merges(self) -> Vec<Value> {
        let Self { names, merges, .. } = self;
        merges
            .into_iter()
            .map(|((kind, id), merge)| {
                let mut src: Vec<_> = merge.src.into_iter().collect();
                src.sort_by(|a, b| by_number(a, b));
                let titles: Vec<_> = src
                    .iter()
                    .map(|s| names.get(&(kind, s.clone())).cloned().unwrap_or_default())
                    .collect();
                json!({
                    "kind": kind.name(),
                    "srcIds": src,
                    "crmId": at(id).is_none().then_some(id),
                    "names": titles,
                    "reason": merge.reason,
                })
            })
            .collect()
    }
}

// Номера источника по возрастанию, прочие — как текст.
fn by_number(a: &str, b: &str) -> std::cmp::Ordering {
    let n = |s| crate::query::number(s).unwrap_or(f64::NAN);
    match (n(a), n(b)) {
        (x, y) if x.is_nan() || y.is_nan() || x == y => a.encode_utf16().cmp(b.encode_utf16()),
        (x, y) => x.total_cmp(&y),
    }
}

#[derive(Default)]
struct Tally {
    deals: usize,
    contacts: HashSet<String>,
    companies: HashSet<String>,
    notes: HashSet<String>,
    tasks: HashSet<String>,
    files: HashSet<String>,
    bytes: f64,
    owners: IndexSet<String>,
    users: HashMap<String, String>,
}

impl Tally {
    fn owner(&mut self, id: &Value) {
        if truthy(id) {
            self.owners.insert(js(id));
        }
    }

    fn add(&mut self, export: Export<'_>) -> R<()> {
        export.each("users", |u| {
            self.users.insert(js(&u["id"]), js(&u["name"]));
            Ok(())
        })?;
        let mut deals = HashSet::new();
        export.each("leads", |l| {
            deals.insert(js(&l["id"]));
            self.owner(&l["responsible_user_id"]);
            Ok(())
        })?;
        self.deals += deals.len();
        export.each("contacts", |c| {
            self.contacts.insert(js(&c["id"]));
            Ok(())
        })?;
        export.each("companies", |c| {
            self.companies.insert(js(&c["id"]));
            Ok(())
        })?;
        export.each("tasks", |t| {
            self.tasks.insert(js(&t["id"]));
            self.owner(&t["responsible_user_id"]);
            Ok(())
        })?;
        for entity in ["leads", "contacts", "companies"] {
            export.each_in("notes", entity, |n| {
                self.owner(&n["created_by"]);
                let id = js(&n["id"]);
                if n["note_type"] != "attachment" {
                    self.notes.insert(id);
                } else if super::numeric(&n["id"])
                    && !self.files.contains(&id)
                    && let Ok(meta) = fs::symlink_metadata(export.0.join("files").join(&id))
                    && meta.is_file()
                {
                    self.bytes += meta.len() as f64;
                    self.files.insert(id);
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}

// Свободное место там, куда пишет перенос: папки вложений может ещё не быть.
pub(super) fn free(dir: &Path) -> R<f64> {
    let dir = dir
        .ancestors()
        .find(|d| d.exists())
        .unwrap_or(Path::new("/"));
    let st = rustix::fs::statfs(dir).map_err(std::io::Error::from)?;
    Ok(st.f_bavail as f64 * st.f_bsize as f64)
}

pub fn compute(db: &Connection, job: &PlanJob) -> R<Value> {
    let mut simulation = Simulation {
        db,
        index: KeyIndex::new(db),
        placed: HashMap::new(),
        names: HashMap::new(),
        synth: vec![],
        merges: IndexMap::new(),
    };
    let mut tally = Tally::default();
    let dirs = job.pipelines.iter().map(|p| &p.dir).chain(&job.loose);
    for dir in dirs {
        simulation.run(Export(dir))?;
        tally.add(Export(dir))?;
    }
    let merges = simulation.merges();

    let mut taken: HashSet<String> = db
        .prepare("SELECT name FROM pipelines")?
        .query_map([], |r| r.get::<_, String>(0))?
        .map(|n| n.map(|n| name_key(&n)))
        .collect::<rusqlite::Result<_>>()?;
    let mut conflicts = vec![];
    for p in &job.pipelines {
        let source = Export(&p.dir).read("pipeline")?;
        let src = match &source["id"] {
            Value::Null => p.id.to_string(),
            id => js(id),
        };
        // Воронка уже переносилась: перенос дольёт в неё, имя не нужно.
        if mapped_pipeline(db, &source, &src)?.is_some() {
            continue;
        }
        let name = trim(&js(&source["name"])).to_owned();
        let explicit = super::list(&job.settings["pipelines"])
            .iter()
            .rfind(|s| number(&s["id"]) == p.id as f64)
            .and_then(|s| s["targetName"].as_str())
            .map(trim)
            .filter(|s| !s.is_empty());
        let wanted = explicit.unwrap_or(&name);
        if wanted.is_empty() || taken.insert(name_key(wanted)) {
            continue;
        }
        let system = super::or(first(&[&source["source"]]), || "ОМА".into());
        let suggest = (1..)
            .map(|n| match n {
                1 => format!("{wanted} ({system})"),
                n => format!("{wanted} ({system} {n})"),
            })
            .find(|s| taken.insert(name_key(s)))
            .expect("свободное имя найдётся");
        let mut conflict = json!({"id": p.id, "name": name, "suggest": suggest});
        // Имя выбрал человек: подсказка его не заменит, перенос ждёт другого имени.
        if explicit.is_some() {
            conflict["explicit"] = true.into();
        }
        conflicts.push(conflict);
    }

    let mut owners: Vec<_> = tally
        .owners
        .iter()
        .filter(|id| !truthy(&job.settings["users"][id.as_str()]))
        .collect();
    owners.sort_by(|a, b| by_number(a, b));
    let unmapped: Vec<_> = owners
        .into_iter()
        .map(|id| {
            let name = tally.users.get(id).filter(|s| !s.is_empty()).cloned();
            json!({"srcId": id, "name": name.unwrap_or_else(|| format!("#{id}"))})
        })
        .collect();
    Ok(json!({
        "counts": {
            "deals": tally.deals,
            "contacts": tally.contacts.len(),
            "companies": tally.companies.len(),
            "notes": tally.notes.len(),
            "tasks": tally.tasks.len(),
            "files": tally.files.len(),
            "fileBytes": tally.bytes,
        },
        "merges": merges,
        "nameConflicts": conflicts,
        "unmappedUsers": unmapped,
        "diskFree": free(&job.disk)?,
        "diskNeeded": (tally.bytes * 1.1).ceil() + MARGIN,
    }))
}
