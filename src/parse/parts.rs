//! Части текста акта (architecture.md, 6.2): шапка, описательная часть
//! («УСТАНОВИЛ:»), резолютивная («РЕШИЛ:», «ПОСТАНОВИЛ:», «ОПРЕДЕЛИЛ:»,
//! «ПРИГОВОРИЛ:», «ПРИКАЗЫВАЕТ:», в том числе вразрядку). Чтение частями и
//! поиск фрагментов.
//!
//! **Все смещения — в символах, а не в байтах.**

use std::sync::LazyLock;

use regex::{Match, Regex};

use super::text::{byte_offset, char_offset, fold_char};
use crate::domain::TextParts;

/// Длина шапки, если в тексте нет ни описательной, ни резолютивной части.
pub const HEAD_FALLBACK_CHARS: usize = 1500;

/// Разделитель в обрезанном тексте на месте пропуска.
pub const GAP: &str = "\n[…]\n";

/// Пробелы между буквами слова, написанного вразрядку (без перевода строки).
const SPACING: &str = r"[\p{Zs}\t]{0,3}";

/// Регулярное выражение для слов-маркеров: «РЕШИЛ», «Р Е Ш И Л», «решила», …
fn marker_regex(words: &[&str]) -> Regex {
    let alts: Vec<String> = words
        .iter()
        .map(|w| {
            w.chars()
                .map(|c| regex::escape(c.encode_utf8(&mut [0; 4])))
                .collect::<Vec<_>>()
                .join(SPACING)
        })
        .collect();
    let pattern = format!(r"(?i)\b(?:{})(?:{SPACING}[АИ])?\b", alts.join("|"));
    Regex::new(&pattern).expect("regex")
}

static REASONING: LazyLock<Regex> = LazyLock::new(|| marker_regex(&["УСТАНОВИЛ"]));
static OPERATIVE: LazyLock<Regex> = LazyLock::new(|| {
    marker_regex(&[
        "РЕШИЛ",
        "ПОСТАНОВИЛ",
        "ОПРЕДЕЛИЛ",
        "ПРИГОВОРИЛ",
        "ПРИКАЗАЛ",
        "ПРИКАЗЫВАЕТ",
        "ПРИКАЗЫВАЮ",
    ])
});

/// На каком расстоянии (в символах) от своего резолютивного маркера ищется
/// начало цитаты с чужим: «…изложить в редакции: «РЕШИЛ: …». Дальше непарная
/// кавычка — скорее опечатка в мотивировке.
const QUOTED_MARKER_CHARS: usize = 1500;

/// Сколько чужих маркеров подряд пропускается: каждый шаг просматривает остаток
/// текста, и без предела цена на враждебном тексте росла бы квадратично.
const QUOTED_MARKERS_MAX: usize = 5;

/// Перед чужим резолютивом: «…изложить в следующей редакции:». Кавычек тогда может не быть.
static EDITION_BEFORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:редакции|содержания)\s*:\s*[«"„“]?\s*(?:руководствуясь[^\n]{0,300}\s+(?:суд\s+)?)?$"#)
        .expect("regex")
});

/// Кавычка, которая открывается перед самым резолютивом: «вместо "РЕШИЛ:»,
/// «читать: «Суд, руководствуясь ст. 194 ГПК РФ, РЕШИЛ:». Чётность кавычек во всём
/// отрезке не годится: в «ООО "Торговый дом "Ромашка"» их обычно три.
static QUOTE_BEFORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:[«„]|(?:^|[\s(])["“])\s?(?:[^\n«»„“”"]{0,60}\s+)?(?:руководствуясь[^\n]{0,300}\s+(?:суд\s+)?)?$"#)
        .expect("regex")
});

