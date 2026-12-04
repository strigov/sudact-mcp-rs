//! Разделы sudact.ru и поддерживаемые ими фильтры.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Раздел sudact.ru. Значение сериализуется так же, как сегмент адреса сайта.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Section {
    /// Суды общей юрисдикции.
    Regular,
    /// Мировые судьи.
    Magistrate,
    /// Арбитражные суды.
    Arbitral,
    /// Верховный суд РФ.
    Vsrf,
    /// Законодательство (только явно).
    Law,
}

/// Фильтр формы поиска.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FilterKind {
    Text,
    CaseNumber,
    Article,
    DateFrom,
    DateTo,
    /// Регион; у арбитража — судебный округ (`arbitral-region`).
    Area,
    Court,
    Judge,
    /// Инстанция (`workflow_stage`), только суды общей юрисдикции.
    Instance,
}

impl FilterKind {
    pub const ALL: [FilterKind; 9] = [
        FilterKind::Text,
        FilterKind::CaseNumber,
        FilterKind::Article,
        FilterKind::DateFrom,
        FilterKind::DateTo,
        FilterKind::Area,
        FilterKind::Court,
        FilterKind::Judge,
        FilterKind::Instance,
    ];

    /// Имя параметра инструмента (как его видит модель).
    pub fn tool_param(self) -> &'static str {
        match self {
            FilterKind::Text => "query",
            FilterKind::CaseNumber => "case_number",
            FilterKind::Article => "article",
            FilterKind::DateFrom => "date_from",
            FilterKind::DateTo => "date_to",
            FilterKind::Area => "area",
            FilterKind::Court => "court",
            FilterKind::Judge => "judge",
            FilterKind::Instance => "instance",
        }
    }
}

impl Section {
    /// Практические разделы (кандидаты для `scope=all`). `law` сюда не входит.
    pub const PRACTICE: [Section; 4] = [
        Section::Regular,
        Section::Magistrate,
        Section::Arbitral,
        Section::Vsrf,
    ];

    pub const ALL: [Section; 5] = [
        Section::Regular,
        Section::Magistrate,
        Section::Arbitral,
        Section::Vsrf,
        Section::Law,
    ];

    /// Сегмент адреса и префикс параметров формы.
    pub fn as_str(self) -> &'static str {
        match self {
            Section::Regular => "regular",
            Section::Magistrate => "magistrate",
            Section::Arbitral => "arbitral",
            Section::Vsrf => "vsrf",
            Section::Law => "law",
        }
    }

    pub fn parse(s: &str) -> Option<Section> {
        match s.trim().to_ascii_lowercase().as_str() {
            "regular" => Some(Section::Regular),
            "magistrate" => Some(Section::Magistrate),
            "arbitral" => Some(Section::Arbitral),
            "vsrf" => Some(Section::Vsrf),
            "law" => Some(Section::Law),
            _ => None,
        }
    }

    /// Название раздела по-русски.
    pub fn title_ru(self) -> &'static str {
        match self {
            Section::Regular => "Суды общей юрисдикции",
            Section::Magistrate => "Мировые судьи",
            Section::Arbitral => "Арбитражные суды",
            Section::Vsrf => "Верховный суд",
            Section::Law => "Законодательство",
        }
    }

    /// Поддерживает ли форма раздела фильтр. Сверено с формами сайта 1 декабря 2026.
    pub fn supports(self, f: FilterKind) -> bool {
        use FilterKind::*;
        match self {
            Section::Regular => true,
            Section::Magistrate => !matches!(f, Instance),
            Section::Arbitral => !matches!(f, Instance),
            Section::Vsrf => matches!(f, Text | CaseNumber | Article | DateFrom | DateTo | Judge),
            Section::Law => matches!(f, Text),
        }
    }

    /// Имя поля формы без префикса раздела (`txt`, `case_doc`, …).
    pub fn field_name(self, f: FilterKind) -> &'static str {
        match f {
            FilterKind::Text => "txt",
            FilterKind::CaseNumber => "case_doc",
            FilterKind::Article => "lawchunkinfo",
            FilterKind::DateFrom => "date_from",
            FilterKind::DateTo => "date_to",
            FilterKind::Area => {
                if self == Section::Arbitral {
                    "region"
                } else {
                    "area"
                }
            }
            FilterKind::Court => "court",
            FilterKind::Judge => "judge",
            FilterKind::Instance => "workflow_stage",
        }
    }

    /// Полное имя параметра запроса: `regular-txt`, `arbitral-region`, …
    pub fn param_name(self, f: FilterKind) -> String {
        format!("{}-{}", self.as_str(), self.field_name(f))
    }
}

impl std::fmt::Display for Section {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Section {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Section::parse(s).ok_or_else(|| format!("неизвестный раздел: {s}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn param_names() {
        assert_eq!(Section::Regular.param_name(FilterKind::Text), "regular-txt");
        assert_eq!(
            Section::Arbitral.param_name(FilterKind::Area),
            "arbitral-region"
        );
        assert_eq!(
            Section::Regular.param_name(FilterKind::Instance),
            "regular-workflow_stage"
        );
        assert_eq!(
            Section::Vsrf.param_name(FilterKind::Article),
            "vsrf-lawchunkinfo"
        );
    }

    #[test]
    fn support_matrix() {
        assert!(Section::Regular.supports(FilterKind::Instance));
        assert!(!Section::Magistrate.supports(FilterKind::Instance));
        assert!(Section::Magistrate.supports(FilterKind::Area));
        assert!(!Section::Vsrf.supports(FilterKind::Area));
        assert!(!Section::Vsrf.supports(FilterKind::Court));
        assert!(Section::Vsrf.supports(FilterKind::Judge));
        assert!(Section::Arbitral.supports(FilterKind::Area));
    }
}
