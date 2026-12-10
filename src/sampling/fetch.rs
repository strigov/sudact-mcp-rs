//! Получение страниц выдачи и текстов для плана и задания.
//!
//! [`Fetcher`] — единственный путь `sampling` к источнику. Он:
//!
//! - помнит полученные страницы по паре «ключ части, номер страницы» и не
//!   запрашивает их повторно (страницы задания лежат в `job_pages`, поэтому
//!   продолжение после перезапуска их не перезапрашивает);
//! - считает запросы: страница выдачи — `page_cost`, текст акта — 1 (типаж
//!   `Upstream` не сообщает числа HTTP-запросов, это оценка);
//! - останавливается, когда следующая операция превысила бы бюджет, когда
//!   источник заблокировал доступ или исчерпан суточный потолок, по отмене и
//!   по сроку разведки плана ([`Halt`]); после остановки ничего не запрашивает;
//! - сбой страницы (тайм-аут, недоступность, несовпадение вёрстки) записывает
//!   как страницу со статусом `failed`, а не как пустую (Д1): её можно
//!   повторить позже.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::api::JobProgress;
use crate::domain::{
    Card, Decision, DocRef, Priority, SearchPage, SearchRequest, Section, SiteQuery, TotalFound,
    UpstreamError,
};
use crate::store::{Store, jobs};
use crate::upstream::Upstream;

/// Дольше этого задание не ждёт, даже если источник просит подождать.
const MAX_PAUSE: Duration = Duration::from_secs(10 * 60);

/// Итог запроса страницы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PageStatus {
    /// Есть карточки по точному запросу.
    Ok,
    /// Подтверждённая пустота.
    Empty,
    /// Выдача по ослабленному запросу: по точному ничего нет, карточки не берутся.
    Relaxed,
    /// Сбой: тайм-аут, недоступность, несовпадение вёрстки.
    Failed,
}

impl PageStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            PageStatus::Ok => "ok",
            PageStatus::Empty => "empty",
            PageStatus::Relaxed => "relaxed",
            PageStatus::Failed => "failed",
        }
    }
}

/// Карточка с датой из заголовка: в JSON карточки (`Card`) дата не попадает.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CardRec {
    #[serde(flatten)]
    pub card: Card,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_date: Option<NaiveDate>,
}

impl CardRec {
    pub(crate) fn from_card(mut card: Card) -> CardRec {
        // Дата живёт рядом с карточкой: так запись совпадает с прочитанной из JSON.
        let title_date = card.title_date.take();
        CardRec { card, title_date }
    }

    pub(crate) fn to_card(&self) -> Card {
        let mut c = self.card.clone();
        c.title_date = self.title_date;
        c
    }
}

/// Полученная страница в компактном виде (то, что хранится в `job_pages`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct StoredPage {
    pub status: PageStatus,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<TotalFound>,
    #[serde(default)]
    pub cards: Vec<CardRec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl StoredPage {
    /// Число найденного по точному запросу: при ослабленной выдаче — ноль;
    /// при сбое или без числа на странице — неизвестно.
    pub(crate) fn found(&self) -> Option<TotalFound> {
        match self.status {
            PageStatus::Relaxed => Some(TotalFound::ZERO),
            PageStatus::Empty => Some(self.total.unwrap_or(TotalFound::ZERO)),
            PageStatus::Ok => self.total,
            PageStatus::Failed => None,
        }
    }

    /// Страница получена (с карточками или подтверждённо пустая).
    pub(crate) fn usable(&self) -> bool {
        matches!(self.status, PageStatus::Ok | PageStatus::Empty)
    }

    fn from_search(page: SearchPage, attempts: u32) -> StoredPage {
        let status = if page.relaxed_fallback {
            PageStatus::Relaxed
        } else if page.cards.is_empty() {
            PageStatus::Empty
        } else {
            PageStatus::Ok
        };
        let cards = if status == PageStatus::Ok {
            page.cards.into_iter().map(CardRec::from_card).collect()
        } else {
            Vec::new()
        };
        StoredPage {
            status,
            attempts,
            total: page.total,
            cards,
            error: None,
        }
    }

    pub(crate) fn to_record(&self, key: &str, page: u32) -> jobs::PageRecord {
        jobs::PageRecord {
            part_key: key.to_string(),
            page,
            status: self.status.as_str().to_string(),
            attempts: self.attempts,
            data_json: serde_json::to_string(self).unwrap_or_else(|_| "{}".into()),
        }
    }

    pub(crate) fn from_record(r: &jobs::PageRecord) -> Option<StoredPage> {
        serde_json::from_str(&r.data_json).ok()
    }
}

