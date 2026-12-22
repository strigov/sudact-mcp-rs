//! `sudact_search` (architecture.md, 8.3; casuslegal-synergy.md, 3.3, 3.4, 4.3).
//!
//! Разделы опрашиваются одновременно, страницы одного раздела — по порядку.
//! Раздел, не поддерживающий заданный фильтр, не опрашивается. Статья
//! приводится к виду сайта одним вызовом автодополнения. Курсор —
//! непрозрачная строка с отпечатком параметров и позициями разделов.
//!
//! Правило длины запроса исполняет сервер ([`refine_query`]): из запроса
//! длиннее четырёх значимых слов убираются слова названия статьи, заданной в
//! `article`; запрос, в котором после этого шесть слов и больше, не
//! выполняется. Вид производства (`proceeding`) отбирается по категории
//! карточки, серии однотипных актов сводятся в одну карточку. Выдача по
//! ослабленному запросу результатом не считается: из неё показываются первые
//! карточки с пометкой.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use futures::future::join_all;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::Inner;
use super::common::{
    Article, Clock, CollectSpec, Collected, GAP_PAGES, Listing, MAX_PAGE, PAGE_SIZE, Pos, brief,
    call_timeout, canonical_article, clean, collect_pages, date_suspect, gap_note, params,
    resolve_courts, resolve_sections, scope_sections, search_companion, shown, strict_sections,
    trim_card, with_cancel,
};
use crate::api::{
    EVIDENCE_RAW_SNIPPET, Proceeding, SOURCE, Scope, SearchInput, SearchOutput, SectionResult,
    SectionStatus, Series, SkippedSection, Twin,
};
use crate::domain::article::{part_note, split_article};
use crate::domain::ids::{LocatorError, parse_entity_url};
use crate::domain::resolve::{DateRange, parse_date_range};
use crate::domain::words::{significant_words, stem};
use crate::domain::{
    Card, EntityKind, EntityRef, ErrorCode, FilterKind, RawFilters, SearchPath, Section, ToolError,
    user_case_number,
};
use crate::parse::text::ellipsize;

/// Карточек на раздел по умолчанию.
pub(crate) const DEFAULT_LIMIT: u32 = 10;

/// Предел карточек на раздел.
pub(crate) const MAX_LIMIT: u32 = 50;

/// Версия курсора. Растёт и тогда, когда меняется смысл позиций: курсоры 0.4.0
/// теряли разделы с пустой страницей внутри выдачи и считали их исчерпанными.
const CURSOR_VERSION: u32 = 2;

/// Содержимое курсора: версия, отпечаток параметров, позиции разделов.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct CursorData {
    v: u32,
    fp: String,
    next: BTreeMap<Section, Pos>,
}

/// Отпечаток параметров без курсора: префикс SHA-256.
fn fingerprint(input: &SearchInput) -> String {
    let mut i = input.clone();
    i.cursor = None;
    let bytes = serde_json::to_vec(&i).unwrap_or_default();
    let h = Sha256::digest(&bytes);
    hex::encode(&h[..8])
}

fn encode_cursor(fp: &str, next: BTreeMap<Section, Pos>) -> Option<String> {
    let data = CursorData {
        v: CURSOR_VERSION,
        fp: fp.to_string(),
        next,
    };
    serde_json::to_vec(&data).ok().map(hex::encode)
}

fn decode_cursor(cursor: &str, fp: &str) -> Result<CursorData, ToolError> {
    let bad = || {
        ToolError::invalid("cursor повреждён или получен не от sudact_search.")
            .with_action("Повторите запрос без cursor.")
    };
    let bytes = hex::decode(cursor.trim()).map_err(|_| bad())?;
    let data: CursorData = serde_json::from_slice(&bytes).map_err(|_| bad())?;
    if data.v != CURSOR_VERSION {
        return Err(ToolError::invalid(
            "cursor получен от другой версии сервера: продолжить по нему нельзя.",
        )
        .with_action("Повторите запрос без cursor."));
    }
    if data.fp != fp {
        return Err(ToolError::invalid(
            "cursor получен для другого запроса: параметры поиска изменились.",
        )
        .with_action(
            "Передайте cursor с теми же параметрами, что и в вызове, который его вернул, или повторите поиск без cursor.",
        ));
    }
    Ok(data)
}

/// Карточек на раздел: по умолчанию 10, больше 50 — 50 с примечанием.
pub(crate) fn effective_limit(
    limit: Option<u32>,
    default: u32,
    name: &str,
    notes: &mut Vec<String>,
) -> Result<usize, ToolError> {
    let n = match limit {
        None => default,
        Some(0) => {
            return Err(ToolError::invalid(format!("{name}: от 1 до {MAX_LIMIT}.")));
        }
        Some(n) if n > MAX_LIMIT => {
            notes.push(format!(
                "{name} = {n} больше предела {MAX_LIMIT}: показано не больше {MAX_LIMIT} актов на раздел."
            ));
            MAX_LIMIT
        }
        Some(n) => n,
    };
    Ok(usize::try_from(n).unwrap_or(usize::MAX))
}

