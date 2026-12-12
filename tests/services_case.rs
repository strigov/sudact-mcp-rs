//! `sudact_find_case` на эталонной выдаче по номеру дела `А60-5533/2025`.

mod services_common;

use std::sync::Arc;
use std::time::Duration;

use services_common::*;
use sudact_mcp::api::{FindCaseInput, FindCaseOutput, MatchedBy, Scope};
use sudact_mcp::assets::Profile;
use sudact_mcp::domain::{Card, ErrorCode, Section, UpstreamError};
use sudact_mcp::mcp::render::Render;
use sudact_mcp::services::ServicesConfig;

const CASE: &str = "А60-5533/2025";
const ACT: &str = "Xvp5mILFKRHb";
const FIRST: &str = "FirstInst01";
const COURT: &str = "Семнадцатый арбитражный апелляционный суд";

const OTHER: &str = "zhUOWuBZl5Zg";

/// Арбитраж отдаёт эталонную выдачу по номеру дела, остальные разделы пусты.
/// У акта апелляции в блоке документов дела — решение первой инстанции.
fn fake(case_in_header: &str) -> Arc<FakeUpstream> {
    fake_with(Some(case_in_header), false)
}

/// Как [`fake`]; `blank` — у карточки акта апелляции пустой фрагмент, и номер
/// дела виден только в шапке текста (заголовок арбитражного акта без номера).
fn fake_with(case_in_header: Option<&str>, blank: bool) -> Arc<FakeUpstream> {
    let fake = FakeUpstream::new(move |r| {
        Ok(match r.section {
            Section::Arbitral => {
                let mut p = fixture_page(
                    Section::Arbitral,
                    r.page,
                    "doc_ajax_arbitral_case_number.json",
                );
                if blank {
                    for c in p.cards.iter_mut().filter(|c| c.doc_id.as_str() == ACT) {
                        c.snippet.clear();
                        c.case_number = None;
                    }
                }
                p
            }
            s => empty(s, r.page),
        })
    });
    fake.with_decision(decision(
        Section::Arbitral,
        ACT,
        "Определение от 16 декабря 2025 г. 17 ААС",
        header_with(
            case_in_header,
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

/// Арбитражная выдача из заданных карточек; остальные разделы пусты.
fn fake_cards(cards: Vec<Card>) -> Arc<FakeUpstream> {
    FakeUpstream::new(move |r| {
        Ok(match r.section {
            Section::Arbitral => {
                let mut p = page(Section::Arbitral, r.page, 0, cards.len() as u64, false);
                p.cards = cards.clone();
                p
            }
            s => empty(s, r.page),
        })
    })
}

fn similar_ids(out: &FindCaseOutput) -> Vec<&str> {
    out.similar_numbers
        .iter()
        .map(|c| c.doc_id.as_str())
        .collect()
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

#[tokio::test]
async fn number_only_in_header_is_found() {
    // Заголовок арбитражного акта без номера, фрагмент пуст: номер дела есть
    // только в шапке. Такой акт — акт дела (architecture.md, 8.5), а не
    // «похожий номер».
    let fake = fake_with(Some(CASE), true);
    let out = services(&fake, Profile::None)
        .find_case(input(CASE), token())
        .await
        .unwrap();
    assert_eq!(out.status, "found");
    let act = out
        .acts
        .iter()
        .find(|a| a.card.doc_id.as_str() == ACT)
        .expect("акт дела");
    assert_eq!(act.matched_by, MatchedBy::Header);
    assert!(act.header.is_some());
    // Блок документов дела у такого акта тоже учитывается.
    assert!(out.acts.iter().any(|a| a.card.doc_id.as_str() == FIRST));
    // Карточка с номером другого дела не читается.
    assert_eq!(similar_ids(&out), vec![OTHER]);
    assert_eq!(fake.decision_refs().len(), 1);
    assert!(!out.notes.iter().any(|n| n.contains("в sudact не найден")));

    // С реквизитами — сверка по шапке.
    let fake = fake_with(Some(CASE), true);
    let out = services(&fake, Profile::None)
        .find_case(
            FindCaseInput {
                date: Some("17.12.2025".into()),
                court: Some(COURT.into()),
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
    assert_eq!(act.matched_by, MatchedBy::Header);
    assert_eq!(act.requisite_match, Some(true));
}

#[tokio::test]
async fn number_only_in_head_text_is_found() {
    // Шапка без распознанного номера, но строка шапки называет номер дела.
    let fake = fake_with(None, true);
    let mut d = decision(
        Section::Arbitral,
        ACT,
        "Определение от 16 декабря 2025 г. 17 ААС",
        header_with(None, None, None, None),
        Vec::new(),
    );
    d.text = format!("17 декабря 2025 года Дело № {CASE}\nУСТАНОВИЛ:\nописание");
    d.parts = sudact_mcp::parse::mark_parts(&d.text);
    fake.with_decision(d);
    let out = services(&fake, Profile::None)
        .find_case(input(CASE), token())
        .await
        .unwrap();
    assert_eq!(out.status, "found");
    assert_eq!(out.acts.len(), 1);
    assert_eq!(out.acts[0].matched_by, MatchedBy::Header);
}

#[tokio::test]
async fn header_of_unnumbered_card_with_other_number_is_similar() {
    // Прочитанная шапка показала другое дело: акт — среди похожих номеров,
    // ответ — строгое «в sudact не найден» (непроверенных карточек нет).
    let fake = fake_with(Some("А60-9999/2025"), true);
    let out = services(&fake, Profile::None)
        .find_case(input(CASE), token())
        .await
        .unwrap();
    assert_eq!(out.status, "not_found");
    assert!(out.acts.is_empty());
    assert_eq!(out.notes, vec!["в sudact не найден".to_string()]);
    let similar = similar_ids(&out);
    assert!(similar.contains(&ACT) && similar.contains(&OTHER));
    assert!(!similar.contains(&FIRST));
}

#[tokio::test]
async fn unchecked_unnumbered_card_is_not_bare_not_found() {
    // Шапку карточки без номера прочитать не удалось: голое «не найден»
    // выдало бы непроверенный акт за отсутствие дела.
    let fake = fake_with(Some(CASE), true);
    fake.with_decision_error(
        Section::Arbitral,
        ACT,
        UpstreamError::Unavailable {
            reason: "HTTP 502".into(),
            retry_after: None,
        },
    );
    let out = services(&fake, Profile::None)
        .find_case(input(CASE), token())
        .await
        .unwrap();
    assert_eq!(out.status, "not_found");
    assert!(out.acts.is_empty());
    assert_eq!(out.notes[0], "в sudact не найден");
    assert!(out.notes.len() > 1, "{:?}", out.notes);
    assert!(
        out.notes[1].contains(ACT) && out.notes[1].contains("не проверен"),
        "{:?}",
        out.notes
    );
    assert!(similar_ids(&out).contains(&ACT));
}

#[tokio::test]
async fn unnumbered_card_past_deadline_is_unchecked() {
    // Срок ответа исчерпан до чтения шапок: карточка без номера не проверена,
    // и это сказано рядом с «не найден».
    let fake = fake_with(Some(CASE), true);
    let cfg = ServicesConfig {
        deadline: Duration::ZERO,
        ..config(Profile::None)
    };
    let out = services_with(&fake, cfg, memory_store())
        .find_case(input(CASE), token())
        .await
        .unwrap();
    assert!(fake.decision_refs().is_empty());
    assert_eq!(out.status, "not_found");
    assert_eq!(out.notes[0], "в sudact не найден");
    assert!(out.notes[1].contains(ACT), "{:?}", out.notes);
    assert!(
        out.notes.iter().any(|n| n.contains("не осталось времени")),
        "{:?}",
        out.notes
    );
}

#[tokio::test]
async fn unnumbered_cards_are_read_within_budget() {
    // Шесть карточек без номера: шапки читаются в пределах бюджета, остальные
    // названы непроверенными.
    let ids = [
        "NoNum0000001",
        "NoNum0000002",
        "NoNum0000003",
        "NoNum0000004",
        "NoNum0000005",
        "NoNum0000006",
    ];
    let cards = ids
        .iter()
        .map(|d| {
            card(
                Section::Arbitral,
                d,
                "Определение от 16 декабря 2025 г. 17 ААС",
                "",
            )
        })
        .collect();
    let fake = fake_cards(cards);
    for d in ids {
        fake.with_decision(decision(
            Section::Arbitral,
            d,
            "Определение",
            header_with(Some("А60-1/2025"), None, None, None),
            Vec::new(),
        ));
    }
    let out = services(&fake, Profile::None)
        .find_case(input(CASE), token())
        .await
        .unwrap();
    let reads = fake.decision_refs().len();
    assert!((1..ids.len()).contains(&reads), "прочитано {reads}");
    assert_eq!(out.status, "not_found");
    assert_eq!(out.similar_numbers.len(), ids.len());
    assert_eq!(out.notes[0], "в sudact не найден");
    let unchecked = &out.notes[1];
    let listed = ids.iter().filter(|d| unchecked.contains(*d)).count();
    assert_eq!(listed, ids.len() - reads, "{unchecked}");
}

#[tokio::test]
async fn arbitral_number_spellings_match_the_same_case() {
    let title = "Решение от 1 октября 2019 г. по делу № А40-251346/2019";
    let mut c = card(Section::Arbitral, "Moscow000001", title, "");
    c.case_number = Some("А40-251346/2019".into());
    // Тот же номер: двузначный год, суффикс судьи и регистрационный номер.
    for asked in [
        "А40-251346/2019",
        "А40-251346/19",
        "A40-251346/2019-45-1234",
        "А40-251346/19-45-1234",
        "А40-251346/19-71-123Б",
    ] {
        let fake = fake_cards(vec![c.clone()]);
        let out = services(&fake, Profile::None)
            .find_case(input(asked), token())
            .await
            .unwrap();
        assert_eq!(out.status, "found", "{asked}");
        assert_eq!(out.acts[0].matched_by, MatchedBy::Title, "{asked}");
    }
    // Другие дела не совпадают: другой год, другой номер, другой суд.
    for asked in [
        "А40-251346/2018",
        "А40-251346/18",
        "А40-251346/18-45-1234",
        "А40-25134/2019",
        "А41-251346/2019",
    ] {
        let fake = fake_cards(vec![c.clone()]);
        let out = services(&fake, Profile::None)
            .find_case(input(asked), token())
            .await
            .unwrap();
        assert_eq!(out.status, "not_found", "{asked}");
        assert_eq!(similar_ids(&out), vec!["Moscow000001"], "{asked}");
        assert!(fake.decision_refs().is_empty(), "{asked}");
    }

    // Номер с суффиксом во фрагменте совпадает с тем же номером в запросе.
    let c = card(
        Section::Arbitral,
        "Moscow000002",
        "Определение от 2 октября 2019 г. АС города Москвы",
        "Дело № А40-251346/19-45-1234 рассмотрев",
    );
    let fake = fake_cards(vec![c]);
    let out = services(&fake, Profile::None)
        .find_case(input("А40-251346/19-45-1234"), token())
        .await
        .unwrap();
    assert_eq!(out.status, "found");
    assert_eq!(out.acts[0].matched_by, MatchedBy::Snippet);
}

#[tokio::test]
async fn header_with_short_year_and_suffix_keeps_the_act() {
    // Шапка пишет номер с двузначным годом и суффиксом — это то же дело.
    let fake = fake("А60-5533/25-45-1234");
    let out = services(&fake, Profile::None)
        .find_case(input(CASE), token())
        .await
        .unwrap();
    assert_eq!(out.status, "found");
    assert!(out.acts.iter().any(|a| a.card.doc_id.as_str() == ACT));
    assert!(!similar_ids(&out).contains(&ACT));
}

#[tokio::test]
async fn general_jurisdiction_numbers_are_not_folded() {
    // У номеров общей юрисдикции группы после косой черты — не обязательно
    // год: «05-0300/15/2026» и «05-0300/2015/2026» — разные номера.
    let mut c = card(
        Section::Magistrate,
        "MagNum000001",
        "Постановление № 05-0300/2015/2026",
        "",
    );
    c.case_number = Some("05-0300/2015/2026".into());
    let fake = FakeUpstream::new(move |r| {
        Ok(match r.section {
            Section::Magistrate => {
                let mut p = page(Section::Magistrate, r.page, 0, 1, false);
                p.cards = vec![c.clone()];
                p
            }
            s => empty(s, r.page),
        })
    });
    let out = services(&fake, Profile::None)
        .find_case(input("05-0300/15/2026"), token())
        .await
        .unwrap();
    assert_eq!(out.status, "not_found");
    assert_eq!(similar_ids(&out), vec!["MagNum000001"]);
}

#[tokio::test]
async fn multi_part_number_in_title_is_not_a_shorter_case() {
    let fake = FakeUpstream::new(|r| {
        let mut p = empty(r.section, r.page);
        if r.section == Section::Magistrate {
            p = page(r.section, r.page, 1, 1, false);
            p.cards[0].sudact_title = "Постановление № 05-0300/15/2026".into();
        }
        Ok(p)
    });
    let svc = services(&fake, Profile::None);
    let out = svc.find_case(input("5-300/15"), token()).await.unwrap();
    assert!(out.acts.is_empty());
    assert!(fake.decision_refs().is_empty());

    let out = svc
        .find_case(input("5-300/15/2026"), token())
        .await
        .unwrap();
    assert_eq!(out.acts[0].matched_by, MatchedBy::Title);
}

#[tokio::test]
async fn reference_in_snippet_does_not_override_section_or_arbitral_title() {
    let fake = FakeUpstream::new(|r| {
        let title = match r.section {
            Section::Regular => "Решение от 15 мая 2025 г.",
            Section::Arbitral => "Постановление по делу № А60-9999/2025",
            s => return Ok(empty(s, r.page)),
        };
        let mut p = page(r.section, r.page, 1, 1, false);
        p.cards[0].sudact_title = title.into();
        p.cards[0].snippet = format!("в другом деле № {CASE} рассмотрено");
        Ok(p)
    });
    let out = services(&fake, Profile::None)
        .find_case(input(CASE), token())
        .await
        .unwrap();
    assert!(out.acts.is_empty());
    assert_eq!(out.similar_numbers.len(), 2);
    assert!(fake.decision_refs().is_empty());
}

#[tokio::test]
async fn other_arbitral_header_wins_over_citation_in_head_text() {
    let fake = fake(CASE);
    let mut d = decision(
        Section::Arbitral,
        ACT,
        "Определение",
        header_with(Some("А60-9999/2025"), None, None, None),
        vec![related(Section::Arbitral, FIRST, "Решение")],
    );
    d.text = format!(
        "Дело № А60-9999/2025\nзаявление со ссылкой на дело № {CASE}\nУСТАНОВИЛ:\nописание"
    );
    d.parts = sudact_mcp::parse::mark_parts(&d.text);
    fake.with_decision(d);
    let out = services(&fake, Profile::None)
        .find_case(input(CASE), token())
        .await
        .unwrap();
    assert!(out.acts.is_empty());
    assert!(similar_ids(&out).contains(&ACT));
    assert_eq!(fake.decision_refs().len(), 1);
}

#[tokio::test]
async fn case_page_limit_is_visible_only_if_more_results_exist() {
    for total in [20, 21] {
        let fake = FakeUpstream::new(move |r| {
            let mut p = paged(r, total);
            for card in &mut p.cards {
                card.sudact_title = "Определение по делу № А60-9999/2025".into();
            }
            Ok(p)
        });
        let out = services(&fake, Profile::None)
            .find_case(
                FindCaseInput {
                    scope: Some(Scope::Arbitral),
                    ..input(CASE)
                },
                token(),
            )
            .await
            .unwrap();
        assert_eq!(out.status, "not_found");
        assert_eq!(out.truncated, total > 20);
        if out.truncated {
            assert!(out.render().contains("в просмотренной части выдачи"));
            assert!(!out.render().contains("в sudact не найден"));
        }
        assert_eq!(
            out.notes
                .iter()
                .any(|n| n.contains("arbitral") && n.contains("20")),
            total > 20
        );
        assert_eq!(fake.searches().len(), 2);
        assert!(fake.decision_refs().is_empty());
    }
}

#[tokio::test]
async fn related_act_with_another_arbitral_number_is_not_confirmed() {
    let arb = Section::Arbitral;
    let conflict = "OtherCase001";
    let fake = fake_cards(vec![
        card(arb, ACT, CASE, ""),
        card(arb, conflict, "Решение по делу № А60-9999/2025", ""),
    ]);
    fake.with_decision(decision(
        arb,
        ACT,
        "Определение",
        header_with(Some(CASE), None, None, None),
        vec![
            related(arb, OTHER, "Решение по делу № А60-9999/2025"),
            related(arb, conflict, "Решение"),
            related(arb, FIRST, "Решение"),
        ],
    ));
    fake.with_decision(decision(
        arb,
        FIRST,
        "Решение",
        header_with(Some("А60-9999/2025"), None, None, None),
        vec![],
    ));
    let out = services(&fake, Profile::None)
        .find_case(
            FindCaseInput {
                date: Some("2025-12-17".into()),
                ..input(CASE)
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.acts.len(), 1);
    assert_eq!(out.acts[0].card.doc_id.as_str(), ACT);
    assert!(similar_ids(&out).contains(&FIRST));
    assert!(similar_ids(&out).contains(&conflict));
    assert_eq!(fake.decision_refs().len(), 2);
}

#[tokio::test]
async fn limit_on_similar_numbers_is_reported_separately() {
    let fake = FakeUpstream::new(|r| {
        let mut p = paged(r, 6);
        for card in &mut p.cards {
            card.sudact_title = "Определение по делу № А60-9999/2025".into();
        }
        Ok(p)
    });
    let out = services(&fake, Profile::None)
        .find_case(input(CASE), token())
        .await
        .unwrap();
    assert_eq!(out.status, "not_found");
    assert!(out.truncated);
    assert_eq!(out.similar_numbers.len(), 20);
    assert!(out.notes.iter().any(|n| n.contains("20 из 24")));
    assert!(fake.decision_refs().is_empty());
}
