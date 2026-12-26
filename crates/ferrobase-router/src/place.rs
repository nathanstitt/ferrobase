//! The placement of each org in a shard (plan 9-2, rulings 8, 9 and 52): the router's table of the shards that it
//! started and of the orgs that each holds.
//!
//! The shard key is `(app, binary)`: the canonical path of the app directory of the org (`app_dirs[row.app]`), and the
//! SHA-256 of the binary of the org (`orgs.binary`, a file of `bin/`, plan 9-3 ruling 29), or of the `ferrobase` binary
//! that the router read at its start when the org has none. An org of a shared plan goes to the shard of its key with
//! the fewest orgs below its cap whose `shard.memoryMb` still holds the org (each org counts the MiB of its plan, with
//! the plan's idle runtimes); when none has room, a new shard starts (one start at a time for each key). An
//! org of a plan that does not share gets a shard of its own (cap 1). The decision is made at each open and is never
//! stored (ruling 9).
//!
//! The table holds an org from its placement to the end of its close: a shard holds the org until the router knows
//! that it does not (checklist 4), so an org is never placed in a second shard while one holds it. After `open_failed`
//! the shard is excluded for that org until the shard ends; after [`FAILURES`] failed opens of an org in
//! [`FAILURE_WINDOW`] the org backs off ([`BACK_OFF_FIRST`], doubled for each further failure, at most
//! [`BACK_OFF_MOST`]) and starts no shard (checklist 33).
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use ferrobase_sync::time::Timer;

use crate::{
    binaries::BinaryHash,
    settings::{PlanSettings, RouterSettings, ShardsSettings},
    store::OrgRow,
    supervise::{ShardHandle, ShardKey, Shards, SuperviseError},
};

/// The count of failed opens of one org in [`FAILURE_WINDOW`] after which the org backs off (ruling 8).
pub const FAILURES: usize = 3;

/// The window in which the failed opens of one org count.
pub const FAILURE_WINDOW: Duration = Duration::from_secs(600);

/// The first back-off of an org after [`FAILURES`] failed opens.
pub const BACK_OFF_FIRST: Duration = Duration::from_secs(1);

/// The longest back-off of an org.
pub const BACK_OFF_MOST: Duration = Duration::from_secs(60);

/// An error of a placement.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlaceError {
    /// The org, or the key of its shard, backs off after failures.
    #[error("the org backs off after failed opens; the next try is in {retry_after:?}")]
    BackOff {
        /// The time to the end of the back-off.
        retry_after: Duration,
    },
    /// No shard can start (`shards.max` shards run), and each shard with room is excluded for this org.
    #[error("each shard with room is excluded for this org, and no other shard can start")]
    Excluded,
    /// A new shard did not start.
    #[error("a shard did not start: {0}")]
    StartFailed(String),
    /// Each slot of the uid range is taken.
    #[error("no slot of the uid range is free")]
    NoSlot,
    /// The org names an app that `router.toml` does not have, or whose directory has no canonical path.
    #[error("the app {0} of the org has no directory")]
    UnknownApp(String),
    /// A shard holds the org already: the caller must close it there first.
    #[error("the shard {0} holds the org")]
    Held(String),
    /// The named shard of a move does not run, drains, or has no room for the org (9-3 ruling 24 (d)).
    #[error("the shard {0} does not run, drains, or has no room for the org")]
    NamedShard(String),
}

/// Which shards an open may use (9-3 ruling 24 (d)). A shard that drains is never used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShardChoice {
    /// Each shard of the key of the org.
    Any,
    /// Each shard of the key of the org but the shard of this generation (the source of a move); a new shard can start.
    Except(u64),
    /// Only the running shard with this name; no new shard starts.
    Named(String),
}

impl ShardChoice {
    /// True when the shard `placed` of `generation` is one of this choice.
    fn takes(&self, generation: u64, placed: &Placed) -> bool {
        match self {
            ShardChoice::Any => true,
            ShardChoice::Except(source) => generation != *source,
            ShardChoice::Named(name) => placed.handle.name == *name,
        }
    }
}