/// Маркер резолютивной части: последний, но не внутри цитаты другого акта.
/// Апелляция приводит решение в новой редакции, определение об опечатке —
/// исправляемый резолютив; их «РЕШИЛ:» — не начало этого акта.
fn operative_marker<'t>(text: &'t str) -> Option<Match<'t>> {
    let mut ops: Vec<Match<'t>> = markers(&OPERATIVE, text).collect();
    let mut last = ops.pop()?;
    for _ in 0..QUOTED_MARKERS_MAX {
        let Some(prev) = ops.pop() else {
            break;
        };
        let between = &text[prev.end()..last.start()];
        // Байтовый предел проверяется первым: цена шага ограничена.
        if between.len() > QUOTED_MARKER_CHARS * 4
            || between.chars().count() > QUOTED_MARKER_CHARS
            || !(EDITION_BEFORE.is_match(between)
                || (QUOTE_BEFORE.is_match(between)
                    && text[last.end()..].contains(['»', '"', '“', '”'])))
        {
            break;
        }
        last = prev;
    }
    Some(last)
}

/// Пропускает пробелы до конца строки (перевод строки не пропускается).
fn skip_inline_ws(s: &str) -> &str {
    s.trim_start_matches(|c: char| c != '\n' && c.is_whitespace())
}

/// Слово-маркер, а не повествование («суд определил взыскать»): заглавными
/// буквами или вразрядку и с двоеточием либо концом строки после; в начале
/// строки с двоеточием; в любом написании с двоеточием в конце строки.
fn is_marker(text: &str, m: &Match<'_>) -> bool {
    let word = m.as_str();
    // Назад — только по пробелам: цена ограничена пробелами перед словом, а не длиной
    // строки (иначе длинная строка из маркеров разбирается квадратично).
    let at_line_start = text[..m.start()]
        .chars()
        .rev()
        .find(|&c| c == '\n' || !c.is_whitespace())
        .is_none_or(|c| c == '\n');
    let after = skip_inline_ws(&text[m.end()..]);
    let eol = |s: &str| s.is_empty() || s.starts_with('\n');
    let colon = after.starts_with(':');
    let colon_eol = colon && eol(skip_inline_ws(&after[1..]));
    let upper = word
        .chars()
        .filter(|c| c.is_alphabetic())
        .all(char::is_uppercase);
    let spaced = word.chars().any(char::is_whitespace);
    ((upper || spaced) && (colon || eol(after))) || (at_line_start && colon) || colon_eol
}

fn markers<'t>(re: &Regex, text: &'t str) -> impl Iterator<Item = Match<'t>> {
    re.find_iter(text).filter(move |m| is_marker(text, m))
}

/// Размечает текст: первая «УСТАНОВИЛ:» — начало описательной части; **последний**
/// резолютивный маркер вне цитаты — начало резолютивной; конец шапки — начало описательной
/// части, иначе резолютивной, иначе первые 1500 символов.
pub fn mark_parts(text: &str) -> TextParts {
    let reasoning_start = markers(&REASONING, text)
        .next()
        .map(|m| char_offset(text, m.start()));
    let operative_start = operative_marker(text).map(|m| char_offset(text, m.start()));
    let head_end = reasoning_start
        .or(operative_start)
        .unwrap_or_else(|| text.chars().count().min(HEAD_FALLBACK_CHARS));
    TextParts {
        head_end,
        reasoning_start,
        operative_start,
    }
}

/// Шапка: текст до `head_end`.
pub fn head<'a>(text: &'a str, parts: &TextParts) -> &'a str {
    &text[..byte_offset(text, parts.head_end)]
}

/// Резолютивная часть: от последнего резолютивного маркера до конца текста.
pub fn operative<'a>(text: &'a str, parts: &TextParts) -> Option<&'a str> {
    parts
        .operative_start
        .map(|start| &text[byte_offset(text, start)..])
}

/// Перенос `trim_operative` оригинала: первые `head_chars` символов и до
/// `tail_chars` символов от **последнего** резолютивного маркера; на месте
/// пропуска — `"\n[…]\n"`. Без маркера — начало и последние `tail_chars` символов.
pub fn trim_operative(text: &str, head_chars: usize, tail_chars: usize) -> String {
    let total = text.chars().count();
    if total <= head_chars {
        return text.to_string();
    }
    let head_end = byte_offset(text, head_chars);
    match mark_parts(text).operative_start {
        Some(op) => {
            let tail_end = op.saturating_add(tail_chars).min(total);
            if op <= head_chars {
                // Резолютив начинается в пределах начала: один кусок без пропуска.
                text[..byte_offset(text, tail_end.max(head_chars))].to_string()
            } else {
                let start = byte_offset(text, op);
                let end = byte_offset(text, tail_end);
                format!("{}{GAP}{}", &text[..head_end], &text[start..end])
            }
        }
        None if total <= head_chars.saturating_add(tail_chars) => text.to_string(),
        None => {
            let start = byte_offset(text, total - tail_chars);
            format!("{}{GAP}{}", &text[..head_end], &text[start..])
        }
    }
}

