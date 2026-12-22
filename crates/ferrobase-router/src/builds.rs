//! The builds of each package set (plan 9-2, rulings 10, 28, 43, 48, 49 and 55): `ferrobase build --data` of an org into
//! `builds/tmp-<n>/`, sealed read-only into `builds/<key>/`; the start clean-up of `tmp-<n>` directories; and the sweep
//! of the builds that no org names.
//!
//! A build runs the privileged steps in this order (checklist 73): `make_build_dir`, `give(Org(slug), Slot(job))`,
//! `spawn(Build)`, (`signal` at the time limit), `seal_build`, `give(Org(slug), Router)`. The caller holds the org lock
//! (Admin's per-slug lock) for the whole build: a build writes `orgs/<slug>/` and reads its data directory, so no open,
//! package job or other build of the org may run at the same time. Builds and package jobs share one pool of
//! `builds.concurrency` places ([`Builds::job_permit`]).
//!
//! The router does not trust the build id that a job writes into `build.json`: the seal names a build by the hash of its
//! sealed tree ([`crate::engine`]), so a job cannot claim the key of another build.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use ferrobase_sync::time::Timer;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{
    build_key::{BuildKey, BuildName, FIRST_DELETE_NUMBER},
    cgroup::Limits,
    child::Sig,
    forms::SpawnForm,
    lines::{ChildLine, Stream},
    org_files::{OrgFiles, OrgFilesContents, OrgFilesError, OrgFilesHash},
    privileged::{Code, PrivError, Privileged},
    settings::RouterSettings,
    store::{OrgRow, Store, StoreError},
    supervise::Shards,
    uids::{GiveTarget, Owner, Slot},
};

/// The time after `builds.seconds` (the build's own `--time-limit`) at which the router kills a build: the hard bound.
pub const KILL_GRACE: Duration = Duration::from_secs(10);

/// The code of a build that failed with no code of its own: an exit that is not 0, a kill at the time limit, or a
/// `build.json` that the seal refuses.
pub const BUILD_FAILED: &str = "build_failed";

/// A day in milliseconds, for `builds.keepDays`.
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// An event of a build, for the tests of the order of the steps (a test seam).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildEvent {
    /// The build of the org waits for a place of the pool.
    Waiting {
        /// The org.
        slug: String,
    },
    /// The child of the build runs, and its time limit runs on the timer.
    Running {
        /// The org.
        slug: String,
    },
    /// The build of the org ended (with or without a key).
    Ended {
        /// The org.
        slug: String,
    },
}

/// An error of a build.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// The build failed: the code of its JSON result, or [`BUILD_FAILED`].
    #[error("the build failed: {code}")]
    Failed {
        /// The code.
        code: String,
    },
    /// The org names a plan that the settings do not have.
    #[error("the org names the plan {0}, which router.toml does not have")]
    UnknownPlan(String),
    /// A build of the org runs already.
    #[error("a build of the org runs already")]
    Busy,
    /// The org files cannot be written.
    #[error(transparent)]
    OrgFiles(#[from] OrgFilesError),
    /// A privileged step failed.
    #[error("a privileged step: {0}")]
    Privileged(#[from] PrivError),
    /// The store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Each uid slot is taken.
    #[error("each uid slot of the range is taken")]
    NoSlot,
}

impl BuildError {
    /// The code of the error, for an answer of the admin socket.
    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            BuildError::Failed { code } => code,
            BuildError::UnknownPlan(_) => "unknown_plan",
            BuildError::Busy => "busy",
            BuildError::OrgFiles(_) => "org_files",
            BuildError::Privileged(_) => "privileged",
            BuildError::Store(_) => "store",
            BuildError::NoSlot => "no_slot",
        }
    }
}

/// What the builds hold under their lock.
#[derive(Debug, Default)]
struct State {
    /// The next build number.
    next_n: u32,
    /// Each key that no org named at a sweep, with the time of the first sweep (or build) that saw it unnamed.
    unnamed_since: BTreeMap<BuildKey, i64>,
    /// The count of uses of each build (an open org; Task 6).
    in_use: BTreeMap<BuildKey, usize>,
    /// The orgs whose build runs.
    building: BTreeSet<String>,
}

/// What the builds share.
struct Inner {
    privileged: Arc<Privileged>,
    shards: Shards,
    timer: Arc<dyn Timer>,
    settings: Arc<RouterSettings>,
    store: Store,
    jobs: Arc<Semaphore>,
    state: Mutex<State>,
    /// The sweep and the seal of a build hold it: a key that a seal names is never deleted by a sweep at the same time.
    sweep: tokio::sync::Mutex<()>,
    #[cfg(feature = "test-support")]
    events: tokio::sync::broadcast::Sender<BuildEvent>,
}

