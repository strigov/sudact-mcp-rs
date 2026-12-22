//! Рабочая реализация типажа [`Upstream`]: клиент sudact, кэш страниц выдачи
//! в памяти, кэш актов в SQLite, справочник судов (architecture.md, 5, 6, 7).
//!
//! - **Страницы выдачи** живут только в памяти процесса ([`moka`]) 30 минут:
//!   на диск выдачи обычного поиска не попадают (architecture.md, 7, решение 3).
//!   Кэшируются только успешно полученные страницы, ошибки — никогда.
//! - **Акты** хранятся в SQLite сырым HTML и при каждом чтении разбираются
//!   текущей версией разбора: исправление разбора не требует обращений к сайту
//!   (architecture.md, 6). Если сохранённая страница больше не разбирается, акт
//!   считается отсутствующим в кэше и перечитывается с сайта.
//! - **Суды**, встреченные в выдачах и на страницах актов, записываются в
//!   справочник; сбой записи не мешает ответу.
//! - **Автодополнение** статей, фамилий судей и судов — в памяти на сутки.
//! - Одновременные чтения одного акта или страницы делят запрос и разбор.
//!   Суды учитываются один раз за полученную страницу.
//!
//! В журнал попадают только раздел, вид страницы, класс ответа и попадание в
//! кэш — ни параметров запроса, ни их хэшей (architecture.md, 12.3, 13).

use std::hash::Hash;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use moka::future::Cache;
use tokio_util::sync::CancellationToken;

use crate::domain::{
    CourtPage, Decision, DocId, DocRef, EntityKind, EntityRef, PARSER_VERSION, Priority,
    ResponseClass, SearchPage, SearchRequest, Section, UpstreamError,
};
use crate::parse;
use crate::store::{CourtSighting, Store};
use crate::upstream::{AutocompleteKind, Flights, PageTarget, SudactClient, Upstream};

/// Срок жизни ответов автодополнения в памяти.
const AUTOCOMPLETE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Предел числа страниц выдачи в памяти (≈ 10–20 КБ каждая).
const PAGE_CACHE_CAPACITY: u64 = 2_000;

/// Предел числа ответов автодополнения в памяти.
const AUTOCOMPLETE_CAPACITY: u64 = 2_000;

/// Предел числа актов, о которых известен раздел.
const SECTIONS_CAPACITY: u64 = 20_000;

/// Пауза, о которой сообщается при капче, если выключатель не назвал срок
/// (architecture.md, 5.5: первая блокировка — 15 минут).
const BLOCK_FALLBACK: Duration = Duration::from_secs(15 * 60);

/// Источник актов поверх [`SudactClient`]. Дёшево клонируется: кэши и клиент общие.
#[derive(Clone)]
pub struct SudactSource {
    client: SudactClient,
    store: Store,
    /// Только незавершённые чтения, общий результат и признак попадания в SQLite.
    decisions: Arc<Flights<(Arc<Decision>, bool)>>,
    /// Страницы выдачи и списков судьи: ключ — хэш раздела и параметров.
    pages: Cache<String, SearchPage>,
    /// Раздел акта, встреченного в выдаче: `doc_id` без раздела читается сразу
    /// в нём, а не перебором разделов. Только в памяти, как и сама выдача.
    sections: Cache<String, Section>,
    /// Варианты статей: ключ — раздел и нормализованный ввод.
    articles: Cache<(Section, String), Vec<String>>,
    /// Варианты фамилий судей: ключ — раздел, ввод, регион и суд.
    judges: Cache<(Section, String, String, String), Vec<String>>,
    /// Варианты названий судов: ключ — раздел и нормализованный ввод.
    courts: Cache<(Section, String), Vec<String>>,
}

impl std::fmt::Debug for SudactSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SudactSource")
            .field("pages_cached", &self.pages.entry_count())
            .finish_non_exhaustive()
    }
}

/// Ввод автодополнения для ключа кэша: нижний регистр, схлопнутые пробелы.
fn term_key(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// При промахе только один вызов выполняет `load`. Ошибку получают все
/// ожидающие, но в кэш она не попадает. Ключ в журнал не передаётся.
async fn cached<K, V>(
    cache: &Cache<K, V>,
    key: K,
    section: Section,
    kind: &'static str,
    load: impl Future<Output = Result<V, UpstreamError>>,
) -> Result<V, UpstreamError>
where
    K: Eq + Hash + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    let entry = cache
        .entry(key)
        .or_try_insert_with(load)
        .await
        .map_err(Arc::unwrap_or_clone)?;
    if !entry.is_fresh() {
        tracing::debug!(
            section = section.as_str(),
            cache = "hit",
            kind,
            "ответ из памяти"
        );
    }
    Ok(entry.into_value())
}

