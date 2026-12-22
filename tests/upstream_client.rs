//! Слой доступа к sudact против подставного HTTP-сервера на 127.0.0.1.
//!
//! Подставной сервер (axum) отвечает по сценарию теста и записывает каждый
//! запрос: путь, строку параметров, заголовки, время. Разбор ответа поиска —
//! маленькая подделка в самом тесте: слой доступа не зависит от `parse`.
//! Ответы `doc_ajax` — эталонные страницы `tests/fixtures/sudact/2026-12-01/`.

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use sudact_mcp::domain::{
    AjaxOutcome, Card, DocId, DocRef, EntityId, EntityKind, EntityRef, PARSER_VERSION, Priority,
    ResponseClass, SearchPage, SearchPath, SearchRequest, Section, SiteQuery, TotalFound,
    UpstreamError,
};
use sudact_mcp::upstream::{
    AutocompleteKind, BreakerReason, BreakerState, CancellationToken, Interpreters, PageTarget,
    SudactClient, UpstreamConfig, UpstreamStatus,
};

// ---------------------------------------------------------------------------
// Подставной сервер
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Hit {
    path: String,
    query: String,
    headers: HeaderMap,
    at: Instant,
}

#[derive(Debug, Clone)]
struct Reply {
    status: u16,
    body: String,
    content_type: &'static str,
    delay: Duration,
    location: Option<String>,
}

impl Reply {
    fn json(body: impl Into<String>) -> Self {
        Reply {
            status: 200,
            body: body.into(),
            content_type: "application/json",
            delay: Duration::ZERO,
            location: None,
        }
    }
    fn html(body: impl Into<String>) -> Self {
        Reply {
            content_type: "text/html; charset=utf-8",
            ..Reply::json(body)
        }
    }
    fn status(code: u16) -> Self {
        Reply {
            status: code,
            ..Reply::html("<html><body>ошибка</body></html>")
        }
    }
    fn redirect(location: impl Into<String>) -> Self {
        Reply {
            location: Some(location.into()),
            ..Reply::status(302)
        }
    }
    fn delayed(self, delay: Duration) -> Self {
        Reply { delay, ..self }
    }
}

type Script = dyn Fn(&Hit, usize) -> Reply + Send + Sync;

struct MockState {
    script: Box<Script>,
    hits: Mutex<Vec<Hit>>,
    live: AtomicUsize,
    peak: AtomicUsize,
}

/// Уменьшает счётчик одновременных запросов, даже если клиент оборвал соединение.
struct LiveGuard<'a>(&'a AtomicUsize);

impl Drop for LiveGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Clone)]
struct Mock {
    port: u16,
    state: Arc<MockState>,
}

impl Mock {
    /// Сценарий получает запрос и номер обращения к этому же пути (с 0).
    async fn start(script: impl Fn(&Hit, usize) -> Reply + Send + Sync + 'static) -> Mock {
        let state = Arc::new(MockState {
            script: Box::new(script),
            hits: Mutex::new(Vec::new()),
            live: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        });
        let st = state.clone();
        let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
            let st = st.clone();
            async move { handle(&st, uri, headers).await }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Mock { port, state }
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn hits(&self) -> Vec<Hit> {
        self.state.hits.lock().unwrap().clone()
    }

    fn count(&self) -> usize {
        self.state.hits.lock().unwrap().len()
    }

    fn count_path(&self, path: &str) -> usize {
        self.hits().iter().filter(|h| h.path == path).count()
    }

    fn peak(&self) -> usize {
        self.state.peak.load(Ordering::SeqCst)
    }
}

async fn handle(st: &MockState, uri: Uri, headers: HeaderMap) -> Response {
    let hit = Hit {
        path: uri.path().to_string(),
        query: uri.query().unwrap_or_default().to_string(),
        headers,
        at: Instant::now(),
    };
    let n = {
        let mut hits = st.hits.lock().unwrap();
        let n = hits.iter().filter(|h| h.path == hit.path).count();
        hits.push(hit.clone());
        n
    };
    let reply = (st.script)(&hit, n);
    let live = st.live.fetch_add(1, Ordering::SeqCst) + 1;
    st.peak.fetch_max(live, Ordering::SeqCst);
    let _live = LiveGuard(&st.live);
    tokio::time::sleep(reply.delay).await;

    let mut resp = (StatusCode::from_u16(reply.status).unwrap(), reply.body).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(reply.content_type),
    );
    if let Some(loc) = reply.location {
        resp.headers_mut()
            // `from_bytes`: сценарий может отдать адрес в UTF-8 без экранирования.
            .insert(
                header::LOCATION,
                HeaderValue::from_bytes(loc.as_bytes()).unwrap(),
            );
    }
    resp
}

// ---------------------------------------------------------------------------
// Подделка разбора и вспомогательные функции
// ---------------------------------------------------------------------------

fn fixture(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/sudact/2026-12-01/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(path).unwrap()
}

fn card(section: Section, id: &DocId) -> Card {
    Card {
        doc_id: id.clone(),
        section,
        sudact_title: format!("Акт {id}"),
        court: None,
        court_canonical: None,
        category: None,
        dispute: None,
        case_number: None,
        url: format!("https://sudact.ru/{section}/doc/{id}/"),
        snippet: String::new(),
        law_part: None,
        title_date: None,
    }
}

fn page_of(section: Section, page: u32, ids: &[DocId]) -> SearchPage {
    SearchPage {
        section,
        page,
        total: Some(TotalFound::exact(ids.len() as u64)),
        cards: ids.iter().map(|id| card(section, id)).collect(),
        has_next: false,
        // Путь проставляет клиент; здесь намеренно «чужое» значение.
        path: SearchPath::CourtPage,
        relaxed_fallback: false,
    }
}

/// Идентификаторы актов из ссылок `href="/раздел/doc/ID/…"`.
fn doc_ids(section: Section, html: &str) -> Vec<DocId> {
    let pat = format!("href=\"/{}/doc/", section.as_str());
    let mut ids: Vec<DocId> = Vec::new();
    for (i, _) in html.match_indices(&pat) {
        let id: String = html[i + pat.len()..]
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect();
        if let Some(id) = DocId::parse(&id)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

/// Подделка разбора `doc_ajax`: JSON с `status: new` — ждать; `ul.errorlist`
/// в `content` — отказ сайта; `finished` — выдача по ссылкам из `content`; `results2` в `content` — лента раздела; не JSON — капча.
fn fake_ajax(section: Section, page: u32, body: &str) -> AjaxOutcome {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return AjaxOutcome::NotJson;
    };
    if v["status"] == "new" {
        return AjaxOutcome::Pending;
    }
    if v["content"]
        .as_str()
        .is_some_and(|c| c.contains("errorlist"))
    {
        return AjaxOutcome::Rejected("Вы выбрали несуществующий суд".into());
    }
    if v["search_status"] != "finished" {
        return AjaxOutcome::Mismatch("нет search_status: regular-txt=секрет".into());
    }
    let Some(content) = v["content"].as_str() else {
        return AjaxOutcome::Mismatch("нет content".into());
    };
    if content.contains("results2") {
        return AjaxOutcome::Landing;
    }
    AjaxOutcome::Page(page_of(section, page, &doc_ids(section, content)))
}

/// Подделка разбора запасного пути: выдача только при маркере `SYNC-RESULTS`.
fn fake_sync(section: Section, page: u32, body: &str) -> AjaxOutcome {
    if body.contains("SYNC-RESULTS") {
        AjaxOutcome::Page(page_of(
            section,
            page,
            &[DocId::parse("SyncDoc001").unwrap()],
        ))
    } else {
        AjaxOutcome::Landing
    }
}

fn interpreters() -> Interpreters {
    Interpreters {
        ajax: fake_ajax,
        sync: fake_sync,
    }
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Быстрые настройки: частота не мешает, паузы — миллисекунды.
fn config(mock: &Mock) -> UpstreamConfig {
    UpstreamConfig {
        base_url: mock.base(),
        rate_per_sec: 1000.0,
        burst: 100,
        max_connections: 2,
        page_pause: Duration::ZERO,
        retries: 2,
        retry_delays: vec![ms(5), ms(10)],
        request_timeout: ms(3000),
        connect_timeout: ms(1000),
        poll_initial: ms(10),
        poll_step: ms(10),
        poll_max_wait: ms(1000),
        daily_cap: 1000,
        breaker_failures: 5,
        breaker_open: ms(200),
        block_initial: Duration::from_secs(60),
        block_max: Duration::from_secs(600),
        sync_fallback: false,
        ..UpstreamConfig::default()
    }
}

fn client(cfg: UpstreamConfig) -> SudactClient {
    SudactClient::new(cfg, interpreters()).unwrap()
}

fn search(text: &str, page: u32) -> SearchRequest {
    SearchRequest::new(
        Section::Regular,
        SiteQuery {
            text: Some(text.to_string()),
            ..Default::default()
        },
        page,
    )
}

fn doc(id: &str) -> PageTarget {
    PageTarget::Doc(DocRef::new(Section::Regular, DocId::parse(id).unwrap()))
}

fn doc_path(id: &str) -> String {
    format!("/regular/doc/{id}/")
}

const AJAX: &str = "/regular/doc_ajax/";

/// Сценарий `doc_ajax`: первый ответ — «поиск принят», дальше — выдача.
fn new_then_results(_: &Hit, n: usize) -> Reply {
    if n == 0 {
        Reply::json(fixture("doc_ajax_regular_status_new.json"))
    } else {
        Reply::json(fixture("doc_ajax_regular_results_page1.json"))
    }
}

async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !cond() {
        assert!(Instant::now() < deadline, "не дождались: {what}");
        tokio::time::sleep(ms(2)).await;
    }
}

fn spawn<T: Send + 'static>(
    fut: impl Future<Output = T> + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    tokio::spawn(fut)
}

