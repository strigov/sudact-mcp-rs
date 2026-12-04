//! Квоты частей (Д6): пропорционально числу найденного, методом наибольшего
//! остатка, без нижней границы «хотя бы один акт на часть».
//!
//! Оригинал считал квоту как `max(1, round(n · N_h / ΣN))` и затем обрезал
//! выборку до `n`: малые части получали больше своей доли. Здесь:
//!
//! 1. каждой части — целая часть доли `n · N_h / ΣN`;
//! 2. недостающие до `n` единицы — частям с наибольшими дробными остатками
//!    (при равенстве — части, идущей раньше);
//! 3. квота не больше потолка части (достижимых карточек); излишек сверх
//!    потолка заново делится между остальными частями так же, пропорционально.
//!
//! Если потолков не хватает на `n`, сумма квот меньше `n` — это сообщается в отчёте.

/// Квоты для частей с весами `weights` (число найденного) и потолками `caps`.
/// Часть с нулевым весом или потолком получает 0. Сумма квот — `min(n, Σ потолков)`.
pub(crate) fn allocate(n: u32, weights: &[u64], caps: &[u32]) -> Vec<u32> {
    let len = weights.len().min(caps.len());
    let mut out = vec![0u32; weights.len()];
    let mut fixed: Vec<bool> = (0..weights.len())
        .map(|i| i >= len || weights[i] == 0 || caps[i] == 0)
        .collect();
    loop {
        let active: Vec<usize> = (0..len).filter(|&i| !fixed[i]).collect();
        let used: u64 = (0..len).filter(|&i| fixed[i]).map(|i| out[i] as u64).sum();
        let pool = (n as u64).saturating_sub(used);
        if active.is_empty() || pool == 0 {
            break;
        }
        let shares = largest_remainder(
            pool,
            &active.iter().map(|&i| weights[i]).collect::<Vec<_>>(),
        );
        let over: Vec<usize> = active
            .iter()
            .zip(&shares)
            .filter(|&(&i, &s)| s > caps[i] as u64)
            .map(|(&i, _)| i)
            .collect();
        if over.is_empty() {
            for (&i, &s) in active.iter().zip(&shares) {
                out[i] = u32::try_from(s).unwrap_or(u32::MAX);
            }
            break;
        }
        for i in over {
            out[i] = caps[i];
            fixed[i] = true;
        }
    }
    out
}

/// Делит `pool` пропорционально `weights` методом наибольшего остатка.
fn largest_remainder(pool: u64, weights: &[u64]) -> Vec<u64> {
    let total: u128 = weights.iter().map(|&w| w as u128).sum();
    if total == 0 {
        return vec![0; weights.len()];
    }
    let mut shares: Vec<u64> = Vec::with_capacity(weights.len());
    let mut rems: Vec<(u128, usize)> = Vec::with_capacity(weights.len());
    for (i, &w) in weights.iter().enumerate() {
        let num = pool as u128 * w as u128;
        shares.push(u64::try_from(num / total).unwrap_or(u64::MAX));
        rems.push((num % total, i));
    }
    let given: u64 = shares.iter().sum();
    let left = pool.saturating_sub(given) as usize;
    rems.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for &(_, i) in rems.iter().take(left) {
        shares[i] += 1;
    }
    shares
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_to_n_without_floor_of_one() {
        // Оригинал дал бы малым частям по одному акту.
        let q = allocate(50, &[1000, 10, 10, 3], &[500, 500, 500, 500]);
        assert_eq!(q.iter().sum::<u32>(), 50);
        assert_eq!(q, vec![49, 1, 0, 0]);
        let q = allocate(10, &[10_000, 1], &[500, 500]);
        assert_eq!(q, vec![10, 0]);
    }

    #[test]
    fn proportional_and_deterministic_ties() {
        assert_eq!(allocate(6, &[1, 1, 1], &[9, 9, 9]), vec![2, 2, 2]);
        assert_eq!(allocate(5, &[1, 1, 1], &[9, 9, 9]), vec![2, 2, 1]);
        assert_eq!(
            allocate(100, &[300, 200, 500], &[500, 500, 500]),
            vec![30, 20, 50]
        );
    }

    #[test]
    fn caps_redistribute_proportionally() {
        // первая часть упирается в потолок 5; остаток 45 делится 2:1
        let q = allocate(50, &[1000, 200, 100], &[5, 500, 500]);
        assert_eq!(q, vec![5, 30, 15]);
        // потолков не хватает на n
        let q = allocate(50, &[10, 10], &[3, 4]);
        assert_eq!(q, vec![3, 4]);
    }

    #[test]
    fn zero_weights_and_caps() {
        assert_eq!(allocate(10, &[0, 5], &[500, 500]), vec![0, 10]);
        assert_eq!(allocate(10, &[5, 5], &[0, 500]), vec![0, 10]);
        assert_eq!(allocate(10, &[0, 0], &[500, 500]), vec![0, 0]);
        assert_eq!(allocate(0, &[5], &[5]), vec![0]);
        assert!(allocate(10, &[], &[]).is_empty());
    }
}
