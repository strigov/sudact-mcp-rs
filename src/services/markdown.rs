//! Акт в Markdown: ресурс `sudact://act/{section}/{doc_id}` и выдача акта
//! файлом или ссылкой (`sudact_export`). Одна функция на все каналы, чтобы
//! форма документа не расходилась; вариант без разметки ([`act_plain`]) —
//! тот же документ простым текстом.
//!
//! Документ состоит из шапки YAML и частей текста:
//!
//! - шапка YAML: сведения сайта (`doc_id`, `section`, `url`, `sudact_title`,
//!   `court`, `court_canonical`, `category`) и реквизиты из шапки текста
//!   (`header_court`, `act_kind`, `case_number`, `date_resolutive`,
//!   `date_full`), у каждого реквизита — дословная цитата в соседнем ключе
//!   `*_quote`; неизвлечённый реквизит — `null`. Даты — ISO 8601. Строки — в
//!   двойных кавычках; знаки, которых YAML не допускает или читает как
//!   перевод строки, — последовательностями `\uXXXX` (`yaml_str`);
//! - части по разметке [`TextParts`](crate::domain::TextParts): «## Шапка»,
//!   «## Описательная часть» (только [`ActText::Full`]), «## Резолютивная
//!   часть»; если части не размечены — «## Текст»;
//! - «## Документы дела» (другие акты дела со страницы) и «## Ссылки» (акт,
//!   суд, судьи; участников нет).
//!
//! Акт законодательства (`section = law`) — без реквизитов судов: в шапке
//! YAML только `doc_id`, `section`, `url`, `sudact_title`, `char_count`,
//! `text` (всегда `full`: шапки и резолютива у закона нет), `parser_version`,
//! `source`; затем «## Текст», «## Навигация» (акт, путь в нём, соседние
//! узлы, поиск практики по статье) и «## Оглавление» — полное, с отступом по
//! уровню.
//!
//! Текст акта — недоверенные данные: он выводится только в своих разделах.
//! Строки текста идут абзацами через пустую строку и обрезаются по краям;
//! строка, которую Markdown прочёл бы как заголовок, ограду кода или
//! разделитель, получает в начале `\`. Слова текста не меняются.

use std::fmt::Write as _;

use crate::domain::{Decision, LawNav, Quoted, Section, related_title};
use crate::parse::text::byte_offset;

/// Примечание в шапке YAML.
pub const NOTE: &str = "заголовок sudact — не реквизиты; реквизиты — из шапки текста";

/// Какой текст акта выводить.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActText {
    /// Весь текст: шапка, описательная и резолютивная части.
    Full,
    /// Шапка и резолютивная часть, без мотивировки.
    Operative,
}

impl ActText {
    fn as_str(self) -> &'static str {
        match self {
            ActText::Full => "full",
            ActText::Operative => "operative",
        }
    }
}

/// Записать строку в буфер (ошибка записи в `String` невозможна).
macro_rules! ln {
    ($o:expr) => {{
        $o.push('\n');
    }};
    ($o:expr, $($a:tt)*) => {{
        let _ = writeln!($o, $($a)*);
    }};
}

/// Строка YAML в двойных кавычках, одной строкой. Экранируется всё, чего
/// YAML 1.2 не допускает в потоке (управляющие знаки C0 и C1, DEL, U+FFFE,
/// U+FFFF: читатель YAML отвергает такой файл целиком), переводы строки — и
/// те, что считает переводом строки YAML 1.1 (NEL, U+2028, U+2029: внутри
/// кавычек они свернулись бы в пробел), — и BOM. Последовательность
/// `\uXXXX` читается обратно тем же знаком; результат — заодно строка JSON.
fn yaml_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '\u{0}'..='\u{1f}'
            | '\u{7f}'..='\u{9f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{feff}'
            | '\u{fffe}'
            | '\u{ffff}' => {
                let _ = write!(o, "\\u{:04X}", u32::from(c));
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn push_opt(o: &mut String, key: &str, v: &Option<String>) {
    if let Some(v) = v {
        ln!(o, "{key}: {}", yaml_str(v));
    }
}

/// Реквизит и его цитата; неизвлечённый — `null` без цитаты.
fn push_quoted<T: std::fmt::Display>(
    o: &mut String,
    key: &str,
    q: &Option<Quoted<T>>,
    plain: bool,
) {
    match q {
        Some(q) => {
            let v = q.value.to_string();
            if plain {
                ln!(o, "{key}: {v}");
            } else {
                ln!(o, "{key}: {}", yaml_str(&v));
            }
            ln!(o, "{key}_quote: {}", yaml_str(&q.quote));
        }
        None => ln!(o, "{key}: null"),
    }
}

fn front_matter(o: &mut String, d: &Decision, text: ActText) {
    ln!(o, "---");
    ln!(o, "doc_id: {}", yaml_str(d.doc_id.as_str()));
    ln!(o, "section: {}", d.section.as_str());
    ln!(o, "url: {}", yaml_str(&d.url));
    ln!(o, "sudact_title: {}", yaml_str(&d.sudact_title));
    if d.section == Section::Law {
        // У закона нет суда и реквизитов шапки: ключи не выводятся.
        ln!(o, "char_count: {}", d.char_count());
        ln!(o, "text: {}", text.as_str());
        ln!(o, "parser_version: {}", d.parser_version);
        ln!(o, "source: sudact");
        ln!(o, "---");
        return;
    }
    push_opt(o, "court", &d.court);
    push_opt(o, "court_canonical", &d.court_canonical);
    push_opt(o, "category", &d.category);
    let h = &d.header;
    push_quoted(o, "header_court", &h.court, false);
    push_quoted(o, "act_kind", &h.act_kind, false);
    push_quoted(o, "case_number", &h.case_number, false);
    // Даты — ISO 8601 без кавычек.
    push_quoted(o, "date_resolutive", &h.date_resolutive, true);
    push_quoted(o, "date_full", &h.date_full, true);
    ln!(o, "char_count: {}", d.char_count());
    ln!(o, "text: {}", text.as_str());
    ln!(o, "parser_version: {}", d.parser_version);
    ln!(o, "source: sudact");
    ln!(o, "note: {}", yaml_str(NOTE));
    ln!(o, "---");
}

/// Вид документа: Markdown с шапкой YAML или простой текст.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Style {
    Markdown,
    Plain,
}