/// The 32 bytes of the lower hex SHA-256 `hex` (as `privileged::sha256_file` gives it), or `None` for another text.
#[must_use]
pub fn binary_key(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut key = [0u8; 32];
    for (byte, pair) in key.iter_mut().zip(hex.as_bytes().chunks(2)) {
        let text = std::str::from_utf8(pair).ok()?;
        *byte = u8::from_str_radix(text, 16).ok()?;
    }
    Some(key)
}

/// The hook that [`Placement`] calls at the end of a shard: the handle, and each org that the shard still held then.
/// The hook gives each such org back to the router (under the org's own lock) and then calls [`Placement::release`].
pub type EndHook = Arc<dyn Fn(ShardHandle, Vec<String>) + Send + Sync>;

/// A shard of the table.
#[derive(Debug)]
struct Placed {
    handle: ShardHandle,
    shared: bool,
    /// For a shard of a plan that does not share: the org that it is for. Only that org opens there again.
    solo_for: Option<String>,
    /// The orgs that the shard holds or opens now.
    orgs: BTreeSet<String>,
    /// The memory that each org of `orgs` counts in the shard, in MiB (`ShardsSettings::plan_org_memory_mb`).
    org_mb: BTreeMap<String, u64>,
    /// True after a `shard_full` or `memory_full` answer, until an org leaves the shard.
    full: bool,
    /// True when the shard ended or ends: no org goes there, and the entry goes when it holds no org.
    ending: bool,
    /// True while `shard drain` moves its orgs away (9-3 ruling 26): no new org goes there.
    draining: bool,
}

impl Placed {
    /// True when this shard can take the org `slug`, which counts `need_mb`, of the key `key` of a plan that shares or
    /// not (`shared`): it runs (no end began, it does not drain), it has the key, it is of the same kind (for a plan that
    /// does not share, the shard of this org), and it has room ([`Placed::has_room`]). The one rule of
    /// [`Placement::pick`] and [`Placement::fits`].
    fn takes_org(&self, key: &ShardKey, slug: &str, shared: bool, need_mb: u64, shard_memory_mb: u64) -> bool {
        self.shared == shared
            && (shared || self.solo_for.as_deref() == Some(slug))
            && self.handle.key == *key
            && !self.ending
            && !self.draining
            && !self.handle.has_ended()
            && !self.full
            && self.has_room(need_mb, shard_memory_mb)
    }

    /// True when the shard can take one more org that counts `need_mb`: it holds fewer than its cap, and for a shared
    /// shard its orgs and the new one fit in `shard_memory_mb`, as the shard counts them at the open.
    fn has_room(&self, need_mb: u64, shard_memory_mb: u64) -> bool {
        let used = self.org_mb.values().fold(0_u64, |sum, mb| sum.saturating_add(*mb));
        self.orgs.len() < self.handle.cap && (!self.shared || used.saturating_add(need_mb) <= shard_memory_mb)
    }

    /// The shard holds `slug`, which counts `need_mb`.
    fn hold(&mut self, slug: &str, need_mb: u64) {
        self.orgs.insert(slug.to_string());
        self.org_mb.insert(slug.to_string(), need_mb);
    }
}

/// One shard of the table as `shard list` shows it (R-11-2).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardView {
    /// The shard name: `shard-<12 hex of the key>-<n>`.
    pub name: String,
    /// The app directory of its key (canonical), as text.
    pub app: String,
    /// The SHA-256 of the binary of its key, in lower hex.
    pub binary: String,
    /// Its generation.
    pub generation: u64,
    /// Its pid.
    pub pid: u32,
    /// Its slot of the uid range (`Helper` mode), else none.
    pub slot: Option<u32>,
    /// True for a shard of a shared plan.
    pub shared: bool,
    /// `shard.maxOrgs`.
    pub cap: usize,
    /// The orgs that it holds or opens now.
    pub orgs: BTreeSet<String>,
    /// True when it holds `cap` orgs, or after a `shard_full` or `memory_full` answer until an org leaves it: the view sets
    /// it to `full || orgs >= cap`, and it does not count the memory room of the shard (an org of a larger plan can still
    /// find no room in a shard that is not `full`).
    pub full: bool,
    /// True when it ended or ends: no org goes there.
    pub ending: bool,
    /// True while `shard drain` moves its orgs away: no new org goes there.
    pub draining: bool,
}

