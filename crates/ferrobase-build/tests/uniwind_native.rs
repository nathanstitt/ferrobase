//! uniwind's native style module: for an app that uses uniwind, the CSS entry of a native build is the JavaScript
//! module that uniwind's Metro transformer gives, byte for byte; any other CSS file is an empty module.
//!
//! The reference is the module of uniwind's real Metro transformer for `tests/fixture-uniwind`, checked in under
//! `tests/fixture-uniwind-expected/native.*` and made by `tools/uniwind-metro-reference/generate.cjs` (Node and Metro;
//! a developer runs it, never a test). The apps here are copies of the fixture's sources with the example's
//! `node_modules` and a copy of uniwind (`support/generate_app.rs`, `link_node_modules`), so that the native bundle
//! has React Native and One.
use crate::generate_app;

use std::path::{Path, PathBuf};

use ferrobase_build::{BuildError, Bytecode, Cancel, NativeOptions, Platform, ReactCompiler, build_native};
use sha2::Digest as _;

fn manifest_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn repo_root() -> PathBuf {
    manifest_dir().join("../..")
}

fn fixture() -> PathBuf {
    let dir = manifest_dir().join("tests/fixture-uniwind");
    assert!(dir.join("node_modules/uniwind").is_dir(), "{} has no node_modules: run `pnpm install --frozen-lockfile` in it", dir.display());
    dir
}

fn expected(file: &str) -> String {
    let path = manifest_dir().join("tests/fixture-uniwind-expected").join(file);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e}; run `node tools/uniwind-metro-reference/generate.cjs`", path.display()))
}

/// Copies the files of `from` to `to`, without any `node_modules` directory.
fn copy_sources(from: &Path, to: &Path) {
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

/// A copy of the uniwind fixture's sources that the native build can bundle, in a new temporary directory.
fn fixture_app() -> (tempfile::TempDir, PathBuf) {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    copy_sources(&fixture(), &app);
    generate_app::link_node_modules(&app, &repo_root()).unwrap_or_else(|e| {
        panic!("cannot link node_modules ({e}); run `pnpm install --frozen-lockfile` in example/ and in crates/ferrobase-build/tests/fixture-uniwind/")
    });
    (work, app)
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
        schema_version: None,
    }
}

/// The plain JavaScript of the native bundle of `app`.
async fn bundle(app: &Path, platform: Platform) -> Result<String, BuildError> {
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    build_native(app, &dir, &options(platform)).await?;
    Ok(std::fs::read_to_string(dir.join("bundle.js")).unwrap())
}

/// The SHA-256 of a file, as hex.
fn sha256(path: &Path) -> String {
    sha2::Sha256::digest(std::fs::read(path).unwrap()).iter().map(|b| format!("{b:02x}")).collect()
}

/// The fingerprint of a module: the last argument of `__reinit`.
fn fingerprint(module: &str) -> &str {
    let end = module.rfind("');").expect("the module ends with the fingerprint");
    &module[module[..end].rfind('\'').unwrap() + 1..end]
}

/// The two-theme artifact of an older setup of the app: what a stale `uniwind.css` on disk holds.
fn stale_artifact() -> String {
    expected("native.uniwind.css").replace("@custom-variant sunset (&:where(.sunset, .sunset *));", "")
}

#[tokio::test]
async fn native_module_is_byte_equal_to_metros_for_each_platform() {
    let (_work, app) = fixture_app();
    for platform in [Platform::Ios, Platform::Android] {
        let name = platform.as_str();
        let module = ferrobase_build::uniwind_native_module_for_tests(&app, platform).await.unwrap();
        let reference = expected(&format!("native.{name}.js"));
        std::fs::write(Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("uniwind-native.{name}.js")), &module).unwrap();
        assert!(
            module == reference,
            "{name} differs: diff target/tmp/uniwind-native.{name}.js crates/ferrobase-build/tests/fixture-uniwind-expected/native.{name}.js"
        );
        // The module is the CSS entry's in the bundle: the bundle holds its fingerprint and no CSS text.
        let code = bundle(&app, platform).await.unwrap();
        assert_eq!(code.matches(fingerprint(&module)).count(), 1, "{name}: the bundle does not hold the style module");
        assert!(!code.contains("@position-try") && !code.contains("@layer theme"), "{name}: CSS text is in the bundle");
    }
}

