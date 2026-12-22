//! `sudact_find_candidates` (architecture.md, 9.6): перенос `find_candidates.py`.
//!
//! До 8 формулировок по разделам области, слияние по `doc_id`, число
//! попаданий и список сработавших формулировок. Вызов укладывается в срок
//! диалога: бюджет — 20 страниц выдачи; если план больше, берётся по одной
//! странице на формулировку и раздел, а что не поместилось — перечисляется в
//! примечаниях. Новые запросы к сайту не начинаются после срока `stop`
//! (≈ 50 с из 60): ответ — с тем, что успели, и перечнем неопрошенного.

use std::collections::HashMap;
use std::sync::Arc;

use futures::StreamExt;
use futures::stream;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::Inner;
use super::common::{
    Article, Clock, CollectSpec, Listing, PAGE_SIZE, Pos, brief, call_timeout, canonical_article,
    clean, collect_pages, date_suspect, gap_note, resolve_courts, resolve_sections, scope_sections,
    strict_sections, trim_card, with_cancel,
};
use super::search::effective_limit;
use crate::api::{
    Candidate, EVIDENCE_RAW_SNIPPET, FindCandidatesInput, FindCandidatesOutput, QuerySectionStat,
    QueryStat, SOURCE, Scope, SectionStatus,
};
use crate::domain::article::part_note;
use crate::domain::resolve::{MAX_FILTER_CHARS, parse_date_range};
use crate::domain::{DocId, ErrorCode, RawFilters, Section, SiteQuery, ToolError};

/// Предел числа формулировок.
const MAX_QUERIES: usize = 8;

/// Бюджет вызова в страницах выдачи (одна страница — 1–3 HTTP-запроса).
pub(crate) const PAGE_BUDGET: usize = 20;

/// Карточек на формулировку и раздел по умолчанию (как в описании инструмента).
const DEFAULT_PER_QUERY: u32 = 20;

/// Одновременно листаемых пар «формулировка, раздел». Запросы к сайту всё
/// равно идут через общую очередь.
const CONCURRENCY: usize = 3;

pub(super) async fn run(
    inner: &Arc<Inner>,
    input: FindCandidatesInput,
    cancel: CancellationToken,
) -> Result<FindCandidatesOutput, ToolError> {
    let clock = Clock::start(inner.cfg.deadline);
    with_cancel(&cancel, find(inner.clone(), input, clock)).await
}

/// Пара «формулировка, раздел».
struct Unit {
    query: usize,
    section: Section,
    site: SiteQuery,
}

fn label(query: usize, section: Section) -> String {
    format!("[{query}] {section}")
}

