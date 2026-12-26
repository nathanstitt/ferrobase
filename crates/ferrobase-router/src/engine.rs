//! The privileged steps themselves (plan 9-2, rulings 27, 28, 38 and 41): one code for both modes. The root helper runs
//! an engine with the uids of its flags (as root); `Direct` mode runs an engine in the router with the router's own uid
//! as each owner, so a change of owner changes nothing and only checks. The engine keeps the table of its live children:
//! their session, their slot and the channel to the task of each.
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    io,
    os::fd::OwnedFd,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use ferrobase_sync::time::Timer;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::sync::{Notify, broadcast, oneshot};

use crate::{
    binaries::{Binaries, BinaryHash},
    build_key::{BUILD_OUT, BuildKey, BuildName, FIRST_DELETE_NUMBER, MAX_SEAL_ENTRIES, MAX_SEAL_MB, SealedBuild, is_build_id},
    cgroup::CgroupRoot,
    child::{self, ChildCmd, RunEvent, Sig, StartFault, Started},
    forms::{ChildSpec, Layout, SpawnForm, child_spec},
    fsat::{self, Facts, Kind, MAX_DEPTH, ReadStats},
    privileged::{Code, PrivError},
    reap,
    uids::{self, GivePlan, GiveTarget, Holder, Owner, UidMap},
};

/// The name of the manifest of a build.
pub const BUILD_JSON: &str = "build.json";

/// The largest `build.json` that a seal reads (ruling 10).
pub const MAX_BUILD_JSON: u64 = 1 << 20;

/// The most names that `ListBuilds` gives (ruling 38).
pub const MAX_LIST: usize = 10_000;

/// A form that passed the checks of [`Engine::check`]: its spec, and the open file of its binary of `bin/`, if any.
pub(crate) struct Checked {
    spec: ChildSpec,
    exec: Option<OwnedFd>,
}

/// A child of the table.
struct Entry {
    session: u64,
    control: Option<tokio::sync::mpsc::UnboundedSender<ChildCmd>>,
}

/// The table of the live children.
#[derive(Default)]
struct Table {
    children: HashMap<u64, Entry>,
    slots: HashSet<u32>,
    /// The slot of each `builds/tmp-<n>/` that `MakeBuildDir` made: its seal waits until no child of that slot lives.
    build_slots: HashMap<u32, u32>,
    next: u64,
}

/// The engine of the privileged steps.
pub(crate) struct Engine {
    pub root_path: PathBuf,
    pub root: Arc<OwnedFd>,
    pub ids: UidMap,
    pub layout: Layout,
    pub cgroup: Option<CgroupRoot>,
    pub timer: Arc<dyn Timer>,
    pub events: broadcast::Sender<RunEvent>,
    table: Arc<Mutex<Table>>,
    exited: Arc<Notify>,
    /// The checks of the binaries of `bin/` (plan 9-3, ruling 29), with the table of the files that passed.
    binaries: Arc<Binaries>,
    /// The spawns of the engine one at a time (M-1): the descriptor of a binary of `bin/` that its child inherits is
    /// open only during that spawn, and each child of the process starts through this lock, so no other child gets
    /// that descriptor.
    exec_lock: Arc<Mutex<()>>,
    /// The owner that a binary of `bin/` must have in place of the root uid of `ids` (a test seam of the owner check).
    #[cfg(feature = "test-support")]
    binary_owner: Option<u32>,
    /// A fault for the start of each child (a test seam).
    #[cfg(feature = "test-support")]
    start_fault: Option<StartFault>,
    /// A gate that each seal waits on after it marked its slot busy (a test seam).
    #[cfg(feature = "test-support")]
    seal_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// A gate that each check of a binary of `bin/` waits on after its hash (a test seam).
    #[cfg(feature = "test-support")]
    check_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// A lower bound of the entries of a sealed tree than [`MAX_SEAL_ENTRIES`] (a test seam).
    #[cfg(feature = "test-support")]
    seal_entries: Option<usize>,
    /// The counts of the directory reads of the steps, which a test owns (a test seam of A8, ruling 36).
    #[cfg(feature = "test-support")]
    read_stats: Option<Arc<ReadStats>>,
}

/// The lock of a table: a panic of another holder does not stop the engine.
fn lock(table: &Mutex<Table>) -> MutexGuard<'_, Table> {
    table.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An error of a blocking step that did not end.
fn joined<T>(result: Result<Result<T, PrivError>, tokio::task::JoinError>) -> Result<T, PrivError> {
    result.unwrap_or(Err(PrivError::io_step("a blocking step that did not end")))
}

