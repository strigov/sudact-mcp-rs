//! `SudactSource` против подставного HTTP-сервера на 127.0.0.1: кэш страниц
//! выдачи в памяти, кэш актов в SQLite с разбором текущей версией, капча,
//! справочник судов, автодополнение. Разбор — настоящий (`parse`), ответы —
//! эталонные страницы `tests/fixtures/sudact/2026-12-01/` (законодательство —
//! `2026-12-10/`).

mod services_common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use futures::future::{join_all, try_join_all};
use services_common::{fixture, memory_store, token};
use sudact_mcp::api::DecisionInput;
use sudact_mcp::assets::Profile;
use sudact_mcp::domain::{
    Dicts, DocId, DocRef, EntityId, EntityKind, EntityRef, PARSER_VERSION, Priority, SearchRequest,
    Section, SiteQuery, UpstreamError,
};
use sudact_mcp::parse;
use sudact_mcp::services::{Services, ServicesConfig, ServicesDeps, SudactSource};
use sudact_mcp::store::{Store, StoreConfig};
use sudact_mcp::upstream::{Interpreters, SudactClient, Upstream, UpstreamConfig};

const DOC: &str = "T13cdsfA411P";

#[derive(Clone)]
struct Reply {
    status: u16,
    body: String,
    content_type: &'static str,
    location: Option<String>,
    delay: Duration,
}

impl Reply {
    fn delayed(self, delay: Duration) -> Reply {
        Reply { delay, ..self }
    }

    fn json(body: String) -> Reply {
        Reply {
            status: 200,
            body,
            content_type: "application/json",
            location: None,
            delay: Duration::ZERO,
        }
    }
    fn html(body: String) -> Reply {
        Reply {
            status: 200,
            body,
            content_type: "text/html; charset=utf-8",
            location: None,
            delay: Duration::ZERO,
        }
    }
    fn not_found() -> Reply {
        Reply {
            status: 404,
            body: "<html><body>нет</body></html>".into(),
            content_type: "text/html; charset=utf-8",
            location: None,
            delay: Duration::ZERO,
        }
    }
    fn redirect(to: String) -> Reply {
        Reply {
            status: 302,
            location: Some(to),
            ..Reply::not_found()
        }
    }
}

type Script = dyn Fn(&str) -> Reply + Send + Sync;

#[derive(Clone)]
struct Mock {
    port: u16,
    hits: Arc<Mutex<Vec<String>>>,
}

