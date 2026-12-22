//! Настройки доступа к sudact (architecture.md, 5.2, 5.5, 5.6).
//!
//! Значения по умолчанию — начальные значения из архитектуры. Все они задаются
//! настройкой сервера, а не параметрами инструментов: модель не может их поднять.

use std::num::NonZeroU32;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use governor::Quota;

/// Честный User-Agent с названием проекта и адресом для связи (architecture.md, 5.6).
pub const DEFAULT_USER_AGENT: &str = concat!(
    "sudact-mcp-rs/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/strigov/sudact-mcp-rs)"
);

/// Базовый адрес sudact по умолчанию.
pub const DEFAULT_BASE_URL: &str = "https://sudact.ru";

/// Настройки клиента sudact.
#[derive(Debug, Clone, PartialEq)]
pub struct UpstreamConfig {
    /// Базовый адрес сайта; в тестах — подставной сервер.
    pub base_url: String,
    pub user_agent: String,
    /// Прокси для всех запросов (`--upstream-proxy`). Без него — напрямую,
    /// переменные окружения прокси не читаются.
    pub proxy: Option<String>,
    /// Средняя частота запросов в секунду.
    pub rate_per_sec: f64,
    /// Сколько запросов подряд проходит без ожидания.
    pub burst: u32,
    /// Одновременных запросов к сайту.
    pub max_connections: usize,
    /// Пауза между страницами одного поиска.
    pub page_pause: Duration,
    /// Повторы при сбое сети, тайм-ауте и ответах 5xx.
    pub retries: u32,
    /// Паузы перед повторами; к каждой добавляется случайная доля до 30 %.
    /// Если повторов больше, чем пауз, используется последняя.
    pub retry_delays: Vec<Duration>,
    /// Тайм-аут одного запроса целиком, вместе с чтением тела.
    pub request_timeout: Duration,
    pub connect_timeout: Duration,
    /// Пауза между ответом «поиск принят» и первым опросом `doc_ajax`. Выдача
    /// готова через 2–3 с после запроса (research.md, 7.1е): опрос раньше
    /// почти всегда впустую, позже — лишнее ожидание.
    pub poll_initial: Duration,
    /// Пауза перед вторым опросом; дальше растёт в 1,5 раза, не больше 5 с.
    pub poll_step: Duration,
    /// Предел ожидания готовой выдачи после ответа «поиск принят».
    pub poll_max_wait: Duration,
    /// Суточный потолок запросов (сутки — по UTC).
    pub daily_cap: u32,
    /// Сбоев подряд до размыкания выключателя.
    pub breaker_failures: u32,
    /// На сколько размыкается выключатель после серии сбоев.
    pub breaker_open: Duration,
    /// Пауза после первой блокировки; удваивается при каждой следующей подряд.
    pub block_initial: Duration,
    /// Предел паузы после блокировки.
    pub block_max: Duration,
    /// Запасной синхронный путь `/раздел/?параметры` (architecture.md, 5.4).
    pub sync_fallback: bool,
}

impl Default for UpstreamConfig {
    fn default() -> Self {
        UpstreamConfig {
            base_url: DEFAULT_BASE_URL.to_string(),
            user_agent: DEFAULT_USER_AGENT.to_string(),
            proxy: None,
            rate_per_sec: 1.0,
            burst: 5,
            max_connections: 2,
            page_pause: Duration::from_millis(1500),
            retries: 2,
            retry_delays: vec![Duration::from_secs(1), Duration::from_secs(3)],
            request_timeout: Duration::from_secs(15),
            connect_timeout: Duration::from_secs(10),
            poll_initial: Duration::from_millis(2400),
            poll_step: Duration::from_millis(800),
            poll_max_wait: Duration::from_secs(30),
            daily_cap: 3000,
            breaker_failures: 5,
            breaker_open: Duration::from_secs(60),
            block_initial: Duration::from_secs(15 * 60),
            block_max: Duration::from_secs(4 * 60 * 60),
            sync_fallback: false,
        }
    }
}

