//! The output of a build does not depend on the order in which the bundler finishes its modules.
//!
//! Rolldown loads modules in parallel, and the first resolution of a module that reaches its loader makes
//! the module (`module_loader.rs`, `try_spawn_new_task`): a later resolution of the same id only adds an
//! edge. So every resolution of one module must carry the same facts, `package.json` and `sideEffects`
//! included. Each test here builds one app under several forced orders (`ferrobase_build::module_order`)
//! and compares the bytes. The orders are fixed lists, not random waits, so a failure repeats.
use crate::generate_app;

use std::{
    future::Future,
    path::{Path, PathBuf},
};

use ferrobase_build::{
    Bytecode, Cancel, NativeOptions, Platform, build_native,
    module_order::{self, force_module_order},
};

/// Runs `test` on the runtime that a forced order needs.
fn run(test: impl Future<Output = ()>) {
    module_order::runtime().block_on(test);
}

fn manifest_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn write(root: &Path, name: &str, text: &str) {
    let file = root.join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// Copies `from` to `to`, without any `node_modules` directory.
fn copy_tree(from: &Path, to: &Path) {
    for entry in walkdir::WalkDir::new(from).into_iter().filter_entry(|e| e.file_name() != "node_modules") {
        let entry = entry.unwrap();
        let target = to.join(entry.path().strip_prefix(from).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// Every file under `out` as bytes, sorted by path.
fn read_all(out: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<(String, Vec<u8>)> = walkdir::WalkDir::new(out)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| (e.path().strip_prefix(out).unwrap().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap()))
        .collect();
    files.sort();
    files
}

/// The names that uniwind's web components import from `react-native`.
const REACT_NATIVE_NAMES: &[&str] = &[
    "ActivityIndicator",
    "Animated",
    "Appearance",
    "Button",
    "Dimensions",
    "FlatList",
    "I18nManager",
    "Image",
    "ImageBackground",
    "InputAccessoryView",
    "KeyboardAvoidingView",
    "Modal",
    "PixelRatio",
    "Platform",
    "Pressable",
    "RefreshControl",
    "SafeAreaView",
    "ScrollView",
    "SectionList",
    "StyleSheet",
    "Switch",
    "Text",
    "TextInput",
    "TouchableHighlight",
    "TouchableNativeFeedback",
    "TouchableOpacity",
    "TouchableWithoutFeedback",
    "View",
    "VirtualizedList",
];

/// A small app with uniwind and stand-in packages (no React, no react-native-web). `react-native-web` is a
/// stand-in (its main file is `dist/main.js`, so that no dependency patch applies to it) that declares
/// `"sideEffects": false` and still has a statement with a side effect: the bundle keeps that statement
/// when a resolution without the package's facts made the module, and drops it when Rolldown's own
/// resolution made it. Two importers reach it: `app/index.tsx` by its name, and uniwind's
/// `components/web/index.js` by `react-native`, which uniwind's rule resolves to it.
fn uniwind_app() -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    let fixture = manifest_dir().join("tests/fixture-uniwind");
    assert!(
        fixture.join("node_modules/uniwind").is_dir(),
        "{} has no node_modules: run `pnpm install --frozen-lockfile` in it",
        fixture.display()
    );
    write(
        &app,
        "package.json",
        "{\"name\": \"u\", \"type\": \"module\", \"dependencies\": {\"uniwind\": \"1.14.0\", \"tailwindcss\": \"4.3.5\"}}",
    );
    write(&app, "global.css", "@import 'tailwindcss';\n@import 'uniwind';\n");
    write(
        &app,
        "app/_layout.tsx",
        "import '../global.css'\nimport { View } from 'react-native'\nexport default function L() { return <View /> }\n",
    );
    write(&app, "app/index.tsx", "import { Text } from 'react-native-web'\nexport default function P() { return <Text /> }\n");
    write(&app, "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(&app, "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    // A React 19 stand-in: the build runs React Compiler, whose output imports `react/compiler-runtime`.
    write(&app, "node_modules/react/package.json", "{\"name\": \"react\", \"version\": \"19.3.0\", \"main\": \"index.js\"}");
    write(&app, "node_modules/react/index.js", "module.exports = {};\n");
    write(&app, "node_modules/react/compiler-runtime.js", "exports.c = function c(size) { return new Array(size) };\n");
    write(
        &app,
        "node_modules/react/jsx-runtime.js",
        "exports.jsx = function jsx() {};\nexports.jsxs = exports.jsx;\nexports.Fragment = 'F';\n",
    );
    let rnw = "node_modules/react-native-web";
    write(
        &app,
        &format!("{rnw}/package.json"),
        "{\"name\": \"react-native-web\", \"type\": \"module\", \"main\": \"dist/main.js\", \"sideEffects\": false}",
    );
    let mut index = String::from("globalThis.__standInLoaded = true;\n");
    for name in REACT_NATIVE_NAMES {
        index.push_str(&format!("export const {name} = {{ name: '{name}' }};\n"));
    }
    write(&app, &format!("{rnw}/dist/main.js"), &index);
    write(&app, &format!("{rnw}/dist/exports/StyleSheet/dom/createOrderedCSSStyleSheet.js"), "export default function create() {}\n");
    let source = fixture.join("node_modules");
    copy_tree(&source.join("uniwind"), &app.join("node_modules/uniwind"));
    for name in ["tailwindcss", "culori"] {
        std::os::unix::fs::symlink(source.join(name), app.join("node_modules").join(name)).unwrap();
    }
    dir
}

async fn build_web_in(app: &Path, order: &[&str]) -> Vec<(String, Vec<u8>)> {
    let _order = force_module_order(order);
    let out = ferrobase_testlog::private_tempdir();
    let options = ferrobase_build::BuildOptions { minify: true, ..Default::default() };
    ferrobase_build::build_web(app, out.path(), &options).await.unwrap_or_else(|e| panic!("{e}"));
    read_all(out.path())
}

/// The two importers of the stand-in, in both orders: the same bytes.
#[test]
fn the_web_build_of_a_module_with_two_importers_does_not_depend_on_their_order() {
    run(async {
        let dir = uniwind_app();
        let app = dir.path().join("app");
        let components = "uniwind/dist/module/components/web/index.js";
        let first = build_web_in(&app, &[components, "app/index.tsx"]).await;
        let second = build_web_in(&app, &["app/index.tsx", components]).await;
        assert!(first == second, "two orders of the importers give two outputs");
    });
}

/// The permutation of `items` for `seed` (Fisher-Yates with a fixed xorshift generator): the same
/// seed gives the same order on every machine.
fn permutation<'a>(items: &[&'a str], seed: u64) -> Vec<&'a str> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut order = items.to_vec();
    for i in (1..order.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let j = usize::try_from(state % (i as u64 + 1)).unwrap();
        order.swap(i, j);
    }
    order
}

