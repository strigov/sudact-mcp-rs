//! Выключатель (architecture.md, 5.5).
//!
//! Серия сбоев подряд (сеть и 5xx после повторов, `mismatch`, `landing`,
//! `incomplete`) размыкает выключатель на `open_for`; затем пропускается ровно
//! одна проба: удача замыкает, сбой размыкает снова. Блокировка (капча, 403, 429)
//! размыкает на срок, который начинается с `block_initial` и удваивается при
//! каждой следующей блокировке подряд до `block_max`; удача сбрасывает удвоение.
//!
//! Чистый автомат: время передаётся снаружи, поэтому он проверяется без часов.

use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::Serialize;

use super::instant_after;
use crate::domain::UpstreamError;

/// Сколько ждать повтора, пока идёт пробный запрос.
pub(crate) const PROBE_WAIT: Duration = Duration::from_secs(10);

/// Положение выключателя.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BreakerState {
    /// Запросы идут.
    Closed,
    /// Запросы не идут до истечения срока.
    Open,
    /// Срок истёк: пропускается одна проба.
    HalfOpen,
}

/// Почему выключатель разомкнут.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BreakerReason {
    /// Серия сбоев подряд.
    Failures,
    /// Сайт ограничил доступ: капча, 403, 429.
    Blocked,
}

/// Состояние выключателя для `sudact_status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct BreakerStatus {
    pub state: BreakerState,
    /// Причина размыкания; у замкнутого — нет.
    pub reason: Option<BreakerReason>,
    /// Через сколько секунд разрешится проба (у разомкнутого).
    pub seconds_until_close: Option<u64>,
    /// Сбоев подряд.
    pub consecutive_failures: u32,
    /// Блокировок подряд: от него зависит срок следующей паузы.
    pub block_level: u32,
    /// Срок паузы последней блокировки, секунд (если блокировки подряд были).
    pub block_duration_secs: Option<u64>,
}

/// Пороги и сроки выключателя.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BreakerConfig {
    pub failures: u32,
    pub open_for: Duration,
    pub block_initial: Duration,
    pub block_max: Duration,
}

/// Пропуск операции.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pass {
    /// Выключатель замкнут.
    Normal,
    /// Единственная проба после размыкания.
    Probe,
}

/// Отказ без обращения к сайту.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rejection {
    pub reason: BreakerReason,
    pub retry_after: Duration,
}

