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
    // Арбитражный номер ищется только там, где может быть акт дела.
    assert_eq!(
        fake.searched_sections(),
        vec![Section::Arbitral, Section::Vsrf]
    );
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
        Section::Vsrf => Err(UpstreamError::Timeout("doc_ajax".into())),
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
            .any(|n| n.contains("раздел vsrf") && n.contains("upstream_timeout"))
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
        assert_ne!(r.section, Section::Regular, "лишний запрос");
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
    assert_eq!(out.similar_numbers.len(), 1);
    assert!(fake.decision_refs().is_empty());
}

/// Номер общей юрисдикции не ищется в арбитраже, как и арбитражный — в общей
/// юрисдикции. Номер производства («17АП-…») и явный `scope` не сужаются.
#[tokio::test]
async fn sections_for_case_number() {
    let fake = FakeUpstream::empty();
    let svc = services(&fake, Profile::None);
    svc.find_case(input("2-12729/2025"), token()).await.unwrap();
    assert_eq!(
        fake.searched_sections(),
        vec![Section::Regular, Section::Magistrate, Section::Vsrf]
    );

    let fake = FakeUpstream::empty();
    services(&fake, Profile::None)
        .find_case(input("17АП-11424/2025-ГК"), token())
        .await
        .unwrap();
    assert_eq!(fake.searched_sections().len(), 4);

    let fake = FakeUpstream::empty();
    services(&fake, Profile::None)
        .find_case(
            FindCaseInput {
                scope: Some(Scope::Regular),
                ..input(CASE)
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(fake.searched_sections(), vec![Section::Regular]);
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
        let mut p = paged(r, 12);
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

/// Карточка суда общей юрисдикции со ссылкой на арбитражное дело: при явном
/// разделе она в «похожих», а не в актах дела.
#[tokio::test]
async fn regular_card_citing_the_case_is_only_similar() {
    let fake = FakeUpstream::new(|r| {
        let mut p = page(r.section, r.page, 1, 1, false);
        p.cards[0].sudact_title = "Решение от 15 мая 2025 г.".into();
        p.cards[0].snippet = format!("в другом деле № {CASE} рассмотрено");
        Ok(p)
    });
    let out = services(&fake, Profile::None)
        .find_case(
            FindCaseInput {
                scope: Some(Scope::Regular),
                ..input(CASE)
            },
            token(),
        )
        .await
        .unwrap();
    assert!(out.acts.is_empty());
    assert_eq!(out.similar_numbers.len(), 1);
    assert!(fake.decision_refs().is_empty());
}

/// Разделы, где арбитражного дела быть не может, не опрашиваются, и об этом сказано.
#[tokio::test]
async fn arbitral_number_skips_sections_with_a_reason() {
    let fake = FakeUpstream::empty();
    let out = services(&fake, Profile::None)
        .find_case(input(CASE), token())
        .await
        .unwrap();
    assert_eq!(out.status, "not_found");
    let skipped: Vec<Section> = out.sections_skipped.iter().map(|s| s.section).collect();
    assert_eq!(skipped, vec![Section::Regular, Section::Magistrate]);
    assert!(out.sections_skipped.iter().all(|s| !s.reason.is_empty()));
}

/// Номер, как его пишут люди: слова вокруг, «N» и тильда мосгорсуда.
#[tokio::test]
async fn case_number_is_read_from_loose_input() {
    for (typed, sent) in [
        ("по делу № 2-123/2025", "2-123/2025"),
        ("дело N 2-123/2025 от 12 мая 2025 г.", "2-123/2025"),
        ("2-123/2025 ~ М-1456/2025", "2-123/2025"),
        ("А-60-5533/2025", CASE),
        ("A60-5533/2025", CASE),
    ] {
        let fake = FakeUpstream::empty();
        let out = services(&fake, Profile::None)
            .find_case(input(typed), token())
            .await
            .unwrap();
        assert_eq!(out.case_number, sent, "{typed}");
        assert!(
            fake.searches()
                .iter()
                .all(|r| r.query.case_number.as_deref() == Some(sent)),
            "{typed}"
        );
    }
}

/// Шапок читается не больше предела; первыми — акты с датой заголовка,
/// ближайшей к искомой, а не первые в выдаче.
#[tokio::test]
async fn acts_near_the_wanted_date_are_read_first() {
    let days = [3, 5, 7, 9, 17, 20];
    let cards: Vec<Card> = days
        .iter()
        .enumerate()
        .map(|(i, d)| {
            card(
                Section::Arbitral,
                &format!("Unnumbered{i:02}"),
                &format!("Определение от {d} декабря 2025 г."),
                "",
            )
        })
        .collect();
    let fake = fake_cards(cards);
    for (i, day) in days.into_iter().enumerate() {
        let other = if i == 4 { CASE } else { "А60-9999/2025" };
        fake.with_decision(decision(
            Section::Arbitral,
            &format!("Unnumbered{i:02}"),
            "Определение",
            header_with(Some(other), None, Some(ymd(2025, 12, day)), Some(COURT)),
            vec![],
        ));
    }
    let out = services(&fake, Profile::None)
        .find_case(
            FindCaseInput {
                date: Some("17.12.2025".into()),
                ..input(CASE)
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.status, "found", "{:?}", out.notes);
    assert_eq!(out.acts.len(), 1);
    assert_eq!(out.acts[0].card.doc_id.as_str(), "Unnumbered04");
    assert_eq!(out.acts[0].matched_by, MatchedBy::Header);
    assert_eq!(out.acts[0].requisite_match, Some(true));
}

/// Номер, который 22 декабря 2026 года нашёлся у двадцати дел разных судов.
const REPEATED: &str = "2-413/2026";
const TARA: &str = "Тарский городской суд (Омская область)";
const UID: &str = "55RS0034-01-2026-000619-75";

fn court_card(section: Section, doc: &str, title: &str, court: &str, snippet: &str) -> Card {
    Card {
        court: Some(court.to_string()),
        ..card(section, doc, title, snippet)
    }
}

/// Сайт с повторяющимся номером: фильтр по суду даёт один акт, апелляция
/// региона — пересмотр этого дела и чужого, поиск без фильтров — чужие суды.
fn repeated_number() -> Arc<FakeUpstream> {
    let r = Section::Regular;
    let title = format!("Решение от 28 июля 2026 г. по делу № {REPEATED}");
    let first = court_card(
        r,
        "TaraFirst001",
        &title,
        TARA,
        &format!("УИД {UID} РЕШЕНИЕ"),
    );
    let oblast = "Омский областной суд (Омская область)";
    let appeal = "Апелляционное определение от 1 октября 2026 г.";
    let instance = format!("(№ дела в суде первой инстанции {REPEATED})");
    let ours = court_card(
        r,
        "OmskAppeal01",
        appeal,
        oblast,
        &format!("УИД {UID} {instance}"),
    );
    let foreign = court_card(
        r,
        "OmskAppeal02",
        appeal,
        oblast,
        &format!("УИД 55RS0001-01-2026-000001-11 {instance}"),
    );
    let elsewhere: Vec<Card> = [
        ("Ржевский городской суд (Тверская область)", "RzhevAct0001"),
        (
            "Норильский городской суд (Красноярский край)",
            "NorilskAct01",
        ),
        (TARA, "TaraFirst001"),
    ]
    .into_iter()
    .map(|(court, doc)| court_card(r, doc, &title, court, ""))
    .collect();
    FakeUpstream::new(move |req| {
        let cards = match (req.section, &req.query.court, &req.query.area) {
            (Section::Regular, Some(c), None) if c == TARA => vec![first.clone()],
            (Section::Regular, None, Some(_)) => vec![ours.clone(), foreign.clone()],
            (Section::Regular, None, None) => elsewhere.clone(),
            _ => return Ok(empty(req.section, req.page)),
        };
        let mut p = page(req.section, req.page, 0, cards.len() as u64, false);
        p.cards = cards;
        Ok(p)
    })
}

fn act_ids(out: &FindCaseOutput) -> Vec<&str> {
    out.acts.iter().map(|a| a.card.doc_id.as_str()).collect()
}

/// Суд назван: номер ищется в нём и среди апелляций его региона, а не по всей
/// стране. Пересмотр привязан по УИД, чужой — в «других судах».
#[tokio::test]
async fn named_court_narrows_a_repeated_number() {
    // Сокращение раскрывается до запроса к автодополнению: сайт его не знает.
    let short = "Тарский горсуд";
    let fake = repeated_number();
    fake.with_courts(Section::Regular, "Тарский городской суд", &[TARA]);
    services(&fake, Profile::None)
        .find_case(
            FindCaseInput {
                court: Some(short.into()),
                ..input(REPEATED)
            },
            token(),
        )
        .await
        .map(|out| assert_eq!(act_ids(&out), ["TaraFirst001", "OmskAppeal01"]))
        .unwrap();

    let fake = repeated_number();
    fake.with_courts(Section::Regular, "Тарский городской суд", &[TARA]);
    let out = services(&fake, Profile::None)
        .find_case(
            FindCaseInput {
                court: Some("Тарский городской суд".into()),
                ..input(REPEATED)
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(act_ids(&out), ["TaraFirst001", "OmskAppeal01"]);
    assert!(out.acts.iter().all(|a| a.uid.as_deref() == Some(UID)));
    assert!(!out.ambiguous);
    let other: Vec<&str> = out.other_courts.iter().map(|c| c.doc_id.as_str()).collect();
    assert_eq!(other, ["OmskAppeal02"]);

    let searches = fake.searches();
    assert_eq!(searches.len(), 2, "{searches:?}");
    assert_eq!(searches[0].query.court.as_deref(), Some(TARA));
    let appeal = &searches[1].query;
    assert!(appeal.court.is_none() && appeal.area.is_some());
    assert_eq!(appeal.instance.as_deref(), Some("20"));
    let skipped: Vec<Section> = out.sections_skipped.iter().map(|s| s.section).collect();
    assert_eq!(
        skipped,
        [Section::Arbitral, Section::Magistrate, Section::Vsrf]
    );

    let text = out.render();
    assert!(
        text.starts_with("Дело 2-413/2026: найдено актов — 2"),
        "{text}"
    );
    assert!(text.contains(&format!("УИД {UID}")), "{text}");
    assert!(
        text.contains("Тот же номер в других судах (1) — обычно это другие дела"),
        "{text}"
    );
    assert!(text.contains("среди актов апелляции региона «Омская область»"));
}

/// Суд не назван: акты разных судов не выдаются за одно дело и не читаются.
#[tokio::test]
async fn repeated_number_without_a_court_is_ambiguous() {
    let fake = repeated_number();
    let out = services(&fake, Profile::None)
        .find_case(input(REPEATED), token())
        .await
        .unwrap();
    assert!(out.ambiguous);
    assert_eq!(out.acts.len(), 3);
    assert!(out.other_courts.is_empty());
    assert!(fake.decision_refs().is_empty());
    assert!(out.notes[0].contains("здесь акты разных дел — не объединяйте их"));
    let text = out.render();
    assert!(
        text.starts_with("Номер 2-413/2026: акты разных дел — 3"),
        "{text}"
    );
}

/// Суд, которого сайт не знает: поиск по всем судам с объяснением, акты
/// других судов — отдельно.
#[tokio::test]
async fn unknown_court_is_searched_everywhere() {
    for (court, acts) in [
        ("Ржевский городской суд", vec!["RzhevAct0001"]),
        ("Кимрский городской суд", vec![]),
    ] {
        let fake = repeated_number();
        fake.with_courts(Section::Regular, "неизвестный", &[]);
        let out = services(&fake, Profile::None)
            .find_case(
                FindCaseInput {
                    court: Some(court.into()),
                    ..input(REPEATED)
                },
                token(),
            )
            .await
            .unwrap();
        assert_eq!(act_ids(&out), acts, "{court}");
        assert_eq!(out.other_courts.len(), 3 - acts.len(), "{court}");
        assert_eq!(out.status == "found", !acts.is_empty(), "{court}");
        if acts.is_empty() {
            // Номер в sudact есть: «в sudact не найдено» было бы неправдой.
            let text = out.render();
            assert!(
                text.starts_with(
                    "Дело 2-413/2026: в названном суде не найдено; тот же номер есть в других судах"
                ),
                "{text}"
            );
            assert!(!text.contains("в sudact не найден"), "{text}");
            assert!(out.notes[0].starts_with("дела 2-413/2026 в названном суде не найдено"));
        }
        assert!(
            out.notes
                .iter()
                .any(|n| n
                    .contains("не найден в автодополнении sudact; номер искался во всех судах")),
            "{:?}",
            out.notes
        );
        // Дела других районных судов ради сверки не читаются.
        assert!(
            fake.decision_refs()
                .iter()
                .all(|d| acts.contains(&d.doc_id.as_str())),
            "{court}"
        );
    }
}

/// Блок «документы по делу» у общей юрисдикции — одинаковые номера региона:
/// суд такого акта проверяется по его тексту.
#[tokio::test]
async fn related_block_of_a_district_court_is_not_the_same_case() {
    let r = Section::Regular;
    let title = format!("Решение от 11 мая 2026 г. по делу № {REPEATED}");
    let agapovka = "Агаповский районный суд (Челябинская область)";
    let only = court_card(r, "Agapovka0001", &title, agapovka, "");
    let fake = FakeUpstream::new(move |req| {
        let mut p = empty(req.section, req.page);
        if req.section == Section::Regular {
            p = page(r, req.page, 0, 1, false);
            p.cards = vec![only.clone()];
        }
        Ok(p)
    });
    for (doc, court, other) in [
        ("Agapovka0001", agapovka, "Magnitka0001"),
        (
            "Magnitka0001",
            "Орджоникидзевский районный суд г. Магнитогорска (Челябинская область)",
            "Agapovka0001",
        ),
    ] {
        let mut d = decision(
            r,
            doc,
            &title,
            header_with(Some(REPEATED), None, None, None),
            vec![related(r, other, &title)],
        );
        d.court = Some(court.to_string());
        fake.with_decision(d);
    }
    let out = services(&fake, Profile::None)
        .find_case(input(REPEATED), token())
        .await
        .unwrap();
    assert_eq!(out.acts.len(), 2);
    assert!(out.ambiguous, "{:?}", out.notes);
    let text = out.render();
    assert!(
        text.contains("тот же номер в блоке сайта «документы по делу»"),
        "{text}"
    );
}

/// Карточка так, как её отдаёт сайт: категория приписана к суду.
fn site_card(section: Section, doc: &str, title: &str, court: &str, snippet: &str) -> Card {
    Card {
        court_canonical: Some(court.to_string()),
        ..court_card(
            section,
            doc,
            title,
            &format!("{court} - Гражданское"),
            snippet,
        )
    }
}

/// Акт, шапка которого разобрана из текста, как в работе.
fn full_text(fake: &FakeUpstream, section: Section, doc: &str, court: &str, text: &str) {
    let mut d = decision(section, doc, "Акт", Default::default(), vec![]);
    d.parts = sudact_mcp::parse::mark_parts(text);
    d.header = sudact_mcp::parse::extract_header(text);
    d.text = text.to_string();
    d.court = Some(court.to_string());
    d.court_canonical = Some(court.to_string());
    fake.with_decision(d);
}

/// Сайт, выдача которого зависит от раздела, суда и того, задан ли регион.
fn site(
    f: impl Fn(Section, Option<&str>, bool) -> Vec<Card> + Send + Sync + 'static,
) -> Arc<FakeUpstream> {
    FakeUpstream::new(move |r| {
        let cards = f(r.section, r.query.court.as_deref(), r.query.area.is_some());
        if cards.is_empty() {
            return Ok(empty(r.section, r.page));
        }
        let mut p = page(r.section, r.page, 0, cards.len() as u64, false);
        p.cards = cards;
        Ok(p)
    })
}

async fn find(fake: &Arc<FakeUpstream>, number: &str, court: Option<&str>) -> FindCaseOutput {
    services(fake, Profile::None)
        .find_case(
            FindCaseInput {
                court: court.map(Into::into),
                ..input(number)
            },
            token(),
        )
        .await
        .unwrap()
}

fn sorted_ids(out: &FindCaseOutput) -> Vec<&str> {
    let mut ids = act_ids(out);
    ids.sort_unstable();
    ids
}

const REG: Section = Section::Regular;
const MAG: Section = Section::Magistrate;
const TARA_TITLE: &str = "Решение № 2-413/2026 от 28 июля 2026 г. по делу № 2-413/2026";
const OMSK: &str = "Омский областной суд (Омская область)";
const ADYGEA: &str = "Верховный Суд Республики Адыгея (Республика Адыгея)";

/// Без суда акты разных дел помечаются, каким бы ни был вид суда: апелляции
/// разных регионов, решение и чужая апелляция, жалобы с собственным номером.
/// Читать их незачем: какое дело нужно, неизвестно.
#[tokio::test]
async fn different_cases_are_marked_for_every_kind_of_court() {
    let adygea = site_card(
        REG,
        "AdygeaApp001",
        "Апелляционное определение № 2-413/2026 33-1056/2026 от 13 апреля 2026 г.",
        ADYGEA,
        "УИД 01RS0004-01-2025-000001-11 (№ дела в суде первой инстанции 2-413/2026)",
    );
    let crimea = site_card(
        REG,
        "KrymAppeal01",
        "Апелляционное определение № 33-4273/2026 от 15 апреля 2026 г.",
        "Верховный Суд Республики Крым (Республика Крым)",
        "УИД 91RS0002-01-2023-000806-68 дело № 2-413/2026",
    );
    let tara = site_card(REG, "TaraFirst001", TARA_TITLE, TARA, &format!("УИД {UID}"));
    let own = |number: &str| -> Vec<Card> {
        [
            ("Ржевский городской суд (Тверская область)", "RzhevAct0001"),
            (
                "Норильский городской суд (Красноярский край)",
                "NorilskAct01",
            ),
        ]
        .into_iter()
        .map(|(court, doc)| {
            let title = format!("Апелляционное определение № {number} от 28 июля 2026 г.");
            site_card(REG, doc, &title, court, "")
        })
        .collect()
    };
    let appeals = ["Омская", "Тверская", "Тульская", "Рязанская"]
        .into_iter()
        .enumerate()
        .map(|(i, region)| {
            site_card(
                REG,
                &format!("Appeal0000{i:02}"),
                "Апелляционное определение № 33-413/2026 от 27 января 2026 г.",
                &format!("{region} областной суд ({region} область)"),
                "дело № 33-413/2026",
            )
        })
        .collect();
    for (number, cards) in [
        (REPEATED, vec![adygea.clone(), crimea]),
        (REPEATED, vec![tara, adygea]),
        ("33-413/2026", appeals),
        ("12-413/2026", own("12-413/2026")),
        ("11-413/2026", own("11-413/2026")),
        ("10-413/2026", own("10-413/2026")),
    ] {
        let count = cards.len();
        let fake = site(move |s, _, _| if s == REG { cards.clone() } else { vec![] });
        let out = find(&fake, number, None).await;
        assert!(out.ambiguous, "{number}: {:?}", act_ids(&out));
        assert_eq!(out.acts.len(), count, "{number}");
        assert!(fake.decision_refs().is_empty(), "{number}");
    }
}

/// Одно дело суда с карточками разных категорий — не «разные дела».
#[tokio::test]
async fn one_case_in_two_categories_is_not_ambiguous() {
    let civil = site_card(REG, "TaraFirst001", TARA_TITLE, TARA, &format!("УИД {UID}"));
    let other = Card {
        court: Some(format!("{TARA} - Административное")),
        ..site_card(
            REG,
            "TaraFirst002",
            "Определение № 2-413/2026 от 1 июля 2026 г. по делу № 2-413/2026",
            TARA,
            &format!("УИД {UID}"),
        )
    };
    let fake = site(move |s, _, _| {
        if s == REG {
            vec![civil.clone(), other.clone()]
        } else {
            vec![]
        }
    });
    let out = find(&fake, REPEATED, None).await;
    assert_eq!(out.acts.len(), 2);
    assert!(!out.ambiguous, "{:?}", out.notes);
}

/// Решение мирового судьи и апелляция районного суда — одно дело: совпал УИД,
/// в карточке или только в тексте.
#[tokio::test]
async fn district_appeal_belongs_to_the_magistrate_case() {
    const PLACE: &str = "Судебный участок № 1 Комсомольского района (Чувашская Республика)";
    const RAION: &str = "Комсомольский районный суд (Чувашская Республика)";
    const CASE_UID: &str = "21MS0001-01-2026-000619-75";
    for (uid_in_card, court) in [(true, Some(PLACE)), (false, Some(PLACE)), (true, None)] {
        let uid = if uid_in_card {
            format!("УИД {CASE_UID} ")
        } else {
            String::new()
        };
        let fake = site(move |s, court, _| match (s, court) {
            (Section::Magistrate, _) => vec![site_card(
                MAG,
                "MagistrAct01",
                "Решение № 2-413/2026 от 10 марта 2026 г. по делу № 2-413/2026",
                PLACE,
                &format!("Дело № 2-413/2026 УИД {CASE_UID} РЕШЕНИЕ"),
            )],
            (Section::Regular, None) => vec![site_card(
                REG,
                "DistrAppeal1",
                "Апелляционное определение № 11-25/2026 от 20 мая 2026 г.",
                RAION,
                &format!("{uid}Дело № 11-25/2026 (№ 2-413/2026) АПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ"),
            )],
            _ => vec![],
        });
        fake.with_courts(MAG, PLACE, &[PLACE]);
        full_text(
            &fake,
            MAG,
            "MagistrAct01",
            PLACE,
            &format!(
                "УИД {CASE_UID}\nДело № 2-413/2026\nРЕШЕНИЕ\n10 марта 2026 года\nУСТАНОВИЛ:\nоп\nРЕШИЛ:\nитог"
            ),
        );
        full_text(
            &fake,
            REG,
            "DistrAppeal1",
            RAION,
            &format!(
                "УИД {CASE_UID}\nДело № 11-25/2026 (№ 2-413/2026)\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\n20 мая 2026 года\nУСТАНОВИЛ:\nоп\nОПРЕДЕЛИЛ:\nитог"
            ),
        );
        let out = find(&fake, REPEATED, court).await;
        assert_eq!(
            sorted_ids(&out),
            ["DistrAppeal1", "MagistrAct01"],
            "{uid_in_card} {court:?}: {:?}",
            out.other_courts
        );
        assert!(!out.ambiguous, "{uid_in_card} {court:?}");
    }
}

/// Назван суд апелляции: решение первой инстанции его региона читается и
/// присоединяется по УИД; два пересмотра этого суда — разные дела.
#[tokio::test]
async fn named_appeal_court_keeps_its_first_instance() {
    let fake = site(|s, court, area| match (s, court, area) {
        (Section::Regular, Some(_), _) => vec![
            site_card(
                REG,
                "OmskAppeal01",
                "Апелляционное определение № 33-1/2026 от 1 октября 2026 г.",
                OMSK,
                &format!("УИД {UID} № 2-413/2026"),
            ),
            site_card(
                REG,
                "OmskAppeal02",
                "Апелляционное определение № 33-2/2026 от 2 октября 2026 г.",
                OMSK,
                "УИД 55RS0001-01-2026-000001-11 № 2-413/2026",
            ),
        ],
        (Section::Regular, None, true) => {
            vec![site_card(REG, "TaraFirst001", TARA_TITLE, TARA, "")]
        }
        _ => vec![],
    });
    fake.with_courts(REG, OMSK, &[OMSK]);
    full_text(
        &fake,
        REG,
        "TaraFirst001",
        TARA,
        &format!(
            "Дело № 2-413/2026\nУИД {UID}\nРЕШЕНИЕ\nТарский городской суд Омской области\nУСТАНОВИЛ:\nоп\nРЕШИЛ:\nитог"
        ),
    );
    let out = find(&fake, REPEATED, Some(OMSK)).await;
    assert_eq!(
        sorted_ids(&out),
        ["OmskAppeal01", "OmskAppeal02", "TaraFirst001"]
    );
    assert!(out.ambiguous, "{:?}", out.notes);
}

/// В шапке своей апелляции — только её номер: дело узнаётся по УИД.
#[tokio::test]
async fn own_appeal_with_another_number_in_the_header_is_kept() {
    let fake = site(|s, court, area| match (s, court, area) {
        (Section::Regular, Some(_), _) => vec![site_card(
            REG,
            "TaraFirst001",
            TARA_TITLE,
            TARA,
            &format!("Дело № 2-413/2026 УИД {UID} РЕШЕНИЕ"),
        )],
        (Section::Regular, None, true) => vec![site_card(
            REG,
            "OmskAppeal01",
            "Апелляционное определение № 2-413/2026 33-1056/2026 от 1 октября 2026 г.",
            OMSK,
            &format!("УИД {UID} дело № 33-1056/2026 АПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ"),
        )],
        _ => vec![],
    });
    fake.with_courts(REG, TARA, &[TARA]);
    full_text(
        &fake,
        REG,
        "OmskAppeal01",
        OMSK,
        &format!(
            "УИД {UID}\nДело № 33-1056/2026\nАПЕЛЛЯЦИОННОЕ ОПРЕДЕЛЕНИЕ\n1 октября 2026 года\nУСТАНОВИЛА:\nоп\nОПРЕДЕЛИЛА:\nитог"
        ),
    );
    let out = find(&fake, REPEATED, Some(TARA)).await;
    assert_eq!(sorted_ids(&out), ["OmskAppeal01", "TaraFirst001"]);
    assert!(out.similar_numbers.is_empty(), "{:?}", out.similar_numbers);
}

/// Дело сменило номер: в заголовке сайта оба, в тексте — новый.
#[tokio::test]
async fn renumbered_case_is_found_by_the_old_number() {
    const COURT: &str = "Бугульминский городской суд (Республика Татарстан)";
    let fake = site(|s, court, _| {
        if s != REG || court.is_none() {
            return vec![];
        }
        vec![site_card(
            REG,
            "gL3lDUdgDvV8",
            "Решение № 2-2141/2025 2-413/2026 2-413/2026(2-2141/2025;)~М-2126/2025 М-2126/2025 от 12 апреля 2026 г. по делу № 2-2141/2025",
            COURT,
            "16RS0037-01-2025-003997-53 Дело № 2-413/2026 ЗАОЧНОЕ РЕШЕНИЕ",
        )]
    });
    fake.with_courts(REG, COURT, &[COURT]);
    full_text(
        &fake,
        REG,
        "gL3lDUdgDvV8",
        COURT,
        "16RS0037-01-2025-003997-53\nДело № 2-413/2026\nЗАОЧНОЕ РЕШЕНИЕ\n9 апреля 2026 года город Бугульма\nБугульминский городской суд Республики Татарстан в составе\nУСТАНОВИЛ:\nоп\nРЕШИЛ:\nитог",
    );
    let out = find(&fake, "2-2141/2025", Some(COURT)).await;
    assert_eq!(out.status, "found", "{:?}", out.notes);
    assert_eq!(act_ids(&out), ["gL3lDUdgDvV8"]);
}

/// УИД рядом с номером и сокращённое название суда поиску не мешают.
#[tokio::test]
async fn uid_and_short_court_name_in_the_request() {
    for number in [
        "2-413/2026 УИД 55RS0034-01-2026-000619-75",
        "2-413/2026 (УИД 55RS0034-01-2026-000619-75)",
        "УИД 55RS0034-01-2026-000619-75, дело № 2-413/2026",
    ] {
        for court in [TARA, "Тарский горсуд", "Тарский гор. суд"] {
            let fake = site(|s, _, _| {
                if s != REG {
                    return vec![];
                }
                let snippet = format!("УИД {UID}");
                vec![site_card(REG, "TaraFirst001", TARA_TITLE, TARA, &snippet)]
            });
            // Название сайт не узнал: сверка идёт по словам карточки.
            fake.with_courts(REG, "неизвестный", &[]);
            let out = find(&fake, number, Some(court)).await;
            assert_eq!(out.case_number, REPEATED, "{number}");
            assert_eq!(act_ids(&out), ["TaraFirst001"], "{number}, {court}");
            assert!(
                fake.searches()
                    .iter()
                    .all(|r| r.query.case_number.as_deref() == Some(REPEATED)),
                "{number}"
            );
        }
    }
}

/// Соседний районный суд той же области — не названный суд, хотя имя
/// названного совпадает с именем области.
#[tokio::test]
async fn neighbour_court_of_the_region_is_another_court() {
    const NOVGOROD: &str = "Новгородский районный суд (Новгородская область)";
    const BOROVICHI: &str = "Боровичский районный суд (Новгородская область)";
    let fake = site(|s, court, area| match (s, court, area) {
        (Section::Regular, None, true) => vec![site_card(
            REG,
            "Borovichi001",
            "Апелляционное определение № 11-5/2026 от 1 октября 2026 г.",
            BOROVICHI,
            "Дело № 11-5/2026 (№ 2-413/2026)",
        )],
        _ => vec![],
    });
    fake.with_courts(REG, "Новгородский районный суд", &[NOVGOROD]);
    let out = find(&fake, REPEATED, Some("Новгородский районный суд")).await;
    assert_eq!(out.status, "not_found", "{:?}", out.acts);
    assert_eq!(out.other_courts[0].doc_id.as_str(), "Borovichi001");
}

/// «ВС Республики …» — тот же суд, а суд, который с названным не сравнить, из
/// ответа не пропадает: «в названном суде не найдено» о нём сказать нельзя.
#[tokio::test]
async fn unsure_court_name_does_not_hide_the_act() {
    for (card_court, court, sure) in [
        (ADYGEA, "ВС Республики Адыгея", true),
        (ADYGEA, "ВС Адыгеи", true),
        (
            "Верховный Суд Республики Коми (Республика Коми)",
            "ВС РК",
            false,
        ),
        (
            "Ленинский районный суд (Омская область)",
            "Ленинский районный суд города Омска",
            false,
        ),
    ] {
        let fake = site(move |s, _, _| {
            if s != REG {
                return vec![];
            }
            let title = "Определение № 33-1056/2026 от 1 октября 2026 г.";
            vec![site_card(REG, "HigherAct001", title, card_court, "")]
        });
        fake.with_courts(REG, "неизвестный", &[]);
        let out = find(&fake, "33-1056/2026", Some(court)).await;
        assert_eq!(act_ids(&out), ["HigherAct001"], "{court}: {:?}", out.notes);
        assert!(out.other_courts.is_empty(), "{court}");
        let noted = out.notes.iter().any(|n| n.contains("сверьте суд в акте"));
        assert_eq!(noted, !sure, "{court}: {:?}", out.notes);
    }
}

/// Окружной военный суд охватывает несколько регионов: разные регионы ещё не
/// разные дела, и тексты читаются.
#[tokio::test]
async fn district_military_court_serves_several_regions() {
    const GARRISON: &str = "Омский гарнизонный военный суд (Омская область)";
    const DISTRICT: &str = "2-й Восточный окружной военный суд (Новосибирская область)";
    let fake = site(|s, _, _| {
        if s != REG {
            return vec![];
        }
        vec![
            site_card(
                REG,
                "Garrison0001",
                "Решение № 2А-15/2026 от 1 июля 2026 г.",
                GARRISON,
                "",
            ),
            site_card(
                REG,
                "MilitaryApp1",
                "Апелляционное определение № 33А-7/2026 от 1 октября 2026 г.",
                DISTRICT,
                "Дело № 33а-7/2026 (№ 2а-15/2026)",
            ),
        ]
    });
    let uid = "55GV0001-01-2026-000019-75";
    for (doc, court, number) in [
        ("Garrison0001", GARRISON, "2а-15/2026"),
        ("MilitaryApp1", DISTRICT, "33а-7/2026 (№ 2а-15/2026)"),
    ] {
        let text =
            format!("УИД {uid}\nДело № {number}\nОПРЕДЕЛЕНИЕ\nУСТАНОВИЛ:\nоп\nОПРЕДЕЛИЛ:\nитог");
        full_text(&fake, REG, doc, court, &text);
    }
    let out = find(&fake, "2а-15/2026", None).await;
    assert_eq!(sorted_ids(&out), ["Garrison0001", "MilitaryApp1"]);
    assert!(!out.ambiguous, "{:?}", out.notes);
    assert!(out.acts.iter().all(|a| a.uid.as_deref() == Some(uid)));
}

/// Свое дело районного суда и его же пересмотр решения мирового судьи с тем же
/// номером — разные дела, если УИД не говорит обратного.
#[tokio::test]
async fn own_case_and_a_magistrate_appeal_in_one_court() {
    let fake = site(|s, court, _| {
        if s != REG || court.is_none() {
            return vec![];
        }
        vec![
            site_card(REG, "TaraFirst001", TARA_TITLE, TARA, ""),
            site_card(
                REG,
                "TaraAppeal01",
                "Апелляционное определение № 11-5/2026 от 1 октября 2026 г.",
                TARA,
                "Дело № 11-5/2026 (№ 2-413/2026)",
            ),
        ]
    });
    fake.with_courts(REG, TARA, &[TARA]);
    let out = find(&fake, REPEATED, Some(TARA)).await;
    assert_eq!(sorted_ids(&out), ["TaraAppeal01", "TaraFirst001"]);
    assert!(out.ambiguous, "{:?}", out.notes);
}

/// Окружной военный суд как первая инстанция: свой номер, другое дело.
#[tokio::test]
async fn district_military_court_as_the_first_instance() {
    let fake = site(|s, _, _| {
        if s != REG {
            return vec![];
        }
        let title = "Приговор № 1-105/2026 от 1 июля 2026 г.";
        [
            (
                "Garrison0001",
                "Краснодарский гарнизонный военный суд (Краснодарский край)",
            ),
            (
                "SouthMilit01",
                "Южный окружной военный суд (Ростовская область)",
            ),
        ]
        .map(|(doc, court)| site_card(REG, doc, title, court, ""))
        .to_vec()
    });
    let out = find(&fake, "1-105/2026", None).await;
    assert!(out.ambiguous, "{:?}", out.notes);
}

/// «ВС РТ» — не башкирский суд.
#[tokio::test]
async fn region_abbreviation_does_not_match_another_region() {
    const BASHKIRIA: &str = "Верховный Суд Республики Башкортостан (Республика Башкортостан)";
    let fake = site(|s, _, _| {
        if s != REG {
            return vec![];
        }
        let title = "Определение № 33-1056/2026 от 1 октября 2026 г.";
        vec![site_card(REG, "HigherAct001", title, BASHKIRIA, "")]
    });
    fake.with_courts(REG, "неизвестный", &[]);
    for court in ["ВС РТ", "Верховный суд РТ", "ВС РК"] {
        let out = find(&fake, "33-1056/2026", Some(court)).await;
        assert_eq!(out.status, "not_found", "{court}");
        assert_eq!(out.other_courts.len(), 1, "{court}");
    }
}
