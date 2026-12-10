//! Карточки выдачи: ответ `doc_ajax`, страницы судьи и суда, запасной синхронный путь.
//!
//! Разметка (research.md, 7.1б): `ul.results` → `li` → `h4 a` (ссылка на акт
//! с параметрами запроса), `div.b-justice` (суд и категория; у арбитража —
//! вложенный `div.addution` «Суть спора: …»), затем фрагмент текста с подсветкой
//! `span.snippet_equal`; листание — `span.page-next` и `ul.pager`.
//!
//! Списки `ul.results.d` и пункты `li.wos` — навигация страниц раздела и суда,
//! а не карточки. Пункт «Документ снят с публикации» (без ссылки) пропускается.
//!
//! Карточка законодательства: заголовок — `h4 > b > a` со ссылкой
//! `/law/<путь>?law-txt=…`, место совпадения в акте — `div.subtitle` (строки
//! через `<br>`), фрагмент — `div.sub`; `div.b-justice` нет.

use std::sync::LazyLock;

use regex::Regex;
use scraper::{ElementRef, Html, Selector};

use super::ParseError;
use super::links::{card_link, page_param, split_court};
use super::text::{
    collapse_ws, ellipsize, fold, has_class, inline_text, inline_text_of, inline_text_skipping,
    nodes_to_text,
};
use crate::domain::case_number::{find_case_numbers, normalize_case_number};
use crate::domain::dates::first_date;
use crate::domain::{Card, Section};

/// Предел длины фрагмента текста в карточке (символов, без «…»).
pub const SNIPPET_MAX_CHARS: usize = 700;

/// Селектор из строки-константы модуля (не из данных страницы): ошибка в нём —
/// ошибка программы, её ловят тесты, как и у статических регулярных выражений `domain`.
pub(crate) fn sel(css: &str) -> Selector {
    Selector::parse(css).unwrap_or_else(|e| panic!("селектор {css:?}: {e}"))
}

static CARD_ITEMS: LazyLock<Selector> = LazyLock::new(|| sel("ul.results:not(.d) > li:not(.wos)"));
static CARD_LINK: LazyLock<Selector> = LazyLock::new(|| sel("h4 a[href]"));
static LAW_CARD_LINK: LazyLock<Selector> = LazyLock::new(|| sel("h4 > b > a[href]"));
static LAW_SUBTITLE: LazyLock<Selector> = LazyLock::new(|| sel("div.subtitle"));
static LAW_SNIPPET: LazyLock<Selector> = LazyLock::new(|| sel("div.sub"));
static JUSTICE: LazyLock<Selector> = LazyLock::new(|| sel("div.b-justice"));
static ADDUTION: LazyLock<Selector> = LazyLock::new(|| sel("div.addution"));
static H4: LazyLock<Selector> = LazyLock::new(|| sel("h4"));
static PROMPTING: LazyLock<Selector> = LazyLock::new(|| sel("[class*=\"prompting\"]"));
static ERRORLIST_ITEMS: LazyLock<Selector> = LazyLock::new(|| sel("ul.errorlist li"));
static PAGE_NEXT_LINK: LazyLock<Selector> = LazyLock::new(|| sel(".page-next a[href]"));
static PAGER_ACTIVE: LazyLock<Selector> = LazyLock::new(|| sel("ul.pager li.active"));
static PAGER_LINKS: LazyLock<Selector> = LazyLock::new(|| sel("ul.pager a[href]"));
static FEED: LazyLock<Selector> = LazyLock::new(|| sel("ul.results2"));
static CARD_LISTS: LazyLock<Selector> = LazyLock::new(|| sel("ul.results:not(.d)"));

static PO_DELU: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"по\s+делу\s*№\s*([^\s,;]+)").expect("regex"));
static NUMBER_SIGN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"№\s*([^\s,;]+)").expect("regex"));

