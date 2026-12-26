//! The builds of each package set (plan 9-2, rulings 10, 28, 43, 48, 49 and 55): `ferrobase build --data` of an org into
//! `builds/tmp-<n>/out/`, sealed read-only into `builds/<key>/`; the start clean-up of `tmp-<n>` directories; and the sweep
//! of the builds that no org names.
//!
//! A build runs the privileged steps in this order (checklist 73): `make_build_dir`, `give(Org(slug), Slot(job))`,
//! `spawn(Build)`, (`signal` at the time limit), `seal_build`, `give(Org(slug), Router)`. The caller holds the org lock
//! (Admin's per-slug lock) for the whole build: a build writes `orgs/<slug>/` and reads its data directory, so no open,
//! package job or other build of the org may run at the same time. Builds and package jobs share one pool of
//! `builds.concurrency` places ([`Builds::job_permit`]).
//!
//! The router does not trust the build id that a job writes into `build.json`: the seal names a build by the hash of its
//! sealed tree (`crate::engine`), so a job cannot claim the key of another build. The seal bounds the tree by
//! `builds.maxMb` and a fixed count of entries.
//!
//! Each write of `orgs.build_key` holds the sweep lock of the builds (checklist 5; Tasks 6 and 9 too): the sweep reads
//! the named keys under that lock, so it never deletes a key that a write names at the same time.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use ferrobase_sync::time::Timer;
use sha2::{Digest as _, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{
    binaries::BinaryHash,
    build_key::{BuildKey, BuildName, FIRST_DELETE_NUMBER},
    cgroup::Limits,
    child::Sig,
    forms::SpawnForm,
    lines::{ChildLine, Stream},
    org_files::{OrgFiles, OrgFilesContents, OrgFilesError, OrgFilesHash},
    privileged::{ChildId, Code, PrivError, Privileged, sha256_file},
    settings::RouterSettings,
    store::{OrgRow, Store, StoreError},
    supervise::Shards,
    uids::{GiveTarget, Owner, Slot},
};

/// The kill of a build whose run is cancelled (plan 9-2, D3; ruling 57): a caller that goes away (a dropped open or
/// build request) drops the run before the exit of the child, and the drop sends `Kill` to the child's group. The drop
/// of the handle alone gives only a stop (SIGTERM, then SIGKILL after [`crate::child::KILL_AFTER`]), and a build has no
/// owner after its run. Drop cannot wait, so the kill goes out on a task of the current runtime. A run that is dropped
/// on a thread with no current runtime while the runtime still lives sends no kill: the build gets only the stop of its
/// dropped handle (SIGTERM, then SIGKILL after [`crate::child::KILL_AFTER`] on the timer) (fix round 2, M-2). At the
/// end of the runtime the task of the child kills it at its drop.
struct KillOnCancel {
    /// `None` after the exit of the child.
    privileged: Option<Arc<Privileged>>,
    /// The child.
    id: ChildId,
}

impl KillOnCancel {
    /// The child exited: no kill at the drop.
    fn ended(&mut self) {
        self.privileged = None;
    }
}

impl Drop for KillOnCancel {
    fn drop(&mut self) {
        let Some(privileged) = self.privileged.take() else { return };
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
        let id = self.id;
        tracing::info!(child = id.id, epoch = id.epoch, "the run of a build is cancelled; the router kills the build");
        ferrobase_spawn::spawn_on(&handle, async move {
            if let Err(error) = privileged.signal(id, Sig::Kill).await {
                tracing::info!(error = %error, "the kill of a cancelled build did not go out: it ended");
            }
        });
    }
}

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
    /// The sweep marked the build as deleting and waits at its gate, before the delete (a test seam).
    Deleting {
        /// The build.
        key: BuildKey,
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
    /// The sweep deletes the build now: it cannot be used.
    #[error("the sweep deletes the build")]
    Deleting,
    /// The `ferrobase` binary cannot be read for its hash at the start.
    #[error("the ferrobase binary {path} cannot be read: {source}")]
    Binary {
        /// The path of the binary.
        path: std::path::PathBuf,
        /// The error of the read.
        source: std::io::Error,
    },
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
            BuildError::Deleting => "deleting",
            BuildError::Binary { .. } => "binary",
        }
    }
}

