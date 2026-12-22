//! `sudact_get_decision`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::domain::{DocId, Header, LawNav, PageLinks, RelatedDoc, Section};

/// Режим чтения акта.
///
/// По умолчанию — `operative`: шапка и резолютивная часть, без мотивировки.
/// Полный текст — только по явному `view=full` и окнами (`offset`,
/// `max_chars`): полный акт в контексте модели дорог, а целиком его можно
/// получить ресурсом `sudact://act/{section}/{doc_id}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum View {
    /// Текст с `offset`, не больше `max_chars`.
    Full,
    /// Шапка: первые строки до описательной части.
    Head,
    /// Шапка и резолютивная часть (по умолчанию).
    #[default]
    Operative,
}

/// Параметры `sudact_get_decision`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionInput {
    /// Ссылка на акт sudact или его `doc_id`.
    pub url_or_id: String,
    /// Раздел, если передан только `doc_id`; без него разделы перебираются.
    #[serde(default)]
    pub section: Option<Section>,
    /// Режим чтения: по умолчанию `operative` (шапка и резолютивная часть).
    #[serde(default)]
    pub view: Option<View>,
    /// Смещение в символах для `view=full` или начало поиска с `find`.
    #[serde(default)]
    pub offset: Option<usize>,
    /// Не больше символов текста для `view=full`: по умолчанию 30 000.
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// Найти в тексте: вернуть фрагменты вокруг совпадений (до 10) вместо текста.
    #[serde(default)]
    pub find: Option<String>,
    /// Требовать границы слов по краям искомой фразы (включая заголовки оглавления).
    #[serde(default)]
    pub whole_word: bool,
}

/// Фрагмент вокруг совпадения.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TextFragment {
    /// Смещение начала фрагмента в символах.
    pub offset: usize,
    pub text: String,
    /// Начало первого учтённого совпадения в символах от начала акта.
    pub match_offset: usize,
    /// Число неперекрывающихся совпадений в этом окне с начала поиска.
    pub match_count: usize,
}

/// Пропуск в тексте ответа: символы акта `[start, end)` не показаны, на их
/// месте — «[…]» (описательная часть в режиме `operative`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TextGap {
    /// Первый пропущенный символ: с него читается пропуск (`view=full`, `offset`).
    pub start: usize,
    /// Первый символ после пропуска.
    pub end: usize,
}

/// Ответ `sudact_get_decision`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionOutput {
    pub source: String,
    pub doc_id: DocId,
    pub section: Section,
    /// Открытая постоянная ссылка.
    pub url: String,
    /// Заголовок сайта. Не реквизиты.
    pub sudact_title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub court: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub court_canonical: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Реквизиты из шапки с дословными цитатами.
    pub header: Header,
    /// Длина текста акта в символах.
    pub char_count: usize,
    pub view: View,
    /// Смещение возвращённого текста или начало поиска при заданном `find`.
    pub offset: usize,
    /// Текст (для `full`, `head`, `operative`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Пропуск внутри `text` (`operative`: описательная часть между шапкой
    /// и резолютивом). Тогда `text` — символы `[offset, gap.start)`, «[…]» и
    /// символы с `gap.end`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<TextGap>,
    /// Смещение продолжения текста либо первого ещё не показанного совпадения `find`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    /// Фрагменты (если задан `find`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fragments: Vec<TextFragment>,
    /// Блок «документы по делу» со страницы акта. В regular и magistrate это
    /// акты региона с тем же номером, в том числе других судов и других дел.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<RelatedDoc>,
    /// Страницы суда, судей и участников.
    pub links: PageLinks,
    /// Навигация страницы законодательства (только `section = law`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub law: Option<LawNav>,
    /// Акт взят из кэша без обращения к сайту.
    pub from_cache: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(default)]
    pub truncated: bool,
}
