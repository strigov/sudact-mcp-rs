//! Открытые страницы со списками актов: судья (`/раздел/judge/ID/?page=N`)
//! и суд (`/раздел/court/ID/`). Карточки — по тем же правилам, что и в выдаче поиска.

use std::sync::LazyLock;

use scraper::{Html, Selector};

use super::ParseError;
use super::ajax::total_in_page;
use super::links::{check_entity_page, entity_link};
use super::results::{cards_in, has_next_page, landing_feed, sel};
use super::text::inline_text;
use crate::domain::ids::EntityKind;
use crate::domain::{CourtPage, EntityLink, SearchPage, SearchPath, Section};

static H1: LazyLock<Selector> = LazyLock::new(|| sel("h1"));
static LINKS: LazyLock<Selector> = LazyLock::new(|| sel("a[href]"));

fn page_name(doc: &Html, what: &str) -> Result<String, ParseError> {
    doc.root_element()
        .select(&H1)
        .next()
        .map(inline_text)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ParseError::new(format!("на странице {what} нет заголовка (h1)")))
}

/// Страница списка актов судьи. Число найденного — только если страница его сообщает
/// (обычно нет).
pub fn parse_judge_page(section: Section, page: u32, html: &str) -> Result<SearchPage, ParseError> {
    let doc = Html::parse_document(html);
    let root = doc.root_element();
    check_entity_page(root, EntityKind::Judge, "судьи")?;
    page_name(&doc, "судьи")?;
    if landing_feed(root) {
        return Err(ParseError::new(
            "вместо страницы судьи пришла лента свежих актов раздела",
        ));
    }
    Ok(SearchPage {
        section,
        page,
        total: total_in_page(root),
        cards: cards_in(section, root)?,
        has_next: has_next_page(root),
        path: SearchPath::JudgePage,
        relaxed_fallback: false,
    })
}

/// Страница суда: название, судьи (ссылки `/раздел/judge/ID/`), свежие акты.
pub fn parse_court_page(section: Section, html: &str) -> Result<CourtPage, ParseError> {
    let doc = Html::parse_document(html);
    let root = doc.root_element();
    check_entity_page(root, EntityKind::Court, "суда")?;
    let name = page_name(&doc, "суда")?;
    if landing_feed(root) {
        return Err(ParseError::new(
            "вместо страницы суда пришла лента свежих актов раздела",
        ));
    }
    let mut judges: Vec<EntityLink> = Vec::new();
    for a in root.select(&LINKS) {
        let Some(target) = a.value().attr("href").and_then(entity_link) else {
            continue;
        };
        if target.kind != EntityKind::Judge
            || target.section != section
            || judges.iter().any(|j| j.target == target)
        {
            continue;
        }
        judges.push(EntityLink {
            name: inline_text(a),
            url: target.url(),
            target,
        });
    }
    Ok(CourtPage {
        name,
        judges,
        recent: cards_in(section, root)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn judge_page_requires_name() {
        let e = parse_judge_page(Section::Regular, 1, "<html><body></body></html>").unwrap_err();
        assert!(e.detail.contains("h1"));
        let feed = "<h1>Раздел</h1><ul class=\"results2\"><li><h4><a href=\"/regular/doc/T13cdsfA411P/\">Решение</a></h4></li></ul>";
        assert!(parse_judge_page(Section::Regular, 1, feed).is_err());
    }

    #[test]
    fn court_page_minimal() {
        let html = "<h1>Суд  (Город)</h1><ul class=\"results\">\
                    <li class=\"wos\"><a href=\"/regular/judge/VG5REykcpRQw/\">Алексеев А.Ю.</a> - Судья</li>\
                    <li class=\"wos\"><a href=\"/regular/judge/VG5REykcpRQw/\">Алексеев А.Ю.</a> - Судья</li></ul>";
        let c = parse_court_page(Section::Regular, html).unwrap();
        assert_eq!(c.name, "Суд (Город)");
        assert_eq!(c.judges.len(), 1);
        assert_eq!(
            c.judges[0].url,
            "https://sudact.ru/regular/judge/VG5REykcpRQw/"
        );
        assert!(c.recent.is_empty());
    }
}
