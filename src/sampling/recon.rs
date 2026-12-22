//! Разведка: дерево частей, дробление, сверка сумм (Д4), признак сбоя
//! фильтра дат (Д9), оценка плана.
//!
//! Корень дерева — весь запрос. Узел, где найдено больше 500 (или число —
//! нижняя граница, Д8), дробится по следующему измерению; каждый новый узел
//! разведывается первой страницей выдачи. Листья дерева — части выборки.
//!
//! Разведка детерминирована: при тех же полученных страницах она строит то же
//! дерево. Поэтому задание после перезапуска просто повторяет её — страницы
//! берутся из хранилища, запросов к сайту нет.

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeSet, BinaryHeap};

use chrono::{Datelike, NaiveDate};

use super::fetch::{Fetcher, StoredPage};
use super::params::JobParams;
use super::quota::allocate;
use super::rng::Rng;
use crate::api::{SampleMode, SamplePlan, Unallocated};
use crate::domain::dates::DateWindow;
use crate::domain::{Dicts, FilterKind, Section, SiteQuery, TotalFound};

/// Предел выдачи сайта на один запрос.
pub(crate) const SITE_LIMIT: u64 = 500;
/// Достижимых страниц выдачи.
pub(crate) const MAX_PAGES: u32 = 50;
/// Карточек на странице выдачи.
pub(crate) const PAGE_SIZE: u64 = 10;
/// Окно короче этого числа дней дальше не дробится («до месяца»).
const MIN_SPLIT_DAYS: i64 = 31;
/// Доля бюджета задания на разведку.
const RECON_SHARE: f64 = 0.4;
/// Метка корня.
pub(crate) const ROOT_LABEL: &str = "весь запрос";

/// Достижимых страниц у части, где найдено `count`.
pub(crate) fn pages_reachable(t: TotalFound) -> u32 {
    if t.lower_bound {
        return MAX_PAGES;
    }
    let p = t.count.div_ceil(PAGE_SIZE);
    u32::try_from(p.min(MAX_PAGES as u64)).unwrap_or(MAX_PAGES)
}

/// Сколько карточек части достижимо (не больше 500).
pub(crate) fn reachable_cards(t: TotalFound) -> u32 {
    if t.lower_bound {
        return SITE_LIMIT as u32;
    }
    u32::try_from(t.count.min(SITE_LIMIT)).unwrap_or(SITE_LIMIT as u32)
}

/// Часть больше предела выдачи: страницы дальше 50-й недостижимы.
pub(crate) fn over_limit(t: TotalFound) -> bool {
    t.lower_bound || t.count > SITE_LIMIT
}

/// Страниц на разведку: не больше 40 % бюджета задания.
pub(crate) fn recon_cap(budget: u32, page_cost: u32) -> u32 {
    let pages = (budget as f64 * RECON_SHARE / page_cost.max(1) as f64).floor();
    (pages.clamp(0.0, u32::MAX as f64) as u32).max(1)
}

/// Измерение дробления.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dim {
    Area,
    Instance,
    /// Окна лет: десять последних лет и одно окно «ранее».
    Years,
    /// Деление окна дат пополам: год → полугодие → квартал → месяц.
    Halves,
}

impl Dim {
    fn is_date(self) -> bool {
        matches!(self, Dim::Years | Dim::Halves)
    }
}

/// Итог разведки узла.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Recon {
    /// Не разведан (остановка до запроса).
    NotFetched,
    Known(TotalFound),
    /// Страница не получена и после повтора.
    Failed(String),
}

/// Узел дерева частей.
#[derive(Debug, Clone)]
pub(crate) struct Node {
    /// Стабильный ключ из кодов фильтров и дат: `r`, `r/a1011`, `r/w20250101-20251231`.
    pub key: String,
    pub label: String,
    pub query: SiteQuery,
    pub window: Option<DateWindow>,
    /// Окно введено дроблением (а не задано пользователем).
    own_window: bool,
    /// Метки измерений «регион», «инстанция».
    segs: Vec<String>,
    level: usize,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub recon: Recon,
    /// Подозрение на сбой фильтра дат: причина.
    pub suspect: Option<String>,
    /// Почему узел больше 500 не раздроблен.
    pub stop: Option<String>,
}

impl Node {
    pub(crate) fn found(&self) -> Option<TotalFound> {
        match self.recon {
            Recon::Known(t) => Some(t),
            _ => None,
        }
    }

    fn needs_split(&self) -> bool {
        self.suspect.is_none() && self.found().is_some_and(over_limit)
    }
}

/// Дерево частей с итогами разведки.
#[derive(Debug, Clone)]
pub(crate) struct Tree {
    pub nodes: Vec<Node>,
    pub unallocated: Vec<Unallocated>,
    /// Страниц разведки (узлов дерева): каждая стоит `page_cost`.
    pub recon_pages: u32,
    pub recon_cap: u32,
    /// Разведка прервана остановкой получения (срок, блокировка, бюджет).
    pub interrupted: bool,
    /// Узлы, которые по бюджету разведки не раздроблены.
    pub cap_hit: bool,
}

impl Tree {
    pub(crate) fn root(&self) -> &Node {
        &self.nodes[0]
    }

    /// Листья — части выборки — в порядке обхода (родитель, затем дети по порядку).
    pub(crate) fn leaves(&self) -> Vec<usize> {
        let mut out = Vec::new();
        let mut stack = vec![0usize];
        while let Some(i) = stack.pop() {
            let n = &self.nodes[i];
            if n.children.is_empty() {
                out.push(i);
            } else {
                stack.extend(n.children.iter().rev().copied());
            }
        }
        out
    }

