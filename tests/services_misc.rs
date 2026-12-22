//! `sudact_find_court`, `sudact_list_filters`, `sudact_find_candidates`,
//! `sudact_status`, `sudact_guide` на подделке источника.

mod services_common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::FutureExt;
use services_common::*;
use sudact_mcp::api::{
    CanaryRecord, CourtSource, FindCandidatesInput, FindCourtInput, GuideInput, ListFiltersInput,
    Scope, SectionStatus,
};
use sudact_mcp::assets::Profile;
use sudact_mcp::domain::{Dicts, ErrorCode, PARSER_VERSION, SearchPage, Section, UpstreamError};
use sudact_mcp::services::{Services, ServicesConfig, ServicesDeps};
use sudact_mcp::store::CourtSighting;
use sudact_mcp::upstream::Upstream;

// ---------------------------------------------------------------- find_court

fn court_page(section: sudact_mcp::domain::Section, page_no: u32) -> SearchPage {
    let mut p = page(section, page_no, 3, 3, false);
    let courts = [
        "Никулинский районный суд (Город Москва)",
        "Никулинский районный суд (Город Москва)",
        "Тверской районный суд (Город Москва)",
    ];
    for (c, name) in p.cards.iter_mut().zip(courts) {
        c.court_canonical = Some(name.to_string());
        c.court = Some(format!("{name} - Гражданское"));
    }
    p
}

