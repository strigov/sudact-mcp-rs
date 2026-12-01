//! `sudact_find_case` на эталонной выдаче по номеру дела `А60-5533/2025`.

mod services_common;

use std::sync::Arc;

use services_common::*;
use sudact_mcp::api::{FindCaseInput, MatchedBy, Scope};
use sudact_mcp::assets::Profile;
use sudact_mcp::domain::{ErrorCode, Section, UpstreamError};

const CASE: &str = "А60-5533/2025";
const ACT: &str = "Xvp5mILFKRHb";
const FIRST: &str = "FirstInst01";
const COURT: &str = "Семнадцатый арбитражный апелляционный суд";

/// Арбитраж отдаёт эталонную выдачу по номеру дела, остальные разделы пусты.
/// У акта апелляции в блоке документов дела — решение первой инстанции.
fn fake(case_in_header: &str) -> Arc<FakeUpstream> {
    let fake = FakeUpstream::new(|r| {
        Ok(match r.section {
            Section::Arbitral => fixture_page(
                Section::Arbitral,
                r.page,
                "doc_ajax_arbitral_case_number.json",
            ),
            s => empty(s, r.page),
        })
    });
    fake.with_decision(decision(
        Section::Arbitral,
        ACT,
        "Определение от 16 декабря 2025 г. 17 ААС",
        header_with(
            Some(case_in_header),
            Some(ymd(2025, 12, 10)),
            Some(ymd(2025, 12, 17)),
            Some(COURT),
        ),
        vec![related(
            Section::Arbitral,
            FIRST,
            "Решение от 1 сентября 2025 г. по делу № А60-5533/2025",
        )],
    ));
    fake
}

fn input(case_number: &str) -> FindCaseInput {
    FindCaseInput {
        case_number: case_number.to_string(),
        ..Default::default()
    }
}

#[tokio::test]
async fn acts_similar_numbers_and_related() {
    let fake = fake(CASE);
    let out = services(&fake, Profile::None)
        .find_case(input("A60 - 5533/2025"), token())
        .await
        .unwrap();
    assert_eq!(out.case_number, CASE);
    assert_eq!(out.status, "found");
    assert_eq!(out.source, "sudact");
    // Поиск — по нормализованному номеру во всех практических разделах.
    assert_eq!(fake.searched_sections().len(), 4);
    assert!(
        fake.searches()
            .iter()
            .all(|r| r.query.case_number.as_deref() == Some(CASE) && r.query.text.is_none())
    );

    let ids: Vec<&str> = out.acts.iter().map(|a| a.card.doc_id.as_str()).collect();
    // По дате: решение первой инстанции (сентябрь) раньше апелляции (декабрь).
    assert_eq!(ids, vec![FIRST, ACT]);
    let act = &out.acts[1];
    assert_eq!(act.matched_by, MatchedBy::Snippet);
    assert!(act.header.is_some());
    assert_eq!(act.requisite_match, None);
    assert!(act.card.snippet.chars().count() <= 300);
    let rel = &out.acts[0];
    assert_eq!(rel.matched_by, MatchedBy::Related);
    assert_eq!(rel.related_from.as_ref().map(|d| d.as_str()), Some(ACT));
    assert_eq!(
        rel.card.url,
        format!("https://sudact.ru/arbitral/doc/{FIRST}/")
    );
    assert!(rel.card.court.is_none() && rel.card.case_number.is_none());

    // Акт другого дела из нестрогого поиска сайта — отдельно.
    assert_eq!(out.similar_numbers.len(), 1);
    assert_eq!(
        out.similar_numbers[0].case_number.as_deref(),
        Some("А60-8698/2025")
    );
    assert!(out.companion_hint.is_none());
    // Без реквизитов читается только найденный акт.
    assert_eq!(fake.decision_refs().len(), 1);
}

