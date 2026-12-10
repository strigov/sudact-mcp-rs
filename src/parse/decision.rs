//! Страница акта `/раздел/doc/ID/` (research.md, 7.1): заголовок в `h1`, суд
//! и категория в `div.b-justice`, текст после `hr.hr-h1`, в конце — блоки
//! «Суд:», «Истцы:», «Судьи дела:» … со ссылками на страницы суда, участника и судьи.
//!
//! Блок «документы по делу» (architecture.md, 6.3) в снятых эталонах не встречается.
//! Оригинал описывает его маркерами «Последние документы по делу:» и «Показать все
//! документы по этому делу». **Допущение:** маркер — короткий элемент или текстовый
//! узел, весь текст которого — такая фраза (заголовок, ссылка, строка), а ссылки
//! на акты дела идут внутри него или следом за ним до следующего заголовка.
//! Маркер ищется по всей странице; текст акта обрывается на нём, поэтому блок
//! не попадает в текст, даже если стоит сразу после акта. Строка с той же фразой
//! внутри текста акта маркером не считается: маркер — заголовок, ссылка на поиск
//! по делу или фраза, за которой идут ссылки на акты.
//!
//! Конец текста ищется на любой глубине: вёрстка sudact небрежна, и незакрытый
//! в тексте тег (`<span>`, `<b>`, `<center>`) вкладывает нижние блоки в себя.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use scraper::{ElementRef, Html, Selector};

use super::header::extract_header;
use super::links::{canonical_urls, doc_link, entity_link};
use super::parts::mark_parts;
use super::results::{Justice, landing_feed, parse_justice, sel};
use super::text::{
    NodeRef, Visit, Visitor, collapse_ws, fold, has_class, inline_text, is_ad, is_block,
    is_heading, is_skipped, nodes_to_text_until, short_inline_text, walk,
};
use super::{ParseError, law};
use crate::domain::ids::{DocRef, EntityKind, doc_url};
use crate::domain::{Decision, DocId, EntityLink, PARSER_VERSION, PageLinks, RelatedDoc, Section};

static H1: LazyLock<Selector> = LazyLock::new(|| sel("h1"));
static TITLE: LazyLock<Selector> = LazyLock::new(|| sel("title"));
static JUSTICE: LazyLock<Selector> = LazyLock::new(|| sel("div.b-justice"));
static HR_H1: LazyLock<Selector> = LazyLock::new(|| sel("hr.hr-h1"));
static LINKS: LazyLock<Selector> = LazyLock::new(|| sel("a[href]"));
static CAPTCHA_ATTRS: LazyLock<Selector> = LazyLock::new(|| {
    sel(
        "[name*=\"captcha\" i], [id*=\"captcha\" i], [class*=\"captcha\" i], \
         form[action*=\"captcha\" i], img[src*=\"captcha\" i]",
    )
});
/// Признаки страницы с содержанием: акт, выдача, лента и страница законодательства
/// (на странице главы или раздела нет ни `hr.hr-h1`, ни списков).
static CONTENT: LazyLock<Selector> = LazyLock::new(|| {
    sel(
        "hr.hr-h1, ul.results, ul.results2, #law_text_body, div[id^=\"lawchunkbody_\"], \
         div.breadcrumbs, div[class*=\"m_level_\"]",
    )
});

/// «Последние документы по делу», «Показать все документы по этому делу», «Документы дела».
static RELATED_HEADING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:(?:последние|все|другие|прочие|связанные|показать\s+все)\s+)?документы\s+(?:по\s+(?:этому\s+|данному\s+)?делу|дела)(?:\s*№\s*\S+)?$",
    )
    .expect("regex")
});

/// Заголовки нижних блоков, даже если у них нет двоеточия.
const BOTTOM_HEADINGS: &[&str] = &[
    "суд",
    "судья",
    "судьи",
    "судьи дела",
    "истцы",
    "ответчики",
    "заявители",
    "третьи лица",
    "потерпевшие",
    "защитники",
    "представители",
    "прокуроры",
    "осужденные",
    "иные лица",
];