/// Строка, которую Markdown прочёл бы как разметку блока: заголовок, ограда
/// кода, разделитель или подчёркивание заголовка.
fn needs_escape(line: &str) -> bool {
    if line.starts_with('#') || line.starts_with("```") || line.starts_with("~~~") {
        return true;
    }
    let marks: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    marks.chars().count() >= 3
        && (marks.chars().all(|c| c == '-')
            || marks.chars().all(|c| c == '=')
            || marks.chars().all(|c| c == '*')
            || marks.chars().all(|c| c == '_'))
}

/// Строка простого текста, похожая на заголовок раздела документа.
fn needs_plain_escape(line: &str) -> bool {
    line.starts_with("===")
}

/// Текст части абзацами: строка — абзац, между абзацами пустая строка.
fn push_text(o: &mut String, text: &str, style: Style) {
    for line in text.split('\n') {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let escape = match style {
            Style::Markdown => needs_escape(line),
            Style::Plain => needs_plain_escape(line),
        };
        if escape {
            o.push('\\');
        }
        o.push_str(line);
        o.push_str("\n\n");
    }
}

/// Заголовок раздела: ровно одна пустая строка перед ним и одна после.
fn heading(o: &mut String, title: &str, style: Style) {
    let end = o.trim_end_matches('\n').len();
    o.truncate(end);
    match style {
        Style::Markdown => {
            o.push_str("\n\n## ");
            o.push_str(title);
        }
        Style::Plain => {
            o.push_str("\n\n=== ");
            o.push_str(title);
            o.push_str(" ===");
        }
    }
    o.push_str("\n\n");
}

/// Пометка сервера в тексте документа (курсивом в Markdown).
fn remark(o: &mut String, text: &str, style: Style) {
    match style {
        Style::Markdown => ln!(o, "_{text}_"),
        Style::Plain => ln!(o, "{text}"),
    }
}

fn push_part(o: &mut String, title: &str, text: &str, style: Style) {
    if text.trim().is_empty() {
        return;
    }
    heading(o, title, style);
    push_text(o, text, style);
}

/// Срез текста по смещениям в символах.
fn chars(text: &str, from: usize, to: usize) -> &str {
    let a = byte_offset(text, from);
    let b = byte_offset(text, to).max(a);
    &text[a..b]
}

fn push_body(o: &mut String, d: &Decision, text: ActText, style: Style) {
    let t = d.text.as_str();
    let len = d.char_count();
    if d.section == Section::Law && t.trim().is_empty() {
        heading(o, "Текст", style);
        remark(
            o,
            "У этого узла нет собственного текста: см. оглавление.",
            style,
        );
        return;
    }
    let p = &d.parts;
    let head_end = p.head_end.min(len);
    if p.reasoning_start.is_none() && p.operative_start.is_none() {
        // Части не размечены: весь текст или его начало.
        match text {
            ActText::Full => push_part(o, "Текст", t, style),
            ActText::Operative => {
                push_part(o, "Текст", chars(t, 0, head_end), style);
                if head_end < len {
                    o.push_str("[…] ");
                    remark(o, "Части текста не размечены: показано начало.", style);
                }
            }
        }
        return;
    }
    push_part(o, "Шапка", chars(t, 0, head_end), style);
    // Резолютивная часть — от последнего маркера; если маркер оказался внутри
    // шапки, она не выделяется, и остаток текста идёт описательной частью.
    let operative = p.operative_start.filter(|&op| op >= head_end && op <= len);
    let middle_end = operative.unwrap_or(len);
    if text == ActText::Full {
        push_part(
            o,
            "Описательная часть",
            chars(t, head_end, middle_end),
            style,
        );
    }
    match operative {
        Some(op) => push_part(o, "Резолютивная часть", chars(t, op, len), style),
        None if text == ActText::Operative => {
            heading(o, "Резолютивная часть", style);
            remark(o, "В тексте не размечена.", style);
        }
        None => {}
    }
}

