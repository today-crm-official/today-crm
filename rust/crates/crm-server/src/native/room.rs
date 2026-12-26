//! Лимит хранилища компании проверяется до обработчика: у всех адресов записи отказ один (crm-core/room.rs).
use super::{Native, reply};
use axum::{
    http::{HeaderMap, Method, header},
    response::Response,
};
use crm_core::{
    auth::{self, JsonResponse},
    db,
    room::{self, Kind},
};

fn free() -> Option<u64> {
    room::free(db::file_path().parent()?)
}

impl Native {
    pub(super) async fn full(
        &self,
        method: &Method,
        path: &str,
        h: &HeaderMap,
    ) -> Option<Response> {
        let kind = room::kind(method, path);
        // Массовое действие проверяет bulk_room, когда прочитано тело.
        if matches!(kind, Kind::Always | Kind::Bulk) || !path.starts_with("/api/") {
            return None;
        }
        let free = free()?;
        // Без входа о месте не рассказываем: обработчик сам ответит 401.
        let open = path.starts_with("/api/public/") || path.starts_with("/api/invite/");
        if !open && auth::session_digest(h).is_none() && auth::bearer_digest(h).is_none() {
            return None;
        }
        let body = h
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .unwrap_or(0);
        let need = match kind {
            // План не прочитан — обработчик ответит об этом сам.
            Kind::Plan(id) => self.readers.read(move |db| room::plan(db, id)).await.ok()?,
            kind => kind.need(body),
        };
        self.short(need, free).await.map(|r| reply(r, false))
    }

    // Отказ, если места меньше, чем нужно. База с освобождёнными страницами читается только на почти полном диске.
    async fn short(&self, need: u64, free: u64) -> Option<JsonResponse> {
        if room::fits(need, free, 0) {
            return None;
        }
        let reusable = self.readers.read(room::reusable).await.ok()?;
        (!room::fits(need, free, reusable)).then(|| room::refusal(need))
    }

    /// Массовое действие: удалить отмеченное можно и на полном диске, остальное — правка.
    pub(super) async fn bulk_room(
        &self,
        method: &Method,
        path: &str,
        h: &HeaderMap,
        action: impl FnOnce() -> Option<String>,
    ) -> Option<JsonResponse> {
        if room::kind(method, path) != Kind::Bulk {
            return None;
        }
        let free = free()?;
        if (auth::session_digest(h).is_none() && auth::bearer_digest(h).is_none())
            || action().as_deref() == Some("delete")
        {
            return None;
        }
        self.short(room::EDIT, free).await
    }

    /// Место для копий сделок: сколько их, известно после проверок запроса.
    pub(crate) async fn copy_room(&self, deals: usize) -> Option<JsonResponse> {
        self.short(room::NEW + deals as u64 * room::ROW, free()?)
            .await
    }
}
