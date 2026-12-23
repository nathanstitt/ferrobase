//! The watchdog of the pool (docs/specs/2026-12-06-js-runtime-3-design.md, section 7.4, "A thread that does not come
//! back"). A native loop of the engine does not poll the interrupt handler, so neither a limit nor a cut ends it. The
//! watchdog reads the turn that runs on each thread of the pool (`RuntimeThread::running`); a turn whose end is past by
//! `THREAD_GRACE` makes its thread stuck, and the pool abandons the thread and puts a new one in its slot.
//!
//! The watchdog runs on its own thread, with a small tokio runtime. It waits on the earliest "end plus grace" of the
//! turns that run and on the `Notify` that each thread wakes at the start of a turn: an event with a limit, not a poll.
//! It reads the time from the pool's `HookTimer`.
//!
//! The same runtime runs the dispatcher of the `after` runs and the runs themselves (`after.rs`): each run is a task,
//! so no OS thread waits for a run.
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::Instant;

use crate::pool::Shared;
use crate::{RuntimeThread, THREAD_GRACE, after, shared};

/// Starts the watchdog of the pool `shared` and the dispatcher of its `after` runs. Both end after the drop of the
/// pool; the drop of the runtime then drops each run that still runs.
pub(crate) fn spawn(shared: &Arc<Shared>) -> std::io::Result<()> {
    let shared = shared.clone();
    ferrobase_log::thread("ferrobase-js-watchdog").spawn(move || {
        let _dispatch = tracing::dispatcher::set_default(&shared.dispatch);
        match tokio::runtime::Builder::new_current_thread().enable_time().build() {
            Ok(runtime) => runtime.block_on(async {
                tokio::select! {
                    () = watch(&shared) => {}
                    () = after::dispatch(shared.clone()) => {}
                }
            }),
            Err(error) => tracing::error!("the watchdog of the pool did not start: {error}"),
        }
    })?;
    Ok(())
}

/// The moment from which the turn that ends at `end` is stuck.
fn due(end: Instant) -> Option<Instant> {
    end.checked_add(THREAD_GRACE)
}

/// The pauses of the watchdog of one pool (feature `test-support`): at each named point of the abandonment of a write
/// thread, the watchdog sends the name of the point and waits for `go`, so that a test reads the state of the pool in
/// that window. A drop of the test's side ends each wait.
#[cfg(feature = "test-support")]
pub(crate) struct Pause {
    reached: std::sync::mpsc::Sender<&'static str>,
    go: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

/// The test's side of the pauses of the watchdog (`Pool::pause_watchdog_for_tests`).
#[cfg(feature = "test-support")]
pub struct WatchdogPauses {
    reached: std::sync::mpsc::Receiver<&'static str>,
    go: std::sync::mpsc::Sender<()>,
}

#[cfg(feature = "test-support")]
impl WatchdogPauses {
    pub(crate) fn new() -> (WatchdogPauses, Pause) {
        let (reached, reached_rx) = std::sync::mpsc::channel();
        let (go, go_rx) = std::sync::mpsc::channel();
        (WatchdogPauses { reached: reached_rx, go }, Pause { reached, go: std::sync::Mutex::new(go_rx) })
    }

    /// Blocks until the watchdog stops at the point `point`.
    ///
    /// # Panics
    ///
    /// The watchdog stopped at another point, or at no point in [`crate::WAIT_GUARD`].
    pub fn reached(&self, point: &str) {
        match self.reached.recv_timeout(crate::WAIT_GUARD) {
            Ok(at) => assert_eq!(at, point, "the watchdog stopped at {at:?}, not at {point:?}"),
            Err(error) => panic!("WatchdogPauses::reached: the watchdog did not stop at {point:?} in {:?}: {error}", crate::WAIT_GUARD),
        }
    }

    /// Lets the watchdog go on from the point where it stopped.
    pub fn go(&self) {
        // A watchdog that ended reads no message: the test then fails at its next `reached`.
        let _ = self.go.send(());
    }
}

/// Stops the watchdog at `point` while a test holds the pauses of the pool. The runtime of the watchdog blocks: only a
/// test that asked for the pauses gets them.
#[cfg(feature = "test-support")]
fn pause_at(shared: &Shared, point: &'static str) {
    let pause = shared.watchdog_pause.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let Some(pause) = pause else { return };
    if pause.reached.send(point).is_ok() {
        // A dropped test side, or no `go` in the guard, lets the watchdog go on: the test fails at its assertion.
        let _ = pause.go.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(crate::WAIT_GUARD);
    }
}

async fn watch(shared: &Arc<Shared>) {
    loop {
        let notified = shared.watch.notified();
        let mut notified = std::pin::pin!(notified);
        notified.as_mut().enable();
        if shared.stopped.load(Ordering::SeqCst) {
            return;
        }
        let now = shared.timer.now();
        // A count of refusals of a full queue that waits is logged at the end of its period (review 5 of 3a, item 7).
        let mut earliest: Option<Instant> = shared.queue.log_full_when_due(shared.queue_limit, now, false);
        let mut acted = false;
        for (slot, thread) in shared.queue.threads() {
            let running = thread.lock().unwrap_or_else(PoisonError::into_inner).running();
            let Some(due) = running.and_then(|(_, end)| due(end)) else { continue };
            if now >= due {
                if let Some(taken) = shared.queue.take_out(slot, &thread) {
                    #[cfg(feature = "test-support")]
                    pause_at(shared, "taken out");
                    shared.threads.count_abandoned(&shared.changes);
                    #[cfg(feature = "test-support")]
                    pause_at(shared, "counted");
                    tracing::warn!(kind = "write", slot, "a write runtime is stuck in a turn past its end; the pool abandons its thread");
                    shared::drop_later(shared, taken);
                }
                acted = true;
            } else {
                earliest = Some(earliest.map_or(due, |earliest| earliest.min(due)));
            }
        }
        for (slot, thread) in shared.threads.threads() {
            let running = thread.runtime().as_ref().and_then(RuntimeThread::running);
            let Some((call, end)) = running else { continue };
            let Some(due) = due(end) else { continue };
            if now >= due {
                tracing::warn!(kind = "shared", slot, call, "a shared thread is stuck in a turn past its end; the pool abandons it");
                shared::abandon(shared, slot, &thread, call);
                acted = true;
            } else {
                earliest = Some(earliest.map_or(due, |earliest| earliest.min(due)));
            }
        }
        if acted {
            continue;
        }
        match earliest {
            Some(due) => {
                let wait = due.saturating_duration_since(shared.timer.now());
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    () = &mut notified => {}
                }
            }
            None => notified.await,
        }
    }
}
