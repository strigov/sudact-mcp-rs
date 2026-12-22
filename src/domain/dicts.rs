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
        "подмосковье" => "московская область",
        "ленобласть" => "ленинградская область",
        "башкирия" => "республика башкортостан",
        "татария" => "республика татарстан",
        "хмао"
        | "хмао-югра"
        | "хмао - югра"
        | "югра"
        | "ханты-мансийский автономный округ-югра"
        | "ханты-мансийский автономный округ - югра"
        | "ханты-мансийский автономный округ — югра" => {
            "ханты-мансийский автономный округ"
        }
        "янао" => "ямало-ненецкий автономный округ",
        "чувашия" | "чувашская республика - чувашия" | "чувашская республика — чувашия" => {
            "чувашская республика"
        }
        "удмуртия" => "удмуртская республика",
        "чечня" => "чеченская республика",
        "тува" => "республика тыва",
        "карачаево-черкесия" => "карачаево-черкесская республика",
        "кабардино-балкария" => "кабардино-балкарская республика",
        "кузбасс"
        | "кемеровская область - кузбасс"
        | "кемеровская область — кузбасс"
        | "кемеровская область-кузбасс" => "кемеровская область",
        "чукотка" => "чукотский автономный округ",
        "камчатка" => "камчатский край",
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