/// Spec 10 of part 5e: the style module of the native dev engine is the module of uniwind's transformer in Metro's dev
/// mode (`generate.cjs --dev`). The fixture imports no stylesheet of the app, so the two references are equal to the
/// production ones; the `require` lines of dev mode are checked against a Metro dev run in the next test.
#[tokio::test]
async fn the_dev_style_module_is_the_reference_of_uniwinds_metro_dev_mode() {
    let (_work, app) = fixture_app();
    for platform in [Platform::Ios, Platform::Android] {
        let name = platform.as_str();
        let module = ferrobase_build::uniwind_native_dev_module_for_tests(&app, platform).await.unwrap();
        let reference = expected(&format!("native-dev.{name}.js"));
        std::fs::write(Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("uniwind-native-dev.{name}.js")), &module).unwrap();
        assert!(
            module == reference,
            "{name} differs: diff target/tmp/uniwind-native-dev.{name}.js crates/ferrobase-build/tests/fixture-uniwind-expected/native-dev.{name}.js"
        );
    }
}

/// The lines that the sheet copy puts after `@import 'uniwind';` (`generate.cjs --dev --sheet` has the same).
const SHEET_IMPORTS: &str = "@import './styles/a.css';\n@import './sheet-b.css';\n";

/// Review 11, item 8: the `require` lines of Metro's dev mode, checked against a real Metro dev run
/// (`generate.cjs --dev --sheet`) of a copy of the fixture whose CSS entry imports two stylesheets of the app
/// (`tests/fixture-uniwind-sheet`; the shared fixture does not change). Metro sorts them by the absolute path, not by
/// the order of the imports.
#[tokio::test]
async fn the_dev_style_module_requires_the_app_stylesheets_as_metros_dev_mode() {
    let (_work, app) = fixture_app();
    copy_sources(&manifest_dir().join("tests/fixture-uniwind-sheet"), &app);
    let entry = app.join("global.css");
    let css = std::fs::read_to_string(&entry).unwrap();
    assert!(css.contains("@import 'uniwind';\n"), "the fixture's global.css changed");
    std::fs::write(&entry, css.replacen("@import 'uniwind';\n", &format!("@import 'uniwind';\n{SHEET_IMPORTS}"), 1)).unwrap();
    for platform in [Platform::Ios, Platform::Android] {
        let name = platform.as_str();
        let module = ferrobase_build::uniwind_native_dev_module_for_tests(&app, platform).await.unwrap();
        let reference = expected(&format!("native-dev-sheet.{name}.js"));
        assert!(reference.starts_with("require(\"./sheet-b.css\");require(\"./styles/a.css\");"), "{name}: the reference changed");
        std::fs::write(Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("uniwind-native-dev-sheet.{name}.js")), &module).unwrap();
        assert!(
            module == reference,
            "{name} differs: diff target/tmp/uniwind-native-dev-sheet.{name}.js crates/ferrobase-build/tests/fixture-uniwind-expected/native-dev-sheet.{name}.js"
        );
    }
}

