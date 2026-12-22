//! Запись статьи закона: приведение к виду, который понимает автодополнение
//! sudact, и ссылка на статью в тексте запроса.
//!
//! Автодополнение ищет подстроку в названиях вида «Статья 12.8. …(КОАП)» и
//! «Статья 159. …(УК РФ)». Обычная юридическая запись в него не попадает: на
//! «12.8 КоАП РФ» и «ч. 1 ст. 159 УК РФ» ответ пустой, на «12.8 КОАП» и
//! «159 УК РФ» — одна статья (проверено 22 декабря 2026).

use std::sync::LazyLock;

use regex::Regex;

/// Кодексы, которые бывают в ссылке на статью.
const CODES: &str = "гк|нк|ук|тк|жк|зк|апк|гпк|кас|упк|ск|бк|уик|вк|лк|грк|коап";

static CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?i)\b({CODES})\b")).expect("regex"));

/// Номер статьи; дефис — для «15.25-1», точки — для «61.11».
const NUM: &str = r"\d+(?:[.\-]\d+)*";

/// «ст.», «ст.ст.», «статья» в любом падеже.
const WORD: &str = r"\bст(?:ать[а-яё]*|\.\s*ст\.?|\.)?";

/// Часть, пункт, подпункт, абзац с номерами или буквой: «ч. 1», «п. 1, 2»,
/// «п. «г»». В фильтре сайта их нет.
const PART_TEXT: &str = r#"\b(?:(?:ч|абз|част[а-яё]+|абзац[а-яё]*)\.?\s*\d+(?:\.\d+)*(?:\s*(?:,|и)\s*\d{1,2}(?:\.\d+)*\b)*|(?:пп|подп|п|подпункт[а-яё]*|пункт[а-яё]*)(?:\.?\s*(?:\d+(?:\.\d+)*|[«"“][а-яё][»"”])|(?:\.\s*|\s+)[а-яё]\b)(?:\s*(?:,|и)\s*(?:\d{1,2}(?:\.\d+)*\b|[«"“][а-яё][»"”]))*)"#;

/// Номер после «ст.», «статья».
static NUMBER_AFTER_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?i){WORD}\s*({NUM})")).expect("regex"));

static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(NUM).expect("regex"));

static PART: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i){PART_TEXT}")).expect("regex"));

/// Ссылка на статью с кодексом внутри текста запроса, вместе с частями и
/// пунктами: «ч. 1 ст. 159 УК РФ», «ст. 159 ч. 1 УК РФ», «333 ГК».
static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)(?:{PART_TEXT}[\s,]+)*(?:{WORD}\s*(?P<word>{NUM})(?:[\s,]+{PART_TEXT})*[\s,]*|\b(?P<bare>{NUM})\s*)\b(?P<code>{CODES})\b(?P<rf>\s+(?:рф|российской\s+федерации)\b)?"
    ))
    .expect("regex")
});

/// Число, которое номером статьи не бывает: перед ним часть, глава.
static AFTER_UNIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^а-яёa-z0-9])(?:ч|п|пп|подп|абз|част[а-яё]+|пункт[а-яё]*|подпункт[а-яё]*|абзац[а-яё]*|гл|глав[а-яё]*|разд|раздел[а-яё]*|подраздел[а-яё]*|параграф[а-яё]*|§|№)\.?\s*(?:№\s*)?$",
    )
    .expect("regex")
});

/// Слова адреса: «дом 5 УК Жилсервис», «гараж 15 ГК».
static AFTER_ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^а-яёa-z0-9])(?:д|дом[а-яё]*|кв|квартир[а-яё]*|корп|корпус[а-яё]*|стр|строени[а-яё]*|гараж[а-яё]*|бокс[а-яё]*|участ[а-яё]+)\.?\s*$",
    )
    .expect("regex")
});

/// После сокращения назван другой кодекс с тем же именем: московский КоАП,
/// кодексы РСФСР. Сайт знает только действующие федеральные, и статья с тем же
/// номером в них — о другом: «ст. 8.14 КоАП г. Москвы» — парковка, в
/// федеральном — водопользование.
fn another_code(code: &str, after: &str) -> bool {
    static SOVIET: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^\s*(?:РСФСР|СССР)\b").expect("regex"));
    static REGIONAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)^\s*(?:(?:(?:г\.|гор\.|города)\s*)?(?:москвы|санкт-петербурга|севастополя)\b|республики\b|р[тдбкмх]\b|(?:хм|ян)ао\b|[а-яё-]+(?:ской|цкой)\s+(?:области|обл|республики)\b|[а-яё-]+(?:ского|цкого)\s+(?:края|автономного|ао)\b)",
        )
        .expect("regex")
    });
    SOVIET.is_match(after) || code.to_lowercase() == "коап" && REGIONAL.is_match(after)
}

