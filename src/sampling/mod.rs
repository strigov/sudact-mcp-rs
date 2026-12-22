//! Сбор выборки: план, дробление, отбор, веса, отчёт, задание (architecture.md, 9).
//!
//! # Как собирается выборка
//!
//! **1. Проверка.** Раздел — один из практических (`regular`, `magistrate`,
//! `arbitral`, `vsrf`); `n` — от 1 до предела сервера (по умолчанию 50, не
//! больше 200); задан хотя бы один из `query`, `article`, `court`, `judge`,
//! `area`. Фильтр, который раздел не поддерживает, — ошибка: у задания один
//! раздел, и молча отбросить фильтр нельзя. Статья приводится к каноническому
//! виду автодополнением сайта (нет вариантов — `unknown_filter_value`, несколько
//! — `invalid_argument` со списком). Бюджет задания — меньшее из предела сервера
//! (300), `max_requests` и остатка суточного потолка; модель может его только
//! уменьшить.
//!
//! **2. Номер задания** — первые 16 шестнадцатеричных знаков SHA-256 от
//! канонического JSON `{section, query, n, mode, seed, with_texts}`. Повторный
//! запуск возвращает существующее задание (`existing: true`), пока оно не
//! удалено; `fresh: true` удаляет его и собирает заново.
//!
//! **3. Разведка** ([`recon`]). Первая страница всего запроса даёт N. N = 0 —
//! выборка пуста, задание не создаётся. Режимы `auto`, `random_pages`,
//! `stratified`: при точном N ≤ 500 — одна часть; иначе окна дат — диапазон
//! пользователя либо десять последних лет и окно «ранее» (1990 — конец года
//! «текущий − 10»). Окно с N > 500 или с нижней границей («более 100 000», Д8)
//! делится пополам (год → полугодие → квартал → месяц), пока хватает доли
//! бюджета на разведку (40 %; страница — `page_cost` запросов). Окно, которое
//! делить уже нельзя, — усечённая часть (страницы дальше 50-й недостижимы).
//! `by_region` дробит каскадом: регион (округ) → инстанция (все пять значений,
//! Д3) → год → … → месяц; `random` — одна часть без дробления.
//!
//! - **Сверка сумм (Д4):** после каждого дробления сумма N детей сравнивается с
//!   N родителя; расхождение — в `unallocated` (родитель с нижней границей не
//!   сверяется).
//! - **Сбой фильтра дат (Д9):** окно подозрительно, если (а) в нём найдено
//!   столько же, сколько у родителя, а соседние окна не пусты; (б) два соседних
//!   окна дали одинаковое N и одинаковую первую страницу; (в) больше половины
//!   карточек первой страницы датированы вне окна (раньше больше чем на 7 дней
//!   или позже больше чем на полгода). Окно, законно покрывающее весь корпус,
//!   не подозревается: соседи пусты, а соседи, сбойные по признаку (в) или с
//!   числом больше родительского, свидетелями для (а) не считаются; в паре (б)
//!   при датах, указывающих на одно окно, подозревается только оно.
//!   Подозрительные окна получают квоту 0 и перечисляются в отчёте.
//!
//! **4. Квоты (Д6)** ([`quota`]) — пропорционально N_h методом наибольшего
//! остатка, без «хотя бы одного» на часть; квота не больше достижимых карточек
//! min(N_h, 500); излишек делится между остальными частями.
//!
//! **5. Случайные страницы (9.1а).** В части достижимы P = min(50, ⌈N_h/10⌉)
//! страниц; из них равномерно выбираются k = min(P, ⌈n_h/m⌉) разных (m = 2
//! акта со страницы). Первая страница берётся из разведки. Карточки страницы
//! сортируются по идентификатору (Д5: порядок выдачи сайта не влияет), с
//! неё равномерно берутся min(m, остаток квоты, c) актов. Страница с
//! ослабленной выдачей не учитывается. Сбойная страница повторяется один раз
//! в конце; не получилась — часть не завершена (Д1), это не пустота.
//!
//! Если квоте нужны все страницы части (k = P: при m = 2 — когда N_h не больше
//! примерно 5·n_h), часть получается целиком, и предел m актов со страницы теряет
//! смысл (он нужен, когда страницы выбираются: акты одной страницы близки по
//! дате). Тогда акты берутся из общего пула карточек полученных страниц,
//! отсортированного по идентификатору: t = min(n_h, R') случайных из R'.
//! Поэтому потолок квоты части — все её достижимые карточки min(N_h, 500).
//!
//! **Вес строки** = 1/π, π = (k/P)·(m/c), где k — сколько выбранных страниц
//! получено; в части, полученной целиком, π = (k/P)·(t/R'), при всех
//! полученных страницах вес = R'/t ≈ N_h/t. Σw оценивает число актов
//! достижимой выдачи части; взвешенная доля признака = Σw·x / Σw. В усечённой
//! части (N_h > 500) вес относится к достижимым ~500 актам. **Охват** =
//! Σ R_h / Σ N_h по частям с точным N_h (R_h — получено карточек).
//!
//! **6. Полное листание** (`random`, `stratified`, `by_region`) — страницы
//! подряд до страницы без новых актов, двух пустых подряд, повтора первого акта,
//! набора N_h или 50-й страницы; затем выбор из пула, отсортированного по
//! идентификатору; вес w_h = N_h / n_h.
//!
//! **7. Случайность.** Свой генератор xoshiro256** ([`rng`]) с зерном из
//! SHA-256 от `seed`, ключа части и назначения: выборка не зависит от версий
//! зависимостей, порядка выдачи сайта и порядка получения страниц.
//!
//! **8. Задание.** Запуск проверяет параметры, за несколько секунд разведывает
//! первую страницу (или берёт разведку недавнего плана из памяти), сохраняет
//! задание и сразу отвечает `queued`. Работа идёт в одном фоновом обработчике
//! (задания по очереди), все запросы — фоновой полосой; к токену отмены вызова
//! задание не привязано: запись задания и сигнал обработчику идут отдельной
//! задачей, а обработчик и сам проверяет очередь раз в 30 с. Получение
//! останавливается, когда следующая операция превысила бы бюджет
//! (`budget_exhausted`, задание `done` с собранным), при блокировке (`failed`,
//! `upstream_blocked`, отчёт по собранному) и при исчерпании суточного
//! потолка. Отменённое задание со строками получает отчёт по собранному до
//! отмены (без запросов к сайту). Страницы, строки и тексты пишутся в SQLite
//! сразу; после перезапуска [`Sampler::resume_pending`] продолжает задание, не
//! запрашивая сохранённое повторно. Через срок хранения (24 ч) после завершения
//! задание удаляется целиком, вместе с параметрами.
//!
//! **Несколько процессов на одной базе** (по `serve` на сеанс клиента, команды
//! `jobs`): задание выполняется под арендой в таблице `jobs` — владелец и срок
//! (2 мин), продлеваемый каждые 30 с. Пока аренда действует, другой процесс
//! это задание не берёт и не начинает другое: задания базы идут по очереди и
//! между процессами, бюджет задания не тратится дважды. Аренда упавшего
//! процесса истекает, и задание продолжает любой процесс; исполнитель,
//! потерявший аренду, больше ничего не пишет и останавливается.
//!
//! Запросы считаются по операциям: страница выдачи — `page_cost` (2), текст —
//! 1; это оценка, отчёт об этом говорит. В журнал не попадают ни запрос, ни
//! фильтры, ни номер задания (это хэш параметров).

