//! Структуры, которые разбор получает со страниц sudact.

use chrono::NaiveDate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::ids::{DocId, EntityRef};
use super::section::Section;

/// Версия разбора. Увеличивается при любом изменении функций `parse::*`,
/// влияющем на результат: акты из кэша после этого перечитываются (architecture.md, 6).
pub const PARSER_VERSION: u32 = 3;

/// Число найденного по запросу. «Более 100 000» — нижняя граница, а не точное число.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TotalFound {
    pub count: u64,
    /// `true`, если сайт сообщил «более N».
    pub lower_bound: bool,
}

impl TotalFound {
    pub const ZERO: TotalFound = TotalFound {
        count: 0,
        lower_bound: false,
    };
    pub fn exact(count: u64) -> Self {
        TotalFound {
            count,
            lower_bound: false,
        }
    }
}

/// Каким путём получена выдача.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchPath {
    /// `/раздел/doc_ajax/?…` — основной путь.
    Ajax,
    /// `/раздел/?…` — запасной синхронный путь (по умолчанию выключен).
    Sync,
    /// Страница судьи `/раздел/judge/<id>/` с листанием.
    JudgePage,
    /// Страница суда `/раздел/court/<id>/`.
    CourtPage,
}

/// Карточка выдачи.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Card {
    pub doc_id: DocId,
    pub section: Section,
    /// Заголовок сайта как есть. Не реквизиты: дата в нём может расходиться с шапкой акта.
    pub sudact_title: String,
    /// Суд как на сайте, с хвостом категории: «Никулинский районный суд (Город Москва) - Гражданское».
    pub court: Option<String>,
    /// Название суда без хвоста категории.
    pub court_canonical: Option<String>,
    /// Категория дела из хвоста названия суда: «Гражданское», «Уголовное», …
    pub category: Option<String>,
    /// «Суть спора» — только в арбитражном разделе.
    pub dispute: Option<String>,
    /// Номер дела, нормализованный (`А60-5533/2025`), если удалось извлечь из заголовка или фрагмента.
    pub case_number: Option<String>,
    /// Открытая ссылка `https://sudact.ru/раздел/doc/ID/`.
    pub url: String,
    /// Сырой фрагмент текста вокруг найденных слов, без разметки.
    pub snippet: String,
    /// Дата из заголовка сайта. Служебное поле: только для признака сбоя фильтра дат
    /// и для выборок; в ответы инструментов как реквизит не выводится.
    #[serde(skip)]
    #[schemars(skip)]
    pub title_date: Option<NaiveDate>,
}

/// Страница выдачи (поиск, страница судьи или суда).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchPage {
    pub section: Section,
    pub page: u32,
    /// Число найденного; `None`, если страница его не сообщает (страница судьи).
    pub total: Option<TotalFound>,
    pub cards: Vec<Card>,
    /// Есть ли следующая страница по листанию сайта.
    pub has_next: bool,
    pub path: SearchPath,
    /// Сайт сообщил «По Вашему запросу документов не найдено. Возможно Вы искали
    /// документы, представленные ниже» и показал выдачу по ослабленному запросу.
    /// Такие карточки — не результат поиска: по точному запросу ничего не найдено,
    /// а `total` относится к ослабленному запросу. Пример —
    /// `tests/fixtures/sudact/2026-12-01/doc_ajax_regular_date_filter_ignored.json`.
    #[serde(default)]
    pub relaxed_fallback: bool,
}

impl SearchPage {
    /// Класс ответа: `ok` — есть карточки по точному запросу, иначе `empty`.
    pub fn class(&self) -> super::error::ResponseClass {
        if self.cards.is_empty() || self.relaxed_fallback {
            super::error::ResponseClass::Empty
        } else {
            super::error::ResponseClass::Ok
        }
    }
}

/// Значение реквизита с дословной цитатой из шапки, из которой оно получено.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Quoted<T> {
    pub value: T,
    /// Дословный фрагмент текста акта.
    pub quote: String,
}