/// Другой закон вместе с его номером: «Закона РФ от 07.02.1992 № 2300-1»,
/// «214-ФЗ», «ФЗ-214», «ЗоЗПП».
static LAW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:федеральн[а-яё]+\s+)?(?:конституционн[а-яё]+\s+)?\bзакон(?:а|у|ом|е)?\b(?:[^\d№]{0,80}?(?:от\s+\d{1,2}\.\d{1,2}\.\d{4}[^\d№]{0,10}?)?(?:№|\bN)\s*\d+(?:-\d+)?(?:\s*-\s*фз\b)?)?|\b\d+\s*[-–—]\s*фз\b|\bфз\b(?:[\s\-–—]*(?:№|N)?\s*\d+(?:-\d+)?)?|\b(?:зозпп|зпп|зоб|осаго|пленума)\b",
    )
    .expect("regex")
});

/// Прочие акты. Те же слова бывают в названии статьи («ст. 264 нарушение правил
/// УК РФ»), поэтому считаются только сразу после номера: «п. 5 Правил».
static LESSER_ACT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:правил|постановлени[яюе]|конституции|устава|положения|приказа|инструкции|регламента)\b",
    )
    .expect("regex")
});

/// Между номером статьи и названием закона — только другие номера: «ст. 18, 23
/// ЗоЗПП», «п. 5 ст. 28, п. 6 ст. 13 ЗоЗПП».
static LIST_ONLY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)^(?:[\s,;\-–—]|\bи\b|{PART_TEXT}|{WORD}|{NUM})*$"
    ))
    .expect("regex")
});

/// Кодекс сразу после номера: «333 ГК», «159 ч. 4 УК».
static CODE_NEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(?i)^(?:\s|{PART_TEXT})*\b(?:{CODES})\b")).expect("regex")
});

/// Номер сразу после кодекса: «ГК РФ ст. 333».
static NUMBER_NEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)^\s*(?:рф|российской\s+федерации)?\s*:?\s*(?:{PART_TEXT}[\s,]*)*(?:{WORD}\s*)?\d"
    ))
    .expect("regex")
});

/// Места в записи, где назван другой закон.
fn other_laws(input: &str) -> Vec<std::ops::Range<usize>> {
    LAW.find_iter(input)
        .map(|m| {
            // «ст. 28 ФЗ 333 ГК РФ»: 333 — статья кодекса, а не номер закона.
            let bare = "фз".len();
            let own_number = m.as_str().to_lowercase().starts_with("фз")
                && m.len() > bare
                && CODE_NEXT.is_match(&input[m.end()..]);
            m.start()..if own_number {
                m.start() + bare
            } else {
                m.end()
            }
        })
        .collect()
}

/// Номера статей кодекса `codes`, без статей других законов. Закон называют и после
/// статьи («ст. 13 ЗоЗПП, ст. 333 ГК РФ»), и до неё («ЗоЗПП ст. 13, ГК РФ ст. 333»):
/// порядок виден по тому, что в записи стоит первым.
fn numbers_of_code<'a>(
    input: &str,
    numbers: &[regex::Match<'a>],
    codes: &[regex::Match<'_>],
) -> Vec<regex::Match<'a>> {
    let laws = other_laws(input);
    let free: Vec<regex::Match<'a>> = numbers
        .iter()
        .filter(|m| !laws.iter().any(|l| l.contains(&m.start())))
        .copied()
        .collect();
    let first_name = codes
        .iter()
        .map(regex::Match::start)
        .chain(laws.iter().map(|l| l.start))
        .min();
    let name_first = free
        .first()
        .is_some_and(|n| first_name.is_some_and(|f| f < n.start()));
    let last_before = |ends: &mut dyn Iterator<Item = usize>, at: usize| {
        ends.filter(|e| *e <= at).max().unwrap_or(0)
    };
    free.into_iter()
        .filter(|m| {
            if name_first {
                let next_code = codes.iter().find(|c| c.start() >= m.end());
                let own = CODE_NEXT.is_match(&input[m.end()..])
                    && next_code.is_some_and(|c| !NUMBER_NEXT.is_match(&input[c.end()..]));
                own || last_before(&mut codes.iter().map(regex::Match::end), m.start())
                    > last_before(&mut laws.iter().map(|l| l.end), m.start())
            } else {
                let lesser = LESSER_ACT.find_iter(input).map(|l| l.start());
                !laws
                    .iter()
                    .map(|l| l.start)
                    .chain(lesser)
                    .filter(|l| *l >= m.end())
                    .any(|l| LIST_ONLY.is_match(&input[m.end()..l]))
            }
        })
        .collect()
}

