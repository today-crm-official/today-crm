mod summary;
use super::*;
use crm_core::{
    access::present::{Kind, mask_pipelines, search_nothing},
    object, page_response,
    query::decimal,
};
use read::Read;

const TYPES: [(&str, &str); 14] = [
    ("call", "Звонки"),
    ("message", "Сообщения"),
    ("email", "Письма"),
    ("note", "Примечания"),
    ("task_new", "Новые задачи"),
    ("task_done", "Выполнено"),
    ("task_edit", "Правки задач"),
    ("stage", "Этапы"),
    ("edit", "Правки полей"),
    ("created", "Новые записи"),
    ("file", "Файлы"),
    ("deleted", "Удаления"),
    ("access", "Роли и доступ"),
    ("system", "Система"),
];

// Порядок ветвей важен: событие получает первый подошедший вид.
fn source(page: bool) -> String {
    let (activity, entity, messages, access) = if page {
        (
            "a.id IN (SELECT value FROM json_each(@a))",
            "ea.id IN (SELECT value FROM json_each(@e))",
            "c.id IN (SELECT value FROM json_each(@c))",
            "x.id IN (SELECT value FROM json_each(@x))",
        )
    } else {
        (
            "(a.user_id IN (SELECT id FROM users) OR a.user_id IS NULL)",
            "ea.entity_type IN ('company','contact')",
            "c.created_at IS NOT NULL",
            "x.target_type IN ('role','user','invite')",
        )
    };
    // Иначе для второй выборки SQLite заново проходит все события каждого вида.
    let by_id = if page { "NOT INDEXED" } else { "" };
    let idx = if page {
        ""
    } else {
        "INDEXED BY idx_activity_user"
    };
    format!(
        r#"(
  SELECT 'a' || a.id key,'deal' entity_type,a.deal_id entity_id,d.name entity_name,s.pipeline_id,a.user_id,a.event,
    a.created_at,CASE
  WHEN a.user_id IS NULL OR a.event LIKE 'Триггер%' OR a.event LIKE 'Перенесено%' THEN 'system'
  WHEN a.event LIKE 'Этап изменён%' THEN 'stage'
  WHEN a.event LIKE 'Задача выполнена%' THEN 'task_done'
  WHEN a.event LIKE 'Задача создана%' THEN 'task_new'
  WHEN a.event LIKE 'Задача%' OR a.event LIKE 'Срок задачи%' THEN 'task_edit'
  WHEN a.event LIKE 'Добавлена заметка%' OR a.event LIKE 'Примечание%' THEN 'note'
  WHEN a.event LIKE 'Прикреплён файл%' THEN 'file'
  WHEN a.event LIKE 'Сделка создана%' OR a.event LIKE 'Сделка импортирована%' OR a.event LIKE 'Заявка%' THEN 'created'
  WHEN a.event LIKE '%в корзину%' OR a.event LIKE 'Контакт удалён%' THEN 'deleted'
  ELSE 'edit' END type,a.via
  FROM activity a {idx} JOIN deals d ON d.id=a.deal_id JOIN stages s ON s.id=d.stage_id
  WHERE {activity}
  UNION ALL
  SELECT 'e' || ea.id,ea.entity_type,ea.entity_id,x.name,NULL,ea.user_id,ea.event,ea.created_at,CASE
  WHEN ea.user_id IS NULL THEN 'system'
  WHEN ea.event LIKE 'Контакт создан%' OR ea.event LIKE 'Компания создана%' THEN 'created'
  WHEN ea.event LIKE '%в корзину%' THEN 'deleted'
  ELSE 'edit' END,ea.via
  FROM entity_activity ea {by_id}
  JOIN (SELECT 'contact' t,id,name FROM contacts UNION ALL SELECT 'company',id,name FROM companies) x
    ON x.t=ea.entity_type AND x.id=ea.entity_id
  WHERE {entity}
  UNION ALL
  SELECT 'c' || c.id,'deal',c.deal_id,d.name,s.pipeline_id,c.user_id,
    CASE c.kind
  WHEN 'call' THEN CASE c.direction WHEN 'incoming' THEN 'Входящий звонок' ELSE 'Исходящий звонок' END
  WHEN 'message' THEN CASE c.direction WHEN 'incoming' THEN 'Входящее сообщение' ELSE 'Исходящее сообщение' END
  ELSE CASE c.direction WHEN 'incoming' THEN 'Входящее письмо' ELSE 'Исходящее письмо' END END || ': ' || substr(coalesce(nullif(c.subject,''),c.body),1,160),c.created_at,
    CASE WHEN c.user_id IS NULL THEN 'system' ELSE c.kind END,NULL
  FROM deal_communications c JOIN deals d ON d.id=c.deal_id JOIN stages s ON s.id=d.stage_id
  WHERE {messages}
  UNION ALL
  SELECT 'x' || x.id,x.target_type,x.target_id,x.target_name,NULL,x.user_id,x.event,x.created_at,
    CASE WHEN x.user_id IS NULL THEN 'system' ELSE 'access' END,x.via
  FROM access_activity x WHERE {access}
) j"#
    )
}