/// Фрагмент текста вокруг совпадения.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fragment {
    /// Смещение начала фрагмента в символах.
    pub offset: usize,
    pub text: String,
    /// Начало первого совпадения в исходном тексте и число совпадений в окне.
    pub match_offset: usize,
    pub match_count: usize,
}

/// Поиск по нормализованным символам. Префиксная функция Кнута — Морриса —
/// Пратта позволяет читать акт по мере надобности. Память для поиска зависит
/// только от длины фразы, даже при длинных сериях пробелов между словами.
#[derive(Debug)]
pub(crate) struct TextSearch {
    pattern: Vec<char>,
    prefix: Vec<usize>,
    whole_word: bool,
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl TextSearch {
    pub(crate) fn new(needle: &str, whole_word: bool) -> Self {
        let pattern: Vec<_> = needle
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .map(fold_char)
            .collect();
        let mut prefix = vec![0; pattern.len()];
        for i in 1..pattern.len() {
            let mut k = prefix[i - 1];
            while k > 0 && pattern[i] != pattern[k] {
                k = prefix[k - 1];
            }
            if pattern[i] == pattern[k] {
                prefix[i] = k + 1;
            }
        }
        Self {
            pattern,
            prefix,
            whole_word,
        }
    }

    /// Неперекрывающиеся совпадения [начало, конец) с исходными смещениями.
    /// Даже если offset попал внутрь слова, левую границу сверяем по всему акту.
    fn matches(&self, text: &str, offset: usize) -> impl Iterator<Item = (usize, usize)> {
        let start = byte_offset(text, offset);
        let mut prev = text[..start].chars().next_back();
        let mut input = text[start..].chars().enumerate().peekable();
        // Для совпавшего префикса помним позиции символов и их левых соседей.
        let mut matched = std::collections::VecDeque::new();
        std::iter::from_fn(move || {
            if self.pattern.is_empty() {
                return None;
            }
            while let Some((i, raw)) = input.next() {
                let left = prev.replace(raw);
                let c = fold_char(raw);
                if c == ' ' && left.is_some_and(char::is_whitespace) {
                    continue;
                }
                while !matched.is_empty() && c != self.pattern[matched.len()] {
                    let keep = self.prefix[matched.len() - 1];
                    matched.drain(..matched.len() - keep);
                }
                if c != self.pattern[matched.len()] {
                    continue;
                }
                matched.push_back((offset + i, left));
                if matched.len() == self.pattern.len() {
                    let (first, before) = matched[0];
                    if self.whole_word
                        && (before.is_some_and(word_char)
                            || input.peek().is_some_and(|&(_, after)| word_char(after)))
                    {
                        let keep = self.prefix[matched.len() - 1];
                        matched.drain(..matched.len() - keep);
                        continue;
                    }
                    matched.clear();
                    return Some((first, offset + i + 1));
                }
            }
            None
        })
    }

    pub(crate) fn contains(&self, text: &str) -> bool {
        self.matches(text, 0).next().is_some()
    }

    /// Второе значение — начало первого невыданного совпадения. Ограничиваем
    /// и суммарный объём, иначе частое слово склеивает окна во весь акт.
    /// Первое совпадение с контекстом всегда берём целиком, чтобы продолжение
    /// продвигалось даже для фразы с очень длинными пробельными промежутками.
    pub(crate) fn fragments(
        &self,
        text: &str,
        offset: usize,
        radius: usize,
        max: usize,
        budget: usize,
    ) -> (Vec<Fragment>, Option<usize>) {
        struct Window {
            start: usize,
            end: usize,
            first: usize,
            count: usize,
        }
        let mut windows: Vec<Window> = Vec::new();
        let mut used = 0;
        let mut next = None;
        for (first, last) in self.matches(text, offset) {
            let start = first.saturating_sub(radius);
            let end = last.saturating_add(radius);
            if let Some(w) = windows.last_mut().filter(|w| start <= w.end) {
                let extra = end - w.end;
                if extra > budget.saturating_sub(used) {
                    w.end = w.end.min(first);
                    next = Some(first);
                    break;
                }
                w.end = end;
                w.count += 1;
                used += extra;
            } else {
                if windows.len() == max
                    || (!windows.is_empty() && end - start > budget.saturating_sub(used))
                {
                    next = Some(first);
                    break;
                }
                windows.push(Window {
                    start,
                    end,
                    first,
                    count: 1,
                });
                used += end - start;
            }
        }
        // Окна упорядочены: не пересчитываем смещение от начала акта для каждого.
        let mut rest = text;
        let mut base = 0;
        let fragments = windows
            .into_iter()
            .map(|w| {
                let from = byte_offset(rest, w.start - base);
                let to = from + byte_offset(&rest[from..], w.end - w.start);
                let fragment = Fragment {
                    offset: w.start,
                    text: rest[from..to].to_string(),
                    match_offset: w.first,
                    match_count: w.count,
                };
                rest = &rest[to..];
                base = w.end;
                fragment
            })
            .collect();
        (fragments, next)
    }
}

/// Фрагменты вокруг вхождений `needle` (без учёта регистра, различия «е»/«ё»
/// и числа пробельных символов подряд: «суд решил» находит «суд\n\nРЕШИЛ»),
/// по `radius` символов с каждой стороны; пересекающиеся окна сливаются;
/// не больше `max` фрагментов.
pub fn find_fragments(text: &str, needle: &str, radius: usize, max: usize) -> Vec<Fragment> {
    TextSearch::new(needle, false)
        .fragments(text, 0, radius, max, usize::MAX)
        .0
}

/// До `max_chars` символов с `offset`; второе значение — смещение продолжения,
/// если текст не кончился.
pub fn slice_chars(text: &str, offset: usize, max_chars: usize) -> (String, Option<usize>) {
    let rest = &text[byte_offset(text, offset)..];
    let end = byte_offset(rest, max_chars);
    let next = (end < rest.len()).then(|| offset + max_chars);
    (rest[..end].to_string(), next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str, char_offset: usize) -> String {
        text.chars().skip(char_offset).take(12).collect()
    }

    #[test]
    fn regular_markers() {
        let t = "Дело № 2-1/2025\nРЕШЕНИЕ\nсуд в составе\nУСТАНОВИЛ:\nИстец просил. Суд определил взыскать.\n\
                 РЕШИЛ:\nИск удовлетворить.";
        let p = mark_parts(t);
        assert_eq!(at(t, p.reasoning_start.unwrap()), "УСТАНОВИЛ:\nИ");
        assert_eq!(at(t, p.operative_start.unwrap()), "РЕШИЛ:\nИск у");
        assert_eq!(p.head_end, p.reasoning_start.unwrap());
        assert_eq!(head(t, &p), "Дело № 2-1/2025\nРЕШЕНИЕ\nсуд в составе\n");
        assert_eq!(operative(t, &p), Some("РЕШИЛ:\nИск удовлетворить."));
    }

    #[test]
    fn spaced_and_lowercase_markers() {
        let t = "шапка\nУ С Т А Н О В И Л :\nтекст\nсуд, руководствуясь ст. 194 ГПК РФ, решил:\n\
                 первое\nП О С Т А Н О В И Л А\nвторое";
        let p = mark_parts(t);
        assert_eq!(at(t, p.reasoning_start.unwrap()), "У С Т А Н О ");
        assert_eq!(at(t, p.operative_start.unwrap()), "П О С Т А Н ");

        let t = "шапка\nустановил:\nсуд определил: взыскать\nОпределил:\nвзыскать";
        let p = mark_parts(t);
        assert_eq!(at(t, p.reasoning_start.unwrap()), "установил:\nс");
        assert_eq!(at(t, p.operative_start.unwrap()), "Определил:\nв");
    }

    #[test]
    fn narrative_is_not_a_marker() {
        let t = "Суд установил, что стороны заключили договор. Суд определил взыскать неустойку.\n\
                 Решением суда постановлено взыскать.";
        let p = mark_parts(t);
        assert_eq!(p.reasoning_start, None);
        assert_eq!(p.operative_start, None);
        assert_eq!(p.head_end, t.chars().count());
    }

    #[test]
    fn last_operative_marker_wins() {
        let t = "ОПРЕДЕЛИЛ:\nпервое\nУСТАНОВИЛА:\nтекст\nОПРЕДЕЛИЛА:\nитог";
        let p = mark_parts(t);
        assert_eq!(at(t, p.operative_start.unwrap()), "ОПРЕДЕЛИЛА:\n");
        assert_eq!(at(t, p.reasoning_start.unwrap()), "УСТАНОВИЛА:\n");
    }

    #[test]
    fn quoted_operative_of_another_act_is_not_ours() {
        let t = "УСТАНОВИЛ:\nтекст\nПОСТАНОВИЛ:\nРешение изменить, изложив резолютивную часть \
                 в следующей редакции:\n«РЕШИЛ:\nВзыскать 50 000 руб.»\nВ остальной части отказать.";
        let p = mark_parts(t);
        assert!(at(t, p.operative_start.unwrap()).starts_with("ПОСТАНОВИЛ:"));
        let t = "УСТАНОВИЛ:\nопечатка\nОПРЕДЕЛИЛ:\nИсправить опечатку: вместо \"РЕШИЛ:\nВзыскать 5\" читать иначе.";
        let p = mark_parts(t);
        assert!(at(t, p.operative_start.unwrap()).starts_with("ОПРЕДЕЛИЛ:"));
        // Пересказ решения в мотивировке: кавычки закрыты — свой резолютив ниже.
        let t = "УСТАНОВИЛ:\nсуд «Ромашки» РЕШИЛ:\nвзыскать.\nПОСТАНОВИЛ:\nоставить без изменения.";
        let p = mark_parts(t);
        assert!(at(t, p.operative_start.unwrap()).starts_with("ПОСТАНОВИЛ:"));
        // Новая редакция без кавычек.
        let t = "УСТАНОВИЛ:\nтекст\nПОСТАНОВИЛ:\nРешение изменить, изложив в следующей редакции:\nРЕШИЛ:\nВзыскать.";
        let p = mark_parts(t);
        assert!(at(t, p.operative_start.unwrap()).starts_with("ПОСТАНОВИЛ:"));
        // Вложенные кавычки названия закрыты одной: свой резолютив — последний.
        let t = "УСТАНОВИЛ:\nсуд РЕШИЛ:\nвзыскать с ООО «ПКО «Феникс».\nПОСТАНОВИЛ:\nотменить.";
        let p = mark_parts(t);
        assert!(at(t, p.operative_start.unwrap()).starts_with("ПОСТАНОВИЛ:"));
        // Прямые кавычки вложены, и их нечётное число: свой резолютив — последний.
        let t = "УСТАНОВИЛ:\nсуд РЕШИЛ:\nвзыскать с ООО \"Торговый дом \"Ромашка\" 100 руб.\n\
                 ПОСТАНОВИЛ:\nРешение отменить. В иске к ООО \"Торговый дом \"Ромашка\" отказать.";
        let p = mark_parts(t);
        assert!(at(t, p.operative_start.unwrap()).starts_with("ПОСТАНОВИЛ:"));
        // Цитата с вводными словами.
        let t = "УСТАНОВИЛ:\nописка\nОПРЕДЕЛИЛ:\nИсправить: читать «Суд, руководствуясь ст. 194 ГПК РФ, РЕШИЛ:\nвзыскать 5».";
        let p = mark_parts(t);
        assert!(at(t, p.operative_start.unwrap()).starts_with("ОПРЕДЕЛИЛ:"));
        // Так выглядит разобранная страница: абзацы через пустую строку.
        for (own, t) in [
            (
                "ПОСТАНОВИЛ:",
                "УСТАНОВИЛ:\n\nтекст\n\nПОСТАНОВИЛ:\n\nРешение изменить, изложив в следующей \
                 редакции:\n\n«Руководствуясь ст. 194-198 ГПК РФ, суд\n\nРЕШИЛ:\n\nВзыскать 50 000 руб.»",
            ),
            (
                "ПОСТАНОВИЛ:",
                "УСТАНОВИЛ:\n\nтекст\n\nПОСТАНОВИЛ:\n\nРешение изменить, изложив в следующей \
                 редакции:\n\nРуководствуясь ст. 194-198 ГПК РФ,\n\nсуд\n\nРЕШИЛ:\n\nВзыскать 50 000 руб.",
            ),
            (
                "ОПРЕДЕЛИЛ:",
                "УСТАНОВИЛ:\n\nописка\n\nОПРЕДЕЛИЛ:\n\nИсправить описку, читать: «Суд, \
                 руководствуясь ст. 194 ГПК РФ,\n\nРЕШИЛ:\n\nвзыскать 5».",
            ),
        ] {
            let p = mark_parts(t);
            assert!(at(t, p.operative_start.unwrap()).starts_with(own), "{t}");
        }
        // Непарная кавычка далеко от своего резолютива к цитате не уводит.
        let t = format!(
            "УСТАНОВИЛ:\nсуд РЕШИЛ:\nвзыскать с ООО «Ромашка {}\nПОСТАНОВИЛ:\nотменить.",
            "довод ".repeat(400)
        );
        let p = mark_parts(&t);
        assert!(at(&t, p.operative_start.unwrap()).starts_with("ПОСТАНОВИЛ:"));
    }

    #[test]
    fn court_order_has_an_operative_part() {
        for word in [
            "ПРИКАЗЫВАЕТ:",
            "П Р И К А З Ы В А Е Т :",
            "ПРИКАЗАЛ:",
            "ПРИКАЗЫВАЮ:",
        ] {
            let t = format!("СУДЕБНЫЙ ПРИКАЗ\nмировой судья\n{word}\nвзыскать 10 000 руб.");
            let p = mark_parts(&t);
            assert!(operative(&t, &p).unwrap().starts_with(word), "{word}");
        }
    }

    #[test]
    fn head_fallback() {
        let t = "ж".repeat(2000);
        let p = mark_parts(&t);
        assert_eq!(p.head_end, HEAD_FALLBACK_CHARS);
        assert_eq!(head(&t, &p).chars().count(), HEAD_FALLBACK_CHARS);
        assert_eq!(operative(&t, &p), None);
    }

    #[test]
    fn offsets_are_chars_not_bytes() {
        // Кириллица — по два байта на символ: байтовое смещение было бы вдвое больше.
        let t = "ёёёё\nУСТАНОВИЛ:\nя\nРЕШИЛ:\nя";
        let p = mark_parts(t);
        assert_eq!(p.reasoning_start, Some(5));
        assert_eq!(p.operative_start, Some(18));
        let (s, next) = slice_chars(t, 5, 10);
        assert_eq!(s, "УСТАНОВИЛ:");
        assert_eq!(next, Some(15));
        let (s, next) = slice_chars(t, 18, 100);
        assert_eq!(s, "РЕШИЛ:\nя");
        assert_eq!(next, None);
        assert_eq!(slice_chars(t, 100, 10), (String::new(), None));
    }

    #[test]
    fn trim_operative_like_original() {
        let body = "м".repeat(100);
        let t = format!("ШАПКА{body}\nРЕШИЛ:\nиск удовлетворить{body}");
        let out = trim_operative(&t, 5, 13);
        assert_eq!(out, "ШАПКА\n[…]\nРЕШИЛ:\nиск уд");

        // Маркер внутри начала — один кусок без пропуска.
        let t = format!("РЕШИЛ:\nиск{body}");
        assert_eq!(trim_operative(&t, 3, 5), "РЕШИЛ");
        assert_eq!(trim_operative(&t, 3, 9), "РЕШИЛ:\nис");

        // Без маркера — начало и конец.
        let t = format!("начало{body}конец");
        assert_eq!(trim_operative(&t, 6, 5), "начало\n[…]\nконец");
        // Короткий текст не режется.
        assert_eq!(trim_operative("коротко", 100, 100), "коротко");
        assert_eq!(trim_operative("коротко", 3, 10), "коротко");
    }

    #[test]
    fn fragments() {
        let t =
            "Неустойка снижена. ... В силу ст. 333 ГК РФ НЕУСТОЙКА уменьшена; неустойка — мера.";
        let f = find_fragments(t, "неустойка", 3, 10);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].offset, 0);
        assert_eq!(f[0].text, "Неустойка сн");
        assert_eq!(f[1].text, "РФ НЕУСТОЙКА ум");
        assert_eq!(
            t.chars().skip(f[1].offset).take(5).collect::<String>(),
            "РФ НЕ"
        );

