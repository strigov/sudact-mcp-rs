//! `sudact_get_decision` на подделке источника и эталонном акте.

mod services_common;

use services_common::*;
use sudact_mcp::api::{DecisionInput, View};
use sudact_mcp::assets::Profile;
use sudact_mcp::domain::{ErrorCode, Section, UpstreamError};
use sudact_mcp::mcp::render::Render;
use sudact_mcp::parse;

const URL: &str = "https://sudact.ru/regular/doc/T13cdsfA411P/?regular-txt=x";

fn input(url_or_id: &str) -> DecisionInput {
    DecisionInput {
        url_or_id: url_or_id.to_string(),
        ..Default::default()
    }
}

/// Полный текст — только по явному view=full.
fn full(url_or_id: &str) -> DecisionInput {
    DecisionInput {
        view: Some(View::Full),
        ..input(url_or_id)
    }
}

/// Число с разделением разрядов пробелом, как в ответе: 12345 → «12 345».
fn digits(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

fn fake_with_act() -> std::sync::Arc<FakeUpstream> {
    let fake = FakeUpstream::empty();
    fake.with_decision(fixture_decision());
    fake
}

/// По умолчанию — шапка и резолютивная часть, не полный текст.
#[tokio::test]
async fn default_view_is_operative() {
    let fake = fake_with_act();
    let svc = services(&fake, Profile::None);
    let d = fixture_decision();
    let out = svc.get_decision(input(URL), token()).await.unwrap();
    assert_eq!(out.view, View::Operative);
    // Диапазоны символов — настоящие: шапка с 0, резолютив с начала маркера;
    // пропущенная описательная часть читается с конца шапки.
    let rendered = out.render();
    let (a, b, n) = (
        d.parts.head_end,
        d.parts.operative_start.unwrap(),
        d.char_count(),
    );
    assert!(0 < a && a < b && b < n);
    assert!(
        rendered.contains(&format!(
            "Текст (шапка и резолютивная часть; символы 0–{} и {}–{} из {}):",
            digits(a),
            digits(b),
            digits(n),
            digits(n)
        )),
        "{rendered}"
    );
    assert!(
        rendered.contains(&format!(
            "символы {}–{}: view = full, offset = {a}",
            digits(a),
            digits(b)
        )),
        "{rendered}"
    );
    let op = out.text.unwrap();
    assert!(!rendered.contains(&format!("символы 0–{} ", digits(op.chars().count()))));
    assert!(op.contains("\n[…]\nРЕШИЛ:"));
    assert!(op.chars().count() < d.char_count());
    assert_eq!(out.next_offset, None);
    assert!(out.notes.is_empty(), "{:?}", out.notes);

    // offset и max_chars без view=full не переключают режим: примечание.
    let out = svc
        .get_decision(
            DecisionInput {
                offset: Some(100),
                max_chars: Some(500),
                ..input(URL)
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.view, View::Operative);
    assert_eq!(out.offset, 0);
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("только с view=full") && n.contains("operative")),
        "{:?}",
        out.notes
    );
    // С find примечания нет: режим не важен.
    let out = svc
        .get_decision(
            DecisionInput {
                find: Some("регресс".into()),
                offset: Some(100),
                ..input(URL)
            },
            token(),
        )
        .await
        .unwrap();
    assert!(!out.notes.iter().any(|n| n.contains("только с view=full")));
}

#[tokio::test]
async fn full_view_reads_in_windows() {
    let fake = fake_with_act();
    let svc = services(&fake, Profile::None);
    let d = fixture_decision();
    let total = d.char_count();

    let out = svc.get_decision(full(URL), token()).await.unwrap();
    assert_eq!(out.source, "sudact");
    assert_eq!(out.view, View::Full);
    assert_eq!(out.char_count, total);
    assert_eq!(out.text.as_deref(), Some(d.text.as_str()));
    assert_eq!(out.next_offset, None);
    assert!(!out.from_cache);
    assert_eq!(out.sudact_title, d.sudact_title);
    assert_eq!(out.header, d.header);
    assert_eq!(out.url, "https://sudact.ru/regular/doc/T13cdsfA411P/");
    assert!(out.links.court.is_some());

    // Окна: offset и max_chars в символах, продолжение — next_offset.
    let mut rebuilt = String::new();
    let mut offset = 0;
    loop {
        let out = svc
            .get_decision(
                DecisionInput {
                    offset: Some(offset),
                    max_chars: Some(1000),
                    ..full(URL)
                },
                token(),
            )
            .await
            .unwrap();
        assert_eq!(out.offset, offset);
        let t = out.text.unwrap();
        assert!(t.chars().count() <= 1000);
        rebuilt.push_str(&t);
        match out.next_offset {
            Some(n) => offset = n,
            None => break,
        }
    }
    assert_eq!(rebuilt, d.text);

    // Окно больше предела — предел и примечание.
    let out = svc
        .get_decision(
            DecisionInput {
                max_chars: Some(100_000),
                ..full(URL)
            },
            token(),
        )
        .await
        .unwrap();
    assert!(out.notes.iter().any(|n| n.contains("30000")));

    // Смещение за концом текста — пустой текст и примечание.
    let out = svc
        .get_decision(
            DecisionInput {
                offset: Some(total + 5),
                ..full(URL)
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.text.as_deref(), Some(""));
    assert!(!out.notes.is_empty());
}

#[tokio::test]
async fn head_operative_and_find_views() {
    let fake = fake_with_act();
    let svc = services(&fake, Profile::None);
    let d = fixture_decision();

    let out = svc
        .get_decision(
            DecisionInput {
                view: Some(View::Head),
                ..input(URL)
            },
            token(),
        )
        .await
        .unwrap();
    let head = out.text.unwrap();
    assert!(head.starts_with("Дело № (2-10624/2025)"));
    assert_eq!(head, parse::head(&d.text, &d.parts));
    assert!(!head.contains("РЕШИЛ:"));
    assert_eq!(out.header, d.header);

    let out = svc
        .get_decision(
            DecisionInput {
                view: Some(View::Operative),
                ..input(URL)
            },
            token(),
        )
        .await
        .unwrap();
    let op = out.text.unwrap();
    assert!(op.starts_with("Дело № (2-10624/2025)"));
    assert!(op.contains("\n[…]\nРЕШИЛ:"));
    assert!(op.ends_with(parse::operative(&d.text, &d.parts).unwrap()));
    assert!(op.chars().count() < d.char_count());

    let out = svc
        .get_decision(
            DecisionInput {
                find: Some("регресс".into()),
                ..input(URL)
            },
            token(),
        )
        .await
        .unwrap();
    assert!(out.text.is_none());
    assert!(!out.fragments.is_empty() && out.fragments.len() <= 10);
    for f in &out.fragments {
        let at: String = d
            .text
            .chars()
            .skip(f.offset)
            .take(f.text.chars().count())
            .collect();
        assert_eq!(at, f.text);
    }

    let out = svc
        .get_decision(
            DecisionInput {
                find: Some("слово, которого нет в акте".into()),
                ..input(URL)
            },
            token(),
        )
        .await
        .unwrap();
    assert!(out.fragments.is_empty());
    assert!(!out.notes.is_empty());
}

#[tokio::test]
async fn operative_missing_is_noted() {
    let fake = FakeUpstream::empty();
    let mut d = decision(
        Section::Regular,
        "NoMarkers01",
        "Определение",
        Default::default(),
        Vec::new(),
    );
    d.text = "Текст без маркеров частей.".into();
    d.parts = parse::mark_parts(&d.text);
    fake.with_decision(d);
    let out = services(&fake, Profile::None)
        .get_decision(
            DecisionInput {
                view: Some(View::Operative),
                section: Some(Section::Regular),
                ..input("NoMarkers01")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.text.as_deref(), Some("Текст без маркеров частей."));
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("резолютивная часть не размечена"))
    );
}

