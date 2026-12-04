//! HTTP-слой (axum): маршруты, авторизация, `/healthz`, `/readyz`, скачивание
//! выгрузок `/x/<токен>/<файл>` (architecture.md, 11–13).
//!
//! Сервис MCP — `StreamableHttpService` из `rmcp` без сессий: клиенты ревизии
//! `2026-07-28` и прежние (через `initialize`) обслуживаются на одном адресе.
//! В журнал не попадают ни путь с секретом, ни заголовки, ни тело запроса.
//!
//! Долгий вызов ревизии `2026-07-28` без `progressToken` не молчит до
//! результата: поток SSE открывается через секунду и не даёт прокси оборвать
//! соединение по простою ([`stream`]).

pub mod auth;
pub mod download;
pub mod local;
pub mod stream;

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use futures::future::BoxFuture;
use rmcp::ServerHandler;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

pub use auth::{BearerCheck, hash_token, parse_token_hashes, secret_matches, validate_secret};
pub use stream::{EARLY_STREAM_AFTER, SSE_KEEP_ALIVE};

/// Настройки HTTP-слоя.
#[derive(Debug, Clone)]
pub struct HttpConfig {
    pub listen: SocketAddr,
    /// Публичные имена сервера: разрешены в `Host`, а `https://имя` — в `Origin`.
    pub public_hosts: Vec<String>,
    pub bearer: BearerCheck,
    /// Секрет пути `/c/<секрет>/mcp`.
    pub secret_path: Option<String>,
    /// `/mcp` без токена (только локальная отладка).
    pub insecure_no_auth: bool,
    /// Выгрузки по ссылке (`sudact_export`): маршрут `/x/<токен>/<файл>`.
    pub exports: Option<crate::export::LinkStore>,
}

/// Готовность сервера для `/readyz`.
#[derive(Debug, Clone, Serialize)]
pub struct ReadyReport {
    pub ready: bool,
    pub details: serde_json::Value,
}

/// Функция проверки готовности (состояние хранилища и выключателя).
pub type ReadyFn = Arc<dyn Fn() -> BoxFuture<'static, ReadyReport> + Send + Sync>;

/// Настройки `StreamableHttpService`: без сессий, ответ потоком с
/// служебными сообщениями каждые 15 с, проверка `Host` и `Origin`.
///
/// На пути ревизии `2026-07-28` `rmcp` открывает поток только с первым
/// сообщением обработчика; до него соединение держит [`stream::early_stream`].
pub fn mcp_config(cfg: &HttpConfig, ct: CancellationToken) -> StreamableHttpServerConfig {
    let mut hosts: Vec<String> = vec!["localhost".into(), "127.0.0.1".into(), "::1".into()];
    hosts.extend(
        cfg.public_hosts
            .iter()
            .map(|h| h.trim().to_ascii_lowercase()),
    );
    let origins: Vec<String> = cfg
        .public_hosts
        .iter()
        .map(|h| format!("https://{}", h.trim().to_ascii_lowercase()))
        .collect();
    let mut c = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(false)
        .with_sse_keep_alive(Some(SSE_KEEP_ALIVE))
        .with_allowed_hosts(hosts)
        .with_cancellation_token(ct);
    if !origins.is_empty() {
        c = c.with_allowed_origins(origins);
    }
    c
}

#[derive(Clone)]
struct AuthState {
    bearer: BearerCheck,
    secret: Option<Arc<str>>,
}

async fn bearer_guard(State(st): State<AuthState>, req: Request, next: Next) -> Response {
    let header = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if st.bearer.check_header(header) {
        next.run(req).await
    } else {
        tracing::warn!(route = "mcp", "отказ: нет или неверный токен");
        let mut r = (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
        r.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"sudact-mcp-rs\""),
        );
        r
    }
}

/// Ответ на несуществующий адрес. Тот же ответ — на неверный секрет пути и
/// на неизвестную или истёкшую выгрузку.
pub(crate) fn not_found() -> Response {
    let mut r = StatusCode::NOT_FOUND.into_response();
    r.headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    r
}

async fn secret_guard(
    State(st): State<AuthState>,
    secret: Result<Path<String>, PathRejection>,
    req: Request,
    next: Next,
) -> Response {
    match (&st.secret, secret) {
        (Some(expected), Ok(Path(secret))) if secret_matches(expected, &secret) => {
            next.run(req).await
        }
        _ => {
            // Ответ как на несуществующий адрес, в том числе когда сегмент пути
            // не раскодировался (иначе axum ответил бы 400 и выдал бы, что
            // вход по секретному пути включён).
            tracing::warn!(route = "secret", "отказ: неверный секретный путь");
            not_found()
        }
    }
}

