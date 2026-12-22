//! Представление ответов текстом и потолок размера (architecture.md, 8.2;
//! casuslegal-synergy.md, 3.3) на структурах, собранных вручную.

mod mcp_common;

use mcp_common::*;
use sudact_mcp::api::*;
use sudact_mcp::domain::{ErrorCode, Section, ToolError};
use sudact_mcp::mcp::MAX_RESPONSE_CHARS;
use sudact_mcp::mcp::render::{Render, char_len, render_error, respond};

/// Сколько карточек в тексте (строки ссылок).
fn cards_in_text(text: &str) -> usize {
    text.lines()
        .filter(|l| l.trim_start().starts_with("https://sudact.ru/") && l.contains("(doc_id: "))
        .count()
}

#[test]
fn typical_search_is_light() {
    for section in [Section::Regular, Section::Arbitral] {
        let out = search_output(&[(section, 10)]);
        let (text, value) = respond(out, MAX_RESPONSE_CHARS).unwrap();
        assert!(
            char_len(&text) <= 8_000,
            "{section:?}: {} символов\n{text}",
            char_len(&text)
        );
        assert_eq!(cards_in_text(&text), 10);
        assert!(text.contains("найдено 3 320; показано 10"));
        assert!(text.contains("Статья: Статья 333. Уменьшение неустойки(ГК РФ)"));
        assert!(text.contains("Фрагмент: «Суд, оценив"));
        assert_eq!(value["truncated"], false);
        assert_eq!(
            value["sections"][0]["results"].as_array().unwrap().len(),
            10
        );
        // Не JSON и без постоянных правил источника.
        assert!(!text.trim_start().starts_with('{'));
        assert!(!text.contains("raw_snippet"));
    }
    let arb = respond(search_output(&[(Section::Arbitral, 1)]), MAX_RESPONSE_CHARS)
        .unwrap()
        .0;
    assert!(arb.contains("Суть спора: Экономические споры"));
    assert!(arb.contains("дело: А40-0/2025"));
}

#[test]
fn search_section_statuses() {
    let mut out = search_output(&[
        (Section::Regular, 0),
        (Section::Magistrate, 0),
        (Section::Arbitral, 1),
    ]);
    out.sections[0].status = SectionStatus::Empty;
    out.sections[0].total_found = Some(0);
    out.sections[1].status = SectionStatus::Error;
    out.sections[1].error = Some(
        ToolError::new(
            ErrorCode::UpstreamTimeout,
            "Поиск не успел. Это не пустой результат.",
        )
        .with_action("Повторите через минуту."),
    );
    out.sections[2].total_found = Some(100_000);
    out.sections[2].total_is_lower_bound = true;
    out.sections[2].date_filter_suspect = true;
    out.sections_skipped.push(SkippedSection {
        section: Section::Vsrf,
        reason: "фильтр не поддерживается".into(),
        unsupported_filters: vec!["instance".into()],
    });
    out.notes.push("Параметр judge проигнорирован.".into());
    out.hints.push("Запрос длиннее пяти слов.".into());
    out.next_cursor = Some("c2".into());
    let text = out.render();
    assert!(text.contains("## Суды общей юрисдикции (regular): в sudact не найдено"));
    assert!(
        text.contains("## Мировые судьи (magistrate): ошибка upstream_timeout: Поиск не успел.")
    );
    assert!(text.contains("Что делать: Повторите через минуту."));
    assert!(text.contains("найдено более 100 000"));
    assert!(text.contains("фильтр дат"));
    assert!(text.contains(
        "Пропущенные разделы:\n- Верховный суд (vsrf): фильтр не поддерживается [instance]"
    ));
    assert!(text.contains("Примечания:\n- Параметр judge проигнорирован."));
    assert!(text.contains("Внимание:\n- Запрос длиннее пяти слов."));
    assert!(text.contains("cursor = \"c2\""));
    // Предупреждения о запросе — до выдачи, примечания — в конце.
    assert!(text.find("Внимание:").unwrap() < text.find("## Суды общей").unwrap());
    assert!(text.find("Примечания").unwrap() > text.find("## Арбитражные").unwrap());
}

#[test]
fn search_titles_drop_the_number_chain() {
    let mut out = search_output(&[(Section::Regular, 2)]);
    out.sections[0].results[0].sudact_title =
        "Решение № 2-0/2025 2-0/2025(2-928/2024;)~М-784/2024 2-928/2024 М-784/2024 от 26 января 2026 г. по делу № 2-0/2025"
            .into();
    let text = out.render();
    assert!(text.contains("1. Решение от 26 января 2026 г.\n"), "{text}");
    assert!(text.contains("дело: 2-0/2025"));
    assert!(!text.contains("М-784/2024"));
    // В структуре заголовок сайта остаётся как есть.
    let (_, value) = respond(out, MAX_RESPONSE_CHARS).unwrap();
    assert!(
        value["sections"][0]["results"][0]["sudact_title"]
            .as_str()
            .unwrap()
            .contains("М-784/2024")
    );
}

#[test]
fn search_proceeding_filter_is_explained() {
    let mut out = search_output(&[(Section::Regular, 2), (Section::Magistrate, 0)]);
    out.proceeding = Some(Proceeding::Koap);
    out.sections[0].total_found = Some(607);
    out.sections[0].scanned = Some(40);
    out.sections[0].rejected = [
        ("Гражданское".to_string(), 30),
        ("Административное".to_string(), 8),
    ]
    .into_iter()
    .collect();
    out.sections[1].status = SectionStatus::Empty;
    out.sections[1].total_found = Some(27);
    out.sections[1].scanned = Some(27);
    out.sections[1].rejected = [("Гражданское".to_string(), 27)].into_iter().collect();
    out.next_steps = vec!["без proceeding".into(), "без area".into()];
    let text = out.render();
    assert!(text.contains(
        "Вид производства: дела об административных правонарушениях (КоАП) (proceeding = koap)"
    ));
    assert!(
        text.contains(
            "## Суды общей юрисдикции (regular): найдено 607; просмотрено 40; показано 2"
        )
    );
    assert!(text.contains("Отсеяно по виду производства: Административное — 8, Гражданское — 30."));
    assert!(text.contains(
        "## Мировые судьи (magistrate): найдено 27; просмотрено 27; среди просмотренных нет дел этого вида (koap)"
    ));
    assert!(
        text.contains(
            "Что попробовать — тот же вызов с одной правкой:\n- без proceeding\n- без area"
        )
    );
}

