//! The numbers of the web build for a generated app of 300 routes (design 5a, section 9). The test is
//! ignored: run it with `cargo test --release -p ferrobase --test build_numbers -- --ignored --nocapture`.
//! It runs the real binary, so each build is a new process, and it prints the numbers. It asserts
//! correctness only: both builds succeed, the two outputs are the same bytes, and the manifest verifies.
#[path = "../../ferrobase-build/tests/support/generate_app.rs"]
mod generate_app;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

use serde_json::Value;

const ROUTES: usize = 300;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in std::fs::read_dir(next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                files.insert(path.strip_prefix(dir).unwrap().to_string_lossy().into_owned(), std::fs::read(&path).unwrap());
            }
        }
    }
    files
}

/// One build in a new process, with an empty environment and an empty `PATH`: the wall time and the JSON.
fn build(app: &Path, out: &Path, empty_path: &Path) -> (std::time::Duration, Value) {
    build_with(app, out, empty_path, &[])
}

/// [`build`] with the arguments `extra`.
fn build_with(app: &Path, out: &Path, empty_path: &Path, extra: &[&std::ffi::OsStr]) -> (std::time::Duration, Value) {
    let started = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_ferrobase"))
        .args(["build", "--app"])
        .arg(app)
        .arg("--out")
        .arg(out)
        .arg("--json")
        .args(extra)
        .env_clear()
        .env("PATH", empty_path)
        .output()
        .unwrap();
    let wall = started.elapsed();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    (wall, serde_json::from_slice(&output.stdout).unwrap())
}

#[test]
#[ignore = "prints numbers for a 300-route build; run with --ignored in release mode"]
fn the_build_of_300_routes_prints_its_numbers() {
    let work = tempfile::tempdir().unwrap();
    let empty_path = tempfile::tempdir().unwrap();
    let app = work.path().join("app");
    generate_app::generate_app(&app, &generate_app::Spec { routes: ROUTES, seed: 1 }).unwrap();
    generate_app::link_node_modules(&app, &repo_root()).unwrap();
    let (out_a, out_b) = (work.path().join("out-a"), work.path().join("out-b"));

    let (cold_wall, cold) = build(&app, &out_a, empty_path.path());
    let (second_wall, second) = build(&app, &out_b, empty_path.path());
    assert_eq!(read_tree(&out_a), read_tree(&out_b), "two builds of one app give different bytes");
    // The ids that CI compares between the targets are ids of a build with React Compiler on.
    for build in [&cold, &second] {
        assert_eq!(build["reactCompiler"]["state"], "on", "{}", build["reactCompiler"]);
        assert_eq!(build["reactCompiler"]["failedFiles"], 0, "{}", build["reactCompiler"]);
        assert!(build["reactCompiler"]["compiledFiles"].as_u64().unwrap() >= ROUTES as u64, "{}", build["reactCompiler"]);
    }
    assert_eq!(cold["reactCompiler"], second["reactCompiler"]);

    // React Compiler off, and a cold and a warm React Compiler cache. The cache gives the bytes of a build with no
    // cache, and the warm build reads each file from it.
    let out_off = work.path().join("out-off");
    let (_, off) = build_with(&app, &out_off, empty_path.path(), &["--no-react-compiler".as_ref()]);
    assert_eq!(off["reactCompiler"]["state"], "off (option)");
    let cache = work.path().join("cache");
    let with_cache = ["--cache".as_ref(), cache.as_os_str()];
    let (out_cold, out_warm) = (work.path().join("out-cache-cold"), work.path().join("out-cache-warm"));
    let (_, cache_cold) = build_with(&app, &out_cold, empty_path.path(), &with_cache);
    let (_, cache_warm) = build_with(&app, &out_warm, empty_path.path(), &with_cache);
    assert_eq!(read_tree(&out_a), read_tree(&out_warm), "the warm cache gives other bytes");
    let read = |b: &Value| b["reactCompiler"]["compiledFiles"].as_u64().unwrap() + b["reactCompiler"]["unchangedFiles"].as_u64().unwrap();
    assert_eq!(cache_cold["reactCompiler"]["cacheHits"], 0);
    assert_eq!(cache_warm["reactCompiler"]["cacheHits"].as_u64(), Some(read(&cache_warm)), "{}", cache_warm["reactCompiler"]);

    let started = Instant::now();
    let manifest = ferrobase_build::read_manifest(&out_a).expect("the manifest verifies");
    let read_manifest = started.elapsed();
    let total_off: u64 = ferrobase_build::read_manifest(&out_off).expect("the manifest verifies").files.values().map(|f| f.bytes).sum();

    let chunks = manifest.files.keys().filter(|name| name.ends_with(".js")).count();
    let total: u64 = manifest.files.values().map(|f| f.bytes).sum();
    let entry = manifest.files[&manifest.entry].bytes;
    let mb = |bytes: u64| format!("{} KiB", bytes / 1024);
    // Seed 1 and 300 routes make one app on every machine: CI compares this id between the three targets.
    println!("buildId: {}", manifest.build_id);
    println!("reactCompilerFiles: {}", cold["reactCompiler"]["compiledFiles"]);
    println!("routes: {ROUTES} pages (from {} route entries in the manifest)", manifest.routes.len());
    println!("cold build (new process, first run): {} ms in the command, {} ms wall", cold["durationMs"], cold_wall.as_millis());
    println!("second build (new process): {} ms in the command, {} ms wall", second["durationMs"], second_wall.as_millis());
    println!("peak memory (resident, cold build): {}", cold["peakMemoryBytes"].as_u64().map_or("not given".into(), mb));
    println!("peak memory (resident, second build): {}", second["peakMemoryBytes"].as_u64().map_or("not given".into(), mb));
    println!("chunks (.js files): {chunks}");
    println!("total output: {total} bytes in {} files ({})", manifest.files.len(), mb(total));
    println!("entry chunk: {entry} bytes");
    println!("read_manifest: {} ms", read_manifest.as_millis());
    println!("React Compiler off (--no-react-compiler): {} ms in the command, total output {total_off} bytes", off["durationMs"]);
    println!(
        "React Compiler cache, cold: {} ms in the command, {} misses",
        cache_cold["durationMs"], cache_cold["reactCompiler"]["cacheMisses"]
    );
    println!(
        "React Compiler cache, warm: {} ms in the command, {} hits",
        cache_warm["durationMs"], cache_warm["reactCompiler"]["cacheHits"]
    );
}