async fn log_requests(req: Request, next: Next) -> Response {
    let route = route_label(req.uri().path());
    let method = req.method().clone();
    let started = std::time::Instant::now();
    let resp = next.run(req).await;
    tracing::info!(
        route,
        method = %method,
        status = resp.status().as_u16(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "http"
    );
    resp
}

/// Метка маршрута для журнала — без секрета и без параметров.
fn route_label(path: &str) -> &'static str {
    if path == "/mcp" {
        "mcp"
    } else if path.starts_with("/c/") {
        "secret"
    } else if path == "/healthz" {
        "healthz"
    } else if path == "/readyz" {
        "readyz"
    } else if path.starts_with("/x/") {
        "export"
    } else {
        "other"
    }
}

/// Собирает маршрутизатор. `factory` создаёт обработчик MCP на каждый запрос
/// (без состояния): всё общее передаётся в него клонами `Arc`.
pub fn router<S, F>(factory: F, cfg: &HttpConfig, ready: ReadyFn, ct: CancellationToken) -> Router
where
    S: ServerHandler + Send + 'static,
    F: Fn() -> Result<S, io::Error> + Send + Sync + 'static,
{
    let service = StreamableHttpService::new(
        factory,
        Arc::new(NeverSessionManager::default()),
        mcp_config(cfg, ct),
    );
    let st = AuthState {
        bearer: cfg.bearer.clone(),
        secret: cfg.secret_path.as_deref().map(Arc::from),
    };

    let mut app = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route(
            "/readyz",
            get(move || {
                let ready = ready.clone();
                async move {
                    let r = ready().await;
                    let code = if r.ready {
                        StatusCode::OK
                    } else {
                        StatusCode::SERVICE_UNAVAILABLE
                    };
                    (code, axum::Json(r))
                }
            }),
        );

    if cfg.bearer.is_configured() {
        app = app.merge(
            Router::new()
                .route_service("/mcp", service.clone())
                .layer(middleware::from_fn(stream::early_stream))
                .layer(middleware::from_fn_with_state(st.clone(), bearer_guard)),
        );
    } else if cfg.insecure_no_auth {
        tracing::warn!("/mcp открыт без авторизации (--insecure-no-auth)");
        app = app.merge(
            Router::new()
                .route_service("/mcp", service.clone())
                .layer(middleware::from_fn(stream::early_stream)),
        );
    } else {
        tracing::info!("/mcp выключен: не заданы SUDACT_TOKEN_HASHES");
    }

    if cfg.secret_path.is_some() {
        app = app.merge(
            Router::new()
                .route_service("/c/{secret}/mcp", service)
                .layer(middleware::from_fn(stream::early_stream))
                .layer(middleware::from_fn_with_state(st, secret_guard)),
        );
    }

    if let Some(store) = &cfg.exports {
        // Без авторизации: секрет — токен в адресе. Метод, отличный от GET и
        // HEAD, — тот же 404, что у неизвестного адреса.
        app = app.route(
            "/x/{token}/{*path}",
            any(download::download).with_state(store.clone()),
        );
    }

    app.fallback(|| async { not_found() })
        .layer(middleware::from_fn(log_requests))
}

