//! Разбор HTML и JSON sudact в структуры `domain`. Чистые функции, без сети.
//!
//! Правила (architecture.md, 6):
//! - разбор страниц — на CSS-селекторах (`scraper`); регулярные выражения — только
//!   для текста акта (шапка, части текста);
//! - у каждой функции есть инварианты: у карточки выдачи — ссылка
//!   `/раздел/doc/идентификатор/` того же раздела (у законодательства —
//!   `/law/<путь>/`), у акта — заголовок и непустой текст (у страницы
//!   законодательства — текст или оглавление). Нарушение — [`ParseError`]
//!   (класс `mismatch`), а не пустой результат;
//! - текст со страниц сайта — недоверенные данные: в сообщения об ошибках разбора
//!   он не переносится, только описание того, какой структуры не оказалось.

pub mod ajax;
pub mod autocomplete;
pub mod decision;
pub mod forms;
pub mod header;
pub mod law;
pub mod listing;
pub mod parts;
pub mod results;
pub mod text;

mod links;

pub use ajax::{interpret_ajax, interpret_sync, parse_total_found};
pub use autocomplete::parse_autocomplete;
pub use decision::{is_captcha_page, parse_decision};
pub use forms::{is_landing_feed, parse_form_dicts};
pub use header::extract_header;
pub use listing::{parse_court_page, parse_judge_page};
pub use parts::{
    Fragment, find_fragments, head, mark_parts, operative, slice_chars, trim_operative,
};
pub use results::{ResultsList, parse_results_html};

use crate::domain::{PARSER_VERSION, UpstreamError};

/// Страница не совпала с ожидаемой вёрсткой. Слой доступа превращает её
/// в [`UpstreamError::Mismatch`] с номером версии разбора.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{detail}")]
pub struct ParseError {
    /// Чего не оказалось на странице — по-русски, без текста со страницы.
    pub detail: String,
    /// Пришла исправная страница, но другого узла: канонический адрес страницы
    /// законодательства ведёт на другой путь. Значит, запрошенного пути на
    /// сайте нет: слой доступа отвечает «не найдено», а не сбоем разбора.
    pub foreign: bool,
}

impl ParseError {
    pub(crate) fn new(detail: impl Into<String>) -> Self {
        ParseError {
            detail: detail.into(),
            foreign: false,
        }
    }

    /// Чужая страница: другой узел законодательства (поле `foreign`).
    pub(crate) fn foreign(detail: impl Into<String>) -> Self {
        ParseError {
            foreign: true,
            ..ParseError::new(detail)
        }
    }
}

impl From<ParseError> for UpstreamError {
    fn from(e: ParseError) -> Self {
        UpstreamError::Mismatch {
            parser_version: PARSER_VERSION,
            detail: e.detail,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_error_becomes_mismatch() {
        let e: UpstreamError = ParseError::new("нет заголовка").into();
        assert_eq!(
            e,
            UpstreamError::Mismatch {
                parser_version: PARSER_VERSION,
                detail: "нет заголовка".into()
            }
        );
        assert_eq!(ParseError::new("x").to_string(), "x");
        assert!(!ParseError::new("x").foreign);
        assert!(ParseError::foreign("x").foreign);
    }
}