/// The seeds of the forced orders: the given order, its reverse, and these permutations.
const SEEDS: &[u64] = &[1, 2, 3, 4];

/// `items` in the given order, in reverse, and in the permutation of each of `SEEDS`.
fn orders<'a>(items: &[&'a str]) -> Vec<Vec<&'a str>> {
    let mut all = vec![items.to_vec(), items.iter().rev().copied().collect()];
    all.extend(SEEDS.iter().map(|&seed| permutation(items, seed)));
    all
}

/// A copy of `tests/fixture-uniwind` that is a whole One app (as in `tests/tailwind.rs`): the example's
/// `node_modules`, a copy of uniwind, and links to tailwindcss and uniwind's `culori`.
fn one_app() -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    let fixture = manifest_dir().join("tests/fixture-uniwind");
    copy_tree(&fixture, &app);
    let modules = app.join("node_modules");
    std::fs::create_dir_all(&modules).unwrap();
    for entry in std::fs::read_dir(manifest_dir().join("../../example/node_modules")).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
    }
    let source = fixture.join("node_modules");
    copy_tree(&source.join("uniwind"), &modules.join("uniwind"));
    for name in ["tailwindcss", "culori"] {
        std::os::unix::fs::symlink(source.join(name), modules.join(name)).unwrap();
    }
    dir
}

/// The One app with uniwind: react-native-web's `dist/index.js` has importers by uniwind's rule (uniwind's
/// components) and by its name (One's platform modules). Every forced order gives the same bytes.
#[test]
fn the_web_build_of_a_one_app_with_uniwind_does_not_depend_on_the_order_of_its_modules() {
    run(async {
        let dir = one_app();
        let app = dir.path().join("app");
        let importers = [
            "uniwind/dist/module/components/web/index.js",
            "one/dist/esm/platform/haptics/HapticTapView.mjs",
            "one/dist/esm/platform/canvas.mjs",
        ];
        let all = orders(&importers);
        let first = build_web_in(&app, &all[0]).await;
        for order in &all[1..] {
            assert!(build_web_in(&app, order).await == first, "the order {order:?} gives another output than {:?}", all[0]);
        }
    });
}