/// Описательная часть без маркера «УСТАНОВИЛ:» («суд, исследовав материалы
/// дела, установил следующее:»), резолютив — в конце длинного акта: не весь
/// текст, а начало, пропуск и резолютив; после потолка ответа резолютив остаётся.
#[tokio::test]
async fn operative_without_reasoning_marker_keeps_operative_part() {
    let fake = FakeUpstream::empty();
    let mut d = decision(
        Section::Arbitral,
        "NoReasoning01",
        "Решение",
        Default::default(),
        Vec::new(),
    );
    let body = "Суд, исследовав материалы дела, установил следующее: истец поставил товар, ответчик его не оплатил.\n"
        .repeat(800);
    d.text = format!(
        "АРБИТРАЖНЫЙ СУД ГОРОДА МОСКВЫ\nРЕШЕНИЕ\nДело № А40-1/2025\n{body}РЕШИЛ:\nвзыскать с ответчика 100 000 руб. долга.\n"
    );
    d.parts = parse::mark_parts(&d.text);
    assert_eq!(d.parts.reasoning_start, None);
    let start = d.parts.operative_start.unwrap();
    assert!(start > 40_000, "{start}");
    fake.with_decision(d.clone());
    let mut out = services(&fake, Profile::None)
        .get_decision(
            DecisionInput {
                section: Some(Section::Arbitral),
                ..input("NoReasoning01")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.view, View::Operative);
    let op = parse::operative(&d.text, &d.parts).unwrap();
    let text = out.text.clone().unwrap();
    assert!(text.starts_with("АРБИТРАЖНЫЙ СУД ГОРОДА МОСКВЫ"));
    assert!(text.ends_with(&format!("\n[…]\n{op}")), "{text}");
    assert!(text.chars().count() < 3_000);
    let gap = out.gap.unwrap();
    assert_eq!(
        (gap.start, gap.end),
        (parse::parts::HEAD_FALLBACK_CHARS, start)
    );
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("описательной части не размечено")),
        "{:?}",
        out.notes
    );
    let rendered = out.fit(sudact_mcp::mcp::MAX_RESPONSE_CHARS);
    assert!(!out.truncated);
    assert!(rendered.contains("РЕШИЛ:\nвзыскать с ответчика 100 000 руб. долга."));
    assert!(rendered.contains(&format!(
        "символы 0–1 500 и {}–{} из {}",
        digits(start),
        digits(d.char_count()),
        digits(d.char_count())
    )));
    assert!(
        rendered.contains("view = full, offset = 1500"),
        "{rendered}"
    );

    // view=head по тому же правилу: первые HEAD_FALLBACK_CHARS символов, а не весь
    // текст до резолютива, с тем же примечанием.
    let mut out = services(&fake, Profile::None)
        .get_decision(
            DecisionInput {
                section: Some(Section::Arbitral),
                view: Some(View::Head),
                ..input("NoReasoning01")
            },
            token(),
        )
        .await
        .unwrap();
    let text = out.text.clone().unwrap();
    assert!(text.starts_with("АРБИТРАЖНЫЙ СУД ГОРОДА МОСКВЫ"));
    assert_eq!(text.chars().count(), parse::parts::HEAD_FALLBACK_CHARS);
    assert!(out.gap.is_none());
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("описательной части не размечено")),
        "{:?}",
        out.notes
    );
    let rendered = out.fit(sudact_mcp::mcp::MAX_RESPONSE_CHARS);
    assert!(!out.truncated);
    assert!(rendered.contains(&format!("символы 0–1 500 из {}", digits(d.char_count()))));

    // Резолютив близко к началу: шапка переходит прямо в него, весь текст.
    let mut d = decision(
        Section::Arbitral,
        "NoReasoning02",
        "Определение",
        Default::default(),
        Vec::new(),
    );
    d.text =
        "АРБИТРАЖНЫЙ СУД\nОПРЕДЕЛЕНИЕ\nДело № А40-2/2025\nОПРЕДЕЛИЛ:\nвозвратить заявление.".into();
    d.parts = parse::mark_parts(&d.text);
    assert_eq!(d.parts.reasoning_start, None);
    fake.with_decision(d.clone());
    let out = services(&fake, Profile::None)
        .get_decision(
            DecisionInput {
                section: Some(Section::Arbitral),
                ..input("NoReasoning02")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.text.as_deref(), Some(d.text.as_str()));
    assert!(out.gap.is_none());
    assert!(out.notes.is_empty(), "{:?}", out.notes);
    // view=head: шапка — как прежде, до резолютива, без примечания.
    let out = services(&fake, Profile::None)
        .get_decision(
            DecisionInput {
                section: Some(Section::Arbitral),
                view: Some(View::Head),
                ..input("NoReasoning02")
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.text.as_deref(), Some(parse::head(&d.text, &d.parts)));
    assert!(out.notes.is_empty(), "{:?}", out.notes);
}

#[tokio::test]
async fn bare_id_probes_sections() {
    // В regular нет — найден в arbitral.
    let fake = FakeUpstream::empty();
    fake.with_decision(decision(
        Section::Arbitral,
        "Xvp5mILFKRHb",
        "Определение",
        Default::default(),
        Vec::new(),
    ));
    let out = services(&fake, Profile::None)
        .get_decision(input("Xvp5mILFKRHb"), token())
        .await
        .unwrap();
    assert_eq!(out.section, Section::Arbitral);
    let probed: Vec<Section> = fake.decision_refs().iter().map(|r| r.section).collect();
    assert_eq!(probed, vec![Section::Regular, Section::Arbitral]);

    // Сбой в regular — ошибка сразу, без перебора дальше.
    let fake = FakeUpstream::empty();
    fake.with_decision_error(
        Section::Regular,
        "Xvp5mILFKRHb",
        UpstreamError::Unavailable {
            reason: "HTTP 503".into(),
            retry_after: None,
        },
    );
    fake.with_decision(decision(
        Section::Arbitral,
        "Xvp5mILFKRHb",
        "Определение",
        Default::default(),
        Vec::new(),
    ));
    let e = services(&fake, Profile::None)
        .get_decision(input("Xvp5mILFKRHb"), token())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::UpstreamUnavailable);
    assert_eq!(fake.decision_refs().len(), 1);

    // Нигде нет — not_found.
    let fake = FakeUpstream::empty();
    let e = services(&fake, Profile::None)
        .get_decision(input("Xvp5mILFKRHb"), token())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert!(e.message.contains("ни в одном разделе"));
    let probed: Vec<Section> = fake.decision_refs().iter().map(|r| r.section).collect();
    assert_eq!(
        probed,
        vec![
            Section::Regular,
            Section::Arbitral,
            Section::Magistrate,
            Section::Vsrf
        ]
    );

    // Раздел задан параметром — только он.
    let fake = FakeUpstream::empty();
    let e = services(&fake, Profile::None)
        .get_decision(
            DecisionInput {
                section: Some(Section::Magistrate),
                ..input("Xvp5mILFKRHb")
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert_eq!(fake.decision_refs().len(), 1);
}

/// Ресурс акта: Markdown из той же разметки, что у `sudact_get_decision`;
/// раздел берётся из адреса, перебора разделов нет.
#[tokio::test]
async fn act_resource_is_markdown_of_the_whole_act() {
    let fake = fake_with_act();
    let svc = services(&fake, Profile::None);
    let d = fixture_decision();
    let md = svc
        .act_resource(Section::Regular, id("T13cdsfA411P"), token())
        .await
        .unwrap();
    assert!(md.starts_with("---\ndoc_id: \"T13cdsfA411P\"\nsection: regular\n"));
    assert!(md.contains("\nurl: \"https://sudact.ru/regular/doc/T13cdsfA411P/\"\n"));
    assert!(md.contains(&format!("\nchar_count: {}\n", d.char_count())));
    assert!(md.contains("\nsource: sudact\n"));
    assert!(
        md.contains("\nnote: \"заголовок sudact — не реквизиты; реквизиты — из шапки текста\"\n")
    );
    if let Some(q) = &d.header.case_number {
        assert!(md.contains(&format!(
            "\ncase_number_quote: {}\n",
            serde_json::to_string(&q.quote).unwrap()
        )));
    }
    // Разделы отделены ровно одной пустой строкой.
    assert!(!md.contains("\n\n\n"));
    assert!(md.contains("---\n\n## Шапка\n\n"));
    let heads: Vec<&str> = md.lines().filter(|l| l.starts_with("## ")).collect();
    assert_eq!(
        &heads[..3],
        ["## Шапка", "## Описательная часть", "## Резолютивная часть"]
    );
    assert_eq!(heads.last(), Some(&"## Ссылки"));
    // Весь текст на месте: каждая непустая строка акта — абзац документа.
    for line in d.text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        assert!(md.contains(line), "нет строки: {line}");
    }
    assert_eq!(
        fake.decision_refs(),
        vec![sudact_mcp::domain::DocRef::new(
            Section::Regular,
            id("T13cdsfA411P")
        )]
    );

    // В другом разделе акта нет — not_found без перебора разделов.
    let e = svc
        .act_resource(Section::Arbitral, id("T13cdsfA411P"), token())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert!(
        e.action
            .as_deref()
            .is_some_and(|a| a.contains("адресе ресурса"))
    );
    assert_eq!(fake.decision_refs().len(), 2);

    // Сбой источника — ошибка как есть.
    let fake = FakeUpstream::empty();
    fake.with_decision_error(
        Section::Regular,
        "Xvp5mILFKRHb",
        UpstreamError::Unavailable {
            reason: "HTTP 503".into(),
            retry_after: None,
        },
    );
    let e = services(&fake, Profile::None)
        .act_resource(Section::Regular, id("Xvp5mILFKRHb"), token())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::UpstreamUnavailable);
}