/// Похоже ли значение на ссылку, а не на фамилию.
fn looks_like_url(s: &str) -> bool {
    s.contains("://") || s.starts_with('/') || s.to_lowercase().contains("sudact.ru")
}

/// Ссылка на страницу судьи: только без других фильтров (на странице судьи их
/// не применить, а молча их отбросить — значит смешать отобранное с неотобранным).
fn judge_page_ref(
    judge: &str,
    raw: &RawFilters,
    scope: Option<Scope>,
) -> Result<EntityRef, ToolError> {
    // Текст ошибки — свой: подробности `LocatorError` говорят о ссылках на акт.
    let r = parse_entity_url(judge, EntityKind::Judge).map_err(|e| {
        let detail = match e {
            LocatorError::ForeignHost | LocatorError::UnknownSection(_) => format!(": {e}"),
            LocatorError::NotADocument | LocatorError::BadId => String::new(),
        };
        ToolError::invalid(format!(
            "judge: ссылка не ведёт на страницу судьи sudact (/раздел/judge/идентификатор/){detail}."
        ))
        .with_action("Передайте ссылку вида https://sudact.ru/regular/judge/…/ или фамилию судьи.")
    })?;
    let others: Vec<FilterKind> = raw
        .set()
        .into_iter()
        .filter(|f| *f != FilterKind::Judge)
        .collect();
    if !others.is_empty() {
        return Err(ToolError::invalid(format!(
            "judge: ссылка на страницу судьи работает без других параметров поиска, а заданы: {}.",
            params(&others)
        ))
        .with_action(
            "Уберите остальные параметры, чтобы получить практику судьи с его страницы, или передайте в judge фамилию судьи.",
        ));
    }
    if let Some(s) = scope.and_then(Scope::section)
        && s != r.section
    {
        return Err(ToolError::invalid(format!(
            "judge: страница судьи относится к разделу {}, а scope = {}.",
            r.section, s
        ))
        .with_action("Уберите scope или задайте раздел из ссылки."));
    }
    Ok(r)
}

/// Страниц на раздел за вызов: столько, чтобы набрать `want` карточек с позиции
/// `start`, и одна в запас на короткую страницу.
fn max_pages(want: usize, start: Pos) -> u32 {
    let page = usize::try_from(PAGE_SIZE).unwrap_or(10);
    let need = (usize::try_from(start.skip).unwrap_or(0) + want).div_ceil(page) + 1;
    u32::try_from(need).unwrap_or(MAX_PAGE).min(MAX_PAGE)
}

static ARTICLE_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:\bст\.?\s*\d|\bстать[а-яё]*\s+\d|\b\d+(?:\.\d+)*\s*(?:гк|ук|упк|гпк|апк|коап|нк|тк|жк|ск|кас|зк|бк)\b)",
    )
    .expect("regex")
});

/// Наибольшее число значимых слов запроса по правилу инструмента.
pub(crate) const QUERY_WORDS_RULE: usize = 4;

/// С этого числа значимых слов запрос не выполняется.
pub(crate) const QUERY_WORDS_REJECT: usize = 6;

/// Страниц сверх обычного при отборе по виду производства: подходящих
/// карточек в выдаче может быть мало.
const PROCEEDING_EXTRA_PAGES: u32 = 5;

/// Предел длины фрагмента в образце ослабленной выдачи.
const RELAXED_SNIPPET_CHARS: usize = 160;

/// Сколько правок предлагается при пустой выдаче.
const MAX_NEXT_STEPS: usize = 4;

/// Запрос после проверки правила длины.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Refined {
    /// Текст для сайта; `None` — в запросе не осталось слов.
    pub text: Option<String>,
    /// Слова, убранные как повтор названия статьи.
    pub dropped: Vec<String>,
    /// Значимых слов в `text`.
    pub words: usize,
}

/// Название статьи из канонического вида сайта: «Статья 7.9. Самовольное
/// занятие лесных участков(КОАП)» → «Самовольное занятие лесных участков».
fn article_title(canonical: &str) -> Option<&str> {
    let s = canonical.trim();
    let s = s.rfind('(').map_or(s, |i| &s[..i]);
    let rest = s
        .strip_prefix("Статья")
        .or_else(|| s.strip_prefix("статья"))?;
    let rest = rest.trim_start();
    let end = rest.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-')))?;
    let title = rest[end..].trim();
    (!title.is_empty()).then_some(title)
}

/// Кодекс статьи из канонического вида сайта, в верхнем регистре: «КОАП», «УК РФ».
fn article_code(canonical: &str) -> Option<String> {
    let s = canonical.trim().strip_suffix(')')?;
    let code = s[s.rfind('(')? + 1..].trim().to_uppercase();
    (!code.is_empty()).then_some(code)
}

/// Вид производства, которому отвечает кодекс статьи: КоАП и УК. По статьям
/// остальных кодексов дела идут в разных производствах.
fn article_proceeding(canonical: &str) -> Option<Proceeding> {
    let code = article_code(canonical)?;
    if code.contains("КОАП") {
        Some(Proceeding::Koap)
    } else if code == "УК" || code.starts_with("УК ") {
        Some(Proceeding::Criminal)
    } else {
        None
    }
}