/// Дата, а не номер статьи.
static DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{1,2}\.\d{1,2}\.\d{4}$").expect("regex"));

/// Запись, которую автодополнение понимает и так: «333 ГК», «159 УК РФ».
static SITE_FORM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)^\s*\d+(?:[.\-]\d+)*\s+(?:{CODES})(?:\s+рф)?\s*$"
    ))
    .expect("regex")
});

/// Статья в виде, который находит автодополнение.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArticleTerm {
    /// «12.8 КОАП», «159 УК РФ».
    pub term: String,
    /// В записи были часть, пункт или подпункт: сайт отбирает по статье целиком.
    pub part_dropped: bool,
    /// В записи была ещё одна статья: фильтр сайта принимает одну.
    pub others_dropped: bool,
}

/// Понимает ли автодополнение запись без переделки. «12.8 КоАП РФ» — нет: у
/// сайта этот кодекс пишется «КОАП», без «РФ».
pub fn is_site_form(input: &str) -> bool {
    let lower = input.to_lowercase();
    SITE_FORM.is_match(input) && !(lower.contains("коап") && lower.contains("рф"))
}

/// Приводит запись статьи к виду автодополнения. `None` — номера или кодекса в
/// записи нет либо кодексов несколько: ввод остаётся как есть.
pub fn article_term(input: &str) -> Option<ArticleTerm> {
    let codes: Vec<regex::Match> = CODE.find_iter(input).collect();
    let code = codes.first()?.as_str().to_uppercase();
    if codes
        .iter()
        .any(|c| c.as_str().to_uppercase() != code || another_code(c.as_str(), &input[c.end()..]))
    {
        return None;
    }
    // Номер части, главы, параграфа номером статьи не считается: «ч. 1 УК РФ»
    // и «глава 60 ГК РФ» — без статьи.
    let parts: Vec<_> = PART.find_iter(input).map(|m| m.range()).collect();
    let numbers: Vec<regex::Match> = NUMBER
        .find_iter(input)
        .filter(|m| {
            !parts.iter().any(|p| p.contains(&m.start()))
                && !AFTER_UNIT.is_match(&input[..m.start()])
                && !DATE.is_match(m.as_str())
        })
        .collect();
    // Номер после «ст.» надёжнее стоящего первым: «ГК РФ, 2024, ст. 333».
    let after_word: Vec<usize> = NUMBER_AFTER_WORD
        .captures_iter(input)
        .filter_map(|c| c.get(1).map(|m| m.start()))
        .collect();
    // Номер статьи другого закона, названного рядом, не берётся.
    let of_code = numbers_of_code(input, &numbers, &codes);
    let found = of_code
        .iter()
        .find(|m| after_word.contains(&m.start()))
        .or_else(|| of_code.first())?;
    let others_dropped = numbers.len() > 1;
    let number = found.as_str();
    let term = match code.as_str() {
        "КОАП" => format!("{number} КОАП"),
        "ГРК" => format!("{number} ГрК"),
        _ => format!("{number} {code} РФ"),
    };
    Some(ArticleTerm {
        term,
        part_dropped: !parts.is_empty(),
        others_dropped,
    })
}

/// Единственный вариант автодополнения с тем же номером и кодексом. Сайт ищет
/// ещё и по словам названия: на «14 ГК» приходят десять статей, «Статья 14.» —
/// одна из них.
pub fn exact_variant(input: &str, variants: &[String]) -> Option<String> {
    let t = article_term(input)?;
    let (number, code) = t.term.split_once(' ')?;
    let code = code.trim_end_matches(" РФ").to_uppercase();
    let title = format!("Статья {number}. ");
    let mut same = variants.iter().filter(|v| {
        v.starts_with(&title)
            && v.rfind('(')
                .is_some_and(|i| v[i + 1..].to_uppercase().starts_with(&code))
    });
    let one = same.next()?;
    same.next().is_none().then(|| one.clone())
}