/// The table of the placement.
#[derive(Debug, Default)]
struct State {
    /// The live shards, by generation (a name can come again; a generation does not).
    live: BTreeMap<u64, Placed>,
    /// The shards (by generation) that each org may not use: an open there gave `open_failed`.
    excluded: HashMap<String, BTreeSet<u64>>,
    /// The times of the failed opens of each org in the window.
    failures: HashMap<String, Vec<i64>>,
    /// The end of the back-off of each org.
    back_off: HashMap<String, i64>,
}

/// What the placement shares.
struct Inner {
    shards: Shards,
    timer: Arc<dyn Timer>,
    cap: usize,
    /// The sizes of the shards: the memory of an org of a plan, and `shard.memoryMb`.
    sizes: ShardsSettings,
    binary: [u8; 32],
    /// The canonical path of each app directory, by app name.
    apps: BTreeMap<String, PathBuf>,
    state: Mutex<State>,
    /// The lock of the start of each key: one start at a time for each key (ruling 8).
    starts: Mutex<HashMap<ShardKey, Arc<tokio::sync::Mutex<()>>>>,
    /// The hook of the end of a shard.
    on_end: Mutex<Option<EndHook>>,
    /// Woken when a shard leaves the table.
    removed: tokio::sync::Notify,
}

impl State {
    /// The shard `generation` no longer holds `slug`. An ending shard that holds no org leaves the table.
    fn drop_org(&mut self, slug: &str, generation: u64) {
        let Some(placed) = self.live.get_mut(&generation) else { return };
        placed.orgs.remove(slug);
        placed.org_mb.remove(slug);
        if placed.ending && placed.orgs.is_empty() {
            self.live.remove(&generation);
            for excluded in self.excluded.values_mut() {
                excluded.remove(&generation);
            }
            self.excluded.retain(|_, excluded| !excluded.is_empty());
        }
    }
}

/// The placement of the orgs of a router. A clone shares it.
#[derive(Clone)]
pub struct Placement {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Placement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Placement").field("apps", &self.inner.apps).finish_non_exhaustive()
    }
}

/// The lock of a table: a panic of another holder does not stop the router.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The time on `timer` plus `length`, in ms.
fn after(timer: &dyn Timer, length: Duration) -> i64 {
    timer.now_ms().saturating_add(i64::try_from(length.as_millis()).unwrap_or(i64::MAX))
}

impl Placement {
    /// The placement over `shards`, with the apps of `settings` and the SHA-256 `binary` of the `ferrobase` binary.
    /// Each app directory is made canonical here; an app whose directory has no canonical path is not placed
    /// ([`PlaceError::UnknownApp`] at its first open, with one `error` line now).
    #[must_use]
    pub fn new(settings: &RouterSettings, shards: Shards, binary: [u8; 32], timer: Arc<dyn Timer>) -> Placement {
        let mut apps = BTreeMap::new();
        for (name, dir) in &settings.app_dirs {
            match std::fs::canonicalize(dir) {
                Ok(canonical) => {
                    apps.insert(name.clone(), canonical);
                }
                Err(error) => {
                    tracing::error!(app = %name, dir = %dir.display(), error = %error, "the directory of an app has no canonical path; its orgs do not open");
                }
            }
        }
        let inner = Inner {
            shards,
            timer,
            cap: settings.shards.cap,
            sizes: settings.shards.clone(),
            binary,
            apps,
            state: Mutex::new(State::default()),
            starts: Mutex::new(HashMap::new()),
            on_end: Mutex::new(None),
            removed: tokio::sync::Notify::new(),
        };
        Placement { inner: Arc::new(inner) }
    }

    /// Each shard of the table that runs (its end did not begin), with the orgs that it holds, by generation.
    #[must_use]
    pub fn running(&self) -> Vec<(ShardHandle, BTreeSet<String>)> {
        lock(&self.inner.state)
            .live
            .values()
            .filter(|placed| !placed.ending && !placed.handle.has_ended())
            .map(|placed| (placed.handle.clone(), placed.orgs.clone()))
            .collect()
    }