#[tokio::test]
async fn requisites_compare_with_both_header_dates() {
    // Дата совпала с датой изготовления в полном объёме.
    let fake = fake(CASE);
    let svc = services(&fake, Profile::None);
    let out = svc
        .find_case(
            FindCaseInput {
                date: Some("17.12.2025".into()),
                court: Some("Семнадцатый арбитражный апелляционный суд".into()),
                ..input(CASE)
            },
            token(),
        )
        .await
        .unwrap();
    let act = out
        .acts
        .iter()
        .find(|a| a.card.doc_id.as_str() == ACT)
        .unwrap();
    assert_eq!(act.requisite_match, Some(true));
    // Ради сверки прочитан и акт из блока документов дела (его в источнике нет).
    assert_eq!(fake.decision_refs().len(), 2);
    assert!(out.notes.iter().any(|n| n.contains(FIRST)));

    // Дата объявления резолютивной части — тоже совпадение.
    let out = svc
        .find_case(
            FindCaseInput {
                date: Some("2025-12-10".into()),
                ..input(CASE)
            },
            token(),
        )
        .await
        .unwrap();
    let act = out
        .acts
        .iter()
        .find(|a| a.card.doc_id.as_str() == ACT)
        .unwrap();
    assert_eq!(act.requisite_match, Some(true));

    // Дата только из заголовка сайта (16 декабря) — не совпадение.
    let out = svc
        .find_case(
            FindCaseInput {
                date: Some("2025-12-16".into()),
                ..input(CASE)
            },
            token(),
        )
        .await
        .unwrap();
    let act = out
        .acts
        .iter()
        .find(|a| a.card.doc_id.as_str() == ACT)
        .unwrap();
    assert_eq!(act.requisite_match, Some(false));
    assert_eq!(out.status, "found");

    // Другой суд — не совпадение.
    let out = svc
        .find_case(
            FindCaseInput {
                court: Some("Арбитражный суд Свердловской области".into()),
                ..input(CASE)
            },
            token(),
        )
        .await
        .unwrap();
    let act = out
        .acts
        .iter()
        .find(|a| a.card.doc_id.as_str() == ACT)
        .unwrap();
    assert_eq!(act.requisite_match, Some(false));

    let e = svc
        .find_case(
            FindCaseInput {
                date: Some("вчера".into()),
                ..input(CASE)
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
}

#[tokio::test]
async fn header_with_other_number_moves_act_to_similar() {
    let fake = fake("А60-9999/2025");
    let out = services(&fake, Profile::None)
        .find_case(input(CASE), token())
        .await
        .unwrap();
    assert_eq!(out.status, "not_found");
    assert!(out.acts.is_empty());
    assert_eq!(out.notes[0], "в sudact не найден");
    let similar: Vec<&str> = out
        .similar_numbers
        .iter()
        .map(|c| c.doc_id.as_str())
        .collect();
    assert!(similar.contains(&ACT));
    // Документы чужого дела не добавляются.
    assert!(!similar.contains(&FIRST));
}

#[tokio::test]
async fn not_found_is_strict() {
    let fake = FakeUpstream::empty();
    let out = services(&fake, Profile::None)
        .find_case(
            FindCaseInput {
                date: Some("2025-12-17".into()),
                ..input("2-12729/2025")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.status, "not_found");
    assert!(out.acts.is_empty());
    assert_eq!(out.notes, vec!["в sudact не найден".to_string()]);
    assert!(fake.decision_refs().is_empty());

    let e = services(&fake, Profile::None)
        .find_case(input("без номера"), token())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);

    // Раздел законодательства номер дела не ищет.
    let e = services(&fake, Profile::None)
        .find_case(
            FindCaseInput {
                scope: Some(Scope::Law),
                ..input(CASE)
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
}

#[tokio::test]
async fn section_failure_is_not_not_found() {
    // Сбой в единственном разделе с актами — ошибка, а не «не найден».
    let fake = FakeUpstream::new(|r| match r.section {
        Section::Arbitral => Err(UpstreamError::Unavailable {
            reason: "HTTP 502".into(),
            retry_after: None,
        }),
        s => Ok(empty(s, r.page)),
    });
    let e = services(&fake, Profile::None)
        .find_case(input(CASE), token())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::UpstreamUnavailable);

    // Сбой в другом разделе при найденных актах — примечание.
    let fake = FakeUpstream::new(|r| match r.section {
        Section::Regular => Err(UpstreamError::Timeout("doc_ajax".into())),
        Section::Arbitral => Ok(fixture_page(
            Section::Arbitral,
            r.page,
            "doc_ajax_arbitral_case_number.json",
        )),
        s => Ok(empty(s, r.page)),
    });
    let out = services(&fake, Profile::None)
        .find_case(input(CASE), token())
        .await
        .unwrap();
    assert_eq!(out.status, "found");
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("раздел regular") && n.contains("upstream_timeout"))
    );
    // Текст акта прочитать не удалось — привязка по фрагменту остаётся.
    assert_eq!(out.acts[0].matched_by, MatchedBy::Snippet);
    assert!(out.acts[0].header.is_none());
}

#[tokio::test]
async fn companion_hint_in_casuslegal_profile() {
    let fake = fake(CASE);
    let out = services(&fake, Profile::Casuslegal)
        .find_case(input(CASE), token())
        .await
        .unwrap();
    let h = out.companion_hint.expect("подсказка");
    assert_eq!(h.tool, "okrug_search_practice");
    assert_eq!(h.arguments["query"], CASE);
    assert!(!fake.searched_sections().contains(&Section::Vsrf));

    let fake = FakeUpstream::empty();
    let out = services(&fake, Profile::Casuslegal)
        .find_case(input("2-12729/2025"), token())
        .await
        .unwrap();
    let h = out.companion_hint.expect("подсказка");
    assert_eq!(h.tool, "casuslegal_search_practice");
    assert_eq!(h.arguments["query"], "2-12729/2025");
}
