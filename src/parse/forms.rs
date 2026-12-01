//! Форма поиска на странице раздела: справочники фильтров (для `build-dicts`)
//! и признак ленты свежих актов вместо выдачи.

use std::sync::LazyLock;

use scraper::{ElementRef, Html, Selector};

use super::ParseError;
use super::results::{landing_feed, sel};
use super::text::collapse_ws;
use crate::domain::{DictEntry, FilterKind, Section, SectionDicts};

static SELECT: LazyLock<Selector> = LazyLock::new(|| sel("select[name]"));
static OPTION: LazyLock<Selector> = LazyLock::new(|| sel("option"));

/// Справочники раздела с формы поиска: `{раздел}-area` (у арбитража — `arbitral-region`)
/// → регионы (округа), `{раздел}-workflow_stage` → инстанции. Пустой вариант «Все»
/// пропускается. Если раздел поддерживает фильтр, а списка на странице нет или он
/// пуст, — [`ParseError`]: справочник нельзя молча обнулить.
pub fn parse_form_dicts(section: Section, html: &str) -> Result<SectionDicts, ParseError> {
    let doc = Html::parse_document(html);
    let root = doc.root_element();
    Ok(SectionDicts {
        area: read_select(root, section, FilterKind::Area)?,
        instance: read_select(root, section, FilterKind::Instance)?,
    })
}

fn read_select(
    root: ElementRef<'_>,
    section: Section,
    filter: FilterKind,
) -> Result<Vec<DictEntry>, ParseError> {
    let name = section.param_name(filter);
    let required = section.supports(filter);
    let Some(select) = root
        .select(&SELECT)
        .find(|s| s.value().attr("name") == Some(name.as_str()))
    else {
        return if required {
            Err(ParseError::new(format!(
                "на странице раздела нет списка {name}"
            )))
        } else {
            Ok(Vec::new())
        };
    };
    let entries: Vec<DictEntry> = select
        .select(&OPTION)
        .filter_map(|o| {
            let code = o.value().attr("value")?.trim();
            let text = collapse_ws(&o.text().collect::<String>());
            (!code.is_empty() && !text.is_empty()).then(|| DictEntry {
                code: code.to_string(),
                name: text,
            })
        })
        .collect();
    if entries.is_empty() && required {
        return Err(ParseError::new(format!(
            "список {name} на странице раздела пуст"
        )));
    }
    Ok(entries)
}

/// Страница раздела с лентой свежих актов (`ul.results2`) вместо выдачи поиска.
pub fn is_landing_feed(html: &str) -> bool {
    landing_feed(Html::parse_document(html).root_element())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_form() {
        let html = "<select name=\"magistrate-area\"><option value=\"\" selected>Все</option>\
                    <option value=\"3002\">Алтайский  край</option></select>";
        let d = parse_form_dicts(Section::Magistrate, html).unwrap();
        assert_eq!(
            d.area,
            vec![DictEntry {
                code: "3002".into(),
                name: "Алтайский край".into()
            }]
        );
        assert!(d.instance.is_empty());
        // У судов общей юрисдикции обязательны и регион, и инстанция.
        let e = parse_form_dicts(Section::Regular, html).unwrap_err();
        assert!(e.detail.contains("regular-area"));
        let empty = "<select name=\"arbitral-region\"><option value=\"\">Все</option></select>";
        assert!(parse_form_dicts(Section::Arbitral, empty).is_err());
        assert_eq!(
            parse_form_dicts(Section::Vsrf, "").unwrap(),
            SectionDicts::default()
        );
    }
}