/// The builds of a router. A clone shares them.
#[derive(Clone)]
pub struct Builds {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Builds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Builds").finish_non_exhaustive()
    }
}

/// The lock of the state: a panic of another holder does not stop the router.
fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The run of one build: at its end (also when the future of the build is dropped) the event `Ended` goes out, the org
/// can build again, the slot ends its run, and then the place of the pool is free.
struct RunGuard<'a> {
    builds: &'a Builds,
    slug: String,
    permit: Option<OwnedSemaphorePermit>,
    slot: Option<Slot>,
}

impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        self.builds.event(BuildEvent::Ended { slug: self.slug.clone() });
        if let Some(slot) = self.slot.take() {
            self.builds.inner.shards.job_slot_ended(slot);
        }
        lock(&self.builds.inner.state).building.remove(&self.slug);
        drop(self.permit.take());
    }
}

/// The code of a failed build: the `error.code` of its JSON result line, else [`BUILD_FAILED`] (also for a kill).
fn failure_code(last: Option<&str>, killed: bool) -> String {
    let code = last
        .filter(|_| !killed)
        .and_then(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .and_then(|value| value.pointer("/error/code").and_then(serde_json::Value::as_str).map(str::to_string))
        .filter(|code| !code.is_empty() && code.len() <= 64 && code.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'_'));
    code.unwrap_or_else(|| BUILD_FAILED.to_string())
}

/// A use of a build (an open org): while it lives, no sweep deletes the build.
#[derive(Debug)]
pub struct BuildInUse {
    builds: Builds,
    key: BuildKey,
}

impl Drop for BuildInUse {
    fn drop(&mut self) {
        let mut state = lock(&self.builds.inner.state);
        if let Some(count) = state.in_use.get_mut(&self.key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.in_use.remove(&self.key);
            }
        }
    }
}

impl Builds {
    /// The builds of the router of `settings`, after the start clean-up: each `builds/tmp-<n>/` (a build that a crash
    /// left) is deleted.
    ///
    /// # Errors
    ///
    /// A [`BuildError::Privileged`] of the list or a delete.
    pub async fn start(
        settings: Arc<RouterSettings>,
        privileged: Arc<Privileged>,
        shards: Shards,
        store: Store,
        timer: Arc<dyn Timer>,
    ) -> Result<Builds, BuildError> {
        for name in privileged.list_builds().await? {
            if let BuildName::Tmp(_) = name {
                tracing::info!(build = %name.dir_name(), "the start deletes a build that did not end");
                privileged.delete_build(name).await?;
            }
        }
        let jobs = Arc::new(Semaphore::new(settings.builds.concurrency));
        let inner = Inner {
            privileged,
            shards,
            timer,
            settings,
            store,
            jobs,
            state: Mutex::new(State { next_n: 1, ..State::default() }),
            sweep: tokio::sync::Mutex::new(()),
            #[cfg(feature = "test-support")]
            events: tokio::sync::broadcast::channel(256).0,
        };
        Ok(Builds { inner: Arc::new(inner) })
    }

    /// Builds the package set of the org `row` with the app directory `app_dir` (`app_dirs[row.app]`): writes the org
    /// files, runs `ferrobase build --data` in a place of the pool, seals the output, and records the key and the hash
    /// of the org files in the store. The caller holds the org lock.
    ///
    /// # Errors
    ///
    /// A [`BuildError`]; a failed build leaves no directory.
    pub async fn build_for(&self, row: &OrgRow, app_dir: &Path) -> Result<BuildKey, BuildError> {
        let plan = self.inner.settings.plans.get(&row.plan).ok_or_else(|| BuildError::UnknownPlan(row.plan.clone()))?.clone();
        if !lock(&self.inner.state).building.insert(row.slug.clone()) {
            return Err(BuildError::Busy);
        }
        let mut run = RunGuard { builds: self, slug: row.slug.clone(), permit: None, slot: None };
        self.event(BuildEvent::Waiting { slug: row.slug.clone() });
        run.permit = Some(self.job_permit().await);
        let n = {
            let mut state = lock(&self.inner.state);
            let n = state.next_n;
            state.next_n = if n.saturating_add(1) >= FIRST_DELETE_NUMBER { 1 } else { n + 1 };
            n
        };
        run.slot = self.inner.shards.take_job_slot().map_err(|_| BuildError::NoSlot)?;
        let (hash, contents) = OrgFiles::write_contents(row, &plan, &self.inner.settings)?;
        let slot = run.slot;
        self.inner.privileged.make_build_dir(n, slot.map_or(0, |slot| slot.0)).await.map_err(|error| self.busy(slot, error))?;
        let built = self.build_in(row, app_dir, n, slot, &contents, &hash).await;
        if built.is_err() {
            // The tmp directory of a failed build goes (checklist 36); a sealed build has left that name.
            if let Err(error) = self.inner.privileged.delete_build(BuildName::Tmp(n)).await {
                tracing::warn!(org = %row.slug, n, error = %error, "the directory of a failed build cannot be deleted");
            }
        }
        built
    }

