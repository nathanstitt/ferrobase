//! The hybrid (measured after Task 1, on the owner's word of 2026-12-07): write sessions run on runtimes of
//! model (a), one top-level call at a time; each other call (a slow call, a job) runs on shared runtimes of
//! model (b), candidate (ii) "handles only", or candidate (i) with `context_per_call`. The two kinds never share
//! a runtime or a queue, so the write-first queue of spec 7.5 cannot starve the other calls.
//!
//! The cancel path: a write runtime has the states of model (a) (`model_a.rs`); a shared runtime has the states
//! of model (b) (`model_b.rs`). The tests below prove what the split adds: a loop, the memory limit and a
//! global `db` of a call on a shared runtime reach no write session.
use std::sync::Arc;

use crate::pool::{Class, Pool};
use crate::runtime::{RuntimeThread, Settings};

/// The calls that the shared runtimes hold in all: the largest S of spec 7.8, so that no slow call waits in the queue.
pub const SHARED_CALLS: usize = 512;

/// The pools of one configuration: `main` alone, or the write runtimes and the shared runtimes of the hybrid.
pub struct Pools {
    /// The pool of write sessions (and of each call, when there is no shared pool).
    pub main: Arc<Pool>,
    /// The shared runtimes of the hybrid.
    pub shared: Option<Arc<Pool>>,
}

impl Pools {
    /// One pool for each class of call.
    pub fn one(pool: Pool) -> Self {
        Self { main: Arc::new(pool), shared: None }
    }

    /// The pool that serves a call of `class`.
    pub fn of(&self, class: Class) -> &Arc<Pool> {
        match (&self.shared, class) {
            (Some(shared), Class::Other) => shared,
            _ => &self.main,
        }
    }

    /// Each runtime thread of the two pools.
    pub fn runtimes(&self) -> impl Iterator<Item = &RuntimeThread> {
        self.main.runtimes.iter().chain(self.shared.iter().flat_map(|pool| pool.runtimes.iter()))
    }
}

