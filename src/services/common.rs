//! Общее для сценариев: область поиска и строгие фильтры, статья закона,
//! листание страниц раздела со сроком, обрезка фрагментов, подсказки о
//! соседнем источнике, сроки и отмена.

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures::future::try_join_all;
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::api::{CompanionHint, Proceeding, Scope, SkippedSection};
use crate::assets::Profile;
use crate::domain::article::not_found_action;
use crate::domain::court_name::{
    COURT_NOT_FOUND_ACTION, CourtPick, MAX_COURT_VARIANTS, court_fits_section,
};
use crate::domain::resolve::DateRange;
use crate::domain::{
    Card, Dicts, EntityRef, ErrorCode, FilterKind, Priority, RawFilters, SearchPage, SearchPath,
    SearchRequest, Section, SiteQuery, ToolError, TotalFound, UpstreamError, resolve_filters,
};
use crate::parse::text::ellipsize;
use crate::upstream::{Upstream, article_options, exact_court};

/// Предел длины фрагмента в карточках ответов (casuslegal-synergy.md, 3.3).
pub(crate) const SNIPPET_CHARS: usize = 300;

/// Карточек на странице выдачи sudact.
pub(crate) const PAGE_SIZE: u32 = 10;

/// Последняя достижимая страница выдачи: дальше 50-й сайт не листает.
pub(crate) const MAX_PAGE: u32 = 50;

/// Фрагмент карточки не длиннее [`SNIPPET_CHARS`] символов вместе с «…».
pub(crate) fn trim_snippet(s: &str) -> String {
    if s.chars().count() <= SNIPPET_CHARS {
        s.to_string()
    } else {
        ellipsize(s, SNIPPET_CHARS - 1)
    }
}

/// Карточка для ответа: фрагмент обрезан.
pub(crate) fn trim_card(mut c: Card) -> Card {
    c.snippet = trim_snippet(&c.snippet);
    c
}

/// Строка без лишних пробелов; пустая — `None`.
pub(crate) fn clean(o: &Option<String>) -> Option<String> {
    o.as_ref()
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
}

/// Ввод пользователя для сообщения: не длиннее 80 символов.
pub(crate) fn shown(s: &str) -> String {
    ellipsize(s.trim(), 80)
}

/// Разделы области поиска до строгих фильтров. `all` — практические разделы;
/// в профиле `casuslegal` без `vsrf` (casuslegal-synergy.md, 3.4; решение 4).
pub(crate) fn scope_sections(scope: Option<Scope>, profile: Profile) -> Vec<Section> {
    match scope.unwrap_or_default().section() {
        Some(s) => vec![s],
        None => Section::PRACTICE
            .into_iter()
            .filter(|s| !(profile == Profile::Casuslegal && *s == Section::Vsrf))
            .collect(),
    }
}

/// Разделы, которые будут опрошены, и пропущенные из-за строгих фильтров.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ScopePlan {
    pub sections: Vec<Section>,
    pub skipped: Vec<SkippedSection>,
}

/// Строгие фильтры (architecture.md, 8.3): раздел, не поддерживающий заданный
/// фильтр, не опрашивается. Если не осталось ни одного раздела — `invalid_argument`.
/// `proceeding` — задан вид производства: у законодательства его нет (иначе
/// все карточки закона отсеялись бы как «без категории»).
pub(crate) fn strict_sections(
    candidates: &[Section],
    raw: &RawFilters,
    proceeding: bool,
) -> Result<ScopePlan, ToolError> {
    let mut plan = ScopePlan {
        sections: Vec::new(),
        skipped: Vec::new(),
    };
    for &s in candidates {
        let mut unsupported: Vec<String> = raw
            .unsupported_in(s)
            .into_iter()
            .map(|f| f.tool_param().to_string())
            .collect();
        if proceeding && s == Section::Law {
            unsupported.push("proceeding".to_string());
        }
        if unsupported.is_empty() {
            plan.sections.push(s);
        } else {
            plan.skipped.push(SkippedSection {
                section: s,
                reason: "раздел не поддерживает заданные фильтры; не опрашивался".to_string(),
                unsupported_filters: unsupported,
            });
        }
    }
    if plan.sections.is_empty() {
        let mut params: Vec<String> = Vec::new();
        for s in &plan.skipped {
            for f in &s.unsupported_filters {
                if !params.contains(f) {
                    params.push(f.clone());
                }
            }
        }
        let sections: Vec<&str> = candidates.iter().map(|s| s.as_str()).collect();
        return Err(ToolError::invalid(format!(
            "Ни один раздел области поиска ({}) не поддерживает заданные фильтры ({}).",
            sections.join(", "),
            params.join(", ")
        ))
        .with_action(
            "Уберите неподдерживаемые фильтры или выберите раздел, который их поддерживает (sudact_list_filters).",
        ));
    }
    Ok(plan)
}

