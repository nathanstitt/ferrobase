//! The after-append triggers of the Rust packages (plan 2d-3, Task 17): a table that the service of the `yjs` functions
//! reads. The hub starts the delay for the entries of the packages that started, and the job runner calls their handlers.
//!
//! An entry is declared before the start of its package, so a job of it that the runner claims then waits for the start,
//! and is not an unknown job.
use std::{
    collections::BTreeMap,
    sync::{Arc, PoisonError, RwLock},
};

use ferrobase_data::yjs::{YjsTrigger, trigger_job_name};
use ferrobase_js::{NativeTrigger, NativeTriggerFailure, NativeTriggerRun};
use ferrobase_packages::package_yjs::{CheckedTrigger, RustTriggerCall, RustYjsHandler};
use ferrobase_packages::rust_package::PackageContext;
use tokio::sync::watch;

/// The package of the entry: it did not start yet, it runs, it does not start, it ran and stopped, or this process
/// starts no package.
#[derive(Clone)]
enum State {
    Pending,
    On(Arc<PackageContext>),
    Off,
    Stopped,
    NoStarts,
}

struct Entry {
    trigger: YjsTrigger,
    handler: RustYjsHandler,
    state: watch::Sender<State>,
}

/// By package and job name.
type Table = BTreeMap<(String, String), Entry>;

/// The triggers of the Rust packages of one backend. A clone shares the table.
#[derive(Clone, Default)]
pub struct RustYjsTriggers {
    table: Arc<RwLock<Table>>,
}

impl RustYjsTriggers {
    /// Adds the triggers of a package before its start. With `starts` false, this process starts no Rust package: a job
    /// of the trigger that the runner claims waits again with no attempt counted, so a later start of the package does
    /// not find it failed.
    pub fn declare(&self, triggers: Vec<CheckedTrigger>, starts: bool) {
        let mut table = self.table.write().unwrap_or_else(PoisonError::into_inner);
        for CheckedTrigger { package, collection, field, delay, handler } in triggers {
            let job = trigger_job_name(&collection, &field);
            let trigger = YjsTrigger { collection, field, delay };
            let (state, _) = watch::channel(if starts { State::Pending } else { State::NoStarts });
            table.insert((package.as_str().to_string(), job), Entry { trigger, handler, state });
        }
    }

    /// The package `name` started with the context `cx`: its triggers run now.
    pub fn install(&self, name: &str, cx: &Arc<PackageContext>) {
        self.set(name, &State::On(cx.clone()));
    }

    /// The package `name` does not start: a job of its trigger fails at once.
    pub fn off(&self, name: &str) {
        self.set(name, &State::Off);
    }

    /// The package `name` stopped. The entries drop their context. A job of its trigger that the runner claims during a
    /// stop fails and is tried again, so the next start does not find it failed.
    pub fn stopped(&self, name: &str) {
        self.set(name, &State::Stopped);
    }

    fn set(&self, name: &str, state: &State) {
        let table = self.table.read().unwrap_or_else(PoisonError::into_inner);
        for (_, entry) in table.iter().filter(|((package, _), _)| package == name) {
            entry.state.send_replace(state.clone());
        }
    }

    /// The triggers of the packages that started.
    pub(crate) fn triggers(&self) -> Vec<YjsTrigger> {
        let table = self.table.read().unwrap_or_else(PoisonError::into_inner);
        let on = table.values().filter(|entry| matches!(*entry.state.borrow(), State::On(_)));
        on.map(|entry| entry.trigger.clone()).collect()
    }

    /// The function of the job `name` of `package`, when the table has it.
    #[must_use]
    pub fn job(&self, package: &str, name: &str) -> Option<NativeTrigger> {
        let table = self.table.read().unwrap_or_else(PoisonError::into_inner);
        let entry = table.get(&(package.to_string(), name.to_string()))?;
        let (handler, state) = (entry.handler.clone(), entry.state.subscribe());
        Some(Box::new(move |run| Box::pin(run_handler(handler, state, run))))
    }
}

fn failure(code: &'static str, message: impl Into<String>) -> NativeTriggerFailure {
    NativeTriggerFailure { code, message: message.into(), permanent: false, uncounted: false }
}

/// Aborts the task when the wait for it ends first, at the call limit or at a stop.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Waits for the start of the package, then runs `handler` as a task under the call limit.
async fn run_handler(
    handler: RustYjsHandler,
    mut state: watch::Receiver<State>,
    run: NativeTriggerRun,
) -> Result<(), NativeTriggerFailure> {
    let inactive = || NativeTriggerFailure { permanent: true, ..failure("package_inactive", "the package of the trigger does not run") };
    let cx = match state.wait_for(|state| !matches!(state, State::Pending)).await.as_deref() {
        Ok(State::On(cx)) => cx.clone(),
        Ok(State::Stopped) => return Err(failure("package_inactive", "the package of the trigger stopped")),
        Ok(State::NoStarts) => {
            return Err(NativeTriggerFailure { uncounted: true, ..failure("package_inactive", "this process starts no package") });
        }
        _ => return Err(inactive()),
    };
    let NativeTriggerRun { target, seq, from_seq, run, limit } = run;
    // The task inherits the span of the run.
    let call = async move { handler(RustTriggerCall::new(cx, target, seq, from_seq, run)).await };
    let mut task = AbortOnDrop(ferrobase_spawn::spawn(call));
    match tokio::time::timeout(limit, &mut task.0).await {
        Ok(Ok(result)) => result.map_err(|error| failure(error.code, error.message)),
        Ok(Err(panic)) => Err(failure("server_error", format!("the handler of the trigger failed: {panic}"))),
        Err(_) => Err(failure("timeout", format!("the handler of the trigger ran longer than {limit:?}"))),
    }
}