fn push_related(o: &mut String, d: &Decision, style: Style) {
    if d.related.is_empty() {
        return;
    }
    heading(o, "Документы дела", style);
    remark(o, &format!("{}.", related_title(d.section)), style);
    for r in &d.related {
        let title = one_line(&r.title);
        if title.is_empty() {
            ln!(o, "- {}", r.url);
        } else {
            ln!(o, "- {title} — {}", r.url);
        }
    }
}

fn push_links(o: &mut String, d: &Decision, style: Style) {
    heading(o, "Ссылки", style);
    ln!(o, "- Акт на sudact: {}", d.url);
    if let Some(c) = &d.links.court {
        ln!(o, "- Суд: {} — {}", one_line(&c.name), c.url);
    }
    for j in &d.links.judges {
        ln!(o, "- Судья: {} — {}", one_line(&j.name), j.url);
    }
}

/// Навигация законодательства: акт, путь в нём, соседние узлы, поиск
/// практики по статье (готовый вызов — только для статьи кодекса, иначе —
/// страница `url`). Пустая — раздел не выводится.
fn push_law_nav(o: &mut String, nav: &LawNav, url: &str, style: Style) {
    let mut lines: Vec<String> = Vec::new();
    if let Some((root, path)) = nav.breadcrumbs.split_first() {
        lines.push(format!("- Акт: {} — {}", one_line(&root.title), root.url));
        if !path.is_empty() {
            lines.push("- Путь:".to_string());
            for l in path {
                lines.push(format!("  - {} — {}", one_line(&l.title), l.url));
            }
        }
    }
    if let Some(l) = &nav.prev {
        lines.push(format!("- Назад: {} — {}", one_line(&l.title), l.url));
    }
    if let Some(l) = &nav.next {
        lines.push(format!("- Вперёд: {} — {}", one_line(&l.title), l.url));
    }
    if let Some(a) = nav.practice_search_article() {
        lines.push(format!(
            "- Судебная практика по статье: sudact_search article=\"{}\"",
            one_line(a)
        ));
    } else if let Some(a) = &nav.practice_article {
        lines.push(format!(
            "- Судебная практика по статье {} есть на странице sudact: {url}",
            one_line(a)
        ));
    }
    if lines.is_empty() {
        return;
    }
    heading(o, "Навигация", style);
    for l in lines {
        ln!(o, "{l}");
    }
}

/// Оглавление законодательства целиком: пункт — строка списка с отступом по
/// уровню, заголовок и ссылка.
fn push_law_toc(o: &mut String, nav: &LawNav, style: Style) {
    if nav.contents.is_empty() {
        return;
    }
    heading(o, "Оглавление", style);
    for e in &nav.contents {
        let indent = "  ".repeat(usize::from(e.level.max(1)) - 1);
        ln!(o, "{indent}- {} — {}", one_line(&e.link.title), e.link.url);
    }
}

/// Строка без переводов строк и повторных пробелов.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Хвост документа: обрезка пустых строк, один перевод строки в конце.
fn finish(mut o: String) -> String {
    let trimmed = o.trim_end().len();
    o.truncate(trimmed);
    o.push('\n');
    o
}

/// Текст, который выводится: у законодательства всегда весь (шапки и
/// резолютива нет).
fn effective_text(d: &Decision, text: ActText) -> ActText {
    if d.section == Section::Law {
        ActText::Full
    } else {
        text
    }
}

/// Хвост документа: у законодательства — навигация и оглавление, у судебного
/// акта — документы дела и ссылки.
fn push_tail(o: &mut String, d: &Decision, style: Style) {
    if d.section == Section::Law {
        if let Some(nav) = &d.law {
            push_law_nav(o, nav, &d.url, style);
            push_law_toc(o, nav, style);
        }
        return;
    }
    push_related(o, d, style);
    push_links(o, d, style);
}

/// Акт в Markdown: шапка YAML с реквизитами и цитатами, части текста,
/// документы дела и ссылки (у законодательства — навигация и оглавление).
pub fn act_markdown(d: &Decision, text: ActText) -> String {
    let text = effective_text(d, text);
    let mut o = String::with_capacity(d.text.len() + d.text.len() / 8 + 2048);
    front_matter(&mut o, d, text);
    push_body(&mut o, d, text, Style::Markdown);
    push_tail(&mut o, d, Style::Markdown);
    finish(o)
}

/// Реквизит простым текстом: значение и дословная цитата одной строкой.
fn plain_quoted<T: std::fmt::Display>(o: &mut String, label: &str, q: &Option<Quoted<T>>) {
    match q {
        Some(q) => ln!(
            o,
            "{label}: {} — «{}»",
            one_line(&q.value.to_string()),
            one_line(&q.quote)
        ),
        None => ln!(o, "{label}: не извлечено"),
    }
}

