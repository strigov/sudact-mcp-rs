//! Отбор: квоты, случайные страницы или полное листание, выбор актов, веса.
//!
//! Отбор — чистая функция от параметров, дерева и полученных страниц: страницы
//! сначала получаются (с повтором сбойных в конце), затем по ним считается
//! выборка. Поэтому продолжение после перезапуска даёт тот же результат.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use super::SamplerConfig;
use super::fetch::{Fetcher, PageStatus};
use super::params::JobParams;
use super::quota::allocate;
use super::recon::{
    Recon, Tree, choose_pages, over_limit, pages_for_quota, pages_reachable, random_page_quotas,
    reachable_cards,
};
use super::rng::Rng;
use crate::domain::{Card, DocId, SiteQuery, TotalFound};

/// Часть выборки в работе и её итог.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct PartRun {
    pub key: String,
    pub label: String,
    #[serde(skip)]
    pub query: SiteQuery,
    /// N_h — найдено сайтом; `None` — неизвестно.
    pub found: Option<TotalFound>,
    pub suspect: Option<String>,
    /// Разведка части не удалась.
    pub recon_error: Option<String>,
    /// Часть не разведана (остановка).
    pub not_fetched: bool,
    /// Почему часть больше 500 не раздроблена.
    pub stop: Option<String>,
    /// P_h — достижимых страниц.
    pub reachable: u32,
    pub quota: u32,
    /// Выбранные (или пролистанные) страницы.
    pub pages: Vec<u32>,
    /// Страниц получено (с карточками или пустых).
    pub fetched: u32,
    pub failed: Vec<u32>,
    /// Не получены из-за остановки (бюджет, блокировка).
    pub missing: Vec<u32>,
    /// Ослабленная выдача вместо выдачи по запросу.
    pub relaxed: Vec<u32>,
    /// Получены пустыми, хотя найденное там есть: сайт считает и акты,
    /// которых не показывает.
    #[serde(default)]
    pub hollow: Vec<u32>,
    /// R_h — получено карточек с сайта.
    pub retrieved: u32,
    /// n_h — отобрано.
    pub selected: u32,
    /// Веса отобранных строк.
    pub weights: Vec<f64>,
    pub notes: Vec<String>,
}

impl PartRun {
    /// Часть участвует в отборе: число известно, больше нуля, без подозрения на сбой дат.
    pub(crate) fn eligible(&self) -> bool {
        self.suspect.is_none() && self.found.is_some_and(|t| t.count > 0)
    }

    /// Часть усечена: недостижимые страницы или получено меньше найденного.
    pub(crate) fn truncated(&self, full_listing: bool) -> bool {
        let Some(t) = self.found else {
            return false;
        };
        if self.suspect.is_some() {
            return false;
        }
        over_limit(t) || (full_listing && self.eligible() && (self.retrieved as u64) < t.count)
    }

    /// Часть не завершена: сбои, остановка, неизвестное число найденного.
    pub(crate) fn incomplete(&self) -> bool {
        self.recon_error.is_some()
            || self.not_fetched
            || !self.failed.is_empty()
            || !self.missing.is_empty()
            || !self.relaxed.is_empty()
    }

    /// Средний вес строк части.
    pub(crate) fn mean_weight(&self) -> Option<f64> {
        (!self.weights.is_empty())
            .then(|| self.weights.iter().sum::<f64>() / self.weights.len() as f64)
    }
}

/// Отобранная строка.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row {
    /// Номер части в [`Collection::parts`].
    pub part: usize,
    pub card: Card,
    pub weight: f64,
}

/// Итог отбора.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Collection {
    pub parts: Vec<PartRun>,
    pub rows: Vec<Row>,
    /// Карточек, уже отобранных в других частях или повторённых на странице.
    pub duplicates: u32,
    pub full_listing: bool,
}

