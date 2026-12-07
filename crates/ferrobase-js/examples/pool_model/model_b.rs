//! Model (b): many top-level calls at one time on one runtime (spec 7.8). Each call is a task of the
//! runtime's thread; the calls take turns at each `await`. The code of this model in the harness: `Pool`
//! with many places for each runtime, `runtime::serve_concurrent` (the tasks, the recreation that ends
//! each task) and `runtime::concurrent_call` (the call, its own context in candidate (i)).
//!
//! How Rust knows the top-level call of a primitive call (criterion 1 of spec 7.8), two candidates:
//!
//! - (i) An own context for each call in the one runtime. Each context has its own globals, so a global
//!   (`db`, `log`) is bound to the call of its context. The cost: a context and a load of the bundle for
//!   each call, and module-level state is not shared between the calls (each context has its own).
//! - (ii) Handles only: each handle (`ctx.db`, `tx`) carries its call. A global has no call by design: the
//!   harness gives it the call that last started in the context, which is wrong when calls overlap.
//!
//! The cancel path of model (b), as states (each has a test below):
//!
//! 1. Queued: the caller gives up its wait; the call never runs.
//! 2. Running JS past a deadline: the interrupt handler stops the JS that runs, whichever call it is; the
//!    handler sees the earliest deadline of all calls of the runtime. The other calls go on.
//! 3. Waiting in Rust past its deadline: the driver drops the call's future, with no recreation. The JS of
//!    the call stays suspended in the runtime and goes on when its awaited promise resolves. Its handles
//!    refuse each later primitive call. A global refuses only in candidate (i).
//! 4. In the writer scope past its deadline: the writer rolls back and serves the next command; then as 3.
//! 5. Ended, with work left behind: as 3 (no per-call "idle" exists in one runtime).
//! 6. Pending with no job: not seen while other calls of the runtime have work; the call ends at its deadline as 3.
//! 7. The memory limit: the runtime is recreated, and each call on it ends (`Recreated`); a write session on
//!    it rolls back.
use crate::pool::Pool;
use crate::runtime::Settings;

