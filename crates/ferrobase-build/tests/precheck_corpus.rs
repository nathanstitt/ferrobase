//! The Oxc pre-check of the plain scripts of `node_modules` against the SWC path alone, on each such script of
//! `example/node_modules` and `e2e-native/fixture/node_modules`: the Flow decision of the native and the web build
//! and the bytes of the native build's SWC transforms are the same with and without the pre-check.
//!
//! Scope: the native transforms with no map and no worklets, and the web build's Flow decision. The web build's field
//! step and the mapped path (dev with maps) are not compared: they call the same functions on the same `ScriptText`.
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use ferrobase_build::precheck_comparison_for_tests;

/// The counts of one tree.
#[derive(Debug, Default)]
struct Counts {
    scripts: usize,
    in_scope: usize,
    cleared_flow: usize,
    cleared_fields: usize,
    not_utf8: usize,
}

/// The scripts (`.js .jsx .mjs .cjs`) of `app/node_modules`, links not followed (pnpm's store holds each file once).
fn scripts(app: &Path) -> Vec<PathBuf> {
    let modules = app.join("node_modules");
    assert!(modules.is_dir(), "{} is missing; run `pnpm install --frozen-lockfile` in {}", modules.display(), app.display());
    walkdir::WalkDir::new(&modules)
        .follow_links(false)
        .into_iter()
        .map(|entry| entry.unwrap_or_else(|e| panic!("cannot walk {}: {e}", modules.display())))
        .filter(|entry| entry.file_type().is_file())
        .map(walkdir::DirEntry::into_path)
        .filter(|path| path.extension().is_some_and(|ext| ["js", "jsx", "mjs", "cjs"].iter().any(|s| ext == *s)))
        .collect()
}

/// Compares each script of `app/node_modules` on all threads; the files whose results differ, and the counts.
fn compare(app: &Path) -> (Vec<String>, Counts) {
    let files = scripts(app);
    let next = AtomicUsize::new(0);
    let counts = Mutex::new(Counts { scripts: files.len(), ..Counts::default() });
    let differ = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            // The default stack, as the build's own threads have: a file of the corpus that is too deep for the parses
            // of the build ends the binary here too.
            let worker = ferrobase_spawn::thread("precheck-corpus").spawn_scoped(scope, || {
                while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let Ok(code) = std::fs::read_to_string(path) else {
                        counts.lock().unwrap().not_utf8 += 1;
                        continue;
                    };
                    let id = path.to_str().unwrap();
                    let result = precheck_comparison_for_tests(app, id, &code);
                    if !result.in_scope {
                        continue;
                    }
                    {
                        let mut counts = counts.lock().unwrap();
                        counts.in_scope += 1;
                        counts.cleared_flow += usize::from(result.cleared_flow);
                        counts.cleared_fields += usize::from(result.cleared_fields);
                    }
                    if result.with_precheck != result.swc_only {
                        differ.lock().unwrap().push(format!(
                            "{id}: native same: {}, web same: {}",
                            result.with_precheck.0 == result.swc_only.0,
                            result.with_precheck.1 == result.swc_only.1
                        ));
                    }
                }
            });
            worker.unwrap();
        }
    });
    (differ.into_inner().unwrap(), counts.into_inner().unwrap())
}

#[test]
fn the_precheck_gives_the_results_of_the_swc_path_on_the_node_modules_corpus() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    for app in ["example", "e2e-native/fixture"] {
        let app = repo.join(app);
        let (differ, counts) = compare(&app);
        println!("{}: {counts:?}", app.display());
        assert!(differ.is_empty(), "{}: {} files differ, first: {:#?}", app.display(), differ.len(), &differ[..differ.len().min(20)]);
        // A tree that is not installed or holds no scripts must not pass empty.
        assert!(counts.in_scope > 1000, "{}: only {} scripts in scope: {counts:?}", app.display(), counts.in_scope);
        assert!(counts.scripts >= counts.in_scope + counts.not_utf8, "{}: {counts:?}", app.display());
        assert!(counts.cleared_flow > counts.in_scope / 2, "{}: the pre-check clears few scripts: {counts:?}", app.display());
    }
}