    /// The steps of a build after `make_build_dir`: the give to the slot, the child, the seal, the give back, and the
    /// row of the store.
    async fn build_in(
        &self,
        row: &OrgRow,
        app_dir: &Path,
        n: u32,
        slot: Option<Slot>,
        contents: &OrgFilesContents,
        hash: &OrgFilesHash,
    ) -> Result<BuildKey, BuildError> {
        let inner = &self.inner;
        let target = GiveTarget::Org(row.slug.clone());
        if let Some(slot) = slot {
            inner.shards.lend_job_slot(slot);
        }
        // `Direct` mode gives to the router's uid: the walk still refuses a link, a hard link or a special file.
        if let Err(error) = inner.privileged.give(target.clone(), slot.map_or(Owner::Router, Slot::owner)).await {
            // The give back logs its own failure; the error of the give is the one that the caller gets.
            let _ = self.give_back(&target, slot).await;
            return Err(self.busy(slot, error));
        }
        let ran = self.run_child(row, app_dir, n, slot, contents).await;
        let sweep = inner.sweep.lock().await;
        let sealed = match ran {
            Ok(()) => inner.privileged.seal_build(n).await.map_err(|error| {
                tracing::warn!(org = %row.slug, n, error = %error, "the seal refused the output of a build");
                BuildError::Failed { code: BUILD_FAILED.to_string() }
            }),
            Err(error) => Err(error),
        };
        let back = self.give_back(&target, slot).await;
        let sealed = sealed?;
        back?;
        let old = row.build_key.as_deref().and_then(BuildKey::parse);
        inner.store.set_build(&row.slug, sealed.key.as_str(), &hash.0).await?;
        if let Some(old) = old.filter(|old| *old != sealed.key) {
            lock(&inner.state).unnamed_since.entry(old).or_insert_with(|| inner.timer.now_ms());
        }
        lock(&inner.state).unnamed_since.remove(&sealed.key);
        drop(sweep);
        Ok(sealed.key)
    }

    /// Gives the org tree back to the router's uid; the slot holds no directory after it. A failure keeps the slot
    /// taken for the life of the router (with one `error` line).
    async fn give_back(&self, target: &GiveTarget, slot: Option<Slot>) -> Result<(), BuildError> {
        let given = self.inner.privileged.give(target.clone(), Owner::Router).await;
        match (given, slot) {
            (Ok(_), Some(slot)) => {
                self.inner.shards.job_slot_returned(slot);
                Ok(())
            }
            (Ok(_), None) => Ok(()),
            (Err(error), _) => {
                tracing::error!(error = %error, "the org tree of a build cannot be given back; its slot stays taken");
                Err(error.into())
            }
        }
    }

    /// The error of a privileged step on `slot`: a `busy` slot rests (a quarantined slot of an earlier child).
    fn busy(&self, slot: Option<Slot>, error: PrivError) -> BuildError {
        if let (PrivError::Code(Code::Busy), Some(slot)) = (&error, slot) {
            tracing::warn!(slot = slot.0, "the root helper says that a free job slot is busy; it rests");
            self.inner.shards.rest_job_slot(slot);
        }
        error.into()
    }

