//! Кэш документов: сжатие, срок жизни, потолок размера, выключенный кэш.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use sudact_mcp::domain::{DocId, DocRef, PARSER_VERSION, Section};
use sudact_mcp::store::{Clock, Store, StoreConfig};

const FIXTURE_DOC: &str = include_str!("fixtures/sudact/2026-12-01/regular_doc_T13cdsfA411P.html");

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// Подменяемые часы: миллисекунды Unix в атомарной ячейке.
#[derive(Clone)]
struct TestClock(Arc<AtomicI64>);

impl TestClock {
    fn start() -> TestClock {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap();
        TestClock(Arc::new(AtomicI64::new(t0.timestamp_millis())))
    }
    fn clock(&self) -> Clock {
        let cell = Arc::clone(&self.0);
        Arc::new(move || DateTime::from_timestamp_millis(cell.load(Ordering::SeqCst)).unwrap())
    }
    fn now(&self) -> DateTime<Utc> {
        DateTime::from_timestamp_millis(self.0.load(Ordering::SeqCst)).unwrap()
    }
    fn advance(&self, d: Duration) {
        self.0
            .fetch_add(i64::try_from(d.as_millis()).unwrap(), Ordering::SeqCst);
    }
}

fn doc(section: Section, id: &str) -> DocRef {
    DocRef::new(section, DocId::parse(id).unwrap())
}

fn open_mem(cfg: StoreConfig, clock: &TestClock) -> Store {
    Store::open_with_clock(None, cfg, clock.clock()).unwrap()
}

/// Плохо сжимаемый кириллический текст: детерминированный генератор.
fn noise_html(seed: u64, chars: usize) -> String {
    let alphabet: Vec<char> = "абвгдеёжзийклмнопрстуфхцчшщъыьэюя ".chars().collect();
    let mut x = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let mut s = String::from("<html><body><p>");
    for _ in 0..chars {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let i = usize::try_from((x >> 33) % alphabet.len() as u64).unwrap();
        s.push(alphabet[i]);
    }
    s.push_str("</p></body></html>");
    s
}

async fn cached_ids(store: &Store, docs: &[DocRef]) -> Vec<String> {
    let mut out = Vec::new();
    for d in docs {
        if store.get_document(d).await.unwrap().is_some() {
            out.push(d.doc_id.to_string());
        }
    }
    out
}

#[tokio::test]
async fn fixture_roundtrip_is_compressed() {
    let clock = TestClock::start();
    let store = open_mem(StoreConfig::default(), &clock);
    let d = doc(Section::Regular, "T13cdsfA411P");

    store
        .put_document(&d, FIXTURE_DOC, PARSER_VERSION)
        .await
        .unwrap();
    let got = store.get_document(&d).await.unwrap().unwrap();
    assert_eq!(got.html, FIXTURE_DOC);
    assert_eq!(got.parser_version, PARSER_VERSION);
    assert_eq!(got.fetched_at, clock.now());

    let stats = store.stats().await.unwrap();
    assert_eq!(stats.documents, 1);
    assert!(stats.documents_bytes > 0);
    assert!(
        stats.documents_bytes * 2 < FIXTURE_DOC.len() as u64,
        "сжатый размер {} при исходном {}",
        stats.documents_bytes,
        FIXTURE_DOC.len()
    );
}

#[tokio::test]
async fn large_cyrillic_html_roundtrip() {
    let clock = TestClock::start();
    let store = open_mem(StoreConfig::default(), &clock);
    let d = doc(Section::Arbitral, "Xvp5mILFKRHb");
    // около 2 МБ: акт двадцать раз и шум, чтобы проверить не только повторы
    let mut html = FIXTURE_DOC.repeat(20);
    html.push_str(&noise_html(7, 200_000));
    html.push_str("Резолютивная часть: ВЗЫСКАТЬ — «ёмкость», №\u{a0}А40-1/2026 😀");

    store.put_document(&d, &html, 3).await.unwrap();
    let got = store.get_document(&d).await.unwrap().unwrap();
    assert_eq!(got.html.len(), html.len());
    assert_eq!(got.html, html);
    assert_eq!(got.parser_version, 3);
    let stats = store.stats().await.unwrap();
    assert!(stats.documents_bytes < html.len() as u64);
}

