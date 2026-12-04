//! Реквизиты из шапки и концовки текста акта (architecture.md, 6.1).
//!
//! Правило скилла «заголовок sudact — не реквизиты» закреплено здесь: функция
//! получает только текст акта. Каждое значение сопровождается дословной цитатой
//! (точной подстрокой текста, не длиннее 200 символов). Неуверенно — пусто:
//! два разных номера дела в шапке, две разные даты изготовления и т. п. дают `None`.
//!
//! Даты — только этого акта. Шапка апелляционного акта часто пересказывает
//! реквизиты обжалуемого: «на решение … от 05.05.2025 (резолютивная часть объявлена
//! 28.04.2025, мотивированное решение изготовлено 20.05.2025)». Ключевая фраза,
//! перед которой в той же строке стоит ссылка на другой акт «<вид акта> … от <дата>»,
//! не учитывается.

use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;

use super::parts::mark_parts;
use super::text::{byte_offset, truncate_chars};
use crate::domain::case_number::{case_number_key, normalize_case_number};
use crate::domain::dates::find_dates;
use crate::domain::{Header, Quoted};

/// Шапка — до описательной или резолютивной части, но не длиннее этого.
const HEAD_MAX_CHARS: usize = 2500;
/// Концовка, где ищется дата изготовления в полном объёме.
const TAIL_CHARS: usize = 2000;
/// Предел длины цитаты.
const QUOTE_MAX_CHARS: usize = 200;

/// Номер дела: «2-10624/2025», «А60-5533/2025», «17АП-11424/2025-ГК», «33-1/2025 ~ М-1».
const CASE_TOKEN: &str = r"[0-9A-Za-zА-Яа-яЁё]{0,4}\d[0-9A-Za-zА-Яа-яЁё]*(?:\p{Zs}?[-‐‑‒–—−/]\p{Zs}?(?:\d[0-9A-Za-zА-Яа-яЁё]*|[A-ZА-ЯЁ]{1,4}\d*))*";

static DELO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\b(?:[Дд]ело|ДЕЛО)\s*№\s*\(?\s*(?P<num>{CASE_TOKEN})(?:\s*\))?"
    ))
    .expect("regex")
});

static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"№\s*\(?\s*(?P<num>{CASE_TOKEN})(?:\s*\))?")).expect("regex")
});

/// «Московский районный суд <адрес> в составе …» → название до «в составе».
static COURT_COMPOSITION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^[\p{Zs}\t]*(?P<court>[^\n]{3,200}?)[\p{Zs}\t]+в[\p{Zs}\t]+составе\b")
        .expect("regex")
});

static COURT_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:суд|суда|коллегия|президиум)\b").expect("regex"));

/// «Резолютивная часть решения объявлена / оглашена / принята / вынесена / подписана /
/// изготовлена …» — до даты. Ленивый промежуток берёт первый глагол в строке.
static RESOLUTIVE_ANNOUNCED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)резолютивн[а-яё]*\s+част[а-яё]*[^.\n]{0,80}?\b(?:объявлен|оглашен|принят|вынесен|подписан|изготовлен)[а-яё]*[\p{Zs}\t]*[:\-–—]?[\p{Zs}\t]*",
    )
    .expect("regex")
});

/// Признак фразы о полном тексте: фраза о резолютивной части через него не тянется
/// («(резолютивная часть), мотивированное решение изготовлено …»).
static FULL_TEXT_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)мотивированн|полн[а-яё]*\s+(?:объ?[её]м|текст)|окончательн").expect("regex")
});

/// Ссылка на другой акт с датой: «на решение Арбитражного суда … от 05.05.2025».
static OTHER_ACT_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(?:решени|определени|постановлени|приговор)[а-яё]*\b[^\n]{0,300}?\bот\s+[«"]?\d"#,
    )
    .expect("regex")
});