/// Разобранный список карточек со служебными признаками страницы.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultsList {
    pub cards: Vec<Card>,
    /// Есть ли следующая страница по листанию сайта.
    pub has_next: bool,
    /// Сообщение сайта «документов не найдено» (`div.prompting3`).
    pub not_found_notice: bool,
    /// Сообщение «Возможно Вы искали документы, представленные ниже»: карточки
    /// относятся к ослабленному запросу, а не к заданному.
    pub relaxed_notice: bool,
    /// Вместо выдачи — лента свежих актов раздела (`ul.results2`) без карточек выдачи.
    pub feed_only: bool,
    /// Сообщение формы поиска «Произошла ошибка: …» (`div.prompting3` со списком
    /// `ul.errorlist`): сайт отклонил параметры и не искал. Текст пунктов списка.
    pub form_error: Option<String>,
}

/// Разбирает HTML с карточками выдачи (поле `content` ответа `doc_ajax` или страницу
/// целиком). Инвариант: у каждой карточки есть ссылка `/раздел/doc/ID/` того же
/// раздела (у законодательства — `/law/<путь>/`), иначе [`ParseError`].
pub fn parse_results_html(section: Section, html: &str) -> Result<ResultsList, ParseError> {
    let doc = Html::parse_document(html);
    results_from_doc(section, &doc)
}

pub(crate) fn results_from_doc(section: Section, doc: &Html) -> Result<ResultsList, ParseError> {
    let root = doc.root_element();
    let cards = cards_in(section, root)?;
    let notice = fold(
        &root
            .select(&PROMPTING)
            .map(inline_text)
            .collect::<Vec<_>>()
            .join(" "),
    );
    Ok(ResultsList {
        has_next: has_next_page(root),
        not_found_notice: notice.contains("не найден"),
        relaxed_notice: notice.contains("возможно вы искали"),
        feed_only: landing_feed(root),
        form_error: form_error(root),
        cards,
    })
}

/// Сообщение формы поиска «Произошла ошибка: <ul class="errorlist"><li>…</li></ul>»
/// (doc_ajax_arbitral_court_rejected.json): пункты списка через «; ».
///
/// Блок должен начинаться с этой фразы: пустая выдача повторяет слова запроса в том
/// же `div.prompting3` (doc_ajax_law_empty.json), и запрос «произошла ошибка …» —
/// не отказ сайта.
pub(crate) fn form_error(scope: ElementRef<'_>) -> Option<String> {
    scope.select(&PROMPTING).find_map(|p| {
        if !fold(&inline_text(p)).starts_with("произошла ошибка") {
            return None;
        }
        let items: Vec<String> = p
            .select(&ERRORLIST_ITEMS)
            .map(inline_text)
            .filter(|t| !t.is_empty())
            .collect();
        Some(if items.is_empty() {
            "сайт сообщил об ошибке без пояснения".to_string()
        } else {
            items.join("; ")
        })
    })
}

/// Карточки выдачи внутри элемента.
pub(crate) fn cards_in(section: Section, scope: ElementRef<'_>) -> Result<Vec<Card>, ParseError> {
    let mut cards = Vec::new();
    for (i, li) in scope.select(&CARD_ITEMS).enumerate() {
        if let Some(card) = parse_card(section, li, i + 1)? {
            cards.push(card);
        }
    }
    Ok(cards)
}

/// Есть ли на странице список карточек, пусть и без карточек: `ul.results`, который
/// не служит навигацией (пуст или не все его пункты — `li.wos`). Пункты «Документ снят
/// с публикации» — тоже признак списка.
pub(crate) fn card_list_present(scope: ElementRef<'_>) -> bool {
    scope.select(&CARD_LISTS).any(|ul| {
        let mut items = ul
            .children()
            .filter_map(ElementRef::wrap)
            .filter(|e| e.value().name() == "li")
            .peekable();
        items.peek().is_none() || items.any(|li| !has_class(li, "wos"))
    })
}

/// Прямое сообщение сайта «не найдено» (`div.prompting3` и подобные).
pub(crate) fn not_found_notice(scope: ElementRef<'_>) -> bool {
    scope
        .select(&PROMPTING)
        .any(|e| fold(&inline_text(e)).contains("не найден"))
}

/// Есть ли пункты списка карточек (в том числе «Документ снят с публикации»).
pub(crate) fn card_items_present(scope: ElementRef<'_>) -> bool {
    scope.select(&CARD_ITEMS).next().is_some()
}