impl Engine {
    /// An engine over the open root `root` (whose path is `root_path`).
    pub fn new(
        root_path: PathBuf,
        root: OwnedFd,
        ids: UidMap,
        layout: Layout,
        cgroup: Option<CgroupRoot>,
        timer: Arc<dyn Timer>,
        events: broadcast::Sender<RunEvent>,
    ) -> Engine {
        if !child::execs_open_file(std::env::consts::OS) {
            tracing::warn!("on this OS a binary of bin/ is checked, then started by its path: the owner of bin/ can swap it in between");
        }
        Engine {
            root_path,
            root: Arc::new(root),
            ids,
            layout,
            cgroup,
            timer,
            events,
            table: Arc::new(Mutex::new(Table::default())),
            exited: Arc::new(Notify::new()),
            binaries: Arc::new(Binaries::new()),
            exec_lock: Arc::new(Mutex::new(())),
            #[cfg(feature = "test-support")]
            binary_owner: None,
            #[cfg(feature = "test-support")]
            start_fault: None,
            #[cfg(feature = "test-support")]
            seal_gate: None,
            #[cfg(feature = "test-support")]
            check_gate: None,
            #[cfg(feature = "test-support")]
            seal_entries: None,
            #[cfg(feature = "test-support")]
            read_stats: None,
        }
    }

