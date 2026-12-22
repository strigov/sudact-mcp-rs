//! Отчёт о методике (architecture.md, 9.3 и 9.4): всё, что нужно перенести в справку.

use chrono::NaiveDate;

use super::SamplerConfig;
use super::collect::Collection;
use super::fetch::Halt;
use super::params::JobParams;
use super::recon::Tree;
use crate::api::{PartReport, SampleMode, SampleReport};
use crate::domain::dates::iso_date;

/// Обязательная оговорка.
pub(crate) const NOT_GENERAL: &str = "Оценочная статистика по доступной выборке, не генеральная.";

/// Формула веса для режима.
pub(crate) fn weight_formula(mode: SampleMode, per_page: u32) -> String {
    match mode {
        SampleMode::Random | SampleMode::Stratified | SampleMode::ByRegion => {
            "Полное листание частей: вес строки части h = N_h / n_h (найдено сайтом / отобрано в части). \
             Взвешенная доля признака = Σw·x / Σw. Если получено меньше найденного (R_h < N_h), отбор \
             шёл только из того, что сайт отдал, и вес этого не исправляет — часть помечена усечённой."
                .to_string()
        }
        _ => format!(
            "Случайные страницы: в части h достижимы P = min(50, ⌈N_h/10⌉) страниц выдачи; случайно \
             выбрано k страниц (k — сколько выбранных страниц удалось получить), с каждой — m ≤ {per_page} \
             актов из c карточек страницы. Вероятность попасть в выборку π = (k/P)·(m/c); вес строки = 1/π — \
             сколько актов достижимой выдачи части представляет строка (у каждой строки свой вес, в части \
             показан средний). Если квоте части нужны все P страниц (малая часть), часть получается целиком \
             и t актов берутся из общего пула R' карточек полученных страниц, без предела m со страницы: \
             π = (k/P)·(t/R'), при всех полученных страницах вес = R'/t. Взвешенная доля признака = \
             Σw·x / Σw. В усечённых частях (найдено больше 500) вес относится к достижимым первым ~500 актам, \
             а не ко всему найденному."
        ),
    }
}

fn labels(parts: &[&str]) -> String {
    parts.join("; ")
}

/// Сколько запросов потрачено (по оценке).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Spent {
    /// Самим заданием — в счёт его бюджета.
    pub job: u32,
    /// Разведкой плана (`dry_run`, запуск), которую задание взяло без запросов.
    pub plan: u32,
}

