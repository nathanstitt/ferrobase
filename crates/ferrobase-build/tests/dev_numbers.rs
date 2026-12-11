//! The numbers of web dev mode in the generated app of 300 routes (`docs/specs/2026-12-07-build-5d-web-dev-design.md`,
//! section 22). Each test is ignored: run them with
//! `cargo test --release -p ferrobase-build --test dev_numbers -- --ignored --nocapture`.
//! They print the numbers (the median of the runs, with the low and the high) and assert correctness only.
#[path = "support/generate_app.rs"]
mod generate_app;

use std::path::{Path, PathBuf};
use std::time::Instant;

use ferrobase_build::dev::{ChangeKind, ClientUpdate, DevOptions, DevWeb, FileChange, LazyChunk, LazyError, Patch, Task};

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

/// The id of a lazy route as a page sees it: relative to the app (D31).
fn id_of(_root: &Path, file: &str) -> String {
    format!("{file}?rolldown-lazy=1")
}

fn chunk(result: Result<LazyChunk, LazyError>) -> LazyChunk {
    match result {
        Ok(chunk) => chunk,
        Err(error) => panic!("the lazy compile failed: {error:#?}"),
    }
}

fn built(task: &Task) {
    if let Err(errors) = &task.build {
        panic!("the task failed: {errors:#?}");
    }
}

/// What a page does when it opens a route: it asks for the lazy chunk and runs it.
async fn visit(dev: &DevWeb, id: &str, client: &str) {
    let lazy = chunk(dev.lazy(id, client).await);
    dev.delivered(&lazy.file).await;
}

/// The patch of `client` in `task`; the update must be a patch.
fn patch_of(task: &Task, client: &str) -> Patch {
    let found = task.updates.iter().find_map(|update| match update {
        ClientUpdate::Patch { client: c, patch } if c == client => Some(patch.clone()),
        _ => None,
    });
    found.unwrap_or_else(|| panic!("no patch for {client}: {:#?}", task.updates))
}

/// The module ids of the factories of a patch: the first argument of each `registerFactory(`.
fn factory_ids(code: &str) -> Vec<String> {
    code.split("registerFactory(")
        .skip(1)
        .filter_map(|rest| {
            let rest = rest.trim_start();
            let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            let rest = &rest[1..];
            rest.find(quote).map(|end| rest[..end].to_string())
        })
        .collect()
}

/// The kinds of the carried modules: route and layout files under `app/`, modules under `lib/`, modules of
/// `node_modules`, and the rest (virtual modules).
fn kinds(ids: &[String]) -> String {
    let count = |test: &dyn Fn(&str) -> bool| ids.iter().filter(|id| test(id)).count();
    let app = count(&|id| id.contains("/app/") || id.starts_with("app/"));
    let lib = count(&|id| id.contains("/lib/") || id.starts_with("lib/"));
    let modules = count(&|id| id.contains("node_modules"));
    let other = ids.len() - app - lib - modules;
    format!("app={app} lib={lib} node_modules={modules} other={other}")
}

/// The median, the low and the high of `values`.
fn spread(values: &[u128]) -> String {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let median = sorted.get(sorted.len() / 2).copied().unwrap_or_default();
    format!(
        "median={median} low={} high={} runs={}",
        sorted.first().copied().unwrap_or_default(),
        sorted.last().copied().unwrap_or_default(),
        sorted.len()
    )
}

/// One patch: its size, its modules and the time of its task.
struct Measured {
    bytes: usize,
    ids: Vec<String>,
    task_ms: u128,
}

/// Writes `lib/components/c00.tsx` as its generated text (`text`) with `marker` in its label, and measures the patch of
/// `c1`.
async fn change_component(dev: &DevWeb, root: &Path, text: &str, marker: &str) -> Measured {
    let file = root.join("lib/components/c00.tsx");
    let changed = text.replace("text-white font-bold'>{`${label}", &format!("text-white font-bold'>{{`{marker} ${{label}}"));
    assert_ne!(changed, text, "the component text did not change");
    std::fs::write(&file, changed).unwrap();
    let started = Instant::now();
    let task = dev.change(&[FileChange { path: file, kind: ChangeKind::Update }]).await;
    let task_ms = started.elapsed().as_millis();
    built(&task);
    let patch = patch_of(&task, "c1");
    assert!(patch.code.contains(marker), "the patch does not hold the changed text");
    dev.delivered(&patch.file).await;
    Measured { bytes: patch.code.len(), ids: factory_ids(&patch.code), task_ms }
}

