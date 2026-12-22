//! `sudact_search` на подделке источника.

mod services_common;

use std::time::{Duration, Instant};

use services_common::*;
use sudact_mcp::api::{Proceeding, Scope, SearchInput, SectionStatus};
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
async fn relaxed_fallback_is_not_a_result() {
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
    // Образец ослабленной выдачи — три карточки с коротким фрагментом, не результат.
    assert_eq!(s.relaxed_preview.len(), 3);
    for c in &s.relaxed_preview {
        assert!(c.snippet.chars().count() <= 160, "{}", c.snippet);
    }
    // Об ослабленной выдаче сказано один раз — в самом разделе.
    assert!(out.notes.iter().all(|n| !n.contains("ослабленн")));
    let text = out.render();
    assert_eq!(text.matches("ослабленному запросу").count(), 1, "{text}");
    assert!(text.contains("Ниже не результат"));
    assert!(text.contains("Что попробовать"));
    assert!(
        out.next_steps
            .iter()
            .any(|n| n == "без date_from и date_to")
    );
    assert!(out.next_steps.iter().any(|n| n.contains("scope: \"all\"")));
    assert!(out.next_cursor.is_none());
    // Только одна страница: ослабленная выдача не листается.
    assert_eq!(fake.pages_of(Section::Regular), vec![1]);
}

#[tokio::test]
async fn relaxed_continuation_does_not_erase_exact_results() {
    let fake = FakeUpstream::new(|r| {
        let mut p = paged(r, 23);
        p.relaxed_fallback = r.page == 2;
        Ok(p)
    });
    let svc = services(&fake, Profile::None);
    let input = SearchInput {
        scope: Some(Scope::Regular),
        limit: Some(20),
        ..q("неустойка")
    };
    let out = svc.search(input.clone(), token()).await.unwrap();
    let section = &out.sections[0];
    assert_eq!(section.status, SectionStatus::Ok);
    assert_eq!(section.total_found, Some(23));
    assert_eq!(section.results.len(), 10);
    assert!(!section.relaxed_fallback);
    assert!(section.relaxed_preview.is_empty());
    assert!(out.next_cursor.is_none());
    assert_eq!(fake.pages_of(Section::Regular), vec![1, 2]);
    let text = out.render();
    assert!(text.contains("ослабленн"), "{text}");
    assert!(!text.contains("не найдено"), "{text}");
    assert!(!text.contains("next_cursor"), "{text}");

    // Тот же обрыв при продолжении отдельным вызовом — не пустой результат.
    let mut next = SearchInput {
        limit: Some(10),
        ..input
    };
    next.cursor = Some(
        svc.search(next.clone(), token())
            .await
            .unwrap()
            .next_cursor
            .unwrap(),
    );
    let err = svc.search(next, token()).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::UpstreamUnavailable);
    assert!(err.message.contains("ослабленн"));
}