/// Строит отчёт.
pub(crate) fn build(
    p: &JobParams,
    cfg: &SamplerConfig,
    tree: &Tree,
    coll: &Collection,
    spent: Spent,
    halt: Option<&Halt>,
    collected_at: NaiveDate,
) -> SampleReport {
    let (per_page, page_cost) = (cfg.per_page, cfg.page_cost);
    let mode = p.resolved_mode();
    let parts: Vec<PartReport> = coll
        .parts
        .iter()
        .map(|pt| PartReport {
            label: pt.label.clone(),
            found: pt.found.map(|t| t.count),
            found_is_lower_bound: pt.found.is_some_and(|t| t.lower_bound),
            pages_reachable: pt.reachable,
            pages_fetched: pt.fetched,
            retrieved: pt.retrieved,
            quota: pt.quota,
            selected: pt.selected,
            weight: pt.mean_weight(),
            truncated: pt.truncated(coll.full_listing),
            incomplete: pt.incomplete(),
            date_filter_suspect: pt.suspect.is_some(),
            notes: pt.notes.clone(),
        })
        .collect();
    let exact = |pt: &&super::collect::PartRun| {
        pt.suspect.is_none() && pt.found.is_some_and(|t| !t.lower_bound)
    };
    let found_exact_sum: u64 = coll
        .parts
        .iter()
        .filter(exact)
        .filter_map(|pt| pt.found.map(|t| t.count))
        .sum();
    let retrieved_exact: u64 = coll
        .parts
        .iter()
        .filter(exact)
        .map(|pt| pt.retrieved as u64)
        .sum();
    let coverage = (found_exact_sum > 0).then(|| retrieved_exact as f64 / found_exact_sum as f64);
    let lower: Vec<&str> = coll
        .parts
        .iter()
        .filter(|pt| pt.found.is_some_and(|t| t.lower_bound))
        .map(|pt| pt.label.as_str())
        .collect();
    let truncated: Vec<&str> = coll
        .parts
        .iter()
        .filter(|pt| pt.truncated(coll.full_listing))
        .map(|pt| pt.label.as_str())
        .collect();
    let incomplete: Vec<&str> = coll
        .parts
        .iter()
        .filter(|pt| pt.incomplete())
        .map(|pt| pt.label.as_str())
        .collect();
    let suspect: Vec<String> = coll
        .parts
        .iter()
        .filter(|pt| pt.suspect.is_some())
        .map(|pt| pt.label.clone())
        .collect();
    let selected_sum: u32 = coll.parts.iter().map(|pt| pt.selected).sum();
    let retrieved_sum: u64 = coll.parts.iter().map(|pt| pt.retrieved as u64).sum();
    let budget_exhausted = halt.is_some_and(Halt::is_budget);

    let mut caveats = vec![
        NOT_GENERAL.to_string(),
        format!(
            "Дата сбора: {}. Состав выдачи sudact со временем меняется: повторный сбор с тем же seed может дать другую выборку.",
            iso_date(collected_at)
        ),
    ];
    let root_total = tree.root().found();
    if root_total.is_some_and(|t| t.count == 0 && !t.lower_bound) {
        caveats.push("В sudact не найдено по этому запросу — выборка пуста.".to_string());
    }
    if !truncated.is_empty() {
        caveats.push(format!(
            "Усечены части: {}. Страницы выдачи дальше 50-й недостижимы (или получено меньше найденного): \
             отбор шёл из достижимой части выдачи, вес относится к ней, а не ко всему найденному.",
            labels(&truncated)
        ));
    }
    if !incomplete.is_empty() {
        caveats.push(format!(
            "Не завершены части: {}. Часть страниц не получена (сбой sudact, бюджет или остановка задания); \
             это не означает, что актов там нет.",
            labels(&incomplete)
        ));
    }
    let hollow: usize = coll.parts.iter().map(|pt| pt.hollow.len()).sum();
    if hollow > 0 {
        let fetched: u32 = coll.parts.iter().map(|pt| pt.fetched).sum();
        caveats.push(format!(
            "Пустых страниц выдачи — {hollow} из {fetched} полученных: sudact считает найденными и акты, которых \
             не показывает. Число найденного поэтому завышено, а выборка относится к видимой части выдачи."
        ));
    }
    if !suspect.is_empty() {
        caveats.push(format!(
            "Исключены из отбора окна с подозрением на сбой фильтра дат: {}. Сайт, вероятно, проигнорировал \
             даты (число найденного или первая страница совпали с соседним окном или родительской частью, \
             либо даты в заголовках вне окна); эти окна не входят в охват и суммы найденного.",
            suspect.join("; ")
        ));
    }
    if !lower.is_empty() {
        caveats.push(format!(
            "В частях {} сайт сообщил число найденного нижней границей («более …»): они не входят в расчёт \
             охвата, а их вес занижен.",
            labels(&lower)
        ));
    }
    if !tree.unallocated.is_empty() {
        caveats.push(
            "Сумма найденного по дочерним частям не совпала с родительской (см. unallocated): часть актов \
             могла не попасть ни в одну часть или попасть в несколько."
                .to_string(),
        );
    }
    if selected_sum < p.n && root_total.is_some_and(|t| t.count > 0) {
        caveats.push(format!(
            "Отобрано {selected_sum} актов из запрошенных {}.",
            p.n
        ));
    }
    if coll.duplicates > 0 {
        caveats.push(format!(
            "Повторы удалены: {} карточек уже были отобраны в других частях или повторялись на странице.",
            coll.duplicates
        ));
    }
    match halt {
        Some(Halt::Budget) => caveats.push(format!(
            "Бюджет задания ({} запросов) исчерпан: задание завершено с тем, что собрано.",
            p.budget
        )),
        Some(Halt::DailyCap(_)) => caveats.push(
            "Исчерпан суточный потолок запросов сервера: задание завершено с тем, что собрано.".to_string(),
        ),
        Some(Halt::Blocked(_)) => caveats.push(
            "sudact ограничил доступ (капча или отказ): задание остановлено, отчёт — по собранному до остановки."
                .to_string(),
        ),
        Some(Halt::Cancelled) => caveats.push(
            "Задание отменено до завершения: отчёт и строки — по собранному до отмены. Чего нет (тексты, \
             строки сверх отобранного), то не получено, а не отсутствует."
                .to_string(),
        ),
        _ => {}
    }
    caveats.push(format!(
        "Число запросов — оценка: страница выдачи считается за {page_cost}, текст акта — за 1; фактическое \
         число HTTP-запросов (опросы, повторы, кэш) может отличаться."
    ));
    if spent.plan > 0 {
        caveats.push(format!(
            "Ещё около {} запросов потрачено на разведку при планировании; задание взяло её результат \
             и в свой бюджет эти запросы не засчитало.",
            spent.plan
        ));
    }

    SampleReport {
        section: p.section,
        query: p.echo.clone(),
        mode,
        seed: p.seed,
        n: p.n,
        collected_at: iso_date(collected_at),
        parts,
        found_exact_sum,
        parts_lower_bound: u32::try_from(lower.len()).unwrap_or(u32::MAX),
        retrieved_sum,
        selected_sum,
        coverage,
        unallocated: tree.unallocated.clone(),
        date_filter_suspect: suspect,
        requests_used: spent.job,
        budget: p.budget,
        budget_exhausted,
        weight_formula: weight_formula(mode, per_page),
        caveats,
    }
}
