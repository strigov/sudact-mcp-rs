//! `sudact_find_case` (architecture.md, 6.3, 8.5; casuslegal-synergy.md, 4.1–4.3).
//!
//! Поиск сайта по номеру дела нестрогий: в выдаче бывают акты других дел.
//! Поэтому в акты дела идут только карточки, где нормализованный номер есть в
//! заголовке, фрагменте или шапке текста; остальные — в «похожие номера».
//! У карточек без номера дела (заголовок арбитражного акта без номера,
//! пустой фрагмент) читается шапка — в пределах бюджета; непроверенные
//! названы в примечании, и голое «не найден» за них не выдаётся. У первых
//! актов читается текст: из него берутся другие акты дела (блок «документы
//! по делу») и шапка — номер дела в шапке проверяет привязку, даты и суд
//! шапки сверяются с переданными реквизитами. Дата заголовка сайта
//! реквизитом не считается. Ничего не найдено — строго «в sudact не найден»,
//! без суждений о верности реквизитов.
//!
//! Арбитражный номер сравнивается без суффикса после года и с годом из
//! четырёх цифр: `А40-251346/19-45-1234` и `А40-251346/2019` — одно дело.
//! Номера общей юрисдикции так не сворачиваются: группа после косой черты у
//! них — не обязательно год (`05-0300/15/2026`).

use std::sync::{Arc, LazyLock};

use chrono::NaiveDate;
use futures::future::join_all;
use regex::Regex;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::Inner;
use super::common::{
    Clock, CollectSpec, Collected, Listing, Pos, brief, clean, collect_pages, norm_name,
    scope_sections, strict_sections, trim_card, with_cancel,
};
use crate::api::{CaseAct, CompanionHint, FindCaseInput, FindCaseOutput, MatchedBy, SOURCE};
use crate::assets::Profile;
use crate::domain::case_number::find_case_numbers;
use crate::domain::dates::{first_date, parse_user_date};
use crate::domain::{
    Card, Decision, DocRef, Priority, RawFilters, RelatedDoc, Section, SiteQuery, ToolError,
    UpstreamError, case_number_key, normalize_case_number,
};
use crate::parse::parts::head;

/// Страниц выдачи на раздел.
const PAGES: u32 = 2;

/// Сколько актов читать ради блока «документы по делу» и проверки номера.
const READ_FOR_RELATED: usize = 3;

/// Сколько актов читать, если переданы суд или дата.
const READ_FOR_REQUISITES: usize = 5;

/// Сколько шапок карточек без номера дела читать за вызов.
const READ_UNNUMBERED: usize = 3;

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

/// Карточки выдачи по ходу разбора.
#[derive(Default)]
struct Sorted {
    /// Акты дела (и акты из блока документов дела).
    entries: Vec<Entry>,
    /// Карточки с номером другого дела.
    similar: Vec<Card>,
    /// Карточки без номера дела: привязку решит шапка текста.
    pending: Vec<Card>,
    /// Карточки без номера дела, шапка которых не проверена.
    unchecked: Vec<Card>,
}

/// Арбитражный номер: код суда, номер, год из двух или четырёх цифр и
/// необязательный хвост после года (код судьи и регистрационный номер в
/// Москве `-45-1234`, `-71-123Б`; обособленные споры `/тр.1`).
static ARBITRAL_PARTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(А\d{1,2}-\d+)/(\d{2}|\d{4})(?:\D.*)?$").expect("regex"));

/// Ключ сравнения номеров дела: ключ домена (кириллица, без пробелов и
/// ведущих нулей); у арбитражного номера, кроме того, год из четырёх цифр и
/// без хвоста после года. Код суда, номер и год остаются, так что разные
/// дела не совпадают. Номера общей юрисдикции не сворачиваются.
fn case_key(n: &str) -> Option<String> {
    let norm = normalize_case_number(n)?;
    let canon = match ARBITRAL_PARTS.captures(&norm) {
        Some(c) => {
            let y = &c[2];
            let year: u32 = y.parse().ok()?;
            let year = match (y.len(), year) {
                (2, yy) if yy >= 90 => 1900 + yy,
                (2, yy) => 2000 + yy,
                (_, yyyy) => yyyy,
            };
            format!("{}/{year}", &c[1])
        }
        None => norm,
    };
    case_number_key(&canon)
}