fn part_runs(tree: &Tree) -> Vec<PartRun> {
    tree.leaves()
        .into_iter()
        .map(|i| {
            let n = &tree.nodes[i];
            let (found, recon_error, not_fetched) = match &n.recon {
                Recon::Known(t) => (Some(*t), None, false),
                Recon::Failed(e) => (None, Some(e.clone()), false),
                Recon::NotFetched => (None, None, true),
            };
            PartRun {
                key: n.key.clone(),
                label: n.label.clone(),
                query: n.query.clone(),
                found,
                suspect: n.suspect.clone(),
                recon_error,
                not_fetched,
                stop: n.stop.clone(),
                reachable: found.map_or(0, pages_reachable),
                quota: 0,
                pages: Vec::new(),
                fetched: 0,
                failed: Vec::new(),
                missing: Vec::new(),
                relaxed: Vec::new(),
                hollow: Vec::new(),
                retrieved: 0,
                selected: 0,
                weights: Vec::new(),
                notes: Vec::new(),
            }
        })
        .collect()
}

async fn part_done(f: &mut Fetcher) {
    f.progress.parts_done = f.progress.parts_done.saturating_add(1);
    f.save_progress().await;
}

/// Получает страницы и отбирает акты.
pub(crate) async fn collect(
    p: &JobParams,
    cfg: &SamplerConfig,
    tree: &Tree,
    f: &mut Fetcher,
) -> Collection {
    let mut parts = part_runs(tree);
    f.progress.parts_total = u32::try_from(parts.len()).unwrap_or(u32::MAX);
    f.progress.parts_done = 0;
    let full_listing = p.full_listing();
    let mut coll = if full_listing {
        listing(p, &mut parts, f).await
    } else {
        random_pages(p, cfg.per_page.max(1), &mut parts, f).await
    };
    for part in &mut parts {
        part.hollow = part
            .pages
            .iter()
            .copied()
            .filter(|&pg| {
                f.cached(&part.key, pg)
                    .is_some_and(|sp| sp.status == PageStatus::Empty)
            })
            .collect();
        annotate(part);
    }
    coll.parts = parts;
    coll.full_listing = full_listing;
    coll
}

