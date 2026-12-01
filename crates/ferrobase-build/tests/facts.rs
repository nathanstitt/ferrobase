//! Facts about One, Rolldown and uniwind that the design of the production web build depends on
//! (`docs/specs/2026-12-01-build-5a-web-build-design.md`, section 11). An upgrade that changes one
//! of them fails here.
use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// Copies `fixture` (no `node_modules`) to `to`, and links `to/node_modules` to the example app's.
fn copy_app(fixture: &Path, to: &Path) {
    for entry in walkdir::WalkDir::new(fixture).into_iter().filter_map(Result::ok) {
        let relative = entry.path().strip_prefix(fixture).unwrap();
        if relative.components().any(|c| c.as_os_str() == "node_modules") {
            continue;
        }
        let target = to.join(relative);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
    std::os::unix::fs::symlink(repo().join("example/node_modules"), to.join("node_modules")).unwrap();
}

// Fact A: One's router takes each route file as a lazy loader, and each route is its own chunk.

/// The marker text that each route file of `tests/fixture-routes` renders, and only that file.
const ROUTE_MARKERS: [&str; 5] =
    ["MARKER_ROOT_LAYOUT", "MARKER_HOME_PAGE", "MARKER_NOTES_LAYOUT", "MARKER_NOTES_INDEX", "MARKER_NOTE_PAGE"];

/// The web build of `tests/fixture-routes`. `e2e/routes.spec.ts` serves this directory, so its place is fixed.
fn routes_web_dir() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("fixture-routes-web")
}

#[tokio::test]
async fn each_route_file_is_its_own_chunk_and_the_entry_has_no_route_code() {
    let app = tempfile::tempdir().unwrap();
    copy_app(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-routes"), app.path());
    let out = routes_web_dir();
    let output = ferrobase_build::build_web(app.path(), &out, true).await.unwrap();

    let chunks: Vec<(String, String)> =
        output.files.iter().filter(|f| f.ends_with(".js")).map(|f| (f.clone(), std::fs::read_to_string(out.join(f)).unwrap())).collect();
    let entry = chunks.iter().find(|(name, _)| name.starts_with("assets/entry-")).expect("an entry chunk");
    let mut route_chunks = Vec::new();
    for marker in ROUTE_MARKERS {
        assert!(!entry.1.contains(marker), "the entry chunk {} has the code of {marker}", entry.0);
        let holders: Vec<&str> = chunks.iter().filter(|(_, code)| code.contains(marker)).map(|(name, _)| name.as_str()).collect();
        assert_eq!(holders.len(), 1, "{marker} must be in exactly one chunk: {holders:?}");
        route_chunks.push(holders[0]);
    }
    route_chunks.sort_unstable();
    route_chunks.dedup();
    assert_eq!(route_chunks.len(), ROUTE_MARKERS.len(), "each route file must have a chunk of its own: {route_chunks:?}");
    // The route table that One's router reads: a key `/app/<file>` and a lazy loader for each route file.
    assert!(entry.1.contains("\"/app/notes/[id].tsx\""), "the entry must hold the route table");
}
