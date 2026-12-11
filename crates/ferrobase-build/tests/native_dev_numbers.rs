//! Fact N5 (`docs/specs/2026-12-10-native-dev-5e-design.md`, section 5): the time and the memory of the first native
//! dev build of the generated app of 300 routes, the lowering step, one change, and the resident size of a process with
//! the web engine and both native engines. Each test is ignored: run them with
//! `cargo test --release -p ferrobase-build --test native_dev_numbers -- --ignored --nocapture --test-threads 1`.
//! Each prints lines `n5 <name> <value> <unit>` (the median of 3 runs) and asserts only that each build is good.
#[path = "support/generate_app.rs"]
mod generate_app;

use std::path::{Path, PathBuf};
use std::time::Instant;

use ferrobase_build::dev::{ChangeKind, ClientUpdate, DevOptions, DevWeb, FileChange};
use ferrobase_build::{BuildEnv, CompileWatch, DevNative, NativeDevOptions, NativeTask, Platform, ReactCompiler, lower, lower_patch};

const PLATFORMS: [Platform; 2] = [Platform::Ios, Platform::Android];
const RUNS: usize = 3;
const CLIENT: &str = "n5";
/// The shared component that the change edits.
const SHARED: &str = "lib/components/c00.tsx";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// The generated app of 300 routes in a temporary directory, by its canonical path.
fn app() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    generate_app::generate_app(&root, &generate_app::Spec { routes: 300, seed: 1 }).unwrap();
    generate_app::link_node_modules(&root, &repo()).unwrap();
    (dir, root)
}

fn options(platform: Platform) -> NativeDevOptions {
    NativeDevOptions {
        platform,
        env: BuildEnv::new(),
        fast_refresh: true,
        react_compiler: ReactCompiler::FromApp,
        cache: None,
        maps: false,
        watch: CompileWatch::default(),
        engine: 1,
    }
}

/// The resident size of this process now, in MiB, from `ps` (KiB on macOS and Linux).
fn resident_mib() -> u64 {
    let output = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().unwrap();
    String::from_utf8(output.stdout).unwrap().trim().parse::<u64>().unwrap() / 1024
}

/// The time since `started`, in ms.
fn ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap()
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap()
}

fn print(name: &str, mut values: Vec<u64>, unit: &str) {
    values.sort_unstable();
    println!("n5 {name} {} {unit}", values[values.len() / 2]);
}

fn chunk(platform: Platform, task: &NativeTask) -> String {
    match &task.build {
        Ok(output) => output.chunk.to_string(),
        Err(errors) => panic!("{platform}: the build failed: {errors:#?}"),
    }
}

/// The text of the shared component with `marker` in it (a new export at its end).
fn changed(original: &str, marker: &str) -> String {
    format!("{original}\nexport const n5Marker = '{marker}'\n")
}

/// The time of the first build, the resident size after it, the bytes of the chunk and the count of its modules.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement: run with --ignored --nocapture"]
async fn n5_the_first_native_dev_build_of_the_app_of_300_routes() {
    for platform in PLATFORMS {
        let (mut time, mut rss, mut bytes, mut modules, mut app_modules) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for _ in 0..RUNS {
            let (_dir, root) = app();
            let started = Instant::now();
            let (dev, task) = DevNative::start(&root, options(platform)).await.unwrap();
            time.push(ms(started));
            rss.push(resident_mib());
            let code = chunk(platform, &task);
            bytes.push(count(code.len()));
            modules.push(count(code.matches("createModuleHotContext(\"").count()));
            // Each route file is in the one chunk (no lazy routes).
            let routes = code.matches("createModuleHotContext(\"app/").count();
            assert!(routes >= 300, "{platform}: {routes} modules of app/ in the chunk");
            app_modules.push(count(routes));
            dev.close().await.unwrap();
        }
        print(&format!("{platform}_chunk_app_modules"), app_modules, "modules");
        print(&format!("{platform}_first_build_time"), time, "ms");
        print(&format!("{platform}_resident_after_first_build"), rss, "MiB");
        print(&format!("{platform}_chunk_bytes"), bytes, "bytes");
        print(&format!("{platform}_chunk_modules"), modules, "modules");
    }
}

/// The time of the lowering step of the whole chunk, and its bytes after it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement: run with --ignored --nocapture"]
async fn n5_the_lowering_step_of_that_chunk() {
    let (_dir, root) = app();
    for platform in PLATFORMS {
        let (dev, task) = DevNative::start(&root, options(platform)).await.unwrap();
        let code = chunk(platform, &task);
        let (mut time, mut bytes) = (Vec::new(), Vec::new());
        for _ in 0..RUNS {
            let started = Instant::now();
            let lowered = lower(&code).unwrap();
            time.push(ms(started));
            bytes.push(count(lowered.len()));
        }
        print(&format!("{platform}_lowering_time"), time, "ms");
        print(&format!("{platform}_lowered_bytes"), bytes, "bytes");
        dev.close().await.unwrap();
    }
}

