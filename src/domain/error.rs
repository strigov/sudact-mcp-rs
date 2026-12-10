//! Ошибки: классы ответа sudact, ошибки доступа к источнику, ошибки инструментов.

use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Класс ответа сайта (architecture.md, 5.3). Результатом считаются только `Ok` и `Empty`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResponseClass {
    /// Есть карточки выдачи или текст акта.
    Ok,
    /// Поиск завершён, «Документы не найдены», карточек нет.
    Empty,
    /// Срок ожидания истёк, статус всё ещё `new`.
    Incomplete,
    /// Вместо выдачи — страница раздела с лентой свежих актов.
    Landing,
    /// HTML вместо JSON на `doc_ajax` (капча), ответы 403 и 429.
    Blocked,
    /// Ответ 200, но ожидаемой структуры нет.
    Mismatch,
    /// Сайт отклонил параметры поиска сообщением формы («Произошла ошибка: …»).
    Rejected,
}

impl ResponseClass {
    pub fn as_str(self) -> &'static str {
        match self {
            ResponseClass::Ok => "ok",
            ResponseClass::Empty => "empty",
            ResponseClass::Incomplete => "incomplete",
            ResponseClass::Landing => "landing",
            ResponseClass::Blocked => "blocked",
            ResponseClass::Mismatch => "mismatch",
            ResponseClass::Rejected => "rejected",
        }
    }
}

/// Полоса приоритета очереди запросов к sudact (architecture.md, 5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    /// Диалоговые инструменты: поиск, чтение акта.
    Interactive,
    /// Сбор выборки: получает запросы, только когда диалоговая полоса пуста.
    Background,
}

/// Ошибка обращения к sudact. Никогда не превращается в пустой результат.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpstreamError {
    /// Поиск не успел (статус `new` до конца ожидания) или запрос превысил тайм-аут.
    #[error("sudact не успел ответить: {0}")]
    Timeout(String),
    /// Сеть, 5xx после повторов, лента вместо выдачи, разомкнутый выключатель.
    #[error("sudact недоступен: {reason}")]
    Unavailable {
        reason: String,
        /// Через сколько имеет смысл повторить (если известно).
        retry_after: Option<Duration>,
    },
    /// Капча, 403, 429: очередь остановлена.
    #[error("sudact ограничил доступ, повтор не раньше чем через {retry_after:?}")]
    Blocked { retry_after: Duration },
    /// Ответ без ожидаемой структуры.
    #[error("разбор страницы sudact не удался (версия разбора {parser_version}): {detail}")]
    Mismatch { parser_version: u32, detail: String },
    /// Страница не существует (404).
    #[error("на sudact нет такой страницы")]
    NotFound,
    /// Исчерпан суточный потолок или бюджет задания.
    #[error("исчерпан лимит запросов к sudact: {0}")]
    BudgetExceeded(String),
    /// Вызов отменён клиентом.
    #[error("запрос отменён")]
    Cancelled,
    /// Сайт отклонил параметры поиска сообщением формы (текст сайта). Сбоем
    /// источника не считается: ошибка во вводе.
    #[error("sudact отклонил параметры поиска: {0}")]
    Rejected(String),
}

impl UpstreamError {
    /// Класс ответа для журнала и состояния источника.
    pub fn class(&self) -> Option<ResponseClass> {
        match self {
            UpstreamError::Timeout(_) => Some(ResponseClass::Incomplete),
            UpstreamError::Blocked { .. } => Some(ResponseClass::Blocked),
            UpstreamError::Mismatch { .. } => Some(ResponseClass::Mismatch),
            UpstreamError::Rejected(_) => Some(ResponseClass::Rejected),
            _ => None,
        }
    }
}

/// Код ошибки инструмента (architecture.md, 8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidArgument,
    UnknownFilterValue,
    NotFound,
    UpstreamTimeout,
    UpstreamUnavailable,
    UpstreamBlocked,
    ParserMismatch,
    JobNotFound,
    BudgetExceeded,
    Internal,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidArgument => "invalid_argument",
            ErrorCode::UnknownFilterValue => "unknown_filter_value",
            ErrorCode::NotFound => "not_found",
            ErrorCode::UpstreamTimeout => "upstream_timeout",
            ErrorCode::UpstreamUnavailable => "upstream_unavailable",
            ErrorCode::UpstreamBlocked => "upstream_blocked",
            ErrorCode::ParserMismatch => "parser_mismatch",
            ErrorCode::JobNotFound => "job_not_found",
            ErrorCode::BudgetExceeded => "budget_exceeded",
            ErrorCode::Internal => "internal",
        }
    }
}

/// Ошибка, которую инструмент возвращает как результат с `isError`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
#[error("{code:?}: {message}")]
pub struct ToolError {
    pub code: ErrorCode,
    /// Что случилось — по-русски, для модели.
    pub message: String,
    /// Что делать дальше.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Близкие значения (для `unknown_filter_value`) и т. п.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<String>,
    /// Через сколько секунд имеет смысл повторить (для `upstream_blocked`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
}