#[tokio::test]
async fn missing_document_is_none() {
    let clock = TestClock::start();
    let store = open_mem(StoreConfig::default(), &clock);
    assert!(
        store
            .get_document(&doc(Section::Regular, "NoSuchDoc1"))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn sections_are_separate_keys() {
    let clock = TestClock::start();
    let store = open_mem(StoreConfig::default(), &clock);
    let a = doc(Section::Regular, "SameId1234");
    let b = doc(Section::Magistrate, "SameId1234");
    store
        .put_document(&a, "<p>общая юрисдикция</p>", 1)
        .await
        .unwrap();
    store
        .put_document(&b, "<p>мировой судья</p>", 1)
        .await
        .unwrap();
    assert_eq!(
        store.get_document(&a).await.unwrap().unwrap().html,
        "<p>общая юрисдикция</p>"
    );
    assert_eq!(
        store.get_document(&b).await.unwrap().unwrap().html,
        "<p>мировой судья</p>"
    );
    assert_eq!(store.stats().await.unwrap().documents, 2);
}

#[tokio::test]
async fn reput_replaces_html_and_version() {
    let clock = TestClock::start();
    let store = open_mem(StoreConfig::default(), &clock);
    let d = doc(Section::Regular, "T13cdsfA411P");
    store.put_document(&d, "<p>старое</p>", 1).await.unwrap();
    clock.advance(Duration::from_secs(60));
    store.put_document(&d, "<p>новое</p>", 2).await.unwrap();
    let got = store.get_document(&d).await.unwrap().unwrap();
    assert_eq!(got.html, "<p>новое</p>");
    assert_eq!(got.parser_version, 2);
    assert_eq!(got.fetched_at, clock.now());
    assert_eq!(store.stats().await.unwrap().documents, 1);
}

#[tokio::test]
async fn ttl_expiry_on_read() {
    let clock = TestClock::start();
    let store = open_mem(StoreConfig::default(), &clock);
    let d = doc(Section::Regular, "T13cdsfA411P");
    store.put_document(&d, FIXTURE_DOC, 1).await.unwrap();

    clock.advance(29 * DAY);
    assert!(store.get_document(&d).await.unwrap().is_some());
    // ровно 30 дней — ещё действителен
    clock.advance(DAY);
    assert!(store.get_document(&d).await.unwrap().is_some());
    // на миллисекунду старше срока — устарел и удалён
    clock.advance(Duration::from_millis(1));
    assert!(store.get_document(&d).await.unwrap().is_none());
    assert_eq!(store.stats().await.unwrap().documents, 0);
}

#[tokio::test]
async fn custom_ttl_is_respected() {
    let clock = TestClock::start();
    let cfg = StoreConfig {
        doc_ttl: Duration::from_secs(60),
        ..StoreConfig::default()
    };
    let store = open_mem(cfg, &clock);
    let d = doc(Section::Vsrf, "AbCdEf123456");
    store.put_document(&d, "<p>акт</p>", 1).await.unwrap();
    clock.advance(Duration::from_secs(61));
    assert!(store.get_document(&d).await.unwrap().is_none());
}

#[tokio::test]
async fn evict_expired_removes_only_old_documents() {
    let clock = TestClock::start();
    let store = open_mem(StoreConfig::default(), &clock);
    let old = doc(Section::Regular, "OldDoc0001");
    let fresh = doc(Section::Regular, "FreshDoc01");
    store.put_document(&old, "<p>старый</p>", 1).await.unwrap();
    clock.advance(20 * DAY);
    store
        .put_document(&fresh, "<p>свежий</p>", 1)
        .await
        .unwrap();
    clock.advance(11 * DAY);

    let stats = store.evict_expired().await.unwrap();
    assert_eq!(stats.documents, 1);
    assert_eq!(stats.hook_rows, 0);
    assert_eq!(stats.hook_failures, 0);
    assert_eq!(store.stats().await.unwrap().documents, 1);
    assert!(store.get_document(&fresh).await.unwrap().is_some());

    // повторная очистка ничего не находит
    assert_eq!(store.evict_expired().await.unwrap().documents, 0);
}

#[tokio::test]
async fn size_cap_evicts_oldest_first() {
    let clock = TestClock::start();
    // размер одного сжатого акта
    let probe = open_mem(StoreConfig::default(), &clock);
    probe
        .put_document(
            &doc(Section::Regular, "Probe00001"),
            &noise_html(0, 4000),
            1,
        )
        .await
        .unwrap();
    let one = probe.stats().await.unwrap().documents_bytes;
    assert!(one > 1000, "шум должен плохо сжиматься: {one}");

    // в потолок помещаются два акта, но не три
    let cfg = StoreConfig {
        doc_cache_max_bytes: one * 5 / 2,
        ..StoreConfig::default()
    };
    let store = open_mem(cfg.clone(), &clock);
    let docs: Vec<DocRef> = (1..=5)
        .map(|i| doc(Section::Regular, &format!("Doc0000{i}")))
        .collect();
    for (i, d) in docs.iter().enumerate() {
        clock.advance(Duration::from_secs(1));
        store
            .put_document(d, &noise_html(i as u64 + 1, 4000), 1)
            .await
            .unwrap();
        let stats = store.stats().await.unwrap();
        assert!(stats.documents_bytes <= cfg.doc_cache_max_bytes);
        // только что сохранённый акт всегда на месте
        assert!(store.get_document(d).await.unwrap().is_some());
    }
    assert_eq!(
        cached_ids(&store, &docs).await,
        vec!["Doc00004", "Doc00005"]
    );
}

#[tokio::test]
async fn size_cap_uses_fetch_time_not_insertion_order() {
    let clock = TestClock::start();
    let probe = open_mem(StoreConfig::default(), &clock);
    probe
        .put_document(
            &doc(Section::Regular, "Probe00001"),
            &noise_html(0, 4000),
            1,
        )
        .await
        .unwrap();
    let one = probe.stats().await.unwrap().documents_bytes;

    // помещаются три акта, но не четыре
    let cfg = StoreConfig {
        doc_cache_max_bytes: one * 7 / 2,
        ..StoreConfig::default()
    };
    let store = open_mem(cfg, &clock);
    let a = doc(Section::Regular, "DocAAAAAA");
    let b = doc(Section::Regular, "DocBBBBBB");
    let c = doc(Section::Regular, "DocCCCCCC");
    let d = doc(Section::Regular, "DocDDDDDD");
    for (i, x) in [&a, &b, &c].into_iter().enumerate() {
        clock.advance(Duration::from_secs(1));
        store
            .put_document(x, &noise_html(i as u64 + 10, 4000), 1)
            .await
            .unwrap();
    }
    // A получен заново — теперь самый старый B
    clock.advance(Duration::from_secs(1));
    store
        .put_document(&a, &noise_html(20, 4000), 1)
        .await
        .unwrap();
    clock.advance(Duration::from_secs(1));
    store
        .put_document(&d, &noise_html(21, 4000), 1)
        .await
        .unwrap();

    let all = [a, b, c, d];
    assert_eq!(
        cached_ids(&store, &all).await,
        vec!["DocAAAAAA", "DocCCCCCC", "DocDDDDDD"]
    );
}

#[tokio::test]
async fn document_larger_than_cap_is_not_stored() {
    let clock = TestClock::start();
    let cfg = StoreConfig {
        doc_cache_max_bytes: 200,
        ..StoreConfig::default()
    };
    let store = open_mem(cfg, &clock);
    let small = doc(Section::Regular, "SmallDoc01");
    let d = doc(Section::Regular, "BigDoc0001");
    store.put_document(&small, "<p>мал</p>", 1).await.unwrap();
    store.put_document(&d, "<p>коротко</p>", 1).await.unwrap();
    assert!(store.get_document(&d).await.unwrap().is_some());

    // новая версия не помещается: она не сохраняется, прежняя удаляется
    store
        .put_document(&d, &noise_html(1, 4000), 2)
        .await
        .unwrap();
    assert!(store.get_document(&d).await.unwrap().is_none());
    // остальные акты не тронуты
    assert!(store.get_document(&small).await.unwrap().is_some());
    assert_eq!(store.stats().await.unwrap().documents, 1);
}

#[tokio::test]
async fn disabled_cache_stores_nothing() {
    let clock = TestClock::start();
    let cfg = StoreConfig {
        doc_cache_enabled: false,
        ..StoreConfig::default()
    };
    let store = open_mem(cfg, &clock);
    let d = doc(Section::Regular, "T13cdsfA411P");
    store.put_document(&d, FIXTURE_DOC, 1).await.unwrap();
    assert!(store.get_document(&d).await.unwrap().is_none());
    let stats = store.stats().await.unwrap();
    assert_eq!(stats.documents, 0);
    assert_eq!(stats.documents_bytes, 0);
    assert!(!stats.doc_cache_enabled);
}

#[tokio::test]
async fn disabling_cache_purges_saved_documents() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sudact.db");
    let clock = TestClock::start();
    let d = doc(Section::Regular, "T13cdsfA411P");
    {
        let store =
            Store::open_with_clock(Some(&path), StoreConfig::default(), clock.clock()).unwrap();
        store.put_document(&d, FIXTURE_DOC, 1).await.unwrap();
        assert_eq!(store.stats().await.unwrap().documents, 1);
    }
    {
        let cfg = StoreConfig {
            doc_cache_enabled: false,
            ..StoreConfig::default()
        };
        let store = Store::open_with_clock(Some(&path), cfg, clock.clock()).unwrap();
        assert_eq!(store.stats().await.unwrap().documents, 0);
    }
    let store = Store::open_with_clock(Some(&path), StoreConfig::default(), clock.clock()).unwrap();
    assert!(store.get_document(&d).await.unwrap().is_none());
}

#[tokio::test]
async fn evict_expired_enforces_lowered_cap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sudact.db");
    let clock = TestClock::start();
    let docs: Vec<DocRef> = (1..=4)
        .map(|i| doc(Section::Arbitral, &format!("ArbDoc{i:04}")))
        .collect();
    let one;
    {
        let store =
            Store::open_with_clock(Some(&path), StoreConfig::default(), clock.clock()).unwrap();
        for (i, d) in docs.iter().enumerate() {
            clock.advance(Duration::from_secs(1));
            store
                .put_document(d, &noise_html(i as u64 + 30, 4000), 1)
                .await
                .unwrap();
        }
        one = store.stats().await.unwrap().documents_bytes / 4;
    }
    // потолок снижен настройкой: при очистке остаются два самых свежих
    let cfg = StoreConfig {
        doc_cache_max_bytes: one * 5 / 2,
        ..StoreConfig::default()
    };
    let store = Store::open_with_clock(Some(&path), cfg, clock.clock()).unwrap();
    let stats = store.evict_expired().await.unwrap();
    assert_eq!(stats.documents, 2);
    assert_eq!(
        cached_ids(&store, &docs).await,
        vec!["ArbDoc0003", "ArbDoc0004"]
    );
}

#[tokio::test]
async fn corrupt_entry_is_dropped() {
    let clock = TestClock::start();
    let store = open_mem(StoreConfig::default(), &clock);
    let d = doc(Section::Regular, "T13cdsfA411P");
    store.put_document(&d, FIXTURE_DOC, 1).await.unwrap();
    store
        .call(|conn| {
            conn.execute("UPDATE documents SET html_z = x'00010203'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(store.get_document(&d).await.unwrap().is_none());
    assert_eq!(store.stats().await.unwrap().documents, 0);
}
