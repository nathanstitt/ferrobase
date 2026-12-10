//! Waits on the time of a [`Clock`]: the product's timers (token life, windows, the trim of auth, a close at an
//! expiry) wait through a [`Timer`], so a test moves the time with its own clock and never waits on real time.
//!
//! A wait ends when the clock's `now_ms()` reaches its time. A clock that goes back never ends a wait early: the
//! time of a wait is a point of the clock, not a length.
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use ferrobase_data::{Clock, SystemClock};

/// A clock that can also wait.
pub trait Timer: Clock {
    /// Ends when `now_ms() >= at_ms`. It never ends early when the clock goes back. A time that has passed ends at once.
    fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>>;
}

/// The timer of the system: [`SystemClock`] and `tokio::time`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemTimer;

impl Clock for SystemTimer {
    fn now_ms(&self) -> i64 {
        SystemClock.now_ms()
    }
}

impl Timer for SystemTimer {
    fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        Box::pin(async move {
            // After each sleep the clock is read again: the system clock can go back while the task sleeps, and the
            // wait then goes on.
            loop {
                let left = at_ms.saturating_sub(SystemClock.now_ms());
                let Ok(left) = u64::try_from(left) else { return };
                if left == 0 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(left)).await;
            }
        })
    }
}

/// A task of [`every`]. Dropping it stops the task: a run of the work that has begun stops at its next wait.
#[derive(Debug)]
pub struct Every(tokio::task::JoinHandle<()>);

impl Drop for Every {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Runs `work` one time for each `period_ms` of `timer`, the first time one period after the call, until the
/// returned [`Every`] is dropped. Each period starts when the work before it ended. Must be called inside a tokio
/// runtime.
pub fn every(
    timer: Arc<dyn Timer>,
    period_ms: i64,
    work: impl Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static,
) -> Every {
    Every(tokio::spawn(async move {
        loop {
            let next = timer.now_ms().saturating_add(period_ms);
            timer.sleep_until(next).await;
            work().await;
        }
    }))
}

/// Runs `work` until the time `at_ms` of `timer`: its value, or `None` when the time came first. When both are ready
/// the value wins.
pub async fn until<T>(timer: &dyn Timer, at_ms: i64, work: impl Future<Output = T>) -> Option<T> {
    let time = timer.sleep_until(at_ms);
    tokio::select! {
        biased;
        value = work => Some(value),
        () = time => None,
    }
}