/// A pool of model (b): `count` runtimes with `places` calls each.
pub fn start(count: usize, places: usize, settings: &Settings) -> Pool {
    assert!(settings.concurrent);
    Pool::start(count, places, 0, 0, settings)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use super::start;
    use crate::pool::Class;
    use crate::pool::test_support::{Bed, call, outcome};
    use crate::runtime::Outcome;
    use crate::writer::{self, WriteOutcome};

    const LONG: Duration = Duration::from_secs(60);
    const SHORT: Duration = Duration::from_millis(50);

    #[tokio::test(flavor = "multi_thread")]
    async fn state_1_a_queued_call_that_is_cut_never_runs() {
        let mut bed = Bed::new(true, false);
        let pool = std::sync::Arc::new(start(1, 1, &bed.settings));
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
    async fn state_2_js_past_its_deadline_is_stopped_and_the_other_calls_go_on() {
        let mut bed = Bed::new(true, false);
        let pool = start(1, 8, &bed.settings);
        let (open, gate) = tokio::sync::oneshot::channel();
        let (other_call, other) = call(&pool.runtimes[0].mailbox, "gate_then_handle", "o1", LONG, Some(gate));
        let (_, done) = call(&pool.runtimes[0].mailbox, "cut_loop", "loop", SHORT, None);
        assert_eq!(outcome(done).await, Outcome::Timeout);
        open.send(()).unwrap();
        assert_eq!(bed.probe.recv().await, Some(other_call));
        assert_eq!(outcome(other).await, Outcome::Ok);
        assert_eq!(pool.runtimes[0].recreations.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn state_3_a_call_that_waits_past_its_deadline_is_refused_by_its_handles() {
        let mut bed = Bed::new(true, false);
        let pool = start(1, 8, &bed.settings);
        let (open, gate) = tokio::sync::oneshot::channel();
        let (cut, done) = call(&pool.runtimes[0].mailbox, "gate_then_handle", "w1", SHORT, Some(gate));
        assert_eq!(outcome(done).await, Outcome::Timeout);
        // The JS of the cut call is still in the runtime: the gate wakes it.
        open.send(()).unwrap();
        assert_eq!(bed.probe.recv().await, Some(cut));
        assert_eq!(bed.after_cut(), (0, 0, 0));
        assert_eq!(bed.counters.refused.load(Ordering::SeqCst), 3);
    }

    /// Candidate (ii): a global of the cut call is not refused. It makes a database request and a log event
    /// after the cut. This test asserts the failure of criterion 1 for a global.
    #[tokio::test(flavor = "multi_thread")]
    async fn state_3_a_global_of_a_cut_call_is_not_refused_with_handles_only() {
        let mut bed = Bed::new(true, false);
        let pool = start(1, 8, &bed.settings);
        let (open, gate) = tokio::sync::oneshot::channel();
        let (cut, done) = call(&pool.runtimes[0].mailbox, "gate_then_global", "w1", SHORT, Some(gate));
        assert_eq!(outcome(done).await, Outcome::Timeout);
        open.send(()).unwrap();
        assert_eq!(bed.probe.recv().await, Some(cut));
        assert_eq!(bed.after_cut(), (1, 1, 0));
    }

    /// Candidate (i): with an own context for each call, a global of the cut call is refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn state_3_a_global_of_a_cut_call_is_refused_with_a_context_for_each_call() {
        let mut bed = Bed::new(true, true);
        let pool = start(1, 8, &bed.settings);
        let (open, gate) = tokio::sync::oneshot::channel();
        let (cut, done) = call(&pool.runtimes[0].mailbox, "gate_then_global", "w1", SHORT, Some(gate));
        assert_eq!(outcome(done).await, Outcome::Timeout);
        open.send(()).unwrap();
        assert_eq!(bed.probe.recv().await, Some(cut));
        assert_eq!(bed.after_cut(), (0, 0, 0));
        assert_eq!(bed.counters.refused.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn state_4_a_cut_call_in_the_writer_scope_frees_the_writer_after_one_statement_at_most() {
        let mut bed = Bed::new(true, false);
        let pool = start(1, 8, &bed.settings);
        let open = bed.hook_gate("s1");
        let (call_id, written) = bed.write(&pool.runtimes[0].mailbox, "s1", "scope_get_gate_put", writer::RECORD_LIMIT);
        assert_eq!(written.await.unwrap(), WriteOutcome::HookTimeout);
        bed.ping().await;
        open.send(()).unwrap();
        assert_eq!(bed.probe.recv().await, Some(call_id));
        assert_eq!(bed.counters.statements.lock().unwrap().get(&call_id).copied(), Some(1));
        assert_eq!(bed.after_cut(), (0, 0, 0));
        assert!(!writer::has_row(bed.dir.path(), "s1"));
        assert!(!writer::has_row(bed.dir.path(), "s1-late"));
    }

    /// Candidate (ii): work that a call left behind uses a global after the call ended, and is not refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn state_5_work_left_behind_is_not_refused_with_handles_only() {
        let mut bed = Bed::new(true, false);
        let pool = start(1, 8, &bed.settings);
        let (call_id, done) = call(&pool.runtimes[0].mailbox, "floating", "f1", LONG, None);
        assert_eq!(outcome(done).await, Outcome::Ok);
        assert_eq!(bed.probe.recv().await, Some(call_id));
        assert_eq!(bed.after_cut(), (1, 0, 0));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn state_5_work_left_behind_is_refused_with_a_context_for_each_call() {
        let mut bed = Bed::new(true, true);
        let pool = start(1, 8, &bed.settings);
        let (call_id, done) = call(&pool.runtimes[0].mailbox, "floating", "f1", LONG, None);
        assert_eq!(outcome(done).await, Outcome::Ok);
        assert_eq!(bed.probe.recv().await, Some(call_id));
        assert_eq!(bed.after_cut(), (0, 0, 0));
    }

    /// A call that can never end is not seen while another call of the runtime waits on Rust: it ends at its deadline.
    #[tokio::test(flavor = "multi_thread")]
    async fn state_6_a_call_that_can_never_end_ends_at_its_deadline() {
        let bed = Bed::new(true, false);
        let pool = start(1, 8, &bed.settings);
        let (open, gate) = tokio::sync::oneshot::channel();
        let (_, other) = call(&pool.runtimes[0].mailbox, "gate_then_handle", "o1", LONG, Some(gate));
        let (_, done) = call(&pool.runtimes[0].mailbox, "cut_never", "n1", SHORT, None);
        assert_eq!(outcome(done).await, Outcome::Timeout);
        open.send(()).unwrap();
        assert_eq!(outcome(other).await, Outcome::Ok);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn state_7_the_memory_limit_ends_each_call_of_the_runtime_and_rolls_back_a_write_session() {
        let mut bed = Bed::new(true, false);
        let pool = start(1, 8, &bed.settings);
        let _open = bed.hook_gate("s1");
        let (hook, written) = bed.write(&pool.runtimes[0].mailbox, "s1", "scope_gate_then_throw", LONG);
        // The writer sends the hook call from its own thread. The memory limit must come after the hook runs on the
        // runtime: else the hook runs on the new runtime (the test below) and waits on its gate to its deadline.
        assert_eq!(bed.probe.recv().await, Some(hook));
        let (_never_opened, gate) = tokio::sync::oneshot::channel::<()>();
        let (_, other) = call(&pool.runtimes[0].mailbox, "gate_then_handle", "o1", LONG, Some(gate));
        let (_, done) = call(&pool.runtimes[0].mailbox, "cut_oom", "m1", LONG, None);
        assert_eq!(outcome(done).await, Outcome::OutOfMemory);
        assert_eq!(outcome(other).await, Outcome::Recreated);
        // The recreation answers the hook call as failed: the writer rolls the write session back.
        assert_eq!(written.await.unwrap(), WriteOutcome::Rejected("Recreated".to_string()));
        assert!(!writer::has_row(bed.dir.path(), "s1"));
        assert_eq!(pool.runtimes[0].recreations.load(Ordering::SeqCst), 1);
    }

    /// The race that the test above had under CPU load, in a fixed order: the recreation ends before the hook call
    /// of the write session reaches the runtime. The hook runs on the new runtime, as any later call does, and ends at
    /// its own deadline (the writer answers `HookTimeout`). The model answers each call that is on the runtime at the
    /// recreation; a call that comes after it is not one of them.
    #[tokio::test(flavor = "multi_thread")]
    async fn state_7_a_hook_call_that_comes_after_the_recreation_runs_on_the_new_runtime() {
        let mut bed = Bed::new(true, false);
        let pool = start(1, 8, &bed.settings);
        let (_never_opened, gate) = tokio::sync::oneshot::channel::<()>();
        let (_, other) = call(&pool.runtimes[0].mailbox, "gate_then_handle", "o1", LONG, Some(gate));
        let (_, done) = call(&pool.runtimes[0].mailbox, "cut_oom", "m1", LONG, None);
        assert_eq!(outcome(done).await, Outcome::OutOfMemory);
        // The runtime answers `Recreated` in its recreation; the new runtime takes the jobs that the mailbox gives
        // after it.
        assert_eq!(outcome(other).await, Outcome::Recreated);
        let _open = bed.hook_gate("s1");
        let (hook, written) = bed.write(&pool.runtimes[0].mailbox, "s1", "scope_gate_then_throw", SHORT);
        assert_eq!(bed.probe.recv().await, Some(hook));
        assert_eq!(written.await.unwrap(), WriteOutcome::HookTimeout);
        assert_eq!(pool.runtimes[0].recreations.load(Ordering::SeqCst), 1);
    }

    /// The single writer, candidate (ii): while a hook holds the writer and awaits, another call on the
    /// same runtime runs. Its global `db` takes the open transaction of the hook for its own, and its write
    /// is rolled back with the hook's, although the other call got a success.
    #[tokio::test(flavor = "multi_thread")]
    async fn writer_scope_a_global_db_of_another_call_joins_the_hooks_transaction_with_handles_only() {
        let mut bed = Bed::new(true, false);
        let pool = start(1, 8, &bed.settings);
        let (open_other, other_gate) = tokio::sync::oneshot::channel();
        let (_, other) = call(&pool.runtimes[0].mailbox, "other_global_put", "c1", LONG, Some(other_gate));
        let open = bed.hook_gate("h1");
        let (hook, written) = bed.write(&pool.runtimes[0].mailbox, "h1", "scope_gate_then_throw", LONG);
        assert_eq!(bed.probe.recv().await, Some(hook));
        open_other.send(()).unwrap();
        // The other call's write is served inside the hook's open transaction, so it ends first.
        assert_eq!(outcome(other).await, Outcome::Ok);
        open.send(()).unwrap();
        assert!(matches!(written.await.unwrap(), WriteOutcome::Rejected(_)));
        assert!(!writer::has_row(bed.dir.path(), "c1"), "the other call's write was rolled back with the hook");
    }

    /// The single writer, candidate (i): the other call's global `db` is its own, so its write is a command
    /// of its own and stays when the hook rejects.
    #[tokio::test(flavor = "multi_thread")]
    async fn writer_scope_a_global_db_of_another_call_is_its_own_with_a_context_for_each_call() {
        let mut bed = Bed::new(true, true);
        let pool = start(1, 8, &bed.settings);
        let (open_other, other_gate) = tokio::sync::oneshot::channel();
        let (_, other) = call(&pool.runtimes[0].mailbox, "other_global_put", "c1", LONG, Some(other_gate));
        let open = bed.hook_gate("h1");
        let (hook, written) = bed.write(&pool.runtimes[0].mailbox, "h1", "scope_gate_then_throw", LONG);
        assert_eq!(bed.probe.recv().await, Some(hook));
        open_other.send(()).unwrap();
        open.send(()).unwrap();
        assert!(matches!(written.await.unwrap(), WriteOutcome::Rejected(_)));
        assert_eq!(outcome(other).await, Outcome::Ok);
        assert!(writer::has_row(bed.dir.path(), "c1"));
    }
}
