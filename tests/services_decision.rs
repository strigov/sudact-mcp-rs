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
        "abc",
    ] {
        let e = svc.get_decision(input(bad), token()).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgument, "{bad}");
    }
    assert!(fake.decision_refs().is_empty());
}
