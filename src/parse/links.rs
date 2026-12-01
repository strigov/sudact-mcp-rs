//! Ссылки со страниц sudact: акт, суд, судья, участник; канонический адрес
//! страницы; название суда с категорией.

use std::sync::LazyLock;

use scraper::{ElementRef, Selector};

use super::ParseError;
use super::results::sel;
use crate::domain::ids::{
    DocLocator, DocRef, EntityKind, EntityRef, parse_doc_locator, parse_entity_url,
};

static CANONICAL: LazyLock<Selector> =
    LazyLock::new(|| sel("link[rel=\"canonical\"][href], meta[property=\"og:url\"][content]"));

/// Адрес без схемы для ссылок вида `//sudact.ru/…`.
fn strip_scheme_relative(href: &str) -> &str {
    let href = href.trim();
    href.strip_prefix("//").unwrap_or(href)
}

/// Ссылка на акт `/раздел/doc/ID/…` (относительная или на sudact.ru).
pub(crate) fn doc_link(href: &str) -> Option<DocRef> {
    let href = strip_scheme_relative(href);
    if !href.contains("/doc/") {
        return None;
    }
    match parse_doc_locator(href) {
        Ok(DocLocator::Ref(r)) => Some(r),
        _ => None,
    }
}

/// Ссылка на страницу суда, судьи или участника.
pub(crate) fn entity_link(href: &str) -> Option<EntityRef> {
    let href = strip_scheme_relative(href);
    [
        EntityKind::Court,
        EntityKind::Judge,
        EntityKind::Participant,
    ]
    .into_iter()
    .find_map(|kind| parse_entity_url(href, kind).ok())
}

/// Канонические адреса страницы: `link[rel=canonical]` и `og:url`.
pub(crate) fn canonical_urls<'a>(root: ElementRef<'a>) -> Vec<&'a str> {
    root.select(&CANONICAL)
        .filter_map(|e| e.value().attr("href").or_else(|| e.value().attr("content")))
        .collect()
}

/// Если страница объявляет канонический адрес, он должен вести на страницу
/// вида `kind`; иначе пришла чужая страница (например, страница раздела).
pub(crate) fn check_entity_page(
    root: ElementRef<'_>,
    kind: EntityKind,
    what: &str,
) -> Result<(), ParseError> {
    let urls = canonical_urls(root);
    let matches = |u: &&str| entity_link(u).is_some_and(|e| e.kind == kind);
    if urls.is_empty() || urls.iter().any(matches) {
        Ok(())
    } else {
        Err(ParseError::new(format!(
            "канонический адрес страницы не ведёт на страницу {what}"
        )))
    }
}

/// Номер страницы из параметра `page=N` ссылки листания.
pub(crate) fn page_param(href: &str) -> Option<u32> {
    let query = href.split('#').next()?.split_once('?')?.1;
    query
        .split('&')
        .find_map(|kv| kv.strip_prefix("page="))
        .and_then(|v| v.trim().parse().ok())
}

/// Делит «Никулинский районный суд (Город Москва) - Гражданское» на название
/// суда и категорию по **последнему** « - ». Не делит, если в одной из частей
/// не сходятся скобки: дефис тогда внутри названия
/// («… (Ханты-Мансийский автономный округ - Югра)»).
pub(crate) fn split_court(s: &str) -> (String, Option<String>) {
    let s = s.trim();
    let cut = [" - ", " – ", " — "]
        .iter()
        .filter_map(|sep| s.rfind(sep).map(|i| (i, sep.len())))
        .max_by_key(|(i, _)| *i);
    let balanced = |x: &str| x.matches('(').count() == x.matches(')').count();
    if let Some((i, len)) = cut {
        let head = s[..i].trim();
        let tail = s[i + len..].trim();
        if !head.is_empty() && !tail.is_empty() && balanced(head) && balanced(tail) {
            return (head.to_string(), Some(tail.to_string()));
        }
    }
    (s.to_string(), None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Section;

    #[test]
    fn doc_links() {
        let r =
            doc_link("/regular/doc/XnlUzXBO1qWw/?regular-txt=x&snippet_pos=724#snippet").unwrap();
        assert_eq!(r.section, Section::Regular);
        assert_eq!(r.doc_id.as_str(), "XnlUzXBO1qWw");
        assert_eq!(r.url(), "https://sudact.ru/regular/doc/XnlUzXBO1qWw/");
        assert!(doc_link("https://sudact.ru/arbitral/doc/Xvp5mILFKRHb/").is_some());
        assert!(doc_link("/regular/doc/?regular-case_doc=2-1/2025").is_none());
        assert!(doc_link("/regular/court/I2RANpIcphUR/").is_none());
        assert!(doc_link("https://evil.example/regular/doc/XnlUzXBO1qWw/").is_none());
        assert!(doc_link("?page=2").is_none());
        assert!(doc_link("//sudact.ru/regular/doc/T13cdsfA411P/").is_some());
        assert!(doc_link("//evil.example/regular/doc/T13cdsfA411P/").is_none());
    }

    #[test]
    fn entity_links() {
        let e = entity_link("/regular/judge/JrU1fRRNMwrt/").unwrap();
        assert_eq!(e.kind, EntityKind::Judge);
        let e = entity_link("/regular/participant/YTYT891D5BHC/").unwrap();
        assert_eq!(e.kind, EntityKind::Participant);
        let e = entity_link("/regular/court/I2RANpIcphUR/").unwrap();
        assert_eq!(e.kind, EntityKind::Court);
        assert!(entity_link("/regular/court/reshenya-moskovskii-raionnyi-sud/").is_none());
        assert!(entity_link("/law/gpk-rf/razdel-i/").is_none());
        let e = entity_link("//sudact.ru/regular/judge/JrU1fRRNMwrt/?page=2").unwrap();
        assert_eq!(e.kind, EntityKind::Judge);
    }

    #[test]
    fn page_params() {
        assert_eq!(page_param("?page=2&regular-txt=x"), Some(2));
        assert_eq!(page_param("?regular-txt=x&page=12"), Some(12));
        assert_eq!(page_param("?regular-txt=x"), None);
    }

    #[test]
    fn court_split() {
        assert_eq!(
            split_court("Никулинский районный суд (Город Москва) - Гражданское"),
            (
                "Никулинский районный суд (Город Москва)".to_string(),
                Some("Гражданское".to_string())
            )
        );
        assert_eq!(
            split_court("Суд ХМАО - Югры (Ханты-Мансийский автономный округ - Югра) - Уголовное"),
            (
                "Суд ХМАО - Югры (Ханты-Мансийский автономный округ - Югра)".to_string(),
                Some("Уголовное".to_string())
            )
        );
        assert_eq!(
            split_court("Суд ХМАО - Югры (Ханты-Мансийский автономный округ - Югра)"),
            (
                "Суд ХМАО - Югры (Ханты-Мансийский автономный округ - Югра)".to_string(),
                None
            )
        );
        assert_eq!(
            split_court("Арбитражный суд Тамбовской области (АС Тамбовской области)"),
            (
                "Арбитражный суд Тамбовской области (АС Тамбовской области)".to_string(),
                None
            )
        );
    }
}
