//! `sudact_sample_start`, `sudact_sample_status`, `sudact_sample_rows`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::domain::{Card, Header, Section, ToolError};

/// Режим сбора выборки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SampleMode {
    /// Сервер выбирает сам по результату разведки (обычно `random_pages`).
    #[default]
    Auto,
    /// Части — окна дат; внутри части случайные страницы и по 2–3 акта со страницы (9.1а).
    RandomPages,
    /// Одна часть без дробления (достижимы первые ~500 результатов).
    Random,
    /// Дробление только по датам с полным листанием частей. Требует большого бюджета.
    Stratified,
    /// Полная цепочка дробления (регион → … → месяц) с листанием. Требует большого бюджета.
    ByRegion,
}

/// Параметры `sudact_sample_start`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SampleStartInput {
    /// Один практический раздел: regular, magistrate, arbitral, vsrf.
    pub section: Section,
    #[serde(default)]
    pub query: Option<String>,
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
    pub judge: Option<String>,
    #[serde(default)]
    pub instance: Option<String>,
    /// Размер выборки: по умолчанию 50, не больше 200.
    #[serde(default)]
    #[schemars(range(min = 1, max = 200))]
    pub n: Option<u32>,
    #[serde(default)]
    pub mode: Option<SampleMode>,
    /// Зерно случайного отбора (по умолчанию 1). Попадает в отчёт.
    #[serde(default)]
    pub seed: Option<u64>,
    /// Только план и оценка: сколько найдено, частей, запросов и минут. Задание не создаётся.
    #[serde(default)]
    pub dry_run: Option<bool>,
    /// Бюджет запросов задания; может только уменьшить предел сервера.
    #[serde(default)]
    pub max_requests: Option<u32>,
    /// Собрать заново, даже если задание с такими параметрами уже есть.
    #[serde(default)]
    pub fresh: Option<bool>,
    /// Получать тексты отобранных актов (по запросу на акт). По умолчанию да.
    #[serde(default)]
    pub with_texts: Option<bool>,
}

/// Состояние задания.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn as_str(self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Running => "running",
            JobState::Done => "done",
            JobState::Failed => "failed",
            JobState::Cancelled => "cancelled",
        }
    }
    pub fn is_finished(self) -> bool {
        matches!(
            self,
            JobState::Done | JobState::Failed | JobState::Cancelled
        )
    }
}

/// План сбора: оценка до траты запросов.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SamplePlan {
    pub section: Section,
    /// Режим, который будет применён (для `auto` — выбранный сервером).
    pub mode: SampleMode,
    pub n: u32,
    pub seed: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_found: Option<u64>,
    #[serde(default)]
    pub total_is_lower_bound: bool,
    /// Сколько частей ожидается.
    pub parts_expected: u32,
    /// Оценка числа запросов.
    pub requests_estimate: u32,
    /// Оценка времени в минутах при текущей частоте.
    pub minutes_estimate: u32,
    /// Бюджет запросов задания (предел сервера или меньший `max_requests`).
    pub budget: u32,
    /// Сколько запросов осталось в суточном потолке сервера.
    pub daily_remaining: u32,
    /// Укладывается ли оценка в бюджет.
    pub fits_budget: bool,
    /// Сколько запросов потратила разведка для плана.
    pub requests_used_for_plan: u32,
}

/// Ответ `sudact_sample_start`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SampleStartOutput {
    /// Номер задания (нет при `dry_run`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<JobState>,
    /// Возвращено существующее задание с теми же параметрами.
    #[serde(default)]
    pub existing: bool,
    pub plan: SamplePlan,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Параметры `sudact_sample_status`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SampleStatusInput {
    pub job_id: String,
}

/// Ход выполнения.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct JobProgress {
    pub parts_total: u32,
    pub parts_done: u32,
    pub pages_fetched: u32,
    pub texts_fetched: u32,
    pub requests_used: u32,
    pub budget: u32,
    pub rows_selected: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_minutes: Option<u32>,
}