    /// This engine with the counts of its directory reads in `stats` (a test seam of A8).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_read_stats(mut self, stats: Option<Arc<ReadStats>>) -> Engine {
        self.read_stats = stats;
        self
    }

    /// The counts of the directory reads that a test owns: none in production.
    pub(crate) fn read_stats(&self) -> Option<Arc<ReadStats>> {
        #[cfg(feature = "test-support")]
        {
            self.read_stats.clone()
        }
        #[cfg(not(feature = "test-support"))]
        {
            None
        }
    }

    /// This engine with the owner `owner` that each binary of `bin/` must have in place of the root uid (a test seam of
    /// the owner check: a test that is not root cannot make a file of another owner).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_binary_owner(mut self, owner: Option<u32>) -> Engine {
        self.binary_owner = owner;
        self
    }

    /// The owner of each binary of `bin/`: the root uid of the ids (root in `Helper` mode, the own uid in `Direct`
    /// mode and in the helper of a test).
    fn binary_owner(&self) -> u32 {
        #[cfg(feature = "test-support")]
        if let Some(owner) = self.binary_owner {
            return owner;
        }
        self.ids.root_uid
    }

    /// The binaries of `bin/` that pass their checks, at most [`crate::binaries::MAX_BINARIES`] (ruling 32).
    pub async fn list_binaries(&self) -> Result<Vec<BinaryHash>, PrivError> {
        let (root, binaries, owner) = (Arc::clone(&self.root), Arc::clone(&self.binaries), self.binary_owner());
        joined(ferrobase_spawn::spawn_blocking(move || binaries.list(&root, owner)).await)
    }

    /// This engine with a lower bound of the entries of a sealed tree (a test seam of the feature `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_seal_entries(mut self, most: usize) -> Engine {
        self.seal_entries = Some(most.min(MAX_SEAL_ENTRIES));
        self
    }

    /// The most entries of a sealed tree: [`MAX_SEAL_ENTRIES`] in production.
    fn seal_entries(&self) -> usize {
        #[cfg(feature = "test-support")]
        {
            self.seal_entries.unwrap_or(MAX_SEAL_ENTRIES)
        }
        #[cfg(not(feature = "test-support"))]
        {
            MAX_SEAL_ENTRIES
        }
    }

    /// This engine with a fault for the start of each child (a test seam of the feature `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_start_fault(mut self, fault: Option<StartFault>) -> Engine {
        self.start_fault = fault;
        self
    }

    /// This engine with a gate that each seal waits on after it marked its slot busy (a test seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_seal_gate(mut self, gate: Option<Arc<tokio::sync::Semaphore>>) -> Engine {
        self.seal_gate = gate;
        self
    }

    /// The fault for the start of a child: none in production.
    fn start_fault(&self) -> Option<StartFault> {
        #[cfg(feature = "test-support")]
        {
            self.start_fault
        }
        #[cfg(not(feature = "test-support"))]
        {
            None
        }
    }

    /// The wait of a seal at its gate (a test seam): none in production.
    async fn seal_gate(&self, n: u32) {
        #[cfg(feature = "test-support")]
        if let Some(gate) = &self.seal_gate {
            let _ = self.events.send(RunEvent::SealWaits { n });
            if let Ok(permit) = gate.acquire().await {
                permit.forget();
            }
        }
        #[cfg(not(feature = "test-support"))]
        let _ = n;
    }

    /// Gives `target` to `to` (ruling 27), on a blocking thread.
    pub async fn give(&self, target: GiveTarget, to: Owner) -> Result<GivePlan, PrivError> {
        let (root, ids, stats) = (Arc::clone(&self.root), self.ids, self.read_stats());
        joined(ferrobase_spawn::spawn_blocking(move || uids::give_counted(&root, &target, to, &ids, stats.as_deref())).await)
    }

    /// Starts the child of `form` for the session `session` (ruling 38): the form's checks, the `busy` check of its
    /// slot, its cgroup with its limits, the start, and `cgroup.procs`. Gives its id and the started child.
    pub async fn spawn(&self, session: u64, form: &SpawnForm) -> Result<(u64, Started), PrivError> {
        let checked = self.check(form).await?;
        self.start_checked(session, form, checked)
    }

    /// The checks of [`Engine::spawn`] before the start: the spec of `form`, and the binary of `bin/` that it names.
    /// Checklist 14: a binary of `bin/` passes its checks at this spawn, and the child starts from the file that
    /// passed. The first hash of a large binary takes time: it runs on a blocking thread (M-2).
    pub async fn check(&self, form: &SpawnForm) -> Result<Checked, PrivError> {
        let spec = child_spec(form, &self.layout, &self.ids)?;
        let exec = match form.binary() {
            Some(hash) => {
                let (root, binaries, hash, owner) = (Arc::clone(&self.root), Arc::clone(&self.binaries), hash.clone(), self.binary_owner());
                Some(joined(ferrobase_spawn::spawn_blocking(move || binaries.check(&root, &hash, owner)).await)?)
            }
            None => None,
        };
        self.check_gate().await;
        Ok(Checked { spec, exec })
    }

    /// The wait of a check at its gate (a test seam): none in production.
    async fn check_gate(&self) {
        #[cfg(feature = "test-support")]
        if let Some(gate) = &self.check_gate {
            let _ = self.events.send(RunEvent::CheckWaits);
            if let Ok(permit) = gate.acquire().await {
                permit.forget();
            }
        }
    }

    /// This engine with a gate that each check of a form waits on after the hash of its binary (a test seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_check_gate(mut self, gate: Option<Arc<tokio::sync::Semaphore>>) -> Engine {
        self.check_gate = gate;
        self
    }

    /// The rest of [`Engine::spawn`] after [`Engine::check`], with no wait: the `busy` check of the slot, the table
    /// entry, the cgroup and the start.
    pub fn start_checked(&self, session: u64, form: &SpawnForm, checked: Checked) -> Result<(u64, Started), PrivError> {
        let Checked { spec, exec } = checked;
        let slot = if self.ids.range.is_some() { form.slot() } else { None };
        let id = {
            let mut table = lock(&self.table);
            if let Some(slot) = slot {
                if table.slots.contains(&slot) {
                    return Err(PrivError::Code(Code::Busy));
                }
                table.slots.insert(slot);
            }
            table.next += 1;
            let id = table.next;
            table.children.insert(id, Entry { session, control: None });
            id
        };
        let free_table = Arc::clone(&self.table);
        let on_free = move || {
            if let Some(slot) = slot {
                lock(&free_table).slots.remove(&slot);
            }
        };
        let (table, exited) = (Arc::clone(&self.table), Arc::clone(&self.exited));
        let on_exit = move || {
            lock(&table).children.remove(&id);
            exited.notify_waiters();
        };
        // `child_spec` refuses a form with no limits when the helper has a cgroup root (ruling R-3b-2): with a root,
        // each child has limits and a cgroup.
        let cgroup = match (&self.cgroup, form.limits()) {
            (Some(root), Some(limits)) => match root.make(&format!("child-{}-{id}", std::process::id()), &limits) {
                Ok(cgroup) => Some(cgroup),
                Err(error) => {
                    // No process started: the slot and the entry go at once.
                    tracing::warn!(error = %error, "the cgroup of a child cannot be made");
                    on_free();
                    on_exit();
                    return Err(PrivError::io("make the cgroup of a child", &error));
                }
            },
            _ => None,
        };
        // `start` releases the slot and the entry itself, on each path (fix round 2, N4).
        let program = exec.map_or(child::Program::Path, |file| child::Program::Verified { file });
        // M-1: each spawn holds the lock, so the copy of the descriptor of a binary that one child inherits is never
        // open while another child forks.
        let started = {
            let _spawns = self.exec_lock.lock().unwrap_or_else(PoisonError::into_inner);
            child::start(&spec, program, cgroup, Arc::clone(&self.timer), self.events.clone(), self.start_fault(), (on_exit, on_free))?
        };
        if let Some(entry) = lock(&self.table).children.get_mut(&id) {
            entry.control = Some(started.control.clone());
        }
        Ok((id, started))
    }

    /// Sends `sig` to the child `id` of the session `session`.
    ///
    /// # Errors
    ///
    /// `not_owned` for an id that the engine did not give in this session or that it already reaped.
    pub async fn signal(&self, session: u64, id: u64, sig: Sig) -> Result<(), PrivError> {
        let control = {
            let table = lock(&self.table);
            table.children.get(&id).filter(|entry| entry.session == session).and_then(|entry| entry.control.clone())
        };
        let Some(control) = control else { return Err(PrivError::Code(Code::NotOwned)) };
        let (done, sent) = oneshot::channel();
        if control.send(ChildCmd::Signal(sig, done)).is_err() {
            return Err(PrivError::Code(Code::NotOwned));
        }
        match sent.await {
            Ok(true) => Ok(()),
            _ => Err(PrivError::Code(Code::NotOwned)),
        }
    }

    /// Stops the child `id`: SIGTERM, then SIGKILL after 15 s on the timer.
    pub fn stop(&self, id: u64) {
        if let Some(control) = lock(&self.table).children.get(&id).and_then(|entry| entry.control.clone()) {
            let _ = control.send(ChildCmd::Stop);
        }
    }

    /// Stops each child of the session `session`.
    pub fn stop_session(&self, session: u64) {
        let controls: Vec<_> = lock(&self.table)
            .children
            .values()
            .filter(|entry| entry.session == session)
            .filter_map(|entry| entry.control.clone())
            .collect();
        for control in controls {
            let _ = control.send(ChildCmd::Stop);
        }
    }

    /// Ends when the table has no child.
    pub async fn wait_no_children(&self) {
        let mut told = false;
        loop {
            let notified = self.exited.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let children = lock(&self.table).children.len();
            if children == 0 {
                return;
            }
            if !told {
                told = true;
                let _ = self.events.send(RunEvent::WaitingForChildren { children });
            }
            notified.await;
        }
    }

    /// The reap of leftover shards (ruling 19). It ends when each shard that it killed is gone (or at
    /// [`reap::REAP_WAIT`]), so that a start after it does not find the data directory lock of a dying shard. The
    /// helper's `Hello` and the direct start both reap through this.
    pub async fn reap(&self) -> Vec<u32> {
        let reaped = reap::reap(&self.root, &self.root_path, self.ids, self.read_stats()).await;
        let all: Vec<reap::Killed> = reaped.shards.iter().chain(&reaped.group_wait).copied().collect();
        reap::wait_gone(&all).await;
        reaped.shards.into_iter().map(|one| one.pid).collect()
    }

    /// The uid and the gid of the owner of a sealed build: root in the helper.
    fn root_ids(&self) -> (u32, u32) {
        self.ids.effective((self.ids.root_uid, 0))
    }

    /// Makes `builds/tmp-<n>/`, mode 0700, of the slot `slot` (ruling 28).
    pub async fn make_build_dir(&self, n: u32, slot: u32) -> Result<(), PrivError> {
        let (root, ids) = (Arc::clone(&self.root), self.ids);
        // An `n` that a `MakeBuildDir` already made keeps its slot: a second one would change the slot that the seal
        // checks (fix round 2, N1).
        if lock(&self.table).build_slots.contains_key(&n) {
            return Err(PrivError::Code(Code::Busy));
        }
        let made = joined(
            ferrobase_spawn::spawn_blocking(move || {
                let (uid, gid) = if ids.range.is_some() { ids.effective(ids.ids_of(Owner::Slot(slot))?) } else { ids.effective((0, 0)) };
                let builds = builds_dir(&root, &ids)?;
                let name = format!("tmp-{n}");
                fsat::mkdir_at(&builds, OsStr::new(&name), 0o700).map_err(|error| io_code("makeBuildDir", &error))?;
                let dir = fsat::open_dir(&builds, OsStr::new(&name)).map_err(|error| io_code("makeBuildDir", &error))?;
                fsat::chown_fd(&dir, uid, gid).map_err(|error| io_code("makeBuildDir", &error))?;
                fsat::chmod_fd(&dir, 0o700).map_err(|error| io_code("makeBuildDir", &error))
            })
            .await,
        );
        if made.is_ok() {
            lock(&self.table).build_slots.insert(n, slot);
        }
        made
    }

    /// Seals the output `builds/tmp-<n>/out/` (rulings 10 and 28): makes `tmp-<n>` of root, then the tree read-only of
    /// root, each directory before its entries are listed, and refuses a tree with a link, a hard-linked file or a
    /// special file; hashes each entry of the locked tree; reads `buildId` and `inputs` of `build.json` (at most 1 MiB);
    /// renames the tree to `builds/<key>/`, with the hash of the tree (not the `buildId` that the job wrote) and the hash
    /// of the inputs as the key (or drops it when that name exists: an equal tree), and removes `tmp-<n>`. While a child
    /// of the slot of `MakeBuildDir { n, slot }`
    /// lives, the seal is `busy` (security review, fix 4): no process of the job may still write in the tree. A tree whose
    /// file sizes (at the lock) add up to more than `max_mb` MiB, or with more than [`MAX_SEAL_ENTRIES`] entries, is
    /// `limit`; a file that gives more or fewer bytes than its size at the lock is `bad_path` (fix round 1, I1). A
    /// `max_mb` above [`MAX_SEAL_MB`] is `limit` before any step.
    pub async fn seal_build(&self, n: u32, max_mb: u64) -> Result<SealedBuild, PrivError> {
        // The router gives `max_mb`; the helper (root) takes no more than its own cap (fix round 2).
        if max_mb > MAX_SEAL_MB {
            return Err(PrivError::Code(Code::Limit));
        }
        let bounds = SealBounds::of(max_mb, self.seal_entries(), self.read_stats());
        // The slot of the build is busy for the whole seal: no job starts on it and opens a file of a part that is not
        // locked yet (fix round 2, N2).
        let slot = {
            let mut table = lock(&self.table);
            let slot = table.build_slots.get(&n).copied();
            if let Some(slot) = slot {
                if table.slots.contains(&slot) {
                    return Err(PrivError::Code(Code::Busy));
                }
                table.slots.insert(slot);
            }
            slot
        };
        self.seal_gate(n).await;
        let (root, ids, owner) = (Arc::clone(&self.root), self.ids, self.root_ids());
        let sealed = joined(ferrobase_spawn::spawn_blocking(move || seal(&root, &ids, owner, n, bounds)).await);
        let mut table = lock(&self.table);
        if let Some(slot) = slot {
            table.slots.remove(&slot);
        }
        if sealed.is_ok() {
            table.build_slots.remove(&n);
        }
        sealed
    }

    /// Deletes `builds/<name>/` (ruling 28).
    pub async fn delete_build(&self, name: BuildName) -> Result<(), PrivError> {
        let (root, ids) = (Arc::clone(&self.root), self.ids);
        if let BuildName::Tmp(n) = &name {
            lock(&self.table).build_slots.remove(n);
        }
        joined(
            ferrobase_spawn::spawn_blocking(move || {
                let builds = builds_dir(&root, &ids)?;
                let gone = match &name {
                    BuildName::Tmp(_) => name.dir_name(),
                    // A sealed build leaves the store by a rename before the delete makes it writable (checklist 5):
                    // a reader of `builds/<key>/` never sees a part that is writable or half removed.
                    BuildName::Key(key) => moved_out(&builds, key)?,
                };
                fsat::remove_tree(&builds, OsStr::new(&gone)).map_err(|error| io_code("deleteBuild", &error))
            })
            .await,
        )
    }

    /// The names of `builds/`, at most 10 000; another entry is not listed. The read stops after 10 001 names, so with
    /// more entries the list holds the lowest names of those that were read, not of the whole directory: which builds it
    /// holds depends on the order in which the file system gives the names, and can differ between two calls. Effect over
    /// the bound: the sweep does not delete a build that is not listed, the start does not delete an unfinished build that
    /// is not listed, and `restore_build` answers that such a build is gone, so the open builds it again.
    pub async fn list_builds(&self) -> Result<Vec<BuildName>, PrivError> {
        let (root, ids, stats) = (Arc::clone(&self.root), self.ids, self.read_stats());
        joined(
            ferrobase_spawn::spawn_blocking(move || {
                let builds = builds_dir(&root, &ids)?;
                // Ruling 36 of plan 9-3: batches of at most LIST_BATCH names, and the read stops at MAX_LIST + 1 names
                // (an entry past them is not read), so no read lists a large `builds/` whole.
                let listed = |error: io::Error| io_code("listBuilds", &error);
                let mut batches = fsat::Batches::open(&builds, stats.as_deref()).map_err(listed)?;
                let (mut read, mut out) = (0_usize, Vec::new());
                while read <= MAX_LIST {
                    let batch = batches.next_at_most(MAX_LIST + 1 - read).map_err(listed)?;
                    if batch.is_empty() {
                        break;
                    }
                    read += batch.len();
                    out.extend(batch.iter().filter_map(|name| BuildName::parse(&fsat::text_of(name))));
                }
                out.sort();
                out.truncate(MAX_LIST);
                Ok(out)
            })
            .await,
        )
    }
}