/// The hybrid: `writes` runtimes of model (a) and `shared` runtimes of model (b), which hold `SHARED_CALLS` calls in all.
/// `settings.context_per_call` applies to the shared runtimes only.
pub fn start(writes: usize, shared: usize, settings: &Settings) -> Pools {
    assert!(!settings.concurrent && shared > 0);
    let main = Pool::start(writes, 1, 0, 0, &Settings { context_per_call: false, ..settings.clone() });
    let shared = Pool::start(shared, SHARED_CALLS.div_ceil(shared), 0, 0, &Settings { concurrent: true, ..settings.clone() });
    Pools { main: Arc::new(main), shared: Some(Arc::new(shared)) }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use super::{SHARED_CALLS, start};
    use crate::pool::Class;
    use crate::pool::test_support::{Bed, call, outcome};
    use crate::runtime::Outcome;
    use crate::writer::{self, WriteOutcome};

    const LONG: Duration = Duration::from_secs(60);

    /// Each place of the shared runtimes is taken, and a write session still gets its runtime at once and commits.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_write_session_gets_its_runtime_while_the_shared_runtimes_are_full() {
        let bed = Bed::new(false, false);
        let pools = start(1, 2, &bed.settings);
        let mut held = Vec::new();
        for _ in 0..SHARED_CALLS {
            held.push(pools.of(Class::Other).acquire(Class::Other).await.unwrap());
        }
        let mut next_other = std::pin::pin!(pools.of(Class::Other).acquire(Class::Other));
        assert!(std::future::poll_fn(|cx| std::task::Poll::Ready(next_other.as_mut().poll(cx).is_pending())).await);
        let lease = pools.of(Class::Write).acquire(Class::Write).await.unwrap();
        let (_, written) = bed.write(&lease.mailbox, "w1", "hook_get", LONG);
        assert_eq!(written.await.unwrap(), WriteOutcome::Committed);
        assert!(writer::has_row(bed.dir.path(), "w1"));
        drop(held);
        assert!(next_other.await.is_some());
    }

    /// JS that loops on a shared runtime holds its one thread: another call on that runtime does not run until the
    /// loop ends. A write session on a write runtime commits while the loop runs, and nothing rolls back.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_loop_on_a_shared_runtime_stops_the_calls_of_that_runtime_and_no_write_session() {
        let mut bed = Bed::new(false, false);
        let pools = start(1, 1, &bed.settings);
        let shared = pools.of(Class::Other).runtimes[0].mailbox.clone();
        let (open, gate) = tokio::sync::oneshot::channel();
        let (spin, spun) = call(&shared, "spin_until_gate", "l1", LONG, Some(gate));
        // The loop runs: it holds the shared thread until the gate opens.
        assert_eq!(bed.probe.recv().await, Some(spin));
        let (other_call, other) = call(&shared, "probe_now", "o1", LONG, None);
        let lease = pools.of(Class::Write).acquire(Class::Write).await.unwrap();
        let (_, written) = bed.write(&lease.mailbox, "w1", "hook_get", LONG);
        // The write commits while the loop still holds the shared thread: the gate is not open yet.
        assert_eq!(written.await.unwrap(), WriteOutcome::Committed);
        open.send(()).unwrap();
        // The probes of the shared thread come in this order: the end of the loop, then the other call. So the other
        // call, which was sent before the gate opened, ran only after the loop ended.
        assert_eq!(bed.probe.recv().await, Some(spin));
        assert_eq!(bed.probe.recv().await, Some(other_call));
        assert_eq!(outcome(spun).await, Outcome::Ok);
        assert_eq!(outcome(other).await, Outcome::Ok);
        assert_eq!(bed.counters.rollbacks.load(Ordering::SeqCst), 0);
    }

    /// The memory limit on a shared runtime recreates it, which ends each call on it. A write session whose hook
    /// waits on a write runtime at that time goes on and commits.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_memory_limit_on_a_shared_runtime_ends_its_calls_and_no_write_session() {
        let mut bed = Bed::new(false, false);
        let pools = start(1, 1, &bed.settings);
        let shared = pools.of(Class::Other).runtimes[0].mailbox.clone();
        let lease = pools.of(Class::Write).acquire(Class::Write).await.unwrap();
        let open = bed.hook_gate("s1");
        let (hook, written) = bed.write(&lease.mailbox, "s1", "scope_probe_gate", LONG);
        // The hook runs: the transaction of the write session is open.
        assert_eq!(bed.probe.recv().await, Some(hook));
        let (_never_opened, gate) = tokio::sync::oneshot::channel::<()>();
        let (_, other) = call(&shared, "gate_then_handle", "o1", LONG, Some(gate));
        let (_, done) = call(&shared, "cut_oom", "m1", LONG, None);
        assert_eq!(outcome(done).await, Outcome::OutOfMemory);
        assert_eq!(outcome(other).await, Outcome::Recreated);
        open.send(()).unwrap();
        assert_eq!(written.await.unwrap(), WriteOutcome::Committed);
        assert!(writer::has_row(bed.dir.path(), "s1"));
        assert_eq!(bed.counters.rollbacks.load(Ordering::SeqCst), 0);
        assert_eq!(pools.of(Class::Other).runtimes[0].recreations.load(Ordering::SeqCst), 1);
        assert_eq!(pools.of(Class::Write).runtimes[0].recreations.load(Ordering::SeqCst), 0);
    }

    /// The single writer, handles only on the shared runtimes: no hook runs on a shared runtime, so a global `db` of
    /// a call there is its own write, also when it is made while a hook's transaction is open. Model (b) with handles
    /// only joins it to the hook's transaction (`model_b.rs`).
    #[tokio::test(flavor = "multi_thread")]
    async fn writer_scope_a_global_db_of_a_shared_call_is_never_in_a_hooks_transaction() {
        let mut bed = Bed::new(false, false);
        let pools = start(1, 1, &bed.settings);
        let shared = pools.of(Class::Other).runtimes[0].mailbox.clone();
        let lease = pools.of(Class::Write).acquire(Class::Write).await.unwrap();
        let open = bed.hook_gate("h1");
        let (hook, written) = bed.write(&lease.mailbox, "h1", "scope_gate_then_throw", LONG);
        assert_eq!(bed.probe.recv().await, Some(hook));
        let (open_other, other_gate) = tokio::sync::oneshot::channel();
        let (other_call, other) = call(&shared, "other_global_put_now", "c1", LONG, Some(other_gate));
        open_other.send(()).unwrap();
        // The global `db.put` was made (its route is read when it is called) while the hook's transaction is open.
        assert_eq!(bed.probe.recv().await, Some(other_call));
        open.send(()).unwrap();
        assert!(matches!(written.await.unwrap(), WriteOutcome::Rejected(_)));
        assert_eq!(outcome(other).await, Outcome::Ok);
        assert!(writer::has_row(bed.dir.path(), "c1"));
        assert!(!writer::has_row(bed.dir.path(), "h1"));
    }

    const SHORT: Duration = Duration::from_millis(50);

    /// Criterion 1 on a shared runtime of the hybrid: a call waits past its deadline, then its gate opens and its JS
    /// goes on. The counts of what it did after its cut: (database requests, log events, enqueues), and the count of
    /// primitive calls that were refused.
    async fn after_a_cut_on_a_shared_runtime(kind: &'static str, context_per_call: bool) -> ((usize, usize, usize), usize) {
        let mut bed = Bed::new(false, context_per_call);
        let pools = start(1, 1, &bed.settings);
        let shared = pools.of(Class::Other).runtimes[0].mailbox.clone();
        let (open, gate) = tokio::sync::oneshot::channel();
        let (cut, done) = call(&shared, kind, "w1", SHORT, Some(gate));
        assert_eq!(outcome(done).await, Outcome::Timeout);
        open.send(()).unwrap();
        // The JS of the cut call went on to its end.
        assert_eq!(bed.probe.recv().await, Some(cut));
        (bed.after_cut(), bed.counters.refused.load(Ordering::SeqCst))
    }

    /// Handles only: a global of a cut call on a shared runtime is not refused (criterion 1 false).
    #[tokio::test(flavor = "multi_thread")]
    async fn criterion_1_a_global_of_a_cut_shared_call_is_not_refused_with_handles_only() {
        assert_eq!(after_a_cut_on_a_shared_runtime("gate_then_global", false).await, ((1, 1, 0), 0));
    }

    /// A context for each call on the shared runtimes: a global of a cut call is refused (criterion 1 true).
    #[tokio::test(flavor = "multi_thread")]
    async fn criterion_1_a_global_of_a_cut_shared_call_is_refused_with_a_context_for_each_call() {
        assert_eq!(after_a_cut_on_a_shared_runtime("gate_then_global", true).await, ((0, 0, 0), 2));
    }

    /// The handles of a cut call on a shared runtime refuse each later call (3), in the two candidates.
    #[tokio::test(flavor = "multi_thread")]
    async fn criterion_1_the_handles_of_a_cut_shared_call_are_refused() {
        assert_eq!(after_a_cut_on_a_shared_runtime("gate_then_handle", false).await, ((0, 0, 0), 3));
        assert_eq!(after_a_cut_on_a_shared_runtime("gate_then_handle", true).await, ((0, 0, 0), 3));
    }

    /// Work that a call on a shared runtime left behind: with handles only, its global `db` runs after the call
    /// ended; with a context for each call, it is refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn criterion_1_work_left_behind_on_a_shared_runtime() {
        for (context_per_call, expected, refused) in [(false, (1, 0, 0), 0), (true, (0, 0, 0), 1)] {
            let mut bed = Bed::new(false, context_per_call);
            let pools = start(1, 1, &bed.settings);
            let shared = pools.of(Class::Other).runtimes[0].mailbox.clone();
            let (call_id, done) = call(&shared, "floating", "f1", LONG, None);
            assert_eq!(outcome(done).await, Outcome::Ok);
            // The work left behind ran to its end.
            assert_eq!(bed.probe.recv().await, Some(call_id));
            assert_eq!(bed.after_cut(), expected, "context for each call: {context_per_call}");
            assert_eq!(bed.counters.refused.load(Ordering::SeqCst), refused, "context for each call: {context_per_call}");
        }
    }
}
