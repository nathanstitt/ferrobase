//! The shared threads of the pool (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.1, 7.4 and 7.5): their
//! places, the route of a top-level call, and the end and the restart of a shared thread.
//!
//! A shared thread has `places` places: one call runtime each. The free places of a thread are its places less its
//! calls and less the runtimes that the engine kept aside on it. A call takes the thread with the fewest calls that has
//! a free place; a call that finds none waits on a `Notify` of the pool (an event, not a poll).
#[cfg(feature = "test-support")]
use std::collections::HashSet;
#[cfg(feature = "test-support")]
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ferrobase_data::Origin;

use crate::pool::{Shared, same_table};
use crate::{
    CallEnd, CallEvent, CallStart, CallTarget, LoadError, RawRegistration, RuntimeKind, RuntimeSettings, RuntimeThread, TimeoutOf,
};

/// The class of a call on the shared threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// An `after` hook run: at most `PoolSettings::after_calls` at one time.
    After,
    /// A job step: no cap here (the job runner has its permit).
    Job,
}

/// One top-level call for a shared thread.
#[derive(Debug, Clone)]
pub struct TopCall {
    /// The function of the call.
    pub target: CallTarget,
    /// The context object of the function, as JSON text.
    pub input: String,
    /// Where the call comes from.
    pub origin: Origin,
    /// The limit of the call, from its start.
    pub limit: Duration,
}

/// Why a top-level call failed.
#[derive(Debug, Clone, PartialEq)]
pub enum CallError {
    /// A thrown value.
    Thrown {
        /// The code of a `FerrobaseError`.
        code: Option<String>,
        /// The message of the thrown value.
        message: String,
        /// The stack of the thrown value; empty when it has none.
        stack: String,
    },
    /// A limit of time ended the call.
    Timeout(TimeoutOf),
    /// The call reached the memory limit of its own runtime.
    OutOfMemory,
    /// The promise of the call is pending, and nothing can resolve it.
    NeverEnds,
    /// The load of the runtime of the call failed; the text is the reason.
    LoadFailed(String),
    /// The thread of the call ended, and the runtime of the call with it; the text is the reason: `panic`,
    /// `thread_ended` or `thread_abandoned`.
    Recreated(&'static str),
    /// The call ran in a thread that was abandoned.
    Abandoned,
}

impl CallError {
    /// The `outcome` of the span: `error`, `timeout`, `out_of_memory`, `recreated` or `abandoned`.
    #[must_use]
    pub fn outcome(&self) -> &'static str {
        match self {
            CallError::Thrown { .. } | CallError::NeverEnds | CallError::LoadFailed(_) => "error",
            CallError::Timeout(_) => "timeout",
            CallError::OutOfMemory => "out_of_memory",
            CallError::Recreated(_) => "recreated",
            CallError::Abandoned => "abandoned",
        }
    }

    /// The `reason` of the span: `call`, `turn` or `load` for a time-out; the text of `Recreated`; else `None`.
    #[must_use]
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            CallError::Timeout(TimeoutOf::Call) => Some("call"),
            CallError::Timeout(TimeoutOf::Turn) => Some("turn"),
            CallError::Timeout(TimeoutOf::Load) => Some("load"),
            CallError::Recreated(reason) => Some(reason),
            CallError::Thrown { .. } | CallError::OutOfMemory | CallError::NeverEnds | CallError::LoadFailed(_) | CallError::Abandoned => {
                None
            }
        }
    }
}

/// The result of a call from its end.
fn result_of(end: CallEnd) -> Result<String, CallError> {
    match end {
        CallEnd::Done { result, .. } => Ok(result),
        CallEnd::Floating(inner) => result_of(*inner),
        CallEnd::Thrown { code, message, stack, .. } => Err(CallError::Thrown { code, message, stack }),
        CallEnd::OutOfMemory => Err(CallError::OutOfMemory),
        CallEnd::Timeout(of) => Err(CallError::Timeout(of)),
        CallEnd::NeverEnds => Err(CallError::NeverEnds),
        CallEnd::LoadFailed(reason) => Err(CallError::LoadFailed(reason)),
        CallEnd::Recreated(reason) => Err(CallError::Recreated(reason)),
    }
}