#[test]
fn search_series_and_relaxed_preview() {
    let mut out = search_output(&[(Section::Regular, 3), (Section::Magistrate, 0)]);
    let lead = out.sections[0].results[1].doc_id.clone();
    out.sections[0].series = vec![Series {
        doc_id: lead.clone(),
        twins: vec![
            Twin {
                doc_id: doc_id(71),
                case_number: Some("2-71/2025".into()),
            },
            Twin {
                doc_id: doc_id(72),
                case_number: None,
            },
        ],
    }];
    out.sections[1].status = SectionStatus::Empty;
    out.sections[1].total_found = Some(0);
    out.sections[1].relaxed_fallback = true;
    out.sections[1].relaxed_preview = vec![card(Section::Magistrate, 90)];
    let text = out.render();
    assert!(
        text.contains(&format!(
            "   Ещё 2 акта того же суда с почти тем же фрагментом (section=regular): 2-71/2025 (doc_id: {}); doc_id: {}",
            doc_id(71),
            doc_id(72)
        )),
        "{text}"
    );
    // Образец ослабленной выдачи помечен и не нумеруется как результат.
    assert!(text.contains("Ниже не результат"));
    assert!(text.contains("~ Решение от 12 марта 2025 г.\n"));
    assert!(text.contains("## Мировые судьи (magistrate): в sudact не найдено"));

    // Усечение убирает серию вместе с её карточкой.
    let mut big = search_output(&[(Section::Regular, 50), (Section::Arbitral, 50)]);
    let last = big.sections[0].results[49].doc_id.clone();
    big.sections[0].series = vec![Series {
        doc_id: last,
        twins: vec![Twin {
            doc_id: doc_id(99),
            case_number: None,
        }],
    }];
    let (text, value) = respond(big, 20_000).unwrap();
    assert_eq!(value["truncated"], true);
    assert!(value["sections"][0].get("series").is_none(), "{text}");
    assert!(!text.contains("с почти тем же фрагментом"));
}

