//! The state of one package instance (plan ruling 8; spec 7.4): `router()` makes it one time for each start. No `static`
//! holds any part of it.

use std::sync::Arc;

use ferrobase_data::{Clock, SystemClock};
use ferrobase_packages::rust_package::PackageContext;

use crate::locks::LockTable;
use crate::mapping::MappingCache;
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
    /// The gate of a MOVE: the check of the folders above its target and its write run under it (Task 9 fix round 1, M1).
    pub moves: tokio::sync::Mutex<()>,
    /// The gate of a MKCALENDAR: the second count of the calendar limit (P12) and the insert run under it, so two
    /// requests cannot both pass the limit (Task 3 fix round 1, S20).
    pub new_calendars: tokio::sync::Mutex<()>,
    /// The gate of an object write: the second UID check of a PUT, a COPY or a MOVE and its write run under it, so two
    /// writes of one UID at two hrefs cannot both pass (S22). The also step of a write cannot read a collection (the
    /// scope of the package), so the check cannot run in its transaction (the ruling of S20).
    pub objects: tokio::sync::Mutex<()>,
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
            moves: tokio::sync::Mutex::new(()),
            new_calendars: tokio::sync::Mutex::new(()),
            objects: tokio::sync::Mutex::new(()),
            cx: cx.clone(),
        }
    }
}
