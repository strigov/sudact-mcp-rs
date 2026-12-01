//! MCP поверх HTTP-слоя сервера (`http::router`): авторизация Bearer и секретный
//! путь, обе эпохи протокола на одном адресе, сервис без состояния.
//! Сервер слушает 127.0.0.1 на случайном порту; к внешней сети запросов нет.

mod mcp_common;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use mcp_common::{Fake, server};
use rmcp::model::{CacheScope, CallToolRequestParams, ClientConfig, ProtocolVersion};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientHandler, ClientLifecycleMode, ClientServiceExt, ServiceExt};
use serde_json::{Value, json};
use sudact_mcp::http::{
    BearerCheck, HttpConfig, ReadyFn, ReadyReport, hash_token, parse_token_hashes, router,
};
use sudact_mcp::mcp::{LIST_TTL_MS, McpConfig};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;

const TOKEN: &str = "test-token-0123456789";

fn secret() -> String {
    "5e".repeat(32)
}

#[derive(Clone, Default)]
struct Client {
    legacy: bool,
}

impl ClientHandler for Client {
    fn get_info(&self) -> ClientConfig {
        if self.legacy {
            ClientConfig::default().with_protocol_version(ProtocolVersion::V_2025_11_25)
        } else {
            ClientConfig::default()
        }
    }
}

fn app(ct: &CancellationToken) -> axum::Router {
    let mcp = server(Fake::new(), McpConfig::default());
    let cfg = HttpConfig {
        listen: "127.0.0.1:0".parse().expect("адрес"),
        public_hosts: vec!["mcp.example.org".into()],
        bearer: BearerCheck::new(parse_token_hashes(&[hash_token(TOKEN)]).expect("хэш")),
        secret_path: Some(secret()),
        insecure_no_auth: false,
    };
    let ready: ReadyFn = Arc::new(|| {
        Box::pin(async {
            ReadyReport {
                ready: true,
                details: json!({}),
            }
        })
    });
    // Обработчик создаётся один раз, фабрика только клонирует его.
    router(move || Ok(mcp.clone()), &cfg, ready, ct.child_token())
}

/// Запускает HTTP-сервер на 127.0.0.1 и возвращает базовый адрес.
async fn spawn(ct: &CancellationToken) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("порт");
    let addr = listener.local_addr().expect("адрес");
    let app = app(ct);
    let stop = ct.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move { stop.cancelled().await })
            .await;
    });
    format!("http://{addr}")
}

fn transport(url: String, token: Option<&str>) -> StreamableHttpClientTransport<reqwest::Client> {
    let mut cfg = StreamableHttpClientTransportConfig::with_uri(url);
    if let Some(t) = token {
        cfg = cfg.auth_header(t);
    }
    StreamableHttpClientTransport::from_config(cfg)
}

#[tokio::test]
async fn legacy_initialize_and_tools_list_with_bearer() {
    let ct = CancellationToken::new();
    let base = spawn(&ct).await;
    let c = Client { legacy: true }
        .serve(transport(format!("{base}/mcp"), Some(TOKEN)))
        .await
        .expect("initialize");
    let info = c.peer_info().expect("сведения о сервере");
    assert_eq!(info.protocol_version, ProtocolVersion::V_2025_11_25);
    assert_eq!(
        info.server_info.as_ref().map(|s| s.name.as_str()),
        Some("sudact-mcp-rs")
    );
    assert!(info.instructions.as_deref().is_some_and(|i| !i.is_empty()));
    assert!(info.capabilities.supports_skills());

    let page = c.list_tools(None).await.expect("tools/list");
    assert_eq!(page.tools.len(), 11);
    let r = c
        .call_tool(
            CallToolRequestParams::new("sudact_search").with_arguments(
                json!({"query": "x", "max_per_section": 1})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            ),
        )
        .await
        .expect("tools/call");
    assert_eq!(r.is_error, Some(true));
    c.cancel().await.expect("cancel");
    ct.cancel();
}

