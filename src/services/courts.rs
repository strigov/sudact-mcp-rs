//! `sudact_find_court` и `sudact_list_filters` (architecture.md, 7, 8.6).
//!
//! Подбор суда: сначала автодополнение судов sudact (`/autocomplete/<раздел>/court/`)
//! — фильтр сайт принимает только в этом виде; затем накопленный справочник;
//! если автодополнение ничего не дало и совпадений мало — по одной странице
//! выдачи sudact в каждом разделе (как в оригинале: поиск по названию и сбор
//! названий судов из карточек). Названия из карточек у арбитража другие («Семнадцатый
//! арбитражный апелляционный суд (17 ААС)» вместо «17 ААС (Семнадцатый …)»),
//! но `sudact_search` приводит их к виду сайта сам.

use std::sync::Arc;

use futures::future::join_all;
use tokio_util::sync::CancellationToken;

use super::Inner;
use super::common::{
    Clock, CollectSpec, Collected, Listing, Pos, brief, check_area_code, clean, collect_pages,
    contains_words, norm_name, section_timeout, shown, with_cancel,
};
use crate::api::{
    CourtCandidate, CourtSource, FilterInfo, FindCourtInput, FindCourtOutput, ListFiltersInput,
    ListFiltersOutput,
};
use crate::domain::court_name::{
    CourtPick, court_fits_section, court_terms, court_without_place, pick_by_words, same_court,
};
use crate::domain::{
    Dicts, EntityKind, EntityRef, FilterKind, RawFilters, Section, ToolError, resolve_filters,
};
use crate::store::CourtSighting;

/// Записей справочника за вызов.
const DIRECTORY_LIMIT: usize = 20;

/// Если в справочнике меньше — подбор идёт и по сайту.
const ENOUGH: usize = 3;

/// Предел списка в ответе.
const MAX_COURTS: usize = 30;

/// Разделы с фильтром суда, если раздел не задан.
const COURT_SECTIONS: [Section; 3] = [Section::Regular, Section::Arbitral, Section::Magistrate];

pub(super) async fn find_court(
    inner: &Arc<Inner>,
    input: FindCourtInput,
    cancel: CancellationToken,
) -> Result<FindCourtOutput, ToolError> {
    let clock = Clock::start(inner.cfg.deadline);
    with_cancel(&cancel, find(inner.clone(), input, clock)).await
}

fn court_url(section: Section, id: &Option<crate::domain::EntityId>) -> Option<String> {
    id.as_ref().map(|id| {
        EntityRef {
            section,
            kind: EntityKind::Court,
            id: id.clone(),
        }
        .url()
    })
}

async fn find(
    inner: Arc<Inner>,
    input: FindCourtInput,
    clock: Clock,
) -> Result<FindCourtOutput, ToolError> {
    let name = clean(&Some(input.name.clone()))
        .filter(|n| !norm_name(n).is_empty())
        .ok_or_else(|| {
            ToolError::invalid("name: пустое название суда.").with_action(
                "Передайте часть названия: «Никулинский», «Арбитражный суд Свердловской».",
            )
        })?;
    if let Some(s) = input.section
        && !s.supports(FilterKind::Court)
    {
        return Err(ToolError::invalid(format!(
            "У раздела {s} нет фильтра суда: подбирать название незачем."
        ))
        .with_action("Задайте section: regular, magistrate или arbitral."));
    }
    // Без раздела выдача опрашивается в каждом разделе с одним и тем же
    // регионом: код, который в справочниках разделов значит разное, отвергается
    // сразу, а не только когда дело дойдёт до сайта.
    check_area_code(
        &sections(input.section),
        &RawFilters {
            area: input.area.clone(),
            ..Default::default()
        },
        &inner.dicts,
    )
    .map_err(|e| e.with_action("Укажите регион названием или задайте section одним разделом."))?;
    let mut notes: Vec<String> = Vec::new();
    let mut courts: Vec<CourtCandidate> = Vec::new();
    autocomplete(&inner, input.section, &name, clock, &mut courts, &mut notes).await;
    // Примечания пока только о разделах, где автодополнение не ответило.
    let answered = notes.is_empty();
    let mut directory_read = true;
    match inner
        .store
        .find_courts(input.section, &name, DIRECTORY_LIMIT)
        .await
    {
        Ok(entries) => {
            for e in entries
                .into_iter()
                .filter(|e| e.section.supports(FilterKind::Court))
            {
                // Тот же суд из автодополнения: дополняется адресом и встречами.
                let key = norm_name(&e.name);
                if let Some(c) = courts.iter_mut().find(|c| {
                    c.section == e.section
                        && (norm_name(&c.name) == key || same_court(&c.name, &e.name))
                }) {
                    if c.court_id.is_none() {
                        c.url = court_url(e.section, &e.court_id);
                        c.court_id = e.court_id;
                    }
                    c.seen = c.seen.max(e.seen);
                    continue;
                }
                courts.push(CourtCandidate {
                    section: e.section,
                    url: court_url(e.section, &e.court_id),
                    name: e.name,
                    court_id: e.court_id,
                    seen: e.seen,
                    from: CourtSource::Directory,
                });
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "справочник судов не прочитан");
            directory_read = false;
            notes.push(
                "справочник судов сервера не прочитан; названия взяты только из выдачи sudact."
                    .to_string(),
            );
        }
    }

    // Автодополнение ответило во всех разделах — точное название уже есть, а
    // выдача его не уточнит: в карточках названия не в том виде, какой
    // принимает фильтр.
    let exact = answered
        && courts
            .iter()
            .any(|c| matches!(c.from, CourtSource::Autocomplete));
    if !exact && courts.len() < ENOUGH {
        site(&inner, &input, &name, clock, &mut courts, &mut notes).await?;
    }
    courts.truncate(MAX_COURTS);
    if courts.is_empty() {
        notes.push(if directory_read {
            "суд с такими словами в названии не встретился ни в автодополнении sudact, ни в справочнике сервера, ни в выдаче sudact; проверьте написание или передайте меньшую часть названия.".to_string()
        } else {
            // Справочник не прочитан: о нём ничего утверждать нельзя.
            "суд с такими словами в названии не встретился в выдаче sudact; справочник сервера не прочитан — повторите вызов позже или передайте меньшую часть названия.".to_string()
        });
    }
    Ok(FindCourtOutput {
        courts,
        notes,
        truncated: false,
    })
}

