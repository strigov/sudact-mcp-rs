//! Проверка параметров `sudact_sample_start` и номер задания.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::SamplerConfig;
use crate::api::{SampleMode, SampleQueryEcho, SampleStartInput};
use crate::domain::article::{not_found_action, part_note};
use crate::domain::court_name::{COURT_NOT_FOUND_ACTION, CourtPick};
use crate::domain::dates::iso_date;
use crate::domain::{
    Dicts, ErrorCode, FilterKind, RawFilters, Section, SiteQuery, ToolError, resolve_filters,
};
use crate::upstream::{Upstream, article_options, exact_court};

/// Параметры задания после проверки: всё, что нужно, чтобы собрать выборку
/// и продолжить её после перезапуска. Хранятся в `jobs.params_json` и
/// удаляются вместе с заданием.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct JobParams {
    pub section: Section,
    /// Запрос раздела: коды регионов и инстанций, статья в каноническом виде.
    pub query: SiteQuery,
    pub n: u32,
    /// Режим, который запросила модель (`auto` разрешается после разведки).
    pub mode: SampleMode,
    pub seed: u64,
    pub with_texts: bool,
    /// Бюджет запросов задания, зафиксированный при запуске.
    pub budget: u32,
    /// Дата запуска: от неё считаются окна лет; не меняется при продолжении.
    pub today: NaiveDate,
    /// Параметры, как они ушли на сайт, — для отчёта.
    pub echo: SampleQueryEcho,
}

impl JobParams {
    /// Номер задания: первые 16 шестнадцатеричных знаков SHA-256 от
    /// канонического JSON `{section, query, n, mode, seed, with_texts}`.
    pub(crate) fn job_id(&self) -> String {
        #[derive(Serialize)]
        struct Key<'a> {
            section: Section,
            query: &'a SiteQuery,
            n: u32,
            mode: SampleMode,
            seed: u64,
            with_texts: bool,
        }
        let json = serde_json::to_string(&Key {
            section: self.section,
            query: &self.query,
            n: self.n,
            mode: self.mode,
            seed: self.seed,
            with_texts: self.with_texts,
        })
        .unwrap_or_default();
        let mut id = hex::encode(Sha256::digest(json.as_bytes()));
        id.truncate(16);
        id
    }

    /// Режим, который будет применён: `auto` — случайные страницы.
    pub(crate) fn resolved_mode(&self) -> SampleMode {
        match self.mode {
            SampleMode::Auto => SampleMode::RandomPages,
            m => m,
        }
    }

    /// Режим с полным листанием частей.
    pub(crate) fn full_listing(&self) -> bool {
        matches!(
            self.resolved_mode(),
            SampleMode::Random | SampleMode::Stratified | SampleMode::ByRegion
        )
    }
}

/// Проверенный ввод `sudact_sample_start`.
pub(crate) struct Validated {
    pub params: JobParams,
    pub dry_run: bool,
    pub fresh: bool,
    pub notes: Vec<String>,
}

fn set(o: &Option<String>) -> bool {
    o.as_deref().is_some_and(|s| !s.trim().is_empty())
}

/// Похоже ли значение на канонический вид автодополнения:
/// «Статья 333. Уменьшение неустойки(ГК РФ)».
fn looks_canonical(a: &str) -> bool {
    a.starts_with("Статья ") && a.contains('(') && a.ends_with(')')
}

/// Канонический вид статьи через автодополнение сайта.
async fn canonical_article(
    upstream: &dyn Upstream,
    section: Section,
    article: &str,
) -> Result<String, ToolError> {
    if looks_canonical(article) {
        return Ok(article.to_string());
    }
    let variants = article_options(upstream, section, article).await?;
    if variants.iter().any(|v| v == article) {
        return Ok(article.to_string());
    }
    match variants.len() {
        0 => Err(ToolError::new(
            ErrorCode::UnknownFilterValue,
            format!("article: статья «{article}» не найдена в автодополнении sudact."),
        )
        .with_action(not_found_action(article))),
        1 => Ok(variants.into_iter().next().unwrap_or_default()),
        _ => Err(ToolError::invalid(format!(
            "article: «{article}» соответствует нескольким статьям; выборка по неоднозначной статье не собирается."
        ))
        .with_action("Повторите с одним из вариантов в article.")
        .with_suggestions(variants.into_iter().take(10).collect())),
    }
}

