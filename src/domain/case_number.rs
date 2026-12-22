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

/// «г.» после года — не часть номера: «2-1234/2025г.» → «2-1234/2025».
static YEAR_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:/\d{4}|/\d{2}|-(?:19|20)\d{2})Г$").expect("regex"));

/// Номер общей юрисдикции с годом из двух цифр в конце: «2-6793/25».
static SHORT_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\d{1,3}(?:/\d{1,2})?[А-ЯЁ]{0,3}(?:-\d+){1,4})/(\d{2})$").expect("regex")
});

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
    let mut out = out
        .trim_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | '(' | ')'))
        .to_string();
    if YEAR_WORD.is_match(&out) {
        out.pop();
    }
    if out.chars().any(|c| c.is_ascii_digit()) {
        Some(out)
    } else {
        None
    }
}

/// Слова и знаки перед номером: «по делу №», «гражданское дело N», «номер дела:».
/// Латинская N снимается только перед цифрой или «А».
static BEFORE_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(?:номер\s+)?(?:по\s+)?(?:[а-яё]+(?:ое|ому|ого)\s+)?(?:дел[оауе]\b\s*)?:?\s*(?:№|No\.?\s*[0-9АA(]|N\.?\s*[0-9АA(]|)")
        .expect("regex")
});

/// Что сайты судов пишут после номера: «~ М-567/2024», «(2-12729/2025;)»,
/// «от 28.12.2025».
static AFTER_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*(?:[(\[~;,]|\bот\s+\d).*$").expect("regex"));

/// «А-60-8698/2025»: лишний дефис после «А».
static DASH_AFTER_A: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b[АA]\s*[-‐‑‒–—―−]\s*(\d{1,2}\s*[-‐‑‒–—―−]\s*\d)").expect("regex")
});

/// Производство Верховного Суда: «305-ЭС25-1234», «5-КГ25-10-К2».
static SUPREME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{1,3}-[А-ЯЁ]{2,3}\d{2}-\d+").expect("regex"));

/// Строка целиком — номер Верховного Суда, без приклеившихся слов.
static SUPREME_ONLY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:\d{1,3}-[А-ЯЁ]{2,3}\d{2}-\d+(?:-[А-ЯЁ]?\d+)?|(?:АКПИ|АПЛ|АЛ)\d{2}-\d+)$")
        .expect("regex")
});

/// То же среди слов: «Определение ВС РФ № 5-КГ25-12-К2», «решение № АКПИ25-123».
static SUPREME_IN_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:\d{1,3}-[А-ЯЁA-Z]{2,3}\d{2}-\d+(?:-[А-ЯЁA-Z]?\d+)?|(?:АКПИ|АПЛ|АЛ)\d{2}-\d+)\b",
    )
    .expect("regex")
});

/// Есть ли в строке номер дела — а не просто цифры, как в `doc_id` или в пути
/// закона. Возвращает номер.
pub fn case_number_in(input: &str) -> Option<String> {
    let n = user_case_number(input)?;
    // Хвост длиннее одной группы («/19-45-1234») поиск номера в тексте не берёт.
    let numbered = find_case_numbers(&n)
        .first()
        .is_some_and(|found| n.starts_with(found.as_str()));
    (SUPREME.is_match(&n) || numbered).then_some(n)
}