    /// Each shard of the table, with its orgs, by generation, for `shard list` (R-11-2): also a shard whose end began
    /// and that still holds orgs.
    #[must_use]
    pub fn list(&self) -> Vec<ShardView> {
        lock(&self.inner.state)
            .live
            .values()
            .map(|placed| ShardView {
                name: placed.handle.name.clone(),
                app: placed.handle.key.app.to_string_lossy().into_owned(),
                binary: placed.handle.key.binary.iter().map(|byte| format!("{byte:02x}")).collect(),
                generation: placed.handle.generation,
                pid: placed.handle.pid,
                slot: placed.handle.slot.map(|slot| slot.0),
                shared: placed.shared,
                cap: placed.handle.cap,
                orgs: placed.orgs.clone(),
                full: placed.full || placed.orgs.len() >= placed.handle.cap,
                ending: placed.ending || placed.handle.has_ended(),
                draining: placed.draining,
            })
            .collect()
    }

    /// Marks the running shard `name` as draining (9-3 ruling 26): from now on no org goes there. Gives its handle and
    /// the orgs that it holds now; `None` when no running shard has the name.
    #[must_use]
    pub fn drain(&self, name: &str) -> Option<(ShardHandle, BTreeSet<String>)> {
        let mut state = lock(&self.inner.state);
        let placed = state.live.values_mut().find(|placed| placed.handle.name == name && !placed.ending && !placed.handle.has_ended())?;
        placed.draining = true;
        Some((placed.handle.clone(), placed.orgs.clone()))
    }

    /// True when a shard named `name` runs and does not drain: the named target of a move.
    #[must_use]
    pub fn runs(&self, name: &str) -> bool {
        self.named(name, |_| true)
    }

    /// True when the running shard `name` (not ending, not draining) can take the org `row` of the plan `plan`: the key
    /// of the org, a shard of the same kind (for a plan that does not share, the shard of this org), and room by its cap
    /// and its memory (9-3 ruling 24 (d)). The open checks it again in [`Placement::shard_for_in`].
    #[must_use]
    pub fn fits(&self, name: &str, row: &OrgRow, plan: &PlanSettings) -> bool {
        let Ok(key) = self.key_of(row) else { return false };
        let need_mb = self.inner.sizes.plan_org_memory_mb(plan);
        let shard_memory_mb = self.inner.sizes.shard_memory_mb();
        self.named(name, |placed| placed.takes_org(&key, &row.slug, plan.shared, need_mb, shard_memory_mb))
    }

    /// True when the running shard `name` (not ending, not draining) passes `check`.
    fn named(&self, name: &str, check: impl Fn(&Placed) -> bool) -> bool {
        lock(&self.inner.state)
            .live
            .values()
            .any(|placed| placed.handle.name == name && !placed.ending && !placed.draining && !placed.handle.has_ended() && check(placed))
    }

    /// The shard `generation` when it runs and holds no org: it leaves the table, so no org goes there again, and the
    /// caller stops it (the stop of an empty shard, ruling 15). `None` when an org came first.
    #[must_use]
    pub fn take_empty(&self, generation: u64) -> Option<ShardHandle> {
        let placed = {
            let mut state = lock(&self.inner.state);
            let empty = state.live.get(&generation).is_some_and(|placed| !placed.ending && placed.orgs.is_empty());
            if !empty {
                return None;
            }
            let placed = state.live.remove(&generation)?;
            for excluded in state.excluded.values_mut() {
                excluded.remove(&generation);
            }
            state.excluded.retain(|_, excluded| !excluded.is_empty());
            placed
        };
        self.inner.removed.notify_waiters();
        Some(placed.handle)
    }

    /// The orgs that the shards of the table hold.
    #[must_use]
    pub fn held(&self) -> BTreeSet<String> {
        lock(&self.inner.state).live.values().flat_map(|placed| placed.orgs.iter().cloned()).collect()
    }

    /// Ends when the table holds no shard: each shard ended, and each org that one held was released (the stop of the
    /// router, ruling 19).
    pub async fn wait_empty(&self) {
        loop {
            let removed = self.inner.removed.notified();
            tokio::pin!(removed);
            removed.as_mut().enable();
            if lock(&self.inner.state).live.is_empty() {
                return;
            }
            removed.await;
        }
    }

    /// Sets the hook of the end of a shard (the lifecycle sets it once).
    pub fn on_shard_end(&self, hook: EndHook) {
        *lock(&self.inner.on_end) = Some(hook);
    }