#[tokio::test]
async fn foreign_links_are_rejected() {
    let fake = fake_with_act();
    let svc = services(&fake, Profile::None);
    for bad in [
        "https://evil.example/regular/doc/T13cdsfA411P/",
        "https://sudact.ru/regular/judge/JrU1fRRNMwrt/",
        // Строчное слово — возможный путь законодательства (`koap`); номер дела
        // и прописные буквы — нет.
        "ABC",
        "2-12729/2025",
    ] {
        let e = svc.get_decision(input(bad), token()).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument, "{bad}");
    }
    assert!(fake.decision_refs().is_empty());
}

// ---------- законодательство ----------

fn law_fake() -> std::sync::Arc<FakeUpstream> {
    let fake = FakeUpstream::empty();
    fake.with_decision(law_decision(STATIA_330, "law_statia-330.html"));
    fake.with_decision(law_decision(GLAVA_23, "law_glava-23.html"));
    fake.with_decision(law_decision(GK_RF, "law_gk-rf-chast1.html"));
    fake
}

/// Статья закона по ссылке, по голому пути и по пути с section=law: текст с
/// начала (view=full), навигация, без реквизитов судов.
#[tokio::test]
async fn law_article_by_link_or_path() {
    let fake = law_fake();
    let svc = services(&fake, Profile::None);
    for (url_or_id, section) in [
        (
            format!("https://sudact.ru/law/{STATIA_330}/?law-txt=неустойка"),
            None,
        ),
        (STATIA_330.to_string(), None),
        (STATIA_330.to_string(), Some(Section::Law)),
        (format!("law/{STATIA_330}/"), None),
    ] {
        let out = svc
            .get_decision(
                DecisionInput {
                    url_or_id: url_or_id.clone(),
                    section,
                    ..Default::default()
                },
                token(),
            )
            .await
            .unwrap();
        assert_eq!(out.section, Section::Law, "{url_or_id}");
        assert_eq!(out.doc_id.as_str(), STATIA_330);
        assert_eq!(out.url, format!("https://sudact.ru/law/{STATIA_330}/"));
        assert_eq!(out.view, View::Full);
        assert_eq!(out.char_count, 478);
        assert!(
            out.text
                .as_deref()
                .is_some_and(|t| t.starts_with("1. Неустойкой") && t.chars().count() == 478)
        );
        assert!(out.notes.is_empty(), "{url_or_id}: {:?}", out.notes);
        assert!(out.related.is_empty() && out.header == Default::default());
        let nav = out.law.as_ref().expect("навигация");
        assert_eq!(nav.breadcrumbs.len(), 5);
        assert_eq!(nav.practice_article.as_deref(), Some("330 ГК РФ"));
        assert!(nav.contents.is_empty() && nav.contents_total == 0);
    }
    let refs: Vec<Section> = fake.decision_refs().iter().map(|r| r.section).collect();
    assert_eq!(refs, vec![Section::Law; 4]);

    let out = svc.get_decision(input(STATIA_330), token()).await.unwrap();
    let text = out.render();
    for want in [
        "Статья 330 ГК РФ. Понятие неустойки.\nЗаконодательство (law) — https://sudact.ru/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/statia-330/\n",
        "Акт: Гражданский кодекс Российской Федерации (часть первая) от 30.11.1994 N 51-ФЗ (ред. от 10.06.2026, с изм. от 22.10.2026) — https://sudact.ru/law/gk-rf-chast1/",
        "Путь: Раздел III. Общая часть обязательственного права › Подраздел 1. Общие положения об обязательствах › Глава 23. Обеспечение исполнения обязательств › § 2. Неустойка\n",
        "← Назад: Статья 329. Способы обеспечения исполнения обязательств — https://sudact.ru/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-1_3/statia-329/",
        "→ Вперёд: Статья 331. Форма соглашения о неустойке — https://sudact.ru/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/statia-331/",
        "Судебная практика по статье: sudact_search article = \"330 ГК РФ\"",
        "Текст (полный текст; символы 0–478 из 478):\n1. Неустойкой",
    ] {
        assert!(text.contains(want), "нет «{want}»:\n{text}");
    }
    assert!(!text.contains("Реквизиты из шапки"), "{text}");
    assert!(!text.contains("doc_id:"), "{text}");
    // Весь текст в ответе: ссылки на ресурс нет.
    assert!(out.resource_links().is_empty());
}