/// Номер дела, как его передаёт пользователь или модель: с карточки суда
/// («2-1234/2024 ~ М-567/2024»), из справочной системы («N А60-8698/2025»), со
/// словами («по делу № …»). Для текста акта — [`normalize_case_number`].
pub fn user_case_number(input: &str) -> Option<String> {
    // УИД рядом с номером («№ 2-413/2026 УИД 55RS0034-…») номером не считается.
    let bare = UID.replace_all(input, " ");
    let input = if bare.chars().any(|c| c.is_ascii_digit()) {
        &*bare
    } else {
        input
    };
    let input = &*DASH_AFTER_A.replace_all(input, "А$1");
    let start = BEFORE_NUMBER.find(input).map_or(0, |m| {
        let s = m.as_str();
        // Цифра или «А» после N — уже номер.
        let own = s
            .chars()
            .next_back()
            .filter(|c| c.is_ascii_digit() || matches!(c, 'А' | 'а' | 'A' | 'a' | '('))
            .filter(|_| s.contains(['N', 'n']))
            .map_or(0, char::len_utf8);
        m.end() - own
    });
    let rest = &input[start..];
    let rest = AFTER_NUMBER.find(rest).map_or(rest, |m| &rest[..m.start()]);
    // «(2-123/2025)»: скобка вокруг самого номера, а не хвост.
    let n = normalize_case_number(rest).or_else(|| normalize_case_number(&input[start..]))?;
    // «5-КГ25-12-К2 (2-413/2024; 33-1234/2024)»: в скобках — номера нижестоящих судов.
    if SUPREME_ONLY.is_match(&n) {
        return Some(n);
    }
    // «Определение по делу № …», «… Арбитражный суд Свердловской области»: слова
    // приклеились к номеру, как и второй номер через «и». Берётся первый номер
    // ввода; о других говорит [`other_numbers`].
    static WORDS: LazyLock<Regex> = LazyLock::new(|| Regex::new("[А-ЯЁ]{4}|№").expect("regex"));
    let numbers = find_case_numbers(input);
    let glued = numbers
        .first()
        .is_some_and(|first| match n.strip_prefix(first.as_str()) {
            Some(rest) => rest.starts_with(char::is_alphabetic),
            None => !n.contains(first.as_str()),
        });
    if glued || WORDS.is_match(&n) || numbers.len() > 1 && find_case_numbers(&n) != numbers[..1] {
        let first = numbers.into_iter().next().or_else(|| {
            let m = SUPREME_IN_TEXT.find(input)?;
            normalize_case_number(m.as_str())
        });
        return first.or(Some(n));
    }
    Some(n)
}

/// Другие номера дел в той же строке: поиск идёт по одному.
pub fn other_numbers(input: &str, taken: &str) -> Vec<String> {
    let input = DASH_AFTER_A.replace_all(input, "А$1");
    let mut numbers = find_case_numbers(&input);
    // Номера Верховного Суда общий поиск не узнаёт.
    for m in SUPREME_IN_TEXT.find_iter(&input) {
        numbers.extend(normalize_case_number(m.as_str()).filter(|n| !numbers.contains(n)));
    }
    numbers.retain(|n| !taken.starts_with(n.as_str()));
    numbers
}

/// Ключ для нестрогого сравнения: нормализованный номер, у каждой группы цифр
/// убраны ведущие нули (`02-10759/2025` и `2-10759/2025` совпадают), год из двух
/// цифр дополнен до четырёх (`2-6793/25` и `2-6793/2025` совпадают).
pub fn case_number_key(input: &str) -> Option<String> {
    let n = normalize_case_number(input)?;
    let n = SHORT_YEAR.replace(&n, |c: &regex::Captures<'_>| {
        let century = if &c[2] >= "90" { "19" } else { "20" };
        format!("{}/{century}{}", &c[1], &c[2])
    });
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
    // «3/1-55/2026» (мера пресечения), «2-1-1234/2025» (постоянное присутствие),
    // «2-1234-05-422/2025» (участок): дробь в индексе и несколько групп.
    let groups = r"(?:[-‐‑‒–—―−][0-9]+){0,3}\s*[-‐‑‒–—―−]\s*[0-9]+\s*[/\\]\s*(?:[0-9]\s*[/\\]\s*)?[0-9]{2,4}";
    Regex::new(&format!(
        r"(?i)\b([АA]\s*[0-9]{{1,2}}{base}|[0-9]{{1,3}}(?:/[0-9]{{1,2}})?[а-яёa-z]{{0,3}}{groups}{tail})(?:\b|г\b\.?)"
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

/// Номер дела общей юрисдикции: индекс из цифр (с буквой или без), номер, год.
/// Две буквы подряд — уже арбитраж («17АП-…») или Верховный Суд («5-КГ25-…»).
static GENERAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^0*(\d{1,3})(?:/\d{1,3})?(?:-?([А-ЯЁ])-?|-)\d+(?:[-/]\d+)*$").expect("regex")
});

