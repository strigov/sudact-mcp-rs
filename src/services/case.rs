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
//! У номеров общей юрисдикции до четырёх цифр дополняется только последняя
//! группа (`2-6793/25` — `02-6793/2025`), хвост не отбрасывается: группа
//! после косой черты у них — не обязательно год (`05-0300/15/2026`).
//!
//! Номер общей юрисдикции уникален только внутри суда: «2-413/2026» есть у
//! десятков дел, и даже блок «документы по делу» сайт собирает из одинаковых
//! номеров разных судов региона (research.md, 7.1з). Поэтому с `court` номер
//! ищется фильтром сайта в этом суде и среди апелляций его региона; актами
//! дела считаются акты этого суда и акты с тем же УИД, остальные —
//! `other_courts`. Если среди актов заведомо разные дела
//! ([`different_cases`]), ответ помечается `ambiguous`.

use std::sync::{Arc, LazyLock};

use chrono::NaiveDate;
use futures::future::join_all;
use regex::Regex;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::Inner;
use super::common::{
    Clock, CollectSpec, Collected, Listing, Pos, brief, clean, collect_pages, gap_note, norm_name,
    scope_sections, shown, strict_sections, trim_card, with_cancel,
};
use crate::api::{
    CaseAct, CompanionHint, FindCaseInput, FindCaseOutput, MatchedBy, SOURCE, Scope, SkippedSection,
};
use crate::assets::Profile;
use crate::domain::case_number::{
    case_uid, find_case_numbers, is_general_number, number_index, other_numbers,
};
use crate::domain::court_name::{
    CourtPick, court_name_matches, court_region, is_first_instance, is_magistrate,
};
use crate::domain::dates::{first_date, parse_user_date};
use crate::domain::{
    Card, Decision, Dicts, DocRef, Lookup, Priority, RawFilters, RelatedDoc, Section, SiteQuery,
    ToolError, UpstreamError, case_number_key, normalize_case_number, user_case_number,
};
use crate::parse::parts::head;
use crate::upstream::source::exact_court;

/// Страниц выдачи на раздел.
const PAGES: u32 = 2;

/// Сколько актов читать ради блока «документы по делу» и проверки номера.
const READ_FOR_RELATED: usize = 3;

/// Сколько актов читать, если переданы суд или дата.
const READ_FOR_REQUISITES: usize = 5;

/// Сколько шапок карточек без номера дела читать за вызов.
const READ_UNNUMBERED: usize = 3;

/// Предел списка похожих номеров и списка других судов.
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
    /// Искомые дата и суд: по ним выбирается, что читать первым.
    date: Option<NaiveDate>,
    court: Option<String>,
    /// Номер общей юрисдикции: одинаков у дел разных судов.
    general: bool,
    cn: String,
}

impl Sorted {
    /// Суд назван, а номер есть в каждом суде.
    fn one_court(&self) -> bool {
        self.general && self.court.is_some()
    }

    /// Районный суд — апелляция на участок; для вышестоящего суда — первая
    /// инстанция его региона.
    fn may_be_ours(&self, card: &Card) -> bool {
        let Some(court) = self.court.as_deref() else {
            return false;
        };
        let region = court_region(court);
        if region.is_none() || region != card_court(card).and_then(court_region) {
            return false;
        }
        if is_magistrate(court) {
            reviews(card, &self.cn)
        } else {
            !is_first_instance(court)
        }
    }

    /// Место акта в очереди чтения: названный суд, неизвестный, другой.
    /// `None` — читать незачем: дело с тем же номером в другом суде.
    fn queue(&self, act: &CaseAct) -> Option<(u8, i64)> {
        let rank = match self.court.as_deref().map(|c| court_check(act, c)) {
            None | Some(Some(true)) => 0,
            Some(None) => 1,
            Some(Some(false)) => {
                let first = act.card.court.as_deref().is_some_and(is_first_instance);
                if self.general && first && !self.may_be_ours(&act.card) {
                    return None;
                }
                2
            }
        };
        Some((rank, days_from(self.date, &act.card)))
    }
}

/// Арбитражный номер: код суда, номер, год из двух или четырёх цифр и
/// необязательный хвост после года (код судьи и регистрационный номер в
/// Москве `-45-1234`, `-71-123Б`; обособленные споры `/тр.1`).
static ARBITRAL_PARTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(А\d{1,2}-\d+)/(\d{2}|\d{4})(?:\D.*)?$").expect("regex"));

