//! Текстовое представление ответов инструментов (architecture.md, 8.2;
//! casuslegal-synergy.md, 3.3).
//!
//! Текстовый блок — полное компактное представление ответа, не JSON: модель
//! должна получить всё из текста. По умолчанию это единственное
//! представление; с `--structured-output` те же данные идут ещё и объектом в
//! `structuredContent` (клиент, получив его, может отдать модели только JSON).
//! Ответ, в котором не весь текст акта, несёт после текста блок
//! `resource_link` на акт целиком ([`Render::resource_links`]). Правила:
//!
//! - подписи по-русски, одна карточка — один блок;
//! - предупреждения о запросе (`hints`) — первыми строками ответа: от них
//!   зависит, как читать выдачу; примечания — в конце; и те и другие только
//!   об этом вызове, постоянные правила источника живут в `instructions` и
//!   здесь не повторяются;
//! - текст актов и фрагменты — недоверенные данные: выводятся только в своих
//!   полях, в кавычках или отдельным блоком;
//! - потолок — [`MAX_RESPONSE_CHARS`](super::MAX_RESPONSE_CHARS) символов. При
//!   превышении ответ режется по границе карточки, строки или части, в самой
//!   структуре ставится `truncated` (где поле есть) и добавляется примечание
//!   «ответ усечён: …» с указанием, как продолжить. Текст и `structuredContent`
//!   строятся из одной и той же усечённой структуры.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::LazyLock;

use regex::Regex;

use rmcp::model::Resource;
use serde::Serialize;
use serde_json::Value;

use super::acts;
use crate::api::*;
use crate::domain::{
    Card, Header, LawNav, PageLinks, Quoted, Section, ToolError, case_numbers_match, related_title,
};
use crate::parse::parts::GAP;

/// Записать строку в буфер (ошибка записи в `String` невозможна).
macro_rules! ln {
    ($o:expr) => {{
        $o.push('\n');
    }};
    ($o:expr, $($a:tt)*) => {{
        let _ = writeln!($o, $($a)*);
    }};
}

/// Ответ инструмента, который умеет представить себя текстом и ужаться под потолок.
pub trait Render: Serialize {
    /// Полное текстовое представление.
    fn render(&self) -> String;

    /// Ужимает ответ так, чтобы текст был не длиннее `max` символов: убирает
    /// хвостовые карточки, строки или части, отмечает усечение в самой
    /// структуре и возвращает текст усечённой структуры.
    fn fit(&mut self, max: usize) -> String {
        hard_cut(self.render(), max)
    }

    /// Блоки `resource_link` после текста (вызывается после [`fit`](Self::fit)).
    /// По умолчанию их нет.
    fn resource_links(&self) -> Vec<Resource> {
        Vec::new()
    }
}

/// Текст и `structuredContent` ответа, ужатого под потолок `max`.
pub fn respond<T: Render>(mut out: T, max: usize) -> Result<(String, Value), serde_json::Error> {
    let text = out.fit(max);
    let value = serde_json::to_value(&out)?;
    Ok((text, value))
}

/// Длина в символах (не в байтах).
pub fn char_len(s: &str) -> usize {
    s.chars().count()
}

const HARD_CUT_NOTE: &str =
    "ответ усечён: превышен потолок размера ответа; запросите меньший объём.";

/// Последнее средство: режет готовый текст по границе строки и дописывает примечание.
/// Структура при этом не меняется.
pub fn hard_cut(text: String, max: usize) -> String {
    if char_len(&text) <= max {
        return text;
    }
    let budget = max.saturating_sub(char_len(HARD_CUT_NOTE) + 2);
    let head = prefix_chars(&text, budget);
    let head = match head.rfind('\n') {
        Some(i) if i > 0 => &head[..i],
        _ => head,
    };
    format!("{head}\n\n{HARD_CUT_NOTE}")
}

/// Первые `n` символов строки (по границе символа UTF-8).
fn prefix_chars(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// Первые не больше `budget` символов текста; по возможности режет по концу
/// абзаца, если тот не дальше пятой части бюджета от конца.
fn cut_text(s: &str, budget: usize) -> &str {
    let head = prefix_chars(s, budget);
    if head.len() == s.len() {
        return head;
    }
    if let Some(nl) = head.rfind('\n') {
        let kept = &head[..=nl];
        if char_len(kept) * 5 >= budget * 4 {
            return kept;
        }
    }
    head
}

/// Повторяет `step` (убрать один элемент и обновить примечание), пока текст
/// не уложится в `max`; если убирать нечего — режет готовый текст.
fn shrink<T: Render>(out: &mut T, max: usize, mut step: impl FnMut(&mut T) -> bool) -> String {
    let mut text = out.render();
    while char_len(&text) > max {
        if !step(out) {
            return hard_cut(text, max);
        }
        text = out.render();
    }
    text
}

// ---------------------------------------------------------------- форматирование

/// Число с разделением разрядов пробелом: 3320 → «3 320».
pub fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Число найденного: «3 320», «более 100 000», «число не сообщено».
pub fn fmt_total(total: Option<u64>, lower_bound: bool) -> String {
    match total {
        Some(n) if lower_bound => format!("более {}", group_digits(n)),
        Some(n) => group_digits(n),
        None => "число не сообщено".into(),
    }
}

/// Дробное число с запятой и не больше `decimals` знаков после неё.
fn fmt_float(x: f64, decimals: usize) -> String {
    if !x.is_finite() {
        return x.to_string();
    }
    let s = format!("{x:.decimals$}");
    let s = if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    };
    s.replace('.', ",")
}

fn fmt_percent(x: f64) -> String {
    format!("{} %", fmt_float(x * 100.0, 1))
}

/// Строка без переводов строк и повторных пробелов.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Значение перечисления так, как оно уходит в JSON (`regular`, `random_pages`, …).
fn wire<T: Serialize>(v: &T) -> String {
    match serde_json::to_value(v) {
        Ok(Value::String(s)) => s,
        Ok(other) => other.to_string(),
        Err(_) => "?".into(),
    }
}

fn section_label(s: Section) -> String {
    format!("{} ({})", s.title_ru(), s.as_str())
}

fn yes_no(b: bool) -> &'static str {
    if b { "да" } else { "нет" }
}

fn push_list(o: &mut String, title: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    ln!(o);
    ln!(o, "{title}:");
    for i in items {
        ln!(o, "- {}", one_line(i));
    }
}

fn push_companion(o: &mut String, h: &Option<CompanionHint>) {
    if let Some(h) = h {
        ln!(o);
        ln!(
            o,
            "Соседний источник: {} {} — {}",
            h.tool,
            h.arguments,
            one_line(&h.why)
        );
    }
}

fn push_skipped(o: &mut String, skipped: &[SkippedSection]) {
    if skipped.is_empty() {
        return;
    }
    ln!(o);
    ln!(o, "Пропущенные разделы:");
    for s in skipped {
        let filters = if s.unsupported_filters.is_empty() {
            String::new()
        } else {
            format!(" [{}]", s.unsupported_filters.join(", "))
        };
        ln!(
            o,
            "- {}: {}{}",
            section_label(s.section),
            one_line(&s.reason),
            filters
        );
    }
}

static TITLE_PARTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?P<kind>[^№]+?)(?:\s+№\s*(?P<first>\S+)(?P<chain>.*?))?\s+(?P<date>от\s+\d{1,2}\s+\p{L}+\s+\d{4}\s*г\.)(?:\s+по\s+делу\s+№\s*\S.*)?$",
    )
    .expect("regex")
});

/// Заголовок сайта без цепочки номеров: вид акта и дата. sudact пишет в
/// заголовок все прежние номера дела и материала («Решение № 2-38/2026
/// 2-38/2026(2-928/2025;)~М-784/2025 … от 26 января 2026 г. по делу
/// № 2-38/2026»), а номер дела карточка показывает отдельным полем. Первый
/// номер остаётся, если он не совпадает с номером дела. Заголовок иного вида
/// и заголовок карточки без номера дела не меняются.
pub fn short_title(title: &str, case_number: Option<&str>) -> String {
    let title = one_line(title);
    let Some(case) = case_number else {
        return title;
    };
    let Some(c) = TITLE_PARTS.captures(&title) else {
        return title;
    };
    let kind = c.name("kind").map_or("", |m| m.as_str());
    let date = c.name("date").map_or("", |m| m.as_str());
    // Первый номер — без хвоста прежних номеров в скобках и после «~».
    let first = c
        .name("first")
        .and_then(|m| m.as_str().split(['(', '~']).next())
        .filter(|f| f.chars().any(|ch| ch.is_ascii_digit()));
    match first {
        Some(first) if !case_numbers_match(first, case) => format!("{kind} № {first} {date}"),
        _ => format!("{kind} {date}"),
    }
}

