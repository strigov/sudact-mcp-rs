//! Ранний поток SSE для долгих запросов ревизии `2026-07-28` (architecture.md, 11).
//!
//! `rmcp` 3.12 на пути без состояния ревизии `2026-07-28`
//! (`serve_negotiated_request_directly`) ждёт первого сообщения обработчика и
//! только потом отдаёт заголовки ответа: код ответа зависит от этого сообщения.
//! Служебные сообщения раз в 15 с (`sse_keep_alive`) начинаются тоже только
//! после него. Если клиент не прислал `progressToken`, долгий `tools/call`
//! молчит до результата — до 60 с срока диалога и дольше, и прокси с таймаутом
//! простоя (например, `proxy_read_timeout 60s` у nginx на ретрансляторе) рвёт
//! соединение раньше, чем придёт результат или ошибка `upstream_timeout`.
//! Настройки, которая открыла бы поток раньше, в `rmcp` 3.12 нет.
//!
//! Поэтому здесь: если за [`EARLY_STREAM_AFTER`] ответ `rmcp` не готов, сервер
//! отвечает сам — `200`, `text/event-stream`, сразу комментарий SSE и затем
//! такой же каждые [`SSE_KEEP_ALIVE`], — а когда ответ `rmcp` готов, пересылает
//! его тело: поток SSE — как есть (дальше служебные сообщения шлёт уже `rmcp`),
//! JSON — одним событием `data:`. Комментарии SSE клиенты пропускают.
//!
//! Быстрые ответы, в том числе ошибки протокола со своим кодом (400, 404),
//! не меняются. Запросы прежних ревизий (`MCP-Protocol-Version` старше
//! `2026-07-28`) не затрагиваются: на их пути `rmcp` отдаёт заголовки сразу.
//! Обрыв соединения клиентом по-прежнему отменяет вызов: вместе с телом ответа
//! уничтожается и ожидание ответа `rmcp`, а он отменяет обработчик.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use futures::{Stream, StreamExt};

/// Сколько ждать готового ответа `rmcp`, прежде чем открыть поток самим.
pub const EARLY_STREAM_AFTER: Duration = Duration::from_secs(1);

/// Период служебных сообщений потока (architecture.md, 11).
pub const SSE_KEEP_ALIVE: Duration = Duration::from_secs(15);

/// Первая ревизия, на пути которой `rmcp` ждёт первого сообщения обработчика.
const STATELESS_REVISION: &str = "2026-07-28";

/// Служебное сообщение: пустой комментарий SSE, как у `rmcp`.
const SSE_COMMENT: &[u8] = b":\n\n";

/// Предел тела ответа JSON, которое пересылается одним событием.
const MAX_JSON_BODY: usize = 16 << 20;

type InnerResponse = Pin<Box<dyn Future<Output = Response> + Send>>;

/// Промежуточный слой для маршрутов MCP.
pub async fn early_stream(req: Request, next: Next) -> Response {
    if !may_be_slow_to_answer(&req) {
        return next.run(req).await;
    }
    let mut inner: InnerResponse = Box::pin(next.run(req));
    match tokio::time::timeout(EARLY_STREAM_AFTER, &mut inner).await {
        Ok(resp) => resp,
        Err(_) => early_response(inner, SSE_KEEP_ALIVE),
    }
}

/// POST, для которого `rmcp` может держать заголовки до первого сообщения
/// обработчика: без версии в заголовке (версия может быть в `_meta`) или с
/// ревизией `2026-07-28` и новее.
fn may_be_slow_to_answer(req: &Request) -> bool {
    if req.method() != Method::POST {
        return false;
    }
    match req
        .headers()
        .get("mcp-protocol-version")
        .map(HeaderValue::to_str)
    {
        None => true,
        Some(Ok(v)) => v.trim() >= STATELESS_REVISION,
        Some(Err(_)) => false,
    }
}

/// Ответ, открытый до готовности ответа `rmcp`.
fn early_response(inner: InnerResponse, keep_alive: Duration) -> Response {
    let mut r = Response::new(Body::from_stream(early_body(inner, keep_alive)));
    *r.status_mut() = StatusCode::OK;
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    r
}

enum Phase {
    /// Поток открыт, служебное сообщение ещё не отправлено.
    Open(InnerResponse),
    /// Ждём ответ `rmcp`, раз в `keep_alive` — служебное сообщение.
    Waiting(InnerResponse, tokio::time::Interval),
    /// Пересылаем тело потока SSE `rmcp`.
    Forward(axum::body::BodyDataStream),
    /// Последний кусок и конец.
    Last(Bytes),
    Done,
}