fn never() -> CancellationToken {
    CancellationToken::new()
}

// ---------------------------------------------------------------------------
// Поиск через doc_ajax
// ---------------------------------------------------------------------------

#[tokio::test]
async fn search_polls_doc_ajax_until_finished() {
    let mock = Mock::start(new_then_results).await;
    let c = client(config(&mock));
    let page = c
        .search_page(
            &search("снижение неустойки", 1),
            Priority::Interactive,
            &never(),
        )
        .await
        .unwrap();
    assert_eq!(page.cards.len(), 10);
    assert_eq!(page.class(), ResponseClass::Ok);
    assert_eq!(page.path, SearchPath::Ajax, "путь проставляет клиент");

    let hits = mock.hits();
    assert_eq!(hits.len(), 2, "один опрос «new» и один готовой выдачи");
    assert!(hits.iter().all(|h| h.path == AJAX));
    let stamps: Vec<&str> = hits
        .iter()
        .map(|h| h.query.rsplit_once("&_=").unwrap().1)
        .collect();
    assert_ne!(stamps[0], stamps[1], "у каждого опроса свой `_`");
    assert!(
        stamps
            .iter()
            .all(|s| s.parse::<u64>().unwrap() > 1_700_000_000_000)
    );
    assert!(
        hits[1].at.duration_since(hits[0].at) >= ms(10),
        "пауза опроса"
    );

    let s = c.status();
    assert_eq!(s.last_class["doc_ajax"], "ok");
    assert_eq!(s.requests.today, 2);
    assert_eq!(s.requests.total_since_start, 2);
    assert_eq!(s.search_path, SearchPath::Ajax);
    assert_eq!(s.breaker.state, BreakerState::Closed);
}

#[tokio::test]
async fn doc_ajax_has_form_encoded_cyrillic_and_browser_headers() {
    let mock = Mock::start(new_then_results).await;
    let c = client(config(&mock));
    let req = SearchRequest::new(
        Section::Regular,
        SiteQuery {
            text: Some("снижение неустойки".into()),
            case_number: Some("А60-5533/2025".into()),
            area: Some("1011".into()),
            ..Default::default()
        },
        2,
    );
    c.search_page(&req, Priority::Interactive, &never())
        .await
        .unwrap();
    let pairs = "regular-txt=%D1%81%D0%BD%D0%B8%D0%B6%D0%B5%D0%BD%D0%B8%D0%B5+%D0%BD%D0%B5%D1%83%D1%81%D1%82%D0%BE%D0%B9%D0%BA%D0%B8\
                 &regular-case_doc=%D0%9060-5533%2F2025&regular-area=1011&page=2";
    for hit in mock.hits() {
        let (query, stamp) = hit.query.rsplit_once("&_=").unwrap();
        assert_eq!(query, pairs);
        assert!(stamp.chars().all(|c| c.is_ascii_digit()));
        assert_eq!(hit.headers["x-requested-with"], "XMLHttpRequest");
        assert_eq!(
            hit.headers[header::ACCEPT],
            "application/json, text/javascript, */*"
        );
        assert_eq!(
            hit.headers[header::REFERER],
            format!("{}/regular/doc/?{pairs}", mock.base()).as_str()
        );
        let ua = hit.headers[header::USER_AGENT].to_str().unwrap();
        assert!(ua.starts_with("sudact-mcp-rs/"), "{ua}");
        assert!(ua.contains("github.com/strigov/sudact-mcp-rs"));
    }
}

#[tokio::test]
async fn empty_result_is_a_result() {
    let mock = Mock::start(|_, _| Reply::json(fixture("doc_ajax_regular_empty.json"))).await;
    let c = client(config(&mock));
    let page = c
        .search_page(&search("регресс ОСАГО", 1), Priority::Interactive, &never())
        .await
        .unwrap();
    assert!(page.cards.is_empty());
    assert_eq!(page.class(), ResponseClass::Empty);
    let s = c.status();
    assert_eq!(s.last_class["doc_ajax"], "empty");
    assert_eq!(s.breaker.consecutive_failures, 0);
}

#[tokio::test]
async fn never_finishing_search_times_out() {
    let mock = Mock::start(|_, _| Reply::json(fixture("doc_ajax_regular_status_new.json"))).await;
    let c = client(UpstreamConfig {
        poll_initial: ms(20),
        poll_max_wait: ms(150),
        ..config(&mock)
    });
    let started = Instant::now();
    let err = c
        .search_page(&search("x", 1), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, UpstreamError::Timeout(m) if m.contains("не завершился за 150 мс")),
        "{err:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(mock.count() >= 3, "опросов: {}", mock.count());
    let s = c.status();
    assert_eq!(s.last_class["doc_ajax"], "incomplete");
    assert_eq!(
        s.breaker.consecutive_failures, 1,
        "incomplete — сбой выключателя"
    );
}