/// section=law с идентификатором суда — ошибка без обращения к сайту; путь с
/// чужим section — раздел из ссылки с примечанием.
#[tokio::test]
async fn law_section_needs_a_path() {
    let fake = law_fake();
    let svc = services(&fake, Profile::None);
    let e = svc
        .get_decision(
            DecisionInput {
                section: Some(Section::Law),
                ..input("T13cdsfA411P")
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument);
    assert!(e.message.starts_with("url_or_id: "), "{}", e.message);
    assert!(
        e.action
            .as_deref()
            .is_some_and(|a| a.contains("https://sudact.ru/law/")),
        "{e:?}"
    );
    assert!(fake.decision_refs().is_empty());

    let out = svc
        .get_decision(
            DecisionInput {
                section: Some(Section::Regular),
                ..input(STATIA_330)
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(out.section, Section::Law);
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("не совпадает с разделом из ссылки (law)")),
        "{:?}",
        out.notes
    );
}

/// У закона нет шапки и резолютива: head и operative дают полный текст с
/// примечанием (с начала или с offset); offset и max_chars действуют; find —
/// по тексту.
#[tokio::test]
async fn law_views_offset_and_find() {
    let fake = law_fake();
    let svc = services(&fake, Profile::None);
    for view in [View::Operative, View::Head] {
        let out = svc
            .get_decision(
                DecisionInput {
                    view: Some(view),
                    ..input(STATIA_330)
                },
                token(),
            )
            .await
            .unwrap();
        assert_eq!(out.view, View::Full);
        assert_eq!(out.text.as_deref().map(|t| t.chars().count()), Some(478));
        assert_eq!(
            out.notes,
            vec![
                "у текста закона нет шапки и резолютивной части: показан текст с начала (view=full)."
                    .to_string()
            ]
        );
        // С offset текст не с начала: примечание называет offset.
        let out = svc
            .get_decision(
                DecisionInput {
                    view: Some(view),
                    offset: Some(10),
                    ..input(STATIA_330)
                },
                token(),
            )
            .await
            .unwrap();
        assert_eq!((out.view, out.offset), (View::Full, 10));
        assert_eq!(
            out.notes,
            vec![
                "у текста закона нет шапки и резолютивной части: показан текст (view=full) с offset = 10."
                    .to_string()
            ]
        );
    }

    let out = svc
        .get_decision(
            DecisionInput {
                offset: Some(100),
                max_chars: Some(50),
                ..input(STATIA_330)
            },
            token(),
        )
        .await
        .unwrap();
    assert_eq!(
        (out.view, out.offset, out.next_offset),
        (View::Full, 100, Some(150))
    );
    assert_eq!(out.text.as_deref().map(|t| t.chars().count()), Some(50));
    assert!(out.notes.is_empty(), "{:?}", out.notes);
    assert!(!out.resource_links().is_empty());

    let out = svc
        .get_decision(
            DecisionInput {
                find: Some("убытков".into()),
                view: Some(View::Operative),
                ..input(STATIA_330)
            },
            token(),
        )
        .await
        .unwrap();
    assert!(out.text.is_none());
    assert_eq!(out.fragments.len(), 1);
    assert!(out.notes.is_empty(), "{:?}", out.notes);
    // Навигация остаётся.
    assert_eq!(out.law.as_ref().unwrap().breadcrumbs.len(), 5);
}

/// Оглавление: только с начала текста и без find; длинное — без статей, затем
/// без глубоких уровней, с примечанием и ссылкой на ресурс.
#[tokio::test]
async fn law_contents_are_trimmed() {
    let fake = law_fake();
    let svc = services(&fake, Profile::None);
    let out = svc.get_decision(input(GLAVA_23), token()).await.unwrap();
    let nav = out.law.as_ref().unwrap();
    assert_eq!(nav.contents_total, 90);
    // 90 пунктов и ~12 500 знаков: статьи убраны, параграфы остались.
    assert_eq!(nav.contents.len(), 10);
    assert!(nav.contents.iter().all(|e| e.has_children));
    assert_eq!(out.notes.len(), 1, "{:?}", out.notes);
    // Глава сама — глава: совет открыть пункт оглавления, а не «главу или раздел».
    assert_eq!(
        out.notes[0],
        format!(
            "оглавление сокращено: показано 10 из 90 пунктов, без пунктов без вложений (статей); \
             откройте пункт оглавления по ссылке, чтобы увидеть вложенные. Полное оглавление — в \
             ресурсе sudact://act/law/{GLAVA_23}."
        )
    );
    let text = out.render();
    assert!(text.contains("Оглавление (10 из 90):\n  - § 1. Общие положения — https://sudact.ru/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-1_3/\n"), "{text}");
    assert!(
        text.contains("\n    - 1. Общие положения о залоге — "),
        "{text}"
    );
    // Весь текст главы в ответе, но оглавление урезано: ссылка на ресурс есть.
    assert_eq!(out.next_offset, None);
    let links = out.resource_links();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].uri, format!("sudact://act/law/{GLAVA_23}"));

    // Кодекс: 688 пунктов, структурных 92 — остаются верхние уровни.
    let out = svc.get_decision(input(GK_RF), token()).await.unwrap();
    let nav = out.law.as_ref().unwrap();
    assert_eq!(nav.contents_total, 688);
    assert!(!nav.contents.is_empty() && nav.contents.len() <= 120);
    let chars: usize = nav
        .contents
        .iter()
        .map(|e| e.link.title.chars().count() + e.link.url.chars().count())
        .sum();
    assert!(chars <= 8000, "{chars}");
    assert!(nav.contents.iter().all(|e| e.has_children));
    // Среди листьев кодекса не только статьи.
    assert_eq!(
        out.notes,
        vec![format!(
            "оглавление сокращено: показано {} из 688 пунктов, без пунктов без вложений (статей \
             и т. п.), до уровня 4; откройте пункт по ссылке, чтобы увидеть вложенные. Полное \
             оглавление — в ресурсе sudact://act/law/gk-rf-chast1.",
            nav.contents.len()
        )]
    );

    // С offset оглавления нет; число пунктов остаётся.
    let out = svc
        .get_decision(
            DecisionInput {
                offset: Some(1),
                ..input(GLAVA_23)
            },
            token(),
        )
        .await
        .unwrap();
    let nav = out.law.as_ref().unwrap();
    assert!(nav.contents.is_empty());
    assert_eq!(nav.contents_total, 90);
    assert!(
        !out.notes.iter().any(|n| n.contains("оглавление")),
        "{:?}",
        out.notes
    );
}

