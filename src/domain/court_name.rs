//! Точное название суда для фильтра sudact.
//!
//! Фильтр суда сайт принимает только в виде своего автодополнения
//! (`/autocomplete/<раздел>/court/`): «9 ААС (Девятый арбитражный апелляционный
//! суд)», «АС Свердловской области», «Никулинский районный суд (Город Москва)».
//! На любое другое название — и на сокращение, и на полное официальное — он
//! отвечает «Произошла ошибка: Вы выбрали несуществующий суд»
//! (`tests/fixtures/sudact/2026-12-10/doc_ajax_arbitral_court_rejected.json`).

use std::collections::HashSet;

use super::Section;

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

/// Сокращения судов, у которых одно значение: запись без пробелов → название.
/// «АС МО» здесь нет: так пишут и Московскую область, и Московский округ.
const ABBREVIATIONS: &[(&str, &str)] = &[
    ("асгм", "Арбитражный суд города Москвы"),
    ("асмо", "Арбитражный суд Московской области"),
    ("асспбило", ASSPB),
    ("асгспбило", ASSPB),
    ("аспбило", ASSPB),
    ("асгспб", ASSPB),
    ("асспб", ASSPB),
    ("мосгорсуд", "Московский городской суд"),
    ("мособлсуд", "Московский областной суд"),
    ("леноблсуд", "Ленинградский областной суд"),
    ("спбгорсуд", "Санкт-Петербургский городской суд"),
    ("сип", "Суд по интеллектуальным правам"),
];

const ASSPB: &str = "Арбитражный суд города Санкт-Петербурга и Ленинградской области";

/// Порядковые числительные судов общей юрисдикции с номером (кассационных — 9,
/// апелляционных — 5).
const ORDINALS: &[&str] = &[
    "Первый",
    "Второй",
    "Третий",
    "Четвертый",
    "Пятый",
    "Шестой",
    "Седьмой",
    "Восьмой",
    "Девятый",
];