/// Регион, заданный кодом, при поиске по нескольким разделам. Коды
/// справочников разделов пересекаются и значат разное (1027 у общей
/// юрисдикции — Еврейская автономная область, у арбитража — Московский
/// судебный округ): без проверки один из разделов молча искал бы по другому
/// региону. Если код есть в справочниках нескольких разделов плана под
/// разными названиями — `invalid_argument` с перечнем значений. Название
/// региона по-прежнему ищется в справочнике каждого раздела.
pub(super) fn check_area_code(
    sections: &[Section],
    raw: &RawFilters,
    dicts: &Dicts,
) -> Result<(), ToolError> {
    if sections.len() < 2 {
        return Ok(());
    }
    let Some(a) = clean(&raw.area) else {
        return Ok(());
    };
    let meanings: Vec<(Section, String)> = sections
        .iter()
        .filter_map(|&s| dicts.area_by_code(s, &a).map(|e| (s, e.name)))
        .collect();
    if meanings.windows(2).all(|w| w[0].1 == w[1].1) {
        return Ok(());
    }
    let listed: Vec<String> = meanings
        .iter()
        .map(|(s, n)| format!("{} — «{n}»", s.as_str()))
        .collect();
    let mut names: Vec<String> = Vec::new();
    for (_, n) in meanings {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    Err(ToolError::invalid(format!(
        "area: код «{}» в справочниках разделов значит разное: {}.",
        shown(&a),
        listed.join("; ")
    ))
    .with_action("Укажите регион названием или ограничьте scope одним разделом.")
    .with_suggestions(names))
}

/// Приводит фильтры к запросу каждого раздела плана. Регион и инстанция —
/// коды справочника раздела: у мировых судей коды регионов свои, у
/// арбитража вместо регионов — судебные округа. Раздел, в справочнике
/// которого значения нет, не опрашивается (строгие фильтры) и уходит в
/// пропущенные; если значения нет ни в одном разделе — `unknown_filter_value`
/// с близкими значениями.
pub(crate) fn resolve_sections(
    plan: &mut ScopePlan,
    raw: &RawFilters,
    dicts: &Dicts,
) -> Result<Vec<(Section, SiteQuery)>, ToolError> {
    check_area_code(&plan.sections, raw, dicts)?;
    let mut out: Vec<(Section, SiteQuery)> = Vec::with_capacity(plan.sections.len());
    let mut first_err: Option<ToolError> = None;
    for &s in &plan.sections {
        match resolve_filters(s, raw, dicts) {
            Ok(q) => out.push((s, q)),
            Err(e) if e.code == ErrorCode::UnknownFilterValue => {
                // У арбитража вместо региона округ: сказать надо и о том, как спросить.
                let how = match (&e.action, s) {
                    (Some(a), Section::Arbitral) => format!(" {a}"),
                    _ => String::new(),
                };
                plan.skipped.push(SkippedSection {
                    section: s,
                    reason: format!("{} Раздел не опрашивался.{how}", e.message.trim()),
                    unsupported_filters: Vec::new(),
                });
                first_err.get_or_insert(e);
            }
            Err(e) => return Err(e),
        }
    }
    if out.is_empty() {
        return Err(
            first_err.unwrap_or_else(|| ToolError::invalid("Не осталось разделов для поиска."))
        );
    }
    plan.sections = out.iter().map(|(s, _)| *s).collect();
    Ok(out)
}

static CANONICAL_ARTICLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^статья\s+\d+(?:[.\-]\d+)*\.\s*\S.*\(.+\)\s*$").expect("regex")
});

/// Статья уже в каноническом виде автодополнения: «Статья 333. Уменьшение неустойки(ГК РФ)».
pub(crate) fn looks_canonical_article(s: &str) -> bool {
    CANONICAL_ARTICLE.is_match(s.trim())
}

/// Предел числа вариантов статьи в ответе.
pub(crate) const MAX_ARTICLE_VARIANTS: usize = 10;

/// Итог приведения статьи к виду сайта.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Article {
    /// Один канонический вариант.
    Canonical(String),
    /// Несколько вариантов (не больше [`MAX_ARTICLE_VARIANTS`]): поиск не выполняется.
    Ambiguous(Vec<String>),
}

/// Приводит статью к каноническому виду через автодополнение раздела. Ноль
/// вариантов — `unknown_filter_value`: свободный текст в поле статьи заставил
/// бы сайт искать по ослабленному запросу.
pub(crate) async fn canonical_article(
    upstream: &Arc<dyn Upstream>,
    section: Section,
    article: &str,
) -> Result<Article, ToolError> {
    if looks_canonical_article(article) {
        return Ok(Article::Canonical(article.trim().to_string()));
    }
    let mut variants = article_options(upstream.as_ref(), section, article)
        .await
        .map_err(ToolError::from)?;
    match variants.len() {
        0 => Err(ToolError::new(
            ErrorCode::UnknownFilterValue,
            format!(
                "article: автодополнение sudact не знает статью «{}».",
                shown(article)
            ),
        )
        .with_action(not_found_action(article))),
        1 => Ok(Article::Canonical(variants.remove(0))),
        _ => {
            variants.truncate(MAX_ARTICLE_VARIANTS);
            Ok(Article::Ambiguous(variants))
        }
    }
}