/// «Мотивированное решение в окончательной форме изготовлено 23.09.2026»,
/// «Полный текст решения изготовлен …», «Решение в полном объёме изготовлено …».
static FULL_KEY_FIRST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:в\s+полном\s+объ?[её]ме|в\s+окончательной\s+форме|мотивированн[а-яё]*|полный\s+текст)[^.\n]{0,80}?\b(?:изготовлен|составлен|принят|подготовлен)[а-яё]*[\p{Zs}\t]*[:\-–—]?[\p{Zs}\t]*",
    )
    .expect("regex")
});

/// «Решение изготовлено в окончательной форме 23.09.2026».
static FULL_VERB_FIRST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:изготовлен|составлен|принят)[а-яё]*\s+(?:в\s+полном\s+объ?[её]ме|в\s+окончательной\s+форме)[\p{Zs}\t]*[:\-–—]?[\p{Zs}\t]*",
    )
    .expect("regex")
});

/// «года», «г.» после даты — для цитаты.
static YEAR_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{Zs}\t]*(?:года|год|г\.)").expect("regex"));

/// Слова перед датой, которые указывают на другой документ или срок («договор от …»).
const NOT_ACT_DATE_PREFIX: &[&str] = &["от", "с", "со", "по", "до", "за"];

/// Реквизиты из текста акта.
pub fn extract_header(text: &str) -> Header {
    let parts = mark_parts(text);
    let head_end = byte_offset(text, parts.head_end.min(HEAD_MAX_CHARS));
    let tail_start =
        byte_offset(text, text.chars().count().saturating_sub(TAIL_CHARS)).max(head_end);
    let head = Region {
        text,
        start: 0,
        end: head_end,
    };
    let tail = Region {
        text,
        start: tail_start,
        end: text.len(),
    };
    let mut date_resolutive = find_date_resolutive(&head, &tail);
    let mut date_full = find_date_full(&head, &tail);
    // Полный текст не изготавливается раньше объявления резолютивной части: одна
    // из дат чужая, а какая — неизвестно.
    if let (Some(r), Some(f)) = (&date_resolutive, &date_full)
        && f.value < r.value
    {
        date_resolutive = None;
        date_full = None;
    }
    Header {
        court: find_court(head.as_str()),
        case_number: find_case_number(head.as_str()),
        act_kind: find_act_kind(head.as_str()),
        date_resolutive,
        date_full,
    }
}

/// Участок текста акта (байтовые границы).
struct Region<'a> {
    text: &'a str,
    start: usize,
    end: usize,
}

impl<'a> Region<'a> {
    fn as_str(&self) -> &'a str {
        &self.text[self.start..self.end]
    }
}

fn quoted<T>(value: T, quote: &str) -> Quoted<T> {
    Quoted {
        value,
        quote: truncate_chars(quote.trim(), QUOTE_MAX_CHARS)
            .trim_end()
            .to_string(),
    }
}

fn find_court(head: &str) -> Option<Quoted<String>> {
    for c in COURT_COMPOSITION.captures_iter(head) {
        let (Some(all), Some(court)) = (c.get(0), c.name("court")) else {
            continue;
        };
        let name = court.as_str().trim();
        if COURT_WORD.is_match(name) {
            return Some(quoted(name.to_string(), all.as_str()));
        }
    }
    // Отдельная строка с названием суда: «АРБИТРАЖНЫЙ СУД СВЕРДЛОВСКОЙ ОБЛАСТИ».
    head.split('\n').map(str::trim).find_map(|line| {
        let words = line.split_whitespace().count();
        let starts_upper = line.chars().next().is_some_and(char::is_uppercase);
        let plain = !line.contains(['.', ',', ';', ':', '«', '»', '"']);
        (starts_upper
            && plain
            && (2..=20).contains(&words)
            && line.chars().count() <= QUOTE_MAX_CHARS
            && COURT_WORD.is_match(line))
        .then(|| quoted(line.to_string(), line))
    })
}