/// Лента свежих актов раздела (`ul.results2`) без карточек выдачи (`ul.results`).
pub(crate) fn landing_feed(scope: ElementRef<'_>) -> bool {
    scope.select(&FEED).next().is_some() && scope.select(&CARD_ITEMS).next().is_none()
}

/// Есть ли ссылка на следующую страницу: `span.page-next a` либо в `ul.pager`
/// ссылка на страницу, следующую за активной.
pub(crate) fn has_next_page(scope: ElementRef<'_>) -> bool {
    if scope.select(&PAGE_NEXT_LINK).next().is_some() {
        return true;
    }
    let Some(active) = scope
        .select(&PAGER_ACTIVE)
        .next()
        .and_then(|li| inline_text(li).parse::<u32>().ok())
    else {
        return false;
    };
    let next = active.saturating_add(1);
    scope.select(&PAGER_LINKS).any(|a| {
        inline_text(a) == next.to_string()
            || a.value().attr("href").and_then(page_param) == Some(next)
    })
}

/// Суд, категория и суть спора из `div.b-justice`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Justice {
    pub court: Option<String>,
    pub court_canonical: Option<String>,
    pub category: Option<String>,
    pub dispute: Option<String>,
}

pub(crate) fn parse_justice(el: ElementRef<'_>) -> Justice {
    let court = inline_text_skipping(el, |e| has_class(e, "addution"));
    let dispute = el.select(&ADDUTION).next().map(inline_text).and_then(|t| {
        let t = t.trim();
        let t = t
            .strip_prefix("Суть спора:")
            .or_else(|| t.strip_prefix("Суть спора"))
            .unwrap_or(t)
            .trim();
        (!t.is_empty()).then(|| t.to_string())
    });
    if court.is_empty() {
        return Justice {
            dispute,
            ..Justice::default()
        };
    }
    let (canonical, category) = split_court(&court);
    Justice {
        court: Some(court),
        court_canonical: Some(canonical),
        category,
        dispute,
    }
}

/// Карточка из `li`. `Ok(None)` — пункт «Документ снят с публикации».
fn parse_card(section: Section, li: ElementRef<'_>, n: usize) -> Result<Option<Card>, ParseError> {
    let law = section == Section::Law;
    // У законодательства ссылка есть и в `div.subtitle`: заголовок — из `h4 > b > a`.
    let link = law
        .then(|| li.select(&LAW_CARD_LINK).next())
        .flatten()
        .or_else(|| li.select(&CARD_LINK).next());
    let Some(link) = link else {
        if fold(&inline_text(li)).contains("снят с публикации") {
            return Ok(None);
        }
        return Err(ParseError::new(format!(
            "карточка выдачи № {n} без ссылки на акт (h4 a)"
        )));
    };
    let href = link.value().attr("href").unwrap_or_default();
    let doc = card_link(section, href).ok_or_else(|| {
        let target = if law {
            "/law/путь/"
        } else {
            "/раздел/doc/ID/"
        };
        ParseError::new(format!(
            "ссылка карточки выдачи № {n} не ведёт на страницу акта {target}"
        ))
    })?;
    if doc.section != section {
        return Err(ParseError::new(format!(
            "ссылка карточки выдачи № {n} ведёт в раздел {} вместо {section}",
            doc.section
        )));
    }
    let title = inline_text(link);
    if law {
        // Адрес — без `?law-txt=…`: текст запроса в ответ не попадает.
        return Ok(Some(Card {
            url: doc.url(),
            doc_id: doc.doc_id,
            section,
            sudact_title: title,
            court: None,
            court_canonical: None,
            category: None,
            dispute: None,
            case_number: None,
            snippet: li
                .select(&LAW_SNIPPET)
                .next()
                .map(|el| clean_snippet(&inline_text(el)))
                .unwrap_or_default(),
            law_part: li.select(&LAW_SUBTITLE).next().and_then(law_part),
            title_date: None,
        }));
    }
    let justice_el = li.select(&JUSTICE).next();
    let justice = justice_el.map(parse_justice).unwrap_or_default();
    let anchor = justice_el.or_else(|| li.select(&H4).next());
    let snippet = anchor.map(snippet_after).unwrap_or_default();
    let case_number = card_case_number(section, &title, &snippet);
    Ok(Some(Card {
        url: doc.url(),
        doc_id: doc.doc_id,
        section,
        title_date: first_date(&title),
        sudact_title: title,
        court: justice.court,
        court_canonical: justice.court_canonical,
        category: justice.category,
        dispute: justice.dispute,
        case_number,
        snippet,
        law_part: None,
    }))
}