        // Пересекающиеся окна сливаются.
        let f = find_fragments("ёлка елка ЁЛКА", "елка", 2, 10);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].text, "ёлка елка ЁЛКА");

        assert_eq!(find_fragments(t, "неустойка", 3, 1).len(), 1);
        assert!(find_fragments(t, "  ", 3, 10).is_empty());
        assert!(find_fragments(t, "отсутствует", 3, 10).is_empty());
    }

    #[test]
    fn fragments_across_whitespace_runs() {
        // Разрыв абзаца («\n\n») и неразрывные пробелы не мешают поиску фразы.
        let t = "руководствуясь ст.199 ГПК РФ, суд\n\nРЕШИЛ:\n\nИск удовлетворить.";
        let f = find_fragments(t, "суд решил", 2, 10);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].text, ", суд\n\nРЕШИЛ:\n");
        assert_eq!(
            t.chars().skip(f[0].offset).take(5).collect::<String>(),
            ", суд"
        );
        // Серии пробелов в искомой строке тоже схлопываются.
        assert_eq!(
            find_fragments(t, " суд \t решил ", 0, 10)[0].text,
            "суд\n\nРЕШИЛ"
        );
        let t = "в составе\u{a0}\u{a0}председательствующего\n \nсудьи Иванова";
        let f = find_fragments(t, "в составе председательствующего судьи", 0, 10);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].offset, 0);
        assert_eq!(
            f[0].text,
            "в составе\u{a0}\u{a0}председательствующего\n \nсудьи"
        );
        // Смещения после серии пробелов остаются исходными.
        let f = find_fragments("а\n\n\nб  неустойка", "неустойка", 1, 10);
        assert_eq!(f[0].offset, 6);
        assert_eq!(f[0].text, " неустойка");
    }

    #[test]
    fn matching_uses_original_boundaries_and_keeps_partial_prefixes() {
        let exact = TextSearch::new("иск", true);
        let text = "поиск иска _иск иск2 ИСК. иск";
        let found = exact.matches(text, 2).collect::<Vec<_>>();
        assert_eq!(found.len(), 2);
        for (i, j) in found {
            assert_eq!(
                text.chars()
                    .skip(i)
                    .take(j - i)
                    .collect::<String>()
                    .to_lowercase(),
                "иск"
            );
        }
        assert!(!exact.contains("иск_1"));
        assert!(exact.contains("«ИСК»"));
        assert!(exact.matches(text, usize::MAX).next().is_none());
        assert_eq!(slice_chars(text, usize::MAX, 1), (String::new(), None));
        assert_eq!(slice_chars("ёж", 1, usize::MAX), ("ж".to_string(), None));
        assert_eq!(
            TextSearch::new("аааб", false).matches("аааааб", 0).next(),
            Some((2, 6))
        );
        // Неподходящая левая граница первого совпадения не должна скрыть второе.
        assert_eq!(
            TextSearch::new("а а", true).matches("ба  а а", 0).next(),
            Some((4, 7))
        );
        let (f, next) =
            TextSearch::new("ёж      ёж", false).fragments("x ЕЖ\n ЁЖ    еж еж", 0, 0, 1, 100);
        assert_eq!(f[0].text, "ЕЖ\n ЁЖ");
        assert_eq!(next, Some(12));
    }
}