/// Текстовые признаки капчи.
const CAPTCHA_PHRASES: &[&str] = &[
    "введите код",
    "введите символы",
    "не робот",
    "подтвердите, что вы человек",
    "проверочный код",
];

/// Разбирает страницу акта. Инварианты: непустой заголовок и непустой текст.
/// Страница законодательства разбирается по своим правилам ([`law`]).
pub fn parse_decision(
    section: Section,
    doc_id: &DocId,
    html: &str,
) -> Result<Decision, ParseError> {
    if section == Section::Law {
        return law::parse_law_page(doc_id, html);
    }
    let doc = Html::parse_document(html);
    let root = doc.root_element();
    check_doc_identity(root, section, doc_id)?;
    if landing_feed(root) {
        return Err(ParseError::new(
            "вместо страницы акта пришла страница раздела с лентой свежих актов",
        ));
    }
    let title = page_title(root)
        .ok_or_else(|| ParseError::new("на странице акта нет заголовка (h1 или title)"))?;
    let justice_el = root.select(&JUSTICE).next();
    let justice = justice_el.map(parse_justice).unwrap_or_default();
    let hr = root.select(&HR_H1).next().ok_or_else(|| {
        ParseError::new("на странице акта нет разделителя hr.hr-h1 перед текстом")
    })?;

    let related_anchors = confirmed_markers(root, section, doc_id, related_markers(root));
    let (text, rest) = split_body(hr, &related_anchors);
    if text.is_empty() {
        return Err(ParseError::new("текст акта после hr.hr-h1 пуст"));
    }

    let mut links = page_links(rest);
    if links.court.is_none() {
        links.court = justice_el.and_then(court_from_justice);
    }
    let related = collect_related(section, doc_id, &related_anchors);
    let Justice {
        court,
        court_canonical,
        category,
        ..
    } = justice;
    Ok(Decision {
        doc_id: doc_id.clone(),
        section,
        url: doc_url(section, doc_id),
        sudact_title: title,
        court,
        court_canonical,
        category,
        parts: mark_parts(&text),
        header: extract_header(&text),
        text,
        related,
        links,
        parser_version: PARSER_VERSION,
        law: None,
    })
}

/// Страница капчи: адрес `/defence/check_captcha/`, поля и картинки капчи; текстовые
/// признаки («Введите код», «не робот») — только на странице без акта и без выдачи.
pub fn is_captcha_page(html: &str) -> bool {
    captcha_in_doc(&Html::parse_document(html), html)
}

pub(crate) fn captcha_in_doc(doc: &Html, raw: &str) -> bool {
    if raw.contains("check_captcha") {
        return true;
    }
    let root = doc.root_element();
    if root.select(&CAPTCHA_ATTRS).next().is_some() {
        return true;
    }
    if root.select(&CONTENT).next().is_some() {
        return false;
    }
    let text = fold(&inline_text(root));
    CAPTCHA_PHRASES.iter().any(|p| text.contains(p))
}

/// Если страница объявляет канонический адрес (у всех снятых страниц он есть),
/// он должен вести на запрошенный акт: иначе пришла чужая страница — раздела,
/// суда, судьи или другого акта, — и её текст нельзя выдавать за текст акта.
fn check_doc_identity(
    root: ElementRef<'_>,
    section: Section,
    doc_id: &DocId,
) -> Result<(), ParseError> {
    let urls = canonical_urls(root);
    if urls.is_empty() {
        return Ok(());
    }
    let docs: Vec<_> = urls.iter().filter_map(|u| doc_link(u)).collect();
    if docs
        .iter()
        .any(|d| d.section == section && &d.doc_id == doc_id)
    {
        Ok(())
    } else if docs.is_empty() {
        Err(ParseError::new(
            "канонический адрес страницы не ведёт на страницу акта /раздел/doc/ID/",
        ))
    } else {
        Err(ParseError::new(
            "канонический адрес страницы ведёт на другой акт",
        ))
    }
}

