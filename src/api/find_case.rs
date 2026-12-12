//! `sudact_find_case`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{CompanionHint, Scope, SkippedSection};
use crate::domain::{Card, DocId, Header};

/// Параметры `sudact_find_case`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindCaseInput {
    /// Номер дела: `А60-5533/2025`, `2-12729/2025`. Кириллица и латиница равнозначны.
    pub case_number: String,
    /// Суд (для сверки реквизитов).
    #[serde(default)]
    pub court: Option<String>,
    /// Дата акта (для сверки реквизитов): `ГГГГ-ММ-ДД` или `ДД.ММ.ГГГГ`.
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub scope: Option<Scope>,
}

/// Как акт привязан к делу.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MatchedBy {
    /// Номер совпал в заголовке сайта.
    Title,
    /// Номер совпал во фрагменте выдачи.
    Snippet,
    /// Номер совпал в шапке текста.
    Header,
    /// Акт из блока «документы по делу» другого акта этого дела.
    Related,
}

/// Акт дела.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaseAct {
    #[serde(flatten)]
    pub card: Card,
    pub matched_by: MatchedBy,
    /// Реквизиты из шапки, если акт читался (для сверки суда и даты).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<Header>,
    /// Совпал ли акт по суду и дате с переданными реквизитами
    /// (дата сравнивается с обеими датами шапки, не с заголовком сайта).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requisite_match: Option<bool>,
    /// Из блока документов какого акта взят (для `matched_by = related`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub related_from: Option<DocId>,
}

/// Ответ `sudact_find_case`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FindCaseOutput {
    pub source: String,
    /// Номер дела в нормализованном виде.
    pub case_number: String,
    /// `found` или `not_found` («в sudact не найден» — не суждение о верности реквизитов).
    pub status: String,
    /// Акты дела по порядку.
    pub acts: Vec<CaseAct>,
    /// Акты с другим номером и непроверенные карточки (см. notes).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub similar_numbers: Vec<Card>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections_skipped: Vec<SkippedSection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub companion_hint: Option<CompanionHint>,
    /// Часть выдачи не проверена или список сокращён. Причины указаны в notes.
    #[serde(default)]
    pub truncated: bool,
}