    /// Окна с подозрением на сбой фильтра дат.
    pub(crate) fn suspects(&self) -> Vec<usize> {
        (0..self.nodes.len())
            .filter(|&i| self.nodes[i].suspect.is_some())
            .collect()
    }

    /// Оценка числа найденного для неразведанного узла: остаток родителя
    /// поровну между неразведанными соседями. Только для оценки плана.
    pub(crate) fn imputed(&self, i: usize) -> Option<u64> {
        let parent = &self.nodes[self.nodes[i].parent?];
        let pt = parent.found()?;
        let siblings = &parent.children;
        let known: u64 = siblings
            .iter()
            .filter_map(|&s| self.nodes[s].found())
            .map(|t| t.count)
            .sum();
        let unknown = siblings
            .iter()
            .filter(|&&s| self.nodes[s].found().is_none())
            .count() as u64;
        Some(pt.count.saturating_sub(known).div_ceil(unknown.max(1)))
    }
}

/// Окна по умолчанию: десять последних лет и окно «ранее» с 1990 года.
pub(crate) fn default_windows(today: NaiveDate) -> Vec<DateWindow> {
    let cy = today.year();
    let mut v = Vec::new();
    if let (Some(from), Some(to)) = (
        NaiveDate::from_ymd_opt(1990, 1, 1),
        NaiveDate::from_ymd_opt(cy - 10, 12, 31),
    ) && let Some(w) = DateWindow::new(from, to)
    {
        v.push(w);
    }
    for y in cy - 9..=cy {
        if let Some(w) = DateWindow::year(y) {
            v.push(w);
        }
    }
    v
}

/// Окно корня: даты пользователя (недостающая граница — 1990 год или сегодня).
fn root_window(q: &SiteQuery, today: NaiveDate) -> Option<DateWindow> {
    if q.date_from.is_none() && q.date_to.is_none() {
        return None;
    }
    let from = q
        .date_from
        .or_else(|| NaiveDate::from_ymd_opt(1990, 1, 1))?;
    let to = q.date_to.unwrap_or_else(|| today.max(from));
    DateWindow::new(from, to)
}

fn compact(d: NaiveDate) -> String {
    d.format("%Y%m%d").to_string()
}

fn window_days(w: &DateWindow) -> i64 {
    (w.to - w.from).num_days() + 1
}

/// Измерения дробления для режима и раздела (architecture.md, 9.1).
fn dims_for(p: &JobParams) -> Vec<Dim> {
    let mut v = Vec::new();
    if p.resolved_mode() == SampleMode::ByRegion {
        if p.section.supports(FilterKind::Area) && p.query.area.is_none() {
            v.push(Dim::Area);
        }
        if p.section == Section::Regular && p.query.instance.is_none() {
            v.push(Dim::Instance);
        }
    }
    v.push(Dim::Years);
    v.push(Dim::Halves);
    v
}

fn next_dim(node: &Node, dims: &[Dim]) -> Option<Dim> {
    let mut lvl = node.level;
    loop {
        match dims.get(lvl)? {
            Dim::Years if node.window.is_some() => lvl += 1,
            Dim::Halves => {
                return node
                    .window
                    .filter(|w| window_days(w) > MIN_SPLIT_DAYS)
                    .map(|_| Dim::Halves);
            }
            d => return Some(*d),
        }
    }
}

struct NewChild {
    seg_key: String,
    seg_label: Option<String>,
    query: SiteQuery,
    window: Option<DateWindow>,
    own_window: bool,
    level: usize,
}

fn make_children(node: &Node, dim: Dim, p: &JobParams, dicts: &Dicts) -> Vec<NewChild> {
    let with_window = |w: DateWindow, level: usize| {
        let mut q = node.query.clone();
        q.date_from = Some(w.from);
        q.date_to = Some(w.to);
        NewChild {
            seg_key: format!("w{}-{}", compact(w.from), compact(w.to)),
            seg_label: None,
            query: q,
            window: Some(w),
            own_window: true,
            level,
        }
    };
    match dim {
        Dim::Area => dicts
            .section(p.section)
            .area
            .into_iter()
            .map(|e| {
                let mut q = node.query.clone();
                q.area = Some(e.code.clone());
                NewChild {
                    seg_key: format!("a{}", e.code),
                    seg_label: Some(e.name),
                    query: q,
                    window: node.window,
                    own_window: node.own_window,
                    level: node.level + 1,
                }
            })
            .collect(),
        Dim::Instance => dicts
            .section(p.section)
            .instance
            .into_iter()
            .map(|e| {
                let mut q = node.query.clone();
                q.instance = Some(e.code.clone());
                NewChild {
                    seg_key: format!("i{}", e.code),
                    seg_label: Some(e.name),
                    query: q,
                    window: node.window,
                    own_window: node.own_window,
                    level: node.level + 1,
                }
            })
            .collect(),
        Dim::Years => default_windows(p.today)
            .into_iter()
            .map(|w| with_window(w, node.level + 1))
            .collect(),
        Dim::Halves => match node.window.and_then(|w| w.halves()) {
            Some((a, b)) => vec![with_window(a, node.level), with_window(b, node.level)],
            None => Vec::new(),
        },
    }
}

