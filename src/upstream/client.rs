//! Клиент sudact: единственное место, где идут HTTP-запросы к сайту
//! (architecture.md, 5).
//!
//! Путь каждого запроса: выключатель → место в очереди (полоса приоритета) →
//! ограничитель частоты → выключатель ещё раз → суточный потолок → отправка.
//! Ожидание места и ограничителя прерывается, как только выключатель
//! размыкается: пока он разомкнут, вызовы отвечают сразу (architecture.md, 5.5).
//! Разбор ответа поиска делают функции, переданные при создании
//! ([`Interpreters`]): так слой доступа не зависит от `parse`.
//!
//! В журнал и в состояние не попадают ни параметры запроса, ни адреса с ними,
//! ни их хэши (architecture.md, 12.3, 13).

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use chrono::NaiveDate;
use governor::DefaultDirectRateLimiter;
use reqwest::Url;
use reqwest::header::{ACCEPT, HeaderMap, HeaderName, HeaderValue, LOCATION, REFERER};
use reqwest::redirect;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::breaker::{Breaker, BreakerConfig, Pass, Rejection};
use super::budget::DailyBudget;
use super::config::UpstreamConfig;
use super::lock;
use super::queue::{LaneQueue, Slot};
use super::retry::{XorShift, next_poll_wait, retry_base, with_jitter};
use super::sequence::{Flights, SearchLanes};
use super::source::AjaxInterpreter;
use super::status::{QueueStatus, RequestStats, UpstreamStatus};
use super::urls::{
    AutocompleteKind, Endpoints, PageTarget, RequestKind, encode_pairs, redirect_allowed,
};
use crate::domain::{
    AjaxOutcome, PARSER_VERSION, Priority, ResponseClass, SearchPage, SearchPath, SearchRequest,
    Section, UpstreamError,
};

/// Предел цепочки перенаправлений. Каждый переход — отдельный запрос: он
/// проходит очередь, ограничитель частоты, выключатель и суточный потолок.
const MAX_REDIRECTS: usize = 3;

/// Сколько сроков восстановления всплеска фон уступает диалогу подряд.
const GIVE_WAY_LIMIT: u32 = 3;

/// Предел размера тела ответа: страница акта — сотни килобайт.
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

/// `Accept` запроса `doc_ajax` — как у скрипта сайта.
const ACCEPT_JSON: &str = "application/json, text/javascript, */*";

/// `Accept` страниц — как у браузера.
const ACCEPT_HTML: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

/// С какой длины адрес или заголовок запроса считается длинным: ответ 400 на
/// такой запрос приписывается его размеру (так nginx отвечает на слишком
/// длинный заголовок), а не сбою сайта. Обычный запрос в 2–4 слова с фильтрами
/// занимает несколько сотен байт.
const LONG_REQUEST_BYTES: usize = 2048;

/// Знаков в параметре `_` адреса `doc_ajax` (миллисекунды Unix).
const STAMP_DIGITS: usize = 13;

/// Функции разбора ответа адреса поиска.
#[derive(Debug, Clone, Copy)]
pub struct Interpreters {
    /// Ответ `doc_ajax`.
    pub ajax: AjaxInterpreter,
    /// Ответ запасного синхронного пути `/раздел/?параметры`.
    pub sync: AjaxInterpreter,
}

/// Клиент sudact. Дёшево клонируется: состояние общее.
#[derive(Clone)]
pub struct SudactClient {
    inner: Arc<Inner>,
}

impl fmt::Debug for SudactClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SudactClient")
            .field("base_url", &self.inner.urls.base())
            .finish_non_exhaustive()
    }
}

/// Исход одного HTTP-запроса для журнала и состояния.
#[derive(Debug, Clone, PartialEq)]
enum Outcome {
    /// Класс ответа поиска.
    Class(ResponseClass),
    /// `status: "new"` — поиск принят, результата ещё нет.
    Pending,
    /// Код HTTP (страницы, которые разбирает вызывающий, и ошибки).
    Http(u16),
    /// Допустимое перенаправление (3xx): переход выполняется, это не сбой.
    Redirect(u16),
    Network,
    Timeout,
    TooLarge,
    /// Запрос отправлен, но вызов отменён до ответа.
    Cancelled,
}

impl Outcome {
    fn label(&self) -> String {
        match self {
            Outcome::Class(c) => c.as_str().to_string(),
            Outcome::Pending => "pending".to_string(),
            Outcome::Http(code) | Outcome::Redirect(code) => format!("http_{code}"),
            Outcome::Network => "network".to_string(),
            Outcome::Timeout => "timeout".to_string(),
            Outcome::TooLarge => "too_large".to_string(),
            Outcome::Cancelled => "cancelled".to_string(),
        }
    }

    fn is_problem(&self) -> bool {
        match self {
            // Отказ сайта по вводу (`rejected`) — не сбой сайта.
            Outcome::Class(c) => !matches!(
                c,
                ResponseClass::Ok | ResponseClass::Empty | ResponseClass::Rejected
            ),
            Outcome::Pending | Outcome::Cancelled | Outcome::Redirect(_) => false,
            Outcome::Http(code) => !(200..300).contains(code),
            Outcome::Network | Outcome::Timeout | Outcome::TooLarge => true,
        }
    }
}

fn ajax_outcome(o: &AjaxOutcome) -> Outcome {
    match o {
        AjaxOutcome::Page(p) => Outcome::Class(p.class()),
        AjaxOutcome::Pending => Outcome::Pending,
        AjaxOutcome::NotJson => Outcome::Class(ResponseClass::Blocked),
        AjaxOutcome::Landing => Outcome::Class(ResponseClass::Landing),
        AjaxOutcome::Mismatch(_) => Outcome::Class(ResponseClass::Mismatch),
        AjaxOutcome::Rejected(_) => Outcome::Class(ResponseClass::Rejected),
    }
}

/// Сбой сети без ответа сайта.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NetError {
    Timeout,
    Connect,
    Other,
}

impl NetError {
    /// Текст ошибки reqwest не используется: в нём адрес с параметрами.
    fn of(e: &reqwest::Error) -> Self {
        if e.is_timeout() {
            NetError::Timeout
        } else if e.is_connect() {
            NetError::Connect
        } else {
            NetError::Other
        }
    }
}

