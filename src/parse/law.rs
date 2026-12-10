//! Страница раздела законодательства `/law/<путь>/`. Три вёрстки:
//!
//! - статья, глава, параграф, раздел: `div.breadcrumbs` (ссылки вверх по
//!   структуре, текущий узел — текстом), `h1`, текст в `#law_text_body`, за ним
//!   оглавление вложенных узлов `div.m_level_N > a`, затем `div.pagination_l_t`
//!   (предыдущий и следующий узлы) и у статьи — `h2` «Судебная практика по
//!   статье …» с `hr.hr-h1` и `ul.results2` (это не текст закона);
//! - кодекс целиком: `h1`, `hr.hr-h1`, вводные абзацы, затем оглавление;
//! - акт без структуры: `h1`, `hr.hr-h1`, текст в соседних
//!   `div#lawchunk_X > div#lawchunkbody_X` (у большого акта их сотни).
//!
//! Слева на странице статьи и главы — меню-гармошка со всей структурой акта
//! (`a#markup2_anchor_*`): это не текст и не оглавление узла.
//!
//! Подлинность — только по каноническому адресу: идентификатора акта на
//! странице нет (`bookmark_law_<ID>` — не он), а на несуществующий путь сайт
//! отвечает переадресацией на ближайший существующий узел.
//!
//! Реквизиты судебного акта (шапка, части текста, суд) у закона не ищутся:
//! на тексте постановления они дали бы ложные «вид акта» и «дату».

use std::collections::HashSet;
use std::sync::LazyLock;

use scraper::{ElementRef, Html, Selector};

use super::ParseError;
use super::decision::page_title;
use super::links::{canonical_urls, law_link};
use super::results::sel;
use super::text::{NodeRef, collapse_ws, has_class, inline_text, nodes_to_text_keeping_pre};
use crate::domain::ids::{DocRef, doc_url};
use crate::domain::{
    Decision, DocId, Header, LawLink, LawNav, LawTocEntry, PARSER_VERSION, PageLinks, Section,
    TextParts,
};

static TEXT_BODY: LazyLock<Selector> = LazyLock::new(|| sel("#law_text_body"));
static CHUNKS: LazyLock<Selector> = LazyLock::new(|| sel("div[id^=\"lawchunkbody_\"]"));
static HR_H1: LazyLock<Selector> = LazyLock::new(|| sel("hr.hr-h1"));
static TOC: LazyLock<Selector> = LazyLock::new(|| sel("div[class*=\"m_level_\"]"));
static BREADCRUMBS: LazyLock<Selector> = LazyLock::new(|| sel("div.breadcrumbs"));
static PAGINATION: LazyLock<Selector> = LazyLock::new(|| sel("div.pagination_l_t"));
static LINKS: LazyLock<Selector> = LazyLock::new(|| sel("a[href]"));
static H2: LazyLock<Selector> = LazyLock::new(|| sel("h2"));

/// Начало заголовка блока судебной практики по статье.
const PRACTICE_PREFIX: &str = "Судебная практика по статье ";

/// Разбирает страницу законодательства. Инварианты: канонический адрес ведёт на
/// запрошенный путь (на другой путь — ошибка с признаком `foreign`), есть
/// заголовок, текст или оглавление непусты.
pub fn parse_law_page(doc_id: &DocId, html: &str) -> Result<Decision, ParseError> {
    let doc = Html::parse_document(html);
    let root = doc.root_element();
    check_law_identity(root, doc_id)?;
    let title = page_title(root).ok_or_else(|| {
        ParseError::new("на странице законодательства нет заголовка (h1 или title)")
    })?;
    let text = law_text(root);
    let contents = contents(root, doc_id);
    if text.is_empty() && contents.is_empty() {
        return Err(ParseError::new(
            "на странице законодательства нет ни текста (#law_text_body, lawchunkbody, \
             абзацы после hr.hr-h1), ни оглавления (m_level_N)",
        ));
    }
    let (prev, next) = prev_next(root);
    let nav = LawNav {
        breadcrumbs: breadcrumbs(root, doc_id),
        prev,
        next,
        contents_total: contents.len(),
        contents,
        practice_article: practice_article(root),
    };
    Ok(Decision {
        doc_id: doc_id.clone(),
        section: Section::Law,
        url: doc_url(Section::Law, doc_id),
        sudact_title: title,
        court: None,
        court_canonical: None,
        category: None,
        text,
        parts: TextParts::default(),
        header: Header::default(),
        related: Vec::new(),
        links: PageLinks::default(),
        parser_version: PARSER_VERSION,
        law: Some(nav),
    })
}