#[tokio::test]
async fn landing_and_mismatch_are_failures() {
    let mock = Mock::start(|hit, _| {
        if hit.query.contains("landing") {
            Reply::json(r#"{"search_status":"finished","content":"<ul class=\"results2\"></ul>"}"#)
        } else {
            Reply::json(r#"{"status":"???"}"#)
        }
    })
    .await;
    let c = client(config(&mock));
    let err = c
        .search_page(&search("landing", 1), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert_eq!(
        err,
        UpstreamError::Unavailable {
            reason: "вместо выдачи пришла лента раздела".into(),
            retry_after: None
        }
    );
    // Запасной путь по умолчанию выключен.
    assert_eq!(mock.count_path("/regular/"), 0);

    let err = c
        .search_page(&search("mismatch", 1), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, UpstreamError::Mismatch { parser_version, .. } if *parser_version == PARSER_VERSION),
        "{err:?}"
    );
    let s = c.status();
    assert_eq!(s.breaker.consecutive_failures, 2);
    assert_eq!(s.last_class["doc_ajax"], "mismatch");
    let last = s.last_error.unwrap();
    assert!(last.contains("версия разбора"));
    assert!(
        !last.contains("секрет"),
        "подробности разбора не сохраняются"
    );
}

/// Отказ сайта по вводу («Вы выбрали несуществующий суд», HTTP 200) — не сбой
/// источника: выключатель его не считает, запасной путь не пробуется.
#[tokio::test]
async fn rejected_input_is_not_a_failure() {
    let body = std::fs::read_to_string(format!(
        "{}/tests/fixtures/sudact/2026-12-10/doc_ajax_arbitral_court_rejected.json",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let mock = Mock::start(move |_, _| Reply::json(body.clone())).await;
    let c = client(UpstreamConfig {
        sync_fallback: true,
        ..config(&mock)
    });
    let err = c
        .search_page(&search("неустойка", 1), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, UpstreamError::Rejected(m) if m.contains("несуществующий суд")),
        "{err:?}"
    );
    assert!(
        mock.hits().iter().all(|h| h.path == AJAX),
        "без запасного пути"
    );
    let s = c.status();
    assert_eq!(s.last_class["doc_ajax"], "rejected");
    assert_eq!(s.breaker.consecutive_failures, 0);
    assert_eq!(s.breaker.state, BreakerState::Closed);
}

#[tokio::test]
async fn sync_fallback_is_used_when_enabled() {
    let mock = Mock::start(|hit, _| match hit.path.as_str() {
        AJAX => {
            Reply::json(r#"{"search_status":"finished","content":"<ul class=\"results2\"></ul>"}"#)
        }
        "/regular/" if hit.query.contains("ok") => Reply::html("<html>SYNC-RESULTS</html>"),
        _ => Reply::html(fixture("regular_landing.html")),
    })
    .await;
    let c = client(UpstreamConfig {
        sync_fallback: true,
        ..config(&mock)
    });
    let page = c
        .search_page(&search("ok", 1), Priority::Interactive, &never())
        .await
        .unwrap();
    assert_eq!(page.path, SearchPath::Sync);
    assert_eq!(page.cards.len(), 1);
    let sync_hit = mock
        .hits()
        .into_iter()
        .find(|h| h.path == "/regular/")
        .unwrap();
    assert_eq!(sync_hit.query, "regular-txt=ok", "без параметра `_`");
    let s = c.status();
    assert_eq!(s.search_path, SearchPath::Sync);
    assert_eq!(s.last_class["sync"], "ok");
    assert_eq!(s.breaker.consecutive_failures, 0, "удача сбросила счёт");

    // Запасной путь тоже отдал ленту: возвращается исходная причина.
    let err = c
        .search_page(&search("нет", 1), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(matches!(&err, UpstreamError::Unavailable { reason, .. } if reason.contains("лента")));
    assert_eq!(
        mock.count_path("/regular/"),
        2,
        "одна попытка запасного пути"
    );
}

#[tokio::test]
async fn poll_pause_is_never_shorter_than_initial() {
    // Остаток до срока ожидания меньше первой паузы: вместо почти мгновенного
    // последнего опроса ожидание заканчивается.
    let mock = Mock::start(|_, _| Reply::json(fixture("doc_ajax_regular_status_new.json"))).await;
    let c = client(UpstreamConfig {
        poll_initial: ms(40),
        poll_step: ms(40),
        poll_max_wait: ms(100),
        ..config(&mock)
    });
    let err = c
        .search_page(&search("x", 1), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(matches!(err, UpstreamError::Timeout(_)), "{err:?}");
    let hits = mock.hits();
    assert!(hits.len() >= 2, "опросов: {}", hits.len());
    let gaps: Vec<Duration> = hits
        .windows(2)
        .map(|w| w[1].at.duration_since(w[0].at))
        .collect();
    assert!(
        gaps.iter().all(|g| *g >= ms(40)),
        "пауза опроса короче первой: {gaps:?}"
    );
    assert!(
        hits.last().unwrap().at.duration_since(hits[0].at) <= ms(100),
        "опрос после срока ожидания"
    );
}

#[tokio::test]
async fn not_found_on_search_endpoint_is_a_failure() {
    // Адрес поиска строит сервер: 404 на нём — смена схемы сайта, а не «нет
    // такой страницы». Это сбой выключателя, и он допускает запасной путь.
    let mock = Mock::start(|hit, _| match hit.path.as_str() {
        AJAX => Reply::status(404),
        "/regular/" if hit.query.contains("sync") => Reply::html("<html>SYNC-RESULTS</html>"),
        _ => Reply::status(404),
    })
    .await;

    let c = client(config(&mock));
    let err = c
        .search_page(&search("x", 1), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, UpstreamError::Unavailable { reason, .. } if reason.contains("404")),
        "{err:?}"
    );
    assert_eq!(mock.count_path(AJAX), 1, "404 не повторяется");
    let s = c.status();
    assert_eq!(s.breaker.consecutive_failures, 1);
    assert_eq!(s.last_class["doc_ajax"], "http_404");
    assert_eq!(mock.count_path("/regular/"), 0, "запасной путь выключен");

    let c = client(UpstreamConfig {
        sync_fallback: true,
        ..config(&mock)
    });
    let page = c
        .search_page(&search("sync", 1), Priority::Interactive, &never())
        .await
        .unwrap();
    assert_eq!(page.path, SearchPath::Sync);
    assert_eq!(c.status().breaker.consecutive_failures, 0);

    // Запасной путь тоже ответил 404: возвращается исходная причина, не `NotFound`.
    let err = c
        .search_page(&search("нет", 1), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, UpstreamError::Unavailable { reason, .. } if reason.contains("поиск")),
        "{err:?}"
    );
    assert_eq!(c.status().breaker.consecutive_failures, 2);
}

// ---------------------------------------------------------------------------
// Блокировка, повторы, коды ответа
// ---------------------------------------------------------------------------

#[tokio::test]
async fn html_instead_of_json_blocks_and_fails_fast() {
    let mock = Mock::start(|_, _| {
        Reply::html("<html><form action=\"/defence/check_captcha/\"></form></html>")
    })
    .await;
    let c = client(config(&mock));
    let err = c
        .search_page(&search("x", 1), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert_eq!(
        err,
        UpstreamError::Blocked {
            retry_after: Duration::from_secs(60)
        }
    );
    assert_eq!(mock.count(), 1, "капча не повторяется");
    let s = c.status();
    assert_eq!(s.breaker.state, BreakerState::Open);
    assert_eq!(s.breaker.reason, Some(BreakerReason::Blocked));
    assert_eq!(s.breaker.block_level, 1);
    assert_eq!(s.breaker.block_duration_secs, Some(60));
    assert!(s.breaker.seconds_until_close.unwrap() <= 60);
    assert_eq!(s.last_class["doc_ajax"], "blocked");

    // Пока выключатель разомкнут, вызовы отвечают сразу и не обращаются к сайту.
    let started = Instant::now();
    let again = c
        .search_page(&search("другой", 1), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(
        matches!(again, UpstreamError::Blocked { retry_after } if retry_after <= Duration::from_secs(60))
    );
    let page = c
        .fetch_html(&doc("T13cdsfA411P"), Priority::Background, &never())
        .await
        .unwrap_err();
    assert!(matches!(page, UpstreamError::Blocked { .. }));
    assert!(started.elapsed() < ms(100));
    assert_eq!(mock.count(), 1);
}

#[tokio::test]
async fn forbidden_and_too_many_requests_block_without_retry() {
    for code in [403u16, 429] {
        let mock = Mock::start(move |_, _| Reply::status(code)).await;
        let c = client(config(&mock));
        let err = c
            .fetch_html(&doc("T13cdsfA411P"), Priority::Interactive, &never())
            .await
            .unwrap_err();
        assert_eq!(
            err,
            UpstreamError::Blocked {
                retry_after: Duration::from_secs(60)
            },
            "код {code}"
        );
        assert_eq!(mock.count(), 1, "код {code} не повторяется");
        let s = c.status();
        assert_eq!(s.breaker.reason, Some(BreakerReason::Blocked));
        assert_eq!(s.last_class["doc"], "blocked");
        let err = c
            .autocomplete(
                Section::Regular,
                AutocompleteKind::Article,
                "333 ГК",
                &[],
                Priority::Interactive,
                &never(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, UpstreamError::Blocked { .. }));
        assert_eq!(mock.count(), 1);
    }
}

#[tokio::test]
async fn server_error_then_success_is_retried() {
    let mock = Mock::start(|_, n| {
        if n == 0 {
            Reply::status(500)
        } else {
            Reply::html(fixture("regular_doc_T13cdsfA411P.html"))
        }
    })
    .await;
    let c = client(config(&mock));
    let html = c
        .fetch_html(&doc("T13cdsfA411P"), Priority::Interactive, &never())
        .await
        .unwrap();
    assert_eq!(html, fixture("regular_doc_T13cdsfA411P.html"));
    assert_eq!(mock.count_path(&doc_path("T13cdsfA411P")), 2);
    let s = c.status();
    assert_eq!(s.breaker.consecutive_failures, 0);
    assert_eq!(s.last_class["doc"], "http_200");
    assert_eq!(s.requests.today, 2, "повтор — тоже запрос");
}

#[tokio::test]
async fn persistent_server_error_becomes_unavailable() {
    let mock = Mock::start(|_, _| Reply::status(503)).await;
    let c = client(config(&mock));
    let started = Instant::now();
    let err = c
        .fetch_html(&doc("T13cdsfA411P"), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, UpstreamError::Unavailable { reason, .. } if reason.contains("503")),
        "{err:?}"
    );
    assert_eq!(mock.count(), 3, "retries + 1 попытка");
    let gaps: Vec<Duration> = mock
        .hits()
        .windows(2)
        .map(|w| w[1].at.duration_since(w[0].at))
        .collect();
    assert!(
        gaps[0] >= ms(5) && gaps[1] >= ms(10),
        "паузы повторов: {gaps:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    let s = c.status();
    assert_eq!(
        s.breaker.consecutive_failures, 1,
        "серия повторов — один сбой"
    );
    assert_eq!(s.last_class["doc"], "http_503");
}

#[tokio::test]
async fn not_found_is_not_a_failure() {
    let mock = Mock::start(|_, _| Reply::status(404)).await;
    let c = client(UpstreamConfig {
        breaker_failures: 1,
        ..config(&mock)
    });
    for _ in 0..3 {
        let err = c
            .fetch_html(&doc("Missing404"), Priority::Interactive, &never())
            .await
            .unwrap_err();
        assert_eq!(err, UpstreamError::NotFound);
    }
    assert_eq!(
        mock.count(),
        3,
        "404 не повторяется, выключатель не размыкается"
    );
    let s = c.status();
    assert_eq!(s.breaker.state, BreakerState::Closed);
    assert_eq!(s.breaker.consecutive_failures, 0);
    assert_eq!(s.last_class["doc"], "http_404");
}

#[tokio::test]
async fn gone_is_not_found_and_not_a_failure() {
    // 410 («страница удалена») — как 404: акта нет, сайт здоров.
    let mock = Mock::start(|_, _| Reply::status(410)).await;
    let c = client(UpstreamConfig {
        breaker_failures: 1,
        ..config(&mock)
    });
    for _ in 0..3 {
        let err = c
            .fetch_html(&doc("Removed410"), Priority::Interactive, &never())
            .await
            .unwrap_err();
        assert_eq!(err, UpstreamError::NotFound);
    }
    assert_eq!(mock.count(), 3, "410 не повторяется");
    let s = c.status();
    assert_eq!(s.breaker.state, BreakerState::Closed);
    assert_eq!(s.breaker.consecutive_failures, 0);
    assert_eq!(s.last_class["doc"], "http_410");

    // На адресе поиска 410 — смена схемы сайта, как и 404.
    let err = c
        .search_page(&search("x", 1), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, UpstreamError::Unavailable { reason, .. } if reason.contains("410")),
        "{err:?}"
    );
    assert_eq!(c.status().breaker.state, BreakerState::Open);
}

#[tokio::test]
async fn request_timeout_status_is_retried() {
    let mock = Mock::start(|_, n| {
        if n == 0 {
            Reply::status(408)
        } else {
            Reply::html("<html>ok</html>")
        }
    })
    .await;
    let c = client(config(&mock));
    let html = c
        .fetch_html(&doc("T13cdsfA411P"), Priority::Interactive, &never())
        .await
        .unwrap();
    assert_eq!(html, "<html>ok</html>");
    assert_eq!(mock.count(), 2, "408 повторяется, как 5xx");
    assert_eq!(c.status().breaker.consecutive_failures, 0);
}

#[tokio::test]
async fn other_client_errors_are_unavailable() {
    let mock = Mock::start(|_, _| Reply::status(400)).await;
    let c = client(config(&mock));
    let err = c
        .fetch_html(&doc("T13cdsfA411P"), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(matches!(&err, UpstreamError::Unavailable { reason, .. } if reason.contains("400")));
    assert_eq!(mock.count(), 1);
    assert_eq!(
        c.status().breaker.consecutive_failures,
        1,
        "400 на короткий запрос — сбой выключателя"
    );
}

/// Текст запроса, который после кодирования формы длиннее 2 КиБ.
fn long_text() -> String {
    "неустойка ".repeat(60)
}

#[tokio::test]
async fn request_too_large_is_not_a_breaker_failure() {
    // Слишком длинный запрос говорит о вводе вызывающего, а не о здоровье сайта:
    // выключатель для всех остальных не размыкается.
    let mock = Mock::start(|hit, _| {
        let code = match hit.query.split_once("code") {
            Some((_, rest)) => rest[..3].parse().unwrap(),
            None if hit.query.len() > 2048 => 400,
            None => 200,
        };
        if code == 200 {
            Reply::json(fixture("doc_ajax_regular_results_page1.json"))
        } else {
            Reply::status(code)
        }
    })
    .await;
    let c = client(UpstreamConfig {
        breaker_failures: 1,
        ..config(&mock)
    });
    let pr = Priority::Interactive;
    for code in ["413", "414", "431"] {
        let req = SearchRequest::new(
            Section::Regular,
            SiteQuery {
                text: Some("x".into()),
                case_number: Some(format!("code{code}")),
                ..Default::default()
            },
            1,
        );
        let err = c.search_page(&req, pr, &never()).await.unwrap_err();
        assert!(
            matches!(&err, UpstreamError::Unavailable { reason, retry_after: None }
                if reason.contains(code) && reason.contains("слишком длинный")),
            "{code}: {err:?}"
        );
    }
    // 400 на длинный запрос — то же самое (так nginx отвечает на длинный заголовок).
    let err = c
        .search_page(&search(&long_text(), 1), pr, &never())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, UpstreamError::Unavailable { reason, .. } if reason.contains("слишком длинный")),
        "{err:?}"
    );
    assert_eq!(mock.count(), 4, "такой ответ не повторяется");
    let s = c.status();
    assert_eq!(s.breaker.state, BreakerState::Closed);
    assert_eq!(s.breaker.consecutive_failures, 0);
    assert_eq!(s.last_class["doc_ajax"], "http_400");
    // Другие клиенты с обычным запросом работают.
    c.search_page(&search("неустойка", 1), pr, &never())
        .await
        .unwrap();
}

#[tokio::test]
async fn slow_response_hits_request_timeout() {
    let mock = Mock::start(|_, _| Reply::html("<html></html>").delayed(ms(500))).await;
    let c = client(UpstreamConfig {
        request_timeout: ms(100),
        retries: 1,
        ..config(&mock)
    });
    let err = c
        .fetch_html(&doc("T13cdsfA411P"), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, UpstreamError::Timeout(m) if m.contains("100 мс")),
        "{err:?}"
    );
    assert_eq!(mock.count(), 2, "тайм-аут повторяется");
    assert_eq!(c.status().last_class["doc"], "timeout");
}

#[tokio::test]
async fn redirect_to_foreign_host_is_rejected() {
    let mock = Mock::start(|hit, _| match hit.path.as_str() {
        "/regular/doc/AAAAAA/" => {
            // Тот же подставной сервер, но под другим именем хоста.
            let port = hit.headers[header::HOST]
                .to_str()
                .unwrap()
                .rsplit_once(':')
                .unwrap()
                .1
                .to_string();
            Reply::redirect(format!("http://127.0.0.1:{port}/regular/doc/BBBBBB/"))
        }
        "/regular/doc/CCCCCC/" => Reply::redirect("/regular/doc/DDDDDD/"),
        "/regular/doc/LOOP00/" => Reply::redirect("/regular/doc/LOOP01/"),
        "/regular/doc/LOOP01/" => Reply::redirect("/regular/doc/LOOP00/"),
        "/regular/doc/CHAIN1/" => Reply::redirect("/regular/doc/CHAIN2/"),
        "/regular/doc/CHAIN2/" => Reply::redirect("/regular/doc/CHAIN3/"),
        "/regular/doc/CHAIN3/" => Reply::redirect("/regular/doc/CHAIN4/"),
        "/regular/doc/CHAIN4/" => Reply::redirect("/regular/doc/CHAIN5/"),
        _ => Reply::html("<html>followed</html>"),
    })
    .await;
    // Базовый адрес — по имени `localhost`, перенаправление — на 127.0.0.1.
    // Одно место в очереди: переход не ждёт места, которое держит сам.
    let c = client(UpstreamConfig {
        base_url: format!("http://localhost:{}", mock.port),
        max_connections: 1,
        ..config(&mock)
    });
    let err = c
        .fetch_html(&doc("AAAAAA"), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, UpstreamError::Unavailable { reason, .. } if reason.contains("перенаправление")),
        "{err:?}"
    );
    assert_eq!(
        mock.count_path("/regular/doc/BBBBBB/"),
        0,
        "за чужим хостом не пошли"
    );
    assert_eq!(c.status().last_class["doc"], "http_302");

    assert_eq!(c.status().requests.today, 1);

    // Перенаправление на тот же хост выполняется; переход — отдельный запрос
    // в суточном счёте.
    let html = c
        .fetch_html(&doc("CCCCCC"), Priority::Interactive, &never())
        .await
        .unwrap();
    assert_eq!(html, "<html>followed</html>");
    assert_eq!(mock.count_path("/regular/doc/DDDDDD/"), 1);
    let s = c.status();
    assert_eq!(s.requests.today, 3, "исходный запрос и переход");
    assert_eq!(s.queue.in_flight, 0);

    // Петля обрывается на первом возврате к уже запрошенному адресу.
    let err = c
        .fetch_html(&doc("LOOP00"), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, UpstreamError::Unavailable { reason, .. } if reason.contains("по кругу")),
        "{err:?}"
    );
    assert_eq!(mock.count_path("/regular/doc/LOOP00/"), 1);
    assert_eq!(mock.count_path("/regular/doc/LOOP01/"), 1);
    assert_eq!(c.status().requests.today, 5);

    // Длинная цепочка обрывается после трёх переходов.
    let err = c
        .fetch_html(&doc("CHAIN1"), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, UpstreamError::Unavailable { reason, .. } if reason.contains("цепочка")),
        "{err:?}"
    );
    for (path, n) in [("CHAIN1", 1), ("CHAIN2", 1), ("CHAIN3", 1), ("CHAIN4", 1)] {
        assert_eq!(mock.count_path(&doc_path(path)), n, "{path}");
    }
    assert_eq!(mock.count_path(&doc_path("CHAIN5")), 0);
    let s = c.status();
    assert_eq!(s.requests.today, 9, "каждый переход учтён в потолке");
    assert_eq!(
        s.breaker.consecutive_failures, 3,
        "недопустимое перенаправление, петля и длинная цепочка — сбои"
    );
}