#[tokio::test]
async fn stateless_2026_07_28_over_bearer_and_secret_path() {
    let ct = CancellationToken::new();
    let base = spawn(&ct).await;
    for (url, token) in [
        (format!("{base}/mcp"), Some(TOKEN)),
        (format!("{base}/c/{}/mcp", secret()), None),
    ] {
        let c = Client::default()
            .serve_with_lifecycle(
                transport(url, token),
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            )
            .await
            .expect("server/discover");
        assert_eq!(
            c.peer_info().unwrap().protocol_version,
            ProtocolVersion::V_2026_07_28
        );
        let page = c.list_tools(None).await.expect("tools/list");
        assert_eq!(page.tools.len(), 11);
        assert_eq!(page.ttl_ms, Some(LIST_TTL_MS));
        assert_eq!(page.cache_scope, Some(CacheScope::Public));
        let r = c
            .call_tool(CallToolRequestParams::new("sudact_status"))
            .await
            .expect("tools/call");
        assert_eq!(r.is_error, Some(false));
        assert!(r.structured_content.is_some());
        let skills = c.list_skills(None).await.expect("skills/list");
        assert_eq!(skills.skills.len(), 1);
        c.cancel().await.expect("cancel");
    }
    ct.cancel();
}

#[tokio::test]
async fn without_token_the_client_is_rejected() {
    let ct = CancellationToken::new();
    let base = spawn(&ct).await;
    let r = tokio::time::timeout(
        Duration::from_secs(20),
        Client { legacy: true }.serve(transport(format!("{base}/mcp"), None)),
    )
    .await
    .expect("ответ без зависания");
    assert!(r.is_err(), "без токена вход закрыт");
    let r = tokio::time::timeout(
        Duration::from_secs(20),
        Client { legacy: true }.serve(transport(format!("{base}/mcp"), Some("wrong"))),
    )
    .await
    .expect("ответ без зависания");
    assert!(r.is_err(), "с чужим токеном вход закрыт");
    ct.cancel();
}

/// Ответ в формате SSE: JSON-сообщение из строк `data:` с полем `id`.
fn sse_response(body: &[u8]) -> Value {
    let text = String::from_utf8_lossy(body);
    text.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
        .find(|v| v.get("id").is_some())
        .unwrap_or_else(|| panic!("в ответе нет сообщения JSON-RPC: {text}"))
}

/// Один POST `tools/list` ревизии 2026-07-28 без `initialize`, `server/discover`
/// и сессии: версия и сведения о клиенте — в `_meta` самого запроса.
#[tokio::test]
async fn single_stateless_tools_list_post() {
    let ct = CancellationToken::new();
    let body = json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/list",
        "params": {
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": {"name": "raw", "version": "1"},
                "io.modelcontextprotocol/clientCapabilities": {}
            }
        }
    });
    let request = |auth: Option<&str>| {
        let mut b = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header(header::HOST, "mcp.example.org")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", "tools/list");
        if let Some(a) = auth {
            b = b.header(header::AUTHORIZATION, a);
        }
        b.body(Body::from(body.to_string())).expect("запрос")
    };

    let r = app(&ct).oneshot(request(None)).await.expect("ответ");
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    let r = app(&ct)
        .oneshot(request(Some(&format!("Bearer {TOKEN}"))))
        .await
        .expect("ответ");
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.headers().get("mcp-session-id").is_none(), "без сессий");
    let bytes = tokio::time::timeout(
        Duration::from_secs(20),
        axum::body::to_bytes(r.into_body(), 4 << 20),
    )
    .await
    .expect("поток завершён")
    .expect("тело");
    let msg = sse_response(&bytes);
    assert_eq!(msg["id"], 7);
    let result = &msg["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["ttlMs"], LIST_TTL_MS);
    assert_eq!(result["cacheScope"], "public");
    let tools = result["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 11);
    assert_eq!(tools[0]["name"], "sudact_search");
    assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
    assert_eq!(tools[0]["inputSchema"]["type"], "object");
    assert_eq!(tools[0]["outputSchema"]["type"], "object");
    ct.cancel();
}