/// Номер общей юрисдикции («2-413/2026», «2А-15/2025», «05-0300/15/2026»). Он
/// уникален только внутри суда: один и тот же номер есть у десятков дел.
pub fn is_general_number(number: &str) -> bool {
    number_index(number).is_some()
}

/// Индекс номера общей юрисдикции: цифры без ведущих нулей и буква после них.
/// «2А-1540/2017» → `("2", "А")`, «4-А-296/2017» → `("4", "А")`.
pub fn number_index(number: &str) -> Option<(String, String)> {
    let n = normalize_case_number(number)?;
    let c = GENERAL.captures(&n)?;
    let letter = c.get(2).map_or("", |m| m.as_str());
    Some((c[1].to_string(), letter.to_string()))
}

/// УИД — уникальный идентификатор дела; один у актов всех инстанций:
/// «55RS0034-01-2026-000619-75».
static UID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^0-9])(\d{2}\s?[a-zа-я]{2}\s?\d{4}\s?[-–—]\s?\d{2}\s?[-–—]\s?\d{4}\s?[-–—]\s?\d{6}\s?[-–—]\s?\d{2})(?:[^0-9]|$)",
    )
    .expect("regex")
});

/// Первый УИД в тексте: без пробелов, буквы суда латинские («РС» → «RS»).
pub fn case_uid(text: &str) -> Option<String> {
    let found = UID.captures(text)?;
    Some(
        found[1]
            .chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(char::to_uppercase)
            .map(|c| match c {
                'М' => 'M',
                'Р' => 'R',
                'С' => 'S',
                'О' => 'O',
                'А' => 'A',
                'В' => 'V',
                'К' => 'K',
                'Г' => 'G',
                '–' | '—' => '-',
                c => c,
            })
            .collect(),
    )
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

    /// Слова вокруг номера не попадают в поиск ни с какой стороны.
    #[test]
    fn words_around_the_number() {
        for (input, number) in [
            ("Определение по делу № А60-5533/2025", "А60-5533/2025"),
            (
                "А60-5533/2025 Арбитражный суд Свердловской области",
                "А60-5533/2025",
            ),
            ("решение Тарского городского суда 2-413/2026", "2-413/2026"),
            ("2-413/2026 года", "2-413/2026"),
            ("А40-251346/19-45-1234", "А40-251346/19-45-1234"),
            ("17АП-11424/2025-ГК", "17АП-11424/2025-ГК"),
            ("305-ЭС25-1234", "305-ЭС25-1234"),
            (
                "решение АС Свердловской области по делу № А-60-8698/2025",
                "А60-8698/2025",
            ),
            ("дело А60-5533/2025 и А60-1/2024", "А60-5533/2025"),
            ("Определение ВС РФ № 5-КГ25-12-К2", "5-КГ25-12-К2"),
            (
                "Определение ВС РФ от 15.01.2026 № 305-ЭС25-1234",
                "305-ЭС25-1234",
            ),
        ] {
            assert_eq!(user_case_number(input).as_deref(), Some(number), "{input}");
            assert_eq!(case_number_in(input).as_deref(), Some(number), "{input}");
        }
        assert_eq!(
            user_case_number("решение № АКПИ25-123").as_deref(),
            Some("АКПИ25-123")
        );
        let two = "дело А60-5533/2025 и А-60-1/2024";
        assert_eq!(other_numbers(two, "А60-5533/2025"), ["А60-1/2024"]);
        // Первым назван номер Верховного Суда или один из двух через «и».
        for (input, number, others) in [
            (
                "5-КГ25-12-К2 (2-413/2024; 33-1234/2024)",
                "5-КГ25-12-К2",
                vec!["2-413/2024", "33-1234/2024"],
            ),
            (
                "305-ЭС25-1234 по делу № А40-12345/2024",
                "А40-12345/2024",
                vec!["305-ЭС25-1234"],
            ),
            (
                "2-413/2026г. и 2-414/2026г.",
                "2-413/2026",
                vec!["2-414/2026"],
            ),
            (
                "17АП-11424/2025-ГК и А60-1/2025",
                "17АП-11424/2025-ГК",
                vec!["А60-1/2025"],
            ),
            (
                "2-413/2026 УИД 55RS0034-01-2026-000619-75",
                "2-413/2026",
                vec![],
            ),
            (
                "УИД 55RS0034-01-2026-000619-75, дело № 2-413/2026",
                "2-413/2026",
                vec![],
            ),
        ] {
            assert_eq!(user_case_number(input).as_deref(), Some(number), "{input}");
            assert_eq!(other_numbers(input, number), others, "{input}");
        }
        for one in ["А40-251346/19-45-1234", "2-1234/2024 ~ М-567/2024"] {
            let taken = user_case_number(one).unwrap();
            assert!(other_numbers(one, &taken).is_empty(), "{one}");
        }
        for other in [
            "regular/T13cdsfA411P",
            "doc_id: T13cdsfA411P",
            "T13cdsfA411P.",
            "ст. 330 ГК РФ",
            "gk-rf-chast1/razdel-III/statia-330",
            "330",
        ] {
            assert_eq!(case_number_in(other), None, "{other}");
        }
    }

    #[test]
    fn general_numbers_and_their_index() {
        for (n, index) in [
            ("2-413/2026", ("2", "")),
            ("02-0567/2025", ("2", "")),
            ("2а-1540/2017", ("2", "А")),
            ("4-А-296/2017", ("4", "А")),
            ("44A-2746/2017", ("44", "А")),
            ("05-0300/15/2026", ("5", "")),
            ("3/1-55/2026", ("3", "")),
            ("2-1-1234/2025", ("2", "")),
            ("2-567/2025-1", ("2", "")),
        ] {
            assert!(is_general_number(n), "{n}");
            let (digits, letter) = number_index(n).unwrap();
            assert_eq!((digits.as_str(), letter.as_str()), index, "{n}");
        }
        for n in [
            "А60-5533/2025",
            "17АП-11424/2025-ГК",
            "5-КГ25-10-К2",
            "5-АД25-10",
            "305-ЭС25-1234",
            "Ф09-1234/25",
            "2025",
        ] {
            assert!(!is_general_number(n), "{n}");
            assert_eq!(number_index(n), None, "{n}");
        }
    }

    #[test]
    fn uid_from_snippets() {
        for (text, uid) in [
            (
                "Дело № 2-413/2026 год УИД 55RS0034-01-2026-000619-75 ЗАОЧНОЕ РЕШЕНИЕ",
                Some("55RS0034-01-2026-000619-75"),
            ),
            (
                "Дело № 2-413/2026 УИД24RS0046-01-2025-006358-53 ЗАОЧНОЕ",
                Some("24RS0046-01-2025-006358-53"),
            ),
            (
                "УИД 24рс0040–02–2026–000071–89",
                Some("24RS0040-02-2026-000071-89"),
            ),
            (
                "59МS0001-01-2026-000001-10",
                Some("59MS0001-01-2026-000001-10"),
            ),
            // Буквы областного и гарнизонного судов кириллицей.
            (
                "УИД 55ОС0000-01-2025-000012-33",
                Some("55OS0000-01-2025-000012-33"),
            ),
            (
                "УИД 55ГВ0001-01-2026-000019-75",
                Some("55GV0001-01-2026-000019-75"),
            ),
            ("УИД <НОМЕР> ОПРЕДЕЛЕНИЕ", None),
            ("счёт 40817810099910004312", None),
        ] {
            assert_eq!(case_uid(text).as_deref(), uid, "{text}");
        }
    }

    #[test]
    fn year_word_and_short_year() {
        for s in ["2-1234/2025г.", "2-1234/2025 г.", "2-1234/2025г"] {
            assert_eq!(normalize_case_number(s).unwrap(), "2-1234/2025", "{s}");
        }
        assert!(case_numbers_match("2-6793/25", "02-6793/2025"));
        assert!(case_numbers_match("3/1-55/26", "3/1-55/2026"));
        assert!(!case_numbers_match("5-300/15", "05-0300/15/2026"));
        assert!(!case_numbers_match("2-6793/25", "2-6793/2024"));
        assert!(case_numbers_match("2-1/98", "2-1/1998"));
    }

    #[test]
    fn number_from_a_court_card() {
        for (input, number) in [
            ("2-1234/2024 ~ М-567/2024", "2-1234/2024"),
            ("02-10759/2025~М-8070/2025", "02-10759/2025"),
            ("2-3262/2026 (2-12729/2025;) ~ М-8796/2025", "2-3262/2026"),
            ("дело №2-10759/2025 от 28.12.2025", "2-10759/2025"),
            ("2-10759/2025 г.", "2-10759/2025"),
            ("по делу № А60-8698/2025", "А60-8698/2025"),
            ("Номер дела: А60-8698/2025", "А60-8698/2025"),
            ("гражданское дело № 2-1/2025", "2-1/2025"),
            ("N А60-8698/2025", "А60-8698/2025"),
            ("N 2-1/2025", "2-1/2025"),
            ("No. А60-8698/2025", "А60-8698/2025"),
            ("No 2-1/2025", "2-1/2025"),
            ("(2-123/2025)", "2-123/2025"),
            ("А40-12345/2020-12-34Г", "А40-12345/2020-12-34Г"),
            ("2-567/2025-1", "2-567/2025-1"),
            ("М-8070/2025", "М-8070/2025"),
            ("A60-8698/2025", "А60-8698/2025"),
            ("А-60-8698/2025", "А60-8698/2025"),
            // Составные номера остаются целыми.
            ("3/2-15/2024", "3/2-15/2024"),
            ("17АП-11424/2025-ГК", "17АП-11424/2025-ГК"),
            ("А60-8698/19-45-1234", "А60-8698/19-45-1234"),
            ("05-0300/15/2026", "05-0300/15/2026"),
            ("5-КГ25-12-К2", "5-КГ25-12-К2"),
            ("АКПИ25-123", "АКПИ25-123"),
        ] {
            assert_eq!(user_case_number(input).as_deref(), Some(number), "{input}");
        }
        assert_eq!(user_case_number("без номера"), None);
    }

    #[test]
    fn compound_indexes_are_read_whole() {
        for (text, number) in [
            ("по делу № 3/1-55/2026", "3/1-55/2026"),
            ("материал № 4/17-123/2026", "4/17-123/2026"),
            ("Дело № 2-1-1234/2025", "2-1-1234/2025"),
            ("Дело № 2-1234-05-422/2025", "2-1234-05-422/2025"),
            ("Дело № 2-1/2025г от 5 мая", "2-1/2025"),
            ("дело № 33а-1234/2025", "33А-1234/2025"),
            ("Дело № 05-0300/5/2026", "05-0300/5/2026"),
            ("п. 5 - 1-55/2026", "1-55/2026"),
        ] {
            assert_eq!(find_case_numbers(text), vec![number], "{text}");
        }
        // Материал о мере пресечения — не уголовное дело с тем же хвостом номера.
        assert!(!text_mentions_case("по делу № 3/1-55/2026", "1-55/2026"));
        assert!(!text_mentions_case("дело № 2-1-1234/2025", "1-1234/2025"));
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