/// Исполняет правило длины. Запрос в пределах правила не меняется. Из более
/// длинного убираются слова названия статьи `article` (она уже задана
/// фильтром): sudact ищет все слова сразу, и повтор названия только сужает
/// выдачу. Если после этого значимых слов [`QUERY_WORDS_REJECT`] и больше —
/// `invalid_argument` без обращения к сайту. `law` — поиск по
/// законодательству: там нет фильтров, совет — только о словах запроса.
pub(crate) fn refine_query(
    query: Option<&str>,
    article: Option<&str>,
    article_in_query_hint: bool,
    law: bool,
) -> Result<Refined, ToolError> {
    let Some(q) = query else {
        return Ok(Refined::default());
    };
    let before = significant_words(q).len();
    if before <= QUERY_WORDS_RULE {
        return Ok(Refined {
            text: Some(q.to_string()),
            dropped: Vec::new(),
            words: before,
        });
    }
    let title_stems: Vec<String> = article
        .and_then(article_title)
        .map(|t| significant_words(t).into_iter().map(stem).collect())
        .unwrap_or_default();
    let mut kept: Vec<&str> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    for w in q.split_whitespace() {
        if !title_stems.is_empty() && title_stems.contains(&stem(w)) {
            dropped.push(w.to_string());
        } else {
            kept.push(w);
        }
    }
    let text = kept.join(" ");
    let words = significant_words(&text).len();
    if words >= QUERY_WORDS_REJECT {
        let sig = significant_words(&text);
        let head = sig[..3].join(" ");
        let tail = sig[sig.len() - 3..].join(" ");
        let after = if dropped.is_empty() {
            String::new()
        } else {
            " (слова из названия статьи уже убраны)".to_string()
        };
        let article = if article_in_query_hint {
            " Статью перенесите из query в article."
        } else {
            ""
        };
        let action = if law {
            format!(
                "Оставьте в query 2–4 характерных слова названия акта или термина, например «{}» или «{}».",
                shown(&head),
                shown(&tail)
            )
        } else {
            format!(
                "Оставьте в query 2–4 характерных слова, например «{}» или «{}»; остальное задайте фильтрами (article, area, court, proceeding) или вторым вызовом.{article}",
                shown(&head),
                shown(&tail)
            )
        };
        return Err(ToolError::invalid(format!(
            "query: значимых слов — {words}{after}, а sudact ищет акты, в которых есть все слова запроса сразу: такой запрос даёт пустую или случайную выдачу. Поиск не выполнялся."
        ))
        .with_action(action));
    }
    Ok(Refined {
        text: (!text.is_empty()).then_some(text),
        dropped,
        words,
    })
}

/// Предупреждения о запросе: что убрано и чем он нарушает правило длины.
fn query_hints(refined: &Refined, article_ref_in_query: bool) -> Vec<String> {
    let mut hints = Vec::new();
    if !refined.dropped.is_empty() {
        let searched = match &refined.text {
            Some(t) => format!("искалось «{}»", shown(t)),
            None => "поиск выполнен только по article".to_string(),
        };
        hints.push(format!(
            "query сокращён: слова из названия статьи ({}) убраны — статья уже задана в article; {searched}.",
            refined.dropped.join(", ")
        ));
    }
    if refined.words > QUERY_WORDS_RULE {
        hints.push(format!(
            "В query {} значимых слов при правиле 2–4: sudact ищет акты со всеми словами сразу. Если выдача пуста или не по теме — оставьте 2–4 характерных слова.",
            refined.words
        ));
    }
    if article_ref_in_query {
        hints.push(
            "В query есть ссылка на статью закона: передайте её в параметр article (например, «333 ГК»), а в query оставьте 2–4 слова.".to_string(),
        );
    }
    hints
}

/// Предупреждение: статья КоАП или УК задана, а дела в выдаче большей частью
/// другого вида производства. `article` находит упоминание статьи в тексте.
fn proceeding_hint(article: Option<&str>, sections: &[SectionResult]) -> Option<String> {
    let p = article.and_then(article_proceeding)?;
    let cards: Vec<&Card> = sections.iter().flat_map(|s| s.results.iter()).collect();
    let fit = cards.iter().filter(|c| p.fits(c)).count();
    if cards.len() < 3 || fit * 2 >= cards.len() {
        return None;
    }
    Some(format!(
        "article отбирает акты, где статья упомянута, а не дела по этой статье: из {} показанных актов {} — {fit}. Чтобы оставить только их — proceeding: \"{}\".",
        cards.len(),
        p.title_ru(),
        p.as_str()
    ))
}

