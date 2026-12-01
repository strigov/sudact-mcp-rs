//! `sudact_get_decision` на подделке источника и эталонном акте.

mod services_common;

use services_common::*;
use sudact_mcp::api::{DecisionInput, View};
use sudact_mcp::assets::Profile;
use sudact_mcp::domain::{ErrorCode, Section, UpstreamError};
use sudact_mcp::parse;

const URL: &str = "https://sudact.ru/regular/doc/T13cdsfA411P/?regular-txt=x";

fn input(url_or_id: &str) -> DecisionInput {
    DecisionInput {
        url_or_id: url_or_id.to_string(),
        ..Default::default()
    }
}

fn fake_with_act() -> std::sync::Arc<FakeUpstream> {
    let fake = FakeUpstream::empty();
    fake.with_decision(fixture_decision());
    fake
}

#[tokio::test]
async fn full_view_reads_in_windows() {
    let fake = fake_with_act();
    let svc = services(&fake, Profile::None);
    let d = fixture_decision();
    let total = d.char_count();

    let out = svc.get_decision(input(URL), token()).await.unwrap();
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
                    ..input(URL)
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
                ..input(URL)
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
                ..input(URL)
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