/// The reference corpus keeps the cases that make the byte test strict (`app/corpus.tsx`): the two platforms give
/// different modules (a build that compiles with the other platform's config fails the byte test), and the modules
/// hold results of uniwind's `tryEval`, the one path that runs `new Function` (`uniwind/function.rs`).
#[test]
fn the_reference_has_platform_cases_and_results_of_new_function() {
    let (ios, android) = (expected("native.ios.js"), expected("native.android.js"));
    assert!(ios != android, "the iOS and Android references are equal: the corpus lost its platform cases");
    for module in [&ios, &android] {
        // `[--turns:calc(0.25turn*2)]` and `[--part:calc(25%*2)]`: `new Function("return 0.25 * 2 + 'turn'")()`.
        assert!(module.contains(r#"["--turns", function(vars) { return "0.5turn" }]"#), "no tryEval result for turn");
        assert!(module.contains(r#"["--part", function(vars) { return "50%" }]"#), "no tryEval result for %");
    }
}

#[tokio::test]
async fn two_apps_in_two_directories_give_the_same_module_and_no_path_of_the_machine() {
    let (_first_work, first) = fixture_app();
    let (_second_work, second) = fixture_app();
    let a = ferrobase_build::uniwind_native_module_for_tests(&first, Platform::Ios).await.unwrap();
    let b = ferrobase_build::uniwind_native_module_for_tests(&second, Platform::Ios).await.unwrap();
    assert!(a == b, "the modules of one app in two directories differ");
    for part in [first.to_string_lossy().into_owned(), second.to_string_lossy().into_owned(), "/Users/".into(), "/home/".into()] {
        assert!(!a.contains(&part), "the module has the path {part}");
    }
}

#[tokio::test]
async fn artifact_on_disk_is_not_changed() {
    let (_work, app) = fixture_app();
    let artifact = app.join("node_modules/uniwind/uniwind.css");
    // Equal to what uniwind makes (uniwind then writes nothing), and stale (uniwind then writes to memory).
    for text in [expected("native.uniwind.css"), stale_artifact()] {
        std::fs::write(&artifact, &text).unwrap();
        let before = sha256(&artifact);
        ferrobase_build::uniwind_native_module_for_tests(&app, Platform::Android).await.unwrap();
        assert_eq!(sha256(&artifact), before, "the build changed uniwind.css on disk");
    }
}

#[tokio::test]
async fn stale_artifact_on_disk_is_not_used() {
    let (_work, app) = fixture_app();
    let artifact = app.join("node_modules/uniwind/uniwind.css");
    let stale = stale_artifact();
    assert_ne!(stale, expected("native.uniwind.css"), "the stale artifact must differ");
    std::fs::write(&artifact, &stale).unwrap();
    let module = ferrobase_build::uniwind_native_module_for_tests(&app, Platform::Ios).await.unwrap();
    assert!(module == expected("native.ios.js"), "a stale artifact on disk changed the module");
    assert_eq!(std::fs::read_to_string(&artifact).unwrap(), stale);
}

/// An app with a CSS file that has no uniwind import, imported by a screen.
fn add_plain_css(app: &Path) {
    std::fs::write(app.join("app/extra.css"), ".marker-extra-css { color: red }\n").unwrap();
    std::fs::write(
        app.join("app/extra.tsx"),
        "import './extra.css'\nimport { Text } from 'react-native'\n\nexport default function Extra() { return <Text>MARKER_EXTRA_SCREEN</Text> }\n",
    )
    .unwrap();
}

/// Review Focus 2: an app with no uniwind gets an empty module for each CSS file, and no uniwind step runs.
#[tokio::test]
async fn app_without_uniwind_gets_empty_css_modules() {
    let (_work, app) = fixture_app();
    // No uniwind in package.json, no uniwind import in any CSS file or screen.
    std::fs::write(app.join("package.json"), "{\"name\": \"plain\", \"private\": true, \"version\": \"0.0.0\"}\n").unwrap();
    std::fs::write(app.join("global.css"), ".marker-global-css { color: blue }\n").unwrap();
    std::fs::remove_file(app.join("app/q6.tsx")).unwrap();
    std::fs::write(
        app.join("app/index.tsx"),
        "import { Text } from 'react-native'\n\nexport default function Home() { return <Text>MARKER_HOME</Text> }\n",
    )
    .unwrap();
    add_plain_css(&app);
    let code = bundle(&app, Platform::Ios).await.unwrap();
    // The check ran on a real bundle with both screens.
    assert!(code.contains("MARKER_HOME") && code.contains("MARKER_EXTRA_SCREEN"));
    for text in ["marker-global-css", "marker-extra-css", "__reinit(rt =>", "Uniwind"] {
        assert!(!code.contains(text), "the bundle has {text:?}");
    }
    let error = ferrobase_build::uniwind_native_module_for_tests(&app, Platform::Ios).await.unwrap_err();
    assert!(error.to_string().contains("no uniwind style module"), "{error}");
}

/// In an app with uniwind, a CSS file other than the CSS entry is an empty module.
#[tokio::test]
async fn a_css_file_other_than_the_entry_is_an_empty_module() {
    let (_work, app) = fixture_app();
    add_plain_css(&app);
    let code = bundle(&app, Platform::Android).await.unwrap();
    assert!(code.contains("MARKER_EXTRA_SCREEN"));
    assert!(!code.contains("marker-extra-css"));
    // The bundle prints modules again, so the style module is found by its fingerprint: once, for the entry only.
    let module = ferrobase_build::uniwind_native_module_for_tests(&app, Platform::Android).await.unwrap();
    assert_eq!(code.matches(fingerprint(&module)).count(), 1);
}

/// The CSS entry is found by the web build's rule: a native build of an app that lists uniwind with no CSS entry, or
/// with two, fails as the web build does.
#[tokio::test]
async fn the_css_entry_follows_the_rule_of_the_web_build() {
    let (_work, app) = fixture_app();
    std::fs::write(app.join("app/second.css"), "@import 'tailwindcss';\n@import 'uniwind';\n").unwrap();
    std::fs::write(app.join("app/second.tsx"), "import './second.css'\n\nexport default function Second() { return null }\n").unwrap();
    let error = bundle(&app, Platform::Ios).await.unwrap_err();
    assert!(error.to_string().contains("two CSS files have @import \"uniwind\""), "{error}");

    let (_work, app) = fixture_app();
    std::fs::write(app.join("app/_layout.tsx"), "import { Slot } from 'one'\n\nexport default function RootLayout() { return <Slot /> }\n")
        .unwrap();
    let error = bundle(&app, Platform::Ios).await.unwrap_err();
    assert!(error.to_string().contains("no CSS file that the app imports has @import \"uniwind\""), "{error}");
}

/// A shape of the app's CSS that uniwind's Lightning CSS cannot read fails the native build with the rule's name and
/// what to do; Metro fails on the same CSS.
#[tokio::test]
async fn a_css_shape_that_uniwinds_lightning_css_rejects_names_the_rule() {
    let (_work, app) = fixture_app();
    let css = std::fs::read_to_string(app.join("global.css")).unwrap();
    std::fs::write(app.join("global.css"), format!("{css}\n.stuck-card {{\n    @container sidebar {{\n        color: red;\n    }}\n}}\n"))
        .unwrap();
    let error = bundle(&app, Platform::Ios).await.unwrap_err();
    let text = error.to_string();
    for part in ["global.css", ".stuck-card", "@container", "only the web build loads"] {
        assert!(text.contains(part), "{part:?} is not in: {text}");
    }
}

/// The Metro reference was made with this install and these sources.
#[test]
fn native_versions_json_is_the_fixture_install() {
    let versions: serde_json::Value = serde_json::from_str(&expected("native.versions.json")).unwrap();
    let rerun = "run `node tools/uniwind-metro-reference/generate.cjs`";
    let modules = fixture().join("node_modules");
    let version = |dir: &Path| -> serde_json::Value {
        let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).unwrap()).unwrap();
        manifest["version"].clone()
    };
    let uniwind = modules.join("uniwind");
    assert_eq!(versions["uniwind"], version(&uniwind), "{rerun}");
    // uniwind's own packages: in its node_modules, else beside it (the package manager decides).
    let own = |name: &str| {
        [uniwind.join("node_modules").join(name), modules.join(name)]
            .into_iter()
            .find(|dir| dir.join("package.json").is_file())
            .unwrap_or_else(|| panic!("uniwind's {name} is not installed"))
    };
    assert_eq!(versions["lightningcss (of uniwind)"], version(&own("lightningcss")), "{rerun}");
    let node: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(own("@tailwindcss/node").join("package.json")).unwrap()).unwrap();
    assert_eq!(versions["tailwindcss (of uniwind's @tailwindcss/node)"], node["dependencies"]["tailwindcss"], "{rerun}");
    for name in ["metro", "@react-native/metro-config", "react-native"] {
        assert_eq!(versions[name], version(&modules.join(name)), "{name}: {rerun}");
    }
    // Every file of the fixture outside node_modules, as the scan of uniwind's native path reads them.
    let mut files: Vec<String> = walkdir::WalkDir::new(fixture())
        .into_iter()
        .filter_entry(|e| e.file_name() != "node_modules")
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| e.path().strip_prefix(fixture()).unwrap().to_string_lossy().into_owned())
        .collect();
    files.sort();
    let inputs = versions["inputs"].as_object().unwrap();
    assert_eq!(inputs.keys().cloned().collect::<Vec<_>>(), files, "{rerun}");
    for (file, sha) in inputs {
        assert_eq!(sha.as_str(), Some(sha256(&fixture().join(file)).as_str()), "{file} changed: {rerun}");
    }
}

