//! `after` hooks (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.4, 7.5, 7.7 and 9.4).
//!
//! The listener of the commits (`Pool::after_listener`, a second listener of `Options::on_commit` beside the sync
//! hub's) puts one run in the backlog of the pool for each change of a commit that a record write made and whose
//! collection and operation have an `after` hook. It never waits. The backlog is bounded: a run beyond it is dropped
//! with the `error` event `after_hook_dropped`.
//!
//! One dispatcher task of the pool, on the tokio runtime of the watchdog's thread, takes a place of the class `After`
//! for the first run of the backlog and spawns the run on that runtime: no OS thread blocks for a run. A run is a
//! top-level call on a shared thread, in a runtime of its own, with the call limit of the pool. Its result is logged;
//! there is no retry, and the write stays.
//!
//! An `after` hook starts a new hook chain (plan 2, E7): its writes are at the depth of the commit that fired it plus
//! 1, and a commit at or above the hook depth limit fires no run and logs `after_hook_depth` with the chain.
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ferrobase_data::{
    CollectionName, Commit, HookAuthority, OldRow, Operation, Origin, PackageName, Row, User, Value as RowValue, WriteSource,
};
use serde_json::{Map, Value, json};

use tracing::Instrument;

use crate::pool::{Generation, Shared};
use crate::shared::{self, CallError, Class, Place, PlaceWait, TopCall, TopTarget};
use crate::trace::{Outcome, record_end};

/// One `after` hook call that waits or runs.
#[derive(Clone)]
pub(crate) struct AfterRun {
    /// The index of the hook in the registration table of the generation `generation`.
    pub index: usize,
    /// The generation of the commit (`Commit::generation`, else the current one at the commit). The run keeps it to its
    /// end: it runs on a thread of this generation, old or current, and never on another one (the ruling after review
    /// 6 of 3a). While the run waits in the backlog it is a hold on the generation (`Generation::holds`).
    pub generation: Arc<Generation>,
    /// The collection of the change.
    pub collection: CollectionName,
    /// The operation of the change.
    pub operation: Operation,
    /// The new row; for a delete, the old row.
    pub record: Row,
    /// The old row of an update.
    pub old: Option<Row>,
    /// The sequence number of the commit.
    pub seq: u64,
    /// The user of the commit: the `user` of the hook's context.
    pub user: Option<User>,
    /// How the write of the commit ran (`Commit::authority`): the `authority` of the hook's context.
    pub authority: HookAuthority,
    /// Where the write at depth 0 of the commit came from (the source of `Commit::origin`): the `origin` of the hook's
    /// context. Never `Hook`: a commit is of a write at depth 0.
    pub source: WriteSource,
    /// The origin of the run: the commit's, one level deeper, with the collection of the change added to its chain,
    /// and no caller: the writes of an `after` hook have full authority, and their hooks get `user` = `null` (spec 9.2).
    /// Its source is `Server`: the run is a new transaction of server code.
    pub origin: Origin,
}

/// The state of the backlog, behind its lock.
struct State {
    /// The runs that wait for a place, one queue for each generation, each in commit order (review 8 of 3a, item 5): a
    /// run of one generation never waits behind a run of another one that has no free place.
    queues: BTreeMap<u64, VecDeque<AfterRun>>,
    /// The runs of all the queues.
    queued: usize,
    /// The generations whose queue has its dispatcher task now.
    dispatching: HashSet<u64>,
    /// The runs that hold a place.
    running: usize,
    /// True after the drop of the pool.
    closed: bool,
}

impl State {
    fn push(&mut self, run: AfterRun) {
        self.queues.entry(run.generation.number).or_default().push_back(run);
        self.queued += 1;
    }
}

/// The `after` runs of a pool: the bounded backlog and the runs that hold a place.
pub(crate) struct Backlog {
    state: Mutex<State>,
    /// Wakes the dispatcher: a run was put in the backlog, or the pool closed.
    ready: tokio::sync::Notify,
    /// The runs that wait or run, for `Pool::settled`.
    open: tokio::sync::watch::Sender<usize>,
    /// The runs that the backlog holds at most.
    limit: usize,
    /// The limit of a run.
    call_limit: Duration,
}

