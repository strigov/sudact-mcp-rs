//! Доступ к sudact: очередь, частота, повторы, выключатель, опрос `doc_ajax`.
//!
//! Всё, что знает про адреса, параметры и причуды сайта, находится здесь.
//! Единственная точка обращения к сайту — [`SudactClient`].

mod breaker;
mod budget;
mod client;
mod config;
mod queue;
mod retry;
mod sequence;
pub mod source;
mod status;
mod urls;

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

pub use breaker::{BreakerReason, BreakerState, BreakerStatus};
pub use client::{Interpreters, SudactClient};
pub use config::{DEFAULT_BASE_URL, DEFAULT_USER_AGENT, UpstreamConfig};
pub(crate) use sequence::Flights;
pub use source::{AjaxInterpreter, Upstream, article_options, exact_court};
pub use status::{QueueStatus, RequestStats, UpstreamStatus};
pub use tokio_util::sync::CancellationToken;
pub use urls::{AutocompleteKind, PageTarget};

/// Замок без паники: отравленный мьютекс (паника в другом потоке) не мешает
/// работать с данными — все критические секции здесь короткие и целостные.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `now + d` без переполнения: очень большой срок обрезается до года.
pub(crate) fn instant_after(now: Instant, d: Duration) -> Instant {
    const YEAR: Duration = Duration::from_secs(365 * 24 * 60 * 60);
    now.checked_add(d)
        .or_else(|| now.checked_add(YEAR))
        .unwrap_or(now)
}