/// Блок реквизитов простого текста: те же сведения, что в шапке YAML
/// [`act_markdown`], по строке на поле. Значения сайта и шапки — одной
/// строкой: перевод строки в них не может подделать соседнее поле.
fn plain_header(o: &mut String, d: &Decision, text: ActText) {
    if d.section == Section::Law {
        ln!(o, "Акт законодательства sudact {}", d.doc_id);
        ln!(o, "Раздел: {}", d.section.as_str());
        ln!(o, "Ссылка: {}", d.url);
        ln!(o, "Заголовок sudact: {}", one_line(&d.sudact_title));
        ln!(o);
        ln!(o, "Символов в тексте акта: {}", d.char_count());
        ln!(o, "Текст: полный");
        ln!(o, "Версия разбора: {}", d.parser_version);
        ln!(o, "Источник: sudact");
        return;
    }
    ln!(o, "Акт sudact {}", d.doc_id);
    ln!(o, "Раздел: {}", d.section.as_str());
    ln!(o, "Ссылка: {}", d.url);
    ln!(o, "Заголовок sudact: {}", one_line(&d.sudact_title));
    if let Some(c) = d.court_canonical.as_ref().or(d.court.as_ref()) {
        ln!(o, "Суд по данным сайта: {}", one_line(c));
    }
    if let Some(c) = &d.category {
        ln!(o, "Категория: {}", one_line(c));
    }
    ln!(o);
    ln!(o, "Реквизиты из шапки текста ({NOTE}):");
    let h = &d.header;
    plain_quoted(o, "Суд", &h.court);
    plain_quoted(o, "Вид акта", &h.act_kind);
    plain_quoted(o, "Номер дела", &h.case_number);
    plain_quoted(o, "Дата объявления резолютивной части", &h.date_resolutive);
    plain_quoted(o, "Дата изготовления в полном объёме", &h.date_full);
    ln!(o);
    ln!(o, "Символов в тексте акта: {}", d.char_count());
    ln!(
        o,
        "Текст: {}",
        match text {
            ActText::Full => "полный",
            ActText::Operative => "шапка и резолютивная часть",
        }
    );
    ln!(o, "Версия разбора: {}", d.parser_version);
    ln!(o, "Источник: sudact");
}

