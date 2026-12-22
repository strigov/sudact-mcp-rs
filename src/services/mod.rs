//! Сценарии диалоговых инструментов: поиск, акт, дело, суды, фильтры,
//! кандидаты, состояние, методика, выгрузка актов файлами (architecture.md,
//! 4 и 8).
//!
//! Сигнатуры методов [`Services`] — контракт для слоя `mcp`. Сценарии видят
//! источник только через типаж [`Upstream`]: в работе это [`SudactSource`], в
//! тестах — подделка.
//!
//! Общие правила:
//!
//! - сбой источника никогда не превращается в пустой результат
//!   (architecture.md, 5.3, цель 3): раздел со сбоем получает `status = error`,
//!   а если сбой у всех опрошенных разделов — вызов возвращает ошибку;
//! - сценарий укладывается в срок диалога с запасом ([`common::Clock`]): то,
//!   что не успело, отмечается ошибкой `upstream_timeout`, а успевшее
//!   возвращается — слой MCP по своему сроку бросает будущее целиком;
//! - сведения о запросе нигде не сохраняются и не пишутся в журнал: в журнале
//!   только инструмент, число разделов и время (architecture.md, 12.3, 13).

mod candidates;
mod case;
mod common;
mod courts;
mod decision;
mod export;
pub mod markdown;
mod search;
pub mod source;
mod status;

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use tokio_util::sync::CancellationToken;

use crate::api::*;
use crate::assets::{Profile, TOOL_NAMES};
use crate::domain::{Dicts, DocId, Section, ToolError};
use crate::store::Store;
use crate::upstream::Upstream;

pub(crate) use common::trim_card;
pub use source::SudactSource;

/// Настройки сценариев.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServicesConfig {
    /// Профиль совместной работы: область поиска по умолчанию и `companion_hint`.
    pub profile: Profile,
    /// Включённые инструменты (для `sudact_status`).
    pub tools: Vec<String>,
    /// Срок ответа диалогового инструмента (60 с, architecture.md, 11).
    pub deadline: Duration,
    /// Доставка `sudact_export`: папка на диске (stdio) или ссылки (HTTP).
    pub export: crate::export::ExportConfig,
}

impl Default for ServicesConfig {
    fn default() -> Self {
        ServicesConfig {
            profile: Profile::None,
            tools: TOOL_NAMES.iter().map(|s| s.to_string()).collect(),
            deadline: Duration::from_secs(60),
            export: crate::export::ExportConfig::default(),
        }
    }
}

/// Сводка заданий сбора выборки для `sudact_status` (её даёт `sampling`).
pub type JobsSummaryFn =
    Arc<dyn Fn() -> BoxFuture<'static, Option<serde_json::Value>> + Send + Sync>;

/// Строки задания выборки для `sudact_export` (их даёт `sampling`):
/// номер задания и предел числа строк.
pub type JobRowsFn =
    Arc<dyn Fn(String, u32) -> BoxFuture<'static, Result<JobRows, ToolError>> + Send + Sync>;

/// Зависимости сценариев.
pub struct ServicesDeps {
    pub cfg: ServicesConfig,
    /// Источник актов: в работе — [`SudactSource`], в тестах — подделка.
    pub upstream: Arc<dyn Upstream>,
    /// Тот же источник, если он рабочий: чтение акта только из кэша
    /// (`from_cache`) и состояние доступа к sudact для `sudact_status`.
    pub source: Option<SudactSource>,
    pub store: Store,
    pub dicts: Arc<Dicts>,
    pub jobs_summary: Option<JobsSummaryFn>,
    /// Строки заданий для выгрузки по `job_id`; без них — `job_not_found`.
    pub job_rows: Option<JobRowsFn>,
}

/// Общее состояние сценариев.
pub(crate) struct Inner {
    pub cfg: ServicesConfig,
    pub upstream: Arc<dyn Upstream>,
    pub source: Option<SudactSource>,
    pub store: Store,
    pub dicts: Arc<Dicts>,
    pub jobs_summary: Option<JobsSummaryFn>,
    pub job_rows: Option<JobRowsFn>,
}

/// Фасад сценариев. Дёшево клонируется (внутри `Arc`).
#[derive(Clone)]
pub struct Services {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Services {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Services")
            .field("cfg", &self.inner.cfg)
            .finish_non_exhaustive()
    }
}

