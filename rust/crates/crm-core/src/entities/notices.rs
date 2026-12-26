use super::*;
use crate::access::catalog::SETTINGS_MAINTENANCE;
use rusqlite::Error;

// Все четыре таблицы ссылаются на users, включая отключённых. Отдельная
// строка NULL нужна записям без ответственного. Так работает составной
// индекс (owner_id, deleted_at), даже если видны все сотрудники.
const OWNERS: &str = "(SELECT id FROM users UNION ALL SELECT NULL) owners";

impl Read<'_> {
    pub(super) fn trash_deals(&mut self, q: &Query) -> Result<JsonResponse> {
        let page = q.page(500, 500);
        self.page(page);
        let from = format!(
            "FROM {OWNERS} CROSS JOIN deals d INDEXED BY idx_deals_owner_live ON d.owner_id IS owners.id AND d.deleted_at IS NOT NULL AND {}",
            self.policy.list_sql(Record::Deal, "d")
        );
        let total = self.count(&from)?;
        let rows=self.rows(&format!("SELECT d.id,d.name,d.price,d.deleted_at,d.loss_reason,u.name owner_name,s.name stage_name {from}
      LEFT JOIN users u ON u.id=d.owner_id JOIN stages s ON s.id=d.stage_id ORDER BY d.deleted_at DESC,d.id DESC LIMIT @limit OFFSET @offset"))?;
        Ok(page_response(rows, total, Some(page)))
    }
    pub(super) fn notifications(&self) -> Result<JsonResponse> {
        let mut out = vec![];
        let migration = self.rows(
            "SELECT account_url,report_json FROM migration_jobs
            WHERE owner_id=@me AND status='done' AND seen_at IS NULL ORDER BY id DESC LIMIT 1",
        )?;
        if let Some(row) = migration.first() {
            let source = if crate::migration::view::bitrix(text(&row["account_url"])) {
                "Битрикс24"
            } else {
                "ОМА"
            };
            let report = parse(&row["report_json"]);
            // notice || текст по умолчанию: любое истинное значение JSON уходит как есть.
            let notice = &report["notice"];
            let falsy = match notice {
                Value::Null | Value::Bool(false) => true,
                Value::String(s) => s.is_empty(),
                Value::Number(n) => n.as_f64() == Some(0.),
                _ => false,
            };
            let text = if falsy {
                json!("Итоги — в отчёте раздела «Переезд из другой CRM»")
            } else {
                notice.clone()
            };
            out.push(json!({"id":"migration","title":format!("Переезд из {source} закончен"),"text":text,"count":1}));
        }
        if !self.policy.can(SETTINGS_MAINTENANCE) {
            return Ok(ok(out));
        }
        let mut count = 0;
        let mut days = 10;
        for table in ["deals", "contacts", "companies", "tasks"] {
            let merged = if matches!(table, "companies" | "contacts") {
                "AND merged_into IS NULL"
            } else {
                ""
            };
            let row=self.one(&format!("SELECT COUNT(*) n,MIN(purge) first FROM
       (SELECT max(julianday(t.deleted_at)+100, julianday((SELECT value FROM app_settings WHERE key='trash_policy_since'))+10) purge
        FROM {OWNERS} CROSS JOIN {table} t INDEXED BY idx_{table}_owner_live ON t.owner_id IS owners.id AND t.deleted_at IS NOT NULL {merged})
       WHERE purge<=julianday('now')+10"))?;
            count += row["n"].as_i64().unwrap_or_default();
            if let Some(jd) = row["first"].as_f64() {
                let ms = ((jd - 2440587.5) * 86400000.) as i64 - now_ms();
                days = days.min((ms.max(0) + 86399999) / 86400000);
            }
        }
        if count > 0 {
            let noun = plural(count, ["запись", "записи", "записей"]);
            let text = if days == 0 {
                "Ближайшее удаление — этой ночью. Восстановите нужное или удалите сразу.".to_owned()
            } else {
                format!(
                    "Ближайшее удаление — через {days} {}. Восстановите нужное или удалите сразу.",
                    plural(days, ["день", "дня", "дней"])
                )
            };
            out.push(json!({"id":"trash","count":count,"title":format!("Из корзины удалятся навсегда {count} {noun}"),"text":text}));
        }
        if let Some(disk) = disk_notice(self.db)? {
            out.push(disk);
        }
        let n=self.count("FROM pipelines p CROSS JOIN inbox_leads l ON l.pipeline_id=p.id AND l.status='pending' AND l.suspicious<>''")?;
        if n > 0 {
            let noun = plural(n, ["заявка", "заявки", "заявок"]);
            out.push(json!({"id":"suspicious","count":n,"title":format!("{n} {noun} под подозрением"),"text":"Похоже на спам: без отметки формы, слишком быстро или слишком много с одной формы. Проверьте в «Входящих»."}));
        }
        Ok(ok(out))
    }
}

fn plural(n: i64, words: [&str; 3]) -> &str {
    match (n % 100, n % 10) {
        (11..=14, _) => words[2],
        (_, 1) => words[0],
        (_, 2..=4) => words[1],
        _ => words[2],
    }
}
fn disk_notice(db: &Connection) -> Result<Option<Value>> {
    let path = std::path::Path::new(db.path().ok_or(Error::InvalidQuery)?)
        .parent()
        .ok_or(Error::InvalidQuery)?;
    let Ok(fs) = rustix::fs::statfs(path) else {
        return Ok(None);
    };
    let free = fs.f_bavail as f64 * fs.f_bsize as f64;
    Ok(match crate::room::left(db) {
        Some(free) => disk_text(GIB, free as f64, true),
        None => disk_text(fs.f_blocks as f64 * fs.f_bsize as f64, free, false),
    })
}

const GIB: f64 = 1073741824.;

// Байты всего и свободно. До 90% уведомления нет: жёлтую плашку с 70% рисует раздел «Обслуживание».
fn disk_text(total: f64, free: f64, company: bool) -> Option<Value> {
    if total == 0. {
        return None;
    }
    let used = (total - free) / total * 100.;
    let level = [100, 95, 90].into_iter().find(|&n| used >= n as f64)?;
    let (title, text) = if company {
        let mb = (free / 1048576.).floor();
        (
            if level == 100 {
                "Хранилище компании заполнено".into()
            } else {
                format!("Хранилище компании заполнено на {}%", used.floor())
            },
            if level >= 95 {
                format!(
                    "Лимит компании — 1 ГБ. Осталось {mb} МБ. Новые записи и файлы не сохраняются. Удалите лишнее и очистите корзину в разделе «Обслуживание»."
                )
            } else {
                format!(
                    "Лимит компании — 1 ГБ. Осталось {mb} МБ. На 95% CRM перестанет сохранять новые записи и файлы. Удалите ненужные файлы или сожмите картинки в разделе «Обслуживание»."
                )
            },
        )
    } else if level == 100 {
        ("Диск сервера заполнен".into(),"CRM не сможет сохранять новые записи и файлы. Освободите место на сервере или увеличьте диск.".into())
    } else {
        let gb = format!("{:.1}", (free / GIB * 10.).round() / 10.).replace('.', ",");
        (
            format!("Диск сервера занят на {}%", used.round()),
            format!(
                "Свободно {gb} ГБ. Освободите место: удалите лишние файлы, очистите корзину или увеличьте диск. Подробно — в «Обслуживании»."
            ),
        )
    };
    Some(json!({"id":"disk","count":1,"level":level,"title":title,"text":text}))
}

#[test]
fn disk_thresholds_and_text() {
    let at = |used: f64, company| disk_text(100. * GIB, (100. - used) * GIB, company);
    assert!(disk_text(0., 0., false).is_none(), "диск не прочитан");
    for used in [69., 70., 85., 89.9] {
        assert!(at(used, false).is_none(), "{used}% — без красной цифры");
    }
    for (used, level) in [(90., 90), (92., 90), (95., 95), (97., 95), (100., 100)] {
        let notice = at(used, false).unwrap();
        assert_eq!(notice["id"], "disk");
        assert_eq!(notice["count"], 1);
        assert_eq!(notice["level"], level, "{used}%");
    }
    let title = |used, company| at(used, company).unwrap()["title"].clone();
    assert_eq!(title(92., false), "Диск сервера занят на 92%");
    assert_eq!(title(100., false), "Диск сервера заполнен");
    assert_eq!(title(92., true), "Хранилище компании заполнено на 92%");
    assert_eq!(title(100., true), "Хранилище компании заполнено");
    let text = |used| at(used, true).unwrap()["text"].to_string();
    assert!(text(94.).contains("На 95% CRM перестанет"));
    assert!(text(95.).contains("не сохраняются. Удалите лишнее"));
}
