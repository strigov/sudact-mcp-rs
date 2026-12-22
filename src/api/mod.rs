//! Вход и выход инструментов MCP: общий контракт слоёв `services`, `sampling` и `mcp`.
//!
//! Входные структуры дают `inputSchema`, выходные — `outputSchema` и
//! `structuredContent`. Текстовое представление ответа
//! строит слой `mcp` из этих же структур.
//!
//! Поля и их смысл согласованы с `casuslegal-synergy.md`, 4.1: идентификатор
//! документа — только `doc_id` (строка), номер дела — только `case_number`.

pub mod decision;
pub mod export;
pub mod find_case;
pub mod misc;
pub mod sample;
pub mod search;

pub use decision::*;
pub use export::*;
pub use find_case::*;
pub use misc::*;
pub use sample::*;
pub use search::*;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::domain::case_number::number_index;
use crate::domain::{Card, Section};

/// Источник записей — для модели, работающей с несколькими коннекторами.
pub const SOURCE: &str = "sudact";

/// Уровень доказательности фрагмента выдачи.
pub const EVIDENCE_RAW_SNIPPET: &str = "raw_snippet";

/// Область поиска: все практические разделы или один раздел.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Практические разделы; `law` не входит; `vsrf` — по профилю сервера.
    #[default]
    All,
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

impl Scope {
    /// Раздел, если область — один раздел.
    pub fn section(self) -> Option<Section> {
        match self {
            Scope::All => None,
            Scope::Regular => Some(Section::Regular),
            Scope::Magistrate => Some(Section::Magistrate),
            Scope::Arbitral => Some(Section::Arbitral),
            Scope::Vsrf => Some(Section::Vsrf),
            Scope::Law => Some(Section::Law),
        }
    }
}

/// Вид производства: отбор актов по категории дела, которую sudact пишет в
/// карточке после названия суда, и по индексу номера дела. Формы поиска сайта
/// такого поля не дают, поэтому отбор делает сервер по карточкам выдачи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Proceeding {
    /// Гражданские дела («Гражданское», «Гражданские и административные»).
    Civil,
    /// Уголовные дела («Уголовное»).
    Criminal,
    /// Административные дела по КАС: номер с буквой «а» («2а-…») или «Административное».
    Kas,
    /// Дела об административных правонарушениях по КоАП («Административные правонарушения», номера «5-…», «12-…»).
    Koap,
}

impl Proceeding {
    /// Значение параметра `proceeding`.
    pub fn as_str(self) -> &'static str {
        match self {
            Proceeding::Civil => "civil",
            Proceeding::Criminal => "criminal",
            Proceeding::Kas => "kas",
            Proceeding::Koap => "koap",
        }
    }

    /// Название по-русски, во множественном числе.
    pub fn title_ru(self) -> &'static str {
        match self {
            Proceeding::Civil => "гражданские дела",
            Proceeding::Criminal => "уголовные дела",
            Proceeding::Kas => "административные дела (КАС)",
            Proceeding::Koap => "дела об административных правонарушениях (КоАП)",
        }
    }

    /// Вид производства по индексу номера дела общей юрисдикции. Категории
    /// сайта на это не хватает: «Административное» стоит и у дел по КАС, и у
    /// дел по КоАП, а дела «2а-…» бывают размечены как «Гражданское». `None` —
    /// индекс о виде производства не говорит.
    pub fn by_number(number: &str) -> Option<Proceeding> {
        let (digits, letter) = number_index(number)?;
        match (digits.as_str(), letter.as_str()) {
            // «4а», «44а» — пересмотр постановлений по КоАП, а не дела по КАС.
            ("4" | "44", "А") => Some(Proceeding::Koap),
            (_, "А") => Some(Proceeding::Kas),
            ("5" | "7" | "12" | "16" | "21" | "71", "") => Some(Proceeding::Koap),
            ("2" | "33", "") => Some(Proceeding::Civil),
            _ => None,
        }
    }

    /// Относится ли карточка к этому виду производства: по категории сайта, а
    /// где она двусмысленна — по номеру дела ([`Proceeding::by_number`]).
    pub fn fits(self, card: &Card) -> bool {
        let category = card.category.as_deref();
        let general = matches!(card.section, Section::Regular | Section::Magistrate);
        let number = card.case_number.as_deref().filter(|_| general);
        let Some(by_number) = number.and_then(Proceeding::by_number) else {
            return self.matches(category);
        };
        let c = category.map(str::to_lowercase).unwrap_or_default();
        let (civil, administrative) = (c.contains("гражданск"), c.contains("административн"));
        let trusted = match by_number {
            _ if c.contains("правонаруш") => false,
            Proceeding::Kas => c.is_empty() || civil || administrative,
            Proceeding::Koap => c.is_empty() || administrative,
            // «Административное» с номером «2-…» — дело по КАС без буквы в номере.
            Proceeding::Civil => c.is_empty() || civil,
            Proceeding::Criminal => false,
        };
        if trusted {
            self == by_number
        } else {
            self.matches(category)
        }
    }

    /// Относится ли категория карточки к этому виду производства. Карточка без
    /// категории не относится ни к одному.
    pub fn matches(self, category: Option<&str>) -> bool {
        let Some(c) = category else {
            return false;
        };
        let c = c.to_lowercase();
        let offence = c.contains("правонаруш");
        match self {
            // Экономические споры и банкротство — тоже гражданское судопроизводство.
            Proceeding::Civil => ["гражданск", "экономическ", "банкрот"]
                .iter()
                .any(|w| c.contains(w)),
            Proceeding::Criminal => c.contains("уголовн"),
            Proceeding::Kas => c.contains("административн") && !offence,
            Proceeding::Koap => offence,
        }
    }
}

