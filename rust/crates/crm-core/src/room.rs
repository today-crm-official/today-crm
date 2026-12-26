//! Место в хранилище компании. В облаке у компании 1 ГБ (TODAY_CRM_COMPANY_DISK=1).
//! Занять его до конца нельзя: на полном диске SQLite не пишет, и CRM не запускается, поэтому удалить лишнее уже нечем.
//! Заполнено на 95% — новые записи и файлы не принимаем, правки и обращения клиентов ещё идут. На 99% остаются вход,
//! удаление и обслуживание.
use crate::{auth::JsonResponse, response::error};
use http::Method;
use rusqlite::Connection;
use std::path::Path;

pub const LIMIT: u64 = 1024 * 1024 * 1024;
/// Свободно меньше — новых записей и файлов нет.
pub const NEW: u64 = LIMIT / 20;
/// Свободно меньше — нет и правок.
pub const EDIT: u64 = LIMIT / 100;
// Журнал SQLite растёт на диске и тогда, когда сама база берёт освобождённые страницы.
const JOURNAL: u64 = 4 * 1024 * 1024;
/// Сделка с контактом, компанией и строками поиска занимает 4,3 КБ, столько же на время записи нужно журналу.
pub const ROW: u64 = 10 * 1024;
// Строка CSV около 100 байт, контакт с поиском и журналом — 4 КБ.
const CSV: u64 = 40;

const FULL: &str = "Хранилище компании почти заполнено: новые записи и файлы не сохраняются. Удалите лишнее и очистите корзину.";
const STOPPED: &str =
    "Хранилище компании заполнено: сейчас можно только удалять. Удалите лишнее и очистите корзину.";

pub fn company() -> bool {
    std::env::var("TODAY_CRM_COMPANY_DISK").as_deref() == Ok("1")
}

/// Свободное место компании. Без лимита или если диск не прочитан — None: тогда решает сам диск.
pub fn free(dir: &Path) -> Option<u64> {
    if !company() {
        return None;
    }
    // Почти полный диск в тестах: число байт лежит в файле.
    if std::env::var("NODE_ENV").as_deref() == Ok("test")
        && let Some(path) = std::env::var_os("TODAY_CRM_TEST_DISK_FREE")
        && let Ok(text) = std::fs::read_to_string(path)
    {
        return text.trim().parse().ok();
    }
    let disk = rustix::fs::statvfs(dir).ok()?;
    Some(disk.f_bavail.saturating_mul(disk.f_frsize).min(LIMIT))
}

/// Страницы, которые база освободила после удаления. Файл базы от удаления не уменьшается, но новые записи
/// займут их раньше, чем место на диске.
pub fn reusable(db: &Connection) -> rusqlite::Result<u64> {
    db.query_row(
        "SELECT freelist_count*page_size FROM pragma_freelist_count,pragma_page_size",
        [],
        |r| r.get::<_, i64>(0),
    )
    .map(i64::unsigned_abs)
}

/// Сколько компания ещё может записать: диск и освобождённые страницы базы.
pub fn left(db: &Connection) -> Option<u64> {
    let free = free(Path::new(db.path()?).parent()?)?;
    Some(free.saturating_add(reusable(db).ok()?).min(LIMIT))
}

pub fn fits(need: u64, free: u64, reusable: u64) -> bool {
    free >= JOURNAL && free.saturating_add(reusable) >= need
}

pub fn refusal(need: u64) -> JsonResponse {
    error(507, if need > EDIT { FULL } else { STOPPED })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// Чтение, вход, удаление, обслуживание: можно всегда.
    Always,
    /// Правка того, что есть, и обращение клиента: заявка с сайта, входящее сообщение, звонок.
    Edit,
    /// Действие над отмеченными сделками или задачами: удалять можно всегда, остальное — правка. Что это, видно по телу.
    Bulk,
    New,
    /// Загрузка таблицы: место считаем по её размеру.
    Csv,
    /// Применение плана загрузки: место считаем по числу строк.
    Plan(i64),
}