/// The lines of a reference list of `tests/fixture-uniwind-expected` (`<importer> <request> -> <file>`).
fn reference_lines(file: &str) -> Vec<String> {
    let lines: Vec<String> = expected(file).lines().filter(|l| !l.is_empty()).map(String::from).collect();
    assert!(!lines.is_empty(), "{file} is empty: run `node tools/uniwind-metro-reference/generate.cjs`");
    lines
}

/// The test apps take React Native from example/; the Metro reference used the fixture's. The lists compare only when
/// the two are one version.
fn assert_one_react_native() {
    let version = |dir: PathBuf| -> serde_json::Value {
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("node_modules/react-native/package.json")).unwrap()).unwrap();
        manifest["version"].clone()
    };
    assert_eq!(version(repo_root().join("example")), version(fixture()), "example/ and the uniwind fixture have different React Natives");
}

/// Whether a resolution line's importer is a file of React Native (`react-native` or an `@react-native` package).
fn from_react_native(line: &str) -> bool {
    line.starts_with("node_modules/react-native/") || line.starts_with("node_modules/@react-native/")
}

/// uniwind's resolver wraps the components of its `SUPPORTED_COMPONENTS`; the build's list is the same, in order.
#[test]
fn component_list_equals_uniwinds() {
    let source = std::fs::read_to_string(fixture().join("node_modules/uniwind/src/bundler/adapters/metro/resolvers.ts")).unwrap();
    let start = source.find("const SUPPORTED_COMPONENTS = [").expect("uniwind's resolvers.ts has SUPPORTED_COMPONENTS");
    let list = &source[start..];
    let list = &list[list.find('[').unwrap() + 1..list.find(']').unwrap()];
    let names: Vec<&str> = list.split(',').map(|n| n.trim().trim_matches('\'')).filter(|n| !n.is_empty()).collect();
    assert_eq!(names.len(), 23, "{names:?}");
    assert_eq!(ferrobase_build::uniwind_components_for_tests(), names.as_slice());
}