/// Приводит `court` в запросах разделов к точному названию сайта. Раздел, где
/// суда нет или он неоднозначен, не опрашивается, если суд нашёлся в другом
/// разделе; если не нашёлся нигде — `unknown_filter_value` (с вариантами, если
/// они есть). Замена названия — в `notes`.
pub(crate) async fn resolve_courts(
    upstream: &dyn Upstream,
    queries: &mut Vec<(Section, SiteQuery)>,
    plan: &mut ScopePlan,
    notes: &mut Vec<String>,
) -> Result<(), ToolError> {
    let Some(court) = queries.iter().find_map(|(_, q)| q.court.clone()) else {
        return Ok(());
    };
    // Раздел, где такого суда быть не может, сайт не спрашивается. Единственный
    // раздел задан явно: о нём отвечает сайт.
    let several = queries.len() > 1;
    let picks: Vec<(Section, CourtPick)> = try_join_all(
        queries
            .iter()
            .filter(|(_, q)| q.court.is_some())
            .map(|(s, _)| {
                let (s, court) = (*s, court.as_str());
                async move {
                    if several && !court_fits_section(court, s) {
                        return Ok((s, CourtPick::NotFound));
                    }
                    exact_court(upstream, s, court).await.map(|p| (s, p))
                }
            }),
    )
    .await?;
    if !picks.iter().any(|(_, p)| matches!(p, CourtPick::Found(_))) {
        let mut variants: Vec<String> = Vec::new();
        let tag = picks.len() > 1;
        for (s, p) in &picks {
            if let CourtPick::Ambiguous(v) = p {
                variants.extend(v.iter().map(
                    |v| {
                        if tag { format!("{v} [{s}]") } else { v.clone() }
                    },
                ));
            }
        }
        // Раздел, где суд мог быть, отпал раньше — из-за региона: сказать надо
        // об этом, а не о суде.
        if variants.is_empty()
            && !picks.iter().any(|(s, _)| court_fits_section(&court, *s))
            && let Some(lost) = plan
                .skipped
                .iter()
                .find(|x| court_fits_section(&court, x.section) && x.unsupported_filters.is_empty())
        {
            return Err(ToolError::new(
                ErrorCode::UnknownFilterValue,
                format!(
                    "court: суд «{}» ищется в разделе {}, а он не опрашивался. {}",
                    shown(&court),
                    lost.section,
                    lost.reason
                ),
            )
            .with_action("Уберите area: суд уже задаёт место."));
        }
        if variants.is_empty() {
            return Err(ToolError::new(
                ErrorCode::UnknownFilterValue,
                format!(
                    "court: суд «{}» не найден в автодополнении sudact; поиск не выполнялся.",
                    shown(&court)
                ),
            )
            .with_action(COURT_NOT_FOUND_ACTION));
        }
        variants.truncate(MAX_COURT_VARIANTS);
        return Err(ToolError::new(
            ErrorCode::UnknownFilterValue,
            format!(
                "court: «{}» подходит к нескольким судам sudact; поиск не выполнялся.",
                shown(&court)
            ),
        )
        .with_action(if tag {
            "Передайте в court один из вариантов без изменений, без пометки раздела в квадратных скобках."
        } else {
            "Передайте в court один из вариантов без изменений."
        })
        .with_suggestions(variants));
    }
    let mut dropped: Vec<Section> = Vec::new();
    for (s, p) in picks {
        match p {
            CourtPick::Found(name) => {
                if name != court {
                    notes.push(format!(
                        "court: «{}» заменено точным названием sudact «{name}» (раздел {s}).",
                        shown(&court)
                    ));
                }
                for (qs, q) in queries.iter_mut() {
                    if *qs == s {
                        q.court = Some(name.clone());
                    }
                }
            }
            CourtPick::NotFound | CourtPick::Ambiguous(_) => {
                let reason = if matches!(p, CourtPick::NotFound) {
                    format!("court: суда «{}» в разделе нет.", shown(&court))
                } else {
                    format!(
                        "court: «{}» подходит к нескольким судам раздела.",
                        shown(&court)
                    )
                };
                plan.skipped.push(SkippedSection {
                    section: s,
                    reason: format!("{reason} Раздел не опрашивался."),
                    unsupported_filters: Vec::new(),
                });
                dropped.push(s);
            }
        }
    }
    queries.retain(|(s, _)| !dropped.contains(s));
    plan.sections.retain(|s| !dropped.contains(s));
    Ok(())
}