/// Режим случайных страниц (9.1а).
async fn random_pages(p: &JobParams, m: u32, parts: &mut [PartRun], f: &mut Fetcher) -> Collection {
    let counts: Vec<Option<TotalFound>> = parts
        .iter()
        .map(|pt| pt.eligible().then_some(pt.found).flatten())
        .collect();
    let quotas = random_page_quotas(p.n, &counts);
    for (pt, q) in parts.iter_mut().zip(quotas) {
        pt.quota = q;
        if q > 0 {
            let k = pages_for_quota(q, m, pt.reachable);
            pt.pages = choose_pages(p.seed, &pt.key, pt.reachable, k);
        }
    }
    // получение
    for pt in parts.iter() {
        for &pg in &pt.pages {
            f.page(&pt.key, &pt.query, pg, false).await;
        }
        part_done(f).await;
    }
    // повтор сбойных страниц — один раз, в конце
    for pt in parts.iter() {
        for &pg in &pt.pages {
            if f.cached(&pt.key, pg)
                .is_some_and(|sp| sp.status == PageStatus::Failed && sp.attempts < 2)
            {
                f.page(&pt.key, &pt.query, pg, true).await;
            }
        }
    }
    // отбор
    let mut taken: HashSet<DocId> = HashSet::new();
    let mut rows = Vec::new();
    let mut duplicates = 0u32;
    for (idx, pt) in parts.iter_mut().enumerate() {
        let mut usable = Vec::new();
        for &pg in &pt.pages {
            match f.cached(&pt.key, pg) {
                Some(sp) if sp.usable() => usable.push(pg),
                Some(sp) if sp.status == PageStatus::Relaxed => pt.relaxed.push(pg),
                Some(_) => pt.failed.push(pg),
                None => pt.missing.push(pg),
            }
        }
        let k_eff = usable.len() as u32;
        pt.fetched = k_eff;
        if k_eff == 0 {
            continue;
        }
        if pt.pages.len() as u32 == pt.reachable {
            // Квоте нужны все достижимые страницы: часть получена целиком, и
            // предел m актов со страницы (он нужен, когда страницы выбираются)
            // только недобирал бы квоту. Отбор — из общего пула части.
            duplicates += whole_part(p, idx, pt, &usable, f, &mut taken, &mut rows);
            continue;
        }
        let mut remaining = pt.quota;
        let mut dups = 0u32;
        for &pg in &usable {
            let Some(sp) = f.cached(&pt.key, pg) else {
                continue;
            };
            pt.retrieved = pt
                .retrieved
                .saturating_add(u32::try_from(sp.cards.len()).unwrap_or(u32::MAX));
            // Д5: порядок выдачи сайта не влияет — карточки по идентификатору.
            let mut cards: BTreeMap<DocId, Card> = BTreeMap::new();
            for c in &sp.cards {
                if taken.contains(&c.card.doc_id) || cards.contains_key(&c.card.doc_id) {
                    dups += 1;
                    continue;
                }
                cards.insert(c.card.doc_id.clone(), c.to_card());
            }
            let c = cards.len();
            if c == 0 || remaining == 0 {
                continue;
            }
            let t = (m as usize).min(remaining as usize).min(c);
            let picks = Rng::derive(p.seed, &pt.key, &format!("page:{pg}")).choose(c, t);
            let cards: Vec<Card> = cards.into_values().collect();
            // π = (k/P)·(t/c); вес = 1/π
            let weight = (pt.reachable as f64 / k_eff as f64) * (c as f64 / t as f64);
            for i in picks {
                let card = cards[i].clone();
                taken.insert(card.doc_id.clone());
                rows.push(Row {
                    part: idx,
                    card,
                    weight,
                });
                pt.weights.push(weight);
            }
            pt.selected += t as u32;
            remaining -= t as u32;
        }
        duplicates += dups;
        if shortfall(pt) {
            pt.notes.push(format!(
                "отобрано {} из квоты {}: на выбранных страницах ({}) оказалось меньше подходящих актов, \
                 а с одной страницы берётся не больше {m}{}",
                pt.selected,
                pt.quota,
                usable.len(),
                dup_note(dups)
            ));
        }
    }
    Collection {
        parts: Vec::new(),
        rows,
        duplicates,
        full_listing: false,
    }
}

/// Часть получена целиком (выбраны все P достижимых страниц): t = min(квота,
/// R') актов из пула R' карточек полученных страниц, отсортированного по
/// идентификатору (Д5). π = (k/P)·(t/R'), вес = 1/π; при всех полученных
/// страницах вес = R'/t. Возвращает число повторов.
fn whole_part(
    p: &JobParams,
    idx: usize,
    pt: &mut PartRun,
    usable: &[u32],
    f: &Fetcher,
    taken: &mut HashSet<DocId>,
    rows: &mut Vec<Row>,
) -> u32 {
    let mut dups = 0u32;
    let mut pool: BTreeMap<DocId, Card> = BTreeMap::new();
    for &pg in usable {
        let Some(sp) = f.cached(&pt.key, pg) else {
            continue;
        };
        pt.retrieved = pt
            .retrieved
            .saturating_add(u32::try_from(sp.cards.len()).unwrap_or(u32::MAX));
        for c in &sp.cards {
            if taken.contains(&c.card.doc_id) || pool.contains_key(&c.card.doc_id) {
                dups += 1;
                continue;
            }
            pool.insert(c.card.doc_id.clone(), c.to_card());
        }
    }
    let r = pool.len();
    let t = (pt.quota as usize).min(r);
    if t > 0 {
        let picks = Rng::derive(p.seed, &pt.key, "pool").choose(r, t);
        let cards: Vec<Card> = pool.into_values().collect();
        // π = (k/P)·(t/R'); вес = 1/π
        let weight = (pt.reachable as f64 / usable.len() as f64) * (r as f64 / t as f64);
        for i in picks {
            let card = cards[i].clone();
            taken.insert(card.doc_id.clone());
            rows.push(Row {
                part: idx,
                card,
                weight,
            });
            pt.weights.push(weight);
        }
        pt.selected = t as u32;
    }
    if shortfall(pt) {
        pt.notes.push(format!(
            "отобрано {} из квоты {}: получены все достижимые страницы части, подходящих актов на них {r}{}",
            pt.selected,
            pt.quota,
            dup_note(dups)
        ));
    }
    dups
}