fn find_case_number(head: &str) -> Option<Quoted<String>> {
    struct Hit<'a> {
        value: String,
        key: String,
        quote: &'a str,
    }
    let hit = |m: regex::Captures<'_>| -> Option<(usize, Hit<'_>)> {
        let all = m.get(0)?;
        let value = normalize_case_number(m.name("num")?.as_str())?;
        let key = case_number_key(&value)?;
        let quote = &head[all.start()..all.end()];
        Some((all.start(), Hit { value, key, quote }))
    };
    let at_line_start = |pos: usize| {
        head[..pos]
            .rsplit('\n')
            .next()
            .is_some_and(|p| p.trim().is_empty())
    };

    // Ступени: «Дело №» в начале строки; любое «дело №»; «№ X», где X похож на номер дела.
    let delo: Vec<(usize, Hit<'_>)> = DELO.captures_iter(head).filter_map(hit).collect();
    let (top, rest): (Vec<_>, Vec<_>) = delo.into_iter().partition(|(pos, _)| at_line_start(*pos));
    let numbered: Vec<(usize, Hit<'_>)> = NUMBER
        .captures_iter(head)
        .filter_map(hit)
        .filter(|(_, h)| h.value.contains(['-', '/']))
        .collect();
    let tier = [top, rest, numbered].into_iter().find(|t| !t.is_empty())?;
    let first = &tier[0].1;
    tier.iter()
        .all(|(_, h)| h.key == first.key)
        .then(|| quoted(first.value.clone(), first.quote))
}

/// Виды актов (без пробелов → как выводить).
static ACT_KINDS: LazyLock<Vec<(String, String)>> = LazyLock::new(|| {
    let mut kinds: Vec<String> = Vec::new();
    for prefix in [
        "",
        "ЗАОЧНОЕ ",
        "ДОПОЛНИТЕЛЬНОЕ ",
        "АПЕЛЛЯЦИОННОЕ ",
        "КАССАЦИОННОЕ ",
        "ЧАСТНОЕ ",
        "НАДЗОРНОЕ ",
    ] {
        for kind in ["РЕШЕНИЕ", "ОПРЕДЕЛЕНИЕ", "ПОСТАНОВЛЕНИЕ"] {
            kinds.push(format!("{prefix}{kind}"));
        }
    }
    for kind in [
        "ПРИГОВОР",
        "АПЕЛЛЯЦИОННЫЙ ПРИГОВОР",
        "КАССАЦИОННЫЙ ПРИГОВОР",
    ] {
        kinds.push(kind.to_string());
    }
    for of in [
        "",
        " РЕШЕНИЯ",
        " ОПРЕДЕЛЕНИЯ",
        " ПОСТАНОВЛЕНИЯ",
        " ПРИГОВОРА",
    ] {
        kinds.push(format!("РЕЗОЛЮТИВНАЯ ЧАСТЬ{of}"));
    }
    kinds.push("СУДЕБНЫЙ ПРИКАЗ".to_string());
    kinds.into_iter().map(|k| (compact(&k), k)).collect()
});

fn compact(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn find_act_kind(head: &str) -> Option<Quoted<String>> {
    head.split('\n').map(str::trim).find_map(|line| {
        let letters: Vec<char> = line.chars().filter(|c| c.is_alphabetic()).collect();
        if letters.len() < 5 || !letters.iter().all(|c| c.is_uppercase()) {
            return None;
        }
        let c = compact(line.trim_end_matches(['.', ':']));
        let c = c.strip_suffix("ИМЕНЕМРОССИЙСКОЙФЕДЕРАЦИИ").unwrap_or(&c);
        ACT_KINDS
            .iter()
            .find(|(k, _)| k == c)
            .map(|(_, display)| quoted(display.clone(), line))
    })
}

/// Дата, начинающаяся ровно с `pos` (после ключевых слов); конец — с учётом «года»/«г.».
fn date_at(text: &str, pos: usize) -> Option<(NaiveDate, usize)> {
    let window_end = pos + byte_offset(&text[pos..], 40);
    let d = find_dates(&text[pos..window_end])
        .into_iter()
        .next()
        .filter(|d| d.start == 0)?;
    let end = pos + d.end;
    let year_word = YEAR_WORD.find(&text[end..]).map_or(0, |m| m.end());
    Some((d.date, end + year_word))
}

/// Ключевая фраза в участке текста: сам участок и границы совпадения.
struct Phrase<'a> {
    text: &'a str,
    start: usize,
    end: usize,
}

/// Стоит ли перед позицией `pos` в той же строке ссылка на другой акт с датой.
fn refers_to_other_act(s: &str, pos: usize) -> bool {
    let line_start = s[..pos].rfind('\n').map_or(0, |i| i + 1);
    OTHER_ACT_REF.is_match(&s[line_start..pos])
}

/// Ключевые фразы этого акта в участках текста: без фраз из ссылки на другой акт
/// и без отвергнутых `reject`.
fn own_phrases<'a>(
    regions: &[&Region<'a>],
    patterns: &[&Regex],
    reject: fn(&str) -> bool,
) -> Vec<Phrase<'a>> {
    let mut found = Vec::new();
    for region in regions {
        let s = region.as_str();
        for re in patterns {
            for m in re.find_iter(s) {
                if reject(m.as_str()) || refers_to_other_act(s, m.start()) {
                    continue;
                }
                found.push(Phrase {
                    text: s,
                    start: m.start(),
                    end: m.end(),
                });
            }
        }
    }
    found
}

