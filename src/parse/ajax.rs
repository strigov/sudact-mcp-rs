//! Распознавание ответа адреса поиска (architecture.md, 5.3 и 5.4).
//!
//! Главный дефект оригинала — сбой, выглядящий как успех. Поэтому пустая выдача
//! признаётся только по прямому сообщению сайта («Документы не найдены»,
//! `div.prompting3` «не найдено»), а не по отсутствию карточек.

use std::sync::LazyLock;

use regex::Regex;
use scraper::{ElementRef, Html};
use serde_json::Value;

use super::decision::captcha_in_doc;
use super::results::{ResultsList, landing_feed, parse_results_html, results_from_doc};
use super::text::{collapse_ws, fold, short_inline_text};
use crate::domain::{AjaxOutcome, SearchPage, SearchPath, Section, TotalFound};

static TOTAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"найден[оа]?\s+(?P<more>(?:более|свыше)\s+)?(?P<n>\d{1,3}(?: \d{3})+|\d+)\s+документ",
    )
    .expect("regex")
});

/// Строка числа найденного целиком (для страниц, где его ищут среди прочего текста).
static TOTAL_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:найден[оа]?\s+(?:(?:более|свыше)\s+)?[\d ]+\s+документ[а-я]*|документ[а-я]*\s+не\s+найден[а-я]*)\.?$",
    )
    .expect("regex")
});

/// Число найденного из текста сайта: «Найдено 3 320 документов» → 3320 (разделитель
/// разрядов — любой пробел, включая неразрывный и узкий), «Найден 1 документ»,
/// «Документы не найдены» → 0, «Найдено более 100 000 документов» → нижняя граница.
pub fn parse_total_found(text: &str) -> Option<TotalFound> {
    let norm = fold(&collapse_ws(text));
    if let Some(c) = TOTAL.captures(&norm) {
        let digits: String = c["n"].chars().filter(char::is_ascii_digit).collect();
        let count = digits.parse::<u64>().ok()?;
        return Some(TotalFound {
            count,
            lower_bound: c.name("more").is_some(),
        });
    }
    norm.contains("не найден").then_some(TotalFound::ZERO)
}

/// Разбирает ответ `/{раздел}/doc_ajax/?…` (поля `status`, `search_status`,
/// `total_found`, `content`). Совместима с [`crate::upstream::AjaxInterpreter`].
///
/// - тело не JSON (HTML вместо JSON — так сайт выводит на капчу) → `NotJson`;
/// - статус `new` (или иной незавершённый) без карточек → `Pending`, даже если
///   в ответе уже есть «не найдено»: пустая выдача бывает только у завершённого поиска;
/// - лента свежих актов раздела вместо выдачи → `Landing`;
/// - карточки → `Page`; если сайт при этом сообщил «не найдено» и показал выдачу
///   по ослабленному запросу — `Page` с `relaxed_fallback = true`;
/// - «Документы не найдены» без карточек при статусе `finished` → `Page` без
///   карточек с `total = 0`;
/// - сообщение формы «Произошла ошибка: …» без карточек → `Rejected` с текстом
///   сайта (так sudact отклоняет название суда не из своего списка), даже без
///   статуса и рядом с «Документы не найдены»;
/// - всё прочее (карточка без ссылки, ссылка в другой раздел, ответ без статуса
///   и без карточек, завершённый поиск без числа найденного и без карточек) → `Mismatch`.
pub fn interpret_ajax(section: Section, page: u32, body: &str) -> AjaxOutcome {
    let body = body.trim_start_matches('\u{feff}').trim();
    if body.starts_with('<') {
        return AjaxOutcome::NotJson;
    }
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return AjaxOutcome::NotJson;
    };
    let Some(obj) = value.as_object() else {
        return AjaxOutcome::Mismatch("ответ doc_ajax — JSON, но не объект".into());
    };
    let statuses: Vec<&str> = ["status", "search_status"]
        .iter()
        .filter_map(|k| obj.get(*k).and_then(Value::as_str).map(str::trim))
        .collect();
    // Завершён — только если все сообщённые статусы `finished` (architecture.md, 5.3).
    let finished = !statuses.is_empty() && statuses.iter().all(|s| *s == "finished");
    let pending = !finished && !statuses.is_empty();
    let status = if finished {
        Status::Finished
    } else if pending {
        Status::Pending
    } else {
        Status::Unknown
    };
    let total = match obj.get("total_found") {
        Some(Value::String(s)) => parse_total_found(s),
        Some(Value::Number(n)) => n.as_u64().map(TotalFound::exact),
        _ => None,
    };
    let content = obj.get("content").and_then(Value::as_str).unwrap_or("");

    if content.trim().is_empty() {
        let empty = ResultsList {
            cards: Vec::new(),
            has_next: false,
            not_found_notice: false,
            relaxed_notice: false,
            feed_only: false,
            form_error: None,
        };
        return classify(section, page, SearchPath::Ajax, total, empty, status);
    }
    match parse_results_html(section, content) {
        Ok(results) => classify(section, page, SearchPath::Ajax, total, results, status),
        Err(e) => AjaxOutcome::Mismatch(e.detail),
    }
}

