//! The numbers of the native e2e fixture (`e2e-native/fixture`) on each host: the runtime fingerprint of its iOS and
//! Android binary (fact N4 of the OTA spec: it must be equal on each host), and the bundle id and the hashes of its
//! Hermes bytecode build (fact N5: CI records whether the bytecode is byte-equal). The tests are ignored: run them
//! with `cargo test --release -p ferrobase --test fixture_numbers -- --ignored --nocapture`.
//!
//! They run the real binary in a new process with an empty environment and an empty `PATH`, as `native_numbers.rs`
//! does. `the_fixture_prints_its_fingerprints` prints one `fixtureFingerprint <platform> <value>` line for each
//! platform and one `fixtureInput <platform> <input>` line for each input of the fingerprint. CI compares the
//! `fixtureFingerprint` lines of its three targets (job `fixture-id-agree`); when they differ, the `fixtureInput`
//! line that differs is the input to remove or to make equal. `the_fixture_prints_its_bytecode_hashes` builds the
//! fixture with bytecode and that fingerprint, and prints `fixtureBundleId`, `fixtureHbcSha256`,
//! `fixtureFilesSha256` and `fixtureUpdateId` for each platform. The tests assert correctness only: each value has 20 hex characters, the
//! installed patch of `one` is an input, each build writes bytecode version 99 and its manifest verifies.
//!
//! The tests read `e2e-native/fixture/node_modules`, which `e2e-native/build-binaries.sh` deletes and installs again
//! in place. Each holds the lock of that tree (`e2e-native/lib/fixture-lock.sh`, the same protocol) while it runs.
use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, MutexGuard, PoisonError},
};

use serde_json::Value;
use sha2::{Digest, Sha256};

const PLATFORMS: [&str; 2] = ["ios", "android"];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixture() -> PathBuf {
    repo_root().join("e2e-native/fixture")
}

/// The lock of `e2e-native/fixture/node_modules` (the protocol of `e2e-native/lib/fixture-lock.sh`): a directory
/// that `mkdir` makes, with a file `owner` that holds `<pid> <what>`. A lock of a live process stops the test with
/// a message that names it; the lock of a process that no longer runs is stale and is taken over. The tests of this
/// file run in one process: they take the lock one after the other (the in-process mutex), not side by side.
struct FixtureLock {
    dir: PathBuf,
    _in_process: MutexGuard<'static, ()>,
}

static IN_PROCESS: Mutex<()> = Mutex::new(());

impl FixtureLock {
    const WHAT: &str = "crates/ferrobase/tests/fixture_numbers.rs";

    fn take() -> Self {
        // A test that failed while it held the mutex poisons it; the lock directory is released by its drop all the same.
        let in_process = IN_PROCESS.lock().unwrap_or_else(PoisonError::into_inner);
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
        Self { dir, _in_process: in_process }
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

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

#[test]
#[ignore = "builds e2e-native/fixture with Hermes bytecode and prints its hashes; needs its node_modules; run with --ignored"]
fn the_fixture_prints_its_bytecode_hashes() {
    let _lock = FixtureLock::take();
    require_node_modules();
    let work = tempfile::tempdir().unwrap();
    let empty_path = tempfile::tempdir().unwrap();
    let app = fixture();
    for platform in PLATFORMS {
        let found = fingerprint(platform, empty_path.path());
        let print = found["fingerprint"].as_str().unwrap();
        let out = work.path().join(platform);
        let result = ferrobase(
            &[
                "build-native",
                "--json",
                "--platform",
                platform,
                "--fingerprint",
                print,
                "--app",
                app.to_str().unwrap(),
                "--out",
                out.to_str().unwrap(),
            ],
            empty_path.path(),
        );
        assert_eq!(result["platform"], platform, "{result}");
        assert_eq!(result["bytecodeVersion"], 99, "{result}");
        let manifest = ferrobase_build::read_native_manifest(&out).expect("the manifest verifies");
        assert_eq!(manifest.bundle_id, result["bundleId"], "{result}");
        assert_eq!(manifest.bytecode_version, Some(99));
        assert_eq!(manifest.fingerprint.as_deref(), Some(print));
        assert_eq!(manifest.launch, "bundle.hbc");
        let bytecode = std::fs::read(out.join("bundle.hbc")).unwrap();
        // The sorted "path sha256" lines of native.json, each with a line feed (a BTreeMap is sorted by path).
        let files: String = manifest.files.iter().map(|(path, entry)| format!("{path} {}\n", entry.sha256)).collect();
        println!("fixtureBundleId {platform} {}", manifest.bundle_id);
        println!("fixtureHbcSha256 {platform} {}", sha256_hex(&bytecode));
        println!("fixtureFilesSha256 {platform} {}", sha256_hex(files.as_bytes()));
        // The id of the update that a server with this build gives (it covers the bytecode: equal only when N5 holds).
        println!("fixtureUpdateId {platform} {}", ferrobase_build::update_id(&manifest).expect("the bundle has a fingerprint"));
    }
}
