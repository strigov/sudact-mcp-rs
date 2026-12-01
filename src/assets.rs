//! Тексты, встроенные в бинарник: инструкции профилей, описания инструментов,
//! скилл, темы `sudact_guide`, промпты.
//!
//! ЗАГЛУШКА с API, зафиксированным для волны 1 (агент `assets` пишет настоящие
//! тексты и заменяет этот файл целиком). Сигнатуры менять нельзя.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Профиль совместной работы (casuslegal-synergy.md, 3.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    #[default]
    None,
    Casuslegal,
    Consultant,
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Profile::None => "none",
            Profile::Casuslegal => "casuslegal",
            Profile::Consultant => "consultant",
        })
    }
}

impl FromStr for Profile {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(Profile::None),
            "casuslegal" => Ok(Profile::Casuslegal),
            "consultant" => Ok(Profile::Consultant),
            other => Err(format!("неизвестный профиль: {other}")),
        }
    }
}

/// Имена всех инструментов сервера.
pub const TOOL_NAMES: [&str; 11] = [
    "sudact_search",
    "sudact_get_decision",
    "sudact_find_case",
    "sudact_find_court",
    "sudact_list_filters",
    "sudact_find_candidates",
    "sudact_sample_start",
    "sudact_sample_status",
    "sudact_sample_rows",
    "sudact_status",
    "sudact_guide",
];

/// Текст `instructions` сервера для профиля.
pub fn instructions(profile: Profile) -> &'static str {
    match profile {
        Profile::None => "sudact — открытая база актов нижестоящих судов РФ (заглушка).",
        Profile::Casuslegal => {
            "sudact — открытая база актов нижестоящих судов РФ (заглушка, casuslegal)."
        }
        Profile::Consultant => {
            "sudact — открытая база актов нижестоящих судов РФ (заглушка, consultant)."
        }
    }
}

/// Описание инструмента; первая фраза — граница применения.
pub fn tool_description(name: &str) -> Option<&'static str> {
    TOOL_NAMES
        .iter()
        .find(|n| **n == name)
        .map(|_| "Инструмент sudact (заглушка описания).")
}

/// Файл скилла.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillFile {
    /// Путь внутри скилла: `SKILL.md`, `references/methodology.md`, …
    pub path: &'static str,
    pub content: &'static str,
}

pub const SKILL_NAME: &str = "sudact-stats";

/// Файлы скилла: `SKILL.md` первым.
pub fn skill_files() -> &'static [SkillFile] {
    &[SkillFile {
        path: "SKILL.md",
        content: "---\nname: sudact-stats\ndescription: Статистика и редкие решения по практике нижестоящих судов на sudact (заглушка).\n---\n\n# sudact-stats\n",
    }]
}

/// Тема `sudact_guide`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuideTopic {
    pub id: &'static str,
    pub title: &'static str,
    pub content: &'static str,
}

pub fn guide_topics() -> &'static [GuideTopic] {
    &[GuideTopic {
        id: "overview",
        title: "Обзор",
        content: "Заглушка темы.",
    }]
}

pub fn guide(topic: &str) -> Option<&'static str> {
    guide_topics()
        .iter()
        .find(|t| t.id == topic)
        .map(|t| t.content)
}

/// Промпт MCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptText {
    pub name: &'static str,
    pub description: &'static str,
    /// Текст с подстановкой `{{question}}`.
    pub text: &'static str,
}

pub fn prompts() -> &'static [PromptText] {
    &[
        PromptText {
            name: "stats",
            description: "Режим статистики по практике нижестоящих судов (заглушка)",
            text: "Вопрос: {{question}}",
        },
        PromptText {
            name: "rare",
            description: "Поиск редких решений (заглушка)",
            text: "Вопрос: {{question}}",
        },
    ]
}