/// Ответ сайта на один запрос.
enum Reply {
    /// Успешный ответ (2xx) с телом.
    Body {
        status: u16,
        body: String,
    },
    /// 3xx; `to` — адрес из `Location` относительно адреса запроса.
    Redirect {
        status: u16,
        to: Option<Url>,
    },
    /// Прочие не-2xx; тело не читается.
    Status(u16),
    Net(NetError),
    TooLarge,
}

/// Состоявшийся запрос. Адрес нужен только для поиска петли перенаправлений
/// и никуда не записывается.
struct Sent<'a> {
    reply: Reply,
    elapsed: Duration,
    url: String,
    /// Место в очереди: освобождается при сбросе.
    _slot: Slot<'a>,
}

/// Куда отправляется запрос.
enum Addr {
    Fixed(String),
    /// `doc_ajax`: у каждого запроса свой `_`.
    DocAjax {
        query: String,
    },
}

struct Call {
    kind: RequestKind,
    section: Section,
    addr: Addr,
    headers: HeaderMap,
    /// Перенаправление на предка запрошенного пути — «страницы нет»
    /// ([`moved_to_ancestor`]).
    moved_is_not_found: bool,
}

/// Перенаправление ведёт на строгого предка запрошенного пути под `/law/`
/// (или на сам `/law/`). Страницу законодательства с несуществующим путём
/// sudact переадресует на ближайший существующий узел: это «нет такой
/// страницы», а не сбой сайта. `from` — исходный адрес запроса (первый в
/// цепочке), а не адрес последнего перехода: возврат на исходный адрес —
/// петля, а не предок. `/law` сравнивается по границе сегмента: `/lawyer/` —
/// не раздел законодательства. Смена только косой в конце, капча, главная и
/// любой другой адрес — не предок: по ним идут, как у судов.
fn moved_to_ancestor(from: &str, to: &Url) -> bool {
    Url::parse(from).is_ok_and(|from| {
        let t = to.path().trim_end_matches('/');
        let f = from.path().trim_end_matches('/');
        (t == "/law" || t.starts_with("/law/")) && f.starts_with(&format!("{t}/"))
    })
}

fn html_headers() -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(ACCEPT, HeaderValue::from_static(ACCEPT_HTML));
    h
}

fn xhr_headers(referer: Option<&str>) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        HeaderName::from_static("x-requested-with"),
        HeaderValue::from_static("XMLHttpRequest"),
    );
    h.insert(ACCEPT, HeaderValue::from_static(ACCEPT_JSON));
    // Адрес собран кодированием формы и состоит из ASCII; при сбое заголовок пропускается.
    if let Some(v) = referer.and_then(|r| HeaderValue::from_str(r).ok()) {
        h.insert(REFERER, v);
    }
    h
}

fn lane_name(prio: Priority) -> &'static str {
    match prio {
        Priority::Interactive => "interactive",
        Priority::Background => "background",
    }
}

/// «30 с» или «150 мс» — для текстов ошибок.
fn human(d: Duration) -> String {
    if d >= Duration::from_secs(1) {
        format!(
            "{} с",
            d.saturating_add(Duration::from_millis(500)).as_secs()
        )
    } else {
        format!("{} мс", d.as_millis())
    }
}

/// Текст ошибки для состояния. Подробности разбора не сохраняются: в них
/// может попасть фрагмент ответа с параметрами запроса.
fn describe(e: &UpstreamError) -> String {
    match e {
        UpstreamError::Mismatch { parser_version, .. } => {
            format!("разбор страницы sudact не удался (версия разбора {parser_version})")
        }
        other => other.to_string(),
    }
}

fn utc_today() -> NaiveDate {
    chrono::Utc::now().date_naive()
}

/// Отказ сайта из-за размера запроса: 413, 414, 431 — всегда; 400 — если
/// запрос длинный. Такой отказ говорит о вводе вызывающего, а не о здоровье
/// сайта, поэтому выключатель его не считает.
fn rejected_as_too_large(status: u16, longest_line: usize) -> bool {
    match status {
        413 | 414 | 431 => true,
        400 => longest_line >= LONG_REQUEST_BYTES,
        _ => false,
    }
}

/// Ошибка для отказа из-за размера запроса. Код — `upstream_unavailable` (сбой
/// не выглядит пустым результатом), а текст подсказывает модели сократить
/// запрос, а не повторять его.
fn too_large_error(status: u16) -> UpstreamError {
    UpstreamError::Unavailable {
        reason: format!(
            "sudact отклонил слишком длинный запрос (HTTP {status}); \
             сократите текст запроса до нескольких слов"
        ),
        retry_after: None,
    }
}

async fn cancellable<F: Future>(
    cancel: &CancellationToken,
    fut: F,
) -> Result<F::Output, UpstreamError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(UpstreamError::Cancelled),
        v = fut => Ok(v),
    }
}

async fn pause(cancel: &CancellationToken, d: Duration) -> Result<(), UpstreamError> {
    cancellable(cancel, tokio::time::sleep(d)).await
}

async fn read_body(mut resp: reqwest::Response) -> Reply {
    let status = resp.status().as_u16();
    if resp
        .content_length()
        .is_some_and(|n| n > MAX_BODY_BYTES as u64)
    {
        return Reply::TooLarge;
    }
    let mut buf: Vec<u8> = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                if buf.len() + chunk.len() > MAX_BODY_BYTES {
                    return Reply::TooLarge;
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(e) => return Reply::Net(NetError::of(&e)),
        }
    }
    let body = match String::from_utf8(buf) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    Reply::Body { status, body }
}

struct Stats {
    last_class: BTreeMap<&'static str, String>,
    search_path: SearchPath,
    last_error: Option<String>,
}

struct Inner {
    cfg: UpstreamConfig,
    urls: Endpoints,
    http: reqwest::Client,
    interp: Interpreters,
    queue: LaneQueue,
    limiter: DefaultDirectRateLimiter,
    /// Ограничитель фоновой полосы: та же частота без всплеска. Общий остаётся
    /// последним, поэтому средняя частота не растёт.
    background: DefaultDirectRateLimiter,
    /// Когда диалоговый запрос последний раз ушёл или вернулся.
    last_interactive: Mutex<Option<Instant>>,
    /// За сколько восстанавливается весь всплеск общего ограничителя.
    burst_refill: Duration,
    breaker: Mutex<Breaker>,
    /// Будит ожидающих места и ограничителя при каждом сбое и блокировке:
    /// они проверяют выключатель заново и, если он разомкнут, отказывают сразу.
    breaker_tripped: Notify,
    budget: Mutex<DailyBudget>,
    flights: Flights<SearchPage>,
    searches: SearchLanes,
    stats: Mutex<Stats>,
    rng: Mutex<XorShift>,
    /// Последнее значение параметра `_`: строго растёт.
    stamp: AtomicU64,
}

