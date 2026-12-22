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

use chrono::{Datelike, NaiveDate};
use regex::Regex;

use super::parts::mark_parts;
use super::text::{byte_offset, truncate_chars};
use crate::domain::case_number::{case_number_key, normalize_case_number};
use crate::domain::court_name::is_region_abbreviation;
use crate::domain::dates::find_dates;
use crate::domain::{Header, Quoted};

/// Шапка — до описательной или резолютивной части, но не длиннее этого.
const HEAD_MAX_CHARS: usize = 2500;
/// Концовка, где ищется дата изготовления в полном объёме.
const TAIL_CHARS: usize = 2000;
/// Предел длины цитаты.
const QUOTE_MAX_CHARS: usize = 200;

/// Номер дела: «2-10624/2025», «А60-5533/2025», «17АП-11424/2025-ГК», «33-1/2025 ~ М-1».
const CASE_TOKEN: &str = r"[0-9A-Za-zА-Яа-яЁё]{0,4}\d[0-9A-Za-zА-Яа-яЁё]*(?:\p{Zs}?[-‐‑‒–—−/\\]\p{Zs}?(?:\d[0-9A-Za-zА-Яа-яЁё]*|[A-ZА-ЯЁ]{1,4}\d*))*";

static DELO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\b(?:[Дд]ело|ДЕЛО)\s*№\s*:?\s*\(?\s*(?P<num>{CASE_TOKEN})(?:\s*\))?"
    ))
    .expect("regex")
});

static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"№\s*:?\s*\(?\s*(?P<num>{CASE_TOKEN})(?:\s*\))?")).expect("regex")
});

/// «Московский районный суд <адрес> в составе …» → название до «в составе».
static COURT_COMPOSITION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^[\p{Zs}\t]*(?P<court>[^\n]{3,200}?)[\p{Zs}\t]+в[\p{Zs}\t]+составе\b")
        .expect("regex")
});

/// Строка о составе суда: её разбирает [`COURT_COMPOSITION`], отдельным названием она не бывает.
static IN_COMPOSITION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bв\s+составе\b").expect("regex"));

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
        r#"(?i)\b(?:решени|определени|постановлени|приговор)[а-яё]*\b[^\n]{0,300}?\bот\s+[«“„"]?\s*\d"#,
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

/// «Дата изготовления решения в полном объеме 18 мая 2026 г.», «Дата изготовления
/// полного текста решения: 18.05.2026», «Дата составления мотивированного решения …».
static FULL_DATE_OF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\bдата\s+(?:изготовления|составления|принятия)\b[^.\n\d]{0,60}?(?:в\s+полном\s+объ?[её]ме|в\s+окончательной\s+форме|мотивированного|полного\s+текста)(?:[\p{Zs}\t]+(?:решени|постановлени|определени|приговор|судебн|акт)[а-яё]*){0,2}[\p{Zs}\t]*[:\-–—]?[\p{Zs}\t]*",
    )
    .expect("regex")
});

/// «Дата объявления резолютивной части решения: 29 апреля 2026 г.».
static RESOLUTIVE_DATE_OF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\bдата\s+(?:объявления|оглашения|принятия|вынесения|подписания|изготовления)\s+резолютивной\s+части(?:[\p{Zs}\t]+(?:решени|постановлени|определени|приговор|судебн|акт)[а-яё]*){0,2}[\p{Zs}\t]*[:\-–—]?[\p{Zs}\t]*",
    )
    .expect("regex")
});

/// «года», «г.» после даты — для цитаты.
static YEAR_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{Zs}\t]*(?:года|год|г\.)").expect("regex"));

/// «Резолютивная часть решения от 29 апреля 2026 года», «Резолютивная часть: 29.04.2026».
static RESOLUTIVE_DATED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?im)^[\p{Zs}\t(]*резолютивная[\p{Zs}\t]+часть(?:[\p{Zs}\t]+(?:решения|постановления|определения))?[\p{Zs}\t]*(?:от[\p{Zs}\t]+)?[:\-–—]?[\p{Zs}\t]*",
    )
    .expect("regex")
});

/// С этих слов шапка переходит к составу суда и делу.
static NARRATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\bв\s+составе\b|\bрассмотре(?:в|л[аи]?)\b|\bзаслуша(?:в|л[аи]?)\b|\bмиров(?:ой|ая)\s+судья\b",
    )
    .expect("regex")
});

/// Населённый пункт перед названием: суды сидят и в сёлах, и в посёлках.
const PLACE: &str = r"г\.|гор\.|город[а-яё]*|с\.|сел[аоеу]\b|п\.|пос\.|пос[её]л[а-яё]+|р\.[\p{Zs}]?п\.|рп\b\.?|пгт\b\.?|ст\.|ст-ц[а-яё]+|станиц[а-яё]+|аул[а-яё]*|х\.|хутор[а-яё]*|д\.|дер\.|деревн[а-яё]+";

/// Место заседания: до 30 знаков любого текста либо длиннее, но с областью, районом
/// или судом перед самой датой: «в г. Красногорске Московской области».
const PLACE_NAME: &str = r"(?:[^,;\n]{0,30}|[^,;\n\d]{0,70}\b(?:области|края|округа|района(?:[\p{Zs}]+[^\s,;\d]+){0,2}|республики(?:[\p{Zs}]+[а-яёА-ЯЁ\-]+){1,2}|суда(?:[\p{Zs}]+г(?:ор)?\.[\p{Zs}]*[а-яёА-ЯЁ\-]+)?)[\p{Zs}]*)";

/// После слов о составе и деле датой акта бывает дата заседания («рассмотрев 15 мая»,
/// «в судебном заседании в г. Пензе 15 мая») или дата в начале строки.
static HEARING_BEFORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)(?:заседани[а-яё]*(?:,?\s+в\s+(?:{PLACE}|помещени|зал|здани){PLACE_NAME}){{0,3}},?\s*|рассмотре(?:в|л[аи]?)\s*|\n[\p{{Zs}}\t]*)$"
    ))
    .expect("regex")
});

/// Строка «г. Самара 15 января 2026 года»: город перед датой. Она о заседании,
/// только если после даты в строке ничего нет ([`LINE_END`]): «уроженца ⏎ г. Ухта
/// 12 марта 2026 года задержанного» — рассказ о деле.
static CITY_LINE_BEFORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\n[\p{{Zs}}\t]*(?i:{PLACE})[\p{{Zs}}\t]*[А-ЯЁ]{PLACE_NAME},?[\p{{Zs}}\t]*$"
    ))
    .expect("regex")
});

static LINE_END: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[\p{Zs}\t]*(?:года|г\.?)?[\p{Zs}\t.,]*(?:\n|$)").expect("regex")
});

/// «12 марта 1985 года рождения», «12.03.1985 г.р.» — но не рабочий посёлок:
/// «15 января 2026 года р.п. Куйтун».
static BIRTH_AFTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^[\p{Zs}\t]*(?:(?:(?:года|г\.)[\p{Zs}\t]*)?рожд|г\.р\.(?:[^п]|п[^.]|$)|(?:(?:года|г\.)[\p{Zs}\t]*)?р\.[\p{Zs}\t]*(?:[^п\p{Zs}\t]|п[^.]|$))",
    )
    .expect("regex")
});

/// Начала слов перед датой события, а не акта: «родившегося 12.03.1985»,
/// «произошедшего 03.02.2024», «ОГРН: 01.07.2021».
const LIFE_EVENT_PREFIX: &[&str] = &[
    "родив",
    "рожд",
    "произош",
    "соверш",
    "выдан",
    "огрн",
    "регистрац",
];

/// Год дела из нормализованного номера: «2-1/2025» → 2025, «А40-1/26-14-437» →
/// 2026, «2-1234/28-2025» → 2025 (28 — номер участка).
fn case_year(number: &str) -> Option<i32> {
    static AFTER_DISTRICT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\d[^/]*(?:/\d{1,2}-\d+)?/\d{1,3}-((?:19|20)\d{2})(?:\D|$)").expect("regex")
    });
    if let Some(y) = AFTER_DISTRICT.captures(number) {
        return y[1].parse().ok();
    }
    static YEAR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"-\d+(?:/\d{1,3})?/(\d{4}|\d{2})(?:\D|$)").expect("regex"));
    let y = YEAR.captures(number)?.get(1)?.as_str();
    let n: i32 = y.parse().ok()?;
    Some(match (y.len(), n) {
        (2, 90..) => 1900 + n,
        (2, _) => 2000 + n,
        _ => n,
    })
}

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
    let (kind_pos, act_kind) = find_act_kind(head.as_str()).unzip();
    let case_number = find_case_number(head.as_str(), kind_pos);
    Header {
        court: find_court(
            head.as_str(),
            case_number.as_ref().map(|n| n.value.as_str()),
        ),
        case_number,
        act_kind,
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

/// Начала слов, из которых суд не узнать: «Арбитражный суд в составе», «Судебная
/// коллегия по гражданским делам в составе», «суд апелляционной инстанции».
const GENERIC_COURT_STEMS: &[&str] = &[
    "суд",
    "арбитражн",
    "федеральн",
    "верховн",
    "районн",
    "городск",
    "областн",
    "краев",
    "военн",
    "гарнизонн",
    "миров",
    "участ",
    "апелляционн",
    "кассационн",
    "надзорн",
    "инстанц",
    "общ",
    "юрисдикц",
    "коллеги",
    "президиум",
    "гражданск",
    "уголовн",
    "административн",
    "экономическ",
    "спор",
    "дел",
];

/// Строка о судье, а не о суде: «Судья суда первой инстанции …».
static JUDGE_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:судья|судьи|председательствующ|докладчик)").expect("regex")
});