/// Примечание, если в записи статьи были часть, пункт или вторая статья.
pub fn part_note(input: &str) -> Option<String> {
    let t = article_term(input)?;
    let what = match (t.part_dropped, t.others_dropped) {
        (false, false) => return None,
        (true, false) => {
            "sudact отбирает по статье целиком: часть и пункт не учтены, проверяйте их в тексте акта"
        }
        (false, true) => {
            "sudact отбирает по одной статье: остальные не учтены, задайте их отдельным вызовом"
        }
        (true, true) => {
            "sudact отбирает по одной статье целиком: часть, пункт и остальные статьи не учтены"
        }
    };
    Some(format!("article: искалось по «{}»; {what}.", t.term))
}

/// Совет, когда автодополнение не знает статью: федеральных законов, кроме
/// кодексов, в нём нет.
pub fn not_found_action(input: &str) -> &'static str {
    let lower = input.to_lowercase();
    let law = lower.contains("закон")
        || lower
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| w == "фз");
    if law && !CODE.is_match(input) {
        "Автодополнение sudact знает статьи кодексов, а не федеральных законов: ищите словами в query, например «субсидиарная ответственность контролирующих»."
    } else if CODE
        .find_iter(input)
        .any(|c| another_code(c.as_str(), &input[c.end()..]))
    {
        "Автодополнение sudact знает только действующие федеральные кодексы: статью регионального КоАП или кодекса РСФСР ищите словами в query, например «неоплата парковки»."
    } else {
        "Уточните номер и кодекс, например «333 ГК»; в query статью не переносите."
    }
}

/// Сокращения кодексов, которыми пишут и организации: гаражный кооператив,
/// управляющая и транспортная компании, жилой комплекс, страховая компания.
const NAME_LIKE: &[&str] = &["гк", "ук", "тк", "жк", "ск", "вк", "лк", "нк", "бк", "зк"];

/// Ссылка похожа на название: «гараж 15 ГК Энергетик», «12 УК Уют». Без «ст.» и
/// «РФ» такое сокращение — кодекс, только если им запрос кончается («снижение
/// неустойки 333 ГК») либо дальше идёт обычное слово, а запрос начинается со
/// ссылки или номер трёхзначный («неустойка 333 ГК подряд»). После слов адреса
/// («гараж 115 ГК энергетик») нужны ещё и четыре цифры: столько у квартир и
/// гаражей почти не бывает.
fn looks_like_a_name(before: &str, number: &str, after: &str) -> bool {
    let digits = number.chars().take_while(char::is_ascii_digit).count();
    let last = !after.chars().any(char::is_alphanumeric);
    if AFTER_ADDRESS.is_match(before) && digits < 4 {
        return true;
    }
    // Знаки после кодекса — не название («333 ГК, подряд»), кавычка — название.
    let after = after
        .trim_start_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '«' | '"' | '„' | '“'));
    let first = !before.chars().any(char::is_alphanumeric);
    !last && !((first || digits >= 3) && after.starts_with(|c: char| c.is_lowercase()))
}

/// Текст запроса без вынесенной ссылки: без предлога перед ней («по ст. 333
/// ГК»), пустых скобок и оборванных знаков. Слов не осталось — пустая строка.
fn without_reference(before: &str, after: &str) -> String {
    static PREPOSITION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(^|\s)(?:по|в|на|о|об|из|с|со|и|согласно)\s*$").expect("regex")
    });
    static EMPTY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\(\s*\)|\[\s*\]|«\s*»|"\s*"|“\s*”"#).expect("regex"));
    static SPACE_BEFORE_SIGN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s+([,;.])").expect("regex"));
    let before = PREPOSITION.replace(before, "$1");
    let rest = format!("{before} {after}");
    let rest = EMPTY.replace_all(&rest, " ");
    let rest = rest.split_whitespace().collect::<Vec<_>>().join(" ");
    let rest = SPACE_BEFORE_SIGN.replace_all(&rest, "$1");
    let rest =
        rest.trim_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '.' | '—' | '-'));
    if rest.chars().any(char::is_alphanumeric) {
        rest.to_string()
    } else {
        String::new()
    }
}