fn label_for(segs: &[String], window: Option<DateWindow>, own_window: bool) -> String {
    let mut parts: Vec<String> = segs.to_vec();
    if own_window && let Some(w) = window {
        parts.push(w.label());
    }
    if parts.is_empty() {
        ROOT_LABEL.to_string()
    } else {
        parts.join(" / ")
    }
}

/// Очередь дробления: сначала нижние границы, затем узлы с наибольшим числом.
#[derive(PartialEq, Eq)]
struct SplitEntry {
    lower_bound: bool,
    count: u64,
    key: Reverse<String>,
    id: usize,
}

impl Ord for SplitEntry {
    fn cmp(&self, o: &Self) -> Ordering {
        (self.lower_bound, self.count, &self.key).cmp(&(o.lower_bound, o.count, &o.key))
    }
}

impl PartialOrd for SplitEntry {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

fn entry(tree: &Tree, id: usize) -> SplitEntry {
    let n = &tree.nodes[id];
    let t = n.found().unwrap_or(TotalFound::ZERO);
    SplitEntry {
        lower_bound: t.lower_bound,
        count: t.count,
        key: Reverse(n.key.clone()),
        id,
    }
}

fn recon_of(sp: Option<StoredPage>) -> Recon {
    match sp {
        None => Recon::NotFetched,
        Some(sp) => match sp.found() {
            Some(t) => Recon::Known(t),
            None => Recon::Failed(
                sp.error
                    .unwrap_or_else(|| "сайт не сообщил число найденного".to_string()),
            ),
        },
    }
}

async fn fetch_node(tree: &mut Tree, id: usize, f: &mut Fetcher, retry: bool) {
    let (key, query) = {
        let n = &tree.nodes[id];
        (n.key.clone(), n.query.clone())
    };
    let sp = f.page(&key, &query, 1, retry).await;
    tree.nodes[id].recon = recon_of(sp);
}

/// Режим без дробления: одна часть.
fn single_part(p: &JobParams, total: TotalFound) -> bool {
    p.resolved_mode() == SampleMode::Random || !over_limit(total)
}

/// Признак (в): больше половины карточек первой страницы датированы вне окна
/// с учётом отставания даты заголовка от даты акта
/// (`domain::dates::title_dates_suspect`: раньше окна — больше 7 дней, позже —
/// больше 180 дней).
fn dates_outside(node: &Node, f: &Fetcher) -> Option<String> {
    let w = node.window?;
    let sp = f.cached(&node.key, 1)?;
    let dates: Vec<_> = sp.cards.iter().filter_map(|c| c.title_date).collect();
    crate::domain::dates::title_dates_suspect(Some(w.from), Some(w.to), dates.iter().copied())
        .then(|| {
            let outside = dates
                .iter()
                .filter(|d| crate::domain::dates::title_date_outside(Some(w.from), Some(w.to), **d))
                .count();
            format!(
                "даты в заголовках {outside} из {} карточек первой страницы лежат вне окна (раньше больше чем на неделю или позже больше чем на полгода)",
                dates.len()
            )
        })
}

fn page1_ids(node: &Node, f: &Fetcher) -> BTreeSet<String> {
    f.cached(&node.key, 1)
        .map(|sp| {
            sp.cards
                .iter()
                .map(|c| c.card.doc_id.as_str().to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Сбой фильтра дат среди детей узла `parent` (Д9): дети сравниваются между
/// собой и с родителем, а не только с общим числом без дат.
///
/// Окно, законно покрывающее весь родительский корпус, не подозревается и
/// тогда, когда соседнее окно сбойное: сосед, у которого даты первой страницы
/// вне окна (признак (в)) или число больше родительского (у настоящей части
/// так не бывает), свидетелем для признака (а) не считается, а в паре (б),
/// где даты указывают на одно окно, подозревается только оно.
fn detect_suspects(tree: &mut Tree, parent: usize, f: &Fetcher) {
    let kids = tree.nodes[parent].children.clone();
    let pt = tree.nodes[parent].found();
    // (в) даты в заголовках вне окна — прямое свидетельство против окна
    let dated: Vec<(usize, String)> = kids
        .iter()
        .filter_map(|&k| dates_outside(&tree.nodes[k], f).map(|why| (k, why)))
        .collect();
    let bad = |k: usize| dated.iter().any(|(i, _)| *i == k);
    let mut marks: Vec<(usize, String)> = Vec::new();
    // (а) в окне столько же, сколько у родителя, а соседние окна не пусты
    if let Some(pt) = pt.filter(|t| !t.lower_bound && t.count > 0) {
        // сосед, который мог бы быть настоящей частью родителя
        let fits = |t: TotalFound| {
            if t.lower_bound {
                t.count < pt.count
            } else {
                t.count <= pt.count
            }
        };
        for &k in &kids {
            let Some(kt) = tree.nodes[k].found() else {
                continue;
            };
            let others_nonzero = kids.iter().filter(|&&o| o != k && !bad(o)).any(|&o| {
                tree.nodes[o]
                    .found()
                    .is_some_and(|t| t.count > 0 && fits(t))
            });
            if !kt.lower_bound && kt.count == pt.count && others_nonzero {
                marks.push((
                    k,
                    format!(
                        "в окне найдено столько же ({}), сколько у родительской части, при непустых соседних окнах",
                        kt.count
                    ),
                ));
            }
        }
    }
    // (б) два соседних окна с одинаковым числом и одинаковой первой страницей
    for (i, &a) in kids.iter().enumerate() {
        for &b in &kids[i + 1..] {
            let (Some(ta), Some(tb)) = (tree.nodes[a].found(), tree.nodes[b].found()) else {
                continue;
            };
            if ta.lower_bound || tb.lower_bound || ta.count == 0 || ta.count != tb.count {
                continue;
            }
            // Даты указывают на одно из окон — оно и сбойное (его отметит (в)),
            // другое законно содержит те же акты.
            if bad(a) != bad(b) {
                continue;
            }
            let ia = page1_ids(&tree.nodes[a], f);
            if !ia.is_empty() && ia == page1_ids(&tree.nodes[b], f) {
                let why = format!(
                    "соседние окна «{}» и «{}» дали одинаковое число ({}) и одну и ту же первую страницу",
                    tree.nodes[a].label, tree.nodes[b].label, ta.count
                );
                marks.push((a, why.clone()));
                marks.push((b, why));
            }
        }
    }
    marks.extend(dated);
    for (k, why) in marks {
        if tree.nodes[k].suspect.is_none() {
            tree.nodes[k].suspect = Some(why);
        }
    }
}

/// Сверка сумм (Д4): сумма дочерних частей против родителя.
fn reconcile(tree: &mut Tree, parent: usize) {
    let p = &tree.nodes[parent];
    let Some(pt) = p.found().filter(|t| !t.lower_bound) else {
        return;
    };
    let mut sum = 0u64;
    for &k in &p.children {
        match tree.nodes[k].found() {
            Some(t) if !t.lower_bound => sum += t.count,
            _ => return,
        }
    }
    if sum != pt.count {
        let diff =
            i64::try_from(pt.count).unwrap_or(i64::MAX) - i64::try_from(sum).unwrap_or(i64::MAX);
        tree.unallocated.push(Unallocated {
            parent: p.label.clone(),
            parent_found: pt.count,
            children_found: sum,
            difference: diff,
        });
    }
}

fn add_children(tree: &mut Tree, parent: usize, kids: Vec<NewChild>) -> Vec<usize> {
    let mut ids = Vec::with_capacity(kids.len());
    for c in kids {
        let p = &tree.nodes[parent];
        let mut segs = p.segs.clone();
        if let Some(l) = c.seg_label {
            segs.push(l);
        }
        let node = Node {
            key: format!("{}/{}", p.key, c.seg_key),
            label: label_for(&segs, c.window, c.own_window),
            query: c.query,
            window: c.window,
            own_window: c.own_window,
            segs,
            level: c.level,
            parent: Some(parent),
            children: Vec::new(),
            recon: Recon::NotFetched,
            suspect: None,
            stop: None,
        };
        let id = tree.nodes.len();
        tree.nodes.push(node);
        tree.nodes[parent].children.push(id);
        ids.push(id);
    }
    ids
}

/// Разведка: строит дерево частей, запрашивая первые страницы узлов.
pub(crate) async fn reconnoitre(p: &JobParams, dicts: &Dicts, f: &mut Fetcher) -> Tree {
    let root = Node {
        key: "r".into(),
        label: ROOT_LABEL.into(),
        query: p.query.clone(),
        window: root_window(&p.query, p.today),
        own_window: false,
        segs: Vec::new(),
        level: 0,
        parent: None,
        children: Vec::new(),
        recon: Recon::NotFetched,
        suspect: None,
        stop: None,
    };
    let mut tree = Tree {
        nodes: vec![root],
        unallocated: Vec::new(),
        recon_pages: 1,
        recon_cap: recon_cap(p.budget, f.page_cost()),
        interrupted: false,
        cap_hit: false,
    };
    fetch_node(&mut tree, 0, f, false).await;
    if matches!(tree.nodes[0].recon, Recon::Failed(_)) {
        fetch_node(&mut tree, 0, f, true).await;
    }
    let Some(total) = tree.nodes[0].found() else {
        tree.interrupted = f.halt.is_some();
        return tree;
    };
    if total.count == 0 && !total.lower_bound {
        return tree;
    }
    if let Some(why) = dates_outside(&tree.nodes[0], f) {
        tree.nodes[0].suspect = Some(why);
        return tree;
    }
    if single_part(p, total) {
        return tree;
    }
    let dims = dims_for(p);
    let mut heap = BinaryHeap::new();
    heap.push(entry(&tree, 0));
    while let Some(e) = heap.pop() {
        if f.halt.is_some() {
            tree.interrupted = true;
            break;
        }
        let id = e.id;
        let Some(dim) = next_dim(&tree.nodes[id], &dims) else {
            tree.nodes[id].stop =
                Some("дробить дальше некуда: окно дат не длиннее месяца".to_string());
            continue;
        };
        let kids = make_children(&tree.nodes[id], dim, p, dicts);
        if kids.is_empty() {
            tree.nodes[id].stop = Some("дробить дальше некуда".to_string());
            continue;
        }
        let need = u32::try_from(kids.len()).unwrap_or(u32::MAX);
        if tree.recon_pages.saturating_add(need) > tree.recon_cap {
            tree.nodes[id].stop = Some(format!(
                "бюджет разведки исчерпан: на дробление нужно ещё {need} страниц"
            ));
            tree.cap_hit = true;
            continue;
        }
        tree.recon_pages += need;
        let ids = add_children(&mut tree, id, kids);
        f.prefetch(
            ids.iter()
                .map(|&c| (tree.nodes[c].key.clone(), tree.nodes[c].query.clone()))
                .collect(),
        )
        .await;
        for &c in &ids {
            fetch_node(&mut tree, c, f, false).await;
        }
        for &c in &ids {
            if matches!(tree.nodes[c].recon, Recon::Failed(_)) {
                fetch_node(&mut tree, c, f, true).await;
            }
        }
        if dim.is_date() {
            detect_suspects(&mut tree, id, f);
        }
        reconcile(&mut tree, id);
        if f.halt.is_some() {
            tree.interrupted = true;
            break;
        }
        for &c in &ids {
            if tree.nodes[c].needs_split() {
                heap.push(entry(&tree, c));
            }
        }
    }
    tree
}

/// Квоты частей для случайных страниц: потолок — достижимые карточки.
/// `counts[i]` — число найденного (или оценка), `None` — часть не участвует.
pub(crate) fn random_page_quotas(n: u32, counts: &[Option<TotalFound>]) -> Vec<u32> {
    let weights: Vec<u64> = counts.iter().map(|c| c.map_or(0, |t| t.count)).collect();
    let caps: Vec<u32> = counts
        .iter()
        .map(|c| c.map_or(0, reachable_cards))
        .collect();
    allocate(n, &weights, &caps)
}

/// Страницы, выбранные для части: `k` разных из `1..=pages`, по возрастанию.
pub(crate) fn choose_pages(seed: u64, key: &str, pages: u32, k: u32) -> Vec<u32> {
    Rng::derive(seed, key, "pages")
        .choose(pages as usize, k as usize)
        .into_iter()
        .map(|i| i as u32 + 1)
        .collect()
}

/// Сколько страниц брать в части с квотой `quota`: по `m` актов со страницы.
pub(crate) fn pages_for_quota(quota: u32, m: u32, reachable: u32) -> u32 {
    quota.div_ceil(m.max(1)).min(reachable)
}

/// Оценка плана по (возможно, неполному) дереву.
pub(crate) struct Estimate {
    pub requests: u32,
    pub parts: u32,
    pub resolved_mode: SampleMode,
    /// Оценка предварительная: часть узлов не разведана.
    pub rough: bool,
}

/// Оценка числа запросов: разведка (все узлы дерева, в том числе
/// неразведанные) + страницы отбора, которых нет среди страниц разведки
/// + тексты (`with_texts`). Неразведанные части оцениваются остатком родителя.
pub(crate) fn estimate(p: &JobParams, tree: &Tree, per_page: u32, page_cost: u32) -> Estimate {
    let pc = page_cost;
    let root = tree.root();
    if matches!(root.recon, Recon::NotFetched | Recon::Failed(_)) {
        // Ничего не известно: окна по умолчанию без дробления.
        let windows = match root.window {
            Some(_) => 2u32,
            None => default_windows(p.today).len() as u32,
        };
        let sample_pages = if p.full_listing() {
            windows * (MAX_PAGES - 1)
        } else {
            p.n.div_ceil(per_page.max(1))
                .saturating_add(windows)
                .min(p.n)
        };
        let texts = if p.with_texts { p.n } else { 0 };
        return Estimate {
            requests: (1 + windows + sample_pages) * pc + texts,
            parts: windows,
            resolved_mode: p.resolved_mode(),
            rough: true,
        };
    }
    let leaves = tree.leaves();
    let mut rough = false;
    let counts: Vec<Option<TotalFound>> = leaves
        .iter()
        .map(|&i| {
            let n = &tree.nodes[i];
            if n.suspect.is_some() {
                return None;
            }
            match &n.recon {
                Recon::Known(t) => Some(*t),
                Recon::NotFetched => {
                    rough = true;
                    tree.imputed(i).map(TotalFound::exact)
                }
                Recon::Failed(_) => None,
            }
        })
        .collect();
    let nodes = u32::try_from(tree.nodes.len()).unwrap_or(u32::MAX);
    let (sample_pages, texts) = if p.full_listing() {
        let pages: u32 = counts
            .iter()
            .flatten()
            .filter(|t| t.count > 0)
            .map(|t| pages_reachable(*t).saturating_sub(1))
            .sum();
        let caps: Vec<u32> = counts
            .iter()
            .map(|c| c.map_or(0, reachable_cards))
            .collect();
        let weights: Vec<u64> = counts.iter().map(|c| c.map_or(0, |t| t.count)).collect();
        let q: u32 = allocate(p.n, &weights, &caps).iter().sum();
        (pages, q)
    } else {
        let quotas = random_page_quotas(p.n, &counts);
        let mut pages = 0u32;
        for ((&leaf, c), &q) in leaves.iter().zip(&counts).zip(&quotas) {
            let Some(t) = c else { continue };
            if q == 0 {
                continue;
            }
            let reach = pages_reachable(*t);
            let k = pages_for_quota(q, per_page, reach);
            let chosen = choose_pages(p.seed, &tree.nodes[leaf].key, reach, k);
            // первая страница — та же, что у разведки части
            pages += chosen.iter().filter(|&&pg| pg != 1).count() as u32;
        }
        (pages, quotas.iter().sum())
    };
    let texts = if p.with_texts { texts } else { 0 };
    Estimate {
        requests: nodes
            .saturating_mul(pc)
            .saturating_add(sample_pages.saturating_mul(pc))
            .saturating_add(texts),
        parts: u32::try_from(leaves.len()).unwrap_or(u32::MAX),
        resolved_mode: p.resolved_mode(),
        rough,
    }
}

/// План для ответа `sudact_sample_start`.
pub(crate) fn plan(
    p: &JobParams,
    tree: &Tree,
    est: &Estimate,
    daily_remaining: u32,
    requests_used_for_plan: u32,
    rate_per_sec: f64,
) -> SamplePlan {
    let total = tree.root().found();
    let empty = total.is_some_and(|t| t.count == 0 && !t.lower_bound);
    SamplePlan {
        section: p.section,
        mode: est.resolved_mode,
        n: p.n,
        seed: p.seed,
        total_found: total.map(|t| t.count),
        total_is_lower_bound: total.is_some_and(|t| t.lower_bound),
        parts_expected: if empty { 0 } else { est.parts },
        requests_estimate: est.requests,
        minutes_estimate: super::fetch::minutes_for(est.requests, rate_per_sec),
        budget: p.budget,
        daily_remaining,
        fits_budget: est.requests <= p.budget,
        requests_used_for_plan,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reachable_pages_and_cards() {
        assert_eq!(pages_reachable(TotalFound::exact(0)), 0);
        assert_eq!(pages_reachable(TotalFound::exact(1)), 1);
        assert_eq!(pages_reachable(TotalFound::exact(475)), 48);
        assert_eq!(pages_reachable(TotalFound::exact(9604)), 50);
        let lb = TotalFound {
            count: 100_000,
            lower_bound: true,
        };
        assert_eq!(pages_reachable(lb), 50);
        assert_eq!(reachable_cards(lb), 500);
        assert_eq!(reachable_cards(TotalFound::exact(42)), 42);
        assert!(over_limit(lb));
        assert!(!over_limit(TotalFound::exact(500)));
        assert!(over_limit(TotalFound::exact(501)));
    }

    #[test]
    fn recon_budget_share() {
        assert_eq!(recon_cap(300, 2), 60);
        assert_eq!(recon_cap(10, 2), 2);
        assert_eq!(recon_cap(0, 2), 1);
        assert_eq!(recon_cap(300, 0), 120);
    }

    #[test]
    fn default_windows_cover_ten_years_and_earlier() {
        let w = default_windows(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap());
        assert_eq!(w.len(), 11);
        assert_eq!(w[0].label(), "1990-01-01..2016-12-31");
        assert_eq!(w[1].label(), "2017");
        assert_eq!(w[10].label(), "2026");
    }

    #[test]
    fn halves_stop_at_month() {
        let y = DateWindow::year(2025).unwrap();
        let mut w = y;
        let mut depth = 0;
        while window_days(&w) > MIN_SPLIT_DAYS {
            w = w.halves().unwrap().0;
            depth += 1;
        }
        // год → полугодие → квартал → ~полтора месяца → ~3 недели
        assert_eq!(depth, 4);
    }

    #[test]
    fn page_choice_is_seeded() {
        let a = choose_pages(1, "r", 48, 25);
        assert_eq!(a.len(), 25);
        assert!(a.iter().all(|&p| (1..=48).contains(&p)));
        assert_eq!(a, choose_pages(1, "r", 48, 25));
        assert_ne!(a, choose_pages(2, "r", 48, 25));
        assert_eq!(pages_for_quota(5, 2, 48), 3);
        assert_eq!(pages_for_quota(200, 2, 48), 48);
        assert_eq!(pages_for_quota(0, 2, 48), 0);
    }

    // ---- разведка с заглушкой источника ----

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use async_trait::async_trait;
    use tokio_util::sync::CancellationToken;

    use crate::api::SampleQueryEcho;
    use crate::domain::{
        Card, CourtPage, Decision, DocId, DocRef, EntityRef, Priority, SearchPage, SearchPath,
        SearchRequest, UpstreamError,
    };
    use crate::upstream::Upstream;

    type PageFn =
        Box<dyn Fn(&SearchRequest) -> (u64, Vec<(String, Option<NaiveDate>)>) + Send + Sync>;

    /// Заглушка: число найденного и карточки первой страницы по запросу, с задержкой.
    struct Stub {
        delay: Duration,
        page: PageFn,
        calls: AtomicUsize,
    }

    #[async_trait]
    impl Upstream for Stub {
        async fn search(
            &self,
            req: &SearchRequest,
            _p: Priority,
        ) -> Result<SearchPage, UpstreamError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            let (count, cards) = (self.page)(req);
            Ok(SearchPage {
                section: req.section,
                page: req.page,
                total: Some(TotalFound::exact(count)),
                cards: cards
                    .into_iter()
                    .map(|(id, date)| Card {
                        doc_id: DocId::parse(&id).unwrap(),
                        section: req.section,
                        sudact_title: "Решение".into(),
                        court: None,
                        court_canonical: None,
                        category: None,
                        dispute: None,
                        case_number: None,
                        url: String::new(),
                        snippet: String::new(),
                        law_part: None,
                        title_date: date,
                    })
                    .collect(),
                has_next: false,
                path: SearchPath::Ajax,
                relaxed_fallback: false,
            })
        }
        async fn decision(&self, _d: &DocRef, _p: Priority) -> Result<Decision, UpstreamError> {
            Err(UpstreamError::NotFound)
        }
        async fn article_variants(
            &self,
            _s: Section,
            _t: &str,
        ) -> Result<Vec<String>, UpstreamError> {
            Ok(Vec::new())
        }
        async fn judge_variants(
            &self,
            _s: Section,
            _t: &str,
            _a: Option<&str>,
            _c: Option<&str>,
        ) -> Result<Vec<String>, UpstreamError> {
            Ok(Vec::new())
        }
        async fn judge_page(
            &self,
            _j: &EntityRef,
            _n: u32,
            _p: Priority,
        ) -> Result<SearchPage, UpstreamError> {
            Err(UpstreamError::NotFound)
        }
        async fn court_page(
            &self,
            _c: &EntityRef,
            _p: Priority,
        ) -> Result<CourtPage, UpstreamError> {
            Err(UpstreamError::NotFound)
        }
    }

    fn params() -> JobParams {
        JobParams {
            section: Section::Regular,
            query: SiteQuery {
                text: Some("неустойка".into()),
                ..Default::default()
            },
            n: 50,
            mode: SampleMode::Auto,
            seed: 1,
            with_texts: true,
            budget: 300,
            today: NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            echo: SampleQueryEcho::default(),
        }
    }

    fn window_of(req: &SearchRequest) -> Option<DateWindow> {
        DateWindow::new(req.query.date_from?, req.query.date_to?)
    }

    #[tokio::test]
    async fn plan_recon_stops_at_deadline() {
        let stub = Arc::new(Stub {
            delay: Duration::from_millis(40),
            page: Box::new(|req| match window_of(req) {
                None => (3000, vec![]),
                Some(_) => (300, vec![]),
            }),
            calls: AtomicUsize::new(0),
        });
        let mut f = Fetcher::for_plan(
            stub.clone(),
            Section::Regular,
            2,
            Duration::from_millis(150),
            Duration::from_millis(200),
            CancellationToken::new(),
        );
        let started = std::time::Instant::now();
        let tree = reconnoitre(&params(), Dicts::embedded(), &mut f).await;
        assert!(started.elapsed() < Duration::from_millis(400));
        assert_eq!(f.halt, Some(super::super::fetch::Halt::Deadline));
        assert!(tree.interrupted);
        assert_eq!(tree.nodes.len(), 12);
        let fetched = tree
            .nodes
            .iter()
            .filter(|n| matches!(n.recon, Recon::Known(_)))
            .count();
        assert!((2..12).contains(&fetched), "{fetched}");
        assert_eq!(f.fetched_now as usize, fetched);
        // неразведанные окна оцениваются остатком родителя
        let est = estimate(&params(), &tree, 2, 2);
        assert!(est.rough);
        assert_eq!(est.parts, 11);
        let leaf = tree.leaves()[10];
        assert!(matches!(tree.nodes[leaf].recon, Recon::NotFetched));
        assert!(tree.imputed(leaf).unwrap() > 0);
    }

    /// Окна плана запрашиваются по два: вдвое быстрее, а дерево то же, что и
    /// при запросах по одному.
    #[tokio::test]
    async fn plan_recon_reads_two_windows_at_once() {
        let stub = Arc::new(Stub {
            delay: Duration::from_millis(40),
            page: Box::new(|req| match window_of(req) {
                None => (3000, vec![]),
                Some(_) => (300, vec![]),
            }),
            calls: AtomicUsize::new(0),
        });
        let mut f = Fetcher::for_plan(
            stub.clone(),
            Section::Regular,
            2,
            Duration::from_secs(10),
            Duration::from_secs(10),
            CancellationToken::new(),
        );
        let started = std::time::Instant::now();
        let tree = reconnoitre(&params(), Dicts::embedded(), &mut f).await;
        let took = started.elapsed();
        assert_eq!(tree.nodes.len(), 12);
        assert!(
            tree.nodes
                .iter()
                .all(|n| matches!(n.recon, Recon::Known(_)))
        );
        // Корень и 11 окон: 40 мс + 6 пар по 40 мс, а подряд было бы 480 мс.
        assert!(took < Duration::from_millis(420), "{took:?}");
        assert_eq!(stub.calls.load(Ordering::SeqCst), 12);
        assert_eq!((f.fetched_now, f.requests_used), (12, 24));
    }

    #[tokio::test]
    async fn identical_sibling_windows_are_suspect() {
        // 2023 и 2024 дали одно и то же (без дат в заголовках), сумма не равна родителю
        let same: Vec<(String, Option<NaiveDate>)> =
            (0..10).map(|i| (format!("Same{i:04}"), None)).collect();
        let stub = Arc::new(Stub {
            delay: Duration::ZERO,
            page: Box::new(move |req| match window_of(req) {
                None => (700, vec![]),
                Some(w) if w == DateWindow::year(2023).unwrap() => (100, same.clone()),
                Some(w) if w == DateWindow::year(2024).unwrap() => (100, same.clone()),
                Some(w) if w == DateWindow::year(2025).unwrap() => (
                    500,
                    (0..10)
                        .map(|i| (format!("Real{i:04}"), NaiveDate::from_ymd_opt(2025, 5, 1)))
                        .collect(),
                ),
                Some(_) => (0, vec![]),
            }),
            calls: AtomicUsize::new(0),
        });
        let mut f = Fetcher::for_plan(
            stub,
            Section::Regular,
            2,
            Duration::from_secs(30),
            Duration::from_secs(30),
            CancellationToken::new(),
        );
        let tree = reconnoitre(&params(), Dicts::embedded(), &mut f).await;
        let suspects: Vec<&str> = tree
            .suspects()
            .into_iter()
            .map(|i| tree.nodes[i].label.as_str())
            .collect();
        assert_eq!(suspects, vec!["2023", "2024"]);
        // 700 против 100 + 100 + 500: сходится
        assert!(tree.unallocated.is_empty());
        // окно 2025 законно содержит 500 — не подозрительно и не дробится
        let y2025 = tree.nodes.iter().find(|n| n.label == "2025").unwrap();
        assert!(y2025.suspect.is_none() && y2025.children.is_empty());
    }

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn page_dated(prefix: &str, date: NaiveDate) -> Vec<(String, Option<NaiveDate>)> {
        (0..10)
            .map(|i| (format!("{prefix}{i:04}"), Some(date)))
            .collect()
    }

    /// Первая страница окна: свои акты, датированные началом окна.
    fn own_page(w: DateWindow) -> Vec<(String, Option<NaiveDate>)> {
        page_dated(&format!("W{}", compact(w.from)), w.from)
    }

    fn suspects_of(tree: &Tree) -> Vec<String> {
        tree.suspects()
            .into_iter()
            .map(|i| tree.nodes[i].label.clone())
            .collect()
    }

    #[tokio::test]
    async fn whole_corpus_window_is_kept_when_sibling_ignores_dates() {
        // Всё найденное — 2025 год; окно «ранее» сайт отдаёт без фильтра дат:
        // столько же, сколько у корня, и та же первая страница. Признаки (а) и
        // (б) раньше отбрасывали оба окна — выборка выходила пустой.
        let earlier = DateWindow::new(d(1990, 1, 1), d(2016, 12, 31)).unwrap();
        let all = page_dated("Real", d(2025, 5, 1));
        let stub = Arc::new(Stub {
            delay: Duration::ZERO,
            page: Box::new(move |req| match window_of(req) {
                None => (900, all.clone()),
                Some(w) if w == earlier || w == DateWindow::year(2025).unwrap() => {
                    (900, all.clone())
                }
                Some(w) if w.from.year() == 2025 => (450, own_page(w)),
                Some(_) => (0, vec![]),
            }),
            calls: AtomicUsize::new(0),
        });
        let mut f = Fetcher::for_plan(
            stub,
            Section::Regular,
            2,
            Duration::from_secs(30),
            Duration::from_secs(30),
            CancellationToken::new(),
        );
        let tree = reconnoitre(&params(), Dicts::embedded(), &mut f).await;
        assert_eq!(suspects_of(&tree), vec![earlier.label()]);
        // 2025 не подозрителен и дробится дальше как обычное окно больше 500
        let y2025 = tree.nodes.iter().find(|n| n.label == "2025").unwrap();
        assert!(y2025.suspect.is_none());
        assert_eq!(y2025.children.len(), 2);
    }

    #[tokio::test]
    async fn broken_half_does_not_discredit_its_sibling() {
        // Окно пользователя — 2025 год, все 900 актов в первом полугодии; второе
        // полугодие сайт отдаёт без дат: «найдено 40 000», карточки 2026 года.
        let (h1, h2) = DateWindow::year(2025).unwrap().halves().unwrap();
        let stub = Arc::new(Stub {
            delay: Duration::ZERO,
            page: Box::new(move |req| match window_of(req) {
                Some(w) if w == DateWindow::year(2025).unwrap() || w == h1 => {
                    (900, page_dated("Real", d(2025, 3, 1)))
                }
                Some(w) if w == h2 => (40_000, page_dated("Undated", d(2026, 11, 1))),
                Some(w) => (450, own_page(w)),
                None => (40_000, page_dated("Undated", d(2026, 11, 1))),
            }),
            calls: AtomicUsize::new(0),
        });
        let mut f = Fetcher::for_plan(
            stub,
            Section::Regular,
            2,
            Duration::from_secs(30),
            Duration::from_secs(30),
            CancellationToken::new(),
        );
        let mut p = params();
        p.query.date_from = Some(d(2025, 1, 1));
        p.query.date_to = Some(d(2025, 12, 31));
        let tree = reconnoitre(&p, Dicts::embedded(), &mut f).await;
        assert_eq!(suspects_of(&tree), vec![h2.label()]);
        let first = tree.nodes.iter().find(|n| n.window == Some(h1)).unwrap();
        assert!(first.suspect.is_none());
        assert_eq!(first.children.len(), 2);
    }

    #[tokio::test]
    async fn identical_windows_without_dates_stay_suspect() {
        // Без дат в заголовках не понять, какое из двух окон, равных корню,
        // сбойное: подозреваются оба (осторожное правило).
        let same: Vec<(String, Option<NaiveDate>)> =
            (0..10).map(|i| (format!("Same{i:04}"), None)).collect();
        let stub = Arc::new(Stub {
            delay: Duration::ZERO,
            page: Box::new(move |req| match window_of(req) {
                None => (900, same.clone()),
                Some(w) if w == DateWindow::year(2024).unwrap() => (900, same.clone()),
                Some(w) if w == DateWindow::year(2025).unwrap() => (900, same.clone()),
                Some(_) => (0, vec![]),
            }),
            calls: AtomicUsize::new(0),
        });
        let mut f = Fetcher::for_plan(
            stub,
            Section::Regular,
            2,
            Duration::from_secs(30),
            Duration::from_secs(30),
            CancellationToken::new(),
        );
        let tree = reconnoitre(&params(), Dicts::embedded(), &mut f).await;
        assert_eq!(
            suspects_of(&tree),
            vec!["2024".to_string(), "2025".to_string()]
        );
    }
}