static IN_THE_NAME_OF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^именем\s+российской\s+федерации\b").expect("regex"));

/// Название суда без города, даты и формулы перед ним в той же строке:
/// «г. Самара 15 мая 2026 года Кировский районный суд г. Самары».
fn court_without_preamble(s: &str) -> &str {
    // «<» не трогаем: в обезличенном тексте название начинается с «<адрес>».
    let sign = |c: char| c.is_whitespace() || matches!(c, ',' | '.' | ';' | ':' | '-' | '–' | '—');
    let dates = find_dates(s);
    let s = match (dates.first(), dates.last()) {
        (Some(first), Some(last)) => {
            let rest = &s[last.end..];
            let rest = &rest[YEAR_WORD.find(rest).map_or(0, |m| m.end())..];
            if COURT_WORD.is_match(rest) {
                let rest = rest.trim_start_matches(sign);
                after_city(rest)
                    .filter(|r| COURT_WORD.is_match(r) && names_a_court(r))
                    .unwrap_or(rest)
            } else {
                &s[..first.start]
            }
        }
        _ => s,
    };
    let s = s.trim_start_matches(sign);
    let s = IN_THE_NAME_OF.find(s).map_or(s, |m| &s[m.end()..]);
    s.trim_start_matches(sign)
        .trim_end_matches(|c: char| sign(c) && c != '.')
}

/// Строка после города: «г. Самара Кировский районный суд …», «г. Нижний
/// Новгород Советский районный суд …». Второе слово — часть города, если и после
/// него стоит собственное имя суда, а не «районный суд». Номер — часть названия
/// суда: «г. Москва 2-й Западный окружной военный суд».
fn after_city(s: &str) -> Option<&str> {
    let one = &s[CITY.find(s)?.end()..];
    let two = one
        .split_once(char::is_whitespace)
        .map(|(_, r)| r.trim_start())
        .filter(|r| {
            r.starts_with(char::is_uppercase)
                && r.split_whitespace().next().is_some_and(names_a_court)
        });
    let second = one.split_whitespace().next().unwrap_or_default();
    Some(match two {
        Some(two)
            if second.starts_with(char::is_alphabetic)
                && names_a_court(second)
                && COURT_WORD.is_match(two) =>
        {
            two
        }
        _ => one,
    })
}

static CITY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:г\.|гор\.|город)[\p{Zs}\t]*[А-ЯЁ][А-Яа-яЁё-]+[\p{Zs}\t,]+").expect("regex")
});

/// Есть ли в названии слово, по которому суд узнаётся: место, номер, порядковое
/// числительное. «Первой инстанции» — не название, «Первый кассационный суд» — название.
fn names_a_court(name: &str) -> bool {
    // Обезличенное место — не название: «<адрес> районный суд».
    static HIDDEN: LazyLock<Regex> = LazyLock::new(|| Regex::new("<[^>]*>").expect("regex"));
    let lower = HIDDEN.replace_all(name, " ").to_lowercase();
    let instance = lower.contains("инстанц");
    lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| {
            w.chars().count() >= 3
                || w.bytes().any(|b| b.is_ascii_digit())
                // «Верховного Суда РТ» — название, хотя букв две.
                || is_region_abbreviation(w)
        })
        .any(|w| {
            !(GENERIC_COURT_STEMS.iter().any(|s| w.starts_with(s))
                || instance && w.starts_with("перв"))
        })
}

/// Суд из шапки: «<суд> в составе», иначе отдельная строка с названием. Общее
/// обозначение без названия суда («Арбитражный суд в составе») значением не
/// считается: полное название обычно стоит строкой выше, а если его нет — пусто.
fn find_court(head: &str, case_number: Option<&str>) -> Option<Quoted<String>> {
    // «Судебная коллегия по гражданским делам в составе»: акт вышестоящего суда,
    // районный суд из соседней строки — первая инстанция.
    // Районный суд тоже бывает «судом апелляционной инстанции» и заседает
    // коллегией: таких слов мало, нужны «коллегия по … делам» или номер.
    static HIGHER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:коллеги[а-яё]*\s+по\s+(?:[а-яё]+\s+){1,4}дел|президиум|верховн)")
            .expect("regex")
    });
    static FIRST_INSTANCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)районн|\bгарнизонн|\bмиров|\bучаст|\bгородско(?:й|го)\b").expect("regex")
    });
    static CITY_OF_REGION_LEVEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(?:московск|санкт\s*[-–—]\s*петербургск|севастопольск)[а-яё]*\s+городско",
        )
        .expect("regex")
    });
    let mut higher = case_number.is_some_and(|n| HIGHER_COURT_INDEX.is_match(n));
    for c in COURT_COMPOSITION.captures_iter(head) {
        let (Some(all), Some(court)) = (c.get(0), c.name("court")) else {
            continue;
        };
        let name = court_without_preamble(court.as_str());
        if COURT_WORD.is_match(name) && !JUDGE_LINE.is_match(name) && names_a_court(name) {
            return Some(quoted(name.to_string(), all.as_str()));
        }
        // «Судебная коллегия … Верховного Суда <адрес> в составе»: суд назван, но
        // скрыт. Другая строка шапки назвала бы суд первой инстанции.
        if COURT_WORD.is_match(name) && !JUDGE_LINE.is_match(name) && name.contains(['<', '*']) {
            return None;
        }
        higher |= !JUDGE_LINE.is_match(name) && HIGHER.is_match(name);
    }
    // Отдельная строка с названием суда: «АРБИТРАЖНЫЙ СУД СВЕРДЛОВСКОЙ ОБЛАСТИ».
    head.split('\n').map(str::trim).find_map(|line| {
        let words = line.split_whitespace().count();
        let starts_upper = line.chars().next().is_some_and(char::is_uppercase);
        // «АРБИТРАЖНЫЙ СУД Г. МОСКВЫ»: точка сокращения строку не портит.
        let bare = line.replace(" г. ", " г ").replace(" Г. ", " Г ");
        let plain = !bare.contains(['.', ',', ';', ':', '«', '»', '"']);
        (starts_upper
            && plain
            && (2..=20).contains(&words)
            && line.chars().count() <= QUOTE_MAX_CHARS
            && COURT_WORD.is_match(line)
            && !IN_COMPOSITION.is_match(line)
            && !JUDGE_LINE.is_match(line)
            && names_a_court(line)
            && !(higher && FIRST_INSTANCE.is_match(line) && !CITY_OF_REGION_LEVEL.is_match(line)))
        .then(|| quoted(line.to_string(), line))
    })
}

/// Вид номера дела: индекс, порядковый номер и год — «2-10624/2025»,
/// «3/1-55/2026», «А40-49326/26-14-437», «17АП-11424/2025-ГК»; номера ВС РФ —
/// «5-КГ25-12-К2», «АКПИ25-123»; с номером участка перед годом — «2-1234/9-2025»,
/// с отдельной буквой — «4-А-296/2017». Число из даты, обрывок скрытого номера
/// («2-<данные изъяты>/2025» → «2»), УИД и номер договора сюда не подходят.
static CASE_SHAPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:[А-ЯЁ]{0,2}\d{1,3}(?:/\d{1,2})?[А-ЯЁ]{0,3}(?:-\d+){1,4}(?:/\d{1,3})?/\d{2,4}(?:\D.*)?|\d{1,3}[А-ЯЁ]{0,3}(?:-\d+){1,3}(?:/\d{1,3})?-(?:19|20)\d{2}|\d{1,3}-[А-ЯЁ](?:-\d+){1,3}/\d{2,4}(?:\D.*)?|А\d{1,2}-[А-ЯЁ]{1,3}\d{0,2}-\d+/\d{2,4}(?:\D.*)?|\d{1,3}-[А-ЯЁ]{1,4}\d{2}-\d+(?:-[А-ЯЁ]\d+)?|[А-ЯЁ]{2,5}\d{2}-\d+)$",
    )
    .expect("regex")
});

