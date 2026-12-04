//! Общая очередь запросов к sudact с двумя полосами (architecture.md, 5.2).
//!
//! Все запросы со всех инструментов и всех клиентов проходят через одну очередь:
//! адрес у сервера один, и блокировка коснётся всех сразу. Диалоговая полоса
//! обслуживается первой; фоновая получает место, только когда диалоговых
//! ожидающих нет. Одновременно в работе не больше `max` запросов.
//!
//! Место выдаётся под замком: освобождение места сразу передаёт его следующему
//! ожидающему. Ожидание отменяется токеном или сбросом будущего — ожидающий
//! снимается с очереди, а уже выданное ему место возвращается.

use std::collections::VecDeque;
use std::sync::Mutex;

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::lock;
use crate::domain::{Priority, UpstreamError};

fn lane_index(prio: Priority) -> usize {
    match prio {
        Priority::Interactive => 0,
        Priority::Background => 1,
    }
}

struct Waiter {
    id: u64,
    tx: oneshot::Sender<()>,
}

#[derive(Default)]
struct LaneState {
    in_flight: usize,
    next_id: u64,
    /// `[диалоговая, фоновая]`.
    lanes: [VecDeque<Waiter>; 2],
}

impl LaneState {
    /// Раздаёт свободные места: сначала диалоговой полосе, затем фоновой.
    fn dispatch(&mut self, max: usize) {
        while self.in_flight < max {
            let Some(w) = self.lanes[0]
                .pop_front()
                .or_else(|| self.lanes[1].pop_front())
            else {
                break;
            };
            // Получатель жив, пока ожидающий стоит в очереди (его снимает `Drop`
            // под этим же замком), поэтому отправка не теряется.
            if w.tx.send(()).is_ok() {
                self.in_flight += 1;
            }
        }
    }
}

/// Снимок очереди для состояния источника.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QueueSnapshot {
    pub interactive_waiting: usize,
    pub background_waiting: usize,
    pub in_flight: usize,
}

/// Очередь с двумя полосами и пределом одновременных запросов.
pub(crate) struct LaneQueue {
    max: usize,
    state: Mutex<LaneState>,
}

/// Занятое место в очереди; освобождается при сбросе.
pub(crate) struct Slot<'a> {
    queue: &'a LaneQueue,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.queue.release();
    }
}

/// Ожидающий в очереди. При сбросе снимается с очереди, а если место уже
/// выдано, но не принято, — возвращает его.
struct Pending<'a> {
    queue: &'a LaneQueue,
    lane: usize,
    id: u64,
    rx: oneshot::Receiver<()>,
    accepted: bool,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.accepted {
            return;
        }
        let mut st = lock(&self.queue.state);
        let lane = &mut st.lanes[self.lane];
        if let Some(pos) = lane.iter().position(|w| w.id == self.id) {
            lane.remove(pos);
        } else if self.rx.try_recv().is_ok() {
            // Место выдано, но ожидание уже отменено: отдаём следующему.
            st.in_flight = st.in_flight.saturating_sub(1);
            st.dispatch(self.queue.max);
        }
    }
}

impl LaneQueue {
    pub(crate) fn new(max: usize) -> Self {
        LaneQueue {
            max: max.max(1),
            state: Mutex::new(LaneState::default()),
        }
    }

