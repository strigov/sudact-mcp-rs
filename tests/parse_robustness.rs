//! Разбор эталонных страниц с правками, которых в эталонах нет: изменённая вёрстка
//! списка актов, незакрытые теги в тексте акта, строка «Документы по делу» внутри
//! текста. Правило проекта: сбой разбора — ошибка (`mismatch`), а не пустой или
//! урезанный результат.

use sudact_mcp::domain::{DocId, ResponseClass, Section};
use sudact_mcp::parse;

fn fixture(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/sudact/2026-12-01/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// Правка эталона: заменяемый фрагмент обязан в нём быть.
fn edit(html: &str, from: &str, to: &str) -> String {
    assert!(html.contains(from), "в эталоне нет фрагмента {from:?}");
    html.replacen(from, to, 1)
}

fn id() -> DocId {
    DocId::parse("T13cdsfA411P").unwrap()
}

fn decision(html: &str) -> sudact_mcp::domain::Decision {
    parse::parse_decision(Section::Regular, &id(), html).expect("акт разбирается")
}

// ---------- страница судьи ----------

#[test]
fn judge_page_without_card_list_is_mismatch() {
    let html = fixture("regular_judge_JrU1fRRNMwrt.html");
    // Сайт сменил разметку списка: карточек не видно, листание есть.
    let renamed = edit(&html, "<ul class=\"results\"", "<ul class=\"results-list\"");
    assert!(parse::parse_judge_page(Section::Regular, 1, &renamed).is_err());

    // Списка нет вовсе и нет листания.
    let start = html.find("<ul class=\"results\"").unwrap();
    let end = start + html[start..].find("</ul>").unwrap() + "</ul>".len();
    let pager = html.find("<div class=\"h-pager-wrap\">").unwrap();
    let pager_end = pager + html[pager..].find("</div>").unwrap() + "</div>".len();
    assert!(end <= pager);
    let no_list = format!(
        "{}{}{}",
        &html[..start],
        &html[end..pager],
        &html[pager_end..]
    );
    for page in [1, 2] {
        let e = parse::parse_judge_page(Section::Regular, page, &no_list);
        assert!(e.is_err(), "страница {page}: {e:?}");
    }

    // Пустой список, но с листанием дальше — противоречие.
    let with_pager = |list: &str| format!("{}{list}{}", &html[..start], &html[end..]);
    let empty = with_pager("<ul class=\"results\"></ul>");
    assert!(parse::parse_judge_page(Section::Regular, 1, &empty).is_err());

    // Все акты страницы сняты с публикации, дальше есть ещё — законная страница.
    let withdrawn = with_pager(
        "<ul class=\"results\"><li><span class=\"numb\">1.</span>Документ снят с публикации</li></ul>",
    );
    let p = parse::parse_judge_page(Section::Regular, 1, &withdrawn).unwrap();
    assert!(p.cards.is_empty() && p.has_next);
}

#[test]
fn judge_page_with_explicitly_empty_list_is_empty() {
    let html = fixture("regular_judge_JrU1fRRNMwrt.html");
    let start = html.find("<ul class=\"results\"").unwrap();
    let end = start + html[start..].find("</ul>").unwrap() + "</ul>".len();
    let pager = html.find("<div class=\"h-pager-wrap\">").unwrap();
    let pager_end = pager + html[pager..].find("</div>").unwrap() + "</div>".len();
    let without = |list: &str| {
        format!(
            "{}{list}{}{}",
            &html[..start],
            &html[end..pager],
            &html[pager_end..]
        )
    };
    // Пустой список, список из снятых с публикации актов, сообщение «не найдено».
    for list in [
        "<ul class=\"results\"></ul>",
        "<ul class=\"results\"><li><span class=\"numb\">1.</span>Документ снят с публикации</li></ul>",
        "<div class=\"prompting3\">Документы не найдены</div>",
    ] {
        let p = parse::parse_judge_page(Section::Regular, 1, &without(list))
            .unwrap_or_else(|e| panic!("{list}: {e}"));
        assert!(p.cards.is_empty() && !p.has_next, "{list}");
        assert_eq!(p.class(), ResponseClass::Empty);
    }
}

// ---------- страница суда ----------

#[test]
fn court_page_without_practice_list_is_mismatch() {
    let html = fixture("regular_court_I2RANpIcphUR.html");
    let practice = html.find("<a name=\"doc_list\"").unwrap();
    let list = practice + html[practice..].find("<ul class=\"results\"").unwrap();
    let renamed = format!(
        "{}{}",
        &html[..list],
        html[list..].replacen("<ul class=\"results\"", "<ul class=\"results-list\"", 1)
    );
    assert!(parse::parse_court_page(Section::Regular, &renamed).is_err());

    // Сообщение «не найдено» вместо списка — пустой список, а не ошибка.
    let end = list + html[list..].find("</ul>").unwrap() + "</ul>".len();
    let none = format!(
        "{}<div class=\"prompting3\">Документы не найдены</div>{}",
        &html[..list],
        &html[end..]
    );
    let c = parse::parse_court_page(Section::Regular, &none).unwrap();
    assert!(c.recent.is_empty());
    assert_eq!(c.judges.len(), 23);
}

// ---------- страница акта: незакрытые теги в тексте ----------

#[test]
fn unclosed_tag_in_text_does_not_pull_bottom_blocks() {
    let html = fixture("regular_doc_T13cdsfA411P.html");
    let original = decision(&html);
    let mut variants: Vec<(String, String)> = ["<span>", "<font>", "<i>", "<b>", "<div>"]
        .iter()
        .map(|tag| {
            (
                tag.to_string(),
                edit(
                    &html,
                    "Судья В.В. Козлоков",
                    &format!("{tag}Судья В.В. Козлоков"),
                ),
            )
        })
        .collect();
    variants.push((
        "<center> без </center>".into(),
        edit(
            &html,
            "<center ><b >РЕШИЛ:</b></center>",
            "<center ><b >РЕШИЛ:</b>",
        ),
    ));
    for (what, html) in variants {
        let d = decision(&html);
        assert_eq!(d.text, original.text, "{what}");
        assert_eq!(d.links.judges.len(), 1, "{what}");
        assert_eq!(d.links.participants.len(), 1, "{what}");
        assert!(d.links.court.is_some(), "{what}");
        assert_eq!(d.parts, original.parts, "{what}");
    }
}

#[test]
fn unclosed_tag_before_related_block_keeps_operative_part() {
    let original = decision(&fixture("regular_doc_T13cdsfA411P.html"));
    let html = edit(
        &fixture("regular_doc_T13cdsfA411P.html"),
        "<br/><h3>Суд:</h3>",
        "<br/><h3>Последние документы по делу:</h3>\
         <a href=\"/regular/doc/AFpjg9CCXCVK/\">Определение от 1 марта 2026 г.</a><br>\
         <h3>Суд:</h3>",
    );
    let html = edit(
        &html,
        "Иск ПАО «Группа Ренессанс Страхование» к ФИО1 удовлетворить частично.",
        "<span>Иск ПАО «Группа Ренессанс Страхование» к ФИО1 удовлетворить частично.",
    );
    let d = decision(&html);
    assert_eq!(d.text, original.text);
    assert_eq!(d.related.len(), 1);
    assert_eq!(d.related[0].doc_id.as_str(), "AFpjg9CCXCVK");
    assert_eq!(d.links.judges.len(), 1);
}

// ---------- страница акта: строка «Документы по делу» в тексте ----------

#[test]
fn related_phrase_line_inside_text_does_not_truncate_it() {
    let html = fixture("regular_doc_T13cdsfA411P.html");
    let original = decision(&html);
    let at = "В удовлетворении остальной части требований отказать.";
    for (line, phrase) in [
        ("Документы по делу:<br >", "Документы по делу:"),
        ("Документы дела<br >", "Документы дела"),
        ("Все документы по делу<br >", "Все документы по делу"),
        (
            "Документы по делу № 2-10624/2025<br >",
            "Документы по делу № 2-10624/2025",
        ),
        ("<p>Документы по делу:</p>", "Документы по делу:"),
        ("<b>Документы по делу:</b><br >", "Документы по делу:"),
    ] {
        let d = decision(&edit(&html, at, &format!("{line}{at}")));
        assert!(d.related.is_empty(), "{line}");
        let expected =
            original
                .text
                .replacen(&format!("\n\n{at}"), &format!("\n\n{phrase}\n{at}"), 1);
        assert_eq!(d.text, expected, "{line}");
        assert_eq!(d.links.judges.len(), 1, "{line}");
    }
}

// ---------- время разбора на враждебных страницах ----------

/// Разбор не должен расти квадратично от длины строки или числа маркеров. Пределы
/// щедрые (отладочная сборка, загруженная машина); квадратичный разбор их превышает
/// во много раз.
fn assert_fast(what: &str, limit_secs: u64, f: impl FnOnce()) {
    let started = std::time::Instant::now();
    f();
    let took = started.elapsed();
    assert!(
        took < std::time::Duration::from_secs(limit_secs),
        "{what}: {took:?}"
    );
}

#[test]
fn long_line_of_markers_is_linear() {
    let text = "решил ".repeat(200_000);
    assert_fast("mark_parts", 10, || {
        assert_eq!(parse::mark_parts(&text).operative_start, None);
    });
}

#[test]
fn many_related_phrases_are_linear() {
    let spans = "<span>Документы по делу</span>".repeat(8_000);
    let html = edit(
        &fixture("regular_doc_T13cdsfA411P.html"),
        "<br/><h3>Суд:</h3>",
        &format!("<br/>{spans}<h3>Суд:</h3>"),
    );
    assert_fast(
        "8000 фраз «Документы по делу»",
        10,
        || {
            decision(&html);
        },
    );
    let words = "<span>документ</span>".repeat(20_000);
    let html = edit(
        &fixture("regular_doc_T13cdsfA411P.html"),
        "Судья В.В. Козлоков",
        &format!("{words}Судья В.В. Козлоков"),
    );
    assert_fast("20000 слов «документ»", 10, || {
        decision(&html);
    });
}

#[test]
fn nested_related_blocks_collect_each_link_once() {
    let original = decision(&fixture("regular_doc_T13cdsfA411P.html"));
    let mut nested = String::new();
    for i in 0..50 {
        nested.push_str(&format!(
            "<div><h3>Документы по делу</h3><a href=\"/regular/doc/AAAAAA{i:06}/\">Акт {i}</a>"
        ));
    }
    nested.push_str(&"</div>".repeat(50));
    let html = edit(
        &fixture("regular_doc_T13cdsfA411P.html"),
        "<br/><h3>Суд:</h3>",
        &format!("<br/>{nested}<h3>Суд:</h3>"),
    );
    let d = decision(&html);
    assert_eq!(d.text, original.text);
    let ids: Vec<String> = d
        .related
        .iter()
        .map(|r| r.doc_id.as_str().to_string())
        .collect();
    let expected: Vec<String> = (0..50).map(|i| format!("AAAAAA{i:06}")).collect();
    assert_eq!(ids, expected);
    assert_eq!(d.related[7].title, "Акт 7");
}