#[tokio::test]
async fn proceeding_deadline_before_first_page_is_not_empty() {
    let fake = FakeUpstream::empty();
    let cfg = ServicesConfig {
        deadline: Duration::ZERO,
        ..config(Profile::None)
    };
    let err = services_with(&fake, cfg, memory_store())
        .search(
            SearchInput {
                scope: Some(Scope::Regular),
                proceeding: Some(Proceeding::Civil),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::UpstreamTimeout);
    assert!(fake.searches().is_empty());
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

const ART_7_9: &str = "Статья 7.9. Самовольное занятие лесных участков(КОАП)";

#[tokio::test]
async fn long_query_is_rejected_before_any_request() {
    let fake = FakeUpstream::empty();
    let svc = services(&fake, Profile::None);
    let e = svc
        .search(
            q("взыскание неустойки по договору поставки за просрочку ст. 333"),
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(e.message.contains("Поиск не выполнялся"), "{}", e.message);
    let action = e.action.unwrap();
    assert!(action.contains("2–4"), "{action}");
    assert!(action.contains("article"), "{action}");
    assert!(fake.searches().is_empty());
    assert_eq!(fake.article_count(), 0);

    // С фильтром суда — тоже до автодополнения суда.
    let fake = FakeUpstream::empty();
    fake.with_courts(Section::Arbitral, "9 ААС", &[AAS9]);
    let e = services(&fake, Profile::None)
        .search(
            SearchInput {
                court: Some("9 ААС".into()),
                ..q("взыскание неустойки по договору поставки за просрочку оплаты товара")
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(e.message.contains("Поиск не выполнялся"), "{}", e.message);
    assert!(fake.court_calls().is_empty(), "{:?}", fake.court_calls());
    assert!(fake.searches().is_empty());

    // Пять значимых слов выполняются, предупреждение — первым в ответе.
    let fake = FakeUpstream::new(|r| Ok(page(r.section, r.page, 1, 1, false)));
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                scope: Some(Scope::Regular),
                ..q("взыскание неустойки по договору поставки за просрочку")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.hints.len(), 1, "{:?}", out.hints);
    assert!(out.hints[0].contains("5 значимых слов"));
    let text = out.render();
    assert!(text.starts_with("Внимание:"), "{text}");
    assert!(out.next_steps.is_empty());

    // Запрос по правилу — без предупреждений.
    let out = services(&fake, Profile::None)
        .search(q("снижение неустойки"), token())
        .await
        .unwrap();
    assert!(out.hints.is_empty());
}

#[tokio::test]
async fn article_reference_in_query_is_hinted_only_when_empty() {
    let fake = FakeUpstream::empty();
    let out = services(&fake, Profile::None)
        .search(q("неустойка ст. 333 ГК"), token())
        .await
        .unwrap();
    assert!(
        out.sections
            .iter()
            .all(|s| s.status == SectionStatus::Empty)
    );
    assert_eq!(out.hints.len(), 1, "{:?}", out.hints);
    assert!(out.hints[0].contains("article"));

    // Есть результат — подсказки нет.
    let fake = FakeUpstream::new(|r| Ok(page(r.section, r.page, 1, 1, false)));
    let out = services(&fake, Profile::None)
        .search(q("неустойка ст. 333 ГК"), token())
        .await
        .unwrap();
    assert!(out.hints.is_empty());
}

/// Первый вызов из разбора сессии 07.12.2026: шесть слов, четыре из них —
/// название статьи, уже заданной в `article`.
#[tokio::test]
async fn article_title_words_are_dropped_from_the_site_query() {
    let fake = FakeUpstream::new(|r| {
        Ok(with_category(
            page(r.section, r.page, 2, 2, false),
            "Гражданское",
        ))
    });
    fake.with_articles(&[ART_7_9]);
    let input = SearchInput {
        article: Some("ст. 7.9 КоАП".into()),
        area: Some("Красноярский край".into()),
        scope: Some(Scope::Regular),
        date_from: Some("2023-01-01".into()),
        limit: Some(15),
        ..q("самовольное занятие лесного участка срок давности")
    };
    let out = services(&fake, Profile::Casuslegal)
        .search(input, token())
        .await
        .unwrap();
    let sent = fake.searches();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].query.text.as_deref(), Some("срок давности"));
    assert_eq!(sent[0].query.article.as_deref(), Some(ART_7_9));
    assert_eq!(out.hints.len(), 1, "{:?}", out.hints);
    assert!(out.hints[0].contains("искалось «срок давности»"));
    // Соседнему источнику уходит то, что искалось.
    let h = out.companion_hint.as_ref().expect("подсказка");
    assert_eq!(h.arguments["query"], "срок давности");
    let text = out.render();
    assert!(
        text.find("Внимание:").unwrap() < text.find("## Суды общей").unwrap(),
        "{text}"
    );

    // Весь запрос — название статьи: остаётся поиск по статье.
    let fake = FakeUpstream::new(|r| Ok(page(r.section, r.page, 2, 2, false)));
    fake.with_articles(&[ART_7_9]);
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                article: Some("7.9 КоАП".into()),
                scope: Some(Scope::Regular),
                ..q("самовольное занятие лесных участков самовольно")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(fake.searches()[0].query.text, None);
    assert!(
        out.hints[0].contains("только по article"),
        "{:?}",
        out.hints
    );
}

/// Страница из десяти карточек: категории по кругу из `cats`.
fn mixed(r: &sudact_mcp::domain::SearchRequest, total: usize, cats: &[&str]) -> SearchPage {
    let mut p = paged(r, total);
    let start = (r.page as usize - 1) * 10;
    for (i, c) in p.cards.iter_mut().enumerate() {
        c.category = Some(cats[(start + i) % cats.len()].to_string());
    }
    p
}

#[tokio::test]
async fn proceeding_filters_cards_and_reads_more_pages() {
    // Каждая четвёртая карточка — дело об административном правонарушении.
    let cats = [
        "Гражданское",
        "Гражданское",
        "Административное",
        "Административные правонарушения",
    ];
    let fake = FakeUpstream::new(move |r| Ok(mixed(r, 200, &cats)));
    let svc = services(&fake, Profile::None);
    let input = SearchInput {
        scope: Some(Scope::Regular),
        proceeding: Some(Proceeding::Koap),
        limit: Some(5),
        ..q("лесной участок")
    };
    let out = svc.search(input.clone(), token()).await.unwrap();
    let s = &out.sections[0];
    assert_eq!(out.proceeding, Some(Proceeding::Koap));
    assert_eq!(s.status, SectionStatus::Ok);
    assert_eq!(s.results.len(), 5);
    for c in &s.results {
        assert_eq!(
            c.category.as_deref(),
            Some("Административные правонарушения")
        );
    }
    // 5 подходящих — это 20 просмотренных карточек: две страницы вместо одной.
    assert_eq!(fake.pages_of(Section::Regular), vec![1, 2]);
    assert_eq!(s.scanned, Some(20));
    assert_eq!(s.total_found, Some(200), "число найденного — до отбора");
    assert_eq!(s.rejected.get("Гражданское"), Some(&10));
    assert_eq!(s.rejected.get("Административное"), Some(&5));
    let text = out.render();
    assert!(
        text.contains("найдено 200; просмотрено 20; показано 5"),
        "{text}"
    );
    assert!(text.contains("proceeding = koap"));

    // Продолжение по курсору идёт с третьей страницы и не повторяет карточки.
    let more = svc
        .search(
            SearchInput {
                cursor: out.next_cursor.clone(),
                ..input.clone()
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(fake.pages_of(Section::Regular), vec![1, 2, 3, 4]);
    let first: Vec<_> = s.results.iter().map(|c| c.doc_id.clone()).collect();
    assert!(
        more.sections[0]
            .results
            .iter()
            .all(|c| !first.contains(&c.doc_id))
    );

    // Курсор от вызова без proceeding к вызову с ним не подходит.
    let e = svc
        .search(
            SearchInput {
                proceeding: Some(Proceeding::Civil),
                cursor: out.next_cursor.clone(),
                ..input
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
}

/// Второй вызов из разбора сессии: по запросу найдено 27 актов, дел об
/// административных правонарушениях среди них нет.
#[tokio::test]
async fn proceeding_with_no_matching_cards_says_what_was_found() {
    let fake = FakeUpstream::new(|r| {
        Ok(mixed(
            r,
            27,
            &[
                "Гражданское",
                "Гражданское",
                "Гражданские и административные",
            ],
        ))
    });
    fake.with_articles(&[ART_7_9]);
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                article: Some("ст. 7.9 КоАП".into()),
                scope: Some(Scope::Regular),
                proceeding: Some(Proceeding::Koap),
                ..q("контрольного надзорного мероприятия")
            },
            token(),
        )
        .await
        .unwrap();
    let s = &out.sections[0];
    assert_eq!(s.status, SectionStatus::Empty);
    assert!(s.results.is_empty());
    assert_eq!(s.scanned, Some(27));
    assert_eq!(s.total_found, Some(27));
    assert_eq!(fake.pages_of(Section::Regular), vec![1, 2, 3]);
    assert!(out.next_cursor.is_none());
    assert!(
        out.next_steps[0].starts_with("без proceeding: акты по запросу есть (27)"),
        "{:?}",
        out.next_steps
    );
    let text = out.render();
    assert!(
        text.contains("найдено 27; просмотрено 27; среди просмотренных нет дел этого вида (koap)"),
        "{text}"
    );
    assert!(text.contains(
        "Отсеяно по виду производства: Гражданские и административные — 9, Гражданское — 18."
    ));
    assert!(!text.contains("в sudact не найдено"));
}

#[tokio::test]
async fn koap_article_without_proceeding_is_hinted() {
    let fake = FakeUpstream::new(|r| {
        Ok(mixed(
            r,
            27,
            &[
                "Гражданское",
                "Гражданское",
                "Гражданское",
                "Гражданское",
                "Административные правонарушения",
            ],
        ))
    });
    fake.with_articles(&[ART_7_9]);
    let svc = services(&fake, Profile::None);
    let input = SearchInput {
        article: Some("ст. 7.9 КоАП".into()),
        scope: Some(Scope::Regular),
        ..q("контрольного мероприятия")
    };
    let out = svc.search(input.clone(), token()).await.unwrap();
    assert_eq!(out.hints.len(), 1, "{:?}", out.hints);
    assert!(out.hints[0].contains("из 10 показанных актов"));
    assert!(out.hints[0].contains("— 2."));
    assert!(out.hints[0].contains("proceeding: \"koap\""));

    // С proceeding предупреждения нет.
    let out = svc
        .search(
            SearchInput {
                proceeding: Some(Proceeding::Koap),
                ..input
            },
            token(),
        )
        .await
        .unwrap();
    assert!(out.hints.is_empty(), "{:?}", out.hints);

    // Статья ГК вида производства не задаёт.
    let fake = FakeUpstream::new(|r| Ok(mixed(r, 27, &["Административное"])));
    fake.with_articles(&["Статья 333. Уменьшение неустойки(ГК РФ)"]);
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                article: Some("333 ГК".into()),
                scope: Some(Scope::Regular),
                ..q("снижение неустойки")
            },
            token(),
        )
        .await
        .unwrap();
    assert!(out.hints.is_empty());
}

#[tokio::test]
async fn series_of_similar_acts_take_one_slot() {
    let same = "Земельный участок относится к землям лесного фонда и находится в федеральной собственности, полномочия собственника осуществляет Рослесхоз в лице территориального органа";
    let fake = FakeUpstream::new(move |r| {
        let mut p = paged(r, 30);
        let start = (r.page as usize - 1) * 10;
        for (i, c) in p.cards.iter_mut().enumerate() {
            let n = start + i;
            c.court_canonical = Some(if n < 6 {
                "Кировский районный суд г. Самары (Самарская область)".to_string()
            } else {
                format!("Суд № {n} (Самарская область)")
            });
            c.case_number = Some(format!("2-{n}/2026"));
            c.snippet = if n < 4 {
                // серия: тот же суд, фрагмент отличается одним словом
                format!("{same} {n}")
            } else if n == 4 {
                // тот же суд, другой фрагмент — не серия
                "Суд взыскал с ответчика неустойку по договору поставки товара за просрочку оплаты и отказал в остальной части".to_string()
            } else if n == 5 {
                "Постановление должностного лица отменено, производство по делу прекращено за истечением срока давности привлечения".to_string()
            } else {
                format!("{same} {n}")
            };
        }
        Ok(p)
    });
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                scope: Some(Scope::Regular),
                limit: Some(10),
                ..q("лесной фонд")
            },
            token(),
        )
        .await
        .unwrap();
    let s = &out.sections[0];
    // Три акта серии не заняли места: показано десять разных, прочитана вторая страница.
    assert_eq!(s.results.len(), 10);
    assert_eq!(fake.pages_of(Section::Regular), vec![1, 2]);
    assert_eq!(s.series.len(), 1);
    assert_eq!(s.series[0].doc_id, s.results[0].doc_id);
    let twins: Vec<_> = s.series[0]
        .twins
        .iter()
        .map(|t| t.case_number.clone().unwrap())
        .collect();
    assert_eq!(twins, vec!["2-1/2026", "2-2/2026", "2-3/2026"]);
    let shown: Vec<_> = s
        .results
        .iter()
        .map(|c| c.case_number.clone().unwrap())
        .collect();
    assert_eq!(shown[..3], ["2-0/2026", "2-4/2026", "2-5/2026"]);
    let text = out.render();
    assert!(
        text.contains(
            "Ещё 3 акта того же суда с почти тем же фрагментом (section=regular): 2-1/2026"
        ),
        "{text}"
    );
    // Курсор продолжает с карточки после последней показанной.
    assert!(out.next_cursor.is_some());
}

