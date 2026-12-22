//! Общее для тестов сбора выборки: подделка источника с синтетическим
//! корпусом и причудами сайта, сборка фасада, ожидание завершения задания.
//!
//! Подделка отдаёт карточки страницы в **перемешанном** порядке, который
//! меняется от вызова к вызову: так проверяется, что выборка не зависит от
//! порядка выдачи (Д5).
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc};
use sudact_mcp::api::*;
use sudact_mcp::domain::dates::DateWindow;
use sudact_mcp::domain::ids::doc_url;
use sudact_mcp::domain::{
    Card, CourtPage, Decision, Dicts, DocId, DocRef, EntityRef, Header, PARSER_VERSION, PageLinks,
    Priority, Quoted, SearchPage, SearchPath, SearchRequest, Section, TextParts, TotalFound,
    UpstreamError,
};
use sudact_mcp::sampling::{ClockFn, Sampler, SamplerConfig, SamplerDeps};
use sudact_mcp::store::{Store, StoreConfig};
use sudact_mcp::upstream::Upstream;

/// Сегодня в тестах: окна лет — 1990–2016 («ранее») и 2017–2026.
pub fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
}

pub fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap()
}

/// Акт синтетического корпуса.
#[derive(Debug, Clone)]
pub struct Doc {
    pub id: String,
    pub date: NaiveDate,
}

