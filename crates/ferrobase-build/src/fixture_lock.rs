//! The lock of `e2e-native/fixture/node_modules` for the tests that read that tree (feature `test-support`).
//!
//! `e2e-native/build-binaries.sh` deletes, installs and patches the tree in place, and `tools/ota-patch-check.sh`
//! reads it; both hold a lock while they use it (`e2e-native/lib/fixture-lock.sh`): a directory that `mkdir` makes,
//! with a file `owner` that holds `<pid> <what>`. A lock of a live process is refused (no wait: the message names
//! the holder); the lock of a process that no longer runs is stale and is taken over. The tests use the same
//! protocol. The tests of one process run side by side and only read the tree, so they share one lock: the first
//! holder makes it, the last one deletes it.
use std::{
    collections::HashMap,
    ops::Deref,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, PoisonError},
};

/// The number of holders of each lock directory in this process.
static HOLDERS: Mutex<Option<HashMap<PathBuf, usize>>> = Mutex::new(None);

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The lock directory: `FIXTURE_LOCK`, else `<repo>/e2e-native/out/fixture-node-modules.lock`.
#[must_use]
pub fn lock_dir() -> PathBuf {
    std::env::var_os("FIXTURE_LOCK").map_or_else(|| repo_root().join("e2e-native/out/fixture-node-modules.lock"), PathBuf::from)
}

/// One holder of a lock of this process; the last one that drops deletes the lock.
#[derive(Debug)]
#[must_use = "the lock is held only while the guard lives"]
pub struct Held {
    dir: PathBuf,
}

/// Holds the lock `dir` for this process (`what` names the holder in `owner`).
///
/// # Errors
///
/// The message of a refusal: a live process holds the lock, or the lock directory cannot be written.
pub fn hold(dir: &Path, what: &str) -> Result<Held, String> {
    let mut holders = HOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
    let count = holders.get_or_insert_with(HashMap::new).entry(dir.to_path_buf()).or_insert(0);
    if *count == 0 {
        take(dir, what)?;
    }
    *count += 1;
    Ok(Held { dir: dir.to_path_buf() })
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut holders = HOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(count) = holders.as_mut().and_then(|holders| holders.get_mut(&self.dir)) else { return };
        *count -= 1;
        if *count == 0 && owner_pid(&self.dir) == Some(std::process::id().to_string()) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn owner_pid(dir: &Path) -> Option<String> {
    let owner = std::fs::read_to_string(dir.join("owner")).ok()?;
    owner.split(' ').next().map(str::to_string).filter(|pid| !pid.is_empty())
}

fn take(dir: &Path, what: &str) -> Result<(), String> {
    let mine = format!("{} {what}\n", std::process::id());
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    if std::fs::create_dir(dir).is_err() {
        let owner = std::fs::read_to_string(dir.join("owner")).unwrap_or_default();
        let owner = owner.trim();
        let pid = owner.split(' ').next().unwrap_or_default();
        let alive = !pid.is_empty()
            && Command::new("/bin/sh").args(["-c", "kill -0 \"$1\" 2> /dev/null", "sh", pid]).status().is_ok_and(|s| s.success());
        if alive {
            return Err(format!("{owner} uses e2e-native/fixture/node_modules now (lock {}): run {what} after it ends", dir.display()));
        }
        std::fs::remove_dir_all(dir).map_err(|e| format!("the stale lock {}: {e}", dir.display()))?;
        std::fs::create_dir(dir).map_err(|e| format!("the lock {}: {e}", dir.display()))?;
    }
    std::fs::write(dir.join("owner"), mine).map_err(|e| format!("{}: {e}", dir.display()))
}

/// The native e2e fixture (`e2e-native/fixture`) with its installed `node_modules`, under the lock of that tree.
/// Deref gives its path; keep it alive while the test reads the tree.
#[derive(Debug)]
#[must_use = "the fixture's node_modules is locked only while it lives"]
pub struct NativeFixture {
    path: PathBuf,
    _held: Held,
}

impl Deref for NativeFixture {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for NativeFixture {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

/// Holds the lock of the fixture's `node_modules` and gives the fixture. Panics when a live process holds the lock
/// (a build of the binaries runs) or when the tree is not installed.
pub fn native_fixture() -> NativeFixture {
    let held = hold(&lock_dir(), "the tests of ferrobase").unwrap_or_else(|message| panic!("{message}"));
    let path = repo_root().join("e2e-native/fixture");
    assert!(
        path.join("node_modules/one/package.json").is_file(),
        "the native fixture has no node_modules; run `pnpm install --frozen-lockfile` in e2e-native/fixture/"
    );
    NativeFixture { path, _held: held }
}
