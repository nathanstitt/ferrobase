//! The numbers of web dev mode in a long session (`docs/specs/2026-12-07-build-5d-web-dev-design.md`, section 22,
//! fact U8). The test is ignored: run it with
//! `cargo test --release -p ferrobase --test numbers -- --ignored --nocapture dev_numbers::`.
//! It prints the numbers and asserts correctness only.
use std::path::Path;

use ferrobase_build::dev::{ChangeKind, ClientUpdate, DevOptions, DevWeb, FileChange};

const EXAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../example");

/// A copy of the example app but its `node_modules` (a link to the example's) and its build output.
fn example_copy() -> tempfile::TempDir {
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }
    let app = ferrobase_testlog::private_tempdir();
    for entry in std::fs::read_dir(EXAMPLE).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "node_modules" || name == "dist" {
            continue;
        }
        if entry.path().is_dir() {
            copy(&entry.path(), &app.path().join(&name));
        } else {
            std::fs::copy(entry.path(), app.path().join(&name)).unwrap();
        }
    }
    std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.path().join("node_modules")).unwrap();
    app
}

/// The tasks after which the test prints its numbers.
const REPORTS: [usize; 5] = [1, 10, 50, 100, 200];

/// The resident size of this process now, in bytes, from `ps` (KiB on macOS and Linux).
fn resident_bytes() -> u64 {
    let output = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().unwrap();
    String::from_utf8(output.stdout).unwrap().trim().parse::<u64>().unwrap() * 1024
}

/// A PNG file of 64 bytes whose last bytes hold `n`: a new asset for each task.
fn png(n: usize) -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    bytes.resize(56, 0);
    bytes.extend_from_slice(&u64::try_from(n).unwrap().to_be_bytes());
    bytes
}

/// The home page with the counter `n`: in a comment, in a string, and in the name of the image that it imports. With
/// `new_image`, task `n` imports `u8-<n>.png` in place of the image of the task before; else always `u8-0.png`.
fn home(original: &str, n: usize, new_image: bool) -> String {
    let image = if new_image { n } else { 0 };
    format!("// u8 task {n}\nimport u8Image from './u8-{image}.png'\nexport const u8Marker = 'U8_TASK_{n} ' + String(u8Image)\n{original}")
}

/// Fact U8: the resident size of a session of 200 changes of the home page, which a page holds, each with a new image
/// in place of the one before; and what the session keeps: the files of the asset sink, the modules of the engine,
/// the held routes, the record of resolutions and the parse cache of the importer search.
#[tokio::test]
#[ignore = "a measurement: run with --ignored --nocapture"]
async fn u8_two_hundred_changes() {
    session("u8", true, &REPORTS).await;
}

/// The control of `u8_two_hundred_changes`: the same session, but each task changes only the text of the home page
/// (no new module), so the resident size shows what a task keeps when the stores get no new entry.
#[tokio::test]
#[ignore = "a measurement: run with --ignored --nocapture"]
async fn u8_two_hundred_changes_of_text_only() {
    session("u8_text_only", false, &REPORTS).await;
}

/// The control for 1000 tasks: whether the resident size levels off after 200.
#[tokio::test]
#[ignore = "a measurement: run with --ignored --nocapture"]
async fn u8_a_thousand_changes_of_text_only() {
    session("u8_text_1000", false, &[1, 10, 100, 200, 500, 1000]).await;
}

/// Tasks on a copy of the example app, up to the last of `reports`; prints the numbers after each task of `reports`
/// with the label `label`.
async fn session(label: &str, new_image: bool, reports: &[usize]) {
    let copy = example_copy();
    let app = copy.path().canonicalize().unwrap();
    let index = app.join("app/index.tsx");
    let original = std::fs::read_to_string(&index).unwrap();
    std::fs::write(app.join("app/u8-0.png"), png(0)).unwrap();
    std::fs::write(&index, home(&original, 0, new_image)).unwrap();
    let (dev, first) = DevWeb::start(&app, DevOptions { fast_refresh: true, ..Default::default() }).await.unwrap();
    assert!(first.build.is_ok(), "{:#?}", first.build.err());
    dev.register_client("c1").await;
    // The id as a page sees it (D31): relative to the app. An absolute id is `LazyError::Unknown`.
    let home_id = "app/index.tsx?rolldown-lazy=1";
    let lazy = dev.lazy(home_id, "c1").await.unwrap_or_else(|error| panic!("{error:#?}"));
    dev.delivered(&lazy.file).await;
    let started = std::time::Instant::now();
    for n in 1..=reports.last().copied().unwrap_or_default() {
        let mut changes = vec![FileChange { path: index.clone(), kind: ChangeKind::Update }];
        if new_image {
            let image = app.join(format!("app/u8-{n}.png"));
            std::fs::write(&image, png(n)).unwrap();
            changes.insert(0, FileChange { path: image, kind: ChangeKind::Create });
        }
        std::fs::write(&index, home(&original, n, new_image)).unwrap();
        let task = dev.change(&changes).await;
        assert!(task.build.is_ok(), "task {n}: {:#?}", task.build.err());
        let patch = task.updates.iter().find_map(|update| match update {
            ClientUpdate::Patch { client, patch } if client == "c1" => Some(patch),
            _ => None,
        });
        let patch = patch.unwrap_or_else(|| panic!("task {n} gave no patch for c1: {:#?}", task.updates));
        assert!(patch.code.contains(&format!("U8_TASK_{n} ")), "task {n}: the patch has no counter");
        dev.delivered(&patch.file).await;
        if reports.contains(&n) {
            let (sink_files, sink_bytes) = dev.sink_size();
            let kept = dev.kept();
            let peak = ferrobase::memory::peak_resident_bytes().unwrap_or_default();
            println!(
                "{label}: after={n} peak_resident_bytes={peak} resident_bytes={} sink_files={sink_files} sink_bytes={sink_bytes} engine_modules={} held_routes={} resolution_importers={} resolutions={} parsed_modules={} elapsed_ms={}",
                resident_bytes(),
                kept.engine_modules,
                kept.held_routes,
                kept.resolution_importers,
                kept.resolutions,
                kept.parsed_modules,
                started.elapsed().as_millis()
            );
        }
    }
    dev.close().await.unwrap();
}
