//! `sudact_find_case` (architecture.md, 6.3, 8.5; casuslegal-synergy.md, 4.1–4.3).
//!
//! Поиск сайта по номеру дела нестрогий: в выдаче бывают акты других дел.
//! Поэтому в акты дела идут только карточки, где нормализованный номер есть в
//! заголовке или фрагменте; остальные — в «похожие номера». У первых актов
//! читается текст: из него берутся другие акты дела (блок «документы по
//! делу») и шапка — номер дела в шапке проверяет привязку, даты и суд шапки
//! сверяются с переданными реквизитами. Дата заголовка сайта реквизитом не
//! считается. Ничего не найдено — строго «в sudact не найден», без суждений
//! о верности реквизитов.

use std::sync::Arc;

use chrono::NaiveDate;
use futures::future::join_all;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::Inner;
use super::common::{
    Clock, CollectSpec, Collected, Listing, Pos, brief, clean, collect_pages, norm_name,
    scope_sections, strict_sections, trim_card, with_cancel,
};
use crate::api::{CaseAct, CompanionHint, FindCaseInput, FindCaseOutput, MatchedBy, SOURCE};
use crate::assets::Profile;
use crate::domain::case_number::text_mentions_case;
use crate::domain::dates::{first_date, parse_user_date};
use crate::domain::{
    Card, Decision, DocRef, Priority, RawFilters, RelatedDoc, Section, SiteQuery, ToolError,
    case_numbers_match, normalize_case_number,
};
use crate::parse::parts::head;

/// Страниц выдачи на раздел.
const PAGES: u32 = 2;

/// Сколько актов читать ради блока «документы по делу» и проверки номера.
const READ_FOR_RELATED: usize = 3;

/// Сколько актов читать, если переданы суд или дата.
const READ_FOR_REQUISITES: usize = 5;

/// Предел списка похожих номеров.
const MAX_SIMILAR: usize = 20;

/// Формулировка пустого ответа (casuslegal-synergy.md, 4.2).
pub(crate) const NOT_FOUND_NOTE: &str = "в sudact не найден";

pub(super) async fn run(
    inner: &Arc<Inner>,
    input: FindCaseInput,
    cancel: CancellationToken,
) -> Result<FindCaseOutput, ToolError> {
    let clock = Clock::start(inner.cfg.deadline);
    with_cancel(&cancel, find(inner.clone(), input, clock)).await
}

/// Акт с признаками обработки.
struct Entry {
    act: CaseAct,
    read: bool,
    /// Шапка показала другой номер дела.
    other_case: bool,
}

/// Где номер совпал в карточке выдачи.
fn match_card(card: &Card, cn: &str) -> Option<MatchedBy> {
    if text_mentions_case(&card.sudact_title, cn) {
        Some(MatchedBy::Title)
    } else if text_mentions_case(&card.snippet, cn) {
        Some(MatchedBy::Snippet)
    } else if card
        .case_number
        .as_deref()
        .is_some_and(|n| case_numbers_match(n, cn))
    {
        // Номер карточки извлекается прежде всего из заголовка.
        Some(MatchedBy::Title)
    } else {
        None
    }
}

/// Карточка акта из блока «документы по делу»: известны только заголовок и ссылка.
fn related_card(r: &RelatedDoc) -> Card {
    Card {
        doc_id: r.doc_id.clone(),
        section: r.section,
        sudact_title: r.title.clone(),
        court: None,
        court_canonical: None,
        category: None,
        dispute: None,
        case_number: None,
        url: r.url.clone(),
        snippet: String::new(),
        // служебное поле: только для порядка актов
        title_date: first_date(&r.title),
    }
}

fn same_doc(a: &Card, section: Section, id: &crate::domain::DocId) -> bool {
    a.section == section && &a.doc_id == id
}