impl Rejection {
    pub(crate) fn into_error(self) -> UpstreamError {
        match self.reason {
            BreakerReason::Blocked => UpstreamError::Blocked {
                retry_after: self.retry_after,
            },
            BreakerReason::Failures => UpstreamError::Unavailable {
                reason: "выключатель разомкнут после серии сбоев".to_string(),
                retry_after: Some(self.retry_after),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Closed,
    Open {
        until: Instant,
        reason: BreakerReason,
    },
    HalfOpen {
        reason: BreakerReason,
        probing: bool,
    },
}

/// Секунды с округлением вверх: «через 0 с» у ещё разомкнутого не бывает.
pub(crate) fn secs_ceil(d: Duration) -> u64 {
    d.as_secs() + u64::from(d.subsec_nanos() > 0)
}

#[derive(Debug)]
pub(crate) struct Breaker {
    cfg: BreakerConfig,
    state: State,
    failures: u32,
    block_level: u32,
}

impl Breaker {
    pub(crate) fn new(cfg: BreakerConfig) -> Self {
        Breaker {
            cfg,
            state: State::Closed,
            failures: 0,
            block_level: 0,
        }
    }

    /// Срок паузы для `level`-й блокировки подряд (с 1).
    fn block_duration(&self, level: u32) -> Duration {
        let mut d = self.cfg.block_initial;
        for _ in 1..level {
            if d >= self.cfg.block_max {
                break;
            }
            d = d.saturating_mul(2);
        }
        d.min(self.cfg.block_max)
    }

    /// Можно ли ставить вызов в очередь — без изменения состояния.
    pub(crate) fn peek(&self, now: Instant) -> Result<(), Rejection> {
        match self.state {
            State::Closed => Ok(()),
            State::Open { until, reason } if now < until => Err(Rejection {
                reason,
                retry_after: until - now,
            }),
            State::Open { .. } => Ok(()),
            State::HalfOpen {
                reason,
                probing: true,
            } => Err(Rejection {
                reason,
                retry_after: PROBE_WAIT,
            }),
            State::HalfOpen { probing: false, .. } => Ok(()),
        }
    }

    /// Пропуск операции: замкнут — обычный; срок размыкания истёк — единственная проба.
    pub(crate) fn admit(&mut self, now: Instant) -> Result<Pass, Rejection> {
        self.peek(now)?;
        match self.state {
            State::Closed => Ok(Pass::Normal),
            State::Open { reason, .. } | State::HalfOpen { reason, .. } => {
                self.state = State::HalfOpen {
                    reason,
                    probing: true,
                };
                Ok(Pass::Probe)
            }
        }
    }

    /// Проверка перед каждой отправкой: выключатель мог разомкнуться, пока
    /// вызов ждал в очереди. При полуразомкнутом проходит только проба.
    pub(crate) fn may_send(&self, pass: Pass, now: Instant) -> Result<(), Rejection> {
        match (self.state, pass) {
            (State::Closed, _) | (State::HalfOpen { .. }, Pass::Probe) => Ok(()),
            (State::Open { until, reason }, _) => Err(Rejection {
                reason,
                retry_after: until.saturating_duration_since(now),
            }),
            (State::HalfOpen { reason, .. }, Pass::Normal) => Err(Rejection {
                reason,
                retry_after: PROBE_WAIT,
            }),
        }
    }

    /// Удача: сбрасывает сбои и удвоение блокировки, замыкает после пробы.
    /// Запоздалая удача при разомкнутом выключателе ничего не меняет.
    pub(crate) fn on_success(&mut self) {
        if matches!(self.state, State::Open { .. }) {
            return;
        }
        self.state = State::Closed;
        self.failures = 0;
        self.block_level = 0;
    }

    /// Сбой: при достижении порога или неудачной пробе — размыкание на `open_for`.
    pub(crate) fn on_failure(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        let trip = match self.state {
            State::Closed => self.failures >= self.cfg.failures,
            State::HalfOpen { .. } => true,
            State::Open { .. } => false,
        };
        if trip {
            self.state = State::Open {
                until: instant_after(now, self.cfg.open_for),
                reason: BreakerReason::Failures,
            };
        }
    }

    /// Блокировка: размыкание на растущий срок. Возвращает, сколько ждать.
    /// Повторная блокировка, пришедшая, пока пауза ещё идёт, срок не удваивает.
    pub(crate) fn on_block(&mut self, now: Instant) -> Duration {
        if let State::Open {
            until,
            reason: BreakerReason::Blocked,
        } = self.state
            && now < until
        {
            return until - now;
        }
        self.block_level = self.block_level.saturating_add(1);
        let d = self.block_duration(self.block_level);
        self.state = State::Open {
            until: instant_after(now, d),
            reason: BreakerReason::Blocked,
        };
        d
    }

    /// Проба завершилась без вердикта (404, отмена, ответ передан на разбор
    /// вызывающему): следующая операция снова может стать пробой.
    pub(crate) fn release_probe(&mut self) {
        if let State::HalfOpen {
            reason,
            probing: true,
        } = self.state
        {
            self.state = State::HalfOpen {
                reason,
                probing: false,
            };
        }
    }

    pub(crate) fn snapshot(&self, now: Instant) -> BreakerStatus {
        let (state, reason, until) = match self.state {
            State::Closed => (BreakerState::Closed, None, None),
            State::Open { until, reason } if now < until => (
                BreakerState::Open,
                Some(reason),
                Some(secs_ceil(until - now)),
            ),
            State::Open { reason, .. } | State::HalfOpen { reason, .. } => {
                (BreakerState::HalfOpen, Some(reason), Some(0))
            }
        };
        BreakerStatus {
            state,
            reason,
            seconds_until_close: until,
            consecutive_failures: self.failures,
            block_level: self.block_level,
            block_duration_secs: (self.block_level > 0)
                .then(|| secs_ceil(self.block_duration(self.block_level))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    fn breaker() -> Breaker {
        Breaker::new(BreakerConfig {
            failures: 3,
            open_for: MIN,
            block_initial: Duration::from_secs(15 * 60),
            block_max: Duration::from_secs(4 * 60 * 60),
        })
    }

    #[test]
    fn opens_after_consecutive_failures() {
        let t0 = Instant::now();
        let mut b = breaker();
        assert_eq!(b.admit(t0), Ok(Pass::Normal));
        b.on_failure(t0);
        b.on_failure(t0);
        assert!(b.peek(t0).is_ok());
        b.on_failure(t0);
        let r = b.peek(t0).unwrap_err();
        assert_eq!(r.reason, BreakerReason::Failures);
        assert_eq!(r.retry_after, MIN);
        assert!(matches!(
            r.into_error(),
            UpstreamError::Unavailable { retry_after: Some(d), .. } if d == MIN
        ));
        let s = b.snapshot(t0);
        assert_eq!(s.state, BreakerState::Open);
        assert_eq!(s.reason, Some(BreakerReason::Failures));
        assert_eq!(s.seconds_until_close, Some(60));
        assert_eq!(s.consecutive_failures, 3);
    }

    #[test]
    fn success_resets_failures() {
        let t0 = Instant::now();
        let mut b = breaker();
        b.on_failure(t0);
        b.on_failure(t0);
        b.on_success();
        b.on_failure(t0);
        b.on_failure(t0);
        assert!(b.peek(t0).is_ok());
        assert_eq!(b.snapshot(t0).consecutive_failures, 2);
    }

    #[test]
    fn half_open_allows_exactly_one_probe() {
        let t0 = Instant::now();
        let mut b = breaker();
        for _ in 0..3 {
            b.on_failure(t0);
        }
        let later = t0 + MIN;
        assert_eq!(b.snapshot(later).state, BreakerState::HalfOpen);
        assert_eq!(b.admit(later), Ok(Pass::Probe));
        // Вторая операция ждёт исхода пробы.
        let r = b.admit(later).unwrap_err();
        assert_eq!(r.retry_after, PROBE_WAIT);
        // Обычный пропуск, выданный до размыкания, не отправляется.
        assert!(b.may_send(Pass::Normal, later).is_err());
        assert!(b.may_send(Pass::Probe, later).is_ok());
        b.on_success();
        assert_eq!(b.snapshot(later).state, BreakerState::Closed);
        assert_eq!(b.admit(later), Ok(Pass::Normal));
    }

    #[test]
    fn failed_probe_reopens() {
        let t0 = Instant::now();
        let mut b = breaker();
        for _ in 0..3 {
            b.on_failure(t0);
        }
        let t1 = t0 + MIN;
        assert_eq!(b.admit(t1), Ok(Pass::Probe));
        b.on_failure(t1);
        let r = b.admit(t1).unwrap_err();
        assert_eq!(r.retry_after, MIN);
        assert_eq!(b.snapshot(t1).state, BreakerState::Open);
    }

    #[test]
    fn released_probe_lets_next_operation_probe() {
        let t0 = Instant::now();
        let mut b = breaker();
        for _ in 0..3 {
            b.on_failure(t0);
        }
        let t1 = t0 + MIN;
        assert_eq!(b.admit(t1), Ok(Pass::Probe));
        b.release_probe();
        assert_eq!(b.admit(t1), Ok(Pass::Probe));
    }

    #[test]
    fn block_doubles_and_caps() {
        let t0 = Instant::now();
        let mut b = Breaker::new(BreakerConfig {
            failures: 5,
            open_for: MIN,
            block_initial: Duration::from_secs(15 * 60),
            block_max: Duration::from_secs(50 * 60),
        });
        let d1 = b.on_block(t0);
        assert_eq!(d1, Duration::from_secs(15 * 60));
        let r = b.peek(t0).unwrap_err();
        assert_eq!(r.reason, BreakerReason::Blocked);
        assert_eq!(
            r.into_error(),
            UpstreamError::Blocked {
                retry_after: Duration::from_secs(15 * 60)
            }
        );
        // Запоздалая блокировка во время паузы срок не удваивает.
        let t_mid = t0 + Duration::from_secs(60);
        assert_eq!(b.on_block(t_mid), Duration::from_secs(14 * 60));
        assert_eq!(b.snapshot(t_mid).block_level, 1);

        let t1 = t0 + d1;
        assert_eq!(b.admit(t1), Ok(Pass::Probe));
        let d2 = b.on_block(t1);
        assert_eq!(d2, Duration::from_secs(30 * 60));
        let t2 = t1 + d2;
        assert_eq!(b.admit(t2), Ok(Pass::Probe));
        let d3 = b.on_block(t2);
        assert_eq!(d3, Duration::from_secs(50 * 60), "предел block_max");
        let s = b.snapshot(t2);
        assert_eq!(s.block_level, 3);
        assert_eq!(s.block_duration_secs, Some(50 * 60));

        // Удача после пробы сбрасывает удвоение.
        let t3 = t2 + d3;
        assert_eq!(b.admit(t3), Ok(Pass::Probe));
        b.on_success();
        assert_eq!(b.snapshot(t3).block_level, 0);
        assert_eq!(b.on_block(t3), Duration::from_secs(15 * 60));
    }

    #[test]
    fn default_block_schedule() {
        let mut b = breaker();
        let mut now = Instant::now();
        let mut seen = Vec::new();
        for _ in 0..6 {
            let d = b.on_block(now);
            seen.push(d.as_secs() / 60);
            now += d;
            let _ = b.admit(now);
        }
        assert_eq!(seen, vec![15, 30, 60, 120, 240, 240]);
    }

    #[test]
    fn stale_success_does_not_close_open_breaker() {
        let t0 = Instant::now();
        let mut b = breaker();
        b.on_block(t0);
        b.on_success();
        assert_eq!(b.snapshot(t0).state, BreakerState::Open);
        assert_eq!(b.snapshot(t0).block_level, 1);
    }

    #[test]
    fn huge_durations_do_not_overflow() {
        let t0 = Instant::now();
        let mut b = Breaker::new(BreakerConfig {
            failures: 1,
            open_for: Duration::MAX,
            block_initial: Duration::MAX,
            block_max: Duration::MAX,
        });
        b.on_failure(t0);
        assert!(b.peek(t0).is_err());
        for _ in 0..40 {
            b.on_block(t0 + Duration::from_secs(400 * 24 * 3600));
        }
        assert_eq!(secs_ceil(Duration::from_millis(1500)), 2);
        assert_eq!(secs_ceil(Duration::from_secs(2)), 2);
    }
}