/// Канонический адрес обязателен и должен вести на запрошенный путь: без него
/// страница предка, на которую сайт переадресовал несуществующий путь, легла бы
/// в кэш под чужим ключом.
fn check_law_identity(root: ElementRef<'_>, doc_id: &DocId) -> Result<(), ParseError> {
    let docs: Vec<DocRef> = canonical_urls(root)
        .into_iter()
        .filter_map(law_link)
        .collect();
    if docs.iter().any(|d| &d.doc_id == doc_id) {
        Ok(())
    } else if docs.is_empty() {
        Err(ParseError::new(
            "канонический адрес страницы законодательства не указан или не ведёт на /law/путь/",
        ))
    } else {
        Err(ParseError::foreign(
            "канонический адрес страницы ведёт на другой путь раздела законодательства",
        ))
    }
}

/// Не текст закона: меню-гармошка, закладки, крошки, листание, практика, форма.
fn is_chrome(el: ElementRef<'_>) -> bool {
    let e = el.value();
    e.id().is_some_and(|id| {
        id.starts_with("markup2_anchor_") || id == "item_menu_popup" || id == "floatMenu"
    }) || e.classes().any(|c| {
        c.starts_with("skinClearMod2")
            || matches!(
                c,
                "bookmarkBlock" | "breadcrumbs" | "pagination_l_t" | "results2" | "h-pager-wrap"
            )
    }) || e.name() == "form"
}

/// Конец вводного текста после `hr.hr-h1`: оглавление, выдача, заголовок
/// блока практики или листание.
fn ends_text(el: ElementRef<'_>) -> bool {
    let e = el.value();
    match e.name() {
        "div" => e.classes().any(|c| c.contains("m_level_")) || has_class(el, "pagination_l_t"),
        "ul" => has_class(el, "results") || has_class(el, "results2"),
        "h2" => true,
        _ => false,
    }
}

/// Текст узлов без обвеса страницы; `<pre>` (формы, псевдографика) — строками
/// с сохранёнными пробелами.
fn text_of<'a>(nodes: impl IntoIterator<Item = NodeRef<'a>>, stop: Option<NodeRef<'a>>) -> String {
    nodes_to_text_keeping_pre(nodes, stop, is_chrome)
}

/// Текст: `#law_text_body`; иначе все `lawchunkbody_*` по порядку документа;
/// иначе узлы после первого `hr.hr-h1` до оглавления или блока практики.
fn law_text(root: ElementRef<'_>) -> String {
    if let Some(body) = root.select(&TEXT_BODY).next() {
        return text_of([*body], None);
    }
    let chunks: Vec<ElementRef<'_>> = root.select(&CHUNKS).collect();
    if !chunks.is_empty() {
        // Вложенная часть уже вошла в текст объемлющей.
        let ids: HashSet<_> = chunks.iter().map(|c| c.id()).collect();
        return chunks
            .iter()
            .filter(|c| !c.ancestors().any(|a| ids.contains(&a.id())))
            .map(|c| text_of([**c], None))
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
    }
    let Some(hr) = root.select(&HR_H1).next() else {
        return String::new();
    };
    let stop = hr
        .next_siblings()
        .flat_map(|n| n.descendants())
        .find(|n| ElementRef::wrap(*n).is_some_and(ends_text));
    text_of(hr.next_siblings(), stop)
}