/// find на главе и кодексе: их собственный текст — заголовок или вводные
/// строки, поэтому find ищет и в заголовках оглавления; совпавшие пункты —
/// в ответе, а не «совпадений нет».
#[tokio::test]
async fn law_find_searches_contents_titles() {
    let fake = law_fake();
    let svc = services(&fake, Profile::None);
    let find = |id: &str, f: &str| DecisionInput {
        find: Some(f.into()),
        ..input(id)
    };
    let explain = "find ищет в собственном тексте узла (у главы и раздела это заголовок, у кодекса — вводные строки) и в заголовках оглавления; тексты статей — на их страницах.";

    let out = svc
        .get_decision(find(GLAVA_23, "залог"), token())
        .await
        .unwrap();
    assert!(out.fragments.is_empty() && out.text.is_none());
    let nav = out.law.as_ref().unwrap();
    assert_eq!(nav.contents_total, 90);
    let titles: Vec<&str> = nav.contents.iter().map(|e| e.link.title.as_str()).collect();
    assert!(titles.contains(&"§ 3. Залог"), "{titles:?}");
    assert!(titles.contains(&"Статья 334. Понятие залога"), "{titles:?}");
    assert!(
        titles.iter().all(|t| t.to_lowercase().contains("залог")),
        "{titles:?}"
    );
    assert_eq!(
        out.notes,
        vec![
            format!("совпадения в оглавлении: {}.", titles.len()),
            explain.to_string()
        ]
    );
    let text = out.render();
    assert!(
        text.contains(&format!("Оглавление ({} из 90):", titles.len())),
        "{text}"
    );
    assert!(!text.contains("совпадений с find нет"), "{text}");

    // Кодекс: «неустойк» — в заголовках статей и параграфа.
    let out = svc
        .get_decision(find(GK_RF, "неустойк"), token())
        .await
        .unwrap();
    let nav = out.law.as_ref().unwrap();
    assert_eq!(nav.contents_total, 688);
    let titles: Vec<&str> = nav.contents.iter().map(|e| e.link.title.as_str()).collect();
    assert!(titles.contains(&"§ 2. Неустойка"), "{titles:?}");
    assert!(
        titles.contains(&"Статья 330. Понятие неустойки"),
        "{titles:?}"
    );
    assert_eq!(out.notes.len(), 2, "{:?}", out.notes);
    assert_eq!(out.notes[1], explain);

    // Нет нигде: оба примечания, оглавления нет.
    let out = svc
        .get_decision(find(GLAVA_23, "ипотека"), token())
        .await
        .unwrap();
    assert!(out.law.as_ref().unwrap().contents.is_empty());
    assert_eq!(
        out.notes,
        vec![
            "в тексте узла и в заголовках оглавления совпадений с find нет.".to_string(),
            explain.to_string()
        ]
    );

    // Слово в тексте главы: фрагмент есть, примечания-объяснения нет.
    let out = svc
        .get_decision(find(GLAVA_23, "обеспечение"), token())
        .await
        .unwrap();
    assert_eq!(out.fragments.len(), 1);
    assert!(!out.notes.iter().any(|n| n == explain), "{:?}", out.notes);

    // У статьи оглавления нет: прежнее примечание.
    let out = svc
        .get_decision(find(STATIA_330, "ипотека"), token())
        .await
        .unwrap();
    assert_eq!(
        out.notes,
        vec!["в тексте акта совпадений с find нет.".to_string()]
    );
}