/// Пропуск выключателя на одну операцию. Проба без вердикта возвращается при сбросе.
struct Ticket<'a> {
    inner: &'a Inner,
    pass: Pass,
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        if self.pass == Pass::Probe {
            lock(&self.inner.breaker).release_probe();
        }
    }
}

impl SudactClient {
    /// Клиент с проверкой настроек. Ошибка — в настройке сервера.
    pub fn new(cfg: UpstreamConfig, interp: Interpreters) -> anyhow::Result<Self> {
        cfg.validate()?;
        let urls = Endpoints::new(&cfg.base_url)?;
        let quota = cfg.quota()?;

        let builder = reqwest::Client::builder()
            .tls_backend_rustls()
            .user_agent(cfg.user_agent.clone())
            .cookie_store(true)
            .gzip(true)
            .brotli(true)
            .deflate(true)
            .timeout(cfg.request_timeout)
            .connect_timeout(cfg.connect_timeout)
            // Перенаправления проходит `exchange`: каждый переход — через очередь.
            .redirect(redirect::Policy::none())
            .pool_max_idle_per_host(cfg.max_connections);
        let builder = match &cfg.proxy {
            Some(proxy) => builder
                .proxy(reqwest::Proxy::all(proxy.as_str()).context("некорректный адрес прокси")?),
            None => builder.no_proxy(),
        };
        let http = builder.build().context("не удалось создать HTTP-клиент")?;

        let breaker = Breaker::new(BreakerConfig {
            failures: cfg.breaker_failures,
            open_for: cfg.breaker_open,
            block_initial: cfg.block_initial,
            block_max: cfg.block_max,
        });
        let inner = Inner {
            urls,
            http,
            interp,
            queue: LaneQueue::new(cfg.max_connections),
            limiter: DefaultDirectRateLimiter::direct(quota),
            background: DefaultDirectRateLimiter::direct(quota.allow_burst(NonZeroU32::MIN)),
            last_interactive: Mutex::new(None),
            burst_refill: quota.burst_size_replenished_in(),
            breaker: Mutex::new(breaker),
            breaker_tripped: Notify::new(),
            budget: Mutex::new(DailyBudget::new(cfg.daily_cap, utc_today())),
            flights: Flights::new(),
            searches: SearchLanes::new(cfg.page_pause),
            stats: Mutex::new(Stats {
                last_class: BTreeMap::new(),
                search_path: SearchPath::Ajax,
                last_error: None,
            }),
            rng: Mutex::new(XorShift::from_time()),
            stamp: AtomicU64::new(0),
            cfg,
        };
        Ok(SudactClient {
            inner: Arc::new(inner),
        })
    }

    /// Одна страница выдачи поиска через `doc_ajax` (и запасной путь, если включён).
    /// Одинаковые одновременные запросы совмещаются, страницы одного поиска идут
    /// по очереди с паузой.
    pub async fn search_page(
        &self,
        req: &SearchRequest,
        prio: Priority,
        cancel: &CancellationToken,
    ) -> Result<SearchPage, UpstreamError> {
        let inner = &*self.inner;
        inner.precheck(cancel)?;
        let key = req.cache_key();
        inner
            .flights
            .run(&key, cancel, || inner.search_once(req, prio, cancel))
            .await
    }

    /// Идёт ли сейчас поиск с этим ключом ([`SearchRequest::cache_key`]).
    pub(crate) fn search_running(&self, key: &str) -> bool {
        self.inner.flights.running(key)
    }

    /// Уступка диалогу перед фоновым запросом (`give_way`). Вызывается до общей
    /// загрузки: внутри неё диалоговый запрос той же страницы ждал бы вместе с
    /// заданием, которое уступает ему же. Отказ, который ожидание не изменит
    /// (блокировка, суточный потолок), — сразу.
    pub async fn yield_to_dialogue(
        &self,
        prio: Priority,
        cancel: &CancellationToken,
    ) -> Result<(), UpstreamError> {
        if prio == Priority::Background {
            self.inner.precheck(cancel)?;
        }
        self.inner.give_way(prio, cancel).await
    }

    /// HTML страницы сайта. Успешный ответ выключатель не учитывает: страницу
    /// разбирает вызывающий и сообщает исход через [`Self::report_success`] или
    /// [`Self::report_failure`].
    pub async fn fetch_html(
        &self,
        target: &PageTarget,
        prio: Priority,
        cancel: &CancellationToken,
    ) -> Result<String, UpstreamError> {
        let inner = &*self.inner;
        inner.precheck(cancel)?;
        let ticket = inner.admit()?;
        let (kind, section, url) = inner.urls.page(target);
        let call = Call {
            kind,
            section,
            addr: Addr::Fixed(url),
            headers: html_headers(),
            moved_is_not_found: matches!(target, PageTarget::Doc(d) if d.section == Section::Law),
        };
        inner
            .exchange(&call, prio, cancel, ticket.pass, |body| (body, None))
            .await
    }

    /// Сырое тело ответа автодополнения (JSON). Как и у [`Self::fetch_html`],
    /// исход разбора сообщает вызывающий.
    pub async fn autocomplete(
        &self,
        section: Section,
        kind: AutocompleteKind,
        term: &str,
        extra: &[(String, String)],
        prio: Priority,
        cancel: &CancellationToken,
    ) -> Result<String, UpstreamError> {
        let inner = &*self.inner;
        inner.precheck(cancel)?;
        let ticket = inner.admit()?;
        let call = Call {
            kind: RequestKind::Autocomplete,
            section,
            addr: Addr::Fixed(inner.urls.autocomplete(section, kind, term, extra)),
            headers: xhr_headers(None),
            moved_is_not_found: false,
        };
        // Адрес автодополнения строит сервер: 404 здесь — смена схемы сайта,
        // а не «нет такой страницы» (как и у адреса поиска).
        match inner
            .exchange(&call, prio, cancel, ticket.pass, |body| (body, None))
            .await
        {
            Err(UpstreamError::NotFound) => Err(inner.fail(UpstreamError::Unavailable {
                reason: "адрес автодополнения sudact ответил «страницы нет» (HTTP 404 или 410)"
                    .to_string(),
                retry_after: None,
            })),
            other => other,
        }
    }