impl SudactSource {
    /// `page_cache_ttl` — срок жизни страниц выдачи в памяти (по умолчанию 30 минут).
    pub fn new(client: SudactClient, store: Store, page_cache_ttl: Duration) -> SudactSource {
        SudactSource {
            client,
            store,
            decisions: Arc::new(Flights::new()),
            pages: Cache::builder()
                .max_capacity(PAGE_CACHE_CAPACITY)
                .time_to_live(page_cache_ttl)
                .build(),
            sections: Cache::builder()
                .max_capacity(SECTIONS_CAPACITY)
                .time_to_live(AUTOCOMPLETE_TTL)
                .build(),
            articles: Cache::builder()
                .max_capacity(AUTOCOMPLETE_CAPACITY)
                .time_to_live(AUTOCOMPLETE_TTL)
                .build(),
            judges: Cache::builder()
                .max_capacity(AUTOCOMPLETE_CAPACITY)
                .time_to_live(AUTOCOMPLETE_TTL)
                .build(),
            courts: Cache::builder()
                .max_capacity(AUTOCOMPLETE_CAPACITY)
                .time_to_live(AUTOCOMPLETE_TTL)
                .build(),
        }
    }

    /// Клиент sudact (состояние источника для `sudact_status`).
    pub fn client(&self) -> &SudactClient {
        &self.client
    }

    /// Акт только из кэша документов, без обращения к сайту. Сохранённая
    /// страница разбирается текущей версией разбора; если она больше не
    /// разбирается (в том числе оказалась чужой страницей законодательства) —
    /// `None` (акт будет перечитан с сайта).
    pub async fn decision_cached(&self, doc: &DocRef) -> Option<Decision> {
        let cached = match self.store.get_document(doc).await {
            Ok(Some(c)) => c,
            Ok(None) => return None,
            Err(e) => {
                tracing::warn!(error = %e, section = doc.section.as_str(), "кэш актов не прочитан");
                return None;
            }
        };
        match parse::parse_decision(doc.section, &doc.doc_id, &cached.html) {
            Ok(d) => {
                tracing::debug!(
                    section = doc.section.as_str(),
                    cache = "hit",
                    stored_parser_version = cached.parser_version,
                    "акт из кэша"
                );
                Some(d)
            }
            Err(_) => {
                tracing::info!(
                    section = doc.section.as_str(),
                    stored_parser_version = cached.parser_version,
                    "акт из кэша не разобран текущей версией разбора: перечитывается с сайта"
                );
                None
            }
        }
    }

    /// Чтение вместе с источником результата. Даже при отключённом кэше
    /// незавершённая загрузка общая. Ключ включает и раздел, и весь путь.
    pub(super) async fn decision_with_origin(
        &self,
        doc: &DocRef,
        prio: Priority,
    ) -> Result<(Decision, bool), UpstreamError> {
        let key = doc.url();
        if prio == Priority::Background {
            if let Some(d) = self.decision_cached(doc).await {
                self.sections
                    .insert(doc.doc_id.as_str().to_string(), doc.section)
                    .await;
                return Ok((d, true));
            }
            // Такой же акт уже читается: ждать нечего, результат будет общий.
            if !self.decisions.running(&key) {
                self.client
                    .yield_to_dialogue(prio, &CancellationToken::new())
                    .await?;
            }
        }
        let (decision, from_cache) = self
            .decisions
            .run(&key, &CancellationToken::new(), || async {
                if let Some(d) = self.decision_cached(doc).await {
                    return Ok((Arc::new(d), true));
                }
                let html = self.page_html(&PageTarget::Doc(doc.clone()), prio).await?;
                let d = self.decision_from_html(doc, html).await?;
                Ok((Arc::new(d), false))
            })
            .await?;
        // И без постоянного кэша актов повторное чтение по `doc_id` пойдёт
        // сразу в нужный раздел.
        self.sections
            .insert(doc.doc_id.as_str().to_string(), doc.section)
            .await;
        Ok((Arc::unwrap_or_clone(decision), from_cache))
    }