mod collect;
mod fetch;
mod params;
mod quota;
mod recon;
mod report;
mod rng;
mod runner;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::api::*;
use crate::domain::{Card, Dicts, ErrorCode, Header, ToolError};
use crate::services::trim_card;
use crate::store::jobs::{self, JobRecord, PageRecord};
use crate::store::{Store, db_time, from_db_time};
use crate::upstream::Upstream;

use fetch::{Fetcher, Halt, StoredPage};
use params::{JobParams, Validated};
use recon::{Recon, Tree};

/// Срок разведки плана (`dry_run`): между страницами проверяется время.
const PLAN_SOFT: Duration = Duration::from_secs(40);
/// Жёсткий срок плана: страница, начатая до 40 с, ждётся не дольше этого.
const PLAN_HARD: Duration = Duration::from_secs(50);
/// Разведка при запуске задания: ответ — за несколько секунд.
const START_SOFT: Duration = Duration::from_secs(5);
const START_HARD: Duration = Duration::from_secs(8);
/// Сколько хранить в памяти разведку плана для следующего запуска.
const PLAN_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const PLAN_CACHE_MAX: usize = 16;
/// Строк на страницу ответа `sudact_sample_rows`.
const ROWS_WITH_TEXT: u32 = 5;
const ROWS_WITHOUT_TEXT: u32 = 50;
/// Строки с весами есть, а отчёта нет (задание остановлено до него и отчёт
/// по сохранённому не построен): обязательные оговорки — здесь.
const NO_REPORT: &str = "Отчёта о методике нет: задание остановлено до него. Строки с весами — \
     оценочная статистика по доступной выборке, не генеральная; усечение частей, охват и формула \
     веса неизвестны. Для статистики соберите заново: sudact_sample_start с fresh: true; строки \
     доступны до expires_at.";

/// Настройки сбора выборки.
#[derive(Debug, Clone, PartialEq)]
pub struct SamplerConfig {
    /// Предел запросов на задание (по умолчанию 300).
    pub job_max_requests: u32,
    /// Размер выборки по умолчанию (50).
    pub default_n: u32,
    /// Наибольший размер выборки (200).
    pub max_n: u32,
    /// Сколько хранить завершённое задание (24 ч).
    pub retention: Duration,
    /// Частота запросов к sudact — для оценки времени.
    pub rate_per_sec: f64,
    /// Актов с одной случайной страницы (2).
    pub per_page: u32,
    /// Запросов на страницу выдачи — для оценки и учёта (2).
    pub page_cost: u32,
    /// Срок аренды задания (2 мин): владелец продлевает её каждую четверть
    /// срока; аренда упавшего процесса истекает, и задание берёт другой.
    pub lease_ttl: Duration,
    /// Как часто свободный обработчик сам проверяет очередь (30 с): задания,
    /// поставленные другим процессом или с истёкшей арендой.
    pub poll_interval: Duration,
}

impl Default for SamplerConfig {
    fn default() -> Self {
        SamplerConfig {
            job_max_requests: 300,
            default_n: 50,
            max_n: 200,
            retention: Duration::from_secs(24 * 60 * 60),
            rate_per_sec: 1.0,
            per_page: 2,
            page_cost: 2,
            lease_ttl: Duration::from_secs(120),
            poll_interval: Duration::from_secs(30),
        }
    }
}

/// Остаток суточного потолка запросов сервера.
pub type DailyRemainingFn = Arc<dyn Fn() -> u32 + Send + Sync>;

/// Источник времени (в тестах подменяется).
pub type ClockFn = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Зависимости сбора выборки.
pub struct SamplerDeps {
    pub cfg: SamplerConfig,
    pub upstream: Arc<dyn Upstream>,
    pub store: Store,
    pub dicts: Arc<Dicts>,
    pub daily_remaining: DailyRemainingFn,
    /// Часы для тестов; `None` — системное время.
    pub now: Option<ClockFn>,
}

/// Разведка недавнего плана: страницы, которые запуск возьмёт без запросов.
struct CachedPlan {
    at: tokio::time::Instant,
    pages: HashMap<(String, u32), StoredPage>,
}