/// Фраза для всех ошибок источника: сбой не означает отсутствия практики.
pub const NOT_ABSENCE: &str = "Источник временно недоступен; это не означает отсутствия практики.";

impl ToolError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        ToolError {
            code,
            message: message.into(),
            action: None,
            suggestions: Vec::new(),
            retry_after_secs: None,
        }
    }
    pub fn with_action(mut self, action: impl Into<String>) -> Self {
        self.action = Some(action.into());
        self
    }
    pub fn with_suggestions(mut self, s: Vec<String>) -> Self {
        self.suggestions = s;
        self
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        ToolError::new(ErrorCode::InvalidArgument, message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        ToolError::new(ErrorCode::Internal, message)
    }
}

impl From<UpstreamError> for ToolError {
    fn from(e: UpstreamError) -> Self {
        match e {
            UpstreamError::Timeout(what) => ToolError::new(
                ErrorCode::UpstreamTimeout,
                format!("Поиск на sudact не успел завершиться ({what}). Это не пустой результат."),
            )
            .with_action("Повторите вызов через минуту или сузьте запрос."),
            UpstreamError::Unavailable {
                reason,
                retry_after,
            } => ToolError {
                retry_after_secs: retry_after.map(|d| d.as_secs()),
                ..ToolError::new(
                    ErrorCode::UpstreamUnavailable,
                    format!("sudact недоступен: {reason}. {NOT_ABSENCE}"),
                )
                .with_action("Повторите позже; продолжайте по другим источникам.")
            },
            UpstreamError::Blocked { retry_after } => ToolError {
                retry_after_secs: Some(retry_after.as_secs()),
                ..ToolError::new(
                    ErrorCode::UpstreamBlocked,
                    format!(
                        "sudact ограничил доступ (капча или отказ). {NOT_ABSENCE} Запросы приостановлены примерно на {} мин.",
                        retry_after.as_secs().div_ceil(60)
                    ),
                )
                .with_action("Не повторяйте сейчас; продолжайте по другим источникам.")
            },
            UpstreamError::Mismatch {
                parser_version,
                detail,
            } => ToolError::new(
                ErrorCode::ParserMismatch,
                format!(
                    "Страница sudact не совпала с ожидаемой вёрсткой (версия разбора {parser_version}): {detail}. {NOT_ABSENCE}"
                ),
            )
            .with_action("Сообщите владельцу сервера; результат этого вызова не означает, что актов нет."),
            UpstreamError::NotFound => {
                ToolError::new(ErrorCode::NotFound, "В sudact нет такой страницы.")
            }
            UpstreamError::BudgetExceeded(what) => ToolError::new(
                ErrorCode::BudgetExceeded,
                format!("Исчерпан лимит запросов к sudact: {what}."),
            )
            .with_action("Повторите завтра или уменьшите объём работы."),
            UpstreamError::Cancelled => ToolError::new(ErrorCode::Internal, "Вызов отменён."),
            // Единственный известный отказ — название суда не из списка сайта.
            UpstreamError::Rejected(msg) if fold_lower(&msg).contains("суд") => ToolError::new(
                ErrorCode::UnknownFilterValue,
                format!("court: sudact отклонил название суда («{msg}»). Это не пустой результат."),
            )
            .with_action(
                "Возьмите точное название из sudact_find_court и передайте его в court без изменений.",
            ),
            UpstreamError::Rejected(msg) => ToolError::new(
                ErrorCode::InvalidArgument,
                format!("sudact отклонил параметры поиска: «{msg}». Это не пустой результат."),
            )
            .with_action("Проверьте значения фильтров и повторите."),
        }
    }
}

fn fold_lower(s: &str) -> String {
    s.to_lowercase().replace('ё', "е")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_court_is_unknown_filter_value() {
        let e: ToolError = UpstreamError::Rejected("Вы выбрали несуществующий суд".into()).into();
        assert_eq!(e.code, ErrorCode::UnknownFilterValue);
        assert!(e.message.contains("несуществующий суд"));
        let e: ToolError = UpstreamError::Rejected("Неверная дата".into()).into();
        assert_eq!(e.code, ErrorCode::InvalidArgument);
    }

    #[test]
    fn upstream_errors_never_look_empty() {
        let e: ToolError = UpstreamError::Timeout("doc_ajax".into()).into();
        assert_eq!(e.code, ErrorCode::UpstreamTimeout);
        assert!(e.message.contains("не пустой результат"));
        let e: ToolError = UpstreamError::Blocked {
            retry_after: Duration::from_secs(900),
        }
        .into();
        assert_eq!(e.retry_after_secs, Some(900));
        assert!(e.message.contains("не означает отсутствия"));
    }

    #[test]
    fn codes_serialize_snake_case() {
        assert_eq!(
            serde_json::to_string(&ErrorCode::UnknownFilterValue).unwrap(),
            "\"unknown_filter_value\""
        );
        assert_eq!(ErrorCode::UpstreamBlocked.as_str(), "upstream_blocked");
    }
}
