//! Приведение фильтров инструмента к запросу раздела: названия регионов и
//! инстанций → коды справочника раздела, даты → `NaiveDate`, строгие фильтры.
//!
//! Статья закона здесь не канонизируется: для этого нужен запрос к
//! автодополнению сайта, это делает вызывающий (`services`, `sampling`).

use chrono::NaiveDate;

use super::dates::parse_user_date;
use super::dicts::{Dicts, Lookup};
use super::error::{ErrorCode, ToolError};
use super::query::SiteQuery;
use super::section::{FilterKind, Section};

/// Фильтры в том виде, в каком их передала модель.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawFilters {
    pub query: Option<String>,
    pub case_number: Option<String>,
    /// Статья закона: уже канонизированная вызывающим либо как есть.
    pub article: Option<String>,
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    pub area: Option<String>,
    pub court: Option<String>,
    pub judge: Option<String>,
    pub instance: Option<String>,
}

fn clean(o: &Option<String>) -> Option<String> {
    o.as_ref()
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
}

impl RawFilters {
    /// Какие фильтры заданы (непустые).
    pub fn set(&self) -> Vec<FilterKind> {
        let mut v = Vec::new();
        for (k, o) in [
            (FilterKind::Text, &self.query),
            (FilterKind::CaseNumber, &self.case_number),
            (FilterKind::Article, &self.article),
            (FilterKind::DateFrom, &self.date_from),
            (FilterKind::DateTo, &self.date_to),
            (FilterKind::Area, &self.area),
            (FilterKind::Court, &self.court),
            (FilterKind::Judge, &self.judge),
            (FilterKind::Instance, &self.instance),
        ] {
            if clean(o).is_some() {
                v.push(k);
            }
        }
        v
    }

    /// Фильтры, которые раздел не поддерживает: такой раздел не опрашивается (architecture.md, 8.3).
    pub fn unsupported_in(&self, section: Section) -> Vec<FilterKind> {
        self.set()
            .into_iter()
            .filter(|f| !section.supports(*f))
            .collect()
    }
}

/// Разобранное окно дат.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DateRange {
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
}

/// Разбирает даты фильтра; ошибка — `invalid_argument` с понятным текстом.
pub fn parse_date_range(
    from: &Option<String>,
    to: &Option<String>,
) -> Result<DateRange, ToolError> {
    let one = |name: &str, v: &Option<String>| -> Result<Option<NaiveDate>, ToolError> {
        match clean(v) {
            None => Ok(None),
            Some(s) => parse_user_date(&s).map(Some).ok_or_else(|| {
                ToolError::invalid(format!(
                    "{name}: «{s}» — не дата. Формат: ГГГГ-ММ-ДД или ДД.ММ.ГГГГ."
                ))
            }),
        }
    };
    let r = DateRange {
        from: one("date_from", from)?,
        to: one("date_to", to)?,
    };
    if let (Some(f), Some(t)) = (r.from, r.to)
        && f > t
    {
        return Err(ToolError::invalid(
            "date_from позже date_to: окно дат пустое.",
        ));
    }
    Ok(r)
}

/// Предел длины текстового фильтра в символах. Длиннее — ошибка до запроса к
/// сайту: слишком длинный адрес сайт отвергает (414), а поиск буквальный и
/// длинным текстом всё равно ничего не находит.
pub const MAX_FILTER_CHARS: usize = 300;

fn check_len(name: &str, v: &Option<String>) -> Result<(), ToolError> {
    match v {
        Some(s) if s.chars().count() > MAX_FILTER_CHARS => Err(ToolError::invalid(format!(
            "{name}: не длиннее {MAX_FILTER_CHARS} символов; поиск sudact буквальный — 2–4 слова."
        ))),
        _ => Ok(()),
    }
}

/// Арбитражу передан регион, а его фильтр сайта — судебный округ. Округ шире
/// региона, поэтому он предлагается, а не подставляется.
fn region_instead_of_district(region: &str, district: Option<String>) -> ToolError {
    let within = district
        .as_deref()
        .map(|d| format!(" ({d})"))
        .unwrap_or_default();
    ToolError::new(
        ErrorCode::UnknownFilterValue,
        format!("area: у арбитражных судов это судебный округ, а «{region}» — регион{within}."),
    )
    .with_action(
        "Арбитраж ищите отдельным вызовом с scope=arbitral: суд региона — в court («АС Свердловской области»), весь округ — в area.",
    )
    .with_suggestions(district.into_iter().collect())
}