/// Сроки вызова: `hard` — к этому моменту сценарий должен вернуть то, что
/// успел (запас до предела слоя MCP, который бросает будущее целиком);
/// `stop` — после него новые запросы к сайту не начинаются.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Clock {
    pub hard: Instant,
    pub stop: Instant,
    /// Срок диалога целиком (для сообщений).
    pub deadline: Duration,
}

impl Clock {
    /// Для срока 60 с: ответ — к 55 с, новые запросы — до 50 с.
    pub(crate) fn start(deadline: Duration) -> Clock {
        let now = Instant::now();
        let margin = (deadline / 12).min(Duration::from_secs(5));
        let stop_margin = (deadline / 6).min(Duration::from_secs(10));
        Clock {
            hard: now + deadline.saturating_sub(margin),
            stop: now + deadline.saturating_sub(stop_margin),
            deadline,
        }
    }

    pub(crate) fn secs(&self) -> u64 {
        self.deadline.as_secs_f64().round() as u64
    }
}

/// Ошибка раздела, не успевшего к сроку.
pub(crate) fn section_timeout(section: Section, clock: &Clock) -> ToolError {
    ToolError::new(
        ErrorCode::UpstreamTimeout,
        format!(
            "Раздел {}: sudact не успел за {} с; это не пустой результат.",
            section.as_str(),
            clock.secs()
        ),
    )
    .with_action("Повторите вызов позже или сузьте запрос: один раздел (scope), меньший limit.")
}

/// Ошибка сценария, не успевшего к сроку целиком.
pub(crate) fn call_timeout(what: &str, clock: &Clock) -> ToolError {
    ToolError::new(
        ErrorCode::UpstreamTimeout,
        format!(
            "{what}: sudact не успел за {} с; это не пустой результат.",
            clock.secs()
        ),
    )
    .with_action("Повторите вызов через минуту.")
}

/// Выполняет `fut`, пока не отменён `cancel`.
pub(crate) async fn with_cancel<T>(
    cancel: &CancellationToken,
    fut: impl Future<Output = Result<T, ToolError>>,
) -> Result<T, ToolError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(ToolError::from(UpstreamError::Cancelled)),
        r = fut => r,
    }
}

/// Позиция продолжения в выдаче раздела: страница и сколько карточек на ней
/// уже показано.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pos {
    #[serde(rename = "p")]
    pub page: u32,
    #[serde(rename = "s", default, skip_serializing_if = "is_zero")]
    pub skip: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Pos {
    pub(crate) const FIRST: Pos = Pos { page: 1, skip: 0 };
}

/// Что листается: выдача поиска или список актов судьи.
#[derive(Debug, Clone)]
pub(crate) enum Listing {
    Search(SiteQuery),
    Judge(EntityRef),
}

/// Сведения первой полученной страницы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageMeta {
    pub total: Option<TotalFound>,
    pub path: SearchPath,
}

/// Сколько карточек ослабленной выдачи сохраняется как образец.
pub(crate) const RELAXED_PREVIEW: usize = 3;

/// Итог листания одного раздела.
#[derive(Debug, Clone)]
pub(crate) struct Collected {
    pub section: Section,
    /// Карточки по точному запросу, не больше запрошенного.
    pub cards: Vec<Card>,
    /// Акты серий: номер карточки в `cards`, которую акт повторяет, и сам акт.
    pub twins: Vec<(usize, Card)>,
    /// Сколько карточек просмотрено: взятые, акты серий и отсеянные.
    pub scanned: u32,
    /// Взятые карточки арбитража, категории которых sudact не указал.
    pub unlabelled: u32,
    /// Категории карточек, отсеянных по виду производства, и их число.
    pub rejected: BTreeMap<String, u32>,
    pub first: Option<PageMeta>,
    /// Сайт показал выдачу по ослабленному запросу: её карточки не взяты.
    pub relaxed: bool,
    /// Первые карточки ослабленной выдачи — образец, а не результат.
    pub relaxed_cards: Vec<Card>,
    /// Откуда продолжать (`None` — выдача исчерпана).
    pub next: Option<Pos>,
    /// Ошибка, на которой листание остановилось.
    pub error: Option<ToolError>,
    /// Листание остановлено сроком ответа на запросе страницы.
    pub timed_out: bool,
    /// Новые запросы не начинались: наступил срок `stop`.
    pub stopped: bool,
    /// Сколько страниц запрошено.
    pub pages_requested: u32,
    /// Пустые страницы внутри выдачи ([`SearchPage::is_gap`]).
    pub gaps: Vec<u32>,
}