/// Каждое слово ввода — начало своего слова названия, порядок не важен:
/// «Свердловская обл.», «Татарстан», «Уральский округ» (судебный). Середина
/// слова не считается: «Омская область» — не «Костромская область».
fn words_fit(name: &str, input: &str) -> bool {
    let split = |s: &str| -> Vec<String> {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect()
    };
    let mut have = split(name);
    let want = split(input);
    !want.is_empty()
        && want.iter().all(|w| {
            // Точное слово важнее начала: иначе оно достанется другому слову ввода.
            let at = have
                .iter()
                .position(|h| h == w)
                .or_else(|| have.iter().position(|h| h.starts_with(w.as_str())));
            at.map(|i| have.swap_remove(i)).is_some()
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
    // Однозначное совпадение по словам («Свердловская» → «Свердловская область»).
    let contains: Vec<&DictEntry> = entries
        .iter()
        .filter(|e| words_fit(&norm(&e.name), &n))
        .collect();
    if contains.len() == 1 && n.chars().count() >= 4 {
        return Lookup::Found(contains[0].clone());
    }
    let mut scored: Vec<(usize, &DictEntry)> = entries
        .iter()
        .map(|e| {
            let en = norm(&e.name);
            let d = if words_fit(&en, &n) || n.contains(&en) {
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

/// Арбитражные судебные округа и начала названий их регионов (статья 24
/// закона об арбитражных судах, № 1-ФКЗ). В фильтре сайта у арбитража — только
/// округ, а спрашивают регион.
const DISTRICTS: [(&str, &[&str]); 10] = [
    (
        "Волго-Вятский судебный округ",
        &[
            "Владимирская",
            "Ивановская",
            "Кировская",
            "Костромская",
            "Нижегородская",
            "Республика Коми",
            "Республика Марий Эл",
            "Республика Мордовия",
            "Чувашская",
            "Ярославская",
        ],
    ),
    (
        "Восточно-Сибирский судебный округ",
        &[
            "Забайкальский",
            "Иркутская",
            "Красноярский",
            "Республика Бурятия",
            "Республика Саха",
            "Республика Тыва",
            "Республика Хакасия",
        ],
    ),
    (
        "Дальневосточный судебный округ",
        &[
            "Амурская",
            "Еврейская",
            "Камчатский",
            "Магаданская",
            "Приморский",
            "Сахалинская",
            "Хабаровский",
            "Чукотский",
        ],
    ),
    (
        "Западно-Сибирский судебный округ",
        &[
            "Алтайский",
            "Кемеровская",
            "Новосибирская",
            "Омская",
            "Республика Алтай",
            "Томская",
            "Тюменская",
            "Ханты-Мансийский",
            "Ямало-Ненецкий",
        ],
    ),
    ("Московский судебный округ", &["Город Москва", "Московская"]),
    (
        "Поволжский судебный округ",
        &[
            "Астраханская",
            "Волгоградская",
            "Пензенская",
            "Республика Татарстан",
            "Самарская",
            "Саратовская",
            "Ульяновская",
        ],
    ),
    (
        "Северо-Западный судебный округ",
        &[
            "Архангельская",
            "Вологодская",
            "Город Санкт-Петербург",
            "Калининградская",
            "Ленинградская",
            "Мурманская",
            "Ненецкий",
            "Новгородская",
            "Псковская",
            "Республика Карелия",
            "Тверская",
        ],
    ),
    (
        "Северо-Кавказский судебный округ",
        &[
            "Кабардино-Балкарская",
            "Карачаево-Черкесская",
            "Краснодарский",
            "Республика Адыгея",
            "Республика Дагестан",
            "Республика Ингушетия",
            "Республика Калмыкия",
            "Республика Северная Осетия",
            "Ростовская",
            "Ставропольский",
            "Чеченская",
        ],
    ),
    (
        "Уральский судебный округ",
        &[
            "Курганская",
            "Оренбургская",
            "Пермский",
            "Республика Башкортостан",
            "Свердловская",
            "Удмуртская",
            "Челябинская",
        ],
    ),
    (
        "Центральный судебный округ",
        &[
            "Белгородская",
            "Брянская",
            "Воронежская",
            "Калужская",
            "Курская",
            "Липецкая",
            "Орловская",
            "Республика Крым",
            "Рязанская",
            "Севастополь",
            "Смоленская",
            "Тамбовская",
            "Тульская",
        ],
    ),
];

/// Арбитражный округ региона по названию из справочника общей юрисдикции.
fn district_of(region: &str) -> Option<&'static str> {
    DISTRICTS
        .iter()
        .find(|(_, regions)| regions.iter().any(|r| region.starts_with(r)))
        .map(|(d, _)| *d)
}

impl Dicts {
    /// Регион, переданный арбитражу вместо округа: название региона и, если
    /// известен, его округ из справочника раздела. `None` — это не регион.
    pub fn region_for_arbitral(&self, value: &str) -> Option<(String, Option<String>)> {
        let Lookup::Found(e) = self.lookup_area(Section::Regular, value) else {
            return None;
        };
        // Код без названия у разделов означает разное: регионом не считается.
        if value.trim() == e.code {
            return None;
        }
        let district = district_of(&e.name).filter(|d| {
            self.section(Section::Arbitral)
                .area
                .iter()
                .any(|x| x.name == *d)
        });
        Some((e.name, district.map(str::to_string)))
    }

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
    fn every_region_has_one_district() {
        let d = Dicts::embedded();
        let districts: Vec<String> = d
            .section(Section::Arbitral)
            .area
            .into_iter()
            .map(|e| e.name)
            .collect();
        for (name, _) in DISTRICTS {
            assert!(districts.iter().any(|x| x == name), "{name}");
        }
        for e in d.section(Section::Regular).area {
            let n = DISTRICTS
                .iter()
                .filter(|(_, r)| r.iter().any(|r| e.name.starts_with(r)))
                .count();
            let want = usize::from(e.name != "Территории за пределами РФ");
            assert_eq!(n, want, "{}", e.name);
        }
        assert_eq!(
            d.region_for_arbitral("Свердловская обл."),
            Some((
                "Свердловская область".into(),
                Some("Уральский судебный округ".into())
            ))
        );
        assert_eq!(d.region_for_arbitral("1027"), None);
        assert_eq!(d.region_for_arbitral("Галактика"), None);
    }

    #[test]
    fn everyday_region_names() {
        let d = Dicts::embedded();
        for (typed, name) in [
            ("Чувашия", "Чувашская Республика"),
            ("Удмуртия", "Удмуртская Республика"),
            ("Тува", "Республика Тыва"),
            ("Кузбасс", "Кемеровская область"),
            ("Омская", "Омская область"),
            ("Алания", "Республика Северная Осетия-Алания"),
        ] {
            match d.lookup_area(Section::Regular, typed) {
                Lookup::Found(e) => assert_eq!(e.name, name, "{typed}"),
                other => panic!("{typed}: {other:?}"),
            }
        }
        // У мировых судей Омской области нет: чужая не подставляется и не
        // предлагается первой.
        match d.lookup_area(Section::Magistrate, "Омская область") {
            Lookup::NotFound { suggestions } => {
                assert_ne!(suggestions[0], "Костромская область", "{suggestions:?}")
            }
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
