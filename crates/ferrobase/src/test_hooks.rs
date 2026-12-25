//! Test hooks of the binary (feature `test-support`). A test of the binary turns each on with an environment
//! variable, so that it can wait on events in place of time. Each hook does nothing when its variable is not set.
//!
//! The hooks of the native engines of a dev session ([`NativeHooks`], part 5e) and the count of the files that the dev
//! server read for a request ([`file_reads`]) are for the tests in the process.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::Duration,
};

use ferrobase_build::Platform;
use tokio::sync::{mpsc, oneshot};

use crate::dev::change::{ChangeSource, Waiting};
use crate::dev::frames::ClientPlatform;
use crate::dev::session::{BackendHooks, NativeGates};
use crate::dev::symbolicate::NativeMaps;

/// Each file that the dev server read from the disk for a request ([`crate::dev::read_for_request`]).
static READS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Records a read of `path` for a request.
pub(crate) fn record_read(path: &Path) {
    READS.lock().unwrap_or_else(PoisonError::into_inner).push(path.to_path_buf());
}

/// The count of the files below `root` that the dev server read from the disk for a request. The count is by
/// directory, so that the tests of one process, each on its own copy of an app, do not count the reads of the others.
#[must_use]
pub fn file_reads(root: &Path) -> usize {
    READS.lock().unwrap_or_else(PoisonError::into_inner).iter().filter(|path| path.starts_with(root)).count()
}

/// A task of a native engine that a test holds: the loop tells the test, and waits for the release.
type TaskHold = (oneshot::Sender<()>, oneshot::Receiver<()>);

/// The test hooks of the native engines of one dev session (part 5e). A clone shares them.
#[derive(Clone, Default)]
pub struct NativeHooks {
    holds: Arc<Mutex<BTreeMap<ClientPlatform, TaskHold>>>,
    ticks: Arc<Mutex<Option<mpsc::Receiver<()>>>>,
    boundary: Arc<Mutex<Option<String>>>,
    gates: Arc<OnceLock<NativeGates>>,
    maps: Arc<OnceLock<Arc<Mutex<NativeMaps>>>>,
}