#[test]
fn search_truncates_at_card_boundary() {
    let mut out = search_output(&[
        (Section::Regular, 50),
        (Section::Magistrate, 50),
        (Section::Arbitral, 50),
        (Section::Vsrf, 50),
    ]);
    out.next_cursor = Some("next".into());
    let full = char_len(&out.render());
    assert!(
        full > MAX_RESPONSE_CHARS,
        "проверка не имеет смысла: {full}"
    );
    let (text, value) = respond(out, MAX_RESPONSE_CHARS).unwrap();
    assert!(char_len(&text) <= MAX_RESPONSE_CHARS);
    assert_eq!(value["truncated"], true);
    let shown: usize = value["sections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["results"].as_array().unwrap().len())
        .sum();
    // Текст и structuredContent описывают одни и те же карточки.
    assert_eq!(cards_in_text(&text), shown);
    assert!(shown > 0 && shown < 200);
    // Карточки убираются равномерно: ни один раздел не потерян целиком.
    for s in value["sections"].as_array().unwrap() {
        assert!(!s["results"].as_array().unwrap().is_empty());
    }
    let note = value["notes"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .as_str()
        .unwrap();
    assert!(note.starts_with("ответ усечён:"), "{note}");
    assert!(note.contains("scope") && note.contains("next_cursor"));
    assert!(text.contains(note));
    // Карточки целы: у каждой показанной есть и ссылка, и фрагмент.
    assert_eq!(text.matches("Фрагмент: «").count(), shown);
}

#[test]
fn candidates_truncate_from_the_tail() {
    let candidates: Vec<Candidate> = (0..150)
        .map(|i| Candidate {
            card: card(Section::Regular, i),
            hit_count: (150 - i) as u32,
            matched_queries: vec![0, 2],
        })
        .collect();
    let out = FindCandidatesOutput {
        source: SOURCE.into(),
        evidence: EVIDENCE_RAW_SNIPPET.into(),
        candidates,
        per_query: vec![QueryStat {
            index: 0,
            query: "оправдательный приговор".into(),
            sections: vec![QuerySectionStat {
                section: Section::Regular,
                status: SectionStatus::Ok,
                total_found: Some(42),
                total_is_lower_bound: false,
                error: None,
            }],
        }],
        sections_skipped: vec![],
        notes: vec![],
        requests_used: 17,
        truncated: false,
    };
    let (text, value) = respond(out, MAX_RESPONSE_CHARS).unwrap();
    assert!(char_len(&text) <= MAX_RESPONSE_CHARS);
    assert_eq!(value["truncated"], true);
    let shown = value["candidates"].as_array().unwrap().len();
    assert_eq!(cards_in_text(&text), shown);
    // Остались самые частые.
    assert_eq!(value["candidates"][0]["hit_count"], 150);
    assert!(text.contains("[0] «оправдательный приговор»: regular — найдено 42"));
    assert!(text.contains("Совпадений: 150 (формулировки 0, 2)"));
    assert!(text.contains(&format!("показаны первые {shown} кандидатов из 150")));
}

#[test]
fn decision_shows_requisites_with_quotes() {
    let out = decision_output("РЕШЕНИЕ\nИменем Российской Федерации\n...".into(), 0, 40);
    let text = out.render();
    assert!(text.starts_with("Решение № 2-5/2025"));
    assert!(text.contains("Реквизиты из шапки текста:"));
    assert!(text.contains("- суд: Никулинский районный суд города Москвы — «Никулинский районный суд города Москвы в составе"));
    assert!(text.contains("- номер дела: 2-5/2025 — «Дело № 2-5/2025»"));
    assert!(text.contains("- вид акта: РЕШЕНИЕ — «Р Е Ш Е Н И Е»"));
    assert!(
        text.contains("- дата объявления резолютивной части: 2025-03-12 — «12 марта 2025 года»")
    );
    assert!(text.contains("- не извлечены: дата изготовления в полном объёме"));
    assert!(text.contains("Текст (полный текст; символы 0–"));
    assert!(text.contains("Именем Российской Федерации"));
    // Акт общей юрисдикции: блок сайта — одинаковые номера региона, а не дело.
    assert!(!text.contains("Другие акты этого дела"));
    assert!(text.contains(
        "Акты региона с тем же номером дела — суд может быть другим, тогда это другое дело (1):"
    ));
    assert!(text.contains(
        "- суд: Никулинский районный суд — https://sudact.ru/regular/court/CourtAbc123/"
    ));
    // Порядок: реквизиты, затем текст, затем акты дела.
    let (h, t, r) = (
        text.find("Реквизиты").unwrap(),
        text.find("Текст (").unwrap(),
        text.find("Акты региона с тем же номером").unwrap(),
    );
    assert!(h < t && t < r);
}

#[test]
fn decision_fragments_and_next_offset() {
    let mut out = decision_output(String::new(), 0, 90_000);
    out.text = None;
    out.fragments = vec![TextFragment {
        offset: 1234,
        match_offset: 1245,
        match_count: 1,
        text: "суд снизил\nнеустойку".into(),
    }];
    let text = out.render();
    assert!(text.contains("Фрагменты с совпадениями (1):\n[offset 1234] «суд снизил неустойку»"));
    let mut out = decision_output("абв".into(), 100, 90_000);
    out.next_offset = Some(103);
    assert!(
        out.render()
            .contains("Продолжение текста: view = full, offset = 103")
    );
}

#[test]
fn decision_truncates_text_with_continuation() {
    let paragraph = "Суд установил обстоятельства дела и исследовал доказательства.\n";
    let body: String = paragraph.repeat(1500); // ≈ 95 000 символов
    let len = char_len(&body);
    let out = decision_output(body, 1000, 1000 + len);
    let (text, value) = respond(out, MAX_RESPONSE_CHARS).unwrap();
    assert!(char_len(&text) <= MAX_RESPONSE_CHARS);
    assert_eq!(value["truncated"], true);
    let kept = char_len(value["text"].as_str().unwrap());
    assert!(kept > 30_000, "оставлено слишком мало: {kept}");
    let next = value["next_offset"].as_u64().unwrap() as usize;
    assert_eq!(next, 1000 + kept);
    // Режется по концу абзаца.
    assert!(value["text"].as_str().unwrap().ends_with('\n'));
    assert!(text.contains(&format!("продолжение — view=full, offset={next}")));
    assert!(text.contains(&format!("Продолжение текста: view = full, offset = {next}")));
}

/// Шапка и резолютив: диапазоны символов — настоящие, а не «0–длина ответа»;
/// пропущенная описательная часть читается с конца шапки. При усечении
/// диапазоны считаются по тому, что осталось.
#[test]
fn decision_operative_reports_real_ranges() {
    // Акт 20 000 символов: шапка 0–1 200, мотивировка 1 200–15 000, резолютив 15 000–20 000.
    let head = "Ш".repeat(1200);
    let op = "Р".repeat(5000);
    let mut out = decision_output(format!("{head}\n[…]\n{op}"), 0, 20_000);
    out.view = View::Operative;
    out.gap = Some(TextGap {
        start: 1200,
        end: 15_000,
    });
    let text = out.render();
    assert!(
        text.contains(
            "Текст (шапка и резолютивная часть; символы 0–1 200 и 15 000–20 000 из 20 000):"
        ),
        "{text}"
    );
    assert!(text.contains(
        "Пропуск «[…]» — описательная часть, символы 1 200–15 000: view = full, offset = 1200"
    ));
    assert!(!text.contains("символы 0–6 205"), "{text}");
    assert!(out.resource_links().len() == 1);

    // Усечено внутри резолютива: второй отрезок короче.
    let mut cut = out.clone();
    cut.text = Some(format!("{head}\n[…]\n{}", "Р".repeat(100)));
    assert!(
        cut.render()
            .contains("символы 0–1 200 и 15 000–15 100 из 20 000):")
    );
    // Усечено внутри шапки: пропуска в тексте нет.
    cut.text = Some("Ш".repeat(700));
    let t = cut.render();
    assert!(t.contains("символы 0–700 из 20 000):"), "{t}");
    assert!(!t.contains("Пропуск «[…]»"), "{t}");

    // Ответ, которому пришлось ужаться, — те же правила.
    let mut big = out.clone();
    big.text = Some(format!("{head}\n[…]\n{}", "Р\n".repeat(30_000)));
    big.char_count = 80_000;
    big.gap = Some(TextGap {
        start: 1200,
        end: 20_000,
    });
    let (t, v) = respond(big, MAX_RESPONSE_CHARS).unwrap();
    assert_eq!(v["truncated"], true);
    let kept = char_len(v["text"].as_str().unwrap());
    let end = 20_000 + kept - 1200 - char_len("\n[…]\n");
    let digits = |n: usize| {
        let s = n.to_string();
        let mut o = String::new();
        for (i, c) in s.chars().enumerate() {
            if i > 0 && (s.len() - i).is_multiple_of(3) {
                o.push(' ');
            }
            o.push(c);
        }
        o
    };
    assert!(
        t.contains(&format!(
            "символы 0–1 200 и 20 000–{} из 80 000):",
            digits(end)
        )),
        "{}",
        t.lines().find(|l| l.starts_with("Текст (")).unwrap_or("")
    );
    // Продолжение названо конкретным смещением в акте, а не «offset и max_chars».
    assert_eq!(v["next_offset"].as_u64(), Some(end as u64));
    assert!(
        t.contains(&format!("продолжение — view=full, offset={end}.")),
        "{t}"
    );
    assert!(t.contains(&format!("Продолжение текста: view = full, offset = {end}")));

    // Усечено внутри шапки: продолжение — с места обрыва, до пропуска.
    let mut big = out.clone();
    big.text = Some(format!("{}\n[…]\n{op}", "Ш\n".repeat(30_000)));
    big.char_count = 120_000;
    big.gap = Some(TextGap {
        start: 60_000,
        end: 115_000,
    });
    let (t, v) = respond(big, MAX_RESPONSE_CHARS).unwrap();
    assert_eq!(v["truncated"], true);
    let kept = char_len(v["text"].as_str().unwrap());
    assert!(kept < 60_000);
    assert_eq!(v["next_offset"].as_u64(), Some(kept as u64));
    assert!(
        t.contains(&format!("продолжение — view=full, offset={kept}.")),
        "{t}"
    );
    assert!(!t.contains("с offset и max_chars"), "{t}");
}

/// Усечение под потолок в режимах head и operative: строка пропуска и строка
/// продолжения входят в оценку места — ответ не длиннее потолка, а примечание,
/// продолжение и акты дела не срезаны.
#[test]
fn decision_truncated_head_and_operative_fit_cap() {
    for max in [MAX_RESPONSE_CHARS, 20_000, 5_000] {
        // operative: шапка 0–1 500, пропуск до 115 000, резолютив длиннее потолка
        // и без переводов строк — режется ровно по бюджету.
        let mut op = decision_output(
            format!("{}\n[…]\n{}", "Ш".repeat(1500), "Р".repeat(60_000)),
            0,
            175_000,
        );
        op.view = View::Operative;
        op.gap = Some(TextGap {
            start: 1500,
            end: 115_000,
        });
        // head: неразмеченная шапка, тоже длиннее потолка.
        let mut head = decision_output("Ш".repeat(78_000), 0, 100_000);
        head.view = View::Head;
        for (out, gap) in [(op, true), (head, false)] {
            let (t, v) = respond(out, max).unwrap();
            assert!(char_len(&t) <= max, "{max}: {} символов", char_len(&t));
            assert_eq!(v["truncated"], true);
            let next = v["next_offset"].as_u64().unwrap();
            assert!(
                t.contains(&format!("Продолжение текста: view = full, offset = {next}")),
                "{t}"
            );
            assert!(t.contains(&format!("продолжение — view=full, offset={next}.")));
            assert_eq!(t.contains("Пропуск «[…]»"), gap);
            assert!(
                t.contains("Акты региона с тем же номером дела"),
                "{max}: {t}"
            );
            assert!(!t.contains("превышен потолок"), "{t}");
        }
    }
}

/// Ссылка на акт целиком — только когда в ответе не весь текст акта.
#[test]
fn decision_links_the_whole_act_when_text_is_partial() {
    let link_of = |out: &DecisionOutput| {
        let links = out.resource_links();
        assert!(links.len() <= 1);
        links.into_iter().next()
    };
    // Весь текст: ссылки нет.
    let out = decision_output("Текст акта.".into(), 0, 11);
    assert!(link_of(&out).is_none());
    // Шапка и резолютив длинного акта.
    let mut out = decision_output("Шапка.\n[…]\nРЕШИЛ: иск удовлетворить.".into(), 0, 5000);
    out.view = View::Operative;
    let link = link_of(&out).expect("ссылка на акт");
    assert_eq!(link.uri, format!("sudact://act/regular/{}", out.doc_id));
    assert_eq!(link.name, format!("Полный текст акта {}", out.doc_id));
    assert_eq!(link.mime_type.as_deref(), Some("text/markdown"));
    assert!(link.description.as_deref().is_some_and(|d| !d.is_empty()));
    // Окно полного текста с продолжением и окно не с начала.
    let mut out = decision_output("абв".into(), 0, 90_000);
    out.next_offset = Some(3);
    assert!(link_of(&out).is_some());
    let out = decision_output("вг".into(), 2, 4);
    assert!(link_of(&out).is_some());
    // Фрагменты вместо текста.
    let mut out = decision_output(String::new(), 0, 90_000);
    out.text = None;
    assert!(link_of(&out).is_some());
    // Весь текст, усечённый по потолку ответа, — ссылка появляется после fit.
    let body = "Суд установил обстоятельства дела.\n".repeat(2000);
    let len = char_len(&body);
    let mut out = decision_output(body, 0, len);
    assert!(link_of(&out).is_none());
    let _ = out.fit(MAX_RESPONSE_CHARS);
    assert!(out.next_offset.is_some());
    assert!(link_of(&out).is_some());
}

// ---------- законодательство ----------

/// Карточка закона: место в акте, только ссылка (doc_id — путь из неё).
#[test]
fn law_cards_show_the_place_in_the_act() {
    let mut out = search_output(&[]);
    out.article = None;
    let mut s = section_result(Section::Law, 0);
    s.results = vec![
        law_card(
            LAW_ARTICLE,
            Some(
                "Раздел III. Общая часть обязательственного права › Глава 23. Обеспечение исполнения обязательств › Статья 330. Понятие неустойки",
            ),
        ),
        law_card("gk-rf-chast1", None),
    ];
    out.sections = vec![s];
    let text = out.render();
    assert!(
        text.contains(&format!(
            "1. \"Гражданский кодекс Российской Федерации (часть первая)\" от 30.11.1994 N 51-ФЗ\n   \
             Место в акте: Раздел III. Общая часть обязательственного права › Глава 23. Обеспечение \
             исполнения обязательств › Статья 330. Понятие неустойки\n   https://sudact.ru/law/{LAW_ARTICLE}/\n"
        )),
        "{text}"
    );
    assert!(
        text.contains("\n   https://sudact.ru/law/gk-rf-chast1/"),
        "{text}"
    );
    assert!(!text.contains("doc_id"), "{text}");
    assert_eq!(text.matches("Место в акте").count(), 1);
}

/// Ответ по главе закона: без реквизитов судов, навигация до текста,
/// оглавление после него с отступом по уровню.
#[test]
fn law_decision_shows_navigation_and_contents() {
    let out = law_decision_output("Глава 23. ОБЕСПЕЧЕНИЕ ИСПОЛНЕНИЯ ОБЯЗАТЕЛЬСТВ".into(), 3, 3);
    let text = out.render();
    let want = "Глава 23. Обеспечение исполнения обязательств\n\
         Законодательство (law) — https://sudact.ru/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/\n\
         Акт: Гражданский кодекс Российской Федерации (часть первая) от 30.11.1994 N 51-ФЗ (ред. от 10.06.2026) — https://sudact.ru/law/gk-rf-chast1/\n\
         Путь: Раздел III. Общая часть обязательственного права › Подраздел 1. Общие положения об обязательствах\n\
         ← Назад: Глава 22. Исполнение обязательств — https://sudact.ru/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-22/\n\
         \n\
         Текст (полный текст; символы 0–45 из 45):\n\
         Глава 23. ОБЕСПЕЧЕНИЕ ИСПОЛНЕНИЯ ОБЯЗАТЕЛЬСТВ\n\
         \n\
         Оглавление (3):\n  \
         - Статья 329. Положение об обеспечении исполнения обязательств — https://sudact.ru/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/statia-329/\n  \
         - Статья 330. Положение об обеспечении исполнения обязательств — https://sudact.ru/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/statia-330/\n    \
         - Статья 331. Положение об обеспечении исполнения обязательств — https://sudact.ru/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/statia-331/";
    assert_eq!(text, want);
    // Всё на месте: ссылки на ресурс нет; урезанное оглавление — есть.
    assert!(out.resource_links().is_empty());
    let out = law_decision_output("Текст.".into(), 3, 90);
    assert!(out.render().contains("Оглавление (3 из 90):"));
    let links = out.resource_links();
    assert_eq!(links.len(), 1);
    assert_eq!(
        links[0].uri,
        "sudact://act/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23"
    );
    assert!(links[0].name.contains("законодательства"));
    // Ресурс — узел с оглавлением, а не текст главы или кодекса целиком.
    assert_eq!(
        links[0].name,
        "Узел законодательства gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23: текст, навигация, полное оглавление"
    );
    assert!(!links[0].name.contains("целиком"));
    let about = links[0].description.as_deref().unwrap();
    assert!(about.contains("тексты статей — на их страницах"), "{about}");
}

/// Отступ оглавления — от самого мелкого уровня в показанном списке: список,
/// отобранный по `find` из глубины кодекса, начинается с одного отступа, а
/// вложенность внутри него сохраняется.
#[test]
fn law_contents_indent_from_the_shallowest_shown_level() {
    let mut out = law_decision_output("Текст.".into(), 4, 4);
    let nav = out.law.as_mut().unwrap();
    for (e, level) in nav.contents.iter_mut().zip([3, 4, 5, 3]) {
        e.level = level;
    }
    let text = out.render();
    let toc = text.split_once("Оглавление (4):\n").unwrap().1;
    let indents: Vec<usize> = toc
        .lines()
        .map(|l| l.len() - l.trim_start().len())
        .collect();
    assert_eq!(indents, [2, 4, 6, 2], "{toc}");
    assert!(toc.starts_with("  - Статья 329."), "{toc}");
}

/// Практика по статье: готовый вызов `article` — только для статьи кодекса,
/// который знает автодополнение; у статьи федерального закона — ссылка на
/// страницу sudact без вызова.
#[test]
fn law_practice_hint_only_for_code_articles() {
    let mut out = law_decision_output("Текст.".into(), 0, 0);
    let nav = out.law.as_mut().unwrap();
    for (article, call) in [
        ("330 ГК РФ", true),
        ("61.2 НК РФ", true),
        ("12.8 КОАП", true),
        ("12.8 КоАП РФ", false),
        ("48 ФЗ от 13.07.2015 № 218-ФЗ", false),
        ("330 ГК", false),
    ] {
        nav.practice_article = Some(article.into());
        assert_eq!(nav.practice_search_article().is_some(), call, "{article}");
    }
    nav.practice_article = Some("48 ФЗ от 13.07.2015 № 218-ФЗ".into());
    let text = out.render();
    assert!(
        text.contains(
            "Судебная практика по статье 48 ФЗ от 13.07.2015 № 218-ФЗ есть на странице sudact: \
             https://sudact.ru/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/\n"
        ),
        "{text}"
    );
    assert!(!text.contains("sudact_search article"), "{text}");

    out.law.as_mut().unwrap().practice_article = Some("12.8 КОАП".into());
    assert!(
        out.render()
            .contains("Судебная практика по статье: sudact_search article = \"12.8 КОАП\"\n")
    );
}

/// Потолок ответа: сначала уходят пункты оглавления, текст цел; если и без
/// оглавления длинно — режется текст.
#[test]
fn law_decision_fit_drops_contents_before_text() {
    let body = "Пункт статьи закона.\n".repeat(1500); // 31 500 символов
    let len = char_len(&body);
    let out = law_decision_output(body.clone(), 120, 120);
    assert!(char_len(&out.render()) > MAX_RESPONSE_CHARS);
    let (text, value) = respond(out.clone(), MAX_RESPONSE_CHARS).unwrap();
    assert!(char_len(&text) <= MAX_RESPONSE_CHARS);
    assert_eq!(value["truncated"], true);
    assert_eq!(char_len(value["text"].as_str().unwrap()), len);
    assert!(value.get("next_offset").is_none());
    let shown = value["law"]["contents"].as_array().unwrap().len();
    assert!(0 < shown && shown < 120, "{shown}");
    assert_eq!(value["law"]["contents_total"], 120);
    assert!(text.contains(&format!(
        "ответ усечён: оглавление показано не полностью ({shown} из 120 пунктов); целиком — в ресурсе sudact://act/law/gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23."
    )), "{text}");
    assert!(text.contains(&format!("Оглавление ({shown} из 120):")));
    let mut fitted = out;
    let _ = fitted.fit(MAX_RESPONSE_CHARS);
    assert_eq!(fitted.resource_links().len(), 1);

    // Текст длиннее потолка: оглавления нет, текст режется с продолжением.
    let body = "Пункт статьи закона.\n".repeat(2500);
    let out = law_decision_output(body, 120, 120);
    let (text, value) = respond(out, MAX_RESPONSE_CHARS).unwrap();
    assert!(char_len(&text) <= MAX_RESPONSE_CHARS);
    assert!(value["law"].get("contents").is_none());
    let next = value["next_offset"].as_u64().unwrap();
    assert!(next > 30_000, "{next}");
    assert!(
        text.contains("оглавление показано не полностью (0 из 120 пунктов)"),
        "{text}"
    );
    assert!(
        text.contains(&format!("продолжение — view=full, offset={next}")),
        "{text}"
    );
}

#[test]
fn rows_truncate_with_offset() {
    let out = SampleRowsOutput {
        job_id: "job1".into(),
        offset: 10,
        total_rows: 50,
        rows: (10..15).map(|i| sample_row(i, 15_000)).collect(),
        next_offset: Some(15),
        notes: vec![],
        truncated: false,
    };
    let (text, value) = respond(out, MAX_RESPONSE_CHARS).unwrap();
    assert!(char_len(&text) <= MAX_RESPONSE_CHARS);
    assert_eq!(value["truncated"], true);
    let rows = value["rows"].as_array().unwrap();
    assert!(!rows.is_empty() && rows.len() < 5);
    let last = rows.last().unwrap()["index"].as_u64().unwrap();
    assert_eq!(value["next_offset"].as_u64(), Some(last + 1));
    assert!(text.contains(&format!("продолжение — offset={}", last + 1)));
    assert!(text.starts_with(&format!("Задание job1: строки 10–{last} из 50")));
}

/// Строка выборки — без фрагмента выдачи: кодировать по нему нельзя, а места он
/// занимал больше остального. В структуре ответа фрагмент остаётся.
#[test]
fn sample_rows_have_no_snippets() {
    let mut row = sample_row(0, 10);
    row.card.snippet = "сырой фрагмент выдачи".into();
    let out = SampleRowsOutput {
        job_id: "job1".into(),
        offset: 0,
        total_rows: 1,
        rows: vec![row],
        next_offset: None,
        notes: vec![],
        truncated: false,
    };
    let (text, value) = respond(out, MAX_RESPONSE_CHARS).unwrap();
    assert!(!text.contains("Фрагмент"), "{text}");
    assert!(text.contains("вес "), "{text}");
    assert_eq!(value["rows"][0]["snippet"], "сырой фрагмент выдачи");
}

#[test]
fn single_huge_row_is_shortened_not_dropped() {
    let out = SampleRowsOutput {
        job_id: "job1".into(),
        offset: 0,
        total_rows: 1,
        rows: vec![sample_row(0, 120_000)],
        next_offset: None,
        notes: vec![],
        truncated: false,
    };
    let (text, value) = respond(out, MAX_RESPONSE_CHARS).unwrap();
    assert!(char_len(&text) <= MAX_RESPONSE_CHARS);
    assert_eq!(value["rows"].as_array().unwrap().len(), 1);
    assert!(text.contains("[текст строки усечён]"));
    assert_eq!(value["next_offset"], 1);
}

#[test]
fn error_rendering_is_compact_and_complete() {
    let e = ToolError {
        retry_after_secs: Some(900),
        ..ToolError::new(
            ErrorCode::UnknownFilterValue,
            "Регион «Москва» не найден в справочнике.",
        )
        .with_action("Выберите значение из sudact_list_filters.")
        .with_suggestions(vec!["Город Москва".into(), "Московская область".into()])
    };
    let text = render_error("sudact_search", &e);
    assert_eq!(
        text,
        "sudact_search: ошибка unknown_filter_value\n\
         Регион «Москва» не найден в справочнике.\n\
         Что делать: Выберите значение из sudact_list_filters.\n\
         Близкие значения: Город Москва; Московская область\n\
         Повторить не раньше чем через 900 с (≈ 15 мин)."
    );
}

fn part_report(i: u64, label: String) -> PartReport {
    PartReport {
        label,
        found: Some(1000 + i),
        found_is_lower_bound: i == 2,
        pages_reachable: 50,
        pages_fetched: 5,
        retrieved: 50,
        quota: 10,
        selected: 10,
        weight: Some(100.5),
        truncated: i == 2,
        incomplete: false,
        date_filter_suspect: false,
        notes: vec![],
    }
}

fn sample_status_output(parts: Vec<PartReport>) -> SampleStatusOutput {
    SampleStatusOutput {
        job_id: "j1".into(),
        state: JobState::Done,
        progress: JobProgress {
            parts_total: 3,
            parts_done: 3,
            pages_fetched: 15,
            texts_fetched: 30,
            requests_used: 120,
            budget: 300,
            rows_selected: 30,
            eta_minutes: None,
        },
        created_at: "2026-12-01T10:00:00Z".into(),
        finished_at: Some("2026-12-01T10:20:00Z".into()),
        expires_at: Some("2026-12-02T10:20:00Z".into()),
        report: Some(SampleReport {
            section: Section::Regular,
            query: SampleQueryEcho {
                query: Some("неустойка".into()),
                ..Default::default()
            },
            mode: SampleMode::RandomPages,
            seed: 1,
            n: 30,
            collected_at: "2026-12-01".into(),
            parts,
            found_exact_sum: 2001,
            parts_lower_bound: 1,
            retrieved_sum: 150,
            selected_sum: 30,
            coverage: Some(0.0749),
            unallocated: vec![],
            date_filter_suspect: vec![],
            requests_used: 120,
            budget: 300,
            budget_exhausted: false,
            weight_formula: "w = N_h / n_h".into(),
            caveats: vec!["Оценочная статистика по доступной выборке, не генеральная.".into()],
        }),
        error: None,
        notes: vec![],
        truncated: false,
    }
}

#[test]
fn sample_status_report() {
    let parts: Vec<PartReport> = (0..3).map(|i| part_report(i, format!("202{i}"))).collect();
    let out = sample_status_output(parts);
    let text = out.render();
    assert!(text.starts_with("Задание j1: завершено (done)"));
    assert!(text.contains("Ход: частей 3/3; страниц 15; текстов 30; запросов 120 из 300"));
    assert!(text.contains("Отчёт о методике"));
    assert!(text.contains("режим: random_pages"));
    assert!(text.contains("Параметры запроса: query «неустойка»"));
    assert!(text.contains("- 2020: 1 000 | 50/5 | 50 | 10 | 10 | 100,5"));
    assert!(text.contains("- 2022: более 1 002 | 50/5 | 50 | 10 | 10 | 100,5 | усечена"));
    assert!(text.contains("Охват: 7,5 %"));
    assert!(text.contains("Формула веса: w = N_h / n_h"));
    assert!(text.contains("Оговорки:\n- Оценочная статистика"));
    // Порядок: ход, затем отчёт.
    assert!(text.find("Ход:").unwrap() < text.find("Отчёт о методике").unwrap());
}

#[test]
fn guide_content_as_is() {
    let out = GuideOutput {
        topic: Some("statistics".into()),
        title: Some("Статистика".into()),
        content: Some("## Шаг 1\n\n- пункт\n".into()),
        topics: vec![
            GuideTopicInfo {
                id: "statistics".into(),
                title: "Статистика".into(),
            },
            GuideTopicInfo {
                id: "overview".into(),
                title: "Обзор".into(),
            },
        ],
    };
    let text = out.render();
    assert!(text.starts_with("# Статистика\n\n## Шаг 1\n\n- пункт"));
    assert!(text.ends_with("Другие темы (параметр topic): overview — Обзор"));
}

#[test]
fn small_outputs_render() {
    let text = status_output().render();
    assert!(text.contains("Источник (sudact):\n- breaker: closed\n- daily_used: 12"));
    let plan = SampleStartOutput {
        job_id: None,
        state: None,
        existing: false,
        plan: SamplePlan {
            section: Section::Arbitral,
            mode: SampleMode::RandomPages,
            n: 50,
            seed: 1,
            total_found: Some(100_000),
            total_is_lower_bound: true,
            parts_expected: 8,
            requests_estimate: 120,
            minutes_estimate: 3,
            budget: 300,
            daily_remaining: 2_500,
            fits_budget: true,
            requests_used_for_plan: 16,
        },
        notes: vec![],
    };
    let text = plan.render();
    assert!(text.starts_with("План сбора (dry_run, задание не создано):"));
    assert!(text.contains("Найдено: более 100 000; частей ожидается: 8"));
    assert!(text.contains("в суточном потолке осталось 2 500"));
    let courts = FindCourtOutput {
        courts: vec![],
        notes: vec![],
        truncated: false,
    };
    assert_eq!(courts.render(), "Суды по запросу не найдены.");
}

/// Отчёт с сотнями частей (дробление по регионам при большом бюджете) не
/// помещается в ответ: таблица частей усекается, а примечание говорит, где
/// взять остальное и как отразить это в справке.
#[test]
fn sample_status_truncation_says_how_to_continue() {
    let parts: Vec<PartReport> = (0..450)
        .map(|i| {
            part_report(
                i,
                format!("Ханты-Мансийский автономный округ - Югра / апелляция / 2025-01-01..2025-06-30 / {i}"),
            )
        })
        .collect();
    let (text, value) = respond(sample_status_output(parts), MAX_RESPONSE_CHARS).unwrap();
    assert!(char_len(&text) <= MAX_RESPONSE_CHARS);
    let shown = value["report"]["parts"].as_array().unwrap().len();
    assert!(shown > 0 && shown < 450, "{shown}");
    let note = value["notes"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .as_str()
        .unwrap();
    assert!(note.starts_with("ответ усечён:"), "{note}");
    assert!(note.contains(&format!("первые {shown} из 450")), "{note}");
    assert!(note.contains("sudact_sample_rows"), "{note}");
    assert!(text.contains(note));
}

/// Ошибка раздела в тексте — со всеми подробностями объекта ошибки: что
/// делать, близкие значения, срок повтора (architecture.md, 8.2).
#[test]
fn search_section_error_keeps_all_details() {
    let mut out = search_output(&[(Section::Regular, 1), (Section::Arbitral, 0)]);
    out.sections[1].status = SectionStatus::Error;
    out.sections[1].error = Some(ToolError {
        retry_after_secs: Some(600),
        ..ToolError::new(
            ErrorCode::UpstreamUnavailable,
            "sudact недоступен. Это не пустой результат.",
        )
        .with_action("Повторите позже.")
        .with_suggestions(vec!["Город Москва".into(), "Московская область".into()])
    });
    let text = out.render();
    assert!(
        text.contains("ошибка upstream_unavailable: sudact недоступен. Это не пустой результат.")
    );
    assert!(text.contains("Что делать: Повторите позже."));
    assert!(text.contains("Близкие значения: Город Москва; Московская область"));
    assert!(text.contains("Повторить не раньше чем через 600 с (≈ 10 мин)."));
}

/// У `sudact_find_candidates` ошибка раздела по формулировке — не только код:
/// сообщение («это не пустой результат»), что делать, срок повтора.
#[test]
fn candidates_query_errors_keep_all_details() {
    let timeout = ToolError::new(
        ErrorCode::UpstreamTimeout,
        "Поиск не успел. Это не пустой результат.",
    )
    .with_action("Повторите через минуту.");
    let unavailable = ToolError {
        retry_after_secs: Some(600),
        ..ToolError::new(ErrorCode::UpstreamUnavailable, "sudact недоступен.")
            .with_action("Повторите позже.")
    };
    let stat = |section, e: Option<ToolError>| QuerySectionStat {
        section,
        status: if e.is_some() {
            SectionStatus::Error
        } else {
            SectionStatus::Ok
        },
        total_found: e.is_none().then_some(42),
        total_is_lower_bound: false,
        error: e,
    };
    let out = FindCandidatesOutput {
        source: SOURCE.into(),
        evidence: EVIDENCE_RAW_SNIPPET.into(),
        candidates: vec![],
        per_query: vec![
            QueryStat {
                index: 0,
                query: "оправдательный приговор".into(),
                sections: vec![
                    stat(Section::Regular, Some(timeout)),
                    stat(Section::Arbitral, Some(unavailable.clone())),
                ],
            },
            QueryStat {
                index: 1,
                query: "в иске отказать".into(),
                sections: vec![
                    stat(Section::Regular, None),
                    stat(Section::Arbitral, Some(unavailable)),
                ],
            },
        ],
        sections_skipped: vec![],
        notes: vec![],
        requests_used: 3,
        truncated: false,
    };
    let (text, _) = respond(out, MAX_RESPONSE_CHARS).unwrap();
    assert!(text.contains("[0] «оправдательный приговор»: regular — ошибка upstream_timeout; arbitral — ошибка upstream_unavailable"), "{text}");
    assert!(
        text.contains("Поиск не успел. Это не пустой результат."),
        "{text}"
    );
    assert!(
        text.contains("Что делать: Повторите через минуту."),
        "{text}"
    );
    assert!(text.contains("sudact недоступен."), "{text}");
    assert!(text.contains("Что делать: Повторите позже."), "{text}");
    assert!(
        text.contains("Повторить не раньше чем через 600 с (≈ 10 мин)."),
        "{text}"
    );
    assert!(
        text.contains(
            "[1] «в иске отказать»: regular — найдено 42; arbitral — ошибка upstream_unavailable"
        ),
        "{text}"
    );
}

#[test]
fn export_lists_files_without_act_text() {
    let out = export_output(2, false);
    let text = out.render();
    assert!(text.starts_with(
        "Выгрузка sudact-20261202-a1b2c3: 2 акта в папке /home/u/proj/sudact-export/sudact-20261202-a1b2c3\n"
    ));
    assert!(text.contains("README.md (оговорки об источнике)"));
    assert!(text.contains(
        "1. acts/regular_AbCd0000xyZ.md — Никулинский районный суд (Город Москва); дело 2-0/2025; РЕШЕНИЕ; 2025-03-12; 12 345 симв."
    ));
    assert!(!text.contains("Архив"));

    let out = export_output(1, true);
    let text = out.render();
    let token = "ab".repeat(32);
    assert!(text.starts_with(
        "Выгрузка sudact-20261202-a1b2c3: 1 акт по ссылке; ссылки действуют до 2026-12-03T10:00:00Z\n"
    ));
    assert!(text.contains(&format!(
        "Архив (все файлы): https://mcp.example.org/x/{token}/bundle.zip"
    )));
    assert!(text.contains(&format!(
        "Оглавление: https://mcp.example.org/x/{token}/index.md"
    )));
    assert!(text.contains(&format!(
        "Файл по отдельности: https://mcp.example.org/x/{token}/<путь файла из перечня>"
    )));
    // Ссылки на отдельные файлы — не построчно.
    assert_eq!(text.matches("/x/").count(), 3);

    let mut out = export_output(5, false);
    out.files[1].part = Some("2025".into());
    out.files[1].weight = Some(12.5);
    out.files[2].date_full = Some("2025-03-19".into());
    out.files[3].date_resolutive = None;
    out.files[4] = ExportFile {
        court: None,
        case_number: None,
        act_kind: None,
        date_resolutive: None,
        date_full: None,
        ..out.files[4].clone()
    };
    let text = out.render();
    assert!(text.contains("; часть 2025; вес 12,5"));
    assert!(text.contains("2025-03-12, в полном объёме 2025-03-19;"));
    assert!(text.contains(
        "— Никулинский районный суд (Город Москва); дело 2-3/2025; РЕШЕНИЕ; даты не извлечены; 12 345 симв."
    ));
    assert!(text.contains("5. acts/regular_AbCd0004xyZ.md — даты не извлечены; 12 345 симв."));
    assert!(text.contains("Выгрузка sudact-20261202-a1b2c3: 5 актов"));
}

#[test]
fn export_failures_are_grouped_and_complete() {
    let mut out = export_output(1, false);
    let late = ToolError::new(
        ErrorCode::UpstreamTimeout,
        "Акт не запрашивался: время вызова (60 с) на исходе.",
    )
    .with_action("Повторите вызов — полученные акты уже в кэше.");
    for i in 0..3 {
        out.failed.push(ExportFailure {
            item: format!("https://sudact.ru/regular/doc/Late{i:04}xx/"),
            error: late.clone(),
        });
    }
    out.failed.push(ExportFailure {
        item: "плохая\nссылка".into(),
        error: ToolError::invalid("ссылка ведёт не на sudact.ru."),
    });
    out.notes.push("Выгружено 1 из 5.".into());
    let text = out.render();
    assert!(text.contains("Не выгружены (4):"));
    assert!(
        text.contains(
            "- upstream_timeout: Акт не запрашивался: время вызова (60 с) на исходе. (3)"
        )
    );
    assert!(text.contains("  Что делать: Повторите вызов — полученные акты уже в кэше."));
    assert!(text.contains(
        "  Акты: https://sudact.ru/regular/doc/Late0000xx/; https://sudact.ru/regular/doc/Late0001xx/; https://sudact.ru/regular/doc/Late0002xx/"
    ));
    assert!(
        text.contains(
            "- invalid_argument: ссылка ведёт не на sudact.ru. (1)\n  Акты: плохая ссылка"
        )
    );
    assert!(text.trim_end().ends_with("- Выгружено 1 из 5."));
}

#[test]
fn export_truncates_the_file_list_not_the_bundle() {
    let mut out = export_output(400, true);
    let (text, value) = respond(out.clone(), MAX_RESPONSE_CHARS).unwrap();
    assert!(char_len(&text) <= MAX_RESPONSE_CHARS, "{}", char_len(&text));
    assert_eq!(value["truncated"], true);
    let shown = value["files"].as_array().unwrap().len();
    assert!(shown > 100 && shown < 400, "{shown}");
    assert!(text.contains(&format!(
        "ответ усечён: в перечне {shown} из 400 файлов; полный перечень — index.md, невыгруженные — README.md набора."
    )));
    // Архив и оглавление на месте.
    assert!(text.contains("Архив (все файлы): "));
    // Перечень помещается — усечения нет.
    out.files.truncate(10);
    let (text, value) = respond(out, MAX_RESPONSE_CHARS).unwrap();
    assert_eq!(value["truncated"], false);
    assert!(!text.contains("ответ усечён"));
}

#[test]
fn find_truncation_resumes_with_the_first_hidden_match() {
    let mut out = decision_output(String::new(), 0, 90_000);
    out.text = None;
    out.next_offset = Some(80_000);
    out.fragments = (0..5)
        .map(|i| TextFragment {
            offset: i * 3000,
            match_offset: i * 3000 + 130,
            match_count: 3,
            text: "а".repeat(2000),
        })
        .collect();
    let (text, value) = respond(out, 6000).unwrap();
    let n = value["fragments"].as_array().unwrap().len();
    assert!(n > 0 && n < 5, "{n}");
    let next = n * 3000 + 130;
    assert_eq!(value["next_offset"], next);
    assert!(text.contains(&format!("find — offset = {next}")));
    assert!(text.contains("совпадений 3, первое с позиции 130"));
    assert!(char_len(&text) <= 6000);
}