    /// The time left of the back-off of `slug`, when it backs off now.
    #[must_use]
    pub fn backing_off(&self, slug: &str) -> Option<Duration> {
        let now = self.inner.timer.now_ms();
        let until = lock(&self.inner.state).back_off.get(slug).copied().filter(|until| *until > now)?;
        Some(Duration::from_millis(u64::try_from(until.saturating_sub(now)).unwrap_or(0)))
    }

    /// The shard key of the org `row` (ruling 44): its app, and its binary (`orgs.binary`, 9-3 ruling 29) or the default
    /// binary.
    ///
    /// # Errors
    ///
    /// [`PlaceError::UnknownApp`].
    pub fn key_of(&self, row: &OrgRow) -> Result<ShardKey, PlaceError> {
        let app = self.inner.apps.get(&row.app).ok_or_else(|| PlaceError::UnknownApp(row.app.clone()))?;
        let binary = row.binary.as_deref().and_then(binary_key).unwrap_or(self.inner.binary);
        Ok(ShardKey { app: app.clone(), binary })
    }

    /// The shard for the org `row` of the plan `plan` (ruling 8): the shared shard of its key with the fewest orgs below
    /// the cap, or a new shard. From this call on the shard holds the org in the table, until [`Placement::release`],
    /// [`Placement::full`] or [`Placement::open_failed`] (or the end of the shard).
    ///
    /// # Errors
    ///
    /// A [`PlaceError`]; then the table does not hold the org.
    pub async fn shard_for(&self, row: &OrgRow, plan: &PlanSettings) -> Result<ShardHandle, PlaceError> {
        self.shard_for_in(row, plan, &ShardChoice::Any).await
    }

    /// [`Placement::shard_for`] with only the shards of `choice` (9-3 ruling 24 (d)): a move excludes its source, or
    /// names its target. A [`ShardChoice::Named`] shard that has no room is [`PlaceError::NamedShard`]; no shard starts
    /// for it.
    ///
    /// # Errors
    ///
    /// A [`PlaceError`]; then the table does not hold the org.
    pub async fn shard_for_in(&self, row: &OrgRow, plan: &PlanSettings, choice: &ShardChoice) -> Result<ShardHandle, PlaceError> {
        let slug = row.slug.as_str();
        if let Some(retry_after) = self.backing_off(slug) {
            return Err(PlaceError::BackOff { retry_after });
        }
        if let Some(holder) = self.holder(slug) {
            return Err(PlaceError::Held(holder.name));
        }
        let key = self.key_of(row)?;
        // The org counts its plan's idle runtimes, as the shard counts them at the open: a shard that is full for that
        // size does not get the org (no `memory_full` later).
        let need_mb = self.inner.sizes.plan_org_memory_mb(plan);
        if let Some(handle) = self.pick(&key, slug, plan.shared, need_mb, choice) {
            return Ok(handle);
        }
        if let ShardChoice::Named(name) = choice {
            return Err(PlaceError::NamedShard(name.clone()));
        }
        let start = {
            let mut starts = lock(&self.inner.starts);
            Arc::clone(starts.entry(key.clone()).or_default())
        };
        let _start = start.lock().await;
        // A start of the same key that ended while this one waited can have made room.
        if let Some(handle) = self.pick(&key, slug, plan.shared, need_mb, choice) {
            return Ok(handle);
        }
        let cap = if plan.shared { self.inner.cap } else { 1 };
        // A key of another binary than the default one starts `bin/ferrobase-<hex>` (9-3 ruling 29).
        let file = (key.binary != self.inner.binary).then(|| BinaryHash::of_bytes(&key.binary));
        let handle = match self.inner.shards.start_with(&key, cap, file).await {
            Ok(handle) => handle,
            Err(error) => return Err(self.start_error(&key, slug, need_mb, error)),
        };
        {
            let mut state = lock(&self.inner.state);
            let placed = Placed {
                handle: handle.clone(),
                shared: plan.shared,
                solo_for: (!plan.shared).then(|| slug.to_string()),
                orgs: BTreeSet::from([slug.to_string()]),
                org_mb: BTreeMap::from([(slug.to_string(), need_mb)]),
                full: false,
                ending: false,
                draining: false,
            };
            state.live.insert(handle.generation, placed);
        }
        let placement = self.clone();
        let watched = handle.clone();
        ferrobase_spawn::spawn(async move {
            watched.ended().await;
            placement.shard_ended(watched.generation);
        });
        Ok(handle)
    }