/// Примечание о пустых страницах внутри выдачи: без него «найдено 251; показано
/// 1» читается как ошибка, а пустая первая страница — как «ничего нет».
pub(crate) fn gap_note(c: &Collected, resume: &str) -> Option<String> {
    if c.gaps.is_empty() {
        return None;
    }
    let pages: Vec<String> = c.gaps.iter().map(u32::to_string).collect();
    Some(format!(
        "раздел {}: страницы выдачи без единого акта — {}. sudact считает найденными и акты, которых не показывает: «найдено» — верхняя граница{}",
        c.section,
        pages.join(", "),
        // Выдача кончилась пустой страницей: обещать продолжение нельзя.
        if c.next.is_some() {
            format!(", а пустая страница — не конец выдачи.{resume}")
        } else {
            ".".to_string()
        }
    ))
}

/// Пустых страниц выдачи, которые листание проходит сверх обычного числа страниц.
pub(crate) const GAP_PAGES: u32 = 2;

/// Параметры листания раздела.
#[derive(Debug, Clone)]
pub(crate) struct CollectSpec {
    pub section: Section,
    pub listing: Listing,
    pub start: Pos,
    /// Сколько карточек набрать.
    pub want: usize,
    /// Набрано столько — следующая страница не запрашивается, хотя `want` ещё
    /// не достигнут. Равно `want`, если добирать нужно до конца.
    pub enough: usize,
    /// Не больше стольких страниц за вызов.
    pub max_pages: u32,
    /// Столько пустых страниц внутри выдачи в `max_pages` не входят.
    pub gap_pages: u32,
    /// Общий запас таких страниц на несколько листаний одного вызова.
    pub gap_pool: Option<Arc<Semaphore>>,
    /// Брать только карточки этого вида производства; остальные в `want` не входят.
    pub proceeding: Option<Proceeding>,
    /// Сводить серии однотипных актов: акт того же суда с почти тем же
    /// фрагментом в `want` не входит и уходит в `twins`.
    pub collapse: bool,
}

impl CollectSpec {
    /// Листание без отбора и без сведения серий.
    pub(crate) fn plain(
        section: Section,
        listing: Listing,
        start: Pos,
        want: usize,
        max_pages: u32,
    ) -> CollectSpec {
        CollectSpec {
            section,
            listing,
            start,
            want,
            enough: want,
            max_pages,
            gap_pages: GAP_PAGES,
            gap_pool: None,
            proceeding: None,
            collapse: false,
        }
    }
}

/// Наименьшее число слов фрагмента, при котором акты сравниваются как серия.
const SERIES_MIN_WORDS: usize = 8;

/// Доля общих слов двух фрагментов (мера Жаккара), с которой акты одного суда
/// считаются серией.
const SERIES_SIMILARITY: f64 = 0.7;

/// Признаки карточки для сведения серий: суд и слова фрагмента.
struct SeriesKey {
    court: String,
    words: HashSet<String>,
}

impl SeriesKey {
    /// `None` — карточку не с чем сравнивать: нет суда или фрагмент слишком короткий.
    fn of(c: &Card) -> Option<SeriesKey> {
        let court = norm_name(c.court_canonical.as_deref().or(c.court.as_deref())?);
        let words: HashSet<String> = norm_name(&c.snippet)
            .split_whitespace()
            .filter(|w| w.chars().count() >= 3)
            .map(str::to_string)
            .collect();
        (!court.is_empty() && words.len() >= SERIES_MIN_WORDS).then_some(SeriesKey { court, words })
    }

    fn same_series(&self, other: &SeriesKey) -> bool {
        if self.court != other.court {
            return false;
        }
        let common = self.words.intersection(&other.words).count();
        let union = self.words.len() + other.words.len() - common;
        union > 0 && common as f64 / union as f64 >= SERIES_SIMILARITY
    }
}

/// Карточка арбитража без категории при отборе гражданских дел. Апелляцию и
/// кассацию арбитража sudact чаще всего не размечает (16 карточек из 31 в
/// замере), и строгий отбор показывал бы одни решения первой инстанции. В
/// разделе ВС так считаются только акты с арбитражным номером. Показываются с
/// примечанием: среди них бывают споры с органами власти.
fn unlabelled_commercial(proceeding: Option<Proceeding>, card: &Card) -> bool {
    let commercial = || {
        card.case_number.as_deref().is_some_and(|n| {
            let mut c = n.chars();
            c.next() == Some('А') && c.next().is_some_and(|c| c.is_ascii_digit())
        })
    };
    proceeding == Some(Proceeding::Civil)
        && card.category.is_none()
        && match card.section {
            Section::Arbitral => true,
            Section::Vsrf => commercial(),
            Section::Regular | Section::Magistrate | Section::Law => false,
        }
}

/// Категория карточки для счёта отсеянных.
fn category_label(c: &Card) -> String {
    c.category
        .as_deref()
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "без категории".to_string())
}

