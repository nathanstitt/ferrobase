//! The numbers of the native e2e fixture (`e2e-native/fixture`) that must be equal on each host: the runtime
//! fingerprint of its iOS and Android binary (fact N4 of the OTA spec). The test is ignored: run it with
//! `cargo test --release -p ferrobase --test fixture_numbers -- --ignored --nocapture`.
//!
//! It runs the real binary in a new process with an empty environment and an empty `PATH`, as `native_numbers.rs`
//! does, and prints one `fixtureFingerprint <platform> <value>` line for each platform and one
//! `fixtureInput <platform> <input>` line for each input of the fingerprint. CI compares the `fixtureFingerprint`
//! lines of its three targets (job `fixture-id-agree`); when they differ, the `fixtureInput` line that differs is the
//! input to remove or to make equal. The test asserts correctness only: each value has 20 hex characters, and the
//! installed patch of `one` is an input.
//!
//! The test reads `e2e-native/fixture/node_modules`, which `e2e-native/build-binaries.sh` deletes and installs again
//! in place. It holds the lock of that tree (`e2e-native/lib/fixture-lock.sh`, the same protocol) while it runs.
use std::{
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::Value;

const PLATFORMS: [&str; 2] = ["ios", "android"];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixture() -> PathBuf {
    repo_root().join("e2e-native/fixture")
}

/// The lock of `e2e-native/fixture/node_modules` (the protocol of `e2e-native/lib/fixture-lock.sh`): a directory
/// that `mkdir` makes, with a file `owner` that holds `<pid> <what>`. A lock of a live process stops the test with
/// a message that names it; the lock of a process that no longer runs is stale and is taken over.
struct FixtureLock {
    dir: PathBuf,
}

impl FixtureLock {
    const WHAT: &str = "crates/ferrobase/tests/fixture_numbers.rs";

    fn take() -> Self {
        let dir =
            std::env::var_os("FIXTURE_LOCK").map_or_else(|| repo_root().join("e2e-native/out/fixture-node-modules.lock"), PathBuf::from);
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        if std::fs::create_dir(&dir).is_err() {
            let owner = std::fs::read_to_string(dir.join("owner")).unwrap_or_default();
            let owner = owner.trim();
            let pid = owner.split(' ').next().unwrap_or_default();
            let alive = !pid.is_empty()
                && Command::new("/bin/sh").args(["-c", "kill -0 \"$1\" 2> /dev/null", "sh", pid]).status().unwrap().success();
            assert!(!alive, "{owner} uses e2e-native/fixture/node_modules now (lock {}): run this test after it ends", dir.display());
            eprintln!("note: the lock {} of '{owner}' is stale (its process does not run): {} takes it", dir.display(), Self::WHAT);
            std::fs::remove_dir_all(&dir).unwrap();
            std::fs::create_dir(&dir).unwrap();
        }
        std::fs::write(dir.join("owner"), format!("{} {}\n", std::process::id(), Self::WHAT)).unwrap();
        Self { dir }
    }
}

impl Drop for FixtureLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn require_node_modules() {
    assert!(
        fixture().join("node_modules").is_dir(),
        "e2e-native/fixture has no node_modules: run pnpm install --frozen-lockfile in e2e-native/fixture"
    );
}

/// Runs the ferrobase binary in a new process with an empty environment and an empty `PATH`; panics on a failure.
fn ferrobase(args: &[&str], empty_path: &Path) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_ferrobase")).args(args).env_clear().env("PATH", empty_path).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("has no Hermes compiler"),
        "this ferrobase binary has no Hermes compiler; run tools/build-hermesc.sh and build ferrobase again: {stderr}"
    );
    assert!(output.status.success(), "ferrobase {args:?}: {stderr}");
    serde_json::from_slice(&output.stdout).unwrap()
}

/// The `ferrobase fingerprint --json` result of the fixture for one platform.
fn fingerprint(platform: &str, empty_path: &Path) -> Value {
    let app = fixture();
    let found = ferrobase(&["fingerprint", "--json", "--platform", platform, "--app", app.to_str().unwrap()], empty_path);
    assert_eq!(found["platform"], platform, "{found}");
    let value = found["fingerprint"].as_str().unwrap();
    assert!(
        value.len() == 20 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "the fingerprint {value:?} is not 20 lower-case hex characters"
    );
    found
}

#[test]
#[ignore = "prints the runtime fingerprints of e2e-native/fixture; needs its node_modules; run with --ignored"]
fn the_fixture_prints_its_fingerprints() {
    let _lock = FixtureLock::take();
    require_node_modules();
    let empty_path = tempfile::tempdir().unwrap();
    for platform in PLATFORMS {
        let found = fingerprint(platform, empty_path.path());
        let inputs: Vec<&str> = found["inputs"].as_array().unwrap().iter().map(|i| i.as_str().unwrap()).collect();
        assert!(
            inputs.iter().any(|i| i.starts_with("patch one ")),
            "the patch of one is not an input of the {platform} fingerprint: {inputs:?}"
        );
        println!("fixtureFingerprint {platform} {}", found["fingerprint"].as_str().unwrap());
        for input in inputs {
            println!("fixtureInput {platform} {input}");
        }
    }
}
