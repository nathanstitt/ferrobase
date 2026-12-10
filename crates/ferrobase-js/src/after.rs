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
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ferrobase_data::{CollectionName, Commit, HookTable, OldRow, Operation, Origin, Row, Value as RowValue};
use serde_json::{Map, Value, json};

use crate::CallTarget;
use crate::pool::Shared;
use crate::shared::{self, CallError, Class, Place, TopCall};

/// One `after` hook call that waits or runs.
pub(crate) struct AfterRun {
    /// The index of the hook in the registration table.
    pub index: usize,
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
    /// The origin of the run: the commit's, one level deeper.
    pub origin: Origin,
    /// The collection of each commit of the chain that led to this run, from the first: for the log only.
    pub chain: Vec<CollectionName>,
}

/// The key of the chain of a run: the request id and the depth of its origin. The commits of a run's writes have this
/// origin, so the listener finds the chain that led to them.
type ChainKey = (String, u8);

/// The state of the backlog, behind its lock.
struct State {
    /// The runs that wait for a place, in commit order.
    queue: VecDeque<AfterRun>,
    /// The runs that hold a place.
    running: usize,
    /// The chain of each running run, with the number of running runs of that key.
    chains: HashMap<ChainKey, (Vec<CollectionName>, usize)>,
    /// True after the drop of the pool.
    closed: bool,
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
            state: Mutex::new(State { queue: VecDeque::new(), running: 0, chains: HashMap::new(), closed: false }),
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
        self.open.send_replace(state.queue.len() + state.running);
    }

    /// The runs that run and the runs that wait.
    pub(crate) fn counts(&self) -> (usize, usize) {
        let state = self.state();
        (state.running, state.queue.len())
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
            let lost: Vec<AfterRun> = state.queue.drain(..).collect();
            self.publish(&state);
            lost
        };
        self.ready.notify_waiters();
        lost
    }

    /// The first run of the backlog, now counted as running, with its chain.
    fn take(&self) -> Option<AfterRun> {
        let mut state = self.state();
        let run = state.queue.pop_front()?;
        state.running += 1;
        let key = (run.origin.request_id.clone(), run.origin.depth);
        state.chains.entry(key).or_insert_with(|| (run.chain.clone(), 0)).1 += 1;
        self.publish(&state);
        Some(run)
    }

    /// The end of a run that `take` gave.
    fn end(&self, origin: &Origin) {
        let mut state = self.state();
        state.running = state.running.saturating_sub(1);
        let key = (origin.request_id.clone(), origin.depth);
        if let Some(entry) = state.chains.get_mut(&key) {
            entry.1 = entry.1.saturating_sub(1);
            if entry.1 == 0 {
                state.chains.remove(&key);
            }
        }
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
pub(crate) fn listen(shared: &Shared, hooks: &HookTable, depth_limit: u8, commit: &Commit) {
    if hooks.after.is_empty() {
        return;
    }
    let backlog = &shared.after;
    let origin = &commit.origin;
    let prefix = backlog.state().chains.get(&(origin.request_id.clone(), origin.depth)).map(|(chain, _)| chain.clone()).unwrap_or_default();
    let run_origin = Origin { depth: origin.depth.saturating_add(1), ..origin.clone() };
    let mut runs = Vec::new();
    for change in commit.changes.iter().filter(|change| change.by_record) {
        let Some((operation, record, old)) = parts(&change.old, change.new.as_ref()) else {
            if hooks.after.contains_key(&(change.collection.clone(), Operation::Create)) {
                tracing::error!(collection = %change.collection, operation = "create", seq = commit.seq, "after_hook_skipped: the record of a change does not convert; its after hooks do not run");
            }
            continue;
        };
        let Some(indexes) = hooks.after.get(&(change.collection.clone(), operation)) else { continue };
        let mut chain = prefix.clone();
        chain.push(change.collection.clone());
        for &index in indexes {
            runs.push(AfterRun {
                index,
                collection: change.collection.clone(),
                operation,
                record: record.clone(),
                old: old.clone(),
                seq: commit.seq,
                origin: run_origin.clone(),
                chain: chain.clone(),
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
            chain = %chain_text(&first.chain),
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
            if state.queue.len() >= backlog.limit {
                dropped.push(run);
            } else {
                state.queue.push_back(run);
            }
        }
        backlog.publish(&state);
    }
    for run in &dropped {
        tracing::error!(
            collection = %run.collection,
            operation = run.operation.as_str(),
            seq = run.seq,
            "after_hook_dropped: the backlog of after hooks is full; the run is dropped and the write stays"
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

/// The dispatcher of the pool: it waits for a run in the backlog, then for a place of the class `After` (the cap of the
/// class bounds the runs at one time), and spawns the first run on that place. It ends at the drop of the pool.
pub(crate) async fn dispatch(shared: Arc<Shared>) {
    let backlog = &shared.after;
    loop {
        loop {
            let notified = backlog.ready.notified();
            let mut notified = std::pin::pin!(notified);
            notified.as_mut().enable();
            {
                let state = backlog.state();
                if state.closed {
                    return;
                }
                if !state.queue.is_empty() {
                    break;
                }
            }
            notified.await;
        }
        let Some(place) = shared::place(&shared, Class::After).await else { return };
        let Some(run) = backlog.take() else {
            drop(place);
            continue;
        };
        shared.changes.bump();
        tokio::spawn(run_one(shared.clone(), place, run));
    }
}

/// Counts a running run until its drop. A run whose future is dropped before its end (the drop of the pool) is lost.
struct Running {
    shared: Arc<Shared>,
    origin: Origin,
    collection: CollectionName,
    operation: Operation,
    seq: u64,
    ended: bool,
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.ended {
            let _dispatch = tracing::dispatcher::set_default(&self.shared.dispatch);
            lost(&self.collection, self.operation, self.seq, "stopped");
        }
        self.shared.after.end(&self.origin);
        self.shared.changes.bump();
    }
}

/// Runs one `after` hook on its place and logs its end.
async fn run_one(shared: Arc<Shared>, place: Place, run: AfterRun) {
    let mut running = Running {
        shared: shared.clone(),
        origin: run.origin.clone(),
        collection: run.collection.clone(),
        operation: run.operation,
        seq: run.seq,
        ended: false,
    };
    let result = match input_text(&run) {
        Ok(input) => {
            let call = TopCall {
                target: CallTarget::After { index: run.index },
                input,
                origin: run.origin.clone(),
                limit: shared.after.call_limit,
            };
            place.run(call).await
        }
        Err(error) => {
            drop(place);
            Err(CallError::Thrown {
                code: None,
                message: format!("the context of the after hook is not JSON: {error}"),
                stack: String::new(),
            })
        }
    };
    report(&run, &result);
    running.ended = true;
}

/// Logs the end of a run that did not end well: a run that the end of its thread ended is lost (`after_hook_lost`);
/// each other failure (a throw, a time-out, the memory limit of its runtime) is `after_hook_failed`.
fn report(run: &AfterRun, result: &Result<String, CallError>) {
    let Err(error) = result else { return };
    match error {
        CallError::Recreated(_) | CallError::Abandoned => {
            lost(&run.collection, run.operation, run.seq, error.reason().unwrap_or("abandoned"));
        }
        CallError::Thrown { .. } | CallError::Timeout(_) | CallError::OutOfMemory | CallError::NeverEnds | CallError::LoadFailed(_) => {
            tracing::error!(
                collection = %run.collection,
                operation = run.operation.as_str(),
                seq = run.seq,
                outcome = error.outcome(),
                reason = error.reason().unwrap_or_default(),
                detail = %detail(error),
                "after_hook_failed: an after hook failed; it is not run again and the write stays"
            );
        }
    }
}

/// The text of a failure for the log: the message and the stack of a thrown value, the reason of a failed load.
fn detail(error: &CallError) -> String {
    match error {
        CallError::Thrown { message, stack, .. } if stack.is_empty() => message.clone(),
        CallError::Thrown { message, stack, .. } => format!("{message}\n{stack}"),
        CallError::NeverEnds => "the call awaits a promise that nothing resolves".to_string(),
        CallError::LoadFailed(reason) => format!("the load of the runtime failed: {reason}"),
        CallError::Timeout(_) | CallError::OutOfMemory | CallError::Recreated(_) | CallError::Abandoned => String::new(),
    }
}

/// The context of the run as JSON text: `record`, `old` (for an update), `user` and `seq` (spec 9.4); the engine adds
/// `db`.
fn input_text(run: &AfterRun) -> Result<String, serde_json::Error> {
    let mut context = Map::new();
    context.insert("record".to_string(), serde_json::to_value(&run.record)?);
    if run.operation == Operation::Update {
        context.insert("old".to_string(), run.old.as_ref().map_or(Ok(Value::Null), serde_json::to_value)?);
    }
    let user = run.origin.caller.as_ref().map_or(Value::Null, |user| json!({ "id": user.id.as_str(), "role": user.role }));
    context.insert("user".to_string(), user);
    context.insert("seq".to_string(), json!(run.seq));
    serde_json::to_string(&Value::Object(context))
}
