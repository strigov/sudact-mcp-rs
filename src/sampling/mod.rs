//! Сбор выборки: план, дробление, отбор, веса, отчёт, задание (architecture.md, 9).
//!
//! ЗАГЛУШКА ФАСАДА. Сигнатуры методов — контракт для слоя `mcp` и команды
//! `jobs`; реализация и конструктор пишутся во второй волне. Менять сигнатуры нельзя.

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::api::*;
use crate::domain::ToolError;

/// Фасад заданий сбора выборки. Дёшево клонируется.
#[derive(Clone)]
pub struct Sampler {
    #[allow(dead_code)]
    inner: Arc<()>,
}

#[allow(unused_variables)]
impl Sampler {
    /// `sudact_sample_start`: план (`dry_run`) или запуск задания в фоне.
    pub async fn start(
        &self,
        input: SampleStartInput,
        cancel: CancellationToken,
    ) -> Result<SampleStartOutput, ToolError> {
        todo!("sampling: start")
    }

    /// `sudact_sample_status`.
    pub async fn status(&self, input: SampleStatusInput) -> Result<SampleStatusOutput, ToolError> {
        todo!("sampling: status")
    }

    /// `sudact_sample_rows`.
    pub async fn rows(&self, input: SampleRowsInput) -> Result<SampleRowsOutput, ToolError> {
        todo!("sampling: rows")
    }

    /// Отмена задания (команда `jobs cancel`; задачи MCP).
    pub async fn cancel(&self, job_id: &str) -> Result<SampleStatusOutput, ToolError> {
        todo!("sampling: cancel")
    }

    /// Удаление задания целиком (команда `jobs delete`).
    pub async fn delete(&self, job_id: &str) -> Result<(), ToolError> {
        todo!("sampling: delete")
    }

    /// Все задания без отчётов (команда `jobs list`).
    pub async fn list(&self) -> Result<Vec<SampleStatusOutput>, ToolError> {
        todo!("sampling: list")
    }
}