/// Запись журнала о вызове: только инструмент, исход и время.
fn log_call<T>(tool: &'static str, started: std::time::Instant, r: &Result<T, ToolError>) {
    let outcome = match r {
        Ok(_) => "ok",
        Err(e) => e.code.as_str(),
    };
    tracing::debug!(
        tool,
        outcome,
        elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "сценарий"
    );
}

impl Services {
    pub fn new(deps: ServicesDeps) -> Services {
        Services {
            inner: Arc::new(Inner {
                cfg: deps.cfg,
                upstream: deps.upstream,
                source: deps.source,
                store: deps.store,
                dicts: deps.dicts,
                jobs_summary: deps.jobs_summary,
                job_rows: deps.job_rows,
            }),
        }
    }

    /// `sudact_search`.
    pub async fn search(
        &self,
        input: SearchInput,
        cancel: CancellationToken,
    ) -> Result<SearchOutput, ToolError> {
        self.search_within(input, None, cancel).await
    }

    /// `sudact_search`, ответ которого обязан уместиться в `room` символов:
    /// карточек на раздел берётся не больше, чем поместится, и `next_cursor`
    /// ведёт ровно к следующей.
    pub async fn search_within(
        &self,
        input: SearchInput,
        room: Option<usize>,
        cancel: CancellationToken,
    ) -> Result<SearchOutput, ToolError> {
        let started = std::time::Instant::now();
        let r = search::run(&self.inner, input, room, cancel).await;
        log_call("sudact_search", started, &r);
        r
    }

    /// `sudact_get_decision`.
    pub async fn get_decision(
        &self,
        input: DecisionInput,
        cancel: CancellationToken,
    ) -> Result<DecisionOutput, ToolError> {
        let started = std::time::Instant::now();
        let r = decision::run(&self.inner, input, cancel).await;
        log_call("sudact_get_decision", started, &r);
        r
    }

    /// Ресурс `sudact://act/{section}/{doc_id}`: акт целиком в Markdown
    /// ([`markdown::act_markdown`], [`ActText::Full`](markdown::ActText::Full)).
    /// Акт берётся тем же путём, что у `sudact_get_decision`: сначала кэш, затем
    /// сайт; действует срок диалога. В журнал идёт только исход и время, без
    /// идентификатора акта.
    pub async fn act_resource(
        &self,
        section: Section,
        doc_id: DocId,
        cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        let started = std::time::Instant::now();
        let r = decision::act_markdown(&self.inner, section, doc_id, cancel).await;
        log_call("resource_act", started, &r);
        r
    }

    /// `sudact_export`: акты файлами — папкой на диске или ссылками.
    pub async fn export(
        &self,
        input: ExportInput,
        cancel: CancellationToken,
    ) -> Result<ExportOutput, ToolError> {
        let started = std::time::Instant::now();
        let r = export::run(&self.inner, input, cancel).await;
        log_call("sudact_export", started, &r);
        r
    }

    /// `sudact_find_case`.
    pub async fn find_case(
        &self,
        input: FindCaseInput,
        cancel: CancellationToken,
    ) -> Result<FindCaseOutput, ToolError> {
        let started = std::time::Instant::now();
        let r = case::run(&self.inner, input, cancel).await;
        log_call("sudact_find_case", started, &r);
        r
    }

    /// `sudact_find_court`.
    pub async fn find_court(
        &self,
        input: FindCourtInput,
        cancel: CancellationToken,
    ) -> Result<FindCourtOutput, ToolError> {
        let started = std::time::Instant::now();
        let r = courts::find_court(&self.inner, input, cancel).await;
        log_call("sudact_find_court", started, &r);
        r
    }

    /// `sudact_list_filters` (без обращений к сайту).
    pub fn list_filters(&self, input: ListFiltersInput) -> Result<ListFiltersOutput, ToolError> {
        courts::list_filters(&self.inner.dicts, input)
    }

    /// `sudact_find_candidates`.
    pub async fn find_candidates(
        &self,
        input: FindCandidatesInput,
        cancel: CancellationToken,
    ) -> Result<FindCandidatesOutput, ToolError> {
        let started = std::time::Instant::now();
        let r = candidates::run(&self.inner, input, cancel).await;
        log_call("sudact_find_candidates", started, &r);
        r
    }

    /// `sudact_guide` (без обращений к сайту).
    pub fn guide(&self, input: GuideInput) -> Result<GuideOutput, ToolError> {
        status::guide(input)
    }

    /// `sudact_status`.
    pub async fn status(&self) -> Result<StatusOutput, ToolError> {
        status::status(&self.inner).await
    }
}