/// Each redirect and each kept request of uniwind's real Metro resolver for the fixture is the build's too. The build's
/// graph is larger (One's entry and all routes), so its lists hold more lines.
#[tokio::test]
async fn redirects_contain_every_line_of_the_metro_reference() {
    assert_one_react_native();
    let (_work, app) = fixture_app();
    for platform in [Platform::Ios, Platform::Android] {
        let name = platform.as_str();
        let found = ferrobase_build::uniwind_resolutions_for_tests(&app, platform, ReactCompiler::FromApp).await.unwrap();
        for (list, lines) in [("resolutions", &found.redirected), ("kept", &found.kept)] {
            let missing: Vec<String> =
                reference_lines(&format!("native.{name}.{list}.txt")).into_iter().filter(|line| !lines.contains(line)).collect();
            assert!(missing.is_empty(), "{name}: the build's {list} lack these lines of Metro's:\n{}", missing.join("\n"));
        }
        // A package outside React Native and uniwind (One) gets uniwind's components for `react-native`.
        assert!(
            found.redirected.iter().any(|line| line.starts_with("node_modules/one/")
                && line.ends_with(" react-native -> node_modules/uniwind/src/components/index.ts")),
            "{name}: no import of react-native in One was redirected:\n{}",
            found.redirected.join("\n")
        );
    }
}

/// React Compiler runs on the app's files before uniwind's resolver rules see their imports: the compiler keeps each
/// import of `react-native` and adds only `react/compiler-runtime`, which the rules pass. So the redirected and kept
/// requests are the same with the step on and off, and so is uniwind's style module.
#[tokio::test]
async fn react_compiler_does_not_change_uniwinds_resolutions() {
    let (_work, app) = fixture_app();
    for platform in [Platform::Ios, Platform::Android] {
        let out = ferrobase_testlog::private_tempdir();
        let built = build_native(&app, &out.path().join("on"), &options(platform)).await.unwrap();
        assert!(built.react_compiler.compiled_files > 0, "{platform}: {:?}", built.react_compiler);
        let on = ferrobase_build::uniwind_resolutions_for_tests(&app, platform, ReactCompiler::FromApp).await.unwrap();
        let off = ferrobase_build::uniwind_resolutions_for_tests(&app, platform, ReactCompiler::Off).await.unwrap();
        assert!(on.redirected.iter().any(|line| line.starts_with("app/")), "{platform}: no import of the app was redirected: {on:?}");
        assert_eq!((on.redirected, on.kept), (off.redirected, off.kept), "{platform}");
    }
}