/// Заголовок страницы: `h1`, иначе `<title>` без « :: СудАкт.ру».
pub(crate) fn page_title(root: ElementRef<'_>) -> Option<String> {
    let h1 = root
        .select(&H1)
        .next()
        .map(inline_text)
        .filter(|t| !t.is_empty());
    h1.or_else(|| {
        let t = root.select(&TITLE).next()?.text().collect::<String>();
        let t = collapse_ws(&t);
        let t = t.strip_suffix(":: СудАкт.ру").unwrap_or(&t).trim();
        (!t.is_empty()).then(|| t.to_string())
    })
}

/// Текст акта — всё после `hr` до первого по порядку документа (на любой глубине)
/// нижнего блока, рекламного подвала или маркера «документы по делу»; остальное —
/// нижние блоки: узел остановки, его следующие соседи и следующие соседи его
/// предков до уровня `hr`.
fn split_body<'a>(hr: ElementRef<'a>, related: &[NodeRef<'a>]) -> (String, Vec<NodeRef<'a>>) {
    let related: HashSet<_> = related.iter().map(|n| n.id()).collect();
    let stop = hr
        .next_siblings()
        .flat_map(|n| n.descendants())
        .find(|n| related.contains(&n.id()) || ElementRef::wrap(*n).is_some_and(ends_body));
    let text = nodes_to_text_until(hr.next_siblings(), stop);
    let Some(stop) = stop else {
        return (text, Vec::new());
    };
    let top = hr.parent();
    let mut rest = vec![stop];
    let mut cur = stop;
    loop {
        rest.extend(cur.next_siblings());
        match cur.parent() {
            Some(parent) if Some(parent) != top => cur = parent,
            _ => break,
        }
    }
    (text, rest)
}

fn ends_body(el: ElementRef<'_>) -> bool {
    (el.value().name() == "h3" && is_bottom_heading(el))
        || has_class(el, "h-col1-spacer")
        || has_class(el, "footer_adv")
}

fn is_bottom_heading(h3: ElementRef<'_>) -> bool {
    let t = inline_text(h3);
    t.ends_with(':') || BOTTOM_HEADINGS.contains(&heading_role(&t).to_lowercase().as_str())
}

/// «Судьи дела:» → «Судьи дела».
fn heading_role(t: &str) -> String {
    collapse_ws(t.trim().trim_end_matches(':'))
}

fn is_related_heading(s: &str) -> bool {
    let n = fold(&collapse_ws(s));
    let n = n.trim().trim_end_matches([':', '.']).trim_end();
    RELATED_HEADING.is_match(n)
}

/// Кандидаты в маркеры блока «документы по делу»: самые внешние узлы, весь текст
/// которых — фраза маркера. Подтверждает их [`confirmed_markers`].
fn related_markers<'a>(root: ElementRef<'a>) -> Vec<NodeRef<'a>> {
    let mut anchors: Vec<NodeRef<'a>> = Vec::new();
    let mut seen = HashSet::new();
    // Текст предка разбирается один раз: иначе каждый текстовый узел большого
    // контейнера (`td.h-col1`) заново собирал бы весь его текст.
    let mut verdicts: HashMap<_, Option<bool>> = HashMap::new();
    for node in root.descendants() {
        let Some(t) = node.value().as_text() else {
            continue;
        };
        if !fold(t).contains("документ") {
            continue;
        }
        let mut anchor = is_related_heading(t).then_some(node);
        // Фраза может быть разбита разметкой: поднимаемся, пока текст предка короткий.
        let mut cur = node;
        for _ in 0..4 {
            let Some(parent) = cur.parent().and_then(ElementRef::wrap) else {
                break;
            };
            let verdict = *verdicts
                .entry(parent.id())
                .or_insert_with(|| short_inline_text(parent, 200).map(|t| is_related_heading(&t)));
            let Some(is_marker) = verdict else {
                break;
            };
            if is_marker {
                anchor = Some(*parent);
            }
            cur = *parent;
        }
        if let Some(a) = anchor
            && seen.insert(a.id())
        {
            anchors.push(a);
        }
    }
    anchors
}