/// The stamp of a build (ruling 10, R-11-1): the lower hex SHA-256 of the hash of the org files `files` and the
/// SHA-256 `binary_sha256` of the `ferrobase` binary. The store keeps it with the build (`orgs.inputs_hash`); an open
/// whose stamp differs builds first. A change of the app directory is not in it: the shard checks the inputs of the
/// build against the app (`prebuilt_mismatch`), and the open then builds once.
#[must_use]
pub fn build_stamp(files: &OrgFilesHash, binary_sha256: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"files:");
    hasher.update(files.0.as_bytes());
    hasher.update(b"\nbinary:");
    hasher.update(binary_sha256.as_bytes());
    hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// What the builds hold under their lock. The time since which a build is unnamed is in the store (`unnamed_builds`),
/// so that a restart does not move a delete.
#[derive(Debug, Default)]
struct State {
    /// The next build number.
    next_n: u32,
    /// The count of uses of each build (an open org; Task 6).
    in_use: BTreeMap<BuildKey, usize>,
    /// The builds that the sweep deletes now: the sweep adds a key in the same step as its check of `in_use`, and
    /// [`Builds::in_use`] refuses a key in it (checklist 5).
    deleting: BTreeSet<BuildKey>,
    /// The orgs whose build runs.
    building: BTreeSet<String>,
}

/// The mark of a build that the sweep deletes: its drop removes the key from `deleting`, also when the sweep stops.
struct DeletingMark<'a> {
    builds: &'a Builds,
    key: BuildKey,
}

impl Drop for DeletingMark<'_> {
    fn drop(&mut self) {
        lock(&self.builds.inner.state).deleting.remove(&self.key);
    }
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
    /// The sweep, the seal of a build and each write of `orgs.build_key` hold it: a key that a seal or a write names is
    /// never deleted by a sweep at the same time.
    sweep: tokio::sync::Mutex<()>,
    /// The SHA-256 of the `ferrobase` binary at the start, in lower hex (a part of each build stamp).
    binary_sha256: String,
    #[cfg(feature = "test-support")]
    events: tokio::sync::broadcast::Sender<BuildEvent>,
    /// A gate that the sweep waits on before each delete (a test seam).
    #[cfg(feature = "test-support")]
    sweep_gate: Mutex<Option<Arc<Semaphore>>>,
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

/// The code of a failed job from its JSON result line, else [`BUILD_FAILED`] (also for a kill). A build gives
/// `{"error":{"code":…}}`; a package command gives `{"status":"error","code":…}` or
/// `{"status":"error","failures":[{"code":…},…]}` (the first failure), or, for an error of the command itself,
/// `{"status":"error","message":"<code>: <text>"}` (crates/ferrobase/src/main.rs; for example `server_unreachable`
/// when a process holds the data directory lock and answers on no control socket).
fn failure_code(last: Option<&str>, killed: bool) -> String {
    let code = last
        .filter(|_| !killed)
        .and_then(|line| ferrobase_json::from_str::<serde_json::Value>(line).ok())
        .and_then(|value| {
            let named = ["/error/code", "/code", "/failures/0/code"]
                .into_iter()
                .find_map(|pointer| value.pointer(pointer).and_then(serde_json::Value::as_str).map(str::to_string));
            let in_message = || {
                let message = value.pointer("/message").and_then(serde_json::Value::as_str)?;
                message.split_once(':').map(|(code, _)| code.to_string())
            };
            named.or_else(in_message)
        })
        .filter(|code| !code.is_empty() && code.len() <= 64 && code.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'_'));
    code.unwrap_or_else(|| BUILD_FAILED.to_string())
}

/// The most stderr lines of a failed job that its log line holds.
const TAIL_LINES: usize = 40;

/// The most bytes of stderr of a failed job that its log line holds.
const TAIL_BYTES: usize = 8 * 1024;

/// The shortest value (in bytes) that [`redact`] replaces at each place, whatever its name (the coordinator's ruling,
/// which overrules "no length floor" of A2). A shorter value (`1`, `UTC`, `true`) would cut up each number and word of
/// the text, and its pattern would still show it.
const MIN_REDACTED: usize = 8;