/// `io`, with one `warn` line that names the op and the error of the system.
fn io_code(op: &'static str, error: &io::Error) -> PrivError {
    tracing::warn!(op, error = %error, "a step of the helper failed");
    PrivError::io(op, error)
}

/// The most names that [`moved_out`] tries.
const MOVE_TRIES: u32 = 1000;

/// Renames `builds/<key>/` to the first absent `tmp-<m>` with `m` from [`FIRST_DELETE_NUMBER`] (the router's own build
/// numbers stay below it), and gives that name. The top is 0755 of its owner first: macOS refuses the rename of a
/// directory that the process cannot write, also in the same parent (`EACCES`, shown on macos-15); Linux does not.
fn moved_out(builds: &OwnedFd, key: &BuildKey) -> Result<String, PrivError> {
    for m in (FIRST_DELETE_NUMBER..).take(usize::try_from(MOVE_TRIES).unwrap_or(usize::MAX)) {
        let name = BuildName::Tmp(m).dir_name();
        if fsat::facts_at(builds, OsStr::new(&name)).map_err(|error| io_code("deleteBuild", &error))?.is_some() {
            continue;
        }
        // Safe while the build still has its store name: the router asks for this delete only after its sweep marked
        // the build as deleting, with no use running and no org that names it (`Builds::sweep`), so no reader opens it
        // again. The write bit is of the owner only (root, or the router's uid in `Direct` mode, which owns the
        // directory and can change its mode anyway); the other bits stay read-only.
        let top = fsat::open_dir(builds, OsStr::new(key.as_str())).map_err(|error| io_code("deleteBuild", &error))?;
        fsat::chmod_fd(&top, 0o755).map_err(|error| io_code("deleteBuild", &error))?;
        nix::fcntl::renameat(builds, key.as_str(), builds, name.as_str())
            .map_err(|errno| io_code("deleteBuild", &fsat::io_error(errno)))?;
        return Ok(name);
    }
    Err(PrivError::Code(Code::Busy))
}