/// Учитывает прочитанный акт: шапку, номер дела в ней, другие акты дела.
fn apply(entries: &mut Vec<Entry>, i: usize, d: Decision, similar: &mut Vec<Card>, cn: &str) {
    let head_text = head(&d.text, &d.parts);
    let other_case = d
        .header
        .case_number
        .as_ref()
        .is_some_and(|q| !case_numbers_match(&q.value, cn))
        && !text_mentions_case(head_text, cn);
    let Some(e) = entries.get_mut(i) else {
        return;
    };
    let src_id = e.act.card.doc_id.clone();
    if matches!(e.act.matched_by, MatchedBy::Title | MatchedBy::Snippet) && other_case {
        e.other_case = true;
    }
    let card = &mut e.act.card;
    if card.court.is_none() {
        card.court = d.court.clone();
    }
    if card.court_canonical.is_none() {
        card.court_canonical = d.court_canonical.clone();
    }
    if card.category.is_none() {
        card.category = d.category.clone();
    }
    e.act.header = Some(d.header);
    if other_case {
        // Блок документов чужого дела к этому делу не относится.
        return;
    }
    for r in &d.related {
        if entries
            .iter()
            .any(|x| same_doc(&x.act.card, r.section, &r.doc_id))
        {
            continue;
        }
        similar.retain(|c| !same_doc(c, r.section, &r.doc_id));
        entries.push(Entry {
            act: CaseAct {
                card: related_card(r),
                matched_by: MatchedBy::Related,
                header: None,
                requisite_match: None,
                related_from: Some(src_id.clone()),
            },
            read: false,
            other_case: false,
        });
    }
}

/// Читает до `budget` ещё не прочитанных актов. Возвращает число попыток.
async fn read_round(
    inner: &Arc<Inner>,
    entries: &mut Vec<Entry>,
    similar: &mut Vec<Card>,
    budget: usize,
    cn: &str,
    clock: &Clock,
    notes: &mut Vec<String>,
) -> usize {
    let targets: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| !e.read)
        .map(|(i, _)| i)
        .take(budget)
        .collect();
    if targets.is_empty() {
        return 0;
    }
    if Instant::now() >= clock.stop {
        notes.push(
            "тексты актов не читались: не осталось времени до срока ответа; шапки и документы дела не проверены."
                .to_string(),
        );
        for &i in &targets {
            if let Some(e) = entries.get_mut(i) {
                e.read = true;
            }
        }
        return 0;
    }
    let hard = clock.hard;
    let reads = targets.iter().filter_map(|&i| entries.get(i)).map(|e| {
        let up = inner.upstream.clone();
        let doc = DocRef::new(e.act.card.section, e.act.card.doc_id.clone());
        async move { tokio::time::timeout_at(hard, up.decision(&doc, Priority::Interactive)).await }
    });
    let results = join_all(reads).await;
    let attempts = results.len();
    for (i, r) in targets.into_iter().zip(results) {
        let Some(e) = entries.get_mut(i) else {
            continue;
        };
        e.read = true;
        let id = e.act.card.doc_id.clone();
        match r {
            Err(_) => notes.push(format!(
                "акт {id}: текст не прочитан — не успели к сроку ответа; шапка не проверена."
            )),
            Ok(Err(err)) => notes.push(format!(
                "акт {id}: текст не прочитан ({}); шапка не проверена.",
                brief(&ToolError::from(err))
            )),
            Ok(Ok(d)) => apply(entries, i, d, similar, cn),
        }
    }
    attempts
}

/// Совпадение названия суда: каждое слово переданного названия — начало
/// какого-то слова названия суда акта (окончания не учитываются).
fn court_matches(act_court: &str, wanted: &str) -> bool {
    let stem = |w: &str| -> String {
        let n = w.chars().count();
        let keep = n.saturating_sub(2).max(4).min(n);
        w.chars().take(keep).collect()
    };
    let act = norm_name(act_court);
    let act_words: Vec<&str> = act.split_whitespace().collect();
    let wanted = norm_name(wanted);
    let words: Vec<String> = wanted
        .split_whitespace()
        .filter(|w| w.chars().count() >= 2)
        .map(stem)
        .collect();
    !words.is_empty()
        && words
            .iter()
            .all(|w| act_words.iter().any(|a| a.starts_with(w.as_str())))
}

