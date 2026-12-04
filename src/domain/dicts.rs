//! Встроенные справочники фильтров (регионы, округа, инстанции).
//!
//! Источник — `assets/dicts/sudact_dicts.json`, пересобирается командой `build-dicts`.
//! Файл можно подменить при запуске (`--dicts-file`).

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::model::{DictEntry, SectionDicts};
use super::section::Section;

const EMBEDDED: &str = include_str!("../../assets/dicts/sudact_dicts.json");

/// Все справочники.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dicts {
    /// Дата сборки справочников (`ГГГГ-ММ-ДД`).
    pub built_at: String,
    #[serde(default)]
    pub source: String,
    pub sections: BTreeMap<Section, SectionDicts>,
}

/// Результат поиска значения в справочнике.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    Found(DictEntry),
    /// Значение не найдено; ближайшие варианты (до 5).
    NotFound {
        suggestions: Vec<String>,
    },
}

fn norm(s: &str) -> String {
    s.trim()
        .to_lowercase()
        .replace('ё', "е")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Расстояние Левенштейна по символам (для подсказок).
fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Синонимы, которые модель пишет вместо названий справочника.
fn alias(n: &str) -> Option<&'static str> {
    Some(match n {
        "москва" | "г. москва" | "г.москва" | "мск" => "город москва",
        "санкт-петербург" | "спб" | "петербург" | "г. санкт-петербург" => {
            "город санкт-петербург"
        }
        "севастополь" | "г. севастополь" => "город севастополь",
        "первая" | "1" | "первая инстанция" | "first" => "первая инстанция",
        "апелляционная" | "апелляционная инстанция" | "appeal" => {
            "апелляция"
        }
        "кассационная" | "кассационная инстанция" | "cassation" => {
            "кассация"
        }
        _ => return None,
    })
}

fn lookup_in(entries: &[DictEntry], value: &str) -> Lookup {
    let n = norm(value);
    let n = alias(&n).map(str::to_string).unwrap_or(n);
    if let Some(e) = entries
        .iter()
        .find(|e| e.code == value.trim() || norm(&e.name) == n)
    {
        return Lookup::Found(e.clone());
    }
    // однозначное вхождение подстроки («Свердловская» → «Свердловская область»)
    let contains: Vec<&DictEntry> = entries
        .iter()
        .filter(|e| norm(&e.name).contains(&n))
        .collect();
    if contains.len() == 1 && n.chars().count() >= 4 {
        return Lookup::Found(contains[0].clone());
    }
    let mut scored: Vec<(usize, &DictEntry)> = entries
        .iter()
        .map(|e| {
            let en = norm(&e.name);
            let d = if en.contains(&n) || n.contains(&en) {
                0
            } else {
                levenshtein(&en, &n)
            };
            (d, e)
        })
        .collect();
    scored.sort_by_key(|(d, e)| (*d, e.name.clone()));
    Lookup::NotFound {
        suggestions: scored
            .into_iter()
            .take(5)
            .map(|(_, e)| e.name.clone())
            .collect(),
    }
}

impl Dicts {
    /// Справочники, встроенные в бинарник.
    pub fn embedded() -> &'static Dicts {
        static D: OnceLock<Dicts> = OnceLock::new();
        D.get_or_init(|| serde_json::from_str(EMBEDDED).expect("встроенные справочники"))
    }

    pub fn from_json(s: &str) -> Result<Dicts, serde_json::Error> {
        serde_json::from_str(s)
    }

    pub fn section(&self, s: Section) -> SectionDicts {
        self.sections.get(&s).cloned().unwrap_or_default()
    }

    /// Регион (округ) по названию или коду в справочнике раздела.
    pub fn lookup_area(&self, s: Section, value: &str) -> Lookup {
        lookup_in(&self.section(s).area, value)
    }

    /// Регион (округ) раздела строго по коду. Коды справочников разделов
    /// пересекаются и значат разное: 1027 у общей юрисдикции — Еврейская
    /// автономная область, у арбитража — Московский судебный округ.
    pub fn area_by_code(&self, s: Section, code: &str) -> Option<DictEntry> {
        let code = code.trim();
        self.section(s).area.into_iter().find(|e| e.code == code)
    }

    /// Инстанция по названию или коду.
    pub fn lookup_instance(&self, s: Section, value: &str) -> Lookup {
        lookup_in(&self.section(s).instance, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_dicts_complete() {
        let d = Dicts::embedded();
        assert_eq!(d.section(Section::Regular).area.len(), 85);
        assert_eq!(d.section(Section::Regular).instance.len(), 5);
        assert_eq!(d.section(Section::Magistrate).area.len(), 73);
        assert_eq!(d.section(Section::Arbitral).area.len(), 10);
        assert!(d.section(Section::Vsrf).area.is_empty());
    }

    #[test]
    fn lookups() {
        let d = Dicts::embedded();
        assert_eq!(
            d.lookup_area(Section::Regular, "Москва"),
            Lookup::Found(DictEntry {
                code: "1011".into(),
                name: "Город Москва".into()
            })
        );
        // у мировых судей другие коды
        match d.lookup_area(Section::Magistrate, "Алтайский край") {
            Lookup::Found(e) => assert_eq!(e.code, "3002"),
            other => panic!("{other:?}"),
        }
        match d.lookup_instance(Section::Regular, "апелляционная") {
            Lookup::Found(e) => assert_eq!(e.code, "20"),
            other => panic!("{other:?}"),
        }
        match d.lookup_area(Section::Regular, "Свердловская") {
            Lookup::Found(e) => assert_eq!(e.name, "Свердловская область"),
            other => panic!("{other:?}"),
        }
        match d.lookup_area(Section::Regular, "Масковская обл") {
            Lookup::NotFound { suggestions } => assert!(!suggestions.is_empty()),
            other => panic!("{other:?}"),
        }
        match d.lookup_area(Section::Arbitral, "Уральский") {
            Lookup::Found(e) => assert_eq!(e.code, "1031"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn area_codes_differ_between_sections() {
        let d = Dicts::embedded();
        let name = |s| d.area_by_code(s, " 1027 ").map(|e| e.name);
        assert_eq!(
            name(Section::Regular).as_deref(),
            Some("Еврейская автономная область")
        );
        assert_eq!(
            name(Section::Arbitral).as_deref(),
            Some("Московский судебный округ")
        );
        assert_eq!(name(Section::Magistrate), None);
        // по названию код не ищется
        assert_eq!(d.area_by_code(Section::Regular, "Москва"), None);
    }
}