/// Квота части не набрана, хотя все её выбранные страницы получены: причину
/// пишет отбор (недобор из-за сбоев и остановки объясняют другие примечания).
fn shortfall(pt: &PartRun) -> bool {
    pt.eligible()
        && pt.selected < pt.quota
        && pt.failed.is_empty()
        && pt.missing.is_empty()
        && pt.relaxed.is_empty()
}

fn dup_note(dups: u32) -> String {
    if dups == 0 {
        String::new()
    } else {
        format!(
            " ({dups} карточек повторяли акты, уже отобранные в других частях или на других страницах)"
        )
    }
}

/// Столько пустых страниц подряд останавливают листание части. Две-три пустые
/// внутри выдачи бывают: на «бензопила дефект возврат» пусты 2-я и 3-я из 81.
const MAX_EMPTY_STREAK: u32 = 5;

/// Полное листание частей (режимы `random`, `stratified`, `by_region`).
async fn listing(p: &JobParams, parts: &mut [PartRun], f: &mut Fetcher) -> Collection {
    for pt in parts.iter_mut() {
        if !pt.eligible() {
            continue;
        }
        let total = pt.found.map_or(0, |t| t.count);
        let mut seen: HashSet<DocId> = HashSet::new();
        let mut first: Option<DocId> = None;
        let mut empty_streak = 0u32;
        for pg in 1..=pt.reachable {
            pt.pages.push(pg);
            let Some(sp) = f.page(&pt.key, &pt.query, pg, false).await else {
                break;
            };
            match sp.status {
                PageStatus::Failed => continue,
                PageStatus::Empty | PageStatus::Relaxed => {
                    empty_streak += 1;
                    if empty_streak >= MAX_EMPTY_STREAK {
                        pt.notes.push(format!(
                            "листание остановлено: пустых страниц подряд — {empty_streak} (по {pg}-ю)"
                        ));
                        break;
                    }
                    continue;
                }
                PageStatus::Ok => empty_streak = 0,
            }
            if pg == 1 {
                first = sp.cards.first().map(|c| c.card.doc_id.clone());
            } else if let Some(fd) = &first
                && sp.cards.iter().any(|c| &c.card.doc_id == fd)
            {
                pt.notes.push(format!(
                    "листание остановлено: страница {pg} повторила первую"
                ));
                break;
            }
            let before = seen.len();
            seen.extend(sp.cards.iter().map(|c| c.card.doc_id.clone()));
            if seen.len() == before {
                pt.notes.push(format!(
                    "листание остановлено: страница {pg} не дала новых актов"
                ));
                break;
            }
            if seen.len() as u64 >= total {
                break;
            }
        }
        part_done(f).await;
    }
    for pt in parts.iter() {
        for &pg in &pt.pages {
            if f.cached(&pt.key, pg)
                .is_some_and(|sp| sp.status == PageStatus::Failed && sp.attempts < 2)
            {
                f.page(&pt.key, &pt.query, pg, true).await;
            }
        }
    }
    // пулы частей, по идентификатору (Д5)
    let mut pools: Vec<BTreeMap<DocId, Card>> = Vec::with_capacity(parts.len());
    for pt in parts.iter_mut() {
        let mut pool = BTreeMap::new();
        for &pg in &pt.pages {
            match f.cached(&pt.key, pg) {
                Some(sp) if sp.usable() => {
                    pt.fetched += 1;
                    for c in &sp.cards {
                        pool.entry(c.card.doc_id.clone())
                            .or_insert_with(|| c.to_card());
                    }
                }
                Some(sp) if sp.status == PageStatus::Relaxed => pt.relaxed.push(pg),
                Some(_) => pt.failed.push(pg),
                None => pt.missing.push(pg),
            }
        }
        pt.retrieved = u32::try_from(pool.len()).unwrap_or(u32::MAX);
        pools.push(pool);
    }
    let weights: Vec<u64> = parts
        .iter()
        .map(|pt| {
            if pt.eligible() {
                pt.found.map_or(0, |t| t.count)
            } else {
                0
            }
        })
        .collect();
    let caps: Vec<u32> = parts
        .iter()
        .map(|pt| pt.found.map_or(0, reachable_cards).min(pt.retrieved))
        .collect();
    let quotas = allocate(p.n, &weights, &caps);
    let mut taken: HashSet<DocId> = HashSet::new();
    let mut rows = Vec::new();
    let mut duplicates = 0u32;
    for (idx, ((pt, pool), q)) in parts.iter_mut().zip(pools).zip(quotas).enumerate() {
        pt.quota = q;
        if q == 0 {
            continue;
        }
        let before = pool.len();
        let cands: Vec<Card> = pool
            .into_values()
            .filter(|c| !taken.contains(&c.doc_id))
            .collect();
        let dups = (before - cands.len()) as u32;
        duplicates += dups;
        let t = (q as usize).min(cands.len());
        if t < q as usize && pt.failed.is_empty() && pt.missing.is_empty() {
            pt.notes.push(format!(
                "отобрано {t} из квоты {q}: из {before} полученных актов части подходящих {}{}",
                cands.len(),
                dup_note(dups)
            ));
        }
        if t == 0 {
            continue;
        }
        let picks = Rng::derive(p.seed, &pt.key, "pool").choose(cands.len(), t);
        let n_h = pt.found.map_or(0, |t| t.count);
        // w_h = N_h / n_h
        let weight = n_h as f64 / t as f64;
        for i in picks {
            let card = cands[i].clone();
            taken.insert(card.doc_id.clone());
            rows.push(Row {
                part: idx,
                card,
                weight,
            });
            pt.weights.push(weight);
        }
        pt.selected = t as u32;
    }
    Collection {
        parts: Vec::new(),
        rows,
        duplicates,
        full_listing: true,
    }
}