/// Сверка с переданными судом и датой по шапке: `None` — сравнить не с чем.
fn requisite_match(act: &CaseAct, date: Option<NaiveDate>, court: Option<&str>) -> Option<bool> {
    let header = act.header.as_ref()?;
    let mut checks: Vec<Option<bool>> = Vec::new();
    if let Some(date) = date {
        let dates: Vec<NaiveDate> = [&header.date_resolutive, &header.date_full]
            .into_iter()
            .flatten()
            .map(|q| q.value)
            .collect();
        checks.push((!dates.is_empty()).then(|| dates.contains(&date)));
    }
    if let Some(court) = court {
        let names: Vec<&str> = [
            header.court.as_ref().map(|q| q.value.as_str()),
            act.card.court_canonical.as_deref(),
            act.card.court.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect();
        checks.push((!names.is_empty()).then(|| names.iter().any(|n| court_matches(n, court))));
    }
    if checks.contains(&Some(false)) {
        Some(false)
    } else if !checks.is_empty() && checks.iter().all(|c| *c == Some(true)) {
        Some(true)
    } else {
        None
    }
}

/// Дата для порядка актов: из шапки, иначе из заголовка сайта.
fn order_date(act: &CaseAct) -> Option<NaiveDate> {
    act.header
        .as_ref()
        .and_then(|h| {
            h.date_resolutive
                .as_ref()
                .or(h.date_full.as_ref())
                .map(|q| q.value)
        })
        .or(act.card.title_date)
}

fn is_arbitral_number(cn: &str) -> bool {
    let mut chars = cn.chars();
    chars.next() == Some('А') && chars.next().is_some_and(|c| c.is_ascii_digit())
}

fn companion(profile: Profile, cn: &str) -> Option<CompanionHint> {
    if profile != Profile::Casuslegal {
        return None;
    }
    Some(if is_arbitral_number(cn) {
        CompanionHint {
            why: "кассация по этому делу и позиция округа".into(),
            tool: "okrug_search_practice".into(),
            arguments: serde_json::json!({ "query": cn }),
        }
    } else {
        CompanionHint {
            why: "акты ВС по этому делу, если оно дошло до ВС".into(),
            tool: "casuslegal_search_practice".into(),
            arguments: serde_json::json!({ "query": cn }),
        }
    })
}

async fn find(
    inner: Arc<Inner>,
    input: FindCaseInput,
    clock: Clock,
) -> Result<FindCaseOutput, ToolError> {
    let cn = normalize_case_number(&input.case_number).ok_or_else(|| {
        ToolError::invalid("case_number: в номере дела нет цифр.")
            .with_action("Передайте номер вида «А60-5533/2025» или «2-12729/2025».")
    })?;
    let date = match clean(&input.date) {
        None => None,
        Some(s) => Some(parse_user_date(&s).ok_or_else(|| {
            ToolError::invalid("date: не дата. Формат: ГГГГ-ММ-ДД или ДД.ММ.ГГГГ.")
        })?),
    };
    let court = clean(&input.court);
    let requisites = date.is_some() || court.is_some();
    let raw = RawFilters {
        case_number: Some(cn.clone()),
        ..Default::default()
    };
    let plan = strict_sections(&scope_sections(input.scope, inner.cfg.profile), &raw)?;

    let query = SiteQuery {
        case_number: Some(cn.clone()),
        ..Default::default()
    };
    let collected: Vec<Collected> = join_all(plan.sections.iter().map(|s| {
        collect_pages(
            inner.upstream.clone(),
            CollectSpec {
                section: *s,
                listing: Listing::Search(query.clone()),
                start: Pos::FIRST,
                want: usize::try_from(PAGES * super::common::PAGE_SIZE).unwrap_or(20),
                max_pages: PAGES,
            },
            clock,
            false,
        )
    }))
    .await;

    let mut notes: Vec<String> = Vec::new();
    let mut errors: Vec<(Section, ToolError)> = Vec::new();
    let mut cards: Vec<Card> = Vec::new();
    for c in collected {
        if let Some(e) = c.error {
            errors.push((c.section, e));
        }
        for card in c.cards {
            if !cards
                .iter()
                .any(|x| same_doc(x, card.section, &card.doc_id))
            {
                cards.push(card);
            }
        }
    }

    let mut entries: Vec<Entry> = Vec::new();
    let mut similar: Vec<Card> = Vec::new();
    for card in cards {
        match match_card(&card, &cn) {
            Some(m) => entries.push(Entry {
                act: CaseAct {
                    card,
                    matched_by: m,
                    header: None,
                    requisite_match: None,
                    related_from: None,
                },
                read: false,
                other_case: false,
            }),
            None => similar.push(card),
        }
    }

    // Тексты первых актов: документы дела и номер в шапке; при сверке
    // реквизитов — шапки ещё нескольких актов.
    let mut reads = read_round(
        &inner,
        &mut entries,
        &mut similar,
        READ_FOR_RELATED,
        &cn,
        &clock,
        &mut notes,
    )
    .await;
    if requisites && reads < READ_FOR_REQUISITES {
        reads += read_round(
            &inner,
            &mut entries,
            &mut similar,
            READ_FOR_REQUISITES - reads,
            &cn,
            &clock,
            &mut notes,
        )
        .await;
    }
    tracing::debug!(reads, "find_case: прочитано актов");

    let mut acts: Vec<CaseAct> = Vec::new();
    for e in entries {
        if e.other_case {
            similar.push(e.act.card);
        } else {
            acts.push(e.act);
        }
    }
    if requisites {
        for a in &mut acts {
            a.requisite_match = requisite_match(a, date, court.as_deref());
        }
    }
    // По дате: из шапки, иначе из заголовка; без даты — в конце.
    acts.sort_by_key(|a| match order_date(a) {
        Some(d) => (0, d),
        None => (1, NaiveDate::MIN),
    });

    if acts.is_empty()
        && let Some((_, e)) = errors.first()
    {
        // Сбой раздела нельзя выдать за «не найден».
        return Err(e.clone());
    }
    for (s, e) in &errors {
        notes.push(format!(
            "раздел {s}: поиск не удался ({}); акты этого раздела могли не попасть в ответ.",
            brief(e)
        ));
    }
    let status = if acts.is_empty() {
        notes.insert(0, NOT_FOUND_NOTE.to_string());
        "not_found"
    } else {
        if acts.len() < 2 {
            notes.push(
                "покрытие sudact неполное: другие акты этого дела могут отсутствовать.".to_string(),
            );
        }
        "found"
    };
    similar.truncate(MAX_SIMILAR);
    Ok(FindCaseOutput {
        source: SOURCE.to_string(),
        companion_hint: companion(inner.cfg.profile, &cn),
        case_number: cn,
        status: status.to_string(),
        acts: acts
            .into_iter()
            .map(|mut a| {
                a.card = trim_card(a.card);
                a
            })
            .collect(),
        similar_numbers: similar.into_iter().map(trim_card).collect(),
        sections_skipped: plan.skipped,
        notes,
        truncated: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn court_name_matching_ignores_endings() {
        assert!(court_matches(
            "Московский районный суд (Город Санкт-Петербург)",
            "Московский районный суд Санкт-Петербурга"
        ));
        assert!(court_matches(
            "Семнадцатый арбитражный апелляционный суд (17 ААС)",
            "17 ААС"
        ));
        assert!(!court_matches(
            "Московский районный суд (Город Санкт-Петербург)",
            "Никулинский районный суд"
        ));
    }

    #[test]
    fn arbitral_numbers() {
        assert!(is_arbitral_number("А60-5533/2025"));
        assert!(!is_arbitral_number("2-12729/2025"));
        assert!(!is_arbitral_number("АП-1/2025"));
    }
}