impl Kind {
    pub fn need(self, body: u64) -> u64 {
        match self {
            Kind::Always => 0,
            Kind::Edit | Kind::Bulk => EDIT,
            Kind::New | Kind::Plan(_) => NEW,
            Kind::Csv => NEW + body.saturating_mul(CSV),
        }
    }
}

// Записи POST, после которых данных не прибавляется, и обращения клиентов.
const EDITS: &[&str] = &[
    "/api/chats/:id/conversations/:id/seen",
    "/api/deal-tags/delete",
    "/api/deal-tags/rename",
    "/api/deals/:id/communications/:id/retry",
    "/api/deals/:id/conversations/:id/link-contact",
    "/api/deals/:id/conversations/:id/seen",
    "/api/deals/:id/restore",
    "/api/duplicates/dismiss",
    "/api/entities/bulk",
    "/api/entities/bulk-field",
    "/api/companies/:id/restore",
    "/api/contacts/:id/restore",
    "/api/inbox/:id/conversations/:id/seen",
    "/api/inbox/:id/not-spam",
    "/api/inbox/:id/reject",
    "/api/inbox/:id/restore",
    "/api/integrations/links/:id/rotate-key",
    "/api/integrations/webhooks/:id/deliveries/:id/retry",
    "/api/integrations/webhooks/:id/rotate-secret",
    "/api/integrations/webhooks/:id/test",
    "/api/me/donate-reminder/seen",
    "/api/me/share-reminder/seen",
    "/api/merge",
    "/api/merges/:id/undo",
    "/api/public/forms/:id",
    "/api/tasks/:id/restore",
    "/api/undo/:id",
    "/api/users/:id/enable",
    "/api/v1/calls",
    "/api/v1/channel-status",
    "/api/v1/leads",
    "/api/v1/messages",
];
const BULK: &[&str] = &["/api/deals/bulk", "/api/tasks/bulk"];
const ALWAYS: &[&str] = &[
    // Инструменты MCP вызывают обычные адреса, каждый проверяется сам.
    "/api/mcp",
    "/api/entities/bulk-delete",
    "/api/import/plans/:id/cancel",
    "/api/login",
    "/api/logout",
    "/api/maintenance/compress",
    "/api/maintenance/compress/run",
    "/api/maintenance/run",
    "/api/me/password",
    "/api/me/presence",
    "/api/migration/cancel",
    "/api/migration/seen",
    "/api/setup",
    "/api/trash/purge",
    "/api/updates/check",
    "/api/updates/install",
    "/api/updates/seen",
    "/api/users/:id/disable",
    "/api/users/:id/password",
    "/api/users/:id/revoke-keys",
    // Файлы сверяют место сами, вместе со своим размером (native/upload.rs).
    "/api/attachments/:id/:id",
    "/api/v1/messages/:id/files",
];

fn like(path: &str, shape: &str) -> bool {
    let path = path.strip_suffix('/').unwrap_or(path);
    let mut parts = path.split('/');
    shape.split('/').all(|want| {
        parts
            .next()
            .is_some_and(|part| want == ":id" || want == part)
    }) && parts.next().is_none()
}

/// Чего требует запрос. Новый POST без строки в списках считается новой записью.
pub fn kind(method: &Method, path: &str) -> Kind {
    let any = |list: &[&str]| list.iter().any(|shape| like(path, shape));
    if !matches!(*method, Method::POST | Method::PUT | Method::PATCH) || any(ALWAYS) {
        return Kind::Always;
    }
    if *method == Method::PATCH || *method == Method::PUT {
        // Свой скин приносит картинки.
        return if like(path, "/api/me/custom-skin") {
            Kind::New
        } else {
            Kind::Edit
        };
    }
    if any(EDITS) {
        return Kind::Edit;
    }
    if any(BULK) {
        return Kind::Bulk;
    }
    if like(path, "/api/import/plans/:id/apply")
        && let Some(id) = path.split('/').nth(4).and_then(|id| id.parse().ok())
    {
        return Kind::Plan(id);
    }
    if path.starts_with("/api/import/") && path.ends_with(".csv") {
        return Kind::Csv;
    }
    Kind::New
}