#[tokio::test]
async fn redirect_with_raw_utf8_location_is_followed() {
    let mock = Mock::start(|hit, _| match hit.path.as_str() {
        "/regular/doc/UTF8AA/" => Reply::redirect("/regular/doc/дело/"),
        _ => Reply::html("<html>followed</html>"),
    })
    .await;
    let c = client(config(&mock));
    let html = c
        .fetch_html(&doc("UTF8AA"), Priority::Interactive, &never())
        .await
        .unwrap();
    assert_eq!(html, "<html>followed</html>");
    // Адрес перехода закодирован при разборе относительно адреса запроса.
    assert_eq!(
        mock.count_path("/regular/doc/%D0%B4%D0%B5%D0%BB%D0%BE/"),
        1,
        "{:?}",
        mock.hits()
            .iter()
            .map(|h| h.path.clone())
            .collect::<Vec<_>>()
    );
    let s = c.status();
    assert_eq!(s.requests.today, 2);
    assert_eq!(s.breaker.consecutive_failures, 0, "переход — не сбой");
}

fn law_doc(path: &str) -> PageTarget {
    PageTarget::Doc(DocRef::new(Section::Law, DocId::parse_law(path).unwrap()))
}

#[tokio::test]
async fn law_redirect_to_an_ancestor_is_not_found() {
    // Несуществующий путь законодательства sudact переадресует на ближайший
    // существующий узел (предка): это «нет такой страницы», а не сбой и не
    // повод идти дальше.
    let mock = Mock::start(|hit, _| match hit.path.as_str() {
        "/law/gk-rf-chast1/statia-330/" => Reply::redirect("/law/gk-rf-chast1/"),
        "/law/gk-rf-chast1/aaa/bbb/" => Reply {
            status: 301,
            ..Reply::redirect("http://localhost/law/gk-rf-chast1/")
        },
        "/law/2-12729/" => Reply::status(404),
        "/law/koap/" => Reply::redirect("/law/koap"),
        "/law/koap" => Reply::html("<html>koap</html>"),
        "/regular/doc/CCCCCC/" => Reply::redirect("/regular/doc/DDDDDD/"),
        _ => Reply::html("<html>ancestor</html>"),
    })
    .await;
    let c = client(UpstreamConfig {
        breaker_failures: 1,
        base_url: format!("http://localhost:{}", mock.port),
        ..config(&mock)
    });
    for path in ["gk-rf-chast1/statia-330", "gk-rf-chast1/aaa/bbb", "2-12729"] {
        let err = c
            .fetch_html(&law_doc(path), Priority::Interactive, &never())
            .await
            .unwrap_err();
        assert_eq!(err, UpstreamError::NotFound, "{path}");
    }
    assert_eq!(
        mock.count_path("/law/gk-rf-chast1/"),
        0,
        "за переадресацией не пошли"
    );
    let s = c.status();
    assert_eq!(s.requests.today, 3);
    assert_eq!(s.breaker.state, BreakerState::Closed);
    assert_eq!(s.breaker.consecutive_failures, 0);
    assert_eq!(s.last_class["doc"], "http_404");

    // Переадресация, меняющая только косую в конце, выполняется.
    let html = c
        .fetch_html(&law_doc("koap"), Priority::Interactive, &never())
        .await
        .unwrap();
    assert_eq!(html, "<html>koap</html>");
    assert_eq!(mock.count_path("/law/koap/"), 1);
    assert_eq!(c.status().breaker.consecutive_failures, 0);

    // Адрес страницы законодательства — `/law/<путь>/`, без `/doc/`.
    let hits = mock.hits();
    assert_eq!(hits[0].path, "/law/gk-rf-chast1/statia-330/");
    assert!(hits.iter().all(|h| !h.path.contains("/doc/")));

    // У актов судов переадресация на другой адрес по-прежнему выполняется.
    let html = c
        .fetch_html(&doc("CCCCCC"), Priority::Interactive, &never())
        .await
        .unwrap();
    assert_eq!(html, "<html>ancestor</html>");
    assert_eq!(mock.count_path("/regular/doc/DDDDDD/"), 1);
}