/// Что показывать в карточке.
#[derive(Clone, Copy)]
struct CardLook {
    /// Называть раздел.
    section: bool,
    /// Заголовок без цепочки номеров ([`short_title`]).
    short: bool,
    /// Показывать фрагмент.
    snippet: bool,
}

impl CardLook {
    /// Выдача одного раздела.
    const LISTED: CardLook = CardLook {
        section: false,
        short: true,
        snippet: true,
    };
    /// Кандидаты из разных разделов.
    const MIXED: CardLook = CardLook {
        section: true,
        ..CardLook::LISTED
    };
    /// Акт дела: заголовок целиком — по нему видно, почему акт привязан.
    const CASE: CardLook = CardLook {
        short: false,
        ..CardLook::MIXED
    };
    /// Строка выборки: кодировать её по фрагменту нельзя, нужен текст.
    const ROW: CardLook = CardLook {
        snippet: false,
        ..CardLook::LISTED
    };
}

/// Карточка выдачи: метка, заголовок сайта, суд, категория или суть спора,
/// номер дела, ссылка, фрагмент — по `look`. У законодательства — место в акте и только ссылка:
/// `doc_id` — путь из неё.
fn push_card(o: &mut String, mark: &str, c: &Card, look: CardLook) {
    let title = if c.sudact_title.trim().is_empty() {
        "(без заголовка)".to_string()
    } else if look.short {
        short_title(&c.sudact_title, c.case_number.as_deref())
    } else {
        one_line(&c.sudact_title)
    };
    ln!(o, "{mark} {title}");
    let mut facts: Vec<String> = Vec::new();
    if look.section {
        facts.push(format!("раздел: {}", c.section.as_str()));
    }
    match (&c.court_canonical, &c.court) {
        (Some(court), _) | (None, Some(court)) => facts.push(format!("суд: {}", one_line(court))),
        _ => {}
    }
    if let Some(cat) = &c.category {
        facts.push(format!("категория: {}", one_line(cat)));
    }
    if let Some(n) = &c.case_number {
        facts.push(format!("дело: {n}"));
    }
    if !facts.is_empty() {
        ln!(o, "   {}", facts.join("; "));
    }
    if let Some(d) = &c.dispute {
        ln!(o, "   Суть спора: {}", one_line(d));
    }
    if c.section == Section::Law {
        if let Some(p) = c
            .law_part
            .as_deref()
            .map(one_line)
            .filter(|p| !p.is_empty())
        {
            ln!(o, "   Место в акте: {p}");
        }
        ln!(o, "   {}", c.url);
    } else {
        ln!(o, "   {} (doc_id: {})", c.url, c.doc_id);
    }
    if look.snippet && !c.snippet.trim().is_empty() {
        ln!(o, "   Фрагмент: «{}»", one_line(&c.snippet));
    }
}

fn push_quoted<T: std::fmt::Display>(
    o: &mut String,
    indent: &str,
    label: &str,
    q: &Option<Quoted<T>>,
    missing: &mut Vec<&'static str>,
    missing_label: &'static str,
) {
    match q {
        Some(q) => ln!(
            o,
            "{indent}- {label}: {} — «{}»",
            q.value,
            one_line(&q.quote)
        ),
        None => missing.push(missing_label),
    }
}

/// Реквизиты из шапки, каждое значение — с дословной цитатой.
fn push_header(o: &mut String, h: &Header, indent: &str) {
    ln!(o, "{indent}Реквизиты из шапки текста:");
    let mut missing = Vec::new();
    push_quoted(o, indent, "суд", &h.court, &mut missing, "суд");
    push_quoted(
        o,
        indent,
        "номер дела",
        &h.case_number,
        &mut missing,
        "номер дела",
    );
    push_quoted(o, indent, "вид акта", &h.act_kind, &mut missing, "вид акта");
    push_quoted(
        o,
        indent,
        "дата объявления резолютивной части",
        &h.date_resolutive,
        &mut missing,
        "дата объявления резолютивной части",
    );
    push_quoted(
        o,
        indent,
        "дата изготовления в полном объёме",
        &h.date_full,
        &mut missing,
        "дата изготовления в полном объёме",
    );
    if !missing.is_empty() {
        ln!(o, "{indent}- не извлечены: {}", missing.join(", "));
    }
}

/// Реквизиты одной строкой, без цитат: для поиска по тексту и продолжения,
/// где шапка уже показана или не нужна.
fn push_header_line(o: &mut String, h: &Header) {
    let facts: Vec<String> = [
        h.court.as_ref().map(|q| one_line(&q.value)),
        h.case_number
            .as_ref()
            .map(|q| format!("дело № {}", q.value)),
        h.act_kind.as_ref().map(|q| one_line(&q.value)),
        h.date_resolutive
            .as_ref()
            .map(|q| format!("резолютивная часть объявлена {}", q.value)),
        h.date_full
            .as_ref()
            .map(|q| format!("изготовлено в полном объёме {}", q.value)),
    ]
    .into_iter()
    .flatten()
    .collect();
    let facts = if facts.is_empty() {
        "не извлечены".to_string()
    } else {
        facts.join("; ")
    };
    ln!(o, "Реквизиты из шапки: {facts} (цитаты — view = head).");
}

/// Участников одной роли в ответе; остальные — числом.
const PARTICIPANTS_SHOWN: usize = 5;

fn push_links(o: &mut String, links: &PageLinks) {
    if links.court.is_none() && links.judges.is_empty() && links.participants.is_empty() {
        return;
    }
    ln!(o);
    ln!(o, "Страницы на sudact:");
    if let Some(c) = &links.court {
        ln!(o, "- суд: {} — {}", one_line(&c.name), c.url);
    }
    for j in &links.judges {
        ln!(o, "- судья: {} — {}", one_line(&j.name), j.url);
    }
    let mut per_role: Vec<(&str, usize)> = Vec::new();
    for (role, p) in &links.participants {
        let i = match per_role.iter().position(|(r, _)| *r == role.as_str()) {
            Some(i) => i,
            None => {
                per_role.push((role, 0));
                per_role.len() - 1
            }
        };
        per_role[i].1 += 1;
        if per_role[i].1 <= PARTICIPANTS_SHOWN {
            ln!(o, "- {}: {} — {}", one_line(role), one_line(&p.name), p.url);
        }
    }
    for (role, n) in per_role {
        if n > PARTICIPANTS_SHOWN {
            ln!(o, "- {}: и ещё {}", one_line(role), n - PARTICIPANTS_SHOWN);
        }
    }
}

/// Ошибка инструмента одним компактным блоком: код, что случилось, что делать,
/// близкие значения, срок повтора.
pub fn render_error(tool: &str, e: &ToolError) -> String {
    let mut o = String::new();
    ln!(o, "{tool}: ошибка {}", e.code.as_str());
    ln!(o, "{}", e.message.trim());
    push_error_tail(&mut o, "", e);
    o.trim_end().to_string()
}

/// Подробности ошибки после кода и сообщения: что делать, близкие значения,
/// срок повтора. Всё, что есть в объекте ошибки, должно попасть в текст.
fn push_error_tail(o: &mut String, indent: &str, e: &ToolError) {
    if let Some(a) = &e.action {
        ln!(o, "{indent}Что делать: {}", one_line(a));
    }
    if !e.suggestions.is_empty() {
        let s: Vec<String> = e.suggestions.iter().map(|s| one_line(s)).collect();
        ln!(o, "{indent}Близкие значения: {}", s.join("; "));
    }
    if let Some(s) = e.retry_after_secs {
        ln!(
            o,
            "{indent}Повторить не раньше чем через {} с (≈ {} мин).",
            group_digits(s),
            s.div_ceil(60)
        );
    }
}

// ---------------------------------------------------------------- sudact_search

/// Акты серии под показанной карточкой: номер дела и `doc_id` каждого. Раздел
/// назван один на строку: без него `doc_id` пришлось бы искать перебором.
fn push_twins(o: &mut String, section: Section, twins: &[Twin]) {
    if twins.is_empty() {
        return;
    }
    let items: Vec<String> = twins
        .iter()
        .map(|t| match &t.case_number {
            Some(n) => format!("{n} (doc_id: {})", t.doc_id),
            None => format!("doc_id: {}", t.doc_id),
        })
        .collect();
    ln!(
        o,
        "   Ещё {} того же суда с почти тем же фрагментом (section={section}): {}",
        acts_word_count(twins.len()),
        items.join("; ")
    );
}

/// «1 акт», «3 акта», «5 актов».
fn acts_word_count(n: usize) -> String {
    let word = match (n % 10, n % 100) {
        (1, r) if r != 11 => "акт",
        (2..=4, r) if !(12..=14).contains(&r) => "акта",
        _ => "актов",
    };
    format!("{n} {word}")
}

