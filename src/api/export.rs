//! `sudact_export`: выгрузка актов файлами (на диск или по ссылке) вместо
//! текста в контексте модели.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::sample::{JobState, SampleReport, SampleRow};
use crate::domain::{DocId, Section, ToolError};

/// Сколько актов можно перечислить в `items`.
pub const EXPORT_MAX_ITEMS: usize = 30;

/// Сколько строк задания выгружается за вызов.
pub const EXPORT_MAX_JOB_ROWS: u32 = 200;

/// Какой текст акта выгружать.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ExportText {
    /// Весь текст: шапка, описательная и резолютивная части (по умолчанию).
    #[default]
    Full,
    /// Шапка и резолютивная часть.
    Operative,
}

impl ExportText {
    pub fn as_str(self) -> &'static str {
        match self {
            ExportText::Full => "full",
            ExportText::Operative => "operative",
        }
    }
}

/// Формат файлов актов.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    /// Markdown с шапкой YAML (по умолчанию).
    #[default]
    Md,
    /// Простой текст: блок реквизитов и текст, без разметки.
    Txt,
}

impl ExportFormat {
    /// Расширение файла акта.
    pub fn ext(self) -> &'static str {
        match self {
            ExportFormat::Md => "md",
            ExportFormat::Txt => "txt",
        }
    }
}

/// Параметры `sudact_export`. Ровно одно из `items` и `job_id`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportInput {
    /// Ссылки на акты sudact или `doc_id` из выдачи: от 1 до 30.
    #[serde(default)]
    pub items: Option<Vec<String>>,
    /// Раздел для голых `doc_id`; без него разделы перебираются.
    #[serde(default)]
    pub section: Option<Section>,
    /// Номер задания выборки: выгрузить его строки (до 200) с частями и весами.
    #[serde(default)]
    pub job_id: Option<String>,
    /// Какой текст: `full` (по умолчанию) или `operative`.
    #[serde(default)]
    pub text: Option<ExportText>,
    /// Формат файлов: `md` (по умолчанию) или `txt`.
    #[serde(default)]
    pub format: Option<ExportFormat>,
    /// Имя набора: `[a-z0-9._-]`, до 60 символов.
    #[serde(default)]
    pub name: Option<String>,
}

/// Как доставлен набор.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ExportDelivery {
    /// Папка на диске рядом с сервером (stdio, командная строка).
    Files,
    /// Ссылки для скачивания (HTTP).
    Link,
}

impl ExportDelivery {
    pub fn as_str(self) -> &'static str {
        match self {
            ExportDelivery::Files => "files",
            ExportDelivery::Link => "link",
        }
    }
}

/// Выгруженный акт.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExportFile {
    pub doc_id: DocId,
    pub section: Section,
    /// Открытая ссылка на акт на sudact.
    pub url: String,
    /// Путь файла внутри набора: `acts/regular_T13cdsfA411P.md`.
    pub file: String,
    /// Длина файла в символах.
    pub chars: usize,
    /// Вид акта из шапки текста.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub act_kind: Option<String>,
    /// Номер дела из шапки текста.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub case_number: Option<String>,
    /// Дата объявления резолютивной части (ISO 8601), из шапки.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date_resolutive: Option<String>,
    /// Дата изготовления в полном объёме (ISO 8601), из шапки.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date_full: Option<String>,
    /// Суд: название с сайта без хвоста категории.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub court: Option<String>,
    /// Ссылка на файл для скачивания (доставка `link`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    /// Ресурс MCP с актом целиком: `sudact://act/раздел/doc_id`.
    pub resource_uri: String,
    /// Метка части выборки (выгрузка задания).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    /// Вес строки выборки (выгрузка задания).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weight: Option<f64>,
}

/// Акт, который не выгружен, и почему.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExportFailure {
    /// Как акт был задан: элемент `items` или ссылка на акт из строки задания.
    pub item: String,
    pub error: ToolError,
}

/// Ответ `sudact_export`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExportOutput {
    pub delivery: ExportDelivery,
    /// Имя набора.
    pub bundle: String,
    /// Абсолютный путь папки набора (доставка `files`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// Архив всего набора (доставка `link`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zip_url: Option<String>,
    /// Оглавление `index.md` (доставка `link`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_url: Option<String>,
    /// До какого момента действуют ссылки (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    pub files: Vec<ExportFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<ExportFailure>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Выгружено не всё (строк задания больше предела) или перечень файлов в
    /// ответе усечён по потолку размера.
    #[serde(default)]
    pub truncated: bool,
}

/// Строки задания выборки для выгрузки: их отдаёт сбор выборки
/// (`Sampler::export_rows`), а выгрузку собирают сценарии.
#[derive(Debug, Clone, PartialEq)]
pub struct JobRows {
    pub job_id: String,
    pub state: JobState,
    /// Сколько строк в задании всего.
    pub total_rows: u32,
    /// Строки с начала, не больше запрошенного; без текстов.
    pub rows: Vec<SampleRow>,
    /// Отчёт о методике, если он построен.
    pub report: Option<SampleReport>,
    /// Метка задания и момент его удаления: выгрузка задания по ссылке
    /// живёт не дольше задания и удаляется вместе с ним.
    pub bound: crate::export::JobBound,
}
