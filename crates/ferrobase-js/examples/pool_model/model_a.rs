//! Model (a): one top-level call at a time on each runtime (spec 7.1). A call holds its runtime from its
//! start to its end, also while it waits. The code of this model in the harness: `Pool` with one place
//! for each runtime, and `runtime::one_call` (the call, the check "pending with no job", the recreation).
//!
//! The cancel path of model (a), as states (each has a test below):
//!
//! 1. Queued: the caller gives up its wait; the call never runs.
//! 2. Running JS past its deadline: the interrupt handler stops the JS; the runtime is recreated.
//! 3. Waiting in Rust past its deadline: the driver stops the wait; the runtime is recreated, so the JS
//!    never goes on.
//! 4. In the writer scope past its deadline: the writer rolls back and serves the next command; the runtime
//!    is recreated as in 3.
//! 5. Ended, with work left behind (a promise that it did not await): the runtime is recreated, so the work
//!    never goes on.
//! 6. Pending with no job and no primitive call: the call fails at once (`Never`); the runtime is recreated.
use crate::pool::Pool;
use crate::runtime::Settings;

/// A pool of model (a): `count` runtimes, one call at a time each; the first `write_share` take only write sessions.
#[cfg(test)]
pub fn start(count: usize, write_share: usize, settings: &Settings) -> Pool {
    start_fair(count, write_share, 0, settings)
}