    /// Капча вместо страницы: блокировка источника. Срок — из выключателя,
    /// который `report_failure(Blocked)` размыкает на растущий срок; если
    /// выключатель срока не назвал — 15 минут.
    fn blocked(&self) -> UpstreamError {
        self.client.report_failure(ResponseClass::Blocked);
        let retry_after = self
            .client
            .status()
            .breaker
            .seconds_until_close
            .filter(|s| *s > 0)
            .map(Duration::from_secs)
            .unwrap_or(BLOCK_FALLBACK);
        UpstreamError::Blocked { retry_after }
    }

    /// Сбой разбора полученной страницы: учитывается выключателем.
    fn mismatch(&self, e: parse::ParseError) -> UpstreamError {
        self.client.report_failure(ResponseClass::Mismatch);
        e.into()
    }

    /// HTML страницы с проверкой на капчу.
    async fn page_html(
        &self,
        target: &PageTarget,
        prio: Priority,
    ) -> Result<String, UpstreamError> {
        let html = self
            .client
            .fetch_html(target, prio, &CancellationToken::new())
            .await?;
        if parse::is_captcha_page(&html) {
            return Err(self.blocked());
        }
        Ok(html)
    }

    /// Фоновый запрос страницы выдачи уступает диалогу; страница из памяти —
    /// без ожидания.
    async fn yield_unless_cached(&self, key: &str, prio: Priority) -> Result<(), UpstreamError> {
        if prio == Priority::Background && self.pages.get(key).await.is_none() {
            self.client
                .yield_to_dialogue(prio, &CancellationToken::new())
                .await?;
        }
        Ok(())
    }

    /// Раздел, в выдаче которого недавно встречался акт.
    pub(super) async fn known_section(&self, id: &DocId) -> Option<Section> {
        self.sections.get(id.as_str()).await
    }

    /// Записывает разделы актов и суды из карточек страницы. Сбой записи
    /// судов — только в журнал.
    async fn record_cards(&self, page: &SearchPage) {
        for c in &page.cards {
            self.sections
                .insert(c.doc_id.as_str().to_string(), c.section)
                .await;
        }
        let sightings: Vec<CourtSighting> = page
            .cards
            .iter()
            .filter_map(|c| c.court_canonical.as_deref())
            .filter(|c| !c.trim().is_empty())
            .map(|c| CourtSighting::new(c, None))
            .collect();
        self.record(page.section, sightings).await;
    }

    async fn record(&self, section: Section, sightings: Vec<CourtSighting>) {
        if sightings.is_empty() {
            return;
        }
        if let Err(e) = self.store.record_courts(section, sightings).await {
            tracing::warn!(error = %e, section = section.as_str(), "справочник судов не обновлён");
        }
    }

    /// Разбор полученной страницы акта: капча, разбор, кэш, суд. Чужая страница
    /// законодательства (канонический адрес — другой путь: сайт переадресовал
    /// несуществующий путь на другой узел) — «не найдено», а не сбой
    /// выключателя: сайт ответил исправно.
    async fn decision_from_html(
        &self,
        doc: &DocRef,
        html: String,
    ) -> Result<Decision, UpstreamError> {
        let d = match parse::parse_decision(doc.section, &doc.doc_id, &html) {
            Ok(d) => d,
            Err(e) if e.foreign && doc.section == Section::Law => {
                tracing::info!(
                    section = doc.section.as_str(),
                    "страница законодательства другого пути: путь не найден"
                );
                return Err(UpstreamError::NotFound);
            }
            Err(e) => return Err(self.mismatch(e)),
        };
        self.client.report_success();
        if let Err(e) = self.store.put_document(doc, &html, PARSER_VERSION).await {
            tracing::warn!(error = %e, section = doc.section.as_str(), "акт не сохранён в кэш");
        }
        if let Some(name) = d
            .court_canonical
            .as_deref()
            .filter(|n| !n.trim().is_empty())
        {
            let court_id = d
                .links
                .court
                .as_ref()
                .filter(|l| l.target.kind == EntityKind::Court && l.target.section == doc.section)
                .map(|l| l.target.id.clone());
            self.record(doc.section, vec![CourtSighting::new(name, court_id)])
                .await;
        }
        Ok(d)
    }