fn push_section(o: &mut String, s: &SectionResult, proceeding: Option<Proceeding>) {
    let found = fmt_total(s.total_found, s.total_is_lower_bound);
    let scanned = s
        .scanned
        .map(|n| format!("; просмотрено {}", group_digits(u64::from(n))))
        .unwrap_or_default();
    let status = match s.status {
        SectionStatus::Ok => format!("найдено {found}{scanned}; показано {}", s.results.len()),
        SectionStatus::Empty => match (proceeding, s.scanned) {
            (Some(p), Some(n)) if n > 0 => format!(
                "найдено {found}{scanned}; среди просмотренных нет дел этого вида ({})",
                p.as_str()
            ),
            _ if s.total_found.is_some_and(|n| n > 0) => {
                format!("найдено {found}, но просмотренные страницы сайт отдал пустыми")
            }
            _ => "в sudact не найдено".to_string(),
        },
        SectionStatus::Error => match &s.error {
            Some(e) => format!("ошибка {}: {}", e.code.as_str(), one_line(&e.message)),
            None => "ошибка (подробности не переданы)".to_string(),
        },
    };
    let path = match s.path {
        crate::domain::SearchPath::Ajax => "",
        crate::domain::SearchPath::Sync => "; путь: запасной синхронный",
        crate::domain::SearchPath::JudgePage => "; путь: страница судьи",
        crate::domain::SearchPath::CourtPage => "; путь: страница суда",
    };
    ln!(o);
    ln!(o, "## {}: {status}{path}", section_label(s.section));
    if let Some(e) = &s.error {
        push_error_tail(o, "", e);
    }
    if !s.rejected.is_empty() {
        let cats: Vec<String> = s
            .rejected
            .iter()
            .map(|(c, n)| format!("{} — {n}", one_line(c)))
            .collect();
        ln!(o, "Отсеяно по виду производства: {}.", cats.join(", "));
    }
    if s.relaxed_fallback {
        if s.relaxed_preview.is_empty() {
            ln!(
                o,
                "По точному запросу не найдено; сайт показал выдачу по ослабленному запросу — она не включена."
            );
        } else {
            ln!(
                o,
                "По точному запросу не найдено. Ниже не результат, а первые акты, которые sudact предлагает по ослабленному запросу (какие условия он снял, сайт не сообщает):"
            );
            for c in &s.relaxed_preview {
                push_card(o, "~", c, CardLook::LISTED);
            }
        }
    }
    if s.date_filter_suspect {
        ln!(
            o,
            "Внимание: даты в заголовках карточек выходят за запрошенное окно — сайт мог проигнорировать фильтр дат."
        );
    }
    for (i, c) in s.results.iter().enumerate() {
        push_card(o, &format!("{}.", i + 1), c, CardLook::LISTED);
        if let Some(series) = s.series.iter().find(|x| x.doc_id == c.doc_id) {
            push_twins(o, s.section, &series.twins);
        }
    }
}

impl Render for SearchOutput {
    fn render(&self) -> String {
        let mut o = String::new();
        if let Some(a) = &self.article {
            ln!(o, "Статья: {}", one_line(a));
        }
        if !self.article_variants.is_empty() {
            ln!(
                o,
                "Статья распознана неоднозначно — поиск не выполнялся. Передайте в article один из вариантов:"
            );
            for (i, v) in self.article_variants.iter().enumerate() {
                ln!(o, "{}. {}", i + 1, one_line(v));
            }
        }
        if let Some(p) = self.proceeding {
            ln!(
                o,
                "Вид производства: {} (proceeding = {}) — отбор по категории карточки; число «найдено» — до отбора.",
                p.title_ru(),
                p.as_str()
            );
        }
        // Предупреждения о запросе — до выдачи: от них зависит, как её читать.
        if !self.hints.is_empty() {
            ln!(o, "Внимание:");
            for h in &self.hints {
                ln!(o, "- {}", one_line(h));
            }
        }
        for s in &self.sections {
            push_section(&mut o, s, self.proceeding);
        }
        push_skipped(&mut o, &self.sections_skipped);
        push_list(
            &mut o,
            "Что попробовать — тот же вызов с одной правкой",
            &self.next_steps,
        );
        push_list(&mut o, "Примечания", &self.notes);
        push_companion(&mut o, &self.companion_hint);
        if let Some(c) = &self.next_cursor {
            ln!(o);
            ln!(o, "Следующие страницы: cursor = \"{c}\"");
        }
        o.trim().to_string()
    }

    fn fit(&mut self, max: usize) -> String {
        let text = self.render();
        if char_len(&text) <= max {
            return text;
        }
        self.truncated = true;
        let note = self.notes.len();
        self.notes.push(String::new());
        let mut dropped: BTreeMap<Section, usize> = BTreeMap::new();
        shrink(self, max, |o| {
            // Карточку убираем из раздела, где их больше всего: разделы
            // остаются сопоставимыми, а не теряются целиком с конца.
            let Some(sec) = o
                .sections
                .iter_mut()
                .filter(|s| !s.results.is_empty())
                .max_by_key(|s| s.results.len())
            else {
                return false;
            };
            if let Some(c) = sec.results.pop() {
                sec.series.retain(|x| x.doc_id != c.doc_id);
            }
            *dropped.entry(sec.section).or_default() += 1;
            let total: usize = dropped.values().sum();
            let per: Vec<String> = dropped
                .iter()
                .map(|(s, n)| format!("{}: {n}", s.as_str()))
                .collect();
            let cursor = if o.next_cursor.is_some() {
                " next_cursor ведёт к следующим страницам, а не к этим карточкам."
            } else {
                ""
            };
            o.notes[note] = format!(
                "ответ усечён: не показано карточек — {total} ({}); чтобы их увидеть, повторите запрос с меньшим limit или по одному разделу (scope).{cursor}",
                per.join(", ")
            );
            true
        })
    }
}

// ---------------------------------------------------------------- sudact_find_candidates

impl Render for FindCandidatesOutput {
    fn render(&self) -> String {
        let mut o = String::new();
        ln!(
            o,
            "Кандидатов: {}; запрошено страниц выдачи: {}",
            self.candidates.len(),
            self.requests_used
        );
        if !self.per_query.is_empty() {
            let mut shown_errors: Vec<String> = Vec::new();
            ln!(o);
            ln!(o, "Формулировки:");
            for q in &self.per_query {
                let per: Vec<String> = q
                    .sections
                    .iter()
                    .map(|s| {
                        let st = match s.status {
                            SectionStatus::Ok => {
                                format!(
                                    "найдено {}",
                                    fmt_total(s.total_found, s.total_is_lower_bound)
                                )
                            }
                            SectionStatus::Empty if s.total_found.is_some_and(|n| n > 0) => {
                                format!(
                                    "найдено {}, просмотренные страницы пусты",
                                    fmt_total(s.total_found, s.total_is_lower_bound)
                                )
                            }
                            SectionStatus::Empty => "в sudact не найдено".into(),
                            SectionStatus::Error => match &s.error {
                                Some(e) => format!("ошибка {}", e.code.as_str()),
                                None => "ошибка".into(),
                            },
                        };
                        format!("{} — {st}", s.section.as_str())
                    })
                    .collect();
                ln!(
                    o,
                    "[{}] «{}»: {}",
                    q.index,
                    one_line(&q.query),
                    if per.is_empty() {
                        "поиск пропущен".to_string()
                    } else {
                        per.join("; ")
                    }
                );
                // Подробности ошибок — под формулировкой; одинаковые (например,
                // пауза после блокировки на всех формулировках) — один раз.
                for s in &q.sections {
                    let Some(e) = &s.error else {
                        continue;
                    };
                    let mut detail =
                        format!("   {}: {}\n", s.section.as_str(), one_line(&e.message));
                    push_error_tail(&mut detail, "   ", e);
                    let body = detail.split_once(": ").map_or("", |(_, b)| b).to_string();
                    if shown_errors.contains(&body) {
                        ln!(o, "   {}: подробности — как выше", s.section.as_str());
                    } else {
                        o.push_str(&detail);
                        shown_errors.push(body);
                    }
                }
            }
        }
        if !self.candidates.is_empty() {
            ln!(o);
            for (i, c) in self.candidates.iter().enumerate() {
                push_card(&mut o, &format!("{}.", i + 1), &c.card, CardLook::MIXED);
                let m: Vec<String> = c.matched_queries.iter().map(|q| q.to_string()).collect();
                ln!(
                    o,
                    "   Совпадений: {} (формулировки {})",
                    c.hit_count,
                    m.join(", ")
                );
            }
        }
        push_skipped(&mut o, &self.sections_skipped);
        push_list(&mut o, "Примечания", &self.notes);
        o.trim().to_string()
    }

