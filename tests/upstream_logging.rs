//! Журнал слоя доступа: одна запись на HTTP-запрос, без параметров запроса,
//! адресов и хэшей (architecture.md, 12.3, 13).
//!
//! Отдельный тестовый файл с единственным тестом: `tracing` кэширует интерес
//! точки журнала глобально, и при одном подписчике в процессе этот кэш
//! вычисляется в потоке, первым дошедшем до точки. Соседние тесты в других
//! потоках сделали бы проверку журнала недетерминированной.

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::header::LOCATION;
use axum::http::{StatusCode, Uri};
use axum::response::IntoResponse;
use serde_json::Value;
use sudact_mcp::domain::{
    AjaxOutcome, DocId, DocRef, Priority, SearchPage, SearchPath, SearchRequest, Section,
    SiteQuery, UpstreamError,
};
use sudact_mcp::upstream::{
    CancellationToken, Interpreters, PageTarget, SudactClient, UpstreamConfig,
};

fn fixture(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/sudact/2026-12-01/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(path).unwrap()
}

/// Подделка разбора: «new» — ждать, иначе пустая выдача.
fn fake_ajax(section: Section, page: u32, body: &str) -> AjaxOutcome {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return AjaxOutcome::NotJson;
    };
    if v["status"] == "new" {
        return AjaxOutcome::Pending;
    }
    AjaxOutcome::Page(SearchPage {
        section,
        page,
        total: None,
        cards: Vec::new(),
        has_next: false,
        path: SearchPath::Ajax,
        relaxed_fallback: false,
    })
}

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogBuf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn log_has_one_event_per_request_and_no_query() {
    let buf = LogBuf::default();
    let writer = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    // Подставной sudact: doc_ajax сначала «new», затем выдача; остальное — 404.
    let polls = Arc::new(AtomicUsize::new(0));
    let app = Router::new().fallback(move |uri: Uri| {
        let polls = polls.clone();
        async move {
            if uri.path() == "/regular/doc_ajax/" {
                let name = if polls.fetch_add(1, Ordering::SeqCst) == 0 {
                    "doc_ajax_regular_status_new.json"
                } else {
                    "doc_ajax_regular_results_page1.json"
                };
                (StatusCode::OK, fixture(name)).into_response()
            } else if uri.path() == "/regular/doc/Moved001/" {
                (StatusCode::FOUND, [(LOCATION, "/regular/doc/Target01/")]).into_response()
            } else if uri.path() == "/regular/doc/Target01/" {
                (StatusCode::OK, "<html></html>").into_response()
            } else if uri.path() == "/regular/doc/SlowDoc1/" {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                (StatusCode::OK, "<html></html>").into_response()
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = SudactClient::new(
        UpstreamConfig {
            base_url: format!("http://127.0.0.1:{port}"),
            rate_per_sec: 1000.0,
            burst: 100,
            poll_initial: std::time::Duration::from_millis(5),
            poll_step: std::time::Duration::from_millis(5),
            ..UpstreamConfig::default()
        },
        Interpreters {
            ajax: fake_ajax,
            sync: fake_ajax,
        },
    )
    .unwrap();
    let never = CancellationToken::new();
    let req = SearchRequest::new(
        Section::Regular,
        SiteQuery {
            text: Some("тайнаяфраза неустойка".into()),
            case_number: Some("А60-5533/2025".into()),
            ..Default::default()
        },
        1,
    );
    client
        .search_page(&req, Priority::Interactive, &never)
        .await
        .unwrap();
    let missing = PageTarget::Doc(DocRef::new(
        Section::Regular,
        DocId::parse("Missing404").unwrap(),
    ));
    let err = client
        .fetch_html(&missing, Priority::Background, &never)
        .await
        .unwrap_err();
    assert_eq!(err, UpstreamError::NotFound);

    // Отмена, когда запрос уже ушёл на сайт: запись в журнале всё равно есть.
    let slow = PageTarget::Doc(DocRef::new(
        Section::Regular,
        DocId::parse("SlowDoc1").unwrap(),
    ));
    let cancel = CancellationToken::new();
    let (cancelled, ()) = tokio::join!(
        client.fetch_html(&slow, Priority::Interactive, &cancel),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            cancel.cancel();
        }
    );
    assert_eq!(cancelled, Err(UpstreamError::Cancelled));
    assert_eq!(
        client.status().last_class["doc"],
        "http_404",
        "отмена не меняет последний класс ответа"
    );

    // Допустимое перенаправление: по записи на переход, без предупреждения.
    let moved = PageTarget::Doc(DocRef::new(
        Section::Regular,
        DocId::parse("Moved001").unwrap(),
    ));
    client
        .fetch_html(&moved, Priority::Interactive, &never)
        .await
        .unwrap();

    let log = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    let events: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("запрос к sudact"))
        .collect();
    assert_eq!(events.len(), 6, "одна запись на запрос: {log}");

    let has = |line: &str, field: &str, value: &str| {
        line.contains(&format!("{field}=\"{value}\"")) || line.contains(&format!("{field}={value}"))
    };
    assert!(has(events[0], "kind", "doc_ajax"));
    assert!(has(events[0], "outcome", "pending"));
    assert!(has(events[0], "lane", "interactive"));
    assert!(has(events[1], "outcome", "empty"));
    assert!(has(events[2], "kind", "doc"));
    assert!(has(events[2], "outcome", "http_404"));
    assert!(has(events[2], "lane", "background"));
    assert!(has(events[3], "outcome", "cancelled"));
    assert!(events[2].contains("WARN"), "404 — предупреждение: {log}");
    assert!(has(events[4], "outcome", "http_302"));
    assert!(has(events[4], "http_status", "302"));
    assert!(
        events[4].contains("INFO"),
        "переход — не предупреждение: {log}"
    );
    assert!(has(events[5], "outcome", "http_200"));
    assert!(events[5].contains("INFO"));
    for line in &events {
        assert!(has(line, "section", "regular"));
        assert!(has(line, "attempt", "1"));
        assert!(line.contains("elapsed_ms="));
    }
    for secret in [
        "тайнаяфраза",
        "%D1%82%D0%B0%D0%B9",
        "А60",
        "%D0%9060",
        "regular-txt",
        "case_doc",
        "_=",
        "?",
        "http://",
        "127.0.0.1",
        "Missing404",
        "SlowDoc1",
        "Moved001",
        "Target01",
        req.cache_key().as_str(),
        req.search_key().as_str(),
    ] {
        assert!(!log.contains(secret), "в журнале «{secret}»: {log}");
    }
}