/// Маркеры, за которыми действительно стоит блок «документы по делу»: заголовок
/// (`h1`–`h6`), ссылка на поиск по делу («Показать все документы по этому делу»)
/// или фраза, после которой есть ссылки на акты того же раздела. Строка с той же
/// фразой внутри текста акта без таких ссылок — не маркер и текст не обрывает.
fn confirmed_markers<'a>(
    root: ElementRef<'a>,
    section: Section,
    this: &DocId,
    candidates: Vec<NodeRef<'a>>,
) -> Vec<NodeRef<'a>> {
    if candidates.is_empty() {
        return candidates;
    }
    // Узлы, в которых есть ссылка на акт того же раздела: сами ссылки и их предки
    // (каждый узел — один раз).
    let mut holders = HashSet::new();
    for a in root.select(&LINKS) {
        if related_doc(section, this, a).is_none() {
            continue;
        }
        for n in std::iter::once(*a).chain(a.ancestors()) {
            if !holders.insert(n.id()) {
                break;
            }
        }
    }
    let ids: HashSet<_> = candidates.iter().map(|n| n.id()).collect();
    // Отрезок кандидата кончается на следующем кандидате-соседе; тогда в счёт идут
    // и ссылки того отрезка. Обход с конца — каждый сосед просматривается один раз.
    let mut has_links: HashMap<_, bool> = HashMap::new();
    for anchor in candidates.iter().rev() {
        let mut found = false;
        let next = scan_segment(
            *anchor,
            |n| ids.contains(&n.id()),
            |el| found = found || holders.contains(&el.id()),
        );
        let inherited = next.is_some_and(|n| has_links.get(&n.id()).copied().unwrap_or(false));
        has_links.insert(anchor.id(), found || inherited);
    }
    candidates
        .into_iter()
        .filter(|a| {
            has_links.get(&a.id()).copied().unwrap_or(false)
                || ElementRef::wrap(*a)
                    .is_some_and(|e| is_heading(e.value().name()) || is_case_search_link(e))
        })
        .collect()
}

/// Ссылка на поиск актов дела: `/раздел/doc/?раздел-case_doc=…`.
fn is_case_search_link(el: ElementRef<'_>) -> bool {
    el.value().name() == "a"
        && el
            .value()
            .attr("href")
            .is_some_and(|h| h.contains("/doc/?") && h.contains("case_doc="))
}

/// Обходит отрезок маркера: сам маркер и его следующих соседей до заголовка, `hr`,
/// нижнего блока или следующего маркера (`is_anchor`). Возвращает маркер, на котором
/// отрезок кончился.
fn scan_segment<'a>(
    anchor: NodeRef<'a>,
    is_anchor: impl Fn(NodeRef<'a>) -> bool,
    mut visit: impl FnMut(ElementRef<'a>),
) -> Option<NodeRef<'a>> {
    if let Some(el) = ElementRef::wrap(anchor) {
        visit(el);
    }
    for sib in anchor.next_siblings() {
        let el = ElementRef::wrap(sib);
        if el.is_some_and(|el| {
            let name = el.value().name();
            is_heading(name)
                || name == "hr"
                || has_class(el, "h-col1-spacer")
                || has_class(el, "footer_adv")
        }) {
            return None;
        }
        if is_anchor(sib) {
            return Some(sib);
        }
        if let Some(el) = el {
            visit(el);
        }
    }
    None
}

/// Акт того же раздела, на который ведёт ссылка (кроме этого акта).
fn related_doc(section: Section, this: &DocId, a: ElementRef<'_>) -> Option<DocRef> {
    let doc = a.value().attr("href").and_then(doc_link)?;
    (doc.section == section && &doc.doc_id != this).then_some(doc)
}

