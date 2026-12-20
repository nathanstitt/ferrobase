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
//! before it have passed the hook. The build runs on the current-thread runtime of [`runtime`], so the
//! order is exact: a released task runs from the hook to its send with no wait, before any other task
//! runs. The order does not depend on time, and no hook sleeps.
//!
//! A wait never blocks the build for ever. A listed module can fail to load or not be part of the build;
//! then the modules after it in the order would wait for a turn that never comes. The runtime of
//! [`runtime`] calls [`on_park`] when it is about to sleep: no task can run and its main future was not
//! woken. If then every alive task is a waiting module, no event can come: a task that waits for blocking
//! work (Rolldown reads files with `spawn_blocking`), I/O or a timer is alive and not waiting at the gate,
//! and the main future, during the module scan, waits only for the messages of the module tasks
//! (`rolldown` 1.3.2, `module_loader.rs:556`). So the stall is certain: the hook releases the waits and
//! records the stall. Else the park is an ordinary sleep. The hook counts both (see [`ParkSignal`]).
//!
//! A suffix that matches a second module fails the build with both ids. A build that starts with a
//! forced order on another runtime, or with another task alive, fails at its start. The guard gives each
//! problem to the test ([`ForcedModuleOrder::take_problems`]), and its drop fails the test on a problem
//! that the test did not take.
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    sync::{Arc, Condvar, Mutex, PoisonError, Weak},
};

use rolldown::plugin::{
    __inner::Pluginable, HookBuildStartArgs, HookNoopReturn, HookTransformArgs, HookTransformReturn, HookUsage, Plugin, PluginContext,
    SharedTransformPluginContext,
};
use rolldown_common::{ModuleInfo, NormalModule};
use tokio::{
    runtime::{Handle, Runtime, RuntimeFlavor},
    sync::watch,
};

/// The problems of the forced orders of one guard, as text.
type Problems = Arc<Mutex<Vec<String>>>;

thread_local! {
    static ORDER: RefCell<Option<Setup>> = const { RefCell::new(None) };
    /// Whether this thread made a runtime with [`runtime`].
    static PARK_HOOK: Cell<bool> = const { Cell::new(false) };
    /// The gates of the builds that run on this thread.
    static GATES: RefCell<Vec<Weak<Shared>>> = const { RefCell::new(Vec::new()) };
}

fn push(problems: &Problems, text: String) {
    problems.lock().unwrap_or_else(PoisonError::into_inner).push(text);
}

/// The runtime for a build with a forced order: current-thread, with I/O and timers, and with
/// [`on_park`] as its park hook. Run the build with its `block_on` on this thread.
///
/// # Panics
///
/// When the runtime cannot be made.
#[must_use]
pub fn runtime() -> Runtime {
    PARK_HOOK.with(|hook| hook.set(true));
    tokio::runtime::Builder::new_current_thread().enable_all().on_thread_park(on_park).build().expect("a current-thread runtime")
}

/// The park hook of [`runtime`]: the runtime is about to sleep. See the module documentation.
fn on_park() {
    let Ok(handle) = Handle::try_current() else { return };
    let gates: Vec<Arc<Shared>> = GATES.with(|gates| {
        let mut gates = gates.borrow_mut();
        gates.retain(|gate| gate.strong_count() > 0);
        gates.iter().filter_map(Weak::upgrade).collect()
    });
    let waiting: usize = gates.iter().map(|gate| gate.state.borrow().waiting).sum();
    if waiting == 0 {
        return;
    }
    let stalled = handle.metrics().num_alive_tasks() == waiting;
    for gate in gates.iter().filter(|gate| gate.state.borrow().waiting > 0) {
        if stalled {
            gate.release();
        }
        gate.parks.add();
    }
}

/// The parks of the runtime while a module waited at the gate (a stall included): a test can wait for
/// one, so that it acts while a listed module waits (for example, it ends a slow load).
#[derive(Debug, Clone, Default)]
pub struct ParkSignal(Arc<(Mutex<u64>, Condvar)>);

impl ParkSignal {
    fn add(&self) {
        let (count, changed) = &*self.0;
        *count.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        changed.notify_all();
    }

