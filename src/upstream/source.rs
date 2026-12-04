//! Типаж `Upstream`: через него `services` и `sampling` видят источник
//! (architecture.md, 4). В тестах его заменяет подделка.
//!
//! Контракт зафиксирован заранее: менять сигнатуры нельзя, только добавлять
//! методы со значением по умолчанию.

use async_trait::async_trait;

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
