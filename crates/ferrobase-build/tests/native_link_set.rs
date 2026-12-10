//! The interim guard of One's iOS link set: an iOS bundle that uses a feature group that the binary's
//! `ios/one-link-set.json` does not link is refused.
#[path = "support/generate_app.rs"]
mod generate_app;

use std::path::{Path, PathBuf};

use ferrobase_build::{BuildError, Bytecode, Cancel, NativeOptions, Platform, build_native};
use generate_app::{KIND_ROUTES, Spec, generate_app as write_app, link_node_modules};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A generated app with its `node_modules` and a route that reads `One.Location` (the group `maps`).
fn app() -> (tempfile::TempDir, PathBuf) {
    let work = tempfile::tempdir().unwrap();
    let app = work.path().join("app");
    write_app(&app, &Spec { routes: KIND_ROUTES, seed: 1 }).unwrap();
    link_node_modules(&app, &repo_root()).unwrap_or_else(|e| {
        panic!("cannot link node_modules ({e}); run `pnpm install --frozen-lockfile` in example/ and in crates/ferrobase-build/tests/fixture-uniwind/")
    });
    std::fs::write(
        app.join("app/place.tsx"),
        "import { One } from 'one'\n\nexport default function Place() {\n    return One.Location ? null : null\n}\n",
    )
    .unwrap();
    (work, app)
}

/// Writes the binary's link set, as `one prebuild --platform ios` writes it.
fn link(app: &Path, groups: &[&str]) {
    std::fs::create_dir_all(app.join("ios")).unwrap();
    let text = serde_json::to_string_pretty(&serde_json::json!({ "groups": groups, "frameworks": [] })).unwrap();
    std::fs::write(app.join("ios/one-link-set.json"), text + "\n").unwrap();
}

fn options(platform: Platform) -> NativeOptions {
    NativeOptions {
        platform,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: None,
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: None,
        watch: ferrobase_build::CompileWatch::default(),
        known_bytecode: Vec::new(),
    }
}

async fn build(app: &Path, platform: Platform) -> Result<(), BuildError> {
    let out = tempfile::tempdir().unwrap();
    build_native(app, &out.path().join("native"), &options(platform)).await.map(|_| ())
}

#[tokio::test]
async fn a_bundle_that_uses_only_linked_groups_builds() {
    let (_work, app) = app();
    link(&app, &["maps"]);
    build(&app, Platform::Ios).await.unwrap();
    // The scan ran and found the one group of the app, and no other in React Native, One's dependencies or the
    // generated app.
    link(&app, &[]);
    match build(&app, Platform::Ios).await {
        Err(BuildError::IosGroupNotLinked { uses, linked }) => {
            assert_eq!(uses, "maps (Location in app/place.tsx)");
            assert_eq!(linked, "no group");
        }
        other => panic!("expected ios_group_not_linked, got {other:?}"),
    }
}

#[tokio::test]
async fn a_bundle_that_uses_a_group_that_is_not_linked_is_refused() {
    let (_work, app) = app();
    link(&app, &["maps"]);
    std::fs::write(
        app.join("app/photo.tsx"),
        "import { One } from 'one'\n\nexport default function Photo() {\n    return One.Camera ? null : null\n}\n",
    )
    .unwrap();
    let error = build(&app, Platform::Ios).await.unwrap_err();
    assert_eq!(error.code(), "ios_group_not_linked", "{error}");
    let text = error.to_string();
    assert!(text.contains("media"), "the error names the group: {text}");
    assert!(text.contains("app/photo.tsx") && text.contains("Camera"), "the error names the file and the name: {text}");
    assert!(text.contains("ios/one-link-set.json") && text.contains("maps"), "the error names the binary's link set: {text}");
    assert!(!text.contains("location.tsx") && !text.contains("place.tsx"), "a linked group is not named: {text}");
    // A key of a group (a modifier) is a use too, in any module.
    std::fs::remove_file(app.join("app/photo.tsx")).unwrap();
    std::fs::write(app.join("app/words.tsx"), "export default function Words() {\n    return { translationTask: 1 } ? null : null\n}\n")
        .unwrap();
    let error = build(&app, Platform::Ios).await.unwrap_err();
    assert_eq!(error.code(), "ios_group_not_linked", "{error}");
    assert!(error.to_string().contains("translation"), "{error}");
    // Android has no link set.
    build(&app, Platform::Android).await.unwrap();
}

#[tokio::test]
async fn a_binary_that_links_every_group_takes_any_bundle() {
    let (_work, app) = app();
    std::fs::write(
        app.join("app/photo.tsx"),
        "import { One } from 'one'\n\nexport default function Photo() {\n    return One.Camera ? null : null\n}\n",
    )
    .unwrap();
    // No ios/one-link-set.json: One's pod links every group, as a debug binary does.
    build(&app, Platform::Ios).await.unwrap();
}

#[tokio::test]
async fn a_link_set_file_that_is_not_valid_is_an_error() {
    let (_work, app) = app();
    link(&app, &["maps", "teleport"]);
    let error = build(&app, Platform::Ios).await.unwrap_err();
    assert_eq!(error.code(), "ios_link_set_invalid", "{error}");
    assert!(error.to_string().contains("teleport"), "{error}");
    std::fs::write(app.join("ios/one-link-set.json"), "{ \"groups\": \"maps\" }").unwrap();
    let error = build(&app, Platform::Ios).await.unwrap_err();
    assert_eq!(error.code(), "ios_link_set_invalid", "{error}");
}