    fn fit(&mut self, max: usize) -> String {
        let text = self.render();
        if char_len(&text) <= max {
            return text;
        }
        self.truncated = true;
        let total = self.candidates.len();
        let note = self.notes.len();
        self.notes.push(String::new());
        shrink(self, max, |o| {
            if o.candidates.pop().is_none() {
                return false;
            }
            o.notes[note] = format!(
                "ответ усечён: показаны первые {} кандидатов из {total} (по убыванию hit_count); чтобы увидеть остальные, уменьшите per_query_limit, число формулировок или разделов.",
                o.candidates.len()
            );
            true
        })
    }
}

// ---------------------------------------------------------------- sudact_get_decision

fn view_label(v: View) -> &'static str {
    match v {
        View::Full => "полный текст",
        View::Head => "шапка",
        View::Operative => "шапка и резолютивная часть",
    }
}

/// Какие символы акта показаны текстом ответа длиной `len` с `offset`: без
/// пропуска — один отрезок; с пропуском `gap` (на его месте — «[…]») — до
/// пропуска и после него, сколько поместилось (текст мог быть усечён).
fn shown_ranges(offset: usize, len: usize, gap: Option<TextGap>) -> Vec<(usize, usize)> {
    let Some(g) = gap else {
        return vec![(offset, offset + len)];
    };
    let before = g.start.saturating_sub(offset);
    if len <= before {
        return vec![(offset, offset + len)];
    }
    let marker = char_len(GAP);
    let after = len - before;
    if after <= marker {
        return vec![(offset, g.start)];
    }
    vec![(offset, g.start), (g.end, g.end + (after - marker))]
}

/// Навигация законодательства до текста: акт (первая крошка — в её
/// названии редакция), путь в нём, соседние узлы, поиск практики по статье
/// (готовый вызов — только для статьи кодекса, иначе — страница `url`).
fn push_law_nav(o: &mut String, nav: &LawNav, url: &str) {
    if let Some((root, path)) = nav.breadcrumbs.split_first() {
        ln!(o, "Акт: {} — {}", one_line(&root.title), root.url);
        if !path.is_empty() {
            let titles: Vec<String> = path.iter().map(|l| one_line(&l.title)).collect();
            ln!(o, "Путь: {}", titles.join(" › "));
        }
    }
    if let Some(l) = &nav.prev {
        ln!(o, "← Назад: {} — {}", one_line(&l.title), l.url);
    }
    if let Some(l) = &nav.next {
        ln!(o, "→ Вперёд: {} — {}", one_line(&l.title), l.url);
    }
    if let Some(a) = nav.practice_search_article() {
        ln!(
            o,
            "Судебная практика по статье: sudact_search article = \"{}\"",
            one_line(a)
        );
    } else if let Some(a) = &nav.practice_article {
        ln!(
            o,
            "Судебная практика по статье {} есть на странице sudact: {url}",
            one_line(a)
        );
    }
}

/// Оглавление законодательства после текста: при усечении оно теряется первым.
/// Отступ — от самого мелкого уровня в показанном списке: отобранный по
/// `find` список не начинается с глубокого отступа, вложенность сохраняется.
fn push_law_toc(o: &mut String, nav: &LawNav) {
    if nav.contents.is_empty() {
        return;
    }
    ln!(o);
    if nav.contents.len() == nav.contents_total {
        ln!(o, "Оглавление ({}):", nav.contents_total);
    } else {
        ln!(
            o,
            "Оглавление ({} из {}):",
            nav.contents.len(),
            nav.contents_total
        );
    }
    let top = nav.contents.iter().map(|e| e.level).min().unwrap_or(1);
    for e in &nav.contents {
        let indent = "  ".repeat(1 + usize::from(e.level - top));
        ln!(o, "{indent}- {} — {}", one_line(&e.link.title), e.link.url);
    }
}

/// Сколько актов блока «документы по делу» остаётся в ответе, где не хватает
/// места на текст.
const RELATED_KEPT: usize = 20;

impl DecisionOutput {
    /// Поиск по тексту или окно не с начала: акт уже открывали, и цитаты
    /// реквизитов со ссылками на страницы только повторили бы прежний ответ.
    fn reads_on(&self) -> bool {
        self.text.is_none() || self.offset > 0
    }
}

impl Render for DecisionOutput {
    fn render(&self) -> String {
        let mut o = String::new();
        let law = self.section == Section::Law;
        ln!(o, "{}", one_line(&self.sudact_title));
        let cache = if self.from_cache {
            "; из кэша"
        } else {
            ""
        };
        if law {
            // doc_id законодательства — путь из ссылки.
            ln!(o, "{} — {}{cache}", section_label(self.section), self.url);
        } else {
            ln!(
                o,
                "{} — {} (doc_id: {}){cache}",
                section_label(self.section),
                self.url,
                self.doc_id
            );
        }
        let mut facts = Vec::new();
        match (&self.court_canonical, &self.court) {
            (Some(c), _) | (None, Some(c)) => {
                facts.push(format!("суд по данным сайта: {}", one_line(c)))
            }
            _ => {}
        }
        if let Some(c) = &self.category {
            facts.push(format!("категория: {}", one_line(c)));
        }
        if !facts.is_empty() {
            ln!(o, "{}", facts.join("; "));
        }
        if let Some(nav) = &self.law {
            push_law_nav(&mut o, nav, &self.url);
        }
        // У закона реквизитов шапки нет: пустой перечень не выводится.
        if !law {
            ln!(o);
            if self.reads_on() {
                push_header_line(&mut o, &self.header);
            } else {
                push_header(&mut o, &self.header, "");
            }
        }

        // Пустой текст узла законодательства (только оглавление) — без блока текста.
        if let Some(t) = &self.text
            && !(t.is_empty() && self.char_count == 0)
        {
            let ranges = shown_ranges(self.offset, char_len(t), self.gap);
            let shown: Vec<String> = ranges
                .iter()
                .map(|(a, b)| format!("{}–{}", group_digits(*a as u64), group_digits(*b as u64)))
                .collect();
            ln!(o);
            ln!(
                o,
                "Текст ({}; символы {} из {}):",
                view_label(self.view),
                shown.join(" и "),
                group_digits(self.char_count as u64)
            );
            ln!(o, "{}", t.trim_end());
            if let Some(g) = self.gap
                && char_len(t) > g.start.saturating_sub(self.offset)
            {
                ln!(o);
                ln!(
                    o,
                    "Пропуск «[…]» — описательная часть, символы {}–{}: view = full, offset = {}",
                    group_digits(g.start as u64),
                    group_digits(g.end as u64),
                    g.start
                );
            }
        }
        if !self.fragments.is_empty() {
            ln!(o);
            ln!(o, "Фрагменты с совпадениями ({}):", self.fragments.len());
            for f in &self.fragments {
                ln!(
                    o,
                    "[offset {}] «{}» (совпадений {}, первое с позиции {})",
                    f.offset,
                    one_line(&f.text),
                    f.match_count,
                    f.match_offset
                );
            }
        }
        if let Some(n) = self.next_offset {
            ln!(o);
            if self.fragments.is_empty() {
                ln!(o, "Продолжение текста: view = full, offset = {n}");
            } else {
                ln!(
                    o,
                    "Следующие совпадения с теми же параметрами find — offset = {n}"
                );
            }
        }
        if let Some(nav) = &self.law {
            push_law_toc(&mut o, nav);
        }
        if !self.related.is_empty() {
            ln!(o);
            ln!(
                o,
                "{} ({}):",
                related_title(self.section),
                self.related.len()
            );
            for r in &self.related {
                ln!(
                    o,
                    "- {} — {} (doc_id: {})",
                    one_line(&r.title),
                    r.url,
                    r.doc_id
                );
            }
        }
        if !self.reads_on() {
            push_links(&mut o, &self.links);
        }
        push_list(&mut o, "Примечания", &self.notes);
        o.trim().to_string()
    }

