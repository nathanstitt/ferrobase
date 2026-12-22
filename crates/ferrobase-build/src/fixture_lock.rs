//! The lock of `e2e-native/fixture/node_modules` for the tests that read that tree (feature `test-support`).
//!
//! `e2e-native/build-binaries.sh` deletes, installs and patches the tree in place, and `tools/ota-patch-check.sh`
//! reads it; both hold a lock while they use it (`e2e-native/lib/fixture-lock.sh`). The lock is a kernel lock,
//! flock(2), on one lock file (review 18, item 1): the shell holds it exclusive on a descriptor that it opened, Rust
//! shared on its own open file (`File::try_lock_shared`, which is flock(2) on macOS and Linux). The tests only read the
//! tree, so the tests of many processes (cargo-nextest runs each test in its own process) hold the shared lock at one
//! time, and the exclusive lock of the shell excludes them all. A holder that ends, also by kill -9, frees its lock at
//! once: no stale lock is ever taken over. A holder that lives unlocks with `ferrobase_spawn::FileLock`, so a child that
//! holds a copy of the descriptor does not keep the lock. A held lock is refused (no wait). The file holds a line `<pid> <what>` of each
//! holder, for the message only: the shell writes its line over the file, each reader adds its line. The tests of one
//! process share one open file of the lock: the first holder takes it, the last one frees it.
use std::{
    collections::HashMap,
    fs::{File, OpenOptions, TryLockError},
    io::{Read, Seek, SeekFrom, Write},
    ops::Deref,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use ferrobase_spawn::FileLock;

/// The open lock file of each lock that this process holds, with its count of holders.
static HOLDERS: Mutex<Option<HashMap<PathBuf, (usize, FileLock)>>> = Mutex::new(None);

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The lock file: `FIXTURE_LOCK`, else `<repo>/e2e-native/out/fixture-node-modules.lock`.
#[must_use]
pub fn lock_file() -> PathBuf {
    std::env::var_os("FIXTURE_LOCK").map_or_else(|| repo_root().join("e2e-native/out/fixture-node-modules.lock"), PathBuf::from)
}

/// One holder of a lock of this process; the last one that drops frees the lock.
#[derive(Debug)]
#[must_use = "the lock is held only while the guard lives"]
pub struct Held {
    file: PathBuf,
}

/// The refusal of a held lock: the holder that the file names.
fn refusal(path: &Path, file: &mut File, what: &str) -> String {
    let mut text = String::new();
    let owner = match file.read_to_string(&mut text) {
        Ok(_) if !text.trim().is_empty() => text.trim().to_string(),
        _ => "a process that wrote no owner".to_string(),
    };
    let (pid, name) = owner.split_once(' ').unwrap_or((owner.as_str(), ""));
    let alive = pid.parse::<u32>().is_ok_and(|pid| {
        std::process::Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    });
    let holder = if alive {
        format!("{name} (pid {pid})")
    } else {
        // The process that took the lock ended, and a child that inherited its descriptor still holds it.
        format!("a child process of {name} (pid {pid}, which ended; `lsof {}` names it)", path.display())
    };
    format!("error: {holder} uses e2e-native/fixture/node_modules now (lock {}): run {what} after it ends", path.display())
}

/// Takes the lock `path` with no wait and writes the owner into it.
fn take(path: &Path, what: &str) -> Result<FileLock, String> {
    let io = |action: &str, error: std::io::Error| format!("error: cannot {action} the lock file {}: {error}", path.display());
    if path.is_dir() {
        return Err(format!("error: the lock file {} is a directory (a lock of an older protocol): delete it", path.display()));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io("make the directory of", e))?;
    }
    let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).map_err(|e| io("open", e))?;
    match file.try_lock_shared() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(refusal(path, &mut file, what)),
        Err(TryLockError::Error(error)) => return Err(io("lock", error)),
    }
    // An error of the write below drops the guard, which unlocks.
    let lock = FileLock::held(file);
    // Other readers can hold the lock now: each one adds its own line and none removes a line. The shell, which takes
    // the lock only when no reader holds it, writes the file new.
    (&*lock).seek(SeekFrom::End(0)).map_err(|e| io("write", e))?;
    (&*lock).write_all(format!("{} {what}\n", std::process::id()).as_bytes()).map_err(|e| io("write", e))?;
    Ok(lock)
}

/// Holds the lock `path` for this process (`what` names the holder in the file).
///
/// # Errors
///
/// The message of a refusal: another process holds the lock (its owner is named), or the lock file cannot be made.
pub fn hold(path: &Path, what: &str) -> Result<Held, String> {
    let mut holders = HOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
    let holders = holders.get_or_insert_with(HashMap::new);
    if let Some((count, _)) = holders.get_mut(path) {
        *count += 1;
    } else {
        holders.insert(path.to_path_buf(), (1, take(path, what)?));
    }
    Ok(Held { file: path.to_path_buf() })
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut holders = HOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(holders) = holders.as_mut() else { return };
        let Some((count, _)) = holders.get_mut(&self.file) else { return };
        *count -= 1;
        if *count == 0 {
            // The drop of the guard unlocks before the close, so a child's copy of the descriptor cannot keep the lock.
            holders.remove(&self.file);
        }
    }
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

/// Holds the lock of the fixture's `node_modules` and gives the fixture. Panics when another process holds the lock
/// (a build of the binaries runs) or when the tree is not installed.
pub fn native_fixture() -> NativeFixture {
    let held = hold(&lock_file(), "the tests of ferrobase").unwrap_or_else(|message| panic!("{message}"));
    let path = repo_root().join("e2e-native/fixture");
    assert!(
        path.join("node_modules/one/package.json").is_file(),
        "the native fixture has no node_modules; run `pnpm install --frozen-lockfile` in e2e-native/fixture/"
    );
    NativeFixture { path, _held: held }
}