async fn fetch_page(
    upstream: &Arc<dyn Upstream>,
    section: Section,
    listing: &Listing,
    page: u32,
) -> Result<SearchPage, UpstreamError> {
    match listing {
        Listing::Search(q) => {
            upstream
                .search(
                    &SearchRequest::new(section, q.clone(), page),
                    Priority::Interactive,
                )
                .await
        }
        Listing::Judge(j) => upstream.judge_page(j, page, Priority::Interactive).await,
    }
}

/// Листает страницы раздела строго по порядку, пока не набрано `enough`
/// карточек (на странице — не больше `want`), выдача не кончилась, не исчерпан предел страниц или не
/// наступил срок. Страница по ослабленному запросу останавливает листание:
/// её карточки — не результат. Карточки, отсеянные по виду производства, и
/// акты серий в `want` не входят: вместо них листание берёт следующие.
pub(crate) async fn collect_pages(
    upstream: Arc<dyn Upstream>,
    spec: CollectSpec,
    clock: Clock,
    stop_new: bool,
) -> Collected {
    let section = spec.section;
    let mut out = Collected {
        section,
        cards: Vec::new(),
        twins: Vec::new(),
        scanned: 0,
        unlabelled: 0,
        rejected: BTreeMap::new(),
        first: None,
        relaxed: false,
        relaxed_cards: Vec::new(),
        next: None,
        error: None,
        timed_out: false,
        stopped: false,
        pages_requested: 0,
        gaps: Vec::new(),
    };
    let mut pos = spec.start;
    let mut exhausted = false;
    // Признаки взятых карточек, в том же порядке, что `out.cards`.
    let mut keys: Vec<Option<SeriesKey>> = Vec::new();
    // Сколько страниц сверх `max_pages` разрешено за пройденные пустые.
    let mut extra = 0u32;
    loop {
        let allowed = spec.max_pages.saturating_add(extra);
        if out.cards.len() >= spec.want.min(spec.enough) || out.pages_requested >= allowed {
            break;
        }
        if pos.page > MAX_PAGE {
            exhausted = true;
            break;
        }
        if stop_new && Instant::now() >= clock.stop {
            out.stopped = true;
            if out.first.is_none() {
                out.error = Some(section_timeout(section, &clock));
            }
            break;
        }
        out.pages_requested += 1;
        let fetched = tokio::time::timeout_at(
            clock.hard,
            fetch_page(&upstream, section, &spec.listing, pos.page),
        )
        .await;
        let page = match fetched {
            Err(_) => {
                out.timed_out = true;
                out.error = Some(section_timeout(section, &clock));
                break;
            }
            Ok(Err(e)) => {
                out.error = Some(ToolError::from(e));
                break;
            }
            Ok(Ok(page)) => page,
        };
        // Ослабленная выдача указывает на отсутствие точных совпадений
        // только в самом начале поиска. На продолжении она противоречит
        // предыдущим страницам, в том числе полученным до передачи cursor.
        if page.relaxed_fallback && pos != Pos::FIRST {
            out.error = Some(ToolError::new(
                ErrorCode::UpstreamUnavailable,
                format!(
                    "На странице {} sudact вернул выдачу по ослабленному запросу. Продолжение точной выдачи недоступно.",
                    pos.page
                ),
            )
            .with_action("Повторите поиск без cursor или уточните запрос."));
            exhausted = true;
            break;
        }
        if out.first.is_none() {
            out.first = Some(PageMeta {
                total: page.total,
                path: page.path,
            });
        }
        if page.relaxed_fallback {
            out.relaxed = true;
            out.relaxed_cards = page.cards.into_iter().take(RELAXED_PREVIEW).collect();
            exhausted = true;
            break;
        }
        if page.is_gap() {
            out.gaps.push(pos.page);
            let granted = extra < spec.gap_pages
                && spec
                    .gap_pool
                    .as_ref()
                    .is_none_or(|pool| pool.try_acquire().map(|page| page.forget()).is_ok());
            extra += u32::from(granted);
        }
        let avail = page.cards.len();
        let skip = usize::try_from(pos.skip).unwrap_or(usize::MAX).min(avail);
        // Сколько карточек страницы разобрано, считая пропущенные по позиции.
        let mut used = skip;
        for card in page.cards.into_iter().skip(skip) {
            let unlabelled = unlabelled_commercial(spec.proceeding, &card);
            if let Some(p) = spec.proceeding
                && !unlabelled
                && !p.fits(&card)
            {
                *out.rejected.entry(category_label(&card)).or_default() += 1;
            } else {
                let key = if spec.collapse {
                    SeriesKey::of(&card)
                } else {
                    None
                };
                let lead = key.as_ref().and_then(|k| {
                    keys.iter()
                        .position(|l| l.as_ref().is_some_and(|l| l.same_series(k)))
                });
                match lead {
                    Some(i) => out.twins.push((i, card)),
                    // Место для новой карточки кончилось: она остаётся следующему вызову.
                    None if out.cards.len() >= spec.want => break,
                    None => {
                        keys.push(key);
                        out.unlabelled += u32::from(unlabelled);
                        out.cards.push(card);
                    }
                }
            }
            used += 1;
            out.scanned = out.scanned.saturating_add(1);
        }
        if used < avail {
            pos.skip = u32::try_from(used).unwrap_or(u32::MAX);
        } else if page.has_next {
            pos = Pos {
                page: pos.page.saturating_add(1),
                skip: 0,
            };
        } else {
            exhausted = true;
            break;
        }
    }
    // Раздел, листание которого оборвал сбой или срок (в том числе на первой
    // странице), остаётся в продолжении со своей позиции: `None` — только
    // когда сайт сам показал конец выдачи.
    out.next = if exhausted || pos.page > MAX_PAGE {
        None
    } else {
        Some(pos)
    };
    out
}