/// Ссылки на акты того же раздела внутри маркеров и следом за ними до заголовка.
fn collect_related(section: Section, this: &DocId, anchors: &[NodeRef<'_>]) -> Vec<RelatedDoc> {
    let ids: HashSet<_> = anchors.iter().map(|n| n.id()).collect();
    let mut out: Vec<RelatedDoc> = Vec::new();
    let mut seen: HashSet<DocId> = HashSet::new();
    // Поддерево, уже просмотренное отрезком другого маркера, заново не обходится:
    // его ссылки уже учтены (вложенные маркеры иначе дают квадратичный обход).
    let mut visited = HashSet::new();
    for anchor in anchors {
        // Отрезок кончается на следующем маркере: тот обойдёт остаток сам.
        scan_segment(
            *anchor,
            |n| ids.contains(&n.id()),
            |el| {
                let mut stack = vec![*el];
                while let Some(node) = stack.pop() {
                    if !visited.insert(node.id()) {
                        continue;
                    }
                    stack.extend(node.children().rev());
                    let Some(a) = ElementRef::wrap(node).filter(|e| e.value().name() == "a") else {
                        continue;
                    };
                    let Some(doc) = related_doc(section, this, a) else {
                        continue;
                    };
                    if !seen.insert(doc.doc_id.clone()) {
                        continue;
                    }
                    let mut title = inline_text(a);
                    if title.is_empty() {
                        title = a.value().attr("title").map(collapse_ws).unwrap_or_default();
                    }
                    out.push(RelatedDoc {
                        url: doc.url(),
                        doc_id: doc.doc_id,
                        section,
                        title,
                    });
                }
            },
        );
    }
    out
}

/// Элемент нижних блоков в линейном виде.
enum Tok<'a> {
    Text(&'a str),
    Link(ElementRef<'a>),
    Break,
    Heading(String),
}

struct Flatten<'a> {
    toks: Vec<Tok<'a>>,
}

impl<'a> Visitor<'a> for Flatten<'a> {
    fn text(&mut self, text: &'a str) {
        self.toks.push(Tok::Text(text));
    }

    fn open(&mut self, el: ElementRef<'a>) -> Visit {
        let e = el.value();
        let name = e.name();
        if has_class(el, "h-col1-spacer") || has_class(el, "footer_adv") {
            return Visit::Stop;
        }
        if is_skipped(name) || is_ad(e) {
            return Visit::Skip;
        }
        if is_heading(name) {
            self.toks.push(Tok::Heading(inline_text(el)));
            return Visit::Skip;
        }
        if name == "a" && e.attr("href").is_some() {
            self.toks.push(Tok::Link(el));
            return Visit::Skip;
        }
        if name == "br" || is_block(name) {
            self.toks.push(Tok::Break);
        }
        if name == "br" {
            Visit::Skip
        } else {
            Visit::Descend
        }
    }

    fn close(&mut self, el: ElementRef<'a>) {
        if is_block(el.value().name()) {
            self.toks.push(Tok::Break);
        }
    }
}

/// Нижние блоки: «Суд:» — ссылка на суд, «Судьи дела:» — судьи, прочие заголовки
/// («Истцы», «Ответчики», …) — участники с ролью по заголовку. Имя — текст перед
/// ссылкой «(подробнее)» в той же строке.
fn page_links(rest: Vec<NodeRef<'_>>) -> PageLinks {
    let mut flat = Flatten { toks: Vec::new() };
    walk(rest, &mut flat);

    let mut links = PageLinks::default();
    let mut role: Option<String> = None;
    let mut pending = String::new();
    for tok in flat.toks {
        match tok {
            Tok::Heading(h) => {
                role = Some(heading_role(&h));
                pending.clear();
            }
            Tok::Break => pending.clear(),
            Tok::Text(t) => {
                pending.push_str(t);
                pending.push(' ');
            }
            Tok::Link(a) => {
                let before = collapse_ws(&pending);
                pending.clear();
                if role.as_deref().is_some_and(is_related_heading) {
                    continue;
                }
                let Some(target) = a.value().attr("href").and_then(entity_link) else {
                    continue;
                };
                let link_text = inline_text(a);
                let more = fold(&link_text).trim_matches(['(', ')']) == "подробнее";
                let name = if !before.is_empty() || more {
                    before
                } else {
                    link_text
                };
                let link = |name: String| EntityLink {
                    name,
                    url: target.url(),
                    target: target.clone(),
                };
                match target.kind {
                    EntityKind::Court => {
                        if links.court.is_none() {
                            links.court = Some(link(name));
                        }
                    }
                    EntityKind::Judge => {
                        if !links.judges.iter().any(|j| j.target == target) {
                            links.judges.push(link(strip_judge_suffix(&name)));
                        }
                    }
                    EntityKind::Participant => {
                        let role = role.clone().unwrap_or_else(|| "Участники".to_string());
                        if !links
                            .participants
                            .iter()
                            .any(|(r, p)| *r == role && p.target == target)
                        {
                            links.participants.push((role, link(name)));
                        }
                    }
                }
            }
        }
    }
    links
}