/// Автодополнение судов — первый источник: его названия сайт принимает в
/// фильтре; набралось достаточно — выдача не опрашивается.
#[tokio::test]
async fn find_court_autocomplete_first() {
    let fake = FakeUpstream::empty();
    let aas = [
        "7 ААС (Седьмой арбитражный апелляционный суд)",
        "9 ААС (Девятый арбитражный апелляционный суд)",
        "11 ААС (Одиннадцатый арбитражный апелляционный суд)",
    ];
    fake.with_courts(Section::Arbitral, "ААС", &aas);
    let svc = services(&fake, Profile::None);
    let out = svc
        .find_court(
            FindCourtInput {
                name: "ААС".into(),
                section: Some(Section::Arbitral),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap();
    let names: Vec<&str> = out.courts.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, aas.to_vec());
    assert!(
        out.courts
            .iter()
            .all(|c| c.from == CourtSource::Autocomplete)
    );
    assert!(fake.searches().is_empty(), "трёх вариантов достаточно");
}

/// Одного точного названия достаточно: полнотекстовый поиск его не уточнит.
/// Арбитражный суд спрашивается только в арбитражном разделе.
#[tokio::test]
async fn find_court_single_variant_needs_no_search() {
    let fake = FakeUpstream::empty();
    let name = "9 ААС (Девятый арбитражный апелляционный суд)";
    fake.with_courts(Section::Arbitral, "9 ААС", &[name]);
    let out = services(&fake, Profile::None)
        .find_court(
            FindCourtInput {
                name: "9ААС".into(),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.courts.len(), 1);
    assert_eq!(out.courts[0].name, name);
    assert!(fake.searches().is_empty(), "поиск по выдаче не нужен");
    assert_eq!(
        fake.court_calls(),
        vec![(Section::Arbitral, "9 ААС".to_string())]
    );
}

#[tokio::test]
async fn find_court_directory_then_site() {
    let fake = FakeUpstream::new(|r| {
        Ok(match r.section {
            Section::Regular => court_page(r.section, r.page),
            s => empty(s, r.page),
        })
    });
    let store = memory_store();
    let svc = services_with(&fake, config(Profile::None), store.clone());

    // Справочник пуст — подбор по выдаче.
    let out = svc
        .find_court(
            FindCourtInput {
                name: "никулинский".into(),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(
        fake.searched_sections(),
        vec![Section::Regular, Section::Magistrate, Section::Arbitral]
    );
    assert!(
        fake.searches()
            .iter()
            .all(|r| r.query.text.as_deref() == Some("никулинский") && r.page == 1)
    );
    assert_eq!(out.courts.len(), 1);
    let c = &out.courts[0];
    assert_eq!(c.name, "Никулинский районный суд (Город Москва)");
    assert_eq!(c.section, Section::Regular);
    assert_eq!(c.from, CourtSource::Site);
    assert_eq!(c.seen, 2);

    // Встречи записаны в справочник: следующий подбор находит суд там.
    let found = store
        .find_courts(Some(Section::Regular), "никулинский", 10)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    let out = svc
        .find_court(
            FindCourtInput {
                name: "Никулинский".into(),
                section: Some(Section::Regular),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.courts.len(), 1, "повтор из выдачи не дублируется");
    assert_eq!(out.courts[0].from, CourtSource::Directory);

    // В справочнике достаточно совпадений — на сайт не ходим.
    let fake = FakeUpstream::empty();
    let store = memory_store();
    store
        .record_courts(
            Section::Regular,
            vec![
                CourtSighting::new("Никулинский районный суд (Город Москва)", None),
                CourtSighting::new(
                    "Тверской районный суд (Город Москва)",
                    sudact_mcp::domain::EntityId::parse("I2RANpIcphUR"),
                ),
                CourtSighting::new("Московский городской суд (Город Москва)", None),
            ],
        )
        .await
        .unwrap();
    let svc = services_with(&fake, config(Profile::None), store);
    let out = svc
        .find_court(
            FindCourtInput {
                name: "Москва".into(),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap();
    assert!(fake.searches().is_empty());
    assert_eq!(out.courts.len(), 3);
    assert!(out.courts.iter().all(|c| c.from == CourtSource::Directory));
    let tver = out
        .courts
        .iter()
        .find(|c| c.name.starts_with("Тверской"))
        .unwrap();
    assert_eq!(
        tver.url.as_deref(),
        Some("https://sudact.ru/regular/court/I2RANpIcphUR/")
    );
}

#[tokio::test]
async fn find_court_validation_and_area() {
    let fake = FakeUpstream::empty();
    let svc = services(&fake, Profile::None);
    let e = svc
        .find_court(
            FindCourtInput {
                name: "Верховный".into(),
                section: Some(Section::Vsrf),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    let e = svc
        .find_court(
            FindCourtInput {
                name: "  ".into(),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);

    // Регион сужает выдачу; у арбитража регионов нет — раздел пропущен с примечанием.
    let out = svc
        .find_court(
            FindCourtInput {
                name: "Никулинский".into(),
                area: Some("Москва".into()),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(
        fake.searched_sections(),
        vec![Section::Regular, Section::Magistrate]
    );
    assert!(fake.searches().iter().all(|r| r.query.area.is_some()));
    assert!(out.notes.iter().any(|n| n.contains("раздел arbitral")));
    assert!(out.courts.is_empty());
    assert!(!out.notes.is_empty());

    // Сбой источника при пустом справочнике — ошибка, а не «судов нет».
    let fake = FakeUpstream::new(|_| Err(UpstreamError::Timeout("doc_ajax".into())));
    let e = services(&fake, Profile::None)
        .find_court(
            FindCourtInput {
                name: "Никулинский".into(),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::UpstreamTimeout);
}

#[tokio::test]
async fn find_court_area_code_with_different_meanings() {
    // 1027 у общей юрисдикции — Еврейская автономная область, у арбитража —
    // Московский судебный округ: без раздела арбитраж молча искал бы не там.
    let fake = FakeUpstream::empty();
    let svc = services(&fake, Profile::None);
    let e = svc
        .find_court(
            FindCourtInput {
                name: "Арбитражный суд".into(),
                area: Some("1027".into()),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(e.message.contains("arbitral — «Московский судебный округ»"));
    assert!(e.action.as_deref().unwrap_or_default().contains("section"));
    assert_eq!(
        e.suggestions,
        vec![
            "Еврейская автономная область".to_string(),
            "Московский судебный округ".to_string()
        ]
    );
    assert!(fake.searches().is_empty());

    // В одном разделе код однозначен.
    let out = svc
        .find_court(
            FindCourtInput {
                name: "Арбитражный суд".into(),
                area: Some("1027".into()),
                section: Some(Section::Arbitral),
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(fake.searched_sections(), vec![Section::Arbitral]);
    assert!(
        fake.searches()
            .iter()
            .all(|r| r.query.area.as_deref() == Some("1027"))
    );
    assert!(out.courts.is_empty());
}

#[tokio::test]
async fn find_court_partial_failure_is_not_not_found() {
    // Пусто в общей юрисдикции, сбой в арбитраже: суда могло не оказаться
    // именно из-за сбоя — это ошибка, а не «не найден, проверьте написание».
    let fake = FakeUpstream::new(|r| match r.section {
        Section::Arbitral => Err(UpstreamError::Unavailable {
            reason: "HTTP 502".into(),
            retry_after: None,
        }),
        s => Ok(empty(s, r.page)),
    });
    let e = services(&fake, Profile::None)
        .find_court(
            FindCourtInput {
                name: "Арбитражный суд Свердловской области".into(),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::UpstreamUnavailable);

    // Суд найден в рабочем разделе — список с примечанием о сбое другого.
    let fake = FakeUpstream::new(|r| match r.section {
        Section::Arbitral => Err(UpstreamError::Unavailable {
            reason: "HTTP 502".into(),
            retry_after: None,
        }),
        Section::Regular => Ok(court_page(r.section, r.page)),
        s => Ok(empty(s, r.page)),
    });
    let out = services(&fake, Profile::None)
        .find_court(
            FindCourtInput {
                name: "никулинский".into(),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.courts.len(), 1);
    assert!(out.notes.iter().any(|n| n.contains("раздел arbitral")));
    assert!(out.notes.iter().all(|n| !n.contains("проверьте написание")));
}

#[tokio::test]
async fn find_court_unread_directory_is_not_claimed_empty() {
    // Справочник не прочитан, выдача пуста: о справочнике ничего не утверждаем.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sudact.db");
    let store = sudact_mcp::store::Store::open(Some(&path), Default::default()).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE courts;")
        .unwrap();
    let fake = FakeUpstream::empty();
    let out = services_with(&fake, config(Profile::None), store)
        .find_court(
            FindCourtInput {
                name: "Никулинский".into(),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap();
    assert!(out.courts.is_empty());
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("справочник судов сервера не прочитан"))
    );
    assert!(
        out.notes
            .iter()
            .all(|n| !n.contains("ни в справочнике сервера")),
        "{:?}",
        out.notes
    );
}

// ---------------------------------------------------------------- list_filters

#[test]
fn list_filters_from_dicts() {
    let fake = FakeUpstream::empty();
    let svc = services(&fake, Profile::None);
    let reg = svc
        .list_filters(ListFiltersInput {
            section: Section::Regular,
        })
        .unwrap();
    let params: Vec<&str> = reg.filters.iter().map(|f| f.param.as_str()).collect();
    assert_eq!(
        params,
        vec![
            "query",
            "case_number",
            "article",
            "date_from",
            "date_to",
            "area",
            "court",
            "judge",
            "instance"
        ]
    );
    assert!(
        reg.filters
            .iter()
            .any(|f| f.param == "instance" && f.has_values)
    );
    assert!(
        reg.filters
            .iter()
            .any(|f| f.param == "area" && f.has_values)
    );
    assert!(
        !reg.filters
            .iter()
            .any(|f| f.param == "query" && f.has_values)
    );
    assert_eq!(reg.area.len(), 85);
    assert_eq!(reg.instance.len(), 5);
    assert_eq!(reg.dicts_built_at, Dicts::embedded().built_at);

    let arb = svc
        .list_filters(ListFiltersInput {
            section: Section::Arbitral,
        })
        .unwrap();
    assert!(!arb.filters.iter().any(|f| f.param == "instance"));
    assert_eq!(arb.area.len(), 10);
    assert!(arb.instance.is_empty());

    let vsrf = svc
        .list_filters(ListFiltersInput {
            section: Section::Vsrf,
        })
        .unwrap();
    assert!(
        !vsrf
            .filters
            .iter()
            .any(|f| f.param == "area" || f.param == "court")
    );
    assert!(vsrf.area.is_empty());
    assert!(fake.searches().is_empty());
}

// ---------------------------------------------------------------- find_candidates

fn cand_input(queries: &[&str]) -> FindCandidatesInput {
    FindCandidatesInput {
        queries: queries.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

#[tokio::test]
async fn candidates_merge_and_count_hits() {
    let fake = FakeUpstream::new(|r| {
        let ids: &[&str] = match r.query.text.as_deref() {
            Some("в иске отказать") => &["DocAaaa01", "DocBbbb02"],
            Some("отказать в удовлетворении") => &["DocBbbb02", "DocCccc03"],
            _ => &[],
        };
        let mut p = page(r.section, r.page, 0, ids.len() as u64, false);
        p.cards = ids
            .iter()
            .map(|d| card(r.section, d, &format!("Решение {d}"), &"ф".repeat(500)))
            .collect();
        Ok(p)
    });
    let out = services(&fake, Profile::None)
        .find_candidates(
            FindCandidatesInput {
                scope: Some(Scope::Regular),
                ..cand_input(&["в иске отказать", "отказать в удовлетворении"])
            },
            token(),
        )
        .await
        .unwrap();
    let ids: Vec<&str> = out
        .candidates
        .iter()
        .map(|c| c.card.doc_id.as_str())
        .collect();
    assert_eq!(ids, vec!["DocBbbb02", "DocAaaa01", "DocCccc03"]);
    assert_eq!(out.candidates[0].hit_count, 2);
    assert_eq!(out.candidates[0].matched_queries, vec![0, 1]);
    assert_eq!(out.candidates[1].matched_queries, vec![0]);
    assert_eq!(out.candidates[2].matched_queries, vec![1]);
    assert!(
        out.candidates
            .iter()
            .all(|c| c.card.snippet.chars().count() <= 300)
    );
    assert_eq!(out.per_query.len(), 2);
    assert_eq!(out.per_query[1].query, "отказать в удовлетворении");
    assert_eq!(out.per_query[0].sections[0].status, SectionStatus::Ok);
    assert_eq!(out.per_query[0].sections[0].total_found, Some(2));
    assert_eq!(out.requests_used, 2);
    assert_eq!(out.source, "sudact");
    assert_eq!(out.evidence, "raw_snippet");
}

#[tokio::test]
async fn candidates_skip_duplicate_queries_without_renumbering() {
    let fake = FakeUpstream::new(|r| Ok(paged(r, 1)));
    let out = services(&fake, Profile::None)
        .find_candidates(
            FindCandidatesInput {
                scope: Some(Scope::Regular),
                ..cand_input(&["в иске отказать", " В   Иске\tотказать ", "отказать в иске"])
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.requests_used, 2);
    assert_eq!(fake.searches().len(), 2);
    assert_eq!(
        fake.searches()[0].query.text.as_deref(),
        Some("в иске отказать")
    );
    assert_eq!(out.per_query.len(), 3);
    assert!(out.per_query[1].sections.is_empty());
    assert_eq!(out.per_query[2].index, 2);
    assert_eq!(out.candidates.len(), 1);
    assert_eq!(out.candidates[0].hit_count, 2);
    assert_eq!(out.candidates[0].matched_queries, vec![0, 2]);
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("[1]") && n.contains("[0]"))
    );
}

#[tokio::test]
async fn candidates_validate_every_query_before_autocomplete() {
    let fake = FakeUpstream::empty();
    let err = services(&fake, Profile::None)
        .find_candidates(
            FindCandidatesInput {
                article: Some("333 ГК".into()),
                ..cand_input(&["в иске отказать", &"я".repeat(301)])
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument);
    assert!(err.message.contains("[1]"));
    assert_eq!(fake.article_count(), 0);
    assert!(fake.searches().is_empty());
}

#[tokio::test]
async fn candidates_slow_section_does_not_hold_up_the_plan_or_change_tie_order() {
    let fake = FakeUpstream::new(|r| Ok(paged(r, 1)));
    fake.with_delay(Section::Regular, Duration::from_millis(50));
    let svc = services(&fake, Profile::Casuslegal);
    let mut call = Box::pin(svc.find_candidates(cand_input(&["иск", "отказ"]), token()));
    // Пока первая пара ждёт таймера, свободные места должны достаться второй формулировке.
    assert!(call.as_mut().now_or_never().is_none());
    assert!(
        fake.searches()
            .iter()
            .any(|r| r.query.text.as_deref() == Some("отказ"))
    );
    let out = call.await.unwrap();
    assert_eq!(out.requests_used, 6);
    assert_eq!(
        out.candidates
            .iter()
            .map(|c| c.card.section)
            .collect::<Vec<_>>(),
        vec![Section::Regular, Section::Magistrate, Section::Arbitral]
    );
    assert!(out.candidates.iter().all(|c| c.matched_queries == [0, 1]));
}

#[tokio::test]
async fn candidates_keep_exact_total_if_later_page_is_relaxed() {
    let fake = FakeUpstream::new(|r| {
        let mut p = paged(r, 23);
        p.relaxed_fallback = r.page == 2;
        Ok(p)
    });
    let out = services(&fake, Profile::None)
        .find_candidates(
            FindCandidatesInput {
                scope: Some(Scope::Regular),
                ..cand_input(&["отказать в иске"])
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.per_query[0].sections[0].total_found, Some(23));
    assert_eq!(out.candidates.len(), 10);
    assert!(out.notes.iter().any(|n| n.contains("ослабленн")));
    assert!(out.notes.iter().all(|n| !n.contains("не найдено")));
}

#[tokio::test]
async fn candidates_ignore_relaxed_and_isolate_errors() {
    let fake = FakeUpstream::new(|r| match r.query.text.as_deref() {
        Some("ослабленный") => Ok(fixture_page(
            Section::Regular,
            r.page,
            "doc_ajax_regular_date_filter_ignored.json",
        )),
        Some("сбой") => Err(UpstreamError::Unavailable {
            reason: "HTTP 502".into(),
            retry_after: None,
        }),
        _ => Ok(page(r.section, r.page, 2, 2, false)),
    });
    let svc = services(&fake, Profile::None);
    let out = svc
        .find_candidates(
            FindCandidatesInput {
                scope: Some(Scope::Regular),
                ..cand_input(&["ослабленный", "сбой", "обычный"])
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.candidates.len(), 2);
    assert_eq!(out.per_query[0].sections[0].status, SectionStatus::Empty);
    assert_eq!(out.per_query[0].sections[0].total_found, Some(0));
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("[0] regular") && n.contains("ослабленному"))
    );
    let failed = &out.per_query[1].sections[0];
    assert_eq!(failed.status, SectionStatus::Error);
    assert_eq!(
        failed.error.as_ref().unwrap().code,
        ErrorCode::UpstreamUnavailable
    );

    // Сбой у всех — ошибка вызова.
    let e = svc
        .find_candidates(
            FindCandidatesInput {
                scope: Some(Scope::Regular),
                ..cand_input(&["сбой"])
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::UpstreamUnavailable);
}

/// Законодательство — не практика: кандидатов там не ищут.
#[tokio::test]
async fn candidates_reject_law() {
    let fake = FakeUpstream::empty();
    let e = services(&fake, Profile::None)
        .find_candidates(
            FindCandidatesInput {
                scope: Some(Scope::Law),
                ..cand_input(&["неустойка"])
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(
        e.action
            .as_deref()
            .is_some_and(|a| a.contains("sudact_search scope=law"))
    );
    assert!(fake.searches().is_empty());
}

#[tokio::test]
async fn candidates_validation() {
    let fake = FakeUpstream::empty();
    let svc = services(&fake, Profile::None);
    for queries in [vec![], vec!["x"; 9], vec!["нормально", "  "]] {
        let e = svc
            .find_candidates(cand_input(&queries), token())
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument, "{queries:?}");
    }
    // Несколько вариантов статьи — ошибка со списком вариантов.
    fake.with_articles(&["Статья 1. А(ГК РФ)", "Статья 1. Б(УК РФ)"]);
    let e = svc
        .find_candidates(
            FindCandidatesInput {
                article: Some("1".into()),
                ..cand_input(&["оправдать"])
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownFilterValue);
    assert_eq!(e.suggestions.len(), 2);
    assert!(fake.searches().is_empty());
}

#[tokio::test]
async fn candidates_page_budget() {
    let fake = FakeUpstream::new(|r| Ok(paged(r, 100)));
    let queries = ["а1", "а2", "а3", "а4", "а5", "а6", "а7", "а8"];
    let out = services(&fake, Profile::Casuslegal)
        .find_candidates(cand_input(&queries), token())
        .await
        .unwrap();
    // 8 формулировок × 3 раздела × 2 страницы > 20: по одной странице, 20 пар из 24.
    assert_eq!(out.requests_used, 20);
    assert_eq!(fake.searches().len(), 20);
    assert!(fake.searches().iter().all(|r| r.page == 1));
    let not_run = out
        .notes
        .iter()
        .find(|n| n.contains("не опрошены"))
        .expect("примечание о неопрошенных");
    for lbl in [
        "[6] arbitral",
        "[7] regular",
        "[7] magistrate",
        "[7] arbitral",
    ] {
        assert!(not_run.contains(lbl), "{not_run}");
    }
    assert!(out.notes.iter().any(|n| n.contains("одна страница")));
    assert_eq!(out.per_query.len(), 8);
    assert_eq!(out.per_query[7].sections.len(), 0);

    // Небольшой план: две страницы на пару.
    let fake = FakeUpstream::new(|r| Ok(paged(r, 100)));
    let out = services(&fake, Profile::Casuslegal)
        .find_candidates(cand_input(&["а1"]), token())
        .await
        .unwrap();
    assert_eq!(out.requests_used, 6);
    assert_eq!(out.candidates.len(), 60);
}

#[tokio::test]
async fn candidates_stop_before_deadline() {
    let fake = FakeUpstream::new(|r| Ok(page(r.section, r.page, 1, 1, false)));
    fake.with_delay(Section::Regular, Duration::from_millis(700));
    let cfg = ServicesConfig {
        deadline: Duration::from_millis(1200),
        ..config(Profile::None)
    };
    let svc = services_with(&fake, cfg, memory_store());
    let queries = ["а1", "а2", "а3", "а4", "а5", "а6", "а7", "а8"];
    let started = Instant::now();
    let out = svc
        .find_candidates(
            FindCandidatesInput {
                scope: Some(Scope::Regular),
                ..cand_input(&queries)
            },
            token(),
        )
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(3));
    let note = out
        .notes
        .iter()
        .find(|n| n.contains("из-за срока ответа"))
        .expect("примечание о неопрошенном");
    assert!(note.contains("[7] regular"), "{note}");
    // Первые формулировки успели.
    assert_eq!(out.per_query[0].sections[0].status, SectionStatus::Ok);
    assert!(!out.candidates.is_empty());
}

// ---------------------------------------------------------------- status, guide

#[tokio::test]
async fn status_without_network() {
    let fake = FakeUpstream::empty();
    let store = memory_store();
    let canary = CanaryRecord {
        at: "2026-12-01T03:00:00Z".into(),
        ok: true,
        search: "ok".into(),
        decision: "ok".into(),
        parser_version: PARSER_VERSION,
    };
    store
        .set_meta("canary", &serde_json::to_string(&canary).unwrap())
        .await
        .unwrap();
    let upstream: Arc<dyn Upstream> = fake.clone();
    let svc = Services::new(ServicesDeps {
        cfg: ServicesConfig {
            profile: Profile::Casuslegal,
            tools: vec!["sudact_search".into(), "sudact_status".into()],
            deadline: Duration::from_secs(60),
            ..ServicesConfig::default()
        },
        upstream,
        source: None,
        store: store.clone(),
        dicts: Arc::new(Dicts::embedded().clone()),
        jobs_summary: Some(Arc::new(|| {
            async { Some(serde_json::json!({ "running": 1 })) }.boxed()
        })),
        job_rows: None,
    });
    let out = svc.status().await.unwrap();
    assert_eq!(out.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(out.parser_version, PARSER_VERSION);
    assert_eq!(out.profile, "casuslegal");
    assert_eq!(out.tools, vec!["sudact_search", "sudact_status"]);
    assert_eq!(out.dicts_built_at, Dicts::embedded().built_at);
    assert_eq!(out.search_path, "unknown");
    assert!(out.upstream.is_null());
    assert_eq!(out.store["documents"], 0);
    assert_eq!(out.canary, Some(canary));
    assert_eq!(out.jobs, Some(serde_json::json!({ "running": 1 })));
    assert!(out.notes.is_empty());
    assert!(fake.searches().is_empty());

    store.set_meta("canary", "не json").await.unwrap();
    let out = svc.status().await.unwrap();
    assert!(out.canary.is_none());
    assert_eq!(out.notes.len(), 1);
}

#[test]
fn guide_topics() {
    let fake = FakeUpstream::empty();
    let svc = services(&fake, Profile::None);
    let list = svc.guide(GuideInput::default()).unwrap();
    assert!(list.content.is_none());
    assert_eq!(list.topics.len(), 6);
    assert_eq!(list.topics[0].id, "overview");

    let t = svc
        .guide(GuideInput {
            topic: Some("Rare_Decisions".into()),
        })
        .unwrap();
    assert_eq!(t.topic.as_deref(), Some("rare-decisions"));
    assert!(t.title.is_some());
    assert!(!t.content.unwrap().is_empty());

    let e = svc
        .guide(GuideInput {
            topic: Some("погода".into()),
        })
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(e.suggestions.contains(&"overview".to_string()));
}

/// Пустые страницы внутри выдачи проходятся из остатка бюджета вызова, а не
/// сверх него.
#[tokio::test]
async fn empty_pages_do_not_exceed_the_call_budget() {
    for (queries, scope, pages) in [
        // 8 × 2 = 16 по плану, 4 страницы запаса.
        (
            &["а1", "а2", "а3", "а4", "а5", "а6", "а7", "а8"][..],
            Scope::Regular,
            20,
        ),
        // Одна пара: 2 по плану и не больше двух пустых сверх.
        (&["а1"][..], Scope::Regular, 4),
    ] {
        let fake = FakeUpstream::new(|r| Ok(page(r.section, r.page, 0, 800, true)));
        let out = services(&fake, Profile::None)
            .find_candidates(
                FindCandidatesInput {
                    scope: Some(scope),
                    ..cand_input(queries)
                },
                token(),
            )
            .await
            .unwrap();
        assert_eq!(out.requests_used, pages, "{queries:?}");
        assert_eq!(fake.searches().len(), pages as usize);
    }
}

/// Запас страниц достаётся той формулировке, которой он нужен.
#[tokio::test]
async fn spare_pages_go_to_the_query_with_gaps() {
    let queries = ["б1", "б2", "б3", "б4", "б5", "б6", "б7", "пропуски"];
    let fake = FakeUpstream::new(|r| {
        let hollow = r.query.text.as_deref() == Some("пропуски") && matches!(r.page, 2 | 3);
        Ok(page(
            r.section,
            r.page,
            if hollow { 0 } else { 8 },
            800,
            true,
        ))
    });
    let out = services(&fake, Profile::None)
        .find_candidates(
            FindCandidatesInput {
                scope: Some(Scope::Regular),
                ..cand_input(&queries)
            },
            token(),
        )
        .await
        .unwrap();
    // 8 × 2 по плану и две страницы за пустые 2-ю и 3-ю.
    assert_eq!(out.requests_used, 18);
    let pages: Vec<u32> = fake
        .searches()
        .iter()
        .filter(|r| r.query.text.as_deref() == Some("пропуски"))
        .map(|r| r.page)
        .collect();
    assert_eq!(pages, [1, 2, 3, 4]);
}