/// Ключ сравнения номеров дела: ключ домена (кириллица, без пробелов и
/// ведущих нулей); у арбитражного номера, кроме того, год из четырёх цифр и
/// без хвоста после года. Код суда, номер и год остаются, так что разные
/// дела не совпадают. У номеров общей юрисдикции хвост не отбрасывается:
/// «05-0300/15/2026» и «2-567/2025-1» остаются целыми.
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

/// Акт дела до чтения текста.
fn new_act(card: Card, matched_by: MatchedBy) -> CaseAct {
    CaseAct {
        uid: case_uid(&card.snippet),
        card,
        matched_by,
        header: None,
        requisite_match: None,
        related_from: None,
    }
}

fn same_doc(a: &Card, section: Section, id: &crate::domain::DocId) -> bool {
    a.section == section && &a.doc_id == id
}

/// Учитывает прочитанный акт: шапку, номер дела в ней, другие акты дела.
fn apply(s: &mut Sorted, i: usize, d: Decision, cn: &str) {
    let other_case = header_matches(&d, cn) == Some(false);
    // Акты названного суда нашёл фильтр сайта; в блоке документов у таких
    // номеров — дела других судов региона.
    let skip_related = s.one_court();
    let Sorted {
        entries,
        similar,
        pending,
        unchecked,
        ..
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
    if e.act.uid.is_none() {
        e.act.uid = case_uid(head(&d.text, &d.parts));
    }
    e.act.header = Some(d.header);
    if other_case || skip_related {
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
                related_from: Some(src_id.clone()),
                ..new_act(
                    unnumbered.unwrap_or_else(|| related_card(r)),
                    MatchedBy::Related,
                )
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

/// На сколько дней дата заголовка отстоит от искомой. Без искомой даты или
/// даты заголовка — предел: сортировка устойчивая, порядок сайта сохраняется.
/// Для совпадения реквизитов дата заголовка не годится, только для очереди.
fn days_from(date: Option<NaiveDate>, card: &Card) -> i64 {
    match (date, card.title_date) {
        (Some(d), Some(t)) => (t - d).num_days().abs(),
        _ => i64::MAX,
    }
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
    // Порядок выбирается в каждом круге заново: блок «документы по делу»
    // дописывает акты в конец списка уже после первого.
    let mut queue: Vec<((u8, i64), usize)> = s
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| !e.read)
        .filter_map(|(i, e)| Some((s.queue(&e.act)?, i)))
        .collect();
    queue.sort_by_key(|(place, _)| *place);
    queue.truncate(budget);
    let targets: Vec<usize> = queue.into_iter().map(|(_, i)| i).collect();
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
                act: new_act(card, MatchedBy::Header),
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

/// Тот ли суд у акта — по шапке и карточке; `None` — сравнить не с чем.
fn court_check(act: &CaseAct, court: &str) -> Option<bool> {
    let header = act.header.as_ref().and_then(|h| h.court.as_ref());
    let same: Vec<Option<bool>> = [
        header.map(|q| q.value.as_str()),
        act.card.court_canonical.as_deref(),
        act.card.court.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(|n| court_name_matches(n, court))
    .collect();
    if same.contains(&Some(true)) {
        Some(true)
    } else if same.contains(&None) {
        None
    } else {
        (!same.is_empty()).then_some(false)
    }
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
        checks.push(court_check(act, court));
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

fn card_court(card: &Card) -> Option<&str> {
    card.court_canonical.as_deref().or(card.court.as_deref())
}

/// Районный суд пересматривает решение мирового судьи: апелляция или
/// собственный номер 10-, 11-, 12- при искомом номере другого вида.
fn reviews(card: &Card, cn: &str) -> bool {
    if card.sudact_title.to_lowercase().starts_with("апелляц") {
        return !card
            .case_number
            .as_deref()
            .is_some_and(|n| same_case(n, cn))
            && !find_case_numbers(&card.sudact_title)
                .iter()
                .any(|n| same_case(n, cn) && number_index(n) == own_index(card));
    }
    card.section == Section::Regular
        && own_index(card).is_some_and(|i| {
            matches!(i.0.as_str(), "10" | "11" | "12") && Some(i) != number_index(cn)
        })
}

fn own_index(card: &Card) -> Option<(String, String)> {
    card.case_number
        .clone()
        .or_else(|| find_case_numbers(&card.sudact_title).into_iter().next())
        .and_then(|n| number_index(&n))
}

/// Заведомо ли это акты разных дел с одним номером.
fn different_cases(a: &CaseAct, b: &CaseAct, cn: &str) -> bool {
    let court = |x: &CaseAct| card_court(&x.card).map(norm_name);
    let first =
        |x: &CaseAct| card_court(&x.card).is_some_and(is_first_instance) && !reviews(&x.card, cn);
    if let (Some(x), Some(y)) = (court(a), court(b))
        && x == y
        && first(a)
        && first(b)
    {
        return false; // номер уникален внутри суда
    }
    if let (Some(x), Some(y)) = (&a.uid, &b.uid) {
        return x != y;
    }
    // Своё дело районного суда и его же пересмотр решения мирового судьи с тем
    // же номером: собственное решение суд не пересматривает.
    let numbered = |x: &CaseAct| {
        let titled = find_case_numbers(&x.card.sudact_title);
        x.card
            .case_number
            .iter()
            .chain(&titled)
            .any(|n| same_case(n, cn))
    };
    if court(a).is_some()
        && court(a) == court(b)
        && (first(a) && numbered(a) && reviews(&b.card, cn)
            || first(b) && numbered(b) && reviews(&a.card, cn))
        && card_court(&a.card).is_some_and(is_first_instance)
    {
        return true;
    }
    let (Some(x), Some(y)) = (card_court(&a.card), card_court(&b.card)) else {
        return false;
    };
    if first(a) && first(b) {
        return norm_name(x) != norm_name(y);
    }
    // У судов с номером («Второй кассационный суд …») и у военных судов выше
    // гарнизонного регион — место суда. Окружной военный суд бывает и первой
    // инстанцией: тогда искомый номер — его собственный.
    let own_number = |x: &CaseAct| {
        own_index(&x.card) == number_index(cn)
            && !x.card.sudact_title.to_lowercase().starts_with("апелляц")
    };
    let wide = |x: &CaseAct, court: &str| {
        let c = norm_name(court);
        c.contains("общей юрисдикции")
            || c.contains("военный")
                && !own_number(x)
                && ["окружной", "апелляционный", "кассационный"]
                    .iter()
                    .any(|w| c.contains(w))
    };
    !wide(a, x)
        && !wide(b, y)
        && matches!((court_region(x), court_region(y)), (Some(p), Some(q)) if norm_name(p) != norm_name(q))
}

fn mixed_cases(acts: &[&CaseAct], cn: &str) -> bool {
    acts.iter()
        .enumerate()
        .any(|(i, a)| acts[i + 1..].iter().any(|b| different_cases(a, b, cn)))
}

/// Ищет номер общей юрисдикции в названном суде и среди апелляций его региона.
/// Общая выдача по такому номеру — десятки судов, и нужного может не быть на
/// первых страницах. `None` — суд не удалось уточнить (причина в `notes`) или
/// его раздел не опрашивается: поиск идёт по всем судам. Вместе с выдачей —
/// раздел и точное название суда: с ним и сверяются акты.
async fn search_in_court(
    inner: &Arc<Inner>,
    cn: &str,
    court: &str,
    sections: &[Section],
    clock: Clock,
    notes: &mut Vec<String>,
) -> Option<(Section, String, Vec<Collected>)> {
    let section = if is_magistrate(court) {
        Section::Magistrate
    } else {
        Section::Regular
    };
    if !sections.contains(&section) {
        return None;
    }
    let given = shown(court);
    let pick = tokio::time::timeout_at(
        clock.hard,
        exact_court(inner.upstream.as_ref(), section, court),
    )
    .await;
    let name = match pick {
        Ok(Ok(CourtPick::Found(name))) => name,
        Ok(Ok(CourtPick::NotFound)) => {
            notes.push(format!(
                "court: суд «{given}» не найден в автодополнении sudact; номер искался во всех судах."
            ));
            return None;
        }
        Ok(Ok(CourtPick::Ambiguous(names))) => {
            notes.push(format!(
                "court: «{given}» подходит к нескольким судам ({}); номер искался во всех. Передайте в court одно из этих названий.",
                names.join("; ")
            ));
            return None;
        }
        Ok(Err(e)) => {
            notes.push(format!(
                "court: название суда не уточнено ({}); номер искался во всех судах.",
                brief(&ToolError::from(e))
            ));
            return None;
        }
        Err(_) => return None,
    };
    let dicts = Dicts::embedded();
    let region = court_region(&name);
    let area = region.and_then(|r| match dicts.lookup_area(Section::Regular, r) {
        Lookup::Found(e) => Some(e.code),
        Lookup::NotFound { .. } => None,
    });
    let numbered = SiteQuery {
        case_number: Some(cn.to_string()),
        ..Default::default()
    };
    let mut queries = vec![(
        section,
        SiteQuery {
            court: Some(name.clone()),
            ..numbered.clone()
        },
    )];
    if area.is_some() && sections.contains(&Section::Regular) {
        // Вышестоящему суду нужны и акты первой инстанции его региона.
        let appeal = match dicts.lookup_instance(Section::Regular, "апелляция") {
            Lookup::Found(e) if is_first_instance(&name) => Some(e.code),
            _ => None,
        };
        notes.push(format!(
            "номер искался в суде «{name}» и среди {} региона «{}»; кассацию и другие регионы покажет вызов без court.",
            if appeal.is_some() {
                "актов апелляции"
            } else {
                "актов"
            },
            region.unwrap_or_default()
        ));
        queries.push((
            Section::Regular,
            SiteQuery {
                area,
                instance: appeal,
                ..numbered
            },
        ));
    } else {
        notes.push(format!(
            "номер искался только в суде «{name}»; другие инстанции покажет вызов без court."
        ));
    }
    Some((section, name, search_all(inner, queries, clock).await))
}

/// Первые страницы выдачи по каждому запросу, одновременно.
async fn search_all(
    inner: &Arc<Inner>,
    queries: Vec<(Section, SiteQuery)>,
    clock: Clock,
) -> Vec<Collected> {
    join_all(queries.into_iter().map(|(section, query)| {
        collect_pages(
            inner.upstream.clone(),
            CollectSpec::plain(
                section,
                Listing::Search(query),
                Pos::FIRST,
                usize::try_from(PAGES * super::common::PAGE_SIZE).unwrap_or(20),
                PAGES,
            ),
            clock,
            false,
        )
    }))
    .await
}

async fn find(
    inner: Arc<Inner>,
    input: FindCaseInput,
    clock: Clock,
) -> Result<FindCaseOutput, ToolError> {
    let cn = user_case_number(&input.case_number).ok_or_else(|| {
        ToolError::invalid("case_number: в номере дела нет цифр.")
            .with_action("Передайте номер вида «А60-5533/2025» или «2-12729/2025».")
    })?;
    let date = match clean(&input.date) {
        None => None,
        Some(s) => Some(parse_user_date(&s).ok_or_else(|| {
            ToolError::invalid("date: не дата. Формат: ГГГГ-ММ-ДД или ДД.ММ.ГГГГ.")
        })?),
    };
    let mut court = clean(&input.court);
    let requisites = date.is_some() || court.is_some();
    let raw = RawFilters {
        case_number: Some(cn.clone()),
        ..Default::default()
    };
    let arbitral = is_arbitral_number(&cn);
    let general = is_general_number(&cn);
    let mut candidates = scope_sections(input.scope, inner.cfg.profile);
    let mut foreign: Vec<SkippedSection> = Vec::new();
    if candidates.len() > 1 && (arbitral || general) {
        // Карточка другой ветви судов актом дела не признаётся
        // ([`match_card`]): запросы к её разделам лишние.
        candidates.retain(|&section| {
            let fits = match section {
                Section::Regular | Section::Magistrate => !arbitral,
                Section::Arbitral => !general,
                Section::Vsrf | Section::Law => true,
            };
            if !fits {
                foreign.push(SkippedSection {
                    section,
                    reason: format!(
                        "номер {}: актов этого дела в разделе быть не может; не опрашивался",
                        if arbitral {
                            "арбитражный"
                        } else {
                            "общей юрисдикции"
                        }
                    ),
                    unsupported_filters: Vec::new(),
                });
            }
            fits
        });
    }
    if input.scope.and_then(Scope::section).is_none() && !candidates.contains(&Section::Vsrf) {
        // Без этого «не найден» читался бы и как «нет в разделе ВС».
        foreign.push(SkippedSection {
            section: Section::Vsrf,
            reason: "опрашивается только явно: scope=vsrf".to_string(),
            unsupported_filters: Vec::new(),
        });
    }
    let mut plan = strict_sections(&candidates, &raw, false)?;
    plan.skipped.extend(foreign);

    let mut notes: Vec<String> = Vec::new();
    let others = other_numbers(&input.case_number, &cn);
    if !others.is_empty() {
        notes.push(format!(
            "case_number: в строке несколько номеров, искался {cn}; отдельным вызовом — {}.",
            others.join(", ")
        ));
    }
    let narrowed = match court.as_deref() {
        Some(court) if general => {
            search_in_court(&inner, &cn, court, &plan.sections, clock, &mut notes).await
        }
        _ => None,
    };
    let collected = match narrowed {
        Some((section, exact, collected)) => {
            // «Тарский горсуд» по словам с карточкой не совпадёт.
            court = Some(exact);
            for &s in &plan.sections {
                if s != section && !collected.iter().any(|c| c.section == s) {
                    plan.skipped.push(SkippedSection {
                        section: s,
                        reason: format!("суд задан и нашёлся в разделе {section}; не опрашивался"),
                        unsupported_filters: Vec::new(),
                    });
                }
            }
            collected
        }
        None => {
            let query = SiteQuery {
                case_number: Some(cn.clone()),
                ..Default::default()
            };
            let queries = plan.sections.iter().map(|s| (*s, query.clone())).collect();
            search_all(&inner, queries, clock).await
        }
    };

    let mut errors: Vec<(Section, ToolError)> = Vec::new();
    let mut cards: Vec<Card> = Vec::new();
    let mut truncated = false;
    for c in collected {
        notes.extend(gap_note(&c, ""));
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

    let mut sorted = Sorted {
        date,
        court: court.clone(),
        general,
        cn: cn.clone(),
        ..Sorted::default()
    };
    for card in cards {
        match match_card(&card, &cn) {
            CardMatch::Found(m) => sorted.entries.push(Entry {
                act: new_act(card, m),
                read: false,
                other_case: false,
            }),
            CardMatch::NeedsHeader => sorted.pending.push(card),
            CardMatch::Similar => sorted.similar.push(card),
        }
    }

    // Чтений за вызов немного: ближайшие к искомой дате — первыми.
    sorted.pending.sort_by_key(|c| days_from(date, c));

    // Тексты первых актов: документы дела и номер в шапке; затем шапки
    // карточек без номера дела; при сверке реквизитов — шапки ещё
    // нескольких актов. Дела разных судов с одним номером не читаются: какое
    // из них нужно, неизвестно.
    let found: Vec<&CaseAct> = sorted.entries.iter().map(|e| &e.act).collect();
    let undecided = general && !requisites && mixed_cases(&found, &cn);
    let mut reads = read_round(
        &inner,
        &mut sorted,
        if undecided { 0 } else { READ_FOR_RELATED },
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
    // Суд акта из блока документов виден только в тексте.
    let courtless = general
        && sorted
            .entries
            .iter()
            .any(|e| !e.read && e.act.card.court.is_none());
    if (requisites || courtless) && reads < READ_FOR_REQUISITES {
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
        ..
    } = sorted;
    // Очередь пуста после чтения шапок; на всякий случай — тоже непроверенные.
    unchecked.extend(pending);
    let unchecked_note = (!unchecked.is_empty()).then(|| unchecked_note(&unchecked));
    // Непроверенные карточки — первыми, чтобы предел списка их не отрезал.
    let mut similar: Vec<Card> = unchecked;
    similar.extend(other);
    let mut acts: Vec<CaseAct> = Vec::new();
    // Дело то же и с другим номером в шапке: совпал УИД с актом названного
    // суда или этот номер стоит в заголовке акта самого названного суда.
    let named = |a: &CaseAct| {
        court
            .as_deref()
            .is_some_and(|c| general && court_check(a, c) == Some(true))
    };
    let own: Vec<String> = entries
        .iter()
        .filter(|e| named(&e.act) && (!e.other_case || e.act.matched_by == MatchedBy::Title))
        .filter_map(|e| e.act.uid.clone())
        .collect();
    for e in entries {
        let ours = (named(&e.act) && e.act.matched_by == MatchedBy::Title)
            || e.act.uid.as_ref().is_some_and(|u| own.contains(u));
        if e.other_case && !ours {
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
    let mut other_courts: Vec<Card> = Vec::new();
    if general && let Some(court) = court.as_deref() {
        // Уверенного совпадения нет ни у кого: акт, суд которого с названным не
        // сравнить, остаётся в ответе — «в названном суде не найдено» о нём
        // сказать нельзя.
        let sure = acts.iter().any(|a| court_check(a, court) == Some(true));
        if !sure && acts.iter().any(|a| court_check(a, court).is_none()) {
            notes.push(
                "court: по названию не установить, тот ли это суд; сверьте суд в акте.".to_string(),
            );
        }
        let here = |a: &CaseAct| match court_check(a, court) {
            Some(same) => same,
            None => !sure,
        };
        let uids: Vec<String> = acts
            .iter()
            .filter(|a| here(a))
            .filter_map(|a| a.uid.clone())
            .collect();
        let (same, other): (Vec<_>, Vec<_>) = acts
            .into_iter()
            .partition(|a| here(a) || a.uid.as_ref().is_some_and(|u| uids.contains(u)));
        acts = same;
        other_courts = other.into_iter().map(|a| a.card).collect();
    }
    let ambiguous = general && mixed_cases(&acts.iter().collect::<Vec<_>>(), &cn);
    if ambiguous {
        notes.insert(
            0,
            format!(
                "номер {cn} уникален только внутри суда: здесь акты разных дел — не объединяйте их. Акты одного дела узнаются по одинаковому УИД; в court назовите суд первой инстанции."
            ),
        );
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
        // Номер в sudact есть, но у других судов: «в sudact не найден» — неправда.
        if !other_courts.is_empty() {
            notes.insert(
                0,
                format!(
                    "дела {cn} в названном суде {}не найдено; акты с этим номером есть в других судах — other_courts.",
                    if truncated { "в просмотренной части выдачи " } else { "" }
                ),
            );
        } else if !truncated {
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
    if other_courts.len() > MAX_SIMILAR {
        truncated = true;
        notes.push(format!(
            "Другие суды с тем же номером показаны не все — первые {MAX_SIMILAR} из {}.",
            other_courts.len()
        ));
        other_courts.truncate(MAX_SIMILAR);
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
        ambiguous,
        other_courts: other_courts.into_iter().map(trim_card).collect(),
        similar_numbers: similar.into_iter().map(trim_card).collect(),
        sections_skipped: plan.skipped,
        notes,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn court_same(act: &str, wanted: &str) -> bool {
        court_name_matches(act, wanted) == Some(true)
    }

    #[test]
    fn court_name_matching_ignores_endings() {
        assert!(court_same(
            "Московский районный суд (Город Санкт-Петербург)",
            "Московский районный суд Санкт-Петербурга"
        ));
        assert!(court_same(
            "Семнадцатый арбитражный апелляционный суд (17 ААС)",
            "17 ААС"
        ));
        assert!(!court_same(
            "Московский районный суд (Город Санкт-Петербург)",
            "Никулинский районный суд"
        ));
    }

    /// Issue 15: А40-49326/2026, суд передан сокращением.
    #[test]
    fn court_abbreviation_matches_full_name() {
        let act = "Арбитражный суд города Москвы";
        assert!(court_same(act, "АСГМ"));
        assert!(court_same(act, "Арбитражный суд г. Москвы"));
        assert!(!court_same("Арбитражный суд Московской области", "АСГМ"));
        assert!(!court_same(act, "АСМО"));
        assert!(court_same("Московский городской суд", "Мосгорсуд"));
        assert!(court_same(
            "Второй кассационный суд общей юрисдикции",
            "2 КСОЮ"
        ));
        assert!(court_same(
            "Девятый арбитражный апелляционный суд (9 ААС)",
            "9ААС"
        ));
    }

    #[test]
    fn court_numbers_are_significant_even_if_one_digit() {
        assert!(court_same(
            "Девятый арбитражный апелляционный суд (9 ААС)",
            "9 ААС"
        ));
        assert!(!court_same("19 ААС", "9 ААС"));
        assert!(!court_same("Судебный участок № 123", "участок № 12"));
        assert!(!court_same("Судебный участок № 20", "участок № 2"));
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
        // У общей юрисдикции участок и хвост номера не отбрасываются.
        assert!(!same_case("05-0300/15/2026", "05-0300/2015/2026"));
        assert!(!same_case("05-0300/15/2026", "5-300/15"));
        assert!(!same_case("2-567/25", "2-567/2024"));
        // Год из двух цифр — тот же номер: в эталонной выдаче у одного акта
        // заголовок «02-6793/2025», а в тексте «2-6793/25».
        assert!(same_case("2-6793/25", "02-6793/2025"));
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