impl NativeHooks {
    /// The next task of the engine of `platform` waits after its build, with the lock of the engine held, before the
    /// loop goes on. The receiver ends when the task waits; it goes on when the test sends on (or drops) the sender.
    ///
    /// # Panics
    ///
    /// For a platform that the session cannot have.
    #[must_use]
    pub fn hold_native_task(&self, platform: Platform) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (held, on_held) = oneshot::channel();
        let (release, on_release) = oneshot::channel();
        let platform = ClientPlatform::of(platform).expect("a native platform");
        self.holds.lock().unwrap_or_else(PoisonError::into_inner).insert(platform, (held, on_release));
        (on_held, release)
    }

    /// The progress ticks of the next multipart bundle answer come from the returned sender, not from the interval.
    #[must_use]
    pub fn bundle_ticks(&self) -> mpsc::Sender<()> {
        let (sender, receiver) = mpsc::channel(16);
        *self.ticks.lock().unwrap_or_else(PoisonError::into_inner) = Some(receiver);
        sender
    }

    /// The next multipart bundle answer has the boundary `boundary`, not a random one.
    pub fn next_boundary(&self, boundary: &str) {
        *self.boundary.lock().unwrap_or_else(PoisonError::into_inner) = Some(boundary.to_string());
    }

    /// How many times the engine of `platform` that runs now lowered a whole chunk; 0 with no engine.
    pub async fn lowerings(&self, platform: Platform) -> usize {
        let Some(gate) = ClientPlatform::of(platform).and_then(|platform| self.gates.get()?.get(&platform).cloned()) else { return 0 };
        gate.lowerings().await
    }

    /// Holds the next bundle request of the engine of `platform` after it took its build and before its lowering step
    /// (`DevNative::hold_next_bundle`): the receiver gets the build number, and the request goes on when the test sends
    /// on (or drops) the sender.
    ///
    /// # Panics
    ///
    /// When the session has no engine of `platform` that runs.
    pub async fn hold_next_bundle(&self, platform: Platform) -> (oneshot::Receiver<u64>, oneshot::Sender<()>) {
        let gate = ClientPlatform::of(platform)
            .and_then(|platform| self.gates.get()?.get(&platform).cloned())
            .expect("the session has an engine of the platform");
        gate.hold_next_bundle().await.expect("the engine runs")
    }

    /// The text of each map of a native bundle that the session keeps for `/symbolicate`.
    #[must_use]
    pub fn kept_bundle_maps(&self) -> Vec<String> {
        self.kept(NativeMaps::bundle_maps)
    }

    /// The text of each map of a native patch that the session keeps for `/symbolicate`.
    #[must_use]
    pub fn kept_patch_maps(&self) -> Vec<String> {
        self.kept(NativeMaps::patch_maps)
    }

    /// How many times a kept map was parsed for `/symbolicate`, all together.
    #[must_use]
    pub fn symbolicate_parses(&self) -> usize {
        let Some(maps) = self.maps.get() else { return 0 };
        maps.lock().unwrap_or_else(PoisonError::into_inner).parses()
    }

    fn kept(&self, read: impl FnOnce(&NativeMaps) -> Vec<Arc<str>>) -> Vec<String> {
        let Some(maps) = self.maps.get() else { return Vec::new() };
        let maps = maps.lock().unwrap_or_else(PoisonError::into_inner);
        read(&maps).iter().map(ToString::to_string).collect()
    }

    /// Gives the hooks the maps of the session.
    pub(crate) fn set_maps(&self, maps: Arc<Mutex<NativeMaps>>) {
        let _ = self.maps.set(maps);
    }

    /// Gives the hooks the engines of the session.
    pub(crate) fn set_gates(&self, gates: NativeGates) {
        let _ = self.gates.set(gates);
    }

    /// The hold of the next task of the engine of `platform`, when the test asked for one: tells the test and waits.
    pub(crate) async fn task_held(&self, platform: ClientPlatform) {
        let hold = self.holds.lock().unwrap_or_else(PoisonError::into_inner).remove(&platform);
        if let Some((held, release)) = hold {
            // A test that is gone has no one to tell, and a dropped sender releases the task.
            let _ = held.send(());
            let _ = release.await;
        }
    }

    /// The ticks that the test gives the next multipart answer, when it asked for them.
    pub(crate) fn take_ticks(&self) -> Option<mpsc::Receiver<()>> {
        self.ticks.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// The boundary that the test gives the next multipart answer, when it asked for one.
    pub(crate) fn take_boundary(&self) -> Option<String> {
        self.boundary.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// The variable of [`grant_fault`].
const GRANT_FAULT: &str = "FERROBASE_TEST_GRANT_FAULT";

/// A step of a grant change on a running server that a test changes (plan 4f, Task 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GrantFault {
    /// The swap of the pool generation fails.
    Swap,
    /// The change waits inside its blocking work for one line on `<data>/test-gate.sock`.
    Gate,
}

/// The fault that `FERROBASE_TEST_GRANT_FAULT` names now (`swap` or `gate`). The variable is read at each use.
pub(crate) fn grant_fault() -> Option<GrantFault> {
    match std::env::var(GRANT_FAULT).ok().as_deref() {
        Some("swap") => Some(GrantFault::Swap),
        Some("gate") => Some(GrantFault::Gate),
        _ => None,
    }
}

/// The gate of [`GrantFault::Gate`]: binds the socket `path`, logs `grant_change_gate`, and blocks until one line comes on
/// one connection.
///
/// # Errors
/// The socket cannot be bound or read.
pub(crate) fn grant_gate(path: &Path) -> std::io::Result<()> {
    use std::io::BufRead as _;
    let remove = || match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    };
    remove()?;
    let listener = std::os::unix::net::UnixListener::bind(path)?;
    tracing::info!(event = "grant_change_gate", "grant_change_gate: the grant change waits for a line on {}", path.display());
    let (stream, _) = listener.accept()?;
    let mut line = String::new();
    std::io::BufReader::new(stream).read_line(&mut line)?;
    remove()
}