/// Узел законодательства по ссылке: путь, заголовок, открытая ссылка.
fn law_node(a: ElementRef<'_>) -> Option<LawLink> {
    let doc = law_link(a.value().attr("href")?)?;
    let mut title = inline_text(a);
    if title.is_empty() {
        title = doc.doc_id.as_str().to_string();
    }
    Some(LawLink {
        url: doc.url(),
        doc_id: doc.doc_id,
        title,
    })
}

fn segments(id: &DocId) -> usize {
    id.as_str().split('/').count()
}

/// Оглавление: `div.m_level_N > a` с путями строго под текущим узлом, без
/// повторов. Уровень — `N` минус число сегментов текущего пути (на сайте `N`
/// равно числу сегментов пути пункта).
fn contents(root: ElementRef<'_>, doc_id: &DocId) -> Vec<LawTocEntry> {
    let prefix = format!("{}/", doc_id.as_str());
    let depth = segments(doc_id);
    let mut seen: HashSet<DocId> = HashSet::new();
    let mut out = Vec::new();
    for div in root.select(&TOC) {
        let Some(link) = div
            .children()
            .filter_map(ElementRef::wrap)
            .find(|e| e.value().name() == "a")
            .and_then(law_node)
        else {
            continue;
        };
        if !link.doc_id.as_str().starts_with(&prefix) || !seen.insert(link.doc_id.clone()) {
            continue;
        }
        let level = div
            .value()
            .classes()
            .find_map(|c| c.strip_prefix("m_level_")?.parse::<usize>().ok())
            .filter(|n| *n > depth)
            .map_or_else(|| segments(&link.doc_id) - depth, |n| n - depth);
        out.push(LawTocEntry {
            level: u8::try_from(level).unwrap_or(u8::MAX),
            has_children: has_class(div, "m_level_has_child"),
            link,
        });
    }
    out
}

/// Хлебные крошки: ссылки `div.breadcrumbs` от корня акта вниз; текущий узел
/// там текстом и не берётся.
fn breadcrumbs(root: ElementRef<'_>, doc_id: &DocId) -> Vec<LawLink> {
    let Some(bc) = root.select(&BREADCRUMBS).next() else {
        return Vec::new();
    };
    bc.select(&LINKS)
        .filter_map(law_node)
        .filter(|l| &l.doc_id != doc_id)
        .collect()
}

/// Предыдущий и следующий узлы из `div.pagination_l_t`: ячейка со стрелкой
/// «←» — предыдущий, со стрелкой «→» или классом `r` — следующий.
fn prev_next(root: ElementRef<'_>) -> (Option<LawLink>, Option<LawLink>) {
    let (mut prev, mut next) = (None, None);
    let Some(bar) = root.select(&PAGINATION).next() else {
        return (prev, next);
    };
    for cell in bar.children().filter_map(ElementRef::wrap) {
        let Some(link) = cell.select(&LINKS).find_map(law_node) else {
            continue;
        };
        let text = inline_text(cell);
        if text.contains('←') {
            prev.get_or_insert(link);
        } else if text.contains('→') || has_class(cell, "r") {
            next.get_or_insert(link);
        }
    }
    (prev, next)
}