    fn fit(&mut self, max: usize) -> String {
        let text = self.render();
        if char_len(&text) <= max {
            return text;
        }
        self.truncated = true;
        let mut note = self.notes.len();
        self.notes.push(String::new());

        // Оглавление законодательства уходит раньше текста: оно целиком в ресурсе акта.
        if let Some(total) = self
            .law
            .as_ref()
            .filter(|l| !l.contents.is_empty())
            .map(|l| l.contents_total)
        {
            let uri = acts::act_uri(self.section, &self.doc_id);
            loop {
                let shown = self.law.as_ref().map_or(0, |l| l.contents.len());
                self.notes[note] = format!(
                    "ответ усечён: оглавление показано не полностью ({shown} из {total} пунктов); целиком — в ресурсе {uri}."
                );
                let text = self.render();
                if char_len(&text) <= max {
                    return text;
                }
                if self.law.as_mut().and_then(|l| l.contents.pop()).is_none() {
                    break;
                }
            }
            // Без оглавления всё ещё длинно: режется текст, примечание о нём — отдельное.
            note = self.notes.len();
            self.notes.push(String::new());
        }

        // Длинный список актов с тем же номером текста не вытесняет.
        while self.related.len() > RELATED_KEPT && char_len(&self.render()) > max {
            self.related.pop();
        }
        if let Some(full) = self.text.take() {
            // Оценка места под текст: всё остальное плюс запас на примечание и строку продолжения.
            self.text = Some(String::new());
            self.notes[note] = "ответ усечён: ".repeat(12);
            let overhead = char_len(&self.render()) + 64;
            let mut budget = max.saturating_sub(overhead);
            let next_offset = self.next_offset;
            // Оценка не видит строку пропуска, строку продолжения и длину диапазонов в
            // заголовке текста: если с ними ответ вышел за потолок, бюджет текста
            // уменьшается на превышение, и текст режется заново.
            loop {
                self.next_offset = next_offset;
                let kept_len = self.cut_into(&full, budget, note);
                let over = char_len(&self.render()).saturating_sub(max);
                if over == 0 || kept_len == 0 {
                    break;
                }
                budget = kept_len.saturating_sub(over);
            }
        }
        if self.notes[note].is_empty() {
            self.notes[note] =
                "ответ усечён: не показаны хвостовые фрагменты, акты дела или ссылки.".into();
        }
        shrink(self, max, |o| {
            // Сначала убираем вспомогательные ссылки. Для поиска оставляем
            // путь к первому скрытому совпадению даже после усечения MCP.
            if o.related.pop().is_some()
                || (!o.reads_on()
                    && (o.links.participants.pop().is_some() || o.links.judges.pop().is_some()))
            {
                return true;
            }
            let Some(removed) = o.fragments.pop() else {
                return false;
            };
            if o.fragments.is_empty() {
                o.next_offset = None;
                o.notes[note] = format!(
                    "ответ усечён: фрагмент с совпадением не поместился. Откройте текст с view=full, offset={} без find и whole_word.",
                    removed.match_offset
                );
            } else {
                o.next_offset = Some(removed.match_offset);
            }
            true
        })
    }

    /// Ссылка на акт целиком, если в ответе не весь его текст: шапка,
    /// резолютив, фрагменты, окно полного текста или усечённый текст.
    fn resource_links(&self) -> Vec<Resource> {
        if decision_is_complete(self) {
            Vec::new()
        } else {
            vec![acts::link(self.section, &self.doc_id)]
        }
    }
}

impl DecisionOutput {
    /// Оставляет от текста `full` не больше `budget` символов и пишет примечание
    /// `notes[note]` и `next_offset`; возвращает длину оставленного текста.
    fn cut_into(&mut self, full: &str, budget: usize, note: usize) -> usize {
        let kept = cut_text(full, budget).to_string();
        let kept_len = char_len(&kept);
        let total_len = char_len(full);
        if kept_len > 0 {
            let end = self.offset + kept_len;
            if self.view == View::Full {
                self.next_offset = Some(end);
                self.notes[note] = format!(
                    "ответ усечён: текст показан до символа {} из {}; продолжение — view=full, offset={end}.",
                    group_digits(end as u64),
                    group_digits(self.char_count as u64)
                );
            } else {
                // Где в акте кончается показанное: с пропуском — за ним.
                let end = shown_ranges(self.offset, kept_len, self.gap)
                    .last()
                    .map_or(end, |r| r.1);
                self.next_offset = (end < self.char_count).then_some(end);
                self.notes[note] = format!(
                    "ответ усечён: показано {} из {} символов этой части текста; продолжение — view=full, offset={end}.",
                    group_digits(kept_len as u64),
                    group_digits(total_len as u64)
                );
            }
            self.text = Some(kept);
        } else {
            self.text = None;
            self.notes[note] = format!(
                "ответ усечён: текст не поместился; запросите его через view=full с offset={} и меньшим max_chars.",
                self.offset
            );
        }
        kept_len
    }
}

/// В ответе весь текст акта: с начала, до конца и без продолжения; у
/// законодательства — и всё оглавление.
pub fn decision_is_complete(d: &DecisionOutput) -> bool {
    d.next_offset.is_none()
        && d.offset == 0
        && d.gap.is_none()
        && d.text
            .as_deref()
            .is_some_and(|t| char_len(t) == d.char_count)
        && d.law
            .as_ref()
            .is_none_or(|l| l.contents.len() == l.contents_total)
}

// ---------------------------------------------------------------- sudact_find_case

fn matched_by_label(m: MatchedBy, section: Section) -> &'static str {
    match m {
        MatchedBy::Title => "номер в заголовке сайта",
        MatchedBy::Snippet => "номер во фрагменте выдачи",
        MatchedBy::Header => "номер в шапке текста",
        MatchedBy::Related if matches!(section, Section::Regular | Section::Magistrate) => {
            "тот же номер в блоке сайта «документы по делу»"
        }
        MatchedBy::Related => "из документов дела другого акта",
    }
}

/// Тот же номер в других судах: название суда здесь важнее фрагмента.
fn push_other_courts(o: &mut String, cards: &[Card]) {
    if cards.is_empty() {
        return;
    }
    ln!(o);
    ln!(
        o,
        "Тот же номер в других судах ({}) — обычно это другие дела; дело то же, если совпали УИД и стороны:",
        cards.len()
    );
    for c in cards {
        ln!(
            o,
            "- {} — {} — {} (doc_id: {})",
            short_title(&c.sudact_title, None),
            c.court
                .as_deref()
                .map_or_else(|| "суд не указан".to_string(), one_line),
            c.url,
            c.doc_id
        );
    }
}

impl Render for FindCaseOutput {
    fn render(&self) -> String {
        let mut o = String::new();
        if self.status == "not_found" && !self.other_courts.is_empty() {
            ln!(
                o,
                "Дело {}: в названном суде не найдено; тот же номер есть в других судах",
                self.case_number
            );
        } else if self.status == "not_found" && self.truncated {
            ln!(
                o,
                "Дело {}: в просмотренной части выдачи совпадений нет",
                self.case_number
            );
        } else if self.status == "not_found" {
            ln!(o, "Дело {}: в sudact не найдено", self.case_number);
        } else if self.acts.is_empty() && self.truncated {
            ln!(
                o,
                "Дело {}: акты найдены, карточки не поместились в ответ",
                self.case_number
            );
        } else if self.ambiguous {
            ln!(
                o,
                "Номер {}: акты разных дел — {}",
                self.case_number,
                self.acts.len()
            );
        } else {
            ln!(
                o,
                "Дело {}: {} актов — {}",
                self.case_number,
                if self.truncated {
                    "показано"
                } else {
                    "найдено"
                },
                self.acts.len()
            );
        }
        for (i, a) in self.acts.iter().enumerate() {
            ln!(o);
            push_card(&mut o, &format!("{}.", i + 1), &a.card, CardLook::CASE);
            let mut facts = vec![format!(
                "привязка: {}",
                matched_by_label(a.matched_by, a.card.section)
            )];
            if let Some(from) = &a.related_from {
                facts.push(format!("из акта {from}"));
            }
            if let Some(uid) = &a.uid {
                facts.push(format!("УИД {uid}"));
            }
            if let Some(m) = a.requisite_match {
                facts.push(format!("реквизиты совпали с переданными: {}", yes_no(m)));
            }
            ln!(o, "   {}", facts.join("; "));
            if let Some(h) = &a.header {
                push_header(&mut o, h, "   ");
            }
        }
        push_other_courts(&mut o, &self.other_courts);
        if !self.similar_numbers.is_empty() {
            ln!(o);
            ln!(
                o,
                "Похожие номера и непроверенные карточки ({}):",
                self.similar_numbers.len()
            );
            for c in &self.similar_numbers {
                let num = c.case_number.as_deref().unwrap_or("номер не извлечён");
                ln!(
                    o,
                    "- {} [{num}] — {} (doc_id: {})",
                    one_line(&c.sudact_title),
                    c.url,
                    c.doc_id
                );
            }
        }
        push_skipped(&mut o, &self.sections_skipped);
        push_list(&mut o, "Примечания", &self.notes);
        push_companion(&mut o, &self.companion_hint);
        o.trim().to_string()
    }

