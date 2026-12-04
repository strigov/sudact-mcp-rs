//! `sudact_search` (architecture.md, 8.3; casuslegal-synergy.md, 3.3, 3.4, 4.3).
//!
//! Разделы опрашиваются одновременно, страницы одного раздела — по порядку.
//! Раздел, не поддерживающий заданный фильтр, не опрашивается. Статья
//! приводится к виду сайта одним вызовом автодополнения. Выдача по
//! ослабленному запросу не показывается. Курсор — непрозрачная строка с
//! отпечатком параметров и позициями разделов.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use futures::future::join_all;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::Inner;
use super::common::{
    Article, Clock, CollectSpec, Collected, Listing, MAX_PAGE, PAGE_SIZE, Pos, brief, call_timeout,
    canonical_article, clean, collect_pages, date_suspect, params, resolve_sections,
    scope_sections, search_companion, strict_sections, trim_card, with_cancel,
};
use crate::api::{
    EVIDENCE_RAW_SNIPPET, SOURCE, Scope, SearchInput, SearchOutput, SectionResult, SectionStatus,
    SkippedSection,
};
use crate::domain::ids::parse_entity_url;
use crate::domain::resolve::{DateRange, parse_date_range};
use crate::domain::{
    Card, EntityKind, EntityRef, FilterKind, RawFilters, SearchPath, Section, ToolError,
    normalize_case_number,
};

/// Карточек на раздел по умолчанию.
pub(crate) const DEFAULT_LIMIT: u32 = 10;

/// Предел карточек на раздел.
pub(crate) const MAX_LIMIT: u32 = 50;

