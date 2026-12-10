//! Разбор эталонных страниц с правками, которых в эталонах нет: изменённая вёрстка
//! списка актов, незакрытые теги в тексте акта, строка «Документы по делу» внутри
//! текста, страницы законодательства с изменённой вёрсткой. Правило проекта: сбой
//! разбора — ошибка (`mismatch`), а не пустой или урезанный результат.

use sudact_mcp::domain::{AjaxOutcome, DocId, ResponseClass, Section};
use sudact_mcp::parse;

fn fixture(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/sudact/2026-12-01/{name}",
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

// ---------- законодательство ----------

const STATIA_330: &str = "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/statia-330";
const GLAVA_23: &str = "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23";

fn law(path: &str, html: &str) -> Result<sudact_mcp::domain::Decision, parse::ParseError> {
    parse::parse_decision(Section::Law, &DocId::parse_law(path).unwrap(), html)
}

#[test]
fn law_chunks_are_joined_in_order() {
    // У большого акта сотни соседних `lawchunk_X`: текст — все части по порядку.
    let html = law_fixture("law_postanovlenie-479.html");
    let path = "postanovlenie-pravitelstva-rf-ot-26032022-n-479";
    let whole = law(path, &html).unwrap();
    let split = edit(
        &html,
        "<p class=\"pBoth\"><a name=\"100014\"></a>",
        "</div></div><div id=\"lawchunk_B\"><div id=\"lawchunkbody_B\">\
         <p class=\"pBoth\"><a name=\"100014\"></a>",
    );
    let split = edit(
        &split,
        "<p class=\"pCenter\"><a name=\"100002\"></a>",
        "</div></div><div class=\"bookmarkBlock\">Добавить избранное</div>\
         <div id=\"lawchunk_A\"><div id=\"lawchunkbody_A\"><p class=\"pCenter\"><a name=\"100002\"></a>",
    );
    let d = law(path, &split).unwrap();
    assert_eq!(d.text, whole.text);
    assert!(
        d.text
            .starts_with("ПРАВИТЕЛЬСТВО РОССИЙСКОЙ ФЕДЕРАЦИИ\nПОСТАНОВЛЕНИЕ\n")
    );
    assert!(
        d.text
            .contains("\n5. Настоящее постановление вступает в силу")
    );
}

#[test]
fn law_canonical_decides_identity() {
    let html = law_fixture("law_statia-330.html");
    let canonical = format!("//sudact.ru/law/{STATIA_330}/");
    let og = format!("https://sudact.ru/law/{STATIA_330}/");
    // Сайт отдал страницу другого узла: чужая страница, а не сбой вёрстки.
    let other = edit(&html, &canonical, &format!("//sudact.ru/law/{GLAVA_23}/"));
    let other = edit(&other, &og, &format!("https://sudact.ru/law/{GLAVA_23}/"));
    let e = law(STATIA_330, &other).unwrap_err();
    assert!(e.foreign, "{e}");
    // Канонического адреса нет — сбой разбора (страницу нельзя положить в кэш).
    let none = edit(&html, "<link rel=\"canonical\"", "<link rel=\"alternate\"");
    let none = edit(&none, "property=\"og:url\"", "property=\"og:site\"");
    let e = law(STATIA_330, &none).unwrap_err();
    assert!(!e.foreign && e.detail.contains("канонический адрес"), "{e}");
    // Корень раздела вместо пути — тоже сбой разбора.
    let root = edit(&html, &canonical, "//sudact.ru/law/");
    let root = edit(&root, &og, "https://sudact.ru/law/");
    assert!(!law(STATIA_330, &root).unwrap_err().foreign);
}

#[test]
fn law_page_without_text_and_contents_is_mismatch() {
    let html = law_fixture("law_glava-23.html");
    let no_text = edit(&html, "id=\"law_text_body\"", "id=\"law_text\"");
    // Оглавление осталось: пустой текст допустим, заголовком он не подменяется.
    let d = law(GLAVA_23, &no_text).unwrap();
    assert_eq!(d.text, "");
    assert_eq!(d.law.unwrap().contents.len(), 90);
    // Сайт переименовал и оглавление: ни текста, ни пунктов — ошибка, не пустой ответ.
    let neither = no_text.replace("m_level_", "toc_level_");
    let e = law(GLAVA_23, &neither).unwrap_err();
    assert!(e.detail.contains("ни текста"), "{e}");
}

#[test]
fn law_text_with_captcha_words_is_not_captcha() {
    // Приказы с инструкциями к формам: «введите код» в тексте закона — не капча,
    // в том числе на странице главы без hr.hr-h1 и без списков.
    for (file, at) in [
        (
            "law_glava-23.html",
            "Глава 23. ОБЕСПЕЧЕНИЕ ИСПОЛНЕНИЯ ОБЯЗАТЕЛЬСТВ",
        ),
        (
            "law_razdel-iii.html",
            "Раздел III. ОБЩАЯ ЧАСТЬ ОБЯЗАТЕЛЬСТВЕННОГО ПРАВА",
        ),
    ] {
        let html = law_fixture(file);
        assert!(!html.contains("hr-h1"), "{file}");
        let html = edit(
            &html,
            at,
            &format!("{at}</p><p>Введите код формы. Проверочный код."),
        );
        assert!(!parse::is_captcha_page(&html), "{file}");
    }
}

#[test]
fn law_search_card_without_act_link_is_mismatch() {
    let body = law_fixture("doc_ajax_law_neustoika.json");
    // Ссылка карточки — прежний адрес `/law/doc/ID/`: не путь акта.
    let old_link = body.replacen(
        "/law/gk-rf-chast2/razdel-iv/glava-30/ss-3/statia-521?",
        "/law/doc/F9WK9Y5c02rV/?",
        2,
    );
    let AjaxOutcome::Mismatch(detail) = parse::interpret_ajax(Section::Law, 1, &old_link) else {
        panic!("ожидался mismatch");
    };
    assert!(detail.contains("/law/путь/"), "{detail}");
    // Заголовков `h4` нет вовсе — карточки без ссылки.
    let renamed = body.replace("<h4>", "<h5>").replace("</h4>", "</h5>");
    assert!(matches!(
        parse::interpret_ajax(Section::Law, 1, &renamed),
        AjaxOutcome::Mismatch(_)
    ));
}

#[test]
fn law_code_with_hundreds_of_contents_is_fast() {
    let html = law_fixture("law_gk-rf-chast1.html");
    let mut toc = String::new();
    for i in 0..20_000 {
        toc.push_str(&format!(
            "<div class=\"m_level_3 \"><a href=\"/law/gk-rf-chast1/x/statia-{i}/\">Статья {i}</a></div>"
        ));
    }
    let big = edit(
        &html,
        "<br/><div class=\"footer_adv",
        &format!("{toc}<br/><div class=\"footer_adv"),
    );
    assert_fast("20000 пунктов оглавления", 10, || {
        let d = law("gk-rf-chast1", &big).unwrap();
        assert_eq!(d.law.unwrap().contents.len(), 688 + 20_000);
    });
}
