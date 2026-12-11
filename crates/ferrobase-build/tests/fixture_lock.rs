//! The lock of `e2e-native/fixture/node_modules` for the tests that read that tree
//! (`ferrobase_build::fixture_lock`). `e2e-native/build-binaries.sh` deletes, installs and patches the tree in place;
//! it and the tests hold one lock (the protocol of `e2e-native/lib/fixture-lock.sh`), so a test never reads a tree
//! that a build is changing. The tests of one process share the lock.
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use ferrobase_build::fixture_lock::{Step, hold, lock_dir, native_fixture, release_with_hook, take_with_hook};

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

/// The shell protocol with a wrapper of `mkdir`, `mv` and `rm` (shell functions before the external commands): after
/// each of them, a lock directory with no owner is written to `seen`. `before` runs first in the script.
fn shell_with_probe(dir: &Path, seen: &Path, before: &str, after: &str) -> std::process::Output {
    let lib = repo_root().join("e2e-native/lib/fixture-lock.sh");
    let script = format!(
        r#". "$1"
probe() {{ if [ -d "$FIXTURE_LOCK" ] && [ ! -s "$FIXTURE_LOCK/owner" ]; then echo "ownerless after $*" >> "$SEEN"; fi; }}
mkdir() {{ command mkdir "$@"; _r=$?; probe mkdir "$@"; return $_r; }}
mv() {{ command mv "$@"; _r=$?; probe mv "$@"; return $_r; }}
rm() {{ command rm "$@"; _r=$?; probe rm "$@"; return $_r; }}
{before}
fixture_lock_take probe-test; _take=$?
{after}
echo "take $_take"
"#
    );
    Command::new("/bin/sh").args(["-c", &script, "sh"]).arg(&lib).env("FIXTURE_LOCK", dir).env("SEEN", seen).output().unwrap()
}

/// The pid of a process that has ended.
fn ended_pid() -> u32 {
    let mut ended = Command::new("/usr/bin/true").spawn().unwrap();
    let pid = ended.id();
    ended.wait().unwrap();
    pid
}

/// The entries of the directory of the lock, other than the lock: the protocol leaves no temporary directory.
fn others(dir: &Path) -> Vec<String> {
    let name = dir.file_name().unwrap().to_string_lossy().to_string();
    std::fs::read_dir(dir.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .filter(|entry| *entry != name)
        .collect()
}

/// Review 17, item 7 (P22): the shell protocol writes the owner into a temporary directory and renames it to the lock,
/// so the lock never exists with no owner (a reader would take it as stale): neither for a free lock, nor for a stale
/// one, nor at the release.
#[test]
fn the_shell_lock_never_exists_with_no_owner() {
    let work = tempfile::tempdir().unwrap();
    let dir = work.path().join("locks/lock");
    let seen = work.path().join("seen");
    let stale = format!("command mkdir -p \"$FIXTURE_LOCK\"; echo '{} a killed build' > \"$FIXTURE_LOCK/owner\"", ended_pid());
    for before in ["", stale.as_str()] {
        let output = shell_with_probe(&dir, &seen, before, "fixture_lock_release");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("take 0"), "{before}: {output:?}");
        assert!(!seen.exists(), "{before}: {}", std::fs::read_to_string(&seen).unwrap_or_default());
        assert!(!dir.exists(), "{before}: the release left the lock");
        assert_eq!(others(&dir), Vec::<String>::new(), "{before}");
    }
    // A lock directory with no owner (left by the old protocol) is no live claim: it is taken over.
    std::fs::create_dir_all(&dir).unwrap();
    let output = shell_with_probe(&dir, &seen, "", "cat \"$FIXTURE_LOCK/owner\"; fixture_lock_release");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("probe-test") && stdout.contains("take 0"), "{output:?}");
    assert!(!dir.exists());
    assert_eq!(others(&dir), Vec::<String>::new());
}

