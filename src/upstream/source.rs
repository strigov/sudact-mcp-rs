//! Типаж `Upstream`: через него `services` и `sampling` видят источник
//! (architecture.md, 4). В тестах его заменяет подделка.
//!
//! Контракт зафиксирован заранее: менять сигнатуры нельзя, только добавлять
//! методы со значением по умолчанию.

use async_trait::async_trait;

use crate::domain::article::{article_term, exact_variant, is_site_form};
use crate::domain::court_name::{
    CourtPick, court_terms, court_without_place, pick_by_words, pick_court,
};
use crate::domain::{
    AjaxOutcome, CourtPage, Decision, DocRef, EntityRef, Priority, SearchPage, SearchRequest,
    Section, UpstreamError,
};

/// Чистая функция разбора ответа адреса поиска: `(раздел, страница, тело ответа)`.
/// Слой доступа получает её при создании — так `upstream` не зависит от `parse`.
pub type AjaxInterpreter = fn(Section, u32, &str) -> AjaxOutcome;

/// Источник актов: разобранные результаты, ошибки — только типизированные.
/// Ни один метод не превращает сбой в пустой результат.
#[async_trait]
pub trait Upstream: Send + Sync + 'static {
    /// Одна страница выдачи поиска.
    async fn search(
        &self,
        req: &SearchRequest,
        prio: Priority,
    ) -> Result<SearchPage, UpstreamError>;

    /// Акт целиком (через кэш документов, если он есть).
    async fn decision(&self, doc: &DocRef, prio: Priority) -> Result<Decision, UpstreamError>;

    /// Канонические варианты статьи закона из автодополнения сайта
    /// («333 ГК» → «Статья 333. Уменьшение неустойки(ГК РФ)»).
    async fn article_variants(
        &self,
        section: Section,
        term: &str,
    ) -> Result<Vec<String>, UpstreamError>;

    /// Варианты фамилии судьи из автодополнения сайта.
    async fn judge_variants(
        &self,
        section: Section,
        term: &str,
        area: Option<&str>,
        court: Option<&str>,
    ) -> Result<Vec<String>, UpstreamError>;

    /// Точные названия суда из автодополнения сайта (`/autocomplete/<раздел>/court/`):
    /// «9 ААС» → «9 ААС (Девятый арбитражный апелляционный суд)». Фильтр суда сайт
    /// принимает только в таком виде. `None` — у источника нет автодополнения
    /// судов (так по умолчанию, например у подделок в тестах): название уходит
    /// в фильтр как есть.
    async fn court_variants(
        &self,
        _section: Section,
        _term: &str,
    ) -> Result<Option<Vec<String>>, UpstreamError> {
        Ok(None)
    }

    /// Страница списка актов судьи (`/раздел/judge/<id>/?page=N`) — открытый адрес.
    async fn judge_page(
        &self,
        judge: &EntityRef,
        page: u32,
        prio: Priority,
    ) -> Result<SearchPage, UpstreamError>;

    /// Страница суда: судьи и свежие акты.
    async fn court_page(
        &self,
        court: &EntityRef,
        prio: Priority,
    ) -> Result<CourtPage, UpstreamError>;
}

/// Варианты статьи через автодополнение сайта. Запись, которую оно не понимает
/// («ч. 1 ст. 12.8 КоАП РФ»), сначала приводится к его виду («12.8 КОАП»);
/// остальные уходят как есть. Статья с тем же номером и кодексом — единственный
/// вариант: на «14 ГК» сайт отвечает десятью.
pub async fn article_options(
    upstream: &dyn Upstream,
    section: Section,
    article: &str,
) -> Result<Vec<String>, UpstreamError> {
    let term = article_term(article).map(|t| t.term);
    let mut asks: Vec<&str> = Vec::with_capacity(2);
    if !is_site_form(article) {
        asks.extend(term.as_deref());
    }
    asks.push(article);
    let mut variants = Vec::new();
    for ask in asks {
        variants = upstream.article_variants(section, ask).await?;
        if !variants.is_empty() {
            break;
        }
    }
    Ok(match exact_variant(article, &variants) {
        Some(one) => vec![one],
        None => variants,
    })
}

/// Точное название суда в разделе через автодополнение сайта: сайт принимает
/// в фильтре только его, на остальное отвечает «Вы выбрали несуществующий суд».
/// Пробует формы ввода из [`court_terms`] по очереди, пока что-то не найдётся.
/// Источник без автодополнения судов — название как есть.
pub async fn exact_court(
    upstream: &dyn Upstream,
    section: Section,
    court: &str,
) -> Result<CourtPick, UpstreamError> {
    let mut pick = CourtPick::NotFound;
    for term in court_terms(court) {
        let Some(variants) = upstream.court_variants(section, &term).await? else {
            return Ok(CourtPick::Found(court.trim().to_string()));
        };
        pick = pick_court(&term, &variants);
        if pick != CourtPick::NotFound {
            break;
        }
    }
    if pick == CourtPick::NotFound
        && let Some(short) = court_without_place(court)
        && let Some(variants) = upstream.court_variants(section, &short).await?
    {
        pick = pick_by_words(court, &variants);
    }
    Ok(pick)
}