/// Место для применения плана загрузки.
pub fn plan(db: &Connection, id: i64) -> rusqlite::Result<u64> {
    let rows: i64 = db.query_row(
        "SELECT COALESCE((SELECT rows_count FROM import_plans WHERE id=?),0)",
        [id],
        |r| r.get(0),
    )?;
    Ok(NEW + rows.unsigned_abs().saturating_mul(ROW))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_are_known() {
        let list: Vec<String> =
            serde_json::from_str(include_str!("../fixtures/declarations.json")).unwrap();
        // Параметры в объявлениях называются по-разному, здесь все они :id.
        let routes: Vec<(&str, String)> = list
            .iter()
            .filter_map(|line| line.split_once(" → ")?.0.split_once(' '))
            .map(|(method, path)| {
                let parts = path
                    .split('/')
                    .map(|p| if p.starts_with(':') { ":id" } else { p });
                (method, parts.collect::<Vec<_>>().join("/"))
            })
            .collect();
        for shape in EDITS.iter().chain(BULK) {
            assert!(
                routes.iter().any(|(m, p)| *m == "POST" && p == shape),
                "нет маршрута {shape}"
            );
        }
        for shape in ALWAYS {
            assert!(
                routes.iter().any(|(m, p)| *m != "GET" && p == shape),
                "нет маршрута {shape}"
            );
        }
        // Создание по одному маршруту каждого раздела.
        for path in [
            "deals",
            "deals/quick",
            "deals/7/duplicate",
            "deals/bulk-copy",
            "deals/7/notes",
            "deals/7/messages",
            "contacts",
            "companies",
            "tasks",
            "entities/bulk-task",
            "inbox/7/accept",
            "users",
            "pipelines",
            "import/plans",
            "migration/start",
            "mailings",
            "triggers/7/apply",
        ] {
            assert_eq!(
                kind(&Method::POST, &format!("/api/{path}")),
                Kind::New,
                "{path}"
            );
        }
        for (method, path, want) in [
            (Method::GET, "/api/deals", Kind::Always),
            (Method::DELETE, "/api/deals/7", Kind::Always),
            (Method::POST, "/api/trash/purge/", Kind::Always),
            (Method::POST, "/api/login", Kind::Always),
            (Method::PATCH, "/api/deals/7", Kind::Edit),
            (Method::PUT, "/api/me/custom-skin", Kind::New),
            (Method::POST, "/api/deals/bulk", Kind::Bulk),
            (Method::POST, "/api/tasks/bulk", Kind::Bulk),
            (Method::POST, "/api/v1/leads", Kind::Edit),
            (Method::POST, "/api/public/forms/abc", Kind::Edit),
            (Method::POST, "/api/import/plans/7/apply", Kind::Plan(7)),
            (Method::POST, "/api/import/contacts.csv", Kind::Csv),
            (Method::POST, "/api/deals/7/restore/more", Kind::New),
        ] {
            assert_eq!(kind(&method, path), want, "{method} {path}");
        }
    }

    #[test]
    fn deleted_pages_count_but_the_journal_needs_disk() {
        assert!(fits(NEW, NEW, 0));
        assert!(!fits(NEW, NEW - 1, 0));
        assert!(fits(NEW, EDIT, NEW), "удалили лишнее — можно создавать");
        assert!(!fits(EDIT, JOURNAL - 1, LIMIT));
        assert_eq!(refusal(NEW).status, 507);
        assert!(refusal(NEW).body.contains("очистите корзину"));
        assert!(refusal(EDIT).body.contains("только удалять"));
        assert_eq!(Kind::Csv.need(1_000_000), NEW + 40_000_000);
    }
}