/// The descriptor of `builds/`: a directory of `root_uid` (root in the helper), reached with no follow of a link.
fn builds_dir(root: &OwnedFd, ids: &UidMap) -> Result<OwnedFd, PrivError> {
    uids::reach(root, &[("builds".to_string(), Holder::Root)], ids)
}

/// The seal of the output `builds/tmp-<n>/out/` with the owner `owner` and the bound `max_mb` of the file sizes.
fn seal(root: &OwnedFd, ids: &UidMap, owner: (u32, u32), n: u32, mut bounds: SealBounds) -> Result<SealedBuild, PrivError> {
    let builds = builds_dir(root, ids)?;
    let name = format!("tmp-{n}");
    let tmp = fsat::open_dir(&builds, OsStr::new(&name)).map_err(|_| PrivError::Code(Code::BadPath))?;
    let top = fsat::facts_of(&tmp).map_err(|error| io_code("sealBuild", &error))?;
    if top.uid != ids.root_uid && !ids.may_hold(top.uid) {
        return Err(PrivError::Code(Code::BadPath));
    }
    // `tmp-<n>` is of the slot until here. A process of the slot that could still write in it could put another tree
    // in the name `out` after the seal of `out` and before its rename, so it is of `owner`, 0700, first.
    fsat::chown_fd(&tmp, owner.0, owner.1).map_err(|error| io_code("sealBuild", &error))?;
    fsat::chmod_fd(&tmp, 0o700).map_err(|error| io_code("sealBuild", &error))?;
    let dir = fsat::open_dir(&tmp, OsStr::new(BUILD_OUT)).map_err(|_| PrivError::Code(Code::BadPath))?;
    // Each directory is locked (of root, 0555; the top 0755 until its rename) before its entries are listed: a process
    // of the job can then add no entry to a part that is sealed (security review, fix 4). A refused tree stays locked;
    // `DeleteBuild` removes it.
    let mut hash = TreeHash::new();
    seal_tree(&dir, owner, 0, b"", &mut hash, &mut bounds)?;
    let bytes = match fsat::read_at(&dir, OsStr::new(BUILD_JSON), MAX_BUILD_JSON) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Err(PrivError::Code(Code::BadName)),
        Err(_) => return Err(PrivError::Code(Code::BadPath)),
    };
    let manifest: Value = ferrobase_json::from_slice(&bytes).map_err(|_| PrivError::Code(Code::BadName))?;
    let build_id = manifest.get("buildId").and_then(Value::as_str).unwrap_or_default().to_string();
    if !is_build_id(&build_id) {
        return Err(PrivError::Code(Code::BadName));
    }
    let inputs = manifest.get("inputs").cloned().unwrap_or(Value::Null);
    // The job wrote `build.json`, so its `buildId` is a claim only: the key names the sealed bytes (the carried finding
    // of the Task 3b review). An equal key is then an equal tree, and the drop of the new copy below loses nothing.
    let key = BuildKey::of(&hash.finish(), &inputs).ok_or(PrivError::Code(Code::BadName))?;
    let exists = fsat::facts_at(&builds, OsStr::new(key.as_str())).map_err(|error| io_code("sealBuild", &error))?.is_some();
    if !exists {
        nix::fcntl::renameat(&tmp, BUILD_OUT, &builds, key.as_str()).map_err(|errno| io_code("sealBuild", &fsat::io_error(errno)))?;
        // A directory that moves to another parent must be writable for the process (rename(2), `EACCES`): in `Direct`
        // mode the router is not root, so the top is 0555 only after the move.
        fsat::chmod_fd(&dir, 0o555).map_err(|error| io_code("sealBuild", &error))?;
    }
    drop(dir);
    drop(tmp);
    // `tmp-<n>` goes with what the build left beside its output, and with the output when an equal tree has the key.
    fsat::remove_tree(&builds, OsStr::new(&name)).map_err(|error| io_code("sealBuild", &error))?;
    Ok(SealedBuild { key, build_id, inputs })
}