/// Review 17, item 7: a take-over of a stale lock moves it aside first; when another process took the lock in the
/// meantime (the lock moved aside has another owner), it is put back and the take is refused. The shell protocol.
#[test]
fn a_shell_take_over_that_finds_a_new_claim_puts_it_back() {
    let work = tempfile::tempdir().unwrap();
    let dir = work.path().join("locks/lock");
    let seen = work.path().join("seen");
    let live = format!("{} a live build", std::process::id());
    // Before the first command that names the lock (the move aside, or the old protocol's delete), another process
    // claims it: the stale lock is gone and a live one is there.
    let before = format!(
        r#"command mkdir -p "$FIXTURE_LOCK"; echo '{} a killed build' > "$FIXTURE_LOCK/owner"
swap() {{ for _a in "$@"; do if [ "$_a" = "$FIXTURE_LOCK" ] && [ ! -e "$SEEN.swapped" ]; then : > "$SEEN.swapped"; command rm -rf "$FIXTURE_LOCK"; command mkdir "$FIXTURE_LOCK"; echo '{live}' > "$FIXTURE_LOCK/owner"; fi; done; }}
mv() {{ swap "$@"; command mv "$@"; }}
rm() {{ swap "$@"; command rm "$@"; }}"#,
        ended_pid()
    );
    let output = shell_with_probe(&dir, &seen, &before, "");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(work.path().join("seen.swapped").exists(), "the step did not run: {output:?}");
    assert!(stdout.contains("take 1"), "{output:?}");
    assert_eq!(owner(&dir), format!("{live}\n"), "the live claim is kept");
    assert_eq!(others(&dir), Vec::<String>::new());
}

/// Review 17, item 7: the same two rules for the Rust protocol, with a hook before each step that changes the lock.
#[test]
fn the_rust_lock_never_exists_with_no_owner_and_puts_back_a_new_claim() {
    let work = tempfile::tempdir().unwrap();
    let dir = work.path().join("locks/lock");
    let ownerless = |dir: &Path| dir.is_dir() && std::fs::read_to_string(dir.join("owner")).unwrap_or_default().is_empty();
    for stale in [None, Some(format!("{} a killed build\n", ended_pid())), Some(String::new())] {
        if let Some(text) = &stale {
            std::fs::create_dir_all(&dir).unwrap();
            if !text.is_empty() {
                std::fs::write(dir.join("owner"), text).unwrap();
            }
        }
        let mut steps = vec![];
        take_with_hook(&dir, "a test", &mut |step| {
            steps.push(step);
            assert!(!ownerless(&dir) || stale.as_deref() == Some(""), "{step:?}: the lock has no owner");
        })
        .unwrap();
        assert!(!ownerless(&dir));
        assert!(steps.contains(&Step::Claim), "{steps:?}");
        assert_eq!(owner(&dir), format!("{} a test\n", std::process::id()));
        release_with_hook(&dir, &mut |_| assert!(!ownerless(&dir)));
        assert!(!dir.exists());
        assert_eq!(others(&dir), Vec::<String>::new());
    }

    // A new claim after the stale lock was read: it is put back, and the take is refused.
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("owner"), format!("{} a killed build\n", ended_pid())).unwrap();
    let live = format!("{} a live build\n", std::process::id());
    let mut swapped = false;
    let error = take_with_hook(&dir, "a test", &mut |step| {
        if step == Step::Aside && !swapped {
            swapped = true;
            std::fs::remove_dir_all(&dir).unwrap();
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("owner"), &live).unwrap();
        }
    })
    .expect_err("a new claim refuses the take-over");
    assert!(swapped, "the step did not run");
    assert!(error.contains("a live build"), "{error}");
    assert_eq!(owner(&dir), live);
    assert_eq!(others(&dir), Vec::<String>::new());
}

/// Review 17, item 7 (P22): eight shell takers and one Rust holder at one time: exactly one holds the lock. Each shell
/// taker prints its result and then waits on its stdin, so that a holder stays live until the test ends.
#[test]
fn of_many_takers_at_one_time_exactly_one_holds_the_lock() {
    let work = tempfile::tempdir().unwrap();
    let dir = work.path().join("locks/lock");
    let lib = repo_root().join("e2e-native/lib/fixture-lock.sh");
    let mut takers: Vec<_> = (0..8)
        .map(|n| {
            Command::new("/bin/sh")
                .args(["-c", ". \"$1\"; if fixture_lock_take \"taker $2\"; then echo won; else echo lost; fi; cat > /dev/null", "sh"])
                .arg(&lib)
                .arg(n.to_string())
                .env("FIXTURE_LOCK", &dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    let rust = hold(&dir, "the rust taker");
    let mut won = usize::from(rust.is_ok());
    for taker in &mut takers {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(taker.stdout.take().unwrap()), &mut line).unwrap();
        assert!(line == "won\n" || line == "lost\n", "{line:?}");
        won += usize::from(line == "won\n");
    }
    for mut taker in takers {
        drop(taker.stdin.take());
        taker.wait().unwrap();
    }
    drop(rust);
    assert_eq!(won, 1);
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