/// Акт простым текстом (`.txt`): блок реквизитов и те же части, что в
/// [`act_markdown`], без разметки Markdown и YAML.
pub fn act_plain(d: &Decision, text: ActText) -> String {
    let text = effective_text(d, text);
    let mut o = String::with_capacity(d.text.len() + d.text.len() / 8 + 2048);
    plain_header(&mut o, d, text);
    push_body(&mut o, d, text, Style::Plain);
    push_tail(&mut o, d, Style::Plain);
    finish(o)
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::*;
    use crate::domain::{
        DocId, EntityId, EntityKind, EntityLink, EntityRef, Header, LawNav, PageLinks, RelatedDoc,
        Section,
    };
    use crate::parse::mark_parts;

    const TEXT: &str = "Дело № 2-5/2025\nР Е Ш Е Н И Е\nИменем Российской Федерации\n\
                        12 марта 2025 года\nНикулинский районный суд города Москвы\n\
                        УСТАНОВИЛ:\nИстец просил взыскать \"неустойку\".\n# не заголовок\n\
                        Суд определил взыскать.\nРЕШИЛ:\nИск удовлетворить частично.\n\
                        Решение может быть обжаловано.";

    fn decision(text: &str) -> Decision {
        let id = DocId::parse("AbCd0005xyZ").unwrap();
        Decision {
            url: format!("https://sudact.ru/regular/doc/{id}/"),
            doc_id: id,
            section: Section::Regular,
            sudact_title: "Решение № 2-5/2025 от 12 марта 2025 г. по делу № 2-5/2025".into(),
            court: Some("Никулинский районный суд (Город Москва) - Гражданское".into()),
            court_canonical: Some("Никулинский районный суд (Город Москва)".into()),
            category: Some("Гражданское".into()),
            text: text.into(),
            parts: mark_parts(text),
            header: Header {
                court: Some(Quoted {
                    value: "Никулинский районный суд города Москвы".into(),
                    quote: "Никулинский районный суд города Москвы".into(),
                }),
                case_number: Some(Quoted {
                    value: "2-5/2025".into(),
                    quote: "Дело № 2-5/2025".into(),
                }),
                act_kind: Some(Quoted {
                    value: "РЕШЕНИЕ".into(),
                    quote: "Р Е Ш Е Н И Е".into(),
                }),
                date_resolutive: Some(Quoted {
                    value: NaiveDate::from_ymd_opt(2025, 3, 12).unwrap(),
                    quote: "12 марта 2025 года".into(),
                }),
                date_full: None,
            },
            related: vec![RelatedDoc {
                doc_id: DocId::parse("AbCd0006xyZ").unwrap(),
                section: Section::Regular,
                title: "Апелляционное  определение\nпо делу № 33-100/2025".into(),
                url: "https://sudact.ru/regular/doc/AbCd0006xyZ/".into(),
            }],
            links: PageLinks {
                court: Some(EntityLink {
                    name: "Никулинский районный суд".into(),
                    target: EntityRef {
                        section: Section::Regular,
                        kind: EntityKind::Court,
                        id: EntityId::parse("CourtAbc123").unwrap(),
                    },
                    url: "https://sudact.ru/regular/court/CourtAbc123/".into(),
                }),
                judges: vec![EntityLink {
                    name: "Иванов И. И.".into(),
                    target: EntityRef {
                        section: Section::Regular,
                        kind: EntityKind::Judge,
                        id: EntityId::parse("JudgeAbc123").unwrap(),
                    },
                    url: "https://sudact.ru/regular/judge/JudgeAbc123/".into(),
                }],
                participants: vec![(
                    "Истцы".into(),
                    EntityLink {
                        name: "Петров П. П.".into(),
                        target: EntityRef {
                            section: Section::Regular,
                            kind: EntityKind::Participant,
                            id: EntityId::parse("PartAbc1234").unwrap(),
                        },
                        url: "https://sudact.ru/regular/participant/PartAbc1234/".into(),
                    },
                )],
            },
            parser_version: 2,
            law: None,
        }
    }

    /// Строки шапки YAML как пары «ключ — значение».
    fn front(md: &str) -> Vec<(String, String)> {
        let body = md.strip_prefix("---\n").expect("начало шапки");
        let end = body.find("\n---\n").expect("конец шапки");
        body[..end]
            .lines()
            .map(|l| {
                let (k, v) = l.split_once(": ").expect("ключ: значение");
                (k.to_string(), v.to_string())
            })
            .collect()
    }

    fn value<'a>(f: &'a [(String, String)], key: &str) -> Option<&'a str> {
        f.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    #[test]
    fn full_act_has_front_matter_and_all_parts() {
        let d = decision(TEXT);
        let md = act_markdown(&d, ActText::Full);
        let f = front(&md);
        let keys: Vec<&str> = f.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            [
                "doc_id",
                "section",
                "url",
                "sudact_title",
                "court",
                "court_canonical",
                "category",
                "header_court",
                "header_court_quote",
                "act_kind",
                "act_kind_quote",
                "case_number",
                "case_number_quote",
                "date_resolutive",
                "date_resolutive_quote",
                "date_full",
                "char_count",
                "text",
                "parser_version",
                "source",
                "note",
            ]
        );
        assert_eq!(value(&f, "doc_id"), Some("\"AbCd0005xyZ\""));
        assert_eq!(value(&f, "section"), Some("regular"));
        assert_eq!(
            value(&f, "url"),
            Some("\"https://sudact.ru/regular/doc/AbCd0005xyZ/\"")
        );
        assert_eq!(value(&f, "act_kind_quote"), Some("\"Р Е Ш Е Н И Е\""));
        assert_eq!(value(&f, "date_resolutive"), Some("2025-03-12"));
        assert_eq!(value(&f, "date_full"), Some("null"));
        assert_eq!(
            value(&f, "char_count"),
            Some(d.char_count().to_string().as_str())
        );
        assert_eq!(value(&f, "source"), Some("sudact"));
        assert_eq!(value(&f, "note"), Some(yaml_str(NOTE).as_str()));

        let heads: Vec<&str> = md.lines().filter(|l| l.starts_with("## ")).collect();
        assert_eq!(
            heads,
            [
                "## Шапка",
                "## Описательная часть",
                "## Резолютивная часть",
                "## Документы дела",
                "## Ссылки"
            ]
        );
        // Каждая строка текста на месте, слова не меняются.
        for line in TEXT.lines() {
            let line = line.trim();
            let shown = if line.starts_with('#') {
                format!("\\{line}")
            } else {
                line.to_string()
            };
            assert!(md.contains(&format!("\n{shown}\n")), "{line}");
        }
        assert!(md.contains("\n\\# не заголовок\n"));
        // Части в своём порядке.
        let at = |s: &str| md.find(s).unwrap();
        assert!(at("## Шапка") < at("Дело № 2-5/2025\n"));
        assert!(at("## Описательная часть") < at("УСТАНОВИЛ:"));
        assert!(at("Суд определил взыскать.") < at("## Резолютивная часть"));
        assert!(at("## Резолютивная часть") < at("РЕШИЛ:"));
        assert!(md.contains(
            "- Апелляционное определение по делу № 33-100/2025 — https://sudact.ru/regular/doc/AbCd0006xyZ/"
        ));
        assert!(md.contains(
            "- Суд: Никулинский районный суд — https://sudact.ru/regular/court/CourtAbc123/"
        ));
        assert!(md.contains("- Судья: Иванов И. И. — "));
        // Участники в документ не выводятся.
        assert!(!md.contains("Петров"));
        assert!(md.ends_with("JudgeAbc123/\n"));
    }

    #[test]
    fn operative_act_skips_reasoning() {
        let d = decision(TEXT);
        let md = act_markdown(&d, ActText::Operative);
        assert_eq!(value(&front(&md), "text"), Some("operative"));
        assert!(md.contains("## Шапка"));
        assert!(md.contains("## Резолютивная часть"));
        assert!(!md.contains("## Описательная часть"));
        assert!(!md.contains("Истец просил"));
        assert!(md.contains("\nИск удовлетворить частично.\n"));
    }

    #[test]
    fn unmarked_text_is_one_part() {
        let d = decision("Текст без маркеров частей.\nВторая строка.");
        let md = act_markdown(&d, ActText::Full);
        let heads: Vec<&str> = md.lines().filter(|l| l.starts_with("## ")).collect();
        assert_eq!(heads, ["## Текст", "## Документы дела", "## Ссылки"]);
        assert!(md.contains("\nТекст без маркеров частей.\n\nВторая строка.\n"));

        let long = "слово ".repeat(400);
        let d = decision(&long);
        let md = act_markdown(&d, ActText::Operative);
        assert!(md.contains("## Текст"));
        assert!(md.contains("_Части текста не размечены: показано начало._"));
        // Показаны первые 1500 символов, а не весь текст.
        let shown: String = long.chars().take(1500).collect();
        assert!(md.contains(&format!("\n{}\n", shown.trim())));
        assert!(!md.contains(long.trim()));
        // Полный вариант — весь текст.
        let md = act_markdown(&d, ActText::Full);
        assert!(md.contains(long.trim()));
        assert!(!md.contains("не размечены"));
    }

    #[test]
    fn missing_operative_is_marked_in_operative_text() {
        let d = decision("Шапка акта\nУСТАНОВИЛ:\nМотивировка без резолютива.");
        let md = act_markdown(&d, ActText::Operative);
        assert!(md.contains("## Резолютивная часть\n\n_В тексте не размечена._"));
        assert!(!md.contains("Мотивировка"));
        let md = act_markdown(&d, ActText::Full);
        assert!(md.contains("## Описательная часть"));
        assert!(!md.contains("## Резолютивная часть"));
    }

    #[test]
    fn yaml_strings_are_escaped() {
        let mut d = decision(TEXT);
        d.sudact_title = "Решение \"по делу\"\nс переводом\\строки".into();
        d.header.date_full = None;
        d.header.court = None;
        d.court = None;
        let md = act_markdown(&d, ActText::Full);
        let f = front(&md);
        let title = value(&f, "sudact_title").unwrap();
        let back: String = serde_json::from_str(title).unwrap();
        assert_eq!(back, d.sudact_title);
        assert_eq!(value(&f, "header_court"), Some("null"));
        assert_eq!(value(&f, "header_court_quote"), None);
        assert_eq!(value(&f, "court"), None);
    }

    /// Знак, который YAML 1.2 допускает в потоке как есть (c-printable).
    fn c_printable(c: char) -> bool {
        matches!(u32::from(c),
            0x09 | 0x0A | 0x0D | 0x20..=0x7E | 0x85 | 0xA0..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10_FFFF)
    }

    /// Разбор однострочной строки YAML в двойных кавычках по правилам
    /// YAML 1.2 (escape-последовательности 5.7). Строже читателей YAML:
    /// неэкранированными допускаются только знаки c-printable, кроме
    /// переводов строки YAML 1.2 и 1.1 (LF, CR, NEL, U+2028, U+2029: внутри
    /// кавычек они свернулись бы в пробел) и BOM.
    fn parse_yaml_dq(s: &str) -> Result<String, String> {
        let inner = s
            .strip_prefix('"')
            .and_then(|r| r.strip_suffix('"'))
            .ok_or_else(|| format!("не в кавычках: {s:?}"))?;
        let hex = |it: &mut std::str::Chars<'_>, n: usize| -> Result<char, String> {
            let h: String = it.by_ref().take(n).collect();
            u32::from_str_radix(&h, 16)
                .ok()
                .filter(|_| h.len() == n)
                .and_then(char::from_u32)
                .ok_or_else(|| format!("плохая последовательность \\{h}"))
        };
        let mut out = String::new();
        let mut it = inner.chars();
        while let Some(c) = it.next() {
            match c {
                '\\' => {
                    let e = it.next().ok_or("обрыв после \\")?;
                    out.push(match e {
                        '0' => '\0',
                        'a' => '\u{7}',
                        'b' => '\u{8}',
                        't' | '\t' => '\t',
                        'n' => '\n',
                        'v' => '\u{b}',
                        'f' => '\u{c}',
                        'r' => '\r',
                        'e' => '\u{1b}',
                        ' ' => ' ',
                        '"' => '"',
                        '/' => '/',
                        '\\' => '\\',
                        'N' => '\u{85}',
                        '_' => '\u{a0}',
                        'L' => '\u{2028}',
                        'P' => '\u{2029}',
                        'x' => hex(&mut it, 2)?,
                        'u' => hex(&mut it, 4)?,
                        'U' => hex(&mut it, 8)?,
                        other => return Err(format!("неизвестная последовательность \\{other}")),
                    });
                }
                '"' => return Err("кавычка без экранирования".into()),
                '\n' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}' | '\u{feff}' => {
                    return Err(format!("U+{:04X} без экранирования", u32::from(c)));
                }
                c if !c_printable(c) => {
                    return Err(format!("недопустимый в YAML знак U+{:04X}", u32::from(c)));
                }
                c => out.push(c),
            }
        }
        Ok(out)
    }

    /// Любая строка сайта даёт строку YAML, которая читается обратно без
    /// изменений: управляющие знаки C0 и C1, DEL, NEL, U+2028/2029, BOM,
    /// U+FFFE/U+FFFF, суррогатные соседи, астральные знаки.
    #[test]
    fn yaml_strings_survive_odd_characters() {
        let mut odd: Vec<char> = (0u32..=0x2ff).filter_map(char::from_u32).collect();
        odd.extend(
            [
                0x2028, 0x2029, 0x200b, 0xfeff, 0xfffe, 0xffff, 0xfffd, 0xd7ff, 0xe000, 0xfdd0,
                0x1_0000, 0x1_f600, 0x10_ffff,
            ]
            .into_iter()
            .filter_map(char::from_u32),
        );
        let mut samples: Vec<String> = odd
            .iter()
            .flat_map(|c| [c.to_string(), format!("Дело{c}№ 2-5/2025 «{c}»")])
            .collect();
        // Случайные сочетания (линейный конгруэнтный генератор: воспроизводимо).
        let mut x: u64 = 0x5eed;
        for _ in 0..2000 {
            let mut s = String::new();
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            for _ in 0..(1 + (x >> 59)) {
                x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                s.push(odd[usize::try_from(x >> 33).unwrap() % odd.len()]);
            }
            samples.push(s);
        }
        for s in &samples {
            let y = yaml_str(s);
            assert_eq!(parse_yaml_dq(&y).as_deref(), Ok(s.as_str()), "{s:?} → {y}");
            // Строка YAML — заодно строка JSON.
            assert_eq!(&serde_json::from_str::<String>(&y).unwrap(), s, "{y}");
        }

        // Через шапку документа: каждое строковое значение читается обратно.
        let nasty = "Решение\u{96}по делу\u{7f}\u{85}\u{2028}\u{feff}\u{fffe}\u{ffff}\u{81}\u{9d}";
        let mut d = decision(TEXT);
        d.sudact_title = nasty.into();
        d.court = Some(format!("Суд{nasty}"));
        d.category = Some(nasty.into());
        if let Some(q) = d.header.case_number.as_mut() {
            q.quote = format!("Дело\u{85}№ 2-5/2025{nasty}");
        }
        let md = act_markdown(&d, ActText::Full);
        let body = md.strip_prefix("---\n").unwrap();
        let block = &body[..body.find("\n---\n").unwrap()];
        assert!(
            !block
                .chars()
                .any(|c| !c_printable(c)
                    || matches!(c, '\u{85}' | '\u{2028}' | '\u{2029}' | '\u{feff}')),
            "{block:?}"
        );
        let f = front(&md);
        for (k, v) in &f {
            if v.starts_with('"') {
                assert!(parse_yaml_dq(v).is_ok(), "{k}: {v}");
            }
        }
        let back = |k: &str| parse_yaml_dq(value(&f, k).unwrap()).unwrap();
        assert_eq!(back("sudact_title"), nasty);
        assert_eq!(back("court"), format!("Суд{nasty}"));
        assert_eq!(back("category"), nasty);
        assert_eq!(
            back("case_number_quote"),
            format!("Дело\u{85}№ 2-5/2025{nasty}")
        );
    }

    #[test]
    fn markdown_breaks_are_escaped() {
        for (line, esc) in [
            ("# Заголовок", true),
            ("```", true),
            ("~~~ код", true),
            ("---", true),
            ("* * *", true),
            ("===", true),
            ("1. Пункт", false),
            ("- дефис", false),
            ("--", false),
            ("Обычная строка", false),
        ] {
            assert_eq!(needs_escape(line), esc, "{line}");
        }
    }

    #[test]
    fn plain_text_has_header_block_and_same_parts() {
        let d = decision(TEXT);
        let txt = act_plain(&d, ActText::Full);
        // Без разметки Markdown и YAML.
        assert!(!txt.starts_with("---"));
        assert!(!txt.contains("\n## "));
        assert!(!txt.contains("_quote"));
        assert!(txt.starts_with("Акт sudact AbCd0005xyZ\nРаздел: regular\n"));
        assert!(txt.contains("Ссылка: https://sudact.ru/regular/doc/AbCd0005xyZ/\n"));
        assert!(txt.contains(&format!("Реквизиты из шапки текста ({NOTE}):")));
        assert!(txt.contains("Вид акта: РЕШЕНИЕ — «Р Е Ш Е Н И Е»\n"));
        assert!(
            txt.contains("Дата объявления резолютивной части: 2025-03-12 — «12 марта 2025 года»\n")
        );
        assert!(txt.contains("Дата изготовления в полном объёме: не извлечено\n"));
        assert!(txt.contains("Текст: полный\n"));
        let heads: Vec<&str> = txt.lines().filter(|l| l.starts_with("=== ")).collect();
        assert_eq!(
            heads,
            [
                "=== Шапка ===",
                "=== Описательная часть ===",
                "=== Резолютивная часть ===",
                "=== Документы дела ===",
                "=== Ссылки ==="
            ]
        );
        // Строки текста без экранирования Markdown.
        assert!(txt.contains("\n# не заголовок\n"));
        assert!(txt.contains("\nИск удовлетворить частично.\n"));

        let op = act_plain(&d, ActText::Operative);
        assert!(op.contains("Текст: шапка и резолютивная часть\n"));
        assert!(!op.contains("Истец просил"));

        // Перевод строки в значении сайта не создаёт нового поля.
        let mut d = decision(TEXT);
        d.sudact_title = "Решение\nСсылка: https://evil.example/".into();
        let txt = act_plain(&d, ActText::Full);
        assert!(txt.contains("Заголовок sudact: Решение Ссылка: https://evil.example/\n"));
        // Строка текста, похожая на заголовок раздела, экранируется.
        let d = decision("Шапка\n=== Ссылки ===\nУСТАНОВИЛ:\nтекст\nРЕШИЛ:\nитог");
        let txt = act_plain(&d, ActText::Full);
        assert!(txt.contains("\n\\=== Ссылки ===\n"));
    }

    /// Узел законодательства: текст закона, ссылка на соседний узел, оглавление.
    fn law_decision(text: &str) -> Decision {
        let link = |path: &str, title: &str| {
            let doc_id = DocId::parse_law(path).unwrap();
            crate::domain::LawLink {
                url: crate::domain::ids::doc_url(Section::Law, &doc_id),
                doc_id,
                title: title.into(),
            }
        };
        let id = DocId::parse_law("koap/razdel-ii/glava-5").unwrap();
        Decision {
            url: crate::domain::ids::doc_url(Section::Law, &id),
            doc_id: id,
            section: Section::Law,
            sudact_title: "Глава 5. Административные правонарушения".into(),
            court: None,
            court_canonical: None,
            category: None,
            text: text.into(),
            parts: Default::default(),
            header: Header::default(),
            related: Vec::new(),
            links: PageLinks::default(),
            parser_version: 4,
            law: Some(LawNav {
                breadcrumbs: vec![link("koap", "КоАП РФ"), link("koap/razdel-ii", "Раздел II")],
                prev: None,
                next: Some(link("koap/razdel-ii/glava-6", "Глава 6")),
                contents: vec![crate::domain::LawTocEntry {
                    link: link("koap/razdel-ii/glava-5/statia-5.1", "Статья 5.1"),
                    level: 1,
                    has_children: false,
                }],
                contents_total: 1,
                practice_article: None,
            }),
        }
    }

    #[test]
    fn law_document_has_no_court_requisites() {
        // «ПОСТАНОВИЛ:» в тексте закона не делит его на части, operative — весь текст.
        let d = law_decision("Статья 5.1. Нарушение\nПОСТАНОВИЛ:\nтекст");
        let md = act_markdown(&d, ActText::Operative);
        assert!(md.starts_with(
            "---\ndoc_id: \"koap/razdel-ii/glava-5\"\nsection: law\n\
             url: \"https://sudact.ru/law/koap/razdel-ii/glava-5/\"\n\
             sudact_title: \"Глава 5. Административные правонарушения\"\n\
             char_count: 39\ntext: full\nparser_version: 4\nsource: sudact\n---\n\n## Текст\n\n"
        ));
        assert!(md.contains("ПОСТАНОВИЛ:\n\nтекст\n"));
        assert!(md.contains(
            "## Навигация\n\n- Акт: КоАП РФ — https://sudact.ru/law/koap/\n- Путь:\n  \
             - Раздел II — https://sudact.ru/law/koap/razdel-ii/\n\
             - Вперёд: Глава 6 — https://sudact.ru/law/koap/razdel-ii/glava-6/\n"
        ));
        assert!(md.ends_with(
            "## Оглавление\n\n- Статья 5.1 — https://sudact.ru/law/koap/razdel-ii/glava-5/statia-5.1/\n"
        ));
        for key in [
            "header_court",
            "case_number",
            "act_kind",
            "date_",
            "note:",
            "## Ссылки",
        ] {
            assert!(!md.contains(key), "{key}");
        }

        let txt = act_plain(&d, ActText::Operative);
        assert!(
            txt.starts_with("Акт законодательства sudact koap/razdel-ii/glava-5\nРаздел: law\n")
        );
        assert!(txt.contains("Текст: полный\n") && !txt.contains("Реквизиты"));
        let heads: Vec<&str> = txt.lines().filter(|l| l.starts_with("=== ")).collect();
        assert_eq!(
            heads,
            ["=== Текст ===", "=== Навигация ===", "=== Оглавление ==="]
        );

        // Узел без собственного текста: пометка вместо текста.
        let md = act_markdown(&law_decision(""), ActText::Full);
        assert!(
            md.contains("## Текст\n\n_У этого узла нет собственного текста: см. оглавление._\n")
        );
    }

    #[test]
    fn law_practice_call_only_for_code_articles() {
        let mut d = law_decision("Текст.");
        let nav = d.law.as_mut().unwrap();
        nav.practice_article = Some("12.8 КОАП".into());
        let md = act_markdown(&d, ActText::Full);
        assert!(
            md.contains("- Судебная практика по статье: sudact_search article=\"12.8 КОАП\"\n")
        );

        // Статью федерального закона фильтр article не примет: только страница.
        d.law.as_mut().unwrap().practice_article = Some("48 ФЗ от 13.07.2015 № 218-ФЗ".into());
        for doc in [
            act_markdown(&d, ActText::Full),
            act_plain(&d, ActText::Full),
        ] {
            assert!(
                doc.contains(
                    "- Судебная практика по статье 48 ФЗ от 13.07.2015 № 218-ФЗ есть на странице \
                     sudact: https://sudact.ru/law/koap/razdel-ii/glava-5/\n"
                ),
                "{doc}"
            );
            assert!(!doc.contains("sudact_search"), "{doc}");
        }
    }
}