/// Разбирает ответ запасного синхронного пути `/{раздел}/?параметры` (страница
/// целиком; по умолчанию путь выключен, architecture.md, 5.4).
///
/// Правило приёма: страница считается выдачей, только если на ней есть число
/// найденного по запросу — отдельный короткий блок «Найдено N документов»
/// или «Документы не найдены». Без него:
/// - лента свежих актов раздела (`ul.results2`) → `Landing` (замечание № 1 к оригиналу:
///   без этой проверки лента выглядит как выдача);
/// - страница капчи → `NotJson` (класс `blocked`, как HTML на `doc_ajax`);
/// - всё прочее → `Mismatch`.
///
/// Принятая страница разбирается теми же правилами, что и ответ `doc_ajax`
/// (карточки, «не найдено», ослабленный запрос), с путём `SearchPath::Sync`.
pub fn interpret_sync(section: Section, page: u32, body: &str) -> AjaxOutcome {
    let doc = Html::parse_document(body);
    if captcha_in_doc(&doc, body) {
        return AjaxOutcome::NotJson;
    }
    let root = doc.root_element();
    let Some(total) = total_in_page(root) else {
        return if landing_feed(root) {
            AjaxOutcome::Landing
        } else {
            AjaxOutcome::Mismatch(
                "синхронный ответ без числа найденного по запросу: выдачей не считается".into(),
            )
        };
    };
    match results_from_doc(section, &doc) {
        // У синхронной страницы статуса нет: её приём — правило числа найденного.
        Ok(results) => classify(
            section,
            page,
            SearchPath::Sync,
            Some(total),
            results,
            Status::Finished,
        ),
        Err(e) => AjaxOutcome::Mismatch(e.detail),
    }
}

/// Число найденного, выведенное на странице отдельным коротким блоком
/// («Найдено <b>3 320</b> документов» — текст элемента целиком).
pub(crate) fn total_in_page(root: ElementRef<'_>) -> Option<TotalFound> {
    for node in root.descendants() {
        let Some(t) = node.value().as_text() else {
            continue;
        };
        let f = fold(t);
        if !(f.contains("найден") || f.contains("документ")) {
            continue;
        }
        let Some(parent) = node.parent().and_then(ElementRef::wrap) else {
            continue;
        };
        if let Some(total) = parent_total(parent) {
            return Some(total);
        }
    }
    None
}

fn parent_total(el: ElementRef<'_>) -> Option<TotalFound> {
    // Число может быть выделено: поднимаемся на пару уровней, пока текст короткий.
    let mut cur: Option<ElementRef<'_>> = Some(el);
    for _ in 0..3 {
        let e = cur?;
        let text = short_inline_text(e, 100)?;
        let norm = fold(&collapse_ws(&text));
        if TOTAL_LINE.is_match(&norm) {
            return parse_total_found(&text);
        }
        cur = e.parent().and_then(ElementRef::wrap);
    }
    None
}

/// Состояние поиска по полям `status` и `search_status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// Все сообщённые статусы — `finished`.
    Finished,
    /// Статус есть, но поиск не завершён (`new` и прочие).
    Pending,
    /// Статуса в ответе нет.
    Unknown,
}