    /// Место в очереди. Отмена токеном — `UpstreamError::Cancelled`, ожидающий
    /// снимается с очереди без следа.
    pub(crate) async fn acquire(
        &self,
        prio: Priority,
        cancel: &CancellationToken,
    ) -> Result<Slot<'_>, UpstreamError> {
        let lane = lane_index(prio);
        let mut pending = {
            let mut st = lock(&self.state);
            // Пока есть ожидающие, все места заняты (их раздаёт `dispatch`),
            // поэтому свободное место можно занять сразу.
            if st.in_flight < self.max {
                st.in_flight += 1;
                return Ok(Slot { queue: self });
            }
            let id = st.next_id;
            st.next_id = st.next_id.wrapping_add(1);
            let (tx, rx) = oneshot::channel();
            st.lanes[lane].push_back(Waiter { id, tx });
            Pending {
                queue: self,
                lane,
                id,
                rx,
                accepted: false,
            }
        };
        tokio::select! {
            biased;
            granted = &mut pending.rx => {
                if granted.is_ok() {
                    pending.accepted = true;
                    Ok(Slot { queue: self })
                } else {
                    // Отправитель пропал без выдачи места — так не бывает,
                    // но и паниковать незачем.
                    Err(UpstreamError::Cancelled)
                }
            }
            _ = cancel.cancelled() => Err(UpstreamError::Cancelled),
        }
    }

    fn release(&self) {
        let mut st = lock(&self.state);
        st.in_flight = st.in_flight.saturating_sub(1);
        st.dispatch(self.max);
    }

    pub(crate) fn snapshot(&self) -> QueueSnapshot {
        let st = lock(&self.state);
        QueueSnapshot {
            interactive_waiting: st.lanes[0].len(),
            background_waiting: st.lanes[1].len(),
            in_flight: st.in_flight,
        }
    }

    pub(crate) fn max(&self) -> usize {
        self.max
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;

    async fn until(q: &LaneQueue, f: impl Fn(QueueSnapshot) -> bool) {
        for _ in 0..1000 {
            if f(q.snapshot()) {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!(
            "очередь не пришла в ожидаемое состояние: {:?}",
            q.snapshot()
        );
    }

    #[tokio::test]
    async fn interactive_goes_before_background() {
        let q = Arc::new(LaneQueue::new(1));
        let never = CancellationToken::new();
        let first = q.acquire(Priority::Interactive, &never).await.unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));

        let spawn = |name: &'static str, prio| {
            let q = q.clone();
            let order = order.clone();
            tokio::spawn(async move {
                let never = CancellationToken::new();
                let _slot = q.acquire(prio, &never).await.unwrap();
                lock(&order).push(name);
                tokio::task::yield_now().await;
            })
        };
        // Фоновый встал в очередь раньше диалогового.
        let bg = spawn("background", Priority::Background);
        until(&q, |s| s.background_waiting == 1).await;
        let int = spawn("interactive", Priority::Interactive);
        until(&q, |s| s.interactive_waiting == 1).await;
        assert_eq!(q.snapshot().in_flight, 1);

        drop(first);
        int.await.unwrap();
        bg.await.unwrap();
        assert_eq!(*lock(&order), vec!["interactive", "background"]);
        assert_eq!(
            q.snapshot(),
            QueueSnapshot {
                interactive_waiting: 0,
                background_waiting: 0,
                in_flight: 0
            }
        );
    }

    #[tokio::test]
    async fn respects_max_in_flight() {
        let q = LaneQueue::new(2);
        let never = CancellationToken::new();
        let a = q.acquire(Priority::Background, &never).await.unwrap();
        let _b = q.acquire(Priority::Interactive, &never).await.unwrap();
        assert_eq!(q.snapshot().in_flight, 2);
        let third = tokio::time::timeout(
            Duration::from_millis(30),
            q.acquire(Priority::Interactive, &never),
        )
        .await;
        assert!(third.is_err(), "третье место выдано сверх предела");
        // Сброшенное по тайм-ауту ожидание не оставило следа в очереди.
        assert_eq!(q.snapshot().interactive_waiting, 0);
        drop(a);
        let _c = q.acquire(Priority::Interactive, &never).await.unwrap();
        assert_eq!(q.snapshot().in_flight, 2);
    }

    #[tokio::test]
    async fn cancelled_waiter_leaves_queue() {
        let q = Arc::new(LaneQueue::new(1));
        let never = CancellationToken::new();
        let held = q.acquire(Priority::Interactive, &never).await.unwrap();
        let cancel = CancellationToken::new();
        let task = {
            let q = q.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move { q.acquire(Priority::Background, &cancel).await.map(|_| ()) })
        };
        until(&q, |s| s.background_waiting == 1).await;
        cancel.cancel();
        assert_eq!(task.await.unwrap(), Err(UpstreamError::Cancelled));
        assert_eq!(q.snapshot().background_waiting, 0);
        drop(held);
        assert_eq!(q.snapshot().in_flight, 0);
        // Место не потеряно.
        let _again = q.acquire(Priority::Background, &never).await.unwrap();
    }

    #[tokio::test]
    async fn granted_but_abandoned_slot_is_returned() {
        let q = LaneQueue::new(1);
        let never = CancellationToken::new();
        let held = q.acquire(Priority::Interactive, &never).await.unwrap();
        {
            // Ставим ожидающего вручную и выдаём ему место, не дав его принять.
            let mut fut = Box::pin(q.acquire(Priority::Interactive, &never));
            assert!(futures::poll!(fut.as_mut()).is_pending());
            assert_eq!(q.snapshot().interactive_waiting, 1);
            drop(held);
            assert_eq!(q.snapshot().in_flight, 1);
            // Будущее сброшено, не дождавшись места.
        }
        assert_eq!(q.snapshot().in_flight, 0);
        let _slot = q.acquire(Priority::Background, &never).await.unwrap();
    }

    #[tokio::test]
    async fn already_cancelled_token_does_not_block_free_slot() {
        // Свободное место выдаётся сразу; отмену проверяет вызывающий.
        let q = LaneQueue::new(1);
        let cancel = CancellationToken::new();
        cancel.cancel();
        let slot = q.acquire(Priority::Interactive, &cancel).await;
        assert!(slot.is_ok());
        assert_eq!(q.max(), 1);
    }
}
