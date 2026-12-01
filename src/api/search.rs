//! `sudact_search` и `sudact_find_candidates`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{CompanionHint, Scope, SectionStatus, SkippedSection};
use crate::domain::{Card, SearchPath, Section, ToolError};

/// Параметры `sudact_search` (architecture.md, 8.3).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchInput {
    /// Текст запроса: 2–4 слова. Поиск буквальный.
    #[serde(default)]
    pub query: Option<String>,
    /// `all` (практические разделы) или один раздел.
    #[serde(default)]
    pub scope: Option<Scope>,
    /// Статья закона: «333 ГК», «ст. 159 УК РФ». Приводится к каноническому виду сайта.
    #[serde(default)]
    pub article: Option<String>,
    /// Номер дела или документа.
    #[serde(default)]
    pub case_number: Option<String>,
    /// Начало окна дат: `ГГГГ-ММ-ДД` или `ДД.ММ.ГГГГ`.
    #[serde(default)]
    pub date_from: Option<String>,
    /// Конец окна дат: `ГГГГ-ММ-ДД` или `ДД.ММ.ГГГГ`.
    #[serde(default)]
    pub date_to: Option<String>,
    /// Регион (у арбитража — судебный округ) по названию из `sudact_list_filters`.
    #[serde(default)]
    pub area: Option<String>,
    /// Точное название суда (см. `sudact_find_court`).
    #[serde(default)]
    pub court: Option<String>,
    /// Фамилия судьи либо ссылка на страницу судьи sudact.
    #[serde(default)]
    pub judge: Option<String>,
    /// Инстанция: первая инстанция, апелляция, кассация, надзор, пересмотр.
    #[serde(default)]
    pub instance: Option<String>,
    /// Результатов на раздел: по умолчанию 10, не больше 50.
    #[serde(default)]
    pub limit: Option<u32>,
    /// Курсор продолжения из предыдущего ответа.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// Выдача одного раздела.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SectionResult {
    pub section: Section,
    pub status: SectionStatus,
    /// Число найденного по запросу (если сайт его сообщил).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_found: Option<u64>,
    /// `true`, если сайт сообщил «более N».
    #[serde(default)]
    pub total_is_lower_bound: bool,
    pub path: SearchPath,
    /// Даты в заголовках карточек выходят за запрошенное окно: сайт мог проигнорировать фильтр дат.
    #[serde(default)]
    pub date_filter_suspect: bool,
    /// Сайт ничего не нашёл по точному запросу и показал выдачу по ослабленному
    /// запросу; эти карточки в `results` не включаются.
    #[serde(default)]
    pub relaxed_fallback: bool,
    /// Ошибка раздела (`status = error`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ToolError>,
    pub results: Vec<Card>,
}

/// Ответ `sudact_search`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SearchOutput {
    /// Всегда `sudact`.
    pub source: String,
    /// Всегда `raw_snippet`: фрагменты — сырой текст, не пересказ.
    pub evidence: String,
    /// Статья закона в каноническом виде сайта, если задана.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub article: Option<String>,
    /// Автодополнение дало несколько вариантов статьи: поиск не выполнялся, выберите один.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub article_variants: Vec<String>,
    pub sections: Vec<SectionResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections_skipped: Vec<SkippedSection>,
    /// Примечания только об этом вызове: что проигнорировано, усечено, подозрительно.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Подсказки при пустой выдаче (сервер сам ничего не переписывает).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub companion_hint: Option<CompanionHint>,
    /// Курсор следующих страниц, если они есть.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Ответ усечён по потолку размера.
    #[serde(default)]
    pub truncated: bool,
}

/// Параметры `sudact_find_candidates` (architecture.md, 9.6).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindCandidatesInput {
    /// От 1 до 8 формулировок (каждая — 2–4 слова, как в резолютивной части).
    pub queries: Vec<String>,
    #[serde(default)]
    pub scope: Option<Scope>,
    #[serde(default)]
    pub article: Option<String>,
    #[serde(default)]
    pub date_from: Option<String>,
    #[serde(default)]
    pub date_to: Option<String>,
    #[serde(default)]
    pub area: Option<String>,
    #[serde(default)]
    pub court: Option<String>,
    #[serde(default)]
    pub instance: Option<String>,
    /// Карточек на формулировку и раздел: по умолчанию 20, не больше 50.
    #[serde(default)]
    pub per_query_limit: Option<u32>,
}

/// Кандидат: акт, найденный одной или несколькими формулировками.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Candidate {
    #[serde(flatten)]
    pub card: Card,
    /// Сколькими формулировками найден.
    pub hit_count: u32,
    /// Какие формулировки сработали (номера из `queries`, с 0).
    pub matched_queries: Vec<u32>,
}

/// Сводка по одной формулировке.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QueryStat {
    pub index: u32,
    pub query: String,
    /// По разделам: статус и число найденного.
    pub sections: Vec<QuerySectionStat>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QuerySectionStat {
    pub section: Section,
    pub status: SectionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_found: Option<u64>,
    #[serde(default)]
    pub total_is_lower_bound: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ToolError>,
}

/// Ответ `sudact_find_candidates`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FindCandidatesOutput {
    pub source: String,
    pub evidence: String,
    /// Кандидаты по убыванию `hit_count`.
    pub candidates: Vec<Candidate>,
    pub per_query: Vec<QueryStat>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections_skipped: Vec<SkippedSection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Сколько запросов к sudact потребовал вызов.
    pub requests_used: u32,
    #[serde(default)]
    pub truncated: bool,
}