fn ids(q: &Query, k: &str) -> Vec<i64> {
    let mut seen = HashSet::new();
    q.string(k)
        .split(',')
        .filter_map(decimal)
        .filter(|&id| id > 0 && seen.insert(id))
        .take(500)
        .collect()
}
fn time(s: &str) -> bool {
    s.is_empty()
        || (s.len() == 5
            && s.as_bytes()[2] == b':'
            && s.bytes()
                .enumerate()
                .all(|(i, b)| i == 2 || b.is_ascii_digit())
            && &s[..2] < "24"
            && &s[3..] < "60")
}

pub(in crate::heavy) fn compute(
    db: &Connection,
    p: &Policy<'_>,
    job: &Job,
    execution: Execution,
) -> Result<JsonResponse> {
    let q = Query::parse(&job.query);
    let mut r = Read::new(db, p);
    let mut filters = vec![p.journal_sql()];
    let (from, to) = (q.string("from"), q.string("to"));
    if (!from.is_empty() && !day::valid(&from))
        || (!to.is_empty() && (!day::valid(&to) || from > to))
    {
        return Ok(error(400, "Проверьте период"));
    }
    if (!from.is_empty() && date(&from).is_none()) || (!to.is_empty() && date(&to).is_none()) {
        return Ok(error(500, "Ошибка сервера"));
    }
    // Грубые границы по UTC позволяют выбрать переписку из индекса до перевода в московское время.
    if let Some(t) = date(&from) {
        filters.push("j.created_at>=@lo AND date(j.created_at,'+3 hours')>=@from".into());
        r.bind("@lo", iso(t + MSK - DAY)[..10].to_owned());
        r.bind("@from", from.clone());
    }
    if let Some(t) = date(&to) {
        filters.push("j.created_at<@hi AND date(j.created_at,'+3 hours')<=@to".into());
        r.bind("@hi", iso(t + MSK + DAY)[..10].to_owned());
        r.bind("@to", to.clone());
    }
    let (tf, tt) = (q.string("time_from"), q.string("time_to"));
    if !time(&tf) || !time(&tt) {
        return Ok(error(400, "Проверьте время"));
    }
    if !tf.is_empty() {
        filters.push("strftime('%H:%M',j.created_at,'+3 hours')>=@tf".into());
        r.bind("@tf", tf);
    }
    if !tt.is_empty() {
        filters.push("strftime('%H:%M',j.created_at,'+3 hours')<=@tt".into());
        r.bind("@tt", tt);
    }
    let users = p.narrow_people(&ids(&q, "user_ids"));
    if p.people() == Some(&[]) {
        filters.push("0".into())
    } else if !users.is_empty() {
        filters.push("j.user_id IN (SELECT value FROM json_each(@users))".into());
        r.bind("@users", json!(users).to_string());
    }
    if execution == Execution::JournalSummary {
        // Сводка за период всегда считает все типы, без фильтров текста и воронки.
        return summary::compute(&r, &filters, &q, &from, &to);
    }
    let page = q.page(100, 500);
    let types = q.string("types");
    if types == "none" {
        return Ok(page_response(vec![], 0, Some(page)));
    }
    let types = types
        .split(',')
        .filter(|v| TYPES.iter().any(|(k, _)| v == k))
        .collect::<Vec<_>>();
    if !types.is_empty() {
        filters.push("j.type IN (SELECT value FROM json_each(@types))".into());
        r.bind("@types", json!(types).to_string());
    }
    if q.string("people") == "1" {
        filters.push("j.user_id IS NOT NULL AND j.type<>'system'".into());
    }
    let pipes = ids(&q, "pipeline_ids");
    if !pipes.is_empty() {
        filters.push("j.pipeline_id IN (SELECT value FROM json_each(@pipes))".into());
        r.bind("@pipes", json!(pipes).to_string());
    }
    let asked = q.string("q");
    let terms = p.search_terms(&asked);
    if search_nothing(&asked, &terms) {
        return Ok(page_response(vec![], 0, Some(page)));
    }
    let terms = String::from_utf16_lossy(
        &terms
            .trim_matches(space)
            .encode_utf16()
            .take(200)
            .collect::<Vec<_>>(),
    );
    let names = p.history_pipeline_names()?;
    if !terms.is_empty() {
        let text = if names.is_some() {
            "CASE WHEN j.entity_type='user' AND instr(j.event,': воронки: ')>0 THEN substr(j.event,1,instr(j.event,': воронки: ')-1) ELSE j.event END"
        } else {
            "j.event"
        };
        filters.push(format!(
            "(contains_search({text},@q) OR contains_search(j.entity_name,@q))"
        ));
        r.bind("@q", terms);
    }
    let sql = format!(
        "SELECT j.created_at,j.key FROM {} WHERE {}",
        source(false),
        filters.join(" AND ")
    );
    let (total, keys) = select(&r, sql, page)?;
    let mut groups: HashMap<u8, Vec<i64>> = HashMap::new();
    for key in keys {
        groups
            .entry(key.as_bytes()[0])
            .or_default()
            .push(key[1..].parse().unwrap());
    }
    for (name, k) in [("@a", b'a'), ("@e", b'e'), ("@c", b'c'), ("@x", b'x')] {
        r.bind(
            name,
            json!(groups.remove(&k).unwrap_or_default()).to_string(),
        );
    }
    // В том же снимке получаем полный текст только для уже проверенных строк страницы.
    let mut stmt=r.stmt(&format!("SELECT j.key,j.entity_type,j.entity_id,j.entity_name,j.pipeline_id,j.user_id,u.name user_name,j.event,j.type,
        j.created_at,j.via FROM {} LEFT JOIN users u ON u.id=j.user_id ORDER BY j.created_at DESC,j.key DESC",source(true)))?;
    let mut rows = stmt.raw_query();
    let mut stage=db.prepare("SELECT from_stage_name FROM deal_stage_history WHERE deal_id=?1 AND from_stage_name IS NOT NULL
       AND created_at BETWEEN datetime(?2,'-2 seconds') AND datetime(?2,'+2 seconds')
       ORDER BY abs(julianday(created_at)-julianday(?2)),id DESC LIMIT 1")?;
    let mut items = vec![];
    while let Some(row) = rows.next()? {
        let mut item = object(row)?;
        let event = item["event"].as_str().unwrap_or_default();
        if item["type"] == "stage"
            && item["entity_type"] == "deal"
            && item["key"].as_str().is_some_and(|s| s.starts_with('a'))
            && let Some(prefix) = ["Этап изменён: ", "Этап изменён через API: "]
                .into_iter()
                .find(|k| event.starts_with(k))
            && let Some(name) = stage
                .query_row(
                    rusqlite::params![row.get::<_, i64>(2)?, row.get::<_, String>(9)?],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .filter(|v| !v.is_empty())
        {
            item["event"] = json!(format!("{prefix}{name} → {}", &event[prefix.len()..]));
            item["from_stage"] = json!(name);
        } else if item["entity_type"] == "user" {
            item["event"] = json!(mask_pipelines(event, names.as_deref()));
        }
        items.push(item);
    }
    Ok(page_response(
        p.present_all(Kind::Journal, items)?,
        total,
        Some(page),
    ))
}

fn select(r: &Read, mut sql: String, page: crm_core::query::Page) -> Result<(i64, Vec<String>)> {
    use std::{cmp::Reverse, collections::BinaryHeap};
    let n = page.offset.saturating_add(page.limit);
    // В начале журнала достаточно лучших ключей. На глубокой странице SQLite
    // может выгрузить сортировку на диск, огромный offset не задаёт размер кучи.
    let deep = n > 4096;
    if deep {
        sql.push_str(" ORDER BY j.created_at DESC,j.key DESC")
    }
    let mut stmt = r.stmt(&sql)?;
    let mut rows = stmt.raw_query();
    let mut heap = BinaryHeap::<Reverse<(String, String)>>::new();
    let mut out = vec![];
    let mut total = 0;
    while let Some(row) = rows.next()? {
        if deep {
            if (page.offset..n).contains(&total) {
                out.push(row.get(1)?);
            }
        } else {
            let stamp = row.get_ref(0)?.as_str().unwrap_or_default();
            let key = row.get_ref(1)?.as_str().unwrap();
            if heap.len() < n as usize
                || heap
                    .peek()
                    .is_some_and(|Reverse((t, k))| (stamp, key) > (t.as_str(), k.as_str()))
            {
                if heap.len() == n as usize {
                    heap.pop();
                }
                heap.push(Reverse((stamp.to_owned(), key.to_owned())));
            }
        }
        total += 1;
    }
    if !deep {
        out = heap
            .into_sorted_vec()
            .into_iter()
            .skip(page.offset as usize)
            .map(|Reverse((_, k))| k)
            .collect();
    }
    Ok((total, out))
}