#[tokio::test]
async fn empty_result_offers_one_change_at_a_time() {
    let fake = FakeUpstream::empty();
    fake.with_articles(&[ART_7_9]);
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                article: Some("ст. 7.9 КоАП".into()),
                area: Some("Красноярский край".into()),
                scope: Some(Scope::Regular),
                date_from: Some("2023-01-01".into()),
                ..q("срок давности привлечения")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(
        out.next_steps,
        vec![
            "query короче: два самых характерных слова из «срок давности привлечения»".to_string(),
            "без area".to_string(),
            "без date_from".to_string(),
            "без query: все акты с упоминанием статьи".to_string(),
        ]
    );
    let text = out.render();
    assert!(text.contains("Что попробовать — тот же вызов с одной правкой:\n- query короче"));

    // Есть результат — правок не предлагают.
    let fake = FakeUpstream::new(|r| Ok(page(r.section, r.page, 1, 1, false)));
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                area: Some("Красноярский край".into()),
                scope: Some(Scope::Regular),
                ..q("срок давности")
            },
            token(),
        )
        .await
        .unwrap();
    assert!(out.next_steps.is_empty());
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

    // Ссылка не на судью: в тексте ошибки — только страница судьи, без
    // страниц акта и путей законодательства.
    for (bad, tail) in [
        ("https://sudact.ru/regular/court/I2RANpIcphUR/", ""),
        ("https://sudact.ru/regular/doc/T13cdsfA411P/", ""),
        ("https://sudact.ru/law/gk-rf-chast1/", ""),
        ("https://sudact.ru/regular/judge/!!/", ""),
        (
            "https://evil.example/regular/judge/JrU1fRRNMwrt/",
            ": ссылка ведёт не на sudact.ru",
        ),
    ] {
        let e = svc
            .search(
                SearchInput {
                    judge: Some(bad.into()),
                    ..Default::default()
                },
                token(),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument, "{bad}");
        assert_eq!(
            e.message,
            format!(
                "judge: ссылка не ведёт на страницу судьи sudact (/раздел/judge/идентификатор/){tail}."
            ),
            "{bad}"
        );
        assert!(!e.message.contains("/doc/") && !e.message.contains("/law/"));
    }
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

