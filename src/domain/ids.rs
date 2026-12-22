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

/// Предел длины пути акта раздела законодательства и числа его сегментов. В карте
/// сайта (выборка 100 тыс. адресов) путь до 406 знаков и до 10 сегментов.
const LAW_PATH_MAX: usize = 512;
const LAW_SEGMENTS_MAX: usize = 16;

/// Предел длины имени файла из идентификатора (байт, без расширения).
const FILE_STEM_MAX: usize = 120;

/// Первые сегменты `/law/…`, которые не ведут на акт: служебные страницы
/// раздела и прежние ссылки `/law/doc/ID/` (сайт переадресует их на другой акт).
const LAW_RESERVED: &[&str] = &[
    "doc",
    "doc_ajax",
    "print",
    "save",
    "send",
    "court",
    "judge",
    "participant",
    "autocomplete",
];

/// Сегмент пути акта законодательства: `[a-z0-9][a-z0-9._-]*` (`statia-449.1`,
/// `podrazdel-1_1`).
fn valid_law_segment(s: &str) -> bool {
    let mut b = s.bytes();
    matches!(b.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && b.all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-')
        })
}

fn valid_law_path(s: &str) -> bool {
    if s.is_empty() || s.len() > LAW_PATH_MAX {
        return false;
    }
    let segs: Vec<&str> = s.split('/').collect();
    segs.len() <= LAW_SEGMENTS_MAX
        && !LAW_RESERVED.contains(&segs[0])
        && segs.iter().all(|seg| valid_law_segment(seg))
}

/// Идентификатор акта на sudact. В разделах судов — `[A-Za-z0-9]{6,32}`; в
/// разделе законодательства — путь страницы после `/law/` без косых по краям:
/// `gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/statia-330`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct DocId(String);

impl DocId {
    /// Идентификатор акта суда.
    pub fn parse(s: &str) -> Option<DocId> {
        let s = s.trim();
        valid_id(s).then(|| DocId(s.to_string()))
    }
    /// Путь акта законодательства; косые по краям отбрасываются.
    pub fn parse_law(s: &str) -> Option<DocId> {
        let s = s.trim().trim_matches('/');
        valid_law_path(s).then(|| DocId(s.to_string()))
    }
    /// Идентификатор по правилам раздела.
    pub fn parse_in(section: Section, s: &str) -> Option<DocId> {
        if section == Section::Law {
            DocId::parse_law(s)
        } else {
            DocId::parse(s)
        }
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// Идентификатор без косых — для имён файлов: сегменты пути склеиваются
    /// через `__`. Длиннее [`FILE_STEM_MAX`] байт — `<начало>--<конец>-<хэш>`,
    /// где хэш — FNV-1a (32 бита) полного идентификатора. Знаки — только
    /// `[A-Za-z0-9._-]`.
    pub fn file_stem(&self) -> String {
        let stem = self.0.replace('/', "__");
        if stem.len() <= FILE_STEM_MAX {
            return stem;
        }
        // Идентификатор — ASCII: срез по байтам не рвёт символ.
        format!(
            "{}--{}-{:08x}",
            &stem[..60],
            &stem[stem.len() - 40..],
            fnv1a32(self.0.as_bytes())
        )
    }
}

/// FNV-1a, 32 бита: устойчивый между версиями хэш для имён файлов.
fn fnv1a32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5_u32, |h, &b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

impl<'de> Deserialize<'de> for DocId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        DocId::parse(&s)
            .or_else(|| DocId::parse_law(&s))
            .ok_or_else(|| serde::de::Error::custom("некорректный doc_id"))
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
    /// Каноническая открытая ссылка: `https://sudact.ru/regular/doc/ID/`,
    /// у законодательства — `https://sudact.ru/law/<путь>/`.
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
    doc_url_at(SUDACT_BASE, section, id)
}

/// Адрес страницы акта от заданного начала адреса (сайт или подмена в тестах).
pub fn doc_url_at(base: &str, section: Section, id: &DocId) -> String {
    match section {
        Section::Law => format!("{base}/law/{}/", id.as_str()),
        _ => format!("{base}/{}/doc/{}/", section.as_str(), id.as_str()),
    }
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
    #[error(
        "ссылка не похожа на страницу акта sudact (ожидается /раздел/doc/идентификатор/ или /law/путь/)"
    )]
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

