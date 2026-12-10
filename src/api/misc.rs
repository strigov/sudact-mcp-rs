//! `sudact_find_court`, `sudact_list_filters`, `sudact_guide`.
//! Ответ `sudact_status` собирается в `services` из состояний слоёв.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::domain::{DictEntry, EntityId, Section};

/// Параметры `sudact_find_court`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindCourtInput {
    /// Часть названия суда: «Никулинский», «Арбитражный суд Свердловской».
    pub name: String,
    #[serde(default)]
    pub section: Option<Section>,
    /// Регион — сужает поиск на сайте.
    #[serde(default)]
    pub area: Option<String>,
}

/// Откуда взято название суда.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CourtSource {
    /// Автодополнение sudact: ровно то название, которое сайт принимает в фильтре.
    Autocomplete,
    /// Накопленный справочник сервера.
    Directory,
    /// Выдача sudact по этому вызову.
    Site,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CourtCandidate {
    pub section: Section,
    /// Название суда. У `from: autocomplete` — точный вид фильтра `court`; прочие
    /// названия (из карточек) `sudact_search` сам приводит к нему автодополнением.
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub court_id: Option<EntityId>,
    /// Страница суда на sudact, если известна.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Сколько раз встречалось.
    pub seen: u64,
    pub from: CourtSource,
}

/// Ответ `sudact_find_court`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FindCourtOutput {
    pub courts: Vec<CourtCandidate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Ответ усечён по потолку размера.
    #[serde(default)]
    pub truncated: bool,
}

/// Параметры `sudact_list_filters`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListFiltersInput {
    pub section: Section,
}

/// Фильтр, который поддерживает раздел.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FilterInfo {
    /// Имя параметра инструмента (`area`, `instance`, …).
    pub param: String,
    /// Есть ли у фильтра справочник значений.
    pub has_values: bool,
}

/// Ответ `sudact_list_filters`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ListFiltersOutput {
    pub section: Section,
    pub filters: Vec<FilterInfo>,
    /// Регионы; у арбитража — судебные округа.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub area: Vec<DictEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instance: Vec<DictEntry>,
    /// Дата сборки справочников.
    pub dicts_built_at: String,
}

/// Параметры `sudact_guide`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GuideInput {
    /// Тема: overview, statistics, rare-decisions, source-limits, neighbours, case-lookup.
    /// Без темы — список тем.
    #[serde(default)]
    pub topic: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GuideTopicInfo {
    pub id: String,
    pub title: String,
}

/// Ответ `sudact_guide`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GuideOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Текст темы (Markdown).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    pub topics: Vec<GuideTopicInfo>,
}

/// Результат последней канарейки (`doctor --record`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CanaryRecord {
    /// Время проверки (RFC 3339).
    pub at: String,
    pub ok: bool,
    /// Итог известного поиска.
    pub search: String,
    /// Итог чтения известного акта.
    pub decision: String,
    pub parser_version: u32,
}

/// Ответ `sudact_status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StatusOutput {
    /// Версия сервера.
    pub version: String,
    pub parser_version: u32,
    pub dicts_built_at: String,
    /// Профиль совместной работы.
    pub profile: String,
    /// Включённые инструменты.
    pub tools: Vec<String>,
    /// Текущая схема поиска: `ajax` или `sync`.
    pub search_path: String,
    /// Состояние доступа к sudact: выключатель, очередь, суточный счётчик.
    pub upstream: serde_json::Value,
    /// Состояние хранилища: кэш документов, справочник судов, задания.
    pub store: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canary: Option<CanaryRecord>,
    /// Задания сбора выборки по состояниям.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jobs: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}
