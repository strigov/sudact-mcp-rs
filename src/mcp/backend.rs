//! Источник ответов инструментов.
//!
//! Обработчик MCP обращается к сценариям только через типаж [`Backend`]. В
//! работе его реализуют фасады `Services` и `Sampler` ([`Facades`]); в тестах
//! протокола — подделка, чтобы проверять путь вызова без сети и без хранилища.

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::MAX_RESPONSE_CHARS;
use crate::api::*;
use crate::domain::{DocId, Section, ToolError};
use crate::sampling::Sampler;
use crate::services::Services;

/// Сценарии, которые вызывает слой MCP. Сигнатуры повторяют фасады
/// `Services` и `Sampler`.
///
/// Токен отмены, переданный в метод, отменяется, когда клиент отменил вызов
/// или истёк срок диалога. Долгую работу, которая должна пережить вызов
/// (задание сбора выборки), к этому токену привязывать нельзя.
#[async_trait]
pub trait Backend: Send + Sync + 'static {
    async fn search(
        &self,
        input: SearchInput,
        cancel: CancellationToken,
    ) -> Result<SearchOutput, ToolError>;

    async fn get_decision(
        &self,
        input: DecisionInput,
        cancel: CancellationToken,
    ) -> Result<DecisionOutput, ToolError>;

    async fn find_case(
        &self,
        input: FindCaseInput,
        cancel: CancellationToken,
    ) -> Result<FindCaseOutput, ToolError>;

    async fn find_court(
        &self,
        input: FindCourtInput,
        cancel: CancellationToken,
    ) -> Result<FindCourtOutput, ToolError>;

    /// Без обращений к сайту.
    fn list_filters(&self, input: ListFiltersInput) -> Result<ListFiltersOutput, ToolError>;

    /// `sudact_export`: акты файлами (папка или ссылки).
    async fn export(
        &self,
        input: ExportInput,
        cancel: CancellationToken,
    ) -> Result<ExportOutput, ToolError>;

    async fn find_candidates(
        &self,
        input: FindCandidatesInput,
        cancel: CancellationToken,
    ) -> Result<FindCandidatesOutput, ToolError>;

    async fn sample_start(
        &self,
        input: SampleStartInput,
        cancel: CancellationToken,
    ) -> Result<SampleStartOutput, ToolError>;

    async fn sample_status(
        &self,
        input: SampleStatusInput,
    ) -> Result<SampleStatusOutput, ToolError>;

    async fn sample_rows(&self, input: SampleRowsInput) -> Result<SampleRowsOutput, ToolError>;

    async fn status(&self) -> Result<StatusOutput, ToolError>;

    /// Без обращений к сайту.
    fn guide(&self, input: GuideInput) -> Result<GuideOutput, ToolError>;

    /// Ресурс `sudact://act/{section}/{doc_id}`: акт целиком в Markdown.
    async fn act_resource(
        &self,
        section: Section,
        doc_id: DocId,
        cancel: CancellationToken,
    ) -> Result<String, ToolError>;
}

/// Рабочая реализация: фасады сценариев и сбора выборки.
#[derive(Clone)]
pub struct Facades {
    pub services: Services,
    pub sampler: Sampler,
}

#[async_trait]
impl Backend for Facades {
    async fn search(
        &self,
        input: SearchInput,
        cancel: CancellationToken,
    ) -> Result<SearchOutput, ToolError> {
        self.services
            .search_within(input, Some(MAX_RESPONSE_CHARS), cancel)
            .await
    }

    async fn get_decision(
        &self,
        input: DecisionInput,
        cancel: CancellationToken,
    ) -> Result<DecisionOutput, ToolError> {
        self.services.get_decision(input, cancel).await
    }

    async fn find_case(
        &self,
        input: FindCaseInput,
        cancel: CancellationToken,
    ) -> Result<FindCaseOutput, ToolError> {
        self.services.find_case(input, cancel).await
    }

    async fn find_court(
        &self,
        input: FindCourtInput,
        cancel: CancellationToken,
    ) -> Result<FindCourtOutput, ToolError> {
        self.services.find_court(input, cancel).await
    }

    fn list_filters(&self, input: ListFiltersInput) -> Result<ListFiltersOutput, ToolError> {
        self.services.list_filters(input)
    }

    async fn export(
        &self,
        input: ExportInput,
        cancel: CancellationToken,
    ) -> Result<ExportOutput, ToolError> {
        self.services.export(input, cancel).await
    }

    async fn find_candidates(
        &self,
        input: FindCandidatesInput,
        cancel: CancellationToken,
    ) -> Result<FindCandidatesOutput, ToolError> {
        self.services.find_candidates(input, cancel).await
    }

    async fn sample_start(
        &self,
        input: SampleStartInput,
        cancel: CancellationToken,
    ) -> Result<SampleStartOutput, ToolError> {
        self.sampler.start(input, cancel).await
    }

    async fn sample_status(
        &self,
        input: SampleStatusInput,
    ) -> Result<SampleStatusOutput, ToolError> {
        self.sampler.status(input).await
    }

    async fn sample_rows(&self, input: SampleRowsInput) -> Result<SampleRowsOutput, ToolError> {
        self.sampler.rows(input).await
    }

    async fn status(&self) -> Result<StatusOutput, ToolError> {
        self.services.status().await
    }

    fn guide(&self, input: GuideInput) -> Result<GuideOutput, ToolError> {
        self.services.guide(input)
    }

    async fn act_resource(
        &self,
        section: Section,
        doc_id: DocId,
        cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        self.services.act_resource(section, doc_id, cancel).await
    }
}
