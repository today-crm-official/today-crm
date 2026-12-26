//! Загрузка CSV с экрана: POST /api/import/deals.csv и /api/import/:kind.csv.
//! Прежний сервер искал компанию и контакт по имени полным перебором
//! таблицы на каждую строку файла. Здесь имена файла собираются заранее, перебор один на файл.
use super::*;
use deal::placed_phone;
use rusqlite::{ToSql, params_from_iter};
use std::collections::HashMap;

const TEXT_LIMIT: usize = 900_000;
const TOO_BIG: &str = "Файл больше 900 КБ: разбейте таблицу на части, например по воронкам";
const NEW_COMPANY: &str = "Компания импортирована из CSV";
const NEW_CONTACT: &str = "Контакт импортирован из CSV";
const MAX_SAFE: f64 = 9_007_199_254_740_991.;

type Table = Vec<Vec<String>>;
type Aliases = &'static [(&'static str, &'static [&'static str])];

// Заголовки выгрузки сделок amoCRM тоже подходят: «Этап сделки», «Бюджет ₽».
const DEALS: Aliases = &[
    ("name", &["name", "название", "название сделки", "сделка"]),
    ("stage", &["stage_name", "этап", "этап сделки", "статус"]),
    ("loss", &["loss_reason", "причина отказа"]),
    (
        "price",
        &["price", "amount", "бюджет", "бюджет ₽", "сумма", "цена"],
    ),
    ("company", &["company_name", "компания"]),
    (
        "contact",
        &[
            "contact_name",
            "контакт",
            "полное имя контакта",
            "основной контакт",
        ],
    ),
    ("owner", &["owner_name", "ответственный"]),
    ("source", &["source", "источник"]),
    ("tags", &["tags", "теги"]),
    ("description", &["description", "описание"]),
];
const CONTACTS: Aliases = &[
    ("name", &["name", "имя", "имя контакта", "контакт"]),
    ("first_name", &["first_name"]),
    ("last_name", &["last_name", "фамилия"]),
    ("company", &["company_name", "компания"]),
    ("position", &["position", "должность"]),
    (
        "phone",
        &["phone", "телефон", "мобильный", "мобильный телефон"],
    ),
    ("work_phone", &["work_phone", "рабочий", "рабочий телефон"]),
    ("email", &["email", "почта", "e-mail"]),
    ("email2", &["email2", "почта 2", "e-mail 2"]),
    ("email3", &["email3", "почта 3", "e-mail 3"]),
    ("notes", &["notes", "примечание", "описание"]),
    ("tags", &["tags", "теги"]),
    ("owner", &["owner_name", "ответственный"]),
];
const COMPANIES: Aliases = &[
    (
        "name",
        &["name", "название", "название компании", "компания"],
    ),
    ("website", &["website", "сайт"]),
    ("phone", &["phone", "телефон"]),
    ("email", &["email", "почта", "e-mail"]),
    ("email2", &["email2", "почта 2", "e-mail 2"]),
    ("email3", &["email3", "почта 3", "e-mail 3"]),
    ("notes", &["notes", "примечание", "описание"]),
    ("tags", &["tags", "теги"]),
    ("owner", &["owner_name", "ответственный"]),
];

// Кавычка открывает кусок и посреди поля, перевод строки —
// LF, CRLF или одиночный CR, строки из пустых ячеек пропускаются. Строки отдаются по
// одной: выгрузка ОМА на 20 МБ (переезд) таблицей целиком в памяти не лежит.
pub(crate) struct Records<'a> {
    rest: &'a str,
    sep: char,
    done: bool,
}

impl<'a> Records<'a> {
    pub fn new(source: &'a str) -> Self {
        let text = source.strip_prefix('\u{feff}').unwrap_or(source);
        let head = text.split('\n').next().unwrap_or_default();
        let count = |mark| head.matches(mark).count();
        Self {
            rest: text,
            sep: if count(';') > count(',') { ';' } else { ',' },
            done: false,
        }
    }