/// «Судебная практика по статье 330 ГК РФ.» → «330 ГК РФ»; пробелы
/// схлопнуты («48  ФЗ от …» на сайте → «48 ФЗ от …»).
fn practice_article(root: ElementRef<'_>) -> Option<String> {
    root.select(&H2).find_map(|h| {
        let t = collapse_ws(&inline_text(h));
        let rest = t
            .strip_prefix(PRACTICE_PREFIX)?
            .trim()
            .trim_end_matches('.');
        let rest = rest.trim_end();
        (!rest.is_empty()).then(|| rest.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> DocId {
        DocId::parse_law(s).unwrap()
    }

    fn page(canonical: &str, body: &str) -> String {
        format!(
            "<html><head><title>Статья :: СудАкт.ру</title>\
             <link rel=\"canonical\" href=\"{canonical}\" /></head><body>\
             <div id=\"item_menu_popup\"><ul class=\"skinClearMod2_base\"><li>\
             <a id=\"markup2_anchor_x\" href=\"/law/a/b/\">Меню</a></li></ul></div>\
             <table><tr><td class=\"h-col1\">{body}</td></tr></table></body></html>"
        )
    }

    #[test]
    fn chunks_are_joined_in_document_order() {
        let html = page(
            "//sudact.ru/law/a/",
            "<h1>Акт</h1><hr class=\"hr-h1\">\
             <div id=\"lawchunk_1\"><div id=\"lawchunkbody_1\"><p>Первый</p><pre></pre></div></div>\
             <div id=\"lawchunk_2\"><div id=\"lawchunkbody_2\"><p>Второй</p>\
             <div id=\"lawchunkbody_3\"><p>Вложенный</p></div></div></div>\
             <div id=\"lawchunk_4\"><div id=\"lawchunkbody_4\"><p>Третий</p></div></div>\
             <div class=\"footer_adv adv_inside_text\">Реклама</div>",
        );
        let d = parse_law_page(&id("a"), &html).unwrap();
        assert_eq!(d.text, "Первый\nВторой\nВложенный\nТретий");
        assert_eq!(d.sudact_title, "Акт");
        assert_eq!(d.url, "https://sudact.ru/law/a/");
        let nav = d.law.unwrap();
        assert!(nav.contents.is_empty() && nav.breadcrumbs.is_empty());
        assert_eq!(
            (nav.prev, nav.next, nav.practice_article),
            (None, None, None)
        );
    }

    #[test]
    fn pre_keeps_lines_and_spaces() {
        // Бланк распоряжения со страницы
        // /law/postanovlenie-pravleniia-pf-rf-ot-24082016-n/ и рамка псевдографики.
        let pre = concat!(
            "<pre ><a name=\"100067\"></a>                        ПРАВЛЕНИЕ ПЕНСИОННОГО ФОНДА\n",
            "                           РОССИЙСКОЙ ФЕДЕРАЦИИ   \n\n",
            "<a name=\"100068\"></a>                               РАСПОРЯЖЕНИЕ\n\n",
            "<a name=\"100069\"></a>___________________________       МОСКВА       N ______\n\n",
            "<a name=\"100071\"></a>    В соответствии с частью 6.1 статьи 34 Федерального закона от  5  апреля\n",
            "2013 г. N 44-ФЗ, <a href=\"/law/x/\">постановлением</a>  Правительства\n</pre>",
            "<pre>\n┌──────────────┬──────────┐\n│ Наименование │ Код      │\n",
            "└──────────────┴──────────┘\n</pre>",
            "<pre>   \n  </pre><pre></pre><p>После   формы.</p>",
        );
        let html = page(
            "//sudact.ru/law/a/",
            &format!(
                "<h1>Постановление</h1><hr class=\"hr-h1\"><div id=\"lawchunk_1\">\
                 <div id=\"lawchunkbody_1\"><p class=\"pBoth\">Форма</p><pre></pre>{pre}</div></div>"
            ),
        );
        let d = parse_law_page(&id("a"), &html).unwrap();
        let want = [
            "Форма",
            "                        ПРАВЛЕНИЕ ПЕНСИОННОГО ФОНДА",
            "                           РОССИЙСКОЙ ФЕДЕРАЦИИ",
            "",
            "                               РАСПОРЯЖЕНИЕ",
            "",
            "___________________________       МОСКВА       N ______",
            "",
            "    В соответствии с частью 6.1 статьи 34 Федерального закона от  5  апреля",
            "2013 г. N 44-ФЗ, постановлением  Правительства",
            "┌──────────────┬──────────┐",
            "│ Наименование │ Код      │",
            "└──────────────┴──────────┘",
            "После формы.",
        ];
        assert_eq!(d.text.split('\n').collect::<Vec<_>>(), want);
    }

    #[test]
    fn identity_by_canonical() {
        let body = "<h1>Глава</h1><div id=\"law_text_body\"><p>Текст</p></div>";
        // Другой допустимый путь (предок) — чужая страница.
        let e = parse_law_page(&id("a/b"), &page("//sudact.ru/law/a/", body)).unwrap_err();
        assert!(e.foreign, "{e}");
        // Нет канонического адреса, корень раздела или акт суда — сбой разбора.
        let no_canonical = format!(
            "<html><body>{body}<div class=\"m_level_2\"><a href=\"/law/a/b/\">Б</a></div></body></html>"
        );
        for html in [
            no_canonical,
            page("//sudact.ru/law/", body),
            page("//sudact.ru/regular/doc/T13cdsfA411P/", body),
        ] {
            let e = parse_law_page(&id("a"), &html).unwrap_err();
            assert!(!e.foreign, "{e}");
            assert!(e.detail.contains("канонический адрес"), "{e}");
        }
        // og:url тоже канонический адрес.
        let og = page("//sudact.ru/law/x/", body).replace(
            "<head>",
            "<head><meta property=\"og:url\" content=\"https://sudact.ru/law/a/b/\"/>",
        );
        assert!(parse_law_page(&id("a/b"), &og).is_ok());
    }

    #[test]
    fn empty_page_is_an_error_and_toc_only_is_not() {
        let empty = page(
            "//sudact.ru/law/a/",
            "<h1>Раздел</h1><div class=\"breadcrumbs\"><a href=\"/law/a/\">А</a></div>\
             <div class=\"pagination_l_t\"><div class=\"pagination_l_td\"></div></div>",
        );
        assert!(parse_law_page(&id("a"), &empty).is_err());

        let toc_only = page(
            "//sudact.ru/law/a/b/",
            "<h1>Раздел</h1><div id=\"law_text_body\"><pre></pre></div>\
             <div class=\"m_level_3 m_level_has_child\"><a href=\"/law/a/b/c/\">Глава 1</a></div>\
             <div class=\"m_level_4 \"><a href=\"/law/a/b/c/d/\">Статья 1</a></div>\
             <div class=\"m_level_4 \"><a href=\"/law/a/b/c/d/\">Статья 1 повтор</a></div>\
             <div class=\"m_level_x\"><a href=\"/law/a/b/e/\">Статья 2</a></div>\
             <div class=\"m_level_3\"><a href=\"/law/a/\">Предок</a></div>\
             <div class=\"m_level_3\"><a href=\"/law/a/b/\">Сам узел</a></div>",
        );
        let d = parse_law_page(&id("a/b"), &toc_only).unwrap();
        assert_eq!(d.text, "");
        let nav = d.law.unwrap();
        let got: Vec<_> = nav
            .contents
            .iter()
            .map(|e| (e.link.doc_id.as_str(), e.level, e.has_children))
            .collect();
        assert_eq!(
            got,
            [
                ("a/b/c", 1, true),
                ("a/b/c/d", 2, false),
                ("a/b/e", 1, false)
            ]
        );
        assert_eq!(nav.contents_total, 3);
        assert_eq!(nav.contents[0].link.url, "https://sudact.ru/law/a/b/c/");
    }

    #[test]
    fn intro_after_hr_stops_at_contents_and_practice() {
        let html = page(
            "//sudact.ru/law/k/",
            "<h1>Кодекс</h1><div class=\"sudact-top-banner\">Баннер</div><hr class=\"hr-h1\">\
             <b></b><br/><pre></pre><p class=\"pCenter\">КОДЕКС</p><pre></pre>\
             <p class=\"pRight\">Принят</p><script>x()</script>\
             <div class=\"m_level_2 m_level_has_child\"><a href=\"/law/k/r1/\">Раздел I</a></div>\
             <p>после оглавления</p>",
        );
        let d = parse_law_page(&id("k"), &html).unwrap();
        assert_eq!(d.text, "КОДЕКС\nПринят");
        assert_eq!(d.law.unwrap().contents.len(), 1);

        let html = page(
            "//sudact.ru/law/k/",
            "<h1>Кодекс</h1><hr class=\"hr-h1\"><p>Вступление</p>\
             <h2>Судебная практика по статье 1 К РФ.</h2><ul class=\"results2\"><li>Решение</li></ul>",
        );
        let d = parse_law_page(&id("k"), &html).unwrap();
        assert_eq!(d.text, "Вступление");
        assert_eq!(d.law.unwrap().practice_article.as_deref(), Some("1 К РФ"));
    }

    #[test]
    fn navigation() {
        let html = page(
            "//sudact.ru/law/a/b/c/",
            "<div class=\"breadcrumbs\"><a href=\"/law/a/\">Кодекс</a><span>&gt;</span>\
             <a href=\"/law/a/b/\">Глава</a><span>&gt;</span>Статья</div>\
             <h1>Статья 3</h1><div id=\"law_text_body\"><p>1. Текст.</p><pre></pre><p>2. Ещё.</p></div>\
             <div class=\"pagination_l_t\"><div class=\"pagination_l_td\">&larr; <a href=\"/law/a/b/p/\">Статья 2</a></div>\
             <div class=\"pagination_l_td r\"><a href=\"/law/a/b/n/\">Статья 4</a> &rarr;</div></div>\
             <h2>Судебная практика по статье 3 ГК РФ.</h2><hr class=\"hr-h1\">\
             <ul class=\"results2\"><li><a href=\"/regular/doc/T13cdsfA411P/\">Решение</a></li></ul>",
        );
        let d = parse_law_page(&id("a/b/c"), &html).unwrap();
        assert_eq!(d.text, "1. Текст.\n2. Ещё.");
        assert_eq!(d.header, Header::default());
        assert_eq!(d.parts, TextParts::default());
        assert!(d.related.is_empty());
        let nav = d.law.unwrap();
        let crumbs: Vec<_> = nav.breadcrumbs.iter().map(|l| l.title.as_str()).collect();
        assert_eq!(crumbs, ["Кодекс", "Глава"]);
        assert_eq!(nav.prev.as_ref().unwrap().doc_id.as_str(), "a/b/p");
        assert_eq!(nav.next.as_ref().unwrap().title, "Статья 4");
        assert_eq!(nav.practice_article.as_deref(), Some("3 ГК РФ"));
        assert_eq!(nav.practice_search_article(), Some("3 ГК РФ"));
        assert!(nav.contents.is_empty());
    }

    #[test]
    fn practice_of_a_federal_law_article() {
        // Заголовок как на /law/federalnyi-zakon-ot-13072015-n-218-fz-o/glava-6/statia-48_1/.
        let html = page(
            "//sudact.ru/law/fz/statia-48_1/",
            "<h1>Статья 48</h1><div id=\"law_text_body\"><p>Текст.</p></div>\
             <h2>Судебная практика по статье 48  ФЗ от 13.07.2015 № 218-ФЗ</h2><hr class=\"hr-h1\">",
        );
        let nav = parse_law_page(&id("fz/statia-48_1"), &html)
            .unwrap()
            .law
            .unwrap();
        assert_eq!(
            nav.practice_article.as_deref(),
            Some("48 ФЗ от 13.07.2015 № 218-ФЗ")
        );
        assert_eq!(nav.practice_search_article(), None);
    }
}
