//! Паузы перед повторами и опросами: случайная добавка и рост паузы опроса.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Доля случайной добавки к паузе перед повтором (до 30 %).
const JITTER: f64 = 0.3;

/// Предел паузы опроса `doc_ajax`.
pub(crate) const POLL_CAP: Duration = Duration::from_secs(5);

/// Множитель паузы опроса: за 30 с ожидания — не больше десяти запросов.
const POLL_GROWTH: f64 = 1.5;

/// Маленький генератор xorshift64*: для разброса пауз криптостойкость не нужна.
#[derive(Debug)]
pub(crate) struct XorShift(u64);

impl XorShift {
    pub(crate) fn new(seed: u64) -> Self {
        // Нулевое состояние у xorshift вырождено.
        XorShift(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    /// Зерно из текущего времени.
    pub(crate) fn from_time() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        // Берём младшие биты: они меняются быстрее всего.
        Self::new((nanos as u64) ^ ((nanos >> 64) as u64))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Равномерное число в `[0, 1)`.
    pub(crate) fn next_unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Пауза перед повтором номер `retry` (с 0): из списка, а при нехватке — последняя.
pub(crate) fn retry_base(delays: &[Duration], retry: usize) -> Duration {
    delays
        .get(retry)
        .or_else(|| delays.last())
        .copied()
        .unwrap_or(Duration::ZERO)
}

/// Пауза с добавкой `unit · 30 %`, где `unit ∈ [0, 1)`.
pub(crate) fn with_jitter(base: Duration, unit: f64) -> Duration {
    let extra = Duration::try_from_secs_f64(base.as_secs_f64() * JITTER * unit.clamp(0.0, 1.0))
        .unwrap_or(Duration::ZERO);
    base.saturating_add(extra)
}

/// Следующая пауза опроса: ×1,5, не больше `POLL_CAP`.
pub(crate) fn next_poll_wait(current: Duration) -> Duration {
    Duration::try_from_secs_f64(current.as_secs_f64() * POLL_GROWTH)
        .unwrap_or(POLL_CAP)
        .min(POLL_CAP)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_is_in_range_and_varies() {
        let mut r = XorShift::new(42);
        let xs: Vec<f64> = (0..1000).map(|_| r.next_unit()).collect();
        assert!(xs.iter().all(|x| (0.0..1.0).contains(x)));
        let mean = xs.iter().sum::<f64>() / xs.len() as f64;
        assert!((0.4..0.6).contains(&mean), "среднее {mean}");
        assert!(xs.windows(2).any(|w| w[0] != w[1]));
        // Нулевое зерно не вырождается.
        let mut z = XorShift::new(0);
        assert_ne!(z.next_u64(), 0);
        let _ = XorShift::from_time().next_unit();
    }

    #[test]
    fn retry_delays_from_list() {
        let d = [Duration::from_secs(1), Duration::from_secs(3)];
        assert_eq!(retry_base(&d, 0), Duration::from_secs(1));
        assert_eq!(retry_base(&d, 1), Duration::from_secs(3));
        assert_eq!(retry_base(&d, 5), Duration::from_secs(3));
        assert_eq!(retry_base(&[], 0), Duration::ZERO);
    }

    #[test]
    fn jitter_is_bounded_by_thirty_percent() {
        let base = Duration::from_secs(10);
        assert_eq!(with_jitter(base, 0.0), base);
        let max = with_jitter(base, 0.999_999);
        assert!(max > base && max <= Duration::from_secs(13));
        assert_eq!(with_jitter(Duration::MAX, 0.5), Duration::MAX);
        let mut r = XorShift::new(7);
        for _ in 0..100 {
            let d = with_jitter(base, r.next_unit());
            assert!(d >= base && d < Duration::from_secs(13));
        }
    }

    #[test]
    fn poll_wait_grows_to_cap() {
        let mut w = Duration::from_millis(800);
        let mut seen = vec![w];
        for _ in 0..8 {
            w = next_poll_wait(w);
            seen.push(w);
        }
        assert_eq!(seen[1], Duration::from_millis(1200));
        assert_eq!(*seen.last().unwrap(), POLL_CAP);
        assert!(seen.windows(2).all(|p| p[0] <= p[1]));
        assert_eq!(next_poll_wait(Duration::MAX), POLL_CAP);
    }
}
