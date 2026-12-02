//! MCP поверх HTTP-слоя сервера (`http::router`): авторизация Bearer и секретный
//! путь, обе эпохи протокола на одном адресе, сервис без состояния.
//! Сервер слушает 127.0.0.1 на случайном порту; к внешней сети запросов нет.

mod mcp_common;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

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
use tokio::io::{AsyncReadExt, AsyncWriteExt};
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
    app_with(ct, Fake::new())
}

fn app_with(ct: &CancellationToken, fake: Arc<Fake>) -> axum::Router {
    let mcp = server(fake, McpConfig::default());
    let cfg = HttpConfig {
        listen: "127.0.0.1:0".parse().expect("адрес"),
        public_hosts: vec!["mcp.example.org".into()],
        bearer: BearerCheck::new(parse_token_hashes(&[hash_token(TOKEN)]).expect("хэш")),
        secret_path: Some(secret()),
        insecure_no_auth: false,
        exports: None,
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
    format!("http://{}", spawn_with(ct, Fake::new()).await)
}

/// То же поверх заданной подделки; возвращает адрес сокета.
async fn spawn_with(ct: &CancellationToken, fake: Arc<Fake>) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("порт");
    let addr = listener.local_addr().expect("адрес");
    let app = app_with(ct, fake);
    let stop = ct.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move { stop.cancelled().await })
            .await;
    });
    addr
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
    assert_eq!(page.tools.len(), 12);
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
        assert_eq!(page.tools.len(), 12);
        assert_eq!(page.ttl_ms, Some(LIST_TTL_MS));
        assert_eq!(page.cache_scope, Some(CacheScope::Public));
        let r = c
            .call_tool(CallToolRequestParams::new("sudact_status"))
            .await
            .expect("tools/call");
        assert_eq!(r.is_error, Some(false));
        // По умолчанию без structuredContent: модель получает текст.
        assert!(r.structured_content.is_none());
        assert!(r.content[0].as_text().is_some_and(|t| !t.text.is_empty()));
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
    assert_eq!(tools.len(), 12);
    assert_eq!(tools[0]["name"], "sudact_search");
    assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
    assert_eq!(tools[0]["inputSchema"]["type"], "object");
    // Схемы выхода — только с --structured-output.
    assert!(tools.iter().all(|t| t.get("outputSchema").is_none()));
    ct.cancel();
}

/// `tools/call` ревизии 2026-07-28 без `progressToken`: версия и сведения о
/// клиенте — в `_meta` самого запроса.
fn modern_search_call(id: u32) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": "sudact_search",
            "arguments": {"query": "снижение неустойки"},
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": {"name": "raw", "version": "1"},
                "io.modelcontextprotocol/clientCapabilities": {}
            }
        }
    })
    .to_string()
}

/// Сырой POST на `/mcp` поверх TCP: так видно, когда пришёл первый байт ответа.
async fn send_raw(
    addr: std::net::SocketAddr,
    body: &str,
    mcp_method: &str,
) -> tokio::net::TcpStream {
    let mut req = format!(
        "POST /mcp HTTP/1.1\r\nHost: mcp.example.org\r\nAuthorization: Bearer {TOKEN}\r\n\
         Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
         MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: {mcp_method}\r\n"
    );
    if mcp_method == "tools/call" {
        req.push_str("Mcp-Name: sudact_search\r\n");
    }
    req.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    let mut s = tokio::net::TcpStream::connect(addr)
        .await
        .expect("соединение");
    s.write_all(req.as_bytes()).await.expect("запрос");
    s
}