/// Начало адреса ресурса MCP с актом целиком: `sudact://act/раздел/doc_id`.
pub const ACT_URI_PREFIX: &str = "sudact://act/";

/// Адрес ресурса акта — та же ссылка: раздел и `doc_id`, у законодательства —
/// путь, в котором косые бывают записаны как `%2F`.
fn parse_act_uri(rest: &str) -> Result<DocRef, LocatorError> {
    let (section, id) = rest.split_once('/').ok_or(LocatorError::NotADocument)?;
    let section =
        Section::parse(section).ok_or_else(|| LocatorError::UnknownSection(section.to_string()))?;
    if section == Section::Law {
        let path = id.replace("%2F", "/").replace("%2f", "/");
        return law_path(&format!("/law/{path}"))?
            .map(|id| DocRef::new(Section::Law, id))
            .ok_or(LocatorError::NotADocument);
    }
    DocId::parse(id.trim_end_matches('/'))
        .map(|id| DocRef::new(section, id))
        .ok_or(LocatorError::BadId)
}

/// Разбирает ссылку на акт, адрес его ресурса или голый идентификатор.
pub fn parse_doc_locator(input: &str) -> Result<DocLocator, LocatorError> {
    // Путь акта законодательства без раздела: `gk-rf-chast1/…/statia-330`
    // или `law/gk-rf-chast1/…`. Не путь закона: идентификатор суда, адрес с
    // хостом (точка в первом сегменте), путь от корня, путь другого раздела и
    // первый сегмент без латинской буквы (номер дела `2-12729/2025`): у всех
    // актов на сайте в первом сегменте буква есть.
    let trimmed = input.trim();
    if let Some(rest) = trimmed.strip_prefix(ACT_URI_PREFIX) {
        return parse_act_uri(rest).map(DocLocator::Ref);
    }
    if let Some(rest) = trimmed.strip_prefix("law/") {
        return law_path(&format!("/law/{rest}"))?
            .map(|id| DocLocator::Ref(DocRef::new(Section::Law, id)))
            .ok_or(LocatorError::NotADocument);
    }
    if DocId::parse(trimmed).is_none()
        && !trimmed.starts_with('/')
        && let Some(id) = DocId::parse_law(trimmed)
        && let Some(first) = id.as_str().split('/').next()
        && !first.contains('.')
        && Section::parse(first).is_none()
        && first.bytes().any(|b| b.is_ascii_lowercase())
    {
        return Ok(DocLocator::Ref(DocRef::new(Section::Law, id)));
    }
    // Ссылка без хоста: `regular/doc/ID/`.
    if let Some(section) = trimmed.split('/').next().and_then(Section::parse)
        && section != Section::Law
        && trimmed.contains('/')
    {
        let (section, id) = parse_path(trimmed, "doc")?;
        let id = DocId::parse(&id).ok_or(LocatorError::BadId)?;
        return Ok(DocLocator::Ref(DocRef::new(section, id)));
    }
    // «doc_id: ID», «ID.» — идентификатор, списанный вместе с подписью и знаком.
    let bare = trimmed
        .strip_prefix("doc_id")
        .map_or(trimmed, |r| r.trim_start_matches([':', '=', ' ', '"', '«']))
        .trim_end_matches(['.', ',', ';', ')', '/', '"', '»']);
    if bare != trimmed
        && let Some(id) = DocId::parse(bare)
    {
        return Ok(DocLocator::BareId(id));
    }
    match split_host(input)? {
        Some(path) => {
            if let Some(id) = law_path(path)? {
                return Ok(DocLocator::Ref(DocRef::new(Section::Law, id)));
            }
            let (section, id) = parse_path(path, "doc")?;
            let id = DocId::parse(&id).ok_or(LocatorError::BadId)?;
            Ok(DocLocator::Ref(DocRef::new(section, id)))
        }
        None => DocId::parse(input)
            .map(DocLocator::BareId)
            .ok_or(LocatorError::BadId),
    }
}

