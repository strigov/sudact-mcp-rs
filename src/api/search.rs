//! `sudact_search` и `sudact_find_candidates`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use std::collections::BTreeMap;

use super::{CompanionHint, Proceeding, Scope, SectionStatus, SkippedSection};
use crate::domain::{Card, DocId, SearchPath, Section, ToolError};

/// Параметры `sudact_search`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchInput {
    /// Текст запроса: 2–4 слова; в акте должны быть все. От шести значимых
    /// слов поиск не выполняется.
    #[serde(default)]
    pub query: Option<String>,
    /// `all` (практические разделы) или один раздел.
    #[serde(default)]
    pub scope: Option<Scope>,
    /// Статья закона: «333 ГК», «ст. 159 УК РФ». Приводится к каноническому виду сайта.
    /// Отбирает акты, где статья упомянута, а не дела по этой статье.
    #[serde(default)]
    pub article: Option<String>,
    /// Вид производства: отбор по категории дела из карточки.
    #[serde(default)]
    pub proceeding: Option<Proceeding>,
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
    /// Название суда. Сервер приводит его к точному виду сайта через автодополнение
    /// судов («9 ААС» → «9 ААС (Девятый арбитражный апелляционный суд)»); не найден
    /// или неоднозначен — `unknown_filter_value` (см. `sudact_find_court`).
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
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<u32>,
    /// Курсор продолжения из предыдущего ответа.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// Акт из серии однотипных: тот же суд и почти тот же фрагмент, что у
/// показанной карточки.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Twin {
    pub doc_id: DocId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub case_number: Option<String>,
}

/// Серия однотипных актов: показана одна карточка, остальные перечислены.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Series {
    /// Показанная карточка серии.
    pub doc_id: DocId,
    /// Остальные акты серии; в `limit` не входят.
    pub twins: Vec<Twin>,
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
    /// Первые карточки выдачи по ослабленному запросу — не результат поиска,
    /// а образец того, что сайт предлагает взамен.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relaxed_preview: Vec<Card>,
    /// Сколько карточек просмотрено при отборе по `proceeding` (`total_found`
    /// считается до отбора).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scanned: Option<u32>,
    /// Категории карточек, отсеянных по `proceeding`, и их число.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rejected: BTreeMap<String, u32>,
    /// Ошибка раздела (`status = error`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ToolError>,
    pub results: Vec<Card>,
    /// Серии однотипных актов среди `results`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub series: Vec<Series>,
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
    /// Вид производства, по которому отобраны карточки.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proceeding: Option<Proceeding>,
    pub sections: Vec<SectionResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections_skipped: Vec<SkippedSection>,
    /// Примечания только об этом вызове: что проигнорировано, усечено, подозрительно.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Предупреждения о запросе, выводятся первыми: что сервер убрал из
    /// `query`, чем запрос нарушает правило длины, почему выдача может быть не
    /// по теме.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
    /// Пустая выдача: тот же вызов с одной правкой, от самой вероятной.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next_steps: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub companion_hint: Option<CompanionHint>,
    /// Курсор следующих страниц, если они есть.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Ответ усечён по потолку размера.
    #[serde(default)]
    pub truncated: bool,
}

/// Параметры `sudact_find_candidates`.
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
    /// Число запрошенных страниц выдачи, включая неуспешные попытки получить страницу.
    pub requests_used: u32,
    #[serde(default)]
    pub truncated: bool,
}
