//! Скачивание выгрузки: `GET` и `HEAD /x/<токен>/<путь файла>`.
//!
//! - Авторизации нет: секрет — токен (32 случайных байта) в адресе.
//! - Отдаются только файлы из перечня манифеста набора ([`LinkStore::resolve`]):
//!   обход каталога и чтение служебных файлов невозможны.
//! - Неизвестный или истёкший токен, чужой путь, нераскодируемый сегмент,
//!   другой метод — тот же 404, что у любого несуществующего адреса: по ответу
//!   нельзя узнать, существует ли выгрузка.
//! - Токен не пишется в журнал: маршрут в журнале — `export` (`route_label`).

use axum::body::Body;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use chrono::Utc;

use super::not_found;
use crate::export::LinkStore;

/// Ответ на запрос файла выгрузки.
pub async fn download(
    State(store): State<LinkStore>,
    method: Method,
    params: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return not_found();
    }
    let Ok(Path((token, path))) = params else {
        return not_found();
    };
    let now = Utc::now();
    let served = tokio::task::spawn_blocking(move || store.resolve(&token, &path, now))
        .await
        .ok()
        .flatten();
    let Some(served) = served else {
        return not_found();
    };
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        match tokio::fs::read(&served.file).await {
            Ok(bytes) if bytes.len() as u64 == served.size => Body::from(bytes),
            // Набор удалён обслуживанием между проверкой и чтением.
            _ => return not_found(),
        }
    };
    let mut r = Response::new(body);
    *r.status_mut() = StatusCode::OK;
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(served.content_type),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(served.size));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if let Some(name) = &served.attachment
        && let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\""))
    {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    r
}
