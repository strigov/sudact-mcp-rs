//! Общее для тестов сценариев: подделка источника и построители страниц.
//!
//! Подделка [`FakeUpstream`] отдаёт страницы, полученные разбором эталонов
//! `tests/fixtures/sudact/2026-12-01/` (законодательство —
//! `tests/fixtures/sudact/2026-12-10/`), и синтетические страницы; считает
//! вызовы; умеет отдавать ошибку по разделу, выдачу по ослабленному запросу,
//! «нет такой страницы» для актов и задержку по разделу.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::NaiveDate;
use sudact_mcp::assets::Profile;
use sudact_mcp::domain::ids::doc_url;
use sudact_mcp::domain::{
    AjaxOutcome, Card, CourtPage, Decision, Dicts, DocId, DocRef, EntityRef, Header,
    PARSER_VERSION, PageLinks, Priority, Quoted, RelatedDoc, SearchPage, SearchPath, SearchRequest,
    Section, TotalFound, UpstreamError,
};
use sudact_mcp::parse;
use sudact_mcp::services::{Services, ServicesConfig, ServicesDeps};
use sudact_mcp::store::{Store, StoreConfig};
use sudact_mcp::upstream::Upstream;
use tokio_util::sync::CancellationToken;

pub fn fixture(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/sudact/2026-12-01/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(path).unwrap()
}

/// Эталон раздела законодательства (снят 10.12.2026).
pub fn law_fixture(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/sudact/2026-12-10/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(path).unwrap()
}

/// Пути эталонных страниц законодательства.
pub const STATIA_330: &str = "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/statia-330";
pub const GLAVA_23: &str = "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23";
pub const GK_RF: &str = "gk-rf-chast1";

/// Страница законодательства из эталона.
pub fn law_decision(path: &str, file: &str) -> Decision {
    parse::parse_decision(Section::Law, &law_id(path), &law_fixture(file)).unwrap()
}

/// Страница выдачи законодательства из эталонного ответа `doc_ajax`.
pub fn law_fixture_page(page: u32, name: &str) -> SearchPage {
    match parse::interpret_ajax(Section::Law, page, &law_fixture(name)) {
        AjaxOutcome::Page(p) => p,
        other => panic!("эталон {name} не разобран как выдача: {other:?}"),
    }
}

pub fn law_id(path: &str) -> DocId {
    DocId::parse_law(path).unwrap()
}

pub fn ymd(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

/// Страница выдачи из эталонного ответа `doc_ajax`.
pub fn fixture_page(section: Section, page: u32, name: &str) -> SearchPage {
    match parse::interpret_ajax(section, page, &fixture(name)) {
        AjaxOutcome::Page(p) => p,
        other => panic!("эталон {name} не разобран как выдача: {other:?}"),
    }
}

/// Акт из эталонной страницы `regular_doc_T13cdsfA411P.html`.
pub fn fixture_decision() -> Decision {
    let id = DocId::parse("T13cdsfA411P").unwrap();
    parse::parse_decision(
        Section::Regular,
        &id,
        &fixture("regular_doc_T13cdsfA411P.html"),
    )
    .unwrap()
}

pub fn id(s: &str) -> DocId {
    DocId::parse(s).unwrap()
}

fn prefix(section: Section) -> &'static str {
    match section {
        Section::Regular => "Reg",
        Section::Magistrate => "Mag",
        Section::Arbitral => "Arb",
        Section::Vsrf => "Vsr",
        Section::Law => "Law",
    }
}

/// Карточка с заданными заголовком и фрагментом; у законодательства `doc` —
/// путь акта.
pub fn card(section: Section, doc: &str, title: &str, snippet: &str) -> Card {
    let doc_id = DocId::parse_in(section, doc).unwrap();
    Card {
        url: doc_url(section, &doc_id),
        doc_id,
        section,
        sudact_title: title.to_string(),
        court: None,
        court_canonical: None,
        category: None,
        dispute: None,
        case_number: None,
        snippet: snippet.to_string(),
        law_part: None,
        title_date: parse_title_date(title),
    }
}

fn parse_title_date(title: &str) -> Option<NaiveDate> {
    sudact_mcp::domain::dates::first_date(title)
}

/// Синтетическая страница: `n` карточек с идентификаторами вида `RegP02C07xx`
/// (у законодательства — путь `kodeks/statia-p02-c07`).
pub fn page(section: Section, page: u32, n: usize, total: u64, has_next: bool) -> SearchPage {
    let cards = (0..n)
        .map(|i| {
            if section == Section::Law {
                let doc = format!("kodeks/statia-p{page:02}-c{i:02}");
                let mut c = card(section, &doc, "Кодекс", "фрагмент");
                c.law_part = Some(format!("Глава 1 › Статья {page}.{i}"));
                return c;
            }
            let doc = format!("{}P{page:02}C{i:02}xx", prefix(section));
            card(section, &doc, &format!("Решение по делу {doc}"), "фрагмент")
        })
        .collect();
    SearchPage {
        section,
        page,
        total: Some(TotalFound::exact(total)),
        cards,
        has_next,
        path: SearchPath::Ajax,
        relaxed_fallback: false,
    }
}