fn scramble(i: u64) -> u64 {
    // splitmix64: идентификаторы не совпадают по порядку с датами
    let mut z = i.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// `count` актов, равномерно по окну `[from, to]`. `salt` разводит идентификаторы.
pub fn spread(from: NaiveDate, to: NaiveDate, count: usize, salt: u64) -> Vec<Doc> {
    let days = (to - from).num_days().max(0) as usize + 1;
    (0..count)
        .map(|i| Doc {
            id: format!("D{:016x}", scramble(salt * 1_000_003 + i as u64)),
            date: from + chrono::Duration::days((i * days / count.max(1)) as i64),
        })
        .collect()
}

/// Корпус по годам: `(год, число актов)`.
pub fn corpus(years: &[(i32, usize)]) -> Vec<Doc> {
    let mut v = Vec::new();
    for &(y, n) in years {
        v.extend(spread(
            NaiveDate::from_ymd_opt(y, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(y, 12, 31).unwrap(),
            n,
            y as u64,
        ));
    }
    v
}

pub fn year(y: i32) -> DateWindow {
    DateWindow::year(y).unwrap()
}

/// Причуды сайта.
#[derive(Debug, Clone, Default)]
pub struct Quirks {
    /// Окна, где сайт молча игнорирует фильтр дат.
    pub ignore_dates: Vec<DateWindow>,
    /// Добавка к числу найденного для окна (суммы детей не сходятся с родителем).
    pub count_delta: Vec<(DateWindow, i64)>,
    /// Страницы, которые сайт отдаёт пустыми, хотя считает их акты найденными.
    pub hollow_pages: Vec<u32>,
    /// Больше этого — «более N» (нижняя граница).
    pub lower_bound_above: Option<u64>,
    /// Сбои страниц: окно (`None` — любое), номер страницы, сколько раз сбоить.
    pub failing: Vec<(Option<DateWindow>, u32, usize)>,
    /// После стольких запросов поиска — блокировка.
    pub block_after: Option<usize>,
    /// После стольких запросов поиска — запрос не завершается никогда.
    pub hang_after: Option<usize>,
    /// После стольких запросов (поиск и тексты) — суточный потолок.
    pub daily_cap_after: Option<usize>,
    /// Ответ автодополнения статьи.
    pub article_variants: Vec<String>,
    /// Акты, текст которых не получить.
    pub failing_texts: Vec<String>,
    /// После стольких запросов идёт проба выключателя: пока она не удалась,
    /// соседнему запросу отказывают, не обращаясь к сайту.
    pub probe_after: Option<usize>,
    /// Задержка ответа поиска.
    pub search_delay: Option<Duration>,
    /// Задержка ответа текста акта.
    pub text_delay: Option<Duration>,
}

#[derive(Default)]
struct State {
    search_calls: usize,
    decision_calls: usize,
    article_calls: usize,
    /// Ключи страниц успешных запросов поиска (раздел, параметры, страница).
    ok_keys: Vec<String>,
    /// Все запрошенные ключи страниц.
    keys: Vec<String>,
    fails: HashMap<String, usize>,
    /// Идёт проба ([`Quirks::probe_after`]); `Some(false)` — удалась.
    probing: Option<bool>,
}

/// Подделка источника.
pub struct FakeUpstream {
    docs: Vec<Doc>,
    quirks: Quirks,
    salt: u64,
    state: Mutex<State>,
}

impl FakeUpstream {
    pub fn new(mut docs: Vec<Doc>, quirks: Quirks) -> FakeUpstream {
        // выдача сайта — от новых к старым
        docs.sort_by(|a, b| b.date.cmp(&a.date).then(a.id.cmp(&b.id)));
        FakeUpstream {
            docs,
            quirks,
            salt: 0,
            state: Mutex::new(State::default()),
        }
    }

    /// Другой порядок перемешивания карточек.
    pub fn with_salt(mut self, salt: u64) -> FakeUpstream {
        self.salt = salt;
        self
    }

    pub fn search_calls(&self) -> usize {
        self.state.lock().unwrap().search_calls
    }
    pub fn decision_calls(&self) -> usize {
        self.state.lock().unwrap().decision_calls
    }
    pub fn article_calls(&self) -> usize {
        self.state.lock().unwrap().article_calls
    }
    pub fn ok_keys(&self) -> Vec<String> {
        self.state.lock().unwrap().ok_keys.clone()
    }
    pub fn keys(&self) -> Vec<String> {
        self.state.lock().unwrap().keys.clone()
    }
    /// Сколько раз запрашивалась страница `page` окна `w`.
    pub fn page_requests(&self, w: Option<DateWindow>, page: u32) -> usize {
        let k = window_key(w, page);
        self.state
            .lock()
            .unwrap()
            .keys
            .iter()
            .filter(|x| x.ends_with(&k))
            .count()
    }

    pub fn total(&self) -> usize {
        self.docs.len()
    }

    fn matching(&self, req: &SearchRequest) -> (Vec<&Doc>, i64) {
        let q = &req.query;
        let w = match (q.date_from, q.date_to) {
            (None, None) => None,
            (f, t) => DateWindow::new(
                f.unwrap_or(NaiveDate::from_ymd_opt(1900, 1, 1).unwrap()),
                t.unwrap_or(NaiveDate::from_ymd_opt(2100, 1, 1).unwrap()),
            ),
        };
        let ignore = w.is_some_and(|w| self.quirks.ignore_dates.contains(&w));
        let docs: Vec<&Doc> = self
            .docs
            .iter()
            .filter(|d| ignore || w.is_none_or(|w| w.contains(d.date)))
            .collect();
        let delta = w
            .and_then(|w| {
                self.quirks
                    .count_delta
                    .iter()
                    .find(|(cw, _)| *cw == w)
                    .map(|(_, d)| *d)
            })
            .unwrap_or(0);
        (docs, delta)
    }
}

fn window_key(w: Option<DateWindow>, page: u32) -> String {
    match w {
        Some(w) => format!("{}..{}#{page}", w.from, w.to),
        None => format!("all#{page}"),
    }
}

fn req_key(req: &SearchRequest) -> String {
    let w = match (req.query.date_from, req.query.date_to) {
        (Some(f), Some(t)) => DateWindow::new(f, t),
        _ => None,
    };
    format!("{}|{}", req.cache_key(), window_key(w, req.page))
}

fn ru_month(m: u32) -> &'static str {
    [
        "января",
        "февраля",
        "марта",
        "апреля",
        "мая",
        "июня",
        "июля",
        "августа",
        "сентября",
        "октября",
        "ноября",
        "декабря",
    ][(m as usize).saturating_sub(1).min(11)]
}

pub fn card_of(d: &Doc, section: Section) -> Card {
    let id = DocId::parse(&d.id).unwrap();
    Card {
        sudact_title: format!(
            "Решение № 2-1/{} от {} {} {} г.",
            d.date.year(),
            d.date.day(),
            ru_month(d.date.month()),
            d.date.year()
        ),
        court: Some("Тестовый районный суд (Город Москва) - Гражданское".into()),
        court_canonical: Some("Тестовый районный суд (Город Москва)".into()),
        category: Some("Гражданское".into()),
        dispute: None,
        case_number: None,
        url: doc_url(section, &id),
        snippet: "о взыскании неустойки".into(),
        law_part: None,
        title_date: Some(d.date),
        doc_id: id,
        section,
    }
}

#[async_trait]
impl Upstream for FakeUpstream {
    async fn search(
        &self,
        req: &SearchRequest,
        _prio: Priority,
    ) -> Result<SearchPage, UpstreamError> {
        let key = req_key(req);
        let (n, fail) = {
            let mut st = self.state.lock().unwrap();
            st.search_calls += 1;
            st.keys.push(key.clone());
            let n = st.search_calls;
            let w = match (req.query.date_from, req.query.date_to) {
                (Some(f), Some(t)) => DateWindow::new(f, t),
                _ => None,
            };
            let mut fail = false;
            for (fw, page, times) in &self.quirks.failing {
                if *page == req.page && (fw.is_none() || *fw == w) {
                    let c = st.fails.entry(key.clone()).or_insert(0);
                    if *c < *times {
                        *c += 1;
                        fail = true;
                    }
                }
            }
            (n, fail)
        };
        if let Some(k) = self.quirks.hang_after
            && n > k
        {
            std::future::pending::<()>().await;
        }
        if let Some(k) = self.quirks.block_after
            && n > k
        {
            return Err(UpstreamError::Blocked {
                retry_after: Duration::from_secs(900),
            });
        }
        if self.quirks.probe_after.is_some_and(|k| n > k) {
            let mut st = self.state.lock().unwrap();
            match st.probing {
                Some(true) => {
                    return Err(UpstreamError::Blocked {
                        retry_after: Duration::from_secs(10),
                    });
                }
                Some(false) => {}
                None => st.probing = Some(true),
            }
        }
        if let Some(k) = self.quirks.daily_cap_after
            && n + self.decision_calls() > k
        {
            return Err(UpstreamError::BudgetExceeded(
                "суточный потолок 3000 запросов".into(),
            ));
        }
        if let Some(d) = self.quirks.search_delay {
            tokio::time::sleep(d).await;
        }
        if fail {
            return Err(UpstreamError::Timeout("doc_ajax".into()));
        }
        let (docs, delta) = self.matching(req);
        let count = (docs.len() as i64 + delta).max(0) as u64;
        let total = match self.quirks.lower_bound_above {
            Some(lb) if count > lb => TotalFound {
                count: lb,
                lower_bound: true,
            },
            _ => TotalFound::exact(count),
        };
        let start = (req.page as usize - 1) * 10;
        let hollow = self.quirks.hollow_pages.contains(&req.page);
        let mut cards: Vec<Card> = if req.page > 50 || hollow {
            Vec::new()
        } else {
            docs.iter()
                .skip(start)
                .take(10)
                .map(|d| card_of(d, req.section))
                .collect()
        };
        // перемешивание, меняющееся от вызова к вызову
        let len = cards.len();
        if len > 1 {
            let r = (n as u64 + self.salt) as usize;
            cards.rotate_left(r % len);
            if r % 2 == 1 {
                cards.reverse();
            }
            cards.swap(0, (r * 7) % len);
        }
        {
            let mut st = self.state.lock().unwrap();
            st.ok_keys.push(key);
            if st.probing.is_some() {
                st.probing = Some(false);
            }
        }
        Ok(SearchPage {
            section: req.section,
            page: req.page,
            total: Some(total),
            has_next: start + 10 < docs.len(),
            cards,
            path: SearchPath::Ajax,
            relaxed_fallback: false,
        })
    }

    async fn decision(&self, doc: &DocRef, _prio: Priority) -> Result<Decision, UpstreamError> {
        let n = {
            let mut st = self.state.lock().unwrap();
            st.decision_calls += 1;
            st.search_calls + st.decision_calls
        };
        if let Some(k) = self.quirks.daily_cap_after
            && n > k
        {
            return Err(UpstreamError::BudgetExceeded(
                "суточный потолок 3000 запросов".into(),
            ));
        }
        if let Some(d) = self.quirks.text_delay {
            tokio::time::sleep(d).await;
        }
        if self
            .quirks
            .failing_texts
            .iter()
            .any(|d| d == doc.doc_id.as_str())
        {
            return Err(UpstreamError::Unavailable {
                reason: "обрыв соединения".into(),
                retry_after: None,
            });
        }
        let text = format!(
            "РЕШЕНИЕ\nИменем Российской Федерации\n16 апреля 2025 года г. Москва\nДело № 2-1/2025\n\
             УСТАНОВИЛ:\n{}\nРЕШИЛ:\nИск удовлетворить частично. Акт {}.",
            "Обстоятельства дела. ".repeat(20),
            doc.doc_id
        );
        Ok(Decision {
            doc_id: doc.doc_id.clone(),
            section: doc.section,
            url: doc.url(),
            sudact_title: "Решение".into(),
            court: None,
            court_canonical: None,
            category: None,
            text,
            parts: TextParts::default(),
            header: Header {
                act_kind: Some(Quoted {
                    value: "РЕШЕНИЕ".into(),
                    quote: "РЕШЕНИЕ".into(),
                }),
                ..Header::default()
            },
            related: Vec::new(),
            links: PageLinks::default(),
            parser_version: PARSER_VERSION,
            law: None,
        })
    }

    async fn article_variants(
        &self,
        _s: Section,
        _term: &str,
    ) -> Result<Vec<String>, UpstreamError> {
        self.state.lock().unwrap().article_calls += 1;
        Ok(self.quirks.article_variants.clone())
    }

    async fn judge_variants(
        &self,
        _s: Section,
        _t: &str,
        _a: Option<&str>,
        _c: Option<&str>,
    ) -> Result<Vec<String>, UpstreamError> {
        Ok(Vec::new())
    }

    async fn judge_page(
        &self,
        _j: &EntityRef,
        _p: u32,
        _prio: Priority,
    ) -> Result<SearchPage, UpstreamError> {
        Err(UpstreamError::NotFound)
    }

    async fn court_page(
        &self,
        _c: &EntityRef,
        _prio: Priority,
    ) -> Result<CourtPage, UpstreamError> {
        Err(UpstreamError::NotFound)
    }
}

/// Подменяемые часы для хранилища и фасада.
#[derive(Clone)]
pub struct TestClock(Arc<Mutex<DateTime<Utc>>>);

impl TestClock {
    pub fn new(t: DateTime<Utc>) -> TestClock {
        TestClock(Arc::new(Mutex::new(t)))
    }
    pub fn set(&self, t: DateTime<Utc>) {
        *self.0.lock().unwrap() = t;
    }
    pub fn get(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
    pub fn clock(&self) -> ClockFn {
        let c = self.0.clone();
        Arc::new(move || *c.lock().unwrap())
    }
}

/// Фасад, подделка, хранилище, часы.
pub struct Harness {
    pub sampler: Sampler,
    pub fake: Arc<FakeUpstream>,
    pub store: Store,
    pub clock: TestClock,
}

pub fn open_store(path: Option<&std::path::Path>, clock: &TestClock) -> Store {
    Store::open_with_clock(path, StoreConfig::default(), clock.clock()).unwrap()
}

pub fn sampler_on(
    store: Store,
    fake: Arc<FakeUpstream>,
    cfg: SamplerConfig,
    clock: &TestClock,
    daily_remaining: u32,
) -> Sampler {
    Sampler::new(SamplerDeps {
        cfg,
        upstream: fake,
        store,
        dicts: Arc::new(Dicts::embedded().clone()),
        daily_remaining: Arc::new(move || daily_remaining),
        now: Some(clock.clock()),
    })
}

pub fn harness_with(fake: FakeUpstream, cfg: SamplerConfig) -> Harness {
    let clock = TestClock::new(t0());
    let store = open_store(None, &clock);
    let fake = Arc::new(fake);
    let sampler = sampler_on(store.clone(), fake.clone(), cfg, &clock, 3000);
    Harness {
        sampler,
        fake,
        store,
        clock,
    }
}

pub fn harness(fake: FakeUpstream) -> Harness {
    harness_with(fake, SamplerConfig::default())
}

/// Ввод `sudact_sample_start` с текстом запроса и разделом общей юрисдикции.
pub fn input() -> SampleStartInput {
    SampleStartInput {
        section: Section::Regular,
        query: Some("неустойка".into()),
        article: None,
        date_from: None,
        date_to: None,
        area: None,
        court: None,
        judge: None,
        instance: None,
        n: None,
        mode: None,
        seed: None,
        dry_run: None,
        max_requests: None,
        fresh: None,
        with_texts: None,
    }
}

pub fn dry(mut i: SampleStartInput) -> SampleStartInput {
    i.dry_run = Some(true);
    i
}

pub fn token() -> tokio_util::sync::CancellationToken {
    tokio_util::sync::CancellationToken::new()
}

/// Ждёт завершения задания (реальное время, до 20 с).
pub async fn wait_finished(s: &Sampler, job_id: &str) -> SampleStatusOutput {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let st = s
            .status(SampleStatusInput {
                job_id: job_id.into(),
            })
            .await
            .unwrap();
        if st.state.is_finished() {
            return st;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "задание не завершилось: {st:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Запускает задание и ждёт его завершения.
pub async fn run(s: &Sampler, i: SampleStartInput) -> (SampleStartOutput, SampleStatusOutput) {
    let out = s.start(i, token()).await.unwrap();
    let id = out.job_id.clone().expect("задание создано");
    let st = wait_finished(s, &id).await;
    (out, st)
}

/// Все строки задания без текста.
pub async fn all_rows(s: &Sampler, job_id: &str) -> Vec<SampleRow> {
    let mut out = Vec::new();
    let mut offset = 0;
    loop {
        let page = s
            .rows(SampleRowsInput {
                job_id: job_id.into(),
                offset: Some(offset),
                with_text: Some(false),
            })
            .await
            .unwrap();
        out.extend(page.rows);
        match page.next_offset {
            Some(n) => offset = n,
            None => return out,
        }
    }
}

/// Ждёт условия (реальное время, до 10 с).
pub async fn wait_until(mut f: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(std::time::Instant::now() < deadline, "условие не наступило");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}
