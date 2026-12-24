//! Keeps the bot answering when more arrives than the database can take. Without it, requests queue
//! for a connection longer than Discord waits, and the time spent on answers nobody can see any
//! more keeps the bot from ever catching up.

use std::future::Future;
use std::time::{Duration, Instant};

use tokio::sync::{Mutex, Semaphore, SemaphorePermit};
use tracing::{error, warn};

/// Discord drops an interaction after three seconds, so waiting longer for a turn is pointless.
const PATIENCE: Duration = Duration::from_millis(1_500);

/// A turn for work that uses the database. Give it back before talking to Discord, whose rate
/// limits would otherwise block everybody else.
pub(crate) struct Turns {
    turns: Semaphore,
    all: u32,
}

impl Turns {
    pub(crate) fn new(all: u32) -> Self {
        let all = all.max(1);
        Self {
            turns: Semaphore::new(all as usize),
            all,
        }
    }

    /// `None` when the bot is too busy: do nothing at all then.
    pub(crate) async fn take(&self) -> Option<SemaphorePermit<'_>> {
        tokio::time::timeout(PATIENCE, self.turns.acquire())
            .await
            .ok()?
            .ok()
    }

    /// Waits until nothing holds a turn, and never gives another.
    pub(crate) async fn close(&self) {
        if let Ok(rest) = self.turns.acquire_many(self.all).await {
            rest.forget();
        }
    }
}

/// The database gives up on a statement after thirty seconds. Whoever still waits after this has a
/// connection that died without a word, and would wait for ever, together with its turn.
const HOPELESS: Duration = Duration::from_secs(45);

/// Drops `work` when it takes hopelessly long; its transaction is then undone.
pub(crate) async fn limited(what: &str, work: impl Future<Output = ()>) {
    limited_to(HOPELESS, what, work).await;
}

pub(crate) async fn limited_to(limit: Duration, what: &str, work: impl Future<Output = ()>) {
    if tokio::time::timeout(limit, work).await.is_err() {
        error!(what, "gave up after {} seconds", limit.as_secs());
    }
}

/// Lets one task at a time read a value that ran out of its cache, while the others wait for it
/// rather than all asking the database.
pub(crate) struct Refresh([Mutex<Option<Instant>>; 64]);

impl Default for Refresh {
    fn default() -> Self {
        Self(std::array::from_fn(|_| Mutex::default()))
    }
}

impl Refresh {
    /// After a failure, the others do not each wait for the same broken database.
    const RETRY: Duration = Duration::from_secs(2);

    /// The cached value, or else what `load` finds; `load` stores it. `None` after a failure.
    pub(crate) async fn get<T, E: std::fmt::Display>(
        &self,
        key: u64,
        cached: impl Fn() -> Option<T>,
        load: impl Future<Output = Result<T, E>>,
    ) -> Option<T> {
        if let Some(value) = cached() {
            return Some(value);
        }
        // Snowflakes count up in the lowest bits and hold the time above bit 22.
        let lane = usize::try_from((key ^ (key >> 22)) % 64).unwrap_or(0);
        let mut failed = self.0[lane].lock().await;
        if let Some(value) = cached() {
            return Some(value);
        }
        if failed.is_some_and(|at| at.elapsed() < Self::RETRY) {
            return None;
        }
        match load.await {
            Ok(value) => {
                *failed = None;
                Some(value)
            }
            Err(error) => {
                warn!(%error, "a setting could not be read");
                *failed = Some(Instant::now());
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, OnceLock};

    use super::{Duration, Instant, Refresh, Turns};

    #[tokio::test]
    async fn a_request_without_a_turn_gives_up_before_discord_does() {
        let turns = Turns::new(1);
        let held = turns.take().await.unwrap();
        let began = Instant::now();
        assert!(turns.take().await.is_none());
        assert!(began.elapsed() < Duration::from_secs(3));
        drop(held);
        assert!(turns.take().await.is_some());
    }

    #[tokio::test]
    async fn closing_waits_for_the_work_in_progress_and_admits_nobody_after() {
        let turns = Arc::new(Turns::new(3));
        let held = turns.take().await.unwrap();
        let closing = {
            let turns = turns.clone();
            tokio::spawn(async move { turns.close().await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!closing.is_finished());
        drop(held);
        closing.await.unwrap();
        assert!(turns.take().await.is_none());
    }

    #[tokio::test]
    async fn a_crowd_reads_an_expired_setting_once() {
        let refresh = Refresh::default();
        let (reads, value) = (AtomicU32::new(0), OnceLock::new());
        let ask = || {
            refresh.get(7, || value.get().copied(), async {
                reads.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(20)).await;
                Ok::<_, String>(*value.get_or_init(|| 5))
            })
        };
        let (a, b, c) = tokio::join!(ask(), ask(), ask());
        assert_eq!([a, b, c], [Some(5); 3]);
        assert_eq!(reads.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_crowd_asks_a_broken_database_once() {
        let refresh = Refresh::default();
        let reads = AtomicU32::new(0);
        let ask = || {
            refresh.get(7, || None::<u32>, async {
                reads.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(20)).await;
                Err::<u32, _>("no answer")
            })
        };
        assert_eq!(tokio::join!(ask(), ask(), ask()), (None, None, None));
        assert_eq!(reads.load(Ordering::Relaxed), 1);
    }
}