    fn fit(&mut self, max: usize) -> String {
        let text = self.render();
        if char_len(&text) <= max {
            return text;
        }
        self.truncated = true;
        let note = self.notes.len();
        self.notes.push(String::new());
        let (mut acts, mut similar) = (0usize, 0usize);
        shrink(self, max, |o| {
            if o.similar_numbers.pop().is_some() || o.other_courts.pop().is_some() {
                similar += 1;
            } else if o.acts.pop().is_some() {
                acts += 1;
            } else {
                return false;
            }
            o.notes[note] = format!(
                "ответ усечён: не показано актов дела — {acts}, похожих номеров и других судов — {similar}; задайте один раздел в scope или продолжите через sudact_search с case_number и cursor."
            );
            true
        })
    }
}

// ---------------------------------------------------------------- sudact_find_court

impl Render for FindCourtOutput {
    fn render(&self) -> String {
        let mut o = String::new();
        if self.courts.is_empty() {
            ln!(o, "Суды по запросу не найдены.");
        } else {
            ln!(o, "Суды ({}):", self.courts.len());
            for (i, c) in self.courts.iter().enumerate() {
                let from = match c.from {
                    CourtSource::Autocomplete => "автодополнение sudact, точное название для court",
                    CourtSource::Directory => "справочник сервера",
                    CourtSource::Site => "выдача sudact",
                };
                // У варианта автодополнения число встреч неизвестно, если суд не в справочнике.
                let seen = if c.from == CourtSource::Autocomplete && c.seen == 0 {
                    String::new()
                } else {
                    format!("; встречался: {}", group_digits(c.seen))
                };
                ln!(
                    o,
                    "{}. {} — раздел {}{seen}; источник: {from}",
                    i + 1,
                    one_line(&c.name),
                    c.section.as_str(),
                );
                if let Some(u) = &c.url {
                    ln!(o, "   {u}");
                }
            }
        }
        push_list(&mut o, "Примечания", &self.notes);
        o.trim().to_string()
    }

    fn fit(&mut self, max: usize) -> String {
        let text = self.render();
        if char_len(&text) <= max {
            return text;
        }
        let total = self.courts.len();
        let note = self.notes.len();
        self.notes.push(String::new());
        shrink(self, max, |o| {
            if o.courts.pop().is_none() {
                return false;
            }
            o.truncated = true;
            o.notes[note] = format!(
                "ответ усечён: показаны {} судов из {total}; чтобы увидеть остальные, уточните name или сузьте section либо area.",
                o.courts.len()
            );
            true
        })
    }
}

// ---------------------------------------------------------------- sudact_list_filters

impl Render for ListFiltersOutput {
    fn render(&self) -> String {
        let mut o = String::new();
        ln!(
            o,
            "Фильтры раздела {}; справочники от {}",
            section_label(self.section),
            self.dicts_built_at
        );
        let params: Vec<String> = self
            .filters
            .iter()
            .map(|f| {
                if f.has_values {
                    format!("{} (по справочнику)", f.param)
                } else {
                    f.param.clone()
                }
            })
            .collect();
        ln!(o, "Параметры: {}", params.join(", "));
        let dict = |o: &mut String, name: &str, entries: &[crate::domain::DictEntry]| {
            if entries.is_empty() {
                return;
            }
            let items: Vec<String> = entries
                .iter()
                .map(|e| format!("{} [{}]", e.name, e.code))
                .collect();
            ln!(o);
            ln!(o, "{name} ({}): {}", entries.len(), items.join("; "));
        };
        let area = if self.section == Section::Arbitral {
            "area — судебные округа"
        } else {
            "area — регионы"
        };
        dict(&mut o, area, &self.area);
        dict(&mut o, "instance — инстанции", &self.instance);
        o.trim().to_string()
    }
}

// ---------------------------------------------------------------- sudact_guide

impl Render for GuideOutput {
    fn render(&self) -> String {
        let mut o = String::new();
        if let Some(content) = &self.content {
            if let Some(t) = &self.title {
                ln!(o, "# {t}");
                ln!(o);
            }
            ln!(o, "{}", content.trim_end());
            let others: Vec<String> = self
                .topics
                .iter()
                .filter(|t| Some(&t.id) != self.topic.as_ref())
                .map(|t| format!("{} — {}", t.id, t.title))
                .collect();
            if !others.is_empty() {
                ln!(o);
                ln!(o, "Другие темы (параметр topic): {}", others.join("; "));
            }
        } else {
            ln!(o, "Темы методики (параметр topic):");
            for t in &self.topics {
                ln!(o, "- {} — {}", t.id, t.title);
            }
        }
        o.trim().to_string()
    }
}

// ---------------------------------------------------------------- sudact_status

fn push_value(o: &mut String, title: &str, v: &Value) {
    match v {
        Value::Null => {}
        Value::Object(m) if m.is_empty() => {}
        Value::Object(m) => {
            ln!(o, "{title}:");
            for (k, v) in m {
                match v {
                    Value::String(s) => ln!(o, "- {k}: {s}"),
                    Value::Null => ln!(o, "- {k}: нет"),
                    other => ln!(o, "- {k}: {other}"),
                }
            }
        }
        other => ln!(o, "{title}: {other}"),
    }
}

impl Render for StatusOutput {
    fn render(&self) -> String {
        let mut o = String::new();
        ln!(
            o,
            "sudact-mcp-rs {}; версия разбора {}; справочники от {}; профиль {}",
            self.version,
            self.parser_version,
            self.dicts_built_at,
            self.profile
        );
        ln!(o, "Инструменты: {}", self.tools.join(", "));
        ln!(o, "Схема поиска: {}", self.search_path);
        push_value(&mut o, "Источник (sudact)", &self.upstream);
        push_value(&mut o, "Хранилище", &self.store);
        if let Some(c) = &self.canary {
            ln!(
                o,
                "Канарейка {}: {}; поиск — {}; акт — {}; версия разбора {}",
                c.at,
                if c.ok { "успешно" } else { "сбой" },
                one_line(&c.search),
                one_line(&c.decision),
                c.parser_version
            );
        } else {
            ln!(o, "Канарейка: не запускалась");
        }
        if let Some(j) = &self.jobs {
            push_value(&mut o, "Задания", j);
        }
        push_list(&mut o, "Примечания", &self.notes);
        o.trim().to_string()
    }
}

// ---------------------------------------------------------------- sudact_sample_*

fn state_label(s: JobState) -> String {
    let ru = match s {
        JobState::Queued => "в очереди",
        JobState::Running => "выполняется",
        JobState::Done => "завершено",
        JobState::Failed => "сбой",
        JobState::Cancelled => "отменено",
    };
    format!("{ru} ({})", s.as_str())
}

fn push_plan(o: &mut String, p: &SamplePlan) {
    ln!(
        o,
        "Раздел: {}; режим: {}; n = {}; seed = {}",
        section_label(p.section),
        wire(&p.mode),
        p.n,
        p.seed
    );
    ln!(
        o,
        "Найдено: {}; частей ожидается: {}",
        fmt_total(p.total_found, p.total_is_lower_bound),
        p.parts_expected
    );
    ln!(
        o,
        "Запросов ≈ {} при бюджете {}; в суточном потолке осталось {}; времени ≈ {} мин",
        group_digits(p.requests_estimate as u64),
        group_digits(p.budget as u64),
        group_digits(p.daily_remaining as u64),
        p.minutes_estimate
    );
    ln!(
        o,
        "Укладывается в бюджет: {}; на разведку для плана потрачено запросов: {}",
        yes_no(p.fits_budget),
        p.requests_used_for_plan
    );
}

impl Render for SampleStartOutput {
    fn render(&self) -> String {
        let mut o = String::new();
        match (&self.job_id, self.state) {
            (Some(id), state) => {
                let state = state
                    .map(state_label)
                    .unwrap_or_else(|| "состояние не сообщено".into());
                let existing = if self.existing {
                    "; возвращено существующее задание с теми же параметрами"
                } else {
                    ""
                };
                ln!(o, "Задание {id}: {state}{existing}");
                ln!(o);
                ln!(o, "План:");
            }
            (None, _) => ln!(o, "План сбора (dry_run, задание не создано):"),
        }
        push_plan(&mut o, &self.plan);
        push_list(&mut o, "Примечания", &self.notes);
        o.trim().to_string()
    }
}

fn push_progress(o: &mut String, p: &JobProgress) {
    let eta = p
        .eta_minutes
        .map(|m| format!("; осталось ≈ {m} мин"))
        .unwrap_or_default();
    ln!(
        o,
        "Ход: частей {}/{}; страниц {}; текстов {}; запросов {} из {}; отобрано строк {}{eta}",
        p.parts_done,
        p.parts_total,
        p.pages_fetched,
        p.texts_fetched,
        group_digits(p.requests_used as u64),
        group_digits(p.budget as u64),
        p.rows_selected
    );
}