/// «Козлоков Виталий Владимирович (судья)» → «Козлоков Виталий Владимирович».
fn strip_judge_suffix(name: &str) -> String {
    let n = name.trim();
    if let Some(i) = n.rfind('(')
        && n.ends_with(')')
        && fold(&n[i..]).contains("судья")
    {
        return n[..i].trim().to_string();
    }
    n.to_string()
}

/// Ссылка на суд из `div.b-justice`, если блока «Суд:» нет.
fn court_from_justice(el: ElementRef<'_>) -> Option<EntityLink> {
    el.select(&LINKS).find_map(|a| {
        let target = a.value().attr("href").and_then(entity_link)?;
        (target.kind == EntityKind::Court).then(|| EntityLink {
            name: inline_text(a),
            url: target.url(),
            target,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> DocId {
        DocId::parse("T13cdsfA411P").unwrap()
    }

    fn page(body_after_hr: &str) -> String {
        format!(
            "<html><head><title>Решение суда :: СудАкт.ру</title></head><body><table><tr><td class=\"h-col1\">\
             <h1>Решение от 1 мая 2026 г.</h1>\
             <div class=\"b-justice\"><a href=\"/regular/court/I2RANpIcphUR/\">Суд (Город) </a> - Гражданское</div>\
             <hr class=\"hr-h1\">{body_after_hr}</td></tr></table></body></html>"
        )
    }

    #[test]
    fn minimal_page() {
        let html = page(
            "Дело № 2-1/2026 1 мая 2026 года<br><br><b><center>РЕШЕНИЕ</b></center>\
             <center><b>УСТАНОВИЛ:</b></center>Текст<br><center><b>РЕШИЛ:</b></center>Итог<br>\
             <script>window.yaContextCb.push(1)</script><br/>\
             <h3>Суд:</h3>Суд (Город) <a href=\"/regular/court/I2RANpIcphUR/\">(подробнее)</a><br>\
             <h3>Ответчики:</h3>Иванов И.И. <a href=\"/regular/participant/YTYT891D5BHC/\">(подробнее)</a><br>\
             Петров П.П. <a href=\"/regular/participant/ABCDEF123456/\">(подробнее)</a><br>\
             <h3>Судьи дела:</h3>Сидоров С.С. (судья) <a href=\"/regular/judge/JrU1fRRNMwrt/\">(подробнее)</a><br/>\
             <div class=\"h-col1-spacer\"></div><div class=\"footer_adv\">AdFox</div>",
        );
        let d = parse_decision(Section::Regular, &id(), &html).unwrap();
        assert_eq!(d.sudact_title, "Решение от 1 мая 2026 г.");
        assert_eq!(d.court.as_deref(), Some("Суд (Город) - Гражданское"));
        assert_eq!(d.court_canonical.as_deref(), Some("Суд (Город)"));
        assert_eq!(
            d.text,
            "Дело № 2-1/2026 1 мая 2026 года\n\nРЕШЕНИЕ\nУСТАНОВИЛ:\nТекст\nРЕШИЛ:\nИтог"
        );
        assert_eq!(d.url, "https://sudact.ru/regular/doc/T13cdsfA411P/");
        assert_eq!(d.links.court.as_ref().unwrap().name, "Суд (Город)");
        assert_eq!(d.links.participants.len(), 2);
        assert_eq!(d.links.participants[0].0, "Ответчики");
        assert_eq!(d.links.participants[1].1.name, "Петров П.П.");
        assert_eq!(d.links.judges[0].name, "Сидоров С.С.");
        assert_eq!(d.header.case_number.unwrap().value, "2-1/2026");
        assert!(d.related.is_empty());
        assert_eq!(d.parser_version, PARSER_VERSION);
    }

    #[test]
    fn related_block_is_collected_and_cut_from_text() {
        let html = page(
            "Текст акта<br>Последний абзац акта.<br><br>\
             <h3>Последние документы по делу:</h3>\
             <a href=\"/regular/doc/AAAAAA111111/\">Определение от 1 марта 2026 г.</a><br>\
             <a href=\"/regular/doc/T13cdsfA411P/\">Этот же акт</a><br>\
             <a href=\"/arbitral/doc/BBBBBB222222/\">Чужой раздел</a><br>\
             <a href=\"/regular/doc/CCCCCC333333/?regular-txt=x\">Решение от 1 мая 2026 г.</a><br>\
             <a href=\"/regular/doc/?regular-case_doc=2-1/2026\">Показать все документы по этому делу</a><br>\
             <h3>Суд:</h3>Суд <a href=\"/regular/court/I2RANpIcphUR/\">(подробнее)</a><br>",
        );
        let d = parse_decision(Section::Regular, &id(), &html).unwrap();
        assert_eq!(d.text, "Текст акта\nПоследний абзац акта.");
        let ids: Vec<&str> = d.related.iter().map(|r| r.doc_id.as_str()).collect();
        assert_eq!(ids, ["AAAAAA111111", "CCCCCC333333"]);
        assert_eq!(d.related[0].title, "Определение от 1 марта 2026 г.");
        assert_eq!(
            d.related[1].url,
            "https://sudact.ru/regular/doc/CCCCCC333333/"
        );
        assert!(d.links.court.is_some());
    }

    #[test]
    fn related_block_as_container_or_plain_text() {
        // Контейнер с вложенным заголовком, разбитым разметкой.
        let html = page(
            "Текст акта<div class=\"case-docs\"><div class=\"title\"><b>Последние</b> документы по делу:</div>\
             <ul><li><a href=\"/regular/doc/AAAAAA111111/\">Решение</a></li></ul></div>",
        );
        let d = parse_decision(Section::Regular, &id(), &html).unwrap();
        assert_eq!(d.text, "Текст акта");
        assert_eq!(d.related.len(), 1);

        // Маркер — голый текстовый узел.
        let html = page(
            "Текст акта<br><br>Последние документы по делу:<br>\
             <a href=\"/regular/doc/AAAAAA111111/\">Решение</a><br>",
        );
        let d = parse_decision(Section::Regular, &id(), &html).unwrap();
        assert_eq!(d.text, "Текст акта");
        assert_eq!(d.related.len(), 1);

        // Ссылка на поиск по делу без заголовка и без ссылок на акты — тоже маркер.
        let html = page(
            "Текст акта<br>\
             <a href=\"/regular/doc/?regular-case_doc=2-1/2026\">Показать все документы по этому делу</a><br>",
        );
        let d = parse_decision(Section::Regular, &id(), &html).unwrap();
        assert_eq!(d.text, "Текст акта");
        assert!(d.related.is_empty());

        // Строка-фраза, за которой сразу другой маркер со ссылками, — часть блока.
        let html = page(
            "Текст акта<br>Документы дела<br><b>Последние документы по делу:</b><br>\
             <a href=\"/regular/doc/AAAAAA111111/\">Решение</a><br>",
        );
        let d = parse_decision(Section::Regular, &id(), &html).unwrap();
        assert_eq!(d.text, "Текст акта");
        assert_eq!(d.related.len(), 1);

        // Строка-фраза в тексте без ссылок за ней — не маркер, даже если ниже есть
        // настоящий блок под заголовком.
        let html = page(
            "Начало<br>Документы по делу:<br>Продолжение акта.<br>\
             <h3>Последние документы по делу:</h3><a href=\"/regular/doc/AAAAAA111111/\">Решение</a><br>\
             <h3>Суд:</h3>Суд <a href=\"/regular/court/I2RANpIcphUR/\">(подробнее)</a><br>",
        );
        let d = parse_decision(Section::Regular, &id(), &html).unwrap();
        assert_eq!(d.text, "Начало\nДокументы по делу:\nПродолжение акта.");
        assert_eq!(d.related.len(), 1);
        assert!(d.links.court.is_some());

        // Фраза внутри текста акта — не маркер.
        let html = page("Иные документы по делу суду не представлены.<br>Конец.");
        let d = parse_decision(Section::Regular, &id(), &html).unwrap();
        assert_eq!(
            d.text,
            "Иные документы по делу суду не представлены.\nКонец."
        );
        assert!(d.related.is_empty());
    }

    #[test]
    fn invariants() {
        let no_text = page("<script>x()</script><h3>Суд:</h3>");
        let e = parse_decision(Section::Regular, &id(), &no_text).unwrap_err();
        assert!(e.detail.contains("пуст"), "{e}");

        let no_hr = "<html><body><h1>Решение</h1>Текст</body></html>";
        assert!(parse_decision(Section::Regular, &id(), no_hr).is_err());

        let no_title = "<html><body><hr class=\"hr-h1\">Текст</body></html>";
        assert!(parse_decision(Section::Regular, &id(), no_title).is_err());

        let title_only = "<html><head><title>Решение суда :: СудАкт.ру</title></head>\
                          <body><hr class=\"hr-h1\">Текст</body></html>";
        let d = parse_decision(Section::Regular, &id(), title_only).unwrap();
        assert_eq!(d.sudact_title, "Решение суда");
        assert_eq!(d.court, None);
        assert_eq!(d.links, PageLinks::default());
    }

    #[test]
    fn page_identity_by_canonical_url() {
        let with_canonical = |href: &str| {
            page("Текст").replace(
                "<head>",
                &format!("<head><link rel=\"canonical\" href=\"{href}\" />"),
            )
        };
        let ok = with_canonical("//sudact.ru/regular/doc/T13cdsfA411P/");
        assert!(parse_decision(Section::Regular, &id(), &ok).is_ok());
        let other = with_canonical("https://sudact.ru/regular/doc/AFpjg9CCXCVK/");
        let e = parse_decision(Section::Regular, &id(), &other).unwrap_err();
        assert!(e.detail.contains("другой акт"), "{e}");
        let wrong_section = with_canonical("//sudact.ru/arbitral/doc/T13cdsfA411P/");
        assert!(parse_decision(Section::Regular, &id(), &wrong_section).is_err());
        let landing = with_canonical("//sudact.ru/regular/");
        let e = parse_decision(Section::Regular, &id(), &landing).unwrap_err();
        assert!(e.detail.contains("не ведёт на страницу акта"), "{e}");

        let feed = page("Текст<ul class=\"results2\"><li>лента</li></ul>");
        assert!(parse_decision(Section::Regular, &id(), &feed).is_err());
    }

    #[test]
    fn court_link_falls_back_to_justice() {
        let d = parse_decision(Section::Regular, &id(), &page("Текст")).unwrap();
        let c = d.links.court.unwrap();
        assert_eq!(c.name, "Суд (Город)");
        assert_eq!(c.url, "https://sudact.ru/regular/court/I2RANpIcphUR/");
    }

    #[test]
    fn captcha_detection() {
        assert!(is_captcha_page(
            "<html><body><form action=\"/defence/check_captcha/\" method=\"post\">\
             <img src=\"/defence/captcha/image/abc/\"><input name=\"captcha_1\">\
             Введите код с картинки</form></body></html>"
        ));
        assert!(is_captcha_page(
            "<html><body><div class=\"g-recaptcha\"></div></body></html>"
        ));
        assert!(is_captcha_page(
            "<html><body><p>Подтвердите, что вы не робот.</p></body></html>"
        ));
        // Акт, в тексте которого встречаются те же слова, — не капча.
        assert!(!is_captcha_page(&page(
            "Свидетель пояснил: «я не робот». Введите код."
        )));
        assert!(!is_captcha_page(
            "<html><body><h1>Решение</h1></body></html>"
        ));
    }
}
