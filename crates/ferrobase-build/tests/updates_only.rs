//! Plan 5c (docs/plans/2026-12-07-build-5c-ota.md, Task 19): an app that imports only `@ferrobase/client/updates`
//! gets no `@tanstack/db`. The fixture `tests/fixture-updates-only` has one route, which imports only that subpath; its
//! web and native builds have the updates module and no text of `@tanstack/db`. The twin, a second route that imports
//! `@ferrobase/client/react`, shows that the text is there when the sync client is.
use std::path::{Path, PathBuf};

use ferrobase_build::{BuildOptions, Bytecode, Cancel, NativeOptions, Platform, ReactCompiler, build_native, build_web};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// A copy of the fixture at `to`, with the example's `node_modules`.
fn fixture_app(to: &Path) {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-updates-only");
    for entry in walkdir::WalkDir::new(&from) {
        let entry = entry.unwrap();
        let target = to.join(entry.path().strip_prefix(&from).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
    let modules = repo().join("example/node_modules");
    assert!(modules.join("@tanstack/db/package.json").is_file(), "run pnpm install --frozen-lockfile in example/");
    std::os::unix::fs::symlink(modules, to.join("node_modules")).unwrap();
}

/// The text of every `.js` file below `dir`.
fn scripts(dir: &Path) -> String {
    let mut text = String::new();
    for entry in walkdir::WalkDir::new(dir).sort_by_file_name() {
        let entry = entry.unwrap();
        if entry.path().extension().is_some_and(|e| e == "js") {
            text.push_str(&std::fs::read_to_string(entry.path()).unwrap());
        }
    }
    assert!(!text.is_empty(), "the output has no script");
    text
}

fn native_options(platform: Platform) -> NativeOptions {
    NativeOptions {
        platform,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: None,
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ReactCompiler::FromApp,
        cache: None,
        watch: ferrobase_build::CompileWatch::default(),
        known_bytecode: Vec::new(),
        schema_version: None,
    }
}

/// The web output and the native bundle of each platform of `app`, by name.
async fn outputs(app: &Path, out: &Path) -> Vec<(&'static str, String)> {
    build_web(app, &out.join("web"), &BuildOptions { minify: false, ..Default::default() }).await.unwrap();
    let mut all = vec![("web", scripts(&out.join("web")))];
    for platform in [Platform::Ios, Platform::Android] {
        let dir = out.join(platform.as_str());
        build_native(app, &dir, &native_options(platform)).await.unwrap();
        all.push((platform.as_str(), std::fs::read_to_string(dir.join("bundle.js")).unwrap()));
    }
    all
}

#[tokio::test]
async fn an_app_that_imports_only_the_updates_module_gets_no_tanstack_db() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app(&app);
    for (name, code) in outputs(&app, &root.path().join("only")).await {
        // `parseConnectLink` of the updates core, on each target; the native module's state machine on native.
        assert!(code.contains("connect-request"), "{name}: the updates core is not in the output");
        if name != "web" {
            assert!(code.contains("E_UPDATES_NOT_APPLIED"), "{name}: the native updates module is not in the output");
        }
        assert!(!code.contains("@tanstack/db"), "{name}: the output has the text @tanstack/db");
    }

    // The twin: a route that imports the client's React module brings the sync client and `@tanstack/db`.
    std::fs::write(
        app.join("app/second.tsx"),
        "import { createFerrobaseContext } from '@ferrobase/client/react'\nexport default function Second() { return String(createFerrobaseContext) }\n",
    )
    .unwrap();
    for (name, code) in outputs(&app, &root.path().join("twin")).await {
        assert!(code.contains("@tanstack/db"), "{name}: the twin's output has no text @tanstack/db");
    }
}