/// Что попробовать при пустой выдаче: тот же вызов с одной правкой, от самой
/// вероятной. Запросы к сайту для проверки правок не делаются.
fn next_steps(
    input: &SearchInput,
    moved: Option<&str>,
    refined: &Refined,
    sections: &[SectionResult],
    has_more: bool,
) -> Vec<String> {
    let set = |o: &Option<String>| clean(o).is_some();
    // Статью из query перенёс сервер: в исходном вызове article нет, и совет
    // без неё привёл бы к ошибке или к другому поиску.
    let with_article = moved.map_or_else(String::new, |a| format!(", article: «{}»", shown(a)));
    let mut steps: Vec<String> = Vec::new();
    if let Some(p) = input.proceeding {
        let scanned: u32 = sections.iter().filter_map(|s| s.scanned).sum();
        if has_more {
            steps.push(format!(
                "продолжить просмотр: cursor (просмотрено {scanned}, подходящих по proceeding = {} пока нет)",
                p.as_str()
            ));
        } else if scanned > 0 {
            steps.push(format!(
                "без proceeding: акты по запросу есть ({scanned}), но все другого вида производства"
            ));
        }
    }
    if input.proceeding.is_none() && has_more {
        steps.push("продолжить просмотр: cursor (сайт сообщает о найденном, но первые страницы отдал пустыми)".to_string());
    }
    if refined.words >= 3
        && let Some(t) = &refined.text
    {
        steps.push(format!(
            "query короче: два самых характерных слова из «{}»{with_article}",
            shown(t)
        ));
    }
    if set(&input.court) {
        steps.push("без court".to_string());
    }
    if set(&input.judge) {
        steps.push("без judge".to_string());
    }
    if set(&input.instance) {
        steps.push("без instance".to_string());
    }
    if set(&input.area) {
        steps.push("без area".to_string());
    }
    match (set(&input.date_from), set(&input.date_to)) {
        (true, true) => steps.push("без date_from и date_to".to_string()),
        (true, false) => steps.push("без date_from".to_string()),
        (false, true) => steps.push("без date_to".to_string()),
        (false, false) => {}
    }
    if (moved.is_some() || set(&input.article)) && refined.text.is_some() {
        steps.push(format!(
            "без query{with_article}: все акты с упоминанием статьи"
        ));
    }
    if let Some(s) = input.scope.and_then(Scope::section)
        && s != Section::Law
    {
        steps.push(format!("scope: \"all\" (сейчас только {})", s.as_str()));
    }
    steps.truncate(MAX_NEXT_STEPS);
    steps
}

/// Карточка образца ослабленной выдачи: фрагмент короче обычного.
fn preview_card(mut c: Card) -> Card {
    if c.snippet.chars().count() > RELAXED_SNIPPET_CHARS {
        c.snippet = ellipsize(&c.snippet, RELAXED_SNIPPET_CHARS - 1);
    }
    c
}

/// Выдача раздела для ответа; примечания — о подозрительных датах и
/// оборванном листании. `filtered` — задан отбор по виду производства.
pub(crate) fn section_result(
    c: Collected,
    dates: &DateRange,
    default_path: SearchPath,
    filtered: bool,
    notes: &mut Vec<String>,
) -> SectionResult {
    let s = c.section.as_str();
    let path = c.first.map(|m| m.path).unwrap_or(default_path);
    let (total_found, total_is_lower_bound) = match c.first.and_then(|m| m.total) {
        // число относится к ослабленному запросу; по точному — ноль
        _ if c.relaxed => (Some(0), false),
        Some(t) => (Some(t.count), t.lower_bound),
        None => (None, false),
    };
    let suspect = date_suspect(&c.cards, dates);
    if suspect {
        notes.push(format!(
            "раздел {s}: даты в заголовках большинства карточек лежат вне окна date_from–date_to (раньше больше чем на неделю или позже больше чем на полгода) — sudact мог проигнорировать фильтр дат; даты проверяйте по шапке акта."
        ));
    }
    if c.unlabelled > 0 {
        notes.push(format!(
            "раздел {s}: у актов без категории ({}) вид производства sudact не указал; они показаны вместе с гражданскими, вид дела проверяйте по тексту.",
            c.unlabelled
        ));
    }
    notes.extend(gap_note(&c, " Дальше — next_cursor."));
    if c.stopped && c.first.is_some() {
        notes.push(format!(
            "раздел {s}: до срока ответа успели просмотреть {} карточек. Продолжение — next_cursor.",
            c.scanned
        ));
    }
    let (status, error) = if !c.cards.is_empty() {
        if let Some(e) = &c.error {
            let resume = if c.next.is_some() {
                " Продолжение — next_cursor."
            } else {
                ""
            };
            notes.push(format!(
                "раздел {s}: показано {} карточек, следующая страница не получена ({}).{resume}",
                c.cards.len(),
                brief(e)
            ));
        }
        (SectionStatus::Ok, None)
    } else if let Some(e) = c.error {
        (SectionStatus::Error, Some(e))
    } else {
        (SectionStatus::Empty, None)
    };
    let mut series: Vec<Series> = Vec::new();
    for (lead, twin) in c.twins {
        let Some(lead) = c.cards.get(lead) else {
            continue;
        };
        let twin = Twin {
            doc_id: twin.doc_id,
            case_number: twin.case_number,
        };
        match series.iter_mut().find(|s| s.doc_id == lead.doc_id) {
            Some(s) => s.twins.push(twin),
            None => series.push(Series {
                doc_id: lead.doc_id.clone(),
                twins: vec![twin],
            }),
        }
    }
    SectionResult {
        section: c.section,
        status,
        total_found,
        total_is_lower_bound,
        path,
        date_filter_suspect: suspect,
        relaxed_fallback: c.relaxed,
        relaxed_preview: c.relaxed_cards.into_iter().map(preview_card).collect(),
        scanned: filtered.then_some(c.scanned),
        rejected: c.rejected,
        error,
        results: c.cards.into_iter().map(trim_card).collect(),
        series,
    }
}

