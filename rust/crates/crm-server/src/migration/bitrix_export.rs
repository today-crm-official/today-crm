//! Выгрузка из Битрикс24 в папку того же вида, что у ОМА.
//! Кроме общих файлов, здесь есть свои: bitrix_fields, bitrix_work и bitrix_notes (полный список
//! примечаний: notes.json несёт только выбранные вложения, и смена выбора не требует новой выгрузки).
use super::{
    amo_export::{ENTITIES, Options, Steps, Storage, download_files, finish, note_counts, wanted},
    bitrix_client::{BATCH, BitrixClient},
    bitrix_records::{
        Origin, activity, add_notes, fields_of, key, person, record, stage, supported, task, unix,
        user_id,
    },
    disk::{self, ArrayFile, Look},
    error::{Error, Result},
    js,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

/// Экран и папки требуют положительного номера воронки, а у основного направления номер 0.
/// 1 отводим лидам, направления 0, 1, … получают номера 2, 3, … только на экране и в путях.
pub const LEADS: i64 = 1;
fn kind_of(id: i64) -> &'static str {
    if id == LEADS { "lead" } else { "deal" }
}
fn filter_of(id: i64) -> Value {
    if id == LEADS {
        json!({})
    } else {
        json!({"CATEGORY_ID": id - 2})
    }
}
fn entity_type(kind: &Value) -> Value {
    match kind.as_str() {
        Some("deal") => 2.into(),
        Some("lead") => 1.into(),
        Some("contact") => 3.into(),
        Some("company") => 4.into(),
        _ => Value::Null,
    }
}
fn people_select() -> Value {
    json!(["*", "UF_*", "PHONE", "EMAIL", "WEB"])
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

// --- обзор ---

pub async fn overview(client: &BitrixClient) -> Result<Value> {
    let mut categories = client
        .pages("crm.category.list", json!({"entityTypeId": 2}))
        .key("categories")
        .all()
        .await?;
    let sort = |c: &Value| Some(js::number_at(c, "sort")).filter(|n| !n.is_nan());
    categories.sort_by(|a, b| {
        sort(a)
            .unwrap_or_default()
            .total_cmp(&sort(b).unwrap_or_default())
    });
    let mut pipelines: Vec<_> = categories
        .iter()
        .map(|c| {
            js::object([
                ("id", Some(js::json_number(js::number_at(c, "id") + 2.))),
                ("name", c.get("name").cloned()),
                ("archived", Some(false.into())),
            ])
        })
        .collect();
    pipelines
        .push(json!({"id": LEADS, "name": "Лиды Битрикс24", "archived": false, "leads": true}));
    let users = client
        .pages("user.get", json!({"sort": "ID", "order": "ASC"}))
        .all()
        .await?;
    let users: Vec<_> = users
        .iter()
        .map(|r| {
            let named = Value::from(person(r));
            let number = Value::from(format!("#{}", js::string(&r["ID"])));
            json!({
                "id": user_id(&client.base, &r["ID"]),
                "name": js::or(&[&named, &r["EMAIL"], &number]),
                "email": js::or(&[&r["EMAIL"], &json!("")]),
            })
        })
        .collect();
    Ok(json!({
        "source": "bitrix24",
        "account": {"name": client.base.trim_start_matches("https://")},
        "pipelines": pipelines,
        "users": users,
    }))
}

pub async fn count(client: &BitrixClient, id: i64) -> Result<u64> {
    let params = json!({"select": ["ID"], "filter": filter_of(id), "start": 0});
    let data = client
        .call(&format!("crm.{}.list", kind_of(id)), &params)
        .await?;
    Ok(match &data["total"] {
        Value::Null => items(&data["result"]).len() as u64,
        total => js::number(total) as u64,
    })
}

// --- по карточкам ---

// Связи и комментарии Битрикс24 отдаёт по одной карточке. Обходим до 50 карточек за запрос; для
// тех, у кого остались страницы, повторяем только их команды.
async fn for_cards(
    client: &BitrixClient,
    count: usize,
    method: &str,
    params: impl Fn(usize) -> Value,
    mut consume: impl FnMut(usize, &[Value]),
) -> Result<()> {
    for from in (0..count).step_by(BATCH) {
        let mut queue: Vec<(usize, f64)> =
            (from..count.min(from + BATCH)).map(|i| (i, 0.)).collect();
        while !queue.is_empty() {
            let commands: Vec<_> = queue
                .iter()
                .map(|(i, start)| {
                    let mut params = params(*i);
                    params["start"] = js::json_number(*start);
                    (method, params)
                })
                .collect();
            let answers = client.batch(&commands).await?;
            let mut more = vec![];
            for ((i, start), page) in queue.into_iter().zip(answers) {
                let rows = if method == "tasks.task.list" {
                    &page.rows["tasks"]
                } else {
                    &page.rows
                };
                let rows = rows.as_array().ok_or_else(|| {
                    Error::source(format!("Битрикс24 не вернул список для {method}"))
                })?;
                consume(i, rows);
                if !page.next.is_null() {
                    let next = js::number(&page.next);
                    if next.is_nan() || next <= start {
                        return Err(Error::source(format!(
                            "Битрикс24 повторил страницу {method}"
                        )));
                    }
                    more.push((i, next));
                }
            }
            queue = more;
        }
    }
    Ok(())
}

async fn deals(
    client: &BitrixClient,
    id: i64,
    fields: &Value,
    sources: &HashMap<String, Value>,
) -> Result<Vec<Value>> {
    let kind = kind_of(id);
    // Проверяем все доступные направления, даже если выбраны только лиды. Сам статус
    // «Сконвертирован» не доказывает, что сделка существует.
    let mut converted = HashSet::new();
    if id == LEADS {
        let params = json!({"filter": {">LEAD_ID": 0}, "select": ["ID", "LEAD_ID"]});
        let mut pages = client.pages("crm.deal.list", params).by_id();
        while let Some(rows) = pages.next().await? {
            for d in rows.iter().filter(|d| js::number(&d["LEAD_ID"]) > 0.) {
                converted.insert(js::string(&d["LEAD_ID"]));
            }
        }
    }
    let select = if id == LEADS {
        people_select()
    } else {
        json!(["*", "UF_*"])
    };
    let method = format!("crm.{kind}.list");
    let params = json!({"select": select, "filter": filter_of(id)});
    let mut pages = client.pages(&method, params).by_id();
    let mut out = vec![];
    while let Some(rows) = pages.next().await? {
        for r in rows {
            if !converted.contains(&js::string(&r["ID"])) {
                out.push(record(&client.base, kind, &r, fields, sources));
            }
        }
    }
    if id == LEADS {
        return Ok(out);
    }
    let numbers: Vec<_> = out.iter().map(|item| item["remoteId"].clone()).collect();
    for_cards(
        client,
        numbers.len(),
        "crm.deal.contact.items.get",
        |i| json!({"id": numbers[i]}),
        |i, rows| {
            let Some(contacts) = out[i]["_embedded"]["contacts"].as_array_mut() else {
                return;
            };
            for c in rows {
                let id = key(&client.base, "contact", &js::string(&c["CONTACT_ID"]));
                let main = c["IS_PRIMARY"] == "Y";
                match contacts.iter_mut().find(|link| link["id"] == id.as_str()) {
                    Some(old) => old["is_main"] = main.into(),
                    None => contacts.push(json!({"id": id, "is_main": main})),
                }
            }
        },
    )
    .await?;
    Ok(out)
}

// Что нужно от карточки следующим шагам: номера и остатки, не поместившиеся в основной формат.
fn brief(item: Value) -> Value {
    let Value::Object(mut item) = item else {
        return Value::Null;
    };
    [
        "id",
        "remoteId",
        "kind",
        "files",
        "fallback",
        "created_by",
        "created_at",
        "_embedded",
    ]
    .into_iter()
    .filter_map(|k| item.shift_remove(k).map(|v| (k.to_owned(), v)))
    .collect::<Map<String, Value>>()
    .into()
}

// Карточки пишутся по мере получения. linked — номера связанных записей (None — все записи вида).
async fn people(
    client: &BitrixClient,
    file: &mut ArrayFile,
    kind: &str,
    fields: &Value,
    linked: Option<Vec<Value>>,
    skip: Option<&HashSet<String>>,
) -> Result<Vec<Value>> {
    let filters = match linked {
        None => vec![json!({})],
        Some(linked) => {
            let mut seen = HashSet::new();
            let ids: Vec<Value> = linked
                .iter()
                .filter_map(|link| link["id"].as_str()?.rsplit(':').next())
                .filter(|id| seen.insert(*id))
                .map(Value::from)
                .collect();
            ids.chunks(50).map(|ids| json!({"@ID": ids})).collect()
        }
    };
    let method = format!("crm.{kind}.list");
    let mut out = vec![];
    for filter in filters {
        let params = json!({"filter": filter, "select": people_select()});
        let mut pages = client.pages(&method, params).by_id();
        while let Some(rows) = pages.next().await? {
            for r in rows {
                let id = key(&client.base, kind, &js::string(&r["ID"]));
                if skip.is_some_and(|skip| skip.contains(&id)) {
                    continue;
                }
                let item = record(&client.base, kind, &r, fields, &HashMap::new());
                file.push(&item).await?;
                out.push(brief(item));
            }
        }
    }
    Ok(out)
}

async fn timeline(client: &BitrixClient, records: &[Value]) -> Result<Vec<Value>> {
    let mut notes = vec![];
    for item in records {
        let files = items(&item["files"])
            .iter()
            .map(|f| {
                let mut f = f.clone();
                f["entityTypeId"] = entity_type(&item["kind"]);
                f["owner"] = item["remoteId"].clone();
                f
            })
            .collect();
        let origin = Origin {
            kind: "fields",
            id: &json!(0),
            by: item["created_by"].clone(),
            at: item["created_at"].clone(),
        };
        let text = js::join(items(&item["fallback"]).iter(), "\n");
        add_notes(&mut notes, item, &origin, &text, files);
    }
    let cards: Vec<_> = records
        .iter()
        .filter(|x| x["kind"] != "leadContact")
        .collect();
    for_cards(
        client,
        cards.len(),
        "crm.timeline.comment.list",
        |i| {
            json!({
                "filter": {"ENTITY_TYPE": cards[i]["kind"], "ENTITY_ID": cards[i]["remoteId"]},
                "order": {"ID": "ASC"},
            })
        },
        |i, rows| {
            for r in rows {
                let files = js::entries(&r["FILES"])
                    .into_iter()
                    .map(|(_, f)| {
                        let id = if f["id"].is_null() { "ID" } else { "id" };
                        let name = if js::truthy(&f["name"]) {
                            "name"
                        } else {
                            "NAME"
                        };
                        js::object([
                            ("id", f.get(id).cloned()),
                            ("original_name", f.get(name).cloned()),
                        ])
                    })
                    .collect();
                let origin = Origin {
                    kind: "timeline",
                    id: &r["ID"],
                    by: user_id(&client.base, &r["AUTHOR_ID"]),
                    at: unix(&r["CREATED"]),
                };
                let text = js::string(js::or(&[&r["COMMENT"], &json!("")]));
                add_notes(&mut notes, cards[i], &origin, &text, files);
            }
        },
    )
    .await?;
    Ok(notes)
}

// Задачи и дела сделок. Дело, за которым стоит уже найденная задача, второй раз не берётся.
async fn work(client: &BitrixClient, leads: &[Value]) -> Result<Value> {
    let (mut tasks, mut notes) = (vec![], vec![]);
    let mut linked: HashMap<usize, HashSet<String>> = HashMap::new();
    let link = |i: usize| {
        let kind = if leads[i]["kind"] == "lead" { "L" } else { "D" };
        format!("{kind}_{}", js::string(&leads[i]["remoteId"]))
    };
    for_cards(
        client,
        leads.len(),
        "tasks.task.list",
        |i| {
            json!({
                "filter": {"UF_CRM_TASK": link(i)},
                "order": {"ID": "ASC"},
                "select": [
                    "ID", "TITLE", "DESCRIPTION", "DEADLINE", "STATUS", "CLOSED_DATE", "CHANGED_DATE",
                    "CREATED_DATE", "CREATED_BY", "RESPONSIBLE_ID", "UF_CRM_TASK",
                ],
            })
        },
        |i, rows| {
            let mine = link(i);
            let ids = linked.entry(i).or_default();
            for t in rows {
                let links = js::coalesce(&t["ufCrmTask"], &t["ufCRMTask"]);
                let found = match links {
                    Value::Array(links) => links.iter().any(|l| l == mine.as_str()),
                    one => one == mine.as_str(),
                };
                if found {
                    tasks.push(task(&client.base, &leads[i], t));
                    ids.insert(js::string(&t["id"]));
                }
            }
        },
    )
    .await?;
    let none = HashSet::new();
    for_cards(
        client,
        leads.len(),
        "crm.activity.list",
        |i| {
            let item = &leads[i];
            json!({
                "filter": {"BINDINGS": [
                    {"OWNER_TYPE_ID": entity_type(&item["kind"]), "OWNER_ID": item["remoteId"]},
                ]},
                "order": {"ID": "ASC"},
                "select": ["*"],
            })
        },
        |i, rows| {
            let ids = linked.get(&i).unwrap_or(&none);
            for r in rows {
                activity(&client.base, &leads[i], r, &mut notes, &mut tasks, ids);
            }
        },
    )
    .await?;
    Ok(json!({"tasks": tasks, "notes": notes}))
}

// --- файлы ---

pub struct Link {
    pub href: Value,
    pub name: Value,
    pub size: f64,
}
/// Ссылка на файл с подписью. На диск она не попадает: при повторе берётся новая по номеру файла.
pub async fn file_link(client: &BitrixClient, p: &Value) -> Result<Link> {
    let id = js::string(&p["id"]);
    let link = |file: &Value, href: &str, name: &str, size: &str| Link {
        href: file[href].clone(),
        name: file[name].clone(),
        size: js::number_at(file, size),
    };
    if !js::digits(&id) {
        return Ok(link(&Value::Null, "", "", ""));
    }
    let field = &p["field"];
    if !js::truthy(field) {
        let data = client
            .call("disk.file.get", &json!({"id": p["id"]}))
            .await?;
        return Ok(link(&data["result"], "DOWNLOAD_URL", "NAME", "SIZE"));
    }
    let params = json!({
        "entityTypeId": p["entityTypeId"],
        "id": p["owner"],
        "useOriginalUfNames": "Y",
    });
    let data = client.call("crm.item.get", &params).await?;
    let value = &data["result"]["item"][js::string(field)];
    let same = |f: &&Value| js::string(&f["id"]) == id;
    let file = match value {
        Value::Array(files) => files.iter().find(same),
        one => Some(one).filter(same),
    };
    Ok(link(
        file.unwrap_or(&Value::Null),
        "urlMachine",
        "name",
        "size",
    ))
}

// --- выгрузка ---

/// Направление сделок или лиды (id), а с id = None — контакты и компании без сделок.
pub async fn export(
    client: &BitrixClient,
    id: Option<i64>,
    dir: &Path,
    options: &Options<'_>,
) -> Result<Value> {
    let steps = Steps::open(dir, options, &client.cancel).await?;
    let base = client.base.as_str();
    let kind = id.map(kind_of);
    let asked;
    let info = match options.overview {
        Some(info) => info,
        None => {
            asked = overview(client).await?;
            &asked
        }
    };
    steps
        .run("users", async { Ok(info["users"].clone()) })
        .await?;
    steps
        .run("account", async {
            Ok(json!({"task_types": [{"id": 1, "name": "Дело"}, {"id": 2, "name": "Задача"}]}))
        })
        .await?;
    let fields = steps
        .run("bitrix_fields", async {
            let mut out = Map::new();
            for k in kind.into_iter().chain(["contact", "company"]) {
                let data = client.call(&format!("crm.{k}.fields"), &json!({})).await?;
                out.insert(k.into(), fields_of(base, k, &data["result"]));
            }
            Ok(out.into())
        })
        .await?;
    let custom_fields = steps
        .run("custom_fields", async {
            Ok(json!({
                "leads": supported(&fields[kind.unwrap_or("deal")]),
                "contacts": supported(&fields["contact"]),
                "companies": supported(&fields["company"]),
            }))
        })
        .await?;
    let mut closed = HashSet::new();
    let mut leads = json!([]);
    if let (Some(id), Some(kind)) = (id, kind) {
        let pipeline = steps.run("pipeline", pipeline(client, id, info)).await?;
        leads = steps
            .run("leads", async {
                let params = json!({"filter": {"ENTITY_ID": "SOURCE"}});
                let sources = client.pages("crm.status.list", params).all().await?;
                let sources = sources
                    .iter()
                    .map(|r| (js::compact(&r["STATUS_ID"]), r["NAME"].clone()))
                    .collect();
                Ok(deals(client, id, &fields[kind], &sources).await?.into())
            })
            .await?;
        let stages: HashMap<_, _> = items(&pipeline["_embedded"]["statuses"])
            .iter()
            .map(|s| (js::string(&s["id"]), &s["kind"]))
            .collect();
        for item in items(&leads) {
            let Some(stage) = stages.get(&js::string(&item["status_id"])) else {
                return Err(Error::source(format!(
                    "Битрикс24 не вернул стадию карточки № {}. Проверьте права на воронку",
                    js::string(&item["remoteId"])
                )));
            };
            if **stage != "active" {
                closed.insert(js::string(&item["id"]));
            }
        }
    }
    let contacts = match steps.array("contacts", brief).await? {
        Ok(ready) => ready,
        Err(mut file) => {
            let linked = id.map(|_| {
                items(&leads)
                    .iter()
                    .filter(|l| !js::truthy(&l["contact"]))
                    .flat_map(|l| items(&l["_embedded"]["contacts"]).to_vec())
                    .collect()
            });
            let skip = options.skip_contacts;
            let mut out = people(
                client,
                &mut file,
                "contact",
                &fields["contact"],
                linked,
                skip,
            )
            .await?;
            for contact in items(&leads).iter().filter_map(|l| l.get("contact")) {
                file.push(contact).await?;
                out.push(brief(contact.clone()));
            }
            file.finish().await?;
            out
        }
    };
    let companies = match steps.array("companies", brief).await? {
        Ok(ready) => ready,
        Err(mut file) => {
            let linked = id.map(|_| {
                items(&leads)
                    .iter()
                    .chain(&contacts)
                    .flat_map(|x| items(&x["_embedded"]["companies"]).to_vec())
                    .collect()
            });
            let skip = options.skip_companies;
            let out = people(
                client,
                &mut file,
                "company",
                &fields["company"],
                linked,
                skip,
            )
            .await?;
            file.finish().await?;
            out
        }
    };
    let mut done = steps
        .run("bitrix_work", work(client, items(&leads)))
        .await?;
    let tasks = steps
        .run("tasks", async { Ok(done["tasks"].take()) })
        .await?;
    let mut notes = steps
        .run("bitrix_notes", async {
            let mut of_leads = timeline(client, items(&leads)).await?;
            if let Value::Array(communications) = done["notes"].take() {
                of_leads.extend(communications);
            }
            Ok(json!({
                "leads": of_leads,
                "contacts": timeline(client, &contacts).await?,
                "companies": timeline(client, &companies).await?,
            }))
        })
        .await?;
    let fetched = download_files(&steps, Storage::Bitrix(client), &mut notes, &closed).await?;
    // Имя файла из поля бывает только в свежем ответе: сохраняем его для пересчёта плана.
    if fetched.got > 0 {
        notes = disk::write(steps.path("bitrix_notes"), notes, Look::Compact).await?;
    }
    // Загрузчик видит только выбранные вложения, полный список остаётся в bitrix_notes.json.
    for entity in ENTITIES {
        if let Some(rows) = notes[entity].as_array_mut() {
            rows.retain(|note| wanted(note, entity, options.files, &closed));
        }
    }
    let notes = disk::write(steps.path("notes"), notes, Look::Compact).await?;
    let counts = json!({
        "leads": items(&leads).len(),
        "contacts": contacts.len(),
        "companies": companies.len(),
        "tasks": items(&tasks).len(),
        "notes": note_counts(&notes),
    });
    let head = match id {
        Some(id) => ("pipeline_id".to_owned(), id.into()),
        None => ("loose".to_owned(), true.into()),
    };
    finish(
        &steps,
        Map::from_iter([head]),
        counts,
        fetched,
        &custom_fields,
    )
    .await
}

async fn pipeline(client: &BitrixClient, id: i64, info: &Value) -> Result<Value> {
    let entity = match id {
        LEADS => "STATUS".to_owned(),
        2 => "DEAL_STAGE".to_owned(),
        id => format!("DEAL_STAGE_{}", id - 2),
    };
    let params = json!({"filter": {"ENTITY_ID": entity}, "order": {"SORT": "ASC"}});
    let rows = client.pages("crm.status.list", params).all().await?;
    let name = items(&info["pipelines"])
        .iter()
        .find(|p| p["id"].as_i64() == Some(id))
        .and_then(|p| p.get("name"));
    Ok(js::object([
        (
            "id",
            Some(key(&client.base, "pipeline", &id.to_string()).into()),
        ),
        ("source", Some("Битрикс24".into())),
        ("name", name.cloned()),
        (
            "_embedded",
            Some(json!({"statuses": rows.iter().map(stage).collect::<Vec<_>>()})),
        ),
    ]))
}