/// Почему получение остановлено.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Halt {
    /// Следующая операция превысила бы бюджет задания.
    Budget,
    /// Источник сообщил об исчерпании суточного потолка сервера.
    DailyCap(String),
    /// Источник ограничил доступ (капча, 403, 429).
    Blocked(UpstreamError),
    /// Истёк срок разведки плана.
    Deadline,
    /// Отмена.
    Cancelled,
    /// Задание удалено, пересоздано или отменено в хранилище.
    Superseded,
    /// Хранилище не записало страницу.
    Store(String),
}

impl Halt {
    /// Остановка из-за бюджета (задания или суточного).
    pub(crate) fn is_budget(&self) -> bool {
        matches!(self, Halt::Budget | Halt::DailyCap(_))
    }
}

/// Куда записывать полученное задание: хранилище и исполнение под арендой.
pub(crate) struct JobSink {
    pub store: Store,
    pub run: jobs::JobRun,
}

/// Получение страниц и текстов с учётом бюджета и остановок.
pub(crate) struct Fetcher {
    upstream: Arc<dyn Upstream>,
    section: Section,
    prio: Priority,
    page_cost: u32,
    /// Бюджет запросов (для плана — без предела: план ограничен сроком и долей на разведку).
    pub budget: u32,
    /// Запросов потрачено (по оценке: страница — `page_cost`, текст — 1).
    pub requests_used: u32,
    pages: HashMap<(String, u32), StoredPage>,
    sink: Option<JobSink>,
    soft_deadline: Option<Instant>,
    hard_deadline: Option<Instant>,
    not_before: Option<Instant>,
    pub halt: Option<Halt>,
    cancel: CancellationToken,
    /// Ход задания (для плана не сохраняется).
    pub progress: JobProgress,
    rate_per_sec: f64,
    /// Оценка числа запросов задания — для оставшегося времени.
    pub estimate_total: u32,
    /// Страниц получено с сайта этим экземпляром.
    pub fetched_now: u32,
}

impl Fetcher {
    /// Для плана (`dry_run` и разведка при запуске): диалоговая полоса, срок
    /// разведки, без записи в хранилище.
    pub(crate) fn for_plan(
        upstream: Arc<dyn Upstream>,
        section: Section,
        page_cost: u32,
        soft: Duration,
        hard: Duration,
        cancel: CancellationToken,
    ) -> Fetcher {
        let now = Instant::now();
        Fetcher {
            upstream,
            section,
            prio: Priority::Interactive,
            page_cost,
            budget: u32::MAX,
            requests_used: 0,
            pages: HashMap::new(),
            sink: None,
            soft_deadline: Some(now + soft),
            hard_deadline: Some(now + hard),
            not_before: None,
            halt: None,
            cancel,
            progress: JobProgress::default(),
            rate_per_sec: 1.0,
            estimate_total: 0,
            fetched_now: 0,
        }
    }

    /// Без запросов к источнику: только страницы, добавленные через
    /// [`Self::insert`] (отчёт отменённого задания по сохранённому). Любая
    /// попытка запроса сразу останавливает получение ([`Halt::Cancelled`]).
    pub(crate) fn replay(upstream: Arc<dyn Upstream>, section: Section, page_cost: u32) -> Fetcher {
        let offline = CancellationToken::new();
        offline.cancel();
        let mut f = Fetcher::for_plan(
            upstream,
            section,
            page_cost,
            Duration::ZERO,
            Duration::ZERO,
            offline,
        );
        f.soft_deadline = None;
        f.hard_deadline = None;
        f
    }