/// Выносит из текста запроса единственную ссылку на статью с кодексом:
/// «снижение неустойки 333 ГК» → («снижение неустойки», «333 ГК»). Часть и
/// пункт уходят вместе со статьёй: о них скажет [`part_note`]. `None` — ссылок
/// несколько (фильтр сайта принимает одну статью), номер относится к главе или
/// части либо сокращение похоже на название организации.
pub fn split_article(query: &str) -> Option<(String, String)> {
    let mut found = REFERENCE.captures_iter(query);
    let c = found.next()?;
    if found.next().is_some() {
        return None;
    }
    let m = c.get(0)?;
    let (before, after) = (&query[..m.start()], &query[m.end()..]);
    if c.name("rf").is_none() && another_code(c.name("code")?.as_str(), after) {
        return None;
    }
    if let Some(number) = c.name("bare") {
        let named = c.name("rf").is_none()
            && c.name("code")
                .is_some_and(|k| NAME_LIKE.contains(&k.as_str().to_lowercase().as_str()));
        if AFTER_UNIT.is_match(&query[..number.start()])
            || (named && looks_like_a_name(before, number.as_str(), after))
        {
            return None;
        }
    }
    // «ст. 309, 310 ГК», «ст. 15 ГК РФ, 393»: рядом ещё одна статья.
    static ENDS_WITH_NUMBER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\d\s*(?:,|;|\bи)\s*$").expect("regex"));
    static STARTS_WITH_NUMBER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^\s*(?:,|;|и\b)\s*\d").expect("regex"));
    if ENDS_WITH_NUMBER.is_match(before)
        || STARTS_WITH_NUMBER.is_match(after)
        || [before, after]
            .iter()
            .any(|s| NUMBER_AFTER_WORD.is_match(s))
    {
        return None;
    }
    Some((
        without_reference(before, after),
        m.as_str().trim().to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usual_spelling_becomes_a_site_term() {
        for (input, term, part) in [
            ("12.8 КоАП РФ", "12.8 КОАП", false),
            ("12.8 КОАП", "12.8 КОАП", false),
            ("ч. 1 ст. 12.8 КоАП РФ", "12.8 КОАП", true),
            ("ч.1 ст.12.8 КоАП РФ", "12.8 КОАП", true),
            ("ст. 159 УК РФ", "159 УК РФ", false),
            ("ч. 1 ст. 159 УК РФ", "159 УК РФ", true),
            ("подп. 1 п. 1 ст. 81 ТК РФ", "81 ТК РФ", true),
            ("пункт 2 статьи 1064 ГК РФ", "1064 ГК РФ", true),
            ("333 ГК", "333 ГК РФ", false),
            ("ГК РФ ст. 333", "333 ГК РФ", false),
            ("статья 333 гк рф", "333 ГК РФ", false),
            ("п. 1 333 ГК", "333 ГК РФ", true),
            ("ст. 159 ч. 4 УК РФ", "159 УК РФ", true),
            ("159 ч. 4 УК РФ", "159 УК РФ", true),
            ("п. «г» ч. 4 ст. 228.1 УК РФ", "228.1 УК РФ", true),
            ("п. 1, 2 ст. 15 ГК РФ", "15 ГК РФ", true),
            ("ст. 1102 главы 60 ГК РФ", "1102 ГК РФ", false),
        ] {
            assert_eq!(
                article_term(input),
                Some(ArticleTerm {
                    term: term.into(),
                    part_dropped: part,
                    others_dropped: false,
                }),
                "{input}"
            );
        }
        for input in [
            "ст. 61.11 Закона о банкротстве",
            "неустойка",
            "ст. 333",
            "ГК РФ",
            // Номер статьи не назван: «1» — часть.
            "ч. 1 УК РФ",
            "ст. 15 ГК РФ и ст. 393 АПК РФ",
            // Глава и параграф — не статья с тем же номером.
            "глава 60 ГК РФ",
            "гл. 60 ГК РФ",
            "параграф 4 главы 30 ГК РФ",
            "§ 4 гл. 30 ГК",
        ] {
            assert_eq!(article_term(input), None, "{input}");
        }
        for input in [
            "ст. 309, 310 ГК РФ",
            "ст.ст. 309 и 310 ГК РФ",
            "ст. 15 ГК РФ и ст. 393 ГК РФ",
            "333 ГК РФ; 15 ГК",
        ] {
            assert!(article_term(input).unwrap().others_dropped, "{input}");
        }
        // Из двух статей берётся первая, и об этом сказано.
        for (input, term) in [
            ("159 ч. 4 УК РФ и 160 УК РФ", "159 УК РФ"),
            ("12.8 ч. 1 КоАП РФ, 12.26 КоАП РФ", "12.8 КОАП"),
            ("309, 310 ГК РФ", "309 ГК РФ"),
            ("309 и 310 ГК РФ", "309 ГК РФ"),
            ("158 ч. 3, 159 ч. 4 УК РФ", "158 УК РФ"),
            ("159 УК РФ, 160", "159 УК РФ"),
        ] {
            let t = article_term(input).unwrap();
            assert_eq!(t.term, term, "{input}");
            assert!(t.others_dropped, "{input}");
        }
    }

    #[test]
    fn exact_number_wins_over_words_in_titles() {
        let v: Vec<String> = [
            "Статья 14. Самозащита гражданских прав(ГК РФ)",
            "Статья 454. Договор купли-продажи(ГК РФ)",
            "Статья 14. Другая(НК РФ)",
            "Статья 14.1. Близкая(ГК РФ)",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(exact_variant("ст. 14 ГК", &v), Some(v[0].clone()));
        assert_eq!(exact_variant("14 НК РФ", &v), Some(v[2].clone()));
        assert_eq!(exact_variant("15 ГК", &v), None);
        assert_eq!(exact_variant("статья 14", &v), None);
    }

    #[test]
    fn advice_for_federal_laws_is_different() {
        assert!(not_found_action("ст. 61.11 Закона о банкротстве").contains("query, например"));
        assert!(not_found_action("ст. 10 127-ФЗ").contains("федеральных законов"));
        assert!(not_found_action("999 ГК").contains("333 ГК"));
        assert!(
            part_note("ч. 1 ст. 159 УК РФ")
                .unwrap()
                .contains("159 УК РФ")
        );
        assert_eq!(part_note("159 УК РФ"), None);
        let several = part_note("ст. 309, 310 ГК РФ").unwrap();
        assert!(several.contains("309 ГК РФ") && several.contains("остальные"));
        for ready in ["333 ГК", "159 УК РФ", "12.8 КОАП"] {
            assert!(is_site_form(ready), "{ready}");
        }
        for other in ["12.8 КоАП РФ", "ст. 333 ГК", "ГК РФ 333"] {
            assert!(!is_site_form(other), "{other}");
        }
    }

    #[test]
    fn reference_is_taken_out_of_the_query() {
        for (query, rest, article) in [
            ("снижение неустойки 333 ГК", "снижение неустойки", "333 ГК"),
            ("неустойка 333 ГК подряд", "неустойка подряд", "333 ГК"),
            (
                "убытки 15 ГК Российской Федерации",
                "убытки",
                "15 ГК Российской Федерации",
            ),
            (
                "неустойка ст. 333 ГК РФ, поставка",
                "неустойка, поставка",
                "ст. 333 ГК РФ",
            ),
            (
                "мошенничество ст. 159 ч. 1 УК РФ",
                "мошенничество",
                "ст. 159 ч. 1 УК РФ",
            ),
            (
                "мошенничество часть 1 статьи 159 УК РФ",
                "мошенничество",
                "часть 1 статьи 159 УК РФ",
            ),
            (
                "сбыт п. «г» ч. 4 ст. 228.1 УК РФ",
                "сбыт",
                "п. «г» ч. 4 ст. 228.1 УК РФ",
            ),
            (
                "увольнение по ст. 81 п. 5 ТК РФ",
                "увольнение",
                "ст. 81 п. 5 ТК РФ",
            ),
            (
                "снижение неустойки (ст. 333 ГК РФ)",
                "снижение неустойки",
                "ст. 333 ГК РФ",
            ),
            (
                "кража п. г ч. 3 ст. 158 УК РФ",
                "кража",
                "п. г ч. 3 ст. 158 УК РФ",
            ),
            ("(ст. 333 ГК РФ)", "", "ст. 333 ГК РФ"),
            ("333 ГК неустойка", "неустойка", "333 ГК"),
            (
                "опьянение 12.8 КоАП водитель",
                "опьянение водитель",
                "12.8 КоАП",
            ),
            (
                "ч. 1 ст. 159 УК РФ мошенничество",
                "мошенничество",
                "ч. 1 ст. 159 УК РФ",
            ),
            ("ст. 333 ГК РФ", "", "ст. 333 ГК РФ"),
            // С «РФ» это кодекс, какие бы слова ни стояли перед номером.
            ("залив квартиры 1064 ГК РФ", "залив квартиры", "1064 ГК РФ"),
            (
                "самовольная постройка дома 222 ГК РФ",
                "самовольная постройка дома",
                "222 ГК РФ",
            ),
            ("границы участка 304 ГК РФ", "границы участка", "304 ГК РФ"),
            (
                "залив квартиры 1064 ГК ущерб",
                "залив квартиры ущерб",
                "1064 ГК",
            ),
            // Знак после кодекса — не название.
            (
                "снижение неустойки 333 ГК, подряд",
                "снижение неустойки, подряд",
                "333 ГК",
            ),
            (
                "снижение неустойки (333 ГК) подряд",
                "снижение неустойки подряд",
                "333 ГК",
            ),
            ("333 ГК, неустойка", "неустойка", "333 ГК"),
        ] {
            assert_eq!(
                split_article(query),
                Some((rest.to_string(), article.to_string())),
                "{query}"
            );
        }
        for query in [
            "снижение неустойки",
            "неустойка ст. 333",
            "убытки 15 ГК 393 ГК",
            "обязательства ст. 309, 310 ГК",
            "убытки ст. 15 ГК РФ, ст. 393",
            "убытки ст. 15 ГК РФ, 393",
            "договор 2024 года",
            // Часть, глава, параграф — не статья.
            "мошенничество ч. 1 УК РФ",
            "неосновательное обогащение глава 60 ГК РФ",
            "поставка параграф 3 главы 30 ГК РФ",
            // Кооператив, управляющая компания, жилой комплекс.
            "гараж 15 ГК Энергетик",
            "гараж 115 ГК энергетик",
            "взносы 115 ГК Энергетик",
            "взносы 15 ГК Энергетик",
            "протечка кровли дом 5 УК Жилсервис",
            "договор 12 УК «Уют»",
            "корпус 3 ЖК Солнечный",
            "корпус 3 ЖК",
            "квартира 120 УК уют",
            "взносы 115 ГК «энергетик»",
            "наём раздел 7 ЖК РФ",
        ] {
            assert_eq!(split_article(query), None, "{query}");
        }
    }

    /// Московский КоАП и кодексы РСФСР сайт не знает: статья с тем же номером
    /// из федерального кодекса — о другом.
    #[test]
    fn regional_and_soviet_codes_are_not_replaced() {
        for input in [
            "ст. 8.14 КоАП г. Москвы",
            "ст. 8.14 КоАП города Москвы",
            "8.14 КоАП Москвы",
            "ст. 3.18 КоАП Московской области",
            "ст. 2.2 КоАП Республики Татарстан",
            "ст. 37 КоАП Санкт-Петербурга",
            "ст. 54 ЖК РСФСР",
        ] {
            assert_eq!(article_term(input), None, "{input}");
            assert_eq!(split_article(&format!("неоплата {input}")), None, "{input}");
            assert!(not_found_action(input).contains("регионального"), "{input}");
        }
        // Место после федерального кодекса — просто слова запроса.
        for (query, rest, article) in [
            (
                "неустойка 333 ГК РФ Москва",
                "неустойка Москва",
                "333 ГК РФ",
            ),
            (
                "опьянение 12.8 КоАП РФ Москвы",
                "опьянение Москвы",
                "12.8 КоАП РФ",
            ),
            (
                "опьянение 12.8 КоАП гражданин",
                "опьянение гражданин",
                "12.8 КоАП",
            ),
        ] {
            assert_eq!(
                split_article(query),
                Some((rest.into(), article.into())),
                "{query}"
            );
        }
    }

    /// Номер статьи другого закона с кодексом не склеивается.
    #[test]
    fn article_of_another_law_is_skipped() {
        for (input, term) in [
            (
                "ст. 13 Закона о защите прав потребителей, ст. 333 ГК РФ",
                "333 ГК РФ",
            ),
            ("ст. 13 ЗоЗПП и ст. 333 ГК РФ", "333 ГК РФ"),
            ("ст. 13 ЗоЗПП, 333 ГК РФ", "333 ГК РФ"),
            ("ст. 14 Закона об ОСАГО, ст. 1081 ГК РФ", "1081 ГК РФ"),
            (
                "ст. 333 ГК РФ, ст. 13 Закона о защите прав потребителей",
                "333 ГК РФ",
            ),
            // Закон назван номером.
            ("ч. 2 ст. 6 214-ФЗ, ст. 333 ГК РФ", "333 ГК РФ"),
            ("ст. 9 152-ФЗ, ст. 13.11 КоАП РФ", "13.11 КОАП"),
            ("ст. 90 229-ФЗ, 446 ГПК РФ", "446 ГПК РФ"),
            ("ст. 6 ФЗ-214 и 333 ГК РФ", "333 ГК РФ"),
            ("ст. 6 ФЗ 214, 333 ГК РФ", "333 ГК РФ"),
            ("ст. 28 ФЗ 333 ГК РФ", "333 ГК РФ"),
            (
                "ст. 13 Закона РФ от 07.02.1992 N 2300-1, 333 ГК РФ",
                "333 ГК РФ",
            ),
            (
                "ст. 13 Закона о защите прав потребителей № 2300-1, 333 ГК РФ",
                "333 ГК РФ",
            ),
            // Несколько статей другого закона.
            ("ст. 18, 23 ЗоЗПП; ст. 333 ГК РФ", "333 ГК РФ"),
            (
                "ст. 13 и 15 Закона о защите прав потребителей, ст. 333 ГК РФ",
                "333 ГК РФ",
            ),
            ("п. 5 ст. 28, п. 6 ст. 13 ЗоЗПП, ст. 333 ГК РФ", "333 ГК РФ"),
            ("ст. 12, 16.1 Закона об ОСАГО, ст. 333 ГК РФ", "333 ГК РФ"),
            ("13, 15 ЗоЗПП, 333 ГК РФ", "333 ГК РФ"),
            // Закон назван раньше статьи.
            ("ГК РФ ст. 333, ЗоЗПП ст. 13", "333 ГК РФ"),
            ("ЗоЗПП ст. 13, ГК РФ ст. 333", "333 ГК РФ"),
            ("214-ФЗ ст. 6, 333 ГК РФ", "333 ГК РФ"),
            (
                "ГК РФ ст. 333 - Закон о защите прав потребителей ст. 13",
                "333 ГК РФ",
            ),
            ("ГК РФ ст. 333 - постановление Пленума 7", "333 ГК РФ"),
            ("ст. 13 ЗоЗПП, ГК РФ ст. 333", "333 ГК РФ"),
        ] {
            let t = article_term(input).unwrap();
            assert_eq!(t.term, term, "{input}");
            assert!(t.others_dropped, "{input}");
        }
        assert_eq!(
            article_term("ст. 13 Закона о введении в действие ГК РФ"),
            None
        );
    }

    /// Слова из названия статьи — не другой закон.
    #[test]
    fn title_words_are_not_another_law() {
        for (input, term) in [
            ("УК РФ ст. 228 незаконный оборот наркотиков", "228 УК РФ"),
            ("ТК РФ ст. 394 незаконное увольнение", "394 ТК РФ"),
            (
                "ст. 228 (незаконное хранение наркотиков) УК РФ",
                "228 УК РФ",
            ),
            (
                "ст. 264 нарушение правил дорожного движения УК РФ",
                "264 УК РФ",
            ),
            (
                "КоАП РФ ст. 12.15 нарушение правил расположения ТС",
                "12.15 КОАП",
            ),
            ("ГПК РФ ст. 121 судебный приказ", "121 ГПК РФ"),
            ("нарушение правил ст. 264 УК РФ", "264 УК РФ"),
            ("УК РФ нарушение правил ст. 264", "264 УК РФ"),
            ("ГК РФ, 2024, ст. 333", "333 ГК РФ"),
            (
                "НК РФ ст. 169 счет-фактура, постановление 1137",
                "169 НК РФ",
            ),
        ] {
            assert_eq!(
                article_term(input).map(|t| t.term).as_deref(),
                Some(term),
                "{input}"
            );
        }
        // Осталась только статья другого закона — не выдумывать номер из даты.
        let input = "ст. 14 Федерального закона от 30.12.2001 N 195-ФЗ, КоАП РФ";
        assert_eq!(article_term(input), None);
    }

    /// Город в запросе рядом с федеральным КоАП — не региональный кодекс.
    #[test]
    fn place_in_the_query_is_not_a_regional_code() {
        for (query, rest) in [
            ("лишение прав 12.8 КоАП г. Казань", "лишение прав г. Казань"),
            (
                "лишение прав ст. 12.8 КоАП Санкт-Петербург",
                "лишение прав Санкт-Петербург",
            ),
            (
                "навязывание страховки ст. 14.8 КоАП банк АО",
                "навязывание страховки банк АО",
            ),
        ] {
            assert_eq!(
                split_article(query).map(|(r, _)| r).as_deref(),
                Some(rest),
                "{query}"
            );
        }
    }
}