// ---------- законодательство ----------

/// scope=law: карточки законов со ссылкой на путь и местом в акте; в ответе
/// нет текста запроса.
#[tokio::test]
async fn law_search_returns_paths_and_places() {
    let fake = FakeUpstream::new(|r| Ok(law_fixture_page(r.page, "doc_ajax_law_neustoika.json")));
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                scope: Some(Scope::Law),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(fake.searched_sections(), vec![Section::Law]);
    assert_eq!(out.sections.len(), 1);
    let s = &out.sections[0];
    assert_eq!((s.section, s.status), (Section::Law, SectionStatus::Ok));
    assert_eq!(s.total_found, Some(2504));
    assert_eq!(s.results.len(), 10);
    let c = &s.results[0];
    assert_eq!(c.doc_id.as_str(), STATIA_330);
    assert_eq!(c.url, format!("https://sudact.ru/law/{STATIA_330}/"));
    assert!(
        c.law_part
            .as_deref()
            .unwrap()
            .ends_with("Статья 330. Понятие неустойки")
    );
    assert!(out.sections_skipped.is_empty() && out.hints.is_empty());
    assert!(out.next_cursor.is_some());

    let text = out.render();
    assert!(
        text.contains(&format!(
            "   Место в акте: Раздел III. Общая часть обязательственного права › Подраздел 1. \
             Общие положения об обязательствах › Глава 23. Обеспечение исполнения обязательств › \
             § 2. Неустойка › Статья 330. Понятие неустойки\n   https://sudact.ru/law/{STATIA_330}/\n"
        )),
        "{text}"
    );
    assert!(!text.contains("doc_id:"), "{text}");
    assert!(!text.contains("law-txt") && !text.contains('?'), "{text}");
}

