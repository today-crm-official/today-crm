use super::*;
use crate::{
    access::catalog::CONTACTS_EDIT,
    sql::duplicates::{company, emails, person, phone, site},
};
use indexmap::{IndexMap, IndexSet};
use std::collections::{HashMap, HashSet};

type Key = (&'static str, String);
fn keys(kind: Entity, row: &Value, skip: &[&str]) -> Vec<Key> {
    let mut out = vec![];
    for field in ["phone", "work_phone"] {
        for n in text(&row[field])
            .split([',', ';', '/', '\n'])
            .filter_map(phone)
        {
            out.push(("phone", n));
        }
    }
    for field in ["email", "email2", "email3"] {
        for addr in emails(text(&row[field])) {
            out.push(("email", addr.to_lowercase()));
        }
    }
    let inn = text(&row["inn"])
        .chars()
        .filter(char::is_ascii_digit)
        .collect::<String>();
    if matches!(inn.len(), 10 | 12) {
        out.push(("inn", inn));
    }
    if kind == Entity::Company {
        if let Some(host) = site(text(&row["website"])) {
            out.push(("site", host));
        }
        let name = company(text(&row["name"]));
        if !name.is_empty() {
            out.push(("name", name));
        }
    } else if let Some(id) = row["company_id"].as_i64().filter(|&n| n > 0) {
        let name = person(text(&row["name"]));
        if !name.is_empty() {
            out.push(("person", format!("{id}:{name}")));
        }
    }
    out.retain(|(ty, _)| !skip.contains(ty));
    out
}
fn reason(ty: &str) -> &'static str {
    match ty {
        "phone" => "тот же телефон",
        "email" => "та же почта",
        "inn" => "тот же ИНН",
        "site" => "тот же сайт",
        "name" => "похожее название",
        _ => "то же имя в той же компании",
    }
}

