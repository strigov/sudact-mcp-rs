//! Состояние источника для `sudact_status` и `/readyz` (architecture.md, 13).
//!
//! Ни одно поле не содержит параметров запросов, их хэшей или адресов.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Serialize;

use super::breaker::BreakerStatus;
use crate::domain::SearchPath;

/// Очередь запросов.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct QueueStatus {
    /// Ждут места в диалоговой полосе.
    pub interactive_waiting: usize,
    /// Ждут места в фоновой полосе.
    pub background_waiting: usize,
    /// Запросов в работе.
    pub in_flight: usize,
    pub max_connections: usize,
}

/// Счётчики запросов.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RequestStats {
    /// Текущие сутки по UTC, `ГГГГ-ММ-ДД`.
    pub date: String,
    /// Отправлено за текущие сутки.
    pub today: u32,
    /// Суточный потолок.
    pub daily_cap: u32,
    /// Отправлено с момента запуска.
    pub total_since_start: u64,
}

/// Состояние доступа к sudact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct UpstreamStatus {
    pub breaker: BreakerStatus,
    pub queue: QueueStatus,
    pub requests: RequestStats,
    /// Последний класс ответа по виду запроса (`doc_ajax`, `doc`, `judge`, `court`,
    /// `autocomplete`, `landing`, `sync`): класс (`ok`, `empty`, `pending`,
    /// `incomplete`, `landing`, `blocked`, `mismatch`), код HTTP (`http_404`)
    /// или сбой сети (`network`, `timeout`).
    pub last_class: BTreeMap<String, String>,
    /// Путь поиска последней полученной выдачи: `ajax` или `sync`.
    pub search_path: SearchPath,
    /// Текст последней ошибки, без параметров запроса.
    pub last_error: Option<String>,
}
