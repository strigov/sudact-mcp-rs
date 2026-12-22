//! Разбор эталонных страниц sudact (`tests/fixtures/sudact/2026-12-01/`, раздел
//! законодательства — `2026-12-10/`) и синтетических страниц для случаев,
//! которых в эталонах нет (капча, блок «документы по делу», лента вместо
//! выдачи, нарушенные инварианты).

use chrono::NaiveDate;
use sudact_mcp::domain::{
    AjaxOutcome, Decision, Dicts, DocId, EntityKind, PARSER_VERSION, ResponseClass, SearchPage,
    SearchPath, Section, TotalFound, UpstreamError,
};
use sudact_mcp::parse::{self, text};
use sudact_mcp::upstream::AjaxInterpreter;

/// Функции разбора ответа поиска подходят слою доступа без обёрток.
const _AJAX: AjaxInterpreter = parse::interpret_ajax;
const _SYNC: AjaxInterpreter = parse::interpret_sync;

fn fixture(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/sudact/2026-12-01/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn gap_fixture(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/sudact/2026-12-22/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn law_fixture(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/sudact/2026-12-10/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn ymd(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

fn page(outcome: AjaxOutcome) -> SearchPage {
    match outcome {
        AjaxOutcome::Page(p) => p,
        other => panic!("ожидалась выдача, получено {other:?}"),
    }
}

fn decision() -> sudact_mcp::domain::Decision {
    let id = DocId::parse("T13cdsfA411P").unwrap();
    parse::parse_decision(
        Section::Regular,
        &id,
        &fixture("regular_doc_T13cdsfA411P.html"),
    )
    .expect("акт разбирается")
}

// ---------- doc_ajax ----------

#[test]
fn ajax_status_new_is_pending() {
    let body = fixture("doc_ajax_regular_status_new.json");
    assert_eq!(
        parse::interpret_ajax(Section::Regular, 1, &body),
        AjaxOutcome::Pending
    );
}

/// «Найден 251 документ»: на первой странице один акт, вторая пуста, на третьей
/// снова акты. Пустая страница — не «ничего не найдено» и не конец выдачи.
#[test]
fn empty_page_inside_the_listing_is_a_gap() {
    let short = page(parse::interpret_ajax(
        Section::Magistrate,
        1,
        &gap_fixture("doc_ajax_magistrate_short_page1.json"),
    ));
    assert_eq!(short.cards.len(), 1);
    assert_eq!(short.total, Some(TotalFound::exact(251)));
    assert!(short.has_next && !short.is_gap());

    let gap = |n: u32| {
        page(parse::interpret_ajax(
            Section::Magistrate,
            n,
            &gap_fixture("doc_ajax_magistrate_gap_page2.json"),
        ))
    };
    for n in [1, 2, 25] {
        let p = gap(n);
        assert!(p.cards.is_empty() && !p.relaxed_fallback, "{n}");
        assert_eq!(p.total, Some(TotalFound::exact(251)), "{n}");
        assert!(p.is_gap() && p.has_next, "{n}");
    }
    // Последняя страница по числу найденного и страница за пределами выдачи.
    assert!(gap(26).is_gap() && !gap(26).has_next);
    assert!(!gap(27).is_gap() && !gap(27).has_next);
}

#[test]
fn ajax_empty_is_confirmed_zero() {
    let p = page(parse::interpret_ajax(
        Section::Regular,
        1,
        &fixture("doc_ajax_regular_empty.json"),
    ));
    assert!(p.cards.is_empty());
    assert_eq!(p.total, Some(TotalFound::ZERO));
    assert!(!p.has_next && !p.relaxed_fallback);
    assert_eq!(p.class(), ResponseClass::Empty);
    assert_eq!(p.path, SearchPath::Ajax);
}

#[test]
fn ajax_results_page1() {
    let p = page(parse::interpret_ajax(
        Section::Regular,
        1,
        &fixture("doc_ajax_regular_results_page1.json"),
    ));
    assert_eq!(p.cards.len(), 10);
    assert_eq!(p.total, Some(TotalFound::exact(3320)));
    assert!(p.has_next);
    assert!(!p.relaxed_fallback);
    assert_eq!(p.class(), ResponseClass::Ok);
    assert_eq!(
        (p.page, p.section, p.path),
        (1, Section::Regular, SearchPath::Ajax)
    );

    let c = &p.cards[0];
    assert_eq!(c.doc_id.as_str(), "XnlUzXBO1qWw");
    assert_eq!(c.section, Section::Regular);
    assert_eq!(c.url, "https://sudact.ru/regular/doc/XnlUzXBO1qWw/");
    assert_eq!(
        c.sudact_title,
        "Решение № 02-10759/2025 02-10759/2025~М-8070/2025 М-8070/2025 от 28 декабря 2025 г. по делу № 02-10759/2025"
    );
    assert_eq!(
        c.court.as_deref(),
        Some("Никулинский районный суд (Город Москва) - Гражданское")
    );
    assert_eq!(
        c.court_canonical.as_deref(),
        Some("Никулинский районный суд (Город Москва)")
    );
    assert_eq!(c.category.as_deref(), Some("Гражданское"));
    assert_eq!(c.dispute, None);
    assert_eq!(c.case_number.as_deref(), Some("02-10759/2025"));
    assert_eq!(c.title_date, Some(ymd(2025, 12, 28)));
    assert!(
        c.snippet.starts_with("с этим просил уменьшить сумму"),
        "{}",
        c.snippet
    );
    assert!(c.snippet.contains("взыскании неустойки и штрафа"));
    assert!(!c.snippet.contains('<'));

    // Двойные пробелы в названии суда схлопнуты; номер без «по делу» — после «№».
    assert_eq!(
        p.cards[6].court_canonical.as_deref(),
        Some("Черемушкинский районный суд (Город Москва)")
    );
    assert_eq!(p.cards[8].case_number.as_deref(), Some("33-46765/2025"));
    for c in &p.cards {
        assert!(!c.url.contains('?'), "ссылка с параметрами: {}", c.url);
        assert!(c.snippet.chars().count() <= 701);
    }
}

#[test]
fn ajax_results_page2() {
    let p = page(parse::interpret_ajax(
        Section::Regular,
        2,
        &fixture("doc_ajax_regular_results_page2.json"),
    ));
    assert_eq!(p.cards.len(), 10);
    assert_eq!(p.page, 2);
    assert_eq!(p.total, Some(TotalFound::exact(3320)));
    assert!(p.has_next);
    assert_eq!(p.cards[0].doc_id.as_str(), "rvZSe8J30Nbw");
    // Карточка без фрагмента текста — пустой фрагмент, а не ошибка.
    assert_eq!(p.cards[0].snippet, "");
    let page1 = page(parse::interpret_ajax(
        Section::Regular,
        1,
        &fixture("doc_ajax_regular_results_page1.json"),
    ));
    assert!(
        p.cards
            .iter()
            .all(|c| !page1.cards.iter().any(|d| d.doc_id == c.doc_id))
    );
}

#[test]
fn ajax_arbitral_case_number() {
    let p = page(parse::interpret_ajax(
        Section::Arbitral,
        1,
        &fixture("doc_ajax_arbitral_case_number.json"),
    ));
    assert_eq!(p.cards.len(), 2);
    assert_eq!(p.total, Some(TotalFound::exact(2)));
    assert!(!p.has_next);
    let first = &p.cards[0];
    assert_eq!(first.doc_id.as_str(), "Xvp5mILFKRHb");
    // В заголовке номера нет: берётся первый арбитражный номер из фрагмента,
    // а не номер апелляционного производства «17АП-11424/2025-ГК».
    assert_eq!(first.case_number.as_deref(), Some("А60-5533/2025"));
    assert_eq!(
        first.dispute.as_deref(),
        Some("О неисполнении или ненадлежащем исполнении обязательств по договорам поставки")
    );
    assert_eq!(
        first.court.as_deref(),
        Some("Семнадцатый арбитражный апелляционный суд (17 ААС) - Гражданское")
    );
    assert!(!first.snippet.contains("Суть спора"));
    let second = &p.cards[1];
    assert_eq!(second.case_number.as_deref(), Some("А60-8698/2025"));
    assert_eq!(
        second.dispute.as_deref(),
        Some("О признании договоров недействительными")
    );
    assert_eq!(second.title_date, Some(ymd(2025, 8, 27)));
    // Тот же ответ в другом разделе — нарушение инварианта.
    assert!(matches!(
        parse::interpret_ajax(
            Section::Regular,
            1,
            &fixture("doc_ajax_arbitral_case_number.json")
        ),
        AjaxOutcome::Mismatch(_)
    ));
}

#[test]
fn ajax_date_filter_ignored_is_relaxed_fallback() {
    let p = page(parse::interpret_ajax(
        Section::Regular,
        1,
        &fixture("doc_ajax_regular_date_filter_ignored.json"),
    ));
    assert!(p.relaxed_fallback);
    assert_eq!(p.class(), ResponseClass::Empty);
    assert_eq!(p.cards.len(), 10);
    assert_eq!(p.total, Some(TotalFound::exact(83_978)));
    // Даты в заголовках — май–июнь 2026, вне запрошенного сентября.
    assert!(p.cards.iter().all(|c| c.title_date < Some(ymd(2026, 9, 1))));
}

#[test]
fn ajax_html_and_text_bodies_are_not_json() {
    for body in [
        fixture("regular_landing.html"),
        fixture("regular_search_shell.html"),
        fixture("robots.txt"),
    ] {
        assert_eq!(
            parse::interpret_ajax(Section::Regular, 1, &body),
            AjaxOutcome::NotJson
        );
    }
}

#[test]
fn ajax_landing_feed_in_content() {
    let landing = fixture("regular_landing.html");
    let body = serde_json::json!({
        "status": "finished",
        "search_status": "finished",
        "total_found": "",
        "content": landing,
    })
    .to_string();
    assert_eq!(
        parse::interpret_ajax(Section::Regular, 1, &body),
        AjaxOutcome::Landing
    );
}

#[test]
fn ajax_card_without_link_is_mismatch() {
    let content = "<ul class=\"results\"><li><span class=\"numb\">1.</span><h4><b>Решение</b></h4>\
                   <div class=\"b-justice\">Суд - Гражданское</div></li></ul>";
    let body = serde_json::json!({
        "status": "finished",
        "search_status": "finished",
        "total_found": "Найдено 1 документ",
        "content": content,
    })
    .to_string();
    let AjaxOutcome::Mismatch(detail) = parse::interpret_ajax(Section::Regular, 1, &body) else {
        panic!("ожидалось несовпадение вёрстки")
    };
    assert!(detail.contains("без ссылки"), "{detail}");
}

#[test]
fn total_found_variants() {
    assert_eq!(
        parse::parse_total_found("Найдено более 100 000 документов"),
        Some(TotalFound {
            count: 100_000,
            lower_bound: true
        })
    );
    assert_eq!(
        parse::parse_total_found("\n\n\nНайдено 3\u{202f}320 документов"),
        Some(TotalFound::exact(3320))
    );
    assert_eq!(
        parse::parse_total_found("Найден 1 документ"),
        Some(TotalFound::exact(1))
    );
    assert_eq!(
        parse::parse_total_found("Документы не найдены"),
        Some(TotalFound::ZERO)
    );
}

#[test]
fn parse_error_maps_to_mismatch() {
    let e = parse::parse_results_html(
        Section::Regular,
        "<ul class=\"results\"><li>без ссылки</li></ul>",
    )
    .unwrap_err();
    assert!(matches!(
        UpstreamError::from(e),
        UpstreamError::Mismatch { parser_version, .. } if parser_version == PARSER_VERSION
    ));
}

// ---------- синхронный путь ----------

#[test]
fn sync_path_accepts_only_pages_with_total() {
    assert_eq!(
        parse::interpret_sync(Section::Regular, 1, &fixture("regular_landing.html")),
        AjaxOutcome::Landing
    );
    // Оболочка страницы поиска, страницы акта, судьи и суда — без числа найденного.
    for name in [
        "regular_search_shell.html",
        "regular_doc_T13cdsfA411P.html",
        "regular_judge_JrU1fRRNMwrt.html",
        "regular_court_I2RANpIcphUR.html",
    ] {
        assert!(
            matches!(
                parse::interpret_sync(Section::Regular, 1, &fixture(name)),
                AjaxOutcome::Mismatch(_)
            ),
            "{name}"
        );
    }
    // Лента с добавленным числом найденного и карточками — выдача синхронного пути.
    let content =
        serde_json::from_str::<serde_json::Value>(&fixture("doc_ajax_regular_results_page1.json"))
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .to_string();
    let html = format!(
        "<html><body><div class=\"prompting\" id=\"docListTFContainer\">Найдено 3 320 документов</div>\
         <div id=\"docListContainer\">{content}</div></body></html>"
    );
    let p = page(parse::interpret_sync(Section::Regular, 1, &html));
    assert_eq!(p.path, SearchPath::Sync);
    assert_eq!(p.cards.len(), 10);
    assert_eq!(p.total, Some(TotalFound::exact(3320)));
}

// ---------- страница акта ----------

#[test]
fn decision_page() {
    let d = decision();
    assert_eq!(d.doc_id.as_str(), "T13cdsfA411P");
    assert_eq!(d.url, "https://sudact.ru/regular/doc/T13cdsfA411P/");
    assert_eq!(
        d.sudact_title,
        "Решение № 2-10624/2025 2-2748/2026 2-2748/2026(2-10624/2025;)~М-7841/2025 М-7841/2025 от 22 сентября 2026 г. по делу № 2-10624/2025"
    );
    assert_eq!(
        d.court.as_deref(),
        Some("Московский районный суд (Город Санкт-Петербург) - Гражданское")
    );
    assert_eq!(
        d.court_canonical.as_deref(),
        Some("Московский районный суд (Город Санкт-Петербург)")
    );
    assert_eq!(d.category.as_deref(), Some("Гражданское"));
    assert_eq!(d.parser_version, PARSER_VERSION);
    assert!(
        d.related.is_empty(),
        "в эталоне блока «документы по делу» нет"
    );

    let t = &d.text;
    assert!(t.starts_with("Дело № (2-10624/2025) 16 апреля 2026 года\n\n78RS0№-08\n\nРЕШЕНИЕ\n"));
    assert!(t.ends_with("Мотивированное решение в окончательной форме изготовлено 23.09.2026"));
    assert!(t.contains("Московский районный суд <адрес> в составе"));
    assert!(t.contains("в порядке ст.50 ГПК РФ."));
    for junk in [
        "AdFox",
        "adfox",
        "window.yaContextCb",
        "Ya.adfoxCode",
        "(подробнее)",
        "Суд:",
        "Истцы:",
        "Судьи дела",
        "КонсультантПлюс",
        "Печать документа",
        "Все права защищены",
    ] {
        assert!(!t.contains(junk), "в тексте акта мусор: {junk}");
    }
    assert!(!t.contains("\n\n\n"), "больше одной пустой строки подряд");
    assert!(t.lines().all(|l| l == l.trim()));
}

#[test]
fn decision_links() {
    let d = decision();
    let court = d.links.court.expect("ссылка на суд");
    assert_eq!(
        court.name,
        "Московский районный суд (Город Санкт-Петербург)"
    );
    assert_eq!(court.target.kind, EntityKind::Court);
    assert_eq!(court.target.id.as_str(), "I2RANpIcphUR");
    assert_eq!(court.url, "https://sudact.ru/regular/court/I2RANpIcphUR/");

    assert_eq!(d.links.judges.len(), 1);
    let judge = &d.links.judges[0];
    assert_eq!(judge.name, "Козлоков Виталий Владимирович");
    assert_eq!(judge.url, "https://sudact.ru/regular/judge/JrU1fRRNMwrt/");

    assert_eq!(d.links.participants.len(), 1);
    let (role, plaintiff) = &d.links.participants[0];
    assert_eq!(role, "Истцы");
    assert_eq!(plaintiff.name, "ПАО \"Группа Ренессанс Страхование\"");
    assert_eq!(plaintiff.target.kind, EntityKind::Participant);
    assert_eq!(plaintiff.target.id.as_str(), "YTYT891D5BHC");
}

#[test]
fn decision_header_not_from_title() {
    let d = decision();
    let h = &d.header;
    let resolutive = h.date_resolutive.as_ref().unwrap();
    assert_eq!(resolutive.value, ymd(2026, 4, 16));
    assert_eq!(
        resolutive.quote,
        "Дело № (2-10624/2025) 16 апреля 2026 года"
    );
    let full = h.date_full.as_ref().unwrap();
    assert_eq!(full.value, ymd(2026, 9, 23));
    assert_eq!(
        full.quote,
        "Мотивированное решение в окончательной форме изготовлено 23.09.2026"
    );
    // Дата из заголовка сайта (22 сентября) в реквизиты не попадает.
    assert_ne!(resolutive.value, ymd(2026, 9, 22));
    assert_ne!(full.value, ymd(2026, 9, 22));

    let kind = h.act_kind.as_ref().unwrap();
    assert_eq!(kind.value, "РЕШЕНИЕ");
    let number = h.case_number.as_ref().unwrap();
    assert_eq!(number.value, "2-10624/2025");
    assert_eq!(number.quote, "Дело № (2-10624/2025)");
    let court = h.court.as_ref().unwrap();
    assert_eq!(court.value, "Московский районный суд <адрес>");

    for quote in [
        &resolutive.quote,
        &full.quote,
        &kind.quote,
        &number.quote,
        &court.quote,
    ] {
        assert!(
            d.text.contains(quote.as_str()),
            "цитата не из текста: {quote}"
        );
        assert!(quote.chars().count() <= 200);
    }
}

#[test]
fn decision_parts_and_reading() {
    let d = decision();
    let t = &d.text;
    let p = d.parts;
    let reasoning = p.reasoning_start.unwrap();
    let op = p.operative_start.unwrap();
    assert!(reasoning < op);
    assert_eq!(p.head_end, reasoning);
    assert!(parse::head(t, &p).ends_with("исполнения решения суда,\n\n"));
    assert!(parse::head(t, &p).starts_with("Дело № (2-10624/2025)"));
    let operative = parse::operative(t, &p).unwrap();
    assert!(operative.starts_with(
        "РЕШИЛ:\n\nИск ПАО «Группа Ренессанс Страхование» к ФИО1 удовлетворить частично."
    ));
    // Смещения — в символах: символ с номером reasoning — «У» из «УСТАНОВИЛ».
    assert_eq!(
        t.chars().skip(reasoning).take(10).collect::<String>(),
        "УСТАНОВИЛ:"
    );
    assert_eq!(t.chars().skip(op).take(6).collect::<String>(), "РЕШИЛ:");
    assert_eq!(d.char_count(), t.chars().count());

    let trimmed = parse::trim_operative(t, 300, 400);
    assert!(trimmed.starts_with(&t.chars().take(300).collect::<String>()));
    assert!(trimmed.contains("\n[…]\nРЕШИЛ:"));
    assert_eq!(
        trimmed.chars().count(),
        300 + "\n[…]\n".chars().count() + 400
    );

    let fragments = parse::find_fragments(t, "РЕГРЕСС", 30, 10);
    assert!(fragments.len() >= 2);
    for f in &fragments {
        let at: String = t
            .chars()
            .skip(f.offset)
            .take(f.text.chars().count())
            .collect();
        assert_eq!(at, f.text);
        assert!(
            text::collapse_ws(&f.text)
                .to_lowercase()
                .contains("регресс")
        );
    }
    // Фраза через разрыв абзаца («суд\n\nРЕШИЛ:») находится.
    let fragments = parse::find_fragments(t, "суд решил", 10, 10);
    assert_eq!(fragments.len(), 1);
    assert!(fragments[0].text.contains("суд\n\nРЕШИЛ"));
    let at: String = t
        .chars()
        .skip(fragments[0].offset)
        .take(fragments[0].text.chars().count())
        .collect();
    assert_eq!(at, fragments[0].text);

    // Чтение частями по символам собирает текст без потерь.
    let mut offset = 0;
    let mut rebuilt = String::new();
    loop {
        let (chunk, next) = parse::slice_chars(t, offset, 777);
        rebuilt.push_str(&chunk);
        match next {
            Some(n) => offset = n,
            None => break,
        }
    }
    assert_eq!(&rebuilt, t);
}

#[test]
fn decision_related_block_synthetic() {
    // Блока в эталонах нет; разметка — по описанию оригинала (см. parse::decision).
    let html = fixture("regular_doc_T13cdsfA411P.html").replace(
        "<br/><h3>Суд:</h3>",
        "<br/><h3>Последние документы по делу:</h3>\
         <a href=\"/regular/doc/AFpjg9CCXCVK/\">Определение от 1 марта 2026 г. по делу № 2-10624/2025</a><br>\
         <a href=\"/regular/doc/T13cdsfA411P/\">Решение от 22 сентября 2026 г.</a><br>\
         <a href=\"/regular/doc/?regular-case_doc=2-10624/2025\">Показать все документы по этому делу</a><br>\
         <h3>Суд:</h3>",
    );
    let id = DocId::parse("T13cdsfA411P").unwrap();
    let d = parse::parse_decision(Section::Regular, &id, &html).unwrap();
    assert_eq!(d.related.len(), 1);
    let r = &d.related[0];
    assert_eq!(r.doc_id.as_str(), "AFpjg9CCXCVK");
    assert_eq!(r.section, Section::Regular);
    assert_eq!(r.url, "https://sudact.ru/regular/doc/AFpjg9CCXCVK/");
    assert_eq!(
        r.title,
        "Определение от 1 марта 2026 г. по делу № 2-10624/2025"
    );
    assert_eq!(d.text, decision().text, "блок не должен попасть в текст");
    assert!(d.links.court.is_some() && d.links.judges.len() == 1);
}

#[test]
fn decision_spaced_markers_synthetic() {
    let html = fixture("regular_doc_T13cdsfA411P.html")
        .replace("<b >УСТАНОВИЛ:</b>", "<b >У С Т А Н О В И Л :</b>")
        .replace("<b >РЕШИЛ:</b>", "<b >Р Е Ш И Л :</b>");
    let id = DocId::parse("T13cdsfA411P").unwrap();
    let d = parse::parse_decision(Section::Regular, &id, &html).unwrap();
    let reasoning = d.parts.reasoning_start.unwrap();
    let op = d.parts.operative_start.unwrap();
    assert_eq!(
        d.text.chars().skip(reasoning).take(5).collect::<String>(),
        "У С Т"
    );
    assert_eq!(d.text.chars().skip(op).take(5).collect::<String>(), "Р Е Ш");
    assert_eq!(decision().parts.reasoning_start, Some(reasoning));
}

#[test]
fn foreign_pages_are_errors_not_results() {
    // Страница раздела, судьи или суда вместо акта — ошибка разбора, а не «текст акта».
    let id = DocId::parse("T13cdsfA411P").unwrap();
    for name in [
        "regular_landing.html",
        "regular_search_shell.html",
        "regular_judge_JrU1fRRNMwrt.html",
        "regular_court_I2RANpIcphUR.html",
        "vsrf_landing.html",
    ] {
        assert!(
            parse::parse_decision(Section::Regular, &id, &fixture(name)).is_err(),
            "{name}"
        );
    }
    // Тот же акт под другим идентификатором или разделом — тоже ошибка.
    let html = fixture("regular_doc_T13cdsfA411P.html");
    let other = DocId::parse("AFpjg9CCXCVK").unwrap();
    assert!(parse::parse_decision(Section::Regular, &other, &html).is_err());
    assert!(parse::parse_decision(Section::Arbitral, &id, &html).is_err());

    for name in [
        "regular_landing.html",
        "regular_court_I2RANpIcphUR.html",
        "regular_doc_T13cdsfA411P.html",
    ] {
        assert!(
            parse::parse_judge_page(Section::Regular, 1, &fixture(name)).is_err(),
            "{name}"
        );
    }
    for name in [
        "regular_landing.html",
        "regular_judge_JrU1fRRNMwrt.html",
        "regular_doc_T13cdsfA411P.html",
    ] {
        assert!(
            parse::parse_court_page(Section::Regular, &fixture(name)).is_err(),
            "{name}"
        );
    }
}

// ---------- капча ----------

#[test]
fn captcha_page_synthetic() {
    let captcha = "<!DOCTYPE html><html><head><title>Проверка</title></head><body>\
                   <form method=\"post\" action=\"/defence/check_captcha/\">\
                   <img src=\"/defence/captcha/image/4f2a/\" alt=\"captcha\">\
                   <p>Введите код с картинки, чтобы продолжить.</p>\
                   <input type=\"text\" name=\"captcha_value\"><input type=\"submit\"></form></body></html>";
    assert!(parse::is_captcha_page(captcha));
    assert_eq!(
        parse::interpret_ajax(Section::Regular, 1, captcha),
        AjaxOutcome::NotJson
    );
    assert_eq!(
        parse::interpret_sync(Section::Regular, 1, captcha),
        AjaxOutcome::NotJson
    );
    for name in [
        "regular_doc_T13cdsfA411P.html",
        "regular_landing.html",
        "regular_search_shell.html",
        "regular_judge_JrU1fRRNMwrt.html",
        "regular_court_I2RANpIcphUR.html",
        "vsrf_landing.html",
    ] {
        assert!(!parse::is_captcha_page(&fixture(name)), "{name}");
    }
}

// ---------- страницы судьи и суда ----------

#[test]
fn judge_pages() {
    let p1 = parse::parse_judge_page(
        Section::Regular,
        1,
        &fixture("regular_judge_JrU1fRRNMwrt.html"),
    )
    .unwrap();
    // 30 пунктов, два из них «Документ снят с публикации».
    assert_eq!(p1.cards.len(), 28);
    assert!(p1.has_next);
    assert_eq!(p1.total, None);
    assert_eq!(p1.path, SearchPath::JudgePage);
    assert_eq!((p1.page, p1.relaxed_fallback), (1, false));
    let first = &p1.cards[0];
    assert_eq!(first.doc_id.as_str(), "T13cdsfA411P");
    assert_eq!(first.case_number.as_deref(), Some("2-10624/2025"));
    assert_eq!(first.title_date, Some(ymd(2026, 9, 22)));
    assert_eq!(first.category.as_deref(), Some("Гражданское"));
    assert_eq!(first.snippet, "");

    let p2 = parse::parse_judge_page(
        Section::Regular,
        2,
        &fixture("regular_judge_JrU1fRRNMwrt_page2.html"),
    )
    .unwrap();
    // 30 пунктов, четыре сняты с публикации.
    assert_eq!(p2.cards.len(), 26);
    assert!(p2.has_next);
    assert_eq!(p2.page, 2);
    assert_eq!(p2.cards[0].doc_id.as_str(), "9AzjvIakrVg1");
    assert!(
        p2.cards
            .iter()
            .all(|c| !p1.cards.iter().any(|d| d.doc_id == c.doc_id))
    );
}

#[test]
fn court_page() {
    let c = parse::parse_court_page(
        Section::Regular,
        &fixture("regular_court_I2RANpIcphUR.html"),
    )
    .unwrap();
    assert_eq!(c.name, "Московский районный суд (Город Санкт-Петербург)");
    assert_eq!(c.judges.len(), 23);
    assert_eq!(c.judges[0].name, "Алексеев Александр Юрьевич");
    assert_eq!(
        c.judges[0].url,
        "https://sudact.ru/regular/judge/VG5REykcpRQw/"
    );
    assert!(c.judges.iter().all(|j| j.target.kind == EntityKind::Judge));
    assert_eq!(c.recent.len(), 10);
    assert_eq!(c.recent[0].doc_id.as_str(), "T13cdsfA411P");
    assert!(!parse::is_landing_feed(&fixture(
        "regular_court_I2RANpIcphUR.html"
    )));
}

// ---------- страницы разделов ----------

#[test]
fn landing_forms_match_embedded_dicts() {
    for (name, section, areas, instances) in [
        ("regular_landing.html", Section::Regular, 85, 5),
        ("magistrate_landing.html", Section::Magistrate, 73, 0),
        ("arbitral_landing.html", Section::Arbitral, 10, 0),
        ("vsrf_landing.html", Section::Vsrf, 0, 0),
    ] {
        let html = fixture(name);
        let d = parse::parse_form_dicts(section, &html).unwrap();
        assert_eq!(
            (d.area.len(), d.instance.len()),
            (areas, instances),
            "{name}"
        );
        assert_eq!(d, Dicts::embedded().section(section), "{name}");
        assert!(d.area.iter().all(|e| !e.code.is_empty() && e.name != "Все"));
        assert!(parse::is_landing_feed(&html), "{name}");
    }
}

#[test]
fn not_landing_feeds() {
    for name in [
        "regular_doc_T13cdsfA411P.html",
        "regular_judge_JrU1fRRNMwrt.html",
        "regular_judge_JrU1fRRNMwrt_page2.html",
        "regular_search_shell.html",
    ] {
        assert!(!parse::is_landing_feed(&fixture(name)), "{name}");
    }
    let r = parse::parse_results_html(Section::Regular, &fixture("regular_landing.html")).unwrap();
    assert!(r.feed_only && r.cards.is_empty());
}

// ---------- автодополнение ----------

#[test]
fn autocomplete_article() {
    let v = parse::parse_autocomplete(&fixture("autocomplete_regular_lawchunkinfo_333_gk.json"))
        .unwrap();
    assert_eq!(
        v,
        vec!["Статья 333. Уменьшение неустойки(ГК РФ)".to_string()]
    );
}

// ---------- смещения в символах ----------

#[test]
fn utf8_char_offsets() {
    // Кириллица — два байта, «№» — три, эмодзи — четыре: смещения в байтах разошлись бы.
    let t = "№ 1 ёжик 😀\nУСТАНОВИЛ:\nтекст\nР Е Ш И Л :\nитог";
    let p = parse::mark_parts(t);
    let chars: Vec<char> = t.chars().collect();
    let at = |i: usize, n: usize| chars[i..i + n].iter().collect::<String>();
    assert_eq!(at(p.reasoning_start.unwrap(), 10), "УСТАНОВИЛ:");
    assert_eq!(at(p.operative_start.unwrap(), 9), "Р Е Ш И Л");
    assert_eq!(p.head_end, 11);
    assert_eq!(parse::head(t, &p), "№ 1 ёжик 😀\n");

    let (s, next) = parse::slice_chars(t, 9, 3);
    assert_eq!(s, "😀\nУ");
    assert_eq!(next, Some(12));

    let f = parse::find_fragments(t, "ЕЖИК", 1, 5);
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].offset, 3);
    assert_eq!(f[0].text, " ёжик ");

    assert_eq!(text::truncate_chars(t, 10), "№ 1 ёжик 😀");
    assert_eq!(text::byte_offset(t, 10), "№ 1 ёжик 😀".len());
    assert_eq!(text::char_offset(t, "№ 1 ёжик 😀".len()), 10);
}

// ---------- законодательство ----------

const STATIA_330: &str = "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/statia-330";
const GLAVA_23: &str = "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23";
const POSTANOVLENIE_479: &str = "postanovlenie-pravitelstva-rf-ot-26032022-n-479";

fn law_page(path: &str, file: &str) -> Decision {
    let id = DocId::parse_law(path).unwrap();
    parse::parse_decision(Section::Law, &id, &law_fixture(file)).expect("страница разбирается")
}

#[test]
fn law_search_neustoika() {
    let p = page(parse::interpret_ajax(
        Section::Law,
        1,
        &law_fixture("doc_ajax_law_neustoika.json"),
    ));
    assert_eq!(p.cards.len(), 10);
    assert_eq!(p.total, Some(TotalFound::exact(2504)));
    assert!(p.has_next && !p.relaxed_fallback);
    assert_eq!(p.class(), ResponseClass::Ok);

    let c = &p.cards[0];
    assert_eq!(c.doc_id.as_str(), STATIA_330);
    assert_eq!(c.section, Section::Law);
    assert_eq!(c.url, format!("https://sudact.ru/law/{STATIA_330}/"));
    assert!(
        c.sudact_title
            .starts_with("\"Гражданский кодекс Российской Федерации (часть первая)\"")
    );
    assert_eq!(
        c.law_part.as_deref(),
        Some(
            "Раздел III. Общая часть обязательственного права › Подраздел 1. Общие положения \
             об обязательствах › Глава 23. Обеспечение исполнения обязательств › § 2. Неустойка \
             › Статья 330. Понятие неустойки"
        )
    );
    assert_eq!(c.snippet, "");

    let c = &p.cards[1];
    assert!(
        c.snippet
            .starts_with("Статья 521. Неустойка за недопоставку или просрочку поставки"),
        "{}",
        c.snippet
    );
    // Заголовок с <br> — одной строкой; место в акте пусто у акта целиком.
    let c = &p.cards[4];
    assert!(
        c.sudact_title
            .contains("N 326 (редакция от 30.12.2025) \"Об установлении")
    );
    assert_eq!(c.law_part, None);
    // Ссылка с якорем ведёт на весь акт, место совпадения — глубже.
    let c = &p.cards[9];
    assert_eq!(
        c.doc_id.as_str(),
        "postanovlenie-pravleniia-pf-rf-ot-24082016-n"
    );
    assert!(
        c.law_part
            .as_deref()
            .unwrap()
            .starts_with("Приложение. Положение")
    );

    for c in &p.cards {
        assert!(
            !c.url.contains('?') && !c.url.contains("law-txt"),
            "{}",
            c.url
        );
        assert!(
            !c.doc_id.as_str().contains("Jqlk9EXMNfm1"),
            "bookmark_law_ — не путь"
        );
        assert_eq!(c.case_number, None);
        assert_eq!((&c.court, &c.category, &c.dispute), (&None, &None, &None));
        assert_eq!(c.title_date, None);
        assert!(!c.snippet.contains('<'));
    }
}

#[test]
fn law_search_codes() {
    let p = page(parse::interpret_ajax(
        Section::Law,
        1,
        &law_fixture("doc_ajax_law_gk_rf.json"),
    ));
    assert_eq!(p.cards.len(), 10);
    assert_eq!(p.total, Some(TotalFound::exact(26911)));
    assert!(p.has_next);
    let ids: Vec<&str> = p.cards.iter().map(|c| c.doc_id.as_str()).collect();
    assert_eq!(
        ids[..5],
        [
            "gk-rf-chast1",
            "gk-rf-chast2",
            "gk-rf-chast3",
            "gk-rf-chast4",
            "koap/razdel-ii/glava-5"
        ]
    );
    assert_eq!(ids[6], "nk-rf-chast1/razdel-vi/glava-16/statia-126.2_2");
    assert_eq!(p.cards[0].url, "https://sudact.ru/law/gk-rf-chast1/");
    // Кодекс целиком: `<p></p>` в subtitle и пустой фрагмент.
    assert_eq!(
        (p.cards[0].law_part.as_deref(), p.cards[0].snippet.as_str()),
        (None, "")
    );
    assert_eq!(
        p.cards[4].law_part.as_deref(),
        Some(
            "Раздел II. Особенная часть › Глава 5. Административные правонарушения, \
             посягающие на права граждан"
        )
    );
    assert!(
        p.cards[9].snippet.starts_with("на землю граждан"),
        "{}",
        p.cards[9].snippet
    );
    for c in &p.cards {
        assert!(!c.url.contains('?'), "{}", c.url);
        assert_eq!(c.case_number, None);
    }
}

#[test]
fn law_search_empty() {
    let p = page(parse::interpret_ajax(
        Section::Law,
        1,
        &law_fixture("doc_ajax_law_empty.json"),
    ));
    assert!(p.cards.is_empty() && !p.has_next && !p.relaxed_fallback);
    assert_eq!(p.total, Some(TotalFound::ZERO));
    assert_eq!(p.class(), ResponseClass::Empty);
}

#[test]
fn law_article_page() {
    let d = law_page(STATIA_330, "law_statia-330.html");
    assert_eq!(d.section, Section::Law);
    assert_eq!(d.doc_id.as_str(), STATIA_330);
    assert_eq!(d.url, format!("https://sudact.ru/law/{STATIA_330}/"));
    assert_eq!(d.sudact_title, "Статья 330 ГК РФ. Понятие неустойки.");
    assert_eq!(
        d.text,
        "1. Неустойкой (штрафом, пеней) признается определенная законом или договором денежная \
         сумма, которую должник обязан уплатить кредитору в случае неисполнения или ненадлежащего \
         исполнения обязательства, в частности в случае просрочки исполнения. По требованию об \
         уплате неустойки кредитор не обязан доказывать причинение ему убытков.\n\
         2. Кредитор не вправе требовать уплаты неустойки, если должник не несет ответственности \
         за неисполнение или ненадлежащее исполнение обязательства."
    );
    // Реквизиты судебного акта у закона не ищутся.
    assert_eq!(d.header, Default::default());
    assert_eq!(d.parts, Default::default());
    assert_eq!((d.court.as_ref(), d.category.as_ref()), (None, None));
    assert!(d.related.is_empty() && d.links == Default::default());
    assert_eq!(d.parser_version, PARSER_VERSION);

    let nav = d.law.expect("навигация");
    let crumbs: Vec<&str> = nav.breadcrumbs.iter().map(|l| l.doc_id.as_str()).collect();
    assert_eq!(
        crumbs,
        [
            "gk-rf-chast1",
            "gk-rf-chast1/razdel-iii",
            "gk-rf-chast1/razdel-iii/podrazdel-1_1",
            GLAVA_23,
            "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3",
        ]
    );
    assert!(
        nav.breadcrumbs[0]
            .title
            .starts_with("Гражданский кодекс Российской Федерации (часть первая)")
    );
    assert_eq!(nav.breadcrumbs[4].title, "§ 2. Неустойка");
    assert_eq!(
        nav.breadcrumbs[0].url,
        "https://sudact.ru/law/gk-rf-chast1/"
    );
    let prev = nav.prev.expect("предыдущая статья");
    assert_eq!(
        prev.doc_id.as_str(),
        "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-1_3/statia-329"
    );
    assert_eq!(
        prev.title,
        "Статья 329. Способы обеспечения исполнения обязательств"
    );
    let next = nav.next.expect("следующая статья");
    assert_eq!(next.title, "Статья 331. Форма соглашения о неустойке");
    assert_eq!(nav.practice_article.as_deref(), Some("330 ГК РФ"));
    assert!(nav.contents.is_empty());
    assert_eq!(nav.contents_total, 0);
}

#[test]
fn law_chapter_page() {
    let d = law_page(GLAVA_23, "law_glava-23.html");
    assert_eq!(
        d.sudact_title,
        "Глава 23. Обеспечение исполнения обязательств"
    );
    assert_eq!(d.text, "Глава 23. ОБЕСПЕЧЕНИЕ ИСПОЛНЕНИЯ ОБЯЗАТЕЛЬСТВ");
    let nav = d.law.unwrap();
    assert_eq!(nav.breadcrumbs.len(), 3);
    assert_eq!(
        (nav.prev, nav.next, nav.practice_article),
        (None, None, None)
    );
    assert_eq!(nav.contents.len(), 90);
    assert_eq!(nav.contents_total, 90);
    let first = &nav.contents[0];
    assert_eq!(first.link.doc_id.as_str(), format!("{GLAVA_23}/ss-1_3"));
    assert_eq!(first.link.title, "§ 1. Общие положения");
    assert_eq!(
        first.link.url,
        format!("https://sudact.ru/law/{GLAVA_23}/ss-1_3/")
    );
    assert_eq!((first.level, first.has_children), (1, true));
    let art = &nav.contents[1];
    assert_eq!(
        art.link.title,
        "Статья 329. Способы обеспечения исполнения обязательств"
    );
    assert_eq!((art.level, art.has_children), (2, false));
    let last = nav.contents.last().unwrap();
    assert_eq!(
        last.link.doc_id.as_str(),
        format!("{GLAVA_23}/ss-8/statia-381.2")
    );
    let count = |level| nav.contents.iter().filter(|e| e.level == level).count();
    assert_eq!((count(1), count(2), count(3)), (8, 33, 49));
    assert_eq!(nav.contents.iter().filter(|e| e.has_children).count(), 10);
    // Пункт оглавления лежит под главой; меню-гармошка в оглавление не попадает.
    assert!(
        nav.contents
            .iter()
            .all(|e| e.link.doc_id.as_str().starts_with(&format!("{GLAVA_23}/")))
    );
}

#[test]
fn law_part_page() {
    let path = "gk-rf-chast1/razdel-iii";
    let d = law_page(path, "law_razdel-iii.html");
    assert_eq!(
        d.sudact_title,
        "Раздел III. Общая часть обязательственного права"
    );
    assert_eq!(d.text, "Раздел III. ОБЩАЯ ЧАСТЬ ОБЯЗАТЕЛЬСТВЕННОГО ПРАВА");
    let nav = d.law.unwrap();
    assert_eq!(nav.breadcrumbs.len(), 1);
    assert_eq!(nav.contents.len(), 226);
    assert_eq!(nav.contents[0].level, 1);
    assert_eq!(nav.contents.iter().map(|e| e.level).max(), Some(5));
}

#[test]
fn law_code_page() {
    let d = law_page("gk-rf-chast1", "law_gk-rf-chast1.html");
    assert!(d.sudact_title.starts_with(
        "Гражданский кодекс Российской Федерации (часть первая) от 30.11.1994 N 51-ФЗ"
    ));
    assert_eq!(
        d.text,
        "ГРАЖДАНСКИЙ КОДЕКС РОССИЙСКОЙ ФЕДЕРАЦИИ\nЧАСТЬ ПЕРВАЯ\nПринят\nГосударственной Думой\n\
         21 октября 1994 года"
    );
    assert_eq!(d.header, Default::default());
    let nav = d.law.unwrap();
    assert!(nav.breadcrumbs.is_empty());
    assert_eq!(nav.practice_article, None);
    assert_eq!(nav.contents.len(), 688);
    assert_eq!(nav.contents_total, 688);
    assert_eq!(nav.contents[0].link.title, "Раздел I. Общие положения");
    assert_eq!(
        (nav.contents[0].level, nav.contents[0].has_children),
        (1, true)
    );
    let count = |level| nav.contents.iter().filter(|e| e.level == level).count();
    assert_eq!(
        (1..=6).map(count).collect::<Vec<_>>(),
        [3, 16, 116, 258, 146, 149]
    );
    assert_eq!(nav.contents.iter().filter(|e| e.has_children).count(), 92);
}

#[test]
fn law_act_without_structure() {
    let d = law_page(POSTANOVLENIE_479, "law_postanovlenie-479.html");
    assert!(
        d.sudact_title
            .starts_with("Постановление Правительства РФ от 26.03.2022 N 479")
    );
    assert!(
        d.text.starts_with(
            "ПРАВИТЕЛЬСТВО РОССИЙСКОЙ ФЕДЕРАЦИИ\nПОСТАНОВЛЕНИЕ\nот 26 марта 2022 г. N 479\nОБ УСТАНОВЛЕНИИ\n"
        ),
        "{}",
        &d.text[..200]
    );
    assert!(
        d.text
            .contains("Правительство Российской Федерации постановляет:")
    );
    assert!(
        d.text
            .ends_with("Председатель Правительства\nРоссийской Федерации\nМ.МИШУСТИН")
    );
    // Реквизиты судебного акта («ПОСТАНОВЛЕНИЕ», дата) не извлекаются.
    assert_eq!(d.header, Default::default());
    assert_eq!(d.parts, Default::default());
    let nav = d.law.unwrap();
    assert!(nav.contents.is_empty() && nav.breadcrumbs.is_empty());
    assert_eq!((nav.prev, nav.next), (None, None));
}

#[test]
fn law_pages_keep_chrome_out_of_text() {
    for (path, file) in [
        (STATIA_330, "law_statia-330.html"),
        (GLAVA_23, "law_glava-23.html"),
        ("gk-rf-chast1/razdel-iii", "law_razdel-iii.html"),
        ("gk-rf-chast1", "law_gk-rf-chast1.html"),
        (POSTANOVLENIE_479, "law_postanovlenie-479.html"),
    ] {
        let html = law_fixture(file);
        assert!(!parse::is_captcha_page(&html), "{file}");
        let d = law_page(path, file);
        for junk in [
            "Судебная практика",
            "Решение №",
            "КонсультантПлюс",
            "Документ действующий",
            "Прямая ссылка",
            "Добавить избранное",
            "AdFox",
            "yaContextCb",
            "Статья 453.",
        ] {
            assert!(!d.text.contains(junk), "{file}: {junk}");
        }
        assert!(!d.text.contains("\n\n"), "{file}: пустые строки от <pre>");
    }
}

#[test]
fn law_page_identity() {
    // Страница главы под путём статьи: сайт переадресовал на предка — чужая страница.
    let id = DocId::parse_law(STATIA_330).unwrap();
    let e =
        parse::parse_decision(Section::Law, &id, &law_fixture("law_glava-23.html")).unwrap_err();
    assert!(e.foreign, "{e}");
    // Страница закона под разделом суда — ошибка разбора, не чужой узел.
    let regular = DocId::parse("T13cdsfA411P").unwrap();
    let e = parse::parse_decision(
        Section::Regular,
        &regular,
        &law_fixture("law_statia-330.html"),
    )
    .unwrap_err();
    assert!(!e.foreign, "{e}");
    // Акт суда под путём закона — тоже.
    let e = parse::parse_decision(Section::Law, &id, &fixture("regular_doc_T13cdsfA411P.html"))
        .unwrap_err();
    assert!(!e.foreign, "{e}");
    let mismatch: UpstreamError = e.into();
    assert!(matches!(mismatch, UpstreamError::Mismatch { .. }));
}

/// «9 ААС» в фильтре суда: сайт отвечает HTTP 200 без статуса, с «Документы не
/// найдены» и сообщением формы «Произошла ошибка: Вы выбрали несуществующий суд».
/// Это отказ по вводу, а не пустая выдача и не сбой вёрстки.
#[test]
fn doc_ajax_court_rejected_is_rejected() {
    let body = law_fixture("doc_ajax_arbitral_court_rejected.json");
    match parse::interpret_ajax(Section::Arbitral, 1, &body) {
        AjaxOutcome::Rejected(msg) => assert_eq!(msg, "Вы выбрали несуществующий суд"),
        other => panic!("ожидался отказ сайта, получено {other:?}"),
    }
}

/// Пустая выдача повторяет слова запроса в `div.prompting3`. Запрос со словами
/// «произошла ошибка» (и с опечаткой «ошибкаа»), ничего не нашедший, — пустая
/// выдача, а не отказ сайта: сообщение формы начинает блок, а не стоит внутри него.
#[test]
fn empty_search_echoing_error_phrase_is_empty() {
    let base = law_fixture("doc_ajax_law_empty.json");
    let needle = r#"<span class=\"alert\">qzxjvkwqpl</span>"#;
    assert!(base.contains(needle), "шаблон эталона изменился");
    for echoed in ["произошла ошибка", "Произошла ошибкаа"] {
        let body = base.replace(
            needle,
            &format!(r#"{echoed} <span class=\"alert\">qzxjvkwqpl</span>"#),
        );
        for section in [Section::Law, Section::Regular, Section::Arbitral] {
            let p = page(parse::interpret_ajax(section, 1, &body));
            assert!(p.cards.is_empty() && !p.has_next, "{section:?} {echoed}");
            assert_eq!(p.total, Some(TotalFound::ZERO), "{section:?} {echoed}");
            assert_eq!(p.class(), ResponseClass::Empty, "{section:?} {echoed}");
        }
    }
}

/// Автодополнение судов — тот же JSON-массив строк, что у статей и судей.
#[test]
fn autocomplete_court_fixtures() {
    assert_eq!(
        parse::parse_autocomplete(&law_fixture("autocomplete_arbitral_court_9aas.json")).unwrap(),
        vec!["9 ААС (Девятый арбитражный апелляционный суд)".to_string()]
    );
    assert_eq!(
        parse::parse_autocomplete(&law_fixture("autocomplete_arbitral_court_17aas_words.json"))
            .unwrap()
            .len(),
        2
    );
}