/// Полное название суда по общепринятому сокращению: «АСГМ», «Мосгорсуд»,
/// «АС СПб и ЛО», «2 КСОЮ», «9ААС» → «9 ААС». `None` — сокращение не известно
/// или неоднозначно, и ввод остаётся как есть.
pub fn expand_court(term: &str) -> Option<String> {
    let words = norm(term);
    // «АС МО» с пробелом неоднозначно, слитное «АСМО» — нет.
    if words == "ас мо" {
        return None;
    }
    let key: String = words.split_whitespace().collect();
    if let Some((_, full)) = ABBREVIATIONS.iter().find(|(k, _)| *k == key) {
        return Some((*full).to_string());
    }
    // «ВС РФ», «ВС Республики Адыгея», «ВС РТ».
    if words.starts_with("вс ") {
        let rest: Vec<&str> = term
            .split_whitespace()
            .skip(1)
            .map(|w| region_by_abbreviation(&norm(w)).unwrap_or(w))
            .collect();
        return Some(format!("Верховный Суд {}", rest.join(" ")));
    }
    // «Тарский горсуд», «Ленинский райсуд»: сайт знает только полные слова.
    static SHORT: &[(&str, &str)] = &[
        ("горсуд", "городской суд"),
        ("райсуд", "районный суд"),
        ("облсуд", "областной суд"),
        ("крайсуд", "краевой суд"),
    ];
    let mut opened = false;
    let full: Vec<String> = term
        .split_whitespace()
        .map(
            |w| match SHORT.iter().find(|(k, _)| w.to_lowercase() == *k) {
                Some((_, f)) => {
                    opened = true;
                    (*f).to_string()
                }
                None => w.to_string(),
            },
        )
        .collect();
    if opened {
        return Some(full.join(" "));
    }
    let digits = key.bytes().take_while(u8::is_ascii_digit).count();
    let (number, kind) = key.split_at(digits);
    let kind = kind
        .strip_prefix("й")
        .or(kind.strip_prefix("ый"))
        .unwrap_or(kind);
    let n: usize = number.parse().ok()?;
    let ordinal = |max: usize| {
        (1..=max)
            .contains(&n)
            .then(|| ORDINALS.get(n - 1))
            .flatten()
    };
    match kind {
        "аас" => Some(format!("{n} ААС")),
        "ксою" => ordinal(9).map(|o| format!("{o} кассационный суд общей юрисдикции")),
        "асою" => ordinal(5).map(|o| format!("{o} апелляционный суд общей юрисдикции")),
        _ => None,
    }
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

/// Может ли суд с таким названием быть в разделе. Арбитражные суды — только в
/// арбитражном разделе, районные, городские, областные суды и участки мировых
/// судей — в любом, кроме него. Название без таких слов подходит всем разделам.
pub fn court_fits_section(term: &str, section: Section) -> bool {
    let name = norm(expand_court(term).as_deref().unwrap_or(term));
    let mut words = name.split_whitespace();
    let arbitral = name.contains("арбитражн")
        || name.starts_with("ас ")
        || words.any(|w| matches!(w, "аас" | "фас"));
    if arbitral {
        return section == Section::Arbitral;
    }
    const COMMON: &[&str] = &[
        "районн",
        "городской",
        "областной",
        "краевой",
        "гарнизонн",
        "участ",
    ];
    let common = name.contains("общей юрисдикции")
        || name
            .split_whitespace()
            .any(|w| COMMON.iter().any(|s| w.starts_with(s)));
    !(common && section == Section::Arbitral)
}

/// Участок мирового судьи.
pub fn is_magistrate(court: &str) -> bool {
    norm(court)
        .split_whitespace()
        .any(|w| w.starts_with("участ") || w.starts_with("миров"))
}

/// Суд общей юрисдикции, где дело рассматривают в первой инстанции: районный,
/// городской, гарнизонный или участок. Городские суды Москвы, Петербурга и
/// Севастополя — уровня областного.
pub fn is_first_instance(court: &str) -> bool {
    let name = norm(court);
    if ["московский", "санкт петербургский", "севастопольский"]
        .iter()
        .any(|c| {
            name.strip_prefix(c)
                .is_some_and(|r| r.starts_with(" городской"))
        })
    {
        return false;
    }
    name.split_whitespace().any(|w| {
        ["районн", "межрайонн", "городской", "гарнизонн", "участ"]
            .iter()
            .any(|s| w.starts_with(s))
    })
}

/// Регион из названия суда на сайте: «Тарский городской суд (Омская область)».
pub fn court_region(court: &str) -> Option<&str> {
    let inner = court.trim().strip_suffix(')')?;
    let region = inner[inner.rfind('(')? + 1..].trim();
    (!region.is_empty()).then_some(region)
}

/// Сокращения регионов с одним значением: «Верховный Суд РТ», «ВС УР».
const REGIONS: &[(&str, &str)] = &[
    ("рт", "Республики Татарстан"),
    ("рд", "Республики Дагестан"),
    ("рх", "Республики Хакасия"),
    ("ри", "Республики Ингушетия"),
    ("рс", "Республики Саха"),
    ("ур", "Удмуртской Республики"),
    ("кбр", "Кабардино-Балкарской Республики"),
    ("кчр", "Карачаево-Черкесской Республики"),
];

/// Сокращения, у которых значений несколько: какой это регион, неизвестно.
const UNCLEAR_REGIONS: &[(&str, &[&str])] = &[
    ("рб", &["башкортостан", "буряти"]),
    ("рк", &["карели", "коми", "калмык", "крым"]),
    ("рм", &["мордови", "марий"]),
    ("ра", &["адыге", "алтай"]),
    ("чр", &["чеченск", "чувашск"]),
];

/// Сокращение региона в названии суда, строчными буквами.
pub fn is_region_abbreviation(word: &str) -> bool {
    word == "рф"
        || REGIONS.iter().any(|(k, _)| *k == word)
        || UNCLEAR_REGIONS.iter().any(|(k, _)| *k == word)
}

fn region_by_abbreviation(word: &str) -> Option<&'static str> {
    REGIONS
        .iter()
        .find(|(k, _)| *k == word)
        .map(|(_, full)| *full)
}

/// Название в скобках в конце, если это имя суда для фильтра: карточка пишет
/// «Арбитражный суд города Москвы (АС города Москвы)», «… округа (ФАС СЗО)»,
/// «Семнадцатый арбитражный апелляционный суд (17 ААС)».
fn filter_name_in_brackets(term: &str) -> Option<&str> {
    let inner = term.strip_suffix(')')?;
    let inner = inner[inner.rfind('(')? + 1..].trim();
    let name = norm(inner);
    (name.starts_with("ас ") || name.starts_with("фас ") || name.ends_with(" аас")).then_some(inner)
}