async fn find(
    inner: Arc<Inner>,
    input: FindCandidatesInput,
    clock: Clock,
) -> Result<FindCandidatesOutput, ToolError> {
    let mut notes: Vec<String> = Vec::new();
    if input.scope.and_then(Scope::section) == Some(Section::Law) {
        return Err(ToolError::invalid(
            "scope: sudact_find_candidates ищет судебные акты; раздел законодательства (law) не поддерживается.",
        )
        .with_action("Акты законодательства ищите через sudact_search scope=law."));
    }
    if input.queries.is_empty() || input.queries.len() > MAX_QUERIES {
        return Err(ToolError::invalid(format!(
            "queries: от 1 до {MAX_QUERIES} формулировок, передано {}.",
            input.queries.len()
        ))
        .with_action("Оставьте до восьми формулировок по 2–4 слова."));
    }
    let mut queries: Vec<String> = Vec::with_capacity(input.queries.len());
    for (i, q) in input.queries.into_iter().enumerate() {
        let q = clean(&Some(q)).ok_or_else(|| {
            ToolError::invalid(format!("queries: формулировка [{i}] пустая."))
                .with_action("Уберите пустые формулировки.")
        })?;
        // В resolve_sections попадает только первая формулировка.
        if q.chars().count() > MAX_FILTER_CHARS {
            return Err(ToolError::invalid(format!(
                "queries: формулировка [{i}] длиннее {MAX_FILTER_CHARS} символов."
            ))
            .with_action("Сократите формулировку до 2–4 слов."));
        }
        queries.push(q);
    }
    let limit = effective_limit(
        input.per_query_limit,
        DEFAULT_PER_QUERY,
        "per_query_limit",
        &mut notes,
    )?;
    let dates = parse_date_range(&input.date_from, &input.date_to)?;
    let article_in = clean(&input.article);
    let raw = RawFilters {
        query: queries.first().cloned(),
        article: article_in.clone(),
        date_from: input.date_from.clone(),
        date_to: input.date_to.clone(),
        area: input.area.clone(),
        court: clean(&input.court),
        instance: input.instance.clone(),
        ..Default::default()
    };
    let mut plan = strict_sections(&scope_sections(input.scope, inner.cfg.profile), &raw, false)?;
    let mut base: Vec<(Section, SiteQuery)> = resolve_sections(&mut plan, &raw, &inner.dicts)?;
    tokio::time::timeout_at(
        clock.hard,
        resolve_courts(inner.upstream.as_ref(), &mut base, &mut plan, &mut notes),
    )
    .await
    .map_err(|_| call_timeout("Автодополнение суда", &clock))??;
    if let (Some(a), Some(first)) = (&article_in, plan.sections.first()) {
        let found =
            tokio::time::timeout_at(clock.hard, canonical_article(&inner.upstream, *first, a))
                .await
                .map_err(|_| call_timeout("Автодополнение статьи", &clock))??;
        let canonical = match found {
            Article::Canonical(c) => {
                notes.extend(part_note(a));
                c
            }
            Article::Ambiguous(variants) => {
                return Err(ToolError::new(
                    ErrorCode::UnknownFilterValue,
                    "article: автодополнение sudact дало несколько вариантов статьи; поиск не выполнялся.",
                )
                .with_action("Передайте в article один из вариантов без изменений.")
                .with_suggestions(variants));
            }
        };
        for (_, q) in &mut base {
            q.article = Some(canonical.clone());
        }
    }

    // План: формулировки × разделы × страницы в пределах бюджета.
    let mut units: Vec<Unit> = Vec::new();
    let mut first_query = HashMap::new();
    for (qi, q) in queries.iter().enumerate() {
        // Сохраняем исходные индексы в per_query и matched_queries. Повтор
        // не занимает место в плане и не увеличивает число совпадений.
        let first = *first_query.entry(q.to_lowercase()).or_insert(qi);
        if qi != first {
            notes.push(format!(
                "Формулировка [{qi}] повторяет [{first}]. Учтена только [{first}]."
            ));
            continue;
        }
        for (s, b) in &base {
            let mut site = b.clone();
            site.text = Some(q.clone());
            units.push(Unit {
                query: qi,
                section: *s,
                site,
            });
        }
    }
    let page_size = usize::try_from(PAGE_SIZE).unwrap_or(10);
    let mut pages_per = limit.div_ceil(page_size).max(1);
    if units.len() * pages_per > PAGE_BUDGET && pages_per > 1 {
        pages_per = 1;
        notes.push(format!(
            "бюджет вызова — {PAGE_BUDGET} страниц выдачи: по каждой формулировке и разделу взята одна страница (до {page_size} карточек)."
        ));
    }
    let fits = (PAGE_BUDGET / pages_per).max(1);
    let not_run: Vec<String> = units
        .iter()
        .skip(fits)
        .map(|u| label(u.query, u.section))
        .collect();
    units.truncate(fits);
    if !not_run.is_empty() {
        notes.push(format!(
            "бюджет вызова — {PAGE_BUDGET} страниц выдачи: не опрошены {}; задайте меньше формулировок или один раздел (scope).",
            not_run.join(", ")
        ));
    }
    let want = limit.min(pages_per * page_size);
    let max_pages = u32::try_from(pages_per).unwrap_or(1);
    // Пустые страницы внутри выдачи проходятся из остатка того же бюджета.
    let spare = PAGE_BUDGET.saturating_sub(units.len() * pages_per);
    let gap_pool = Arc::new(Semaphore::new(spare));

    // Медленная пара не должна задерживать запуск следующих. Перед слиянием
    // восстановим порядок плана, от него зависит порядок при равном hit_count.
    let mut results: Vec<_> = stream::iter(units.into_iter().enumerate().map(|(order, u)| {
        let up = inner.upstream.clone();
        let gap_pool = Some(gap_pool.clone());
        async move {
            let spec = CollectSpec {
                gap_pool,
                ..CollectSpec::plain(
                    u.section,
                    Listing::Search(u.site),
                    Pos::FIRST,
                    want,
                    max_pages,
                )
            };
            (order, u.query, collect_pages(up, spec, clock, true).await)
        }
    }))
    .buffer_unordered(CONCURRENCY)
    .collect()
    .await;
    results.sort_unstable_by_key(|(order, _, _)| *order);

    let mut per_query: Vec<QueryStat> = queries
        .iter()
        .enumerate()
        .map(|(i, q)| QueryStat {
            index: u32::try_from(i).unwrap_or(u32::MAX),
            query: q.clone(),
            sections: Vec::new(),
        })
        .collect();
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut index: HashMap<(Section, DocId), usize> = HashMap::new();
    let mut requests: u32 = 0;
    let mut ran = 0usize;
    let mut errors: Vec<ToolError> = Vec::new();
    let mut unsearched: Vec<String> = Vec::new();
    for (_, qi, c) in results {
        requests = requests.saturating_add(c.pages_requested);
        let lbl = label(qi, c.section);
        if c.stopped && c.pages_requested == 0 {
            unsearched.push(lbl);
            continue;
        }
        ran += 1;
        if c.stopped {
            notes.push(format!("{lbl}: не все страницы получены до срока ответа."));
        }
        if c.relaxed {
            notes.push(format!(
                "{lbl}: по точному запросу не найдено; выдача sudact по ослабленному запросу не учтена."
            ));
        }
        notes.extend(gap_note(&c, "").map(|n| format!("{lbl}: {n}")));
        if date_suspect(&c.cards, &dates) {
            notes.push(format!(
                "{lbl}: даты в заголовках карточек выходят за окно дат — sudact мог проигнорировать фильтр дат."
            ));
        }
        let status = if !c.cards.is_empty() {
            if let Some(e) = &c.error {
                notes.push(format!(
                    "{lbl}: следующая страница не получена ({}).",
                    brief(e)
                ));
            }
            SectionStatus::Ok
        } else if c.error.is_some() {
            SectionStatus::Error
        } else {
            SectionStatus::Empty
        };
        let (total_found, total_is_lower_bound) = match c.first.and_then(|m| m.total) {
            _ if c.relaxed => (Some(0), false),
            Some(t) => (Some(t.count), t.lower_bound),
            None => (None, false),
        };
        let error = if status == SectionStatus::Error {
            c.error.clone()
        } else {
            None
        };
        if let Some(e) = &error {
            errors.push(e.clone());
        }
        if let Some(q) = per_query.get_mut(qi) {
            q.sections.push(QuerySectionStat {
                section: c.section,
                status,
                total_found,
                total_is_lower_bound,
                error,
            });
        }
        let qi32 = u32::try_from(qi).unwrap_or(u32::MAX);
        for card in c.cards {
            let key = (card.section, card.doc_id.clone());
            match index.get(&key) {
                Some(&i) => {
                    if let Some(cand) = candidates.get_mut(i)
                        && !cand.matched_queries.contains(&qi32)
                    {
                        cand.matched_queries.push(qi32);
                        cand.hit_count =
                            u32::try_from(cand.matched_queries.len()).unwrap_or(u32::MAX);
                    }
                }
                None => {
                    index.insert(key, candidates.len());
                    candidates.push(Candidate {
                        card: trim_card(card),
                        hit_count: 1,
                        matched_queries: vec![qi32],
                    });
                }
            }
        }
    }
    if ran == 0 {
        return Err(call_timeout("Сбор кандидатов", &clock));
    }
    if errors.len() == ran
        && let Some(e) = errors.into_iter().next()
    {
        return Err(e);
    }
    if !unsearched.is_empty() {
        notes.push(format!(
            "не опрошены из-за срока ответа: {}; повторите их отдельным вызовом.",
            unsearched.join(", ")
        ));
    }
    // По убыванию числа попаданий; при равенстве — в порядке первой встречи.
    candidates.sort_by_key(|c| std::cmp::Reverse(c.hit_count));
    notes.push(
        "requests_used — число запрошенных страниц выдачи; каждая стоит 1–3 HTTP-запроса к sudact."
            .to_string(),
    );
    Ok(FindCandidatesOutput {
        source: SOURCE.to_string(),
        evidence: EVIDENCE_RAW_SNIPPET.to_string(),
        candidates,
        per_query,
        sections_skipped: plan.skipped,
        notes,
        requests_used: requests,
        truncated: false,
    })
}
