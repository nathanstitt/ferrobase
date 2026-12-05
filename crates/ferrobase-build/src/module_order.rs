//! A forced order in which the bundler finishes chosen modules, for the determinism tests.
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
use std::{borrow::Cow, cell::RefCell, sync::Arc};

use rolldown::plugin::{__inner::Pluginable, HookNoopReturn, HookUsage, Plugin, PluginContext};
use rolldown_common::{ModuleInfo, NormalModule};

thread_local! {
    static ORDER: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// While this guard lives, each build that starts on this thread finishes the modules whose ids end with
/// the given suffixes in the given order. Every listed module must be part of the build, and no listed
/// module may be imported (directly or not) only through a module after it in the list: else the build
/// waits for ever.
#[derive(Debug)]
#[must_use = "the order holds only while the guard lives"]
pub struct ForcedModuleOrder(());

/// Forces the order of `suffixes` for the builds on this thread until the guard drops. See [`ForcedModuleOrder`].
pub fn force_module_order(suffixes: &[&str]) -> ForcedModuleOrder {
    ORDER.with(|order| *order.borrow_mut() = Some(suffixes.iter().map(ToString::to_string).collect()));
    ForcedModuleOrder(())
}

impl Drop for ForcedModuleOrder {
    fn drop(&mut self) {
        ORDER.with(|order| *order.borrow_mut() = None);
    }
}

/// The plugin that forces the order of this thread, if a guard is alive. Each bundler run gets its own.
pub(crate) fn plugin() -> Option<Arc<Pluginable>> {
    let order = ORDER.with(|order| order.borrow().clone())?;
    let (turn, _) = tokio::sync::watch::channel(0);
    Some(Arc::new(Pluginable::new(Gate { order, turn })))
}

#[derive(Debug)]
struct Gate {
    order: Vec<String>,
    turn: tokio::sync::watch::Sender<usize>,
}

impl Plugin for Gate {
    fn name(&self) -> Cow<'static, str> {
        "ferrobase:module-order".into()
    }

    async fn module_parsed(&self, _ctx: &PluginContext, info: Arc<ModuleInfo>, _module: &NormalModule) -> HookNoopReturn {
        let id = info.id.replace('\\', "/");
        if let Some(place) = self.order.iter().position(|suffix| id.ends_with(suffix.as_str())) {
            let mut turn = self.turn.subscribe();
            turn.wait_for(|current| *current == place).await?;
            self.turn.send_replace(place + 1);
        }
        Ok(())
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::ModuleParsed
    }
}