/// Версия формата курсора.
const CURSOR_VERSION: u32 = 1;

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
        return Err(bad());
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
    let r = parse_entity_url(judge, EntityKind::Judge).map_err(|e| {
        ToolError::invalid(format!(
            "judge: ссылка не похожа на страницу судьи sudact (/раздел/judge/идентификатор/): {e}."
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

/// Подсказки при пустой выдаче всех разделов. Запрос сервер не переписывает.
pub(crate) fn empty_hints(query: Option<&str>, article_set: bool) -> Vec<String> {
    let mut hints = Vec::new();
    let Some(q) = query else {
        return hints;
    };
    if q.split_whitespace().count() > 5 {
        hints.push(
            "Запрос длиннее пяти слов: поиск sudact буквальный и ищет все слова сразу. Сократите query до 2–4 характерных слов.".to_string(),
        );
    }
    if !article_set && ARTICLE_REF.is_match(q) {
        hints.push(
            "В query есть ссылка на статью закона: передайте её в параметр article (например, «333 ГК»), а в query оставьте 2–4 слова.".to_string(),
        );
    }
    hints
}

/// Выдача раздела для ответа; примечания — о подозрительных датах, ослабленном
/// запросе и оборванном листании.
pub(crate) fn section_result(
    c: Collected,
    dates: &DateRange,
    default_path: SearchPath,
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
    if c.relaxed {
        notes.push(format!(
            "раздел {s}: sudact не нашёл документов по точному запросу и предложил документы по ослабленному запросу; они не показаны."
        ));
    }
    let (status, error) = if !c.cards.is_empty() {
        if let Some(e) = &c.error {
            notes.push(format!(
                "раздел {s}: показано {} карточек, следующая страница не получена ({}); продолжение — next_cursor.",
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
    SectionResult {
        section: c.section,
        status,
        total_found,
        total_is_lower_bound,
        path,
        date_filter_suspect: suspect,
        relaxed_fallback: c.relaxed,
        error,
        results: c.cards.into_iter().map(trim_card).collect(),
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
        sections,
        sections_skipped: skipped,
        notes,
        hints: Vec::new(),
        companion_hint: None,
        next_cursor: None,
        truncated: false,
    }
}

pub(super) async fn run(
    inner: &Arc<Inner>,
    input: SearchInput,
    cancel: CancellationToken,
) -> Result<SearchOutput, ToolError> {
    let clock = Clock::start(inner.cfg.deadline);
    with_cancel(&cancel, search(inner.clone(), input, clock)).await
}

async fn search(
    inner: Arc<Inner>,
    input: SearchInput,
    clock: Clock,
) -> Result<SearchOutput, ToolError> {
    let mut notes: Vec<String> = Vec::new();
    let fp = fingerprint(&input);
    let cursor = clean(&input.cursor)
        .map(|c| decode_cursor(&c, &fp))
        .transpose()?;

    let query = clean(&input.query);
    let article_in = clean(&input.article);
    // Номер дела — в нормализованном виде (кириллическая «А», без пробелов).
    let case_number = clean(&input.case_number).map(|c| normalize_case_number(&c).unwrap_or(c));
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
    let limit = effective_limit(input.limit, DEFAULT_LIMIT, "limit", &mut notes)?;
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
            let mut plan = strict_sections(&candidates, &raw)?;
            let mut queries = resolve_sections(&mut plan, &raw, &inner.dicts)?;
            let article = match (&article_in, plan.sections.first()) {
                (Some(a), Some(first)) => {
                    let found = tokio::time::timeout_at(
                        clock.hard,
                        canonical_article(&inner.upstream, *first, a),
                    )
                    .await
                    .map_err(|_| call_timeout("Автодополнение статьи", &clock))??;
                    match found {
                        Article::Canonical(c) => Some(c),
                        Article::Ambiguous(variants) => {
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
            for (_, q) in &mut queries {
                q.article.clone_from(&article);
            }
            let jobs = queries
                .into_iter()
                .map(|(s, q)| (s, Listing::Search(q)))
                .collect();
            (jobs, plan.skipped, article, SearchPath::Ajax)
        }
    };

    // Позиции разделов: с первой страницы или из курсора.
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
        specs.push(CollectSpec {
            section,
            listing,
            start,
            want: limit,
            max_pages: max_pages(limit, start),
        });
    }
    if !exhausted.is_empty() {
        notes.push(format!(
            "продолжение по cursor: выдача разделов {} исчерпана раньше, они не опрашивались.",
            exhausted.join(", ")
        ));
    }

    let collected: Vec<Collected> = join_all(
        specs
            .into_iter()
            .map(|spec| collect_pages(inner.upstream.clone(), spec, clock, false)),
    )
    .await;

    let mut next: BTreeMap<Section, Pos> = BTreeMap::new();
    let mut sections = Vec::with_capacity(collected.len());
    for c in collected {
        if let Some(p) = c.next {
            next.insert(c.section, p);
        }
        sections.push(section_result(c, &dates, default_path, &mut notes));
    }

    if !sections.is_empty() && sections.iter().all(|s| s.status == SectionStatus::Error) {
        let first = sections.into_iter().find_map(|s| s.error);
        return Err(first.unwrap_or_else(|| ToolError::internal("Ошибка раздела без описания.")));
    }

    let mut out = output(article, sections, skipped, notes);
    if !out.sections.is_empty()
        && out
            .sections
            .iter()
            .all(|s| s.status == SectionStatus::Empty)
    {
        out.hints = empty_hints(query.as_deref(), article_in.is_some());
    }
    let cards: Vec<&Card> = out.sections.iter().flat_map(|s| s.results.iter()).collect();
    out.companion_hint = search_companion(
        inner.cfg.profile,
        &cards,
        query.as_deref().or(out.article.as_deref()),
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

    #[test]
    fn hints_for_long_query_and_article_reference() {
        assert_eq!(
            empty_hints(Some("один два три четыре пять шесть"), false).len(),
            1
        );
        assert_eq!(empty_hints(Some("неустойка ст. 333"), false).len(), 1);
        assert_eq!(empty_hints(Some("неустойка 333 ГК"), false).len(), 1);
        assert_eq!(
            empty_hints(Some("статья 159 мошенничество"), false).len(),
            1
        );
        assert!(empty_hints(Some("неустойка 333 ГК"), true).is_empty());
        assert!(empty_hints(Some("снижение неустойки"), false).is_empty());
        assert!(empty_hints(None, false).is_empty());
    }

    #[test]
    fn pages_per_call() {
        assert_eq!(max_pages(10, Pos::FIRST), 2);
        assert_eq!(max_pages(25, Pos::FIRST), 4);
        assert_eq!(max_pages(10, Pos { page: 3, skip: 5 }), 3);
        assert_eq!(max_pages(50, Pos::FIRST), 6);
    }
}