impl Read<'_> {
    pub(super) fn duplicates(&mut self, q: &Query, h: &Handler) -> Result<JsonResponse> {
        let e = match q.single("kind") {
            "contact" => Entity::Contact,
            "company" => Entity::Company,
            _ => return Ok(error(400, "Неизвестный тип записи")),
        };
        let similar = matches!(h, Handler::Similar);
        if !similar && !self.policy.can(CONTACTS_EDIT) {
            return Ok(forbidden());
        }
        self.bind("kind", e.name().to_owned());
        let scope = self.policy.list_sql(e.record(), "e");
        let table = e.record().table();
        if matches!(h, Handler::Merges) {
            let filter = if scope == "1" {
                String::new()
            } else {
                format!(" AND EXISTS(SELECT 1 FROM {table} e WHERE e.id=m.target_id AND {scope})")
            };
            let mut rows=self.rows(&format!("SELECT m.id,m.kind,m.target_id,m.label,m.created_at,m.undone_at,u.name user_name,m.source_ids_json
        FROM entity_merges m LEFT JOIN users u ON u.id=m.user_id WHERE m.kind=@kind{filter} ORDER BY m.id DESC LIMIT 50"))?;
            for r in &mut rows {
                r["source_ids"] = parse(&r["source_ids_json"]);
                remove(r, "source_ids_json");
            }
            return Ok(ok(rows));
        }
        let skip = self.policy.hidden_duplicate_keys();
        let mut wanted = vec![];
        // entity_keys отсекает одиночные значения до чтения карточек. Пару
        // «контакт и компания» защита записи не хранит, проверяем её отдельно.
        let mut sets = vec![];
        if similar {
            let mut draft = json!({});
            for (key, max) in [
                ("name", 255),
                ("phone", 80),
                ("email", 254),
                ("website", 255),
                ("inn", 20),
            ] {
                draft[key] = q.text(key, max).into();
            }
            if let Some(id) = positive(q.single("company_id"))
                && self.policy.decide(Record::Company, id, Action::Read)? == Decision::Allowed
            {
                draft["company_id"] = id.into();
                self.bind("company", id);
                if e == Entity::Contact {
                    sets.push("SELECT id FROM contacts WHERE company_id=@company".to_owned());
                }
            }
            wanted = keys(e, &draft, skip);
            if wanted.is_empty() {
                return Ok(ok(json!([])));
            }
            let names = wanted
                .iter()
                .map(|(ty, k)| format!("{ty}:{k}"))
                .collect::<Vec<_>>();
            self.bind("names", json!(names).to_string());
            sets.push("SELECT entity_id FROM entity_keys WHERE kind=@kind AND key IN (SELECT value FROM json_each(@names))".into());
        } else {
            sets.push("SELECT entity_id FROM entity_keys WHERE kind=@kind AND key IN (SELECT key FROM entity_keys WHERE kind=@kind GROUP BY key HAVING count(*)>1)".to_owned());
            if e == Entity::Contact {
                sets.push("SELECT id FROM contacts WHERE company_id IN (SELECT company_id FROM contacts WHERE company_id IS NOT NULL GROUP BY company_id HAVING count(*)>1)".to_owned());
            }
        }
        let candidates = sets.join(" UNION ");
        let extra = if e == Entity::Contact {
            "e.company_id,e.work_phone"
        } else {
            "e.website"
        };
        let rows=self.rows(&format!("SELECT e.id,e.name,e.phone,e.email,e.email2,e.email3,{extra},(SELECT v.value FROM custom_fields f JOIN custom_field_values v ON v.field_id=f.id
       WHERE f.entity_type=@kind AND dup_inn_field(f.name)=1 AND v.entity_id=e.id ORDER BY f.id DESC LIMIT 1) inn
       FROM {table} e WHERE e.id IN ({candidates}) AND e.deleted_at IS NULL AND {scope} ORDER BY e.id"))?;
        if similar {
            let except = positive(q.single("except"));
            let mut found = vec![];
            for row in rows {
                if row["id"].as_i64() == except {
                    continue;
                }
                let reasons = keys(e, &row, skip)
                    .iter()
                    .filter(|k| wanted.contains(k))
                    .map(|k| reason(k.0))
                    .collect::<IndexSet<_>>();
                if !reasons.is_empty() {
                    let reasons = reasons.into_iter().collect::<Vec<_>>();
                    found.push(json!({"id":row["id"],"name":row["name"],"phone":row["phone"],"email":row["email"],"reasons":reasons}));
                    if found.len() == 5 {
                        break;
                    }
                }
            }
            return Ok(ok(self.policy.present_all(e.kind(), found)?));
        }
        let dismissed = self
            .rows("SELECT a_id,b_id FROM duplicate_dismissals WHERE kind=@kind")?
            .into_iter()
            .map(|r| (number(&r["a_id"]), number(&r["b_id"])))
            .collect();
        let mut groups = vec![];
        for (ids, reasons) in group(e, rows, skip, dismissed) {
            self.params.retain(|(key, _)| key != "@ids");
            self.bind("ids", json!(ids).to_string());
            let items = self.describe(e)?;
            groups.push(json!({"ids":ids,"reasons":reasons,"items":items}));
        }
        Ok(ok(groups))
    }
    fn describe(&self, e: Entity) -> Result<Vec<Value>> {
        let (fields, join) = if e == Entity::Contact {
            (String::from("co.name company_name,u.name owner_name,
       (SELECT count(*) FROM (SELECT id FROM deals WHERE contact_id=c.id AND deleted_at IS NULL UNION
        SELECT d.id FROM deal_contacts dc JOIN deals d ON d.id=dc.deal_id WHERE dc.contact_id=c.id AND d.deleted_at IS NULL)) deals_count,
       (SELECT count(*) FROM tasks t WHERE t.contact_id=c.id AND t.deleted_at IS NULL) tasks_count"),
       format!("LEFT JOIN companies co ON co.id=c.company_id AND co.deleted_at IS NULL AND {}",self.policy.row_sql(Record::Company,"co")))
        } else {
            ("u.name owner_name,(SELECT count(*) FROM deals d WHERE d.company_id=c.id AND d.deleted_at IS NULL) deals_count,
       (SELECT count(*) FROM tasks t WHERE t.company_id=c.id AND t.deleted_at IS NULL) tasks_count,
       (SELECT count(*) FROM contacts x WHERE x.company_id=c.id AND x.deleted_at IS NULL) contacts_count".into(),String::new())
        };
        let mut rows=self.rows(&format!("SELECT c.*,{fields},
      (SELECT count(*) FROM entity_notes WHERE entity_type=@kind AND entity_id=c.id) notes_count,
      (SELECT count(*) FROM attachments WHERE entity_type=@kind AND entity_id=c.id) files_count,
      (SELECT json_group_object(field_id,value) FROM (SELECT v.field_id,v.value FROM custom_field_values v JOIN custom_fields f ON f.id=v.field_id
       WHERE f.entity_type=@kind AND v.entity_id=c.id AND v.value<>'' ORDER BY v.field_id)) custom
      FROM {} c {join} LEFT JOIN users u ON u.id=c.owner_id WHERE c.id IN (SELECT value FROM json_each(@ids)) ORDER BY c.id",e.record().table()))?;
        for r in &mut rows {
            r["custom"] = parse(&r["custom"]);
            if e == Entity::Contact && r["company_name"].is_null() {
                r["company_id"] = Value::Null;
            }
        }
        self.policy.present_all(e.kind(), rows)
    }
}
fn number(v: &Value) -> i64 {
    v.as_i64().unwrap_or_default()
}
fn root(parent: &mut HashMap<i64, i64>, mut n: i64) -> i64 {
    while parent[&n] != n {
        let next = parent[&parent[&n]];
        parent.insert(n, next);
        n = next;
    }
    n
}
fn group(
    e: Entity,
    rows: Vec<Value>,
    skip: &[&str],
    dismissed: HashSet<(i64, i64)>,
) -> Vec<(Vec<i64>, Vec<&'static str>)> {
    let mut buckets: IndexMap<Key, Vec<i64>> = IndexMap::new();
    let mut parent = HashMap::new();
    for r in rows {
        let id = number(&r["id"]);
        parent.insert(id, id);
        for key in keys(e, &r, skip) {
            buckets.entry(key).or_default().push(id);
        }
    }
    // Сначала объединяем связанные пары, затем сохраняем порядок причин
    // по первому появлению пары, как Map и Set в groupDuplicates.
    let mut pairs: IndexMap<_, IndexSet<_>> = IndexMap::new();
    for ((ty, _), ids) in buckets {
        if !(2..=20).contains(&ids.len()) {
            continue;
        }
        for (i, &a) in ids.iter().enumerate() {
            for &b in &ids[i + 1..] {
                if dismissed.contains(&(a, b)) {
                    continue;
                }
                let x = root(&mut parent, a);
                let y = root(&mut parent, b);
                parent.insert(x, y);
                pairs.entry((a, b)).or_default().insert(reason(ty));
            }
        }
    }
    let mut groups: HashMap<_, (IndexSet<_>, IndexSet<_>)> = HashMap::new();
    for ((a, b), reasons) in pairs {
        let (ids, types) = groups.entry(root(&mut parent, a)).or_default();
        ids.extend([a, b]);
        types.extend(reasons);
    }
    let mut out = groups
        .into_values()
        .filter(|(ids, _)| ids.len() > 1)
        .map(|(ids, types)| {
            let mut ids = ids.into_iter().collect::<Vec<_>>();
            ids.sort_unstable();
            (ids, types.into_iter().collect())
        })
        .collect::<Vec<_>>();
    out.sort_by(|(a, _), (b, _)| b.len().cmp(&a.len()).then(b.last().cmp(&a.last())));
    out
}

#[test]
fn transitive_matches_keep_pair_order_and_respect_dismissals() {
    let rows = vec![
        json!({"id":1,"email":"a@example.test"}),
        json!({"id":2,"email":"a@example.test","phone":"89123456789"}),
        json!({"id":3,"phone":"+79123456789"}),
    ];
    assert_eq!(
        group(Entity::Contact, rows.clone(), &[], HashSet::new()),
        vec![(vec![1, 2, 3], vec!["та же почта", "тот же телефон"])]
    );
    assert_eq!(
        group(Entity::Contact, rows.clone(), &[], HashSet::from([(1, 2)])),
        vec![(vec![2, 3], vec!["тот же телефон"])]
    );
    assert!(group(Entity::Contact, rows, &["phone", "email"], HashSet::new()).is_empty());
}

#[test]
fn companies_by_name_and_phone() {
    let row =
        |id: i64, name: &str, phone: &str| json!({"id":id,"name":name,"phone":phone,"email":""});
    let rows = vec![
        row(1, "ООО «Ромашка»", ""),
        row(2, "Ромашка", ""),
        row(3, "Лютик", "+7 900 000-00-01"),
        row(4, "Лютик и партнёры", "89000000001"),
        row(5, "Другая", ""),
    ];
    let ids = |dismissed| {
        group(Entity::Company, rows.clone(), &[], dismissed)
            .into_iter()
            .map(|g| g.0)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(HashSet::new()), [[3, 4], [1, 2]]);
    assert_eq!(ids(HashSet::from([(3, 4)])), [[1, 2]]);
}