/// Подтверждённая пустая выдача.
pub fn empty(section: Section, page: u32) -> SearchPage {
    SearchPage {
        section,
        page,
        total: Some(TotalFound::ZERO),
        cards: Vec::new(),
        has_next: false,
        path: SearchPath::Ajax,
        relaxed_fallback: false,
    }
}

/// Выдача из `total` карточек, по 10 на страницу, для любой страницы.
pub fn paged(req: &SearchRequest, total: usize) -> SearchPage {
    let start = (req.page as usize - 1) * 10;
    let n = total.saturating_sub(start).min(10);
    page(
        req.section,
        req.page,
        n,
        total as u64,
        start + n < total && req.page < 50,
    )
}

pub fn quoted<T>(value: T, quote: &str) -> Quoted<T> {
    Quoted {
        value,
        quote: quote.to_string(),
    }
}

/// Синтетический акт.
pub fn decision(
    section: Section,
    doc: &str,
    title: &str,
    header: Header,
    related: Vec<RelatedDoc>,
) -> Decision {
    let text = "Шапка акта\nУСТАНОВИЛ:\nописание\nРЕШИЛ:\nитог".to_string();
    Decision {
        doc_id: id(doc),
        section,
        url: format!("https://sudact.ru/{}/doc/{doc}/", section.as_str()),
        sudact_title: title.to_string(),
        court: None,
        court_canonical: None,
        category: None,
        parts: parse::mark_parts(&text),
        text,
        header,
        related,
        links: PageLinks::default(),
        parser_version: PARSER_VERSION,
        law: None,
    }
}

pub fn related(section: Section, doc: &str, title: &str) -> RelatedDoc {
    RelatedDoc {
        doc_id: id(doc),
        section,
        title: title.to_string(),
        url: format!("https://sudact.ru/{}/doc/{doc}/", section.as_str()),
    }
}

/// Ответы автодополнения судов по (раздел, ввод).
type CourtMap = HashMap<(Section, String), Vec<String>>;

type SearchFn = dyn Fn(&SearchRequest) -> Result<SearchPage, UpstreamError> + Send + Sync;

/// Подделка источника.
pub struct FakeUpstream {
    search: Box<SearchFn>,
    /// Акты по (раздел, doc_id); нет записи — «нет такой страницы».
    pub decisions: Mutex<HashMap<(Section, String), Result<Decision, UpstreamError>>>,
    /// Ответ автодополнения статьи для любого ввода.
    pub articles: Mutex<Result<Vec<String>, UpstreamError>>,
    /// Автодополнение судов по (раздел, ввод); `None` — у подделки его нет
    /// (название уходит в фильтр как есть), незнакомый ввод — пустой список.
    pub courts: Mutex<Option<CourtMap>>,
    pub court_calls: Mutex<Vec<(Section, String)>>,
    /// Страницы судьи по номеру.
    pub judge_pages: Mutex<HashMap<u32, SearchPage>>,
    /// Задержка ответа поиска по разделу.
    pub delays: Mutex<HashMap<Section, Duration>>,
    /// Задержка ответа акта.
    pub decision_delay: Mutex<Option<Duration>>,
    pub search_calls: Mutex<Vec<SearchRequest>>,
    pub decision_calls: Mutex<Vec<DocRef>>,
    pub article_calls: Mutex<Vec<(Section, String)>>,
    pub judge_calls: Mutex<Vec<u32>>,
}

impl FakeUpstream {
    pub fn new(
        search: impl Fn(&SearchRequest) -> Result<SearchPage, UpstreamError> + Send + Sync + 'static,
    ) -> Arc<FakeUpstream> {
        Arc::new(FakeUpstream {
            search: Box::new(search),
            decisions: Mutex::new(HashMap::new()),
            articles: Mutex::new(Ok(Vec::new())),
            courts: Mutex::new(None),
            court_calls: Mutex::new(Vec::new()),
            judge_pages: Mutex::new(HashMap::new()),
            delays: Mutex::new(HashMap::new()),
            decision_delay: Mutex::new(None),
            search_calls: Mutex::new(Vec::new()),
            decision_calls: Mutex::new(Vec::new()),
            article_calls: Mutex::new(Vec::new()),
            judge_calls: Mutex::new(Vec::new()),
        })
    }

    /// Пустая выдача во всех разделах.
    pub fn empty() -> Arc<FakeUpstream> {
        FakeUpstream::new(|r| Ok(empty(r.section, r.page)))
    }

    pub fn with_decision(&self, d: Decision) {
        self.decisions
            .lock()
            .unwrap()
            .insert((d.section, d.doc_id.as_str().to_string()), Ok(d));
    }

    pub fn with_decision_error(&self, section: Section, doc: &str, e: UpstreamError) {
        self.decisions
            .lock()
            .unwrap()
            .insert((section, doc.to_string()), Err(e));
    }

    pub fn with_articles(&self, v: &[&str]) {
        *self.articles.lock().unwrap() = Ok(v.iter().map(|s| s.to_string()).collect());
    }