    /// Сбой разбора страницы, полученной через [`Self::fetch_html`] или
    /// [`Self::autocomplete`]: `mismatch`, `landing`, `incomplete` считаются сбоем
    /// выключателя, `blocked` (капча в HTML) — блокировкой; `ok` и `empty` — ничего.
    pub fn report_failure(&self, class: ResponseClass) {
        let inner = &*self.inner;
        match class {
            ResponseClass::Ok | ResponseClass::Empty | ResponseClass::Rejected => {}
            ResponseClass::Blocked => {
                inner.block();
            }
            ResponseClass::Incomplete | ResponseClass::Landing | ResponseClass::Mismatch => {
                inner.failure(format!(
                    "страница sudact не прошла разбор: {}",
                    class.as_str()
                ));
            }
        }
    }

    /// Удачный разбор полученной страницы: сбрасывает счёт сбоев, замыкает
    /// выключатель после пробы.
    pub fn report_success(&self) {
        self.inner.success();
    }

    /// Состояние источника для `sudact_status`.
    pub fn status(&self) -> UpstreamStatus {
        let inner = &*self.inner;
        let breaker = lock(&inner.breaker).snapshot(Instant::now());
        let q = inner.queue.snapshot();
        let requests = {
            let mut b = lock(&inner.budget);
            let (date, today) = b.snapshot(utc_today());
            RequestStats {
                date: date.format("%Y-%m-%d").to_string(),
                today,
                daily_cap: b.cap(),
                total_since_start: b.total(),
            }
        };
        let stats = lock(&inner.stats);
        UpstreamStatus {
            breaker,
            queue: QueueStatus {
                interactive_waiting: q.interactive_waiting,
                background_waiting: q.background_waiting,
                in_flight: q.in_flight,
                max_connections: inner.queue.max(),
            },
            requests,
            last_class: stats
                .last_class
                .iter()
                .map(|(k, v)| ((*k).to_string(), v.clone()))
                .collect(),
            search_path: stats.search_path,
            last_error: stats.last_error.clone(),
        }
    }

    /// Дата (UTC) и число запросов за неё — для сохранения между перезапусками.
    pub fn daily_snapshot(&self) -> (NaiveDate, u32) {
        lock(&self.inner.budget).snapshot(utc_today())
    }

    /// Восстановление суточного счётчика после перезапуска (только за текущие сутки).
    pub fn restore_daily_count(&self, date: NaiveDate, count: u32) {
        lock(&self.inner.budget).restore(utc_today(), date, count);
    }
}

impl Inner {
    /// Быстрый отказ без очереди: отмена, разомкнутый выключатель, потолок.
    fn precheck(&self, cancel: &CancellationToken) -> Result<(), UpstreamError> {
        if cancel.is_cancelled() {
            return Err(UpstreamError::Cancelled);
        }
        lock(&self.breaker)
            .peek(Instant::now())
            .map_err(Rejection::into_error)?;
        lock(&self.budget).check(utc_today())
    }