/// Фрагмент текста: всё, что в карточке после `div.b-justice`, без разметки.
fn snippet_after(anchor: ElementRef<'_>) -> String {
    clean_snippet(&inline_text_of(anchor.next_siblings()))
}

/// Фрагмент без лишних пробелов и начального многоточия, не длиннее предела.
fn clean_snippet(text: &str) -> String {
    let text = collapse_ws(text);
    let text = text.trim_start_matches(['.', '…']).trim_start();
    ellipsize(text, SNIPPET_MAX_CHARS)
}

/// Место совпадения в акте законодательства: строки `div.subtitle` через « › ».
fn law_part(subtitle: ElementRef<'_>) -> Option<String> {
    let lines: Vec<String> = nodes_to_text([*subtitle])
        .lines()
        .map(collapse_ws)
        .filter(|l| !l.is_empty())
        .collect();
    (!lines.is_empty()).then(|| lines.join(" › "))
}

/// Номер без хвоста прежних номеров: sudact дописывает их в скобках и после
/// «~» («2-30/2025(2-369/2024;2-3261/2023;)~М-1885/2023» → «2-30/2025»).
fn main_number(s: &str) -> &str {
    let cut = s.find(['(', '~']).unwrap_or(s.len());
    if s[..cut].chars().any(|c| c.is_ascii_digit()) {
        &s[..cut]
    } else {
        s
    }
}

