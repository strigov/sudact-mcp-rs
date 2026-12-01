//! Идентификаторы документов и страниц sudact, разбор ссылок пользователя.
//!
//! Адреса к sudact строит только сервер (architecture.md, 5.6): ссылка от
//! пользователя сводится к паре «раздел, идентификатор», запросов по
//! произвольным адресам нет.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::section::Section;

/// Базовый адрес сайта. Все ссылки в ответах строятся от него.
pub const SUDACT_BASE: &str = "https://sudact.ru";

fn valid_id(s: &str) -> bool {
    (6..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Идентификатор акта на sudact: `[A-Za-z0-9]{6,32}`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct DocId(String);

impl DocId {
    pub fn parse(s: &str) -> Option<DocId> {
        let s = s.trim();
        valid_id(s).then(|| DocId(s.to_string()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for DocId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        DocId::parse(&s).ok_or_else(|| serde::de::Error::custom("некорректный doc_id"))
    }
}

impl fmt::Display for DocId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Вид страницы сущности на sudact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EntityKind {
    Court,
    Judge,
    Participant,
}

impl EntityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EntityKind::Court => "court",
            EntityKind::Judge => "judge",
            EntityKind::Participant => "participant",
        }
    }
}

/// Идентификатор страницы суда, судьи или участника: тот же шаблон, что у акта.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct EntityId(String);

impl EntityId {
    pub fn parse(s: &str) -> Option<EntityId> {
        let s = s.trim();
        valid_id(s).then(|| EntityId(s.to_string()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for EntityId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        EntityId::parse(&s).ok_or_else(|| serde::de::Error::custom("некорректный идентификатор"))
    }
}

impl fmt::Display for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Ссылка на акт: раздел и идентификатор.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct DocRef {
    pub section: Section,
    pub doc_id: DocId,
}

impl DocRef {
    pub fn new(section: Section, doc_id: DocId) -> Self {
        DocRef { section, doc_id }
    }
    /// Каноническая открытая ссылка: `https://sudact.ru/regular/doc/ID/`.
    pub fn url(&self) -> String {
        doc_url(self.section, &self.doc_id)
    }
}

/// Ссылка на страницу суда, судьи или участника.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct EntityRef {
    pub section: Section,
    pub kind: EntityKind,
    pub id: EntityId,
}

impl EntityRef {
    pub fn url(&self) -> String {
        format!(
            "{SUDACT_BASE}/{}/{}/{}/",
            self.section.as_str(),
            self.kind.as_str(),
            self.id.as_str()
        )
    }
}

pub fn doc_url(section: Section, id: &DocId) -> String {
    format!("{SUDACT_BASE}/{}/doc/{}/", section.as_str(), id.as_str())
}

/// Что передал пользователь в `url_or_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocLocator {
    /// Полная ссылка или путь — раздел известен.
    Ref(DocRef),
    /// Только идентификатор — раздел нужно перебрать или взять из параметра.
    BareId(DocId),
}

/// Ошибка разбора ссылки.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LocatorError {
    #[error("ссылка ведёт не на sudact.ru")]
    ForeignHost,
    #[error("ссылка не похожа на страницу акта sudact (ожидается /раздел/doc/идентификатор/)")]
    NotADocument,
    #[error("неизвестный раздел sudact: {0}")]
    UnknownSection(String),
    #[error("некорректный идентификатор документа")]
    BadId,
}

/// Разбирает путь вида `/regular/doc/ID/...` (без хоста).
fn parse_path(path: &str, expect: &str) -> Result<(Section, String), LocatorError> {
    let path = path.split(['?', '#']).next().unwrap_or("");
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    // допускаем /regular/doc/ID/ и /regular/doc/print/ID/
    if segs.len() < 3 || segs[1] != expect {
        return Err(LocatorError::NotADocument);
    }
    let section =
        Section::parse(segs[0]).ok_or_else(|| LocatorError::UnknownSection(segs[0].to_string()))?;
    let id = if segs.len() >= 4 && segs[2] == "print" {
        segs[3]
    } else {
        segs[2]
    };
    Ok((section, id.to_string()))
}