/// Раздел, пропущенный из-за строгих фильтров.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkippedSection {
    pub section: Section,
    /// Почему пропущен — по-русски.
    pub reason: String,
    /// Имена параметров, которые раздел не поддерживает.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsupported_filters: Vec<String>,
}

/// Подсказка о соседнем коннекторе (профиль `casuslegal`, casuslegal-synergy.md, 4.3).
/// Добавляется не больше одной на ответ и только когда осмысленна.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CompanionHint {
    pub why: String,
    pub tool: String,
    pub arguments: serde_json::Value,
}

/// Результат по одному разделу.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SectionStatus {
    /// Есть карточки.
    Ok,
    /// Поиск завершён, показать нечего: в sudact не найдено либо среди
    /// просмотренных карточек нет дел заданного вида производства.
    Empty,
    /// Раздел не ответил: см. поле `error`. Это не пустой результат.
    Error,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Схемы всех входов и выходов строятся и являются объектами (требование MCP к inputSchema).
    #[test]
    fn schemas_are_objects() {
        fn obj<T: JsonSchema>() {
            let s = serde_json::to_value(schemars::schema_for!(T)).unwrap();
            assert_eq!(s["type"], "object", "{}", std::any::type_name::<T>());
        }
        obj::<SearchInput>();
        obj::<SearchOutput>();
        obj::<FindCandidatesInput>();
        obj::<FindCandidatesOutput>();
        obj::<DecisionInput>();
        obj::<DecisionOutput>();
        obj::<FindCaseInput>();
        obj::<FindCaseOutput>();
        obj::<FindCourtInput>();
        obj::<FindCourtOutput>();
        obj::<ListFiltersInput>();
        obj::<ListFiltersOutput>();
        obj::<GuideInput>();
        obj::<GuideOutput>();
        obj::<SampleStartInput>();
        obj::<SampleStartOutput>();
        obj::<SampleStatusInput>();
        obj::<SampleStatusOutput>();
        obj::<SampleRowsInput>();
        obj::<SampleRowsOutput>();
        obj::<ExportInput>();
        obj::<ExportOutput>();
    }

    #[test]
    fn proceeding_matches_site_categories() {
        use Proceeding::*;
        let m = |p: Proceeding, c: &str| p.matches(Some(c));
        assert!(m(Civil, "Гражданское"));
        assert!(m(Civil, "Гражданские и административные"));
        assert!(m(Kas, "Административное"));
        assert!(m(Kas, "Гражданские и административные"));
        assert!(!m(Kas, "Административные правонарушения"));
        assert!(m(Koap, "Административные правонарушения"));
        assert!(!m(Koap, "Административное"));
        assert!(m(Criminal, "Уголовное"));
        assert!(!m(Criminal, "Материалы"));
        assert!(!Koap.matches(None));
        let p: Proceeding = serde_json::from_str("\"koap\"").unwrap();
        assert_eq!(p, Koap);
        assert_eq!(p.as_str(), "koap");
    }

    /// Живые карточки 22 декабря 2026 года: одна категория — разные производства.
    #[test]
    fn number_settles_an_ambiguous_category() {
        use Proceeding::*;
        for (category, number, want) in [
            (Some("Административное"), "5-442/2017", Koap),
            (Some("Административное"), "4А-1235/2017", Koap),
            (Some("Административное"), "2А-2078/2017", Kas),
            (Some("Гражданское"), "2А-1540/2017", Kas),
            (Some("Гражданские и административные"), "2А-1707/2017", Kas),
            (Some("Гражданские и административные"), "2-100/2014", Civil),
            (Some("Административное"), "2-100/2015", Kas),
            (
                Some("Административные правонарушения"),
                "44А-2746/2017",
                Koap,
            ),
            (
                Some("Административное правонарушение"),
                "05-0300/15/2026",
                Koap,
            ),
            (Some("Гражданское"), "33-3137/2026", Civil),
            (Some("Уголовное"), "1-234/2026", Criminal),
            (None, "12-16/2026", Koap),
        ] {
            let card = Card {
                doc_id: crate::domain::DocId::parse("AAAAAAAA").unwrap(),
                section: Section::Regular,
                sudact_title: String::new(),
                court: None,
                court_canonical: None,
                category: category.map(str::to_string),
                dispute: None,
                case_number: Some(number.to_string()),
                url: String::new(),
                snippet: String::new(),
                law_part: None,
                title_date: None,
            };
            for p in [Civil, Criminal, Kas, Koap] {
                assert_eq!(p.fits(&card), p == want, "{category:?} {number} {p:?}");
            }
        }
    }

    #[test]
    fn unknown_fields_rejected() {
        let e = serde_json::from_str::<SearchInput>(r#"{"query":"x","max_per_section":20}"#);
        assert!(e.is_err());
        let ok: SearchInput = serde_json::from_str(r#"{"query":"x","scope":"arbitral"}"#).unwrap();
        assert_eq!(ok.scope, Some(Scope::Arbitral));
    }
}