    // Строка до перевода строки или до конца файла.
    fn record(&mut self) -> std::result::Result<Vec<String>, &'static str> {
        let mut record = vec![];
        let mut field = String::new();
        while let Some(ch) = self.rest.chars().next() {
            if ch == '"' {
                self.rest = &self.rest[1..];
                loop {
                    let end = self.rest.find('"').ok_or("Незакрытая кавычка в CSV")?;
                    field.push_str(&self.rest[..end]);
                    self.rest = &self.rest[end + 1..];
                    let Some(next) = self.rest.strip_prefix('"') else {
                        break;
                    };
                    field.push('"');
                    self.rest = next;
                }
            } else if ch == self.sep {
                record.push(std::mem::take(&mut field));
                self.rest = &self.rest[1..];
            } else if ch == '\n' || ch == '\r' {
                self.rest = self.rest.strip_prefix("\r\n").unwrap_or(&self.rest[1..]);
                record.push(field);
                return Ok(record);
            } else {
                let stop = self.rest.find(['"', self.sep, '\n', '\r']);
                let (text, rest) = self.rest.split_at(stop.unwrap_or(self.rest.len()));
                field.push_str(text);
                self.rest = rest;
            }
        }
        self.done = true;
        record.push(field);
        Ok(record)
    }
}

impl Iterator for Records<'_> {
    type Item = std::result::Result<Vec<String>, &'static str>;
    fn next(&mut self) -> Option<Self::Item> {
        while !self.done {
            match self.record() {
                Ok(row) if row.iter().all(|s| s.trim_matches(space).is_empty()) => {}
                Err(e) => {
                    self.done = true;
                    return Some(Err(e));
                }
                row => return Some(row),
            }
        }
        None
    }
}

fn parse(source: &str) -> std::result::Result<Table, &'static str> {
    Records::new(source).collect()
}

fn utf16(s: &str) -> usize {
    s.encode_utf16().count()
}

// Бюджет: пробелы и ₽ убираются, первая запятая становится точкой, округление как Math.round.
fn money(raw: &str) -> Option<f64> {
    let s = raw
        .replace(|c| space(c) || c == '₽', "")
        .replacen(',', ".", 1);
    let n = if s.is_empty() {
        0.
    } else {
        crate::query::number(&s)?
    };
    let floor = n.floor();
    let n = if n - floor >= 0.5 { floor + 1. } else { floor };
    (0. ..=MAX_SAFE).contains(&n).then_some(n)
}

// «Почта 2» и «Почта 3» по той же маске, что «Почта». Неверную оставляем как в файле,
// чтобы загрузка не теряла данные.
fn mask_mail(raw: &str) -> String {
    values::mail(&json!(raw), false).unwrap_or_else(|| raw.to_owned())
}

struct Sheet {
    index: HashMap<&'static str, usize>,
    rows: Table,
}
impl Sheet {
    fn has(&self, key: &str) -> bool {
        self.index.contains_key(key)
    }
    fn cell<'a>(&self, row: &'a [String], key: &str) -> &'a str {
        self.index
            .get(key)
            .and_then(|i| row.get(*i))
            .map_or("", |s| s.trim_matches(space))
    }
    fn cut(&self, row: &[String], key: &str, max: usize) -> String {
        truncate(self.cell(row, key), max)
    }
    fn data(&self) -> &[Vec<String>] {
        &self.rows[1..]
    }
    fn names(&self, key: &str) -> HashSet<String> {
        self.data()
            .iter()
            .map(|row| self.cell(row, key).to_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    }
}

// Видимые записи с именами из файла. Компания у контакта входит в ключ. Созданные по ходу
// загрузки записи видны загрузившему, поэтому добавляются сюда же.
struct Known(HashMap<(String, Option<i64>), i64>);
impl Known {
    fn get(&self, name: &str, company: Option<i64>) -> Option<i64> {
        self.0.get(&(name.to_lowercase(), company)).copied()
    }
    fn add(&mut self, name: &str, company: Option<i64>, id: i64) {
        self.0.entry((name.to_lowercase(), company)).or_insert(id);
    }
}