impl UpstreamConfig {
    /// Квота ограничителя частоты (GCRA): один запрос за `1 / rate_per_sec`,
    /// всплеск — `burst`. Ошибка — в настройке сервера.
    pub(crate) fn quota(&self) -> anyhow::Result<Quota> {
        let rate = self.rate_per_sec;
        ensure!(
            rate.is_finite() && rate > 0.0,
            "частота запросов к sudact должна быть положительным числом, задано {rate}"
        );
        let period = Duration::try_from_secs_f64(1.0 / rate)
            .context("частота запросов к sudact слишком мала")?;
        let burst =
            NonZeroU32::new(self.burst).context("всплеск запросов должен быть не меньше 1")?;
        let Some(quota) = Quota::with_period(period) else {
            bail!("частота запросов к sudact слишком велика: {rate} в секунду");
        };
        Ok(quota.allow_burst(burst))
    }

    /// Проверка значений, без которых клиент работать не может.
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        self.quota()?;
        ensure!(
            self.max_connections >= 1,
            "число одновременных запросов к sudact должно быть не меньше 1"
        );
        ensure!(
            !self.poll_initial.is_zero() && !self.poll_step.is_zero(),
            "пауза опроса doc_ajax должна быть больше нуля"
        );
        ensure!(
            !self.request_timeout.is_zero() && !self.connect_timeout.is_zero(),
            "тайм-ауты запросов к sudact должны быть больше нуля"
        );
        ensure!(
            !self.user_agent.trim().is_empty(),
            "User-Agent не может быть пустым"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_architecture() {
        let c = UpstreamConfig::default();
        assert_eq!(c.base_url, "https://sudact.ru");
        assert!(c.user_agent.starts_with("sudact-mcp-rs/"));
        assert!(c.user_agent.contains("github.com/strigov/sudact-mcp-rs"));
        assert_eq!(c.rate_per_sec, 1.0);
        assert_eq!(c.burst, 5);
        assert_eq!(c.max_connections, 2);
        assert_eq!(c.page_pause, Duration::from_millis(1500));
        assert_eq!(c.retries, 2);
        assert_eq!(
            c.retry_delays,
            vec![Duration::from_secs(1), Duration::from_secs(3)]
        );
        assert_eq!(c.request_timeout, Duration::from_secs(15));
        assert_eq!(c.connect_timeout, Duration::from_secs(10));
        assert_eq!(c.poll_initial, Duration::from_millis(2400));
        assert_eq!(c.poll_step, Duration::from_millis(800));
        assert_eq!(c.poll_max_wait, Duration::from_secs(30));
        assert_eq!(c.daily_cap, 3000);
        assert_eq!(c.breaker_failures, 5);
        assert_eq!(c.breaker_open, Duration::from_secs(60));
        assert_eq!(c.block_initial, Duration::from_secs(900));
        assert_eq!(c.block_max, Duration::from_secs(14_400));
        assert!(!c.sync_fallback);
        assert!(c.proxy.is_none());
        c.validate().unwrap();
    }

    #[test]
    fn rejects_bad_values() {
        let bad = |f: fn(&mut UpstreamConfig)| {
            let mut c = UpstreamConfig::default();
            f(&mut c);
            c.validate().is_err()
        };
        assert!(bad(|c| c.rate_per_sec = 0.0));
        assert!(bad(|c| c.rate_per_sec = -1.0));
        assert!(bad(|c| c.rate_per_sec = f64::NAN));
        assert!(bad(|c| c.rate_per_sec = f64::INFINITY));
        assert!(bad(|c| c.rate_per_sec = 1e-300));
        assert!(bad(|c| c.burst = 0));
        assert!(bad(|c| c.max_connections = 0));
        assert!(bad(|c| c.poll_initial = Duration::ZERO));
        assert!(bad(|c| c.poll_step = Duration::ZERO));
        assert!(bad(|c| c.request_timeout = Duration::ZERO));
        assert!(bad(|c| c.connect_timeout = Duration::ZERO));
        assert!(bad(|c| c.user_agent = " ".into()));
    }

    #[test]
    fn quota_follows_rate_and_burst() {
        let c = UpstreamConfig {
            rate_per_sec: 2.0,
            burst: 3,
            ..Default::default()
        };
        let q = c.quota().unwrap();
        assert_eq!(q.replenish_interval(), Duration::from_millis(500));
        assert_eq!(q.burst_size().get(), 3);
    }
}
