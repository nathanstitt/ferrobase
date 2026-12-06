//! A forced order in which the bundler finishes chosen modules, for the determinism tests (feature
//! `test-support`).
//!
//! Rolldown loads modules in parallel tasks. Each task sends its module to the loader when it is done,
//! and the loader handles the imports of each module in the order in which they arrive. So two runs of
//! one build can see the importers of a module in two orders. The output must not depend on that order.
//! A test proves it: it builds one app under several forced orders and compares the bytes.
//!
//! The order is forced in the `module_parsed` hook, the last step of a module task before the task sends
//! its module to the loader. The hook of the module at place `i` of the order waits until the modules
//! before it have passed the hook. On a current-thread runtime (`#[tokio::test]`) the order is exact:
//! a released task runs from the hook to its send with no wait, before any other task runs. The order
//! does not depend on time, and no hook sleeps.
//!
//! A wait never blocks the build for ever. A listed module can fail to load or not be part of the build;
//! then the modules after it in the order would wait for a turn that never comes. While a module waits,
//! a watch task checks after each turn of the scheduler whether a task other than the waiting ones is
//! alive. When none is, nothing can bring the missing module: the watch releases all the waiting modules
//! and records the stall. A suffix that matches a second module fails the build with both ids. The guard
//! gives each problem to the test ([`ForcedModuleOrder::take_problems`]), and its drop fails the test on
//! a problem that the test did not take.
use std::{
    borrow::Cow,
    cell::RefCell,
    sync::{Arc, Mutex, PoisonError},
};

use rolldown::plugin::{__inner::Pluginable, HookNoopReturn, HookUsage, Plugin, PluginContext};
use rolldown_common::{ModuleInfo, NormalModule};
use tokio::sync::watch;

/// The problems of the forced orders of one guard, as text.
type Problems = Arc<Mutex<Vec<String>>>;

thread_local! {
    static ORDER: RefCell<Option<(Vec<String>, Problems)>> = const { RefCell::new(None) };
}

fn push(problems: &Problems, text: String) {
    problems.lock().unwrap_or_else(PoisonError::into_inner).push(text);
}

/// While this guard lives, each build that starts on this thread finishes the modules whose ids end with
/// the given suffixes in the given order. The build must run as the runtime's main future (as in a
/// `#[tokio::test]`), with no other task alive, so that the watch can see a stall.
#[derive(Debug)]
#[must_use = "the order holds only while the guard lives"]
pub struct ForcedModuleOrder {
    problems: Problems,
}

/// Forces the order of `suffixes` for the builds on this thread until the guard drops. See [`ForcedModuleOrder`].
pub fn force_module_order(suffixes: &[&str]) -> ForcedModuleOrder {
    let problems = Problems::default();
    ORDER.with(|order| *order.borrow_mut() = Some((suffixes.iter().map(ToString::to_string).collect(), problems.clone())));
    ForcedModuleOrder { problems }
}

impl ForcedModuleOrder {
    /// The problems of the builds so far (a stall, a suffix that no module of a build had, a suffix that
    /// matched two modules). The drop of the guard does not see them again.
    pub fn take_problems(&self) -> Vec<String> {
        std::mem::take(&mut *self.problems.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Drop for ForcedModuleOrder {
    fn drop(&mut self) {
        ORDER.with(|order| *order.borrow_mut() = None);
        let problems = self.take_problems();
        assert!(std::thread::panicking() || problems.is_empty(), "the forced module order failed: {}", problems.join("; "));
    }
}

/// The plugin that forces the order of this thread, if a guard is alive. Each bundler run gets its own.
pub(crate) fn plugin() -> Option<Arc<Pluginable>> {
    let (order, problems) = ORDER.with(|order| order.borrow().clone())?;
    let seen = vec![None; order.len()];
    let (state, _) = watch::channel(State { next: 0, waiting: 0, watched: false, released: false, seen });
    Some(Arc::new(Pluginable::new(Gate { order, problems, state: Arc::new(state) })))
}

#[derive(Debug)]
struct State {
    /// The place of the order whose module may go now.
    next: usize,
    /// The number of modules that wait for their turn.
    waiting: usize,
    /// Whether the watch task runs.
    watched: bool,
    /// Whether a stall released the waits: then no module waits any more.
    released: bool,
    /// The id of the module of each place, when it came.
    seen: Vec<Option<String>>,
}

#[derive(Debug)]
struct Gate {
    order: Vec<String>,
    problems: Problems,
    state: Arc<watch::Sender<State>>,
}

/// Watches the waits of `state` until no module waits. When the only alive tasks are the waiting modules
/// and this one, it releases them and records the place that the order waited for.
///
/// It checks after each turn of the scheduler (`yield_now`), not after a time. A task that ends with an
/// error sends its message to the loader before it ends, and the loader runs (and starts the tasks of new
/// imports) before this task runs again, so a check never sees a loader with work left.
async fn watch_waits(state: Arc<watch::Sender<State>>, order: Vec<String>, problems: Problems) {
    let runtime = tokio::runtime::Handle::current();
    loop {
        tokio::task::yield_now().await;
        let mut stalled = None;
        let mut done = false;
        state.send_if_modified(|s| {
            if s.waiting == 0 {
                s.watched = false;
                done = true;
                return false;
            }
            if runtime.metrics().num_alive_tasks() == s.waiting + 1 {
                s.released = true;
                s.watched = false;
                stalled = Some(s.next);
                done = true;
                return true;
            }
            false
        });
        if let Some(next) = stalled {
            push(
                &problems,
                format!("the build stalled: no module that ends with {} came, so the modules after it went in no order", order[next]),
            );
        }
        if done {
            return;
        }
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        let missing: Vec<String> =
            self.order.iter().zip(&self.state.borrow().seen).filter(|(_, id)| id.is_none()).map(|(suffix, _)| suffix.clone()).collect();
        if !missing.is_empty() {
            push(&self.problems, format!("no module of the build ends with {}", missing.join(", ")));
        }
    }
}

impl Plugin for Gate {
    fn name(&self) -> Cow<'static, str> {
        "ferrobase:module-order".into()
    }

    async fn module_parsed(&self, _ctx: &PluginContext, info: Arc<ModuleInfo>, _module: &NormalModule) -> HookNoopReturn {
        let id = info.id.replace('\\', "/");
        let Some(place) = self.order.iter().position(|suffix| id.ends_with(suffix.as_str())) else { return Ok(()) };
        let mut first = None;
        let mut waits = false;
        let mut start_watch = false;
        self.state.send_modify(|s| {
            first.clone_from(&s.seen[place]);
            if first.is_none() {
                s.seen[place] = Some(id.clone());
                waits = !s.released;
                if waits {
                    s.waiting += 1;
                    start_watch = !s.watched;
                    s.watched = true;
                }
            }
        });
        // A second match would wait for a turn that has passed. A panic here would end the task with no
        // message to the loader, and the loader would wait for ever: so the build fails, with both ids.
        if let Some(first) = first {
            let text = format!("the suffix {} of the forced order matches two modules: {first} and {id}", self.order[place]);
            push(&self.problems, text.clone());
            anyhow::bail!(text);
        }
        if !waits {
            return Ok(());
        }
        if start_watch {
            tokio::spawn(watch_waits(self.state.clone(), self.order.clone(), self.problems.clone()));
        }
        let mut turn = self.state.subscribe();
        turn.wait_for(|s| s.released || s.next == place).await?;
        self.state.send_modify(|s| {
            s.waiting -= 1;
            if !s.released {
                s.next = place + 1;
            }
        });
        Ok(())
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::ModuleParsed
    }
}
