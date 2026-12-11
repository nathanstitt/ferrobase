//! The lock of `e2e-native/fixture/node_modules` for the tests that read that tree
//! (`ferrobase_build::fixture_lock`). `e2e-native/build-binaries.sh` deletes, installs and patches the tree in place;
//! it and the tests hold one lock (the protocol of `e2e-native/lib/fixture-lock.sh`), so a test never reads a tree
//! that a build is changing. The tests of one process share the lock.
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use ferrobase_build::fixture_lock::{hold, lock_dir, native_fixture};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn owner(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("owner")).unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
}

/// `fixture_lock_take` of the shell protocol, as `build-binaries.sh` runs it, on the lock `dir`.
fn shell_take(dir: &Path) -> std::process::Output {
    let lib = repo_root().join("e2e-native/lib/fixture-lock.sh");
    Command::new("/bin/sh")
        .args(["-c", ". \"$1\"; fixture_lock_take build-binaries-test && fixture_lock_release", "sh"])
        .arg(&lib)
        .env("FIXTURE_LOCK", dir)
        .output()
        .unwrap()
}

#[test]
fn the_native_fixture_holds_the_lock_of_its_node_modules() {
    let fixture = native_fixture();
    assert!(fixture.join("node_modules/one/package.json").is_file());
    let dir = lock_dir();
    assert!(owner(&dir).starts_with(&format!("{} ", std::process::id())), "{}", owner(&dir));
    // A build that starts now is refused, with a line that names the holder.
    let output = shell_take(&dir);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("uses e2e-native/fixture/node_modules now"), "{stderr}");
    assert!(stderr.contains(&std::process::id().to_string()), "{stderr}");
}

#[test]
fn two_holders_of_one_process_share_the_lock_and_the_last_deletes_it() {
    let work = tempfile::tempdir().unwrap();
    let dir = work.path().join("out/fixture-node-modules.lock");
    let first = hold(&dir, "first").unwrap();
    let second = hold(&dir, "second").unwrap();
    assert_eq!(owner(&dir), format!("{} first\n", std::process::id()));
    drop(first);
    assert!(dir.is_dir(), "the second holder still holds it");
    drop(second);
    assert!(!dir.exists());
    // The shell protocol takes it now.
    let output = shell_take(&dir);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

#[test]
fn a_lock_of_a_live_process_is_refused_with_its_owner() {
    let work = tempfile::tempdir().unwrap();
    let dir = work.path().join("lock");
    // A live process: `cat` waits for its stdin, which the test closes at the end.
    let mut live = Command::new("/bin/cat").stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("owner"), format!("{} e2e-native/build-binaries.sh ios\n", live.id())).unwrap();
    let error = hold(&dir, "a test").expect_err("a live holder refuses the lock");
    assert!(error.contains("e2e-native/build-binaries.sh ios") && error.contains(&live.id().to_string()), "{error}");
    assert_eq!(owner(&dir), format!("{} e2e-native/build-binaries.sh ios\n", live.id()), "the lock is not changed");
    live.stdin.take().unwrap().write_all(b"").unwrap();
    live.wait().unwrap();
}

#[test]
fn a_stale_lock_is_taken_over() {
    let work = tempfile::tempdir().unwrap();
    let dir = work.path().join("lock");
    let mut ended = Command::new("/usr/bin/true").spawn().unwrap();
    let pid = ended.id();
    ended.wait().unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("owner"), format!("{pid} a killed build\n")).unwrap();
    let held = hold(&dir, "a test").unwrap();
    assert_eq!(owner(&dir), format!("{} a test\n", std::process::id()));
    drop(held);
    assert!(!dir.exists());
}

#[test]
fn a_lock_that_another_process_took_over_is_not_deleted_by_the_old_holder() {
    let work = tempfile::tempdir().unwrap();
    let dir = work.path().join("lock");
    let held = hold(&dir, "a test").unwrap();
    std::fs::write(dir.join("owner"), "1 another process\n").unwrap();
    drop(held);
    assert_eq!(owner(&dir), "1 another process\n");
}