/// How a shared thread ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThreadEnd {
    /// The watchdog abandoned it while the call `running` ran.
    Abandoned { running: u64 },
}

/// One shared thread. The pool takes its `RuntimeThread` out when the thread ends or is abandoned, or at the drop of
/// the pool; a place that still has the `Arc` then finds no thread.
pub(crate) struct SharedThread {
    runtime: Mutex<Option<RuntimeThread>>,
    end: Mutex<Option<ThreadEnd>>,
}

impl SharedThread {
    fn new(runtime: RuntimeThread) -> SharedThread {
        SharedThread { runtime: Mutex::new(Some(runtime)), end: Mutex::new(None) }
    }

    /// The runtime thread, when the pool did not take it out.
    pub(crate) fn runtime(&self) -> MutexGuard<'_, Option<RuntimeThread>> {
        self.runtime.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn end(&self) -> Option<ThreadEnd> {
        *self.end.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The `RuntimeThread` taken out, for its drop.
    fn take(&self) -> Option<RuntimeThread> {
        self.runtime().take()
    }
}

/// One slot of a shared thread.
struct Slot {
    /// The thread; `None` when it ended and its restart did not succeed yet.
    thread: Option<Arc<SharedThread>>,
    /// The places of the slot that calls hold (also a call that did not start).
    calls: usize,
    /// True while a new thread starts in the slot.
    restarting: bool,
}

/// The state of the shared threads, behind its lock.
struct State {
    slots: Vec<Slot>,
    /// The callers of `place` that wait.
    waiting: usize,
    /// The calls that wait to start again, at the head: their thread ended before it started them.
    head: usize,
    /// The places that `after` runs hold.
    after: usize,
    /// True after the drop of the pool.
    closed: bool,
    /// The new threads of shared slots.
    recreations: u64,
    /// The threads that this pool abandoned (shared and write).
    abandoned: usize,
    /// The test server of the requests of the calls (feature `test-support`).
    #[cfg(feature = "test-support")]
    tests: TestRequests,
}

/// What the test server of the shared calls holds.
#[cfg(feature = "test-support")]
#[derive(Default)]
struct TestRequests {
    /// The text of each request, in order.
    seen: Vec<String>,
    /// The names of `__test.wait(name)` that the test opened.
    opened: HashSet<String>,
    /// The requests `wait:<name>` that wait for their gate: the name, the thread, the call and the request.
    pending: Vec<(String, Arc<SharedThread>, u64, u64)>,
}

/// What a new shared thread needs.
pub(crate) struct ThreadStart {
    pub(crate) settings: RuntimeSettings,
    pub(crate) kind: RuntimeKind,
}

/// The shared threads of a pool.
pub(crate) struct Threads {
    state: Mutex<State>,
    /// Wakes the callers of `place` that wait.
    changed: tokio::sync::Notify,
    /// The places of one thread.
    places: usize,
    /// The places that `after` runs take at most.
    after_calls: usize,
    /// How a new thread starts.
    start: ThreadStart,
}

/// The counts of the shared threads.
pub(crate) struct ThreadCounts {
    pub(crate) calls: usize,
    pub(crate) waiting: usize,
    pub(crate) recreations: u64,
    pub(crate) abandoned: usize,
}

impl Threads {
    pub(crate) fn new(threads: Vec<RuntimeThread>, places: usize, after_calls: usize, start: ThreadStart) -> Threads {
        let slots = threads
            .into_iter()
            .map(|thread| Slot { thread: Some(Arc::new(SharedThread::new(thread))), calls: 0, restarting: false })
            .collect();
        Threads {
            state: Mutex::new(State {
                slots,
                waiting: 0,
                head: 0,
                after: 0,
                closed: false,
                recreations: 0,
                abandoned: 0,
                #[cfg(feature = "test-support")]
                tests: TestRequests::default(),
            }),
            changed: tokio::sync::Notify::new(),
            places,
            after_calls,
            start,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn counts(&self) -> ThreadCounts {
        let state = self.state();
        ThreadCounts {
            calls: state.slots.iter().map(|slot| slot.calls).sum(),
            waiting: state.waiting + state.head,
            recreations: state.recreations,
            abandoned: state.abandoned,
        }
    }

    /// The slot and the thread of each slot that has one, for the watchdog.
    pub(crate) fn threads(&self) -> Vec<(usize, Arc<SharedThread>)> {
        self.state().slots.iter().enumerate().filter_map(|(slot, entry)| entry.thread.clone().map(|thread| (slot, thread))).collect()
    }

    /// Counts a thread that the watchdog abandoned (a write runtime or a shared thread).
    pub(crate) fn count_abandoned(&self) {
        self.state().abandoned += 1;
    }

    /// Closes the shared threads at the drop of the pool: each wait for a place ends, and each thread is given back for
    /// its drop.
    pub(crate) fn close(&self) -> Vec<RuntimeThread> {
        let threads: Vec<Arc<SharedThread>> = {
            let mut state = self.state();
            state.closed = true;
            state.slots.iter_mut().filter_map(|slot| slot.thread.take()).collect()
        };
        self.changed.notify_waiters();
        threads.iter().filter_map(|thread| thread.take()).collect()
    }

    /// The slot with a free place and the fewest calls, when the class is under its cap.
    fn choose(&self, state: &State, class: Class) -> Option<usize> {
        if class == Class::After && state.after >= self.after_calls {
            return None;
        }
        let mut best: Option<(usize, usize)> = None;
        for (index, slot) in state.slots.iter().enumerate() {
            let Some(thread) = &slot.thread else { continue };
            let kept = thread.runtime().as_ref().map_or(usize::MAX, RuntimeThread::kept);
            if slot.calls.saturating_add(kept) >= self.places {
                continue;
            }
            if best.is_none_or(|(_, calls)| slot.calls < calls) {
                best = Some((index, slot.calls));
            }
        }
        best.map(|(index, _)| index)
    }
}

/// One place on a shared thread: the right to one call runtime there. Dropping it frees the place.
pub struct Place {
    shared: Arc<Shared>,
    slot: usize,
    class: Class,
    thread: Arc<SharedThread>,
}

impl Drop for Place {
    fn drop(&mut self) {
        let threads = &self.shared.threads;
        {
            let mut state = threads.state();
            if let Some(slot) = state.slots.get_mut(self.slot) {
                slot.calls = slot.calls.saturating_sub(1);
            }
            if self.class == Class::After {
                state.after = state.after.saturating_sub(1);
            }
        }
        threads.changed.notify_waiters();
        self.shared.changes.bump();
    }
}

/// Counts a caller of `place` that waits, until its drop.
struct Waiting<'a> {
    shared: &'a Shared,
    head: bool,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        {
            let mut state = self.shared.threads.state();
            if self.head {
                state.head = state.head.saturating_sub(1);
            } else {
                state.waiting = state.waiting.saturating_sub(1);
            }
        }
        // A call at the head that took its place lets the others try again.
        self.shared.threads.changed.notify_waiters();
        self.shared.changes.bump();
    }
}

/// Cuts a call at its drop while it is armed: the future of `Place::run` was dropped before the end of the call.
struct CutOnDrop {
    thread: Arc<SharedThread>,
    call: u64,
    armed: bool,
}

impl Drop for CutOnDrop {
    fn drop(&mut self) {
        if self.armed
            && let Some(runtime) = self.thread.runtime().as_ref()
        {
            let _ = runtime.cut(self.call);
        }
    }
}

/// How one attempt of a call on a thread ended.
enum Attempt {
    Ended(Result<String, CallError>),
    /// The thread ended before it started the call: the call starts again on a thread that lives.
    NotStarted,
}

/// Waits for a place of `class`. A caller at the `head` (a call whose thread ended before it started) goes before each
/// other caller. At its first try, the caller starts a new thread in each slot whose thread ended. `None` when the pool
/// ends.
pub(crate) async fn place(shared: &Arc<Shared>, class: Class, head: bool) -> Option<Place> {
    let threads = &shared.threads;
    let mut waiting: Option<Waiting<'_>> = None;
    let mut first = true;
    loop {
        let notified = threads.changed.notified();
        let mut notified = std::pin::pin!(notified);
        notified.as_mut().enable();
        let restarts: Vec<usize> = {
            let mut state = threads.state();
            if state.closed {
                return None;
            }
            if (head || state.head == 0)
                && let Some(slot) = threads.choose(&state, class)
                && let Some(thread) = state.slots[slot].thread.clone()
            {
                state.slots[slot].calls += 1;
                if class == Class::After {
                    state.after += 1;
                }
                drop(state);
                drop(waiting);
                shared.changes.bump();
                return Some(Place { shared: shared.clone(), slot, class, thread });
            }
            if waiting.is_none() {
                if head {
                    state.head += 1;
                } else {
                    state.waiting += 1;
                }
            }
            if first {
                let empty: Vec<usize> =
                    (0..state.slots.len()).filter(|&slot| state.slots[slot].thread.is_none() && !state.slots[slot].restarting).collect();
                for slot in &empty {
                    state.slots[*slot].restarting = true;
                }
                empty
            } else {
                Vec::new()
            }
        };
        if waiting.is_none() {
            waiting = Some(Waiting { shared, head });
        }
        first = false;
        shared.changes.bump();
        for slot in restarts {
            restart(shared.clone(), slot, None);
        }
        notified.await;
    }
}

/// The thread of `slot` ended (`reason`): the pool takes it out of the slot, drops it on a helper thread, and starts
/// a new thread in the slot. A thread that is not in the slot any more is left.
pub(crate) fn thread_ended(shared: &Arc<Shared>, slot: usize, thread: &Arc<SharedThread>, reason: &'static str) {
    let calls = {
        let mut state = shared.threads.state();
        let here = state.slots.get(slot).and_then(|entry| entry.thread.as_ref()).is_some_and(|current| Arc::ptr_eq(current, thread));
        if !here || state.closed {
            return;
        }
        let entry = &mut state.slots[slot];
        entry.thread = None;
        entry.restarting = true;
        entry.calls
    };
    drop_later(shared, thread.take());
    restart(shared.clone(), slot, Some((reason, calls)));
}

/// The watchdog found the shared thread of `slot` stuck in a turn of the call `running`.
pub(crate) fn abandon(shared: &Arc<Shared>, slot: usize, thread: &Arc<SharedThread>, running: u64) {
    *thread.end.lock().unwrap_or_else(PoisonError::into_inner) = Some(ThreadEnd::Abandoned { running });
    shared.threads.count_abandoned();
    thread_ended(shared, slot, thread, "thread_abandoned");
}

/// Drops a runtime thread (or the last handle of one) on a helper thread: a drop waits for the end of the thread, at
/// most `THREAD_GRACE`, and then abandons it (with the log of the pool).
pub(crate) fn drop_later<T: Send + 'static>(shared: &Shared, thread: T) {
    let dispatch = shared.dispatch.clone();
    let spawned = std::thread::Builder::new().name("ferrobase-js-drop".to_string()).spawn(move || {
        tracing::dispatcher::with_default(&dispatch, || drop(thread));
    });
    if let Err(error) = spawned {
        tracing::error!("a helper thread for the drop of a runtime thread did not start; the runtime thread is left: {error}");
    }
}