/// React Native's own imports keep React Native's components, except in `Animated/components/`.
#[tokio::test]
async fn react_native_own_imports_are_not_redirected_outside_animated() {
    let (_work, app) = fixture_app();
    let found = ferrobase_build::uniwind_resolutions_for_tests(&app, Platform::Ios, ReactCompiler::FromApp).await.unwrap();
    let wrong: Vec<&String> =
        found.redirected.iter().filter(|line| from_react_native(line) && !line.contains("/Animated/components/")).collect();
    assert!(wrong.is_empty(), "redirected imports of React Native: {wrong:?}");
    // The rule ran: React Native's own imports of its components were kept, and the Animated ones were redirected.
    assert!(found.kept.iter().any(|line| line.starts_with("node_modules/react-native/index.js ./Libraries/Components/View/View ")));
    assert!(found.kept.iter().any(|line| line.starts_with("node_modules/@react-native/") && line.contains(" react-native -> ")));
    assert!(
        found.redirected.iter().any(|line| line.starts_with("node_modules/react-native/Libraries/Animated/components/AnimatedView.js "))
    );
}

/// uniwind's own imports of `react-native` are never redirected: its wrappers wrap React Native's components.
#[tokio::test]
async fn uniwind_own_imports_are_not_redirected() {
    let (_work, app) = fixture_app();
    let found = ferrobase_build::uniwind_resolutions_for_tests(&app, Platform::Android, ReactCompiler::FromApp).await.unwrap();
    let wrong: Vec<&String> = found.redirected.iter().filter(|line| line.starts_with("node_modules/uniwind/")).collect();
    assert!(wrong.is_empty(), "redirected imports of uniwind: {wrong:?}");
    // The rule ran: uniwind's View wrapper imports React Native's.
    let view = "node_modules/uniwind/src/components/native/View.tsx react-native -> node_modules/react-native/index.js";
    assert!(found.kept.iter().any(|line| line == view), "{}", found.kept.join("\n"));
}

/// The native bundle of the fixture holds the style module and uniwind's component wrappers, for both platforms, and
/// two builds give equal bytes.
#[tokio::test]
async fn bundle_of_the_fixture_contains_the_style_module() {
    let (_work, app) = fixture_app();
    for platform in [Platform::Ios, Platform::Android] {
        let code = bundle(&app, platform).await.unwrap();
        assert!(code.contains("Uniwind.__reinit("), "{platform}: no style module");
        assert!(code.contains("useStyle(props.className"), "{platform}: no uniwind component wrapper");
        assert!(code == bundle(&app, platform).await.unwrap(), "{platform}: two builds differ");
    }
}

/// The bundle with uniwind's redirects is the same for one app in two directories, and holds no path of either.
#[tokio::test]
async fn the_redirected_bundle_is_the_same_in_two_directories() {
    let (_first_work, first) = fixture_app();
    let (_second_work, second) = fixture_app();
    for platform in [Platform::Ios, Platform::Android] {
        let a = bundle(&first, platform).await.unwrap();
        let b = bundle(&second, platform).await.unwrap();
        assert!(a.contains("useStyle(props.className"), "{platform}: no uniwind component wrapper");
        assert!(a == b, "{platform}: the bundles of one app in two directories differ");
        for app in [&first, &second] {
            let path = app.to_string_lossy();
            assert!(!a.contains(path.as_ref()), "{platform}: the bundle has the path {path}");
        }
    }
}