/// Варианты автодополнения судов в каждом разделе подбора. Сбой автодополнения
/// не прерывает подбор: остаются справочник и выдача.
async fn autocomplete(
    inner: &Arc<Inner>,
    section: Option<Section>,
    name: &str,
    clock: Clock,
    courts: &mut Vec<CourtCandidate>,
    notes: &mut Vec<String>,
) {
    let upstream = inner.upstream.as_ref();
    let asked_sections = sections(section)
        .into_iter()
        .filter(|s| section.is_some() || court_fits_section(name, *s));
    let asked = join_all(asked_sections.map(|s| async move {
        // `Ok(None)` — у источника нет автодополнения судов.
        let mut out: Result<Option<Vec<String>>, ToolError> = Ok(None);
        for term in court_terms(name) {
            out = match tokio::time::timeout_at(clock.stop, upstream.court_variants(s, &term)).await
            {
                Ok(r) => r.map_err(ToolError::from),
                Err(_) => Err(section_timeout(s, &clock)),
            };
            if !matches!(&out, Ok(Some(v)) if v.is_empty()) {
                break;
            }
        }
        // «Никулинский районный суд г. Москвы»: последняя попытка — без места,
        // с отбором по нему.
        if matches!(&out, Ok(Some(v)) if v.is_empty())
            && let Some(short) = court_without_place(name)
        {
            out = match tokio::time::timeout_at(clock.stop, upstream.court_variants(s, &short))
                .await
            {
                Ok(r) => r.map_err(ToolError::from).map(|v| {
                    v.map(|v| match pick_by_words(name, &v) {
                        CourtPick::Found(one) => vec![one],
                        CourtPick::Ambiguous(some) => some,
                        CourtPick::NotFound => Vec::new(),
                    })
                }),
                Err(_) => Err(section_timeout(s, &clock)),
            };
        }
        (s, out)
    }))
    .await;
    for (s, r) in asked {
        match r {
            Ok(None) => {}
            Ok(Some(variants)) => {
                for v in variants {
                    courts.push(CourtCandidate {
                        section: s,
                        name: v,
                        court_id: None,
                        url: None,
                        seen: 0,
                        from: CourtSource::Autocomplete,
                    });
                }
            }
            Err(e) => notes.push(format!(
                "раздел {s}: автодополнение судов sudact не ответило ({}); названия этого раздела — только из справочника и выдачи.",
                brief(&e)
            )),
        }
    }
}

/// Разделы подбора: заданный или все разделы с фильтром суда.
fn sections(section: Option<Section>) -> Vec<Section> {
    match section {
        Some(s) => vec![s],
        None => COURT_SECTIONS.to_vec(),
    }
}