/// Номер без года: «Дело № 2-1234». Годится только после слова «дело».
static CASE_WITHOUT_YEAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{1,3}[А-ЯЁ]{0,2}-\d+$").expect("regex"));

/// Индексы дел апелляции и кассации общей юрисдикции: «33-46765/2025», «88А-1/2025».
static HIGHER_COURT_INDEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:16|22|33|44|55|66|77|88)[А-ЯЁ]?-").expect("regex"));

/// То же и апелляция с индексами 10 и 11: районный суд, Челябинский областной,
/// уголовные дела Московского городского.
static APPEAL_INDEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:10|11|16|22|33|44|55|66|77|88)[А-ЯЁ]?-").expect("regex"));

/// Слова перед «№», после которых номер — не дела.
const NOT_CASE_PREFIX: &[&str] = &[
    "договор",
    "контракт",
    "соглашени",
    "полис",
    "протокол",
    "доверенност",
    "счет",
    "счёт",
    "уид",
];

/// Номер дела из шапки. Номер самого акта апелляции и кассации общей юрисдикции
/// стоит над видом акта, а номер дела первой инстанции — ниже, в пересказе: если
/// над видом акта номер есть, решает он. У арбитража номер дела один во всех
/// инстанциях и берётся из строки «Дело №». Второй номер того же уровня в скобках
/// сразу за первым — «№ 33-542/2026 (№ 33-15400/2025)» — прежний, до перерегистрации.
fn find_case_number(head: &str, kind_pos: Option<usize>) -> Option<Quoted<String>> {
    struct Hit<'a> {
        value: String,
        key: String,
        quote: &'a str,
    }
    let hit = |m: regex::Captures<'_>| -> Option<(usize, Hit<'_>)> {
        let (all, num) = (m.get(0)?, m.name("num")?);
        // «2-1234/2025 \ М-987/2025»: после года обратная черта отделяет другой номер.
        let own_end = num.as_str().find('\\').filter(|i| {
            normalize_case_number(&num.as_str()[..*i]).is_some_and(|v| CASE_SHAPE.is_match(&v))
        });
        let (num, end) = match own_end {
            Some(i) => (&num.as_str()[..i], num.start() + i),
            None => (num.as_str(), all.end()),
        };
        let value = normalize_case_number(num)?;
        let quote = head[all.start()..end].trim_end();
        let after_delo = !quote.starts_with('№');
        if !CASE_SHAPE.is_match(&value) && !(after_delo && CASE_WITHOUT_YEAR.is_match(&value)) {
            return None;
        }
        let key = case_number_key(&value)?;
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
    let of_other_document = |pos: usize| {
        let word = head[..pos]
            .trim_end()
            .rsplit(|c: char| !c.is_alphabetic())
            .next()
            .unwrap_or("")
            .to_lowercase();
        NOT_CASE_PREFIX.iter().any(|p| word.starts_with(p))
    };
    let numbered: Vec<(usize, Hit<'_>)> = NUMBER
        .captures_iter(head)
        .filter_map(hit)
        .filter(|(pos, _)| !of_other_document(*pos))
        .collect();
    // «2-1234/9-2024», «5-123/9-2025» ниже своего номера — дело мирового судьи,
    // которое этот акт пересматривает: в спор номеров оно не вступает.
    static WITH_SECTION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"/\d{1,3}-(?:19|20)\d{2}$|^\d{1,3}-[А-ЯЁ]-").expect("regex"));
    let first_plain = [&top, &rest, &numbered]
        .into_iter()
        .flatten()
        .filter(|(_, h)| !WITH_SECTION.is_match(&h.value))
        .map(|(pos, _)| *pos)
        .min();
    let [top, rest, numbered] = [top, rest, numbered].map(|t| {
        t.into_iter()
            .filter(|(pos, h)| {
                first_plain.is_none_or(|p| *pos < p) || !WITH_SECTION.is_match(&h.value)
            })
            .collect::<Vec<_>>()
    });
    let is_arbitral = |value: &str| {
        let mut c = value.chars();
        c.next() == Some('А') && c.next().is_some_and(|c| c.is_ascii_digit())
    };
    // Прежний номер не новее своего: «№ 2-5678/2025 (№ 2-123/2026)» — спор номеров.
    static BRACKET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:\s*г(?:ода\b)?)?[\s.,]*\(\s*(?:ранее|прежний)?\s*$").expect("regex")
    });
    let main: Vec<(usize, bool, i32)> = [&top, &rest, &numbered]
        .into_iter()
        .flatten()
        .filter_map(|(pos, h)| {
            let end = pos + h.quote.trim_end_matches('г').len();
            let higher = HIGHER_COURT_INDEX.is_match(&h.value);
            Some((end, higher, case_year(&h.value)?))
        })
        .collect();
    let former = |pos: usize, h: &Hit<'_>| {
        let (Some(bracket), Some(year)) = (BRACKET.find(&head[..pos]), case_year(&h.value)) else {
            return false;
        };
        let higher = HIGHER_COURT_INDEX.is_match(&h.value);
        !is_arbitral(&h.value)
            && main
                .iter()
                .any(|m| m.0 == bracket.start() && m.1 == higher && year <= m.2)
    };
    let [top, rest, numbered] = [top, rest, numbered].map(|t| {
        t.into_iter()
            .filter(|(pos, h)| !former(*pos, h))
            .collect::<Vec<_>>()
    });
    let arbitral = top.iter().chain(&rest).any(|(_, h)| is_arbitral(&h.value));
    if let Some(kind_pos) = kind_pos.filter(|_| !arbitral) {
        let own: Vec<&Hit<'_>> = top
            .iter()
            .chain(&rest)
            .chain(&numbered)
            .filter(|(pos, _)| *pos < kind_pos)
            .map(|(_, h)| h)
            .collect();
        if let Some(first) = own.first() {
            let one = |hits: &[&Hit<'_>]| {
                let h = hits.first()?;
                hits.iter()
                    .all(|x| x.key == h.key)
                    .then(|| quoted(h.value.clone(), h.quote))
            };
            let mut higher: Vec<&Hit<'_>> = own
                .iter()
                .copied()
                .filter(|h| HIGHER_COURT_INDEX.is_match(&h.value))
                .collect();
            // Над видом акта только номер первой инстанции, а свой — сразу под ним:
            // «АПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ ⏎ по гражданскому делу № 33-293/2026».
            if !own.iter().any(|h| APPEAL_INDEX.is_match(&h.value))
                && let Some(under) = line_under_appeal_kind(head, kind_pos)
            {
                higher = top
                    .iter()
                    .chain(&rest)
                    .chain(&numbered)
                    .filter(|(pos, h)| under.contains(pos) && APPEAL_INDEX.is_match(&h.value))
                    .map(|(_, h)| h)
                    .collect();
            }
            if higher.is_empty() && own.iter().all(|h| h.key == first.key) {
                return one(&own);
            }
            if !higher.is_empty() {
                return one(&higher);
            }
            // Своего вышестоящего номера нет: прежний порядок ступеней над видом акта.
            let tier = [&top, &rest, &numbered]
                .into_iter()
                .map(|t| {
                    t.iter()
                        .filter(|(pos, _)| *pos < kind_pos)
                        .map(|(_, h)| h)
                        .collect::<Vec<_>>()
                })
                .find(|t| !t.is_empty())?;
            return one(&tier);
        }
    }
    let tier = [top, rest, numbered].into_iter().find(|t| !t.is_empty())?;
    let first = &tier[0].1;
    tier.iter()
        .all(|(_, h)| h.key == first.key)
        .then(|| quoted(first.value.clone(), first.quote))
}

