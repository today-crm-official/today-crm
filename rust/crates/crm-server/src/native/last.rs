//! Последний ответ, когда ни один обработчик не взял запрос. Порядок отказов: чужой сайт, частота, ключ, и только потом «Маршрут не найден».
use super::{Access, HeaderMap, JsonResponse, Method, Native, Uri, client_ip, reply, site};
use axum::response::Response;
use crm_core::{api, auth, error, personal::Write};

impl Native {
    pub(super) async fn unclaimed(
        &self,
        method: &Method,
        uri: &Uri,
        h: &HeaderMap,
        access: Access,
    ) -> Response {
        let (path, head) = (uri.path(), method == Method::HEAD);
        let safe = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
        if !safe
            && path.starts_with("/api/")
            && let Some(refusal) = site(h)
        {
            return reply(refusal, head);
        }
        let Some(ip) = client_ip(h, access) else {
            return reply(error(400, "Не удалось определить адрес отправителя"), head);
        };
        let rate = match self.rate(h, path, &ip, head).await {
            Ok((rate, _)) => rate,
            Err(refusal) => return refusal,
        };
        let wait = self.limit.take(&rate.bucket);
        if wait > 0. {
            return reply(JsonResponse::too_many(wait), head);
        }
        // Маршрут есть, но обработчик его не взял: это наш пробел, а не ошибка в адресе.
        let known = crm_core::routes::Request::candidate(method, uri).is_some()
            || Write::parse(method, uri).is_some()
            || api::Request::parse(method, uri).is_some();
        if known || std::env::var("NODE_ENV").as_deref() == Ok("test") {
            let key = auth::bearer_digest(h).is_some();
            eprintln!("Нет ответа: {method} {path} (маршрут известен: {known}, ключ: {key})");
        }
        reply(
            if known {
                error(503, "Запрос не выполнен, повторите через 5 с")
            } else {
                error(404, "Маршрут не найден")
            },
            head,
        )
    }
}