    /// The number of such parks so far.
    #[must_use]
    pub fn count(&self) -> u64 {
        *self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Blocks this thread until there was at least one such park. Call it from another thread than the
    /// runtime's.
    pub fn wait(&self) {
        let (count, changed) = &*self.0;
        let guard = count.lock().unwrap_or_else(PoisonError::into_inner);
        drop(changed.wait_while(guard, |count| *count == 0).unwrap_or_else(PoisonError::into_inner));
    }
}

/// A hold on the module whose id ends with a suffix: the gate's `transform` hook of that module waits in
/// a blocking thread (`spawn_blocking`) until [`Hold::release`]. A test makes a load that is slow off the
/// runtime thread with it, and ends it on an event of its own.
#[derive(Debug, Clone)]
pub struct Hold {
    suffix: String,
    released: Arc<(Mutex<bool>, Condvar)>,
}

impl Hold {
    /// Ends the hold: the held transform goes on.
    pub fn release(&self) {
        let (released, changed) = &*self.released;
        *released.lock().unwrap_or_else(PoisonError::into_inner) = true;
        changed.notify_all();
    }

    fn wait(&self) {
        let (released, changed) = &*self.released;
        let guard = released.lock().unwrap_or_else(PoisonError::into_inner);
        drop(changed.wait_while(guard, |released| !*released).unwrap_or_else(PoisonError::into_inner));
    }
}

/// While this guard lives, each build that starts on this thread finishes the modules whose ids end with
/// the given suffixes in the given order. The build must run on the runtime of [`runtime`].
#[derive(Debug)]
#[must_use = "the order holds only while the guard lives"]
pub struct ForcedModuleOrder {
    problems: Problems,
    parks: ParkSignal,
    holds: Holds,
}

/// The holds of one guard.
type Holds = Arc<Mutex<Vec<Hold>>>;

/// Forces the order of `suffixes` for the builds on this thread until the guard drops. See [`ForcedModuleOrder`].
pub fn force_module_order(suffixes: &[&str]) -> ForcedModuleOrder {
    let problems = Problems::default();
    let parks = ParkSignal::default();
    let holds = Holds::default();
    ORDER.with(|order| {
        let suffixes = suffixes.iter().map(ToString::to_string).collect();
        *order.borrow_mut() = Some(Setup { suffixes, problems: problems.clone(), parks: parks.clone(), holds: holds.clone() });
    });
    ForcedModuleOrder { problems, parks, holds }
}

/// What a guard gives to the gates of the builds on its thread.
#[derive(Debug, Clone)]
struct Setup {
    suffixes: Vec<String>,
    problems: Problems,
    parks: ParkSignal,
    holds: Holds,
}

impl ForcedModuleOrder {
    /// The problems of the builds so far (a stall, a suffix that no module of a build had, a suffix that
    /// matched two modules, a wrong runtime). The drop of the guard does not see them again.
    pub fn take_problems(&self) -> Vec<String> {
        std::mem::take(&mut *self.problems.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The parks of the runtime while a module waited.
    #[must_use]
    pub fn parks(&self) -> ParkSignal {
        self.parks.clone()
    }

    /// Holds the transform of the module whose id ends with `suffix` until the hold is released. See [`Hold`].
    #[must_use]
    pub fn hold(&self, suffix: &str) -> Hold {
        let hold = Hold { suffix: suffix.to_string(), released: Arc::default() };
        self.holds.lock().unwrap_or_else(PoisonError::into_inner).push(hold.clone());
        hold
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
/// On a runtime that is not the one of [`runtime`], or with a task alive at the start, the plugin fails
/// the build at its start: a stall could not be seen there, and a wait could block for ever.
pub(crate) fn plugin() -> Option<Arc<Pluginable>> {
    let Setup { suffixes: order, problems, parks, holds } = ORDER.with(|order| order.borrow().clone())?;
    let handle = Handle::current();
    let misuse = if handle.runtime_flavor() != RuntimeFlavor::CurrentThread || !PARK_HOOK.with(Cell::get) {
        Some("a build with a forced module order must run on the runtime of module_order::runtime()".to_string())
    } else {
        let alive = handle.metrics().num_alive_tasks();
        (alive != 0).then(|| format!("a build with a forced module order must start with no task alive, and {alive} are alive"))
    };
    let seen = vec![None; order.len()];
    let (state, _) = watch::channel(State { next: 0, waiting: 0, released: false, seen });
    let shared = Arc::new(Shared { order, problems, parks, state });
    GATES.with(|gates| gates.borrow_mut().push(Arc::downgrade(&shared)));
    Some(Arc::new(Pluginable::new(Gate { shared, misuse, holds })))
}

#[derive(Debug)]
struct State {
    /// The place of the order whose module may go now.
    next: usize,
    /// The number of modules that wait for their turn.
    waiting: usize,
    /// Whether a stall released the waits: then no module waits any more.
    released: bool,
    /// The id of the module of each place, when it came.
    seen: Vec<Option<String>>,
}

#[derive(Debug)]
struct Shared {
    order: Vec<String>,
    problems: Problems,
    parks: ParkSignal,
    state: watch::Sender<State>,
}

impl Shared {
    /// Releases all the waits and records the place that the order waited for.
    fn release(&self) {
        let mut next = 0;
        self.state.send_modify(|s| {
            s.released = true;
            next = s.next;
        });
        push(
            &self.problems,
            format!("the build stalled: no module that ends with {} came, so the modules after it went in no order", self.order[next]),
        );
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let missing: Vec<String> =
            self.order.iter().zip(&self.state.borrow().seen).filter(|(_, id)| id.is_none()).map(|(suffix, _)| suffix.clone()).collect();
        if !missing.is_empty() {
            push(&self.problems, format!("no module of the build ends with {}", missing.join(", ")));
        }
    }
}

#[derive(Debug)]
struct Gate {
    shared: Arc<Shared>,
    /// Why the build may not run with a forced order, when it may not.
    misuse: Option<String>,
    holds: Holds,
}

impl Plugin for Gate {
    fn name(&self) -> Cow<'static, str> {
        "ferrobase:module-order".into()
    }

    async fn build_start(&self, _ctx: &PluginContext, _args: &HookBuildStartArgs<'_>) -> HookNoopReturn {
        if let Some(misuse) = &self.misuse {
            // No module was loaded, and none is missing.
            self.shared.state.send_modify(|s| s.seen.iter_mut().for_each(|id| *id = Some(String::new())));
            push(&self.shared.problems, misuse.clone());
            anyhow::bail!(misuse.clone());
        }
        Ok(())
    }

    async fn transform(&self, _ctx: SharedTransformPluginContext, args: &HookTransformArgs<'_>) -> HookTransformReturn {
        let id = args.id.replace('\\', "/");
        let hold =
            self.holds.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|hold| id.ends_with(hold.suffix.as_str())).cloned();
        if let Some(hold) = hold {
            ferrobase_spawn::spawn_blocking(move || hold.wait()).await?;
        }
        Ok(None)
    }

    async fn module_parsed(&self, _ctx: &PluginContext, info: Arc<ModuleInfo>, _module: &NormalModule) -> HookNoopReturn {
        let shared = &self.shared;
        let id = info.id.replace('\\', "/");
        let Some(place) = shared.order.iter().position(|suffix| id.ends_with(suffix.as_str())) else { return Ok(()) };
        let mut first = None;
        let mut waits = false;
        shared.state.send_modify(|s| {
            first.clone_from(&s.seen[place]);
            if first.is_none() {
                s.seen[place] = Some(id.clone());
                waits = !s.released;
                if waits {
                    s.waiting += 1;
                }
            }
        });
        // A second match would wait for a turn that has passed. A panic here would end the task with no
        // message to the loader, and the loader would wait for ever: so the build fails, with both ids.
        if let Some(first) = first {
            let text = format!("the suffix {} of the forced order matches two modules: {first} and {id}", shared.order[place]);
            push(&shared.problems, text.clone());
            anyhow::bail!(text);
        }
        if !waits {
            return Ok(());
        }
        let mut turn = shared.state.subscribe();
        turn.wait_for(|s| s.released || s.next == place).await?;
        shared.state.send_modify(|s| {
            s.waiting -= 1;
            if !s.released {
                s.next = place + 1;
            }
        });
        Ok(())
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::BuildStart | HookUsage::Transform | HookUsage::ModuleParsed
    }
}