/// The native build (one chunk) of the generated proof app, for iOS and Android: every forced order of
/// route files that share components and packages gives the same bytes. React Compiler is on: its runtime
/// module (`react/compiler-runtime.js`) and React's own module are in the orders, so the bytes do not depend on
/// which of the two the bundler finishes first.
///
/// A guard: today no native resolution of a module has other facts than another resolution of it (the
/// native `resolve_id` gives its own output only for the entry, the route files of the entry and scaled
/// assets, the same output for every importer). The test fails when a change adds such a resolution.
#[test]
fn the_native_build_does_not_depend_on_the_order_of_its_modules() {
    run(async {
        let work = ferrobase_testlog::private_tempdir();
        let app = work.path().join("app");
        generate_app::generate_app(&app, &generate_app::Spec { routes: generate_app::KIND_ROUTES, seed: 1 }).unwrap();
        generate_app::link_node_modules(&app, &manifest_dir().join("../..")).unwrap();
        let routes = [
            "app/users/index.tsx",
            "app/docs/index.tsx",
            "app/media.tsx",
            "/react/compiler-runtime.js",
            "/react/cjs/react.production.js",
            "app/pkg.tsx",
            "app/styled.tsx",
        ];
        for platform in [Platform::Ios, Platform::Android] {
            let options = NativeOptions {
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
                schema_version: None,
            };
            let mut outputs = Vec::new();
            for order in orders(&routes) {
                let _order = force_module_order(&order);
                let out = ferrobase_testlog::private_tempdir();
                let built = build_native(&app, &out.path().join("native"), &options).await.unwrap_or_else(|e| panic!("{e}"));
                assert!(built.react_compiler.compiled_files > 0, "{platform:?}: {:?}", built.react_compiler);
                outputs.push((order, read_all(out.path())));
            }
            for (order, files) in &outputs[1..] {
                assert!(*files == outputs[0].1, "{platform:?}: the order {order:?} gives another output than {:?}", outputs[0].0);
            }
        }
    });
}

// The forced order itself: a wait cannot block a build for ever, and a wrong order is a test failure.

/// A small app with no uniwind: a stand-in `one` package and the given files.
fn small_app(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    write(&app, "package.json", "{\"name\": \"small\", \"type\": \"module\"}");
    write(&app, "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(&app, "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    for (name, text) in files {
        write(&app, name, text);
    }
    dir
}

const PAGE: &str = "export default function P() { return null }\n";

async fn try_build_web(app: &Path) -> Result<(), ferrobase_build::BuildError> {
    let out = ferrobase_testlog::private_tempdir();
    ferrobase_build::build_web(app, out.path(), &ferrobase_build::BuildOptions::default()).await.map(drop)
}

/// A listed suffix that no module of the build has: the module after it is released when nothing else
/// can run, the build ends, and the guard reports the stall and the missing suffix.
#[test]
fn a_suffix_that_no_module_has_releases_the_waits_and_is_a_problem() {
    run(async {
        let dir = small_app(&[("app/index.tsx", PAGE), ("app/about.tsx", PAGE)]);
        let order = force_module_order(&["app/missing.tsx", "app/about.tsx"]);
        try_build_web(&dir.path().join("app")).await.unwrap_or_else(|e| panic!("{e}"));
        let problems = order.take_problems();
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("stalled") && problems[0].contains("app/missing.tsx"), "{problems:?}");
        assert!(problems[1].contains("no module of the build ends with app/missing.tsx"), "{problems:?}");
    });
}

/// A listed module that fails to parse never gets to the hook: the module after it is released, the
/// build fails with the parse error, and the guard reports the stall.
#[test]
fn a_listed_module_that_fails_to_load_releases_the_waits_and_is_a_problem() {
    run(async {
        let dir = small_app(&[("app/index.tsx", PAGE), ("app/broken.tsx", "export default function (\n"), ("app/about.tsx", PAGE)]);
        let order = force_module_order(&["app/broken.tsx", "app/about.tsx"]);
        let error = try_build_web(&dir.path().join("app")).await.unwrap_err();
        assert!(error.to_string().contains("broken.tsx"), "{error}");
        let problems = order.take_problems();
        assert!(problems.iter().any(|p| p.contains("stalled") && p.contains("app/broken.tsx")), "{problems:?}");
    });
}

