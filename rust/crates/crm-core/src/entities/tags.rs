use super::*;
use icu_collator::Collator;
use icu_locale_core::locale;
use indexmap::IndexMap;
use std::collections::HashMap;

struct Tag {
    name: String,
    count: i64,
    last: i64,
}

impl Read<'_> {
    pub(super) fn tags(&self, deals: bool, q: &Query) -> Result<JsonResponse> {
        let kinds: &[Record] = if deals {
            &[Record::Deal]
        } else {
            match q.text("kind", 20).as_str() {
                "contact" => &[Record::Contact],
                "company" => &[Record::Company],
                "all" => &[Record::Contact, Record::Company],
                _ => return Ok(error(400, "Проверьте тип списка")),
            }
        };
        let mut counts = IndexMap::<String, Tag>::new();
        let mut serial = 0;
        let mut collect = |raw: &str| {
            serial += 1;
            for name in raw
                .split(',')
                .map(|s| s.trim_matches(crate::space))
                .filter(|s| !s.is_empty())
            {
                let item = counts.entry(name.to_lowercase()).or_insert_with(|| Tag {
                    name: name.into(),
                    count: 0,
                    last: 0,
                });
                // Повтор в одной сделке учитывается один раз, в контакте и компании — каждый раз.
                if !deals || item.last != serial {
                    item.count += 1;
                }
                item.last = serial;
            }
        };
        for &kind in kinds {
            if !self.policy.may_list(kind) {
                return Ok(forbidden());
            }
            if deals {
                let mut stmt = self.statement(&self.policy.visible_tags_sql())?;
                let mut rows = stmt.raw_query();
                while let Some(row) = rows.next()? {
                    collect(row.get_ref(0)?.as_str()?);
                }
            } else {
                self.entity_tags(kind, &mut collect)?;
            }
        }
        let ru = Collator::try_new(locale!("ru").into(), Default::default())
            .expect("Встроенные данные ICU");
        counts.sort_by(|_, a, _, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| ru.compare(&a.name, &b.name))
        });
        if deals {
            let colors: HashMap<_, _> = crate::boot::colors(self.db)?.into_iter().collect();
            let items=counts.into_iter().map(|(key,item)|json!({
                "name":item.name,"count":item.count,"color":colors.get(&key).map_or("",String::as_str)
            })).collect::<Vec<_>>();
            return Ok(ok(items));
        }
        let wanted = q.text("q", 120).trim_matches(crate::space).to_lowercase();
        if !wanted.is_empty() {
            counts.retain(|key, _| key.contains(&wanted))
        }
        let page = q.page(100, 500);
        let total = counts.len() as i64;
        let items = counts
            .into_values()
            .skip(page.offset as usize)
            .take(page.limit as usize)
            .map(|item| json!({"tag":item.name,"count":item.count}))
            .collect();
        Ok(page_response(items, total, Some(page)))
    }

    fn entity_tags(&self, kind: Record, mut collect: impl FnMut(&str)) -> Result<()> {
        // Для словаря нужны все видимые строки, в порядке id определяется написание тега.
        // Читаем курсором без промежуточного списка и без повторных проходов по владельцам.
        let sql = format!(
            "SELECT e.tags FROM {} e WHERE e.deleted_at IS NULL AND e.tags<>'' AND {}
            ORDER BY e.id",
            kind.table(),
            self.policy.list_sql(kind, "e")
        );
        let mut stmt = self.statement(&sql)?;
        let mut rows = stmt.raw_query();
        while let Some(row) = rows.next()? {
            collect(row.get_ref(0)?.as_str()?);
        }
        Ok(())
    }
}

#[test]
fn repeated_tags_across_chunks() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TEMP VIEW contacts AS WITH RECURSIVE seq(id) AS (
        SELECT 1 UNION ALL SELECT id+2 FROM seq WHERE id<8193
    ) SELECT id,NULL deleted_at,CASE WHEN id=1 THEN 'VIP, vip' WHEN id=8193 THEN 'vip, Май' ELSE 'vip' END tags FROM seq;
    PRAGMA query_only=ON;")?;
    let policy = Policy::load(&db, &crate::auth::Principal::Integration { key_id: 1 })?.unwrap();
    let result = super::read(
        &db,
        &policy,
        &Handler::EntityTags,
        &Query::parse("kind=contact&limit=1"),
    )?;
    assert_eq!(result.body, r#"[{"tag":"VIP","count":4098}]"#);
    assert_eq!(result.headers["x-total-count"], "2");
    assert_eq!(result.headers["x-next-offset"], "1");
    Ok(())
}

// У v4 нет проверки раздела «База». Доступ определяет область самой выборки.
// Написание тега берём из первой видимой строки, как в справочнике экрана.
pub(crate) fn api_tags(db: &Connection, policy: &Policy<'_>, kind: Record) -> Result<Vec<String>> {
    let read = Read {
        db,
        policy,
        params: vec![],
    };
    let mut names = IndexMap::new();
    let mut collect = |raw: &str| {
        for name in raw
            .split(',')
            .map(|s| s.trim_matches(crate::space))
            .filter(|s| !s.is_empty())
        {
            names
                .entry(name.to_lowercase())
                .or_insert_with(|| name.to_owned());
        }
    };
    if kind == Record::Deal {
        // Полный справочник читает все сделки. Порядок индекса доски задаёт
        // первое написание тега, но обход самого индекса читает таблицу вразброс.
        let sql = if policy.sees_all_deals() {
            "SELECT d.tags FROM deals d NOT INDEXED WHERE d.deleted_at IS NULL AND d.tags<>'' ORDER BY d.stage_id,COALESCE(d.board_position,-d.id),d.updated_at DESC,d.id DESC".to_owned()
        } else {
            policy.visible_tags_sql()
        };
        let mut stmt = read.statement(&sql)?;
        let mut rows = stmt.raw_query();
        while let Some(row) = rows.next()? {
            collect(row.get_ref(0)?.as_str()?);
        }
    } else {
        read.entity_tags(kind, collect)?;
    }
    let ru =
        Collator::try_new(locale!("ru").into(), Default::default()).expect("Встроенные данные ICU");
    let mut names = names.into_values().collect::<Vec<_>>();
    names.sort_by(|a, b| ru.compare(a, b));
    Ok(names)
}