/// Точное название суда через автодополнение сайта: другое сайт отклонит.
/// У задания один раздел, поэтому неоднозначность — ошибка со списком.
async fn canonical_court(
    upstream: &dyn Upstream,
    section: Section,
    court: &str,
) -> Result<String, ToolError> {
    match exact_court(upstream, section, court).await? {
        CourtPick::Found(name) => Ok(name),
        CourtPick::NotFound => Err(ToolError::new(
            ErrorCode::UnknownFilterValue,
            format!("court: суд «{court}» не найден в автодополнении sudact (раздел {section})."),
        )
        .with_action(COURT_NOT_FOUND_ACTION)),
        CourtPick::Ambiguous(variants) => Err(ToolError::new(
            ErrorCode::UnknownFilterValue,
            format!(
                "court: «{court}» подходит к нескольким судам sudact; выборка по неоднозначному суду не собирается."
            ),
        )
        .with_action("Повторите с одним из вариантов в court без изменений.")
        .with_suggestions(variants)),
    }
}

fn area_name(dicts: &Dicts, section: Section, code: &str) -> String {
    dicts
        .section(section)
        .area
        .iter()
        .find(|e| e.code == code)
        .map(|e| format!("{} (код {code})", e.name))
        .unwrap_or_else(|| code.to_string())
}

fn instance_name(dicts: &Dicts, section: Section, code: &str) -> String {
    dicts
        .section(section)
        .instance
        .iter()
        .find(|e| e.code == code)
        .map(|e| format!("{} (код {code})", e.name))
        .unwrap_or_else(|| code.to_string())
}

/// Параметры запроса, как они ушли на сайт (регион и инстанция — с названием).
pub(crate) fn echo(q: &SiteQuery, section: Section, dicts: &Dicts) -> SampleQueryEcho {
    SampleQueryEcho {
        query: q.text.clone(),
        article: q.article.clone(),
        date_from: q.date_from.map(iso_date),
        date_to: q.date_to.map(iso_date),
        area: q.area.as_deref().map(|c| area_name(dicts, section, c)),
        court: q.court.clone(),
        judge: q.judge.clone(),
        instance: q
            .instance
            .as_deref()
            .map(|c| instance_name(dicts, section, c)),
    }
}