    /// Runs the child of the build to its end, with the hard time limit on the timer: `builds.seconds` and
    /// [`KILL_GRACE`]. Gives the code of its JSON result when it fails.
    async fn run_child(
        &self,
        row: &OrgRow,
        app_dir: &Path,
        n: u32,
        slot: Option<Slot>,
        contents: &OrgFilesContents,
    ) -> Result<(), BuildError> {
        let inner = &self.inner;
        let builds = &inner.settings.builds;
        let limits = inner.settings.shards.cgroup_root.as_ref().and_then(|_| Limits::of_builds(builds));
        let form = SpawnForm::Build {
            slug: row.slug.clone(),
            n,
            slot: slot.map(|slot| slot.0),
            app: app_dir.to_path_buf(),
            set: contents.set.clone(),
            memory_mb: builds.memory_mb,
            seconds: builds.seconds,
            limits,
        };
        let mut child = inner.privileged.spawn(form).await?;
        let mut kill = inner.timer.sleep(Duration::from_secs(builds.seconds).saturating_add(KILL_GRACE));
        self.event(BuildEvent::Running { slug: row.slug.clone() });
        let mut last = None;
        let mut lines_open = true;
        let mut killed = false;
        let exit = loop {
            tokio::select! {
                line = child.lines.recv(), if lines_open => match line {
                    Some(ChildLine::Line { stream: Stream::Stdout, text }) => last = Some(text),
                    Some(_) => {}
                    None => lines_open = false,
                },
                exit = &mut child.exit => break exit.ok(),
                () = &mut kill, if !killed => {
                    killed = true;
                    tracing::warn!(org = %row.slug, seconds = builds.seconds, "a build ran past its time limit; the router kills it");
                    if let Err(error) = inner.privileged.signal(child.id, Sig::Kill).await {
                        tracing::info!(org = %row.slug, error = %error, "the kill of a build did not go out: it ended");
                    }
                }
            }
        };
        // The lines of a child end before its exit goes out: what is left in the channel is the rest of its output.
        while let Ok(line) = child.lines.try_recv() {
            if let ChildLine::Line { stream: Stream::Stdout, text } = line {
                last = Some(text);
            }
        }
        match exit {
            Some(exit) if exit.code == Some(0) && !killed => Ok(()),
            _ => Err(BuildError::Failed { code: failure_code(last.as_deref(), killed) }),
        }
    }

    /// Deletes each build that no org names, that no open org uses, and that has been unnamed for `builds.keepDays` at
    /// the clock time `now_ms`; gives the deleted keys.
    ///
    /// # Errors
    ///
    /// A [`BuildError`] of the store or of a privileged step.
    pub async fn sweep(&self, now_ms: i64) -> Result<Vec<BuildKey>, BuildError> {
        let inner = &self.inner;
        // The seal and the record of a key hold this lock too: a key is never between the two when the sweep looks.
        let _sweep = inner.sweep.lock().await;
        let named: BTreeSet<String> = inner.store.orgs().await?.into_iter().filter_map(|row| row.build_key).collect();
        let keep_ms = i64::try_from(inner.settings.builds.keep_days).unwrap_or(i64::MAX).saturating_mul(DAY_MS);
        let keys: BTreeSet<BuildKey> = inner
            .privileged
            .list_builds()
            .await?
            .into_iter()
            .filter_map(|name| match name {
                BuildName::Key(key) => Some(key),
                BuildName::Tmp(_) => None,
            })
            .collect();
        let mut due = Vec::new();
        {
            let mut state = lock(&inner.state);
            state.unnamed_since.retain(|key, _| keys.contains(key) && !named.contains(key.as_str()));
            for key in keys {
                if named.contains(key.as_str()) {
                    continue;
                }
                let since = *state.unnamed_since.entry(key.clone()).or_insert(now_ms);
                if now_ms.saturating_sub(since) >= keep_ms && !state.in_use.contains_key(&key) {
                    due.push(key);
                }
            }
        }
        let mut deleted = Vec::new();
        for key in due {
            // An open uses only the build that its org names (Task 6), and a named build is not due: a use of a due
            // build began before its org got a new build. The check runs again just before each delete.
            if lock(&inner.state).in_use.contains_key(&key) {
                continue;
            }
            inner.privileged.delete_build(BuildName::Key(key.clone())).await?;
            tracing::info!(build = %key, "the sweep deleted a build that no org names");
            lock(&inner.state).unnamed_since.remove(&key);
            deleted.push(key);
        }
        Ok(deleted)
    }

    /// Sends `event` (a test seam; nothing in production).
    fn event(&self, event: BuildEvent) {
        #[cfg(feature = "test-support")]
        let _ = self.inner.events.send(event);
        #[cfg(not(feature = "test-support"))]
        let _ = event;
    }

    /// Marks the build `key` as in use until the guard drops (an open org).
    #[must_use]
    pub fn in_use(&self, key: &BuildKey) -> BuildInUse {
        *lock(&self.inner.state).in_use.entry(key.clone()).or_insert(0) += 1;
        BuildInUse { builds: self.clone(), key: key.clone() }
    }

    /// A place of the pool of builds and package jobs (ruling 55); a package job holds it for its run.
    pub async fn job_permit(&self) -> OwnedSemaphorePermit {
        match Arc::clone(&self.inner.jobs).acquire_owned().await {
            Ok(permit) => permit,
            // The pool is never closed; a closed pool would give no place, so the job waits.
            Err(_) => std::future::pending().await,
        }
    }

    /// The events of the builds (a test seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn events(&self) -> tokio::sync::broadcast::Receiver<BuildEvent> {
        self.inner.events.subscribe()
    }
}
