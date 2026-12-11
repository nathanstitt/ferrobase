//! The lock of `e2e-native/fixture/node_modules` for the tests that read that tree (feature `test-support`).
//!
//! `e2e-native/build-binaries.sh` deletes, installs and patches the tree in place, and `tools/ota-patch-check.sh`
//! reads it; both hold a lock while they use it (`e2e-native/lib/fixture-lock.sh`): a directory with a file `owner`
//! that holds `<pid> <what>`, made by the rename of a temporary directory that already holds the owner (so the lock
//! never exists with no owner). A lock of a live process is refused (no wait: the message names the holder); the lock
//! of a process that no longer runs is stale and is taken over (renamed aside first). The tests use the same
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
        if *count == 0 {
            release_with_hook(&self.dir, &mut |_| {});
        }
    }
}

/// A step of the protocol that changes the lock directory: the hook of [`take_with_hook`] and
/// [`release_with_hook`] runs before it (the tests change the lock there, as another process can).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The rename of the temporary directory (with its owner) to the lock.
    Claim,
    /// The rename of a stale lock to a directory beside it.
    Aside,
    /// The rename of a lock that was moved aside back to the lock: it was not the stale one.
    PutBack,
    /// The rename of this process's lock to a directory beside it, which is then deleted.
    Release,
}

fn owner_text(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("owner")).unwrap_or_default().trim().to_string()
}

/// `<dir>.<kind>.<pid>`: a directory of this process beside the lock (the shell protocol uses the same names).
fn beside(dir: &Path, kind: &str) -> PathBuf {
    let name = dir.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default();
    dir.with_file_name(format!("{name}.{kind}.{}", std::process::id()))
}

/// A rename that refuses a target that exists (rename(2) replaces an empty directory; the shell's `mv` moves into one).
fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists));
    }
    std::fs::rename(from, to)
}

/// Deletes the lock `dir` when this process owns it: renamed aside first, so that the lock name never exists with no
/// owner. `hook` runs before the rename.
pub fn release_with_hook(dir: &Path, hook: &mut dyn FnMut(Step)) {
    let pid = std::process::id().to_string();
    if owner_text(dir).split(' ').next() != Some(pid.as_str()) {
        return;
    }
    let gone = beside(dir, "release");
    let _ = std::fs::remove_dir_all(&gone);
    hook(Step::Release);
    if rename_new(dir, &gone).is_ok() {
        let _ = std::fs::remove_dir_all(&gone);
    }
}

/// The claim: the owner is written into `<dir>.tmp.<pid>`, which is then renamed to the lock. True when this process
/// holds the lock.
fn claim(dir: &Path, mine: &str, hook: &mut dyn FnMut(Step)) -> Result<bool, String> {
    let tmp = beside(dir, "tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    let made = std::fs::create_dir(&tmp).and_then(|()| std::fs::write(tmp.join("owner"), mine));
    if let Err(error) = made {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(format!("{}: {error}", tmp.display()));
    }
    hook(Step::Claim);
    if rename_new(&tmp, dir).is_ok() {
        return Ok(true);
    }
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(false)
}

fn take(dir: &Path, what: &str) -> Result<(), String> {
    take_with_hook(dir, what, &mut |_| {})
}

/// The protocol of `e2e-native/lib/fixture-lock.sh`, step for step. A lock directory always has its owner: it is
/// claimed by a rename of a directory that holds it. A lock with no owner, or the owner of a process that does not run,
/// is stale: it is renamed aside, and when the directory moved aside has another owner than the one that was read
/// (another process took the lock in the meantime) it is put back and the take is refused. `hook` runs before each
/// step that changes the lock.
///
/// # Errors
///
/// The message of a refusal: a live process holds the lock, or the lock changed while this process took it, or a
/// directory cannot be written.
pub fn take_with_hook(dir: &Path, what: &str, hook: &mut dyn FnMut(Step)) -> Result<(), String> {
    let mine = format!("{} {what}\n", std::process::id());
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    for _ in 0..3 {
        if claim(dir, &mine, hook)? {
            return Ok(());
        }
        let owner = owner_text(dir);
        let pid = owner.split(' ').next().unwrap_or_default();
        let alive = !pid.is_empty()
            && Command::new("/bin/sh").args(["-c", "kill -0 \"$1\" 2> /dev/null", "sh", pid]).status().is_ok_and(|s| s.success());
        if alive {
            return Err(format!("{owner} uses e2e-native/fixture/node_modules now (lock {}): run {what} after it ends", dir.display()));
        }
        if std::fs::symlink_metadata(dir).is_err() {
            continue;
        }
        let aside = beside(dir, "stale");
        let _ = std::fs::remove_dir_all(&aside);
        hook(Step::Aside);
        if rename_new(dir, &aside).is_err() {
            continue;
        }
        let moved = owner_text(&aside);
        if moved != owner {
            hook(Step::PutBack);
            return Err(match rename_new(&aside, dir) {
                Ok(()) => format!("{moved} took the lock {} while {what} took over a stale one: run {what} after it ends", dir.display()),
                Err(error) => format!(
                    "{moved} took the lock {} while {what} took over a stale one, and it cannot be put back from {}: {error}",
                    dir.display(),
                    aside.display()
                ),
            });
        }
        let _ = std::fs::remove_dir_all(&aside);
    }
    Err(format!("the lock {} changed three times while {what} took it", dir.display()))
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
