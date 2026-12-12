//! Нормализация номера дела.
//!
//! sudact и суды пишут номера по-разному: латинская «A» вместо кириллической,
//! пробелы, разные дефисы. Нормализованный вид — кириллица, верхний регистр,
//! без пробелов: `А60-5533/2025` (casuslegal-synergy.md, 4.1).

use std::sync::LazyLock;

use regex::Regex;

/// Латинские буквы, похожие на кириллические, → кириллица.
fn latin_to_cyrillic(c: char) -> char {
    match c {
        'A' => 'А',
        'B' => 'В',
        'C' => 'С',
        'E' => 'Е',
        'H' => 'Н',
        'K' => 'К',
        'M' => 'М',
        'O' => 'О',
        'P' => 'Р',
        'T' => 'Т',
        'X' => 'Х',
        'Y' => 'У',
        _ => c,
    }
}

fn is_dash(c: char) -> bool {
    matches!(
        c,
        '-' | '\u{2010}'
            | '\u{2011}'
            | '\u{2012}'
            | '\u{2013}'
            | '\u{2014}'
            | '\u{2015}'
            | '\u{2212}'
    )
}

/// Нормализует номер дела. Возвращает `None` для строки без цифр.
pub fn normalize_case_number(input: &str) -> Option<String> {
    let s = input.trim().trim_start_matches('№').trim();
    let s = s
        .strip_prefix("Дело")
        .or_else(|| s.strip_prefix("дело"))
        .or_else(|| s.strip_prefix("ДЕЛО"))
        .unwrap_or(s)
        .trim()
        .trim_start_matches('№')
        .trim();
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_whitespace() {
            continue;
        }
        let c = if is_dash(c) { '-' } else { c };
        let c = if c == '\\' { '/' } else { c };
        for u in c.to_uppercase() {
            out.push(latin_to_cyrillic(u));
        }
    }
    let out = out
        .trim_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | '(' | ')'))
        .to_string();
    if out.chars().any(|c| c.is_ascii_digit()) {
        Some(out)
    } else {
        None
    }
}

/// Ключ для нестрогого сравнения: нормализованный номер, у каждой группы цифр
/// убраны ведущие нули (`02-10759/2025` и `2-10759/2025` совпадают).
pub fn case_number_key(input: &str) -> Option<String> {
    let n = normalize_case_number(input)?;
    let mut out = String::with_capacity(n.len());
    let mut digits = String::new();
    let flush = |digits: &mut String, out: &mut String| {
        if !digits.is_empty() {
            let t = digits.trim_start_matches('0');
            out.push_str(if t.is_empty() { "0" } else { t });
            digits.clear();
        }
    };
    for c in n.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        } else {
            flush(&mut digits, &mut out);
            out.push(c);
        }
    }
    flush(&mut digits, &mut out);
    Some(out)
}

/// Совпадают ли два номера дела после нормализации.
pub fn case_numbers_match(a: &str, b: &str) -> bool {
    match (case_number_key(a), case_number_key(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

static CASE_IN_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    // У арбитражного номера достаточно года, у общей юрисдикции
    // «05-0300/15/2026» и «2-567/2025-1» нельзя обрывать на первой группе.
    // Границы слова исключают совпадения внутри более длинного номера.
    let base = r"\s*[-‐‑‒–—―−]\s*[0-9]+\s*[/\\]\s*[0-9]{2,4}";
    let tail = r"(?:\s*[/\\]\s*[0-9]+|[-‐‑‒–—―−][а-яёa-z0-9]+)*";
    Regex::new(&format!(
        r"(?i)\b([АA]\s*[0-9]{{1,2}}{base}|[0-9]{{1,3}}[а-яёa-z]{{0,3}}{base}{tail})(?:\b|г\.)"
    ))
    .expect("regex")
});

/// Все номера дел, встреченные в тексте, в нормализованном виде (без повторов).
pub fn find_case_numbers(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in CASE_IN_TEXT.captures_iter(text) {
        if let Some(n) = normalize_case_number(&m[1])
            && !out.contains(&n)
        {
            out.push(n);
        }
    }
    out
}

/// Есть ли в тексте номер, совпадающий с заданным (нестрого).
pub fn text_mentions_case(text: &str, case_number: &str) -> bool {
    let Some(key) = case_number_key(case_number) else {
        return false;
    };
    find_case_numbers(text)
        .iter()
        .any(|n| case_number_key(n).as_deref() == Some(key.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_latin_and_spaces() {
        assert_eq!(
            normalize_case_number("A60-5533/2025").unwrap(),
            "А60-5533/2025"
        );
        assert_eq!(
            normalize_case_number(" а60 – 5533 / 2025 ").unwrap(),
            "А60-5533/2025"
        );
        assert_eq!(
            normalize_case_number("№ 2-12729/2025").unwrap(),
            "2-12729/2025"
        );
        assert_eq!(
            normalize_case_number("Дело № А40-1/2024").unwrap(),
            "А40-1/2024"
        );
        assert_eq!(
            normalize_case_number("ДЕЛО № A40-1/2024").unwrap(),
            "А40-1/2024"
        );
        assert!(normalize_case_number("без номера").is_none());
    }

    #[test]
    fn key_ignores_leading_zeros() {
        assert!(case_numbers_match("02-10759/2025", "2-10759/2025"));
        assert!(case_numbers_match("А60-5533/2025", "A60-5533/2025"));
        assert!(!case_numbers_match("А60-5533/2025", "А60-8698/2025"));
        assert!(case_numbers_match("2-100/2025", "2-100/2025"));
        assert!(!case_numbers_match("2-100/2025", "2-1/2025"));
    }

    #[test]
    fn finds_numbers_in_text() {
        let t = "17 декабря 2025 года Дело №  А60-5533/2025 \n и дело № А60-8698/2025";
        assert_eq!(find_case_numbers(t), vec!["А60-5533/2025", "А60-8698/2025"]);
        assert!(text_mentions_case(t, "A60-5533/2025"));
        assert!(!text_mentions_case(t, "А60-1/2025"));
    }

    #[test]
    fn keeps_complete_numbers_and_rejects_embedded_fragments() {
        let text = r"Дело № 05-0300/15/2026, 2-567/2025-1, A 3 — 7 \ 05.";
        assert_eq!(
            find_case_numbers(text),
            vec!["05-0300/15/2026", "2-567/2025-1", "А3-7/05"]
        );
        assert!(!text_mentions_case(text, "5-300/15"));
        assert!(!text_mentions_case(text, "2-567/2025"));
        assert!(find_case_numbers("ХА60-5533/2025, А60-5533/20251").is_empty());
        assert!(text_mentions_case(
            "Дело № А60-5533/2025г.",
            "А60-5533/2025"
        ));
    }
}