    /// The live shard of `key` for `slug` with room and the fewest orgs, which then holds `slug`: for a plan that
    /// shares (`shared`), a shared shard; else the empty shard of its own that `slug` had before (M1). A shard whose end
    /// began is never picked (checklist 8), nor a shard that drains or that `choice` does not take. The org counts
    /// `need_mb` in the room of the shard.
    fn pick(&self, key: &ShardKey, slug: &str, shared: bool, need_mb: u64, choice: &ShardChoice) -> Option<ShardHandle> {
        let shard_memory_mb = self.inner.sizes.shard_memory_mb();
        let mut state = lock(&self.inner.state);
        let excluded = state.excluded.get(slug).cloned().unwrap_or_default();
        let generation = state
            .live
            .iter()
            .filter(|(generation, placed)| {
                placed.takes_org(key, slug, shared, need_mb, shard_memory_mb)
                    && choice.takes(**generation, placed)
                    && !excluded.contains(*generation)
            })
            .min_by_key(|(generation, placed)| (placed.orgs.len(), **generation))
            .map(|(generation, _)| *generation)?;
        let placed = state.live.get_mut(&generation)?;
        placed.hold(slug, need_mb);
        Some(placed.handle.clone())
    }

    /// The error of a failed start of a shard of `key` for `slug`, which counts `need_mb`.
    fn start_error(&self, key: &ShardKey, slug: &str, need_mb: u64, error: SuperviseError) -> PlaceError {
        let shard_memory_mb = self.inner.sizes.shard_memory_mb();
        match error {
            SuperviseError::BackOff { retry_after } => PlaceError::BackOff { retry_after },
            SuperviseError::NoSlot => PlaceError::NoSlot,
            SuperviseError::Full(_) => {
                let state = lock(&self.inner.state);
                let excluded = state.excluded.get(slug);
                let room_excluded = state.live.iter().any(|(generation, placed)| {
                    placed.shared
                        && placed.handle.key == *key
                        && placed.has_room(need_mb, shard_memory_mb)
                        && excluded.is_some_and(|excluded| excluded.contains(generation))
                });
                if room_excluded { PlaceError::Excluded } else { PlaceError::StartFailed(error.to_string()) }
            }
            other => PlaceError::StartFailed(other.to_string()),
        }
    }

    /// The shard that holds the org `slug` in the table, when one does.
    #[must_use]
    pub fn holder(&self, slug: &str) -> Option<ShardHandle> {
        lock(&self.inner.state).live.values().find(|placed| placed.orgs.contains(slug)).map(|placed| placed.handle.clone())
    }

    /// The orgs that the shard `generation` holds in the table, when it lives.
    #[must_use]
    pub fn orgs_of(&self, generation: u64) -> Option<BTreeSet<String>> {
        lock(&self.inner.state).live.get(&generation).map(|placed| placed.orgs.clone())
    }

    /// The org `slug` opened: its count of failed opens starts again.
    pub fn opened(&self, slug: &str) {
        let mut state = lock(&self.inner.state);
        state.failures.remove(slug);
        state.back_off.remove(slug);
    }

    /// True when the table has the shard `generation` hold the org `slug`.
    #[must_use]
    pub fn holds(&self, slug: &str, generation: u64) -> bool {
        lock(&self.inner.state).live.get(&generation).is_some_and(|placed| placed.orgs.contains(slug))
    }

    /// The shard `generation` no longer holds the org `slug` (its close ended, or its open failed with no effect).
    pub fn release(&self, slug: &str, generation: u64) {
        {
            let mut state = lock(&self.inner.state);
            if let Some(placed) = state.live.get_mut(&generation)
                && placed.orgs.contains(slug)
            {
                placed.full = false;
            }
            state.drop_org(slug, generation);
        }
        self.inner.removed.notify_waiters();
    }