/// Часть названия арбитражного суда после «АС», как её пишет сайт: «г. Москвы» →
/// «города Москвы». Два названия у сайта свои — «АС Санкт-Петербурга и
/// Ленинградской обл.» и «АС города Севастополь» (проверено 22 декабря 2026), —
/// поэтому ищется их общее начало с официальными.
fn arbitral_place(rest: &str) -> String {
    let mut rest = rest.trim();
    // «Северо-Западного округа (г. Санкт-Петербург)», «…, г. Санкт-Петербург»:
    // город — место округа, а не суд этого города.
    if rest.to_lowercase().contains("округ")
        && let Some(i) = rest.find(['(', ','])
    {
        rest = rest[..i].trim_end();
    }
    let lower = rest.to_lowercase();
    let city = ["города ", "город ", "гор.", "г."]
        .iter()
        .find_map(|m| lower.strip_prefix(m))
        .unwrap_or(&lower)
        .trim_start();
    if city.starts_with("санкт-петербург") {
        return "Санкт-Петербурга".to_string();
    }
    if city.starts_with("севастопол") {
        return "города Севастопол".to_string();
    }
    for short in ["г.", "гор.", "г "] {
        if lower.starts_with(short) {
            let name: String = rest.chars().skip(short.chars().count()).collect();
            return format!("города {}", name.trim());
        }
    }
    rest.to_string()
}

/// Формы суда общей юрисдикции с городом после слова «суд». Суды Москвы и
/// Петербурга сайт пишет без города, регион — в скобках: «Никулинский районный
/// суд (Город Москва)». У остальных пробел после «г.» есть не всегда:
/// «Ленинский районный суд г. Ульяновска», но «Советский районный суд г.Тулы».
fn common_court_forms(term: &str) -> Vec<String> {
    let Some(court) = court_without_place(term) else {
        return Vec::new();
    };
    let place = term[court.len()..].trim();
    if place.starts_with('(') {
        return Vec::new();
    }
    let lower = place.to_lowercase();
    let marker = ["города ", "гор.", "г."]
        .into_iter()
        .find(|m| lower.starts_with(m));
    let skip = marker.map_or(0, |m| m.chars().count());
    let city: String = place.chars().skip(skip).collect();
    let city = city.trim();
    match city.to_lowercase().as_str() {
        "москвы" => vec![format!("{court} (Город Москва)")],
        "санкт-петербурга" | "спб" => {
            vec![format!("{court} (Город Санкт-Петербург)")]
        }
        _ if marker.is_none() || city.is_empty() => Vec::new(),
        _ => vec![format!("{court} г. {city}"), format!("{court} г.{city}")],
    }
}

/// Название суда общей юрисдикции без места после слова «суд»: «Никулинский
/// районный суд г. Москвы» → «Никулинский районный суд». У сайта место стоит в
/// скобках («… (Город Москва)»), и официальная запись в него не попадает.
/// Варианты по такой форме сверяются с вводом ([`pick_by_words`]).
pub fn court_without_place(term: &str) -> Option<String> {
    let words: Vec<&str> = term.split_whitespace().collect();
    let at = words.iter().position(|w| norm(w) == "суд")?;
    (at > 0 && at + 1 < words.len() && court_fits_section(term, Section::Regular))
        .then(|| words[..=at].join(" "))
}

/// Другая запись того же суда: набор слов совпадает либо одна из записей стоит
/// в скобках другой — «9 ААС (Девятый арбитражный апелляционный суд)» и
/// «Девятый арбитражный апелляционный суд (9 ААС)», «АС города Москвы» и
/// «Арбитражный суд города Москвы (АС города Москвы)».
pub fn same_court(a: &str, b: &str) -> bool {
    let words = |s: &str| {
        let mut w: Vec<String> = norm(s).split_whitespace().map(str::to_string).collect();
        w.sort_unstable();
        w
    };
    let in_brackets = |long: &str, short: &str| {
        filter_name_in_brackets(long).is_some_and(|x| norm(x) == norm(short))
    };
    words(a) == words(b) || in_brackets(a, b) || in_brackets(b, a)
}

