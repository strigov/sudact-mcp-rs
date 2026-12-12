//! Точное название суда для фильтра sudact.
//!
//! Фильтр суда сайт принимает только в виде своего автодополнения
//! (`/autocomplete/<раздел>/court/`): «9 ААС (Девятый арбитражный апелляционный
//! суд)», «АС Свердловской области», «Никулинский районный суд (Город Москва)».
//! На любое другое название — и на сокращение, и на полное официальное — он
//! отвечает «Произошла ошибка: Вы выбрали несуществующий суд»
//! (`tests/fixtures/sudact/2026-12-10/doc_ajax_arbitral_court_rejected.json`).

use std::collections::HashSet;

/// Нижний регистр, «ё» → «е», всё, кроме букв и цифр, — пробел; пробелы схлопнуты.
fn norm(s: &str) -> String {
    let spaced: String = s
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'ё' => 'е',
            c if c.is_alphanumeric() => c,
            _ => ' ',
        })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Предел числа вариантов суда в ответе (автодополнение сайта отдаёт не больше 10).
pub const MAX_COURT_VARIANTS: usize = 10;

/// Итог подбора точного названия суда в одном разделе.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CourtPick {
    /// Название, которое сайт примет в фильтре.
    Found(String),
    /// Автодополнение не знает такого суда.
    NotFound,
    /// Несколько судов, выбрать однозначно нельзя (не больше [`MAX_COURT_VARIANTS`]).
    Ambiguous(Vec<String>),
}

/// Формы ввода для автодополнения судов. Сайт пишет «АС …» вместо «Арбитражный
/// суд …» и на полное название ничего не находит: «Арбитражный суд Свердловской
/// области» → «АС Свердловской области», «Арбитражный суд Московского округа» →
/// «ФАС МО (ФАС Московского округа)» по «АС Московского округа».
pub fn court_terms(term: &str) -> Vec<String> {
    let term = term.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = vec![term.clone()];
    let lower = term.to_lowercase();
    const FULL: &str = "арбитражный суд ";
    if lower.starts_with(FULL) {
        let rest: String = term.chars().skip(FULL.chars().count()).collect();
        if !rest.trim().is_empty() {
            out.push(format!("АС {}", rest.trim()));
        }
    }
    out
}

/// Выбор из вариантов автодополнения. Автодополнение ищет по подстроке, поэтому
/// «Семнадцатый арбитражный апелляционный суд» находит и 17, и 18 ААС
/// («Вос-семнадцатый»), а «9 ААС» — и 19 ААС. Порядок: вариант, совпадающий
/// с вводом; единственный вариант; единственный, где каждое слово ввода —
/// целое слово названия; иначе неоднозначность.
pub fn pick_court(term: &str, variants: &[String]) -> CourtPick {
    let want = norm(term);
    if let Some(v) = variants.iter().find(|v| norm(v) == want) {
        return CourtPick::Found(v.clone());
    }
    match variants {
        [] => return CourtPick::NotFound,
        [one] => {
            // Автодополнение ищет подстроку даже при единственном ответе.
            let name = norm(one);
            if want
                .split_whitespace()
                .filter(|w| w.bytes().all(|c| c.is_ascii_digit()))
                .any(|n| !name.split_whitespace().any(|w| w == n))
            {
                return CourtPick::NotFound;
            }
            return CourtPick::Found(one.clone());
        }
        _ => {}
    }
    let words: Vec<&str> = want.split_whitespace().collect();
    let whole: Vec<&String> = variants
        .iter()
        .filter(|v| {
            let name = norm(v);
            let have: HashSet<&str> = name.split_whitespace().collect();
            !words.is_empty() && words.iter().all(|w| have.contains(w))
        })
        .collect();
    if let [one] = whole.as_slice() {
        return CourtPick::Found((*one).clone());
    }
    // Варианты с целыми словами — первыми.
    let mut listed: Vec<String> = whole.iter().map(|v| (*v).clone()).collect();
    for v in variants {
        if !listed.contains(v) {
            listed.push(v.clone());
        }
    }
    listed.truncate(MAX_COURT_VARIANTS);
    CourtPick::Ambiguous(listed)
}

/// Действие для суда, которого нет в автодополнении.
pub const COURT_NOT_FOUND_ACTION: &str = "Найдите точное название через sudact_find_court и передайте его в court без изменений. Сайт пишет арбитражные суды как «АС Свердловской области», «9 ААС», суды общей юрисдикции — «Никулинский районный суд (Город Москва)».";

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn terms_shorten_arbitration_court() {
        assert_eq!(court_terms("9 ААС"), v(&["9 ААС"]));
        assert_eq!(
            court_terms("Арбитражный  суд Свердловской области"),
            v(&[
                "Арбитражный суд Свердловской области",
                "АС Свердловской области"
            ])
        );
        assert_eq!(court_terms("арбитражный суд"), v(&["арбитражный суд"]));
    }

    #[test]
    fn single_variant_is_taken() {
        // autocomplete_arbitral_court_9aas.json
        let one = v(&["9 ААС (Девятый арбитражный апелляционный суд)"]);
        assert_eq!(
            pick_court("9 ААС", &one),
            CourtPick::Found("9 ААС (Девятый арбитражный апелляционный суд)".into())
        );
        assert_eq!(pick_court("9 ААС", &[]), CourtPick::NotFound);
        assert_eq!(pick_court("9 ААС", &v(&["19 ААС"])), CourtPick::NotFound);
        assert_eq!(
            pick_court("участок № 3", &v(&["Судебный участок № 32"])),
            CourtPick::NotFound
        );
    }

    #[test]
    fn exact_variant_wins_over_others() {
        let many = v(&[
            "Московский городской суд (Город Москва)",
            "Новомосковский городской суд (Тульская область)",
        ]);
        assert_eq!(
            pick_court("московский городской суд (город москва)", &many),
            CourtPick::Found("Московский городской суд (Город Москва)".into())
        );
    }

    #[test]
    fn whole_words_break_substring_ties() {
        // autocomplete_arbitral_court_17aas_words.json: «Вос-семнадцатый».
        let two = v(&[
            "17 ААС (Семнадцатый арбитражный апелляционный суд)",
            "18 ААС (Восемнадцатый арбитражный апелляционный суд)",
        ]);
        assert_eq!(
            pick_court("Семнадцатый арбитражный апелляционный суд", &two),
            CourtPick::Found("17 ААС (Семнадцатый арбитражный апелляционный суд)".into())
        );
        let nine = v(&[
            "9 ААС (Девятый арбитражный апелляционный суд)",
            "19 ААС (Девятнадцатый арбитражный апелляционный суд)",
        ]);
        assert_eq!(
            pick_court("9 ААС", &nine),
            CourtPick::Found("9 ААС (Девятый арбитражный апелляционный суд)".into())
        );
    }

    #[test]
    fn real_ambiguity_lists_variants() {
        let many = v(&[
            "Ленинский районный суд г. Ульяновска (Ульяновская область)",
            "Ленинский районный суд г. Астрахани (Астраханская область)",
        ]);
        assert_eq!(
            pick_court("Ленинский районный суд", &many),
            CourtPick::Ambiguous(many.clone())
        );
    }
}