/// Первая непустая строка под «АПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ», если вид акта — апелляционный.
fn line_under_appeal_kind(head: &str, kind_pos: usize) -> Option<std::ops::Range<usize>> {
    let mut start = kind_pos;
    let mut lines = head[kind_pos..].split('\n').map(|l| {
        let from = start;
        start += l.len() + 1;
        (from, l)
    });
    let (_, kind) = lines.next()?;
    if !compact(kind).starts_with("АПЕЛЛЯЦИОНН") {
        return None;
    }
    let (from, line) = lines.find(|(_, l)| !l.trim().is_empty())?;
    Some(from..from + line.len())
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

/// Вид акта и байтовое начало его строки.
fn find_act_kind(head: &str) -> Option<(usize, Quoted<String>)> {
    let mut next = 0;
    head.split('\n').find_map(|raw| {
        let start = next;
        next += raw.len() + 1;
        let line = raw.trim();
        let letters: Vec<char> = line.chars().filter(|c| c.is_alphabetic()).collect();
        if letters.len() < 5 || !letters.iter().all(|c| c.is_uppercase()) {
            return None;
        }
        let c = compact(line.trim_end_matches(['.', ':']));
        let c = c.strip_suffix("ИМЕНЕМРОССИЙСКОЙФЕДЕРАЦИИ").unwrap_or(&c);
        ACT_KINDS
            .iter()
            .find(|(k, _)| k == c)
            .map(|(_, display)| (start, quoted(display.clone(), line)))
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

/// Слово перед позицией `pos` в нижнем регистре; пробелы, двоеточие и
/// открывающая кавычка между ними не мешают.
fn word_before(s: &str, pos: usize) -> String {
    raw_word_before(s, pos).to_lowercase()
}

/// То же в исходном регистре: «Иванова И.В» — инициал, а не предлог.
fn raw_word_before(s: &str, pos: usize) -> &str {
    s[..pos]
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '«' | '"' | '„' | '“' | ':'))
        .rsplit(|c: char| !c.is_alphabetic())
        .next()
        .unwrap_or("")
}

/// Стоит ли перед позицией `pos` в той же строке ссылка на другой акт с датой.
fn refers_to_other_act(s: &str, pos: usize) -> bool {
    let line_start = s[..pos].rfind('\n').map_or(0, |i| i + 1);
    OTHER_ACT_REF.is_match(&s[line_start..pos])
}

/// Скобка в начале строки продолжает ссылку на другой акт из строк выше: «на
/// решение … ⏎ от 20 мая 2025 года, принятое в порядке упрощённого производства ⏎
/// (резолютивная часть от 13 мая 2025 года)». То же, если с новой строки начинается
/// сама дата: «решение … суда ⏎ от 11 марта 2026 года (резолютивная часть принята …)».
/// Вид самого акта написан прописными и сюда не подходит. Кончилось предложение,
/// сказано, что с решением сделали, или подписался судья — фраза уже о своём акте:
/// «решение … от 12 февраля 2025 года оставить без изменения. ⏎ (мотивированное
/// определение изготовлено …)».
fn continues_other_act(s: &str, pos: usize) -> bool {
    const ACT: &str = r"(?:решени|определени|постановлени|приговор)[а-яё]*\b";
    static DATED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"\bна\s+(?:[а-яё]+\s+)?{ACT}|\b{ACT}(?s:.{{0,300}}?)\bот\s+[«“„"]?\s*\d{{1,2}}[^\n]{{1,14}}\d{{4}}(?:\s*(?:года|г\.))?"#
        ))
        .expect("regex")
    });
    static NAMED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"\b{ACT}")).expect("regex"));
    static DATE_LINE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"^от\s+[«“„"]?\s*\d"#).expect("regex"));
    static OVER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\.[\p{Zs}\t]*\n|\n\s*(?:судь[яи]|председательств)|\b(?:оставить|отменить|изменить|отказать|разъяснить|исправить|удовлетворить|возвратить|вернуть|прекратить|признать|без\s+изменения|без\s+удовлетворения)\b",
        )
        .expect("regex")
    });
    let line_start = s[..pos].rfind('\n').map_or(0, |i| i + 1);
    let line = s[line_start..].trim_start();
    let reference: &Regex = if line.starts_with('(') || line.starts_with("резолютивн") {
        &DATED
    } else if DATE_LINE.is_match(line) {
        &NAMED
    } else {
        return false;
    };
    let from = s[..line_start]
        .char_indices()
        .rev()
        .nth(600)
        .map_or(0, |(i, _)| i);
    let above = &s[from..line_start];
    reference
        .find_iter(above)
        .last()
        .is_some_and(|m| !OVER.is_match(&above[m.end()..]))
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
                if reject(m.as_str())
                    || PLANNED_BEFORE.is_match(&s[..m.start()])
                    || refers_to_other_act(s, m.start())
                    || continues_other_act(s, m.start())
                {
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

/// Обещание, а не событие: «мотивированное решение будет изготовлено 29 мая».
/// По этой дате срок обжалования не считается.
static PLANNED_BEFORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\bбуд(?:ет|ут)|\bподлеж[а-яё]*|\bдолж(?:ен|на|но|ны)\b(?:\s+быть)?)\s+$")
        .expect("regex")
});
static PLANNED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bбуд(?:ет|ут)\b|\bподлеж|\bдолж(?:ен|на|но|ны)\b").expect("regex")
});

fn find_date_full(head: &Region<'_>, tail: &Region<'_>) -> Option<Quoted<NaiveDate>> {
    phrase_date(&own_phrases(
        &[head, tail],
        &[&FULL_KEY_FIRST, &FULL_VERB_FIRST, &FULL_DATE_OF],
        |m| PLANNED.is_match(m),
    ))
}