fn push_query_echo(o: &mut String, q: &SampleQueryEcho) {
    let mut parts = Vec::new();
    let mut add = |k: &str, v: &Option<String>| {
        if let Some(v) = v {
            parts.push(format!("{k} «{}»", one_line(v)));
        }
    };
    add("query", &q.query);
    add("article", &q.article);
    add("date_from", &q.date_from);
    add("date_to", &q.date_to);
    add("area", &q.area);
    add("court", &q.court);
    add("judge", &q.judge);
    add("instance", &q.instance);
    if parts.is_empty() {
        ln!(o, "Параметры запроса: без фильтров");
    } else {
        ln!(o, "Параметры запроса: {}", parts.join("; "));
    }
}

fn push_report(o: &mut String, r: &SampleReport) {
    ln!(o);
    ln!(o, "Отчёт о методике");
    ln!(
        o,
        "Раздел: {}; режим: {}; seed = {}; n = {}; дата сбора: {}",
        section_label(r.section),
        wire(&r.mode),
        r.seed,
        r.n,
        r.collected_at
    );
    push_query_echo(o, &r.query);
    ln!(
        o,
        "Части (найдено | страниц достижимо/получено | получено карточек | квота | отобрано | вес):"
    );
    for p in &r.parts {
        let found = match p.found {
            Some(n) if p.found_is_lower_bound => format!("более {}", group_digits(n)),
            Some(n) => group_digits(n),
            None => "?".into(),
        };
        let weight = p
            .weight
            .map(|w| fmt_float(w, 3))
            .unwrap_or_else(|| "—".into());
        let mut flags = Vec::new();
        if p.truncated {
            flags.push("усечена".to_string());
        }
        if p.incomplete {
            flags.push("не завершена".to_string());
        }
        if p.date_filter_suspect {
            flags.push("подозрение на сбой фильтра дат".to_string());
        }
        flags.extend(p.notes.iter().map(|n| one_line(n)));
        let flags = if flags.is_empty() {
            String::new()
        } else {
            format!(" | {}", flags.join("; "))
        };
        ln!(
            o,
            "- {}: {found} | {}/{} | {} | {} | {} | {weight}{flags}",
            one_line(&p.label),
            p.pages_reachable,
            p.pages_fetched,
            p.retrieved,
            p.quota,
            p.selected
        );
    }
    ln!(
        o,
        "Итого: найдено по частям с точным числом {}; частей с нижней границей: {}; получено {}; отобрано {}",
        group_digits(r.found_exact_sum),
        r.parts_lower_bound,
        group_digits(r.retrieved_sum),
        r.selected_sum
    );
    match r.coverage {
        Some(c) => ln!(o, "Охват: {}", fmt_percent(c)),
        None => ln!(o, "Охват: не вычислен"),
    }
    if !r.unallocated.is_empty() {
        ln!(o, "Не распределено при дроблении:");
        for u in &r.unallocated {
            ln!(
                o,
                "- {}: родитель {}, сумма частей {}, разница {}",
                one_line(&u.parent),
                group_digits(u.parent_found),
                group_digits(u.children_found),
                u.difference
            );
        }
    }
    if !r.date_filter_suspect.is_empty() {
        ln!(
            o,
            "Окна с подозрением на сбой фильтра дат: {}",
            r.date_filter_suspect.join("; ")
        );
    }
    let exhausted = if r.budget_exhausted {
        "; бюджет исчерпан"
    } else {
        ""
    };
    ln!(
        o,
        "Запросов: {} из {}{exhausted}",
        group_digits(r.requests_used as u64),
        group_digits(r.budget as u64)
    );
    ln!(o, "Формула веса: {}", one_line(&r.weight_formula));
    if !r.caveats.is_empty() {
        ln!(o, "Оговорки:");
        for c in &r.caveats {
            ln!(o, "- {}", one_line(c));
        }
    }
}

impl Render for SampleStatusOutput {
    fn render(&self) -> String {
        let mut o = String::new();
        ln!(o, "Задание {}: {}", self.job_id, state_label(self.state));
        let mut times = vec![format!("создано {}", self.created_at)];
        if let Some(f) = &self.finished_at {
            times.push(format!("завершено {f}"));
        }
        if let Some(e) = &self.expires_at {
            times.push(format!("будет удалено {e}"));
        }
        ln!(o, "{}", times.join("; "));
        push_progress(&mut o, &self.progress);
        if let Some(e) = &self.error {
            ln!(o);
            ln!(o, "{}", render_error("задание", e));
        }
        if let Some(r) = &self.report {
            push_report(&mut o, r);
        }
        push_list(&mut o, "Примечания", &self.notes);
        o.trim().to_string()
    }

    fn fit(&mut self, max: usize) -> String {
        let text = self.render();
        if char_len(&text) <= max {
            return text;
        }
        let total = self.report.as_ref().map_or(0, |r| r.parts.len());
        let note = self.notes.len();
        self.notes.push(String::new());
        shrink(self, max, |o| {
            let Some(r) = o.report.as_mut() else {
                return false;
            };
            if r.parts.pop().is_none() {
                return false;
            }
            let shown = r.parts.len();
            o.truncated = true;
            o.notes[note] = format!(
                "ответ усечён: в таблице частей показаны первые {shown} из {total}; итоги, охват и веса посчитаны по всем частям. \
                 Остальные части в ответ не помещаются: часть и вес каждой отобранной строки есть в sudact_sample_rows (поля part и weight), \
                 а в справке отметьте, что таблица частей приведена не полностью."
            );
            true
        })
    }
}

fn push_row(o: &mut String, r: &SampleRow) {
    ln!(o);
    push_card(o, &format!("{}.", r.index), &r.card, CardLook::ROW);
    ln!(
        o,
        "   Часть «{}»; вес {}",
        one_line(&r.part),
        fmt_float(r.weight, 3)
    );
    if let Some(h) = &r.header {
        push_header(o, h, "   ");
    }
    if let Some(t) = &r.text_excerpt {
        ln!(o, "   Текст (шапка и резолютивная часть):");
        ln!(o, "{}", t.trim_end());
    }
    if let Some(e) = &r.text_error {
        // Причина одной строкой; «текст не получен:» в ней не повторяется.
        let e = one_line(e);
        let e = e.strip_prefix("текст не получен: ").unwrap_or(&e);
        ln!(o, "   Текст не получен: {e}");
    }
}

impl Render for SampleRowsOutput {
    fn render(&self) -> String {
        let mut o = String::new();
        match (self.rows.first(), self.rows.last()) {
            (Some(a), Some(b)) => ln!(
                o,
                "Задание {}: строки {}–{} из {}",
                self.job_id,
                a.index,
                b.index,
                self.total_rows
            ),
            _ => ln!(
                o,
                "Задание {}: строк с offset {} нет (всего {})",
                self.job_id,
                self.offset,
                self.total_rows
            ),
        }
        for r in &self.rows {
            push_row(&mut o, r);
        }
        if let Some(n) = self.next_offset {
            ln!(o);
            ln!(o, "Следующие строки: offset = {n}");
        }
        push_list(&mut o, "Примечания", &self.notes);
        o.trim().to_string()
    }

    fn fit(&mut self, max: usize) -> String {
        let text = self.render();
        if char_len(&text) <= max {
            return text;
        }
        self.truncated = true;
        let note = self.notes.len();
        self.notes.push(String::new());
        let update = |o: &mut SampleRowsOutput| {
            let next = o.rows.last().map_or(o.offset, |r| r.index + 1);
            o.next_offset = Some(next);
            o.notes[note] = match (o.rows.first(), o.rows.last()) {
                (Some(a), Some(b)) => format!(
                    "ответ усечён: показаны строки {}–{}; продолжение — offset={next}.",
                    a.index, b.index
                ),
                _ => format!("ответ усечён; продолжение — offset={next}."),
            };
        };
        update(self);
        shrink(self, max, |o| {
            if o.rows.len() > 1 {
                o.rows.pop();
                update(o);
                return true;
            }
            // Одна строка не помещается: укорачиваем её текст, а не убираем,
            // иначе продолжение указывало бы на ту же строку.
            let Some(row) = o.rows.last_mut() else {
                return false;
            };
            let len = row.text_excerpt.as_deref().map_or(0, char_len);
            if len <= 256 {
                return false;
            }
            let Some(t) = row.text_excerpt.take() else {
                return false;
            };
            let mut kept = cut_text(&t, len - len / 4 - 64).to_string();
            kept.push_str("\n[текст строки усечён]");
            row.text_excerpt = Some(kept);
            update(o);
            true
        })
    }
}

// ---------------------------------------------------------------- sudact_export

