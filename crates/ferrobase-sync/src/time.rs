//! Waits on time through a [`Timer`], so a test moves the time with its own clock and never waits on real time.
//!
//! Two kinds of wait (the ruling of the Task 2 review):
//! - A relative wait, [`Timer::sleep`]: a length of time, such as a limit of 10 s or the period of a trim or of a
//!   reload. The system timer measures it on the monotonic clock, so a change of the wall clock does not stretch it
//!   or cut it. [`every`] and each relative limit use it.
//! - An absolute wait, `Timer::sleep_until`: a point of the wall clock, such as the expiry of a token. The system
//!   timer sleeps in steps of at most [`MAX_STEP`] and reads the wall clock after each, so a jump forward or a
//!   suspend ends it at the next step, and a clock that goes back never ends it early.
use std::{
    future::Future,
    panic::AssertUnwindSafe,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

use ferrobase_data::{Clock, SystemClock};
use futures_util::FutureExt as _;

/// The longest step of an absolute wait of the system timer between two reads of the wall clock.
pub const MAX_STEP: Duration = Duration::from_secs(60);

/// A clock that can also wait a length of time. Its absolute wait is [`Clock::sleep_until`]: for a timer it ends when
/// `now_ms() >= at_ms`, never early when the clock goes back, and at once for a time that has passed.
pub trait Timer: Clock {
    /// Ends after `length`, measured from the call. A change of the wall clock does not stretch it or cut it.
    fn sleep(&self, length: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

    /// The monotonic clock: a change of the wall clock does not move it. Only the difference of two reads has a meaning.
    fn instant(&self) -> Instant {
        Instant::now()
    }
}

/// The timer of the system: the wall clock of [`SystemClock`], and tokio's monotonic clock for each sleep.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemTimer;

impl Clock for SystemTimer {
    fn now_ms(&self) -> i64 {
        SystemClock.now_ms()
    }

    fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(wall_sleep_until(SystemTimer, at_ms))
    }
}

impl Timer for SystemTimer {
    fn sleep(&self, length: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        Box::pin(tokio::time::sleep(length))
    }
}

/// The system timer over another wall clock: what [`SystemTimer`] does, with the wall time of `C`. A test gives a
/// clock that it sets, and moves tokio's paused clock for the sleeps.
#[derive(Debug, Clone, Default)]
pub struct WallTimer<C>(pub C);

impl<C: Clock + Clone + 'static> Clock for WallTimer<C> {
    fn now_ms(&self) -> i64 {
        self.0.now_ms()
    }

    fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(wall_sleep_until(self.0.clone(), at_ms))
    }
}

impl<C: Clock + Clone + 'static> Timer for WallTimer<C> {
    fn sleep(&self, length: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        Box::pin(tokio::time::sleep(length))
    }
}

/// The timer of `test-server` (plan test-e2e, Task 5b): the wall time and the absolute waits of the shifted clock, so an
/// advance moves the expiry of a token and ends a wait for it at once. A relative wait (a limit, a period) stays on
/// tokio's monotonic clock: an advance does not cut it.
impl Timer for ferrobase_data::ShiftedClock {
    fn sleep(&self, length: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        Box::pin(tokio::time::sleep(length))
    }
}

/// The timer of the auth of a fresh seed run (plan test-e2e, Task 5b fix round 1): the time and the absolute waits of the
/// seed clock, so each auth row of the snapshot carries a seed-clock time. A relative wait (the period of the trim) stays
/// on tokio's monotonic clock.
impl Timer for ferrobase_data::seed::SeedClock {
    fn sleep(&self, length: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        Box::pin(tokio::time::sleep(length))
    }
}

/// Sleeps on tokio's clock in steps of at most [`MAX_STEP`] until the wall clock of `clock` reaches `at_ms`: the
/// absolute wait of a clock that reads a wall clock ([`Clock::sleep_until`]).
pub async fn wall_sleep_until(clock: impl Clock, at_ms: i64) {
    loop {
        let left = at_ms.saturating_sub(clock.now_ms());
        let Ok(left) = u64::try_from(left) else { return };
        if left == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(left).min(MAX_STEP)).await;
    }
}

/// A period that [`every`] cannot use.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TimerError {
    /// A period of 0 would run the work again and again with no wait. A setting of 0 means "off": start no task.
    #[error("the period of the task \"{task}\" is 0; a setting of 0 turns the task off, so start no task for it")]
    ZeroPeriod {
        /// The name of the task.
        task: &'static str,
    },
}

/// A task of [`every`]. Dropping it stops the task: a run of the work that has begun stops at its next wait.
#[derive(Debug)]
pub struct Every(tokio::task::JoinHandle<()>);

impl Drop for Every {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The text of a panic payload.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(ToString::to_string)
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic with no text".to_string())
}

/// One run of `work`. A panic of the work is logged with the task's name, and does not end the task.
async fn run_once(task: &'static str, work: &(impl Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync)) {
    let outcome = match std::panic::catch_unwind(AssertUnwindSafe(work)) {
        Ok(run) => AssertUnwindSafe(run).catch_unwind().await,
        Err(payload) => Err(payload),
    };
    if let Err(payload) = outcome {
        tracing::error!(task, panic = %panic_text(payload.as_ref()), "a run of a periodic task panicked; the task goes on at its next period");
    }
}

/// Runs `work` one time for each `period` of `timer` (a relative wait), the first time one period after the call,
/// until the returned [`Every`] is dropped. Each period starts when the run before it ended. A panic of a run is
/// logged with `task`, and the schedule goes on. Must be called inside a tokio runtime.
///
/// # Errors
///
/// [`TimerError::ZeroPeriod`] for a period of 0. A setting of 0 means "off": the caller starts no task.
pub fn every(
    task: &'static str,
    timer: Arc<dyn Timer>,
    period: Duration,
    work: impl Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static,
) -> Result<Every, TimerError> {
    if period.is_zero() {
        return Err(TimerError::ZeroPeriod { task });
    }
    // The first period starts at the call, not when the task first runs.
    let first = timer.sleep(period);
    Ok(Every(ferrobase_spawn::spawn(async move {
        let mut next = first;
        loop {
            next.await;
            run_once(task, &work).await;
            next = timer.sleep(period);
        }
    })))
}

/// Runs `work` until the time `at_ms` of `timer` (an absolute wait): its value, or `None` when the time came first.
/// When both are ready the value wins.
pub async fn until<T>(timer: &dyn Timer, at_ms: i64, work: impl Future<Output = T>) -> Option<T> {
    let time = timer.sleep_until(at_ms);
    tokio::select! {
        biased;
        value = work => Some(value),
        () = time => None,
    }
}