/// Номер дела карточки: «по делу № X» в заголовке; иначе у арбитража — первый
/// номер вида «А60-…» во фрагменте; иначе номер после первого «№» в заголовке.
fn card_case_number(section: Section, title: &str, snippet: &str) -> Option<String> {
    let after = |re: &Regex| {
        re.captures(title)
            .and_then(|c| c.get(1))
            .and_then(|m| normalize_case_number(main_number(m.as_str())))
    };
    after(&PO_DELU)
        .or_else(|| {
            (section == Section::Arbitral)
                .then(|| {
                    find_case_numbers(snippet)
                        .into_iter()
                        .find(|n| n.starts_with('А'))
                })
                .flatten()
        })
        .or_else(|| after(&NUMBER_SIGN))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn li(inner: &str) -> String {
        format!("<ul class=\"results\"><li>{inner}</li></ul>")
    }

    #[test]
    fn card_rules() {
        let html = li(
            "<span class=\"numb\">1.</span><h4><b><a href=\"/regular/doc/XnlUzXBO1qWw/?regular-txt=x&amp;snippet_pos=1#snippet\">\
             Решение № 02-10759/2025 от 28 декабря 2025 г. по делу № 02-10759/2025</a></b></h4>\
             <div class=\"b-justice\">Никулинский  районный суд (Город Москва) - Гражданское\n\n</div>\
             ...с этим <span class=\"snippet_equal\"> неустойки </span> и штрафа ...",
        );
        let r = parse_results_html(Section::Regular, &html).unwrap();
        assert_eq!(r.cards.len(), 1);
        let c = &r.cards[0];
        assert_eq!(c.doc_id.as_str(), "XnlUzXBO1qWw");
        assert_eq!(c.url, "https://sudact.ru/regular/doc/XnlUzXBO1qWw/");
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
        assert_eq!(c.title_date, NaiveDate::from_ymd_opt(2025, 12, 28));
        assert_eq!(c.snippet, "с этим неустойки и штрафа ...");
        assert!(!r.has_next && !r.feed_only && !r.not_found_notice);
    }

    #[test]
    fn case_number_fallbacks() {
        assert_eq!(
            card_case_number(
                Section::Regular,
                "Апелляционное определение № 33-46765/2025 от 23 декабря 2025 г.",
                ""
            ),
            Some("33-46765/2025".into())
        );
        assert_eq!(
            card_case_number(
                Section::Arbitral,
                "Определение от 16 декабря 2025 г. 17 ААС",
                "№ 17АП-11424/2025-ГК г. Пермь Дело № A60-5533/2025"
            ),
            Some("А60-5533/2025".into())
        );
        assert_eq!(
            card_case_number(Section::Arbitral, "Решение от 1 мая 2025 г.", ""),
            None
        );
        // Хвост прежних номеров в номер дела не входит.
        assert_eq!(
            card_case_number(
                Section::Regular,
                "Решение № 2-3468/2025 от 13 сентября 2025 г. по делу № 2-30/2025(2-369/2024;2-3261/2023;)~М-1885/2023",
                ""
            ),
            Some("2-30/2025".into())
        );
        assert_eq!(
            card_case_number(
                Section::Regular,
                "Решение № 2-16/2025(2-497/2024;)~М-465/2024 от 5 января 2026 г.",
                ""
            ),
            Some("2-16/2025".into())
        );
    }

    #[test]
    fn snippet_is_capped_at_char_boundary() {
        let long = "ж".repeat(800);
        let html = li(&format!(
            "<h4><a href=\"/regular/doc/XnlUzXBO1qWw/\">Решение</a></h4><div class=\"b-justice\">Суд</div>…{long}"
        ));
        let r = parse_results_html(Section::Regular, &html).unwrap();
        let s = &r.cards[0].snippet;
        assert_eq!(s.chars().count(), SNIPPET_MAX_CHARS + 1);
        assert!(s.ends_with('…'));
    }

    #[test]
    fn invariant_violations() {
        let no_link = li("<span class=\"numb\">1.</span><h4>Решение</h4>");
        let e = parse_results_html(Section::Regular, &no_link).unwrap_err();
        assert!(e.detail.contains("без ссылки"), "{e}");

        let not_doc = li("<h4><a href=\"/regular/court/I2RANpIcphUR/\">Суд</a></h4>");
        assert!(parse_results_html(Section::Regular, &not_doc).is_err());

        let other_section = li("<h4><a href=\"/arbitral/doc/Xvp5mILFKRHb/\">Решение</a></h4>");
        let e = parse_results_html(Section::Regular, &other_section).unwrap_err();
        assert!(e.detail.contains("arbitral"), "{e}");
    }

    #[test]
    fn withdrawn_and_navigation_items_are_not_cards() {
        let html = "<ul class=\"results d\"><li class=\"wos\"><a href=\"#about\">О суде</a></li></ul>\
                    <ul class=\"results\"><li class=\"wos\">Структура</li>\
                    <li><span class=\"numb\">25.</span><span class=\"pInfo3\">Документ снят с публикации.</span></li>\
                    <li><h4><a href=\"/regular/doc/T13cdsfA411P/\">Решение</a></h4></li></ul>";
        let r = parse_results_html(Section::Regular, html).unwrap();
        assert_eq!(r.cards.len(), 1);
        assert_eq!(r.cards[0].snippet, "");
        assert_eq!(r.cards[0].court, None);
    }

    #[test]
    fn pager_variants() {
        let by_next = "<span class=\"page-next\"><a href=\"?page=2\">следующая</a></span>";
        assert!(
            parse_results_html(Section::Regular, by_next)
                .unwrap()
                .has_next
        );
        let last = "<span class=\"page-next disabled\">следующая</span>\
                    <ul class=\"pager\"><li><a href=\"?page=1\">1</a></li><li class=\"active\">2</li></ul>";
        assert!(!parse_results_html(Section::Regular, last).unwrap().has_next);
        let by_pager = "<ul class=\"pager\"><li class=\"active\">3</li><li><a href=\"?x=1&amp;page=4\">дальше</a></li></ul>";
        assert!(
            parse_results_html(Section::Regular, by_pager)
                .unwrap()
                .has_next
        );
    }

    #[test]
    fn notices_and_feed() {
        let html = "<div class=\"prompting3\"><span class=\"alert\">По Вашему запросу документов не найдено.</span>\
                    <br>Возможно Вы искали документы, представленные ниже.</div>";
        let r = parse_results_html(Section::Regular, html).unwrap();
        assert!(r.not_found_notice && r.relaxed_notice && !r.feed_only);
        let feed = "<ul class=\"results2\"><li><h4><a href=\"/regular/doc/T13cdsfA411P/\">Решение</a></h4></li></ul>";
        let r = parse_results_html(Section::Regular, feed).unwrap();
        assert!(r.feed_only && r.cards.is_empty());
    }

    #[test]
    fn law_cards() {
        let html = li(
            "<div class=\"bookmarkBlock\"><div id=\"bookmark_law_Jqlk9EXMNfm1\"></div></div>\
             <span class=\"numb\">1.</span>\
             <h4><b><a href=\"/law/postanovlenie-n-326?law-txt=%D0%BD\">Постановление N 326<br> \"Об установлении\"</a></b></h4>\
             <div class=\"subtitle\"><h4><a href=\"/law/postanovlenie-n-326?law-txt=%D0%BD\"><p>Приложение. Положение<br>\
             3. Создание комиссий<br> </p></a></h4></div>\
             <div class=\"sub\">\n ...Статья 521.  <span class=\"snippet_equal\"> Неустойка </span>  за недопоставку № 2-1/2025 \n</div><br>",
        );
        let r = parse_results_html(Section::Law, &html).unwrap();
        let c = &r.cards[0];
        assert_eq!(c.doc_id.as_str(), "postanovlenie-n-326");
        assert_eq!(c.url, "https://sudact.ru/law/postanovlenie-n-326/");
        assert_eq!(c.sudact_title, "Постановление N 326 \"Об установлении\"");
        assert_eq!(
            c.law_part.as_deref(),
            Some("Приложение. Положение › 3. Создание комиссий")
        );
        assert_eq!(
            c.snippet,
            "Статья 521. Неустойка за недопоставку № 2-1/2025"
        );
        assert_eq!((c.case_number.as_ref(), c.title_date), (None, None));
        assert_eq!(c.court, None);

        // Пустой `div.subtitle` и `div.sub` — нет места и фрагмента.
        let html = li(
            "<h4><b><a href=\"/law/gk-rf-chast1?law-txt=x\">ГК РФ</a></b></h4>\
             <div class=\"subtitle\"><h4><a href=\"/law/gk-rf-chast1?law-txt=x\"><p></p></a></h4></div>\
             <div class=\"sub\">\n\n</div>",
        );
        let c = &parse_results_html(Section::Law, &html).unwrap().cards[0];
        assert_eq!((c.law_part.as_deref(), c.snippet.as_str()), (None, ""));

        // Ссылка на акт суда или служебную страницу — не карточка законодательства.
        for href in [
            "/regular/doc/T13cdsfA411P/",
            "/law/doc/Jqlk9EXMNfm1/",
            "/law/",
        ] {
            let html = li(&format!("<h4><b><a href=\"{href}\">Акт</a></b></h4>"));
            let e = parse_results_html(Section::Law, &html).unwrap_err();
            assert!(e.detail.contains("/law/путь/"), "{href}: {e}");
        }
        // И наоборот: ссылка на законодательство в выдаче суда.
        let html = li("<h4><a href=\"/law/gk-rf-chast1/\">ГК</a></h4>");
        let e = parse_results_html(Section::Regular, &html).unwrap_err();
        assert!(e.detail.contains("/раздел/doc/ID/"), "{e}");
    }

    #[test]
    fn arbitral_dispute() {
        let html = li(
            "<h4><a href=\"/arbitral/doc/zhUOWuBZl5Zg/\">Постановление от 27 августа 2025 г. по делу № А60-8698/2025</a></h4>\
             <div class=\"b-justice\">Семнадцатый арбитражный апелляционный суд (17 ААС) - Гражданское\n\n\n\
             <div class=\"addution\">Суть спора: О признании договоров недействительными</div></div>",
        );
        let c = &parse_results_html(Section::Arbitral, &html).unwrap().cards[0];
        assert_eq!(
            c.court.as_deref(),
            Some("Семнадцатый арбитражный апелляционный суд (17 ААС) - Гражданское")
        );
        assert_eq!(
            c.dispute.as_deref(),
            Some("О признании договоров недействительными")
        );
        assert_eq!(c.case_number.as_deref(), Some("А60-8698/2025"));
    }
}
