//! Акт как ресурс MCP: `sudact://act/{section}/{doc_id}`.
//!
//! - `resources/templates/list` — один шаблон (если включена группа core);
//! - `resources/list` акты не перечисляет: их миллионы, адрес строится по
//!   выдаче;
//! - `resources/read` — акт целиком в Markdown (`text/markdown`), его строит
//!   [`act_markdown`](crate::services::markdown::act_markdown);
//! - ответ `sudact_get_decision`, в котором не весь текст акта, несёт блок
//!   `resource_link` на этот ресурс.
//!
//! Адрес разбирается строго: чужая схема, неизвестный раздел, лишние или
//! пустые сегменты — «ресурса нет»; раздел верный, а `doc_id` не по шаблону —
//! ошибка параметров. У законодательства `doc_id` — путь акта с косыми
//! (`sudact://act/law/gk-rf-chast1/razdel-iii/…/statia-330`): остаток адреса
//! после раздела — путь целиком; `%2F` (так клиент раскрывает `{doc_id}` по
//! RFC 6570) читается как `/`, косая в конце отбрасывается.

use rmcp::ErrorData as McpError;
use rmcp::model::{Resource, ResourceTemplate};

use crate::domain::{DocId, Section};

/// Начало адреса ресурса акта.
pub const ACT_URI_PREFIX: &str = "sudact://act/";

/// Шаблон адреса для `resources/templates/list`.
pub const ACT_URI_TEMPLATE: &str = "sudact://act/{section}/{doc_id}";

/// Тип содержимого ресурса.
pub const ACT_MIME: &str = "text/markdown";

/// Адрес ресурса акта.
pub fn act_uri(section: Section, doc_id: &DocId) -> String {
    format!("{ACT_URI_PREFIX}{}/{}", section.as_str(), doc_id.as_str())
}

/// Шаблон ресурса акта.
pub fn template() -> ResourceTemplate {
    ResourceTemplate::new(ACT_URI_TEMPLATE, "sudact-act")
        .with_title("Акт sudact целиком")
        .with_description(
            "Акт целиком в Markdown: реквизиты из шапки с цитатами, шапка, описательная и \
             резолютивная части, документы дела. section — regular, magistrate, arbitral, vsrf \
             или law; doc_id — из выдачи или ссылки на акт. У law doc_id — путь с косыми \
             (gk-rf-chast1/…/statia-330), в документе — текст, навигация и полное оглавление.",
        )
        .with_mime_type(ACT_MIME)
}

/// Блок `resource_link` на акт целиком; у законодательства — на узел:
/// его текст, навигацию и полное оглавление.
pub fn link(section: Section, doc_id: &DocId) -> Resource {
    if section == Section::Law {
        // У главы, раздела и кодекса в ресурсе не тексты статей, а оглавление.
        return Resource::new(
            act_uri(section, doc_id),
            format!("Узел законодательства {doc_id}: текст, навигация, полное оглавление"),
        )
        .with_description(
            "Текст этого узла (у главы и раздела — заголовок, у кодекса — вводные строки; \
             тексты статей — на их страницах), путь в акте, соседние узлы, полное оглавление \
             со ссылками.",
        )
        .with_mime_type(ACT_MIME);
    }
    Resource::new(
        act_uri(section, doc_id),
        format!("Полный текст акта {doc_id}"),
    )
    .with_description("Акт целиком в Markdown: реквизиты, шапка, мотивировка, резолютив.")
    .with_mime_type(ACT_MIME)
}

/// Разбирает адрес ресурса акта.
///
/// `None` — адрес не из `sudact://act/` или не того вида (ресурса нет);
/// `Some(Err)` — раздел верный, но `doc_id` не по шаблону.
pub fn parse_act_uri(uri: &str) -> Option<Result<(Section, DocId), McpError>> {
    let rest = uri.strip_prefix(ACT_URI_PREFIX)?;
    let (section, id) = rest.split_once('/')?;
    let section = Section::ALL.into_iter().find(|s| s.as_str() == section)?;
    if section == Section::Law {
        return parse_law_rest(id);
    }
    if id.is_empty() || id.contains(['/', '?', '#']) {
        return None;
    }
    Some(match DocId::parse(id).filter(|d| d.as_str() == id) {
        Some(d) => Ok((section, d)),
        None => Err(McpError::invalid_params(
            "некорректный doc_id в адресе ресурса: ожидается 6–32 латинских букв и цифр",
            None,
        )),
    })
}