/// Реквизиты, извлечённые из шапки и концовки текста (architecture.md, 6.1).
/// Неуверенно извлечённое значение остаётся пустым: какую дату считать датой акта, решает юрист.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Header {
    pub court: Option<Quoted<String>>,
    pub case_number: Option<Quoted<String>>,
    /// Вид акта: «РЕШЕНИЕ», «ОПРЕДЕЛЕНИЕ», «ПОСТАНОВЛЕНИЕ», «ПРИГОВОР», …
    pub act_kind: Option<Quoted<String>>,
    /// Дата объявления резолютивной части (или дата в шапке акта).
    pub date_resolutive: Option<Quoted<NaiveDate>>,
    /// Дата изготовления в полном объёме («мотивированное решение изготовлено …»).
    pub date_full: Option<Quoted<NaiveDate>>,
}

/// Разметка частей текста: смещения в символах (не байтах) от начала `Decision::text`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TextParts {
    /// Конец шапки: начало описательной части («установил») или резолютива, если описательной нет.
    pub head_end: usize,
    /// Начало описательной части («УСТАНОВИЛ:»), если найдено.
    pub reasoning_start: Option<usize>,
    /// Начало **последней** резолютивной части («РЕШИЛ:», «ПОСТАНОВИЛ:», «ОПРЕДЕЛИЛ:»,
    /// «ПРИГОВОРИЛ:», в том числе вразрядку), если найдено.
    pub operative_start: Option<usize>,
}

/// Ссылка на другой акт того же дела (блок «документы по делу»).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelatedDoc {
    pub doc_id: DocId,
    pub section: Section,
    pub title: String,
    pub url: String,
}

/// Ссылка со страницы акта на страницу суда, судьи или участника.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntityLink {
    pub name: String,
    #[serde(flatten)]
    pub target: EntityRef,
    pub url: String,
}

/// Блоки в конце страницы акта: «Суд», «Истцы», «Ответчики», «Судьи дела» и т. п.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PageLinks {
    pub court: Option<EntityLink>,
    pub judges: Vec<EntityLink>,
    /// Участники: роль блока («Истцы», «Ответчики», …) и ссылка.
    pub participants: Vec<(String, EntityLink)>,
}

/// Разобранная страница акта.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub doc_id: DocId,
    pub section: Section,
    pub url: String,
    /// Заголовок сайта (`h1`) как есть.
    pub sudact_title: String,
    pub court: Option<String>,
    pub court_canonical: Option<String>,
    pub category: Option<String>,
    /// Текст акта без разметки; абзацы разделены `\n`.
    pub text: String,
    pub parts: TextParts,
    pub header: Header,
    pub related: Vec<RelatedDoc>,
    pub links: PageLinks,
    pub parser_version: u32,
}

impl Decision {
    /// Число символов текста.
    pub fn char_count(&self) -> usize {
        self.text.chars().count()
    }
}

/// Значение справочника фильтра.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct DictEntry {
    pub code: String,
    pub name: String,
}

/// Справочники одного раздела, снятые с формы поиска.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SectionDicts {
    /// Регионы; у арбитража — судебные округа.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub area: Vec<DictEntry>,
    /// Инстанции (только суды общей юрисдикции).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instance: Vec<DictEntry>,
}

/// Страница суда: судьи и свежие акты.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CourtPage {
    pub name: String,
    pub judges: Vec<EntityLink>,
    pub recent: Vec<Card>,
}

/// Результат разбора одного ответа адреса поиска (`doc_ajax` или запасного пути).
/// Чистая функция разбора возвращает его, а слой доступа решает, что делать дальше.
#[derive(Debug, Clone, PartialEq)]
pub enum AjaxOutcome {
    /// Готовая выдача: `cards` непусто (класс `ok`) либо подтверждённая пустота
    /// («Документы не найдены», класс `empty`).
    Page(SearchPage),
    /// Поиск принят, результата ещё нет (`status: "new"`): нужно опросить снова.
    Pending,
    /// Тело — не JSON (HTML вместо JSON: так сайт выводит на капчу). Класс `blocked`.
    NotJson,
    /// Вместо выдачи — страница раздела с лентой свежих актов. Класс `landing`.
    Landing,
    /// Структура не совпала с ожидаемой. Класс `mismatch`.
    Mismatch(String),
}