#[tokio::test]
async fn law_redirect_off_the_ancestors_is_followed_like_courts() {
    // «Пути нет» — только переадресация на предка под /law/. Капча, главная,
    // соседний путь — обычная обработка, как у судов: переход выполняется, а
    // страницу капчи распознаёт источник (`upstream_blocked`).
    const CAPTCHA: &str = "<html><form action=\"/defence/check_captcha/\"></form></html>";
    let mock = Mock::start(|hit, _| match hit.path.as_str() {
        "/law/gk-rf-chast1/" | "/regular/doc/CCCCCC/" => {
            Reply::redirect(format!("/defence/check_captcha/?next={}", hit.path))
        }
        "/defence/check_captcha/" => Reply::html(CAPTCHA),
        "/law/koap/" => Reply::redirect("/"),
        "/" => Reply::html("<html>главная</html>"),
        "/law/a/b/" => Reply::redirect("/law/a/c/"),
        "/law/a/c/" => Reply::html("<html>сосед</html>"),
        "/law/x/y/" => Reply::redirect("/law/x/"),
        _ => Reply::status(404),
    })
    .await;
    let c = client(UpstreamConfig {
        base_url: mock.base(),
        ..config(&mock)
    });
    let court = c
        .fetch_html(&doc("CCCCCC"), Priority::Interactive, &never())
        .await
        .unwrap();
    let law = c
        .fetch_html(&law_doc("gk-rf-chast1"), Priority::Interactive, &never())
        .await
        .unwrap();
    assert_eq!((court.as_str(), law.as_str()), (CAPTCHA, CAPTCHA));
    assert_eq!(mock.count_path("/defence/check_captcha/"), 2);
    let home = c
        .fetch_html(&law_doc("koap"), Priority::Interactive, &never())
        .await
        .unwrap();
    assert_eq!(home, "<html>главная</html>");
    let sibling = c
        .fetch_html(&law_doc("a/b"), Priority::Interactive, &never())
        .await
        .unwrap();
    assert_eq!(sibling, "<html>сосед</html>");
    // Предок — по-прежнему «пути нет», за переадресацией не идут.
    let err = c
        .fetch_html(&law_doc("x/y"), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert_eq!(err, UpstreamError::NotFound);
    assert_eq!(mock.count_path("/law/x/"), 0);
    assert_eq!(c.status().breaker.consecutive_failures, 0);
}

#[tokio::test]
async fn law_redirect_is_judged_against_the_requested_path() {
    // Предок считается от исходного адреса запроса, а не от последнего
    // перехода: возврат на исходный адрес — петля, как у судов. `/lawyer/` —
    // не раздел законодательства, по нему идут.
    let mock = Mock::start(|hit, _| match hit.path.as_str() {
        "/law/k/l/" => Reply::redirect("/law/k/l/m/"),
        "/law/k/l/m/" => Reply::redirect("/law/k/l/"),
        "/law/q/" => Reply::redirect("/lawyer/x/"),
        "/lawyer/x/" => Reply::html("<html>lawyer</html>"),
        _ => Reply::status(404),
    })
    .await;
    let c = client(UpstreamConfig {
        base_url: mock.base(),
        ..config(&mock)
    });
    let err = c
        .fetch_html(&law_doc("k/l"), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert_ne!(err, UpstreamError::NotFound);
    assert!(
        matches!(&err, UpstreamError::Unavailable { reason, .. } if reason.contains("по кругу")),
        "{err:?}"
    );
    assert_eq!(mock.count_path("/law/k/l/"), 1);
    assert_eq!(mock.count_path("/law/k/l/m/"), 1);
    assert_eq!(c.status().breaker.consecutive_failures, 1, "петля — сбой");

    let html = c
        .fetch_html(&law_doc("q"), Priority::Interactive, &never())
        .await
        .unwrap();
    assert_eq!(html, "<html>lawyer</html>");
    assert_eq!(mock.count_path("/lawyer/x/"), 1);
}

#[tokio::test]
async fn redirect_hops_respect_daily_cap() {
    let mock = Mock::start(|hit, _| match hit.path.as_str() {
        "/regular/doc/HOP001/" => Reply::redirect("/regular/doc/HOP002/"),
        "/regular/doc/HOP002/" => Reply::redirect("/regular/doc/HOP003/"),
        _ => Reply::html("<html>followed</html>"),
    })
    .await;
    let c = client(UpstreamConfig {
        daily_cap: 2,
        ..config(&mock)
    });
    let err = c
        .fetch_html(&doc("HOP001"), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(matches!(err, UpstreamError::BudgetExceeded(_)), "{err:?}");
    assert_eq!(mock.count(), 2, "третий запрос цепочки не отправлен");
    assert_eq!(mock.count_path("/regular/doc/HOP003/"), 0);
}

// ---------------------------------------------------------------------------
// Выключатель
// ---------------------------------------------------------------------------

#[tokio::test]
async fn breaker_half_open_allows_exactly_one_probe() {
    let mock = Mock::start(|_, n| {
        if n < 2 {
            Reply::status(500)
        } else {
            Reply::json(fixture("doc_ajax_regular_results_page1.json")).delayed(ms(100))
        }
    })
    .await;
    let c = client(UpstreamConfig {
        retries: 0,
        breaker_failures: 2,
        breaker_open: ms(150),
        ..config(&mock)
    });
    let pr = Priority::Interactive;
    for text in ["s1", "s2"] {
        let err = c
            .search_page(&search(text, 1), pr, &never())
            .await
            .unwrap_err();
        assert!(matches!(err, UpstreamError::Unavailable { .. }));
    }
    let s = c.status();
    assert_eq!(s.breaker.state, BreakerState::Open);
    assert_eq!(s.breaker.reason, Some(BreakerReason::Failures));

    // Разомкнут: отказ сразу, без обращения к сайту.
    let err = c
        .search_page(&search("s3", 1), pr, &never())
        .await
        .unwrap_err();
    assert!(matches!(
        &err,
        UpstreamError::Unavailable { reason, retry_after: Some(d) }
            if reason == "выключатель разомкнут после серии сбоев" && *d <= ms(150)
    ));
    assert_eq!(mock.count(), 2);

    tokio::time::sleep(ms(170)).await;
    assert_eq!(c.status().breaker.state, BreakerState::HalfOpen);

    // Ровно одна проба: второй вызов отказывает, пока проба идёт.
    let (s4, s5, token) = (search("s4", 1), search("s5", 1), never());
    let (probe, other) = tokio::join!(
        c.search_page(&s4, pr, &token),
        c.search_page(&s5, pr, &token),
    );
    assert_eq!(probe.unwrap().cards.len(), 10);
    assert!(matches!(other, Err(UpstreamError::Unavailable { .. })));
    assert_eq!(mock.count(), 3);

    // Удачная проба замкнула выключатель.
    let s = c.status();
    assert_eq!(s.breaker.state, BreakerState::Closed);
    assert_eq!(s.breaker.consecutive_failures, 0);
    c.search_page(&search("s6", 1), pr, &never()).await.unwrap();
    assert_eq!(mock.count(), 4);
}

#[tokio::test]
async fn queued_calls_fail_fast_when_breaker_opens() {
    // Пока выключатель разомкнут, вызовы не ждут ни места в очереди, ни
    // ограничителя частоты (architecture.md, 5.5).
    let mock = Mock::start(|_, _| Reply::status(403).delayed(ms(200))).await;
    let c = client(UpstreamConfig {
        rate_per_sec: 1.0,
        burst: 1,
        max_connections: 1,
        ..config(&mock)
    });
    let pr = Priority::Interactive;
    let first = {
        let c = c.clone();
        spawn(async move { c.fetch_html(&doc("AAAAAA"), pr, &never()).await })
    };
    wait_until("первый запрос на сервере", || {
        mock.count() == 1
    })
    .await;
    let queued: Vec<_> = ["BBBBBB", "CCCCCC", "DDDDDD", "EEEEEE"]
        .into_iter()
        .map(|id| {
            let c = c.clone();
            spawn(async move { c.fetch_html(&doc(id), pr, &never()).await })
        })
        .collect();
    wait_until("четверо в очереди", || {
        c.status().queue.interactive_waiting == 4
    })
    .await;

    assert!(matches!(
        first.await.unwrap(),
        Err(UpstreamError::Blocked { .. })
    ));
    let blocked_at = Instant::now();
    for q in queued {
        assert!(matches!(
            q.await.unwrap(),
            Err(UpstreamError::Blocked { .. })
        ));
    }
    assert!(
        blocked_at.elapsed() < ms(300),
        "ожидающие отказали через {:?}",
        blocked_at.elapsed()
    );
    assert_eq!(mock.count(), 1, "на сайт ушёл только первый запрос");
    let q = c.status().queue;
    assert_eq!((q.interactive_waiting, q.in_flight), (0, 0));
}

#[tokio::test]
async fn waiters_behind_slow_request_wake_when_breaker_opens() {
    // Выключатель разомкнулся, пока единственное место занято медленным
    // запросом: ожидающий отказывает сразу, а не после его окончания.
    let mock = Mock::start(|_, _| Reply::html("<html></html>").delayed(ms(600))).await;
    let c = client(UpstreamConfig {
        max_connections: 1,
        ..config(&mock)
    });
    let pr = Priority::Interactive;
    let slow = {
        let c = c.clone();
        spawn(async move { c.fetch_html(&doc("SlowDoc1"), pr, &never()).await })
    };
    wait_until("медленный запрос на сервере", || mock.count() == 1).await;
    let waiter = {
        let c = c.clone();
        spawn(async move {
            c.fetch_html(&doc("Waiter01"), Priority::Background, &never())
                .await
        })
    };
    wait_until("ожидающий в очереди", || {
        c.status().queue.background_waiting == 1
    })
    .await;
    let started = Instant::now();
    c.report_failure(ResponseClass::Blocked);
    assert!(matches!(
        waiter.await.unwrap(),
        Err(UpstreamError::Blocked { .. })
    ));
    assert!(
        started.elapsed() < ms(300),
        "ожидающий отказал через {:?}",
        started.elapsed()
    );
    assert_eq!(c.status().queue.background_waiting, 0);
    // Уже отправленный запрос завершается как обычно.
    slow.await.unwrap().unwrap();
    assert_eq!(mock.count(), 1);
    assert_eq!(c.status().queue.in_flight, 0);
}

#[tokio::test]
async fn fetched_pages_are_judged_by_the_caller() {
    let mock = Mock::start(|hit, _| {
        if hit.path.contains("Broken") {
            Reply::status(500)
        } else {
            Reply::html("<html>акт</html>")
        }
    })
    .await;
    let c = client(UpstreamConfig {
        retries: 0,
        breaker_failures: 2,
        breaker_open: ms(100),
        ..config(&mock)
    });
    let pr = Priority::Interactive;
    // Удачный ответ страницы сам по себе счёт сбоев не сбрасывает:
    // вердикт выносит разбор вызывающего.
    c.fetch_html(&doc("Broken1"), pr, &never())
        .await
        .unwrap_err();
    c.fetch_html(&doc("GoodDoc1"), pr, &never()).await.unwrap();
    assert_eq!(c.status().breaker.consecutive_failures, 1);
    c.report_failure(ResponseClass::Mismatch);
    let s = c.status();
    assert_eq!(s.breaker.state, BreakerState::Open);
    assert!(s.last_error.unwrap().contains("mismatch"));

    tokio::time::sleep(ms(120)).await;
    // Проба страницей: ответ получен, но выключатель ждёт вердикта разбора.
    c.fetch_html(&doc("GoodDoc2"), pr, &never()).await.unwrap();
    assert_eq!(c.status().breaker.state, BreakerState::HalfOpen);
    c.report_success();
    let s = c.status();
    assert_eq!(s.breaker.state, BreakerState::Closed);
    assert_eq!(s.breaker.consecutive_failures, 0);

    // `ok` и `empty` — не сбой; `blocked` — блокировка.
    c.report_failure(ResponseClass::Ok);
    c.report_failure(ResponseClass::Empty);
    assert_eq!(c.status().breaker.consecutive_failures, 0);
    c.report_failure(ResponseClass::Blocked);
    let s = c.status();
    assert_eq!(s.breaker.reason, Some(BreakerReason::Blocked));
    assert_eq!(s.breaker.block_level, 1);
}

// ---------------------------------------------------------------------------
// Последовательность, очередь, частота
// ---------------------------------------------------------------------------

#[tokio::test]
async fn identical_concurrent_searches_share_one_sequence() {
    let mock = Mock::start(|hit, n| new_then_results(hit, n).delayed(ms(30))).await;
    let c = client(config(&mock));
    let req = search("снижение неустойки", 1);
    let pr = Priority::Interactive;
    let token = never();
    let (a, b, d) = tokio::join!(
        c.search_page(&req, pr, &token),
        c.search_page(&req, pr, &token),
        c.search_page(&req, Priority::Background, &token),
    );
    let a = a.unwrap();
    assert_eq!(a, b.unwrap());
    assert_eq!(a, d.unwrap());
    assert_eq!(mock.count(), 2, "одна последовательность опросов на троих");
}

#[tokio::test]
async fn pages_of_one_search_are_sequential_with_pause() {
    let mock = Mock::start(|_, _| {
        Reply::json(fixture("doc_ajax_regular_results_page1.json")).delayed(ms(50))
    })
    .await;
    let c = client(UpstreamConfig {
        page_pause: ms(120),
        ..config(&mock)
    });
    let pr = Priority::Interactive;
    let (q1, q2, token) = (search("q", 1), search("q", 2), never());
    let (p1, p2) = tokio::join!(
        c.search_page(&q1, pr, &token),
        c.search_page(&q2, pr, &token),
    );
    p1.unwrap();
    p2.unwrap();
    assert_eq!(
        mock.peak(),
        1,
        "страницы одного поиска не идут одновременно"
    );
    let hits = mock.hits();
    assert_eq!(hits.len(), 2);
    let gap = hits[1].at.duration_since(hits[0].at);
    assert!(
        gap >= ms(165),
        "ответ 50 мс + пауза 120 мс, а прошло {gap:?}"
    );
    // Страницы разные: у второй есть `page=2`.
    assert_eq!(
        hits.iter().filter(|h| h.query.contains("page=2")).count(),
        1
    );
}

#[tokio::test]
async fn different_searches_run_concurrently() {
    let mock = Mock::start(|_, _| {
        Reply::json(fixture("doc_ajax_regular_results_page1.json")).delayed(ms(150))
    })
    .await;
    let c = client(UpstreamConfig {
        page_pause: Duration::from_secs(5),
        ..config(&mock)
    });
    let pr = Priority::Interactive;
    let started = Instant::now();
    let (first, second, token) = (search("первый", 1), search("второй", 1), never());
    let (a, b) = tokio::join!(
        c.search_page(&first, pr, &token),
        c.search_page(&second, pr, &token),
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(mock.peak(), 2);
    assert!(started.elapsed() < ms(290), "поиски шли последовательно");
}

#[tokio::test]
async fn max_connections_limits_in_flight() {
    let mock = Mock::start(|_, _| Reply::html("<html></html>").delayed(ms(40))).await;
    let c = client(config(&mock));
    let pr = Priority::Interactive;
    let ids = ["Doc0001", "Doc0002", "Doc0003", "Doc0004", "Doc0005"];
    let futs: Vec<_> = ids
        .iter()
        .map(|id| {
            let c = c.clone();
            let target = doc(id);
            spawn(async move { c.fetch_html(&target, pr, &never()).await })
        })
        .collect();
    for f in futs {
        f.await.unwrap().unwrap();
    }
    assert_eq!(mock.count(), 5);
    assert_eq!(mock.peak(), 2, "не больше max_connections одновременно");
}

#[tokio::test]
async fn background_waits_while_interactive_pending() {
    let mock = Mock::start(|hit, _| {
        let delay = if hit.path.contains("AAAAAA") {
            ms(200)
        } else {
            ms(5)
        };
        Reply::html("<html></html>").delayed(delay)
    })
    .await;
    let c = client(UpstreamConfig {
        max_connections: 1,
        ..config(&mock)
    });
    let fetch = |id: &str, prio| {
        let c = c.clone();
        let target = doc(id);
        spawn(async move { c.fetch_html(&target, prio, &never()).await })
    };
    let a = fetch("AAAAAA", Priority::Interactive);
    wait_until("первый запрос на сервере", || {
        mock.count() == 1
    })
    .await;
    // Фоновый встал в очередь раньше диалогового.
    let b = fetch("BBBBBB", Priority::Background);
    wait_until("фоновый в очереди", || {
        c.status().queue.background_waiting == 1
    })
    .await;
    let d = fetch("CCCCCC", Priority::Interactive);
    wait_until("диалоговый в очереди", || {
        c.status().queue.interactive_waiting == 1
    })
    .await;
    let q = c.status().queue;
    assert_eq!(q.in_flight, 1);
    assert_eq!(q.max_connections, 1);

    a.await.unwrap().unwrap();
    d.await.unwrap().unwrap();
    b.await.unwrap().unwrap();
    let order: Vec<String> = mock.hits().into_iter().map(|h| h.path).collect();
    assert_eq!(
        order,
        vec![doc_path("AAAAAA"), doc_path("CCCCCC"), doc_path("BBBBBB")]
    );
}

/// Задание, читающее акты подряд, не тратит всплеск: диалог, пришедший во время
/// сбора, отправляет свои запросы сразу. Средняя частота при этом общая.
#[tokio::test]
async fn background_leaves_the_burst_to_the_dialogue() {
    let mock = Mock::start(|_, _| Reply::html("<html></html>").delayed(ms(5))).await;
    let c = client(UpstreamConfig {
        rate_per_sec: 10.0,
        burst: 5,
        ..config(&mock)
    });
    let stop = CancellationToken::new();
    let job = {
        let (c, stop) = (c.clone(), stop.clone());
        spawn(async move {
            let mut done = 0;
            let prio = Priority::Background;
            while c.yield_to_dialogue(prio, &stop).await.is_ok()
                && c.fetch_html(&doc(&format!("Job{done:05}")), prio, &stop)
                    .await
                    .is_ok()
            {
                done += 1;
            }
            done
        })
    };
    tokio::time::sleep(ms(1000)).await;
    let before = mock.count();
    assert!((8..=12).contains(&before), "фон — 10 в секунду: {before}");
    let started = Instant::now();
    let asks: Vec<_> = (0..4)
        .map(|i| {
            let c = c.clone();
            spawn(async move {
                c.fetch_html(&doc(&format!("Ask{i:05}")), Priority::Interactive, &never())
                    .await
            })
        })
        .collect();
    for a in asks {
        a.await.unwrap().unwrap();
    }
    let took = started.elapsed();
    assert!(
        took < ms(200),
        "без всплеска было бы 400 мс, а прошло {took:?}"
    );

    // После диалога фон ждёт, пока всплеск восстановится, и продолжает.
    let quiet = mock.count();
    tokio::time::sleep(ms(300)).await;
    assert!(mock.count() <= quiet + 1, "фон уступает диалогу");
    wait_until("фон продолжил", || mock.count() > quiet + 2).await;
    stop.cancel();
    assert!(job.await.unwrap() > 0);
}

#[tokio::test]
async fn rate_limiter_spaces_requests_after_burst() {
    let mock = Mock::start(|_, _| Reply::html("<html></html>")).await;
    let c = client(UpstreamConfig {
        rate_per_sec: 10.0,
        burst: 1,
        ..config(&mock)
    });
    for id in ["Rate0001", "Rate0002", "Rate0003"] {
        c.fetch_html(&doc(id), Priority::Interactive, &never())
            .await
            .unwrap();
    }
    let hits = mock.hits();
    let span = hits[2].at.duration_since(hits[0].at);
    assert!(span >= ms(180), "10 запросов в секунду, а прошло {span:?}");
}

#[tokio::test]
async fn cancellation_while_queued() {
    let mock = Mock::start(|hit, _| {
        let delay = if hit.path.contains("AAAAAA") {
            ms(200)
        } else {
            ms(1)
        };
        Reply::html("<html></html>").delayed(delay)
    })
    .await;
    let c = client(UpstreamConfig {
        max_connections: 1,
        ..config(&mock)
    });
    let first = {
        let c = c.clone();
        spawn(async move {
            c.fetch_html(&doc("AAAAAA"), Priority::Interactive, &never())
                .await
        })
    };
    wait_until("первый запрос на сервере", || {
        mock.count() == 1
    })
    .await;
    let cancel = CancellationToken::new();
    let queued = {
        let c = c.clone();
        let cancel = cancel.clone();
        spawn(async move {
            c.fetch_html(&doc("BBBBBB"), Priority::Background, &cancel)
                .await
        })
    };
    wait_until("второй в очереди", || {
        c.status().queue.background_waiting == 1
    })
    .await;
    let started = Instant::now();
    cancel.cancel();
    assert_eq!(queued.await.unwrap(), Err(UpstreamError::Cancelled));
    assert!(started.elapsed() < ms(100), "отмена не ждёт очереди");
    assert_eq!(c.status().queue.background_waiting, 0);

    first.await.unwrap().unwrap();
    // Место не потеряно: следующий запрос проходит.
    c.fetch_html(&doc("CCCCCC"), Priority::Background, &never())
        .await
        .unwrap();
    let paths: Vec<String> = mock.hits().into_iter().map(|h| h.path).collect();
    assert_eq!(paths, vec![doc_path("AAAAAA"), doc_path("CCCCCC")]);
    let s = c.status();
    assert_eq!(s.queue.in_flight, 0);
    assert_eq!(s.breaker.consecutive_failures, 0, "отмена — не сбой");
}

#[tokio::test]
async fn cancellation_while_polling() {
    let mock = Mock::start(|_, _| Reply::json(fixture("doc_ajax_regular_status_new.json"))).await;
    let c = client(UpstreamConfig {
        poll_initial: ms(50),
        poll_max_wait: Duration::from_secs(10),
        ..config(&mock)
    });
    let cancel = CancellationToken::new();
    let task = {
        let c = c.clone();
        let cancel = cancel.clone();
        spawn(async move {
            c.search_page(&search("долгий", 1), Priority::Interactive, &cancel)
                .await
        })
    };
    tokio::time::sleep(ms(120)).await;
    let started = Instant::now();
    cancel.cancel();
    assert_eq!(task.await.unwrap(), Err(UpstreamError::Cancelled));
    assert!(started.elapsed() < ms(100));
    let polls = mock.count();
    tokio::time::sleep(ms(150)).await;
    assert_eq!(mock.count(), polls, "после отмены опрос прекращён");
    let s = c.status();
    assert_eq!(s.breaker.consecutive_failures, 0);
    assert_eq!(s.breaker.state, BreakerState::Closed);
    // Уже отменённый токен — отказ без обращения к сайту.
    let err = c
        .fetch_html(&doc("T13cdsfA411P"), Priority::Interactive, &cancel)
        .await
        .unwrap_err();
    assert_eq!(err, UpstreamError::Cancelled);
    assert_eq!(mock.count(), polls);
}

// ---------------------------------------------------------------------------
// Суточный потолок
// ---------------------------------------------------------------------------

#[tokio::test]
async fn daily_cap_stops_before_sending() {
    let mock = Mock::start(new_then_results).await;
    let c = client(UpstreamConfig {
        daily_cap: 3,
        ..config(&mock)
    });
    // Поиск: два запроса (опрос «new» и выдача).
    c.search_page(&search("x", 1), Priority::Interactive, &never())
        .await
        .unwrap();
    c.fetch_html(&doc("CapDoc01"), Priority::Interactive, &never())
        .await
        .unwrap();
    let err = c
        .fetch_html(&doc("CapDoc02"), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert_eq!(
        err,
        UpstreamError::BudgetExceeded("суточный потолок 3 запросов".into())
    );
    let err = c
        .search_page(&search("y", 1), Priority::Background, &never())
        .await
        .unwrap_err();
    assert!(matches!(err, UpstreamError::BudgetExceeded(_)));
    assert_eq!(mock.count(), 3);
    let today = chrono::Utc::now().date_naive();
    assert_eq!(c.daily_snapshot(), (today, 3));
    let s = c.status();
    assert_eq!(s.requests.today, 3);
    assert_eq!(s.requests.daily_cap, 3);
    assert_eq!(s.requests.date, today.format("%Y-%m-%d").to_string());
    assert_eq!(s.breaker.consecutive_failures, 0, "потолок — не сбой");
}

#[tokio::test]
async fn restored_daily_count_is_respected() {
    let mock = Mock::start(|_, _| Reply::html("<html></html>")).await;
    let c = client(UpstreamConfig {
        daily_cap: 5,
        ..config(&mock)
    });
    let today = chrono::Utc::now().date_naive();
    let yesterday = today.pred_opt().unwrap();
    c.restore_daily_count(yesterday, 5);
    assert_eq!(
        c.daily_snapshot(),
        (today, 0),
        "вчерашний счёт не переносится"
    );
    c.restore_daily_count(today, 4);
    c.fetch_html(&doc("CapDoc01"), Priority::Interactive, &never())
        .await
        .unwrap();
    let err = c
        .fetch_html(&doc("CapDoc02"), Priority::Interactive, &never())
        .await
        .unwrap_err();
    assert!(matches!(err, UpstreamError::BudgetExceeded(_)));
    assert_eq!(mock.count(), 1);
    assert_eq!(c.daily_snapshot(), (today, 5));
    assert_eq!(c.status().requests.total_since_start, 1);
}

// ---------------------------------------------------------------------------
// Страницы и автодополнение
// ---------------------------------------------------------------------------

#[tokio::test]
async fn page_targets_build_open_urls() {
    let mock = Mock::start(|hit, _| match hit.path.as_str() {
        "/regular/judge/JrU1fRRNMwrt/" if hit.query == "page=2" => {
            Reply::html(fixture("regular_judge_JrU1fRRNMwrt_page2.html"))
        }
        "/regular/judge/JrU1fRRNMwrt/" => Reply::html(fixture("regular_judge_JrU1fRRNMwrt.html")),
        "/regular/court/I2RANpIcphUR/" => Reply::html(fixture("regular_court_I2RANpIcphUR.html")),
        "/regular/" => Reply::html(fixture("regular_landing.html")),
        _ => Reply::status(404),
    })
    .await;
    let c = client(config(&mock));
    let pr = Priority::Interactive;
    let judge = EntityRef {
        section: Section::Regular,
        kind: EntityKind::Judge,
        id: EntityId::parse("JrU1fRRNMwrt").unwrap(),
    };
    let p1 = c
        .fetch_html(
            &PageTarget::Judge {
                judge: judge.clone(),
                page: 1,
            },
            pr,
            &never(),
        )
        .await
        .unwrap();
    assert_eq!(p1, fixture("regular_judge_JrU1fRRNMwrt.html"));
    let p2 = c
        .fetch_html(&PageTarget::Judge { judge, page: 2 }, pr, &never())
        .await
        .unwrap();
    assert_eq!(p2, fixture("regular_judge_JrU1fRRNMwrt_page2.html"));
    let court = EntityRef {
        section: Section::Regular,
        kind: EntityKind::Court,
        id: EntityId::parse("I2RANpIcphUR").unwrap(),
    };
    let html = c
        .fetch_html(&PageTarget::Court(court), pr, &never())
        .await
        .unwrap();
    assert_eq!(html, fixture("regular_court_I2RANpIcphUR.html"));
    let landing = c
        .fetch_html(&PageTarget::Landing(Section::Regular), pr, &never())
        .await
        .unwrap();
    assert_eq!(landing, fixture("regular_landing.html"));

    let hits = mock.hits();
    assert_eq!(hits[0].query, "", "первая страница без `?page=1`");
    assert!(hits.iter().all(|h| {
        h.headers[header::ACCEPT]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    }));
    let s = c.status();
    for kind in ["judge", "court", "landing"] {
        assert_eq!(s.last_class[kind], "http_200", "{kind}");
    }
}

#[tokio::test]
async fn autocomplete_sends_term_and_extra() {
    let mock = Mock::start(|hit, _| {
        if hit.path == "/autocomplete/regular/lawchunkinfo/" {
            Reply::json(fixture("autocomplete_regular_lawchunkinfo_333_gk.json"))
        } else {
            Reply::json("[]")
        }
    })
    .await;
    let c = client(config(&mock));
    let pr = Priority::Interactive;
    let body = c
        .autocomplete(
            Section::Regular,
            AutocompleteKind::Article,
            "333 ГК",
            &[],
            pr,
            &never(),
        )
        .await
        .unwrap();
    let variants: Vec<String> = serde_json::from_str(&body).unwrap();
    assert_eq!(variants, vec!["Статья 333. Уменьшение неустойки(ГК РФ)"]);

    let extra = vec![("regular-area".to_string(), "1011".to_string())];
    let body = c
        .autocomplete(
            Section::Regular,
            AutocompleteKind::Judge,
            "Иванова",
            &extra,
            pr,
            &never(),
        )
        .await
        .unwrap();
    assert_eq!(body, "[]");

    let hits = mock.hits();
    assert_eq!(hits[0].query, "term=333+%D0%93%D0%9A");
    assert_eq!(hits[1].path, "/autocomplete/regular/judge/");
    assert_eq!(
        hits[1].query,
        "term=%D0%98%D0%B2%D0%B0%D0%BD%D0%BE%D0%B2%D0%B0&regular-area=1011"
    );
    assert!(
        hits.iter()
            .all(|h| h.headers["x-requested-with"] == "XMLHttpRequest")
    );
    assert_eq!(c.status().last_class["autocomplete"], "http_200");
}

// ---------------------------------------------------------------------------
// Состояние и журнал
// ---------------------------------------------------------------------------

#[tokio::test]
async fn status_serializes_with_schema() {
    let mock = Mock::start(new_then_results).await;
    let c = client(config(&mock));
    c.search_page(&search("x", 1), Priority::Interactive, &never())
        .await
        .unwrap();
    let v = serde_json::to_value(c.status()).unwrap();
    assert_eq!(v["breaker"]["state"], "closed");
    assert_eq!(v["breaker"]["reason"], Value::Null);
    assert_eq!(v["queue"]["max_connections"], 2);
    assert_eq!(v["requests"]["today"], 2);
    assert_eq!(v["requests"]["daily_cap"], 1000);
    assert_eq!(v["last_class"]["doc_ajax"], "ok");
    assert_eq!(v["search_path"], "ajax");
    assert_eq!(v["last_error"], Value::Null);
    let schema = serde_json::to_value(schemars::schema_for!(UpstreamStatus)).unwrap();
    assert!(schema["properties"]["breaker"].is_object());
    assert!(schema["properties"]["last_class"].is_object());
}