fn output(
    article: Option<String>,
    sections: Vec<SectionResult>,
    skipped: Vec<SkippedSection>,
    notes: Vec<String>,
) -> SearchOutput {
    SearchOutput {
        source: SOURCE.to_string(),
        evidence: EVIDENCE_RAW_SNIPPET.to_string(),
        article,
        article_variants: Vec::new(),
        proceeding: None,
        sections,
        sections_skipped: skipped,
        notes,
        hints: Vec::new(),
        next_steps: Vec::new(),
        companion_hint: None,
        next_cursor: None,
        truncated: false,
    }
}

pub(super) async fn run(
    inner: &Arc<Inner>,
    input: SearchInput,
    room: Option<usize>,
    cancel: CancellationToken,
) -> Result<SearchOutput, ToolError> {
    let clock = Clock::start(inner.cfg.deadline);
    with_cancel(&cancel, search(inner.clone(), input, room, clock)).await
}

/// Символов на карточку выдачи с фрагментом (замер: 599 в среднем на 40
/// карточек) и без него (без текста запроса фрагментов нет; в замере до 255),
/// запас ответа на заголовки разделов и примечания.
const CARD_CHARS: usize = 620;
const BARE_CARD_CHARS: usize = 290;
const RESPONSE_RESERVE: usize = 2_000;

/// Сколько карточек на раздел помещается в ответ из `room` символов, если
/// опрашиваются `sections` разделов; не меньше обычных [`DEFAULT_LIMIT`].
fn cards_that_fit(room: usize, sections: usize, snippets: bool) -> usize {
    let usual = usize::try_from(DEFAULT_LIMIT).unwrap_or(10);
    let card = if snippets {
        CARD_CHARS
    } else {
        BARE_CARD_CHARS
    };
    (room.saturating_sub(RESPONSE_RESERVE) / card / sections.max(1)).max(usual)
}