    /// Для задания: фоновая полоса, бюджет, запись страниц в хранилище.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_job(
        upstream: Arc<dyn Upstream>,
        section: Section,
        page_cost: u32,
        budget: u32,
        progress: JobProgress,
        rate_per_sec: f64,
        sink: JobSink,
        cancel: CancellationToken,
    ) -> Fetcher {
        Fetcher {
            upstream,
            section,
            prio: Priority::Background,
            page_cost,
            budget,
            requests_used: progress.requests_used,
            pages: HashMap::new(),
            sink: Some(sink),
            soft_deadline: None,
            hard_deadline: None,
            not_before: None,
            halt: None,
            cancel,
            progress,
            rate_per_sec,
            estimate_total: 0,
            fetched_now: 0,
        }
    }

    pub(crate) fn page_cost(&self) -> u32 {
        self.page_cost
    }

    /// Добавляет уже полученную страницу (из хранилища или из плана).
    pub(crate) fn insert(&mut self, key: &str, page: u32, sp: StoredPage) {
        self.pages.insert((key.to_string(), page), sp);
    }

    /// Страница из памяти, без запроса.
    pub(crate) fn cached(&self, key: &str, page: u32) -> Option<&StoredPage> {
        self.pages.get(&(key.to_string(), page))
    }

    /// Все страницы в памяти: ключ, номер, страница.
    pub(crate) fn all_pages(&self) -> Vec<(String, u32, StoredPage)> {
        let mut v: Vec<_> = self
            .pages
            .iter()
            .map(|((k, p), sp)| (k.clone(), *p, sp.clone()))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        v
    }

    fn stop(&mut self, h: Halt) {
        if self.halt.is_none() {
            self.halt = Some(h);
        }
    }

    /// Можно ли потратить `cost` запросов: нет — остановка «бюджет».
    fn charge_ok(&mut self, cost: u32) -> bool {
        if self.halt.is_some() {
            return false;
        }
        if self.cancel.is_cancelled() {
            self.stop(Halt::Cancelled);
            return false;
        }
        if let Some(soft) = self.soft_deadline
            && Instant::now() >= soft
        {
            self.stop(Halt::Deadline);
            return false;
        }
        if self.requests_used.saturating_add(cost) > self.budget {
            self.stop(Halt::Budget);
            return false;
        }
        true
    }

    /// Ждёт, если источник просил подождать; `false` — дождаться нельзя.
    async fn wait_not_before(&mut self) -> bool {
        let Some(nb) = self.not_before else {
            return true;
        };
        if let Some(soft) = self.soft_deadline
            && nb >= soft
        {
            self.stop(Halt::Deadline);
            return false;
        }
        tokio::select! {
            _ = tokio::time::sleep_until(nb) => {
                self.not_before = None;
                true
            }
            _ = self.cancel.cancelled() => {
                self.stop(Halt::Cancelled);
                false
            }
        }
    }

    /// Один запрос страницы к источнику с учётом срока и отмены.
    async fn call_search(
        &self,
        req: SearchRequest,
    ) -> Result<Result<SearchPage, UpstreamError>, Halt> {
        match self.hard_deadline {
            Some(hard) => {
                // Запрос идёт отдельной задачей: если срок истёк, ответ всё равно
                // попадёт в кэш страниц источника и пригодится следующему вызову.
                let up = Arc::clone(&self.upstream);
                let prio = self.prio;
                let mut task = tokio::spawn(async move { up.search(&req, prio).await });
                tokio::select! {
                    r = &mut task => Ok(r.unwrap_or_else(|_| Err(UpstreamError::Unavailable {
                        reason: "внутренняя ошибка запроса страницы".into(),
                        retry_after: None,
                    }))),
                    _ = tokio::time::sleep_until(hard) => Err(Halt::Deadline),
                    _ = self.cancel.cancelled() => Err(Halt::Cancelled),
                }
            }
            None => tokio::select! {
                r = self.upstream.search(&req, self.prio) => Ok(r),
                _ = self.cancel.cancelled() => Err(Halt::Cancelled),
            },
        }
    }

    /// Страница `page` части `key`. Уже полученная берётся из памяти; страница
    /// со сбоем перезапрашивается, только если `retry` и запросов было меньше
    /// двух. `None` — страница не получена из-за остановки ([`Self::halt`]).
    pub(crate) async fn page(
        &mut self,
        key: &str,
        query: &SiteQuery,
        page: u32,
        retry: bool,
    ) -> Option<StoredPage> {
        let prev_attempts = match self.cached(key, page) {
            Some(sp) if sp.status != PageStatus::Failed || !retry || sp.attempts >= 2 => {
                return Some(sp.clone());
            }
            Some(sp) => sp.attempts,
            None => 0,
        };
        if !self.wait_not_before().await || !self.charge_ok(self.page_cost) {
            return None;
        }
        let req = SearchRequest::new(self.section, query.clone(), page);
        let result = match self.call_search(req).await {
            Ok(r) => r,
            Err(h) => {
                self.stop(h);
                return None;
            }
        };
        let attempts = prev_attempts + 1;
        let sp = match result {
            Ok(p) => {
                self.requests_used = self.requests_used.saturating_add(self.page_cost);
                StoredPage::from_search(p, attempts)
            }
            Err(UpstreamError::BudgetExceeded(what)) => {
                self.stop(Halt::DailyCap(what));
                return None;
            }
            Err(UpstreamError::Cancelled) => {
                self.stop(Halt::Cancelled);
                return None;
            }
            Err(e @ UpstreamError::Blocked { .. }) => {
                self.requests_used = self.requests_used.saturating_add(self.page_cost);
                self.stop(Halt::Blocked(e));
                self.save_progress().await;
                return None;
            }
            Err(e) => {
                self.requests_used = self.requests_used.saturating_add(self.page_cost);
                if let UpstreamError::Unavailable {
                    retry_after: Some(d),
                    ..
                } = &e
                {
                    self.not_before = Some(Instant::now() + (*d).min(MAX_PAUSE));
                }
                StoredPage {
                    status: PageStatus::Failed,
                    attempts,
                    total: None,
                    cards: Vec::new(),
                    error: Some(e.to_string()),
                }
            }
        };
        self.fetched_now += 1;
        if sp.usable() {
            self.progress.pages_fetched = self.progress.pages_fetched.saturating_add(1);
        }
        self.progress.requests_used = self.requests_used;
        if !self.persist_page(key, page, &sp).await {
            return None;
        }
        self.insert(key, page, sp.clone());
        Some(sp)
    }

    /// Текст акта. `None` — не запрашивался из-за остановки.
    pub(crate) async fn decision(
        &mut self,
        doc: &DocRef,
    ) -> Option<Result<Decision, UpstreamError>> {
        if !self.wait_not_before().await || !self.charge_ok(1) {
            return None;
        }
        let r = tokio::select! {
            r = self.upstream.decision(doc, self.prio) => r,
            _ = self.cancel.cancelled() => {
                self.stop(Halt::Cancelled);
                return None;
            }
        };
        match r {
            Ok(d) => {
                self.requests_used = self.requests_used.saturating_add(1);
                Some(Ok(d))
            }
            Err(UpstreamError::BudgetExceeded(what)) => {
                self.stop(Halt::DailyCap(what));
                None
            }
            Err(UpstreamError::Cancelled) => {
                self.stop(Halt::Cancelled);
                None
            }
            Err(e @ UpstreamError::Blocked { .. }) => {
                self.requests_used = self.requests_used.saturating_add(1);
                self.stop(Halt::Blocked(e));
                None
            }
            Err(e) => {
                self.requests_used = self.requests_used.saturating_add(1);
                if let UpstreamError::Unavailable {
                    retry_after: Some(d),
                    ..
                } = &e
                {
                    self.not_before = Some(Instant::now() + (*d).min(MAX_PAUSE));
                }
                Some(Err(e))
            }
        }
    }

    /// Оставшееся время по оценке: минуты.
    pub(crate) fn eta_minutes(&self) -> Option<u32> {
        if self.estimate_total == 0 {
            return None;
        }
        let left = self.estimate_total.saturating_sub(self.requests_used);
        Some(minutes_for(left, self.rate_per_sec))
    }

    /// JSON хода выполнения с текущими счётчиками.
    pub(crate) fn progress_json(&mut self) -> String {
        self.progress.requests_used = self.requests_used;
        self.progress.eta_minutes = self.eta_minutes();
        serde_json::to_string(&self.progress).unwrap_or_else(|_| "{}".into())
    }

    /// Сохраняет ход выполнения (для задания).
    pub(crate) async fn save_progress(&mut self) -> bool {
        let json = self.progress_json();
        let Some(sink) = &self.sink else {
            return true;
        };
        let run = sink.run.clone();
        let r = sink
            .store
            .call(move |c| jobs::update_progress(c, &run, &json))
            .await;
        self.after_write(r)
    }

    async fn persist_page(&mut self, key: &str, page: u32, sp: &StoredPage) -> bool {
        let json = self.progress_json();
        let Some(sink) = &self.sink else {
            return true;
        };
        let rec = sp.to_record(key, page);
        let run = sink.run.clone();
        let r = sink
            .store
            .call(move |c| jobs::put_page(c, &run, &rec, &json))
            .await;
        self.after_write(r)
    }

    /// Итог записи: задание сменилось — остановка; ошибка хранилища — остановка.
    pub(crate) fn after_write(&mut self, r: anyhow::Result<bool>) -> bool {
        match r {
            Ok(true) => true,
            Ok(false) => {
                self.stop(Halt::Superseded);
                false
            }
            Err(e) => {
                tracing::warn!(error = %e, "хранилище не записало состояние задания");
                self.stop(Halt::Store(e.to_string()));
                false
            }
        }
    }
}