/// Итог разбора по выдаче и числу найденного.
fn classify(
    section: Section,
    page: u32,
    path: SearchPath,
    total: Option<TotalFound>,
    results: ResultsList,
    status: Status,
) -> AjaxOutcome {
    let page_of = |total, cards, has_next, relaxed_fallback| {
        AjaxOutcome::Page(SearchPage {
            section,
            page,
            total,
            cards,
            has_next,
            path,
            relaxed_fallback,
        })
    };
    if results.feed_only {
        return AjaxOutcome::Landing;
    }
    // Сайт отклонил параметры и не искал: «Документы не найдены» рядом — не
    // пустая выдача (doc_ajax_arbitral_court_rejected.json).
    if results.cards.is_empty()
        && let Some(msg) = results.form_error
    {
        return AjaxOutcome::Rejected(msg);
    }
    let none_found = total.is_some_and(|t| t.count == 0 && !t.lower_bound);
    if !results.cards.is_empty() {
        // Сайт сообщил «не найдено», но показал карточки: это выдача по ослабленному
        // запросу, а не результат (doc_ajax_regular_date_filter_ignored.json).
        let relaxed = results.relaxed_notice || results.not_found_notice || none_found;
        return page_of(total, results.cards, results.has_next, relaxed);
    }
    // Без карточек результат — только у завершённого поиска: незавершённый ждёт,
    // ответ без статуса пустой выдачей не считается (architecture.md, 5.3).
    match status {
        Status::Finished => {}
        Status::Pending => return AjaxOutcome::Pending,
        Status::Unknown => {
            return AjaxOutcome::Mismatch(
                "ответ поиска без статуса и без карточек: пустой выдачей не считается".into(),
            );
        }
    }
    // «Возможно Вы искали …» без карточек: число — ослабленного запроса.
    if none_found || results.relaxed_notice || (results.not_found_notice && total.is_none()) {
        return page_of(Some(TotalFound::ZERO), Vec::new(), false, false);
    }
    match total {
        // Пустая страница рядом с числом найденного — пропуск в выдаче или
        // листание за её пределы. «К сожалению, документов … не найдено» здесь
        // относится к странице: «бензопила дефект возврат» — найдено 807, на
        // страницах 2 и 3 пусто, на 5-й снова 10 актов (research.md, 7.1и).
        Some(t) if page > 1 || results.not_found_notice => {
            page_of(Some(t), Vec::new(), t.reaches(page), false)
        }
        Some(t) => AjaxOutcome::Mismatch(format!(
            "сайт сообщил о {} найденных документах, но на первой странице нет карточек",
            t.count
        )),
        None => AjaxOutcome::Mismatch(
            "поиск завершён, но в ответе нет ни карточек, ни числа найденного".into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(status: &str, total: &str, content: &str) -> String {
        serde_json::json!({
            "status": status,
            "search_status": status,
            "search_task_id": false,
            "total_found": total,
            "content": content,
        })
        .to_string()
    }

    fn card(id: &str) -> String {
        format!(
            "<li><h4><b><a href=\"/regular/doc/{id}/?regular-txt=x\">Решение от 1 мая 2026 г. по делу № 2-1/2026</a></b></h4>\
             <div class=\"b-justice\">Суд - Гражданское</div>...фрагмент</li>"
        )
    }

    #[test]
    fn totals() {
        assert_eq!(
            parse_total_found("\n\nНайдено 3 320 документов"),
            Some(TotalFound::exact(3320))
        );
        assert_eq!(
            parse_total_found("Найдено 3\u{a0}320 документов"),
            Some(TotalFound::exact(3320))
        );
        assert_eq!(
            parse_total_found("Найдено 83\u{2009}978 документов"),
            Some(TotalFound::exact(83978))
        );
        assert_eq!(
            parse_total_found("Найдено 2 документа"),
            Some(TotalFound::exact(2))
        );
        assert_eq!(
            parse_total_found("Найден 1 документ"),
            Some(TotalFound::exact(1))
        );
        assert_eq!(
            parse_total_found("Документы не найдены"),
            Some(TotalFound::ZERO)
        );
        assert_eq!(
            parse_total_found("Найдено более 100 000 документов"),
            Some(TotalFound {
                count: 100_000,
                lower_bound: true
            })
        );
        assert_eq!(parse_total_found("Идёт поиск…"), None);
        assert_eq!(parse_total_found(""), None);
    }

    #[test]
    fn not_json_and_pending() {
        assert_eq!(
            interpret_ajax(Section::Regular, 1, "<!DOCTYPE html><html>captcha</html>"),
            AjaxOutcome::NotJson
        );
        assert_eq!(
            interpret_ajax(Section::Regular, 1, "garbage {"),
            AjaxOutcome::NotJson
        );
        assert!(matches!(
            interpret_ajax(Section::Regular, 1, "[1,2]"),
            AjaxOutcome::Mismatch(_)
        ));
        assert_eq!(
            interpret_ajax(
                Section::Regular,
                1,
                r#"{"status": "new", "search_status": "new"}"#
            ),
            AjaxOutcome::Pending
        );
        assert_eq!(
            interpret_ajax(Section::Regular, 1, &json("new", "", "  ")),
            AjaxOutcome::Pending
        );
        assert!(matches!(
            interpret_ajax(Section::Regular, 1, &json("finished", "", "")),
            AjaxOutcome::Mismatch(_)
        ));
        assert!(matches!(
            interpret_ajax(Section::Regular, 1, "{}"),
            AjaxOutcome::Mismatch(_)
        ));
    }

    #[test]
    fn unfinished_or_statusless_not_found_is_not_empty() {
        // Незавершённый поиск с «не найдено» — ждать, а не «в sudact не найдено».
        for body in [
            json(
                "new",
                "Документы не найдены",
                "<div class=\"prompting3\">не найдено</div>",
            ),
            r#"{"status":"new","search_status":"new","total_found":0,"content":""}"#.to_string(),
            r#"{"status":"new","search_status":"new","total_found":"Документы не найдены"}"#
                .to_string(),
            r#"{"status":"new","content":"<div class=\"prompting3\">не найдено</div>"}"#
                .to_string(),
            json("error", "Документы не найдены", ""),
            // Статусы расходятся: поиск не завершён.
            r#"{"status":"finished","search_status":"new","total_found":"Документы не найдены"}"#
                .to_string(),
        ] {
            assert_eq!(
                interpret_ajax(Section::Regular, 1, &body),
                AjaxOutcome::Pending,
                "{body}"
            );
        }
        // Без статуса вовсе — не пустая выдача, а несовпадение вёрстки.
        for body in [
            r#"{"total_found":"Документы не найдены"}"#,
            r#"{"total_found":0,"content":"<div class=\"prompting3\">не найдено</div>"}"#,
            r#"{"total_found":"Найдено 600 документов","content":""}"#,
        ] {
            for page in [1, 51] {
                assert!(
                    matches!(
                        interpret_ajax(Section::Regular, page, body),
                        AjaxOutcome::Mismatch(_)
                    ),
                    "{body}"
                );
            }
        }
        // Карточки — выдача и без статуса (положительный признак).
        let content = format!("<ul class=\"results\">{}</ul>", card("AAAAAA1"));
        let body = serde_json::json!({"total_found": "Найдено 1 документ", "content": content})
            .to_string();
        assert!(matches!(
            interpret_ajax(Section::Regular, 1, &body),
            AjaxOutcome::Page(_)
        ));
    }

    #[test]
    fn cards_page_and_empty() {
        let content = format!(
            "<ul class=\"results\">{}{}</ul>",
            card("AAAAAA1"),
            card("BBBBBB2")
        );
        let AjaxOutcome::Page(p) = interpret_ajax(
            Section::Regular,
            2,
            &json("finished", "Найдено 12 документов", &content),
        ) else {
            panic!("ожидалась выдача")
        };
        assert_eq!(p.cards.len(), 2);
        assert_eq!(p.page, 2);
        assert_eq!(p.path, SearchPath::Ajax);
        assert_eq!(p.total, Some(TotalFound::exact(12)));
        assert!(!p.relaxed_fallback);

        let empty = json(
            "finished",
            "Документы не найдены",
            "<div class=\"prompting3\">К сожалению, документов не найдено.</div><div class=\"footer_adv\">реклама</div>",
        );
        let AjaxOutcome::Page(p) = interpret_ajax(Section::Regular, 1, &empty) else {
            panic!("ожидалась пустая выдача")
        };
        assert!(p.cards.is_empty());
        assert_eq!(p.total, Some(TotalFound::ZERO));
    }

    #[test]
    fn total_without_cards() {
        let body = json(
            "finished",
            "Найдено 600 документов",
            "<div class=\"footer_adv\"></div>",
        );
        assert!(matches!(
            interpret_ajax(Section::Regular, 1, &body),
            AjaxOutcome::Mismatch(_)
        ));
        let AjaxOutcome::Page(p) = interpret_ajax(Section::Regular, 51, &body) else {
            panic!("ожидалась пустая страница за пределами выдачи")
        };
        assert!(p.cards.is_empty());
        assert_eq!(p.total, Some(TotalFound::exact(600)));
    }

    #[test]
    fn landing_and_mismatch() {
        let feed = format!("<ul class=\"results2\">{}</ul>", card("AAAAAA1"));
        assert_eq!(
            interpret_ajax(Section::Regular, 1, &json("finished", "", &feed)),
            AjaxOutcome::Landing
        );
        let no_link = "<ul class=\"results\"><li><h4>Решение</h4></li></ul>";
        assert!(matches!(
            interpret_ajax(
                Section::Regular,
                1,
                &json("finished", "Найдено 1 документ", no_link)
            ),
            AjaxOutcome::Mismatch(_)
        ));
        let other = format!("<ul class=\"results\">{}</ul>", card("AAAAAA1"));
        assert!(matches!(
            interpret_ajax(
                Section::Arbitral,
                1,
                &json("finished", "Найдено 1 документ", &other)
            ),
            AjaxOutcome::Mismatch(_)
        ));
    }

    #[test]
    fn cards_with_zero_total_are_relaxed() {
        let content = format!("<ul class=\"results\">{}</ul>", card("AAAAAA1"));
        let AjaxOutcome::Page(p) = interpret_ajax(
            Section::Regular,
            1,
            &json("finished", "Документы не найдены", &content),
        ) else {
            panic!("ожидалась выдача")
        };
        assert!(p.relaxed_fallback);
        assert_eq!(p.class(), crate::domain::ResponseClass::Empty);
    }

    #[test]
    fn sync_rule() {
        let with_total = format!(
            "<html><body><div id=\"docListTFContainer\" class=\"prompting\">Найдено <b>3 320</b> документов</div>\
             <ul class=\"results\">{}</ul></body></html>",
            card("AAAAAA1")
        );
        let AjaxOutcome::Page(p) = interpret_sync(Section::Regular, 1, &with_total) else {
            panic!("ожидалась выдача")
        };
        assert_eq!(p.path, SearchPath::Sync);
        assert_eq!(p.total, Some(TotalFound::exact(3320)));
        assert_eq!(p.cards.len(), 1);

        let feed = format!(
            "<html><body><ul class=\"results2\">{}</ul></body></html>",
            card("AAAAAA1")
        );
        assert_eq!(
            interpret_sync(Section::Regular, 1, &feed),
            AjaxOutcome::Landing
        );

        // Карточки без числа найденного — не выдача.
        let bare = format!(
            "<html><body><ul class=\"results\">{}</ul></body></html>",
            card("AAAAAA1")
        );
        assert!(matches!(
            interpret_sync(Section::Regular, 1, &bare),
            AjaxOutcome::Mismatch(_)
        ));

        let none = "<html><body><div class=\"prompting\">Документы не найдены</div></body></html>";
        let AjaxOutcome::Page(p) = interpret_sync(Section::Regular, 1, none) else {
            panic!("ожидалась пустая выдача")
        };
        assert_eq!(p.total, Some(TotalFound::ZERO));

        let captcha = "<html><body><form action=\"/defence/check_captcha/\"><img src=\"/captcha/1.png\">\
                       Введите код с картинки</form></body></html>";
        assert_eq!(
            interpret_sync(Section::Regular, 1, captcha),
            AjaxOutcome::NotJson
        );
    }
}