/// Отчёт по части выборки.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PartReport {
    /// Метка части: «2025», «Город Москва / апелляция / 2025-01-01..2025-06-30».
    pub label: String,
    /// N_h — найдено сайтом (нет — если неизвестно).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub found: Option<u64>,
    /// N_h — нижняя граница («более 100 000»): часть не входит в расчёт охвата.
    #[serde(default)]
    pub found_is_lower_bound: bool,
    /// Достижимых страниц выдачи (не больше 50).
    pub pages_reachable: u32,
    /// Получено страниц (выбранных случайно или пролистанных).
    pub pages_fetched: u32,
    /// R_h — получено карточек с сайта.
    pub retrieved: u32,
    /// Квота части.
    pub quota: u32,
    /// n_h — отобрано.
    pub selected: u32,
    /// Вес строки части (одинаков для строк части, если не указано иное в `weight_formula`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weight: Option<f64>,
    /// Часть усечена: страницы дальше 50-й недостижимы или R_h < N_h.
    pub truncated: bool,
    /// Часть не завершена: страницы не получены из-за сбоев или бюджета.
    pub incomplete: bool,
    /// Даты в заголовках выходят за окно части: сайт мог проигнорировать фильтр дат.
    #[serde(default)]
    pub date_filter_suspect: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Нераспределённый остаток при дроблении: сумма дочерних частей не равна родителю.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Unallocated {
    pub parent: String,
    pub parent_found: u64,
    pub children_found: u64,
    /// parent_found − children_found (может быть отрицательным при пересечениях).
    pub difference: i64,
}

/// Отчёт о методике: всё, что нужно перенести в справку.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SampleReport {
    pub section: Section,
    /// Параметры поиска в том виде, в каком ушли на сайт (статья — канонически).
    pub query: SampleQueryEcho,
    pub mode: SampleMode,
    pub seed: u64,
    pub n: u32,
    /// Дата сбора (`ГГГГ-ММ-ДД`): состав выдачи сайта со временем меняется.
    pub collected_at: String,
    pub parts: Vec<PartReport>,
    /// Σ N_h по частям с точным числом.
    pub found_exact_sum: u64,
    /// Число частей, где найдено указано нижней границей.
    pub parts_lower_bound: u32,
    pub retrieved_sum: u64,
    pub selected_sum: u32,
    /// Охват: Σ R_h / Σ N_h по частям с точным N_h.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unallocated: Vec<Unallocated>,
    /// Окна, где подозревается сбой фильтра дат.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub date_filter_suspect: Vec<String>,
    pub requests_used: u32,
    pub budget: u32,
    pub budget_exhausted: bool,
    /// Формула веса строки и её смысл.
    pub weight_formula: String,
    /// Обязательные оговорки, включая «оценочная статистика по доступной выборке, не генеральная».
    pub caveats: Vec<String>,
}

/// Параметры запроса выборки, как они ушли на сайт.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SampleQueryEcho {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub article: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub court: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub judge: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
}

/// Ответ `sudact_sample_status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SampleStatusOutput {
    pub job_id: String,
    pub state: JobState,
    pub progress: JobProgress,
    /// Время создания (RFC 3339).
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// Когда задание будет удалено целиком (RFC 3339): забрать отчёт и строки до этого срока.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Отчёт — по завершении.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<SampleReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ToolError>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Ответ усечён по потолку размера (таблица частей отчёта неполная).
    #[serde(default)]
    pub truncated: bool,
}

/// Параметры `sudact_sample_rows`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SampleRowsInput {
    pub job_id: String,
    #[serde(default)]
    pub offset: Option<u32>,
    /// По умолчанию `false`: по 50 строк без текста (карточка, часть, вес).
    /// `true` — по 5 строк с `text_excerpt` (шапка и резолютив) и `header`.
    #[serde(default)]
    pub with_text: Option<bool>,
}

/// Строка выборки.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SampleRow {
    /// Номер строки, с 0.
    pub index: u32,
    /// Метка части.
    pub part: String,
    /// Вес строки для взвешенных долей.
    pub weight: f64,
    #[serde(flatten)]
    pub card: Card,
    /// Реквизиты из шапки (если текст получен).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<Header>,
    /// Шапка и резолютив (обрезка `trim_operative`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_excerpt: Option<String>,
    /// Почему текста нет, если его не удалось получить.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_error: Option<String>,
}

/// Ответ `sudact_sample_rows`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SampleRowsOutput {
    pub job_id: String,
    pub offset: u32,
    pub total_rows: u32,
    pub rows: Vec<SampleRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(default)]
    pub truncated: bool,
}