/// The variable of [`rust_seed_limit`].
const SEED_LIMIT_OF: &str = "FERROBASE_TEST_SEED_LIMIT_OF";

/// The call limit of the Rust seed of `package`: `limit`, or the default limit when `FERROBASE_TEST_SEED_LIMIT_OF` names
/// another package. A test of the limit sets a short one for the seed that never returns; each other seed of its run does
/// real work, and must not have to end in that time. The variable is read at each use.
pub(crate) fn rust_seed_limit(package: &str, limit: Duration) -> Duration {
    match std::env::var(SEED_LIMIT_OF) {
        Ok(named) if named != package => Duration::from_millis(crate::seed_settings::DEFAULT_LIMIT_MS),
        _ => limit,
    }
}

/// The variable of [`stop_fault`].
const STOP_FAULT: &str = "FERROBASE_TEST_STOP_FAULT";

/// True when `FERROBASE_TEST_STOP_FAULT` names the org `org` (plan 9-1, Task 6): the close of that org of a shard ends
/// with a `StopError` after its instance closed in order, as a stop that did not end in order would. The variable is
/// read at each use.
pub(crate) fn stop_fault(org: &str) -> bool {
    std::env::var(STOP_FAULT).is_ok_and(|named| named == org)
}

/// The variable of [`hold_schema_evaluation`].
const HOLD_SCHEMA_EVALUATION: &str = "FERROBASE_TEST_HOLD_SCHEMA_EVALUATION";

/// The variable of [`time_limit_on_stdin`].
const TIME_LIMIT_ON_STDIN: &str = "FERROBASE_TEST_TIME_LIMIT_ON_STDIN";

/// The variable of [`dev_end_on_stdin`].
const DEV_END_ON_STDIN: &str = "FERROBASE_TEST_DEV_END_ON_STDIN";

/// The variable of [`dev_hold_write_on_stdin`].
const DEV_HOLD_WRITE_ON_STDIN: &str = "FERROBASE_TEST_DEV_HOLD_WRITE_ON_STDIN";

/// The variable of [`hold_batch_on_stdin`].
const DEV_HOLD_BATCH_ON_STDIN: &str = "FERROBASE_TEST_DEV_HOLD_BATCH_ON_STDIN";

/// The text that a `schema.ts` holds to be held when the variable of [`hold_schema_evaluation`] is `marked`.
const HOLD_MARK: &str = "ferrobase_test_hold";

/// A change source that ends when the test hook of [`dev_end_on_stdin`] fires.
struct EndingSource {
    inner: Box<dyn ChangeSource>,
    end: tokio::sync::oneshot::Receiver<()>,
    ended: bool,
}

impl ChangeSource for EndingSource {
    fn next(&mut self) -> Pin<Box<dyn Future<Output = Option<Waiting>> + Send + '_>> {
        Box::pin(async move {
            if self.ended {
                return None;
            }
            tokio::select! {
                biased;
                _ = &mut self.end => {
                    self.ended = true;
                    None
                }
                waiting = self.inner.next() => waiting,
            }
        })
    }

    fn waiting(&self) -> bool {
        self.inner.waiting()
    }
}