    fn admit(&self) -> Result<Ticket<'_>, UpstreamError> {
        let pass = lock(&self.breaker)
            .admit(Instant::now())
            .map_err(Rejection::into_error)?;
        Ok(Ticket { inner: self, pass })
    }

    fn gate(&self, pass: Pass) -> Result<(), UpstreamError> {
        lock(&self.breaker)
            .may_send(pass, Instant::now())
            .map_err(Rejection::into_error)
    }

    fn success(&self) {
        lock(&self.breaker).on_success();
    }

    fn failure(&self, note: String) {
        lock(&self.breaker).on_failure(Instant::now());
        lock(&self.stats).last_error = Some(note);
        self.breaker_tripped.notify_waiters();
    }

    /// Сбой, считающийся выключателем; возвращает ту же ошибку.
    fn fail(&self, e: UpstreamError) -> UpstreamError {
        self.failure(describe(&e));
        e
    }

    /// Блокировка: размыкает выключатель на растущий срок.
    fn block(&self) -> UpstreamError {
        let retry_after = lock(&self.breaker).on_block(Instant::now());
        let e = UpstreamError::Blocked { retry_after };
        lock(&self.stats).last_error = Some(describe(&e));
        self.breaker_tripped.notify_waiters();
        e
    }

    /// Ждёт `fut`, пока выключатель пропускает `pass`. Разомкнулся — ожидание
    /// бросается (место в очереди возвращается, ячейка ограничителя не
    /// тратится) и возвращается отказ выключателя.
    async fn unless_tripped<F: Future>(
        &self,
        pass: Pass,
        fut: F,
    ) -> Result<F::Output, UpstreamError> {
        tokio::pin!(fut);
        loop {
            // Подписка до проверки: размыкание между ними не теряется.
            let tripped = self.breaker_tripped.notified();
            tokio::pin!(tripped);
            tripped.as_mut().enable();
            self.gate(pass)?;
            tokio::select! {
                biased;
                v = &mut fut => return Ok(v),
                () = &mut tripped => {}
            }
        }
    }

    fn note_class(&self, kind: RequestKind, label: String) {
        lock(&self.stats).last_class.insert(kind.as_str(), label);
    }

    fn next_stamp(&self) -> u64 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or_default();
        // Цикл CAS вместо `fetch_update`: тот устарел, а `try_update` новее MSRV.
        let mut prev = self.stamp.load(Ordering::Relaxed);
        loop {
            let next = now.max(prev.saturating_add(1));
            match self
                .stamp
                .compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return next,
                Err(p) => prev = p,
            }
        }
    }

    fn retry_delay(&self, retry: usize) -> Duration {
        let unit = lock(&self.rng).next_unit();
        with_jitter(retry_base(&self.cfg.retry_delays, retry), unit)
    }

    /// Одна запись журнала на HTTP-запрос. Ни адреса, ни параметров.
    fn record(
        &self,
        call: &Call,
        prio: Priority,
        attempt: u32,
        elapsed: Duration,
        outcome: &Outcome,
        http_status: Option<u16>,
    ) {
        let label = outcome.label();
        let kind = call.kind.as_str();
        let section = call.section.as_str();
        let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let http_status = http_status.unwrap_or(0);
        let lane = lane_name(prio);
        let label_str = label.as_str();
        if outcome.is_problem() {
            tracing::warn!(
                kind,
                section,
                outcome = label_str,
                http_status,
                elapsed_ms,
                attempt,
                lane,
                "запрос к sudact"
            );
        } else {
            tracing::info!(
                kind,
                section,
                outcome = label_str,
                http_status,
                elapsed_ms,
                attempt,
                lane,
                "запрос к sudact"
            );
        }
        // Отмена — не класс ответа сайта: в состоянии остаётся прежний.
        if *outcome != Outcome::Cancelled {
            self.note_class(call.kind, label);
        }
    }

    fn note_dialogue(&self, prio: Priority) {
        if prio == Priority::Interactive {
            *lock(&self.last_interactive) = Some(Instant::now());
        }
    }

    /// Фоновая операция уступает диалогу: ждёт, пока после его последнего
    /// запроса не восстановится всплеск общего ограничителя. Одного приоритета
    /// в очереди мало: задание, читающее акты подряд, держало бы ограничитель
    /// на нуле, и поиск из трёх разделов шёл бы восемь секунд вместо трёх.
    /// Ожидание — до общей загрузки, пропуска выключателя и очереди, и не
    /// дольше [`GIVE_WAY_LIMIT`] таких сроков: непрерывный диалог задание не
    /// останавливает. Начатый поиск (его опросы) уже не ждёт.
    async fn give_way(
        &self,
        prio: Priority,
        cancel: &CancellationToken,
    ) -> Result<(), UpstreamError> {
        if prio == Priority::Interactive {
            return Ok(());
        }
        let quiet = self.burst_refill;
        let give_up = super::instant_after(Instant::now(), quiet.saturating_mul(GIVE_WAY_LIMIT));
        loop {
            let Some(last) = *lock(&self.last_interactive) else {
                return Ok(());
            };
            let until = super::instant_after(last, quiet).min(give_up);
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            pause(cancel, left).await?;
        }
    }

    /// Один HTTP-запрос: очередь, частота, потолок, отправка, чтение тела.
    /// `hop` — адрес перехода по перенаправлению вместо адреса вызова.
    /// Ошибка — только если запрос не состоялся (выключатель, потолок, отмена).
    /// Место в очереди возвращается вместе с ответом: вызывающий держит его,
    /// пока не учтёт ответ в выключателе.
    async fn send_once(
        &self,
        call: &Call,
        hop: Option<&str>,
        prio: Priority,
        cancel: &CancellationToken,
        pass: Pass,
        attempt: u32,
    ) -> Result<Sent<'_>, UpstreamError> {
        // Проба не ждёт: пока она не отправлена, выключатель отказывает всем.
        if prio == Priority::Background && pass != Pass::Probe {
            cancellable(
                cancel,
                self.unless_tripped(pass, self.background.until_ready()),
            )
            .await??;
        }
        let slot = self
            .unless_tripped(pass, self.queue.acquire(prio, cancel))
            .await??;
        cancellable(
            cancel,
            self.unless_tripped(pass, self.limiter.until_ready()),
        )
        .await??;
        // Место или ячейка могли достаться одновременно с размыканием.
        self.gate(pass)?;
        if let Err(e) = lock(&self.budget).consume(utc_today()) {
            lock(&self.stats).last_error = Some(describe(&e));
            return Err(e);
        }
        let url = match (hop, &call.addr) {
            (Some(url), _) => url.to_string(),
            (None, Addr::Fixed(url)) => url.clone(),
            (None, Addr::DocAjax { query }) => {
                self.urls.doc_ajax(call.section, query, self.next_stamp())
            }
        };
        let started = Instant::now();
        self.note_dialogue(prio);
        let request = async {
            match self
                .http
                .get(url.as_str())
                .headers(call.headers.clone())
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => read_body(resp).await,
                Ok(resp) if resp.status().is_redirection() => Reply::Redirect {
                    status: resp.status().as_u16(),
                    to: resp
                        .headers()
                        .get(LOCATION)
                        // Как у reqwest: UTF-8 без экранирования допустим,
                        // `join` закодирует его в адресе.
                        .and_then(|v| std::str::from_utf8(v.as_bytes()).ok())
                        .and_then(|loc| resp.url().join(loc).ok()),
                },
                Ok(resp) => Reply::Status(resp.status().as_u16()),
                Err(e) => Reply::Net(NetError::of(&e)),
            }
        };
        let reply = cancellable(cancel, request).await;
        self.note_dialogue(prio);
        match reply {
            Ok(reply) => Ok(Sent {
                reply,
                elapsed: started.elapsed(),
                url,
                _slot: slot,
            }),
            Err(e) => {
                // Запрос ушёл на сайт: запись в журнале нужна и без ответа.
                let elapsed = started.elapsed();
                self.record(call, prio, attempt, elapsed, &Outcome::Cancelled, None);
                Err(e)
            }
        }
    }

    /// Самая длинная строка запроса — адрес или значение заголовка, в байтах.
    fn longest_line(&self, call: &Call) -> usize {
        let url = match &call.addr {
            Addr::Fixed(url) => url.len(),
            Addr::DocAjax { query } => {
                self.urls.doc_ajax(call.section, query, 0).len() + STAMP_DIGITS - 1
            }
        };
        call.headers
            .values()
            .map(HeaderValue::len)
            .fold(url, usize::max)
    }

    /// Адрес следующего перехода по перенаправлению: только внутри sudact
    /// (как [`redirect_allowed`]), не больше [`MAX_REDIRECTS`] переходов и без
    /// возврата на уже запрошенный адрес.
    fn redirect_target(
        &self,
        to: Option<Url>,
        hops: usize,
        visited: &[String],
    ) -> Result<String, UpstreamError> {
        let reason = match to {
            Some(to) if redirect_allowed(self.urls.host(), self.urls.is_https(), &to) => {
                let to = String::from(to);
                if visited.contains(&to) {
                    "перенаправление sudact по кругу"
                } else if hops >= MAX_REDIRECTS {
                    "слишком длинная цепочка перенаправлений sudact"
                } else {
                    return Ok(to);
                }
            }
            _ => "недопустимое перенаправление: без адреса, за пределы sudact или с https на http",
        };
        Err(UpstreamError::Unavailable {
            reason: reason.to_string(),
            retry_after: None,
        })
    }

    /// Запрос с повторами и распознаванием кода ответа. Успешное тело
    /// превращает `classify`; он же даёт класс для журнала (иначе — код HTTP).
    /// Сбои сети, 5xx и 408 после повторов, прочие 4xx и недопустимые
    /// перенаправления считаются сбоями выключателя; 403, 429 и класс `blocked`
    /// от `classify` — блокировкой. 404 и 410 — ничем: страницы нет (для
    /// адресов поиска 404 переводит в сбой [`Self::search_endpoint`]). Отказ из-за
    /// размера запроса (413, 414, 431 и 400 на длинный запрос) — тоже ничем: его
    /// вызвал ввод одного вызывающего, и выключатель не должен из-за него
    /// останавливать запросы всех остальных. Ошибка тогда — `Unavailable` с
    /// советом сократить запрос, без повторов.
    ///
    /// Перенаправления (3xx) проходятся здесь, каждый переход — отдельным
    /// запросом через очередь, ограничитель частоты, выключатель и суточный
    /// потолок; повтор после сбоя идёт по последнему адресу цепочки. Страница
    /// законодательства, переадресованная на предка исходного пути запроса, —
    /// `NotFound` без перехода и без сбоя выключателя.
    /// Блокировка и сбой фиксируются, пока место в очереди ещё занято: следующий
    /// ожидающий уже видит разомкнутый выключатель.
    async fn exchange<T>(
        &self,
        call: &Call,
        prio: Priority,
        cancel: &CancellationToken,
        pass: Pass,
        mut classify: impl FnMut(String) -> (T, Option<Outcome>),
    ) -> Result<T, UpstreamError> {
        let attempts = self.cfg.retries.saturating_add(1);
        let mut attempt: u32 = 1;
        // Адрес после перенаправления, число переходов и запрошенные адреса.
        let mut hop: Option<String> = None;
        let mut hops: usize = 0;
        let mut visited: Vec<String> = Vec::new();
        loop {
            let Sent {
                reply,
                elapsed,
                url,
                _slot: slot,
            } = self
                .send_once(call, hop.as_deref(), prio, cancel, pass, attempt)
                .await?;
            visited.push(url);
            let record = |outcome: Outcome, status: Option<u16>| {
                self.record(call, prio, attempt, elapsed, &outcome, status);
            };
            let retryable = match reply {
                Reply::Body { status, body } => {
                    let (value, outcome) = classify(body);
                    let outcome = outcome.unwrap_or(Outcome::Http(status));
                    let blocked = outcome == Outcome::Class(ResponseClass::Blocked);
                    record(outcome, Some(status));
                    if blocked {
                        return Err(self.block());
                    }
                    return Ok(value);
                }
                Reply::Redirect { status, to } => {
                    if call.moved_is_not_found
                        && let Some(target) = &to
                        && redirect_allowed(self.urls.host(), self.urls.is_https(), target)
                        && visited
                            .first()
                            .is_some_and(|from| moved_to_ancestor(from, target))
                    {
                        record(Outcome::Redirect(status), Some(status));
                        return Err(UpstreamError::NotFound);
                    }
                    let next = self.redirect_target(to, hops, &visited);
                    // Допустимый переход — обычная запись, недопустимый — предупреждение.
                    record(
                        if next.is_ok() {
                            Outcome::Redirect(status)
                        } else {
                            Outcome::Http(status)
                        },
                        Some(status),
                    );
                    let next = next.map_err(|e| self.fail(e))?;
                    // Переход — новый запрос: место в очереди отдаётся.
                    drop(slot);
                    hops += 1;
                    hop = Some(next);
                    continue;
                }
                Reply::Status(status @ (403 | 429)) => {
                    record(Outcome::Class(ResponseClass::Blocked), Some(status));
                    return Err(self.block());
                }
                Reply::Status(status @ (404 | 410)) => {
                    record(Outcome::Http(status), Some(status));
                    return Err(UpstreamError::NotFound);
                }
                Reply::Status(status) if rejected_as_too_large(status, self.longest_line(call)) => {
                    record(Outcome::Http(status), Some(status));
                    return Err(too_large_error(status));
                }
                // 408: сайт не дождался запроса — сбой связи, а не отказ.
                Reply::Status(status) if status >= 500 || status == 408 => {
                    record(Outcome::Http(status), Some(status));
                    UpstreamError::Unavailable {
                        reason: format!("sudact ответил HTTP {status}"),
                        retry_after: None,
                    }
                }
                Reply::Status(status) => {
                    record(Outcome::Http(status), Some(status));
                    return Err(self.fail(UpstreamError::Unavailable {
                        reason: format!("sudact ответил HTTP {status}"),
                        retry_after: None,
                    }));
                }
                Reply::TooLarge => {
                    record(Outcome::TooLarge, None);
                    return Err(self.fail(UpstreamError::Unavailable {
                        reason: format!(
                            "ответ sudact больше {} МБ",
                            MAX_BODY_BYTES / (1024 * 1024)
                        ),
                        retry_after: None,
                    }));
                }
                Reply::Net(NetError::Timeout) => {
                    record(Outcome::Timeout, None);
                    UpstreamError::Timeout(format!(
                        "запрос не уложился в {}",
                        human(self.cfg.request_timeout)
                    ))
                }
                Reply::Net(kind) => {
                    record(Outcome::Network, None);
                    let reason = if kind == NetError::Connect {
                        "не удалось соединиться с сайтом"
                    } else {
                        "сбой сети"
                    };
                    UpstreamError::Unavailable {
                        reason: reason.to_string(),
                        retry_after: None,
                    }
                }
            };
            if attempt >= attempts {
                return Err(self.fail(retryable));
            }
            // Пауза перед повтором — без места в очереди.
            drop(slot);
            let retry = usize::try_from(attempt - 1).unwrap_or(usize::MAX);
            pause(cancel, self.retry_delay(retry)).await?;
            attempt += 1;
        }
    }

    /// Поиск-ведущий: очередь страниц поиска, пропуск выключателя, основной путь
    /// и, если включён, запасной.
    async fn search_once(
        &self,
        req: &SearchRequest,
        prio: Priority,
        cancel: &CancellationToken,
    ) -> Result<SearchPage, UpstreamError> {
        let _turn = self.searches.enter(&req.search_key(), cancel).await?;
        let ticket = self.admit()?;
        let query = encode_pairs(&req.query_pairs());
        let ajax = self
            .search_ajax(req, &query, prio, cancel, ticket.pass)
            .await;
        match ajax {
            Err(e @ (UpstreamError::Unavailable { .. } | UpstreamError::Timeout(_)))
                if self.cfg.sync_fallback =>
            {
                match self
                    .search_sync(req, &query, prio, cancel, ticket.pass)
                    .await
                {
                    Ok(page) => Ok(page),
                    Err(other @ (UpstreamError::Blocked { .. } | UpstreamError::Cancelled)) => {
                        Err(other)
                    }
                    // Запасной путь не помог: важнее исходная причина.
                    Err(_) => Err(e),
                }
            }
            other => other,
        }
    }

    /// Опрос `doc_ajax` до готовой выдачи (research.md, 7.1, 7.1б).
    async fn search_ajax(
        &self,
        req: &SearchRequest,
        query: &str,
        prio: Priority,
        cancel: &CancellationToken,
        pass: Pass,
    ) -> Result<SearchPage, UpstreamError> {
        let (section, page) = (req.section, req.page);
        let call = Call {
            kind: RequestKind::DocAjax,
            section,
            addr: Addr::DocAjax {
                query: query.to_string(),
            },
            headers: xhr_headers(Some(&self.urls.search_referer(section, query))),
            moved_is_not_found: false,
        };
        let interp = self.interp.ajax;
        // Первый опрос — к обычному времени готовности выдачи, следующие —
        // чаще, с растущей паузой.
        let min_pause = self.cfg.poll_initial.min(self.cfg.poll_step);
        let mut wait = self.cfg.poll_initial;
        let mut next = self.cfg.poll_step;
        // Срок ожидания считается от первого ответа «поиск принят».
        let mut deadline: Option<Instant> = None;
        loop {
            let outcome = self
                .exchange(&call, prio, cancel, pass, |body| {
                    let o = interp(section, page, &body);
                    let label = ajax_outcome(&o);
                    (o, Some(label))
                })
                .await;
            let outcome = self.search_endpoint(outcome)?;
            match outcome {
                AjaxOutcome::Page(mut found) => {
                    found.path = SearchPath::Ajax;
                    self.found(SearchPath::Ajax);
                    return Ok(found);
                }
                AjaxOutcome::Pending => {
                    let now = Instant::now();
                    let deadline = *deadline
                        .get_or_insert_with(|| super::instant_after(now, self.cfg.poll_max_wait));
                    let left = deadline.saturating_duration_since(now);
                    // До срока не уложить даже наименьшую паузу: ожидание
                    // заканчивается, а пауза перед последним опросом не сокращается.
                    if left < min_pause {
                        self.note_class(
                            RequestKind::DocAjax,
                            ResponseClass::Incomplete.as_str().to_string(),
                        );
                        return Err(self.fail(UpstreamError::Timeout(format!(
                            "поиск на sudact не завершился за {}",
                            human(self.cfg.poll_max_wait)
                        ))));
                    }
                    pause(cancel, wait.min(left)).await?;
                    wait = next;
                    next = next_poll_wait(next).max(min_pause);
                }
                // Обычно не доходит: `exchange` уже вернул блокировку по классу
                // `blocked`; повторный вызов срок паузы не удваивает.
                AjaxOutcome::NotJson => return Err(self.block()),
                AjaxOutcome::Landing => return Err(self.fail(landing_error())),
                AjaxOutcome::Mismatch(detail) => return Err(self.fail(mismatch(detail))),
                // Сайт ответил исправно, но отклонил ввод: сбоем не считается.
                AjaxOutcome::Rejected(msg) => {
                    self.success();
                    return Err(UpstreamError::Rejected(msg));
                }
            }
        }
    }

    /// Запасной путь `/раздел/?параметры`: одна попытка. Его ответ принимается,
    /// только если разбор нашёл в нём выдачу (architecture.md, 5.4).
    async fn search_sync(
        &self,
        req: &SearchRequest,
        query: &str,
        prio: Priority,
        cancel: &CancellationToken,
        pass: Pass,
    ) -> Result<SearchPage, UpstreamError> {
        let (section, page) = (req.section, req.page);
        let call = Call {
            kind: RequestKind::Sync,
            section,
            addr: Addr::Fixed(self.urls.sync(section, query)),
            headers: html_headers(),
            moved_is_not_found: false,
        };
        let interp = self.interp.sync;
        let outcome = self
            .exchange(&call, prio, cancel, pass, |body| {
                let o = interp(section, page, &body);
                let label = match &o {
                    AjaxOutcome::Pending => Outcome::Class(ResponseClass::Mismatch),
                    other => ajax_outcome(other),
                };
                (o, Some(label))
            })
            .await;
        let outcome = self.search_endpoint(outcome)?;
        match outcome {
            AjaxOutcome::Page(mut found) => {
                found.path = SearchPath::Sync;
                self.found(SearchPath::Sync);
                Ok(found)
            }
            // Как в `search_ajax`: блокировку уже вернул `exchange`.
            AjaxOutcome::NotJson => Err(self.block()),
            AjaxOutcome::Landing => Err(self.fail(landing_error())),
            AjaxOutcome::Mismatch(detail) => Err(self.fail(mismatch(detail))),
            AjaxOutcome::Rejected(msg) => {
                self.success();
                Err(UpstreamError::Rejected(msg))
            }
            AjaxOutcome::Pending => {
                Err(self.fail(mismatch("запасной путь ответил «поиск принят»".to_string())))
            }
        }
    }

    /// 404 (и 410) на адресе поиска — не «нет такой страницы»: адрес строит сервер, и
    /// 404 значит, что сайт сменил схему (architecture.md, 5.4). Это сбой
    /// выключателя, а ошибка `Unavailable` допускает запасной путь.
    fn search_endpoint<T>(&self, r: Result<T, UpstreamError>) -> Result<T, UpstreamError> {
        match r {
            Err(UpstreamError::NotFound) => Err(self.fail(UpstreamError::Unavailable {
                reason: "адрес поиска sudact ответил «страницы нет» (HTTP 404 или 410)".to_string(),
                retry_after: None,
            })),
            other => other,
        }
    }

    /// Выдача получена: удача для выключателя и рабочий путь поиска.
    fn found(&self, path: SearchPath) {
        self.success();
        lock(&self.stats).search_path = path;
    }
}