    /// The shard `generation` answered `shard_full` or `memory_full` to the open of `slug`: it does not hold the org,
    /// and no org goes there until one leaves it. A shard of a plan that does not share, which then holds no org, leaves
    /// the table: no org can use it again, so the caller must stop it to free its slot (the handle is returned).
    #[must_use]
    pub fn full(&self, slug: &str, generation: u64) -> Option<ShardHandle> {
        let mut state = lock(&self.inner.state);
        if let Some(placed) = state.live.get_mut(&generation) {
            placed.full = true;
        }
        state.drop_org(slug, generation);
        let unused = state.live.get(&generation).is_some_and(|placed| !placed.shared && placed.orgs.is_empty());
        if !unused {
            return None;
        }
        let placed = state.live.remove(&generation)?;
        for excluded in state.excluded.values_mut() {
            excluded.remove(&generation);
        }
        state.excluded.retain(|_, excluded| !excluded.is_empty());
        drop(state);
        self.inner.removed.notify_waiters();
        Some(placed.handle)
    }

    /// The shard `generation` ended or ends before the directory of `slug` went to it: it does not hold the org, and
    /// no org goes there any more.
    pub fn gone(&self, slug: &str, generation: u64) {
        {
            let mut state = lock(&self.inner.state);
            if let Some(placed) = state.live.get_mut(&generation) {
                placed.ending = true;
            }
            state.drop_org(slug, generation);
        }
        self.inner.removed.notify_waiters();
    }

    /// The shard `generation` answered `open_failed` to the open of `slug` (it quarantines the org): it does not hold the
    /// org, it is excluded for the org until it ends, and the failure counts.
    pub fn open_failed(&self, slug: &str, generation: u64) {
        {
            let mut state = lock(&self.inner.state);
            if state.live.contains_key(&generation) {
                state.excluded.entry(slug.to_string()).or_default().insert(generation);
            }
            state.drop_org(slug, generation);
        }
        self.inner.removed.notify_waiters();
        self.failed(slug);
    }

    /// Counts a failed open of `slug`: the [`FAILURES`]th failure in [`FAILURE_WINDOW`] starts a back-off of
    /// [`BACK_OFF_FIRST`], and each further one doubles it, up to [`BACK_OFF_MOST`].
    pub fn failed(&self, slug: &str) {
        let timer = self.inner.timer.as_ref();
        let now = timer.now_ms();
        let window = i64::try_from(FAILURE_WINDOW.as_millis()).unwrap_or(i64::MAX);
        let mut state = lock(&self.inner.state);
        let failures = state.failures.entry(slug.to_string()).or_default();
        failures.retain(|at| now.saturating_sub(*at) < window);
        failures.push(now);
        let count = failures.len();
        if count >= FAILURES {
            let doublings = u32::try_from(count - FAILURES).unwrap_or(u32::MAX).min(16);
            let back_off = BACK_OFF_FIRST.saturating_mul(1 << doublings).min(BACK_OFF_MOST);
            tracing::warn!(org = %slug, failures = count, back_off_ms = back_off.as_millis(), "an org failed to open again and again; it backs off");
            state.back_off.insert(slug.to_string(), after(timer, back_off));
        }
    }

    /// The shard `generation` ended: no org goes there. Each org that it still held (an open with no answer, a close
    /// that it refused, or an open org) goes to the end hook, which gives its directory back and releases it (I3); the
    /// entry leaves the table with its last org.
    fn shard_ended(&self, generation: u64) {
        let held = {
            let mut state = lock(&self.inner.state);
            let Some(placed) = state.live.get_mut(&generation) else { return };
            placed.ending = true;
            let held = (placed.handle.clone(), placed.orgs.iter().cloned().collect::<Vec<_>>());
            if held.1.is_empty() {
                // `drop_org` of a slug that the shard does not hold removes an empty ending entry.
                state.drop_org("", generation);
            }
            held
        };
        let (handle, orgs) = held;
        if orgs.is_empty() {
            self.inner.removed.notify_waiters();
            return;
        }
        let hook = lock(&self.inner.on_end).clone();
        match hook {
            Some(hook) => hook(handle, orgs),
            None => {
                tracing::error!(shard = %handle.name, "a shard that held orgs ended, and no lifecycle gives their directories back");
            }
        }
    }
}