/// Starts a new thread in the shared slot `slot` on a helper thread. On success the slot gets the thread, the restart
/// is counted, and `ended` (the reason and the calls of the thread before) is logged. On failure the slot stays empty:
/// the next call of `place` tries again.
fn restart(shared: Arc<Shared>, slot: usize, ended: Option<(&'static str, usize)>) {
    let dispatch = shared.dispatch.clone();
    let helper = shared.clone();
    let spawned = std::thread::Builder::new().name("ferrobase-js-restart".to_string()).spawn(move || {
        let shared = helper;
        tracing::dispatcher::with_default(&dispatch, || {
            let started = start_shared(&shared);
            let installed = {
                let mut state = shared.threads.state();
                let entry = &mut state.slots[slot];
                entry.restarting = false;
                match started {
                    Ok(thread) if !state.closed => {
                        thread.on_turn(shared.watch.clone());
                        state.slots[slot].thread = Some(Arc::new(SharedThread::new(thread)));
                        state.recreations += 1;
                        Ok(None)
                    }
                    Ok(thread) => Ok(Some(thread)),
                    Err(error) => Err(error),
                }
            };
            match installed {
                Ok(None) => {
                    let (reason, calls) = ended.unwrap_or(("thread_ended", 0));
                    tracing::warn!(
                        kind = "shared",
                        reason,
                        calls,
                        slot,
                        "runtime_recreated: a shared thread ended; a new thread loaded the bundle"
                    );
                }
                Ok(Some(thread)) => drop(thread),
                Err(error) => {
                    tracing::error!(
                        slot,
                        code = error.code(),
                        "runtime_start_failed: the new shared thread did not start; the next call tries again: {error}"
                    );
                }
            }
            shared.threads.changed.notify_waiters();
            shared.changes.bump();
            shared.watch.notify_one();
        });
    });
    if let Err(error) = spawned {
        tracing::error!(slot, "a helper thread for the restart of a shared thread did not start: {error}");
        shared.threads.state().slots[slot].restarting = false;
    }
}

/// Starts one shared thread; its table must be the table of the pool.
pub(crate) fn start_shared(shared: &Shared) -> Result<RuntimeThread, LoadError> {
    let (thread, raw): (RuntimeThread, Vec<RawRegistration>) =
        RuntimeThread::start_kind(&shared.bundle, &shared.threads.start.settings, shared.threads.start.kind, shared.timer.clone())?;
    if !same_table(&raw, &shared.table) {
        return Err(LoadError::RegistrationDiffers);
    }
    Ok(thread)
}

impl Place {
    /// Runs one call and gives its result as JSON text. A call that left work behind gives its own result. At the limit
    /// of the call, or when this future is dropped before the end, the call is cut (also while it waits and runs no JS).
    ///
    /// # Errors
    ///
    /// The call threw, ran out of time or memory, could never end, its load failed, or its thread ended
    /// (`CallError::Recreated`) or was abandoned while it ran (`CallError::Abandoned`).
    pub async fn run(mut self, call: TopCall) -> Result<String, CallError> {
        loop {
            match self.attempt(&call).await {
                Attempt::Ended(result) => return result,
                Attempt::NotStarted => {
                    let shared = self.shared.clone();
                    let class = self.class;
                    // The place on the ended thread is freed, and the call waits at the head for a thread that lives.
                    drop(self);
                    match place(&shared, class, true).await {
                        Some(next) => self = next,
                        None => return Err(CallError::Recreated("thread_ended")),
                    }
                }
            }
        }
    }

    async fn attempt(&self, call: &TopCall) -> Attempt {
        let shared = &self.shared;
        let id = shared.call_id();
        let (sender, receiver) = std::sync::mpsc::channel();
        let (forward, mut events) = tokio::sync::mpsc::unbounded_channel();
        // The events of the engine come on a std channel; a small thread moves them to the channel of this future.
        let bridged = std::thread::Builder::new().name("ferrobase-js-bridge".to_string()).stack_size(64 * 1024).spawn(move || {
            for event in receiver {
                if forward.send(event).is_err() {
                    break;
                }
            }
        });
        if let Err(error) = bridged {
            return Attempt::Ended(Err(CallError::LoadFailed(format!("the bridge of the events of a call did not start: {error}"))));
        }
        let start = CallStart {
            id,
            parent: None,
            target: call.target,
            input: call.input.clone(),
            origin: call.origin.clone(),
            deadline: shared.timer.now() + call.limit,
            events: sender,
        };
        let begun = match self.thread.runtime().as_ref() {
            Some(runtime) => runtime.begin(start).is_ok(),
            None => false,
        };
        if !begun {
            thread_ended(shared, self.slot, &self.thread, "thread_ended");
            return Attempt::NotStarted;
        }
        let mut guard = CutOnDrop { thread: self.thread.clone(), call: id, armed: true };
        let limit = tokio::time::sleep(call.limit);
        let mut limit = std::pin::pin!(limit);
        let mut started = false;
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(CallEvent::Started) => started = true,
                    Some(CallEvent::Request { request, text }) => self.serve(id, request, &text),
                    Some(CallEvent::Ended(end)) => {
                        guard.armed = false;
                        if let CallEnd::Recreated(reason) = end {
                            thread_ended(shared, self.slot, &self.thread, reason);
                        }
                        return Attempt::Ended(result_of(end));
                    }
                    None => {
                        guard.armed = false;
                        thread_ended(shared, self.slot, &self.thread, "thread_ended");
                        if !started {
                            return Attempt::NotStarted;
                        }
                        return Attempt::Ended(Err(match self.thread.end() {
                            Some(ThreadEnd::Abandoned { running }) if running == id => CallError::Abandoned,
                            Some(ThreadEnd::Abandoned { .. }) => CallError::Recreated("thread_abandoned"),
                            None => CallError::Recreated("thread_ended"),
                        }));
                    }
                },
                () = &mut limit => {
                    guard.armed = false;
                    if let Some(runtime) = self.thread.runtime().as_ref() {
                        let _ = runtime.cut(id);
                    }
                    return Attempt::Ended(Err(CallError::Timeout(TimeoutOf::Call)));
                }
            }
        }
    }

    /// Serves one request of the call `call`. The database primitive comes later (Task 13): in a build with the feature
    /// `test-support` the test server of the pool records it and answers `wait:<name>` when the test opened `name`;
    /// else the request gets `unavailable_here`.
    fn serve(&self, call: u64, request: u64, text: &str) {
        #[cfg(feature = "test-support")]
        {
            let answer_now = {
                let mut state = self.shared.threads.state();
                state.tests.seen.push(text.to_string());
                match text.strip_prefix("wait:") {
                    Some(name) if state.tests.opened.contains(name) => true,
                    Some(name) => {
                        state.tests.pending.push((name.to_string(), self.thread.clone(), call, request));
                        false
                    }
                    None => false,
                }
            };
            self.shared.changes.bump();
            if answer_now && let Some(runtime) = self.thread.runtime().as_ref() {
                let _ = runtime.answer(call, request, "null".to_string());
            }
        }
        #[cfg(not(feature = "test-support"))]
        {
            let _ = text;
            let reply = r#"{"error":{"code":"unavailable_here","message":"the database primitive of server code is not in this version yet","field":null,"reason":null}}"#;
            if let Some(runtime) = self.thread.runtime().as_ref() {
                let _ = runtime.answer(call, request, reply.to_string());
            }
        }
    }
}