/// The first and the second patch of the shared component `c00` for a page that opened `routes`, in `runs` runs of a
/// new engine each. Prints the numbers.
async fn first_patch(case: &str, runs: usize, routes: impl Fn(&DevWeb, &Path) -> Vec<String>) {
    let mut first_ms = Vec::new();
    let mut second_ms = Vec::new();
    let mut shape = None;
    for _ in 0..runs {
        let (_dir, root) = app();
        let (dev, first) = DevWeb::start(&root, DevOptions { fast_refresh: true, ..Default::default() }).await.unwrap();
        built(&first);
        dev.register_client("c1").await;
        let opened = routes(&dev, &root);
        for id in &opened {
            visit(&dev, id, "c1").await;
        }
        let text = std::fs::read_to_string(root.join("lib/components/c00.tsx")).unwrap();
        let one = change_component(&dev, &root, &text, "U5_FIRST").await;
        let two = change_component(&dev, &root, &text, "U5_SECOND").await;
        first_ms.push(one.task_ms);
        second_ms.push(two.task_ms);
        // The bytes and the modules are the same in each run (the same app, the same change); the times are not.
        shape.get_or_insert((opened.len(), one.bytes, one.ids.clone(), two.bytes, two.ids.clone()));
        dev.close().await.unwrap();
    }
    let (opened, first_bytes, first_ids, second_bytes, second_ids) = shape.unwrap();
    println!(
        "u5 {case}: routes_opened={opened}\n  first:  patch_bytes={first_bytes} carried_modules={} ({}) task_ms {}\n  second: patch_bytes={second_bytes} carried_modules={} ({}) task_ms {}",
        first_ids.len(),
        kinds(&first_ids),
        spread(&first_ms),
        second_ids.len(),
        kinds(&second_ids),
        spread(&second_ms),
    );
    println!("u5 {case}: first patch modules: {first_ids:#?}");
}

/// Fact U5: with no static `accept`, the first patch of a shared component. Two pages: one that opened only the home
/// page (which imports the component through `gallery.tsx`), and one that opened every route.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement: run with --ignored --nocapture"]
async fn u5_the_first_patch_of_a_shared_component() {
    first_patch("home only", 5, |_, root| vec![id_of(root, "app/index.tsx")]).await;
    first_patch("every route", 3, |dev, _| dev.lazy_ids()).await;
}

/// The cost of a failed first visit (`Core::drop_route`: the route leaves the build by one full build of the engine),
/// in the app of 300 routes that a page opened except for ten routes. Five of them fail (a missing export of app
/// code); five are good first visits, for comparison. Then five full builds of the engine.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement: run with --ignored --nocapture"]
async fn drop_route_the_cost_of_a_failed_first_visit() {
    let (_dir, root) = app();
    let (dev, first) = DevWeb::start(&root, DevOptions { fast_refresh: true, ..Default::default() }).await.unwrap();
    built(&first);
    let ids = dev.lazy_ids();
    let pages: Vec<String> = ids.iter().filter(|id| id.contains("/section-") && !id.contains("_layout")).cloned().collect();
    let (held_back, _) = pages.split_at(10);
    let held_back = held_back.to_vec();
    for id in ids.iter().filter(|id| !held_back.contains(id)) {
        visit(&dev, id, "c1").await;
    }
    let mut failed_ms = Vec::new();
    let mut good_ms = Vec::new();
    for (index, id) in held_back.iter().enumerate() {
        let started = Instant::now();
        if index % 2 == 0 {
            let file = root.join(id.trim_end_matches("?rolldown-lazy=1"));
            let text = std::fs::read_to_string(&file).unwrap();
            std::fs::write(&file, format!("import {{ dropMissing }} from '../../../lib/m00'\n{text}export const d = dropMissing\n"))
                .unwrap();
            match dev.lazy(id, "c1").await {
                Err(LazyError::Failed(errors)) => assert!(errors.iter().any(|e| e.code == "missing_export"), "{errors:#?}"),
                other => panic!("the visit must fail with the missing export: {other:#?}"),
            }
            failed_ms.push(started.elapsed().as_millis());
        } else {
            visit(&dev, id, "c1").await;
            good_ms.push(started.elapsed().as_millis());
        }
    }
    let mut full_ms = Vec::new();
    let mut transformed = 0;
    for _ in 0..5 {
        let started = Instant::now();
        let task = dev.full_build().await.unwrap();
        full_ms.push(started.elapsed().as_millis());
        built(&task);
        transformed = task.transformed.len();
    }
    println!(
        "drop_route: routes={} opened={} failed_first_visit_ms {}\n  good_first_visit_ms {}\n  full_build_ms {} (modules transformed in a full build: {transformed})",
        ids.len(),
        ids.len() - 5,
        spread(&failed_ms),
        spread(&good_ms),
        spread(&full_ms),
    );
    dev.close().await.unwrap();
}