/// Минуты на `requests` запросов при частоте `rate` в секунду (с округлением вверх).
pub(crate) fn minutes_for(requests: u32, rate: f64) -> u32 {
    let rate = if rate.is_finite() && rate > 0.0 {
        rate
    } else {
        1.0
    };
    let m = (requests as f64 / rate / 60.0).ceil();
    if m.is_finite() && m >= 0.0 {
        m.min(u32::MAX as f64) as u32
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::DocId;

    #[test]
    fn card_rec_keeps_title_date() {
        let card = Card {
            doc_id: DocId::parse("AbCdEf12").unwrap(),
            section: Section::Regular,
            sudact_title: "Решение от 1 января 2025 г.".into(),
            court: None,
            court_canonical: None,
            category: None,
            dispute: None,
            case_number: None,
            url: "https://sudact.ru/regular/doc/AbCdEf12/".into(),
            snippet: String::new(),
            law_part: None,
            title_date: NaiveDate::from_ymd_opt(2025, 1, 1),
        };
        let sp = StoredPage {
            status: PageStatus::Ok,
            attempts: 1,
            total: Some(TotalFound::exact(3)),
            cards: vec![CardRec::from_card(card.clone())],
            error: None,
        };
        let rec = sp.to_record("r", 1);
        let back = StoredPage::from_record(&rec).unwrap();
        assert_eq!(back, sp);
        assert_eq!(back.cards[0].to_card(), card);
        assert_eq!(rec.status, "ok");
    }

    #[test]
    fn minutes() {
        assert_eq!(minutes_for(0, 1.0), 0);
        assert_eq!(minutes_for(1, 1.0), 1);
        assert_eq!(minutes_for(120, 1.0), 2);
        assert_eq!(minutes_for(121, 2.0), 2);
        assert_eq!(minutes_for(60, 0.0), 1);
        assert_eq!(minutes_for(60, f64::NAN), 1);
    }

    #[test]
    fn found_by_status() {
        let mut sp = StoredPage {
            status: PageStatus::Relaxed,
            attempts: 1,
            total: Some(TotalFound::exact(83_978)),
            cards: vec![],
            error: None,
        };
        assert_eq!(sp.found(), Some(TotalFound::ZERO));
        sp.status = PageStatus::Failed;
        assert_eq!(sp.found(), None);
        sp.status = PageStatus::Empty;
        sp.total = None;
        assert_eq!(sp.found(), Some(TotalFound::ZERO));
    }
}
