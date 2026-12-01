//! `sudact_search` на подделке источника.

mod services_common;

use std::time::{Duration, Instant};

use services_common::*;
use sudact_mcp::api::{Scope, SearchInput, SectionStatus};
use sudact_mcp::assets::Profile;
use sudact_mcp::domain::{ErrorCode, SearchPage, SearchPath, Section, UpstreamError};
use sudact_mcp::mcp::render::Render;
use sudact_mcp::services::ServicesConfig;

fn q(text: &str) -> SearchInput {
    SearchInput {
        query: Some(text.to_string()),
        ..Default::default()
    }
}

#[tokio::test]
async fn subject_is_required_and_limit_is_clamped() {
    let fake = FakeUpstream::empty();
    let svc = services(&fake, Profile::None);
    let e = svc
        .search(
            SearchInput {
                area: Some("Москва".into()),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(fake.searches().is_empty());

    let fake = FakeUpstream::new(|r| Ok(paged(r, 200)));
    let svc = services(&fake, Profile::None);
    let out = svc
        .search(
            SearchInput {
                limit: Some(80),
                scope: Some(Scope::Regular),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.sections[0].results.len(), 50);
    assert!(out.notes.iter().any(|n| n.contains("предела 50")));

    let e = svc
        .search(
            SearchInput {
                limit: Some(0),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
}

#[tokio::test]
async fn case_number_is_normalized() {
    let fake = FakeUpstream::empty();
    services(&fake, Profile::None)
        .search(
            SearchInput {
                case_number: Some("A60 - 5533/2025".into()),
                scope: Some(Scope::Arbitral),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(
        fake.searches()[0].query.case_number.as_deref(),
        Some("А60-5533/2025")
    );
}

#[tokio::test]
async fn strict_filters_skip_sections() {
    let fake = FakeUpstream::new(|r| Ok(page(r.section, r.page, 3, 3, false)));
    let svc = services(&fake, Profile::None);
    let out = svc
        .search(
            SearchInput {
                instance: Some("апелляция".into()),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(fake.searched_sections(), vec![Section::Regular]);
    assert_eq!(out.sections.len(), 1);
    let skipped: Vec<Section> = out.sections_skipped.iter().map(|s| s.section).collect();
    assert_eq!(
        skipped,
        vec![Section::Magistrate, Section::Arbitral, Section::Vsrf]
    );
    for s in &out.sections_skipped {
        assert_eq!(s.unsupported_filters, vec!["instance".to_string()]);
        assert!(!s.reason.is_empty());
    }
    // Инстанция передана кодом справочника.
    assert_eq!(fake.searches()[0].query.instance.as_deref(), Some("20"));

    // Раздел законодательства фильтр региона не поддерживает: опрашивать нечего.
    let e = svc
        .search(
            SearchInput {
                scope: Some(Scope::Law),
                area: Some("Москва".into()),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(e.message.contains("area"), "{}", e.message);
}

#[tokio::test]
async fn vsrf_depends_on_profile() {
    let fake = FakeUpstream::empty();
    services(&fake, Profile::Casuslegal)
        .search(q("неустойка"), token())
        .await
        .unwrap();
    assert_eq!(
        fake.searched_sections(),
        vec![Section::Regular, Section::Magistrate, Section::Arbitral]
    );

    let fake = FakeUpstream::empty();
    services(&fake, Profile::None)
        .search(q("неустойка"), token())
        .await
        .unwrap();
    assert_eq!(
        fake.searched_sections(),
        vec![
            Section::Regular,
            Section::Magistrate,
            Section::Arbitral,
            Section::Vsrf
        ]
    );

    // Явный запрос vsrf в профиле casuslegal выполняется.
    let fake = FakeUpstream::empty();
    services(&fake, Profile::Casuslegal)
        .search(
            SearchInput {
                scope: Some(Scope::Vsrf),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(fake.searched_sections(), vec![Section::Vsrf]);
}

#[tokio::test]
async fn magistrate_area_code_differs() {
    let fake = FakeUpstream::empty();
    let svc = services(&fake, Profile::None);
    let out = svc
        .search(
            SearchInput {
                area: Some("Алтайский край".into()),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap();
    let area = |s: Section| {
        fake.searches()
            .iter()
            .find(|r| r.section == s)
            .and_then(|r| r.query.area.clone())
    };
    assert_eq!(area(Section::Magistrate).as_deref(), Some("3002"));
    let regular = area(Section::Regular).unwrap();
    assert_ne!(regular, "3002");
    // У ВС фильтра региона нет; у арбитража регион — округ, «Алтайский край» им не
    // является: раздел пропущен, а не опрошен без фильтра.
    assert!(
        out.sections_skipped.iter().any(
            |s| s.section == Section::Vsrf && s.unsupported_filters == vec!["area".to_string()]
        )
    );
    assert!(
        out.sections_skipped
            .iter()
            .any(|s| s.section == Section::Arbitral && s.reason.contains("area"))
    );
    assert_eq!(
        fake.searched_sections(),
        vec![Section::Regular, Section::Magistrate]
    );

    let e = svc
        .search(
            SearchInput {
                scope: Some(Scope::Regular),
                area: Some("Масковская обл".into()),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownFilterValue);
    assert!(!e.suggestions.is_empty());
}

const ART_333: &str = "Статья 333. Уменьшение неустойки(ГК РФ)";

#[tokio::test]
async fn article_variants_zero_one_many() {
    // ноль вариантов
    let fake = FakeUpstream::empty();
    fake.with_articles(&[]);
    let svc = services(&fake, Profile::None);
    let input = SearchInput {
        article: Some("999 ЖЖ".into()),
        scope: Some(Scope::Regular),
        ..q("неустойка")
    };
    let e = svc.search(input, token()).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownFilterValue);
    assert!(e.message.contains("автодополнение sudact не знает статью"));
    assert!(fake.searches().is_empty());

    // один вариант: канонический вид во всех разделах, один вызов автодополнения
    let fake = FakeUpstream::empty();
    fake.with_articles(&[ART_333]);
    let svc = services(&fake, Profile::Casuslegal);
    let out = svc
        .search(
            SearchInput {
                article: Some("333 ГК".into()),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.article.as_deref(), Some(ART_333));
    assert_eq!(fake.article_count(), 1);
    assert_eq!(
        fake.article_calls.lock().unwrap()[0],
        (Section::Regular, "333 ГК".to_string())
    );
    assert_eq!(fake.searches().len(), 3);
    assert!(
        fake.searches()
            .iter()
            .all(|r| r.query.article.as_deref() == Some(ART_333))
    );

    // уже канонический вид — без автодополнения
    let fake = FakeUpstream::empty();
    let svc = services(&fake, Profile::None);
    let out = svc
        .search(
            SearchInput {
                article: Some(ART_333.into()),
                scope: Some(Scope::Regular),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(fake.article_count(), 0);
    assert_eq!(out.article.as_deref(), Some(ART_333));

    // несколько вариантов: список без поиска
    let fake = FakeUpstream::empty();
    let many: Vec<String> = (1..=12)
        .map(|i| format!("Статья 33{i}. Вариант(ГК РФ)"))
        .collect();
    let many_ref: Vec<&str> = many.iter().map(String::as_str).collect();
    fake.with_articles(&many_ref);
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                article: Some("33".into()),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.article_variants.len(), 10);
    assert!(out.sections.is_empty());
    assert!(out.notes.iter().any(|n| n.contains("поиск не выполнялся")));
    assert!(fake.searches().is_empty());
}

#[tokio::test]
async fn relaxed_fallback_is_hidden() {
    let fake = FakeUpstream::new(|r| {
        Ok(match r.section {
            Section::Regular => fixture_page(
                Section::Regular,
                r.page,
                "doc_ajax_regular_date_filter_ignored.json",
            ),
            s => empty(s, r.page),
        })
    });
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                scope: Some(Scope::Regular),
                date_from: Some("2026-09-01".into()),
                date_to: Some("30.09.2026".into()),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap();
    let s = &out.sections[0];
    assert_eq!(s.status, SectionStatus::Empty);
    assert!(s.results.is_empty());
    assert!(s.relaxed_fallback);
    assert_eq!(s.total_found, Some(0));
    assert!(!s.date_filter_suspect, "скрытые карточки не проверяются");
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("ослабленному запросу; они не показаны"))
    );
    assert!(out.next_cursor.is_none());
    // Только одна страница: ослабленная выдача не листается.
    assert_eq!(fake.pages_of(Section::Regular), vec![1]);
}

#[tokio::test]
async fn date_filter_suspect_when_titles_leave_window() {
    let fake = FakeUpstream::new(|r| {
        let mut p = page(r.section, r.page, 2, 2, false);
        p.cards[0] = card(
            r.section,
            "MayCard001",
            "Решение от 12 мая 2026 г. по делу № 2-1/2026",
            "",
        );
        Ok(p)
    });
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                scope: Some(Scope::Regular),
                date_from: Some("01.09.2026".into()),
                date_to: Some("2026-09-30".into()),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap();
    assert!(out.sections[0].date_filter_suspect);
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("раздел regular") && n.contains("фильтр дат"))
    );
    // Даты переданы сайту.
    let r = &fake.searches()[0];
    assert_eq!(r.query.date_from, Some(ymd(2026, 9, 1)));

    // Без дат признака нет.
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                scope: Some(Scope::Regular),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap();
    assert!(!out.sections[0].date_filter_suspect);
}

#[tokio::test]
async fn limit_25_reads_three_pages_and_cursor_continues() {
    let fake = FakeUpstream::new(|r| Ok(paged(r, 120)));
    let svc = services(&fake, Profile::None);
    let input = SearchInput {
        scope: Some(Scope::Regular),
        limit: Some(25),
        ..q("неустойка")
    };
    let out = svc.search(input.clone(), token()).await.unwrap();
    let s = &out.sections[0];
    assert_eq!(s.status, SectionStatus::Ok);
    assert_eq!(s.results.len(), 25);
    assert_eq!(s.total_found, Some(120));
    assert_eq!(fake.pages_of(Section::Regular), vec![1, 2, 3]);
    assert_eq!(s.results[0].doc_id.as_str(), "RegP01C00xx");
    assert_eq!(s.results[24].doc_id.as_str(), "RegP03C04xx");
    let cursor = out.next_cursor.clone().expect("есть продолжение");

    // Продолжение: с 26-й карточки (страница 3, пропуск 5).
    let more = svc
        .search(
            SearchInput {
                cursor: Some(cursor.clone()),
                ..input.clone()
            },
            token(),
        )
        .await
        .unwrap();
    let r = &more.sections[0].results;
    assert_eq!(r.len(), 25);
    assert_eq!(r[0].doc_id.as_str(), "RegP03C05xx");
    assert_eq!(r[24].doc_id.as_str(), "RegP05C09xx");
    assert_eq!(fake.pages_of(Section::Regular), vec![1, 2, 3, 3, 4, 5]);
    assert!(more.next_cursor.is_some());

    // Курсор от другого запроса — ошибка.
    let e = svc
        .search(
            SearchInput {
                cursor: Some(cursor),
                ..q("штраф")
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(e.message.contains("cursor"));
    let e = svc
        .search(
            SearchInput {
                cursor: Some("не курсор".into()),
                ..input
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
}

#[tokio::test]
async fn cursor_ends_with_results() {
    let fake = FakeUpstream::new(|r| Ok(paged(r, 15)));
    let svc = services(&fake, Profile::None);
    let input = SearchInput {
        scope: Some(Scope::Regular),
        ..q("неустойка")
    };
    let out = svc.search(input.clone(), token()).await.unwrap();
    assert_eq!(out.sections[0].results.len(), 10);
    let cursor = out.next_cursor.unwrap();
    let more = svc
        .search(
            SearchInput {
                cursor: Some(cursor),
                ..input
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(more.sections[0].results.len(), 5);
    assert!(more.next_cursor.is_none());
}

#[tokio::test]
async fn section_errors_are_isolated() {
    let fake = FakeUpstream::new(|r| match r.section {
        Section::Regular => Err(UpstreamError::Unavailable {
            reason: "HTTP 502".into(),
            retry_after: None,
        }),
        s => Ok(page(s, r.page, 2, 2, false)),
    });
    let out = services(&fake, Profile::Casuslegal)
        .search(q("неустойка"), token())
        .await
        .unwrap();
    let reg = out
        .sections
        .iter()
        .find(|s| s.section == Section::Regular)
        .unwrap();
    assert_eq!(reg.status, SectionStatus::Error);
    assert_eq!(
        reg.error.as_ref().unwrap().code,
        ErrorCode::UpstreamUnavailable
    );
    assert!(reg.results.is_empty());
    let arb = out
        .sections
        .iter()
        .find(|s| s.section == Section::Arbitral)
        .unwrap();
    assert_eq!(arb.status, SectionStatus::Ok);
    assert!(out.hints.is_empty());

    // Сбой во всех разделах — ошибка вызова, а не пустой ответ.
    let fake = FakeUpstream::new(|_| {
        Err(UpstreamError::Blocked {
            retry_after: Duration::from_secs(900),
        })
    });
    let e = services(&fake, Profile::Casuslegal)
        .search(q("неустойка"), token())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::UpstreamBlocked);
}

#[tokio::test]
async fn section_failed_on_first_page_is_retried_by_cursor() {
    // Сбой раздела на первой странице — не исчерпанная выдача: раздел остаётся
    // в курсоре и опрашивается при продолжении.
    let fake = FakeUpstream::new(|r| match r.section {
        Section::Arbitral => Err(UpstreamError::Unavailable {
            reason: "HTTP 502".into(),
            retry_after: None,
        }),
        _ => Ok(paged(r, 200)),
    });
    let svc = services(&fake, Profile::Casuslegal);
    let input = q("неустойка");
    let out = svc.search(input.clone(), token()).await.unwrap();
    let arb = out
        .sections
        .iter()
        .find(|s| s.section == Section::Arbitral)
        .unwrap();
    assert_eq!(arb.status, SectionStatus::Error);
    assert_eq!(fake.pages_of(Section::Arbitral), vec![1]);
    let cursor = out.next_cursor.clone().expect("есть продолжение");

    let more = svc
        .search(
            SearchInput {
                cursor: Some(cursor),
                ..input
            },
            token(),
        )
        .await
        .unwrap();
    // Раздел опрошен снова с первой страницы, а не назван исчерпанным.
    assert_eq!(fake.pages_of(Section::Arbitral), vec![1, 1]);
    assert!(more.notes.iter().all(|n| !n.contains("исчерпана")));
    let arb = more
        .sections
        .iter()
        .find(|s| s.section == Section::Arbitral)
        .unwrap();
    assert_eq!(arb.status, SectionStatus::Error);
    let reg = more
        .sections
        .iter()
        .find(|s| s.section == Section::Regular)
        .unwrap();
    assert_eq!(reg.results[0].doc_id.as_str(), "RegP02C00xx");
}

#[tokio::test]
async fn deadline_returns_partial_results() {
    let fake = FakeUpstream::new(|r| Ok(page(r.section, r.page, 3, 3, false)));
    fake.with_delay(Section::Arbitral, Duration::from_secs(10));
    let cfg = ServicesConfig {
        deadline: Duration::from_millis(1200),
        ..config(Profile::Casuslegal)
    };
    let svc = services_with(&fake, cfg, memory_store());
    let started = Instant::now();
    let out = svc.search(q("неустойка"), token()).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(3));
    let arb = out
        .sections
        .iter()
        .find(|s| s.section == Section::Arbitral)
        .unwrap();
    assert_eq!(arb.status, SectionStatus::Error);
    let e = arb.error.as_ref().unwrap();
    assert_eq!(e.code, ErrorCode::UpstreamTimeout);
    assert!(e.message.contains("не пустой результат"));
    let reg = out
        .sections
        .iter()
        .find(|s| s.section == Section::Regular)
        .unwrap();
    assert_eq!(reg.status, SectionStatus::Ok);
    assert_eq!(reg.results.len(), 3);
}

#[tokio::test]
async fn cancellation_stops_the_call() {
    let fake = FakeUpstream::empty();
    fake.with_delay(Section::Regular, Duration::from_secs(10));
    let svc = services(&fake, Profile::None);
    let cancel = token();
    cancel.cancel();
    let started = Instant::now();
    let e = svc.search(q("неустойка"), cancel).await.unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(e.code, ErrorCode::Internal);
}

#[tokio::test]
async fn hints_only_when_everything_is_empty() {
    let fake = FakeUpstream::empty();
    let svc = services(&fake, Profile::None);
    let out = svc
        .search(
            q("взыскание неустойки по договору поставки за просрочку ст. 333"),
            token(),
        )
        .await
        .unwrap();
    assert!(
        out.sections
            .iter()
            .all(|s| s.status == SectionStatus::Empty)
    );
    assert_eq!(out.hints.len(), 2, "{:?}", out.hints);
    assert!(out.hints.iter().any(|h| h.contains("2–4")));
    assert!(out.hints.iter().any(|h| h.contains("article")));

    // Есть результат — подсказок нет.
    let fake = FakeUpstream::new(|r| Ok(page(r.section, r.page, 1, 1, false)));
    let out = services(&fake, Profile::None)
        .search(
            q("взыскание неустойки по договору поставки за просрочку ст. 333"),
            token(),
        )
        .await
        .unwrap();
    assert!(out.hints.is_empty());
}

fn with_category(mut p: SearchPage, category: &str) -> SearchPage {
    for c in &mut p.cards {
        c.category = Some(category.to_string());
    }
    p
}

#[tokio::test]
async fn companion_hint_only_in_casuslegal_profile() {
    // арбитражная карточка с номером дела → кассация округа
    let fake = FakeUpstream::new(|r| {
        Ok(match r.section {
            Section::Arbitral => fixture_page(
                Section::Arbitral,
                r.page,
                "doc_ajax_arbitral_case_number.json",
            ),
            s => with_category(page(s, r.page, 2, 2, false), "Уголовное"),
        })
    });
    let out = services(&fake, Profile::Casuslegal)
        .search(q("поставка"), token())
        .await
        .unwrap();
    let h = out.companion_hint.expect("подсказка");
    assert_eq!(h.tool, "okrug_search_practice");
    assert_eq!(h.arguments["query"], "А60-5533/2025");
    assert_eq!(h.why, "кассация по этому делу и позиция округа");

    let out = services(&fake, Profile::None)
        .search(q("поставка"), token())
        .await
        .unwrap();
    assert!(out.companion_hint.is_none());
    let out = services(&fake, Profile::Consultant)
        .search(q("поставка"), token())
        .await
        .unwrap();
    assert!(out.companion_hint.is_none());

    // общая юрисдикция: корпус по преобладающей категории
    let fake = FakeUpstream::new(|r| {
        Ok(match r.section {
            Section::Regular => with_category(page(r.section, r.page, 3, 3, false), "Уголовное"),
            s => empty(s, r.page),
        })
    });
    let out = services(&fake, Profile::Casuslegal)
        .search(q("мошенничество"), token())
        .await
        .unwrap();
    let h = out.companion_hint.expect("подсказка");
    assert_eq!(h.tool, "casuslegal_search_practice");
    assert_eq!(h.arguments["corpus"], "kud");
    assert_eq!(h.arguments["query"], "мошенничество");

    // пустая выдача — подсказки нет
    let fake = FakeUpstream::empty();
    let out = services(&fake, Profile::Casuslegal)
        .search(q("мошенничество"), token())
        .await
        .unwrap();
    assert!(out.companion_hint.is_none());
}

#[tokio::test]
async fn output_is_light() {
    let fake = FakeUpstream::new(|r| {
        Ok(match r.section {
            Section::Regular => fixture_page(
                Section::Regular,
                r.page,
                "doc_ajax_regular_results_page1.json",
            ),
            s => empty(s, r.page),
        })
    });
    let out = services(&fake, Profile::Casuslegal)
        .search(
            SearchInput {
                scope: Some(Scope::Regular),
                ..q("снижение неустойки")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.source, "sudact");
    assert_eq!(out.evidence, "raw_snippet");
    let s = &out.sections[0];
    assert_eq!(s.results.len(), 10);
    assert_eq!(s.total_found, Some(3320));
    assert_eq!(s.path, SearchPath::Ajax);
    for c in &s.results {
        assert!(c.snippet.chars().count() <= 300, "{}", c.snippet.len());
    }
    assert!(s.results.iter().any(|c| c.snippet.ends_with('…')));
    // Типовой ответ — до 8 000 символов (casuslegal-synergy.md, 3.3).
    let text = out.render();
    assert!(text.chars().count() <= 8_000, "{}", text.chars().count());
}

#[tokio::test]
async fn judge_page_path() {
    let fake = FakeUpstream::empty();
    {
        let mut pages = fake.judge_pages.lock().unwrap();
        pages.insert(1, page(Section::Regular, 1, 10, 0, true));
        pages.insert(2, page(Section::Regular, 2, 4, 0, false));
    }
    let svc = services(&fake, Profile::Casuslegal);
    let out = svc
        .search(
            SearchInput {
                judge: Some("https://sudact.ru/regular/judge/JrU1fRRNMwrt/".into()),
                limit: Some(20),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap();
    assert!(fake.searches().is_empty());
    assert_eq!(*fake.judge_calls.lock().unwrap(), vec![1, 2]);
    assert_eq!(out.sections.len(), 1);
    assert_eq!(out.sections[0].section, Section::Regular);
    assert_eq!(out.sections[0].results.len(), 14);
    assert_eq!(out.sections[0].path, SearchPath::JudgePage);
    assert!(out.next_cursor.is_none());

    // Ссылка вместе с другими параметрами — ошибка, а не молча отброшенные фильтры.
    let e = svc
        .search(
            SearchInput {
                judge: Some("https://sudact.ru/regular/judge/JrU1fRRNMwrt/".into()),
                date_from: Some("2026-01-01".into()),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    // Фамилия — обычный фильтр поиска.
    let out = svc
        .search(
            SearchInput {
                judge: Some("Козлоков В.В.".into()),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.sections.len(), 3);
    assert!(
        fake.searches()
            .iter()
            .all(|r| r.query.judge.as_deref() == Some("Козлоков В.В."))
    );
}