/// Строит запрос раздела. Раздел должен поддерживать все заданные фильтры —
/// проверка `unsupported_in` делается до вызова. Неизвестный регион или
/// инстанция → `unknown_filter_value` со списком близких значений.
pub fn resolve_filters(
    section: Section,
    raw: &RawFilters,
    dicts: &Dicts,
) -> Result<SiteQuery, ToolError> {
    for (name, v) in [
        ("query", &raw.query),
        ("case_number", &raw.case_number),
        ("article", &raw.article),
        ("area", &raw.area),
        ("court", &raw.court),
        ("judge", &raw.judge),
        ("instance", &raw.instance),
    ] {
        check_len(name, v)?;
    }
    let dates = parse_date_range(&raw.date_from, &raw.date_to)?;
    let area = match clean(&raw.area) {
        None => None,
        Some(a) => match dicts.lookup_area(section, &a) {
            Lookup::Found(e) => Some(e.code),
            Lookup::NotFound { suggestions } => {
                if section == Section::Arbitral
                    && let Some((region, district)) = dicts.region_for_arbitral(&a)
                {
                    return Err(region_instead_of_district(&region, district));
                }
                let (what, action) = if section == Section::Arbitral {
                    (
                        "судебный округ",
                        "У арбитража area — судебный округ, а не регион: «Уральский судебный округ» (список — sudact_list_filters). Суд одного региона задаётся в court: «АС Свердловской области».",
                    )
                } else {
                    ("регион", "Выберите значение из sudact_list_filters.")
                };
                return Err(ToolError::new(
                    ErrorCode::UnknownFilterValue,
                    format!(
                        "area: {what} «{a}» не найден в справочнике раздела {}.",
                        section.as_str()
                    ),
                )
                .with_action(action)
                .with_suggestions(suggestions));
            }
        },
    };
    let instance = match clean(&raw.instance) {
        None => None,
        Some(i) => match dicts.lookup_instance(section, &i) {
            Lookup::Found(e) => Some(e.code),
            Lookup::NotFound { suggestions } => {
                return Err(ToolError::new(
                    ErrorCode::UnknownFilterValue,
                    format!("instance: инстанция «{i}» не найдена в справочнике."),
                )
                .with_action("Выберите значение из sudact_list_filters.")
                .with_suggestions(suggestions));
            }
        },
    };
    Ok(SiteQuery {
        text: clean(&raw.query),
        case_number: clean(&raw.case_number),
        article: clean(&raw.article),
        date_from: dates.from,
        date_to: dates.to,
        area,
        court: clean(&raw.court),
        judge: clean(&raw.judge),
        instance,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw() -> RawFilters {
        RawFilters {
            query: Some("  снижение   неустойки ".into()),
            area: Some("Москва".into()),
            instance: Some("апелляция".into()),
            date_from: Some("01.10.2025".into()),
            date_to: Some("2025-12-31".into()),
            ..Default::default()
        }
    }

    #[test]
    fn resolves_codes_and_dates() {
        let q = resolve_filters(Section::Regular, &raw(), Dicts::embedded()).unwrap();
        assert_eq!(q.text.as_deref(), Some("снижение неустойки"));
        assert_eq!(q.area.as_deref(), Some("1011"));
        assert_eq!(q.instance.as_deref(), Some("20"));
        assert_eq!(q.date_from, NaiveDate::from_ymd_opt(2025, 10, 1));
    }

    #[test]
    fn strict_filters() {
        let r = raw();
        assert_eq!(
            r.unsupported_in(Section::Magistrate),
            vec![FilterKind::Instance]
        );
        assert_eq!(
            r.unsupported_in(Section::Vsrf),
            vec![FilterKind::Area, FilterKind::Instance]
        );
        assert!(r.unsupported_in(Section::Regular).is_empty());
    }

    #[test]
    fn unknown_area_has_suggestions() {
        let r = RawFilters {
            area: Some("Масковская обл".into()),
            ..Default::default()
        };
        let e = resolve_filters(Section::Regular, &r, Dicts::embedded()).unwrap_err();
        assert_eq!(e.code, ErrorCode::UnknownFilterValue);
        assert!(!e.suggestions.is_empty());
    }

    #[test]
    fn overlong_filters_rejected() {
        let r = RawFilters {
            query: Some("а".repeat(MAX_FILTER_CHARS + 1)),
            ..Default::default()
        };
        let e = resolve_filters(Section::Regular, &r, Dicts::embedded()).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument);
    }

    #[test]
    fn bad_dates() {
        let r = RawFilters {
            date_from: Some("вчера".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_filters(Section::Regular, &r, Dicts::embedded())
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        let r = RawFilters {
            date_from: Some("2026-01-02".into()),
            date_to: Some("2026-01-01".into()),
            ..Default::default()
        };
        assert!(parse_date_range(&r.date_from, &r.date_to).is_err());
    }
}
