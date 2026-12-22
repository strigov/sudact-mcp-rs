//! Последовательность внутри поиска (architecture.md, 5.1).
//!
//! - Одинаковые запросы (тот же `SearchRequest::cache_key`, то есть с той же
//!   страницей) не идут одновременно: второй ждёт результата первого.
//! - Страницы одного поиска (тот же `search_key`) идут строго по очереди, с
//!   паузой между концом предыдущей и началом следующей.
//! - Разные поиски идут одновременно в пределах общей очереди.
//!
//! Ключи — хэши параметров; в журнал они не попадают.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{OwnedMutexGuard, watch};
use tokio_util::sync::CancellationToken;

use super::{instant_after, lock};
use crate::domain::UpstreamError;

type Shared<V> = Option<Result<V, UpstreamError>>;

/// Совмещение одинаковых запросов: первый вызывающий делает работу, остальные
/// получают копию его результата.
pub(crate) struct Flights<V: Clone> {
    map: Mutex<HashMap<String, watch::Receiver<Shared<V>>>>,
}

/// Ведущий: по завершении (или при сбросе) снимает свою запись.
struct Leader<'a, V: Clone> {
    flights: &'a Flights<V>,
    key: String,
    tx: watch::Sender<Shared<V>>,
    rx: watch::Receiver<Shared<V>>,
}

impl<V: Clone> Drop for Leader<'_, V> {
    fn drop(&mut self) {
        let mut map = lock(&self.flights.map);
        if map
            .get(&self.key)
            .is_some_and(|rx| rx.same_channel(&self.rx))
        {
            map.remove(&self.key);
        }
        // Если результата нет (будущее ведущего сброшено), ведомые увидят
        // закрытый канал и сделают работу сами.
    }
}

enum Role<'a, V: Clone> {
    Leader(Leader<'a, V>),
    Follower(watch::Receiver<Shared<V>>),
}

impl<V: Clone> Flights<V> {
    pub(crate) fn new() -> Self {
        Flights {
            map: Mutex::new(HashMap::new()),
        }
    }

    /// Выполняет `work` или ждёт результата уже идущей работы с тем же ключом.
    /// Если ведущего отменили, а этого вызывающего — нет, работа повторяется.
    pub(crate) async fn run<F, Fut>(
        &self,
        key: &str,
        cancel: &CancellationToken,
        mut work: F,
    ) -> Result<V, UpstreamError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<V, UpstreamError>>,
    {
        loop {
            if cancel.is_cancelled() {
                return Err(UpstreamError::Cancelled);
            }
            let role = {
                let mut map = lock(&self.map);
                match map.get(key) {
                    Some(rx) => Role::Follower(rx.clone()),
                    None => {
                        let (tx, rx) = watch::channel(None);
                        map.insert(key.to_string(), rx.clone());
                        Role::Leader(Leader {
                            flights: self,
                            key: key.to_string(),
                            tx,
                            rx,
                        })
                    }
                }
            };
            match role {
                Role::Leader(leader) => {
                    let result = work().await;
                    leader.tx.send_replace(Some(result.clone()));
                    drop(leader);
                    return result;
                }
                Role::Follower(mut rx) => {
                    let shared = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(UpstreamError::Cancelled),
                        r = rx.wait_for(Option::is_some) => r.ok().and_then(|v| (*v).clone()),
                    };
                    match shared {
                        Some(Err(UpstreamError::Cancelled)) | None => continue,
                        Some(result) => return result,
                    }
                }
            }
        }
    }

    /// Идёт ли сейчас работа с этим ключом.
    pub(crate) fn running(&self, key: &str) -> bool {
        lock(&self.map).contains_key(key)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        lock(&self.map).len()
    }
}

/// Очередь страниц одного поиска.
#[derive(Default)]
struct SearchLane {
    gate: Arc<tokio::sync::Mutex<()>>,
    /// Когда закончился последний запрос страницы этого поиска.
    last_done: Mutex<Option<Instant>>,
}

/// Право на запрос страницы поиска; при сбросе запоминает время окончания.
pub(crate) struct Turn {
    lane: Arc<SearchLane>,
    _gate: OwnedMutexGuard<()>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        *lock(&self.lane.last_done) = Some(Instant::now());
    }
}

/// Поиски, идущие сейчас или закончившиеся меньше паузы назад.
pub(crate) struct SearchLanes {
    pause: Duration,
    map: Mutex<HashMap<String, Arc<SearchLane>>>,
}

impl SearchLanes {
    pub(crate) fn new(pause: Duration) -> Self {
        SearchLanes {
            pause,
            map: Mutex::new(HashMap::new()),
        }
    }

