//! The numbers of the native build for the generated app of `build_numbers` (300 routes, seed 1), as Hermes
//! bytecode for iOS and for Android. The test is ignored: run it with
//! `cargo test --release -p ferrobase --test native_numbers -- --ignored --nocapture`.
//! It runs the real binary (a new process for each build) with its embedded compiler, and prints the bundle
//! id and the SHA-256 of `bundle.hbc` of each platform, and the times. CI compares the ids between its three
//! targets (they must be equal) and records whether the bytecode hashes are equal. The test asserts
//! correctness only: each build succeeds, writes bytecode version 99, and its manifest verifies.
#[path = "../../ferrobase-build/tests/support/generate_app.rs"]
mod generate_app;

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

use serde_json::Value;
use sha2::{Digest, Sha256};

const ROUTES: usize = 300;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// One `build-native` in a new process, with an empty environment and an empty `PATH`: the wall time and the JSON.
fn build(app: &Path, out: &Path, platform: &str, empty_path: &Path) -> (std::time::Duration, Value) {
    let started = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_ferrobase"))
        .args(["build-native", "--platform", platform, "--json", "--app"])
        .arg(app)
        .arg("--out")
        .arg(out)
        .env_clear()
        .env("PATH", empty_path)
        .output()
        .unwrap();
    let wall = started.elapsed();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("has no Hermes compiler"),
        "this ferrobase binary has no Hermes compiler; run tools/build-hermesc.sh and build ferrobase again: {stderr}"
    );
    assert!(output.status.success(), "{stderr}");
    (wall, serde_json::from_slice(&output.stdout).unwrap())
}

#[test]
#[ignore = "prints the native bundle ids and bytecode hashes of a 300-route app; run with --ignored in release mode"]
fn the_native_build_of_300_routes_prints_its_numbers() {
    let work = tempfile::tempdir().unwrap();
    let empty_path = tempfile::tempdir().unwrap();
    let app = work.path().join("app");
    generate_app::generate_app(&app, &generate_app::Spec { routes: ROUTES, seed: 1 }).unwrap();
    generate_app::link_node_modules(&app, &repo_root()).unwrap_or_else(|e| {
        panic!("cannot link node_modules ({e}); run `pnpm install --frozen-lockfile` in example/ and in crates/ferrobase-build/tests/fixture-uniwind/")
    });

    for platform in ["ios", "android"] {
        let out = work.path().join(platform);
        let (wall, result) = build(&app, &out, platform, empty_path.path());
        assert_eq!(result["platform"], platform, "{result}");
        assert_eq!(result["bytecodeVersion"], 99, "{result}");
        let manifest = ferrobase_build::read_native_manifest(&out).expect("the manifest verifies");
        assert_eq!(manifest.bundle_id, result["bundleId"], "{result}");
        assert_eq!(manifest.launch, "bundle.hbc");
        // The ids that CI compares between the targets are ids of a build with React Compiler on.
        let report = &result["reactCompiler"];
        assert_eq!(report["state"], "on", "{report}");
        assert_eq!(report["failedFiles"], 0, "{report}");
        assert!(report["compiledFiles"].as_u64().unwrap() >= ROUTES as u64, "{report}");
        let bytecode = std::fs::read(out.join("bundle.hbc")).unwrap();
        // Seed 1 and 300 routes make one app on every machine: CI compares these lines between the three targets.
        println!("nativeBundleId {platform}: {}", manifest.bundle_id);
        println!("bundleHbcSha256 {platform}: {}", sha256_hex(&bytecode));
        println!("nativeReactCompilerFiles {platform}: {}", report["compiledFiles"]);
        println!("bundle.hbc {platform}: {} bytes", bytecode.len());
        println!("build {platform} (new process, bundle and Hermes compile): {} ms wall", wall.as_millis());
    }
}