/// Opens the directory `name` of `dir` and checks that it is the one of `found`.
fn opened_dir(dir: &OwnedFd, name: &OsStr, found: &Facts) -> Result<OwnedFd, PrivError> {
    let child = fsat::open_dir(dir, name).map_err(|_| PrivError::Code(Code::BadPath))?;
    let opened = fsat::facts_of(&child).map_err(|error| io_code("sealBuild", &error))?;
    if opened.id != found.id {
        return Err(PrivError::Code(Code::BadPath));
    }
    Ok(child)
}

/// The first bytes of the hash of a tree: a change of the form of the hash gives other ids.
const TREE_ID_TAG: &[u8] = b"ferrobase-router sealed tree 1\0";

/// The id of a sealed tree while the seal walks it: the lower hex SHA-256 of each entry in the order of its whole path
/// (bytes), each as a kind byte (`d` or `f`), the length and the bytes of its path, and for a file its size and its
/// SHA-256. `build.json` is an entry too. The walk gives the entries in that order ([`seal_tree`]), so the hash holds
/// no list of the tree (ruling 36 of plan 9-3); the id is the same as that of a sort of all the paths.
struct TreeHash(Sha256);

impl TreeHash {
    /// The hash of a tree with no entry yet.
    fn new() -> TreeHash {
        let mut hasher = Sha256::new();
        hasher.update(TREE_ID_TAG);
        TreeHash(hasher)
    }

