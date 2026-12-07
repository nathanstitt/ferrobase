//! The hooks factory for `Database::open`. The factory runs on the writer thread and cannot return an
//! error, so a runtime that fails to load becomes hooks that reject every write, and the message goes
//! to a slot that `serve` reads to stop before it is ready.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrobase_data::{CollectionName, Hooks, HooksFactory, Row, database::HookError};
use ferrobase_js::HookRuntime;

/// Written by the factory when the bundle fails to load.
pub type LoadFailure = Arc<Mutex<Option<String>>>;

struct FailedHooks(String);

impl FailedHooks {
    fn error(&self) -> HookError {
        HookError::Rejected(format!("the server code failed to load: {}", self.0))
    }
}

impl Hooks for FailedHooks {
    fn before_create(&mut self, _collection: &CollectionName, _row: Row) -> Result<Row, HookError> {
        Err(self.error())
    }

    fn before_update(&mut self, _collection: &CollectionName, _new: Row, _old: &Row) -> Result<Row, HookError> {
        Err(self.error())
    }
}

pub fn factory(bundle: String, limit: Duration) -> (HooksFactory, LoadFailure) {
    let failure: LoadFailure = Arc::default();
    let slot = failure.clone();
    let factory: HooksFactory = Box::new(move || match HookRuntime::new(&bundle, limit) {
        Ok(runtime) => Box::new(runtime) as Box<dyn Hooks>,
        Err(error) => {
            // Through anyhow, so that `{:#}` prints the whole source chain.
            let message = format!("{:#}", anyhow::Error::from(error));
            *slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(message.clone());
            Box::new(FailedHooks(message))
        }
    });
    (factory, failure)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notes() -> CollectionName {
        CollectionName::parse("notes/notes").unwrap()
    }

    #[test]
    fn a_bundle_that_fails_to_load_gives_hooks_that_reject_every_write_and_a_message() {
        let (factory, failure) = factory("throw new Error('boom at load')".into(), Duration::from_millis(100));
        let mut hooks = factory();
        let message = failure.lock().unwrap().clone().expect("the failure is reported");
        assert!(message.contains("boom at load"), "{message}");
        let Err(HookError::Rejected(text)) = hooks.before_create(&notes(), Row::new()) else { panic!("must reject") };
        assert!(text.starts_with("the server code failed to load: ") && text.contains("boom at load"), "{text}");
        assert!(matches!(hooks.before_update(&notes(), Row::new(), &Row::new()), Err(HookError::Rejected(_))));
    }

    #[test]
    fn a_good_bundle_reports_nothing() {
        let (factory, failure) = factory("globalThis.__ferrobaseHooks = {}".into(), Duration::from_millis(100));
        let _hooks = factory();
        assert!(failure.lock().unwrap().is_none());
    }
}