fn early_body(
    inner: InnerResponse,
    keep_alive: Duration,
) -> impl Stream<Item = Result<Bytes, axum::Error>> + Send {
    futures::stream::unfold(Phase::Open(inner), move |phase| async move {
        let mut phase = phase;
        loop {
            phase = match phase {
                Phase::Open(inner) => {
                    let first = tokio::time::Instant::now() + keep_alive;
                    let ticks = tokio::time::interval_at(first, keep_alive);
                    return Some((
                        Ok(Bytes::from_static(SSE_COMMENT)),
                        Phase::Waiting(inner, ticks),
                    ));
                }
                Phase::Waiting(mut inner, mut ticks) => {
                    tokio::select! {
                        resp = &mut inner => into_phase(resp).await,
                        _ = ticks.tick() => {
                            return Some((
                                Ok(Bytes::from_static(SSE_COMMENT)),
                                Phase::Waiting(inner, ticks),
                            ));
                        }
                    }
                }
                Phase::Forward(mut body) => {
                    return body.next().await.map(|chunk| (chunk, Phase::Forward(body)));
                }
                Phase::Last(bytes) => return Some((Ok(bytes), Phase::Done)),
                Phase::Done => return None,
            };
        }
    })
}

/// Что делать с готовым ответом `rmcp`, когда заголовки уже отправлены.
async fn into_phase(resp: Response) -> Phase {
    let status = resp.status();
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if content_type.starts_with("text/event-stream") {
        return Phase::Forward(resp.into_body().into_data_stream());
    }
    if content_type.starts_with("application/json") {
        return match axum::body::to_bytes(resp.into_body(), MAX_JSON_BODY).await {
            Ok(body) => Phase::Last(sse_data_event(&body)),
            Err(e) => {
                tracing::warn!(status = status.as_u16(), error = %e, "ответ MCP не переслан в поток");
                Phase::Done
            }
        };
    }
    // Например, 500 при остановке сервера: сообщения JSON-RPC нет, поток
    // просто закрывается — клиент видит обрыв, а не пустой результат.
    tracing::warn!(
        status = status.as_u16(),
        "ответ MCP без сообщения JSON-RPC после открытия потока"
    );
    Phase::Done
}

/// Событие SSE с телом JSON: каждая строка — отдельное поле `data:`.
fn sse_data_event(json: &[u8]) -> Bytes {
    let text = String::from_utf8_lossy(json);
    let mut out = String::with_capacity(text.len() + 16);
    for line in text.trim_end().split('\n') {
        out.push_str("data: ");
        out.push_str(line.trim_end_matches('\r'));
        out.push('\n');
    }
    out.push('\n');
    Bytes::from(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_becomes_one_event() {
        assert_eq!(
            &sse_data_event(br#"{"jsonrpc":"2.0","id":1}"#)[..],
            b"data: {\"jsonrpc\":\"2.0\",\"id\":1}\n\n"
        );
        assert_eq!(&sse_data_event(b"{\r\n}\n")[..], b"data: {\ndata: }\n\n");
    }

    #[test]
    fn only_post_of_stateless_revision() {
        let req = |method: Method, version: Option<&str>| {
            let mut b = Request::builder().method(method).uri("/mcp");
            if let Some(v) = version {
                b = b.header("MCP-Protocol-Version", v);
            }
            b.body(Body::empty()).unwrap()
        };
        assert!(may_be_slow_to_answer(&req(Method::POST, None)));
        assert!(may_be_slow_to_answer(&req(
            Method::POST,
            Some("2026-07-28")
        )));
        assert!(!may_be_slow_to_answer(&req(
            Method::POST,
            Some("2025-11-25")
        )));
        assert!(!may_be_slow_to_answer(&req(Method::GET, None)));
    }

    /// Поток открывается служебным сообщением, повторяет его, пока ответа нет,
    /// и затем пересылает ответ.
    #[tokio::test]
    async fn keeps_alive_then_forwards() {
        let inner: InnerResponse = Box::pin(async {
            tokio::time::sleep(Duration::from_millis(450)).await;
            let mut r = Response::new(Body::from(r#"{"id":1}"#));
            r.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            r
        });
        let chunks: Vec<Bytes> = early_body(inner, Duration::from_millis(100))
            .map(|c| c.unwrap())
            .collect()
            .await;
        let text: Vec<String> = chunks
            .iter()
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect();
        let (data, comments) = text.split_last().unwrap();
        assert_eq!(data, "data: {\"id\":1}\n\n");
        // Сразу при открытии и затем раз в период, пока ответа нет.
        assert!(comments.len() >= 3, "{text:?}");
        assert!(comments.iter().all(|c| c == ":\n\n"), "{text:?}");
    }

    /// Поток SSE `rmcp` пересылается как есть.
    #[tokio::test]
    async fn forwards_event_stream_as_is() {
        let inner: InnerResponse = Box::pin(async {
            let mut r = Response::new(Body::from("data: {\"id\":2}\n\n"));
            r.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/event-stream"),
            );
            r
        });
        let chunks: Vec<Bytes> = early_body(inner, Duration::from_secs(15))
            .map(|c| c.unwrap())
            .collect()
            .await;
        assert_eq!(chunks.concat(), b":\n\ndata: {\"id\":2}\n\n");
    }
}