    /// Adds the entry `path`: a directory (`None`), or a file of its size and SHA-256.
    fn add(&mut self, path: &[u8], file: Option<(u64, [u8; 32])>) {
        self.0.update(if file.is_some() { b"f" } else { b"d" });
        self.0.update(u64::try_from(path.len()).unwrap_or(u64::MAX).to_be_bytes());
        self.0.update(path);
        if let Some((size, digest)) = file {
            self.0.update(size.to_be_bytes());
            self.0.update(digest);
        }
    }

    /// The id: lower hex.
    fn finish(self) -> String {
        self.0.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// One step of the walk of a directory of the seal, in the order of the hash: the entry `name` itself, or (`tree`) the
/// tree below the directory `name`.
struct SealStep {
    /// The bytes that order the step: the name, and for the tree below a directory the name and `/`. Each path of the
    /// tree below `n` starts with `n/`, and no other name of the directory does, so this order of the steps is the
    /// order of the whole paths (`a` < `a-c` < `a/b`, as `-` is below `/`).
    order: Vec<u8>,
    name: std::ffi::CString,
    found: Facts,
    tree: bool,
}

/// The bounds of one seal (fix round 1, I1): the sum of the file sizes, from the `fstat` of each file after its lock,
/// and the count of entries ([`MAX_SEAL_ENTRIES`]). The job writes the tree, so without them a sparse file or a tree of
/// many entries would keep the seal (and the sweep lock of the router) for an unbounded time.
struct SealBounds {
    max_bytes: u64,
    bytes: u64,
    max_entries: usize,
    /// The names that the listings of the tree gave so far (each entry of the tree once, at its listing).
    listed: usize,
    /// The counts of the directory reads, which a test owns.
    stats: Option<Arc<ReadStats>>,
}

impl SealBounds {
    /// The bounds of a seal with `builds.maxMb` = `max_mb` and at most `max_entries` entries; `stats` gets the counts
    /// of the directory reads.
    fn of(max_mb: u64, max_entries: usize, stats: Option<Arc<ReadStats>>) -> SealBounds {
        SealBounds { max_bytes: max_mb.saturating_mul(1 << 20), bytes: 0, max_entries, listed: 0, stats }
    }

    /// The names of the directory `dir`, read in batches of at most [`fsat::LIST_BATCH`] names (ruling 36 of plan 9-3)
    /// with the room that the entry bound leaves for the whole tree; `limit` when the directory has more. The read
    /// stops at the bound, so the names that the open levels of the walk hold are never more than the bound.
    fn list(&mut self, dir: &OwnedFd) -> Result<Vec<std::ffi::CString>, PrivError> {
        let read = |error: io::Error| io_code("sealBuild", &error);
        let mut batches = fsat::Batches::open(dir, self.stats.as_deref()).map_err(read)?;
        let mut names = Vec::new();
        loop {
            let room = self.max_entries.saturating_sub(self.listed);
            let batch = batches.next_at_most(room.saturating_add(1)).map_err(read)?;
            if batch.is_empty() {
                return Ok(names);
            }
            if batch.len() > room {
                return Err(PrivError::Code(Code::Limit));
            }
            self.listed = self.listed.saturating_add(batch.len());
            names.extend(batch);
        }
    }

    /// Adds a file of `size` bytes; `limit` when the sum passes the bound.
    fn add(&mut self, size: u64) -> Result<(), PrivError> {
        self.bytes = self.bytes.saturating_add(size);
        if self.bytes > self.max_bytes {
            return Err(PrivError::Code(Code::Limit));
        }
        Ok(())
    }
}

/// The size (from the `fstat` after the lock) and the SHA-256 of the locked file `fd` (whose identity is `id`): it reads
/// that size and no more, so `bad_path` when the file gives more or fewer bytes, or has another size after the read.
fn file_digest(fd: OwnedFd, id: (u64, u64), bounds: &mut SealBounds) -> Result<(u64, [u8; 32]), PrivError> {
    let locked = fsat::facts_of(&fd).map_err(|error| io_code("sealBuild", &error))?;
    if locked.id != id {
        return Err(PrivError::Code(Code::BadPath));
    }
    bounds.add(locked.size)?;
    let check = fd.try_clone().map_err(|error| io_code("sealBuild", &error))?;
    let digest = fsat::sha256_exact(fd, locked.size).map_err(|error| match error.kind() {
        io::ErrorKind::InvalidData => PrivError::Code(Code::BadPath),
        _ => io_code("sealBuild", &error),
    })?;
    if fsat::facts_of(&check).map_err(|error| io_code("sealBuild", &error))?.size != locked.size {
        return Err(PrivError::Code(Code::BadPath));
    }
    Ok((locked.size, digest))
}

/// The path `name` below `prefix`, with `/`.
fn joined_path(prefix: &[u8], name: &OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut path = prefix.to_vec();
    if !path.is_empty() {
        path.push(b'/');
    }
    path.extend_from_slice(name.as_bytes());
    path
}

/// Makes `dir` and the tree below it read-only of `owner`: `dir` first (0555, before its entries are listed), then each
/// file 0444 and each directory the same way. A link, a hard-linked file or a special file is `bad_path`. Each file is
/// changed through its own descriptor, opened with `O_NOFOLLOW | O_NONBLOCK` and checked again; after the lock its
/// bytes are hashed through that descriptor into `hash` (with the path below `prefix`), each directory too. The names
/// of one directory are read in batches, then put in the order of the whole paths ([`SealStep`]), so the hash takes
/// each entry in that order and no list of the tree is kept. A tree over `bounds` (its bytes or its entries) is
/// `limit`.
fn seal_tree(
    dir: &OwnedFd,
    owner: (u32, u32),
    depth: usize,
    prefix: &[u8],
    hash: &mut TreeHash,
    bounds: &mut SealBounds,
) -> Result<(), PrivError> {
    if depth >= MAX_DEPTH {
        return Err(PrivError::Code(Code::BadPath));
    }
    fsat::chown_fd(dir, owner.0, owner.1).map_err(|error| io_code("sealBuild", &error))?;
    // The top stays writable for `owner` (root, or the router in `Direct` mode) for its rename to `builds/<key>/`; no
    // process of the slot can write in a directory of `owner` with 0755.
    let mode = if depth == 0 { 0o755 } else { 0o555 };
    fsat::chmod_fd(dir, mode).map_err(|error| io_code("sealBuild", &error))?;
    // The bound counts the names of the whole tree, also those of the directories above that are not done yet (fix
    // round 3): a tree of many levels cannot hold the bound at each level.
    let mut steps = Vec::new();
    for name in bounds.list(dir)? {
        let Some(found) = fsat::facts_at(dir, fsat::os(&name)).map_err(|error| io_code("sealBuild", &error))? else { continue };
        let order = name.to_bytes().to_vec();
        if found.kind == Kind::Dir {
            let mut below = order.clone();
            below.push(b'/');
            steps.push(SealStep { order: below, name: name.clone(), found, tree: true });
        }
        steps.push(SealStep { order, name, found, tree: false });
    }
    steps.sort_by(|a, b| a.order.cmp(&b.order));
    for SealStep { name, found, tree, .. } in steps {
        let name = fsat::os(&name);
        let path = joined_path(prefix, name);
        if tree {
            let child = opened_dir(dir, name, &found)?;
            seal_tree(&child, owner, depth + 1, &path, hash, bounds)?;
            continue;
        }
        let (fd, mode) = match found.kind {
            Kind::Dir => {
                hash.add(&path, None);
                continue;
            }
            Kind::File if found.nlink == 1 => {
                let flags = nix::fcntl::OFlag::O_RDONLY
                    | nix::fcntl::OFlag::O_NOFOLLOW
                    | nix::fcntl::OFlag::O_NONBLOCK
                    | nix::fcntl::OFlag::O_CLOEXEC;
                let fd = nix::fcntl::openat(dir, name, flags, nix::sys::stat::Mode::empty()).map_err(|_| PrivError::Code(Code::BadPath))?;
                let opened = fsat::facts_of(&fd).map_err(|error| io_code("sealBuild", &error))?;
                if opened.id != found.id || opened.kind != Kind::File || opened.nlink != 1 {
                    return Err(PrivError::Code(Code::BadPath));
                }
                (fd, 0o444)
            }
            Kind::File | Kind::Link | Kind::Socket | Kind::Special => return Err(PrivError::Code(Code::BadPath)),
        };
        fsat::chown_fd(&fd, owner.0, owner.1).map_err(|error| io_code("sealBuild", &error))?;
        fsat::chmod_fd(&fd, mode).map_err(|error| io_code("sealBuild", &error))?;
        let file = file_digest(fd, found.id, bounds)?;
        hash.add(&path, Some(file));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use serde_json::json;

    use super::{BuildKey, FIRST_DELETE_NUMBER, fsat, moved_out};
    use crate::build_key::BuildName;

    /// The rename out of the store of a sealed build (top 0555) makes the top 0755 of its owner first: macOS refuses
    /// the rename of a directory that the process cannot write, also in the same parent (`EACCES` on macos-15); Linux
    /// takes it, so on Linux this mode is the only trace of the step. Its files stay read-only.
    #[test]
    fn the_move_out_of_a_sealed_build_makes_its_top_writable_for_its_owner_first() {
        let parent = ferrobase_testlog::private_tempdir();
        let builds_path = parent.path().join("builds");
        std::fs::create_dir(&builds_path).unwrap();
        let key = BuildKey::of(&"0".repeat(64), &json!({})).unwrap();
        let top = builds_path.join(key.as_str());
        std::fs::create_dir(&top).unwrap();
        std::fs::write(top.join("build.json"), "{}").unwrap();
        std::fs::set_permissions(top.join("build.json"), std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::set_permissions(&top, std::fs::Permissions::from_mode(0o555)).unwrap();
        let builds = fsat::open_dir(std::fs::File::open(parent.path()).unwrap(), std::ffi::OsStr::new("builds")).unwrap();

        let name = moved_out(&builds, &key).unwrap();
        assert_eq!(name, BuildName::Tmp(FIRST_DELETE_NUMBER).dir_name());
        assert!(!top.exists(), "the store name is gone");
        let moved = builds_path.join(&name);
        let mode = |path: &std::path::Path| std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&moved), 0o755, "the top is writable for its owner only");
        assert_eq!(mode(&moved.join("build.json")), 0o444, "the files stay read-only");
    }
}