/// Запускает HTTP-сервер до отмены `ct`.
pub async fn serve(app: Router, listen: SocketAddr, ct: CancellationToken) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(listen).await?;
    tracing::info!(%listen, "HTTP-сервер запущен");
    axum::serve(listener, app)
        .with_graceful_shutdown(async move { ct.cancelled().await })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use rmcp::model::{ServerCapabilities, ServerConfig};
    use tower::ServiceExt;

    #[derive(Clone)]
    struct Dummy;
    impl ServerHandler for Dummy {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
        }
    }

    fn cfg(token: Option<&str>, secret: Option<&str>) -> HttpConfig {
        HttpConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            public_hosts: vec!["mcp.example.org".into()],
            bearer: BearerCheck::new(
                token
                    .map(|t| parse_token_hashes(&[hash_token(t)]).unwrap())
                    .unwrap_or_default(),
            ),
            secret_path: secret.map(str::to_string),
            insecure_no_auth: false,
            exports: None,
        }
    }

    fn ready() -> ReadyFn {
        Arc::new(|| {
            Box::pin(async {
                ReadyReport {
                    ready: true,
                    details: serde_json::json!({}),
                }
            })
        })
    }

    fn post(path: &str, auth: Option<&str>) -> Request {
        let mut b = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::HOST, "mcp.example.org")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream");
        if let Some(a) = auth {
            b = b.header(header::AUTHORIZATION, a);
        }
        b.body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
        ))
        .unwrap()
    }

    #[tokio::test]
    async fn bearer_required_on_mcp() {
        let app = router(
            || Ok(Dummy),
            &cfg(Some("tok"), None),
            ready(),
            CancellationToken::new(),
        );
        let r = app.clone().oneshot(post("/mcp", None)).await.unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert!(r.headers().contains_key(header::WWW_AUTHENTICATE));
        let r = app
            .clone()
            .oneshot(post("/mcp", Some("Bearer wrong")))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        let r = app.oneshot(post("/mcp", Some("Bearer tok"))).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn secret_path() {
        let secret = "ab".repeat(32);
        let app = router(
            || Ok(Dummy),
            &cfg(None, Some(&secret)),
            ready(),
            CancellationToken::new(),
        );
        let r = app
            .clone()
            .oneshot(post(&format!("/c/{secret}/mcp"), None))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let r = app
            .clone()
            .oneshot(post(&format!("/c/{}/mcp", "cd".repeat(32)), None))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        // без токенов /mcp не смонтирован
        let r = app.oneshot(post("/mcp", None)).await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
    }

    /// Ответ в виде, по которому их сравнивают: код, заголовки, тело.
    async fn snapshot(app: &Router, path: &str) -> (StatusCode, Vec<(String, String)>, Vec<u8>) {
        let r = app.clone().oneshot(post(path, None)).await.unwrap();
        let status = r.status();
        let mut headers: Vec<(String, String)> = r
            .headers()
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or_default().to_string()))
            .collect();
        headers.sort();
        let body = axum::body::to_bytes(r.into_body(), 1 << 20)
            .await
            .unwrap()
            .to_vec();
        (status, headers, body)
    }

    /// Неверный секрет пути — тот же ответ, что у любого несуществующего адреса,
    /// в том числе для сегмента, который не раскодируется в UTF-8: по ответу
    /// нельзя узнать, что вход по секретному пути включён.
    #[tokio::test]
    async fn wrong_secret_is_indistinguishable_from_unknown_path() {
        let secret = "ab".repeat(32);
        let with_secret = router(
            || Ok(Dummy),
            &cfg(None, Some(&secret)),
            ready(),
            CancellationToken::new(),
        );
        let without_secret = router(
            || Ok(Dummy),
            &cfg(Some("tok"), None),
            ready(),
            CancellationToken::new(),
        );
        let reference = snapshot(&without_secret, "/c/zz/mcp").await;
        assert_eq!(reference.0, StatusCode::NOT_FOUND);
        for path in [
            "/c/zz/mcp",
            "/c/%FF/mcp",
            "/c/%C3%28/mcp",
            "/c/%2F/mcp",
            "/x/%FF/mcp",
            "/nope",
        ] {
            assert_eq!(snapshot(&with_secret, path).await, reference, "{path}");
            assert_eq!(snapshot(&without_secret, path).await, reference, "{path}");
        }
        let wrong = format!("/c/{}/mcp", "cd".repeat(32));
        assert_eq!(snapshot(&with_secret, &wrong).await, reference);
    }

    #[tokio::test]
    async fn foreign_host_rejected() {
        let app = router(
            || Ok(Dummy),
            &cfg(Some("tok"), None),
            ready(),
            CancellationToken::new(),
        );
        let mut req = post("/mcp", Some("Bearer tok"));
        req.headers_mut()
            .insert(header::HOST, HeaderValue::from_static("evil.example"));
        let r = app.oneshot(req).await.unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn health() {
        let app = router(
            || Ok(Dummy),
            &cfg(None, None),
            ready(),
            CancellationToken::new(),
        );
        let r = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .header(header::HOST, "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let r = app
            .oneshot(
                Request::builder()
                    .uri("/readyz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    #[test]
    fn labels_hide_secret() {
        assert_eq!(route_label("/c/abcdef/mcp"), "secret");
        assert_eq!(route_label("/mcp"), "mcp");
        assert_eq!(
            route_label(&format!("/x/{}/bundle.zip", "ab".repeat(32))),
            "export"
        );
    }
}