fn list(pages: &[u32]) -> String {
    pages
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Примечания части: почему она усечена, не завершена, исключена.
fn annotate(pt: &mut PartRun) {
    let mut notes = Vec::new();
    if let Some(why) = &pt.suspect {
        notes.push(format!(
            "исключена из отбора: подозрение на сбой фильтра дат ({why})"
        ));
    }
    if let Some(e) = &pt.recon_error {
        notes.push(format!("число найденного не получено: {e}"));
    }
    if pt.not_fetched {
        notes.push("часть не разведана: задание остановлено раньше".to_string());
    }
    if let Some(t) = pt.found
        && t.lower_bound
    {
        notes.push(format!(
            "сайт сообщил нижнюю границу («более {}»): часть не входит в расчёт охвата",
            t.count
        ));
    }
    if let Some(why) = &pt.stop {
        notes.push(format!("не раздроблена: {why}"));
    }
    if !pt.failed.is_empty() {
        notes.push(format!(
            "страницы {} не получены и после повтора",
            list(&pt.failed)
        ));
    }
    if !pt.missing.is_empty() {
        notes.push(format!(
            "страницы {} не запрошены: задание остановлено",
            list(&pt.missing)
        ));
    }
    if !pt.hollow.is_empty() {
        notes.push(format!(
            "страницы {} сайт отдал пустыми: часть найденного он считает, но не показывает",
            list(&pt.hollow)
        ));
    }
    if !pt.relaxed.is_empty() {
        notes.push(format!(
            "на страницах {} сайт показал выдачу по ослабленному запросу; они не учтены",
            list(&pt.relaxed)
        ));
    }
    // Недобор квоты при полученных страницах объясняет сам отбор (в pt.notes):
    // причина у случайных страниц, части целиком и листания разная.
    notes.append(&mut pt.notes);
    pt.notes = notes;
}