/// A listed module whose load is slow, off the runtime thread, is not a stall: the runtime sleeps while
/// the module after it waits, and the gate keeps the wait. The slow step is a hold: the transform of
/// `app/index.tsx` waits in a blocking thread, as Rolldown's file reads do, and a test thread ends it on
/// an event, after the runtime has slept with `app/about.tsx` waiting.
#[test]
fn a_slow_load_off_the_runtime_thread_does_not_release_the_waits() {
    let dir = small_app(&[("app/index.tsx", PAGE), ("app/about.tsx", PAGE)]);
    run(async {
        let order = force_module_order(&["app/index.tsx", "app/about.tsx"]);
        let hold = order.hold("app/index.tsx");
        let parks = order.parks();
        let releaser = ferrobase_spawn::spawn_thread(move || {
            parks.wait();
            hold.release();
        });
        try_build_web(&dir.path().join("app")).await.unwrap_or_else(|e| panic!("{e}"));
        releaser.join().unwrap();
        assert!(order.parks().count() >= 1);
        assert_eq!(order.take_problems(), Vec::<String>::new());
    });
}

/// A suffix that matches two modules fails the build with both ids, and the guard reports it.
#[test]
fn a_suffix_that_matches_two_modules_fails_the_build_with_both_ids() {
    run(async {
        let dir = small_app(&[("app/index.tsx", PAGE), ("app/users/index.tsx", PAGE)]);
        let order = force_module_order(&["index.tsx"]);
        let error = try_build_web(&dir.path().join("app")).await.unwrap_err();
        assert!(error.to_string().contains("matches two modules"), "{error}");
        let problems = order.take_problems();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("app/index.tsx") && problems[0].contains("app/users/index.tsx"), "{problems:?}");
    });
}

/// A problem that the test does not take fails the test when the guard drops.
#[test]
#[should_panic(expected = "the forced module order failed: ")]
fn a_problem_that_the_test_does_not_take_fails_the_test() {
    run(async {
        let dir = small_app(&[("app/index.tsx", PAGE)]);
        let _order = force_module_order(&["app/missing.tsx"]);
        try_build_web(&dir.path().join("app")).await.unwrap_or_else(|e| panic!("{e}"));
    });
}

/// The gate needs the current-thread runtime of `module_order::runtime()`: on a multi-thread runtime the
/// build fails at once and says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_forced_order_on_a_multi_thread_runtime_fails_the_build() {
    let dir = small_app(&[("app/index.tsx", PAGE), ("app/about.tsx", PAGE)]);
    let order = force_module_order(&["app/index.tsx", "app/about.tsx"]);
    let error = try_build_web(&dir.path().join("app")).await.unwrap_err();
    assert!(error.to_string().contains("module_order::runtime()"), "{error}");
    assert!(order.take_problems().iter().any(|p| p.contains("module_order::runtime()")));
}

/// A current-thread runtime without the park hook cannot see a stall: the build fails at once.
#[tokio::test]
async fn a_forced_order_on_a_runtime_without_the_park_hook_fails_the_build() {
    let dir = small_app(&[("app/index.tsx", PAGE)]);
    let order = force_module_order(&["app/index.tsx"]);
    let error = try_build_web(&dir.path().join("app")).await.unwrap_err();
    assert!(error.to_string().contains("module_order::runtime()"), "{error}");
    assert_eq!(order.take_problems().len(), 1);
}

/// An unrelated task that stays alive would hide a stall: the build fails at once.
#[test]
fn a_forced_order_with_another_task_alive_fails_the_build() {
    run(async {
        let dir = small_app(&[("app/index.tsx", PAGE)]);
        let other = ferrobase_spawn::spawn(std::future::pending::<()>());
        let order = force_module_order(&["app/index.tsx"]);
        let error = try_build_web(&dir.path().join("app")).await.unwrap_err();
        assert!(error.to_string().contains("no task alive"), "{error}");
        assert_eq!(order.take_problems().len(), 1);
        other.abort();
    });
}