/// proceeding у законодательства не поддерживается: раздел пропускается, а
/// не отсеивает все карточки как «без категории».
#[tokio::test]
async fn law_search_skips_proceeding() {
    let fake = FakeUpstream::new(|r| Ok(law_fixture_page(r.page, "doc_ajax_law_neustoika.json")));
    let e = services(&fake, Profile::None)
        .search(
            SearchInput {
                scope: Some(Scope::Law),
                proceeding: Some(Proceeding::Civil),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(e.message.contains("(law)"), "{}", e.message);
    assert!(e.message.contains("(proceeding)"), "{}", e.message);
    assert!(fake.searches().is_empty());
}

/// Пустая выдача законодательства: без подсказок про article и без
/// «scope: all»; длинный запрос — совет только о словах.
#[tokio::test]
async fn law_search_has_no_article_hints() {
    let fake = FakeUpstream::new(|r| Ok(law_fixture_page(r.page, "doc_ajax_law_empty.json")));
    let svc = services(&fake, Profile::None);
    let out = svc
        .search(
            SearchInput {
                scope: Some(Scope::Law),
                ..q("неустойка ст. 333 ГК")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.sections[0].status, SectionStatus::Empty);
    assert!(out.hints.is_empty(), "{:?}", out.hints);
    assert!(
        out.next_steps
            .iter()
            .all(|s| !s.contains("scope") && !s.contains("article")),
        "{:?}",
        out.next_steps
    );

    let e = svc
        .search(
            SearchInput {
                scope: Some(Scope::Law),
                ..q("об основах охраны здоровья граждан российской федерации")
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    let action = e.action.unwrap();
    assert!(
        !action.contains("article") && !action.contains("proceeding"),
        "{action}"
    );
}

const AAS9: &str = "9 ААС (Девятый арбитражный апелляционный суд)";
const AAS19: &str = "19 ААС (Девятнадцатый арбитражный апелляционный суд)";

/// Сокращённое название суда («9 ААС») сайт отклоняет: в фильтр уходит точное
/// название из автодополнения, замена — в примечаниях (отзыв пользователя).
#[tokio::test]
async fn court_is_replaced_by_autocomplete_name() {
    let fake = FakeUpstream::new(|r| Ok(paged(r, 5)));
    fake.with_courts(Section::Arbitral, "9 ААС", &[AAS9, AAS19]);
    let svc = services(&fake, Profile::None);
    let out = svc
        .search(
            SearchInput {
                court: Some("9 ААС".into()),
                scope: Some(Scope::Arbitral),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap();
    let sent: Vec<Option<String>> = fake
        .searches()
        .iter()
        .map(|r| r.query.court.clone())
        .collect();
    assert!(!sent.is_empty());
    assert!(sent.iter().all(|c| c.as_deref() == Some(AAS9)), "{sent:?}");
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("заменено точным названием") && n.contains(AAS9)),
        "{:?}",
        out.notes
    );
}

/// «Арбитражный суд …» сайт не знает: сразу спрашивается «АС …», и только в
/// арбитражном разделе, даже если раздел не задан.
#[tokio::test]
async fn full_arbitration_court_name_is_asked_in_short_form() {
    let fake = FakeUpstream::new(|r| Ok(paged(r, 5)));
    fake.with_courts(
        Section::Arbitral,
        "АС Свердловской области",
        &["АС Свердловской области"],
    );
    let svc = services(&fake, Profile::None);
    svc.search(
        SearchInput {
            court: Some("Арбитражный суд Свердловской области".into()),
            ..q("неустойка")
        },
        token(),
    )
    .await
    .unwrap();
    assert_eq!(
        fake.court_calls(),
        vec![(Section::Arbitral, "АС Свердловской области".to_string())]
    );
    assert!(
        fake.searches()
            .iter()
            .all(|r| r.query.court.as_deref() == Some("АС Свердловской области"))
    );
}

/// Суд не найден или неоднозначен — `unknown_filter_value`, сайт не опрашивается.
#[tokio::test]
async fn unknown_or_ambiguous_court_is_unknown_filter_value() {
    let fake = FakeUpstream::empty();
    fake.with_courts(Section::Arbitral, "Несуществующий", &[]);
    let svc = services(&fake, Profile::None);
    let e = svc
        .search(
            SearchInput {
                court: Some("Несуществующий".into()),
                scope: Some(Scope::Arbitral),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownFilterValue);
    assert!(
        e.message.contains("не найден в автодополнении"),
        "{}",
        e.message
    );
    assert!(
        e.action
            .as_deref()
            .unwrap_or_default()
            .contains("sudact_find_court")
    );
    assert!(fake.searches().is_empty());

    let fake = FakeUpstream::empty();
    let lenin = [
        "Ленинский районный суд г. Ульяновска (Ульяновская область)",
        "Ленинский районный суд г. Астрахани (Астраханская область)",
    ];
    fake.with_courts(Section::Regular, "Ленинский районный суд", &lenin);
    let svc = services(&fake, Profile::None);
    let e = svc
        .search(
            SearchInput {
                court: Some("Ленинский районный суд".into()),
                scope: Some(Scope::Regular),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownFilterValue);
    assert_eq!(e.suggestions, lenin.to_vec());
    assert!(fake.searches().is_empty());
}

/// Без раздела суд ищется во всех разделах; где его нет — раздел пропущен.
#[tokio::test]
async fn court_found_in_one_section_skips_others() {
    let fake = FakeUpstream::new(|r| Ok(paged(r, 5)));
    fake.with_courts(Section::Arbitral, "9 ААС", &[AAS9]);
    let svc = services(&fake, Profile::None);
    let out = svc
        .search(
            SearchInput {
                court: Some("9 ААС".into()),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(fake.searched_sections(), vec![Section::Arbitral]);
    assert!(
        out.sections_skipped
            .iter()
            .any(|s| s.section == Section::Regular
                && s.reason.contains("суда «9 ААС» в разделе нет")),
        "{:?}",
        out.sections_skipped
    );
}

/// Статья с кодексом в тексте запроса уходит в фильтр: словами сайт её не находит.
#[tokio::test]
async fn article_in_query_moves_to_the_filter() {
    let fake = FakeUpstream::new(|r| Ok(paged(r, 3)));
    fake.with_articles(&[ART_333]);
    let svc = services(&fake, Profile::None);
    let out = svc
        .search(
            SearchInput {
                scope: Some(Scope::Regular),
                ..q("неустойка ст. 333 ГК РФ")
            },
            token(),
        )
        .await
        .unwrap();
    let sent = fake.searches();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].query.text.as_deref(), Some("неустойка"));
    assert_eq!(sent[0].query.article.as_deref(), Some(ART_333));
    assert_eq!(out.article.as_deref(), Some(ART_333));
    assert!(
        out.hints[0].contains("перенесена из query в article")
            && out.hints[0].contains("искалось «неустойка»"),
        "{:?}",
        out.hints
    );

    // В запросе одна статья: остаётся поиск по ней.
    let fake = FakeUpstream::new(|r| Ok(paged(r, 3)));
    fake.with_articles(&[ART_333]);
    let out = services(&fake, Profile::None)
        .search(q("ст. 333 ГК"), token())
        .await
        .unwrap();
    assert!(
        fake.searches()
            .iter()
            .all(|r| r.query.text.is_none() && r.query.article.as_deref() == Some(ART_333))
    );
    assert!(
        out.hints[0].contains("только по article"),
        "{:?}",
        out.hints
    );
}

/// Сайт статью не узнал или узнал неоднозначно: ищется запрос, каким его
/// передали, а не ошибка на параметр, которого в вызове не было.
#[tokio::test]
async fn article_in_query_stays_when_the_site_does_not_know_it() {
    for variants in [
        &[][..],
        &["Статья 333.1. Одно(НК РФ)", "Статья 333.2. Другое(НК РФ)"][..],
    ] {
        let fake = FakeUpstream::empty();
        fake.with_articles(variants);
        let out = services(&fake, Profile::None)
            .search(q("неустойка ст. 333 ГК"), token())
            .await
            .unwrap();
        assert!(
            fake.searches().iter().all(|r| {
                r.query.text.as_deref() == Some("неустойка ст. 333 ГК") && r.query.article.is_none()
            }),
            "{variants:?}"
        );
        assert!(out.article.is_none() && out.article_variants.is_empty());
        assert_eq!(out.hints.len(), 1, "{:?}", out.hints);
        assert!(out.hints[0].contains("передайте её в параметр article"));
    }
}

/// Юридическая запись статьи приводится к виду сайта; о части и пункте,
/// которых в фильтре нет, сказано в примечании.
#[tokio::test]
async fn article_part_is_dropped_with_a_note() {
    let fake = FakeUpstream::new(|r| Ok(paged(r, 3)));
    let fraud = "Статья 159. Мошенничество(УК РФ)";
    fake.with_articles(&[fraud]);
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                article: Some("ч. 1 ст. 159 УК РФ".into()),
                scope: Some(Scope::Regular),
                ..Default::default()
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.article.as_deref(), Some(fraud));
    assert_eq!(fake.article_calls.lock().unwrap()[0].1, "159 УК РФ");
    assert!(
        out.notes.iter().any(|n| n.contains("част")),
        "{:?}",
        out.notes
    );
}

/// Суд арбитражный, а регион арбитражу не подходит: виноват регион, а не суд.
#[tokio::test]
async fn court_lost_to_area_is_explained() {
    let fake = FakeUpstream::empty();
    fake.with_courts(Section::Arbitral, "9 ААС", &[AAS9]);
    let e = services(&fake, Profile::None)
        .search(
            SearchInput {
                court: Some("9 ААС".into()),
                area: Some("Алтайский край".into()),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownFilterValue);
    assert!(
        e.message.contains("ищется в разделе arbitral") && e.message.contains("area"),
        "{}",
        e.message
    );
    assert!(
        e.action.as_deref().unwrap_or_default().contains("area"),
        "{:?}",
        e.action
    );
    assert!(fake.searches().is_empty());
}

/// Апелляцию и кассацию арбитража sudact не размечает: при отборе гражданских
/// дел такие карточки показываются с примечанием, а не пропадают.
#[tokio::test]
async fn civil_keeps_unlabelled_commercial_cards() {
    let fake = FakeUpstream::new(|r| {
        let mut p = paged(r, 6);
        for (i, c) in p.cards.iter_mut().enumerate() {
            c.category = match i % 3 {
                0 => Some("Гражданские".into()),
                1 => Some("Административные".into()),
                _ => None,
            };
        }
        Ok(p)
    });
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                scope: Some(Scope::Arbitral),
                proceeding: Some(Proceeding::Civil),
                ..q("поставка")
            },
            token(),
        )
        .await
        .unwrap();
    let s = &out.sections[0];
    assert_eq!(s.results.len(), 4);
    assert_eq!(s.rejected.get("Административные"), Some(&2));
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("без категории (2)") && n.contains("arbitral")),
        "{:?}",
        out.notes
    );
}

/// «Омская область» — не часть «Костромской»: у мировых судей такого
/// региона нет, и чужой регион вместо него не подставляется.
#[tokio::test]
async fn area_is_matched_by_words() {
    let fake = FakeUpstream::empty();
    let svc = services(&fake, Profile::None);
    for area in ["Омская", "Омская область", "Алания"] {
        svc.search(
            SearchInput {
                scope: Some(Scope::Regular),
                area: Some(area.into()),
                ..q("неустойка")
            },
            token(),
        )
        .await
        .unwrap_or_else(|e| panic!("{area}: {}", e.message));
    }
}

/// Ответ MCP ограничен: при четырёх разделах limit = 50 не поместился бы, и
/// курсор увёл бы мимо срезанных карточек. Берётся столько, сколько войдёт.
#[tokio::test]
async fn limit_is_divided_between_sections_and_cursor_skips_nothing() {
    let fake = FakeUpstream::new(|r| Ok(paged(r, 40)));
    let svc = services(&fake, Profile::None);
    let input = SearchInput {
        scope: Some(Scope::All),
        limit: Some(50),
        ..q("неустойка")
    };
    let mut seen: Vec<String> = Vec::new();
    let mut cursor = None;
    let mut calls = 0;
    loop {
        let out = svc
            .search_within(
                SearchInput {
                    cursor: cursor.clone(),
                    ..input.clone()
                },
                Some(40_000),
                token(),
            )
            .await
            .unwrap();
        calls += 1;
        if calls == 1 {
            assert_eq!(out.sections.len(), 4);
            assert!(out.sections.iter().all(|s| s.results.len() == 15));
            assert!(
                out.notes
                    .iter()
                    .any(|n| n.contains("limit = 50 при 4 разделах") && n.contains("взято по 15")),
                "{:?}",
                out.notes
            );
        }
        seen.extend(
            out.sections
                .iter()
                .flat_map(|s| s.results.iter().map(|c| c.doc_id.to_string())),
        );
        cursor = out.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    let total = seen.len();
    seen.sort();
    seen.dedup();
    assert_eq!((total, seen.len()), (160, 160));

    // Один раздел и вызов без предела ответа берут, сколько просили.
    for (scope, room) in [(Scope::Regular, Some(40_000)), (Scope::All, None)] {
        let out = svc
            .search_within(
                SearchInput {
                    scope: Some(scope),
                    ..input.clone()
                },
                room,
                token(),
            )
            .await
            .unwrap();
        assert!(out.sections.iter().all(|s| s.results.len() == 40));
    }
}

/// Регион вместо судебного округа: арбитраж пропущен, а ответ называет округ и
/// говорит, как спросить арбитраж.
#[tokio::test]
async fn region_for_arbitral_names_the_district() {
    let fake = FakeUpstream::empty();
    let svc = services(&fake, Profile::None);
    let ask = |scope| SearchInput {
        scope: Some(scope),
        area: Some("Свердловская область".into()),
        ..q("неустойка")
    };
    let out = svc.search(ask(Scope::All), token()).await.unwrap();
    let s = out
        .sections_skipped
        .iter()
        .find(|s| s.section == Section::Arbitral)
        .unwrap();
    assert!(
        s.reason.contains("Уральский судебный округ") && s.reason.contains("scope=arbitral"),
        "{}",
        s.reason
    );
    let e = svc.search(ask(Scope::Arbitral), token()).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownFilterValue);
    assert_eq!(e.suggestions, vec!["Уральский судебный округ"]);
}

/// Без текста запроса карточки короче, но при четырёх разделах и они не
/// помещаются все: предел действует, и курсор ведёт к следующей.
#[tokio::test]
async fn limit_is_divided_without_query_text_too() {
    let fake = FakeUpstream::new(|r| Ok(paged(r, 60)));
    fake.with_articles(&[ART_333]);
    let out = services(&fake, Profile::None)
        .search_within(
            SearchInput {
                article: Some("333 ГК".into()),
                limit: Some(50),
                ..Default::default()
            },
            Some(40_000),
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.sections.len(), 4);
    assert!(
        out.sections.iter().all(|s| s.results.len() == 32),
        "{:?}",
        out.sections
            .iter()
            .map(|s| s.results.len())
            .collect::<Vec<_>>()
    );
}

/// Статью из query перенёс сервер: советы называют её явно, иначе «тот же
/// вызов без query» был бы пустым.
#[tokio::test]
async fn next_steps_name_the_moved_article() {
    let fake = FakeUpstream::empty();
    fake.with_articles(&[ART_333]);
    let out = services(&fake, Profile::None)
        .search(q("неустойка аренда склад 333 ГК"), token())
        .await
        .unwrap();
    for step in [
        "без query, article: «333 ГК»: все акты с упоминанием статьи",
        "query короче: два самых характерных слова из «неустойка аренда склад», article: «333 ГК»",
    ] {
        assert!(
            out.next_steps.iter().any(|s| s == step),
            "{:?}",
            out.next_steps
        );
    }
}

/// Часть после номера статьи — не номер статьи.
#[tokio::test]
async fn part_after_the_article_is_not_the_article() {
    let fake = FakeUpstream::new(|r| Ok(paged(r, 3)));
    let fraud = "Статья 159. Мошенничество(УК РФ)";
    fake.with_articles(&["Статья 1. Уголовное законодательство(УК РФ)", fraud]);
    let out = services(&fake, Profile::None)
        .search(q("мошенничество ст. 159 ч. 1 УК РФ"), token())
        .await
        .unwrap();
    assert_eq!(out.article.as_deref(), Some(fraud));
    assert!(
        fake.searches()
            .iter()
            .all(|r| r.query.text.as_deref() == Some("мошенничество"))
    );
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("часть и пункт не учтены"))
    );
}

/// Выдача, где страницы `hollow` пусты: сайт считает найденными и акты,
/// которых не показывает.
fn with_gaps(total: u64, hollow: &'static [u32]) -> std::sync::Arc<FakeUpstream> {
    FakeUpstream::new(move |r| {
        let n = if hollow.contains(&r.page) { 0 } else { 8 };
        let more = u64::from(r.page) * 10 < total;
        Ok(page(r.section, r.page, n, total, more))
    })
}

/// Пустая страница внутри выдачи — не её конец: листание идёт дальше.
#[tokio::test]
async fn empty_pages_inside_the_listing_are_passed() {
    let input = SearchInput {
        scope: Some(Scope::Regular),
        limit: Some(10),
        ..q("бензопила дефект возврат")
    };
    let fake = with_gaps(807, &[2, 3]);
    let out = services(&fake, Profile::None)
        .search(input.clone(), token())
        .await
        .unwrap();
    assert_eq!(fake.pages_of(Section::Regular), [1, 2, 3, 4]);
    assert_eq!(out.sections[0].results.len(), 10);
    assert!(out.next_cursor.is_some());
    let note = out.notes.iter().find(|n| n.contains("верхняя граница"));
    assert!(
        note.is_some_and(|n| n.contains("— 2, 3.")),
        "{:?}",
        out.notes
    );

    // Пусто и после запаса страниц: найденное не объявляется отсутствующим.
    let fake = with_gaps(807, &[1, 2, 3, 4, 5, 6]);
    let out = services(&fake, Profile::None)
        .search(input, token())
        .await
        .unwrap();
    assert_eq!(fake.pages_of(Section::Regular), [1, 2, 3, 4]);
    let s = &out.sections[0];
    assert_eq!((s.status, s.total_found), (SectionStatus::Empty, Some(807)));
    assert!(out.next_cursor.is_some());
    assert!(out.next_steps[0].contains("cursor"), "{:?}", out.next_steps);
    let (text, _) = sudact_mcp::mcp::render::respond(out, 40_000).unwrap();
    assert!(text.contains("найдено 807, но"), "{text}");
    assert!(!text.contains("в sudact не найдено"), "{text}");
}

/// В обзоре нескольких разделов сверх обычного берётся одна страница.
#[tokio::test]
async fn overview_passes_one_empty_page() {
    let fake = with_gaps(807, &[1, 2, 3, 4, 5, 6]);
    services(&fake, Profile::None)
        .search(
            SearchInput {
                scope: Some(Scope::All),
                limit: Some(10),
                ..q("бензопила дефект возврат")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(fake.pages_of(Section::Regular), [1, 2, 3]);
}

/// В обзоре нескольких разделов неполная страница не добирается: ради пары
/// карточек ждал бы весь ответ. Один раздел добирает `limit` до конца.
#[tokio::test]
async fn overview_does_not_wait_for_a_few_more_cards() {
    for (scope, first, pages) in [
        (Scope::All, 7, vec![1]),
        (Scope::All, 1, vec![1]),
        (Scope::All, 0, vec![1, 2]),
        (Scope::Regular, 7, vec![1, 2]),
    ] {
        let fake = FakeUpstream::new(move |r| {
            if r.section != Section::Regular {
                return Ok(empty(r.section, r.page));
            }
            let n = if r.page == 1 { first } else { 10 };
            Ok(page(r.section, r.page, n, 500, true))
        });
        let out = services(&fake, Profile::None)
            .search(
                SearchInput {
                    scope: Some(scope),
                    limit: Some(10),
                    ..q("протечка кровли")
                },
                token(),
            )
            .await
            .unwrap();
        assert_eq!(fake.pages_of(Section::Regular), pages, "{scope:?}, {first}");
        let shown = out
            .sections
            .iter()
            .find(|s| s.section == Section::Regular)
            .map(|s| s.results.len());
        assert_eq!(shown, Some(if pages.len() == 1 { first } else { 10 }));
        assert!(out.next_cursor.is_some());
    }
}

/// Последняя страница пуста, и выдача на ней кончилась: продолжение не обещается.
#[tokio::test]
async fn empty_last_page_does_not_promise_more() {
    let fake = with_gaps(5, &[1]);
    let out = services(&fake, Profile::None)
        .search(
            SearchInput {
                scope: Some(Scope::Magistrate),
                ..q("бензопила дефект возврат")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.next_cursor, None);
    let note = out
        .notes
        .iter()
        .find(|n| n.contains("верхняя граница"))
        .unwrap();
    assert!(!note.contains("не конец выдачи"), "{note}");
}

/// Курсор прежней версии не принимается: позиции в нём значили другое.
#[tokio::test]
async fn cursor_of_another_version_is_rejected() {
    let fake = with_gaps(807, &[]);
    let svc = services(&fake, Profile::None);
    let input = SearchInput {
        scope: Some(Scope::Regular),
        ..q("бензопила дефект возврат")
    };
    let cursor = svc
        .search(input.clone(), token())
        .await
        .unwrap()
        .next_cursor
        .unwrap();
    let old = String::from_utf8(hex::decode(&cursor).unwrap())
        .unwrap()
        .replacen("\"v\":2", "\"v\":1", 1);
    let e = svc
        .search(
            SearchInput {
                cursor: Some(hex::encode(old)),
                ..input
            },
            token(),
        )
        .await
        .unwrap_err();
    assert!(e.message.contains("другой версии"), "{}", e.message);
}