/// Путь `/law/<путь акта>/…`: `Ok(None)`, если раздел не законодательство.
fn law_path(path: &str) -> Result<Option<DocId>, LocatorError> {
    let path = path.split(['?', '#']).next().unwrap_or("");
    let Some(rest) = path.trim_start_matches('/').strip_prefix("law/") else {
        return Ok(None);
    };
    let rest = rest.trim_matches('/');
    if rest.is_empty() || LAW_RESERVED.contains(&rest.split('/').next().unwrap_or("")) {
        return Err(LocatorError::NotADocument);
    }
    DocId::parse_law(rest).map(Some).ok_or(LocatorError::BadId)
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

    /// Идентификатор, списанный с подписью или знаком, и ссылка без хоста.
    #[test]
    fn locator_copied_loosely() {
        let bare = Ok(DocLocator::BareId(DocId::parse("T13cdsfA411P").unwrap()));
        for s in [
            "doc_id: T13cdsfA411P",
            "T13cdsfA411P.",
            "T13cdsfA411P/",
            "doc_id=\"T13cdsfA411P\"",
        ] {
            assert_eq!(parse_doc_locator(s), bare, "{s}");
        }
        let court = DocRef::new(Section::Regular, DocId::parse("T13cdsfA411P").unwrap());
        assert_eq!(
            parse_doc_locator("regular/doc/T13cdsfA411P"),
            Ok(DocLocator::Ref(court))
        );
        assert!(parse_doc_locator("regular/court/T13cdsfA411P").is_err());
    }

    /// Адрес ресурса из ответа (`resource_link`) принимается там же, где ссылка.
    #[test]
    fn locator_act_uri() {
        let court = DocRef::new(Section::Regular, DocId::parse("T13cdsfA411P").unwrap());
        assert_eq!(
            parse_doc_locator(" sudact://act/regular/T13cdsfA411P "),
            Ok(DocLocator::Ref(court))
        );
        let law = DocRef::new(
            Section::Law,
            DocId::parse_law("gk-rf-chast1/glava-23/statia-330").unwrap(),
        );
        for uri in [
            "sudact://act/law/gk-rf-chast1/glava-23/statia-330",
            "sudact://act/law/gk-rf-chast1%2Fglava-23%2Fstatia-330",
        ] {
            assert_eq!(parse_doc_locator(uri), Ok(DocLocator::Ref(law.clone())));
        }
        assert!(matches!(
            parse_doc_locator("sudact://act/moon/T13cdsfA411P"),
            Err(LocatorError::UnknownSection(_))
        ));
        for bad in ["sudact://act/regular/x", "sudact://act/regular/"] {
            assert_eq!(parse_doc_locator(bad), Err(LocatorError::BadId), "{bad}");
        }
        assert_eq!(
            parse_doc_locator("sudact://act/regular"),
            Err(LocatorError::NotADocument)
        );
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
    fn law_paths() {
        let id = "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/statia-330";
        let want = DocLocator::Ref(DocRef::new(Section::Law, DocId::parse_law(id).unwrap()));
        for input in [
            format!("https://sudact.ru/law/{id}/"),
            format!("https://sudact.ru/law/{id}?law-txt=x#snippet"),
            format!("//sudact.ru/law/{id}/")
                .trim_start_matches('/')
                .to_string(),
            format!("/law/{id}?law-txt=x&_=1"),
            id.to_string(),
            format!("law/{id}/"),
        ] {
            assert_eq!(parse_doc_locator(&input), Ok(want.clone()), "{input}");
        }
        let r = DocRef::new(
            Section::Law,
            DocId::parse_law("nk-rf-chast1/razdel-vi/glava-16/statia-126.2_2").unwrap(),
        );
        assert_eq!(
            r.url(),
            "https://sudact.ru/law/nk-rf-chast1/razdel-vi/glava-16/statia-126.2_2/"
        );
        assert_eq!(
            r.doc_id.file_stem(),
            "nk-rf-chast1__razdel-vi__glava-16__statia-126.2_2"
        );
        // Прежние ссылки /law/doc/ID/ и служебные страницы — не акт.
        assert_eq!(
            parse_doc_locator("https://sudact.ru/law/doc/Jqlk9EXMNfm1/"),
            Err(LocatorError::NotADocument)
        );
        assert_eq!(
            parse_doc_locator("https://sudact.ru/law/print/gk-rf-chast1/"),
            Err(LocatorError::NotADocument)
        );
        assert_eq!(
            parse_doc_locator("https://sudact.ru/law/"),
            Err(LocatorError::NotADocument)
        );
        assert_eq!(
            parse_doc_locator("https://sudact.ru/law/gk-rf/../../x/"),
            Err(LocatorError::BadId)
        );
        assert_eq!(
            parse_doc_locator("https://sudact.ru/law/GK-RF/"),
            Err(LocatorError::BadId)
        );
        // Голый идентификатор суда остаётся голым; хост с точкой — не путь закона.
        assert!(matches!(
            parse_doc_locator("T13cdsfA411P"),
            Ok(DocLocator::BareId(_))
        ));
        assert_eq!(
            parse_doc_locator("evil.example/law/gk-rf-chast1/"),
            Err(LocatorError::ForeignHost)
        );
        assert_eq!(
            parse_doc_locator("/law/doc/abcdef12/"),
            Err(LocatorError::NotADocument)
        );
        // Путь раздела судов без хоста — ссылка на акт, а не закон.
        assert!(matches!(
            parse_doc_locator("regular/doc/abcdef12"),
            Ok(DocLocator::Ref(r)) if r.section == Section::Regular
        ));
        assert!(DocId::parse_law("a/").is_some());
        assert!(DocId::parse_law("a//b").is_none());
        assert!(DocId::parse_law(&"a/".repeat(16)).is_some());
        assert!(DocId::parse_law(&"a/".repeat(17)).is_none());
        // Самый длинный путь в карте сайта — 406 знаков.
        let long = format!("{}/{}", "a".repeat(200), "b".repeat(205));
        assert_eq!(long.len(), 406);
        assert!(DocId::parse_law(&long).is_some());
        assert!(DocId::parse_law(&"a".repeat(513)).is_none());
        // Номер дела без раздела — не путь закона (первый сегмент без буквы).
        assert_eq!(
            parse_doc_locator("2-12729/2025"),
            Err(LocatorError::ForeignHost)
        );
        assert_eq!(parse_doc_locator("330"), Err(LocatorError::BadId));
        assert!(matches!(
            parse_doc_locator("261-gigiena/razdel-1"),
            Ok(DocLocator::Ref(r)) if r.section == Section::Law
        ));
        assert!(matches!(
            parse_doc_locator("koap"),
            Ok(DocLocator::Ref(r)) if r.section == Section::Law
        ));
        assert!(DocId::parse_in(Section::Regular, "gk-rf-chast1").is_none());
        assert!(DocId::parse_in(Section::Law, "gk-rf-chast1").is_some());
    }

    #[test]
    fn file_stems() {
        let classic = DocId::parse("T13cdsfA411P").unwrap();
        assert_eq!(classic.file_stem(), "T13cdsfA411P");
        let short = DocId::parse_law("gk-rf-chast1/razdel-iii").unwrap();
        assert_eq!(short.file_stem(), "gk-rf-chast1__razdel-iii");
        let id = format!("{}/{}/statia-1", "a".repeat(100), "b".repeat(100));
        let stem = DocId::parse_law(&id).unwrap().file_stem();
        assert_eq!(stem.len(), 60 + 2 + 40 + 1 + 8);
        assert!(stem.starts_with(&"a".repeat(60)));
        assert!(stem.contains(&format!("--{}__statia-1-", "b".repeat(30))));
        assert!(
            stem.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        );
        // Хэш различает пути с одинаковыми началом и концом.
        let other = format!("{}c/{}/statia-1", "a".repeat(99), "b".repeat(100));
        let other_stem = DocId::parse_law(&other).unwrap().file_stem();
        assert_eq!(other_stem[..103], stem[..103]);
        assert_ne!(other_stem, stem);
        assert_eq!(fnv1a32(b""), 0x811c_9dc5);
        assert_eq!(fnv1a32(b"a"), 0xe40c_292c);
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