/// Долгий `tools/call` ревизии 2026-07-28 без `progressToken`: `rmcp` отдаёт
/// заголовки только с первым сообщением обработчика, поэтому сервер сам
/// открывает поток SSE и шлёт служебные сообщения — соединение не молчит до
/// результата и прокси с таймаутом простоя его не оборвёт (architecture.md, 11).
#[tokio::test]
async fn slow_modern_call_without_progress_token_streams_early() {
    let ct = CancellationToken::new();
    let fake = Arc::new(Fake {
        search_delay: Duration::from_secs(4),
        ..Default::default()
    });
    let addr = spawn_with(&ct, fake.clone()).await;
    let started = Instant::now();
    let mut s = send_raw(addr, &modern_search_call(11), "tools/call").await;
    let mut buf = vec![0u8; 1 << 16];
    let n = tokio::time::timeout(Duration::from_secs(20), s.read(&mut buf))
        .await
        .expect("ответ")
        .expect("чтение");
    let first = started.elapsed();
    assert!(
        first < Duration::from_millis(2500),
        "первый байт через {first:?}: соединение молчит до результата"
    );
    let head = String::from_utf8_lossy(&buf[..n]).to_string();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("content-type: text/event-stream"),
        "{head}"
    );
    let mut all = buf[..n].to_vec();
    tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut all))
        .await
        .expect("поток завершён")
        .expect("чтение");
    assert!(started.elapsed() >= Duration::from_secs(4));
    let text = String::from_utf8_lossy(&all).to_string();
    let body = &text[text.find("\r\n\r\n").expect("конец заголовков")..];
    // Служебное сообщение (комментарий SSE) — раньше результата.
    let comment = body.find("\n:").expect("служебное сообщение");
    let data = body.find("data:").expect("результат");
    assert!(comment < data, "{body}");
    let msg = sse_response(body.as_bytes());
    assert_eq!(msg["id"], 11);
    assert_eq!(msg["result"]["isError"], false, "{msg}");
    assert_eq!(fake.search_calls.load(Ordering::SeqCst), 1);
    ct.cancel();
}

/// Клиент SDK принимает ранний поток: служебные сообщения перед результатом
/// ему не мешают (обе эпохи, вызов дольше порога раннего потока).
#[tokio::test]
async fn sdk_client_reads_early_stream() {
    let ct = CancellationToken::new();
    let fake = Arc::new(Fake {
        search_delay: Duration::from_millis(2500),
        ..Default::default()
    });
    let addr = spawn_with(&ct, fake).await;
    let modern = Client::default()
        .serve_with_lifecycle(
            transport(format!("http://{addr}/mcp"), Some(TOKEN)),
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .expect("server/discover");
    let legacy = Client { legacy: true }
        .serve(transport(format!("http://{addr}/mcp"), Some(TOKEN)))
        .await
        .expect("initialize");
    for c in [modern, legacy] {
        let started = Instant::now();
        let r = c
            .call_tool(
                CallToolRequestParams::new("sudact_search").with_arguments(
                    json!({"query": "снижение неустойки"})
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                ),
            )
            .await
            .expect("tools/call");
        assert!(started.elapsed() >= Duration::from_secs(2));
        assert_eq!(r.is_error, Some(false));
        assert!(r.structured_content.is_none());
        assert!(
            r.content[0]
                .as_text()
                .is_some_and(|t| t.text.contains("## Суды общей юрисдикции"))
        );
        c.cancel().await.expect("cancel");
    }
    ct.cancel();
}

/// Ранний поток не отменяет отмену: клиент оборвал соединение — сценарий
/// получает отмену, как и без раннего потока.
#[tokio::test]
async fn slow_modern_call_is_cancelled_when_client_disconnects() {
    let ct = CancellationToken::new();
    let fake = Arc::new(Fake {
        search_delay: Duration::from_secs(30),
        ..Default::default()
    });
    let addr = spawn_with(&ct, fake.clone()).await;
    let mut s = send_raw(addr, &modern_search_call(12), "tools/call").await;
    let mut buf = vec![0u8; 1 << 16];
    let n = tokio::time::timeout(Duration::from_secs(10), s.read(&mut buf))
        .await
        .expect("ответ")
        .expect("чтение");
    assert!(String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 200"));
    drop(s);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fake.search_cancelled.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "сценарий не получил отмену");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    ct.cancel();
}

/// Быстрые ответы ранний поток не трогает: ошибка протокола сохраняет свой код.
#[tokio::test]
async fn fast_protocol_errors_keep_their_status() {
    let ct = CancellationToken::new();
    let addr = spawn_with(&ct, Fake::new()).await;
    // Заголовок Mcp-Method расходится с методом в теле — 400 сразу.
    let mut s = send_raw(addr, &modern_search_call(13), "tools/list").await;
    let mut all = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut all))
        .await
        .expect("ответ")
        .expect("чтение");
    let text = String::from_utf8_lossy(&all);
    assert!(text.starts_with("HTTP/1.1 400"), "{text}");
    ct.cancel();
}