/// Один ли это номер дела (см. [`case_key`]).
fn same_case(a: &str, b: &str) -> bool {
    matches!((case_key(a), case_key(b)), (Some(x), Some(y)) if x == y)
}

/// Есть ли в тексте номер того же дела.
fn mentions(text: &str, cn: &str) -> bool {
    let Some(key) = case_key(cn) else {
        return false;
    };
    find_case_numbers(text)
        .iter()
        .any(|n| case_key(n).as_deref() == Some(key.as_str()))
}

/// Привязка карточки по номеру, необходимость прочитать шапку или чужой акт.
enum CardMatch {
    Found(MatchedBy),
    NeedsHeader,
    Similar,
}

/// Разбираем заголовок и фрагмент не более одного раза. Упоминание другого
/// дела во фрагменте не может изменить ветвь суда или номер арбитражного дела
/// в заголовке. Номер производства в апелляции («17АП-11424/2025-ГК»)
/// сам по себе арбитражное дело не называет.
fn match_card(card: &Card, cn: &str) -> CardMatch {
    let arbitral = is_arbitral_number(cn);
    let fits = match card.section {
        Section::Arbitral => arbitral,
        Section::Regular | Section::Magistrate => !arbitral,
        Section::Vsrf | Section::Law => true,
    };
    let title = find_case_numbers(&card.sudact_title);
    // По номеру производства (например, 17АП-11424/2025-ГК) принимаем
    // прямое совпадение заголовка, даже если номер не начинается на «А».
    if (fits || card.section == Section::Arbitral) && title.iter().any(|n| same_case(n, cn)) {
        return CardMatch::Found(MatchedBy::Title);
    }
    if !fits {
        return CardMatch::Similar;
    }
    if arbitral && title.iter().any(|n| is_arbitral_number(n)) {
        return CardMatch::Similar;
    }
    let snippet = find_case_numbers(&card.snippet);
    if snippet.iter().any(|n| same_case(n, cn)) {
        return CardMatch::Found(MatchedBy::Snippet);
    }
    if card
        .case_number
        .as_deref()
        .is_some_and(|n| same_case(n, cn))
    {
        return CardMatch::Found(MatchedBy::Title);
    }
    let mut numbers = title.iter().chain(&snippet).chain(&card.case_number);
    if numbers.all(|n| card.section == Section::Arbitral && !is_arbitral_number(n)) {
        CardMatch::NeedsHeader
    } else {
        CardMatch::Similar
    }
}

/// Если шапка называет другое арбитражное дело, ссылка на искомое дело
/// в тексте шапки не меняет привязку. При номере производства в апелляции
/// ищем и сам номер дела. Без распознанного номера и упоминаний сверки нет.
fn header_matches(d: &Decision, cn: &str) -> Option<bool> {
    let number = d.header.case_number.as_ref().map(|q| q.value.as_str());
    if let Some(n) = number {
        if same_case(n, cn) {
            return Some(true);
        }
        if is_arbitral_number(cn) && is_arbitral_number(n) {
            return Some(false);
        }
    }
    if mentions(head(&d.text, &d.parts), cn) {
        Some(true)
    } else {
        number.map(|_| false)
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
        law_part: None,
        // служебное поле: только для порядка актов
        title_date: first_date(&r.title),
    }
}

fn same_doc(a: &Card, section: Section, id: &crate::domain::DocId) -> bool {
    a.section == section && &a.doc_id == id
}

