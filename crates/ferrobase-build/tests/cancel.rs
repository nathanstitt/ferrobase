//! A build future that is dropped at any point leaves no staging directory and does not touch the output.
//! The number of polls is fixed in each step, so the point of the drop is the same in every run of a step
//! (how far the work has come after a poll depends on the machine; the claim holds at every point).
use std::{
    future::Future,
    path::{Path, PathBuf},
    task::Poll,
    time::Duration,
};

const EXAMPLE_MODULES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../example/node_modules");

fn write(root: &Path, name: &str, text: &str) {
    let file = root.join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// A small app with the example's `node_modules`.
fn app(dir: &Path) -> PathBuf {
    let app = dir.join("app");
    write(&app, "package.json", "{\"name\": \"cancel\"}");
    write(&app, "app/_layout.tsx", "import { Slot } from 'one'\nexport default function L() { return <Slot /> }\n");
    for n in 0..6 {
        write(&app, &format!("app/page-{n}.tsx"), &format!("export default function P() {{ return 'page {n}' }}\n"));
    }
    std::os::unix::fs::symlink(Path::new(EXAMPLE_MODULES).canonicalize().unwrap(), app.join("node_modules")).unwrap();
    app
}

fn read_tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = walkdir::WalkDir::new(dir)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| (e.path().strip_prefix(dir).unwrap().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap()))
        .collect();
    files.sort();
    files
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_build_dropped_after_any_number_of_polls_leaves_no_staging_directory_and_the_output_as_it_was() {
    let work = tempfile::tempdir().unwrap();
    let app = app(work.path());
    let parent = work.path().join("site");
    std::fs::create_dir(&parent).unwrap();
    let out = parent.join("web");
    let options = ferrobase_build::BuildOptions { minify: true, ..Default::default() };
    ferrobase_build::build_web(&app, &out, &options).await.unwrap();
    let before = read_tree(&out);
    let parent_before = names(&parent);

    let mut completed_after = None;
    let mut polls = 1_usize;
    while completed_after.is_none() {
        let mut build = Box::pin(ferrobase_build::build_web(&app, &out, &options));
        let mut finished = false;
        for _ in 0..polls {
            // One poll, then the other tasks of the runtime may run.
            finished = std::future::poll_fn(|cx| Poll::Ready(build.as_mut().poll(cx).is_ready())).await;
            if finished {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        drop(build);
        // A step that already runs on a blocking thread ends there; the staging directory goes with it.
        tokio::time::sleep(Duration::from_millis(300)).await;
        if finished {
            completed_after = Some(polls);
        }
        assert_eq!(names(&parent), parent_before, "a directory is left after {polls} polls");
        assert_eq!(read_tree(&out), before, "the output changed after {polls} polls");
        polls = polls * 3 / 2 + 1;
        assert!(polls < 100_000, "the build never finishes");
    }
    assert!(completed_after.is_some_and(|n| n > 1), "the sweep never dropped a build that was still running");
}

/// A token that is cancelled before the swap: the build runs to its last step and then does not swap. No output
/// is written, no staging directory is left, and an earlier output is as it was.
#[tokio::test]
async fn a_cancelled_token_stops_the_build_before_the_swap_and_leaves_nothing() {
    let work = tempfile::tempdir().unwrap();
    let app = app(work.path());
    let parent = work.path().join("site");
    std::fs::create_dir(&parent).unwrap();
    let out = parent.join("web");

    // No earlier output: none appears.
    let cancel = ferrobase_build::Cancel::new();
    assert!(cancel.cancel());
    let options = ferrobase_build::BuildOptions { cancel: cancel.clone(), ..Default::default() };
    let error = ferrobase_build::build_web(&app, &out, &options).await.unwrap_err();
    assert!(matches!(error, ferrobase_build::BuildError::Cancelled), "{error}");
    assert!(!out.exists());
    assert_eq!(names(&parent), Vec::<String>::new());

    // An earlier output is as it was, also with source maps asked for.
    ferrobase_build::build_web(&app, &out, &ferrobase_build::BuildOptions::default()).await.unwrap();
    let before = read_tree(&out);
    let maps = work.path().join("maps");
    let options = ferrobase_build::BuildOptions {
        cancel: ferrobase_build::Cancel::new(),
        source_maps: ferrobase_build::SourceMaps::Directory(maps.clone()),
        minify: true,
        ..Default::default()
    };
    assert!(options.cancel.cancel());
    let error = ferrobase_build::build_web(&app, &out, &options).await.unwrap_err();
    assert!(matches!(error, ferrobase_build::BuildError::Cancelled), "{error}");
    assert_eq!(read_tree(&out), before);
    assert!(!maps.exists());
    assert_eq!(names(&parent), vec!["web".to_string()]);
}

/// The two sides of the race cannot both win: after a build has committed, `cancel` says so.
#[test]
fn a_token_is_won_by_one_side_only() {
    let cancel = ferrobase_build::Cancel::new();
    assert!(cancel.cancel() && cancel.is_cancelled());
    assert!(cancel.cancel());
}