/// One change of a shared component: the time of the task (the patch is lowered in it), the bytes of the patch, and the
/// time of the lowering step for a text of that size (the lowering of the lowered patch again).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement: run with --ignored --nocapture"]
async fn n5_one_change_of_a_shared_component() {
    for platform in PLATFORMS {
        let (mut time, mut bytes, mut lower_time) = (Vec::new(), Vec::new(), Vec::new());
        for run in 0..RUNS {
            let (_dir, root) = app();
            let (dev, task) = DevNative::start(&root, options(platform)).await.unwrap();
            chunk(platform, &task);
            dev.register_client(CLIENT).await;
            let file = root.join(SHARED);
            let original = std::fs::read_to_string(&file).unwrap();
            std::fs::write(&file, changed(&original, &format!("N5_{run}"))).unwrap();
            let started = Instant::now();
            let task = dev.change(&[FileChange { path: file, kind: ChangeKind::Update }]).await;
            time.push(ms(started));
            chunk(platform, &task);
            let patch = task
                .updates
                .iter()
                .find_map(|update| match update {
                    ClientUpdate::Patch { client, patch } if client == CLIENT => Some(patch.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{platform}: no patch: {:#?}", task.updates));
            assert!(patch.code.contains(&format!("N5_{run}")), "{platform}: the patch does not hold the change");
            bytes.push(count(patch.code.len()));
            let started = Instant::now();
            lower_patch(&patch.code).unwrap();
            lower_time.push(ms(started));
            dev.close().await.unwrap();
        }
        print(&format!("{platform}_change_time"), time, "ms");
        print(&format!("{platform}_patch_bytes"), bytes, "bytes");
        print(&format!("{platform}_patch_lowering_time"), lower_time, "ms");
    }
}

/// The resident size of this process with the web engine and both native engines of one app: after the three first
/// builds, and after 50 changes of the shared component (each engine runs each change). This is the number of the 4 GB
/// limit (question 2 of spec 28).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement: run with --ignored --nocapture"]
async fn n5_two_native_engines_and_the_web_engine() {
    let (mut first, mut after) = (Vec::new(), Vec::new());
    for _ in 0..RUNS {
        let (_dir, root) = app();
        let (web, task) = DevWeb::start(&root, DevOptions { fast_refresh: true, ..Default::default() }).await.unwrap();
        assert!(task.build.is_ok(), "web: {:#?}", task.build.err());
        web.register_client(CLIENT).await;
        let mut natives = Vec::new();
        for platform in PLATFORMS {
            let (dev, task) = DevNative::start(&root, options(platform)).await.unwrap();
            chunk(platform, &task);
            dev.register_client(CLIENT).await;
            natives.push((platform, dev));
        }
        first.push(resident_mib());
        let file = root.join(SHARED);
        let original = std::fs::read_to_string(&file).unwrap();
        for n in 0..50 {
            std::fs::write(&file, changed(&original, &format!("N5_CHANGE_{n}"))).unwrap();
            let change = [FileChange { path: file.clone(), kind: ChangeKind::Update }];
            let task = web.change(&change).await;
            assert!(task.build.is_ok(), "web change {n}: {:#?}", task.build.err());
            for (platform, dev) in &natives {
                chunk(*platform, &dev.change(&change).await);
            }
        }
        after.push(resident_mib());
        web.close().await.unwrap();
        for (_, dev) in natives {
            dev.close().await.unwrap();
        }
    }
    print("three_engines_resident_after_first_builds", first, "MiB");
    print("three_engines_resident_after_50_changes", after, "MiB");
}

/// The cost of the end of a native dev build (the ruling after Review 9, for the report of Task 12): for one change of
/// the shared component, the time of the task, of the checks of the text for Hermes on its chunk, of a new style
/// module (Tailwind and uniwind's build code), and of the check that keeps a style module (Review 11). The median of
/// 10 changes, with no client. Run it in release mode (`--release`, feature `test-support`).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement: run with --ignored --nocapture"]
async fn n5_the_end_of_a_build_the_style_module_and_the_hermes_check() {
    const CHANGES: usize = 10;
    let (_dir, root) = app();
    let entry = root.join("global.css");
    let file = root.join(SHARED);
    let original = std::fs::read_to_string(&file).unwrap();
    for platform in PLATFORMS {
        std::fs::write(&file, &original).unwrap();
        let (dev, task) = DevNative::start(&root, options(platform)).await.unwrap();
        chunk(platform, &task);
        let (mut change, mut check, mut made, mut kept) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for n in 0..CHANGES {
            std::fs::write(&file, changed(&original, &format!("N5_END_{platform}_{n}"))).unwrap();
            let started = Instant::now();
            let task = dev.change(&[FileChange { path: file.clone(), kind: ChangeKind::Update }]).await;
            change.push(ms(started));
            let code = chunk(platform, &task);
            let started = Instant::now();
            ferrobase_build::hermes_dev_check_for_tests(&code).unwrap();
            check.push(ms(started));
            let (module, current) = ferrobase_build::native_dev_style_costs_for_tests(&root, &entry, platform).await.unwrap();
            made.push(u64::try_from(module.as_millis()).unwrap());
            kept.push(u64::try_from(current.as_millis()).unwrap());
        }
        print(&format!("{platform}_end_change_time"), change, "ms");
        print(&format!("{platform}_end_hermes_check_time"), check, "ms");
        print(&format!("{platform}_end_style_module_time"), made, "ms");
        print(&format!("{platform}_end_style_keep_check_time"), kept, "ms");
        dev.close().await.unwrap();
    }
}