/// «1 акт», «2 акта», «5 актов».
fn acts_word(n: usize) -> &'static str {
    match (n % 10, n % 100) {
        (1, r) if r != 11 => "акт",
        (2..=4, r) if !(12..=14).contains(&r) => "акта",
        _ => "актов",
    }
}

/// Строка файла: путь, суд, дело, вид акта, даты, длина; для выборки —
/// часть и вес. Текст акта не выводится.
fn push_export_file(o: &mut String, num: usize, f: &ExportFile) {
    let mut facts: Vec<String> = Vec::new();
    if let Some(c) = &f.court {
        facts.push(one_line(c));
    }
    if let Some(n) = &f.case_number {
        facts.push(format!("дело {}", one_line(n)));
    }
    if let Some(k) = &f.act_kind {
        facts.push(one_line(k));
    }
    facts.push(match (&f.date_resolutive, &f.date_full) {
        (Some(r), Some(full)) => format!("{r}, в полном объёме {full}"),
        (Some(r), None) => r.clone(),
        (None, Some(full)) => format!("в полном объёме {full}"),
        // У законодательства дат судебного акта нет: извлекать было нечего.
        (None, None) if f.section == Section::Law => "законодательство".into(),
        (None, None) => "даты не извлечены".into(),
    });
    facts.push(format!("{} симв.", group_digits(f.chars as u64)));
    if let Some(p) = &f.part {
        facts.push(format!("часть {}", one_line(p)));
    }
    if let Some(w) = f.weight {
        facts.push(format!("вес {}", fmt_float(w, 3)));
    }
    ln!(o, "{num}. {} — {}", f.file, facts.join("; "));
}

/// Невыгруженные акты, сгруппированные по одинаковой ошибке.
fn push_export_failures(o: &mut String, failed: &[ExportFailure]) {
    if failed.is_empty() {
        return;
    }
    let mut groups: Vec<(&ToolError, Vec<&str>)> = Vec::new();
    for f in failed {
        match groups.iter_mut().find(|(e, _)| {
            e.code == f.error.code && e.message == f.error.message && e.action == f.error.action
        }) {
            Some((_, items)) => items.push(&f.item),
            None => groups.push((&f.error, vec![f.item.as_str()])),
        }
    }
    ln!(o);
    ln!(o, "Не выгружены ({}):", failed.len());
    for (e, items) in groups {
        ln!(
            o,
            "- {}: {} ({})",
            e.code.as_str(),
            one_line(&e.message),
            items.len()
        );
        push_error_tail(o, "  ", e);
        let shown: Vec<String> = items
            .iter()
            .map(|i| crate::parse::text::ellipsize(&one_line(i), 120))
            .collect();
        ln!(o, "  Акты: {}", shown.join("; "));
    }
}

impl Render for ExportOutput {
    fn render(&self) -> String {
        let mut o = String::new();
        let n = self.files.len();
        match self.delivery {
            ExportDelivery::Files => {
                ln!(
                    o,
                    "Выгрузка {}: {n} {} в папке {}",
                    self.bundle,
                    acts_word(n),
                    self.dir.as_deref().unwrap_or("—")
                );
                ln!(
                    o,
                    "В папке: README.md (оговорки об источнике), index.csv и index.md (оглавление), acts/ (по файлу на акт)."
                );
            }
            ExportDelivery::Link => {
                let until = self
                    .expires_at
                    .as_deref()
                    .map(|e| format!("; ссылки действуют до {e}"))
                    .unwrap_or_default();
                ln!(
                    o,
                    "Выгрузка {}: {n} {} по ссылке{until}",
                    self.bundle,
                    acts_word(n)
                );
                if let Some(z) = &self.zip_url {
                    ln!(o, "Архив (все файлы): {z}");
                }
                if let Some(i) = &self.index_url {
                    ln!(o, "Оглавление: {i}");
                }
                let base = self.files.iter().find_map(|f| {
                    f.download_url
                        .as_deref()
                        .and_then(|u| u.strip_suffix(f.file.as_str()))
                });
                if let Some(b) = base {
                    ln!(o, "Файл по отдельности: {b}<путь файла из перечня>");
                }
            }
        }
        if !self.files.is_empty() {
            ln!(o);
            ln!(o, "Файлы:");
            for (i, f) in self.files.iter().enumerate() {
                push_export_file(&mut o, i + 1, f);
            }
        }
        push_export_failures(&mut o, &self.failed);
        push_list(&mut o, "Примечания", &self.notes);
        o.trim().to_string()
    }

    fn fit(&mut self, max: usize) -> String {
        let text = self.render();
        if char_len(&text) <= max {
            return text;
        }
        self.truncated = true;
        let (files_total, failed_total) = (self.files.len(), self.failed.len());
        let note = self.notes.len();
        self.notes.push(String::new());
        let update = move |o: &mut ExportOutput| {
            let failed = if o.failed.len() < failed_total {
                format!(" и {} из {failed_total} невыгруженных", o.failed.len())
            } else {
                String::new()
            };
            o.notes[note] = format!(
                "ответ усечён: в перечне {} из {files_total} файлов{failed}; полный перечень — index.md, невыгруженные — README.md набора.",
                o.files.len()
            );
        };
        update(self);
        shrink(self, max, |o| {
            if o.files.len() > 1 {
                o.files.pop();
            } else if o.failed.len() > 1 {
                o.failed.pop();
            } else {
                return false;
            }
            update(o);
            true
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_without_number_chain() {
        let t = |title: &str, case: Option<&str>| short_title(title, case);
        assert_eq!(
            t(
                "Решение № 2-38/2026 2-38/2026(2-928/2025;)~М-784/2025 2-928/2025 М-784/2025 от 26 января 2026 г. по делу № 2-38/2026",
                Some("2-38/2026")
            ),
            "Решение от 26 января 2026 г."
        );
        assert_eq!(
            t(
                "Апелляционное определение № 33-18257/2026 Ж-19928/2026 от 25 мая 2026 г.",
                Some("33-18257/2026")
            ),
            "Апелляционное определение от 25 мая 2026 г."
        );
        // Первый номер не совпадает с номером дела — остаётся.
        assert_eq!(
            t(
                "Решение № 2-3468/2025 от 13 сентября 2025 г. по делу № 2-30/2025(2-369/2024;2-3261/2023;)~М-1885/2023",
                Some("2-30/2025")
            ),
            "Решение № 2-3468/2025 от 13 сентября 2025 г."
        );
        assert_eq!(
            t(
                "Решение № 2-16/2025(2-497/2024;)~М-465/2024 от 5 января 2026 г.",
                Some("2-16/2025")
            ),
            "Решение от 5 января 2026 г."
        );
        assert_eq!(
            t(
                "Постановление от 27 августа 2025 г. по делу № А60-8698/2025",
                Some("А60-8698/2025")
            ),
            "Постановление от 27 августа 2025 г."
        );
        // Иной вид заголовка и карточка без номера дела не меняются.
        let odd = "Определение от 16 декабря 2025 г. 17 ААС";
        assert_eq!(t(odd, Some("А60-5533/2025")), odd);
        let plain = "Решение № 2-38/2026 от 26 января 2026 г. по делу № 2-38/2026";
        assert_eq!(t(plain, None), plain);
        assert_eq!(
            t("Решение по делу RegP02C00xx", Some("1")),
            "Решение по делу RegP02C00xx"
        );
    }

    #[test]
    fn acts_word_forms() {
        assert_eq!(acts_word_count(1), "1 акт");
        assert_eq!(acts_word_count(3), "3 акта");
        assert_eq!(acts_word_count(5), "5 актов");
        assert_eq!(acts_word_count(11), "11 актов");
        assert_eq!(acts_word_count(22), "22 акта");
    }

    #[test]
    fn digits_and_floats() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(3320), "3 320");
        assert_eq!(group_digits(100000), "100 000");
        assert_eq!(group_digits(1234567), "1 234 567");
        assert_eq!(fmt_total(Some(100000), true), "более 100 000");
        assert_eq!(fmt_float(12.5, 3), "12,5");
        assert_eq!(fmt_float(3.0, 3), "3");
        assert_eq!(fmt_percent(0.1234), "12,3 %");
    }

    #[test]
    fn cuts_on_char_boundary() {
        let s = "абв\nгде";
        assert_eq!(prefix_chars(s, 2), "аб");
        assert_eq!(cut_text(s, 5), "абв\n");
        assert_eq!(cut_text(s, 100), s);
        let long = "я".repeat(100);
        let cut = hard_cut(long.clone(), 90);
        assert!(char_len(&cut) <= 90);
        assert!(cut.ends_with(HARD_CUT_NOTE));
        assert_eq!(hard_cut("ok".into(), 90), "ok");
    }
}