/// uniwind's native scan reads every file below the CSS entry's directory. An output directory inside the app
/// (here `dist-native`, which no `.gitignore` names) is not read: two builds in a row into it give the bundle
/// id of a build of a clean copy. A web build in the app (`dist-web`, with its `build.json`) is not read either.
#[tokio::test]
async fn an_output_inside_the_app_is_not_scanned() {
    let (_clean_work, clean) = fixture_app();
    let (_work, app) = fixture_app();
    ferrobase_build::build_web(&app, &app.join("dist-web"), &ferrobase_build::BuildOptions::default()).await.unwrap();
    assert!(app.join("dist-web/build.json").is_file());
    for platform in [Platform::Ios, Platform::Android] {
        let elsewhere = ferrobase_testlog::private_tempdir();
        let reference = build_native(&clean, &elsewhere.path().join("native"), &options(platform)).await.unwrap();
        let out = app.join("dist-native");
        let first = build_native(&app, &out, &options(platform)).await.unwrap();
        let second = build_native(&app, &out, &options(platform)).await.unwrap();
        assert_eq!(first.manifest.bundle_id, reference.manifest.bundle_id, "{platform}: the first build");
        assert_eq!(second.manifest.bundle_id, reference.manifest.bundle_id, "{platform}: the build after an earlier output in the app");
    }
}

/// A package in the app's `node_modules` that imports `source`, with its own copy of uniwind (a package named
/// `uniwind` that exports `FAKE_NESTED_UNIWIND`) in its `node_modules`, and a screen that uses the package.
fn add_probe_package(app: &Path, source: &str) {
    let package = app.join("node_modules/pin-probe");
    std::fs::create_dir_all(package.join("node_modules/uniwind")).unwrap();
    std::fs::write(package.join("package.json"), "{\"name\": \"pin-probe\", \"version\": \"0.0.0\", \"main\": \"index.js\"}\n").unwrap();
    std::fs::write(package.join("index.js"), format!("import * as uniwind from '{source}'\nexport const probe = ['PIN_PROBE', uniwind]\n"))
        .unwrap();
    let nested = package.join("node_modules/uniwind");
    std::fs::write(nested.join("package.json"), "{\"name\": \"uniwind\", \"version\": \"0.0.0\", \"main\": \"index.js\"}\n").unwrap();
    std::fs::write(nested.join("index.js"), "export const Uniwind = 'FAKE_NESTED_UNIWIND'\n").unwrap();
    std::fs::write(
        app.join("app/probe.tsx"),
        "import { probe } from 'pin-probe'\n\nglobalThis.__probe = probe\n\nexport default function Probe() { return null }\n",
    )
    .unwrap();
}

/// As uniwind's Metro wrapper (metro.ts 31, 57-62): a `uniwind` import of a package resolves from the app, so the
/// package gets the app's uniwind, not a copy in its own `node_modules`.
#[tokio::test]
async fn a_uniwind_import_of_a_package_resolves_from_the_app() {
    let (_work, app) = fixture_app();
    add_probe_package(&app, "uniwind");
    let code = bundle(&app, Platform::Ios).await.unwrap();
    assert!(code.contains("PIN_PROBE"), "the probe package is not in the bundle");
    assert!(!code.contains("FAKE_NESTED_UNIWIND"), "the package got the uniwind in its own node_modules");
}

/// A `uniwind` import of a package that does not resolve from the app's uniwind fails the build, as Metro does.
#[tokio::test]
async fn a_uniwind_import_that_does_not_resolve_from_the_app_fails() {
    let (_work, app) = fixture_app();
    add_probe_package(&app, "uniwind/no-such-module");
    let error = bundle(&app, Platform::Ios).await.unwrap_err();
    assert!(matches!(error, BuildError::Uniwind { .. }), "{error:?}");
    let text = error.to_string();
    assert!(
        text.contains(
            "node_modules/pin-probe/index.js imports uniwind/no-such-module, which does not resolve from the app's uniwind package"
        ),
        "{text}"
    );
}

/// A redirect whose uniwind module is missing (a broken uniwind install) fails the build with the import and the
/// module.
#[tokio::test]
async fn a_redirect_target_that_does_not_resolve_fails() {
    let (_work, app) = fixture_app();
    std::fs::remove_file(app.join("node_modules/uniwind/src/components/native/View.tsx")).unwrap();
    let error = bundle(&app, Platform::Ios).await.unwrap_err();
    assert!(matches!(error, BuildError::Uniwind { .. }), "{error:?}");
    let text = error.to_string();
    for part in ["which uniwind's resolver replaces with uniwind/components/View", "does not resolve", "reinstall uniwind"] {
        assert!(text.contains(part), "{part:?} is not in: {text}");
    }
}