/// The words of a name that mark its value as a secret: a value of such a name is redacted at any length, as a whole
/// word ([`Match::Word`]).
const SECRET_WORDS: [&str; 4] = ["key", "secret", "token", "password"];

/// The values of the org files of an org that [`redact`] replaces.
#[derive(Default)]
struct Secrets {
    /// The keys and values of the `set`.
    set: Vec<(String, String)>,
    /// The names and values of the env sources as the core reads them (one pair of quotes removed, A1).
    env: Vec<(String, String)>,
}

/// How [`redact`] finds a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    /// At each place, also inside a word: a value of at least [`MIN_REDACTED`] bytes.
    Anywhere,
    /// Only where no letter, digit or `_` touches it: a shorter value of a name with a word of [`SECRET_WORDS`].
    Word,
}

/// True when a word of `name` is a word of [`SECRET_WORDS`], in any case. The words of a name are its parts between
/// the characters that are not letters or digits, and between a lower case letter or a digit and an upper case letter
/// (`FERROBASE_API_KEY`, `secretKey`); `MONKEY` holds no such word.
fn secret_name(name: &str) -> bool {
    let mut words = Vec::new();
    for part in name.split(|c: char| !c.is_ascii_alphanumeric()) {
        let mut start = 0;
        let mut previous: Option<char> = None;
        for (at, c) in part.char_indices() {
            if previous.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit()) && c.is_ascii_uppercase() {
                words.push(&part[start..at]);
                start = at;
            }
            previous = Some(c);
        }
        words.push(&part[start..]);
    }
    words.iter().any(|word| SECRET_WORDS.iter().any(|secret| word.eq_ignore_ascii_case(secret)))
}

impl Secrets {
    /// The values to replace and how to find each, the longer ones first: a value of at least [`MIN_REDACTED`] bytes,
    /// and a shorter one that is not empty when its name marks a secret ([`secret_name`]).
    fn values(&self) -> Vec<(&str, Match)> {
        let mut values: Vec<(&str, Match)> = self
            .set
            .iter()
            .chain(&self.env)
            .filter_map(|(name, value)| {
                if value.len() >= MIN_REDACTED {
                    Some((value.as_str(), Match::Anywhere))
                } else if !value.is_empty() && secret_name(name) {
                    Some((value.as_str(), Match::Word))
                } else {
                    None
                }
            })
            .collect();
        // For a value of two names, `Anywhere` comes first and the dedup keeps it.
        values.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(b.0)).then(a.1.cmp(&b.1)));
        values.dedup_by(|later, first| later.0 == first.0);
        values
    }
}

/// True when the character `c` is part of a word for [`Match::Word`].
fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The last stderr lines of a job: at most [`TAIL_LINES`] lines and [`TAIL_BYTES`] bytes; an older line goes first.
#[derive(Debug, Default)]
struct StderrTail {
    lines: std::collections::VecDeque<String>,
    bytes: usize,
}

impl StderrTail {
    /// Adds the line `text` (its last [`TAIL_BYTES`] bytes when it is longer) and drops the oldest lines over a bound.
    fn push(&mut self, text: String) {
        let text = if text.len() > TAIL_BYTES {
            let mut cut = text.len() - TAIL_BYTES;
            while !text.is_char_boundary(cut) {
                cut += 1;
            }
            text[cut..].to_string()
        } else {
            text
        };
        self.bytes += text.len();
        self.lines.push_back(text);
        while self.lines.len() > TAIL_LINES || self.bytes > TAIL_BYTES {
            let Some(old) = self.lines.pop_front() else { break };
            self.bytes -= old.len();
        }
    }

    /// The lines, joined with `\n`.
    fn text(&self) -> String {
        self.lines.iter().map(String::as_str).collect::<Vec<_>>().join("\n")
    }
}