// Ответственный из файла: сотрудник по имени и можно ли его поставить.
struct Owners {
    ids: HashMap<String, i64>,
    allowed: HashMap<i64, bool>,
}
impl Owners {
    fn load(db: &Connection) -> Result<Self> {
        let mut ids = HashMap::new();
        let mut stmt = db.prepare_cached("SELECT ru_lower(name),id FROM users ORDER BY id")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))? {
            let (name, id) = row?;
            ids.entry(name).or_insert(id);
        }
        Ok(Self {
            ids,
            allowed: HashMap::new(),
        })
    }
    fn pick(&mut self, name: &str, me: i64, check: impl Fn(i64) -> Result<bool>) -> Result<i64> {
        let Some(&id) = self.ids.get(&name.to_lowercase()) else {
            return Ok(me);
        };
        let allowed = match self.allowed.get(&id) {
            Some(known) => *known,
            None => {
                let answer = check(id)?;
                self.allowed.insert(id, answer);
                answer
            }
        };
        Ok(if allowed { id } else { me })
    }
}

impl Write<'_> {
    // Общие проверки файла: размер, разбор, заголовок.
    fn sheet(&self, aliases: Aliases) -> std::result::Result<Sheet, JsonResponse> {
        let text = text(&self.body["csv"]);
        // Длина считается в знаках JavaScript; больше байтов, чем предел, бывает и у файла в пределе.
        if text.len() > TEXT_LIMIT && utf16(text) > TEXT_LIMIT {
            return Err(error(413, TOO_BIG));
        }
        let rows = parse(text).map_err(|message| error(400, message))?;
        if rows.len() < 2 {
            return Err(error(
                400,
                "CSV должен содержать заголовок и хотя бы одну строку",
            ));
        }
        let header = rows[0]
            .iter()
            .map(|s| s.trim_matches(space).to_lowercase())
            .collect::<Vec<_>>();
        let index = aliases
            .iter()
            .filter_map(|(key, names)| {
                let at = header.iter().position(|s| names.contains(&s.as_str()))?;
                Some((*key, at))
            })
            .collect();
        Ok(Sheet { index, rows })
    }

    // Невидимая запись не находится: привязка к новой сделке сделала бы её видимой.
    fn known(&self, k: Entity, names: HashSet<String>) -> Result<Known> {
        let mut found = Known(HashMap::new());
        if names.is_empty() {
            return Ok(found);
        }
        let company = if k == Contact { "e.company_id" } else { "NULL" };
        let sql = format!(
            "SELECT e.id,ru_lower(e.name),{company} FROM {} e WHERE e.deleted_at IS NULL
             AND ru_lower(e.name) IN (SELECT value FROM json_each(@names)) AND {} ORDER BY e.id",
            k.table(),
            self.p.row_sql(k.record(), "e")
        );
        let mut stmt = self.db.prepare(&sql)?;
        self.p.bind(&mut stmt)?;
        let at = stmt
            .parameter_index("@names")?
            .ok_or(rusqlite::Error::InvalidQuery)?;
        stmt.raw_bind_parameter(at, stringify(names))?;
        let mut rows = stmt.raw_query();
        while let Some(r) = rows.next()? {
            found.0.entry((r.get(1)?, r.get(2)?)).or_insert(r.get(0)?);
        }
        Ok(found)
    }

    fn company_named(&self, known: &mut Known, name: &str, owner: i64) -> Result<i64> {
        if let Some(id) = known.get(name, None) {
            return Ok(id);
        }
        let name = truncate(name, 255);
        let id = self.insert(
            "INSERT INTO companies (name,owner_id) VALUES (?,?)",
            &[&name, &owner],
        )?;
        self.event(Company, id, NEW_COMPANY)?;
        known.add(&name, None, id);
        Ok(id)
    }

    fn insert(&self, sql: &str, values: &[&dyn ToSql]) -> Result<i64> {
        self.db
            .prepare_cached(sql)?
            .insert(params_from_iter(values))
    }

    pub(super) fn deals_csv(&self) -> Result<JsonResponse> {
        // Невидимая воронка — как несуществующая.
        let pipeline = match values::int(&self.body["pipeline_id"]) {
            Some(id) if self.p.visible(Record::Pipeline, id, Trash::Live)? => id,
            _ => 0,
        };
        if pipeline == 0 || !self.body["csv"].is_string() {
            return Ok(error(400, "Неверный CSV или воронка"));
        }
        let sheet = match self.sheet(DEALS) {
            Ok(sheet) => sheet,
            Err(refusal) => return Ok(refusal),
        };
        if !sheet.has("name") {
            return Ok(error(400, "В CSV нужна колонка name или «Название сделки»"));
        }
        let mut companies = self.known(Company, sheet.names("company"))?;
        let mut contacts = self.known(Contact, sheet.names("contact"))?;
        if !self.p.can(CONTACTS_CREATE) {
            let company = |row: &[String]| {
                let name = sheet.cell(row, "company");
                (!name.is_empty()).then(|| companies.get(name, None))
            };
            if sheet.data().iter().any(|row| company(row) == Some(None)) {
                return Ok(error(403, "Нет прав на создание компании"));
            }
            if sheet.data().iter().any(|row| {
                let name = sheet.cell(row, "contact");
                !name.is_empty() && contacts.get(name, company(row).flatten()).is_none()
            }) {
                return Ok(error(403, "Нет прав на создание контакта"));
            }
        }
        let stages = self
            .db
            .prepare("SELECT id,name,kind FROM stages WHERE pipeline_id=? ORDER BY sort_order")?
            .query_map([pipeline], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?.to_lowercase(),
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>>>()?;
        let mut owners = Owners::load(self.db)?;
        let me = self.p.me();
        let mut imported = 0;
        for row in sheet.data() {
            let name = sheet.cut(row, "name", 255);
            if name.is_empty() {
                continue;
            }
            let title = sheet.cell(row, "stage").to_lowercase();
            // У воронки без этапов Node отвечает 500: ошибка отменит всю запись.
            let (stage, _, kind) = stages
                .iter()
                .find(|s| s.1 == title)
                .or(stages.first())
                .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            let Some(price) = money(sheet.cell(row, "price")) else {
                continue;
            };
            let owner = owners.pick(sheet.cell(row, "owner"), me, |id| {
                self.p.may_assign_owner(id)
            })?;
            // Без «Базы» ответственным компании и контакта можно поставить только себя.
            let keeper = if owner == me || self.p.may_own_entity(owner)? {
                owner
            } else {
                me
            };
            let company = match sheet.cell(row, "company") {
                "" => None,
                name => Some(self.company_named(&mut companies, name, keeper)?),
            };
            let contact = match sheet.cell(row, "contact") {
                "" => None,
                name => Some(match contacts.get(name, company) {
                    Some(id) => id,
                    None => {
                        let (full, first, last) =
                            values::person(&json!({ "name": name }), &Value::Null);
                        let id = self.insert(
                            "INSERT INTO contacts (name,first_name,last_name,company_id,owner_id) VALUES (?,?,?,?,?)",
                            &[&full, &first, &last, &company, &keeper],
                        )?;
                        self.event(Contact, id, NEW_CONTACT)?;
                        contacts.add(&full, company, id);
                        id
                    }
                }),
            };
            let loss = if kind == "lost" {
                sheet.cut(row, "loss", 120)
            } else {
                String::new()
            };
            let deal = self.insert(
                "INSERT INTO deals (name,stage_id,company_id,contact_id,owner_id,price,source,tags,description,loss_reason) VALUES (?,?,?,?,?,?,?,?,?,?)",
                &[
                    &name,
                    stage,
                    &company,
                    &contact,
                    &owner,
                    &price,
                    &sheet.cut(row, "source", 255),
                    &sheet.cut(row, "tags", 1000),
                    &sheet.cut(row, "description", 10_000),
                    &loss,
                ],
            )?;
            if let Some(contact) = contact {
                self.db
                    .prepare_cached(
                        "INSERT OR IGNORE INTO deal_contacts (deal_id,contact_id) VALUES (?,?)",
                    )?
                    .execute((deal, contact))?;
            }
            self.deal_event(deal, "Сделка импортирована из CSV")?;
            imported += 1;
        }
        Ok(ok(
            json!({"imported":imported,"skipped":sheet.data().len()-imported}),
        ))
    }

    pub(super) fn entities_csv(&self, kind: Option<Entity>) -> Result<JsonResponse> {
        let Some(kind) = kind else {
            return Ok(error(404, "Неизвестный список"));
        };
        if !self.body["csv"].is_string() {
            return Ok(error(400, "Неверный CSV"));
        }
        let aliases = if kind == Contact { CONTACTS } else { COMPANIES };
        let sheet = match self.sheet(aliases) {
            Ok(sheet) => sheet,
            Err(refusal) => return Ok(refusal),
        };
        if !sheet.has("name") && !sheet.has("first_name") {
            return Ok(error(400, "В CSV нужна колонка name или название записи"));
        }
        let mut companies = self.known(Company, sheet.names("company"))?;
        if !self.p.can(CONTACTS_CREATE)
            && sheet.data().iter().any(|row| {
                let name = sheet.cell(row, "company");
                !name.is_empty() && companies.get(name, None).is_none()
            })
        {
            return Ok(error(403, "Нет прав на создание компании"));
        }
        let mut owners = Owners::load(self.db)?;
        let mut imported = 0;
        let mut matched = 0;
        let mut found = indexmap::IndexSet::new();
        for row in sheet.data() {
            let col = |key: &str| sheet.cell(row, key);
            let name = if col("name").is_empty() {
                [col("first_name"), col("last_name")]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                col("name").to_owned()
            };
            if name.is_empty()
                || utf16(&name) > 255
                || utf16(col("email")) > 254
                || utf16(col("email2")) > 254
            {
                continue;
            }
            let owner = owners.pick(col("owner"), self.p.me(), |id| self.p.may_own_entity(id))?;
            let mut draft = json!({
                "email2": mask_mail(col("email2")),
                "email3": mask_mail(&sheet.cut(row, "email3", 500)),
            });
            let mut person = (name.clone(), String::new(), String::new());
            if kind == Contact {
                let company = col("company");
                if utf16(company) > 255 {
                    continue;
                }
                let company = if company.is_empty() {
                    None
                } else {
                    Some(self.company_named(&mut companies, company, owner)?)
                };
                // Есть колонка «Рабочий» — телефоны по колонкам, нет — городской номер
                // из «Телефона» уходит в «Рабочий».
                let phone = json!(col("phone"));
                let (phone, work) = if sheet.has("work_phone") {
                    (
                        values::phone(&phone),
                        values::phone(&json!(col("work_phone"))),
                    )
                } else {
                    placed_phone(&phone)
                };
                // «Имя» без «Фамилии» — имя целиком, с «Фамилией» — только имя.
                let last = col("last_name");
                let first = if col("first_name").is_empty() && !last.is_empty() {
                    col("name")
                } else {
                    col("first_name")
                };
                person = if first.is_empty() && last.is_empty() {
                    values::person(&json!({ "name": name }), &Value::Null)
                } else {
                    let full = [first, last]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    (
                        truncate(&full, 255),
                        truncate(first, 120),
                        truncate(last, 120),
                    )
                };
                draft["name"] = json!(person.0);
                draft["company_id"] = json!(company);
                draft["phone"] = json!(phone);
                draft["work_phone"] = json!(work);
                draft["email"] = json!(mask_mail(col("email")));
            } else {
                draft["website"] = json!(sheet.cut(row, "website", 255));
                draft["phone"] = json!(sheet.cut(row, "phone", 80));
                draft["email"] = json!(col("email"));
            }
            // Тот же телефон или почта уже есть — строка дописывается в найденную запись.
            if let Some((id, _)) = self.hits(kind, &draft, &[], None)?.into_iter().next() {
                self.adopt(kind, id, &draft)?;
                matched += 1;
                found.insert(id);
                continue;
            }
            let field = |key: &str| text(&draft[key]);
            let notes = sheet.cut(row, "notes", 5000);
            let tags = sheet.cut(row, "tags", 1000);
            let id = if kind == Contact {
                self.insert(
                    "INSERT INTO contacts (name,first_name,last_name,company_id,owner_id,position,phone,work_phone,email,email2,email3,notes,tags) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
                    &[
                        &person.0,
                        &person.1,
                        &person.2,
                        &draft["company_id"].as_i64(),
                        &owner,
                        &sheet.cut(row, "position", 255),
                        &field("phone"),
                        &field("work_phone"),
                        &field("email"),
                        &field("email2"),
                        &field("email3"),
                        &notes,
                        &tags,
                    ],
                )?
            } else {
                self.insert(
                    "INSERT INTO companies (name,owner_id,website,phone,email,email2,email3,notes,tags) VALUES (?,?,?,?,?,?,?,?,?)",
                    &[
                        &name,
                        &owner,
                        &field("website"),
                        &field("phone"),
                        &field("email"),
                        &field("email2"),
                        &field("email3"),
                        &notes,
                        &tags,
                    ],
                )?
            };
            self.event(
                kind,
                id,
                if kind == Contact {
                    NEW_CONTACT
                } else {
                    NEW_COMPANY
                },
            )?;
            imported += 1;
        }
        // Номера только видимых: номер невидимой записи загрузившему не нужен.
        let mut ids = vec![];
        for id in found {
            if self.p.visible(kind.record(), id, Trash::Live)? {
                ids.push(id);
            }
        }
        Ok(ok(json!({
            "imported": imported,
            "matched": matched,
            "matched_ids": ids,
            "skipped": sheet.data().len() - imported - matched,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_like_node() {
        for (args, expected) in crate::node_answers::of("parseCsv") {
            let source = args[0].as_str().map_or_else(
                || args[0].as_i64().map(|n| n.to_string()).unwrap_or_default(),
                str::to_owned,
            );
            match parse(&source) {
                Ok(rows) => assert_eq!(serde_json::json!(rows), expected, "{source}"),
                Err(e) => assert_eq!(e, expected["error"], "{source}"),
            }
        }
    }

    #[test]
    fn tables() {
        let rows = parse("\u{feff}a;b\r\n\"x;\"\"1\"\"\n2\";y\r ; \nк\"о\"т;").unwrap();
        assert_eq!(rows, [["a", "b"], ["x;\"1\"\n2", "y"], ["кот", ""]]);
        assert_eq!(parse("a,b\n\"1"), Err("Незакрытая кавычка в CSV"));
        assert!(parse("").unwrap().is_empty());
    }

    #[test]
    fn budgets() {
        for (raw, want) in [
            ("", Some(0.)),
            ("1\u{a0}200,50 ₽", Some(1201.)),
            ("-0.4", Some(0.)),
            ("0.49999999999999994", Some(0.)),
            ("-1", None),
            ("1,2,3", None),
            ("9007199254740992", None),
            ("0x10", Some(16.)),
            ("сто", None),
        ] {
            assert_eq!(money(raw), want, "{raw}");
        }
    }
}