impl Mock {
    async fn start(script: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Mock {
        let hits: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let script: Arc<Script> = Arc::new(script);
        let h = hits.clone();
        let app = Router::new().fallback(move |uri: Uri| {
            let h = h.clone();
            let script = script.clone();
            async move {
                let path = uri.path().to_string();
                h.lock().unwrap().push(path.clone());
                let r = script(&path);
                tokio::time::sleep(r.delay).await;
                let mut resp: Response =
                    (StatusCode::from_u16(r.status).unwrap(), r.body).into_response();
                resp.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static(r.content_type),
                );
                if let Some(to) = r.location {
                    resp.headers_mut()
                        .insert(header::LOCATION, HeaderValue::from_str(&to).unwrap());
                }
                resp
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Mock { port, hits }
    }

    fn count(&self, path: &str) -> usize {
        self.hits
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.as_str() == path)
            .count()
    }

    fn total(&self) -> usize {
        self.hits.lock().unwrap().len()
    }
}

/// Сайт: выдача, страница акта, автодополнение; остальное — 404.
fn site(path: &str) -> Reply {
    match path {
        "/regular/doc_ajax/" => Reply::json(fixture("doc_ajax_regular_results_page1.json")),
        "/regular/doc/T13cdsfA411P/" => Reply::html(fixture("regular_doc_T13cdsfA411P.html")),
        "/autocomplete/regular/lawchunkinfo/" => {
            Reply::json(fixture("autocomplete_regular_lawchunkinfo_333_gk.json"))
        }
        _ => Reply::not_found(),
    }
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn client(mock: &Mock) -> SudactClient {
    client_at(mock, 1000.0, 100)
}

fn client_at(mock: &Mock, rate_per_sec: f64, burst: u32) -> SudactClient {
    let cfg = UpstreamConfig {
        base_url: format!("http://127.0.0.1:{}", mock.port),
        rate_per_sec,
        burst,
        page_pause: Duration::ZERO,
        retries: 0,
        retry_delays: vec![ms(5)],
        request_timeout: ms(3000),
        connect_timeout: ms(1000),
        poll_initial: ms(10),
        poll_step: ms(10),
        poll_max_wait: ms(1000),
        daily_cap: 1000,
        ..UpstreamConfig::default()
    };
    SudactClient::new(
        cfg,
        Interpreters {
            ajax: parse::interpret_ajax,
            sync: parse::interpret_sync,
        },
    )
    .unwrap()
}

fn source(mock: &Mock, store: &Store) -> SudactSource {
    SudactSource::new(client(mock), store.clone(), Duration::from_secs(30 * 60))
}

fn doc() -> DocRef {
    DocRef::new(Section::Regular, DocId::parse(DOC).unwrap())
}

fn req() -> SearchRequest {
    SearchRequest::new(
        Section::Regular,
        SiteQuery {
            text: Some("снижение неустойки".into()),
            ..Default::default()
        },
        1,
    )
}

#[tokio::test]
async fn concurrent_search_counts_each_sighting_once() {
    let mock = Mock::start(site).await;
    let store = memory_store();
    let src = source(&mock, &store);
    let request = req();
    let pages = try_join_all((0..8).map(|_| src.search(&request, Priority::Interactive)))
        .await
        .unwrap();
    assert_eq!(mock.total(), 1);
    let expected = pages[0]
        .cards
        .iter()
        .filter(|c| c.court_canonical.is_some())
        .count();
    assert!(expected > 0);
    let courts = store
        .find_courts(Some(Section::Regular), "", 50)
        .await
        .unwrap();
    assert_eq!(courts.iter().map(|c| c.seen).sum::<u64>(), expected as u64);
}

#[tokio::test]
async fn concurrent_decisions_share_a_read_but_not_a_permanent_cache() {
    let mock = Mock::start(site).await;
    let store = Store::open(
        None,
        StoreConfig {
            doc_cache_enabled: false,
            ..StoreConfig::default()
        },
    )
    .unwrap();
    let src = source(&mock, &store);
    let target = doc();
    let batch = try_join_all((0..8).map(|_| src.decision(&target, Priority::Interactive)))
        .await
        .unwrap();
    assert!(batch.iter().all(|d| d.doc_id == target.doc_id));
    assert_eq!(mock.total(), 1);
    assert!(src.decision_cached(&target).await.is_none());
    src.decision(&target, Priority::Interactive).await.unwrap();
    assert_eq!(mock.total(), 2);
}

#[tokio::test]
async fn concurrent_decision_errors_are_shared_and_forgotten() {
    let mock = Mock::start(site).await;
    let src = source(&mock, &memory_store());
    let other = DocRef::new(Section::Arbitral, doc().doc_id);
    let (batch, found) = tokio::join!(
        join_all((0..8).map(|_| src.decision(&other, Priority::Interactive))),
        async { src.decision(&doc(), Priority::Interactive).await }
    );
    assert_eq!(found.unwrap().section, Section::Regular);
    assert!(
        batch
            .iter()
            .all(|r| matches!(r, Err(UpstreamError::NotFound)))
    );
    assert_eq!(mock.total(), 2);
    assert_eq!(
        src.decision(&other, Priority::Interactive)
            .await
            .unwrap_err(),
        UpstreamError::NotFound
    );
    assert_eq!(mock.total(), 3);
}

#[tokio::test]
async fn concurrent_autocomplete_and_judge_pages_share_requests_by_key() {
    let mock = Mock::start(|path| match path {
        "/regular/judge/JrU1fRRNMwrt/" => Reply::html(fixture("regular_judge_JrU1fRRNMwrt.html")),
        "/autocomplete/regular/judge/" => Reply::json(r#"["Иванов"]"#.into()),
        "/autocomplete/regular/court/" => Reply::json(r#"["Московский районный суд"]"#.into()),
        _ => site(path),
    })
    .await;
    let src = source(&mock, &memory_store());
    let s = Section::Regular;
    let judge = EntityRef {
        section: s,
        kind: EntityKind::Judge,
        id: EntityId::parse("JrU1fRRNMwrt").unwrap(),
    };
    let pages = try_join_all((0..8).map(|_| src.judge_page(&judge, 1, Priority::Interactive)))
        .await
        .unwrap();
    assert!(!pages[0].cards.is_empty());
    try_join_all((0..8).map(|_| src.article_variants(s, "333 ГК")))
        .await
        .unwrap();
    try_join_all((0..8).map(|_| src.court_variants(s, "Московский")))
        .await
        .unwrap();
    try_join_all((0..8).map(|_| src.judge_variants(s, "Иванов", Some("1011"), None)))
        .await
        .unwrap();
    assert_eq!(
        [
            mock.count("/regular/judge/JrU1fRRNMwrt/"),
            mock.count("/autocomplete/regular/lawchunkinfo/"),
            mock.count("/autocomplete/regular/court/"),
            mock.count("/autocomplete/regular/judge/"),
        ],
        [1, 1, 1, 1]
    );
    src.judge_variants(s, "Иванов", Some("1012"), None)
        .await
        .unwrap();
    src.judge_variants(s, "Иванов", Some("1011"), Some("Другой суд"))
        .await
        .unwrap();
    assert_eq!(mock.count("/autocomplete/regular/judge/"), 3);
}

#[tokio::test]
async fn concurrent_autocomplete_mismatch_counts_once_and_can_be_retried() {
    let invalid = Arc::new(Mutex::new(true));
    let first = invalid.clone();
    let mock = Mock::start(move |path| {
        if *first.lock().unwrap() {
            Reply::json("{}".to_string())
        } else {
            site(path)
        }
    })
    .await;
    let src = source(&mock, &memory_store());
    let batch = join_all((0..8).map(|_| src.article_variants(Section::Regular, "333 ГК"))).await;
    assert!(
        batch
            .iter()
            .all(|r| matches!(r, Err(UpstreamError::Mismatch { .. })))
    );
    assert_eq!(mock.total(), 1);
    assert_eq!(src.client().status().breaker.consecutive_failures, 1);
    *invalid.lock().unwrap() = false;
    let found = src
        .article_variants(Section::Regular, "333 ГК")
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(mock.total(), 2);
    assert_eq!(src.client().status().breaker.consecutive_failures, 0);
}

#[tokio::test]
async fn page_cache_avoids_second_request_and_records_courts() {
    let mock = Mock::start(site).await;
    let store = memory_store();
    let src = source(&mock, &store);
    let a = src.search(&req(), Priority::Interactive).await.unwrap();
    assert_eq!(a.cards.len(), 10);
    assert_eq!(mock.count("/regular/doc_ajax/"), 1);
    let b = src.search(&req(), Priority::Interactive).await.unwrap();
    assert_eq!(a, b);
    assert_eq!(
        mock.count("/regular/doc_ajax/"),
        1,
        "вторая страница — из памяти"
    );

    // Другая страница того же поиска — новый запрос.
    let mut r2 = req();
    r2.page = 2;
    src.search(&r2, Priority::Interactive).await.unwrap();
    assert_eq!(mock.count("/regular/doc_ajax/"), 2);

    // Суды из карточек попали в справочник (без идентификатора страницы суда).
    let courts = store
        .find_courts(Some(Section::Regular), "суд", 50)
        .await
        .unwrap();
    assert!(!courts.is_empty());
    assert!(courts.iter().all(|c| c.court_id.is_none()));
}

#[tokio::test]
async fn errors_are_not_cached() {
    let fail = Arc::new(Mutex::new(true));
    let f = fail.clone();
    let mock = Mock::start(move |path| {
        if path == "/regular/doc_ajax/" && *f.lock().unwrap() {
            Reply {
                status: 503,
                body: "ошибка".into(),
                content_type: "text/html",
                location: None,
                delay: Duration::ZERO,
            }
        } else {
            site(path)
        }
    })
    .await;
    let store = memory_store();
    let src = source(&mock, &store);
    let e = src.search(&req(), Priority::Interactive).await.unwrap_err();
    assert!(matches!(e, UpstreamError::Unavailable { .. }), "{e:?}");
    *fail.lock().unwrap() = false;
    let p = src.search(&req(), Priority::Interactive).await.unwrap();
    assert_eq!(p.cards.len(), 10);
    assert_eq!(mock.count("/regular/doc_ajax/"), 2);
}

#[tokio::test]
async fn decisions_are_cached_in_store() {
    let mock = Mock::start(site).await;
    let store = memory_store();
    let src = source(&mock, &store);
    assert!(src.decision_cached(&doc()).await.is_none());
    let d1 = src.decision(&doc(), Priority::Interactive).await.unwrap();
    assert_eq!(mock.count("/regular/doc/T13cdsfA411P/"), 1);
    let d2 = src.decision(&doc(), Priority::Interactive).await.unwrap();
    assert_eq!(d1, d2);
    assert_eq!(
        mock.count("/regular/doc/T13cdsfA411P/"),
        1,
        "второе чтение — из кэша"
    );
    assert_eq!(src.decision_cached(&doc()).await, Some(d1));
    let cached = store.get_document(&doc()).await.unwrap().unwrap();
    assert_eq!(cached.parser_version, PARSER_VERSION);

    // Суд акта записан вместе с идентификатором его страницы.
    let courts = store
        .find_courts(Some(Section::Regular), "Московский районный", 10)
        .await
        .unwrap();
    assert_eq!(courts.len(), 1);
    assert_eq!(
        courts[0].court_id.as_ref().map(|i| i.as_str()),
        Some("I2RANpIcphUR")
    );

    // Нет страницы — NotFound, не пустой акт.
    let other = DocRef::new(Section::Regular, DocId::parse("Missing0001").unwrap());
    assert_eq!(
        src.decision(&other, Priority::Interactive)
            .await
            .unwrap_err(),
        UpstreamError::NotFound
    );
}

#[tokio::test]
async fn cached_html_is_reparsed_with_current_parser() {
    let mock = Mock::start(site).await;
    let store = memory_store();
    // Сохранено старой версией разбора — разбирается текущей, без сайта.
    store
        .put_document(&doc(), &fixture("regular_doc_T13cdsfA411P.html"), 0)
        .await
        .unwrap();
    let src = source(&mock, &store);
    let d = src.decision(&doc(), Priority::Interactive).await.unwrap();
    assert_eq!(d.parser_version, PARSER_VERSION);
    assert_eq!(d.doc_id.as_str(), DOC);
    assert_eq!(mock.total(), 0);

    // Сохранённая страница больше не разбирается — акт перечитывается с сайта.
    let store = memory_store();
    store
        .put_document(&doc(), "<html><body>не акт</body></html>", PARSER_VERSION)
        .await
        .unwrap();
    let src = source(&mock, &store);
    assert!(src.decision_cached(&doc()).await.is_none());
    let d = src.decision(&doc(), Priority::Interactive).await.unwrap();
    assert_eq!(d.doc_id.as_str(), DOC);
    assert_eq!(mock.count("/regular/doc/T13cdsfA411P/"), 1);
    assert!(src.decision_cached(&doc()).await.is_some());
}

fn law_html(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/sudact/2026-12-10/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(path).unwrap()
}

const STATIA_330: &str = "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/statia-330";
const MISSING: &str = "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/statia-999";

fn law(path: &str) -> DocRef {
    DocRef::new(Section::Law, DocId::parse_law(path).unwrap())
}

#[tokio::test]
async fn law_pages_are_cached_and_foreign_page_is_not_found() {
    let mock = Mock::start(|path| {
        if path == format!("/law/{STATIA_330}/") {
            Reply::html(law_html("law_statia-330.html"))
        } else if path == format!("/law/{MISSING}/") {
            // Страница главы под чужим путём: канонический адрес — глава.
            Reply::html(law_html("law_glava-23.html"))
        } else {
            Reply::not_found()
        }
    })
    .await;
    let store = memory_store();
    let src = source(&mock, &store);
    let statia_path = format!("/law/{STATIA_330}/");
    let d = src
        .decision(&law(STATIA_330), Priority::Interactive)
        .await
        .unwrap();
    assert_eq!(d.section, Section::Law);
    assert_eq!(
        d.law.unwrap().practice_article.as_deref(),
        Some("330 ГК РФ")
    );
    src.decision(&law(STATIA_330), Priority::Interactive)
        .await
        .unwrap();
    assert_eq!(mock.count(&statia_path), 1, "второе чтение — из кэша");

    // Чужая страница — «не найдено»: без сбоя выключателя и без записи в кэш.
    for _ in 0..3 {
        let e = src
            .decision(&law(MISSING), Priority::Interactive)
            .await
            .unwrap_err();
        assert_eq!(e, UpstreamError::NotFound);
    }
    assert_eq!(src.client().status().breaker.consecutive_failures, 0);
    assert!(store.get_document(&law(MISSING)).await.unwrap().is_none());

    // В кэше под путём статьи чужая страница — промах кэша, страница перечитывается.
    store
        .put_document(
            &law(STATIA_330),
            &law_html("law_glava-23.html"),
            PARSER_VERSION,
        )
        .await
        .unwrap();
    assert!(src.decision_cached(&law(STATIA_330)).await.is_none());
    let d = src
        .decision(&law(STATIA_330), Priority::Interactive)
        .await
        .unwrap();
    assert_eq!(d.doc_id.as_str(), STATIA_330);
    assert_eq!(mock.count(&statia_path), 2);
    assert!(src.decision_cached(&law(STATIA_330)).await.is_some());
}

const CAPTCHA: &str = "<html><head><title>Проверка</title></head><body>\
    <form action=\"/defence/check_captcha/\" method=\"post\">\
    <img src=\"/captcha/image.png\"><p>Введите код с картинки</p>\
    <input name=\"captcha\"></form></body></html>";

#[tokio::test]
async fn captcha_on_document_page_blocks() {
    let mock = Mock::start(|path| {
        if path.starts_with("/regular/doc/") {
            Reply::html(CAPTCHA.to_string())
        } else {
            site(path)
        }
    })
    .await;
    let store = memory_store();
    let src = source(&mock, &store);
    let e = src
        .decision(&doc(), Priority::Interactive)
        .await
        .unwrap_err();
    match e {
        UpstreamError::Blocked { retry_after } => {
            assert!(retry_after >= Duration::from_secs(60), "{retry_after:?}")
        }
        other => panic!("ожидалась блокировка: {other:?}"),
    }
    // Капча не сохранена в кэш, выключатель разомкнут: следующий вызов — без сайта.
    assert!(store.get_document(&doc()).await.unwrap().is_none());
    let before = mock.total();
    let e = src
        .decision(&doc(), Priority::Interactive)
        .await
        .unwrap_err();
    assert!(matches!(e, UpstreamError::Blocked { .. }), "{e:?}");
    assert_eq!(mock.total(), before);
}

/// Страница законодательства, переадресованная на капчу, — блокировка, как у
/// судов, а не «пути нет».
#[tokio::test]
async fn captcha_redirect_on_law_page_blocks() {
    let mock = Mock::start(|path| {
        if path.starts_with("/law/") {
            Reply::redirect(format!("/defence/check_captcha/?next={path}"))
        } else if path == "/defence/check_captcha/" {
            Reply::html(CAPTCHA.to_string())
        } else {
            site(path)
        }
    })
    .await;
    let store = memory_store();
    let src = source(&mock, &store);
    let e = src
        .decision(&law(STATIA_330), Priority::Interactive)
        .await
        .unwrap_err();
    assert!(matches!(e, UpstreamError::Blocked { .. }), "{e:?}");
    assert_eq!(mock.count("/defence/check_captcha/"), 1);
    // Выключатель разомкнут: следующий вызов — без сайта.
    let before = mock.total();
    let e = src
        .decision(&doc(), Priority::Interactive)
        .await
        .unwrap_err();
    assert!(matches!(e, UpstreamError::Blocked { .. }), "{e:?}");
    assert_eq!(mock.total(), before);
}

#[tokio::test]
async fn article_variants_are_cached() {
    let mock = Mock::start(site).await;
    let store = memory_store();
    let src = source(&mock, &store);
    let v = src
        .article_variants(Section::Regular, "333 ГК")
        .await
        .unwrap();
    assert_eq!(
        v,
        vec!["Статья 333. Уменьшение неустойки(ГК РФ)".to_string()]
    );
    let again = src
        .article_variants(Section::Regular, "  333   гк ")
        .await
        .unwrap();
    assert_eq!(again, v);
    assert_eq!(mock.count("/autocomplete/regular/lawchunkinfo/"), 1);
}

fn services(mock: &Mock) -> Services {
    let store = memory_store();
    let src = source(mock, &store);
    let upstream: Arc<dyn Upstream> = Arc::new(src.clone());
    Services::new(ServicesDeps {
        cfg: ServicesConfig {
            profile: Profile::None,
            ..ServicesConfig::default()
        },
        upstream,
        source: Some(src),
        store,
        dicts: Arc::new(Dicts::embedded().clone()),
        jobs_summary: None,
        job_rows: None,
    })
}

#[tokio::test]
async fn concurrent_get_decision_reports_the_shared_origin() {
    let mock = Mock::start(site).await;
    let svc = services(&mock);
    let input = DecisionInput {
        section: Some(Section::Regular),
        url_or_id: DOC.into(),
        ..Default::default()
    };
    let batch = try_join_all((0..8).map(|_| svc.get_decision(input.clone(), token())))
        .await
        .unwrap();
    assert!(
        batch
            .iter()
            .all(|d| !d.from_cache && d.doc_id.as_str() == DOC)
    );
    assert!(svc.get_decision(input, token()).await.unwrap().from_cache);
    assert_eq!(mock.total(), 1);
}

#[tokio::test]
async fn services_report_from_cache_and_status() {
    let mock = Mock::start(site).await;
    let svc = services(&mock);
    let input = DecisionInput {
        url_or_id: DOC.into(),
        ..Default::default()
    };
    let first = svc.get_decision(input.clone(), token()).await.unwrap();
    assert!(!first.from_cache);
    assert_eq!(first.section, Section::Regular);
    let second = svc.get_decision(input, token()).await.unwrap();
    assert!(second.from_cache);
    assert_eq!(mock.count("/regular/doc/T13cdsfA411P/"), 1);
    // Ресурс акта — тем же путём: из кэша, без обращения к сайту.
    let md = svc
        .act_resource(Section::Regular, DocId::parse(DOC).unwrap(), token())
        .await
        .unwrap();
    assert!(md.starts_with("---\ndoc_id: \"T13cdsfA411P\"\n"), "{md}");
    assert_eq!(mock.count("/regular/doc/T13cdsfA411P/"), 1);

    let st = svc.status().await.unwrap();
    assert_eq!(st.search_path, "ajax");
    assert!(st.upstream.is_object());
    assert_eq!(st.upstream["requests"]["today"], 1);
    assert_eq!(st.store["documents"], 1);
}

/// Акт из недавней выдачи читается по голому идентификатору сразу в своём
/// разделе; без выдачи разделы перебираются по порядку.
#[tokio::test]
async fn bare_id_goes_to_the_section_where_it_was_found() {
    const ARB: &str = "Xvp5mILFKRHb";
    let script = |path: &str| match path {
        "/arbitral/doc_ajax/" => Reply::json(fixture("doc_ajax_arbitral_case_number.json")),
        "/arbitral/doc/Xvp5mILFKRHb/" => Reply::html(
            fixture("regular_doc_T13cdsfA411P.html")
                .replace("/regular/doc/T13cdsfA411P/", "/arbitral/doc/Xvp5mILFKRHb/"),
        ),
        _ => Reply::not_found(),
    };
    let input = DecisionInput {
        url_or_id: ARB.into(),
        ..Default::default()
    };

    let mock = Mock::start(script).await;
    let svc = services(&mock);
    svc.get_decision(input.clone(), token()).await.unwrap();
    assert!(mock.total() > 1, "разделы перебираются");

    let mock = Mock::start(script).await;
    let svc = services(&mock);
    svc.search(
        sudact_mcp::api::SearchInput {
            case_number: Some("А60-5533/2025".into()),
            scope: Some(sudact_mcp::api::Scope::Arbitral),
            ..Default::default()
        },
        token(),
    )
    .await
    .unwrap();
    let before = mock.total();
    let d = svc.get_decision(input, token()).await.unwrap();
    assert_eq!(d.section, Section::Arbitral);
    assert_eq!(mock.total(), before + 1);
}

/// Выгрузка сначала берёт всё из кэша: зависшая ссылка в начале списка не
/// отнимает время у актов, которые уже прочитаны.
#[tokio::test]
async fn export_takes_cached_acts_before_asking_the_site() {
    let mock = Mock::start(|path| {
        if path.contains("Hanging00001") {
            Reply::not_found().delayed(ms(5000))
        } else {
            site(path)
        }
    })
    .await;
    let store = memory_store();
    let src = source(&mock, &store);
    src.decision(&doc(), Priority::Interactive).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let upstream: Arc<dyn Upstream> = Arc::new(src.clone());
    let svc = Services::new(ServicesDeps {
        cfg: ServicesConfig {
            profile: Profile::None,
            deadline: ms(2400),
            export: sudact_mcp::export::ExportConfig::Files {
                dir: tmp.path().to_path_buf(),
            },
            ..ServicesConfig::default()
        },
        upstream,
        source: Some(src),
        store,
        dicts: Arc::new(Dicts::embedded().clone()),
        jobs_summary: None,
        job_rows: None,
    });
    let out = svc
        .export(
            sudact_mcp::api::ExportInput {
                items: Some(vec![
                    "https://sudact.ru/regular/doc/Hanging00001/".into(),
                    format!("https://sudact.ru/regular/doc/{DOC}/"),
                ]),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.files.len(), 1, "{:?}", out.failed);
    assert_eq!(out.failed.len(), 1);
    assert!(out.failed[0].item.contains("Hanging00001"));
}

/// Задание уступает диалогу до общей загрузки акта: диалоговое чтение того же
/// акта не ждёт вместе с ним.
#[tokio::test]
async fn dialogue_does_not_wait_for_a_yielding_job() {
    let mock = Mock::start(site).await;
    // Всплеск восстанавливается секунду: столько фон ждёт после диалога.
    let src = SudactSource::new(
        client_at(&mock, 5.0, 5),
        memory_store(),
        Duration::from_secs(60),
    );
    src.article_variants(Section::Regular, "333 ГК").await.ok();
    src.decision(
        &DocRef::new(Section::Regular, DocId::parse("Missing00001").unwrap()),
        Priority::Interactive,
    )
    .await
    .unwrap_err();
    let started = std::time::Instant::now();
    let job = {
        let src = src.clone();
        tokio::spawn(async move { src.decision(&doc(), Priority::Background).await })
    };
    tokio::time::sleep(ms(50)).await;
    src.decision(&doc(), Priority::Interactive).await.unwrap();
    assert!(
        started.elapsed() < ms(600),
        "диалог ждал задание: {:?}",
        started.elapsed()
    );
    job.await.unwrap().unwrap();
    assert_eq!(mock.count(&format!("/regular/doc/{DOC}/")), 1);
}

/// Задание и диалог просят одну страницу выдачи: пока она загружается, заданию
/// ждать тишины незачем — ответ будет общий.
#[tokio::test]
async fn job_shares_a_running_dialogue_search() {
    let mock = Mock::start(|path| match path {
        "/regular/doc_ajax/" => site(path).delayed(ms(200)),
        _ => site(path),
    })
    .await;
    // Всплеск восстанавливается секунду: столько фон ждал бы после диалога.
    let src = SudactSource::new(
        client_at(&mock, 5.0, 5),
        memory_store(),
        Duration::from_secs(60),
    );
    let req = SearchRequest::new(
        Section::Regular,
        SiteQuery {
            text: Some("неустойка".into()),
            ..Default::default()
        },
        1,
    );
    let dialogue = {
        let (src, req) = (src.clone(), req.clone());
        tokio::spawn(async move { src.search(&req, Priority::Interactive).await })
    };
    tokio::time::sleep(ms(50)).await;
    let started = std::time::Instant::now();
    let shared = src.search(&req, Priority::Background).await.unwrap();
    assert!(
        started.elapsed() < ms(700),
        "задание ждало тишины: {:?}",
        started.elapsed()
    );
    assert_eq!(
        shared.cards.len(),
        dialogue.await.unwrap().unwrap().cards.len()
    );
    assert_eq!(mock.count("/regular/doc_ajax/"), 1);
}