/// Проверяет ввод и приводит фильтры к запросу раздела. Статья приводится к
/// каноническому виду через автодополнение сайта (один запрос).
pub(crate) async fn validate(
    input: SampleStartInput,
    cfg: &SamplerConfig,
    dicts: &Dicts,
    upstream: &dyn Upstream,
    today: NaiveDate,
    daily_remaining: u32,
) -> Result<Validated, ToolError> {
    let section = input.section;
    if !Section::PRACTICE.contains(&section) {
        return Err(ToolError::invalid(format!(
            "Раздел {section} не подходит для выборки: выборка собирается из практики."
        ))
        .with_action("Укажите section: regular, magistrate, arbitral или vsrf."));
    }
    let n = input.n.unwrap_or(cfg.default_n);
    if n == 0 || n > cfg.max_n {
        return Err(ToolError::invalid(format!(
            "n = {n}: размер выборки должен быть от 1 до {}.",
            cfg.max_n
        ))
        .with_action(format!("Укажите n от 1 до {}.", cfg.max_n)));
    }
    if !(set(&input.query)
        || set(&input.article)
        || set(&input.court)
        || set(&input.judge)
        || set(&input.area))
    {
        return Err(ToolError::invalid(
            "Не задан ни один из параметров query, article, court, judge, area: выборка шла бы по всему разделу.",
        )
        .with_action("Задайте текст запроса, статью, суд, судью или регион."));
    }
    if input.max_requests == Some(0) {
        return Err(ToolError::invalid("max_requests = 0: бюджет задания пуст.")
            .with_action("Укажите max_requests не меньше 1 или не указывайте его."));
    }
    let raw = RawFilters {
        query: input.query.clone(),
        case_number: None,
        article: input.article.clone(),
        date_from: input.date_from.clone(),
        date_to: input.date_to.clone(),
        area: input.area.clone(),
        court: input.court.clone(),
        judge: input.judge.clone(),
        instance: input.instance.clone(),
    };
    let unsupported = raw.unsupported_in(section);
    if !unsupported.is_empty() {
        let names: Vec<&str> = unsupported.iter().map(|f| f.tool_param()).collect();
        return Err(ToolError::invalid(format!(
            "Раздел {section} не поддерживает фильтр(ы): {}. Задание собирается по одному разделу, и неподдержанный фильтр нельзя молча отбросить.",
            names.join(", ")
        ))
        .with_action("Уберите эти фильтры или выберите раздел, который их поддерживает."));
    }
    let mut query = resolve_filters(section, &raw, dicts)?;
    let article_note = query.article.as_deref().and_then(part_note);
    if let Some(a) = query.article.clone() {
        query.article = Some(canonical_article(upstream, section, &a).await?);
    }
    let mut court_note = None;
    if let Some(c) = query.court.clone() {
        let exact = canonical_court(upstream, section, &c).await?;
        if exact != c {
            court_note = Some(format!(
                "court: «{c}» заменено точным названием sudact «{exact}»."
            ));
        }
        query.court = Some(exact);
    }
    debug_assert!(query.unsupported_in(section).is_empty());
    debug_assert!(!query.filters_set().contains(&FilterKind::CaseNumber));

    let requested = input.max_requests.unwrap_or(u32::MAX);
    let owner = cfg.job_max_requests.min(requested);
    let budget = owner.min(daily_remaining);
    let mut notes: Vec<String> = court_note.into_iter().chain(article_note).collect();
    let daily_limited = daily_remaining < owner;
    if daily_limited {
        notes.push(format!(
            "Бюджет задания урезан суточным потолком сервера: на сегодня осталось {daily_remaining} запросов."
        ));
    }
    if input.max_requests.is_some_and(|m| m > cfg.job_max_requests) {
        notes.push(format!(
            "max_requests больше предела сервера: действует предел {} запросов на задание.",
            cfg.job_max_requests
        ));
    }
    let echo = echo(&query, section, dicts);
    Ok(Validated {
        params: JobParams {
            section,
            query,
            n,
            mode: input.mode.unwrap_or_default(),
            seed: input.seed.unwrap_or(1),
            with_texts: input.with_texts.unwrap_or(true),
            budget,
            today,
            echo,
        },
        dry_run: input.dry_run.unwrap_or(false),
        fresh: input.fresh.unwrap_or(false),
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> JobParams {
        JobParams {
            section: Section::Regular,
            query: SiteQuery {
                text: Some("неустойка".into()),
                ..Default::default()
            },
            n: 50,
            mode: SampleMode::Auto,
            seed: 1,
            with_texts: true,
            budget: 300,
            today: NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            echo: SampleQueryEcho::default(),
        }
    }

    #[test]
    fn job_id_depends_on_identity_only() {
        let a = params();
        let id = a.job_id();
        assert_eq!(id.len(), 16);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        let mut b = a.clone();
        b.budget = 10;
        b.today = NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();
        assert_eq!(b.job_id(), id);
        let mut c = a.clone();
        c.seed = 2;
        assert_ne!(c.job_id(), id);
        let mut d = a.clone();
        d.with_texts = false;
        assert_ne!(d.job_id(), id);
    }

    #[test]
    fn canonical_article_shape() {
        assert!(looks_canonical("Статья 333. Уменьшение неустойки(ГК РФ)"));
        assert!(!looks_canonical("333 ГК"));
    }
}