/// `text` with each value of `secrets` ([`Secrets::values`]: at each place, or as a whole word for a short value of a
/// secret name) replaced by `[redacted]`, and each `fb_` token form (`fb_`
/// and the letters, digits, `_` and `-` after it) by `fb_[redacted]`. A secret never shows in part (re-review ruling):
/// each place of each value is found first (also places that overlap), the places that overlap or touch are merged,
/// and each merged range is replaced once. A value never matches inside a `[redacted]` that the replace wrote.
fn redact(text: &str, secrets: &Secrets) -> String {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (value, how) in secrets.values() {
        let mut from = 0;
        while let Some(at) = text.get(from..).and_then(|rest| rest.find(value)) {
            let start = from + at;
            let end = start + value.len();
            let whole = !text[..start].chars().next_back().is_some_and(word_char) && !text[end..].chars().next().is_some_and(word_char);
            if how == Match::Anywhere || whole {
                ranges.push((start, end));
            }
            // The next search starts one character after this place, so places that overlap are found too.
            from = start + text[start..].chars().next().map_or(1, char::len_utf8);
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (start, end) in merged {
        out.push_str(&text[at..start]);
        out.push_str("[redacted]");
        at = end;
    }
    out.push_str(&text[at..]);
    let mut redacted = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(at) = rest.find("fb_") {
        redacted.push_str(&rest[..at]);
        let after = &rest[at + 3..];
        let end = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(after.len());
        redacted.push_str("fb_[redacted]");
        rest = &after[end..];
    }
    redacted.push_str(rest);
    redacted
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
    /// left) is deleted. It reads the hash of the `ferrobase` binary once ([`Builds::binary_sha256`]). It builds no
    /// org: the first open of an org whose inputs changed builds it (R-11-1).
    ///
    /// # Errors
    ///
    /// A [`BuildError::Privileged`] of the list or a delete, [`BuildError::Binary`].
    pub async fn start(
        settings: Arc<RouterSettings>,
        privileged: Arc<Privileged>,
        shards: Shards,
        store: Store,
        timer: Arc<dyn Timer>,
    ) -> Result<Builds, BuildError> {
        let bin = settings.ferrobase_bin.clone();
        let binary_sha256 = ferrobase_spawn::spawn_blocking(move || sha256_file(&bin))
            .await
            .map_err(std::io::Error::other)
            .and_then(|read| read)
            .map_err(|source| BuildError::Binary { path: settings.ferrobase_bin.clone(), source })?;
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
            binary_sha256,
            #[cfg(feature = "test-support")]
            events: tokio::sync::broadcast::channel(256).0,
            #[cfg(feature = "test-support")]
            sweep_gate: Mutex::new(None),
        };
        Ok(Builds { inner: Arc::new(inner) })
    }

    /// The SHA-256 of the `ferrobase` binary at the start, in lower hex.
    #[must_use]
    pub fn binary_sha256(&self) -> &str {
        &self.inner.binary_sha256
    }

    /// The stamp of a build with the org files of the hash `files` and the binary of this start ([`build_stamp`]).
    #[must_use]
    pub fn stamp(&self, files: &OrgFilesHash) -> String {
        build_stamp(files, &self.inner.binary_sha256)
    }

    /// The stamp of a build with the org files of the hash `files` and the binary `binary` of the org (`orgs.binary`,
    /// plan 9-3 ruling 29); `None` is the binary of this start ([`Builds::stamp`]).
    #[must_use]
    pub fn stamp_for(&self, files: &OrgFilesHash, binary: Option<&str>) -> String {
        build_stamp(files, binary.unwrap_or(&self.inner.binary_sha256))
    }

    /// Builds the package set of the org `row` with the app directory `app_dir` (`app_dirs[row.app]`): writes the org
    /// files, runs `ferrobase build --data` in a place of the pool, seals the output, and records the key and the stamp
    /// ([`Builds::stamp`] of the org files) in the store. The caller holds the org lock.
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
            Ok(()) => inner.privileged.seal_build(n, inner.settings.builds.max_mb).await.map_err(|error| {
                tracing::warn!(org = %row.slug, n, error = %error, "the seal refused the output of a build");
                BuildError::Failed { code: BUILD_FAILED.to_string() }
            }),
            Err(error) => Err(error),
        };
        let back = self.give_back(&target, slot).await;
        let sealed = sealed?;
        back?;
        let old = row.build_key.as_deref().and_then(BuildKey::parse);
        inner.store.set_build(&row.slug, sealed.key.as_str(), &self.stamp_for(hash, row.binary.as_deref())).await?;
        // The build is named now. The old build is unnamed only when no other org names it: else its `keepDays` would
        // run from this time and not from the time that its last org leaves it (fix round 3). A failed record only
        // moves a delete later: the next sweep records what it sees.
        if let Some(old) = old.filter(|old| *old != sealed.key) {
            let marked = match inner.store.orgs().await {
                Ok(rows) if rows.iter().any(|other| other.build_key.as_deref() == Some(old.as_str())) => Ok(()),
                Ok(_) => inner.store.mark_unnamed(old.as_str(), inner.timer.now_ms()).await,
                Err(error) => Err(error),
            };
            if let Err(error) = marked {
                tracing::warn!(build = %old, error = %error, "the time since which a build is unnamed cannot be recorded");
            }
        }
        if let Err(error) = inner.store.clear_unnamed(sealed.key.as_str()).await {
            tracing::warn!(build = %sealed.key, error = %error, "the record of a build that is named again cannot be removed");
        }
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

    /// Runs the child of the build to its end ([`Builds::run_form`]).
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
            // The build runs the binary of the org (9-3 ruling 29): its output is for that binary.
            binary: row.binary.as_deref().and_then(BinaryHash::parse),
        };
        self.run_form(&row.slug, form).await
    }

    /// Runs the package command `form` (a [`SpawnForm::Package`] with no slot and no limits) of the org `slug` in a
    /// place of the job pool (ruling 55), with a job slot: the org directory goes to the slot, the child runs with the
    /// limits of `[builds]` (ruling 49) and its time limit, and the directory goes back (ruling 43). The caller holds
    /// the org lock, and the org is closed.
    ///
    /// # Errors
    ///
    /// A [`BuildError`]: [`BuildError::Failed`] with the code of the JSON result of the command, or `build_failed` for
    /// a kill at its time limit.
    pub async fn run_package(&self, slug: &str, mut form: SpawnForm) -> Result<(), BuildError> {
        if !lock(&self.inner.state).building.insert(slug.to_string()) {
            return Err(BuildError::Busy);
        }
        let mut run = RunGuard { builds: self, slug: slug.to_string(), permit: None, slot: None };
        self.event(BuildEvent::Waiting { slug: slug.to_string() });
        run.permit = Some(self.job_permit().await);
        run.slot = self.inner.shards.take_job_slot().map_err(|_| BuildError::NoSlot)?;
        let slot = run.slot;
        let settings = &self.inner.settings;
        if let SpawnForm::Package { slot: form_slot, limits, .. } = &mut form {
            *form_slot = slot.map(|slot| slot.0);
            *limits = settings.shards.cgroup_root.as_ref().and_then(|_| Limits::of_builds(&settings.builds));
        }
        let target = GiveTarget::Org(slug.to_string());
        if let Some(slot) = slot {
            self.inner.shards.lend_job_slot(slot);
        }
        if let Err(error) = self.inner.privileged.give(target.clone(), slot.map_or(Owner::Router, Slot::owner)).await {
            // The give back logs its own failure; the error of the give is the one that the caller gets.
            let _ = self.give_back(&target, slot).await;
            return Err(self.busy(slot, error));
        }
        let ran = self.run_form(slug, form).await;
        let back = self.give_back(&target, slot).await;
        ran?;
        back
    }

    /// Names the build `key` with the hash `hash` for the org `slug` again (the restore of ruling 20), under the lock of
    /// the sweep: true when the build is still there, false when the sweep deleted it (the caller builds again).
    ///
    /// # Errors
    ///
    /// A [`BuildError`] of the list or of the store.
    pub async fn restore_build(&self, slug: &str, key: &str, hash: &str) -> Result<bool, BuildError> {
        let inner = &self.inner;
        let _sweep = inner.sweep.lock().await;
        let Some(parsed) = BuildKey::parse(key) else { return Ok(false) };
        if !inner.privileged.list_builds().await?.contains(&BuildName::Key(parsed)) {
            return Ok(false);
        }
        inner.store.set_build(slug, key, hash).await?;
        // The build that the org leaves gets its unnamed time at the next sweep.
        inner.store.clear_unnamed(key).await?;
        Ok(true)
    }

    /// Runs the child of `form` for the org `slug` to its end, with the hard time limit on the timer: `builds.seconds`
    /// and [`KILL_GRACE`]. Gives the code of its JSON result when it fails.
    async fn run_form(&self, slug: &str, form: SpawnForm) -> Result<(), BuildError> {
        let inner = &self.inner;
        let builds = &inner.settings.builds;
        // The spawn runs on its own task: a cancel in the middle of the exchange with the helper would close the
        // connection of the child, which gets only a stop. The kill guard is made with the handle and goes with it,
        // so a run that is cancelled before it takes the handle (the send fails, or the value stays in the channel
        // when the receiver drops) kills the build too.
        let kind = form.kind();
        let (given, taken) = tokio::sync::oneshot::channel();
        let privileged = Arc::clone(&inner.privileged);
        ferrobase_spawn::spawn(async move {
            let spawned = privileged.spawn(form).await.map(|child| {
                let guard = KillOnCancel { privileged: Some(Arc::clone(&privileged)), id: child.id };
                (child, guard)
            });
            let _ = given.send(spawned);
        });
        let (mut child, mut cancelled) = taken.await.map_err(|_| PrivError::Lost("the spawn of the build stopped".into()))??;
        let mut kill = inner.timer.sleep(Duration::from_secs(builds.seconds).saturating_add(KILL_GRACE));
        self.event(BuildEvent::Running { slug: slug.to_string() });
        let mut last = None;
        let mut tail = StderrTail::default();
        let mut lines_open = true;
        let mut killed = false;
        let exit = loop {
            tokio::select! {
                line = child.lines.recv(), if lines_open => match line {
                    Some(ChildLine::Line { stream: Stream::Stdout, text }) => last = Some(text),
                    Some(ChildLine::Line { stream: Stream::Stderr, text }) => tail.push(text),
                    Some(_) => {}
                    None => lines_open = false,
                },
                exit = &mut child.exit => {
                    cancelled.ended();
                    break exit.ok();
                }
                () = &mut kill, if !killed => {
                    killed = true;
                    tracing::warn!(org = %slug, kind, seconds = builds.seconds, "a job ran past its time limit; the router kills it");
                    if let Err(error) = inner.privileged.signal(child.id, Sig::Kill).await {
                        tracing::info!(org = %slug, kind, error = %error, "the kill of a job did not go out: it ended");
                    }
                }
            }
        };
        // The lines of a child end before its exit goes out: what is left in the channel is the rest of its output.
        while let Ok(line) = child.lines.try_recv() {
            match line {
                ChildLine::Line { stream: Stream::Stdout, text } => last = Some(text),
                ChildLine::Line { stream: Stream::Stderr, text } => tail.push(text),
                ChildLine::Dropped { .. } => {}
            }
        }
        match exit {
            Some(exit) if exit.code == Some(0) && !killed => Ok(()),
            _ => {
                let code = failure_code(last.as_deref(), killed);
                let exit_code = exit.and_then(|exit| exit.code);
                let mut result = StderrTail::default();
                result.push(last.unwrap_or_default());
                self.log_stderr_tail(slug, kind, &code, exit_code, tail, &result).await;
                Err(BuildError::Failed { code })
            }
        }
    }

    /// Logs the tail of the stderr of a failed job, and its last stdout line (its JSON result, at most [`TAIL_BYTES`]),
    /// at `error`, so that the failure has its cause in the log. The output can echo a value of the org's env file or
    /// `set`, or a token: each env value that is not empty, each `set` value with at least [`MIN_REDACTED`] characters
    /// and each `fb_` token form is replaced first. When the values cannot be read, the text is not logged.
    async fn log_stderr_tail(&self, slug: &str, kind: &str, code: &str, exit_code: Option<i32>, tail: StderrTail, result: &StderrTail) {
        let lines = tail.lines.len();
        let secrets = match self.org_values(slug).await {
            Ok(secrets) => secrets,
            Err(error) => {
                tracing::error!(org = %slug, kind, code, exit_code, lines, error = %error, "a job failed; its stderr is not logged, because the values to redact cannot be read");
                return;
            }
        };
        let text = redact(&tail.text(), &secrets);
        let result = redact(&result.text(), &secrets);
        tracing::error!(org = %slug, kind, code, exit_code, lines, stderr = %text, result = %result, "a job failed; the end of its stderr follows");
    }

    /// The values of the org files of `slug` (the `set` and the lines of `operator.env`), for [`redact`].
    async fn org_values(&self, slug: &str) -> Result<Secrets, String> {
        let row = self
            .inner
            .store
            .org_by_slug(slug)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "the org is not known".to_string())?;
        let settings = Arc::clone(&self.inner.settings);
        let read = ferrobase_spawn::spawn_blocking(move || {
            let plan = settings.plans.get(&row.plan).ok_or_else(|| "the plan of the org is not known".to_string())?;
            OrgFiles::contents(&row, plan, &settings).map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())??;
        // A1: the core reads a value with one pair of quotes removed, so the job can echo it with no quotes.
        let env = read
            .env
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(name, value)| (name.trim().to_string(), ferrobase_config::unquoted_env_value(value.trim()).to_string()))
            .collect();
        Ok(Secrets { set: read.set.into_iter().collect(), env })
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
        let mut since = inner.store.unnamed_builds().await?;
        // A record of a build that is gone or that an org names again goes.
        let stale: Vec<String> = since
            .keys()
            .filter(|key| named.contains(*key) || BuildKey::parse(key).is_none_or(|key| !keys.contains(&key)))
            .cloned()
            .collect();
        for key in stale {
            inner.store.clear_unnamed(&key).await?;
            since.remove(&key);
        }
        let mut due = Vec::new();
        for key in keys {
            if named.contains(key.as_str()) {
                continue;
            }
            let at = match since.get(key.as_str()) {
                Some(at) => *at,
                None => {
                    inner.store.mark_unnamed(key.as_str(), now_ms).await?;
                    now_ms
                }
            };
            if now_ms.saturating_sub(at) >= keep_ms {
                due.push(key);
            }
        }
        let mut deleted = Vec::new();
        for key in due {
            // An open uses only the build that its org names (Task 6), and a named build is not due: a use of a due
            // build began before its org got a new build. The check of the uses and the mark are one step, so no use
            // begins between them and the delete.
            let mark = {
                let mut state = lock(&inner.state);
                if state.in_use.contains_key(&key) {
                    continue;
                }
                state.deleting.insert(key.clone());
                DeletingMark { builds: self, key: key.clone() }
            };
            self.sweep_gate(&key).await;
            inner.privileged.delete_build(BuildName::Key(key.clone())).await?;
            drop(mark);
            tracing::info!(build = %key, "the sweep deleted a build that no org names");
            inner.store.clear_unnamed(key.as_str()).await?;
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
    ///
    /// # Errors
    ///
    /// [`BuildError::Deleting`] while the sweep deletes the build.
    pub fn in_use(&self, key: &BuildKey) -> Result<BuildInUse, BuildError> {
        let mut state = lock(&self.inner.state);
        if state.deleting.contains(key) {
            return Err(BuildError::Deleting);
        }
        *state.in_use.entry(key.clone()).or_insert(0) += 1;
        Ok(BuildInUse { builds: self.clone(), key: key.clone() })
    }

    /// Sets the gate that the sweep waits on before each delete, after the event [`BuildEvent::Deleting`] (a test seam).
    #[cfg(feature = "test-support")]
    pub fn set_sweep_gate(&self, gate: Option<Arc<Semaphore>>) {
        *self.inner.sweep_gate.lock().unwrap_or_else(PoisonError::into_inner) = gate;
    }

    /// The wait of the sweep at its gate before the delete of `key` (a test seam): none in production.
    async fn sweep_gate(&self, key: &BuildKey) {
        #[cfg(feature = "test-support")]
        {
            let gate = self.inner.sweep_gate.lock().unwrap_or_else(PoisonError::into_inner).clone();
            if let Some(gate) = gate {
                self.event(BuildEvent::Deleting { key: key.clone() });
                if let Ok(permit) = gate.acquire().await {
                    permit.forget();
                }
            }
        }
        #[cfg(not(feature = "test-support"))]
        let _ = key;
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

#[cfg(test)]
mod tests {
    use super::{Secrets, redact};

    /// The env values `values`, each of a name that marks no secret.
    fn env(values: &[&str]) -> Secrets {
        named(&values.iter().map(|value| ("FERROBASE_X_VALUE", *value)).collect::<Vec<_>>())
    }

    /// The env values `pairs` (name, value).
    fn named(pairs: &[(&str, &str)]) -> Secrets {
        Secrets { set: Vec::new(), env: pairs.iter().map(|(name, value)| ((*name).to_string(), (*value).to_string())).collect() }
    }

    /// True when no character of a value of `values` is left in `text` outside of the `[redacted]` marks.
    fn nothing_left(text: &str, values: &[&str]) -> bool {
        let bare = text.replace("[redacted]", "");
        values.iter().all(|value| value.chars().all(|c| !bare.contains(c)))
    }

    /// The re-review ruling: two secrets that overlap leave no part of either, in each order of the values and of
    /// their places in the text.
    #[test]
    fn overlapping_secrets_leave_no_part() {
        for (values, text) in [
            (["secret-ab", "abcd-token"], "( secret-abcd-token )"),
            (["abcd-token", "secret-ab"], "( secret-abcd-token )"),
            (["token-xyz9", "qq-token"], "( qq-token-xyz9 )"),
            (["qq-token", "token-xyz9"], "( qq-token-xyz9 )"),
        ] {
            let out = redact(text, &env(&values));
            assert!(nothing_left(&out, &values), "{values:?} in {text:?} gave {out:?}");
            assert_eq!(out, "( [redacted] )", "the rest stays");
        }
    }

    /// A short secret that lies inside a longer one goes with it, and its other places go too.
    #[test]
    fn a_short_secret_inside_a_longer_one_goes() {
        let values = [("FERROBASE_X_VALUE", "long-secret-value"), ("FERROBASE_X_TOKEN", "qk")];
        let out = redact("a long-secret-value b qk c", &named(&values));
        assert_eq!(out, "a [redacted] b [redacted] c");
        let inside = [("FERROBASE_X_VALUE", "xqkx-secret"), ("FERROBASE_X_TOKEN", "qk")];
        let out = redact("a xqkx-secret b", &named(&inside));
        assert!(nothing_left(&out, &["xqkx-secret", "qk"]), "{out:?}");
    }

    /// Two places of one secret that overlap each other ("abab" in "ababab") leave no part of it.
    #[test]
    fn overlapping_places_of_one_secret_leave_no_part() {
        let out = redact("x abababababab y", &env(&["abababab"]));
        assert_eq!(out, "x [redacted] y");
    }

    /// The coordinator's ruling (it overrules "no length floor"): a value of fewer than 8 bytes whose name marks no
    /// secret stays, so a `1` of `FERROBASE_TEST_VALUE` does not cut up each number of a log line.
    #[test]
    fn a_short_value_of_a_plain_name_stays() {
        let text = "2026-12-23T03:57:41Z code 1 of 13; 7 bytes: abcdefg";
        let out = redact(text, &named(&[("FERROBASE_TEST_VALUE", "1"), ("FERROBASE_X_MONKEY", "abcdefg")]));
        assert_eq!(out, text, "MONKEY is not the word KEY");
    }

    /// A value of 8 bytes or more is redacted at each place, whatever its name, also inside a longer word.
    #[test]
    fn a_value_of_eight_bytes_is_redacted() {
        let out = redact("at abcdefgh! xabcdefghx", &env(&["abcdefgh"]));
        assert_eq!(out, "at [redacted]! x[redacted]x");
    }

    /// A short value of a name with the word KEY, SECRET, TOKEN or PASSWORD (in any case) is redacted as a whole word
    /// only: not inside another word, and not where a letter, a digit or `_` touches it.
    #[test]
    fn a_short_value_of_a_secret_name_is_redacted_as_a_whole_word() {
        for name in ["FERROBASE_X_TOKEN", "ferrobase_api_key", "FERROBASE_SECRET", "FERROBASE_DB_PASSWORD_2"] {
            let out = redact("qzx aqzxb qzx_1 2qzx (qzx) qzx", &named(&[(name, "qzx")]));
            assert_eq!(out, "[redacted] aqzxb qzx_1 2qzx ([redacted]) [redacted]", "{name}");
        }
    }
}