/// The test functions of the shared threads (feature `test-support`).
#[cfg(feature = "test-support")]
impl Threads {
    /// Opens the gate `name`: each request `wait:<name>` gets its answer, now and later.
    pub(crate) fn open(&self, name: &str) {
        let pending: Vec<(Arc<SharedThread>, u64, u64)> = {
            let mut state = self.state();
            state.tests.opened.insert(name.to_string());
            let (open, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut state.tests.pending).into_iter().partition(|(of, ..)| of == name);
            state.tests.pending = rest;
            open.into_iter().map(|(_, thread, call, request)| (thread, call, request)).collect()
        };
        for (thread, call, request) in pending {
            if let Some(runtime) = thread.runtime().as_ref() {
                let _ = runtime.answer(call, request, "null".to_string());
            }
        }
    }

    /// The text of each request of the calls so far.
    pub(crate) fn seen(&self) -> Vec<String> {
        self.state().tests.seen.clone()
    }

    /// The places that calls hold on each thread.
    pub(crate) fn calls(&self) -> Vec<usize> {
        self.state().slots.iter().map(|slot| slot.calls).collect()
    }

    /// The gate `name` of `__test.block(name)` on the thread of the slot `slot`.
    pub(crate) fn gate(&self, slot: usize, name: &str) -> Option<Sender<()>> {
        let thread = self.state().slots.get(slot).and_then(|entry| entry.thread.clone())?;
        let runtime = thread.runtime();
        runtime.as_ref().map(|runtime| runtime.gate_for_tests(name))
    }
}