/// Общее состояние фасада и фонового обработчика.
pub(crate) struct Shared {
    cfg: SamplerConfig,
    upstream: Arc<dyn Upstream>,
    store: Store,
    dicts: Arc<Dicts>,
    daily_remaining: DailyRemainingFn,
    clock: ClockFn,
    /// Владелец аренды заданий — этот экземпляр (случайный номер; о запросах
    /// ничего не говорит).
    owner: String,
    /// Будит обработчик: появилось задание.
    wake: Notify,
    /// Обработчик закончил задание.
    job_done: Notify,
    /// Выполняемое задание и его токен отмены.
    active: Mutex<Option<(String, CancellationToken)>>,
    plans: Mutex<HashMap<String, CachedPlan>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    fn retention(&self) -> chrono::Duration {
        chrono::Duration::from_std(self.cfg.retention).unwrap_or(chrono::Duration::days(1))
    }

    fn set_active(&self, job_id: &str, token: CancellationToken) {
        *lock(&self.active) = Some((job_id.to_string(), token));
    }

    fn clear_active(&self, job_id: &str) {
        let mut a = lock(&self.active);
        if a.as_ref().is_some_and(|(id, _)| id == job_id) {
            *a = None;
        }
    }

    /// Останавливает выполняемое задание `job_id`, если оно выполняется.
    fn cancel_active(&self, job_id: &str) {
        if let Some((id, t)) = lock(&self.active).as_ref()
            && id == job_id
        {
            t.cancel();
        }
    }

    fn cached_plan(&self, job_id: &str) -> Vec<((String, u32), StoredPage)> {
        let mut plans = lock(&self.plans);
        plans.retain(|_, p| p.at.elapsed() < PLAN_CACHE_TTL);
        plans
            .get(job_id)
            .map(|p| {
                p.pages
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn remember_plan(&self, job_id: &str, f: &Fetcher) {
        let pages: HashMap<(String, u32), StoredPage> = f
            .all_pages()
            .into_iter()
            .filter(|(_, _, sp)| sp.status != fetch::PageStatus::Failed)
            .map(|(k, p, sp)| ((k, p), sp))
            .collect();
        let mut plans = lock(&self.plans);
        plans.retain(|_, p| p.at.elapsed() < PLAN_CACHE_TTL);
        if plans.len() >= PLAN_CACHE_MAX
            && !plans.contains_key(job_id)
            && let Some(oldest) = plans
                .iter()
                .min_by_key(|(_, p)| p.at)
                .map(|(k, _)| k.clone())
        {
            plans.remove(&oldest);
        }
        plans.insert(
            job_id.to_string(),
            CachedPlan {
                at: tokio::time::Instant::now(),
                pages,
            },
        );
    }

    fn forget_plan(&self, job_id: &str) {
        lock(&self.plans).remove(job_id);
    }
}

struct Inner {
    shared: Arc<Shared>,
    worker: Mutex<Option<JoinHandle<()>>>,
    on_removed: Mutex<Option<JobsRemovedFn>>,
}

/// Вызывается после того, как этот процесс удалил задание (`jobs delete`,
/// `fresh: true`, истёкшее задание при обращении к нему): выгрузки
/// удалённого задания убираются сразу, не дожидаясь обхода обслуживания.
pub type JobsRemovedFn = Arc<dyn Fn() -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

/// Метка выгрузки задания (`export::JobTag::key`): хэш номера задания и
/// номера исполнения. У пересозданного задания (`fresh: true`) метка другая;
/// ни запроса, ни номера задания по ней не узнать.
pub fn export_key(job_id: &str, run_id: i64) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"sudact-export\0");
    h.update(job_id.as_bytes());
    h.update(b"\0");
    h.update(run_id.to_le_bytes());
    let mut key = hex::encode(h.finalize());
    key.truncate(32);
    key
}

/// Задания базы `store` для обслуживания выгрузок по ссылке
/// ([`LinkStore::cleanup_with`](crate::export::LinkStore::cleanup_with)).
/// `as_of` — момент до чтения: выгрузки, созданные позже, не трогаются.
pub async fn live_export_jobs(
    store: &Store,
    as_of: DateTime<Utc>,
) -> anyhow::Result<crate::export::LiveJobs> {
    let id = store.instance_id().await?;
    let runs = store.call(|c| jobs::run_ids(c)).await?;
    Ok(crate::export::LiveJobs {
        store: id,
        keys: runs.iter().map(|(j, r)| export_key(j, *r)).collect(),
        as_of,
    })
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(h) = lock(&self.worker).take() {
            h.abort();
        }
    }
}

/// Фасад заданий сбора выборки. Дёшево клонируется. Когда удалена последняя
/// копия, фоновый обработчик останавливается (незавершённое задание
/// продолжится после [`Sampler::resume_pending`] в новом экземпляре).
#[derive(Clone)]
pub struct Sampler {
    inner: Arc<Inner>,
}

fn store_error(e: anyhow::Error) -> ToolError {
    tracing::warn!(error = %e, "хранилище заданий недоступно");
    ToolError::internal("Хранилище заданий недоступно.")
        .with_action("Повторите позже; если ошибка повторяется, сообщите владельцу сервера.")
}

fn job_not_found(job_id: &str) -> ToolError {
    ToolError::new(
        ErrorCode::JobNotFound,
        format!(
            "Задание {job_id} не найдено: его не было или оно удалено (задание хранится 24 ч после завершения)."
        ),
    )
    .with_action("Запустите сбор заново: sudact_sample_start с теми же параметрами и seed.")
}