/// Учитывает прочитанный акт: шапку, номер дела в ней, другие акты дела.
fn apply(s: &mut Sorted, i: usize, d: Decision, cn: &str) {
    let other_case = header_matches(&d, cn) == Some(false);
    let Sorted {
        entries,
        similar,
        pending,
        unchecked,
    } = s;
    let Some(e) = entries.get_mut(i) else {
        return;
    };
    let src_id = e.act.card.doc_id.clone();
    if other_case {
        // У связанного акта может быть свой номер производства, но не
        // другой номер арбитражного дела.
        e.other_case = matches!(e.act.matched_by, MatchedBy::Title | MatchedBy::Snippet)
            || (is_arbitral_number(cn)
                && d.header
                    .case_number
                    .as_ref()
                    .is_some_and(|q| is_arbitral_number(&q.value)));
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
        // Короткое название в блоке документов не должно отменять уже
        // известный по карточке номер другого арбитражного дела.
        let previous = similar
            .iter()
            .position(|c| same_doc(c, r.section, &r.doc_id));
        let other_title = |title: &str| {
            find_case_numbers(title)
                .iter()
                .any(|n| is_arbitral_number(n) && !same_case(n, cn))
        };
        if is_arbitral_number(cn)
            && (other_title(&r.title)
                || previous.is_some_and(|p| other_title(&similar[p].sudact_title)))
        {
            continue;
        }
        if let Some(p) = previous {
            similar.remove(p);
        }
        // Карточка выдачи без номера полнее карточки из блока документов.
        let unnumbered = [&mut *pending, &mut *unchecked].into_iter().find_map(|v| {
            v.iter()
                .position(|c| same_doc(c, r.section, &r.doc_id))
                .map(|p| v.remove(p))
        });
        entries.push(Entry {
            act: CaseAct {
                card: unnumbered.unwrap_or_else(|| related_card(r)),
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

/// Итог чтения акта: `Err` — не успели к сроку ответа.
type Read = Result<Result<Decision, UpstreamError>, tokio::time::error::Elapsed>;

/// Читает акты одновременно, не дольше срока ответа.
async fn read_docs(inner: &Arc<Inner>, docs: Vec<DocRef>, clock: &Clock) -> Vec<Read> {
    let hard = clock.hard;
    join_all(docs.into_iter().map(|doc| {
        let up = inner.upstream.clone();
        async move { tokio::time::timeout_at(hard, up.decision(&doc, Priority::Interactive)).await }
    }))
    .await
}

/// Примечание о непрочитанном акте; `None` — не успели к сроку ответа.
fn unread_note(id: &crate::domain::DocId, err: Option<UpstreamError>) -> String {
    match err {
        None => {
            format!("акт {id}: текст не прочитан — не успели к сроку ответа; шапка не проверена.")
        }
        Some(e) => format!(
            "акт {id}: текст не прочитан ({}); шапка не проверена.",
            brief(&ToolError::from(e))
        ),
    }
}

/// Сколько непроверенных актов называть в примечании поимённо.
const UNCHECKED_LISTED: usize = 10;

/// Примечание о карточках без номера дела, шапка которых не проверена.
fn unchecked_note(cards: &[Card]) -> String {
    let mut ids: Vec<String> = cards
        .iter()
        .take(UNCHECKED_LISTED)
        .map(|c| c.doc_id.to_string())
        .collect();
    if cards.len() > UNCHECKED_LISTED {
        ids.push(format!("и ещё {}", cards.len() - UNCHECKED_LISTED));
    }
    format!(
        "шапка не проверена у актов без номера дела в карточке: {}; акты этого дела могут быть среди них (они в списке похожих номеров, проверьте их шапки через sudact_get_decision).",
        ids.join(", ")
    )
}

/// Читает до `budget` ещё не прочитанных актов. Возвращает число попыток.
async fn read_round(
    inner: &Arc<Inner>,
    s: &mut Sorted,
    budget: usize,
    cn: &str,
    clock: &Clock,
    notes: &mut Vec<String>,
) -> usize {
    let targets: Vec<usize> = s
        .entries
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
            if let Some(e) = s.entries.get_mut(i) {
                e.read = true;
            }
        }
        return 0;
    }
    let docs = targets
        .iter()
        .filter_map(|&i| s.entries.get(i))
        .map(|e| DocRef::new(e.act.card.section, e.act.card.doc_id.clone()))
        .collect();
    let results = read_docs(inner, docs, clock).await;
    let attempts = results.len();
    for (i, r) in targets.into_iter().zip(results) {
        let Some(e) = s.entries.get_mut(i) else {
            continue;
        };
        e.read = true;
        let id = e.act.card.doc_id.clone();
        match r {
            Err(_) => notes.push(unread_note(&id, None)),
            Ok(Err(err)) => notes.push(unread_note(&id, Some(err))),
            Ok(Ok(d)) => apply(s, i, d, cn),
        }
    }
    attempts
}

/// Читает шапки карточек без номера дела, не больше `budget`. Совпавший в
/// шапке номер делает акт актом дела (`matched_by = header`), другой — похожим
/// номером. Не прочитанные (бюджет, срок, сбой) — в `unchecked`.
async fn read_unnumbered(
    inner: &Arc<Inner>,
    s: &mut Sorted,
    budget: usize,
    cn: &str,
    clock: &Clock,
    notes: &mut Vec<String>,
) {
    if s.pending.is_empty() {
        return;
    }
    if Instant::now() >= clock.stop {
        notes.push(
            "шапки актов без номера дела в карточке не читались: не осталось времени до срока ответа."
                .to_string(),
        );
        s.unchecked.append(&mut s.pending);
        return;
    }
    let take = budget.min(s.pending.len());
    let targets: Vec<Card> = s.pending.drain(..take).collect();
    let docs = targets
        .iter()
        .map(|c| DocRef::new(c.section, c.doc_id.clone()))
        .collect();
    let results = read_docs(inner, docs, clock).await;
    for (card, r) in targets.into_iter().zip(results) {
        let d = match r {
            Err(_) => {
                notes.push(unread_note(&card.doc_id, None));
                s.unchecked.push(card);
                continue;
            }
            Ok(Err(err)) => {
                notes.push(unread_note(&card.doc_id, Some(err)));
                s.unchecked.push(card);
                continue;
            }
            Ok(Ok(d)) => d,
        };
        // Акт мог попасть в акты дела из блока документов другого акта.
        if let Some(i) = s
            .entries
            .iter()
            .position(|e| same_doc(&e.act.card, card.section, &card.doc_id))
        {
            if let Some(e) = s.entries.get_mut(i) {
                e.act.card = card;
                e.read = true;
            }
            apply(s, i, d, cn);
        } else if header_matches(&d, cn) == Some(true) {
            s.entries.push(Entry {
                act: CaseAct {
                    card,
                    matched_by: MatchedBy::Header,
                    header: None,
                    requisite_match: None,
                    related_from: None,
                },
                read: true,
                other_case: false,
            });
            let i = s.entries.len() - 1;
            apply(s, i, d, cn);
        } else {
            s.similar.push(card);
        }
    }
    // Остаток сверх бюджета не проверен.
    s.unchecked.append(&mut s.pending);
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
    let mut checked = false;
    for word in wanted.split_whitespace() {
        // «9 ААС» и «19 ААС», участки № 2 и № 20 — разные суды.
        if word.bytes().all(|c| c.is_ascii_digit()) {
            if !act_words.contains(&word) {
                return false;
            }
        } else if word.chars().count() >= 2 {
            let stem = stem(word);
            if !act_words.iter().any(|a| a.starts_with(&stem)) {
                return false;
            }
        } else {
            continue;
        }
        checked = true;
    }
    checked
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
    let plan = strict_sections(&scope_sections(input.scope, inner.cfg.profile), &raw, false)?;

    let query = SiteQuery {
        case_number: Some(cn.clone()),
        ..Default::default()
    };
    let collected: Vec<Collected> = join_all(plan.sections.iter().map(|s| {
        collect_pages(
            inner.upstream.clone(),
            CollectSpec::plain(
                *s,
                Listing::Search(query.clone()),
                Pos::FIRST,
                usize::try_from(PAGES * super::common::PAGE_SIZE).unwrap_or(20),
                PAGES,
            ),
            clock,
            false,
        )
    }))
    .await;

    let mut notes: Vec<String> = Vec::new();
    let mut errors: Vec<(Section, ToolError)> = Vec::new();
    let mut cards: Vec<Card> = Vec::new();
    let mut truncated = false;
    for c in collected {
        if let Some(e) = c.error {
            truncated = true;
            errors.push((c.section, e));
        } else if c.next.is_some() {
            truncated = true;
            notes.push(format!(
                "раздел {} просмотрен не полностью. Проверено карточек — {}. Для просмотра остальных используйте sudact_search с тем же case_number, scope={}, limit={} и далее cursor. Сверяйте номера дел.",
                c.section, c.scanned, c.section, super::search::MAX_LIMIT
            ));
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

    let mut sorted = Sorted::default();
    for card in cards {
        match match_card(&card, &cn) {
            CardMatch::Found(m) => sorted.entries.push(Entry {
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
            CardMatch::NeedsHeader => sorted.pending.push(card),
            CardMatch::Similar => sorted.similar.push(card),
        }
    }

    // Тексты первых актов: документы дела и номер в шапке; затем шапки
    // карточек без номера дела; при сверке реквизитов — шапки ещё
    // нескольких актов.
    let mut reads = read_round(
        &inner,
        &mut sorted,
        READ_FOR_RELATED,
        &cn,
        &clock,
        &mut notes,
    )
    .await;
    read_unnumbered(
        &inner,
        &mut sorted,
        READ_UNNUMBERED,
        &cn,
        &clock,
        &mut notes,
    )
    .await;
    if requisites && reads < READ_FOR_REQUISITES {
        reads += read_round(
            &inner,
            &mut sorted,
            READ_FOR_REQUISITES - reads,
            &cn,
            &clock,
            &mut notes,
        )
        .await;
    }
    tracing::debug!(reads, "find_case: прочитано актов");

    let Sorted {
        entries,
        similar: other,
        pending,
        mut unchecked,
    } = sorted;
    // Очередь пуста после чтения шапок; на всякий случай — тоже непроверенные.
    unchecked.extend(pending);
    let unchecked_note = (!unchecked.is_empty()).then(|| unchecked_note(&unchecked));
    // Непроверенные карточки — первыми, чтобы предел списка их не отрезал.
    let mut similar: Vec<Card> = unchecked;
    similar.extend(other);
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
    if let Some(n) = unchecked_note {
        // Без этого «не найден» выдал бы непроверенные акты за отсутствие дела.
        notes.insert(0, n);
    }
    let status = if acts.is_empty() {
        if !truncated {
            notes.insert(0, NOT_FOUND_NOTE.to_string());
        }
        "not_found"
    } else {
        if acts.len() < 2 {
            notes.push(
                "покрытие sudact неполное: другие акты этого дела могут отсутствовать.".to_string(),
            );
        }
        "found"
    };
    if similar.len() > MAX_SIMILAR {
        truncated = true;
        notes.push(format!(
            "Похожие номера показаны не все — первые {MAX_SIMILAR} из {}.",
            similar.len()
        ));
        similar.truncate(MAX_SIMILAR);
    }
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
        truncated,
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
    fn court_numbers_are_significant_even_if_one_digit() {
        assert!(court_matches(
            "Девятый арбитражный апелляционный суд (9 ААС)",
            "9 ААС"
        ));
        assert!(!court_matches("19 ААС", "9 ААС"));
        assert!(!court_matches("Судебный участок № 123", "участок № 12"));
        assert!(!court_matches("Судебный участок № 20", "участок № 2"));
    }

    #[test]
    fn arbitral_numbers() {
        assert!(is_arbitral_number("А60-5533/2025"));
        assert!(!is_arbitral_number("2-12729/2025"));
        assert!(!is_arbitral_number("АП-1/2025"));
    }

    #[test]
    fn arbitral_spellings_of_one_case_match() {
        for a in [
            "А40-251346/19",
            "A40-251346/2019",
            "А40-251346/2019-45-1234",
            "А40-251346/19-45-1234",
            "а40 – 251346 / 19-71-123Б",
            "А40-251346/2019/тр.1",
        ] {
            assert!(same_case(a, "А40-251346/2019"), "{a}");
        }
        assert!(same_case("А03-7/05", "А3-7/2005"));
        assert!(same_case("А40-1/98", "А40-1/1998"));
        assert!(mentions(
            "Дело № А40-251346/19-45-1234 г. Москва",
            "А40-251346/19-45-1234"
        ));
        assert!(mentions("по делу № А40-251346/2019", "А40-251346/19"));
    }

    #[test]
    fn different_cases_do_not_match() {
        assert!(!same_case("А40-251346/2019", "А40-251346/2018"));
        assert!(!same_case("А40-251346/19", "А40-251346/18-45-1234"));
        assert!(!same_case("А40-251346/2019", "А40-25134/2019"));
        assert!(!same_case("А40-251346/2019", "А41-251346/2019"));
        assert!(!same_case("А40-1/2019", "А40-1/1919"));
        assert!(!same_case("А40-1/201", "А40-1/2001"));
        // Общая юрисдикция не сворачивается.
        assert!(!same_case("05-0300/15/2026", "05-0300/2015/2026"));
        assert!(!same_case("2-567/25", "2-567/2025"));
        assert!(!same_case("2-567/2025-1", "2-567/2025"));
        assert!(same_case("02-0567/2025", "2-567/2025"));
        assert!(!mentions("Дело № А40-251346/2018", "А40-251346/19"));
    }

    fn card(section: Section, title: &str, snippet: &str, number: Option<&str>) -> Card {
        Card {
            doc_id: crate::domain::DocId::parse("AAAAAAAA").unwrap(),
            section,
            sudact_title: title.to_string(),
            court: None,
            court_canonical: None,
            category: None,
            dispute: None,
            case_number: number.map(str::to_string),
            url: String::new(),
            snippet: snippet.to_string(),
            law_part: None,
            title_date: None,
        }
    }

    #[test]
    fn header_check_only_without_a_number_of_another_case() {
        let needs_header =
            |card: &Card, cn: &str| matches!(match_card(card, cn), CardMatch::NeedsHeader);
        let cn = "А60-5533/2025";
        let arb = Section::Arbitral;
        let title = "Определение от 16 декабря 2025 г. 17 ААС";
        assert!(needs_header(&card(arb, title, "", None), cn));
        assert!(matches!(
            match_card(
                &card(arb, "Определение № 17АП-11424/2025-ГК", "", None),
                "17АП-11424/2025-ГК"
            ),
            CardMatch::Found(MatchedBy::Title)
        ));
        // Номер производства в апелляции дело не называет.
        assert!(needs_header(
            &card(arb, title, "№ 17АП-11424/2025-ГК г. Пермь", None),
            cn
        ));
        // Номер другого арбитражного дела — похожий номер, не чтение.
        assert!(!needs_header(
            &card(arb, title, "Дело № А60-8698/2025", Some("А60-8698/2025")),
            cn
        ));
        assert!(!needs_header(
            &card(arb, "Постановление по делу № А60-8698/2025", "", None),
            cn
        ));
        // Карточка общей юрисдикции с номером — номер другого дела.
        let reg = Section::Regular;
        assert!(!needs_header(
            &card(reg, "Решение № 2-100/2025", "", Some("2-100/2025")),
            cn
        ));
        assert!(!needs_header(
            &card(
                reg,
                "Апелляционное определение № 33-1234/2025",
                "",
                Some("33-1234/2025")
            ),
            "2-567/2025"
        ));
        assert!(needs_header(&card(reg, "Решение", "", None), "2-567/2025"));
        // Акт другой ветви судов — не акт этого дела, даже без номера.
        assert!(!needs_header(&card(reg, "Решение", "", None), cn));
        assert!(!needs_header(&card(arb, title, "", None), "2-567/2025"));
        assert!(needs_header(
            &card(Section::Vsrf, "Определение № 305-ЭС25-1234", "", None),
            cn
        ));
    }
}
