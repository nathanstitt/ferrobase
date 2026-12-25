//! The state of one package instance (plan ruling 8; spec 7.4): `router()` makes it one time for each start. No `static`
//! holds any part of it.

use std::sync::Arc;

use ferrobase_data::{Clock, SystemClock};
use ferrobase_packages::rust_package::PackageContext;

use crate::DavError;
use crate::locks::LockTable;
use crate::mapping::MappingCache;
use crate::names::NameWrites;
use crate::resolve::blocking;
use crate::settings::DavSettings;
use crate::tree::Walks;

/// The settings, the lock table, the mapping cache, the clock, the walks below deleted folders and the context of the
/// package.
pub struct DavState {
    /// The settings of the start.
    pub settings: DavSettings,
    /// The locks of this instance.
    pub locks: LockTable,
    /// The checked mapping of the current pool generation.
    pub mapping: MappingCache,
    /// The clock of the lock times and of `_dav_props.updated_at`.
    pub clock: Arc<dyn Clock>,
    /// The tasks of the walks below deleted folders; the stop of the package ends them.
    pub walks: Walks,
    /// The tasks that keep the names of listings (`crate::names`); the stop of the package ends them.
    pub names: NameWrites,
    /// The gate of a MOVE: the check of the folders above its target and its write run under it (Task 9 fix round 1, M1).
    pub moves: Gate,
    /// The gate of a MKCALENDAR: the second count of the calendar limit (P12) and the insert run under it, so two
    /// requests cannot both pass the limit (Task 3 fix round 1, S20).
    pub new_calendars: Gate,
    /// The gate of an object write: the second UID check of a PUT, a COPY or a MOVE and its write run under it, so two
    /// writes of one UID at two hrefs cannot both pass (S22). The also step of a write cannot read a collection (the
    /// scope of the package), so the check cannot run in its transaction (the ruling of S20).
    pub objects: Gate,
    /// The context that the binary gave the package.
    pub cx: Arc<PackageContext>,
}

impl DavState {
    /// The state of a start of the package on `cx`, with the system clock.
    #[must_use]
    pub fn new(cx: &Arc<PackageContext>) -> DavState {
        let settings = DavSettings::from_context(cx);
        let locks = LockTable::new(settings.max_locks, settings.lock_max_duration).with_per_user(settings.max_locks_per_user);
        DavState {
            settings,
            locks,
            mapping: MappingCache::default(),
            clock: Arc::new(SystemClock),
            walks: Walks::default(),
            names: NameWrites::default(),
            moves: Gate::default(),
            new_calendars: Gate::default(),
            objects: Gate::default(),
            cx: cx.clone(),
        }
    }
}

/// A gate of this instance: one request at a time holds it, from a check to the end of the write that the check
/// allows. The write runs in a blocking task that owns the guard ([`GateGuard::run`]): when the client goes away and
/// the request future drops, the gate stays held until the write ends (Task 5 fix round 1).
#[derive(Debug, Default, Clone)]
pub struct Gate(Arc<tokio::sync::Mutex<()>>);

/// The hold of a [`Gate`].
#[derive(Debug)]
pub struct GateGuard {
    _held: tokio::sync::OwnedMutexGuard<()>,
}

impl Gate {
    /// Waits for the gate and holds it.
    pub async fn enter(&self) -> GateGuard {
        GateGuard { _held: self.0.clone().lock_owned().await }
    }
}

impl GateGuard {
    /// Runs `work` in a blocking task that owns this hold: the gate opens when `work` ends, also when the caller's future
    /// drops before that.
    ///
    /// # Errors
    /// The error of `work`; 500 for a panic of `work`.
    pub async fn run<T: Send + 'static>(self, work: impl FnOnce() -> Result<T, DavError> + Send + 'static) -> Result<T, DavError> {
        blocking(move || {
            let _held = self;
            work()
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Task 5 fix round 1 (S20, S22): the future of a gated write drops after the write started (the client went away).
    /// The gate stays held until the write ends, so a second write waits for it.
    #[tokio::test]
    async fn the_gate_stays_held_until_the_write_ends() {
        let gate = Gate::default();
        let (started, has_started) = tokio::sync::oneshot::channel::<()>();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let held = gate.clone();
        let request = ferrobase_spawn::spawn(async move {
            let guard = held.enter().await;
            guard
                .run(move || {
                    let _ = started.send(());
                    let _ = wait.recv();
                    Ok(())
                })
                .await
        });
        assert!(has_started.await.is_ok(), "the write started");
        request.abort();
        assert!(request.await.is_err(), "the request future is gone");
        assert!(gate.0.try_lock().is_err(), "the gate is held while the write runs");
        assert!(go.send(()).is_ok());
        drop(gate.enter().await);
    }
}