fn find_date_resolutive(head: &Region<'_>, tail: &Region<'_>) -> Option<Quoted<NaiveDate>> {
    // «Резолютивная часть … объявлена DATE»: если такая фраза этого акта есть, дата —
    // только из неё; без даты сразу после глагола или с разными датами — пусто, а не
    // первая дата шапки (у арбитража это дата полного текста).
    let phrases = own_phrases(
        &[head, tail],
        &[&RESOLUTIVE_ANNOUNCED, &RESOLUTIVE_DATE_OF],
        |m| FULL_TEXT_KEY.is_match(m),
    );
    if !phrases.is_empty() {
        return phrase_date(&phrases);
    }
    // «Резолютивная часть решения от 29 апреля 2026 года» — без глагола.
    let dated = own_phrases(&[head], &[&RESOLUTIVE_DATED], |_| false);
    if let Some(d) = phrase_date(&dated) {
        return Some(d);
    }
    // Иначе — первая дата шапки, кроме дат других документов и сроков («договор от …»),
    // дат в строке после ссылки на другой акт («на решение … от …») и дат сразу после
    // фразы о полном тексте («мотивированное решение изготовлено …»). После слов о
    // составе суда и рассмотренном деле идут события дела — рождение подсудимого,
    // ДТП, выдача ОГРН: там датой акта бывает только дата заседания.
    let s = head.as_str();
    let kind = find_act_kind(s).map(|(pos, _)| pos);
    // «Мировой судья …» бывает и строкой выше вида акта: под видом акта рассказ о
    // деле начинается заново, а между ними — тоже рассказ («Решение принято 3 марта
    // 2026 года» у апелляции на решение мирового судьи).
    let story_from = |from: usize| NARRATIVE.find_at(s, from).map_or(s.len(), |m| m.start());
    let (above, below) = (story_from(0), story_from(kind.unwrap_or(0)));
    let in_story = |at: usize| at > below || (at > above && kind.is_some_and(|k| at < k));
    let case_year = find_case_number(s, kind).and_then(|n| case_year(&n.value));
    let full_text_dates: Vec<usize> = [&*FULL_KEY_FIRST, &*FULL_VERB_FIRST, &*FULL_DATE_OF]
        .iter()
        .flat_map(|re| re.find_iter(s).map(|m| m.end()))
        .collect();
    find_dates(s).into_iter().find_map(|d| {
        if full_text_dates.contains(&d.start) || refers_to_other_act(s, d.start) {
            return None;
        }
        let word = word_before(s, d.start);
        if NOT_ACT_DATE_PREFIX.contains(&word.as_str())
            || LIFE_EVENT_PREFIX.iter().any(|p| word.starts_with(p))
            || BIRTH_AFTER.is_match(&s[d.end..])
            || (in_story(d.start)
                && !HEARING_BEFORE.is_match(&s[..d.start])
                && !(CITY_LINE_BEFORE
                    .find(&s[..d.start])
                    // «родившегося в ⏎ с. Красное 12 марта 1985 года» — не заседание.
                    .is_some_and(|m| {
                        ![
                            "в", "во", "на", "из", "с", "у", "около", "возле", "вблизи", "близ",
                        ]
                        .contains(&raw_word_before(s, m.start()))
                    })
                    && LINE_END.is_match(&s[d.end..])))
            // Акт не бывает старше дела.
            || case_year.is_some_and(|y| d.date.year() < y)
        {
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

    /// Обезличенное место — не название суда; город из двух слов и запятая перед
    /// датой названия не портят.
    #[test]
    fn court_next_to_a_city_date_or_mask() {
        for (line, court) in [
            (
                "<адрес> районный суд <адрес> в составе председательствующего судьи ФИО1",
                None,
            ),
            (
                "15 мая 2026 года г. Нижний Новгород Советский районный суд г. Нижний Новгород в составе судьи",
                Some("Советский районный суд г. Нижний Новгород"),
            ),
            (
                "15 мая 2026 года г. Самара Кировский районный суд г. Самары в составе судьи",
                Some("Кировский районный суд г. Самары"),
            ),
            (
                "15 мая 2026 года г. Грозный Ленинский районный суд г. Грозного в составе судьи",
                Some("Ленинский районный суд г. Грозного"),
            ),
            (
                "15 мая 2026 года г. Казань Верховный Суд Республики Татарстан в составе судьи",
                Some("Верховный Суд Республики Татарстан"),
            ),
            (
                "Кировский районный суд г. Самары, 15 мая 2026 года в составе судьи",
                Some("Кировский районный суд г. Самары"),
            ),
            (
                "15 мая 2026 года г. Москва 2-й Западный окружной военный суд в составе судьи",
                Some("2-й Западный окружной военный суд"),
            ),
        ] {
            let h = extract_header(&format!("РЕШЕНИЕ\n{line}\nУСТАНОВИЛ:\nтекст"));
            assert_eq!(h.court.map(|c| c.value).as_deref(), court, "{line}");
        }
        // Суд апелляции скрыт: суд первой инстанции из строки выше — не он.
        for first in ["<адрес>", "г. Махачкалы"] {
            let h = extract_header(&format!(
                "Советский районный суд {first}\n\nСудья Магомедов М.М.\n\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\n\n\
                 Судебная коллегия по гражданским делам Верховного Суда <адрес> в составе:\n\n\
                 УСТАНОВИЛА:\n\nтекст"
            ));
            assert_eq!(h.court, None, "{first}");
        }
    }

    /// «Мировой судья» выше вида акта и город перед датой даты не прячут.
    #[test]
    fn date_after_the_judge_line() {
        for t in [
            "Дело № 5-123/2026\nМировой судья судебного участка № 1 Ленинского района г. Оренбурга Иванова И.И.\n\
             ПОСТАНОВЛЕНИЕ\nпо делу об административном правонарушении\nг. Оренбург 15 января 2026 года\nУСТАНОВИЛ:\nтекст",
            "Дело № 2-1/2026\nРЕШЕНИЕ\nСоветский районный суд г. Казани в составе судьи Иванова,\n\
             г. Казань, 15 января 2026 года\nУСТАНОВИЛ:\nтекст",
        ] {
            let h = extract_header(t);
            assert_eq!(
                h.date_resolutive.map(|d| d.value),
                Some(ymd(2026, 1, 15)),
                "{t}"
            );
        }
    }

    /// Апелляция на решение мирового судьи: дата над видом акта — обжалуемого
    /// решения, если это не строка с городом.
    #[test]
    fn date_of_the_magistrate_decision_is_not_ours() {
        let rest = "АПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\n\n15 мая 2026 года г. Самара\n\n\
                    Советский районный суд г. Самары в составе судьи\n\nУСТАНОВИЛ:\n\nтекст";
        for t in [
            format!("Мировой судья Иванова Е.В. Решение принято 3 марта 2026 года\n\nДело № 11-15/2026\n\n{rest}"),
            format!("Мировой судья Иванова Е.В. Дело поступило 3 марта 2026 года\n\n{rest}"),
            "Мировой судья Иванова Е.В.\n\nг. Самара 15 мая 2026 года\n\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\n\nУСТАНОВИЛ:\n\nтекст".to_string(),
        ] {
            let h = extract_header(&t);
            assert_eq!(h.date_resolutive.map(|d| d.value), Some(ymd(2026, 5, 15)), "{t}");
        }
    }

    /// Акты из issue 16: шапки r71VZifckXQU и WX36d6crsp5f.
    #[test]
    fn date_of_full_text_as_a_noun() {
        let t = "АРБИТРАЖНЫЙ СУД ГОРОДА МОСКВЫ\n\nИменем Российской Федерации\n\nРЕШЕНИЕ\n\n\
                 Дело № А40- 49326/26-14-437\nг. Москва\n18 мая 2026 года\n\
                 Резолютивная часть объявлена 29 апреля 2026 г.\n\n\
                 Дата изготовления решения в полном объеме 18 мая 2026 г.\n\n\
                 Арбитражный суд города Москвы в составе: Судьи Лихачевой О.В.\nУСТАНОВИЛ:\nтекст";
        let h = extract_header(t);
        assert_eq!(h.date_resolutive.unwrap().value, ymd(2026, 4, 29));
        let f = h.date_full.unwrap();
        assert_eq!(f.value, ymd(2026, 5, 18));
        assert_eq!(
            f.quote,
            "Дата изготовления решения в полном объеме 18 мая 2026 г."
        );
        for (line, full) in [
            ("Дата изготовления полного текста решения: 18.05.2026", true),
            (
                "Дата составления мотивированного решения — 18 мая 2026 года",
                true,
            ),
            (
                "Дата принятия решения в окончательной форме 18.05.2026",
                true,
            ),
            (
                "Дата объявления резолютивной части решения: 18.05.2026",
                false,
            ),
            // Дата не сразу после фразы, договор — не этот акт.
            (
                "Дата изготовления полного текста договора от 18.05.2026",
                false,
            ),
        ] {
            let h = extract_header(&format!("РЕШЕНИЕ\n{line}\nУСТАНОВИЛ:\nтекст"));
            assert_eq!(
                h.date_full.map(|q| q.value),
                full.then(|| ymd(2026, 5, 18)),
                "{line}"
            );
        }
        let h = extract_header(
            "РЕШЕНИЕ\n20 мая 2026 года\nДата объявления резолютивной части решения: 18.05.2026\nУСТАНОВИЛ:",
        );
        assert_eq!(h.date_resolutive.unwrap().value, ymd(2026, 5, 18));
    }

    #[test]
    fn generic_court_gives_way_to_the_name() {
        let t = "АРБИТРАЖНЫЙ СУД ГОРОДА МОСКВЫ\n\n115225, г.Москва, ул. Большая Тульская, д. 17\n\n\
                 РЕШЕНИЕ\n\nАрбитражный суд в составе:\n\nПредседательствующий: судья Л.С. Фролова,\nУСТАНОВИЛ:";
        let c = extract_header(t).court.unwrap();
        assert_eq!(c.value, "АРБИТРАЖНЫЙ СУД ГОРОДА МОСКВЫ");
        assert_eq!(c.quote, "АРБИТРАЖНЫЙ СУД ГОРОДА МОСКВЫ");
        for (head, court) in [
            (
                "САНКТ-ПЕТЕРБУРГСКИЙ ГОРОДСКОЙ СУД\nСудебная коллегия по гражданским делам в составе",
                Some("САНКТ-ПЕТЕРБУРГСКИЙ ГОРОДСКОЙ СУД"),
            ),
            (
                "АРБИТРАЖНЫЙ СУД Г. МОСКВЫ\nСуд в составе судьи",
                Some("АРБИТРАЖНЫЙ СУД Г. МОСКВЫ"),
            ),
            (
                "СУДЕБНАЯ КОЛЛЕГИЯ ПО ГРАЖДАНСКИМ ДЕЛАМ\nПЕРВЫЙ КАССАЦИОННЫЙ СУД ОБЩЕЙ ЮРИСДИКЦИИ\n",
                Some("ПЕРВЫЙ КАССАЦИОННЫЙ СУД ОБЩЕЙ ЮРИСДИКЦИИ"),
            ),
            (
                "Судебная коллегия по уголовным делам Московского городского суда в составе",
                Some("Судебная коллегия по уголовным делам Московского городского суда"),
            ),
            (
                "9 ААС\nДевятый арбитражный апелляционный суд в составе",
                Some("Девятый арбитражный апелляционный суд"),
            ),
            // Названия нет: общее обозначение за суд не выдаётся.
            ("РЕШЕНИЕ\nАрбитражный суд в составе судьи", None),
            ("РЕШЕНИЕ\nАрбитражный суд в составе судьи Иванова", None),
            ("Арбитражный суд апелляционной инстанции в составе", None),
            ("Суд первой инстанции в составе", None),
        ] {
            let t = format!("{head}\nУСТАНОВИЛ:\nтекст");
            assert_eq!(
                extract_header(&t).court.map(|c| c.value).as_deref(),
                court,
                "{head}"
            );
        }
    }

    fn number(head: &str) -> Option<String> {
        extract_header(&format!("{head}\nУСТАНОВИЛ:\nтекст"))
            .case_number
            .map(|n| n.value)
    }

    fn resolutive(head: &str) -> Option<NaiveDate> {
        extract_header(&format!("{head}\nУСТАНОВИЛ:\nтекст"))
            .date_resolutive
            .map(|d| d.value)
    }

    /// Скрытая дата шапки не заменяется датой рождения, ДТП или ОГРН.
    #[test]
    fn dates_of_events_are_not_the_act_date() {
        for head in [
            "Дело № 1-55/2026\nПРИГОВОР\nДД.ММ.ГГГГ г. Ухта\nФИО1, 12 марта 1985 года рождения",
            "ПОСТАНОВЛЕНИЕ\n<дата> г. Ухта\nв отношении ФИО1, родившегося 12.03.1985 в г. Ухте",
            "ПРИГОВОР\nУхтинский городской суд в составе судьи ФИО\nФИО1, 12.03.1985 г.р., ранее судимого",
            "РЕШЕНИЕ\n<дата>\nРайонный суд, рассмотрев иск о возмещении ущерба от ДТП, произошедшего 03.02.2024",
            "РЕШЕНИЕ\nпо иску ООО (дата присвоения ОГРН: 01.07.2021)",
            // Дело 2025 года не могло быть решено в 2024-м.
            "Дело № 2-1/2025\nРЕШЕНИЕ\nКарта 5 мая 2024 года",
        ] {
            assert_eq!(resolutive(head), None, "{head}");
        }
        assert_eq!(
            resolutive(
                "РЕШЕНИЕ\n16 апреля 2026 года\nСуд в составе судьи рассмотрел ДТП 03.02.2026"
            ),
            Some(ymd(2026, 4, 16))
        );
    }

    /// После состава суда датой акта остаётся дата заседания.
    #[test]
    fn hearing_date_after_the_composition() {
        for head in [
            "РЕШЕНИЕ\nСуд в составе судьи ФИО, рассмотрев 15 мая 2026 года дело",
            "РЕШЕНИЕ\nСуд в составе судьи ФИО в судебном заседании в г. Пензе 15 мая 2026 года",
            "РЕШЕНИЕ\nСуд в составе судьи ФИО\n15 мая 2026 года",
            // Год дела — 2026, а 77 — номер участка.
            "Дело № 05-0330/77/2026\nПОСТАНОВЛЕНИЕ\n15 мая 2026 года",
        ] {
            assert_eq!(resolutive(head), Some(ymd(2026, 5, 15)), "{head}");
        }
        // Город и дата посреди рассказа о деле.
        assert_eq!(
            resolutive(
                "ПОСТАНОВЛЕНИЕ\nмировой судья рассмотрел дело в отношении ФИО, уроженца\nг. Ухта 12 марта 2026 года задержанного"
            ),
            None
        );
        // Дата исправляемого решения — не дата определения.
        assert_eq!(
            resolutive(
                "ОПРЕДЕЛЕНИЕ\nоб исправлении опечатки в резолютивной части решения от “05” мая 2025 года"
            ),
            None
        );
    }

    #[test]
    fn handwritten_date_forms() {
        for date in [
            "« 16 » апреля 2026",
            "“16” апреля 2026",
            "„16“ апреля 2026",
            "«16»апреля 2026",
            "16апреля 2026",
            "\"16\" апреля 2026",
        ] {
            assert_eq!(
                resolutive(&format!("РЕШЕНИЕ\n{date} года г. Ухта")),
                Some(ymd(2026, 4, 16)),
                "{date}"
            );
        }
    }

    #[test]
    fn resolutive_date_without_a_verb() {
        assert_eq!(
            resolutive(
                "РЕШЕНИЕ\n18 мая 2026 года Дело № А40-1/2026\nРезолютивная часть решения от 29 апреля 2026 года"
            ),
            Some(ymd(2026, 4, 29))
        );
    }

    /// Плановая дата — не дата изготовления: по ней считают срок обжалования.
    #[test]
    fn planned_full_text_is_not_made_yet() {
        let base = "РЕШЕНИЕ\n25 мая 2026 года\nУСТАНОВИЛ:\nтекст\nРЕШИЛ:\nотказать.\n";
        for planned in [
            "Мотивированное решение будет изготовлено 29 мая 2026 года.",
            "Решение в окончательной форме будет принято 29 мая 2026 года.",
            "Решение будет изготовлено в полном объёме 29 мая 2026 года.",
            "Решение должно быть изготовлено в окончательной форме 29 мая 2026 года.",
            "Решение подлежит изготовлению в полном объёме 29 мая 2026 года.",
        ] {
            let h = extract_header(&format!("{base}{planned}"));
            assert_eq!(h.date_full, None, "{planned}");
            let h = extract_header(&format!(
                "{base}{planned}\nМотивированное решение изготовлено 02.06.2026"
            ));
            assert_eq!(h.date_full.unwrap().value, ymd(2026, 6, 2), "{planned}");
        }
    }

    #[test]
    fn case_number_must_look_like_one() {
        for head in [
            "Дело №\n15 мая 2026 года\nРЕШЕНИЕ",
            "Дело № 2-<данные изъяты>/2025\nРЕШЕНИЕ",
            "Дело № 5-\nПОСТАНОВЛЕНИЕ",
            "Дело №\n05RS0031-01-2025-001234-56\nРЕШЕНИЕ",
            "УИД № 05RS0031-01-2025-001234-56\nРЕШЕНИЕ",
            "РЕШЕНИЕ\nпо кредитному договору № 455-ДЗ/2023",
            "РЕШЕНИЕ\nпо договору № 12-34/2023",
        ] {
            assert_eq!(number(head), None, "{head}");
        }
        for n in [
            "А40-49326/26-14-437",
            "05-0330/104/2026",
            "3/1-55/2026",
            "2-1-1234/2025",
            "2-1234-05-422/2025",
            "3А-1/2025",
            "2-567/2025-1",
            "05-0330/4/2026",
            "5-123-2025",
            "А41-К2-1234/05",
            "5-КГ25-12-К2",
            "305-ЭС25-1234",
            "АКПИ25-123",
            "2-1234",
        ] {
            assert_eq!(
                number(&format!("Дело № {n}\nРЕШЕНИЕ")).as_deref(),
                Some(n),
                "{n}"
            );
        }
        // «г.» и год из двух цифр — тот же номер.
        assert_eq!(
            number("Гр. дело № 2-1234/2025г.\nтекст, гражданское дело № 2-1234/2025").as_deref(),
            Some("2-1234/2025")
        );
        assert_eq!(
            number("Гр. дело № 2-6793/2025\nтекст, гражданское дело № 2-6793/25").as_deref(),
            Some("2-6793/2025")
        );
    }

    /// Апелляция и кассация общей юрисдикции: свой номер — над видом акта.
    #[test]
    fn higher_court_keeps_its_own_number() {
        for (head, n) in [
            (
                "Судья: фио гр. дело № 33-46765/2025\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\nгражданское дело № 2-1234/2025 по апелляционной жалобе",
                Some("33-46765/2025"),
            ),
            (
                "Судья Иванова И.И. Дело № 2-1234/2025\n№ 33-1234/2026\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ",
                Some("33-1234/2026"),
            ),
            (
                "№ 88-12345/2025, № 2-1234/2024\nОПРЕДЕЛЕНИЕ\nгражданское дело № 2-1234/2024",
                Some("88-12345/2025"),
            ),
            ("№ 88-1/2025\n№ 88-2/2025\nОПРЕДЕЛЕНИЕ", None),
            // Прежний номер в скобках — не второй номер.
            (
                "дело № 2-660/2025\n№ 33-542/2026 (№ 33-15400/2025)\nучёт № 179г\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ",
                Some("33-542/2026"),
            ),
            (
                "Дело № 33-3993/2026 г. (№ 33-597/2026)\n№ 2-257/2025\nО П Р Е Д Е Л Е Н И Е",
                Some("33-3993/2026"),
            ),
            (
                "№ 2-1234/2025 (№ 33-542/2026)\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ",
                Some("33-542/2026"),
            ),
            (
                "№ 2-1234/2026 (№ 2-5678/2025)\nРЕШЕНИЕ",
                Some("2-1234/2026"),
            ),
            // Свой номер — сразу под видом акта.
            (
                "№ 2-2507/2023\nВЕРХОВНЫЙ СУД РЕСПУБЛИКИ ДАГЕСТАН\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\n\nпо гражданскому делу № 33-293/2026\nг. Махачкала",
                Some("33-293/2026"),
            ),
            // У первой инстанции номер под видом акта — чужой.
            (
                "№ 2-2507/2023\nОПРЕДЕЛЕНИЕ\nоб описке после апелляции по делу № 33-293/2026",
                Some("2-2507/2023"),
            ),
            // Обратная косая черта перед годом; после года она отделяет другой номер.
            ("№ 12-430\\26\nРЕШЕНИЕ", Some("12-430/26")),
            (
                "Дело № 2-1234/2025 \\ М-987/2025\nРЕШЕНИЕ",
                Some("2-1234/2025"),
            ),
            (
                "Дело № 33-1234/2026 \\ 2-567/2025\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ",
                Some("33-1234/2026"),
            ),
            // В скобках номер новее — какой из двух свой, неизвестно.
            ("№ 2-5678/2025 (№ 2-123/2026)\nРЕШЕНИЕ", None),
            (
                "№ 22-1234/2025 (№ 77-770/2026)\nКАССАЦИОННОЕ ОПРЕДЕЛЕНИЕ",
                None,
            ),
            (
                "Дело № 33-3993/2026г. (№ 33-597/2026г.)\n№ 2-257/2025\nОПРЕДЕЛЕНИЕ",
                Some("33-3993/2026"),
            ),
            (
                "Дело № 33-3993/2026 (ранее № 33-597/2026)\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ",
                Some("33-3993/2026"),
            ),
            (
                "Дело № 33-542/2026\n(№ 33-15400/2025)\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ",
                Some("33-542/2026"),
            ),
            // Челябинский областной суд: индекс 11.
            (
                "Судья Бычкова В.Е.\nдело № 2-31/2025\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\n№11-1175/2026(11-14413/2025)\n23 января 2026 года г. Челябинск",
                Some("11-1175/2026"),
            ),
            (
                "Дело № 11-45/2026\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\nпо делу после определения № 88-1234/2026",
                Some("11-45/2026"),
            ),
            // Санкт-Петербургский городской суд: двоеточие после «№».
            (
                "Рег. №: 33-16488/2026 Судья: Минихина О.Л.\nУИД: 78RS0001-01-2025-005405-67\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\nгражданское дело № 2-5166/2025",
                Some("33-16488/2026"),
            ),
            (
                "Рег. №: 22-2268/2026\nДело № 1-816/2025\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ",
                Some("22-2268/2026"),
            ),
            // У арбитража номер дела и в скобках за номером производства.
            (
                "ПОСТАНОВЛЕНИЕ\n№ 17АП-11424/2025-ГК (дело № А60-5533/2025)\nг. Пермь",
                Some("А60-5533/2025"),
            ),
        ] {
            assert_eq!(number(head).as_deref(), n, "{head}");
        }
    }

    #[test]
    fn court_name_without_date_and_judge() {
        for (head, court) in [
            (
                "РЕШЕНИЕ\n15 мая 2026 года Кировский районный суд г. Самары в составе судьи",
                Some("Кировский районный суд г. Самары"),
            ),
            (
                "РЕШЕНИЕ\nгор. Самара 15 мая 2026 года суд в составе судьи",
                None,
            ),
            (
                "РЕШЕНИЕ\nКировский районный суд г. Самары 15 мая 2026 года в составе судьи",
                Some("Кировский районный суд г. Самары"),
            ),
            (
                "РЕШЕНИЕ\n15 мая 2026 года г. Самара Кировский районный суд г. Самары в составе судьи",
                Some("Кировский районный суд г. Самары"),
            ),
            (
                "Именем Российской Федерации Кировский районный суд г. Самары в составе судьи",
                Some("Кировский районный суд г. Самары"),
            ),
            (
                "Судья суда первой инстанции фио\nСудебная коллегия по гражданским делам Московского городского суда\nв составе",
                Some("Судебная коллегия по гражданским делам Московского городского суда"),
            ),
        ] {
            assert_eq!(
                extract_header(&format!("{head}\nУСТАНОВИЛ:\nтекст"))
                    .court
                    .map(|c| c.value)
                    .as_deref(),
                court,
                "{head}"
            );
        }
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

    fn act_date(text: &str) -> Option<NaiveDate> {
        extract_header(text).date_resolutive.map(|d| d.value)
    }

    /// Акт вышестоящего суда: суд первой инстанции из соседней строки — не он.
    #[test]
    fn higher_court_is_not_replaced_by_the_first_instance() {
        let act = |above: &str, court: &str| {
            extract_header(&format!(
                "{above}\nСудья Магомедов М.М.\nДело № 33-1234/2025\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\n{court} в составе:\n\
                 по апелляционной жалобе на решение\nСоветского районного суда г. Казани\nУСТАНОВИЛА:\nтекст"
            ))
            .court
            .map(|c| c.value)
        };
        let district = "Советский районный суд г. Махачкалы";
        let panel = "Судебная коллегия по гражданским делам";
        for region in ["РД", "РТ", "РФ"] {
            let court = format!("{panel} Верховного Суда {region}");
            assert_eq!(act(district, &court), Some(court.clone()));
        }
        assert_eq!(act(district, &format!("{panel} Верховного Суда ***")), None);
        assert_eq!(act(district, panel), None);
        assert_eq!(act("Златоустовский городской суд", panel), None);
        for own in [
            "Верховный Суд Республики Татарстан",
            "Санкт-Петербургский городской суд",
            "МОСКОВСКИЙ ГОРОДСКОЙ СУД",
        ] {
            assert_eq!(act(own, panel).as_deref(), Some(own));
        }
    }

    /// «р.п.» — рабочий посёлок, а не «г.р.»; «г.р.» по-прежнему рождение.
    #[test]
    fn settlement_after_the_date_is_not_a_birth() {
        for place in ["года р.п. Куйтун", "г. р.п. Куйтун", "года р. п. Куйтун"]
        {
            let t = format!(
                "Дело № 2-15/2026\nРЕШЕНИЕ\n15 января 2026 {place}\nКуйтунский районный суд Иркутской области в составе судьи\n\
                 решение, вступившее в силу\n10 января 2026 года\nУСТАНОВИЛ:\nтекст"
            );
            assert_eq!(act_date(&t), Some(ymd(2026, 1, 15)), "{place}");
        }
        for birth in [
            "г.р.",
            "г.р., уроженца",
            "г. р. проживающего",
            "года рождения",
            "г.р.проживающего",
        ] {
            let t = format!("ПРИГОВОР\nИванова И.И., 12.03.1985 {birth}\nУСТАНОВИЛ:\nтекст");
            assert_eq!(act_date(&t), None, "{birth}");
        }
    }

    /// Суды сидят и в сёлах: дата заседания рядом с селом — дата акта.
    #[test]
    fn hearing_date_outside_a_city() {
        for line in [
            "при секретаре Петровой,\nс. Красное 15 января 2026 года",
            "при секретаре Петровой\nс. Красное 15 января 2026 года",
            "при секретаре Петровой,\nпгт. Советский 15 января 2026 года",
            "рассмотрев в открытом судебном заседании в с. Красное 15 января 2026 года дело",
            "рассмотрев в открытом судебном заседании в селе Красное 15 января 2026 года дело",
            "рассмотрев в судебном заседании в г. Липецке, в помещении суда, 15 января 2026 года дело",
            "рассмотрев в открытом судебном заседании в г. Красногорске Московской области 15 января 2026 года дело",
            "рассмотрев в судебном заседании в городе Нижнем Тагиле Свердловской области 15 января 2026 года дело",
            "рассмотрев в судебном заседании в помещении Ленинского районного суда г. Самары 15 января 2026 года дело",
            "при секретаре Петровой\nсело Верхневилюйск Верхневилюйского района РС (Я) 15 января 2026 года",
            "при секретаре Петровой\nг. Минеральные Воды Ставропольского края 15 января 2026 года",
            "при секретаре Петровой И.В\nг. Липецк 15 января 2026 года",
        ] {
            let t = format!(
                "РЕШЕНИЕ\nКраснинский районный суд Липецкой области в составе судьи Иванова,\n{line}\nУСТАНОВИЛ:\nтекст"
            );
            assert_eq!(act_date(&t), Some(ymd(2026, 1, 15)), "{line}");
        }
    }

    /// «(резолютивная часть от …)» с новой строки продолжает ссылку на
    /// обжалуемое решение.
    #[test]
    fn resolutive_date_of_the_appealed_act_on_its_own_line() {
        for phrase in ["от 13 мая 2025 года", "объявлена 13 мая 2025 года"]
        {
            for reference in [
                "на решение Арбитражного суда Свердловской области\nот 20 мая 2025 года\n",
                "на решение Арбитражного суда Свердловской области от 20.05.2025\n",
                "на решение Арбитражного суда Свердловской области\nот 20 мая 2025 года, принятое в порядке упрощенного производства\n",
                "на решение Арбитражного суда Свердловской области от 20.05.2025 по делу № А60-5533/2025,\nпринятое в порядке упрощенного производства\n",
                "на решение Арбитражного суда Свердловской области от 20 мая 2025 года по делу № А60-5533/2025 о взыскании неустойки\n",
                "на решение Арбитражного суда Свердловской области от 20 мая 2025 года (судья Петров П.П.)\n",
                "на решение Арбитражного суда Свердловской области\n",
            ] {
                let t = format!(
                    "ПОСТАНОВЛЕНИЕ\n№ 17АП-1234/2025-ГК\nг. Пермь\n20 августа 2025 года Дело № А60-5533/2025\n\
                     рассмотрел апелляционную жалобу ответчика\n{reference}(резолютивная часть {phrase})\nпо делу\nУСТАНОВИЛ:\nтекст"
                );
                assert_eq!(act_date(&t), Some(ymd(2025, 8, 20)), "{reference}{phrase}");
            }
        }
        // То же в концовке, где решение оставляют без изменения.
        let filler = "Обстоятельства дела установлены судом. ".repeat(80);
        let t = format!(
            "ПОСТАНОВЛЕНИЕ\nг. Пермь\n20 августа 2025 года\nУСТАНОВИЛ:\n{filler}\nПОСТАНОВИЛ:\n\
             решение Арбитражного суда Свердловской области от 20 мая 2025 года\n\
             (резолютивная часть объявлена 13 мая 2025 года) по делу оставить без изменения."
        );
        assert_eq!(act_date(&t), Some(ymd(2025, 8, 20)));
        // Абзац начинается с даты чужого решения.
        let t = format!(
            "ПОСТАНОВЛЕНИЕ\nг. Пермь\n28 мая 2026 года\nУСТАНОВИЛ:\n{filler}\nПОСТАНОВИЛ:\n\n\
             Мотивированное решение Арбитражного суда Удмуртской Республики\n\n\
             от 11 марта 2026 года (резолютивная часть принята 27 февраля 2026 года), принятое в порядке \
             упрощенного производства, по делу № А71-17649/2025 оставить без изменения."
        );
        assert_eq!(act_date(&t), Some(ymd(2026, 5, 28)));
        let t = "ПОСТАНОВЛЕНИЕ\nот 20 мая 2026 года (резолютивная часть объявлена 13 мая 2026 года)\nУСТАНОВИЛ:\nтекст";
        assert_eq!(act_date(t), Some(ymd(2026, 5, 13)));
        // Своя фраза в скобках под видом акта остаётся.
        let t = "РЕШЕНИЕ\n(резолютивная часть от 13 мая 2025 года)\nг. Пермь 20 мая 2025 года\nУСТАНОВИЛ:\nтекст";
        assert_eq!(act_date(t), Some(ymd(2025, 5, 13)));
    }

    /// «Должника», «должностного» — не «должно быть изготовлено».
    #[test]
    fn debtor_is_not_a_promise() {
        for line in [
            "Полный текст определения по заявлению конкурсного управляющего должника изготовлен 18 мая 2026 года",
            "Определение о включении в реестр требований кредиторов должника изготовлено в полном объеме 18 мая 2026 года",
            "Мотивированное решение по жалобе на постановление должностного лица изготовлено 18 мая 2026 года",
        ] {
            let t = format!("ОПРЕДЕЛЕНИЕ\n{line}\nУСТАНОВИЛ:\nтекст");
            assert_eq!(
                extract_header(&t).date_full.map(|d| d.value),
                Some(ymd(2026, 5, 18)),
                "{line}"
            );
        }
        let t =
            "ОПРЕДЕЛЕНИЕ\nПолный текст должен быть изготовлен 18 мая 2026 года\nУСТАНОВИЛ:\nтекст";
        assert_eq!(extract_header(t).date_full, None);
    }

    /// Номер участка перед годом — не год дела.
    #[test]
    fn section_number_before_the_year() {
        for (number, value) in [
            ("2-1234/28-2025г.", "2-1234/28-2025"),
            ("2-1234/9-2025 г.", "2-1234/9-2025"),
            ("1-35/30-2025", "1-35/30-2025"),
            ("4-А-296/2025", "4-А-296/2025"),
        ] {
            let h = extract_header(&format!(
                "Дело № {number}\nРЕШЕНИЕ\n15 мая 2025 года г. Курск\nЛенинский районный суд г. Курска в составе\nУСТАНОВИЛ:\nтекст"
            ));
            assert_eq!(h.case_number.map(|n| n.value).as_deref(), Some(value));
            assert_eq!(
                h.date_resolutive.map(|d| d.value),
                Some(ymd(2025, 5, 15)),
                "{number}"
            );
        }
        assert_eq!(case_year("А40-202449/25-49-2071"), Some(2025));
        assert_eq!(case_year("3/1-55/2026"), Some(2026));
    }

    /// Своя дата в скобках в концовке: выше по тексту — обжалуемое решение с датой.
    #[test]
    fn own_date_in_brackets_at_the_end() {
        let end = |resolution: &str, phrase: &str| {
            let filler = "Обстоятельства дела установлены судом. ".repeat(80);
            extract_header(&format!(
                "АПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\n20 августа 2025 года\nУСТАНОВИЛА:\n{filler}\nОПРЕДЕЛИЛА:\n{resolution}\nСудьи\n{phrase}"
            ))
        };
        let appealed = "решение Кировского районного суда г. Самары от 12 февраля 2025 года оставить без изменения.";
        let h = end(
            appealed,
            "(мотивированное апелляционное определение изготовлено 22 августа 2025 года)",
        );
        assert_eq!(h.date_full.map(|d| d.value), Some(ymd(2025, 8, 22)));
        let h = end(
            appealed,
            "(резолютивная часть постановления объявлена 13 августа 2025 года)",
        );
        assert_eq!(h.date_resolutive.map(|d| d.value), Some(ymd(2025, 8, 13)));
    }

    /// Районный суд бывает и апелляцией на мирового судью, и коллегиальным.
    #[test]
    fn district_court_as_an_appeal_or_a_panel() {
        for (number, line, court) in [
            (
                "11-15/2025",
                "Суд апелляционной инстанции",
                "Кировский районный суд г. Самары",
            ),
            (
                "10-5/2025",
                "Суд апелляционной инстанции",
                "КИРОВСКИЙ РАЙОННЫЙ СУД ГОРОДА ОМСКА",
            ),
            (
                "11-7/2025",
                "апелляционная инстанция",
                "Златоустовский городской суд Челябинской области",
            ),
            (
                "1-15/2025",
                "судебная коллегия",
                "Ленинский районный суд г. Екатеринбурга",
            ),
            (
                "1-15/2025",
                "Судебная коллегия",
                "Нижегородский гарнизонный военный суд",
            ),
            (
                "33-15/2025",
                "Судебная коллегия по гражданским делам",
                "САНКТ – ПЕТЕРБУРГСКИЙ ГОРОДСКОЙ СУД",
            ),
        ] {
            let h = extract_header(&format!(
                "{court}\nДело № {number}\nОПРЕДЕЛЕНИЕ\n{line} в составе председательствующего\nУСТАНОВИЛ:\nтекст"
            ));
            assert_eq!(h.court.map(|c| c.value).as_deref(), Some(court), "{line}");
        }
        // Номер апелляции областного уровня: районный суд — первая инстанция.
        let h = extract_header(
            "Советский районный суд г. Омска\nДело № 33-15/2025\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\nСудебная коллегия в составе\nУСТАНОВИЛА:\nтекст",
        );
        assert_eq!(h.court, None);
    }

    /// Село после предлога — место события или рождения, а не заседания.
    #[test]
    fn village_of_an_event_is_not_the_hearing_place() {
        let t = "Дело № 2-15/2026\nРЕШЕНИЕ\nКраснинский районный суд в составе судьи Иванова, рассмотрев дело о ДТП в\n\
                 д. Ивановка 10 января 2026 года,\nв судебном заседании 15 мая 2026 года\nУСТАНОВИЛ:\nтекст";
        assert_eq!(act_date(t), Some(ymd(2026, 5, 15)));
        let t = "ПРИГОВОР\nКраснинский районный суд в составе судьи Иванова в отношении Петрова, родившегося в\n\
                 с. Красное 12 марта 1985 года,\nУСТАНОВИЛ:\nтекст";
        assert_eq!(act_date(t), None);
    }

    /// Дело мирового судьи с номером участка не спорит с номером самого акта.
    #[test]
    fn magistrate_case_does_not_hide_the_own_number() {
        for (head, own) in [
            (
                "ПОСТАНОВЛЕНИЕ\n№ 16-1234/2025\nжалоба на постановление мирового судьи по делу № 5-123/9-2025",
                "16-1234/2025",
            ),
            (
                "РЕШЕНИЕ\nпо делу № 12-15/2025\nна постановление по делу № 5-123/9-2025",
                "12-15/2025",
            ),
            (
                "Дело № 11-15/2025\nДело № 2-1234/9-2024\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ",
                "11-15/2025",
            ),
        ] {
            let h = extract_header(&format!("{head}\nУСТАНОВИЛ:\nтекст"));
            assert_eq!(
                h.case_number.map(|n| n.value).as_deref(),
                Some(own),
                "{head}"
            );
        }
    }
}