/// As `start`; the last `others_first` runtimes, when free, serve a waiting call that is not a write session first.
pub fn start_fair(count: usize, write_share: usize, others_first: usize, settings: &Settings) -> Pool {
    assert!(!settings.concurrent && !settings.context_per_call);
    Pool::start(count, 1, write_share, others_first, settings)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use super::{start, start_fair};
    use crate::pool::Class;
    use crate::pool::test_support::{Bed, call, outcome};
    use crate::runtime::Outcome;
    use crate::writer::{self, WriteOutcome};

    const LONG: Duration = Duration::from_secs(60);
    const SHORT: Duration = Duration::from_millis(50);

    #[tokio::test(flavor = "multi_thread")]
    async fn state_1_a_queued_call_that_is_cut_never_runs() {
        let mut bed = Bed::new(false, false);
        let pool = std::sync::Arc::new(start(1, 0, &bed.settings));
        let holder = pool.acquire(Class::Other).await.unwrap();
        let mailbox = holder.mailbox.clone();
        let waiting = pool.clone();
        let queued = tokio::spawn(async move {
            let lease = waiting.acquire(Class::Other).await.unwrap();
            let (_, done) = call(&lease.mailbox, "gate_then_handle", "q1", LONG, None);
            outcome(done).await
        });
        queued.abort();
        assert!(queued.await.unwrap_err().is_cancelled());
        drop(holder);
        let (_, done) = call(&mailbox, "hook_empty", "next", LONG, None);
        assert_eq!(outcome(done).await, Outcome::Ok);
        assert!(bed.probe.try_recv().is_err(), "the cut call ran");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn state_2_js_past_its_deadline_is_stopped_and_the_runtime_recreated() {
        let bed = Bed::new(false, false);
        let pool = start(1, 0, &bed.settings);
        let (_, done) = call(&pool.runtimes[0].mailbox, "cut_loop", "loop", SHORT, None);
        assert_eq!(outcome(done).await, Outcome::Timeout);
        let (_, done) = call(&pool.runtimes[0].mailbox, "hook_empty", "next", LONG, None);
        assert_eq!(outcome(done).await, Outcome::Ok);
        assert_eq!(pool.runtimes[0].recreations.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn state_3_a_call_that_waits_past_its_deadline_makes_no_request_after_the_cut() {
        let bed = Bed::new(false, false);
        let pool = start(1, 0, &bed.settings);
        let (open, gate) = tokio::sync::oneshot::channel();
        let (_, done) = call(&pool.runtimes[0].mailbox, "gate_then_handle", "w1", SHORT, Some(gate));
        assert_eq!(outcome(done).await, Outcome::Timeout);
        // The next call runs on the new runtime: the old one, with the waiting JS, is gone.
        let (_, done) = call(&pool.runtimes[0].mailbox, "hook_empty", "next", LONG, None);
        assert_eq!(outcome(done).await, Outcome::Ok);
        assert!(open.send(()).is_err(), "the gate of the cut call is dropped with its runtime");
        assert_eq!(bed.after_cut(), (0, 0, 0));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn state_4_a_cut_call_in_the_writer_scope_frees_the_writer_after_one_statement_at_most() {
        let bed = Bed::new(false, false);
        let pool = start(1, 0, &bed.settings);
        let open = bed.hook_gate("s1");
        let (call_id, written) = bed.write(&pool.runtimes[0].mailbox, "s1", "scope_get_gate_put", writer::RECORD_LIMIT);
        assert_eq!(written.await.unwrap(), WriteOutcome::HookTimeout);
        bed.ping().await;
        let (_, done) = call(&pool.runtimes[0].mailbox, "hook_empty", "next", LONG, None);
        assert_eq!(outcome(done).await, Outcome::Ok);
        assert!(open.send(()).is_err(), "the hook's runtime was recreated");
        // One statement ran for the call, before its cut; none after.
        assert_eq!(bed.counters.statements.lock().unwrap().get(&call_id).copied(), Some(1));
        assert_eq!(bed.after_cut(), (0, 0, 0));
        assert!(!writer::has_row(bed.dir.path(), "s1"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn state_5_work_that_a_call_left_behind_makes_no_request() {
        let mut bed = Bed::new(false, false);
        let pool = start(1, 0, &bed.settings);
        let (_, done) = call(&pool.runtimes[0].mailbox, "floating", "f1", LONG, None);
        assert_eq!(outcome(done).await, Outcome::Ok);
        let (_, done) = call(&pool.runtimes[0].mailbox, "hook_empty", "next", LONG, None);
        assert_eq!(outcome(done).await, Outcome::Ok);
        assert_eq!(pool.runtimes[0].recreations.load(Ordering::SeqCst), 1, "the left work recreates the runtime");
        assert!(bed.probe.try_recv().is_err(), "the left work ran");
        assert_eq!(bed.after_cut(), (0, 0, 0));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn state_6_a_call_that_can_never_end_fails_at_once() {
        let bed = Bed::new(false, false);
        let pool = start(1, 0, &bed.settings);
        let (_, done) = call(&pool.runtimes[0].mailbox, "cut_never", "n1", LONG, None);
        assert_eq!(outcome(done).await, Outcome::Never);
        let (_, done) = call(&pool.runtimes[0].mailbox, "hook_empty", "next", LONG, None);
        assert_eq!(outcome(done).await, Outcome::Ok);
        assert_eq!(pool.runtimes[0].recreations.load(Ordering::SeqCst), 1);
    }

    /// `a_fair`: a runtime of the share for the other calls, when it becomes free, goes to a waiting call that is
    /// not a write session, although a write session waits longer; any other runtime goes to the write session.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_fair_a_runtime_of_the_share_for_other_calls_goes_to_a_waiting_other_call_first() {
        let bed = Bed::new(false, false);
        let pool = start_fair(2, 0, 1, &bed.settings);
        let first = pool.acquire(Class::Other).await.unwrap();
        let second = pool.acquire(Class::Other).await.unwrap();
        assert_eq!((first.index, second.index), (0, 1));
        let mut write = std::pin::pin!(pool.acquire(Class::Write));
        let mut other = std::pin::pin!(pool.acquire(Class::Other));
        // One poll each puts the two in the queue, the write session first.
        assert!(std::future::poll_fn(|cx| std::task::Poll::Ready(write.as_mut().poll(cx).is_pending())).await);
        assert!(std::future::poll_fn(|cx| std::task::Poll::Ready(other.as_mut().poll(cx).is_pending())).await);
        drop(second);
        let given = other.await.unwrap();
        assert_eq!(given.index, 1);
        drop(first);
        assert_eq!(write.await.unwrap().index, 0);
    }

    /// The single writer: while a hook holds the writer and awaits, another call (on another runtime) can
    /// run, and its global `db` goes to the writer as its own command. It is not part of the hook's
    /// transaction: when the hook rejects the write, the other call's row stays.
    #[tokio::test(flavor = "multi_thread")]
    async fn writer_scope_a_global_db_of_another_call_is_not_in_the_hooks_transaction() {
        let bed = Bed::new(false, false);
        let pool = start(2, 0, &bed.settings);
        let open = bed.hook_gate("h1");
        let (_, written) = bed.write(&pool.runtimes[0].mailbox, "h1", "scope_gate_then_throw", LONG);
        let (_, other) = call(&pool.runtimes[1].mailbox, "other_global_put", "c1", LONG, None);
        open.send(()).unwrap();
        assert!(matches!(written.await.unwrap(), WriteOutcome::Rejected(_)));
        assert_eq!(outcome(other).await, Outcome::Ok);
        assert!(writer::has_row(bed.dir.path(), "c1"));
        assert!(!writer::has_row(bed.dir.path(), "h1"));
    }
}
