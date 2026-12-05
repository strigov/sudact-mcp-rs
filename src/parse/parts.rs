//! Части текста акта (architecture.md, 6.2): шапка, описательная часть
//! («УСТАНОВИЛ:»), резолютивная («РЕШИЛ:», «ПОСТАНОВИЛ:», «ОПРЕДЕЛИЛ:»,
//! «ПРИГОВОРИЛ:», в том числе вразрядку). Чтение частями и поиск фрагментов.
//!
//! **Все смещения — в символах, а не в байтах.**

use std::sync::LazyLock;

use regex::{Match, Regex};

use super::text::{byte_offset, char_offset, fold, fold_char};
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
static OPERATIVE: LazyLock<Regex> =
    LazyLock::new(|| marker_regex(&["РЕШИЛ", "ПОСТАНОВИЛ", "ОПРЕДЕЛИЛ", "ПРИГОВОРИЛ"]));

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
/// резолютивный маркер — начало резолютивной; конец шапки — начало описательной
/// части, иначе резолютивной, иначе первые 1500 символов.
pub fn mark_parts(text: &str) -> TextParts {
    let reasoning_start = markers(&REASONING, text)
        .next()
        .map(|m| char_offset(text, m.start()));
    let operative_start = markers(&OPERATIVE, text)
        .last()
        .map(|m| char_offset(text, m.start()));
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
}

/// Фрагменты вокруг вхождений `needle` (без учёта регистра, различия «е»/«ё»
/// и числа пробельных символов подряд: «суд решил» находит «суд\n\nРЕШИЛ»),
/// по `radius` символов с каждой стороны; пересекающиеся окна сливаются;
/// не больше `max` фрагментов.
pub fn find_fragments(text: &str, needle: &str, radius: usize, max: usize) -> Vec<Fragment> {
    let needle = fold(needle)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if needle.is_empty() || max == 0 {
        return Vec::new();
    }
    let chars: Vec<char> = text.chars().collect();
    // Свёрнутый текст: серии пробельных символов схлопнуты в один пробел;
    // `orig[i]` — номер исходного символа для i-го символа свёртки.
    let mut hay = String::with_capacity(text.len());
    let mut orig: Vec<usize> = Vec::with_capacity(chars.len());
    for (i, c) in chars.iter().copied().map(fold_char).enumerate() {
        if c == ' ' && hay.ends_with(' ') {
            continue;
        }
        hay.push(c);
        orig.push(i);
    }
    let needle_chars = needle.chars().count();
    let mut windows: Vec<(usize, usize)> = Vec::new();
    let (mut seen_byte, mut seen_char) = (0, 0);
    let mut from = 0;
    while let Some(pos) = hay[from..].find(&needle) {
        let byte = from + pos;
        seen_char += hay[seen_byte..byte].chars().count();
        seen_byte = byte;
        // Границы совпадения в исходных символах.
        let first = orig[seen_char];
        let last = orig[seen_char + needle_chars - 1] + 1;
        let start = first.saturating_sub(radius);
        let end = last.saturating_add(radius).min(chars.len());
        match windows.last_mut() {
            Some(w) if start <= w.1 => w.1 = w.1.max(end),
            _ => {
                if windows.len() == max {
                    break;
                }
                windows.push((start, end));
            }
        }
        from = byte + needle.len();
    }
    windows
        .into_iter()
        .map(|(s, e)| Fragment {
            offset: s,
            text: chars[s..e].iter().collect(),
        })
        .collect()
}

/// До `max_chars` символов с `offset`; второе значение — смещение продолжения,
/// если текст не кончился.
pub fn slice_chars(text: &str, offset: usize, max_chars: usize) -> (String, Option<usize>) {
    let total = text.chars().count();
    if offset >= total {
        return (String::new(), None);
    }
    let end = offset.saturating_add(max_chars).min(total);
    let s = &text[byte_offset(text, offset)..byte_offset(text, end)];
    (s.to_string(), (end < total).then_some(end))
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
}