/// Признак сбоя фильтра дат: больше половины дат в заголовках карточек вне
/// окна с учётом того, что дата заголовка обычно позже даты акта
/// (`domain::dates::title_dates_suspect`).
pub(crate) fn date_suspect(cards: &[Card], dates: &DateRange) -> bool {
    crate::domain::dates::title_dates_suspect(
        dates.from,
        dates.to,
        cards.iter().filter_map(|c| c.title_date),
    )
}

/// Нормализация названия суда для сравнения: нижний регистр, «ё» → «е»,
/// знаки препинания → пробел, пробелы схлопнуты.
pub(crate) fn norm_name(s: &str) -> String {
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

/// Все слова `needle` входят в `hay` (после нормализации).
pub(crate) fn contains_words(hay: &str, needle: &str) -> bool {
    let hay = norm_name(hay);
    let words: Vec<String> = norm_name(needle)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    !words.is_empty() && words.iter().all(|w| hay.contains(w.as_str()))
}

/// Подсказка о соседнем источнике по выдаче поиска (casuslegal-synergy.md, 4.3):
/// арбитражный акт с номером дела — кассация округа по этому делу; иначе
/// преобладающая категория актов общей юрисдикции — корпус CasusLegal.
pub(crate) fn search_companion(
    profile: Profile,
    cards: &[&Card],
    query: Option<&str>,
) -> Option<CompanionHint> {
    if profile != Profile::Casuslegal {
        return None;
    }
    if let Some(n) = cards
        .iter()
        .filter(|c| c.section == Section::Arbitral)
        .find_map(|c| c.case_number.as_deref())
    {
        return Some(CompanionHint {
            why: "кассация по этому делу и позиция округа".into(),
            tool: "okrug_search_practice".into(),
            arguments: serde_json::json!({ "query": n }),
        });
    }
    let query = query.map(str::trim).filter(|q| !q.is_empty())?;
    let (mut criminal, mut admin, mut civil) = (0usize, 0usize, 0usize);
    for c in cards
        .iter()
        .filter(|c| matches!(c.section, Section::Regular | Section::Magistrate))
    {
        let cat = c.category.as_deref().map(norm_name).unwrap_or_default();
        if cat.starts_with("уголовн") {
            criminal += 1;
        } else if cat.starts_with("административное") {
            admin += 1;
        } else if cat.starts_with("гражданск") {
            civil += 1;
        }
    }
    let best = criminal.max(admin).max(civil);
    if best == 0 {
        return None;
    }
    let (corpus, why) = if criminal == best {
        (
            "kud",
            "квалификация и наказание: позиция ВС по уголовным делам",
        )
    } else if admin == best {
        ("kas", "позиция ВС по административным делам (КАС РФ)")
    } else {
        ("main", "рамка от ВС: Пленумы и практика СКГД")
    };
    Some(CompanionHint {
        why: why.into(),
        tool: "casuslegal_search_practice".into(),
        arguments: serde_json::json!({ "query": query, "corpus": corpus }),
    })
}

/// Сообщение-сводка ошибки для примечаний: код и текст одной строкой.
pub(crate) fn brief(e: &ToolError) -> String {
    let msg = e.message.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{} — {}", e.code.as_str(), ellipsize(&msg, 160))
}

/// Имена параметров фильтров для сообщений.
pub(crate) fn params(fs: &[FilterKind]) -> String {
    fs.iter()
        .map(|f| f.tool_param())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    #[test]
    fn canonical_article_shape() {
        assert!(looks_canonical_article(
            "Статья 333. Уменьшение неустойки(ГК РФ)"
        ));
        assert!(looks_canonical_article(
            "Статья 14.1. Осуществление деятельности (КоАП РФ)"
        ));
        assert!(!looks_canonical_article("333 ГК"));
        assert!(!looks_canonical_article("ст. 159 УК РФ"));
        assert!(!looks_canonical_article("Статья 333 ГК РФ"));
    }

    #[test]
    fn snippets_are_trimmed_to_300() {
        let s = "ж".repeat(700);
        let t = trim_snippet(&s);
        assert_eq!(t.chars().count(), SNIPPET_CHARS);
        assert!(t.ends_with('…'));
        assert_eq!(trim_snippet("коротко"), "коротко");
    }

    fn plan(sections: &[Section]) -> ScopePlan {
        ScopePlan {
            sections: sections.to_vec(),
            skipped: Vec::new(),
        }
    }

    fn area(a: &str) -> RawFilters {
        RawFilters {
            area: Some(a.into()),
            ..Default::default()
        }
    }

    #[test]
    fn area_code_with_different_meanings_is_rejected() {
        let dicts = Dicts::embedded();
        let all = [Section::Regular, Section::Magistrate, Section::Arbitral];
        let mut p = plan(&all);
        let e = resolve_sections(&mut p, &area("1027"), dicts).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument);
        assert!(
            e.message
                .contains("regular — «Еврейская автономная область»")
        );
        assert!(e.message.contains("arbitral — «Московский судебный округ»"));
        assert_eq!(
            e.suggestions,
            vec![
                "Еврейская автономная область".to_string(),
                "Московский судебный округ".to_string()
            ]
        );
        // в одном разделе код однозначен
        let mut p = plan(&[Section::Arbitral]);
        let q = resolve_sections(&mut p, &area("1027"), dicts).unwrap();
        assert_eq!(q[0].1.area.as_deref(), Some("1027"));
    }

    #[test]
    fn area_names_and_unique_codes_work_across_sections() {
        let dicts = Dicts::embedded();
        let all = [Section::Regular, Section::Magistrate, Section::Arbitral];
        // название ищется в справочнике каждого раздела
        let mut p = plan(&all);
        let q = resolve_sections(&mut p, &area("Еврейская автономная область"), dicts).unwrap();
        assert_eq!(p.sections, vec![Section::Regular, Section::Magistrate]);
        assert_eq!(q[0].1.area.as_deref(), Some("1027"));
        assert!(q[1].1.area.is_some());
        // код только одного раздела: остальные пропущены, как и прежде
        let mut p = plan(&all);
        let q = resolve_sections(&mut p, &area("1011"), dicts).unwrap();
        assert_eq!(p.sections, vec![Section::Regular]);
        assert_eq!(q[0].1.area.as_deref(), Some("1011"));
        assert_eq!(p.skipped.len(), 2);
    }

    #[test]
    fn scope_respects_profile() {
        assert_eq!(
            scope_sections(None, Profile::Casuslegal),
            vec![Section::Regular, Section::Magistrate, Section::Arbitral]
        );
        assert_eq!(scope_sections(None, Profile::None).len(), 4);
        assert_eq!(
            scope_sections(Some(Scope::Vsrf), Profile::Casuslegal),
            vec![Section::Vsrf]
        );
    }

    #[test]
    fn date_window_slack() {
        let d = |y, m, dd| NaiveDate::from_ymd_opt(y, m, dd);
        let card = |date| Card {
            doc_id: crate::domain::DocId::parse("AAAAAAAA").unwrap(),
            section: Section::Regular,
            sudact_title: String::new(),
            court: None,
            court_canonical: None,
            category: None,
            dispute: None,
            case_number: None,
            url: String::new(),
            snippet: String::new(),
            law_part: None,
            title_date: date,
        };
        let w = DateRange {
            from: d(2026, 9, 1),
            to: d(2026, 9, 30),
        };
        assert!(!date_suspect(&[card(d(2026, 9, 15))], &w));
        // Дата заголовка позже окна — обычное отставание от даты акта.
        assert!(!date_suspect(&[card(d(2026, 10, 8))], &w));
        assert!(!date_suspect(&[card(d(2026, 12, 20))], &w));
        // Сильно позже окна или раньше него — подозрение.
        assert!(date_suspect(&[card(d(2027, 6, 1))], &w));
        assert!(!date_suspect(&[card(d(2026, 8, 25))], &w));
        assert!(date_suspect(&[card(d(2026, 5, 1))], &w));
        // Большинство в окне — не подозрение.
        assert!(!date_suspect(
            &[
                card(d(2026, 5, 1)),
                card(d(2026, 9, 2)),
                card(d(2026, 9, 3))
            ],
            &w
        ));
        assert!(!date_suspect(&[card(None)], &w));
        assert!(!date_suspect(&[card(d(2020, 1, 1))], &DateRange::default()));
    }

    #[test]
    fn court_names() {
        assert!(contains_words(
            "Никулинский районный суд (Город Москва)",
            "никулинский  суд"
        ));
        assert!(!contains_words("Никулинский районный суд", "Тверской"));
        assert!(!contains_words("что угодно", "  "));
    }
}