fn rfc3339(ms: i64) -> String {
    from_db_time(ms).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn state_of(s: &str) -> JobState {
    match s {
        "queued" => JobState::Queued,
        "running" => JobState::Running,
        "done" => JobState::Done,
        "cancelled" => JobState::Cancelled,
        _ => JobState::Failed,
    }
}

fn parse_json<T: serde::de::DeserializeOwned>(s: &Option<String>) -> Option<T> {
    s.as_deref().and_then(|s| serde_json::from_str(s).ok())
}

/// Ответ `sudact_sample_status` по записи задания.
fn status_output(rec: &JobRecord, with_report: bool) -> SampleStatusOutput {
    let state = state_of(&rec.state);
    let progress: JobProgress = parse_json(&rec.progress_json).unwrap_or_default();
    let mut notes = Vec::new();
    match state {
        JobState::Queued => {
            notes.push("Задание ждёт очереди: задания выполняются по одному.".to_string())
        }
        JobState::Running if progress.parts_total == 0 => {
            notes.push("Идёт разведка: число найденного по частям.".to_string())
        }
        JobState::Running if progress.rows_selected > 0 => {
            notes.push("Строки отобраны; идёт получение текстов.".to_string())
        }
        JobState::Running => notes.push("Идёт отбор: случайные страницы частей.".to_string()),
        _ => {}
    }
    if state.is_finished() && rec.report_json.is_none() && progress.rows_selected > 0 {
        notes.push(NO_REPORT.to_string());
    } else if state.is_finished() {
        notes.push(
            "Заберите отчёт и строки (sudact_sample_rows) до expires_at: затем задание удаляется целиком."
                .to_string(),
        );
    }
    if !state.is_finished()
        && let Some(plan) = parse_json::<SamplePlan>(&rec.plan_json)
    {
        let found = plan
            .total_found
            .map(|t| {
                if plan.total_is_lower_bound {
                    format!("более {t}")
                } else {
                    t.to_string()
                }
            })
            .unwrap_or_else(|| "ещё неизвестно".into());
        notes.push(format!(
            "План: найдено {found}; частей {}; запросов ≈ {} при бюджете {}.",
            plan.parts_expected, plan.requests_estimate, plan.budget
        ));
    }
    SampleStatusOutput {
        job_id: rec.job_id.clone(),
        state,
        progress,
        created_at: rfc3339(rec.created_at),
        finished_at: rec.finished_at.map(rfc3339),
        expires_at: rec.expires_at.map(rfc3339),
        report: if with_report {
            parse_json(&rec.report_json)
        } else {
            None
        },
        error: parse_json(&rec.error_json),
        notes,
        truncated: false,
    }
}

/// Строка для ответа. Без текста (`with_text = false`) — без шапки и
/// резолютива, но с причиной, по которой текста нет (`text_error`): она
/// короткая, а по ней считают строки, исключённые из кодирования.
fn row_output(r: jobs::RowRecord, with_text: bool) -> Option<SampleRow> {
    let card: Card = trim_card(serde_json::from_str(&r.card_json).ok()?);
    let (header, text_excerpt) = if with_text {
        (
            r.header_json
                .as_deref()
                .and_then(|h| serde_json::from_str::<Header>(h).ok()),
            r.text_excerpt,
        )
    } else {
        (None, None)
    };
    Some(SampleRow {
        index: r.row_index,
        part: r.part_label,
        weight: r.weight,
        card,
        header,
        text_excerpt,
        text_error: r.text_error,
    })
}

/// Случайный номер экземпляра обработчика — владельца аренды заданий.
/// Различает процессы на одном файле базы и экземпляры в одном процессе.
fn new_owner_id() -> String {
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut h = Sha256::new();
    h.update(std::process::id().to_le_bytes());
    h.update(nanos.to_le_bytes());
    h.update(SEQ.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    let mut id = hex::encode(h.finalize());
    id.truncate(16);
    id
}

/// Монотонный номер исполнения задания.
fn new_run_id(now: DateTime<Utc>) -> i64 {
    use std::sync::atomic::{AtomicI64, Ordering};
    static LAST: AtomicI64 = AtomicI64::new(0);
    let t = now.timestamp_micros();
    // Цикл CAS вместо `fetch_update`: тот устарел, а `try_update` новее MSRV.
    let mut prev = LAST.load(Ordering::Relaxed);
    loop {
        let next = t.max(prev.saturating_add(1));
        match LAST.compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(p) => prev = p,
        }
    }
}

impl Sampler {
    /// Создаёт фасад и регистрирует в хранилище очистку завершённых заданий:
    /// задание старше срока хранения удаляется целиком — строки, страницы,
    /// части и параметры. Фоновый обработчик запускается при первом запуске
    /// задания или вызовом [`Sampler::resume_pending`].
    pub fn new(deps: SamplerDeps) -> Sampler {
        let retention =
            chrono::Duration::from_std(deps.cfg.retention).unwrap_or(chrono::Duration::days(1));
        deps.store.add_cleanup_hook(Arc::new(move |conn, now| {
            jobs::delete_finished_before(conn, db_time(now - retention))
        }));
        let clock = deps.now.unwrap_or_else(|| Arc::new(Utc::now));
        Sampler {
            inner: Arc::new(Inner {
                shared: Arc::new(Shared {
                    cfg: deps.cfg,
                    upstream: deps.upstream,
                    store: deps.store,
                    dicts: deps.dicts,
                    daily_remaining: deps.daily_remaining,
                    clock,
                    owner: new_owner_id(),
                    wake: Notify::new(),
                    job_done: Notify::new(),
                    active: Mutex::new(None),
                    plans: Mutex::new(HashMap::new()),
                }),
                worker: Mutex::new(None),
                on_removed: Mutex::new(None),
            }),
        }
    }

    fn sh(&self) -> &Arc<Shared> {
        &self.inner.shared
    }

    /// Что сделать после удаления задания этим процессом ([`JobsRemovedFn`]).
    pub fn on_jobs_removed(&self, f: JobsRemovedFn) {
        *lock(&self.inner.on_removed) = Some(f);
    }

    async fn jobs_removed(&self) {
        let f = lock(&self.inner.on_removed).clone();
        if let Some(f) = f {
            f().await;
        }
    }

    /// Запускает фоновый обработчик, если он ещё не запущен (нужна среда tokio).
    fn ensure_worker(&self) {
        let mut w = lock(&self.inner.worker);
        if w.as_ref().is_none_or(|h| h.is_finished()) {
            *w = Some(tokio::spawn(runner::worker(Arc::clone(self.sh()))));
        }
    }

    /// После перезапуска: запускает фоновый обработчик, который продолжит
    /// задания в состоянии `queued` и `running` с места остановки. Задание,
    /// которое выполняет другой процесс на той же базе (действующая аренда),
    /// не берётся; аренда упавшего процесса истекает через `lease_ttl`, и
    /// обработчик подхватывает задание при очередной проверке очереди.
    /// Возвращённая задача завершается, когда все задания, ждавшие на момент
    /// вызова, завершены или удалены (кем угодно; или фасад удалён); её можно
    /// не ждать. Вызывать внутри среды tokio.
    pub fn resume_pending(&self) -> JoinHandle<()> {
        self.ensure_worker();
        self.sh().wake.notify_one();
        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let sh = Arc::clone(self.sh());
        tokio::spawn(async move {
            let ids = match sh.store.call(|c| jobs::active_ids(c)).await {
                Ok(ids) => ids,
                Err(e) => {
                    tracing::warn!(error = %e, "не удалось прочитать задания для продолжения");
                    return;
                }
            };
            if !ids.is_empty() {
                tracing::info!(jobs = ids.len(), "продолжение заданий сбора выборки");
            }
            loop {
                let notified = sh.job_done.notified();
                let pending = ids.clone();
                let left = sh
                    .store
                    .call(move |c| {
                        let active = jobs::active_ids(c)?;
                        Ok(pending.iter().filter(|id| active.contains(id)).count())
                    })
                    .await
                    .unwrap_or(0);
                if left == 0 || weak.strong_count() == 0 {
                    return;
                }
                tokio::select! {
                    _ = notified => {}
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                }
            }
        })
    }

    /// Число заданий по состояниям — для `sudact_status`.
    pub async fn summary(&self) -> Option<serde_json::Value> {
        let counts = self
            .sh()
            .store
            .call(|c| jobs::counts_by_state(c))
            .await
            .ok()?;
        let mut map = serde_json::Map::new();
        let mut total = 0u64;
        for s in jobs::ACTIVE_STATES
            .iter()
            .chain(jobs::FINISHED_STATES.iter())
        {
            let n = counts.iter().find(|(k, _)| k == s).map_or(0, |(_, n)| *n);
            total += n;
            map.insert((*s).to_string(), n.into());
        }
        map.insert("total".into(), total.into());
        Some(serde_json::Value::Object(map))
    }

    async fn load(&self, job_id: &str) -> Result<Option<JobRecord>, ToolError> {
        let id = job_id.trim().to_string();
        self.sh()
            .store
            .call(move |c| jobs::get_job(c, &id))
            .await
            .map_err(store_error)
    }

    /// Существующее задание; истёкшее, но ещё не удалённое очисткой, удаляется.
    async fn existing(&self, job_id: &str) -> Result<Option<JobRecord>, ToolError> {
        let Some(rec) = self.load(job_id).await? else {
            return Ok(None);
        };
        let cutoff = db_time(self.sh().now() - self.sh().retention());
        if rec.finished_at.is_some_and(|f| f <= cutoff) && !rec.is_active() {
            let id = job_id.to_string();
            self.sh()
                .store
                .call(move |c| jobs::delete_job(c, &id))
                .await
                .map_err(store_error)?;
            self.jobs_removed().await;
            return Ok(None);
        }
        Ok(Some(rec))
    }

    /// `sudact_sample_start`: план (`dry_run`) или запуск задания в фоне.
    pub async fn start(
        &self,
        input: SampleStartInput,
        cancel: CancellationToken,
    ) -> Result<SampleStartOutput, ToolError> {
        let sh = Arc::clone(self.sh());
        let daily = (sh.daily_remaining)();
        let v = params::validate(
            input,
            &sh.cfg,
            &sh.dicts,
            sh.upstream.as_ref(),
            sh.now().date_naive(),
            daily,
        )
        .await?;
        let id = v.params.job_id();
        let existing = self.existing(&id).await?;
        if v.dry_run {
            return self.dry_run(v, id, existing, daily, cancel).await;
        }
        if let Some(rec) = &existing
            && !v.fresh
        {
            if rec.is_active() {
                // Запуск, создавший задание, мог оборваться до сигнала обработчику:
                // повтор будит его (лишний сигнал безвреден).
                self.ensure_worker();
                sh.wake.notify_one();
            }
            return Ok(existing_output(rec, &v.params, daily));
        }
        self.launch(v, id, existing, daily, cancel).await
    }

    /// Разведка для плана: страницы недавнего плана — из памяти.
    async fn plan_recon(
        &self,
        p: &JobParams,
        id: &str,
        soft: Duration,
        hard: Duration,
        cancel: CancellationToken,
    ) -> (Tree, Fetcher) {
        let sh = self.sh();
        let mut f = Fetcher::for_plan(
            Arc::clone(&sh.upstream),
            p.section,
            sh.cfg.page_cost,
            soft,
            hard,
            cancel,
        );
        for ((k, pg), sp) in sh.cached_plan(id) {
            f.insert(&k, pg, sp);
        }
        let tree = recon::reconnoitre(p, &sh.dicts, &mut f).await;
        sh.remember_plan(id, &f);
        (tree, f)
    }

    async fn dry_run(
        &self,
        v: Validated,
        id: String,
        existing: Option<JobRecord>,
        daily: u32,
        cancel: CancellationToken,
    ) -> Result<SampleStartOutput, ToolError> {
        let sh = Arc::clone(self.sh());
        let p = &v.params;
        let (tree, f) = self.plan_recon(p, &id, PLAN_SOFT, PLAN_HARD, cancel).await;
        if let Some(Halt::Blocked(e)) = &f.halt {
            return Err(ToolError::from(e.clone()));
        }
        let est = recon::estimate(p, &tree, sh.cfg.per_page, sh.cfg.page_cost);
        let plan = recon::plan(
            p,
            &tree,
            &est,
            daily,
            f.fetched_now.saturating_mul(sh.cfg.page_cost),
            sh.cfg.rate_per_sec,
        );
        let mut notes = v.notes.clone();
        notes.extend(plan_notes(&tree, &f, &plan, &est));
        if let Some(rec) = &existing {
            notes.push(format!(
                "Задание с такими параметрами уже есть: {} ({}). sudact_sample_start без dry_run вернёт его; fresh: true — собрать заново.",
                rec.job_id, rec.state
            ));
        }
        Ok(SampleStartOutput {
            job_id: None,
            state: None,
            existing: false,
            plan,
            notes,
        })
    }

    async fn launch(
        &self,
        v: Validated,
        id: String,
        existing: Option<JobRecord>,
        daily: u32,
        cancel: CancellationToken,
    ) -> Result<SampleStartOutput, ToolError> {
        let sh = Arc::clone(self.sh());
        let p = &v.params;
        if p.budget == 0 {
            return Err(ToolError::new(
                ErrorCode::BudgetExceeded,
                "Суточный потолок запросов сервера исчерпан: задание не запущено.",
            )
            .with_action("Повторите завтра; бюджет задаёт владелец сервера."));
        }
        let (tree, f) = self
            .plan_recon(p, &id, START_SOFT, START_HARD, cancel)
            .await;
        match &f.halt {
            Some(Halt::Blocked(e)) => return Err(ToolError::from(e.clone())),
            Some(Halt::DailyCap(what)) => {
                return Err(ToolError::new(
                    ErrorCode::BudgetExceeded,
                    format!("Исчерпан лимит запросов к sudact: {what}. Задание не запущено."),
                )
                .with_action("Повторите завтра; бюджет задаёт владелец сервера."));
            }
            _ => {}
        }
        let est = recon::estimate(p, &tree, sh.cfg.per_page, sh.cfg.page_cost);
        let used = f.fetched_now.saturating_mul(sh.cfg.page_cost);
        let plan = recon::plan(p, &tree, &est, daily, used, sh.cfg.rate_per_sec);
        let mut notes = v.notes.clone();
        match &tree.root().recon {
            Recon::Known(t) if t.count == 0 && !t.lower_bound => {
                notes.push(
                    "В sudact не найдено по этому запросу — выборка пуста; задание не создано."
                        .into(),
                );
                return Ok(SampleStartOutput {
                    job_id: None,
                    state: None,
                    existing: false,
                    plan,
                    notes,
                });
            }
            Recon::Failed(e) => {
                return Err(ToolError::new(
                    ErrorCode::UpstreamUnavailable,
                    format!(
                        "Число найденного по запросу не получено: {e}. {}",
                        crate::domain::error::NOT_ABSENCE
                    ),
                )
                .with_action("Повторите запуск позже."));
            }
            Recon::Known(_) if !plan.fits_budget => {
                return Err(ToolError::new(
                    ErrorCode::BudgetExceeded,
                    format!(
                        "Оценка {} запросов превышает бюджет задания {} запросов.",
                        plan.requests_estimate, plan.budget
                    ),
                )
                .with_action(
                    "Уменьшите n или выберите random_pages; бюджет задаёт владелец сервера.",
                ));
            }
            _ => {}
        }
        if existing.is_some() {
            // Сначала база: исполнитель, остановленный токеном, не возьмёт задание снова.
            let del = id.clone();
            sh.store
                .call(move |c| jobs::delete_job(c, &del))
                .await
                .map_err(store_error)?;
            sh.cancel_active(&id);
            // Выгрузки прежнего исполнения несут его параметры: прочь вместе с ним.
            self.jobs_removed().await;
        }
        let now = sh.now();
        let progress = JobProgress {
            budget: p.budget,
            parts_total: if est.rough { 0 } else { est.parts },
            eta_minutes: Some(plan.minutes_estimate),
            ..JobProgress::default()
        };
        let rec = JobRecord {
            job_id: id.clone(),
            run_id: new_run_id(now),
            params_json: serde_json::to_string(p).map_err(|e| {
                ToolError::internal(format!("Параметры задания не сериализуются: {e}."))
            })?,
            state: JobState::Queued.as_str().to_string(),
            created_at: db_time(now),
            started_at: None,
            finished_at: None,
            expires_at: None,
            plan_json: serde_json::to_string(&plan).ok(),
            progress_json: serde_json::to_string(&progress).ok(),
            report_json: None,
            error_json: None,
        };
        let pages: Vec<PageRecord> = f
            .all_pages()
            .into_iter()
            .map(|(k, pg, sp)| sp.to_record(&k, pg))
            .collect();
        // Запись задания и сигнал обработчику — одной отдельной задачей: если
        // вызов оборвут (отмена клиентом, срок диалога) после записи, сигнал
        // всё равно будет отправлен, и задание не останется без исполнителя.
        let this = self.clone();
        let insert_id = id.clone();
        let inserted = tokio::spawn(async move {
            let sh = this.sh();
            let inserted = sh
                .store
                .call(move |c| jobs::insert_job(c, &rec, &pages))
                .await?;
            if inserted {
                sh.forget_plan(&insert_id);
                this.ensure_worker();
                sh.wake.notify_one();
            }
            Ok::<bool, anyhow::Error>(inserted)
        })
        .await
        .map_err(|e| store_error(anyhow::anyhow!("запись задания прервалась: {e}")))?
        .map_err(store_error)?;
        if !inserted {
            // Одновременный запуск с теми же параметрами уже создал задание.
            if let Some(rec) = self.load(&id).await? {
                return Ok(existing_output(&rec, p, daily));
            }
            return Err(ToolError::internal("Задание не создано: повторите запуск."));
        }
        if est.rough || tree.interrupted || matches!(tree.root().recon, Recon::NotFetched) {
            notes.push(
                "План предварительный: разведка продолжится в задании; уточнённый план — в sudact_sample_status."
                    .into(),
            );
        }
        notes.push(
            "Задание идёт в фоне: ход — sudact_sample_status(job_id), строки — sudact_sample_rows. \
             Задание удаляется через 24 ч после завершения."
                .into(),
        );
        Ok(SampleStartOutput {
            job_id: Some(id),
            state: Some(JobState::Queued),
            existing: false,
            plan,
            notes,
        })
    }

    /// `sudact_sample_status`.
    pub async fn status(&self, input: SampleStatusInput) -> Result<SampleStatusOutput, ToolError> {
        let rec = self
            .load(&input.job_id)
            .await?
            .ok_or_else(|| job_not_found(input.job_id.trim()))?;
        Ok(status_output(&rec, true))
    }

    /// `sudact_sample_rows`.
    pub async fn rows(&self, input: SampleRowsInput) -> Result<SampleRowsOutput, ToolError> {
        let rec = self
            .load(&input.job_id)
            .await?
            .ok_or_else(|| job_not_found(input.job_id.trim()))?;
        // По умолчанию — строки без текста, по 50: тексты пяти строк стоят
        // контексту модели столько же, сколько полсотни карточек. Тексты —
        // только по явному with_text=true.
        let job_texts = serde_json::from_str::<JobParams>(&rec.params_json)
            .map(|p| p.with_texts)
            .unwrap_or(true);
        let with_text = input.with_text.unwrap_or(false);
        let limit = if with_text {
            ROWS_WITH_TEXT
        } else {
            ROWS_WITHOUT_TEXT
        };
        let offset = input.offset.unwrap_or(0);
        let id = rec.job_id.clone();
        let (total, rows) = self
            .sh()
            .store
            .call(move |c| {
                Ok((
                    jobs::count_rows(c, &id)?,
                    jobs::load_rows(c, &id, offset, limit)?,
                ))
            })
            .await
            .map_err(store_error)?;
        let rows: Vec<SampleRow> = rows
            .into_iter()
            .filter_map(|r| row_output(r, with_text))
            .collect();
        let shown = u32::try_from(rows.len()).unwrap_or(u32::MAX);
        let next_offset = (offset.saturating_add(shown) < total && shown > 0)
            .then(|| offset.saturating_add(shown));
        let state = state_of(&rec.state);
        let mut notes = Vec::new();
        if !state.is_finished() {
            notes.push(if job_texts {
                "Задание ещё выполняется: строки и тексты могут дополниться; состояние — sudact_sample_status."
                    .to_string()
            } else {
                "Задание ещё выполняется: строки могут дополниться; состояние — sudact_sample_status."
                    .to_string()
            });
        }
        if state.is_finished() && rec.report_json.is_none() && total > 0 {
            notes.push(NO_REPORT.to_string());
        }
        if total == 0 {
            notes.push(match state {
                JobState::Cancelled | JobState::Failed => {
                    "Строк нет: задание остановлено до отбора (причина — sudact_sample_status); это не значит, что актов нет."
                        .to_string()
                }
                _ => "Строк нет.".to_string(),
            });
        } else if offset >= total {
            notes.push(format!(
                "offset = {offset} за пределами: всего строк {total}."
            ));
        }
        if input.with_text.is_none() && job_texts && offset == 0 && !rows.is_empty() {
            // Один раз, на первой странице: тексты у задания есть, но не показаны.
            notes.push(
                "Строки без текста (по умолчанию); реквизиты из шапки и резолютивная часть — with_text=true, по 5 строк."
                    .to_string(),
            );
        }
        if with_text && !job_texts && total > 0 {
            notes.push(
                "Задание собрано без текстов (with_texts: false): текстов в строках не будет; акт — sudact_get_decision."
                    .to_string(),
            );
        } else if with_text
            && rows
                .iter()
                .any(|r| r.text_excerpt.is_none() && r.text_error.is_none())
        {
            notes.push(if state.is_finished() {
                "У части строк текста нет: задание завершилось, не получив его; акт — sudact_get_decision."
                    .to_string()
            } else {
                "У части строк текста ещё нет.".to_string()
            });
        }
        Ok(SampleRowsOutput {
            job_id: rec.job_id,
            offset,
            total_rows: total,
            rows,
            next_offset,
            notes,
            truncated: false,
        })
    }

    /// Отмена задания (команда `jobs cancel`; задачи MCP).
    pub async fn cancel(&self, job_id: &str) -> Result<SampleStatusOutput, ToolError> {
        let job_id = job_id.trim();
        let rec = self
            .load(job_id)
            .await?
            .ok_or_else(|| job_not_found(job_id))?;
        if !rec.is_active() {
            let mut out = status_output(&rec, true);
            out.notes
                .insert(0, "Задание уже завершено: отменять нечего.".to_string());
            return Ok(out);
        }
        let now = self.sh().now();
        let (finished, expires) = (db_time(now), db_time(now + self.sh().retention()));
        let id = job_id.to_string();
        // Текстов отменённого задания больше не будет: у строк без текста — причина.
        let with_texts = serde_json::from_str::<JobParams>(&rec.params_json)
            .map(|p| p.with_texts)
            .unwrap_or(true);
        let reason = with_texts.then_some(runner::CANCELLED_TEXT);
        self.sh()
            .store
            .call(move |c| jobs::cancel_job(c, &id, finished, expires, reason))
            .await
            .map_err(store_error)?;
        self.sh().cancel_active(job_id);
        // Отчёт по собранному до отмены: без него у строк с весами нет
        // обязательных оговорок. Не вышло — оговорки при чтении (NO_REPORT).
        if let Err(e) = runner::report_cancelled(self.sh(), job_id).await {
            tracing::warn!(error = %e, "отчёт отменённого задания не записан");
        }
        let rec = self
            .load(job_id)
            .await?
            .ok_or_else(|| job_not_found(job_id))?;
        let mut out = status_output(&rec, true);
        if rec.state == "cancelled" {
            out.notes.insert(
                0,
                if rec.report_json.is_some() {
                    "Задание отменено; отчёт и уже отобранные строки — по собранному до отмены, доступны до expires_at."
                } else {
                    "Задание отменено; уже отобранные строки доступны до expires_at."
                }
                .to_string(),
            );
        }
        Ok(out)
    }

    /// Удаление задания целиком (команда `jobs delete`); выгрузки задания
    /// по ссылке убирает обработчик [`Sampler::on_jobs_removed`].
    pub async fn delete(&self, job_id: &str) -> Result<(), ToolError> {
        let job_id = job_id.trim();
        let id = job_id.to_string();
        let removed = self
            .sh()
            .store
            .call(move |c| jobs::delete_job(c, &id))
            .await
            .map_err(store_error)?;
        self.sh().cancel_active(job_id);
        if removed {
            self.jobs_removed().await;
            Ok(())
        } else {
            Err(job_not_found(job_id))
        }
    }

    /// Строки задания для выгрузки (`sudact_export`): первые `max` строк без
    /// текстов (тексты актов выгрузка берёт из кэша), всего строк, состояние,
    /// отчёт о методике, если он построен, метка задания и момент его
    /// удаления (у выполняемого — сейчас плюс срок хранения: раньше оно не
    /// удалится). Нет задания или его срок истёк — `job_not_found`.
    pub async fn export_rows(&self, job_id: &str, max: u32) -> Result<JobRows, ToolError> {
        let rec = self
            .existing(job_id.trim())
            .await?
            .ok_or_else(|| job_not_found(job_id.trim()))?;
        let not_after = match rec.expires_at {
            Some(ms) => from_db_time(ms),
            None => self.sh().now() + self.sh().retention(),
        };
        let tag = crate::export::JobTag {
            store: self.sh().store.instance_id().await.map_err(store_error)?,
            key: export_key(&rec.job_id, rec.run_id),
        };
        let id = rec.job_id.clone();
        let (total, rows) = self
            .sh()
            .store
            .call(move |c| Ok((jobs::count_rows(c, &id)?, jobs::load_rows(c, &id, 0, max)?)))
            .await
            .map_err(store_error)?;
        Ok(JobRows {
            job_id: rec.job_id.clone(),
            state: state_of(&rec.state),
            total_rows: total,
            rows: rows
                .into_iter()
                .filter_map(|r| row_output(r, false))
                .collect(),
            report: parse_json(&rec.report_json),
            bound: crate::export::JobBound { tag, not_after },
        })
    }

    /// Все задания без отчётов (команда `jobs list`).
    pub async fn list(&self) -> Result<Vec<SampleStatusOutput>, ToolError> {
        let recs = self
            .sh()
            .store
            .call(|c| jobs::list_jobs(c))
            .await
            .map_err(store_error)?;
        Ok(recs.iter().map(|r| status_output(r, false)).collect())
    }
}

/// Ответ запуска, когда задание с теми же параметрами уже есть.
fn existing_output(rec: &JobRecord, p: &JobParams, daily: u32) -> SampleStartOutput {
    let plan = parse_json::<SamplePlan>(&rec.plan_json).unwrap_or_else(|| SamplePlan {
        section: p.section,
        mode: p.resolved_mode(),
        n: p.n,
        seed: p.seed,
        total_found: None,
        total_is_lower_bound: false,
        parts_expected: 0,
        requests_estimate: 0,
        minutes_estimate: 0,
        budget: p.budget,
        daily_remaining: daily,
        fits_budget: true,
        requests_used_for_plan: 0,
    });
    SampleStartOutput {
        job_id: Some(rec.job_id.clone()),
        state: Some(state_of(&rec.state)),
        existing: true,
        plan,
        notes: vec![format!(
            "Задание с такими параметрами уже есть (состояние {}): ход и отчёт — sudact_sample_status, строки — sudact_sample_rows. Собрать заново — fresh: true.",
            rec.state
        )],
    }
}

/// Примечания плана: прерванная разведка, пустая выдача, подозрения, бюджет.
fn plan_notes(tree: &Tree, f: &Fetcher, plan: &SamplePlan, est: &recon::Estimate) -> Vec<String> {
    let mut notes = Vec::new();
    match &tree.root().recon {
        Recon::Known(t) if t.count == 0 && !t.lower_bound => {
            notes.push("В sudact не найдено по этому запросу — выборка пуста.".to_string());
            return notes;
        }
        Recon::Failed(e) => notes.push(format!(
            "Число найденного по запросу не получено: {e}. Оценка предварительная."
        )),
        _ => {}
    }
    match &f.halt {
        Some(Halt::Deadline) => notes.push(
            "Разведка не завершена за отведённое время: оценка для неразведанных окон приблизительная. \
             Полученные страницы в кэше — повторный план или запуск их не запрашивают."
                .to_string(),
        ),
        Some(Halt::DailyCap(_)) => notes.push(
            "Суточный потолок запросов сервера исчерпан: разведка остановлена.".to_string(),
        ),
        Some(Halt::Cancelled) => notes.push("Разведка прервана отменой вызова.".to_string()),
        _ => {}
    }
    if est.rough && f.halt.is_none() {
        notes.push("Оценка приблизительная: не все части разведаны.".to_string());
    }
    if tree.cap_hit {
        notes.push(
            "Доля бюджета на разведку (40 %) исчерпана: часть окон больше 500 не раздроблена и будет усечена."
                .to_string(),
        );
    }
    let suspects: Vec<String> = tree
        .suspects()
        .into_iter()
        .map(|i| tree.nodes[i].label.clone())
        .collect();
    if !suspects.is_empty() {
        notes.push(format!(
            "Подозрение на сбой фильтра дат: {} — эти окна будут исключены из отбора.",
            suspects.join("; ")
        ));
    }
    if !tree.unallocated.is_empty() {
        notes.push(format!(
            "Суммы при дроблении не сошлись в {} местах — будет указано в отчёте.",
            tree.unallocated.len()
        ));
    }
    if !plan.fits_budget {
        notes.push(
            "Оценка превышает бюджет задания: уменьшите n или выберите random_pages; бюджет задаёт владелец сервера."
                .to_string(),
        );
    }
    notes
}