impl Backlog {
    pub(crate) fn new(limit: usize, call_limit: Duration) -> Backlog {
        Backlog {
            state: Mutex::new(State { queues: BTreeMap::new(), queued: 0, dispatching: HashSet::new(), running: 0, closed: false }),
            ready: tokio::sync::Notify::new(),
            open: tokio::sync::watch::Sender::new(0),
            limit,
            call_limit,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends the number of runs that wait or run to the waiters of `settled`.
    fn publish(&self, state: &State) {
        self.open.send_replace(state.queued + state.running);
    }

    /// The runs that run and the runs that wait.
    pub(crate) fn counts(&self) -> (usize, usize) {
        let state = self.state();
        (state.running, state.queued)
    }

    /// Resolves when no run waits or runs (also when the pool has gone).
    pub(crate) fn settled(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut open = self.open.subscribe();
        async move {
            // An error is a sender that has gone: no run is left.
            let _ = open.wait_for(|open| *open == 0).await;
        }
    }

    /// Closes the backlog at the drop of the pool and gives the runs that waited: they are lost.
    pub(crate) fn close(&self) -> Vec<AfterRun> {
        let lost = {
            let mut state = self.state();
            state.closed = true;
            let lost: Vec<AfterRun> = std::mem::take(&mut state.queues).into_values().flatten().collect();
            state.queued = 0;
            self.publish(&state);
            lost
        };
        self.ready.notify_waiters();
        lost
    }

    /// True when the queue of the generation `number` has a run and the backlog is open. Else the dispatcher of that
    /// generation ends: its mark and its empty queue go under the same lock, so a run that comes later starts a new one.
    fn has_run_of(&self, number: u64) -> bool {
        let mut state = self.state();
        if !state.closed && state.queues.get(&number).is_some_and(|queue| !queue.is_empty()) {
            return true;
        }
        state.dispatching.remove(&number);
        state.queues.remove(&number);
        false
    }

    /// The first run of the generation `number`, now counted as running when `running`; else it leaves the backlog (it
    /// is lost). Its hold on its generation is still counted: the caller ends it (`Shared::release`), outside this lock.
    fn take(&self, number: u64, running: bool) -> Option<AfterRun> {
        let mut state = self.state();
        let run = state.queues.get_mut(&number)?.pop_front()?;
        state.queued = state.queued.saturating_sub(1);
        if running {
            state.running += 1;
        }
        self.publish(&state);
        Some(run)
    }

    /// The end of a run that `take` gave.
    fn end(&self) {
        let mut state = self.state();
        state.running = state.running.saturating_sub(1);
        self.publish(&state);
    }
}

/// The operation, the record and the old row of a change; `None` when its record cannot be read (an insert whose new
/// row does not convert).
fn parts(old: &OldRow, new: Option<&Row>) -> Option<(Operation, Row, Option<Row>)> {
    let known = |old: &OldRow| match old {
        OldRow::Absent => None,
        OldRow::Row(row) => Some(row.clone()),
        OldRow::Unreadable { id } => Some([("id".to_string(), RowValue::Text(id.as_str().to_string()))].into()),
    };
    match (old, new) {
        (OldRow::Absent, Some(new)) => Some((Operation::Create, new.clone(), None)),
        (OldRow::Absent, None) => None,
        (old, None) => known(old).map(|record| (Operation::Delete, record, None)),
        (old, Some(new)) => Some((Operation::Update, new.clone(), known(old))),
    }
}

fn chain_text(chain: &[CollectionName]) -> String {
    chain.iter().map(ToString::to_string).collect::<Vec<_>>().join(" > ")
}

/// The listener's work for one commit: one run for each change that a record write made and each `after` hook of its
/// collection and operation. It never waits: a full backlog drops the run.
pub(crate) fn listen(shared: &Shared, generation: &Arc<Generation>, depth_limit: u8, commit: &Commit) {
    let hooks = &generation.registrations.hooks;
    if hooks.after.is_empty() {
        return;
    }
    let backlog = &shared.after;
    let origin = &commit.origin;
    let mut runs = Vec::new();
    for change in commit.changes.iter().filter(|change| change.by_record) {
        let Some((operation, record, old)) = parts(&change.old, change.new.as_ref()) else {
            if hooks.after.contains_key(&(change.collection.clone(), Operation::Create)) {
                tracing::error!(collection = %change.collection, operation = "create", seq = commit.seq, "after_hook_skipped: the record of a change does not convert; its after hooks do not run");
            }
            continue;
        };
        let Some(indexes) = hooks.after.get(&(change.collection.clone(), operation)) else { continue };
        // The chain of the run: the chain of the commit, and the collection of this change. The writes of the run carry
        // it in their origin, so a later commit of the chain names it exactly.
        let mut chain = origin.chain.clone();
        chain.push(change.collection.clone());
        // The run's writes carry the impersonation mark of the commit (ruling 3 of the merge of 3a into 1c): an
        // impersonation write leaves a record of its actor on each commit that it causes.
        // No caller, the kind `system` and no named actor: an `after` run acts for no user (its code may name one with
        // `db.withActor`). The source `Server`: the run is a new transaction of server code, not a write inside the
        // transaction of the commit, though its depth is greater than 0.
        let run_origin = Origin {
            depth: origin.depth.saturating_add(1),
            chain,
            mark: origin.mark.clone(),
            source: WriteSource::Server,
            ..Origin::new(origin.request_id.clone(), None)
        };
        for &index in indexes {
            runs.push(AfterRun {
                index,
                generation: generation.clone(),
                collection: change.collection.clone(),
                operation,
                record: record.clone(),
                old: old.clone(),
                seq: commit.seq,
                user: origin.caller.clone(),
                authority: commit.authority,
                source: origin.source,
                origin: run_origin.clone(),
            });
        }
    }
    let Some(first) = runs.first() else { return };
    if origin.depth >= depth_limit {
        tracing::error!(
            collection = %first.collection,
            operation = first.operation.as_str(),
            seq = commit.seq,
            depth = origin.depth,
            limit = depth_limit,
            chain = %chain_text(&first.origin.chain),
            runs = runs.len(),
            "after_hook_depth: a commit at the hook depth limit fires no after hook"
        );
        return;
    }
    let mut dropped = Vec::new();
    {
        let mut state = backlog.state();
        if state.closed {
            return;
        }
        for run in runs {
            if state.queued >= backlog.limit {
                dropped.push(run);
            } else {
                // A run that waits holds its generation; the caller holds the lock of the current generation, so no
                // swap ends the threads of this generation before the hold counts.
                Shared::hold(generation);
                state.push(run);
            }
        }
        backlog.publish(&state);
    }
    // One summary for the commit, not one event for each run: the listener runs on the writer thread.
    if let (Some(first), Some(last)) = (dropped.first(), dropped.last()) {
        let mut collections: Vec<String> = dropped.iter().map(|run| run.collection.to_string()).collect();
        collections.sort();
        collections.dedup();
        tracing::error!(
            runs = dropped.len(),
            first_seq = first.seq,
            last_seq = last.seq,
            collections = %collections.join(", "),
            "after_hook_dropped: the backlog of after hooks is full; the runs are dropped and the write stays"
        );
    }
    backlog.ready.notify_one();
    shared.changes.bump();
}

/// Logs the runs that the drop of the pool loses: they waited in the backlog.
pub(crate) fn log_lost_at_stop(runs: &[AfterRun]) {
    for run in runs {
        lost(&run.collection, run.operation, run.seq, "stopped");
    }
}

fn lost(collection: &CollectionName, operation: Operation, seq: u64, reason: &str) {
    tracing::error!(
        collection = %collection,
        operation = operation.as_str(),
        seq,
        reason,
        "after_hook_lost: an after hook run ended with no result; it is not run again and the write stays"
    );
}

/// The dispatcher of the pool: for each generation whose queue has runs, it starts one dispatcher task of that
/// generation (`dispatch_generation`), so that the queues wait for their places side by side (review 8 of 3a, item 5).
/// It ends at the drop of the pool.
pub(crate) async fn dispatch(shared: Arc<Shared>) {
    let backlog = &shared.after;
    loop {
        let notified = backlog.ready.notified();
        let mut notified = std::pin::pin!(notified);
        notified.as_mut().enable();
        let start: Vec<u64> = {
            let mut state = backlog.state();
            if state.closed {
                return;
            }
            let waiting: Vec<u64> = state
                .queues
                .iter()
                .filter(|(number, queue)| !queue.is_empty() && !state.dispatching.contains(number))
                .map(|(number, _)| *number)
                .collect();
            state.dispatching.extend(waiting.iter().copied());
            waiting
        };
        for number in start {
            ferrobase_log::spawn(dispatch_generation(shared.clone(), number));
        }
        notified.await;
    }
}

/// The dispatcher of the queue of the generation `number`: it waits for a place of the class `After` on a thread of
/// that generation (the cap of the class bounds the runs at one time), and spawns the first run of the queue on it. It
/// ends when the queue is empty (the next run starts a new one) or the pool ends.
async fn dispatch_generation(shared: Arc<Shared>, number: u64) {
    let backlog = &shared.after;
    // Only this task takes runs out of this queue (and the close, which ends it): the first run stays the first.
    while backlog.has_run_of(number) {
        let place = match shared::place_of(&shared, Class::After, number).await {
            PlaceWait::Place(place) => place,
            PlaceWait::Closed => return,
            PlaceWait::Gone => {
                // Each thread of the generation of the run ended (an old generation is not started again): the run is
                // lost, as a run whose thread ended.
                if let Some(run) = backlog.take(number, false) {
                    shared.release(&run.generation);
                    let _dispatch = tracing::dispatcher::set_default(&shared.dispatch);
                    lost(&run.collection, run.operation, run.seq, "thread_ended");
                }
                shared.changes.bump();
                continue;
            }
        };
        let Some(run) = backlog.take(number, true) else {
            drop(place);
            continue;
        };
        shared.release(&run.generation);
        shared.changes.bump();
        // The guard is made here and moved into the task: a task that is dropped before its first poll (the drop of
        // this runtime) still counts the end of its run and logs it as lost.
        let running = Running::of(&shared, &run);
        ferrobase_log::spawn(run_one(place, run, running));
    }
}

/// What `dispatch` does for one run, for a test: a run of the label collection `label` (no hook runs) is put in the
/// backlog and taken, a place is taken, the future of the task is made, and then dropped before its first poll (as the
/// drop of the runtime of the dispatcher drops a task that never ran). `false` when the pool ended.
#[cfg(feature = "test-support")]
pub(crate) async fn drop_a_run_unpolled_for_tests(shared: &Arc<Shared>, label: CollectionName) -> bool {
    let origin = Origin { depth: 1, ..Origin::new("unpolled".to_string(), None) };
    let Some(place) = shared::place(shared, Class::After).await else { return false };
    let run = AfterRun {
        index: 0,
        generation: place.generation().clone(),
        collection: label,
        operation: Operation::Create,
        record: Row::new(),
        old: None,
        seq: 0,
        user: None,
        authority: HookAuthority::Full,
        source: WriteSource::Server,
        origin,
    };
    let number = run.generation.number;
    {
        let mut state = shared.after.state();
        Shared::hold(&run.generation);
        state.push(run);
        shared.after.publish(&state);
    }
    let Some(run) = shared.after.take(number, true) else { return false };
    shared.release(&run.generation);
    let running = Running::of(shared, &run);
    let task = run_one(place, run, running);
    drop(task);
    true
}

/// Counts a running run until its drop. A run whose future is dropped before its end (the drop of the pool) is lost.
struct Running {
    shared: Arc<Shared>,
    collection: CollectionName,
    operation: Operation,
    seq: u64,
    ended: bool,
}

impl Running {
    /// The guard of `run`, which `take` counted as running.
    fn of(shared: &Arc<Shared>, run: &AfterRun) -> Running {
        Running { shared: shared.clone(), collection: run.collection.clone(), operation: run.operation, seq: run.seq, ended: false }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.ended {
            let _dispatch = tracing::dispatcher::set_default(&self.shared.dispatch);
            lost(&self.collection, self.operation, self.seq, "stopped");
        }
        self.shared.after.end();
        self.shared.changes.bump();
    }
}

/// Runs one `after` hook on its place and logs its end. `running` is the guard of the run, made before the task.
async fn run_one(place: Place, run: AfterRun, mut running: Running) {
    let shared = running.shared.clone();
    let package = run.generation.registrations.package_of(run.index).map(PackageName::as_str);
    let span = span_of(&run, package, &place);
    let started = std::time::Instant::now();
    let result = match input_text(&run) {
        Ok(input) => {
            let call = TopCall {
                target: TopTarget::After { index: run.index },
                input,
                origin: run.origin.clone(),
                limit: shared.after.call_limit,
                // An `after` run is not part of a job run: its writes have no key.
                job: None,
                route: None,
                seq: None,
                listener: None,
            };
            place.run(call).instrument(span.clone()).await
        }
        Err(error) => {
            drop(place);
            Err(CallError::Thrown {
                code: None,
                reason: None,
                field: None,
                message: format!("the context of the after hook is not JSON: {error}"),
                stack: String::new(),
            })
        }
    };
    record_end(&span, started, Outcome::of_result(&result));
    span.in_scope(|| report(&run, &result));
    running.ended = true;
}

/// The span of an `after` run (spec 12.2, item 2): `debug`, with the request id of the write and the sequence number
/// of its commit; the build id of `place` and `pool`, the key of the pool of `place`, as the span of a job has it (plan
/// 9-1, Task 10); `duration_us`, `outcome` and `reason` are recorded at its end.
fn span_of(run: &AfterRun, package: Option<&str>, place: &Place) -> tracing::Span {
    tracing::debug_span!(
        "ferrobase.after",
        package,
        kind = "after",
        collection = %run.collection,
        operation = run.operation.as_str(),
        request_id = run.origin.request_id.as_str(),
        user.id = run.user.as_ref().map(|user| user.id.as_str()),
        seq = run.seq,
        depth = run.origin.depth,
        build_id = place.build_id(),
        pool = place.pool_key().map(tracing::field::display),
        duration_us = tracing::field::Empty,
        outcome = tracing::field::Empty,
        reason = tracing::field::Empty,
    )
}

/// Logs the end of a run that did not end well: a run that the end of its thread ended is lost (`after_hook_lost`);
/// each other failure (a throw, a time-out, the memory limit of its runtime) is `after_hook_failed`.
fn report(run: &AfterRun, result: &Result<String, CallError>) {
    let Err(error) = result else { return };
    match error {
        CallError::Recreated(_) | CallError::Abandoned => {
            lost(&run.collection, run.operation, run.seq, error.reason().unwrap_or("abandoned"));
        }
        CallError::Thrown { .. }
        | CallError::Timeout(_)
        | CallError::OutOfMemory
        | CallError::NeverEnds
        | CallError::LoadFailed(_)
        | CallError::UnknownJob(_)
        | CallError::UnknownRegistryEntry { .. }
        | CallError::Floating => {
            tracing::error!(
                collection = %run.collection,
                operation = run.operation.as_str(),
                seq = run.seq,
                outcome = error.outcome(),
                reason = error.reason().unwrap_or_default(),
                detail = %detail(error),
                stack = stack_of(error),
                "after_hook_failed: an after hook failed; it is not run again and the write stays"
            );
        }
    }
}

/// The text of a failure for the log: the message of a thrown value (its stack is the field `stack`), the reason of a
/// failed load. The text is not escaped here: the text formatter of the log escapes each field.
pub(crate) fn detail(error: &CallError) -> String {
    match error {
        CallError::Thrown { message, .. } => message.clone(),
        CallError::NeverEnds => "the call awaits a promise that nothing resolves".to_string(),
        CallError::LoadFailed(reason) => format!("the load of the runtime failed: {reason}"),
        CallError::UnknownJob(name) => format!("no job is defined with the name {name}"),
        CallError::UnknownRegistryEntry { registry, index } => {
            format!("the table of the generation has no function entry {index} of the registry {registry}")
        }
        CallError::Floating => "the call ended with work in flight: a request that it did not await".to_string(),
        CallError::Timeout(_) | CallError::OutOfMemory | CallError::Recreated(_) | CallError::Abandoned => String::new(),
    }
}

/// The mapped stack of a thrown value; empty for each other failure.
pub(crate) fn stack_of(error: &CallError) -> &str {
    match error {
        CallError::Thrown { stack, .. } => stack,
        _ => "",
    }
}

/// The context of the run as JSON text: `record`, `old` (for an update), `user`, `authority`, `origin` and `seq` (spec
/// 9.4); the engine adds `db`.
fn input_text(run: &AfterRun) -> Result<String, serde_json::Error> {
    let mut context = Map::new();
    context.insert("record".to_string(), serde_json::to_value(&run.record)?);
    if run.operation == Operation::Update {
        context.insert("old".to_string(), run.old.as_ref().map_or(Ok(Value::Null), serde_json::to_value)?);
    }
    let user = run.user.as_ref().map_or(Value::Null, crate::lease::user_value);
    context.insert("user".to_string(), user);
    context.insert("authority".to_string(), Value::String(crate::lease::authority_text(run.authority)?.to_string()));
    context.insert("origin".to_string(), Value::String(crate::lease::source_text(run.source)?.to_string()));
    context.insert("seq".to_string(), json!(run.seq));
    serde_json::to_string(&Value::Object(context))
}