/// Путь акта законодательства из остатка адреса: `%2F` — косая, одна косая
/// в конце отбрасывается; путь должен разбираться без изменений.
fn parse_law_rest(rest: &str) -> Option<Result<(Section, DocId), McpError>> {
    if rest.contains(['?', '#']) {
        return None;
    }
    let decoded = rest.replace("%2F", "/").replace("%2f", "/");
    let path = decoded.strip_suffix('/').unwrap_or(&decoded);
    if path.is_empty() {
        return None;
    }
    Some(
        match DocId::parse_law(path).filter(|d| d.as_str() == path) {
            Some(d) => Ok((Section::Law, d)),
            None if ["doc", "print"].contains(&path.split('/').next().unwrap_or_default()) => {
                Err(McpError::invalid_params(
                    "ссылки /law/doc/ID/ в адресе ресурса не поддерживаются: возьмите путь акта из выдачи sudact_search scope=law",
                    None,
                ))
            }
            None => Err(McpError::invalid_params(
                "некорректный путь акта законодательства в адресе ресурса: ожидаются строчные латинские буквы, цифры, «.», «_», «-», сегменты через /",
                None,
            )),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_roundtrip() {
        let id = DocId::parse("T13cdsfA411P").unwrap();
        let uri = act_uri(Section::Regular, &id);
        assert_eq!(uri, "sudact://act/regular/T13cdsfA411P");
        let (s, d) = parse_act_uri(&uri).unwrap().unwrap();
        assert_eq!((s, d), (Section::Regular, id.clone()));
        let law = DocId::parse_law("gk-rf-chast1").unwrap();
        for s in Section::ALL {
            let id = if s == Section::Law { &law } else { &id };
            let (got, _) = parse_act_uri(&act_uri(s, id)).unwrap().unwrap();
            assert_eq!(got, s);
        }
        let l = link(Section::Arbitral, &id);
        assert_eq!(l.uri, "sudact://act/arbitral/T13cdsfA411P");
        assert_eq!(l.name, "Полный текст акта T13cdsfA411P");
        assert_eq!(l.mime_type.as_deref(), Some("text/markdown"));
        let t = template();
        assert_eq!(t.uri_template, ACT_URI_TEMPLATE);
    }

    #[test]
    fn foreign_and_malformed_uris() {
        for uri in [
            "skill://sudact-stats/SKILL.md",
            "file:///etc/passwd",
            "sudact://act/",
            "sudact://act/regular",
            "sudact://act/regular/",
            "sudact://act/moon/T13cdsfA411P",
            "sudact://act/Regular/T13cdsfA411P",
            "sudact://act/regular/T13cdsfA411P/",
            "sudact://act/regular/T13cdsfA411P/extra",
            "sudact://act/regular/T13cdsfA411P?x=1",
            "sudact://judge/regular/T13cdsfA411P",
            "https://sudact.ru/regular/doc/T13cdsfA411P/",
        ] {
            assert!(parse_act_uri(uri).is_none(), "{uri}");
        }
        for uri in [
            "sudact://act/regular/abc",
            "sudact://act/regular/T13cdsfA411P%20",
            "sudact://act/regular/ T13cdsfA411P",
            "sudact://act/regular/Т13кириллица",
            "sudact://act/arbitral/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ] {
            assert!(
                matches!(parse_act_uri(uri), Some(Err(_))),
                "{uri}: ожидалась ошибка параметров"
            );
        }
    }

    #[test]
    fn law_uris() {
        let path = "gk-rf-chast1/razdel-iii/podrazdel-1_1/glava-23/ss-2_3/statia-330";
        let id = DocId::parse_law(path).unwrap();
        let uri = act_uri(Section::Law, &id);
        assert_eq!(uri, format!("sudact://act/law/{path}"));
        for u in [
            uri.clone(),
            format!("{uri}/"),
            format!("sudact://act/law/{}", path.replace('/', "%2F")),
            format!("sudact://act/law/{}%2f", path.replace('/', "%2f")),
        ] {
            assert_eq!(
                parse_act_uri(&u).unwrap().unwrap(),
                (Section::Law, id.clone()),
                "{u}"
            );
        }
        let l = link(Section::Law, &id);
        assert_eq!(l.uri, uri);
        assert!(l.name.contains(path));
        for u in [
            "sudact://act/law/",
            "sudact://act/law",
            "sudact://act/law/gk-rf-chast1?x=1",
            "sudact://act/law/gk-rf-chast1#a",
        ] {
            assert!(parse_act_uri(u).is_none(), "{u}");
        }
        for u in [
            "sudact://act/law/doc/Jqlk9EXMNfm1",
            "sudact://act/law/GK-RF",
            "sudact://act/law/a//b",
            "sudact://act/law//gk-rf-chast1",
            "sudact://act/law/gk-rf-chast1//",
            "sudact://act/law/gk%20rf",
            "sudact://act/law/T13cdsfA411P",
        ] {
            assert!(matches!(parse_act_uri(u), Some(Err(_))), "{u}");
        }
    }
}