/// Отделяет хост и путь; принимает `https://sudact.ru/...`, `sudact.ru/...`, `/...`.
fn split_host(input: &str) -> Result<Option<&str>, LocatorError> {
    let s = input.trim();
    let rest = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(s);
    if rest.starts_with('/') {
        return Ok(Some(rest));
    }
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let host = host.to_ascii_lowercase();
    let host = host.split(':').next().unwrap_or("");
    if host == "sudact.ru" || host == "www.sudact.ru" {
        Ok(Some(path))
    } else if s.contains('/') || s.contains('.') {
        Err(LocatorError::ForeignHost)
    } else {
        Ok(None)
    }
}

/// Разбирает ссылку на акт или голый идентификатор.
pub fn parse_doc_locator(input: &str) -> Result<DocLocator, LocatorError> {
    match split_host(input)? {
        Some(path) => {
            let (section, id) = parse_path(path, "doc")?;
            let id = DocId::parse(&id).ok_or(LocatorError::BadId)?;
            Ok(DocLocator::Ref(DocRef::new(section, id)))
        }
        None => DocId::parse(input)
            .map(DocLocator::BareId)
            .ok_or(LocatorError::BadId),
    }
}

/// Разбирает ссылку на страницу суда/судьи/участника.
pub fn parse_entity_url(input: &str, kind: EntityKind) -> Result<EntityRef, LocatorError> {
    match split_host(input)? {
        Some(path) => {
            let (section, id) = parse_path(path, kind.as_str())?;
            let id = EntityId::parse(&id).ok_or(LocatorError::BadId)?;
            Ok(EntityRef { section, kind, id })
        }
        None => Err(LocatorError::NotADocument),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doc_id_pattern() {
        assert!(DocId::parse("T13cdsfA411P").is_some());
        assert!(DocId::parse("abc").is_none());
        assert!(DocId::parse("abc/../x").is_none());
        assert!(DocId::parse(&"a".repeat(33)).is_none());
    }

    #[test]
    fn locator_full_url() {
        let l =
            parse_doc_locator("https://sudact.ru/regular/doc/T13cdsfA411P/?regular-txt=x#snippet")
                .unwrap();
        assert_eq!(
            l,
            DocLocator::Ref(DocRef::new(
                Section::Regular,
                DocId::parse("T13cdsfA411P").unwrap()
            ))
        );
        let l = parse_doc_locator("sudact.ru/arbitral/doc/Xvp5mILFKRHb/").unwrap();
        assert!(matches!(l, DocLocator::Ref(r) if r.section == Section::Arbitral));
        let l = parse_doc_locator("/regular/doc/print/T13cdsfA411P/").unwrap();
        assert!(matches!(l, DocLocator::Ref(_)));
    }

    #[test]
    fn locator_rejects_foreign() {
        assert_eq!(
            parse_doc_locator("https://evil.example/regular/doc/T13cdsfA411P/"),
            Err(LocatorError::ForeignHost)
        );
        assert_eq!(
            parse_doc_locator("https://sudact.ru/regular/judge/JrU1fRRNMwrt/"),
            Err(LocatorError::NotADocument)
        );
        assert!(matches!(
            parse_doc_locator("https://sudact.ru/foo/doc/T13cdsfA411P/"),
            Err(LocatorError::UnknownSection(_))
        ));
    }

    #[test]
    fn locator_bare_id() {
        assert!(matches!(
            parse_doc_locator("T13cdsfA411P"),
            Ok(DocLocator::BareId(_))
        ));
    }

    #[test]
    fn entity_url() {
        let e = parse_entity_url(
            "https://sudact.ru/regular/judge/JrU1fRRNMwrt/",
            EntityKind::Judge,
        )
        .unwrap();
        assert_eq!(e.url(), "https://sudact.ru/regular/judge/JrU1fRRNMwrt/");
    }
}