/// Plan nb-nb5 (R5c): Metro's uniwind wrapper calls Metro's resolver, which falls back on an `exports` miss. When the
/// `exports` of uniwind do not list `./components` (the target of a `react-native` import), the redirect resolves
/// without `exports` (here to `components.js`) and gives one `exports_fallback` warning for each importer.
#[tokio::test]
async fn a_redirect_target_that_the_exports_miss_falls_back() {
    let (_work, app) = fixture_app();
    let uniwind = app.join("node_modules/uniwind");
    let mut manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(uniwind.join("package.json")).unwrap()).unwrap();
    let exports = manifest["exports"].as_object_mut().expect("uniwind has `exports`");
    assert!(exports.remove("./components").is_some(), "uniwind's `exports` have no `./components`");
    std::fs::write(uniwind.join("package.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    std::fs::write(uniwind.join("components.js"), "export * from './src/components'\n").unwrap();
    let fallback = " react-native -> node_modules/uniwind/components.js";
    let found = ferrobase_build::uniwind_resolutions_for_tests(&app, Platform::Ios, ReactCompiler::FromApp)
        .await
        .unwrap_or_else(|error| panic!("the build failed: {error}"));
    let lines: Vec<&String> = found.redirected.iter().filter(|line| line.contains(" react-native -> ")).collect();
    let wrong: Vec<&&String> = lines.iter().filter(|line| !line.ends_with(fallback)).collect();
    assert!(wrong.is_empty(), "redirects of react-native that did not fall back: {wrong:#?}");
    let app_importers: std::collections::BTreeSet<String> =
        lines.iter().filter(|line| line.starts_with("app/")).map(|line| line.trim_end_matches(fallback).to_string()).collect();
    assert!(!app_importers.is_empty(), "no import of react-native in the app was redirected: {:#?}", found.redirected);
    let out = ferrobase_testlog::private_tempdir();
    let output = build_native(&app, &out.path().join("native"), &options(Platform::Ios))
        .await
        .unwrap_or_else(|error| panic!("the build failed: {error}"));
    let warnings: Vec<_> = output.warnings.iter().filter(|w| w.code == "exports_fallback").collect();
    let root = app.display().to_string();
    let bad: Vec<_> = warnings
        .iter()
        .filter(|w| !w.message.contains("`uniwind`") || !w.message.contains("`uniwind/components`") || w.message.contains(&root))
        .collect();
    assert!(bad.is_empty(), "{bad:#?}");
    let warned: std::collections::BTreeSet<String> =
        warnings.iter().filter_map(|w| w.file.clone()).filter(|file| file.starts_with("app/")).collect();
    assert_eq!(warned, app_importers, "the warnings of the app's files are not the app's redirected imports");
}

/// An app that does not list uniwind resolves as before: `react-native` is React Native, also with uniwind installed.
#[tokio::test]
async fn app_without_uniwind_gets_react_natives_components() {
    let (_work, app) = fixture_app();
    std::fs::write(app.join("package.json"), "{\"name\": \"plain\", \"private\": true, \"version\": \"0.0.0\"}\n").unwrap();
    std::fs::write(app.join("global.css"), "").unwrap();
    std::fs::remove_file(app.join("app/q6.tsx")).unwrap();
    std::fs::write(
        app.join("app/index.tsx"),
        "import { View } from 'react-native'\n\nexport default function Home() { return <View testID=\"MARKER_HOME\" /> }\n",
    )
    .unwrap();
    assert!(app.join("node_modules/uniwind/src/components/index.ts").is_file());
    let code = bundle(&app, Platform::Ios).await.unwrap();
    assert!(code.contains("MARKER_HOME"));
    assert!(code.contains("ViewNativeComponent"), "React Native's View is not in the bundle");
    assert!(!code.contains("useStyle(props.className"), "the bundle has uniwind's components");
    let found = ferrobase_build::uniwind_resolutions_for_tests(&app, Platform::Ios, ReactCompiler::FromApp).await.unwrap();
    assert!(found.redirected.is_empty() && found.kept.is_empty(), "{found:?}");
}