    /// Ждёт своей очереди внутри поиска `key` и паузы после предыдущей страницы.
    pub(crate) async fn enter(
        &self,
        key: &str,
        cancel: &CancellationToken,
    ) -> Result<Turn, UpstreamError> {
        let lane = {
            let now = Instant::now();
            let mut map = lock(&self.map);
            // Забываем поиски, которые никто не ждёт и пауза которых прошла.
            map.retain(|_, lane| {
                Arc::strong_count(lane) > 1
                    || lock(&lane.last_done).is_some_and(|t| now.duration_since(t) < self.pause)
            });
            map.entry(key.to_string()).or_default().clone()
        };
        let gate = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(UpstreamError::Cancelled),
            g = lane.gate.clone().lock_owned() => g,
        };
        let last = *lock(&lane.last_done);
        if let Some(last) = last {
            let ready = instant_after(last, self.pause);
            if Instant::now() < ready {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(UpstreamError::Cancelled),
                    _ = tokio::time::sleep_until(ready.into()) => {}
                }
            }
        }
        Ok(Turn { lane, _gate: gate })
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        lock(&self.map).len()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn identical_calls_share_one_run() {
        let flights = Arc::new(Flights::<u32>::new());
        let runs = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for _ in 0..5 {
            let flights = flights.clone();
            let runs = runs.clone();
            tasks.push(tokio::spawn(async move {
                let never = CancellationToken::new();
                flights
                    .run("k", &never, || async {
                        runs.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        Ok(7)
                    })
                    .await
            }));
        }
        for t in tasks {
            assert_eq!(t.await.unwrap(), Ok(7));
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(flights.len(), 0, "запись снята после завершения");
    }

    #[tokio::test]
    async fn errors_are_shared_too() {
        let flights = Arc::new(Flights::<u32>::new());
        let a = {
            let flights = flights.clone();
            tokio::spawn(async move {
                let never = CancellationToken::new();
                flights
                    .run("k", &never, || async {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        Err(UpstreamError::NotFound)
                    })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(5)).await;
        let never = CancellationToken::new();
        let b = flights.run("k", &never, || async { Ok(1) }).await;
        assert_eq!(b, Err(UpstreamError::NotFound));
        assert_eq!(a.await.unwrap(), Err(UpstreamError::NotFound));
    }

    #[tokio::test]
    async fn follower_redoes_work_if_leader_cancelled() {
        let flights = Arc::new(Flights::<u32>::new());
        let leader_cancel = CancellationToken::new();
        let leader = {
            let flights = flights.clone();
            let cancel = leader_cancel.clone();
            tokio::spawn(async move {
                flights
                    .run("k", &cancel, || async {
                        cancel.cancelled().await;
                        Err(UpstreamError::Cancelled)
                    })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(5)).await;
        let follower = {
            let flights = flights.clone();
            tokio::spawn(async move {
                let never = CancellationToken::new();
                flights.run("k", &never, || async { Ok(42) }).await
            })
        };
        tokio::time::sleep(Duration::from_millis(5)).await;
        leader_cancel.cancel();
        assert_eq!(leader.await.unwrap(), Err(UpstreamError::Cancelled));
        assert_eq!(follower.await.unwrap(), Ok(42));
    }

    #[tokio::test]
    async fn follower_redoes_work_if_leader_dropped() {
        let flights = Flights::<u32>::new();
        let never = CancellationToken::new();
        let mut leader = Box::pin(flights.run("k", &never, std::future::pending));
        assert!(futures::poll!(leader.as_mut()).is_pending());
        let follower = flights.run("k", &never, || async { Ok(5) });
        let mut follower = Box::pin(follower);
        assert!(futures::poll!(follower.as_mut()).is_pending());
        drop(leader);
        assert_eq!(follower.await, Ok(5));
    }

    #[tokio::test]
    async fn cancelled_follower_returns_at_once() {
        let flights = Arc::new(Flights::<u32>::new());
        let never = CancellationToken::new();
        let mut leader = Box::pin(flights.run("k", &never, std::future::pending));
        assert!(futures::poll!(leader.as_mut()).is_pending());
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(
            flights.run("k", &cancel, || async { Ok(1) }).await,
            Err(UpstreamError::Cancelled)
        );
    }

    #[tokio::test]
    async fn pages_of_one_search_are_serialized_with_pause() {
        let lanes = Arc::new(SearchLanes::new(Duration::from_millis(60)));
        let never = CancellationToken::new();
        let first = lanes.enter("s", &never).await.unwrap();
        let start = Instant::now();
        let second = {
            let lanes = lanes.clone();
            tokio::spawn(async move {
                let never = CancellationToken::new();
                let _t = lanes.enter("s", &never).await.unwrap();
                Instant::now()
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Другой поиск не ждёт.
        let other = tokio::time::timeout(Duration::from_millis(10), lanes.enter("t", &never))
            .await
            .expect("другой поиск не должен ждать")
            .unwrap();
        drop(other);
        let released = Instant::now();
        drop(first);
        let entered = second.await.unwrap();
        assert!(entered.duration_since(released) >= Duration::from_millis(55));
        assert!(entered.duration_since(start) >= Duration::from_millis(75));
    }

    #[tokio::test]
    async fn lanes_are_forgotten_after_pause() {
        let lanes = SearchLanes::new(Duration::from_millis(10));
        let never = CancellationToken::new();
        drop(lanes.enter("a", &never).await.unwrap());
        assert_eq!(lanes.len(), 1);
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(lanes.enter("b", &never).await.unwrap());
        assert_eq!(lanes.len(), 1, "запись «a» забыта");
    }

    #[tokio::test]
    async fn waiting_for_turn_is_cancellable() {
        let lanes = Arc::new(SearchLanes::new(Duration::ZERO));
        let never = CancellationToken::new();
        let held = lanes.enter("s", &never).await.unwrap();
        let cancel = CancellationToken::new();
        let waiter = {
            let lanes = lanes.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move { lanes.enter("s", &cancel).await.map(|_| ()) })
        };
        tokio::time::sleep(Duration::from_millis(5)).await;
        cancel.cancel();
        assert_eq!(waiter.await.unwrap(), Err(UpstreamError::Cancelled));
        drop(held);
        let _again = lanes.enter("s", &never).await.unwrap();
    }
}