    /// Включает автодополнение судов и задаёт ответ на ввод `term` в разделе.
    pub fn with_courts(&self, section: Section, term: &str, v: &[&str]) {
        self.courts
            .lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .insert(
                (section, term.to_string()),
                v.iter().map(|s| s.to_string()).collect(),
            );
    }

    pub fn court_calls(&self) -> Vec<(Section, String)> {
        self.court_calls.lock().unwrap().clone()
    }

    pub fn with_delay(&self, section: Section, d: Duration) {
        self.delays.lock().unwrap().insert(section, d);
    }

    pub fn searches(&self) -> Vec<SearchRequest> {
        self.search_calls.lock().unwrap().clone()
    }

    pub fn searched_sections(&self) -> Vec<Section> {
        let mut v: Vec<Section> = self.searches().iter().map(|r| r.section).collect();
        v.sort();
        v.dedup();
        v
    }

    pub fn pages_of(&self, section: Section) -> Vec<u32> {
        self.searches()
            .iter()
            .filter(|r| r.section == section)
            .map(|r| r.page)
            .collect()
    }

    pub fn decision_refs(&self) -> Vec<DocRef> {
        self.decision_calls.lock().unwrap().clone()
    }

    pub fn article_count(&self) -> usize {
        self.article_calls.lock().unwrap().len()
    }
}

#[async_trait]
impl Upstream for FakeUpstream {
    async fn search(
        &self,
        req: &SearchRequest,
        _prio: Priority,
    ) -> Result<SearchPage, UpstreamError> {
        self.search_calls.lock().unwrap().push(req.clone());
        let delay = self.delays.lock().unwrap().get(&req.section).copied();
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }
        (self.search)(req)
    }

    async fn decision(&self, doc: &DocRef, _prio: Priority) -> Result<Decision, UpstreamError> {
        self.decision_calls.lock().unwrap().push(doc.clone());
        let delay = *self.decision_delay.lock().unwrap();
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }
        self.decisions
            .lock()
            .unwrap()
            .get(&(doc.section, doc.doc_id.as_str().to_string()))
            .cloned()
            .unwrap_or(Err(UpstreamError::NotFound))
    }

    async fn article_variants(
        &self,
        section: Section,
        term: &str,
    ) -> Result<Vec<String>, UpstreamError> {
        self.article_calls
            .lock()
            .unwrap()
            .push((section, term.to_string()));
        self.articles.lock().unwrap().clone()
    }

    async fn court_variants(
        &self,
        section: Section,
        term: &str,
    ) -> Result<Option<Vec<String>>, UpstreamError> {
        self.court_calls
            .lock()
            .unwrap()
            .push((section, term.to_string()));
        Ok(self.courts.lock().unwrap().as_ref().map(|m| {
            m.get(&(section, term.to_string()))
                .cloned()
                .unwrap_or_default()
        }))
    }

    async fn judge_variants(
        &self,
        _section: Section,
        _term: &str,
        _area: Option<&str>,
        _court: Option<&str>,
    ) -> Result<Vec<String>, UpstreamError> {
        Ok(Vec::new())
    }

    async fn judge_page(
        &self,
        judge: &EntityRef,
        page: u32,
        _prio: Priority,
    ) -> Result<SearchPage, UpstreamError> {
        self.judge_calls.lock().unwrap().push(page);
        self.judge_pages
            .lock()
            .unwrap()
            .get(&page)
            .cloned()
            .ok_or(UpstreamError::NotFound)
            .map(|mut p| {
                p.section = judge.section;
                p.path = SearchPath::JudgePage;
                p.total = None;
                p
            })
    }

    async fn court_page(
        &self,
        _court: &EntityRef,
        _prio: Priority,
    ) -> Result<CourtPage, UpstreamError> {
        Err(UpstreamError::NotFound)
    }
}

pub fn memory_store() -> Store {
    Store::open(None, StoreConfig::default()).unwrap()
}

pub fn config(profile: Profile) -> ServicesConfig {
    ServicesConfig {
        profile,
        ..ServicesConfig::default()
    }
}

pub fn services_with(fake: &Arc<FakeUpstream>, cfg: ServicesConfig, store: Store) -> Services {
    let upstream: Arc<dyn Upstream> = fake.clone();
    Services::new(ServicesDeps {
        cfg,
        upstream,
        source: None,
        store,
        dicts: Arc::new(Dicts::embedded().clone()),
        jobs_summary: None,
        job_rows: None,
    })
}

pub fn services(fake: &Arc<FakeUpstream>, profile: Profile) -> Services {
    services_with(fake, config(profile), memory_store())
}

pub fn token() -> CancellationToken {
    CancellationToken::new()
}

pub fn header_with(
    case_number: Option<&str>,
    resolutive: Option<NaiveDate>,
    full: Option<NaiveDate>,
    court: Option<&str>,
) -> Header {
    Header {
        court: court.map(|c| quoted(c.to_string(), c)),
        case_number: case_number.map(|n| quoted(n.to_string(), &format!("Дело № {n}"))),
        act_kind: None,
        date_resolutive: resolutive.map(|d| quoted(d, "дата объявления")),
        date_full: full.map(|d| quoted(d, "дата изготовления")),
    }
}