/// Дата сразу после ключевых фраз. Ни одной даты или разные даты — неуверенно, `None`.
fn phrase_date(phrases: &[Phrase<'_>]) -> Option<Quoted<NaiveDate>> {
    let found: Vec<(NaiveDate, &str)> = phrases
        .iter()
        .filter_map(|p| {
            let (date, end) = date_at(p.text, p.end)?;
            Some((date, &p.text[p.start..end]))
        })
        .collect();
    let (first_date, first_quote) = *found.first()?;
    found
        .iter()
        .all(|(d, _)| *d == first_date)
        .then(|| quoted(first_date, first_quote))
}

fn find_date_full(head: &Region<'_>, tail: &Region<'_>) -> Option<Quoted<NaiveDate>> {
    phrase_date(&own_phrases(
        &[head, tail],
        &[&FULL_KEY_FIRST, &FULL_VERB_FIRST],
        |_| false,
    ))
}

fn find_date_resolutive(head: &Region<'_>, tail: &Region<'_>) -> Option<Quoted<NaiveDate>> {
    // «Резолютивная часть … объявлена DATE»: если такая фраза этого акта есть, дата —
    // только из неё; без даты сразу после глагола или с разными датами — пусто, а не
    // первая дата шапки (у арбитража это дата полного текста).
    let phrases = own_phrases(&[head, tail], &[&RESOLUTIVE_ANNOUNCED], |m| {
        FULL_TEXT_KEY.is_match(m)
    });
    if !phrases.is_empty() {
        return phrase_date(&phrases);
    }
    // Иначе — первая дата шапки, кроме дат других документов и сроков («договор от …»),
    // дат в строке после ссылки на другой акт («на решение … от …») и дат сразу после
    // фразы о полном тексте («мотивированное решение изготовлено …»).
    let s = head.as_str();
    let full_text_dates: Vec<usize> = [&*FULL_KEY_FIRST, &*FULL_VERB_FIRST]
        .iter()
        .flat_map(|re| re.find_iter(s).map(|m| m.end()))
        .collect();
    find_dates(s).into_iter().find_map(|d| {
        if full_text_dates.contains(&d.start) || refers_to_other_act(s, d.start) {
            return None;
        }
        let before =
            s[..d.start].trim_end_matches(|c: char| c.is_whitespace() || c == '«' || c == '"');
        let word = before
            .rsplit(|c: char| !c.is_alphabetic())
            .next()
            .unwrap_or("")
            .to_lowercase();
        if NOT_ACT_DATE_PREFIX.contains(&word.as_str()) {
            return None;
        }
        let line_start = s[..d.start].rfind('\n').map_or(0, |i| i + 1);
        let line_end = s[d.end..].find('\n').map_or(s.len(), |i| d.end + i);
        let line = &s[line_start..line_end];
        let quote = if line.trim().chars().count() <= QUOTE_MAX_CHARS {
            line
        } else {
            &s[d.start..d.end]
        };
        Some(quoted(d.date, quote))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ymd(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    const REGULAR: &str = "Дело № (2-10624/2025) 16 апреля 2026 года\n\n78RS0№-08\n\nРЕШЕНИЕ\n\n\
        Именем Российской Федерации\n\nМосковский районный суд <адрес> в составе\n\n\
        председательствующего судьи\n\nКозлокова В.В.\n\nрассмотрев в судебном заседании дело по иску \
        о взыскании по договору от 12.03.2025,\n\nУСТАНОВИЛ:\n\nТекст.\n\nРЕШИЛ:\n\nИск удовлетворить.\n\n\
        Судья В.В. Козлоков\n\nМотивированное решение в окончательной форме изготовлено 23.09.2026";

    #[test]
    fn regular_head() {
        let h = extract_header(REGULAR);
        let court = h.court.unwrap();
        assert_eq!(court.value, "Московский районный суд <адрес>");
        assert_eq!(court.quote, "Московский районный суд <адрес> в составе");
        let n = h.case_number.unwrap();
        assert_eq!(n.value, "2-10624/2025");
        assert_eq!(n.quote, "Дело № (2-10624/2025)");
        let k = h.act_kind.unwrap();
        assert_eq!((k.value.as_str(), k.quote.as_str()), ("РЕШЕНИЕ", "РЕШЕНИЕ"));
        let r = h.date_resolutive.unwrap();
        assert_eq!(r.value, ymd(2026, 4, 16));
        assert_eq!(r.quote, "Дело № (2-10624/2025) 16 апреля 2026 года");
        let f = h.date_full.unwrap();
        assert_eq!(f.value, ymd(2026, 9, 23));
        assert_eq!(
            f.quote,
            "Мотивированное решение в окончательной форме изготовлено 23.09.2026"
        );
        for q in [&court.quote, &n.quote, &k.quote, &r.quote, &f.quote] {
            assert!(REGULAR.contains(q.as_str()), "цитата не из текста: {q}");
        }
    }

    #[test]
    fn arbitral_head() {
        let t = "АРБИТРАЖНЫЙ СУД СВЕРДЛОВСКОЙ ОБЛАСТИ\n620075 г. Екатеринбург, ул. Шарташская, д.4\n\
                 Именем Российской Федерации\nР Е Ш Е Н И Е\nг. Екатеринбург\n\
                 17 декабря 2025 года Дело №А60-5533/2025\n\
                 Резолютивная часть решения объявлена 10 декабря 2025 года\n\
                 Полный текст решения изготовлен 17 декабря 2025 года.\n\
                 Арбитражный суд Свердловской области в составе судьи Иванова И.И., рассмотрев дело,\n\
                 УСТАНОВИЛ:\nтекст\nР Е Ш И Л:\nиск удовлетворить";
        let h = extract_header(t);
        assert_eq!(
            h.court.unwrap().value,
            "Арбитражный суд Свердловской области"
        );
        assert_eq!(h.case_number.unwrap().value, "А60-5533/2025");
        let k = h.act_kind.unwrap();
        assert_eq!(k.value, "РЕШЕНИЕ");
        assert_eq!(k.quote, "Р Е Ш Е Н И Е");
        let r = h.date_resolutive.unwrap();
        assert_eq!(r.value, ymd(2025, 12, 10));
        assert_eq!(
            r.quote,
            "Резолютивная часть решения объявлена 10 декабря 2025 года"
        );
        let f = h.date_full.unwrap();
        assert_eq!(f.value, ymd(2025, 12, 17));
        assert_eq!(
            f.quote,
            "Полный текст решения изготовлен 17 декабря 2025 года"
        );
    }

    #[test]
    fn resolutive_verbs() {
        let base = "АРБИТРАЖНЫЙ СУД СВЕРДЛОВСКОЙ ОБЛАСТИ\nР Е Ш Е Н И Е\n\
                    17 декабря 2025 года Дело №А60-5533/2025\n\
                    Резолютивная часть решения объявлена 10 декабря 2025 года\n\
                    Полный текст решения изготовлен 17 декабря 2025 года.\n\
                    УСТАНОВИЛ:\nтекст\nР Е Ш И Л:\nиск удовлетворить";
        for verb in [
            "оглашена",
            "принята",
            "вынесена",
            "подписана",
            "изготовлена",
        ] {
            let t = base.replace("объявлена", verb);
            let h = extract_header(&t);
            let r = h.date_resolutive.unwrap_or_else(|| panic!("{verb}"));
            assert_eq!(r.value, ymd(2025, 12, 10), "{verb}");
            assert_eq!(
                r.quote,
                format!("Резолютивная часть решения {verb} 10 декабря 2025 года")
            );
            assert_eq!(h.date_full.unwrap().value, ymd(2025, 12, 17), "{verb}");
        }
        // Фраза о резолютивной части есть, но дата не сразу после неё: не подменять
        // её первой датой шапки (это дата изготовления полного текста).
        let t = base.replace(
            "объявлена 10 декабря 2025 года",
            "принята путем подписания 10.12.2025",
        );
        let h = extract_header(&t);
        assert_eq!(h.date_resolutive, None);
        assert_eq!(h.date_full.unwrap().value, ymd(2025, 12, 17));
        // Резолютивная часть в общей юрисдикции — в концовке.
        let t = "Дело № 2-1/2025\nРЕШЕНИЕ\nИменем Российской Федерации\n17 декабря 2025 года г. Москва\n\
                 УСТАНОВИЛ:\nтекст\nРЕШИЛ:\nиск удовлетворить.\n\
                 Резолютивная часть решения оглашена 10 декабря 2025 года.\n\
                 Мотивированное решение изготовлено 17 декабря 2025 года.";
        let h = extract_header(t);
        assert_eq!(h.date_resolutive.unwrap().value, ymd(2025, 12, 10));
        assert_eq!(h.date_full.unwrap().value, ymd(2025, 12, 17));
        // «(резолютивная часть), мотивированное решение изготовлено …» — дата полного текста.
        let t = "РЕШЕНИЕ\nРезолютивная часть решения, мотивированное решение изготовлено 17.12.2025\nУСТАНОВИЛ:";
        let h = extract_header(t);
        assert_eq!(h.date_full.unwrap().value, ymd(2025, 12, 17));
        assert_ne!(
            h.date_resolutive.map(|r| r.value),
            Some(ymd(2025, 12, 17)),
            "дата полного текста — не дата резолютивной части"
        );
        // Отдельный акт «РЕЗОЛЮТИВНАЯ ЧАСТЬ РЕШЕНИЯ» без глагола сохраняет дату шапки.
        let t =
            "РЕЗОЛЮТИВНАЯ ЧАСТЬ РЕШЕНИЯ\n10 декабря 2025 года г. Москва\nРЕШИЛ:\nиск удовлетворить";
        assert_eq!(
            extract_header(t).date_resolutive.unwrap().value,
            ymd(2025, 12, 10)
        );
    }

    #[test]
    fn dates_of_appealed_act_are_not_this_acts() {
        // Апелляция по делу упрощённого производства: в шапке — реквизиты обжалуемого решения.
        let t = "ДЕВЯТЫЙ АРБИТРАЖНЫЙ АПЕЛЛЯЦИОННЫЙ СУД\nПОСТАНОВЛЕНИЕ\n№ 09АП-1234/2026\nг. Москва\n\
                 20 января 2026 года Дело № А40-1111/2025\n\
                 Девятый арбитражный апелляционный суд в составе судьи Иванова И.И., рассмотрев без вызова \
                 сторон апелляционную жалобу ООО «Ромашка» на решение Арбитражного суда г. Москвы \
                 от 05.05.2025 (резолютивная часть объявлена 28.04.2025, мотивированное решение \
                 изготовлено 20.05.2025) по делу № А40-1111/2025, рассмотренному в порядке \
                 упрощенного производства,\nУСТАНОВИЛ:\nтекст\nПОСТАНОВИЛ:\nрешение оставить без изменения.";
        let h = extract_header(t);
        assert_eq!(h.date_full, None);
        let r = h.date_resolutive.unwrap();
        assert_eq!(r.value, ymd(2026, 1, 20), "дата шапки этого акта");
        // Без «объявлена» и без своей даты в шапке.
        let t2 = t.replace("20 января 2026 года Дело", "Дело").replace(
            "(резолютивная часть объявлена 28.04.2025, ",
            "(резолютивная часть), ",
        );
        let h = extract_header(&t2);
        assert_eq!(h.date_full, None);
        assert_eq!(h.date_resolutive, None);
        // Общая юрисдикция: «на решение … от …, мотивированное решение составлено …».
        let t = "Судья Петров П.П. Дело № 33-1/2026\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\n\
                 судебная коллегия рассмотрела апелляционную жалобу на решение Московского районного \
                 суда от 05 мая 2025 года, мотивированное решение составлено 20 мая 2025 года,\n\
                 УСТАНОВИЛА:\nтекст";
        let h = extract_header(t);
        assert_eq!(h.date_full, None);
        assert_eq!(h.date_resolutive, None);
        // Свои реквизиты и реквизиты обжалуемого акта вместе: свои не теряются.
        let t = "ДЕВЯТЫЙ АРБИТРАЖНЫЙ АПЕЛЛЯЦИОННЫЙ СУД\nПОСТАНОВЛЕНИЕ\n\
                 Резолютивная часть постановления объявлена 14 января 2026 года\n\
                 Постановление изготовлено в полном объеме 21 января 2026 года\n\
                 рассмотрев апелляционную жалобу на решение Арбитражного суда г. Москвы от 05.05.2025 \
                 (резолютивная часть объявлена 28.04.2025, мотивированное решение изготовлено 20.05.2025),\n\
                 УСТАНОВИЛ:\nтекст";
        let h = extract_header(t);
        assert_eq!(h.date_resolutive.unwrap().value, ymd(2026, 1, 14));
        assert_eq!(h.date_full.unwrap().value, ymd(2026, 1, 21));
    }

    #[test]
    fn full_date_before_resolutive_is_uncertain() {
        let t = "РЕШЕНИЕ\n20 января 2026 года г. Москва\nУСТАНОВИЛ:\nтекст\nРЕШИЛ:\nитог\n\
                 Мотивированное решение изготовлено 10.01.2026";
        let h = extract_header(t);
        assert_eq!(h.date_resolutive, None);
        assert_eq!(h.date_full, None);
    }

    #[test]
    fn appellate_numbers_prefer_case_line() {
        let t = "СЕМНАДЦАТЫЙ АРБИТРАЖНЫЙ АПЕЛЛЯЦИОННЫЙ СУД\nО П Р Е Д Е Л Е Н И Е\n\
                 о принятии апелляционной жалобы к производству\n№ 17АП-11424/2025-ГК\nг. Пермь\n\
                 17 декабря 2025 года Дело № А60-5533/2025\nтекст";
        let h = extract_header(t);
        assert_eq!(h.case_number.unwrap().value, "А60-5533/2025");
        assert_eq!(h.act_kind.unwrap().value, "ОПРЕДЕЛЕНИЕ");
        assert_eq!(
            h.court.unwrap().value,
            "СЕМНАДЦАТЫЙ АРБИТРАЖНЫЙ АПЕЛЛЯЦИОННЫЙ СУД"
        );
        // Без строки «Дело №» номер берётся из «№ …».
        let h = extract_header("ОПРЕДЕЛЕНИЕ\n№ 17АП-11424/2025-ГК\nтекст");
        assert_eq!(h.case_number.unwrap().value, "17АП-11424/2025-ГК");
    }

    #[test]
    fn ambiguity_gives_none() {
        let t = "Дело № 2-1/2025\nДело № 2-2/2025\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\nУСТАНОВИЛА:\nтекст\n\
                 Мотивированное определение изготовлено 01.02.2026\nПолный текст изготовлен 03.02.2026";
        let h = extract_header(t);
        assert_eq!(h.case_number, None);
        assert_eq!(h.date_full, None);
        assert_eq!(h.act_kind.unwrap().value, "АПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ");
        // Одинаковые номера в разной записи — не неоднозначность.
        let h =
            extract_header("Дело № 02-1/2025\nрассмотрев гражданское дело № 2-1/2025\nУСТАНОВИЛ:");
        assert_eq!(h.case_number.unwrap().value, "02-1/2025");
    }

    #[test]
    fn dates_of_other_documents_are_skipped() {
        let t = "РЕШЕНИЕ\nрассмотрев иск по договору от 12.03.2025 в судебном заседании 5 мая 2026 года\nУСТАНОВИЛ:";
        let r = extract_header(t).date_resolutive.unwrap();
        assert_eq!(r.value, ymd(2026, 5, 5));
        assert!(
            extract_header("РЕШЕНИЕ\nтекст без дат\nУСТАНОВИЛ:")
                .date_resolutive
                .is_none()
        );
    }

    #[test]
    fn verb_first_full_date() {
        let t = "РЕШЕНИЕ\nУСТАНОВИЛ:\nтекст\nРЕШИЛ:\nитог\nРешение изготовлено в окончательной форме «25» сентября 2026 г.";
        let f = extract_header(t).date_full.unwrap();
        assert_eq!(f.value, ymd(2026, 9, 25));
        assert_eq!(
            f.quote,
            "изготовлено в окончательной форме «25» сентября 2026 г."
        );
    }

    #[test]
    fn kinds() {
        for (line, kind) in [
            ("ЗАОЧНОЕ РЕШЕНИЕ", "ЗАОЧНОЕ РЕШЕНИЕ"),
            ("П Р И Г О В О Р", "ПРИГОВОР"),
            ("КАССАЦИОННОЕ ОПРЕДЕЛЕНИЕ", "КАССАЦИОННОЕ ОПРЕДЕЛЕНИЕ"),
            ("РЕЗОЛЮТИВНАЯ ЧАСТЬ РЕШЕНИЯ", "РЕЗОЛЮТИВНАЯ ЧАСТЬ РЕШЕНИЯ"),
            ("РЕШЕНИЕ ИМЕНЕМ РОССИЙСКОЙ ФЕДЕРАЦИИ", "РЕШЕНИЕ"),
            ("ПОСТАНОВЛЕНИЕ:", "ПОСТАНОВЛЕНИЕ"),
        ] {
            let t = format!("шапка\n{line}\nтекст");
            assert_eq!(extract_header(&t).act_kind.unwrap().value, kind, "{line}");
        }
        assert!(extract_header("Решение\nтекст").act_kind.is_none());
        assert!(
            extract_header("ОПРЕДЕЛЕНИЕ СУДЕБНОЙ ПРАКТИКИ\nтекст")
                .act_kind
                .is_none()
        );
    }
}