/// With the variable set: `source` ends when a line comes on stdin (or stdin ends), after the hook held a write of the
/// running database and fired the limit of each stop. So the loop of `ferrobase dev` ends and its stop of the backend
/// fails at once, with a thread that still waits for the held write. The caller gives the hook the session's
/// [`BackendHooks`] through the returned sender. Without the variable: `source` as it is, and no sender.
pub(crate) fn dev_end_on_stdin(source: Box<dyn ChangeSource>) -> (Box<dyn ChangeSource>, Option<std::sync::mpsc::Sender<BackendHooks>>) {
    if std::env::var_os(DEV_END_ON_STDIN).is_none() {
        return (source, None);
    }
    let (hooks_sender, hooks) = std::sync::mpsc::channel::<BackendHooks>();
    let (end_sender, end) = tokio::sync::oneshot::channel();
    ferrobase_log::spawn_thread(move || {
        let Ok(hooks) = hooks.recv() else { return };
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        let release = hooks.hold_write();
        hooks.fire_stop_limit();
        tracing::info!("test hook: a write is held and the stop limit fired; the change source ends");
        let _ = end_sender.send(());
        // The write stays held until the process ends.
        let _release = release;
        loop {
            std::thread::park();
        }
    });
    (Box::new(EndingSource { inner: source, end, ended: false }), Some(hooks_sender))
}

/// With the variable set: at a line on stdin, the hook holds a write of the running database until the process ends, and
/// logs `test hook: a write is held`. A stop of the backend then waits for the write (up to its limit). The caller
/// gives the hook the session's [`BackendHooks`] through the returned sender. Without the variable: no sender.
pub(crate) fn dev_hold_write_on_stdin() -> Option<std::sync::mpsc::Sender<BackendHooks>> {
    std::env::var_os(DEV_HOLD_WRITE_ON_STDIN)?;
    let (hooks_sender, hooks) = std::sync::mpsc::channel::<BackendHooks>();
    ferrobase_log::spawn_thread(move || {
        let Ok(hooks) = hooks.recv() else { return };
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        let release = hooks.hold_write();
        tracing::info!("test hook: a write is held");
        // The write stays held until the process ends.
        let _release = release;
        loop {
            std::thread::park();
        }
    });
    Some(hooks_sender)
}

/// With the variable set: the batch turn of the loop of `ferrobase dev` waits for a line on stdin (or the end of stdin).
/// The wait is a blocking read on the thread of the loop, as a long synchronous step of a turn is. The hook logs
/// `test hook: the batch turn is held` first. After the end of stdin, no batch waits. Without the variable: nothing.
/// The hold blocks one worker of the runtime, as a long synchronous turn does. So a test of it needs the multi-thread
/// runtime with 2 or more workers (`Runtime::new` gives one for each CPU): with one worker, no listener can run.
pub(crate) fn hold_batch_on_stdin() {
    if std::env::var_os(DEV_HOLD_BATCH_ON_STDIN).is_none() {
        return;
    }
    tracing::info!("test hook: the batch turn is held");
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
}

/// Holds the evaluation of a `schema.ts` on its blocking thread, after its bundle `bundle`, until the process ends. It
/// logs `test hook: the schema evaluation is held` first. With the value `marked`, only a bundle with the text
/// `ferrobase_test_hold` is held (the schema of a batch after the start); with any other value, each one.
pub(crate) fn hold_schema_evaluation(bundle: &str) {
    let Some(value) = std::env::var_os(HOLD_SCHEMA_EVALUATION) else { return };
    if value == "marked" && !bundle.contains(HOLD_MARK) {
        return;
    }
    tracing::info!("test hook: the schema evaluation is held");
    loop {
        // `park` can return with no `unpark`; the hold has no end.
        std::thread::park();
    }
}

/// With the variable set: a future that ends when a line comes on stdin (or stdin ends), which the time limit waits
/// for in place of its time.
pub(crate) fn time_limit_on_stdin() -> Option<impl Future<Output = ()>> {
    std::env::var_os(TIME_LIMIT_ON_STDIN)?;
    let (sender, receiver) = tokio::sync::oneshot::channel::<()>();
    ferrobase_log::spawn_thread(move || {
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        let _ = sender.send(());
    });
    Some(async move {
        let _ = receiver.await;
    })
}