/// Название без сокращений «АС …» и «… обл.» — для сверки слов.
fn spelled_out(name: &str) -> String {
    let name = match name.strip_prefix("ас ") {
        Some(rest) => format!("арбитражный суд {rest}"),
        None => name.to_string(),
    };
    name.split_whitespace()
        .map(|w| match w {
            "обл" => "области".to_string(),
            "рф" => "российской федерации".to_string(),
            w => region_by_abbreviation(w).map_or_else(|| w.to_string(), norm),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Вариант, в котором есть каждое слово ввода с точностью до окончания; для
/// вариантов, найденных по укороченной форме. Ни одного — суд не найден: чужой
/// суд с тем же именем в другом городе не предлагается.
pub fn pick_by_words(court: &str, variants: &[String]) -> CourtPick {
    let mut fit: Vec<String> = variants
        .iter()
        .filter(|v| court_name_matches(v, court) == Some(true))
        .cloned()
        .collect();
    if fit.is_empty() {
        // Совпал только регион в скобках: суд может быть и в другом городе. Его
        // называют вариантом, но сами не выбирают.
        let near: Vec<String> = variants
            .iter()
            .filter(|v| court_name_matches(v, court).is_none())
            .take(MAX_COURT_VARIANTS)
            .cloned()
            .collect();
        if !near.is_empty() {
            return CourtPick::Ambiguous(near);
        }
    }
    fit.truncate(MAX_COURT_VARIANTS);
    match fit.len() {
        0 => CourtPick::NotFound,
        // Список обрезан сайтом: одноимённый суд того же региона мог остаться за
        // пределом («Октябрьский районный суд Ростовской области» — не ростовский).
        // Город варианта назван во вводе или у варианта его нет — сомнений нет.
        1 if variants.len() >= MAX_COURT_VARIANTS && !city_is_named(&fit[0], court) => {
            CourtPick::NotFound
        }
        1 => CourtPick::Found(fit.remove(0)),
        _ => CourtPick::Ambiguous(fit),
    }
}

/// Назван ли во вводе город варианта: «г. Екатеринбурга» в «… суд г.
/// Екатеринбурга (Свердловская область)». Прилагательное от города («Ростовской
/// области» и «г. Ростова-на-Дону») им не считается.
fn city_is_named(variant: &str, court: &str) -> bool {
    let own = norm(variant.rfind('(').map_or(variant, |i| &variant[..i]));
    let court = norm(court);
    own.split_whitespace()
        .skip_while(|w| *w != "суд")
        .skip(1)
        .filter(|w| w.chars().count() >= 3 && !matches!(*w, "гор" | "город" | "города"))
        .all(|city| {
            let n = city.chars().count();
            let stem: String = city.chars().take(n.saturating_sub(1).max(3)).collect();
            court
                .split_whitespace()
                .any(|w| w.starts_with(&stem) && w.chars().count() <= n + 1)
        })
}

/// Тот ли это суд: каждое слово переданного названия — начало какого-то слова
/// названия суда акта (окончания не учитываются). `None` — уверенно сравнить
/// нельзя: «АС МО» — и суд Московской области, и суд Московского округа; «суд
/// г. Кемерово» и «суд … (Кемеровская область)» — может быть, разные города.
pub fn court_name_matches(act_court: &str, wanted: &str) -> Option<bool> {
    let stem = |w: &str| -> String {
        let n = w.chars().count();
        let keep = n.saturating_sub(2).max(4).min(n);
        w.chars().take(keep).collect()
    };
    let act = spelled_out(&norm(act_court));
    let act_words: Vec<&str> = act.split_whitespace().collect();
    // Имя суда — слово перед его видом: «Новгородский районный суд». Регион в
    // названии соседнего суда («Боровичский районный суд Новгородской области») —
    // не имя.
    let named = |words: &[&str], i: usize| {
        words.get(i + 1).is_some_and(|next| {
            [
                "районн",
                "межрайонн",
                "городск",
                "областн",
                "краев",
                "гарнизонн",
                "окружн",
            ]
            .iter()
            .any(|kind| next.starts_with(kind))
        })
    };
    // «АСГМ» — ни одного общего слова с «Арбитражный суд города Москвы».
    let wanted = norm(expand_court(wanted).as_deref().unwrap_or(wanted));
    if wanted == "ас мо" {
        return (!(act.contains("арбитражн") && act.contains("московск"))).then_some(false);
    }
    // «АС Уральского округа»: в шапке акта сокращения нет.
    let wanted = spelled_out(&wanted);
    // Участок назван без должности: «Судебный участок № 56 …».
    let wanted = match wanted
        .strip_prefix("мировой судья ")
        .or_else(|| wanted.strip_prefix("мирового судьи "))
    {
        Some(rest) => rest.replacen("судебного участка", "судебный участок", 1),
        None => wanted,
    };
    let adjective = |w: &str| {
        [
            "ская",
            "ской",
            "ский",
            "ского",
            "цкая",
            "цкой",
            "цкий",
            "цкого",
        ]
        .iter()
        .any(|e| w.ends_with(e))
    };
    let mut checked = false;
    let mut city = false;
    let mut region_only = false;
    let mut unsure = false;
    let wanted_words: Vec<&str> = wanted.split_whitespace().collect();
    for (i, word) in wanted_words.iter().copied().enumerate() {
        // «города», «г.» есть не в каждой записи: «АС Санкт-Петербурга …».
        // Само название города сверяется строже, иначе «Москвы» подойдёт к
        // «Московской области».
        if matches!(word, "города" | "город" | "гор" | "г") {
            city = true;
            continue;
        }
        let after_city = std::mem::take(&mut city);
        // «9 ААС» и «19 ААС», участки № 2 и № 20 — разные суды.
        if word.bytes().all(|c| c.is_ascii_digit()) {
            if !act_words.contains(&word) {
                return Some(false);
            }
        } else if word.chars().count() >= 2 {
            let stem = if after_city {
                let n = word.chars().count();
                word.chars().take(n.saturating_sub(1).max(4)).collect()
            } else {
                stem(word)
            };
            let own = named(&wanted_words, i);
            let mut same = act_words
                .iter()
                .enumerate()
                .filter(|(j, a)| a.starts_with(&stem) && (!own || named(&act_words, *j)))
                .map(|(_, a)| a)
                .peekable();
            if same.peek().is_none() {
                // «ВС РК»: то ли это Карелия, то ли Коми, не узнать.
                let unclear = UNCLEAR_REGIONS.iter().any(|(k, regions)| {
                    *k == word
                        && act_words
                            .iter()
                            .any(|a| regions.iter().any(|r| a.starts_with(r)))
                });
                if unclear {
                    unsure = true;
                    continue;
                }
                return Some(false);
            }
            // Город сверяется с городом, а не с названием области: «г. Кирова» —
            // не «Кировская область».
            region_only |= after_city && !adjective(word) && same.all(|a| adjective(a));
        } else {
            continue;
        }
        checked = true;
    }
    (!region_only && !unsure).then_some(checked)
}

/// Формы ввода для автодополнения судов, по порядку запросов. Сайт пишет «АС …»
/// вместо «Арбитражный суд …» и на полное название ничего не находит, поэтому
/// короткая форма — первой: «Арбитражный суд Свердловской
/// области» → «АС Свердловской области», «Арбитражный суд Московского округа» →
/// «ФАС МО (ФАС Московского округа)» по «АС Московского округа».
pub fn court_terms(term: &str) -> Vec<String> {
    let term = term.split_whitespace().collect::<Vec<_>>().join(" ");
    // Известное сокращение сразу ищется названием: на «АСГМ» сайт не ответит.
    let term = expand_court(&term).unwrap_or(term);
    if let Some(name) = filter_name_in_brackets(&term) {
        return vec![name.to_string()];
    }
    let mut out = Vec::with_capacity(2);
    let lower = term.to_lowercase();
    for prefix in ["арбитражный суд ", "ас "] {
        if lower.starts_with(prefix) {
            let rest: String = term.chars().skip(prefix.chars().count()).collect();
            if !rest.trim().is_empty() {
                out.push(format!("АС {}", arbitral_place(&rest)));
            }
        }
    }
    if out.is_empty() {
        out = common_court_forms(&term);
    }
    if !out.contains(&term) {
        out.push(term);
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
                "АС Свердловской области",
                "Арбитражный суд Свердловской области"
            ])
        );
        assert_eq!(court_terms("арбитражный суд"), v(&["арбитражный суд"]));
    }

    #[test]
    fn abbreviations_expand_only_when_unambiguous() {
        for (term, full) in [
            ("АСГМ", "Арбитражный суд города Москвы"),
            ("асгм", "Арбитражный суд города Москвы"),
            ("АС СПб и ЛО", ASSPB),
            ("Мосгорсуд", "Московский городской суд"),
            ("9ААС", "9 ААС"),
            ("17 ААС", "17 ААС"),
            ("2 КСОЮ", "Второй кассационный суд общей юрисдикции"),
            ("2-й КСОЮ", "Второй кассационный суд общей юрисдикции"),
            ("1 АСОЮ", "Первый апелляционный суд общей юрисдикции"),
        ] {
            assert_eq!(expand_court(term).as_deref(), Some(full), "{term}");
        }
        for term in [
            "АС МО",
            "12 КСОЮ",
            "0 КСОЮ",
            "Арбитражный суд города Москвы",
            "участок № 3",
            "",
        ] {
            assert_eq!(expand_court(term), None, "{term}");
        }
        assert_eq!(
            court_terms("АСГМ"),
            v(&["АС города Москвы", "Арбитражный суд города Москвы"])
        );
    }

    #[test]
    fn official_names_become_site_terms() {
        for (term, first) in [
            ("Арбитражный суд г. Москвы", "АС города Москвы"),
            ("Арбитражный суд гор. Москвы", "АС города Москвы"),
            ("АС г.Москвы", "АС города Москвы"),
            (
                "Арбитражный суд города Москвы (АС города Москвы)",
                "АС города Москвы",
            ),
            (
                "Арбитражный суд Северо-Западного округа (ФАС СЗО)",
                "ФАС СЗО",
            ),
            (
                "Семнадцатый арбитражный апелляционный суд (17 ААС)",
                "17 ААС",
            ),
            ("АС СПб и ЛО", "АС Санкт-Петербурга"),
            (
                "Арбитражный суд города Санкт-Петербурга и Ленинградской области",
                "АС Санкт-Петербурга",
            ),
            ("Арбитражный суд города Севастополя", "АС города Севастопол"),
            (
                "Никулинский районный суд г. Москвы",
                "Никулинский районный суд (Город Москва)",
            ),
            (
                "Выборгский районный суд города Санкт-Петербурга",
                "Выборгский районный суд (Город Санкт-Петербург)",
            ),
            (
                "Ленинский районный суд города Ульяновска",
                "Ленинский районный суд г. Ульяновска",
            ),
            // Вид самого сайта остаётся как есть.
            (
                "17 ААС (Семнадцатый арбитражный апелляционный суд)",
                "17 ААС (Семнадцатый арбитражный апелляционный суд)",
            ),
            (
                "Никулинский районный суд (Город Москва)",
                "Никулинский районный суд (Город Москва)",
            ),
        ] {
            assert_eq!(court_terms(term)[0], first, "{term}");
        }
    }

    #[test]
    fn city_without_a_space_is_tried_too() {
        assert_eq!(
            court_terms("Советский районный суд г. Тулы"),
            v(&[
                "Советский районный суд г. Тулы",
                "Советский районный суд г.Тулы"
            ])
        );
        assert_eq!(
            court_terms("Никулинский районный суд"),
            v(&["Никулинский районный суд"])
        );
    }

    #[test]
    fn one_court_in_two_spellings() {
        for (a, b) in [
            (
                "9 ААС (Девятый арбитражный апелляционный суд)",
                "Девятый арбитражный апелляционный суд (9 ААС)",
            ),
            (
                "АС города Москвы",
                "Арбитражный суд города Москвы (АС города Москвы)",
            ),
        ] {
            assert!(same_court(a, b) && same_court(b, a), "{a}");
        }
        assert!(!same_court("9 ААС", "19 ААС"));
        assert!(!same_court(
            "Ленинский районный суд г. Ульяновска (Ульяновская область)",
            "Ленинский районный суд г. Астрахани (Астраханская область)"
        ));
    }

    #[test]
    fn place_after_the_court_is_checked_not_searched() {
        assert_eq!(
            court_without_place("Никулинский районный суд г. Москвы").as_deref(),
            Some("Никулинский районный суд")
        );
        for term in [
            "Никулинский районный суд",
            "суд г. Москвы",
            "Арбитражный суд г. Москвы",
            "Судебный участок № 3",
        ] {
            assert_eq!(court_without_place(term), None, "{term}");
        }
        let one = v(&["Никулинский районный суд (Город Москва)"]);
        assert_eq!(
            pick_by_words("Никулинский районный суд г. Москвы", &one),
            CourtPick::Found(one[0].clone())
        );
        // «г. Кирова» — не «Кировская область»: вариант назван, но не выбран.
        for (court, other) in [
            (
                "Советский районный суд г. Кирова",
                "Советский районный суд (Кировская область)",
            ),
            (
                "Орджоникидзевский районный суд г. Кемерово",
                "Орджоникидзевский районный суд г. Новокузнецка (Кемеровская область)",
            ),
            (
                "Ленинский районный суд города Омска",
                "Ленинский районный суд (Омская область)",
            ),
        ] {
            let near = v(&[other]);
            assert_eq!(
                pick_by_words(court, &near),
                CourtPick::Ambiguous(near),
                "{court}"
            );
            assert_eq!(court_name_matches(other, court), None, "{court}");
        }
        // Суд с тем же именем в другом городе — не он.
        assert_eq!(
            pick_by_words("Никулинский районный суд г. Тулы", &one),
            CourtPick::NotFound
        );
        let two = v(&[
            "Ленинский районный суд г. Ульяновска (Ульяновская область)",
            "Ленинский районный суд г. Астрахани (Астраханская область)",
        ]);
        assert_eq!(
            pick_by_words("Ленинский районный суд города Астрахани", &two),
            CourtPick::Found(two[1].clone())
        );
    }

    #[test]
    fn court_names_are_compared_by_words() {
        const SZO: &str = "Арбитражный суд Северо-Западного округа (ФАС СЗО)";
        for (act, wanted, same) in [
            (SZO, "АС Северо-Западного округа", Some(true)),
            (
                "АРБИТРАЖНЫЙ СУД СЕВЕРО-ЗАПАДНОГО ОКРУГА",
                "АС Северо-Западного округа",
                Some(true),
            ),
            (
                "Арбитражный суд Уральского округа",
                "АС Московского округа",
                Some(false),
            ),
            (
                "Судебный участок № 56 Советского судебного района г. Самары",
                "Мировой судья судебного участка № 56 Советского судебного района г. Самары",
                Some(true),
            ),
            (
                "Судебный участок № 56 Советского судебного района г. Самары",
                "Мировой судья судебного участка № 5 Советского судебного района г. Самары",
                Some(false),
            ),
            // «АС МО» — область или округ: сверить нельзя.
            ("Арбитражный суд Московской области", "АС МО", None),
            ("Арбитражный суд Московского округа (ФАС МО)", "АС МО", None),
            ("Арбитражный суд города Москвы", "АС МО", Some(false)),
            (
                "Арбитражный суд Московской области",
                "Арбитражный суд города Москвы",
                Some(false),
            ),
            (
                "АС Санкт-Петербурга и Ленинградской обл.",
                "АС СПб и ЛО",
                Some(true),
            ),
            (
                "Судебный участок № 15 г. Череповца",
                "Мировой судья судебного участка № 15 г. Череповца",
                Some(true),
            ),
        ] {
            assert_eq!(court_name_matches(act, wanted), same, "{act} / {wanted}");
        }
    }

    #[test]
    fn section_follows_from_the_name() {
        for name in [
            "9 ААС",
            "АСГМ",
            "АС Свердловской области",
            "Арбитражный суд Уральского округа",
            "ФАС МО",
        ] {
            assert!(court_fits_section(name, Section::Arbitral), "{name}");
            assert!(!court_fits_section(name, Section::Regular), "{name}");
            assert!(!court_fits_section(name, Section::Magistrate), "{name}");
        }
        for name in [
            "Никулинский районный суд",
            "Мосгорсуд",
            "2 КСОЮ",
            "Судебный участок № 3",
        ] {
            assert!(!court_fits_section(name, Section::Arbitral), "{name}");
            assert!(court_fits_section(name, Section::Regular), "{name}");
            assert!(court_fits_section(name, Section::Magistrate), "{name}");
        }
        // По такому названию раздел не определить: спрашиваются все.
        for s in [Section::Arbitral, Section::Regular, Section::Magistrate] {
            assert!(court_fits_section("Никулинский", s));
            assert!(court_fits_section("Свердловской", s));
        }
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

    /// Город после названия округа — место суда, а не сам суд.
    #[test]
    fn district_court_with_a_city_stays_a_district_court() {
        for name in [
            "Арбитражный суд Северо-Западного округа (г. Санкт-Петербург)",
            "Арбитражный суд Северо-Западного округа, г. Санкт-Петербург",
        ] {
            assert_eq!(court_terms(name)[0], "АС Северо-Западного округа", "{name}");
        }
        for own in [
            "Арбитражный суд города Санкт-Петербурга и Ленинградской области",
            "Арбитражный суд г. Санкт-Петербурга",
        ] {
            assert_eq!(court_terms(own)[0], "АС Санкт-Петербурга", "{own}");
        }
    }

    /// Список из десяти вариантов обрезан сайтом: единственный подходящий в нём —
    /// ещё не единственный.
    #[test]
    fn cut_list_does_not_prove_the_only_court() {
        let mut variants = v(&["Октябрьский районный суд г. Ростова-на-Дону (Ростовская область)"]);
        let wanted = "Октябрьский районный суд Ростовской области";
        assert!(matches!(
            pick_by_words(wanted, &variants),
            CourtPick::Found(_)
        ));
        for i in 0..9 {
            variants.push(format!(
                "Октябрьский районный суд г. Город{i} (Омская область)"
            ));
        }
        assert_eq!(pick_by_words(wanted, &variants), CourtPick::NotFound);
        // Город назван во вводе либо у варианта его нет: сомнений нет.
        for (court, found) in [
            (
                "Октябрьский районный суд г. Ростова-на-Дону Ростовской области",
                variants[0].clone(),
            ),
            (
                "Октябрьский районный суд Ростова-на-Дону",
                variants[0].clone(),
            ),
        ] {
            assert_eq!(
                pick_by_words(court, &variants),
                CourtPick::Found(found),
                "{court}"
            );
        }
        variants[0] = "Октябрьский районный суд (Ростовская область)".to_string();
        assert_eq!(
            pick_by_words(wanted, &variants),
            CourtPick::Found(variants[0].clone())
        );
    }

    /// Имя суда не сверяется с названием региона.
    #[test]
    fn court_named_after_its_region() {
        let wanted = "Новгородский районный суд (Новгородская область)";
        for other in [
            "Боровичский районный суд (Новгородская область)",
            "Боровичский районный суд Новгородской области",
        ] {
            assert_eq!(court_name_matches(other, wanted), Some(false), "{other}");
        }
        for same in [
            wanted,
            "Новгородский районный суд Новгородской области",
            "Новгородского районного суда Новгородской области",
        ] {
            assert_eq!(court_name_matches(same, wanted), Some(true), "{same}");
        }
        assert_eq!(
            court_name_matches(
                "Тарский городской суд (Омская область)",
                "Омская область, Тарский городской суд"
            ),
            Some(true)
        );
    }

    /// «ВС» — Верховный Суд; «РТ» — Татарстан.
    #[test]
    fn supreme_court_abbreviation() {
        let adygea = "Верховный Суд Республики Адыгея (Республика Адыгея)";
        for wanted in ["ВС Республики Адыгея", "ВС Адыгеи"] {
            assert_eq!(court_name_matches(adygea, wanted), Some(true), "{wanted}");
        }
        for act in ["Верховный Суд РФ", "Верховный Суд Российской Федерации"]
        {
            for wanted in [
                "ВС РФ",
                "Верховный Суд РФ",
                "Верховный Суд Российской Федерации",
            ] {
                assert_eq!(
                    court_name_matches(act, wanted),
                    Some(true),
                    "{act}, {wanted}"
                );
            }
        }
        let tatarstan = "Верховный Суд Республики Татарстан (Республика Татарстан)";
        for same in [
            "ВС РТ",
            "Верховный суд РТ",
            "Верховный Суд Республики Татарстан",
        ] {
            assert_eq!(court_name_matches(tatarstan, same), Some(true), "{same}");
            assert_eq!(
                court_name_matches("Верховного Суда РТ", same),
                Some(true),
                "{same}"
            );
            assert_eq!(court_name_matches(adygea, same), Some(false), "{same}");
        }
        // «РК» — Карелия, Коми, Калмыкия или Крым, но не Татарстан.
        assert_eq!(
            court_name_matches("Верховный Суд Республики Коми", "ВС РК"),
            None
        );
        assert_eq!(court_name_matches(tatarstan, "ВС РК"), Some(false));
        assert_eq!(
            court_terms("ВС РТ"),
            v(&["Верховный Суд Республики Татарстан"])
        );
        assert_eq!(
            court_name_matches("Омский областной суд", "ВС РТ"),
            Some(false)
        );
        assert_eq!(
            court_terms("ВС Республики Адыгея"),
            v(&["Верховный Суд Республики Адыгея"])
        );
    }
}
