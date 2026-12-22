//! Структуры, которые разбор получает со страниц sudact.

use chrono::NaiveDate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::ids::{DocId, EntityRef};
use super::section::Section;

/// Версия разбора. Увеличивается при любом изменении функций `parse::*`,
/// влияющем на результат: акты из кэша после этого перечитываются (architecture.md, 6).
pub const PARSER_VERSION: u32 = 6;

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
    /// Открытая ссылка `https://sudact.ru/раздел/doc/ID/`, у законодательства —
    /// `https://sudact.ru/law/<путь>/`.
    pub url: String,
    /// Сырой фрагмент текста вокруг найденных слов, без разметки.
    pub snippet: String,
    /// Раздел законодательства: где в акте найдены слова запроса — строки пути
    /// через « › » («Раздел III. … › Глава 23. … › Статья 330. …»). Не обязательно
    /// узел, на который ведёт ссылка.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub law_part: Option<String>,
    /// Дата из заголовка сайта. Служебное поле: только для признака сбоя фильтра дат
    /// и для выборок; в ответы инструментов как реквизит не выводится.
    #[serde(skip)]
    #[schemars(skip)]
    pub title_date: Option<NaiveDate>,
}

impl TotalFound {
    /// По числу найденного выдача идёт дальше `pages` полных страниц.
    pub fn reaches(self, pages: u32) -> bool {
        self.lower_bound || self.count > u64::from(pages) * SearchPage::SIZE
    }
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
    /// Карточек на полной странице выдачи.
    pub const SIZE: u64 = 10;

    /// Пропуск: карточек нет, хотя по числу найденного страница не за пределами
    /// выдачи. Сайт считает найденными и акты, которых не показывает, и отдаёт
    /// вместо них неполные и пустые страницы: конец выдачи — не здесь.
    pub fn is_gap(&self) -> bool {
        self.cards.is_empty()
            && !self.relaxed_fallback
            && self
                .total
                .is_some_and(|t| t.reaches(self.page.saturating_sub(1)))
    }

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
    /// Начало **последней** резолютивной части вне цитаты («РЕШИЛ:», «ПОСТАНОВИЛ:»,
    /// «ОПРЕДЕЛИЛ:», «ПРИГОВОРИЛ:», «ПРИКАЗЫВАЕТ:», в том числе вразрядку), если найдено.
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

/// Узел раздела законодательства: путь, заголовок, ссылка.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LawLink {
    pub doc_id: DocId,
    pub title: String,
    pub url: String,
}

/// Пункт оглавления: узел, его уровень относительно текущего (1 — прямой
/// потомок) и есть ли у него вложенные пункты.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LawTocEntry {
    #[serde(flatten)]
    pub link: LawLink,
    pub level: u8,
    #[serde(default)]
    pub has_children: bool,
}

/// Как назвать акты блока «документы по делу» ([`Decision::related`]). Номер
/// арбитражного дела один на страну. Номер общей юрисдикции повторяется в каждом
/// суде, а сайт собирает в блок одинаковые номера разных судов региона
/// (research.md, 7.1з): называть их актами того же дела нельзя.
pub fn related_title(section: Section) -> &'static str {
    match section {
        Section::Regular | Section::Magistrate => {
            "Акты региона с тем же номером дела — суд может быть другим, тогда это другое дело"
        }
        Section::Arbitral | Section::Vsrf | Section::Law => "Другие акты этого дела",
    }
}

/// Навигация страницы законодательства.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LawNav {
    /// Узлы над текущим: от корня акта вниз, без текущего узла.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub breadcrumbs: Vec<LawLink>,
    /// Предыдущий узел того же уровня (статья, глава).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<LawLink>,
    /// Следующий узел того же уровня.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<LawLink>,
    /// Оглавление вложенных узлов (может быть урезано сервисом).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contents: Vec<LawTocEntry>,
    /// Сколько пунктов оглавления было на странице.
    #[serde(default)]
    pub contents_total: usize,
    /// Статья, по которой на странице есть судебная практика: «330 ГК РФ» из
    /// заголовка «Судебная практика по статье 330 ГК РФ.», у федерального
    /// закона — «48 ФЗ от 13.07.2015 № 218-ФЗ».
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub practice_article: Option<String>,
}

/// Кодексы, статью которых фильтр `article` поиска принимает в виде
/// «<номер> <кодекс> РФ»: так её знает автодополнение sudact («330 ГК РФ»,
/// «81 ТК РФ», «143 НК РФ»).
const PRACTICE_CODES: &[&str] = &[
    "ГК", "НК", "УК", "ТК", "ЖК", "ЗК", "АПК", "ГПК", "КАС", "УПК", "СК", "БК", "УИК", "ВК", "ЛК",
    "ГрК", "ВЗК",
];

/// Ссылка на статью кодекса, которую примет фильтр `article` поиска:
/// «330 ГК РФ», «61.2 НК РФ» и «12.8 КОАП» (так КоАП пишет сайт; «12.8 КоАП
/// РФ» автодополнение не знает). Статью федерального закона («48 ФЗ от
/// 13.07.2015 № 218-ФЗ», «48 218-ФЗ») автодополнение тоже не знает.
pub fn is_code_article(s: &str) -> bool {
    let words: Vec<&str> = s.split_whitespace().collect();
    let num = match words.as_slice() {
        [num, "КОАП"] => num,
        [num, code, "РФ"] if PRACTICE_CODES.contains(code) => num,
        _ => return false,
    };
    num.split('.')
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

impl LawNav {
    /// Статья для готового вызова `sudact_search article`: только ссылка на
    /// статью кодекса ([`is_code_article`]); иначе `None` — практика есть
    /// только на странице sudact.
    pub fn practice_search_article(&self) -> Option<&str> {
        self.practice_article
            .as_deref()
            .filter(|a| is_code_article(a))
    }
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
    /// Блок «документы по делу». Сайт сводит его по номеру дела в пределах
    /// региона: см. [`related_title`].
    pub related: Vec<RelatedDoc>,
    pub links: PageLinks,
    pub parser_version: u32,
    /// Навигация страницы законодательства (только `section = law`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub law: Option<LawNav>,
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
    /// Сайт отказался искать: в выдаче сообщение формы «Произошла ошибка: …»
    /// (так sudact отвечает на название суда не из своего списка). Текст —
    /// сообщение сайта. Класс `rejected`: сайт исправен, ошибка во вводе.
    Rejected(String),
}