/// Узел без собственного текста: пустой текст и примечание об оглавлении.
#[tokio::test]
async fn law_node_without_text() {
    let mut d = law_decision(GLAVA_23, "law_glava-23.html");
    d.text = String::new();
    let fake = FakeUpstream::empty();
    fake.with_decision(d);
    let out = services(&fake, Profile::None)
        .get_decision(input(GLAVA_23), token())
        .await
        .unwrap();
    assert_eq!((out.char_count, out.text.as_deref()), (0, Some("")));
    assert!(
        out.notes
            .contains(&"у этого узла нет собственного текста: см. оглавление.".to_string()),
        "{:?}",
        out.notes
    );
    let text = out.render();
    assert!(!text.contains("Текст ("), "{text}");
    assert!(text.contains("Оглавление (10 из 90):"), "{text}");
}

/// Нет такого пути — совет найти акт через выдачу или оглавление корня; у
/// пути из одного сегмента (корня) — только через выдачу.
#[tokio::test]
async fn law_path_not_found() {
    let fake = FakeUpstream::empty();
    let e = services(&fake, Profile::None)
        .get_decision(input("gk-rf-chast1/statia-330"), token())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert_eq!(
        e.message,
        "Узла с таким путём нет в разделе законодательства sudact: gk-rf-chast1/statia-330."
    );
    assert_eq!(
        e.action.as_deref(),
        Some(
            "Если акт https://sudact.ru/law/gk-rf-chast1/ существует — откройте его и возьмите путь \
             из оглавления; иначе найдите акт через sudact_search scope=law. Путь не строится из \
             номера статьи: суффиксы вроде statia-330_1 — различители сайта."
        )
    );
    assert!(!e.message.contains("переадрес"));
    assert_eq!(
        fake.decision_refs(),
        vec![sudact_mcp::domain::DocRef::new(
            Section::Law,
            law_id("gk-rf-chast1/statia-330")
        )]
    );

    // Ресурс: тот же совет, без общего «проверьте раздел».
    let e = services(&fake, Profile::None)
        .act_resource(Section::Law, law_id("gk-rf-chast1/statia-330"), token())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert!(e.action.unwrap().contains("sudact_search scope=law"));

    // Корень: тот же адрес не советуется, и о переадресации ни слова.
    for (url_or_id, section) in [
        ("https://sudact.ru/law/nonexistent-root-xyz/", None),
        ("konstitutsiia", Some(Section::Law)),
    ] {
        let e = services(&fake, Profile::None)
            .get_decision(
                DecisionInput {
                    section,
                    ..input(url_or_id)
                },
                token(),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
        assert!(
            e.message
                .starts_with("Акта с таким путём нет в разделе законодательства sudact: "),
            "{}",
            e.message
        );
        assert_eq!(
            e.action.as_deref(),
            Some("Найдите акт через sudact_search scope=law; проверьте адрес.")
        );
    }

    // Строчный голый идентификатор без раздела: перебор судов и совет про law.
    let e = services(&fake, Profile::None)
        .get_decision(input("konstitutsiia"), token())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert!(
        e.action.unwrap().contains("section=law"),
        "голый строчный идентификатор"
    );
}

/// Ресурс акта законодательства: без реквизитов судов, текст, навигация и
/// полное оглавление.
#[tokio::test]
async fn law_act_resource_is_markdown() {
    let fake = law_fake();
    let svc = services(&fake, Profile::None);
    let md = svc
        .act_resource(Section::Law, law_id(GLAVA_23), token())
        .await
        .unwrap();
    assert_eq!(
        md.lines().take(9).collect::<Vec<_>>(),
        [
            "---",
            &format!("doc_id: \"{GLAVA_23}\""),
            "section: law",
            &format!("url: \"https://sudact.ru/law/{GLAVA_23}/\""),
            "sudact_title: \"Глава 23. Обеспечение исполнения обязательств\"",
            "char_count: 45",
            "text: full",
            &format!("parser_version: {}", sudact_mcp::domain::PARSER_VERSION),
            "source: sudact",
        ]
    );
    for key in ["header_court", "case_number", "act_kind", "date_", "note:"] {
        assert!(!md.contains(key), "ключ {key}:\n{md}");
    }
    let heads: Vec<&str> = md.lines().filter(|l| l.starts_with("## ")).collect();
    assert_eq!(heads, ["## Текст", "## Навигация", "## Оглавление"]);
    assert!(md.contains("## Текст\n\nГлава 23. ОБЕСПЕЧЕНИЕ ИСПОЛНЕНИЯ ОБЯЗАТЕЛЬСТВ\n"));
    assert!(md.contains("- Акт: Гражданский кодекс Российской Федерации (часть первая)"));
    assert!(md.contains("- Путь:\n  - Раздел III. Общая часть обязательственного права — https://sudact.ru/law/gk-rf-chast1/razdel-iii/\n"));
    // Оглавление полное: все 90 пунктов, с отступом по уровню.
    let toc = &md[md.find("## Оглавление").unwrap()..];
    assert_eq!(
        toc.lines()
            .filter(|l| l.trim_start().starts_with("- "))
            .count(),
        90
    );
    assert!(toc.contains("\n- § 2. Неустойка — https://sudact.ru/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/\n  - Статья 330. Понятие неустойки — "));
    assert!(toc.contains("\n    - Статья 334. Понятие залога — "));
    assert!(!md.contains("\n\n\n"));

    // Статья: назад/вперёд и практика; оглавления нет.
    let md = svc
        .act_resource(Section::Law, law_id(STATIA_330), token())
        .await
        .unwrap();
    let heads: Vec<&str> = md.lines().filter(|l| l.starts_with("## ")).collect();
    assert_eq!(heads, ["## Текст", "## Навигация"]);
    assert!(md.contains("- Назад: Статья 329. Способы обеспечения исполнения обязательств — "));
    assert!(md.contains("- Вперёд: Статья 331. Форма соглашения о неустойке — "));
    assert!(md.contains("- Судебная практика по статье: sudact_search article=\"330 ГК РФ\""));
}

#[tokio::test]
async fn find_resumes_at_the_first_unreported_match_in_original_characters() {
    let fake = FakeUpstream::empty();
    let mut d = fixture_decision();
    let chunk = format!(
        "⚖ Поиск риска: ИСК\n\nО\u{a0}ВЗЫСКАНИИ. {}",
        "я".repeat(700)
    );
    d.text = chunk.repeat(23);
    let first = "⚖ Поиск риска: ".chars().count();
    let step = chunk.chars().count();
    fake.with_decision(d.clone());
    let svc = services(&fake, Profile::None);
    let mut offset = 0;
    let mut seen = 0;
    for expected in [10, 10, 3] {
        let out = svc
            .get_decision(
                DecisionInput {
                    find: Some("иск о взыскании".into()),
                    whole_word: true,
                    offset: Some(offset),
                    ..input(URL)
                },
                token(),
            )
            .await
            .unwrap();
        assert_eq!(out.offset, offset);
        assert_eq!(out.fragments.len(), expected);
        assert!(out.text.is_none());
        for f in &out.fragments {
            assert_eq!(f.match_offset, first + seen * step);
            assert_eq!(f.match_count, 1);
            assert_eq!(
                f.text,
                d.text
                    .chars()
                    .skip(f.offset)
                    .take(f.text.chars().count())
                    .collect::<String>()
            );
            seen += 1;
        }
        if seen == 23 {
            assert_eq!(out.next_offset, None);
        } else {
            offset = first + seen * step;
            assert_eq!(out.next_offset, Some(offset));
            assert!(out.render().contains(&format!("find — offset = {offset}")));
            assert!(!out.render().contains("Продолжение текста"));
        }
    }
    assert_eq!(seen, 23);
}

#[tokio::test]
async fn dense_find_pages_count_every_match_once() {
    let fake = FakeUpstream::empty();
    let mut d = fixture_decision();
    d.text = "поиск, риск, иск, ИСК! ".repeat(2000);
    let len = d.char_count();
    fake.with_decision(d);
    let svc = services(&fake, Profile::None);
    let mut offset = 0;
    let mut count = 0;
    loop {
        let out = svc
            .get_decision(
                DecisionInput {
                    find: Some("иск".into()),
                    whole_word: true,
                    offset: Some(offset),
                    ..input(URL)
                },
                token(),
            )
            .await
            .unwrap();
        assert_eq!(out.fragments.len(), 1);
        let f = &out.fragments[0];
        assert!(f.text.chars().count() <= 12_000);
        assert!(f.match_offset >= offset);
        count += f.match_count;
        let Some(next) = out.next_offset else { break };
        assert!(next > offset && next < len);
        offset = next;
    }
    assert_eq!(count, 4000);
    assert!(offset > 0);
    let out = svc
        .get_decision(
            DecisionInput {
                find: Some("иск".into()),
                offset: Some(len),
                ..input(URL)
            },
            token(),
        )
        .await
        .unwrap();
    assert!(out.fragments.is_empty() && out.next_offset.is_none());
    assert!(out.notes[0].contains(&format!("offset = {len}")));
}

#[tokio::test]
async fn whole_word_requires_find_and_also_filters_law_contents() {
    let fake = law_fake();
    let svc = services(&fake, Profile::None);
    let err = svc
        .get_decision(
            DecisionInput {
                whole_word: true,
                find: Some("  ".into()),
                ..input(URL)
            },
            token(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidArgument);
    assert!(fake.decision_refs().is_empty());
    let partial = DecisionInput {
        find: Some("неустойк".into()),
        ..input(GK_RF)
    };
    let out = svc.get_decision(partial.clone(), token()).await.unwrap();
    assert!(!out.law.unwrap().contents.is_empty());
    for input in [
        DecisionInput {
            whole_word: true,
            ..partial.clone()
        },
        DecisionInput {
            offset: Some(1),
            ..partial
        },
    ] {
        let out = svc.get_decision(input, token()).await.unwrap();
        assert!(out.law.unwrap().contents.is_empty());
    }
}

fn act_with_text(text: &str) -> std::sync::Arc<FakeUpstream> {
    let mut d = decision(
        Section::Regular,
        "FindLiteral1",
        "Решение",
        header_with(
            Some("2-1/2025"),
            None,
            Some(ymd(2025, 5, 12)),
            Some("Тверской районный суд города Москвы"),
        ),
        vec![],
    );
    d.text = text.to_string();
    d.parts = parse::mark_parts(&d.text);
    let fake = FakeUpstream::empty();
    fake.with_decision(d);
    fake
}

/// Фраза в другом падеже: ответ говорит, что поиск буквальный, и называет
/// число вхождений каждого слова, а не «совпадений нет».
#[tokio::test]
async fn find_without_matches_counts_the_words() {
    let fake = act_with_text(
        "Шапка\nУСТАНОВИЛ:\nдоговор поставки расторгнут; договора нет; по договору\nРЕШИЛ:\nвзыскать",
    );
    let svc = services(&fake, Profile::None);
    let ask = |find: &str, whole_word: bool| DecisionInput {
        find: Some(find.into()),
        whole_word,
        ..input("FindLiteral1")
    };
    let out = svc
        .get_decision(ask("расторгнутый договор аренды", false), token())
        .await
        .unwrap();
    assert!(out.fragments.is_empty());
    assert_eq!(out.notes.len(), 1, "{:?}", out.notes);
    let note = &out.notes[0];
    assert!(
        note.contains("«расторгнут» — 1, «договор» — 3, «аренд» — 0"),
        "{note}"
    );
    assert!(note.ends_with("Повторите с find = «расторгнут»."), "{note}");

    // Слово есть только внутри другого слова: мешает whole_word.
    let out = svc
        .get_decision(ask("договоров", true), token())
        .await
        .unwrap();
    assert!(
        out.notes[0].ends_with("Повторите с find = «договор» без whole_word."),
        "{:?}",
        out.notes
    );

    // «новил» внутри «УСТАНОВИЛ» — не вхождение слова.
    let out = svc.get_decision(ask("новил", true), token()).await.unwrap();
    assert_eq!(out.notes[0], "в тексте акта совпадений с find нет.");

    // Ни одного слова нет: подсказывать нечего.
    let out = svc
        .get_decision(ask("ипотека", false), token())
        .await
        .unwrap();
    assert_eq!(out.notes, vec!["в тексте акта совпадений с find нет."]);
}

/// Поиск и продолжение текста не повторяют цитаты реквизитов и ссылки на
/// страницы участников: акт уже открывали.
#[tokio::test]
async fn continuation_is_short() {
    let fake = fake_with_act();
    let svc = services(&fake, Profile::None);
    let first = svc.get_decision(full(URL), token()).await.unwrap().render();
    assert!(first.contains("Реквизиты из шапки текста:"), "{first}");
    assert!(first.contains("Страницы на sudact:"), "{first}");
    for more in [
        DecisionInput {
            find: Some("регресс".into()),
            ..input(URL)
        },
        DecisionInput {
            offset: Some(3000),
            ..full(URL)
        },
    ] {
        let text = svc.get_decision(more, token()).await.unwrap().render();
        assert!(text.contains("Реквизиты из шапки: "), "{text}");
        assert!(text.contains("(цитаты — view = head)."), "{text}");
        assert!(!text.contains("Страницы на sudact:"), "{text}");
    }
}

/// Вместо ссылки передан номер дела: ошибка ведёт к поиску дела.
#[tokio::test]
async fn case_number_instead_of_a_link_is_redirected() {
    let fake = FakeUpstream::empty();
    let svc = services(&fake, Profile::None);
    for (typed, number) in [
        ("2-12729/2025", "2-12729/2025"),
        ("дело № A40-49326/2026", "А40-49326/2026"),
    ] {
        let e = svc.get_decision(input(typed), token()).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument);
        assert!(e.message.contains("номер дела"), "{}", e.message);
        let action = e.action.unwrap();
        assert!(
            action.contains("sudact_find_case") && action.contains(number),
            "{action}"
        );
    }
    let e = svc
        .get_decision(input("https://example.org/2-12729/2025"), token())
        .await
        .unwrap_err();
    assert!(!e.message.contains("номер дела"), "{}", e.message);
    assert!(fake.decision_refs().is_empty());
}

/// Адрес ресурса акта из ответа читается тем же инструментом.
#[tokio::test]
async fn act_uri_is_accepted() {
    let fake = fake_with_act();
    let out = services(&fake, Profile::None)
        .get_decision(input("sudact://act/regular/T13cdsfA411P"), token())
        .await
        .unwrap();
    assert_eq!(out.section, Section::Regular);
    assert_eq!(fake.decision_refs().len(), 1);
}