fn landing_error() -> UpstreamError {
    UpstreamError::Unavailable {
        reason: "вместо выдачи пришла лента раздела".to_string(),
        retry_after: None,
    }
}

fn mismatch(detail: String) -> UpstreamError {
    UpstreamError::Mismatch {
        parser_version: PARSER_VERSION,
        detail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_labels() {
        assert_eq!(Outcome::Class(ResponseClass::Empty).label(), "empty");
        assert_eq!(Outcome::Pending.label(), "pending");
        assert_eq!(Outcome::Http(404).label(), "http_404");
        assert_eq!(Outcome::Network.label(), "network");
        assert_eq!(Outcome::Timeout.label(), "timeout");
        assert_eq!(Outcome::Cancelled.label(), "cancelled");
        assert!(!Outcome::Cancelled.is_problem());
        assert!(!Outcome::Http(200).is_problem());
        assert!(Outcome::Http(503).is_problem());
        assert_eq!(Outcome::Redirect(302).label(), "http_302");
        assert!(!Outcome::Redirect(302).is_problem());
        assert!(Outcome::Http(302).is_problem());
        assert!(Outcome::Class(ResponseClass::Blocked).is_problem());
        assert!(!Outcome::Class(ResponseClass::Ok).is_problem());
        assert!(!Outcome::Pending.is_problem());
    }

    #[test]
    fn moved_redirects() {
        let to = |u: &str| Url::parse(u).unwrap();
        let from = "https://sudact.ru/law/gk-rf-chast1/statia-330/";
        // Предок под /law/ и сам /law/ — «пути нет».
        for t in [
            "https://sudact.ru/law/gk-rf-chast1/",
            "https://sudact.ru/law/gk-rf-chast1",
            "https://sudact.ru/law/",
        ] {
            assert!(moved_to_ancestor(from, &to(t)), "{t}");
        }
        // Только косая в конце, капча, главная, чужой путь, потомок, сосед — нет.
        for t in [
            "https://sudact.ru/law/gk-rf-chast1/statia-330",
            "https://sudact.ru/defence/check_captcha/?next=/law/gk-rf-chast1/statia-330/",
            "https://sudact.ru/",
            "https://sudact.ru/regular/doc/T13cdsfA411P/",
            "https://sudact.ru/law/gk-rf-chast1/statia-330/x/",
            "https://sudact.ru/law/gk-rf-chast1/statia-33/",
            "https://sudact.ru/law/gk-rf/",
            "https://sudact.ru/lawyer/",
        ] {
            assert!(!moved_to_ancestor(from, &to(t)), "{t}");
        }
        // `/law` — по границе сегмента: соседний раздел с тем же началом не в счёт.
        for (f, t) in [
            ("https://sudact.ru/lawx/a/b/", "https://sudact.ru/lawx/a/"),
            ("https://sudact.ru/lawx/a/b/", "https://sudact.ru/lawx/"),
            ("https://sudact.ru/law/q/", "https://sudact.ru/lawyer/x/"),
        ] {
            assert!(!moved_to_ancestor(f, &to(t)), "{f} -> {t}");
        }
        // Возврат на сам исходный адрес — не предок (петля).
        assert!(!moved_to_ancestor(
            "https://sudact.ru/law/k/l/",
            &to("https://sudact.ru/law/k/l/")
        ));
        assert!(!moved_to_ancestor(
            "https://sudact.ru/law/koap",
            &to("https://www.sudact.ru/law/koap/")
        ));
        assert!(!moved_to_ancestor(
            "не адрес",
            &to("https://sudact.ru/law/")
        ));
    }

    #[test]
    fn human_durations() {
        assert_eq!(human(Duration::from_secs(30)), "30 с");
        assert_eq!(human(Duration::from_millis(1600)), "2 с");
        assert_eq!(human(Duration::from_millis(150)), "150 мс");
    }

    #[test]
    fn mismatch_detail_is_not_kept_in_status() {
        let e = mismatch("фрагмент regular-txt=секрет".into());
        let d = describe(&e);
        assert!(!d.contains("секрет"));
        assert!(d.contains(&PARSER_VERSION.to_string()));
    }

    #[test]
    fn headers_for_xhr() {
        let h = xhr_headers(Some("https://sudact.ru/regular/doc/?regular-txt=%D0%90"));
        assert_eq!(h["x-requested-with"], "XMLHttpRequest");
        assert_eq!(h[ACCEPT], ACCEPT_JSON);
        assert_eq!(
            h[REFERER],
            "https://sudact.ru/regular/doc/?regular-txt=%D0%90"
        );
        assert!(!xhr_headers(None).contains_key(REFERER));
    }

    fn never(_: Section, _: u32, _: &str) -> AjaxOutcome {
        AjaxOutcome::Pending
    }

    #[test]
    fn construction_validates_config() {
        let interp = Interpreters {
            ajax: never,
            sync: never,
        };
        assert!(SudactClient::new(UpstreamConfig::default(), interp).is_ok());
        let bad_base = UpstreamConfig {
            base_url: "sudact.ru".into(),
            ..Default::default()
        };
        assert!(SudactClient::new(bad_base, interp).is_err());
        let bad_proxy = UpstreamConfig {
            proxy: Some("::не прокси::".into()),
            ..Default::default()
        };
        assert!(SudactClient::new(bad_proxy, interp).is_err());
        let client = SudactClient::new(UpstreamConfig::default(), interp).unwrap();
        assert!(format!("{client:?}").contains("https://sudact.ru"));
        let s = client.status();
        assert_eq!(s.requests.daily_cap, 3000);
        assert_eq!(s.queue.max_connections, 2);
        assert_eq!(s.search_path, SearchPath::Ajax);
    }

    #[test]
    fn stamps_strictly_increase() {
        let interp = Interpreters {
            ajax: never,
            sync: never,
        };
        let client = SudactClient::new(UpstreamConfig::default(), interp).unwrap();
        let a = client.inner.next_stamp();
        let b = client.inner.next_stamp();
        let c = client.inner.next_stamp();
        assert!(a < b && b < c);
        assert!(a > 1_700_000_000_000, "миллисекунды Unix");
    }
}
