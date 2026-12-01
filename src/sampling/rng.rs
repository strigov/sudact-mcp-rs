//! Генератор случайных чисел выборки: xoshiro256** с зерном из SHA-256.
//!
//! Свой генератор, а не крейт `rand`: выборка с тем же `seed` должна совпадать
//! между версиями сервера и зависимостей, а алгоритмы `rand` между версиями
//! меняются. Здесь всё зафиксировано:
//!
//! - состояние — четыре слова по 64 бита из SHA-256 от строки
//!   `"sudact-sample/v1\0" ‖ seed (8 байт, little-endian) ‖ 0 ‖ метка части ‖ 0 ‖ назначение`;
//! - шаг — xoshiro256** (Blackman, Vigna, 2018);
//! - число из `0..n` — отбраковкой, без смещения по модулю;
//! - выбор `k` из `n` — частичная перетасовка Фишера — Йетса.
//!
//! Изменение любого пункта меняет состав выборок: это несовместимое изменение,
//! оно должно попасть в журнал изменений.

use sha2::{Digest, Sha256};

/// Метка версии способа получения зерна.
const DOMAIN: &[u8] = b"sudact-sample/v1\0";

/// xoshiro256**.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rng {
    s: [u64; 4],
}

impl Rng {
    /// Генератор с заданным состоянием (нулевое состояние недопустимо и заменяется).
    pub(crate) fn from_state(s: [u64; 4]) -> Rng {
        if s == [0; 4] {
            Rng { s: [1, 0, 0, 0] }
        } else {
            Rng { s }
        }
    }

    /// Генератор для части `key` и назначения `purpose` («pages», «page:7», «pool»).
    /// Разные части и назначения дают независимые последовательности, а порядок
    /// обработки частей и страниц на результат не влияет.
    pub(crate) fn derive(seed: u64, key: &str, purpose: &str) -> Rng {
        let mut h = Sha256::new();
        h.update(DOMAIN);
        h.update(seed.to_le_bytes());
        h.update([0u8]);
        h.update(key.as_bytes());
        h.update([0u8]);
        h.update(purpose.as_bytes());
        let d = h.finalize();
        let mut s = [0u64; 4];
        for (slot, chunk) in s.iter_mut().zip(d.chunks_exact(8)) {
            let mut b = [0u8; 8];
            b.copy_from_slice(chunk);
            *slot = u64::from_le_bytes(b);
        }
        Rng::from_state(s)
    }

    /// Следующее 64-битное число.
    pub(crate) fn next_u64(&mut self) -> u64 {
        let s = &mut self.s;
        let result = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        result
    }

    /// Равномерное число из `0..n` (при `n ≤ 1` — 0).
    pub(crate) fn below(&mut self, n: u64) -> u64 {
        if n <= 1 {
            return 0;
        }
        // Отбрасываем начало диапазона, чтобы остаток был кратен n.
        let threshold = n.wrapping_neg() % n;
        loop {
            let x = self.next_u64();
            if x >= threshold {
                return x % n;
            }
        }
    }

    /// `k` разных индексов из `0..n`, по возрастанию (`k` больше `n` — все).
    pub(crate) fn choose(&mut self, n: usize, k: usize) -> Vec<usize> {
        let k = k.min(n);
        let mut v: Vec<usize> = (0..n).collect();
        for i in 0..k {
            let j = i + self.below((n - i) as u64) as usize;
            v.swap(i, j);
        }
        v.truncate(k);
        v.sort_unstable();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_xoshiro256starstar() {
        // Опорная последовательность xoshiro256** для состояния {1, 2, 3, 4}.
        let mut r = Rng::from_state([1, 2, 3, 4]);
        assert_eq!(r.next_u64(), 11520);
        assert_eq!(r.next_u64(), 0);
        assert_eq!(r.next_u64(), 1509978240);
        assert_eq!(r.next_u64(), 1215971899390074240);
    }

    #[test]
    fn derive_is_stable_and_separates_purposes() {
        let a: Vec<u64> = {
            let mut r = Rng::derive(1, "r", "pages");
            (0..3).map(|_| r.next_u64()).collect()
        };
        let b: Vec<u64> = {
            let mut r = Rng::derive(1, "r", "pages");
            (0..3).map(|_| r.next_u64()).collect()
        };
        assert_eq!(a, b);
        assert_ne!(Rng::derive(1, "r", "pool"), Rng::derive(1, "r", "pages"));
        assert_ne!(Rng::derive(2, "r", "pages"), Rng::derive(1, "r", "pages"));
        assert_ne!(
            Rng::derive(1, "r/w1", "pages"),
            Rng::derive(1, "r", "pages")
        );
        // Закреплённое значение: изменение способа получения зерна меняет выборки.
        assert_eq!(
            Rng::derive(1, "r", "pages").choose(50, 5),
            vec![10, 36, 39, 48, 49]
        );
    }

    #[test]
    fn below_and_choose_bounds() {
        let mut r = Rng::derive(7, "x", "y");
        for n in [1u64, 2, 3, 10, 500] {
            for _ in 0..200 {
                assert!(r.below(n) < n);
            }
        }
        assert_eq!(r.below(0), 0);
        let c = r.choose(10, 4);
        assert_eq!(c.len(), 4);
        assert!(c.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(r.choose(3, 10), vec![0, 1, 2]);
        assert!(r.choose(0, 2).is_empty());
    }

    #[test]
    fn choose_is_roughly_uniform() {
        let mut r = Rng::derive(3, "u", "u");
        let mut hits = [0u32; 10];
        for _ in 0..10_000 {
            for i in r.choose(10, 3) {
                hits[i] += 1;
            }
        }
        // ожидание 3000 на индекс
        assert!(hits.iter().all(|&h| (2700..3300).contains(&h)), "{hits:?}");
    }
}