async fn search(
    inner: Arc<Inner>,
    input: SearchInput,
    room: Option<usize>,
    clock: Clock,
) -> Result<SearchOutput, ToolError> {
    let mut notes: Vec<String> = Vec::new();
    let fp = fingerprint(&input);
    let cursor = clean(&input.cursor)
        .map(|c| decode_cursor(&c, &fp))
        .transpose()?;

    let mut query = clean(&input.query);
    let mut article_in = clean(&input.article);
    // Номер дела — в нормализованном виде (кириллическая «А», без пробелов).
    let case_number = clean(&input.case_number).map(|c| user_case_number(&c).unwrap_or(c));
    let judge = clean(&input.judge);
    let court = clean(&input.court);
    if [&query, &article_in, &case_number, &judge, &court]
        .iter()
        .all(|o| o.is_none())
    {
        return Err(ToolError::invalid(
            "Не задан предмет поиска: нужен хотя бы один из параметров query, article, case_number, judge, court.",
        )
        .with_action(
            "Добавьте query (2–4 слова) или article; даты, регион и инстанция только сужают поиск.",
        ));
    }
    // Законодательство: только текст запроса; подсказок про article нет — там
    // номер статьи в запросе уместен.
    let law = input.scope.and_then(Scope::section) == Some(Section::Law);
    // Статья с кодексом в тексте запроса даёт пустую выдачу: сайт ищет её как
    // слова. Она переносится в фильтр до сборки запросов разделов.
    let as_given = query.clone();
    let mut moved: Option<String> = None;
    if !law
        && article_in.is_none()
        && !judge.as_deref().is_some_and(looks_like_url)
        && let Some((rest, article)) = query.as_deref().and_then(split_article)
    {
        query = (!rest.is_empty()).then_some(rest);
        article_in = Some(article.clone());
        moved = Some(article);
    }
    let mut limit = effective_limit(input.limit, DEFAULT_LIMIT, "limit", &mut notes)?;
    let dates = parse_date_range(&input.date_from, &input.date_to)?;
    let raw = RawFilters {
        query: query.clone(),
        case_number,
        article: article_in.clone(),
        date_from: input.date_from.clone(),
        date_to: input.date_to.clone(),
        area: input.area.clone(),
        court,
        judge: judge.clone(),
        instance: input.instance.clone(),
    };

    let judge_ref = match &judge {
        Some(j) if looks_like_url(j) => Some(judge_page_ref(j, &raw, input.scope)?),
        _ => None,
    };

    // Ссылка на статью в тексте запроса при пустом article.
    let mut article_ref_in_query =
        !law && article_in.is_none() && query.as_deref().is_some_and(|q| ARTICLE_REF.is_match(q));
    let mut refined = Refined::default();

    let (jobs, skipped, article, default_path) = match judge_ref {
        Some(jr) => {
            notes.push(format!(
                "практика судьи взята со страницы судьи на sudact (раздел {}): акты судьи от новых к старым, без фильтров.",
                jr.section
            ));
            (
                vec![(jr.section, Listing::Judge(jr))],
                Vec::new(),
                None,
                SearchPath::JudgePage,
            )
        }
        None => {
            let candidates = scope_sections(input.scope, inner.cfg.profile);
            let mut plan = strict_sections(&candidates, &raw, input.proceeding.is_some())?;
            let mut queries = resolve_sections(&mut plan, &raw, &inner.dicts)?;
            // Без статьи правило длины проверяется до первого обращения к сайту,
            // в том числе до автодополнения суда.
            if article_in.is_none() {
                refined = refine_query(query.as_deref(), None, article_ref_in_query, law)?;
            }
            tokio::time::timeout_at(
                clock.hard,
                resolve_courts(inner.upstream.as_ref(), &mut queries, &mut plan, &mut notes),
            )
            .await
            .map_err(|_| call_timeout("Автодополнение суда", &clock))??;
            let article = match (&article_in, plan.sections.first()) {
                (Some(a), Some(first)) => {
                    let found = tokio::time::timeout_at(
                        clock.hard,
                        canonical_article(&inner.upstream, *first, a),
                    )
                    .await
                    .map_err(|_| call_timeout("Автодополнение статьи", &clock))?;
                    match found {
                        // Статью из текста запроса сайт не узнал или узнал
                        // неоднозначно: ищется запрос, каким его передали.
                        Err(ToolError {
                            code: ErrorCode::UnknownFilterValue,
                            ..
                        })
                        | Ok(Article::Ambiguous(_))
                            if moved.is_some() =>
                        {
                            moved = None;
                            query.clone_from(&as_given);
                            article_ref_in_query = true;
                            None
                        }
                        Err(e) => return Err(e),
                        Ok(Article::Canonical(c)) => {
                            notes.extend(part_note(a));
                            Some(c)
                        }
                        Ok(Article::Ambiguous(variants)) => {
                            notes.push(
                                "поиск не выполнялся: автодополнение sudact дало несколько вариантов статьи; передайте один из них в article без изменений.".to_string(),
                            );
                            let mut out = output(None, Vec::new(), plan.skipped, notes);
                            out.article_variants = variants;
                            return Ok(out);
                        }
                    }
                }
                _ => None,
            };
            if article_in.is_some() {
                refined = refine_query(
                    query.as_deref(),
                    article.as_deref(),
                    article_ref_in_query,
                    law,
                )?;
            }
            for (_, q) in &mut queries {
                q.article.clone_from(&article);
                q.text.clone_from(&refined.text);
            }
            let jobs = queries
                .into_iter()
                .map(|(s, q)| (s, Listing::Search(q)))
                .collect();
            (jobs, plan.skipped, article, SearchPath::Ajax)
        }
    };

    // Сколько разделов ещё не исчерпано: между ними делится место в ответе.
    let active = jobs
        .iter()
        .filter(|(s, _)| cursor.as_ref().is_none_or(|c| c.next.contains_key(s)))
        .count();
    let fit = room.map(|room| cards_that_fit(room, active, refined.text.is_some()));
    if let Some(fit) = fit.filter(|fit| limit > *fit) {
        notes.push(format!(
            "limit = {limit} при {active} разделах не помещается в один ответ: взято по {fit} актов на раздел; дальше — cursor с теми же параметрами или один раздел (scope)."
        ));
        limit = fit;
    }

    // Позиции разделов: с первой страницы или из курсора.
    let page_size = usize::try_from(PAGE_SIZE).unwrap_or(10);
    let mut specs = Vec::with_capacity(jobs.len());
    let mut exhausted: Vec<&str> = Vec::new();
    for (section, listing) in jobs {
        let start = match &cursor {
            None => Pos::FIRST,
            Some(c) => match c.next.get(&section) {
                Some(p) => *p,
                None => {
                    exhausted.push(section.as_str());
                    continue;
                }
            },
        };
        let extra = if input.proceeding.is_some() {
            PROCEEDING_EXTRA_PAGES
        } else {
            0
        };
        specs.push(CollectSpec {
            section,
            listing,
            start,
            want: limit,
            // Обзор — по странице от раздела. У мировых судей страницы неполные,
            // и ради пары карточек весь ответ ждал бы ещё полторы-три секунды.
            enough: if active > 1
                && limit <= page_size
                && start.skip == 0
                && input.proceeding.is_none()
            {
                1
            } else {
                limit
            },
            max_pages: max_pages(limit, start).saturating_add(extra).min(MAX_PAGE),
            // В обзоре нескольких разделов лишняя пауза задерживает все.
            gap_pages: if active > 1 { 1 } else { GAP_PAGES },
            gap_pool: None,
            proceeding: input.proceeding,
            collapse: true,
        });
    }
    if !exhausted.is_empty() {
        notes.push(format!(
            "продолжение по cursor: выдача разделов {} исчерпана раньше, они не опрашивались.",
            exhausted.join(", ")
        ));
    }

    // С отбором по виду производства страниц больше: листание само
    // останавливается перед сроком и отдаёт набранное.
    let filtered = input.proceeding.is_some();
    let collected: Vec<Collected> = join_all(
        specs
            .into_iter()
            .map(|spec| collect_pages(inner.upstream.clone(), spec, clock, filtered)),
    )
    .await;

    let mut next: BTreeMap<Section, Pos> = BTreeMap::new();
    let mut sections = Vec::with_capacity(collected.len());
    for c in collected {
        if let Some(p) = c.next {
            next.insert(c.section, p);
        }
        sections.push(section_result(
            c,
            &dates,
            default_path,
            filtered,
            &mut notes,
        ));
    }

    if !sections.is_empty() && sections.iter().all(|s| s.status == SectionStatus::Error) {
        let first = sections.into_iter().find_map(|s| s.error);
        return Err(first.unwrap_or_else(|| ToolError::internal("Ошибка раздела без описания.")));
    }

    let mut out = output(article, sections, skipped, notes);
    out.proceeding = input.proceeding;
    let all_empty = !out.sections.is_empty()
        && out
            .sections
            .iter()
            .all(|s| s.status == SectionStatus::Empty);
    // Ссылка на статью в запросе — причина пустой выдачи; при найденном она не мешает.
    out.hints = query_hints(&refined, article_ref_in_query && all_empty);
    if let Some(a) = &moved {
        let searched = match &refined.text {
            Some(t) => format!("искалось «{}»", shown(t)),
            None => "поиск выполнен только по article".to_string(),
        };
        out.hints.insert(
            0,
            format!(
                "Статья «{}» перенесена из query в article; {searched}.",
                shown(a)
            ),
        );
    }
    if input.proceeding.is_none() {
        out.hints
            .extend(proceeding_hint(out.article.as_deref(), &out.sections));
    }
    if all_empty {
        out.next_steps = next_steps(
            &input,
            moved.as_deref(),
            &refined,
            &out.sections,
            !next.is_empty(),
        );
    }
    let cards: Vec<&Card> = out.sections.iter().flat_map(|s| s.results.iter()).collect();
    out.companion_hint = search_companion(
        inner.cfg.profile,
        &cards,
        refined.text.as_deref().or(out.article.as_deref()),
    );
    if !next.is_empty() {
        out.next_cursor = encode_cursor(&fp, next);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_roundtrip_and_mismatch() {
        let input = SearchInput {
            query: Some("неустойка".into()),
            ..Default::default()
        };
        let fp = fingerprint(&input);
        let mut next = BTreeMap::new();
        next.insert(Section::Regular, Pos { page: 3, skip: 5 });
        let c = encode_cursor(&fp, next.clone()).unwrap();
        assert!(c.chars().all(|ch| ch.is_ascii_hexdigit()));
        let d = decode_cursor(&c, &fp).unwrap();
        assert_eq!(d.next, next);
        let other = SearchInput {
            query: Some("штраф".into()),
            ..Default::default()
        };
        assert!(decode_cursor(&c, &fingerprint(&other)).is_err());
        assert!(decode_cursor("zz", &fp).is_err());
        // курсор не входит в отпечаток
        let with_cursor = SearchInput {
            cursor: Some(c.clone()),
            ..input.clone()
        };
        assert_eq!(fingerprint(&with_cursor), fp);
    }

    const ART_7_9: &str = "Статья 7.9. Самовольное занятие лесных участков(КОАП)";

    #[test]
    fn article_title_and_code() {
        assert_eq!(
            article_title(ART_7_9),
            Some("Самовольное занятие лесных участков")
        );
        assert_eq!(
            article_title("Статья 333. Уменьшение неустойки(ГК РФ)"),
            Some("Уменьшение неустойки")
        );
        assert_eq!(article_title("333 ГК"), None);
        assert_eq!(article_code(ART_7_9).as_deref(), Some("КОАП"));
        assert_eq!(article_proceeding(ART_7_9), Some(Proceeding::Koap));
        assert_eq!(
            article_proceeding("Статья 159. Мошенничество(УК РФ)"),
            Some(Proceeding::Criminal)
        );
        assert_eq!(
            article_proceeding("Статья 125. Оставление в опасности (УПК РФ)"),
            None
        );
        assert_eq!(
            article_proceeding("Статья 333. Уменьшение неустойки(ГК РФ)"),
            None
        );
    }

    #[test]
    fn query_within_the_rule_is_untouched() {
        // слова названия статьи остаются: запрос правило не нарушает
        let r = refine_query(
            Some("самовольное занятие давность"),
            Some(ART_7_9),
            false,
            false,
        )
        .unwrap();
        assert_eq!(r.text.as_deref(), Some("самовольное занятие давность"));
        assert!(r.dropped.is_empty());
        assert_eq!(r.words, 3);
        assert_eq!(
            refine_query(None, Some(ART_7_9), false, false)
                .unwrap()
                .text,
            None
        );
    }

    #[test]
    fn article_title_words_are_dropped_from_a_long_query() {
        // Оба запроса из разбора сессии 07.12.2026.
        let r = refine_query(
            Some("самовольное занятие лесного участка срок давности"),
            Some(ART_7_9),
            false,
            false,
        )
        .unwrap();
        assert_eq!(r.text.as_deref(), Some("срок давности"));
        assert_eq!(
            r.dropped,
            vec!["самовольное", "занятие", "лесного", "участка"]
        );
        assert_eq!(r.words, 2);

        let r = refine_query(
            Some("лесного участка контрольного надзорного мероприятия взаимодействием"),
            Some(ART_7_9),
            false,
            false,
        )
        .unwrap();
        assert_eq!(
            r.text.as_deref(),
            Some("контрольного надзорного мероприятия взаимодействием")
        );
        assert_eq!(r.words, 4);

        // весь запрос — название статьи: остаётся поиск по статье
        let r = refine_query(
            Some("самовольное занятие лесных участков занятие"),
            Some(ART_7_9),
            false,
            false,
        )
        .unwrap();
        assert_eq!(r.text, None);
        assert_eq!(r.words, 0);
    }

    #[test]
    fn long_query_is_rejected_with_shorter_examples() {
        let e = refine_query(
            Some("взыскание неустойки по договору поставки за просрочку оплаты товара"),
            None,
            false,
            false,
        )
        .unwrap_err();
        assert_eq!(e.code, crate::domain::ErrorCode::InvalidArgument);
        assert!(e.message.contains("значимых слов — 7"), "{}", e.message);
        let action = e.action.unwrap();
        assert!(
            action.contains("«взыскание неустойки договору»"),
            "{action}"
        );
        assert!(action.contains("«просрочку оплаты товара»"), "{action}");
        assert!(!action.contains("перенесите"));

        // предлоги в длину не входят: пять значимых слов выполняются
        let r = refine_query(
            Some("взыскание неустойки по договору поставки за просрочку"),
            None,
            false,
            false,
        )
        .unwrap();
        assert_eq!(r.words, 5);
        assert!(r.dropped.is_empty());

        // слова статьи убраны, но запрос всё ещё длинный
        let e = refine_query(
            Some("самовольное занятие лесного участка срок давности привлечения ответственности постановление отмена"),
            Some(ART_7_9),
            false,
            false,
        )
        .unwrap_err();
        assert!(e.message.contains("значимых слов — 6"), "{}", e.message);
        assert!(e.message.contains("уже убраны"));

        let e = refine_query(
            Some("взыскание неустойки договор поставки просрочка ст. 333 ГК"),
            None,
            true,
            false,
        )
        .unwrap_err();
        assert!(e.action.unwrap().contains("перенесите из query в article"));
    }

    #[test]
    fn long_law_query_advice_has_no_filters() {
        let e = refine_query(
            Some("об основах охраны здоровья граждан российской федерации"),
            None,
            false,
            true,
        )
        .unwrap_err();
        let action = e.action.unwrap();
        assert!(action.contains("названия акта или термина"), "{action}");
        assert!(!action.contains("article") && !action.contains("proceeding"));
    }

    #[test]
    fn hints_name_what_was_changed() {
        let r = refine_query(
            Some("самовольное занятие лесного участка срок давности"),
            Some(ART_7_9),
            false,
            false,
        )
        .unwrap();
        let h = query_hints(&r, false);
        assert_eq!(h.len(), 1, "{h:?}");
        assert!(h[0].contains("искалось «срок давности»"));
        assert!(h[0].contains("самовольное, занятие, лесного, участка"));

        let r = refine_query(Some("один два три четыре пять"), None, false, false).unwrap();
        let h = query_hints(&r, false);
        assert_eq!(h.len(), 1);
        assert!(h[0].contains("5 значимых слов"));

        let r = refine_query(Some("неустойка ст. 333"), None, true, false).unwrap();
        assert_eq!(query_hints(&r, true).len(), 1);
        assert!(query_hints(&r, false).is_empty());
        assert!(ARTICLE_REF.is_match("неустойка 333 ГК"));
        assert!(ARTICLE_REF.is_match("статья 159 мошенничество"));
        assert!(!ARTICLE_REF.is_match("снижение неустойки"));
    }

    #[test]
    fn pages_per_call() {
        assert_eq!(max_pages(10, Pos::FIRST), 2);
        assert_eq!(max_pages(25, Pos::FIRST), 4);
        assert_eq!(max_pages(10, Pos { page: 3, skip: 5 }), 3);
        assert_eq!(max_pages(50, Pos::FIRST), 6);
    }
}