/// Подбор по выдаче sudact: одна страница на раздел, запрос — название суда.
async fn site(
    inner: &Arc<Inner>,
    input: &FindCourtInput,
    name: &str,
    clock: Clock,
    courts: &mut Vec<CourtCandidate>,
    notes: &mut Vec<String>,
) -> Result<(), ToolError> {
    let area = clean(&input.area);
    let mut specs = Vec::new();
    let mut area_errors: Vec<(Section, ToolError)> = Vec::new();
    for s in sections(input.section)
        .into_iter()
        .filter(|s| input.section.is_some() || court_fits_section(name, *s))
    {
        let raw = RawFilters {
            query: Some(name.to_string()),
            area: area.clone(),
            ..Default::default()
        };
        match resolve_filters(s, &raw, &inner.dicts) {
            Ok(q) => specs.push(CollectSpec::plain(s, Listing::Search(q), Pos::FIRST, 10, 1)),
            Err(e) => area_errors.push((s, e)),
        }
    }
    if specs.is_empty()
        && let Some((_, e)) = area_errors.first()
    {
        return Err(e.clone());
    }
    for (s, _) in &area_errors {
        notes.push(format!(
            "раздел {s}: регион «{}» не найден в справочнике раздела; раздел не опрашивался.",
            shown(area.as_deref().unwrap_or_default())
        ));
    }
    let collected: Vec<Collected> = join_all(
        specs
            .into_iter()
            .map(|spec| collect_pages(inner.upstream.clone(), spec, clock, false)),
    )
    .await;

    let mut errors: Vec<(Section, ToolError)> = Vec::new();
    // (раздел, название, встреч в выдаче) в порядке первой встречи
    let mut found: Vec<(Section, String, u64)> = Vec::new();
    let mut sightings: Vec<(Section, CourtSighting)> = Vec::new();
    for c in collected {
        if let Some(e) = c.error {
            errors.push((c.section, e));
        }
        for card in &c.cards {
            let Some(cc) = card.court_canonical.as_deref() else {
                continue;
            };
            if !contains_words(cc, name) {
                continue;
            }
            sightings.push((c.section, CourtSighting::new(cc, None)));
            let key = norm_name(cc);
            match found
                .iter_mut()
                .find(|(s, n, _)| *s == c.section && norm_name(n) == key)
            {
                Some(f) => f.2 += 1,
                None => found.push((c.section, cc.to_string(), 1)),
            }
        }
    }
    if courts.is_empty()
        && found.is_empty()
        && let Some((_, e)) = errors.first()
    {
        // Сбой раздела нельзя выдать за «суд не найден»: суд мог быть именно
        // в разделе, который не ответил.
        return Err(e.clone());
    }
    for (s, e) in &errors {
        notes.push(format!(
            "раздел {s}: поиск на sudact не удался ({}); список может быть неполным.",
            brief(e)
        ));
    }
    // Рабочий источник сам записывает суды из каждой полученной страницы;
    // здесь — только для другого источника, чтобы не считать встречи дважды.
    if inner.source.is_none() {
        for s in COURT_SECTIONS
            .iter()
            .chain([Section::Vsrf, Section::Law].iter())
        {
            let part: Vec<CourtSighting> = sightings
                .iter()
                .filter(|(sec, _)| sec == s)
                .map(|(_, x)| x.clone())
                .collect();
            if part.is_empty() {
                continue;
            }
            if let Err(e) = inner.store.record_courts(*s, part).await {
                tracing::warn!(error = %e, section = s.as_str(), "справочник судов не обновлён");
            }
        }
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.2));
    for (s, n, count) in found {
        let key = norm_name(&n);
        if courts
            .iter()
            .any(|c| c.section == s && norm_name(&c.name) == key)
        {
            continue;
        }
        courts.push(CourtCandidate {
            section: s,
            name: n,
            court_id: None,
            url: None,
            seen: count,
            from: CourtSource::Site,
        });
    }
    Ok(())
}

/// Справочники раздела без обращений к сайту.
pub(super) fn list_filters(
    dicts: &Dicts,
    input: ListFiltersInput,
) -> Result<ListFiltersOutput, ToolError> {
    let s = input.section;
    let d = dicts.section(s);
    let filters = FilterKind::ALL
        .iter()
        .filter(|f| s.supports(**f))
        .map(|f| FilterInfo {
            param: f.tool_param().to_string(),
            has_values: match f {
                FilterKind::Area => !d.area.is_empty(),
                FilterKind::Instance => !d.instance.is_empty(),
                _ => false,
            },
        })
        .collect();
    Ok(ListFiltersOutput {
        section: s,
        filters,
        area: d.area,
        instance: d.instance,
        dicts_built_at: dicts.built_at.clone(),
    })
}