    /// Получение и разбор автодополнения с учётом исхода выключателем.
    async fn autocomplete(
        &self,
        section: Section,
        kind: AutocompleteKind,
        term: &str,
        extra: &[(String, String)],
    ) -> Result<Vec<String>, UpstreamError> {
        let body = self
            .client
            .autocomplete(
                section,
                kind,
                term,
                extra,
                Priority::Interactive,
                &CancellationToken::new(),
            )
            .await?;
        match parse::parse_autocomplete(&body) {
            Ok(v) => {
                self.client.report_success();
                Ok(v)
            }
            Err(_) if parse::is_captcha_page(&body) => Err(self.blocked()),
            Err(e) => Err(self.mismatch(e)),
        }
    }
}

#[async_trait]
impl Upstream for SudactSource {
    async fn search(
        &self,
        req: &SearchRequest,
        prio: Priority,
    ) -> Result<SearchPage, UpstreamError> {
        let key = req.cache_key();
        // Такая же страница уже запрошена: ждать нечего, результат будет общий.
        if !self.client.search_running(&key) {
            self.yield_unless_cached(&key, prio).await?;
        }
        cached(&self.pages, key, req.section, "выдача", async {
            let page = self
                .client
                .search_page(req, prio, &CancellationToken::new())
                .await?;
            self.record_cards(&page).await;
            Ok(page)
        })
        .await
    }

    async fn decision(&self, doc: &DocRef, prio: Priority) -> Result<Decision, UpstreamError> {
        self.decision_with_origin(doc, prio).await.map(|(d, _)| d)
    }

    async fn article_variants(
        &self,
        section: Section,
        term: &str,
    ) -> Result<Vec<String>, UpstreamError> {
        cached(
            &self.articles,
            (section, term_key(term)),
            section,
            "автодополнение статьи",
            self.autocomplete(section, AutocompleteKind::Article, term, &[]),
        )
        .await
    }

    async fn judge_variants(
        &self,
        section: Section,
        term: &str,
        area: Option<&str>,
        court: Option<&str>,
    ) -> Result<Vec<String>, UpstreamError> {
        let key = (
            section,
            term_key(term),
            area.map(term_key).unwrap_or_default(),
            court.map(term_key).unwrap_or_default(),
        );
        cached(
            &self.judges,
            key,
            section,
            "автодополнение судьи",
            async {
                let mut extra: Vec<(String, String)> = Vec::new();
                for (kind, value) in [
                    (crate::domain::FilterKind::Area, area),
                    (crate::domain::FilterKind::Court, court),
                ] {
                    if let Some(v) = value.map(str::trim).filter(|v| !v.is_empty())
                        && section.supports(kind)
                    {
                        extra.push((section.param_name(kind), v.to_string()));
                    }
                }
                self.autocomplete(section, AutocompleteKind::Judge, term, &extra)
                    .await
            },
        )
        .await
    }

    async fn court_variants(
        &self,
        section: Section,
        term: &str,
    ) -> Result<Option<Vec<String>>, UpstreamError> {
        cached(
            &self.courts,
            (section, term_key(term)),
            section,
            "автодополнение суда",
            self.autocomplete(section, AutocompleteKind::Court, term, &[]),
        )
        .await
        .map(Some)
    }

    async fn judge_page(
        &self,
        judge: &EntityRef,
        page: u32,
        prio: Priority,
    ) -> Result<SearchPage, UpstreamError> {
        let page = page.max(1);
        let key = format!(
            "judge/{}/{}/{page}",
            judge.section.as_str(),
            judge.id.as_str()
        );
        self.yield_unless_cached(&key, prio).await?;
        cached(
            &self.pages,
            key,
            judge.section,
            "страница судьи",
            async {
                let target = PageTarget::Judge {
                    judge: judge.clone(),
                    page,
                };
                let html = self.page_html(&target, prio).await?;
                let found = parse::parse_judge_page(judge.section, page, &html)
                    .map_err(|e| self.mismatch(e))?;
                self.client.report_success();
                self.record_cards(&found).await;
                Ok(found)
            },
        )
        .await
    }

    async fn court_page(
        &self,
        court: &EntityRef,
        prio: Priority,
    ) -> Result<CourtPage, UpstreamError> {
        let html = self
            .page_html(&PageTarget::Court(court.clone()), prio)
            .await?;
        let found = parse::parse_court_page(court.section, &html).map_err(|e| self.mismatch(e))?;
        self.client.report_success();
        if court.kind == EntityKind::Court {
            self.record(
                court.section,
                vec![CourtSighting::new(
                    found.name.clone(),
                    Some(court.id.clone()),
                )],
            )
            .await;
        }
        Ok(found)
    }
}
