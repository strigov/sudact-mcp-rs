//! Сценарии диалоговых инструментов: поиск, акт, дело, суды, фильтры,
//! кандидаты, состояние, методика (architecture.md, 4 и 8).
//!
//! ЗАГЛУШКА ФАСАДА. Сигнатуры методов — контракт для слоя `mcp`; реализация и
//! конструктор пишутся во второй волне. Менять сигнатуры методов нельзя.

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::api::*;
use crate::domain::ToolError;

/// Фасад сценариев. Дёшево клонируется (внутри `Arc`).
#[derive(Clone)]
pub struct Services {
    #[allow(dead_code)]
    inner: Arc<()>,
}

#[allow(unused_variables)]
impl Services {
    /// `sudact_search`.
    pub async fn search(
        &self,
        input: SearchInput,
        cancel: CancellationToken,
    ) -> Result<SearchOutput, ToolError> {
        todo!("services: search")
    }

    /// `sudact_get_decision`.
    pub async fn get_decision(
        &self,
        input: DecisionInput,
        cancel: CancellationToken,
    ) -> Result<DecisionOutput, ToolError> {
        todo!("services: get_decision")
    }

    /// `sudact_find_case`.
    pub async fn find_case(
        &self,
        input: FindCaseInput,
        cancel: CancellationToken,
    ) -> Result<FindCaseOutput, ToolError> {
        todo!("services: find_case")
    }

    /// `sudact_find_court`.
    pub async fn find_court(
        &self,
        input: FindCourtInput,
        cancel: CancellationToken,
    ) -> Result<FindCourtOutput, ToolError> {
        todo!("services: find_court")
    }

    /// `sudact_list_filters` (без обращений к сайту).
    pub fn list_filters(&self, input: ListFiltersInput) -> Result<ListFiltersOutput, ToolError> {
        todo!("services: list_filters")
    }

    /// `sudact_find_candidates`.
    pub async fn find_candidates(
        &self,
        input: FindCandidatesInput,
        cancel: CancellationToken,
    ) -> Result<FindCandidatesOutput, ToolError> {
        todo!("services: find_candidates")
    }

    /// `sudact_guide` (без обращений к сайту).
    pub fn guide(&self, input: GuideInput) -> Result<GuideOutput, ToolError> {
        todo!("services: guide")
    }

    /// `sudact_status`.
    pub async fn status(&self) -> Result<StatusOutput, ToolError> {
        todo!("services: status")
    }
}
