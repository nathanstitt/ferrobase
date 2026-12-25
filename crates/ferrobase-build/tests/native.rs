//! The native bundle of the generated proof app, for iOS and Android, built in process.
use crate::flow_package::TYPED_INDEX;
use crate::generate_app;

use std::path::{Path, PathBuf};

use ferrobase_build::{
    BYTECODE_VERSION, BuildError, Bytecode, Cancel, HermesCompiler, NativeOptions, Platform, build_native, bytecode_version,
};
use generate_app::{KIND_ROUTES, Spec, generate_app as write_app, link_node_modules};

/// The first line of the prelude (`src/native/prelude.js`).
const PRELUDE_FIRST_LINE: &str = include_str!("../src/native/prelude.js");

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A generated app with its `node_modules`, in a new temporary directory.
fn app() -> (tempfile::TempDir, PathBuf) {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    write_app(&app, &Spec { routes: KIND_ROUTES, seed: 1 }).unwrap();
    link_node_modules(&app, &repo_root()).unwrap_or_else(|e| {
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

/// The plain JavaScript of the native bundle of `app`: `bundle.js` of a build into a new directory.
async fn bundle(app: &Path, options: &NativeOptions) -> Result<String, BuildError> {
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    build_native(app, &dir, options).await?;
    Ok(std::fs::read_to_string(dir.join("bundle.js")).unwrap())
}

/// A package in the app's `node_modules`, as a real directory: `files` are `(path in the package, text)`.
fn add_package(app: &Path, name: &str, files: &[(&str, &str)]) {
    let root = app.join("node_modules").join(name);
    for (path, text) in files {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
}

/// Whether `code` has a `for` loop whose head declares its binding with `let` or `const`
/// (the regular expression `for\s*\(\s*(let|const)\b`).
fn has_block_scoped_loop(code: &str) -> bool {
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    code.match_indices("for").any(|(at, _)| {
        let rest = code[at + 3..].trim_start();
        let Some(rest) = rest.strip_prefix('(') else { return false };
        let rest = rest.trim_start();
        ["let", "const"].iter().any(|word| rest.strip_prefix(word).is_some_and(|after| !after.starts_with(is_ident)))
    })
}

#[test]
fn the_loop_check_finds_what_the_expression_finds() {
    assert!(has_block_scoped_loop("for (let i = 0;;) {}"));
    assert!(has_block_scoped_loop("for(\n const x of y) {}"));
    assert!(!has_block_scoped_loop("for (var i = 0;;) {}"));
    assert!(!has_block_scoped_loop("for (letter of y) {}"));
}

#[tokio::test]
async fn native_bundle_builds_for_each_platform() {
    let (_work, app) = app();
    // App code reads the platform names; the define list replaces them with the platform's name.
    std::fs::write(
        app.join("app/platform-env.tsx"),
        "export default function PlatformEnv() { return ['MARKER_ENV', process.env.ONE_PLATFORM, process.env.EXPO_OS].join(':') }\n",
    )
    .unwrap();
    let first_line = PRELUDE_FIRST_LINE.lines().next().unwrap();
    for platform in [Platform::Ios, Platform::Android] {
        let code = bundle(&app, &options(platform)).await.unwrap();
        let name = platform.as_str();
        assert!(code.starts_with(first_line), "{name}: the bundle starts with {:?}", &code[..code.len().min(200)]);
        // The prelude runs before any module of the app.
        let prelude = code.find("var __BUNDLE_START_TIME__").expect("the prelude is in the bundle");
        assert!(prelude < code.find("MARKER_ROOT_LAYOUT").unwrap(), "{name}: the prelude comes after app code");
        let at = code.find("\"MARKER_ENV\"").expect("the platform-env route is in the bundle");
        let array: String = code[at..].split(']').next().unwrap().chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(array, format!("\"MARKER_ENV\",\"{name}\",\"{name}\""), "{name}: the define did not replace the platform names");
        assert!(code.contains("MARKER_PLATFORM_NATIVE"), "{name}: no native platform file");
        assert!(!code.contains("MARKER_PLATFORM_WEB"), "{name}: the web platform file is in the bundle");
        assert!(!code.contains("MARKER_PLATFORM_DEFAULT"), "{name}: the plain platform file is in the bundle");
    }
}

/// 4c plan, B6 and Q6 (native): the global `__FERROBASE_SCHEMA_VERSION__` reaches the code of a package in `node_modules`,
/// as the client library reads it, and the bundle id covers it. Without a schema version the name stays: a client that
/// reads it with `typeof` finds none and sends `null`.
#[tokio::test]
async fn the_schema_version_is_a_define() {
    let (_work, app) = app();
    add_package(
        &app,
        "schema-reader",
        &[
            ("package.json", r#"{"name":"schema-reader","main":"index.js"}"#),
            (
                "index.js",
                "export const read = () => (typeof __FERROBASE_SCHEMA_VERSION__ === 'string' ? __FERROBASE_SCHEMA_VERSION__ : 'MARKER_NO_DEFINE')\n",
            ),
        ],
    );
    std::fs::write(
        app.join("app/schema-reader.tsx"),
        "import { read } from 'schema-reader'\nexport default function SchemaReader() { return read() }\n",
    )
    .unwrap();
    for platform in [Platform::Ios, Platform::Android] {
        let name = platform.as_str();
        let with = NativeOptions { schema_version: Some("MARKER_SCHEMA_VERSION".into()), ..options(platform) };
        let code = bundle(&app, &with).await.unwrap();
        assert!(code.contains("\"MARKER_SCHEMA_VERSION\""), "{name}: the define did not reach the package");
        let without = bundle(&app, &options(platform)).await.unwrap();
        assert!(!without.contains("MARKER_SCHEMA_VERSION"), "{name}: a build with no schema version has none");
        assert!(without.contains("__FERROBASE_SCHEMA_VERSION__"), "{name}: the global is not replaced without a schema version");
        let app = app.as_path();
        let id = |options: NativeOptions| async move {
            let out = ferrobase_testlog::private_tempdir();
            build_native(app, &out.path().join("native"), &options).await.unwrap().manifest.bundle_id
        };
        let first = id(with.clone()).await;
        assert_eq!(first, id(with.clone()).await, "{name}: the same input gives the same bundle id");
        assert_ne!(first, id(options(platform)).await, "{name}: the bundle id covers the schema version");
    }
}

/// Task 19: a package that the app's `node_modules` links from a directory out of the app (pnpm's `link:`, as the
/// fixture links `@ferrobase/client`) resolves a bare import that its own directories do not have from the app's
/// `node_modules`, as Metro's `nodeModulesPaths` of a workspace does: its real path is the start of the search, and
/// no directory above it has `react-native`.
#[tokio::test]
async fn a_linked_package_out_of_the_app_resolves_bare_imports_from_the_app() {
    let (work, app) = app();
    let linked = work.path().join("outside/linked-pkg");
    std::fs::create_dir_all(&linked).unwrap();
    std::fs::write(linked.join("package.json"), r#"{"name":"linked-pkg","main":"index.js"}"#).unwrap();
    std::fs::write(
        linked.join("index.js"),
        "import { Platform } from 'react-native'\nexport const linked = () => 'MARKER_LINKED:' + typeof Platform\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&linked, app.join("node_modules/linked-pkg")).unwrap();
    std::fs::write(
        app.join("app/linked.tsx"),
        "import { linked } from 'linked-pkg'\nexport default function Linked() { return linked() }\n",
    )
    .unwrap();
    for platform in [Platform::Ios, Platform::Android] {
        let code = bundle(&app, &options(platform)).await.unwrap_or_else(|e| panic!("{}: {e:?}", platform.as_str()));
        assert!(code.contains("MARKER_LINKED:"), "{}: the linked package is not in the bundle", platform.as_str());
    }
}

/// G47: Metro's main fields on native are `react-native`, `browser` and `main`, with no `module`. A package with
/// no `exports` and only a `module` field resolves its `index` file, as under Metro.
#[tokio::test]
async fn a_package_with_only_a_module_field_resolves_its_index_as_metro() {
    let (_work, app) = app();
    add_package(
        &app,
        "fx-mod",
        &[
            ("package.json", r#"{"name":"fx-mod","module":"esm.js"}"#),
            ("esm.js", "export default 'MARKER_MOD_ESM'\n"),
            ("index.js", "export default 'MARKER_MOD_INDEX'\n"),
        ],
    );
    std::fs::write(app.join("app/fxmod.tsx"), "import mod from 'fx-mod'\nexport default function FxMod() { return mod }\n").unwrap();
    let code = bundle(&app, &options(Platform::Ios)).await.unwrap_or_else(|e| panic!("ios: {e:?}"));
    let found: std::collections::BTreeSet<_> = ["MARKER_MOD_INDEX", "MARKER_MOD_ESM"].into_iter().filter(|m| code.contains(m)).collect();
    assert_eq!(found, std::collections::BTreeSet::from(["MARKER_MOD_INDEX"]), "ios: the files of fx-mod in the bundle");
}

#[tokio::test]
async fn native_bundle_has_no_block_scoped_loop() {
    let (_work, app) = app();
    let code = bundle(&app, &options(Platform::Ios)).await.unwrap();
    // The check ran on a real bundle: React Native and One are in it.
    assert!(code.len() > 100_000, "the bundle has {} bytes", code.len());
    assert!(!has_block_scoped_loop(&code));
}

/// G39: an async generator of the app and one of a package build to Hermes bytecode (hermesc refuses async generators),
/// with and without minify, and the plain JavaScript has none.
#[tokio::test]
async fn async_generators_build_to_hermes_bytecode() {
    let (_work, app) = app();
    std::fs::write(
        app.join("app/agen.tsx"),
        "import { Text } from 'react-native'\nimport { stream } from 'agen-pkg'\nasync function* numbers() { yield 1 }\nexport default function Agen() { return <Text onPress={() => { numbers().next(); stream([1]).next() }}>agen</Text> }\n",
    )
    .unwrap();
    add_package(
        &app,
        "agen-pkg",
        &[
            ("package.json", "{\"name\": \"agen-pkg\", \"version\": \"1.0.0\", \"main\": \"index.js\"}"),
            ("index.js", "export async function* stream(s) { for await (const e of s) yield e }\n"),
        ],
    );
    let hermesc = repo_root().join("target/hermesc/hermesc");
    assert!(hermesc.is_file(), "no Hermes compiler at {}; run tools/build-hermesc.sh", hermesc.display());
    for platform in [Platform::Ios, Platform::Android] {
        let name = platform.as_str();
        for minify in [false, true] {
            let work = ferrobase_testlog::private_tempdir();
            let hermes =
                NativeOptions { minify, bytecode: Bytecode::Hermes(HermesCompiler { path: hermesc.clone() }), ..options(platform) };
            let built = build_native(&app, &work.path().join("hbc"), &hermes).await;
            assert!(built.is_ok(), "{name}, minify {minify}: {:?}", built.err());
        }
        let code = bundle(&app, &options(platform)).await.unwrap();
        assert!(code.contains("\"agen\""), "{name}: the route is not in the bundle");
        assert!(!code.contains("async function*"), "{name}: the plain JavaScript has an async generator");
    }
}

#[tokio::test]
async fn native_bundle_has_the_view_configs_of_react_natives_components() {
    let (_work, app) = app();
    let code = bundle(&app, &options(Platform::Ios)).await.unwrap();
    // The codegen ran: the specs of `Switch` and `Modal` have their static view configs. Without it,
    // the call `codegenNativeComponent('RCTSwitch')` stays and the render fails on iOS (`View config not
    // found for component`).
    for name in ["\"RCTSwitch\"", "\"ModalHostView\""] {
        assert!(code.contains(&format!("uiViewClassName: {name}")), "no view config for {name}");
        assert!(!code.contains(&format!("({name})")), "the spec of {name} kept its call");
    }
}

#[tokio::test]
async fn native_bundle_is_the_same_twice_and_in_another_directory() {
    let (_first_work, first) = app();
    let (_second_work, second) = app();
    let a = bundle(&first, &options(Platform::Android)).await.unwrap();
    let again = bundle(&first, &options(Platform::Android)).await.unwrap();
    let b = bundle(&second, &options(Platform::Android)).await.unwrap();
    assert!(a == again, "two builds of one app differ");
    assert!(a == b, "two apps with the same source in two directories differ");
    for part in [
        first.to_string_lossy().into_owned(),
        second.to_string_lossy().into_owned(),
        repo_root().canonicalize().unwrap().to_string_lossy().into_owned(),
    ] {
        assert!(!a.contains(&part), "the bundle has the path {part}");
    }
}

/// Metro's Babel strips Flow types from every file of `node_modules`, with or without a `@flow` comment, so the build
/// does too. This reverses the 5b rule (docs/plans/2026-12-05-build-5b-native-bundles.md:40) that such a file fails
/// with its name: real packages (`react-native-blob-util` 0.25.1) ship Flow with no comment and build with Metro.
#[tokio::test]
async fn flow_file_outside_react_native_without_flow_comment_builds() {
    let (_work, app) = app();
    add_package(
        &app,
        "typed",
        &[
            ("package.json", "{\"name\": \"typed\", \"version\": \"1.0.0\", \"main\": \"index.js\"}"),
            ("index.js", TYPED_INDEX),
            ("t.js", "export type T = string\n"),
        ],
    );
    std::fs::write(
        app.join("app/typed.tsx"),
        "import { addCode, MARKER_TYPED } from 'typed'\n\nexport default function Typed() { return String(addCode(MARKER_TYPED, new Error())) }\n",
    )
    .unwrap();
    for platform in [Platform::Ios, Platform::Android] {
        let code = bundle(&app, &options(platform)).await;
        let code = code.unwrap_or_else(|error| panic!("{platform}: {error:?}"));
        assert!(code.contains("MARKER_TYPED"), "{platform}");
        assert!(code.contains("function addCode(code, error)"), "{platform}");
    }
}

/// A script of `node_modules` that is neither JavaScript nor Flow fails the build with its name.
#[tokio::test]
async fn a_broken_script_in_node_modules_still_fails_with_its_name() {
    let (_work, app) = app();
    add_package(
        &app,
        "broken",
        &[("package.json", "{\"name\": \"broken\", \"version\": \"1.0.0\", \"main\": \"index.js\"}"), ("index.js", "export const a = ;\n")],
    );
    std::fs::write(app.join("app/broken.tsx"), "import { a } from 'broken'\n\nexport default function Broken() { return String(a) }\n")
        .unwrap();
    let error = bundle(&app, &options(Platform::Ios)).await.unwrap_err();
    let text = error.to_string();
    assert!(text.contains("node_modules/broken/index.js"), "{text}");
    assert_eq!(error.code(), "native_build_failed", "{error:?}");
}

/// Type arguments of a `new` in a Flow file with no `@flow` comment: Metro's Babel refuses the file, SWC's strip gives a
/// call, so the build fails with the file's name.
#[tokio::test]
async fn a_flow_package_with_type_arguments_fails_with_its_name() {
    let (_work, app) = app();
    add_package(
        &app,
        "typed-args",
        &[
            ("package.json", "{\"name\": \"typed-args\", \"version\": \"1.0.0\", \"main\": \"index.js\"}"),
            ("index.js", "export const n: number = 1\nexport const m = new Map<string, number>()\n"),
        ],
    );
    std::fs::write(
        app.join("app/typed.tsx"),
        "import { n, m } from 'typed-args'\n\nexport default function Typed() { return String(n) + String(m) }\n",
    )
    .unwrap();
    let error = bundle(&app, &options(Platform::Ios)).await.unwrap_err();
    let text = error.to_string();
    assert_eq!(error.code(), "native_transform", "{error:?}");
    assert!(text.contains("node_modules/typed-args/index.js"), "{text}");
}

#[tokio::test]
async fn flow_file_that_does_not_parse_fails_in_the_flow_strip_with_its_name() {
    let (_work, app) = app();
    add_package(
        &app,
        "broken",
        &[
            ("package.json", "{\"name\": \"broken\", \"version\": \"1.0.0\", \"main\": \"index.js\"}"),
            ("index.js", "// @flow\nexport const a: number = ;\n"),
        ],
    );
    std::fs::write(app.join("app/broken.tsx"), "import { a } from 'broken'\n\nexport default function Broken() { return String(a) }\n")
        .unwrap();
    let error = bundle(&app, &options(Platform::Android)).await.unwrap_err();
    match &error {
        BuildError::NativeTransform { step, file, reason } => {
            assert_eq!(*step, "flow-strip");
            assert_eq!(file, "node_modules/broken/index.js");
            assert!(reason.starts_with("line 2, column"), "{reason}");
        }
        other => panic!("expected NativeTransform, got {other:?}"),
    }
}

/// A route with a worklet function, and the package `other` with one.
fn add_worklet_code(app: &Path) {
    add_package(
        app,
        "other",
        &[
            ("package.json", "{\"name\": \"other\", \"version\": \"1.0.0\", \"main\": \"index.js\"}"),
            ("index.js", "export function otherWorklet() { 'worklet'; return 'MARKER_OTHER_WORKLET' }\n"),
        ],
    );
    std::fs::write(
        app.join("app/worklet.tsx"),
        "import { otherWorklet } from 'other'\n\nfunction appWorklet(x: number) {\n  'worklet'\n  return x + 1\n}\n\nexport default function Worklet() { return String(appWorklet(1)) + otherWorklet() }\n",
    )
    .unwrap();
}

/// The worklets package with `version` in the app's `node_modules`.
fn add_worklets_package(app: &Path, version: &str) {
    let package = format!("{{\"name\": \"react-native-worklets\", \"version\": \"{version}\", \"main\": \"index.js\"}}");
    add_package(app, "react-native-worklets", &[("package.json", package.as_str()), ("index.js", "export {}\n")]);
}

#[tokio::test]
async fn app_without_reanimated_builds_with_no_worklets_pass() {
    let (_work, app) = app();
    assert!(
        !app.join("node_modules/react-native-worklets").exists() && !app.join("node_modules/react-native-reanimated").exists(),
        "the generated app has no Reanimated"
    );
    add_worklet_code(&app);
    let code = bundle(&app, &options(Platform::Ios)).await.unwrap();
    // The worklet is in the bundle, as written.
    assert!(code.contains("function appWorklet("), "the route with the worklet is not in the bundle");
    assert!(!code.contains("__workletHash"));
    assert!(!code.contains("__initData"));
}

#[tokio::test]
async fn app_with_worklets_gets_the_worklets_pass_for_app_and_package_code() {
    let (_work, app) = app();
    add_worklet_code(&app);
    add_worklets_package(&app, "0.5.1");
    let code = bundle(&app, &options(Platform::Android)).await.unwrap();
    let other = code.find("otherWorklet").and_then(|at| code.get(at.saturating_sub(200)..(at + 400).min(code.len()))).unwrap_or("");
    // The example's own packages ship worklets too (`one`'s warm state, `react-native-nitro-modules`), so the
    // bundle has more than these two: the test names the two that it adds.
    let factories: Vec<&str> = code.lines().filter(|line| line.contains("Factory([_worklet_")).map(str::trim).collect();
    for factory in ["appWorklet_workletTsx1Factory(", "otherWorklet_other_indexJs1Factory("] {
        assert!(code.contains(factory), "{factory} is not in the bundle:\n{factories:#?}\n{other}");
    }
    // G43: the package's worklet does not stay as written (before G43 the bundle had
    // `function otherWorklet() {\n        "worklet";\n        return "MARKER_OTHER_WORKLET";`), in either quote style.
    let compact: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    for quote in ['"', '\''] {
        assert!(!compact.contains(&format!("functionotherWorklet(){{{quote}worklet{quote}")), "{other}");
    }
}

/// The names of the worklet factories in `code` (`<name>Factory(`) whose name starts with `prefix`.
fn factories<'a>(code: &'a str, prefix: &str) -> Vec<&'a str> {
    code.match_indices(prefix)
        .filter_map(|(at, _)| {
            let rest = &code[at..];
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))?;
            let name = &rest[..end];
            (name.ends_with("Factory") && rest[end..].starts_with('(')).then_some(name)
        })
        .collect()
}

/// G43: a package whose worklet is a gesture callback with no `'worklet'` directive (an auto-worklet position:
/// `Gesture.Pan().onUpdate(...)`) gets the worklets pass.
#[tokio::test]
async fn a_package_worklet_on_a_gesture_chain_gets_the_pass() {
    let (_work, app) = app();
    add_worklets_package(&app, "0.5.1");
    add_package(
        &app,
        "react-native-gesture-handler-stub",
        &[
            ("package.json", "{\"name\": \"react-native-gesture-handler-stub\", \"version\": \"1.0.0\", \"main\": \"index.js\"}"),
            ("index.js", "export const Gesture = { Pan: () => ({ onUpdate: (f) => f }) }\n"),
        ],
    );
    add_package(
        &app,
        "gesturelib",
        &[
            ("package.json", "{\"name\": \"gesturelib\", \"version\": \"1.0.0\", \"main\": \"index.js\"}"),
            (
                "index.js",
                "import { Gesture } from 'react-native-gesture-handler-stub'\nexport const pan = () => Gesture.Pan().onUpdate((e) => { globalThis.MARKER_PAN = e })\n",
            ),
        ],
    );
    let without = bundle(&app, &options(Platform::Ios)).await.unwrap();
    std::fs::write(app.join("app/pan.tsx"), "import { pan } from 'gesturelib'\n\nexport default function Pan() { return String(pan()) }\n")
        .unwrap();
    let code = bundle(&app, &options(Platform::Ios)).await.unwrap();
    assert!(code.contains("MARKER_PAN"), "the package is not in the bundle");
    let pan = code.find("MARKER_PAN").and_then(|at| code.get(at.saturating_sub(400)..(at + 400).min(code.len()))).unwrap_or("");
    assert_eq!(code.matches("__workletHash").count(), without.matches("__workletHash").count() + 1, "{pan}");
    assert_eq!(factories(&code, "gesturelib_indexJs"), ["gesturelib_indexJs1Factory"], "{pan}");
}

/// R7: a package file with Flow types, a worklet and no `@flow` comment gets the Flow strip, then the worklets pass.
#[tokio::test]
async fn a_flow_package_with_worklets_gets_the_strip_then_the_worklets_pass() {
    let (_work, app) = app();
    add_worklet_code(&app);
    add_worklets_package(&app, "0.5.1");
    add_package(
        &app,
        "flow-worklets",
        &[
            ("package.json", "{\"name\": \"flow-worklets\", \"version\": \"1.0.0\", \"main\": \"index.js\"}"),
            ("index.js", "export function pkgWorklet(x: number) {\n  'worklet';\n  return 'MARKER_PKG_WORKLET' + x;\n}\n"),
        ],
    );
    let without = bundle(&app, &options(Platform::Ios)).await.unwrap();
    std::fs::write(
        app.join("app/flowworklet.tsx"),
        "import { pkgWorklet } from 'flow-worklets'\n\nexport default function FlowWorklet() { return String(pkgWorklet(1)) }\n",
    )
    .unwrap();
    let code = bundle(&app, &options(Platform::Ios)).await.unwrap_or_else(|error| panic!("{error:?}"));
    assert!(code.contains("MARKER_PKG_WORKLET"), "the package is not in the bundle");
    let near = code.find("MARKER_PKG_WORKLET").and_then(|at| code.get(at.saturating_sub(400)..(at + 400).min(code.len()))).unwrap_or("");
    assert_eq!(code.matches("__workletHash").count(), without.matches("__workletHash").count() + 1, "{near}");
    assert!(!code.contains("x: number"), "{near}");
}

/// A hoisted layout: `react-native-worklets` is in the `node_modules` of a directory above the app (a
/// workspace root), where the bundler also finds it. The worklets transform gets its version.
#[tokio::test]
async fn worklets_package_in_a_directory_above_the_app_gets_the_worklets_pass() {
    let (work, app) = app();
    add_worklet_code(&app);
    add_worklets_package(work.path(), "0.5.1");
    assert!(!app.join("node_modules/react-native-worklets").exists());
    let code = bundle(&app, &options(Platform::Ios)).await.unwrap();
    assert_eq!(factories(&code, "appWorklet_"), ["appWorklet_workletTsx1Factory"], "the app's worklet is workletized");
}

/// Reanimated's code needs the worklets transform. With no `react-native-worklets` in the app's
/// `node_modules` or in one above it, the build stops and names the places that it searched.
#[tokio::test]
async fn reanimated_code_with_no_worklets_package_is_an_error() {
    let (_work, app) = app();
    add_package(
        &app,
        "react-native-reanimated",
        &[
            ("package.json", "{\"name\": \"react-native-reanimated\", \"version\": \"4.1.0\", \"main\": \"index.js\"}"),
            ("index.js", "export function useAnimated() { 'worklet'; return 1 }\n"),
        ],
    );
    std::fs::write(
        app.join("app/animated.tsx"),
        "import { useAnimated } from 'react-native-reanimated'\n\nexport default function Animated() { return String(useAnimated()) }\n",
    )
    .unwrap();
    let error = bundle(&app, &options(Platform::Android)).await.unwrap_err();
    match &error {
        BuildError::NativeTransform { step, file, reason } => {
            assert_eq!(*step, "worklets");
            assert_eq!(file, "node_modules/react-native-reanimated/index.js");
            for part in ["react-native-worklets", "node_modules, ../node_modules"] {
                assert!(reason.contains(part), "{reason}");
            }
        }
        other => panic!("expected NativeTransform, got {other:?}"),
    }
}

#[tokio::test]
async fn worklets_package_without_a_version_fails_with_its_name() {
    let (_work, app) = app();
    add_worklet_code(&app);
    add_package(&app, "react-native-worklets", &[("package.json", "{\"name\": \"react-native-worklets\"}")]);
    let error = bundle(&app, &options(Platform::Ios)).await.unwrap_err();
    match &error {
        BuildError::NativeTransform { step, file, .. } => {
            assert_eq!(*step, "worklets");
            assert_eq!(file, "node_modules/react-native-worklets/package.json");
        }
        other => panic!("expected NativeTransform, got {other:?}"),
    }
}

/// The installed `react-native-worklets` version reaches the transform. Worklets 0.4 to 0.8 leave a
/// module-level `WorkletsError` out of the worklet's closure (the name is registered on the UI
/// runtime); 0.9.1 and later keep it.
#[tokio::test]
async fn the_installed_worklets_version_reaches_the_transform() {
    for (version, has_closure) in [("0.5.1", false), ("0.13.0", true)] {
        let (_work, app) = app();
        add_worklets_package(&app, version);
        std::fs::write(
            app.join("app/bound.tsx"),
            "const WorkletsError = function (m: string) { return new Error(m) }\n\nfunction boundWorklet() {\n  'worklet'\n  throw WorkletsError('MARKER_BOUND')\n}\n\nexport default function Bound() { return String(boundWorklet) }\n",
        )
        .unwrap();
        let code = bundle(&app, &options(Platform::Ios)).await.unwrap();
        assert_eq!(factories(&code, "boundWorklet_"), ["boundWorklet_boundTsx1Factory"], "{version}: the worklet is workletized");
        // The packages of the example ship worklets too: only the text of this worklet is read.
        let bound = code.split("function boundWorklet_boundTsx1Factory(").nth(1).unwrap_or("");
        let bound = &bound[..bound.find("function Bound(").unwrap_or(bound.len())];
        assert_eq!(bound.contains("__closure"), has_closure, "{version}: {bound}");
    }
}

#[tokio::test]
async fn malformed_worklets_package_file_fails_with_its_name() {
    let (_work, app) = app();
    add_worklet_code(&app);
    add_package(&app, "react-native-worklets", &[("package.json", "{")]);
    let error = bundle(&app, &options(Platform::Android)).await.unwrap_err();
    match &error {
        BuildError::NativeTransform { step, file, .. } => {
            assert_eq!(*step, "worklets");
            assert_eq!(file, "node_modules/react-native-worklets/package.json");
        }
        other => panic!("expected NativeTransform, got {other:?}"),
    }
}

/// The text of `code` from `width` bytes before each `marker` to `width` bytes after it (the native chunk has no module
/// comments, so a test finds a small module by a marker of its own).
fn around<'a>(code: &'a str, marker: &str, width: usize) -> Vec<&'a str> {
    code.match_indices(marker)
        .map(|(at, _)| {
            let start = (at.saturating_sub(width)..=at).find(|i| code.is_char_boundary(*i)).unwrap_or(at);
            let end = (at + width).min(code.len());
            let end = (end..=code.len()).find(|i| code.is_char_boundary(*i)).unwrap_or(code.len());
            &code[start..end]
        })
        .collect()
}

/// A Flow file that is not a spec gets the Flow strip, then the worklets pass (as One).
#[tokio::test]
async fn flow_file_gets_the_strip_then_the_worklets_pass() {
    let (_work, app) = app();
    add_worklet_code(&app);
    add_worklets_package(&app, "0.5.1");
    std::fs::create_dir_all(app.join("lib")).unwrap();
    std::fs::write(
        app.join("lib/flow-worklet.js"),
        "// @flow\nexport function flowWorklet(x: number): string {\n  'worklet';\n  return 'MARKER_FLOW_WORKLET' + x;\n}\n",
    )
    .unwrap();
    std::fs::write(
        app.join("app/flow.tsx"),
        "import { flowWorklet } from '../lib/flow-worklet'\n\nexport default function Flow() { return flowWorklet(1) }\n",
    )
    .unwrap();
    let code = bundle(&app, &options(Platform::Ios)).await.unwrap();
    let flow = around(&code, "MARKER_FLOW_WORKLET", 400);
    assert!(!flow.is_empty(), "the Flow file is not in the bundle");
    assert_eq!(factories(&code, "flowWorklet_"), ["flowWorklet_flowWorkletJs1Factory"], "{flow:#?}");
    for types in ["x: number", "): string"] {
        assert!(flow.iter().all(|text| !text.contains(types)), "{types} stays in {flow:#?}");
    }
}

/// A Flow spec gets the codegen and the strip, and no worklets pass (One returns a spec unchanged), also when its text
/// names a worklet.
#[tokio::test]
async fn flow_spec_gets_no_worklets_pass() {
    let (_work, app) = app();
    add_unmarked_flow_spec(&app);
    let spec = app.join("node_modules/foo/src/specs/FooSwitchNativeComponent.js");
    let text = std::fs::read_to_string(&spec).unwrap();
    std::fs::write(&spec, format!("// The UI thread runs no 'worklet' of this file.\n{text}")).unwrap();
    add_worklets_package(&app, "0.5.1");
    let code = bundle(&app, &options(Platform::Android)).await.unwrap();
    let spec = around(&code, "uiViewClassName: \"FooSwitch\"", 400);
    assert_eq!(spec.len(), 1, "no view config for FooSwitch");
    assert!(!spec[0].contains("__workletHash"), "{}", spec[0]);
    assert!(factories(&code, "foo_").is_empty(), "{}", spec[0]);
}

/// A stand-in package `foo` whose entry is a typed `.js` spec with no `@flow` comment, and a route
/// that renders it.
fn add_unmarked_flow_spec(app: &Path) {
    add_package(
        app,
        "foo",
        &[
            ("package.json", "{\"name\": \"foo\", \"version\": \"1.0.0\", \"main\": \"src/specs/FooSwitchNativeComponent.js\"}"),
            (
                "src/specs/FooSwitchNativeComponent.js",
                "import type {ViewProps} from 'react-native/Libraries/Components/View/ViewPropTypes';\nimport type {HostComponent} from 'react-native';\nimport codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';\n\ntype NativeProps = $ReadOnly<{|\n  ...ViewProps,\n  value?: boolean,\n|}>;\n\nexport default (codegenNativeComponent<NativeProps>('FooSwitch'): HostComponent<NativeProps>);\n",
            ),
        ],
    );
    std::fs::write(app.join("app/foo.tsx"), "import FooSwitch from 'foo'\n\nexport default function Foo() { return <FooSwitch /> }\n")
        .unwrap();
}

#[tokio::test]
async fn typed_js_spec_without_flow_comment_gets_its_view_config() {
    let (_work, app) = app();
    add_unmarked_flow_spec(&app);
    let code = bundle(&app, &options(Platform::Ios)).await.unwrap();
    assert!(code.contains("uiViewClassName: \"FooSwitch\""), "no view config for FooSwitch");
    assert!(!code.contains("(\"FooSwitch\")"), "the spec kept its call");
}

#[tokio::test]
async fn typed_js_spec_without_flow_comment_builds_in_an_app_with_worklets() {
    let (_work, app) = app();
    add_unmarked_flow_spec(&app);
    add_worklet_code(&app);
    add_worklets_package(&app, "0.5.1");
    let code = bundle(&app, &options(Platform::Android)).await.unwrap();
    assert!(code.contains("uiViewClassName: \"FooSwitch\""), "no view config for FooSwitch");
    // The worklets pass ran in this build.
    assert_eq!(factories(&code, "appWorklet_"), ["appWorklet_workletTsx1Factory"]);
}

/// As in the web build: an import inside a `data:` module (a virtual importer) is refused, so it cannot reach a file
/// that the read rule refuses (here a hidden file of the app, by a tsconfig alias).
#[tokio::test]
async fn native_bundle_refuses_an_import_inside_a_data_url_module() {
    let (_work, app) = app();
    assert!(!app.join("tsconfig.json").exists(), "the generated app has a tsconfig of its own");
    std::fs::write(app.join("tsconfig.json"), r#"{"compilerOptions": {"baseUrl": ".", "paths": {"~/*": ["./*"]}}}"#).unwrap();
    std::fs::create_dir_all(app.join(".private")).unwrap();
    std::fs::write(app.join(".private/key.js"), "export const secret = 'MARKER_HIDDEN_FILE'\n").unwrap();
    std::fs::write(
        app.join("app/inline.tsx"),
        "import * as x from 'data:text/javascript,export * from \"~/.private/key.js\"'\n\nexport default function Inline() { return String(x.secret) }\n",
    )
    .unwrap();
    let error = match bundle(&app, &options(Platform::Ios)).await {
        Ok(code) => panic!("the native bundle built; marker in it: {}", code.contains("MARKER_HIDDEN_FILE")),
        Err(error) => error,
    };
    assert_eq!(error.code(), "unsupported_import", "{error}");
}

/// The guard of server code in the native bundle, as in the web build: a file under the canonical `<app>/packages/<name>/server/`,
/// and `ferrobase:server` are refused with their code.
#[tokio::test]
async fn native_bundle_refuses_server_code() {
    let cases = [
        ("../packages/notes/server/lib/secret", "packages/notes/server/lib/secret.ts"),
        ("ferrobase:server", "packages/notes/server/index.ts"),
    ];
    for (import, server_file) in cases {
        let (_work, app) = app();
        let server = app.join(server_file);
        std::fs::create_dir_all(server.parent().unwrap()).unwrap();
        std::fs::write(&server, "export const secret = 'MARKER_SERVER_ONLY'\n").unwrap();
        std::fs::write(
            app.join("app/srv.tsx"),
            format!("import * as server from '{import}'\n\nexport default function Srv() {{ return String(server) }}\n"),
        )
        .unwrap();
        let Err(error) = bundle(&app, &options(Platform::Ios)).await else { panic!("{import}: the native bundle built") };
        assert_eq!(error.code(), "server_code_imported", "{import}: {error}");
        assert!(
            matches!(&error, BuildError::ServerCodeImported { importer, import: i, .. } if importer == "app/srv.tsx" && i == import),
            "{import}: {error}"
        );
    }
}

/// The guard follows the `server` of the compiled manifest, which the options carry in the watch: a file that only the
/// custom entry imports is server code in a native bundle too.
#[tokio::test]
async fn native_bundle_refuses_a_file_of_the_manifest_server_graph() {
    let (_work, app) = app();
    std::fs::create_dir_all(app.join("packages/notes/src/lib")).unwrap();
    std::fs::write(app.join("packages/notes/src/main.ts"), "import './lib/secret'\n").unwrap();
    std::fs::write(app.join("packages/notes/src/lib/secret.ts"), "export const secret = 'MARKER_SERVER_ONLY'\n").unwrap();
    std::fs::write(
        app.join("app/srv.tsx"),
        "import { secret } from '../packages/notes/src/lib/secret'\n\nexport default function Srv() { return secret }\n",
    )
    .unwrap();
    let entries =
        ferrobase_build::ServerEntries::from([("notes".to_string(), ferrobase_build::ServerStart::of(Some("src/main.ts"), None))]);
    let options = NativeOptions { watch: ferrobase_build::CompileWatch::default().with_server_entries(entries), ..options(Platform::Ios) };
    let Err(error) = bundle(&app, &options).await else { panic!("the native bundle built") };
    assert_eq!(error.code(), "server_code_imported", "{error}");
}

/// The seed of a package is server code in a native bundle too, and a file of the app that is named `seed` is not.
/// A manifest `seed` at another path is server code in a native bundle too; a twin file of the package builds.
#[tokio::test]
async fn native_bundle_refuses_a_seed_at_a_custom_path() {
    let (_work, app) = app();
    std::fs::create_dir_all(app.join("packages/notes/lib")).unwrap();
    std::fs::write(app.join("packages/notes/lib/start-seed.ts"), "export const secret = 'MARKER_SERVER_ONLY'\n").unwrap();
    std::fs::write(app.join("packages/notes/lib/client.ts"), "export const known = 1\n").unwrap();
    let starts =
        ferrobase_build::ServerEntries::from([("notes".to_string(), ferrobase_build::ServerStart::of(None, Some("lib/start-seed.ts")))]);
    let options = NativeOptions { watch: ferrobase_build::CompileWatch::default().with_server_entries(starts), ..options(Platform::Ios) };
    std::fs::write(
        app.join("app/srv.tsx"),
        "import { secret } from '../packages/notes/lib/start-seed'\n\nexport default function Srv() { return secret }\n",
    )
    .unwrap();
    let Err(error) = bundle(&app, &options).await else { panic!("the native bundle built") };
    assert_eq!(error.code(), "server_code_imported", "{error}");

    std::fs::write(
        app.join("app/srv.tsx"),
        "import { known } from '../packages/notes/lib/client'\n\nexport default function Srv() { return known }\n",
    )
    .unwrap();
    if let Err(error) = bundle(&app, &options).await {
        panic!("the twin must build: {error}");
    }
}

#[tokio::test]
async fn native_bundle_refuses_the_seed_of_a_package() {
    let (_work, app) = app();
    std::fs::create_dir_all(app.join("packages/notes")).unwrap();
    std::fs::write(app.join("packages/notes/seed.ts"), "export const secret = 'MARKER_SERVER_ONLY'\n").unwrap();
    std::fs::write(
        app.join("app/srv.tsx"),
        "import { secret } from '../packages/notes/seed'\n\nexport default function Srv() { return secret }\n",
    )
    .unwrap();
    let Err(error) = bundle(&app, &options(Platform::Ios)).await else { panic!("the native bundle built") };
    assert_eq!(error.code(), "server_code_imported", "{error}");

    std::fs::create_dir_all(app.join("lib")).unwrap();
    std::fs::write(app.join("lib/seed.ts"), "export const known = 1\n").unwrap();
    std::fs::write(app.join("app/srv.tsx"), "import { known } from '../lib/seed'\n\nexport default function Srv() { return known }\n")
        .unwrap();
    if let Err(error) = bundle(&app, &options(Platform::Ios)).await {
        panic!("the twin must build: {error}");
    }
}

#[tokio::test]
async fn web_only_condition_is_not_used() {
    let (_work, app) = app();
    add_package(
        &app,
        "cond",
        &[
            (
                "package.json",
                "{\"name\": \"cond\", \"version\": \"1.0.0\", \"exports\": { \"browser\": \"./web.js\", \"react-native\": \"./native.js\", \"default\": \"./web.js\" }}",
            ),
            ("web.js", "export const where = 'MARKER_COND_WEB'\n"),
            ("native.js", "export const where = 'MARKER_COND_NATIVE'\n"),
        ],
    );
    std::fs::write(app.join("app/cond.tsx"), "import { where } from 'cond'\n\nexport default function Cond() { return where }\n").unwrap();
    let code = bundle(&app, &options(Platform::Ios)).await.unwrap();
    assert!(code.contains("MARKER_COND_NATIVE"));
    assert!(!code.contains("MARKER_COND_WEB"));
}

/// `exports` that list `require` before `import`, with a `default`.
const REQUIRE_FIRST: &str = r#"{".":{"require":"./req.cjs","import":"./imp.js","default":"./def.js"}}"#;
/// `exports` that list `import` before `require`.
const IMPORT_FIRST: &str = r#"{".":{"import":"./imp.js","require":"./req.cjs"}}"#;
/// `exports` that list `react-native` before `require` and `import`.
const RN_FIRST: &str = r#"{".":{"react-native":"./rn.js","require":"./req.cjs","import":"./imp.js"}}"#;

/// The marker tag of the package `name`: upper case, with no `-`.
fn tag(name: &str) -> String {
    name.replace('-', "").to_uppercase()
}

/// A package `name` with `exports` whose files `imp.js`, `req.cjs`, `def.js` and `rn.js` each hold the marker
/// `MARKER_<tag>_<IMP|REQ|DEF|RN>`.
fn add_kind_package(app: &Path, name: &str, exports: &str) {
    let tag = tag(name);
    add_package(
        app,
        name,
        &[
            ("package.json", &format!("{{\"name\":\"{name}\",\"exports\":{exports}}}")),
            ("imp.js", &format!("export const m = 'MARKER_{tag}_IMP'\n")),
            ("req.cjs", &format!("exports.m = 'MARKER_{tag}_REQ'\n")),
            ("def.js", &format!("export const m = 'MARKER_{tag}_DEF'\n")),
            ("rn.js", &format!("export const m = 'MARKER_{tag}_RN'\n")),
        ],
    );
}

/// The markers of the package `name` that `code` holds, by file: of `IMP`, `REQ`, `DEF` and `RN`.
fn kind_markers(code: &str, name: &str) -> Vec<&'static str> {
    let tag = tag(name);
    ["IMP", "REQ", "DEF", "RN"].into_iter().filter(|file| code.contains(&format!("MARKER_{tag}_{file}"))).collect()
}

/// As Metro on iOS and Android: an `import`, an `import()` and an `export … from` turn on `import` and not
/// `require`; a `require()` (also in an ES module) turns on `require` and not `import`; `react-native` is on for
/// both.
#[tokio::test]
async fn the_export_conditions_of_native_follow_the_kind_of_import() {
    let (_work, app) = app();
    let import =
        |name: &str, component: &str| format!("import {{ m }} from '{name}'\nexport default function {component}() {{ return m }}\n");
    let require =
        |name: &str, component: &str| format!("const {{ m }} = require('{name}')\nexport default function {component}() {{ return m }}\n");
    let cases: [(&str, &str, &str, String, &str); 8] = [
        ("fx-k-imp", REQUIRE_FIRST, "app/kimp.tsx", import("fx-k-imp", "KImp"), "IMP"),
        (
            "fx-k-dyn",
            REQUIRE_FIRST,
            "app/kdyn.tsx",
            "export default function KDyn() { void import('fx-k-dyn'); return null }\n".to_string(),
            "IMP",
        ),
        (
            "fx-k-exp",
            REQUIRE_FIRST,
            "app/kexp.tsx",
            "import { m } from '../lib/kexp'\nexport default function KExp() { return m }\n".to_string(),
            "IMP",
        ),
        ("fx-k-req", REQUIRE_FIRST, "app/kreq.tsx", require("fx-k-req", "KReq"), "REQ"),
        ("fx-k-imp2", IMPORT_FIRST, "app/kimp2.tsx", import("fx-k-imp2", "KImp2"), "IMP"),
        ("fx-k-req2", IMPORT_FIRST, "app/kreq2.tsx", require("fx-k-req2", "KReq2"), "REQ"),
        ("fx-k-rn-imp", RN_FIRST, "app/krnimp.tsx", import("fx-k-rn-imp", "KRnImp"), "RN"),
        ("fx-k-rn-req", RN_FIRST, "app/krnreq.tsx", require("fx-k-rn-req", "KRnReq"), "RN"),
    ];
    std::fs::create_dir_all(app.join("lib")).unwrap();
    std::fs::write(app.join("lib/kexp.ts"), "export * from 'fx-k-exp'\n").unwrap();
    for (name, exports, file, text, _) in &cases {
        add_kind_package(&app, name, exports);
        std::fs::write(app.join(file), text).unwrap();
    }
    let mut failing = Vec::new();
    for platform in [Platform::Ios, Platform::Android] {
        let code = bundle(&app, &options(platform)).await.unwrap_or_else(|e| panic!("{platform:?}: {e}"));
        for (name, _, _, _, want) in &cases {
            let found = kind_markers(&code, name);
            if found != [*want] {
                failing.push((platform, *name, found));
            }
        }
    }
    assert!(failing.is_empty(), "(platform, package, markers found) that are not the wanted one: {failing:?}");
}

/// An `import` of a package whose `exports` match only `require` falls back to the main fields, as Metro, with the
/// warning `exports_fallback`; a `require()` of it takes the `exports` file with no warning. With no main field and
/// no `index` the fallback fails too, and the import stops the build.
#[tokio::test]
async fn an_import_of_a_require_only_export_falls_back_on_native() {
    let (_work, app) = app();
    let exports = r#"{".":{"require":"./req.cjs"}}"#;
    add_kind_package(&app, "fx-k-cjs", exports);
    add_package(
        &app,
        "fx-k-cjs",
        &[
            ("package.json", &format!("{{\"name\":\"fx-k-cjs\",\"main\":\"./main.cjs\",\"exports\":{exports}}}")),
            ("main.cjs", "exports.m = 'MARKER_FXKCJS_MAIN'\n"),
        ],
    );
    std::fs::write(app.join("app/kcjs.tsx"), "import { m } from 'fx-k-cjs'\nexport default function KCjs() { return m }\n").unwrap();
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    let output = build_native(&app, &dir, &options(Platform::Ios))
        .await
        .unwrap_or_else(|error| panic!("the build failed: {:#?}", error.diagnostics()));
    let code = std::fs::read_to_string(dir.join("bundle.js")).unwrap();
    assert!(code.contains("MARKER_FXKCJS_MAIN") && !code.contains("MARKER_FXKCJS_REQ"), "the bundle has not the main field's file");
    let wrong = fallback_warning_mismatches(&fallback_warnings(&output), &[("app/kcjs.tsx", "fx-k-cjs", "fx-k-cjs")], &app);
    assert!(wrong.is_empty(), "{wrong:#?}");

    std::fs::write(app.join("app/kcjs.tsx"), "const { m } = require('fx-k-cjs')\nexport default function KCjs() { return m }\n").unwrap();
    let twin = out.path().join("twin");
    let output = build_native(&app, &twin, &options(Platform::Ios))
        .await
        .unwrap_or_else(|error| panic!("the twin must build: {:#?}", error.diagnostics()));
    let code = std::fs::read_to_string(twin.join("bundle.js")).unwrap();
    assert!(code.contains("MARKER_FXKCJS_REQ") && !code.contains("MARKER_FXKCJS_MAIN"));
    assert!(fallback_warnings(&output).is_empty(), "{:#?}", output.warnings);

    add_kind_package(&app, "fx-k-cjs0", exports);
    std::fs::write(app.join("app/kcjs.tsx"), "import { m } from 'fx-k-cjs0'\nexport default function KCjs() { return m }\n").unwrap();
    let Err(error) = bundle(&app, &options(Platform::Ios)).await else { panic!("the import with no file to fall back to built") };
    let diagnostics = error.diagnostics();
    assert!(
        diagnostics
            .iter()
            .any(|d| d.code == "unresolved_import" && d.file.as_deref() == Some("app/kcjs.tsx") && d.message.contains("fx-k-cjs0")),
        "{diagnostics:?}"
    );
}

/// `one` 2.24.0 imports `nanoid/non-secure` (nanoid 3.3.20, whose `exports` list `require` before `import`). Its
/// `import` file is an ES module; its `require` file, `non-secure/index.cjs`, is CommonJS and sits in a
/// `__commonJSMin(` wrapper of the bundle. This app is the one of `native_hermes::the_order_change_keeps_the_bundle_id`
/// (the same `Spec` and the same `example/node_modules`), so this file of nanoid is the input that changes
/// `fixture-native-bundle-ids.txt` with NB-1. The native bundle has no `//#region` lines, so the test finds, for each
/// copy of nanoid's alphabet, the nearest module wrapper before it, which must be nanoid's own ES wrapper.
#[tokio::test]
async fn the_generated_app_takes_the_import_file_of_nanoid() {
    const ALPHABET: &str = "useandom-26T198340PX75pxJACKVERYMINDBUSHWOLF_GQZbfghjklqvwyzrict";
    let (_work, app) = app();
    let code = bundle(&app, &options(Platform::Ios)).await.unwrap();
    let copies: Vec<usize> = code.match_indices(ALPHABET).map(|(at, _)| at).collect();
    assert!(!copies.is_empty(), "the bundle has no copy of nanoid");
    // Each copy's nearest wrapper must be nanoid's own (`init_non_secure` or `require_non_secure`) and an ES one.
    let wrong: Vec<String> = copies
        .iter()
        .filter_map(|&at| {
            let before = &code[..at];
            let common = before.rfind("__commonJSMin(");
            let esm = before.rfind("__esmMin(");
            let Some(wrapper) = common.max(esm) else { return Some("a copy with no module wrapper before it".to_string()) };
            let line_start = before[..wrapper].rfind('\n').map_or(0, |n| n + 1);
            let is_common_js = common == Some(wrapper);
            let name = if is_common_js { "__commonJSMin(" } else { "__esmMin(" };
            let line = &code[line_start..wrapper + name.len()];
            (is_common_js || !line.contains("non_secure")).then(|| line.to_string())
        })
        .collect();
    assert!(wrong.is_empty(), "copies of nanoid in a CommonJS wrapper or in a wrapper of another module: {wrong:?}");
    assert!(!code.contains("require_non_secure"), "the bundle has the CommonJS wrapper of nanoid/non-secure");
}

/// A test package of plan nb-nb5 (the shape of the unit test of `native::exports_fallback`): `fields` in its
/// `package.json`, and the files `main.js`, `rn.js`, `exp.js`, `extra.js`, `extra.native.js` and `private/x.js`, each
/// of which exports `m` = `MARKER_<tag>_<MAIN|RN|EXP|EXTRA|EXTRA_NATIVE|PRIVATE>` (`<tag>`: the name upper-cased with no `-`).
fn fallback_package(app: &Path, name: &str, fields: &str) {
    let tag = name.to_uppercase().replace('-', "");
    let json = format!("{{\"name\": \"{name}\", {fields}}}");
    let texts: Vec<(&str, String)> = [
        ("main.js", "MAIN"),
        ("rn.js", "RN"),
        ("exp.js", "EXP"),
        ("extra.js", "EXTRA"),
        ("extra.native.js", "EXTRA_NATIVE"),
        ("private/x.js", "PRIVATE"),
    ]
    .into_iter()
    .map(|(file, suffix)| (file, format!("export const m = 'MARKER_{tag}_{suffix}'\n")))
    .collect();
    let mut files = vec![("package.json", json.as_str())];
    files.extend(texts.iter().map(|(file, text)| (*file, text.as_str())));
    add_package(app, name, &files);
}

/// The route `app/<name>.tsx`, which imports `m` from `specifier` and returns it.
fn import_route(app: &Path, name: &str, specifier: &str) {
    std::fs::write(
        app.join(format!("app/{name}.tsx")),
        format!("import {{ m }} from '{specifier}'\n\nexport default function Fb() {{ return m }}\n"),
    )
    .unwrap();
}

/// The `exports_fallback` warnings of a build: `(file, message)`.
fn fallback_warnings(output: &ferrobase_build::NativeOutput) -> Vec<(Option<String>, String)> {
    output.warnings.iter().filter(|w| w.code == "exports_fallback").map(|w| (w.file.clone(), w.message.clone())).collect()
}

/// What is wrong with `warnings` against `wanted` (`(file, package, specifier)` each): each wanted warning is there
/// exactly once (its file, and a message that names the package and the specifier), there is no other, and no
/// message has `root`.
fn fallback_warning_mismatches(warnings: &[(Option<String>, String)], wanted: &[(&str, &str, &str)], root: &Path) -> Vec<String> {
    let mut wrong = Vec::new();
    for (file, package, specifier) in wanted {
        let count = warnings
            .iter()
            .filter(|(at, message)| {
                at.as_deref() == Some(*file) && message.contains(&format!("`{package}`")) && message.contains(&format!("`{specifier}`"))
            })
            .count();
        if count != 1 {
            wrong.push(format!("{count} warnings for {file} {specifier}"));
        }
    }
    if warnings.len() != wanted.len() {
        wrong.push(format!("{} warnings, wanted {}: {warnings:#?}", warnings.len(), wanted.len()));
    }
    let root = root.display().to_string();
    wrong.extend(
        warnings.iter().filter(|(_, message)| message.contains(&root)).map(|(_, message)| format!("a path of the machine: {message}")),
    );
    wrong
}

/// Plan nb-nb5 (R2-R5): as Metro, a bare import whose package's `exports` give no file resolves with no `exports` and
/// gives one `exports_fallback` warning: no matching condition (`react-native` first of the main fields), a subpath
/// that is not listed (with the native extensions), a `null` target, a missing target file, a `require()` of an
/// `import`-only package, and a `require()` in a `try` of a library (which Rolldown would leave out with no word). A
/// subpath with a `package.json` of its own (R5b) is read with no `exports` by Metro: the same file, and no warning.
#[tokio::test]
async fn an_exports_miss_falls_back_to_the_main_fields_on_native() {
    let (_work, app) = app();
    fallback_package(
        &app,
        "fx-fb-root",
        "\"main\": \"./main.js\", \"react-native\": \"./rn.js\", \"exports\": {\".\": {\"node\": \"./exp.js\"}}",
    );
    fallback_package(&app, "fx-fb-sub", "\"main\": \"./main.js\", \"exports\": {\".\": \"./exp.js\"}");
    fallback_package(&app, "fx-fb-null", "\"main\": \"./main.js\", \"exports\": {\".\": \"./exp.js\", \"./private/*\": null}");
    fallback_package(&app, "fx-fb-gone", "\"main\": \"./main.js\", \"exports\": {\".\": \"./gone.js\"}");
    fallback_package(&app, "fx-fb-gone2", "\"main\": \"./main.js\", \"exports\": {\".\": \"./gone.js\"}");
    fallback_package(&app, "fx-fb-nested", "\"main\": \"./main.js\", \"exports\": {\".\": \"./exp.js\"}");
    add_package(
        &app,
        "fx-fb-nested",
        &[("sub/package.json", "{\"react-native\": \"rn.js\"}"), ("sub/rn.js", "export const m = 'MARKER_FXFBNESTED_SUB_RN'\n")],
    );
    add_package(
        &app,
        "fx-fb-req",
        &[
            ("package.json", "{\"name\": \"fx-fb-req\", \"main\": \"./main.cjs\", \"exports\": {\".\": {\"import\": \"./exp.js\"}}}"),
            ("main.cjs", "exports.m = 'MARKER_FXFBREQ_MAIN'\n"),
            ("exp.js", "export const m = 'MARKER_FXFBREQ_EXP'\n"),
        ],
    );
    add_package(
        &app,
        "fx-fb-lib",
        &[
            ("package.json", "{\"name\": \"fx-fb-lib\", \"main\": \"./index.js\"}"),
            ("index.js", "let x; try { x = require('fx-fb-gone2') } catch { x = null }\nmodule.exports = x\n"),
        ],
    );
    import_route(&app, "fbroot", "fx-fb-root");
    import_route(&app, "fbsub", "fx-fb-sub/extra");
    import_route(&app, "fbnull", "fx-fb-null/private/x");
    import_route(&app, "fbgone", "fx-fb-gone");
    import_route(&app, "fbnested", "fx-fb-nested/sub");
    std::fs::write(app.join("app/fbreq.tsx"), "const { m } = require('fx-fb-req')\n\nexport default function Fb() { return m }\n").unwrap();
    std::fs::write(app.join("app/fbtry.tsx"), "import x from 'fx-fb-lib'\n\nexport default function Fb() { return String(x) }\n").unwrap();
    let wanted = [
        ("app/fbroot.tsx", "fx-fb-root", "fx-fb-root"),
        ("app/fbsub.tsx", "fx-fb-sub", "fx-fb-sub/extra"),
        ("app/fbnull.tsx", "fx-fb-null", "fx-fb-null/private/x"),
        ("app/fbgone.tsx", "fx-fb-gone", "fx-fb-gone"),
        ("app/fbreq.tsx", "fx-fb-req", "fx-fb-req"),
        ("node_modules/fx-fb-lib/index.js", "fx-fb-gone2", "fx-fb-gone2"),
    ];
    let markers = [
        "MARKER_FXFBROOT_RN",
        "MARKER_FXFBSUB_EXTRA_NATIVE",
        "MARKER_FXFBNULL_PRIVATE",
        "MARKER_FXFBGONE_MAIN",
        "MARKER_FXFBREQ_MAIN",
        "MARKER_FXFBGONE2_MAIN",
        "MARKER_FXFBNESTED_SUB_RN",
    ];
    let mut failures = Vec::new();
    for platform in [Platform::Ios, Platform::Android] {
        let name = platform.as_str();
        let out = ferrobase_testlog::private_tempdir();
        let dir = out.path().join("native");
        let output = match build_native(&app, &dir, &options(platform)).await {
            Ok(output) => output,
            Err(error) => {
                failures.push(format!("{name}: the build failed: {:#?}", error.diagnostics()));
                continue;
            }
        };
        let code = std::fs::read_to_string(dir.join("bundle.js")).unwrap();
        failures.extend(markers.iter().filter(|marker| !code.contains(**marker)).map(|marker| format!("{name}: no {marker}")));
        failures.extend(
            ["MARKER_FXFBROOT_EXP", "MARKER_FXFBSUB_EXP", "MARKER_FXFBNULL_EXP", "MARKER_FXFBREQ_EXP", "MARKER_FXFBNESTED_EXP"]
                .iter()
                .filter(|marker| code.contains(**marker))
                .map(|marker| format!("{name}: {marker}")),
        );
        let warnings = fallback_warnings(&output);
        failures.extend(fallback_warning_mismatches(&warnings, &wanted, &app).into_iter().map(|wrong| format!("{name}: {wrong}")));
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Plan nb-nb5: a library's own import of a package whose `exports` miss falls back too (Rolldown would stop the build
/// with a resolve error), with the warning on the library's file.
#[tokio::test]
async fn a_library_import_of_an_exports_miss_falls_back_on_native() {
    let (_work, app) = app();
    fallback_package(
        &app,
        "fx-fb-root3",
        "\"main\": \"./main.js\", \"react-native\": \"./rn.js\", \"exports\": {\".\": {\"node\": \"./exp.js\"}}",
    );
    add_package(
        &app,
        "fx-fb-lib2",
        &[("package.json", "{\"name\": \"fx-fb-lib2\", \"main\": \"./index.js\"}"), ("index.js", "export { m } from 'fx-fb-root3'\n")],
    );
    import_route(&app, "fblib", "fx-fb-lib2");
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    let output = build_native(&app, &dir, &options(Platform::Ios))
        .await
        .unwrap_or_else(|error| panic!("the build failed: {:#?}", error.diagnostics()));
    let code = std::fs::read_to_string(dir.join("bundle.js")).unwrap();
    assert!(code.contains("MARKER_FXFBROOT3_RN") && !code.contains("MARKER_FXFBROOT3_EXP"), "the bundle has not the main field's file");
    let wrong = fallback_warning_mismatches(
        &fallback_warnings(&output),
        &[("node_modules/fx-fb-lib2/index.js", "fx-fb-root3", "fx-fb-root3")],
        &app,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Plan nb-nb5, m1 reversal: a library's nested copy of a package has a missing `exports` target for a subpath and no
/// file for it, so Metro goes on to the app's copy and resolves it with its `exports` (metro-resolver
/// src/resolve.js:245-279, 404-407). Metro warned for the nested copy, so the import gets one `exports_fallback`
/// warning, with no path of the machine.
#[tokio::test]
async fn a_farther_copy_resolves_with_its_exports_and_warns_on_native() {
    let (_work, app) = app();
    fallback_package(&app, "fx-fb-shadow2", "\"main\": \"./main.js\", \"exports\": {\"./extra\": \"./exp.js\"}");
    add_package(
        &app,
        "fx-fb-lib5",
        &[
            ("package.json", "{\"name\": \"fx-fb-lib5\", \"main\": \"./index.js\"}"),
            ("index.js", "export { m } from 'fx-fb-shadow2/extra'\n"),
            ("node_modules/fx-fb-shadow2/package.json", "{\"name\": \"fx-fb-shadow2\", \"exports\": {\"./extra\": \"./gone.js\"}}"),
        ],
    );
    import_route(&app, "fblib5", "fx-fb-lib5");
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    let output = build_native(&app, &dir, &options(Platform::Ios))
        .await
        .unwrap_or_else(|error| panic!("the build failed: {:#?}", error.diagnostics()));
    let code = std::fs::read_to_string(dir.join("bundle.js")).unwrap();
    let plain = ["MARKER_FXFBSHADOW2_EXTRA", "MARKER_FXFBSHADOW2_EXTRA_NATIVE"];
    assert!(
        code.contains("MARKER_FXFBSHADOW2_EXP") && plain.iter().all(|marker| !code.contains(marker)),
        "the bundle has not the exports file"
    );
    let wrong = fallback_warning_mismatches(
        &fallback_warnings(&output),
        &[("node_modules/fx-fb-lib5/index.js", "fx-fb-shadow2", "fx-fb-shadow2/extra")],
        &app,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Plan nb-nb5, review m1: the warning of a file of a farther copy is judged on the first copy, where Metro warns.
/// `fx-fb-shadow3`: the first copy's closest `package.json` for `d/x` is `d/package.json` with no `exports`, so Metro
/// reads no `exports` there and gives no warning, then the app's copy resolves `./d/x` by its `exports` (probe c11).
/// `fx-fb-shadow4`: the first copy does not list `./d/x` and Metro warns; the app's copy has `d/package.json` and
/// resolves `d/x.js` with no `exports` and no second warning.
#[tokio::test]
async fn a_farther_copy_file_is_warned_as_the_first_copy_on_native() {
    let (_work, app) = app();
    fallback_package(&app, "fx-fb-shadow3", "\"main\": \"./main.js\", \"exports\": {\"./d/x\": \"./exp.js\"}");
    fallback_package(&app, "fx-fb-shadow4", "\"main\": \"./main.js\", \"exports\": {\".\": \"./exp.js\"}");
    add_package(&app, "fx-fb-shadow4", &[("d/package.json", "{}"), ("d/x.js", "export const m = 'MARKER_FXFBSHADOW4_DX'\n")]);
    add_package(
        &app,
        "fx-fb-lib6",
        &[
            ("package.json", "{\"name\": \"fx-fb-lib6\", \"main\": \"./index.js\"}"),
            (
                "index.js",
                "import { m as a } from 'fx-fb-shadow3/d/x'\nimport { m as b } from 'fx-fb-shadow4/d/x'\nexport const m = a + b\n",
            ),
            ("node_modules/fx-fb-shadow3/package.json", "{\"name\": \"fx-fb-shadow3\", \"exports\": {\".\": \"./exp.js\"}}"),
            ("node_modules/fx-fb-shadow3/d/package.json", "{}"),
            ("node_modules/fx-fb-shadow4/package.json", "{\"name\": \"fx-fb-shadow4\", \"exports\": {\".\": \"./exp.js\"}}"),
        ],
    );
    import_route(&app, "fblib6", "fx-fb-lib6");
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    let output = build_native(&app, &dir, &options(Platform::Ios))
        .await
        .unwrap_or_else(|error| panic!("the build failed: {:#?}", error.diagnostics()));
    let code = std::fs::read_to_string(dir.join("bundle.js")).unwrap();
    assert!(
        code.contains("MARKER_FXFBSHADOW3_EXP") && code.contains("MARKER_FXFBSHADOW4_DX"),
        "the bundle has not the farther copies' files"
    );
    let wrong = fallback_warning_mismatches(
        &fallback_warnings(&output),
        &[("node_modules/fx-fb-lib6/index.js", "fx-fb-shadow4", "fx-fb-shadow4/d/x")],
        &app,
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Plan nb-nb5, a guard: a package whose `exports` match is no fallback case.
#[tokio::test]
async fn an_exports_hit_does_not_fall_back() {
    let (_work, app) = app();
    fallback_package(&app, "fx-fb-hit", "\"main\": \"./main.js\", \"exports\": {\".\": {\"react-native\": \"./exp.js\"}}");
    import_route(&app, "fbhit", "fx-fb-hit");
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    let output = build_native(&app, &dir, &options(Platform::Ios))
        .await
        .unwrap_or_else(|error| panic!("the build failed: {:#?}", error.diagnostics()));
    let code = std::fs::read_to_string(dir.join("bundle.js")).unwrap();
    assert!(code.contains("MARKER_FXFBHIT_EXP") && !code.contains("MARKER_FXFBHIT_MAIN"));
    assert!(fallback_warnings(&output).is_empty(), "{:#?}", output.warnings);
}

/// Plan nb-nb5, a guard: no fallback where Metro has none, and none that fails: a package that is not there, a
/// subpath of a package with no `exports`, and a package whose `exports` miss and that has no main field and no
/// `index`. Each stays `unresolved_import` on the route, with no path of the machine.
#[tokio::test]
async fn no_fallback_where_metro_has_none() {
    let mut failures = Vec::new();
    for (specifier, package) in [("fx-fb-absent", None), ("fx-fb-plain/nothing", Some("fx-fb-plain")), ("fx-fb-bad", Some("fx-fb-bad"))] {
        let (_work, app) = app();
        match package {
            Some("fx-fb-plain") => fallback_package(&app, "fx-fb-plain", "\"main\": \"./main.js\""),
            Some(name) => add_package(
                &app,
                name,
                &[
                    ("package.json", "{\"name\": \"fx-fb-bad\", \"exports\": {\".\": {\"node\": \"./exp.js\"}}}"),
                    ("exp.js", "export const m = 'MARKER_FXFBBAD_EXP'\n"),
                ],
            ),
            None => {}
        }
        import_route(&app, "fbnone", specifier);
        let out = ferrobase_testlog::private_tempdir();
        let errors = match build_native(&app, &out.path().join("native"), &options(Platform::Ios)).await {
            Ok(_) => {
                failures.push(format!("{specifier}: the build passed"));
                continue;
            }
            Err(error) => error.diagnostics(),
        };
        let root = app.display().to_string();
        let found = errors.iter().any(|d| {
            d.code == "unresolved_import"
                && d.file.as_deref() == Some("app/fbnone.tsx")
                && d.message.contains(specifier)
                && !d.message.contains(&root)
        });
        if !found {
            failures.push(format!("{specifier}: {errors:#?}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Plan nb-nb5 (Review Focus 3): a fallback file meets the read rule as any file. The package is a link to a directory
/// out of the app, and its main field names a hidden file with no extension, which no import may load: the fallback
/// is refused with `file_refused`, as a plain import of the same file (the twin, a package with no `exports`).
#[cfg(unix)]
#[tokio::test]
async fn an_exports_fallback_to_a_refused_file_is_refused() {
    let mut failures = Vec::new();
    for exports in [true, false] {
        let (_work, app) = app();
        let outside = ferrobase_testlog::private_tempdir();
        let package = outside.path().join("fx-fb-srv");
        std::fs::create_dir_all(&package).unwrap();
        let fields = if exports { ", \"exports\": {\".\": {\"node\": \"./exp.js\"}}" } else { "" };
        std::fs::write(package.join("package.json"), format!("{{\"name\": \"fx-fb-srv\", \"main\": \"./.secret\"{fields}}}")).unwrap();
        std::fs::write(package.join(".secret"), "export const m = 'MARKER_FXFBSRV_SECRET'\n").unwrap();
        std::fs::write(package.join("exp.js"), "export const m = 'MARKER_FXFBSRV_EXP'\n").unwrap();
        std::os::unix::fs::symlink(&package, app.join("node_modules/fx-fb-srv")).unwrap();
        import_route(&app, "fbsrv", "fx-fb-srv");
        let out = ferrobase_testlog::private_tempdir();
        let errors = match build_native(&app, &out.path().join("native"), &options(Platform::Ios)).await {
            Ok(_) => {
                failures.push(format!("exports {exports}: the build passed"));
                continue;
            }
            Err(error) => error.diagnostics(),
        };
        let paths = [app.display().to_string(), outside.path().display().to_string()];
        let first = errors.first();
        if !first.is_some_and(|d| d.code == "file_refused" && paths.iter().all(|path| !d.message.contains(path))) {
            failures.push(format!("exports {exports}: {errors:#?}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Plan nb-nb5 (R5, disclosure): the warning of a library that lives outside the app (a link out of the app, as a
/// workspace whose `node_modules` is above the app has it) names its file with no path of the machine.
#[cfg(unix)]
#[tokio::test]
async fn a_fallback_warning_of_a_library_outside_the_app_has_no_path_of_the_machine() {
    let (_work, app) = app();
    fallback_package(
        &app,
        "fx-fb-root4",
        "\"main\": \"./main.js\", \"react-native\": \"./rn.js\", \"exports\": {\".\": {\"node\": \"./exp.js\"}}",
    );
    let outside = ferrobase_testlog::private_tempdir();
    let outside_root = outside.path().canonicalize().unwrap();
    let lib = outside_root.join("fx-fb-lib3");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(lib.join("package.json"), "{\"name\": \"fx-fb-lib3\", \"main\": \"./index.js\"}").unwrap();
    std::fs::write(lib.join("index.js"), "export { m } from 'fx-fb-root4'\n").unwrap();
    std::os::unix::fs::symlink(&lib, app.join("node_modules/fx-fb-lib3")).unwrap();
    import_route(&app, "fblib3", "fx-fb-lib3");
    let out = ferrobase_testlog::private_tempdir();
    let dir = out.path().join("native");
    let output = build_native(&app, &dir, &options(Platform::Ios))
        .await
        .unwrap_or_else(|error| panic!("the build failed: {:#?}", error.diagnostics()));
    let code = std::fs::read_to_string(dir.join("bundle.js")).unwrap();
    assert!(code.contains("MARKER_FXFBROOT4_RN"), "the bundle has not the main field's file");
    let warnings = fallback_warnings(&output);
    assert_eq!(warnings.len(), 1, "{warnings:#?}");
    let paths = [app.display().to_string(), outside_root.display().to_string(), outside.path().display().to_string()];
    for (file, message) in &warnings {
        let file = file.as_deref().unwrap_or_default();
        let has_path = paths.iter().any(|path| file.contains(path.as_str()) || message.contains(path.as_str()));
        assert!(!has_path && !Path::new(file).is_absolute() && file.ends_with("fx-fb-lib3/index.js"), "{file}: {message}");
    }
}

/// The example's offline queue is on SQLite on native (`sqliteQueue(open)` of `@ferrobase/client/sqlite-queue` on
/// op-sqlite): IndexedDB, the queue of the web build, is not there, and the queue would run in memory mode
/// (`queue_unavailable`). `resolve.rs` checks that the web build has none of it.
#[tokio::test]
async fn the_example_queue_is_on_sqlite_on_native() {
    let app = repo_root().join("example");
    assert!(
        app.join("node_modules/@op-engineering/op-sqlite/package.json").is_file(),
        "the example has no op-sqlite in node_modules; run `pnpm install --frozen-lockfile` in example/"
    );
    for platform in [Platform::Ios, Platform::Android] {
        let code = bundle(&app, &options(platform)).await.unwrap();
        let name = platform.as_str();
        // A message of client/src/sqlite-queue.ts, and one of op-sqlite's own JavaScript (src/functions.ts).
        assert!(code.contains("op-sqlite gave a value of type"), "{name}: the bundle has no sqliteQueue");
        assert!(code.contains("Base module not found"), "{name}: the bundle has no op-sqlite");
    }
}

/// G47: the example's native bundle has one copy of TanStack DB. The example's client imports `@tanstack/db` from the app
/// and `@tanstack/react-db` imports it from its own files: both get the file of the `import` condition, also when a
/// tsconfig alias maps `@tanstack/db` to its directory (the main fields would give its CommonJS build). The call of
/// `InvalidSourceError` ("Invalid source for live query") to its coded message is in each build of TanStack DB once;
/// its text is not, because a production build drops it.
const TANSTACK_DB_MARK: &str = "codedMessage(44,";

#[tokio::test]
async fn the_example_native_bundle_has_one_copy_of_tanstack_db() {
    let app = repo_root().join("example");
    assert!(
        app.join("node_modules/@tanstack/db/package.json").is_file(),
        "the example has no @tanstack/db in node_modules; run `pnpm install --frozen-lockfile` in example/"
    );
    for platform in [Platform::Ios, Platform::Android] {
        let code = bundle(&app, &options(platform)).await.unwrap();
        let copies = code.matches(TANSTACK_DB_MARK).count();
        assert_eq!(copies, 1, "{}: the bundle has {copies} copies of TanStack DB", platform.as_str());
    }
}

/// The native e2e fixture (`e2e-native/fixture`), with the `node_modules` of a clean install, under the lock of that
/// tree while it lives.
fn fixture() -> ferrobase_build::fixture_lock::NativeFixture {
    let app = ferrobase_build::fixture_lock::native_fixture();
    assert!(
        app.join("node_modules/react-native-gesture-handler/package.json").is_file(),
        "the native fixture has no node_modules; run `pnpm install --frozen-lockfile` in e2e-native/fixture/"
    );
    app
}

/// The fixture's tsconfig aliases `@tanstack/db` to the package directory (G47), and its page app/live.tsx imports it
/// through the alias while `@tanstack/react-db` imports it bare. The bundle of each platform has one copy of TanStack
/// DB; with the directory's `main` file for the alias it had two, and the live query of the flow `live` failed.
#[tokio::test]
async fn the_fixture_native_bundle_has_one_copy_of_tanstack_db() {
    let app = fixture();
    assert!(
        app.join("node_modules/@tanstack/react-db/package.json").is_file(),
        "the native fixture has no @tanstack/react-db; run `pnpm install --frozen-lockfile` in e2e-native/fixture/"
    );
    let tsconfig = std::fs::read_to_string(app.join("tsconfig.json")).unwrap();
    assert!(
        tsconfig.contains(r#""@tanstack/db": ["./node_modules/@tanstack/db"]"#),
        "e2e-native/fixture/tsconfig.json no longer has the G47 alias of @tanstack/db"
    );
    for platform in [Platform::Ios, Platform::Android] {
        let code = bundle(&app, &options(platform)).await.unwrap();
        assert!(code.contains("MARKER_LIVE"), "{}: the bundle has no page app/live.tsx", platform.as_str());
        let copies = code.matches(TANSTACK_DB_MARK).count();
        assert_eq!(copies, 1, "{}: the bundle has {copies} copies of TanStack DB", platform.as_str());
    }
}

/// Whether `code` still calls `codegenNativeComponent` with a component name: the call of a spec file
/// that did not get its static view config (`codegenNativeComponent("X")` or
/// `(0, codegenNativeComponent_default)("X")`).
fn has_spec_call(code: &str) -> bool {
    code.match_indices("codegenNativeComponent").any(|(at, word)| {
        let rest = code[at + word.len()..].trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$');
        let rest = rest.strip_prefix(')').unwrap_or(rest);
        rest.strip_prefix('(').is_some_and(|args| args.trim_start().starts_with(['"', '\'', '`']))
    })
}

#[test]
fn the_spec_call_check_finds_each_form() {
    assert!(has_spec_call("codegenNativeComponent(\"RCTSwitch\")"));
    assert!(has_spec_call("(0, codegenNativeComponent_default)( 'RNSScreen', {})"));
    assert!(!has_spec_call("init_codegenNativeComponent();"));
    assert!(!has_spec_call("function codegenNativeComponent(componentName, options) {"));
}

/// The hard case of a layout animation callback in compiled code: the result of the worklet factory `factory` is
/// assigned to a temporary (`t2 = function <factory>(…`), the temporary is stored in a cache slot (`$[4] = t2;`),
/// and `.withCallback(` takes the temporary by name (`.withCallback(t2)`). Gives the temporary, or what is missing.
fn callback_in_memo_temporary(code: &str, factory: &str) -> Result<String, String> {
    let at = code.find(&format!(" = function {factory}(")).ok_or("no assignment of the factory's result")?;
    let line = &code[code[..at].rfind('\n').map_or(0, |n| n + 1)..at];
    let temporary = line.trim_start().trim_start_matches("var ").trim_start_matches("let ");
    if temporary.is_empty() || !temporary.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$') {
        return Err(format!("the factory's result is assigned to `{temporary}`, not to a name"));
    }
    let stored = code.match_indices(&format!("] = {temporary};")).any(|(i, _)| {
        let slot = &code[..i];
        slot.rfind("$[").is_some_and(|open| slot[open + 2..].chars().all(|c| c.is_ascii_digit()) && open + 2 < slot.len())
    });
    if !stored {
        return Err(format!("`{temporary}` is not stored in a cache slot"));
    }
    if !code.contains(&format!(".withCallback({temporary})")) {
        return Err(format!("withCallback does not take `{temporary}`"));
    }
    Ok(temporary.to_owned())
}

/// The shape check of `fixture_bundle_builds_for_each_platform` refuses an output that keeps the factory inline,
/// a temporary that no cache slot holds, and a withCallback that does not take the temporary.
#[test]
fn the_memo_temporary_check_refuses_other_shapes() {
    let memoised = "var t2;\nif ($[3] !== onDone) {\n    t2 = function workletTsx2Factory([a, b]) {\n    }([a, b]);\n    $[3] = onDone;\n    $[4] = t2;\n} else t2 = $[4];\nt1 = FadeIn.duration(ms).withCallback(t2);\n";
    assert_eq!(callback_in_memo_temporary(memoised, "workletTsx2Factory"), Ok("t2".to_owned()));
    let inline = "if ($[0] !== ms) {\n    t1 = FadeIn.duration(ms).withCallback(function workletTsx2Factory([a, b]) {\n    }([a, b]));\n    $[2] = t1;\n}\n";
    assert!(callback_in_memo_temporary(inline, "workletTsx2Factory").is_err());
    let not_stored = memoised.replace("    $[4] = t2;\n", "");
    assert!(callback_in_memo_temporary(&not_stored, "workletTsx2Factory").is_err());
    let other_argument = memoised.replace(".withCallback(t2)", ".withCallback(t3)");
    assert!(callback_in_memo_temporary(&other_argument, "workletTsx2Factory").is_err());
}

#[tokio::test]
async fn fixture_bundle_builds_for_each_platform() {
    let app = fixture();
    // One's `prebuild` and its native bundle phases patch files in node_modules in place and keep the old
    // file as `*.vxrn.original`. The build must not depend on them: this test reads a clean install.
    let patched: Vec<_> = walkdir::WalkDir::new(app.join("node_modules"))
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".vxrn.original"))
        .map(|e| e.path().display().to_string())
        .collect();
    assert!(
        patched.is_empty(),
        "e2e-native/fixture/node_modules is not a clean install (remove it and run `pnpm install --frozen-lockfile`): {patched:?}"
    );
    let hermesc = repo_root().join("target/hermesc/hermesc");
    assert!(hermesc.is_file(), "no Hermes compiler at {}; run tools/build-hermesc.sh", hermesc.display());
    // `ferrobase.nativeAppName` of package.json must be the native app name that One's prebuild reads.
    let vite_config = std::fs::read_to_string(app.join("vite.config.ts")).unwrap();
    assert!(vite_config.contains("name: 'Fixture',"), "vite.config.ts: native.app.name is not 'Fixture'");
    for platform in [Platform::Ios, Platform::Android] {
        let name = platform.as_str();
        let work = ferrobase_testlog::private_tempdir();
        let hbc = work.path().join("hbc");
        let hermes =
            NativeOptions { minify: true, bytecode: Bytecode::Hermes(HermesCompiler { path: hermesc.clone() }), ..options(platform) };
        let output = build_native(&app, &hbc, &hermes).await.unwrap();
        assert_eq!(output.manifest.bytecode_version, Some(BYTECODE_VERSION), "{name}");
        assert_eq!(bytecode_version(&hbc.join("bundle.hbc")).unwrap(), BYTECODE_VERSION, "{name}");
        // Hermes compiled the output of React Compiler. The compiler read each script of the fixture that the
        // bundle has (all of app/ and lib/, with their subdirectories, but the web file), and so no file of node_modules.
        let report = &output.react_compiler;
        assert_eq!(report.state, "on", "{name}");
        assert!(report.compiled_files > 0 && report.failed_files == 0, "{name}: {report:?}");
        assert!(output.warnings.iter().all(|w| !w.code.starts_with("react_compiler")), "{name}: {:?}", output.warnings);
        let own = ["app", "lib"]
            .iter()
            .flat_map(|dir| walkdir::WalkDir::new(app.join(dir)))
            .map(Result::unwrap)
            .filter(|e| e.file_type().is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|f| (f.ends_with(".ts") || f.ends_with(".tsx")) && !f.contains(".web."))
            .count();
        let read = report.compiled_files + report.unchanged_files + report.already_compiled_files + report.failed_files;
        assert_eq!(read, u64::try_from(own).unwrap(), "{name}: {report:?}");

        let code = bundle(&app, &options(platform)).await.unwrap();
        // G43: RNGH's own worklets are worklets in the bundle, as the pan gesture's `changeEventCalculator`
        // (src/handlers/gestures/panGesture.ts).
        let calculator = "changeEventCalculator_reactNativeGestureHandler_panGestureTs1";
        assert!(
            [".__workletHash", "Factory("].iter().any(|after| code.contains(&format!("{calculator}{after}"))),
            "{name}: {calculator} is not a worklet: {:?}",
            factories(&code, "changeEventCalculator_")
        );
        // The worklet of app/second.tsx: the compiled component (a memo cache) passes the worklet's factory to
        // useAnimatedStyle in place, with its closure.
        let second = code.split("function Second() {").nth(1).expect("the component Second");
        let second = &second[..second.find("secondTsx1.__workletHash").expect("the worklet of Second")];
        assert!(second.contains("import_compiler_runtime") && second.contains(".c)("), "{name}: Second is not compiled: {second}");
        assert!(second.contains("useAnimatedStyle(function secondTsx1Factory("), "{name}: {second}");
        assert!(code.contains("(function secondTsx1() {\\n    const [width] = this.__closure;"), "{name}: the worklet lost its closure");
        // The two worklets of app/worklet.tsx (e2e-native/maestro/worklet.yaml), which have no hand-written
        // directive: the useAnimatedStyle callback of Box reads a shared value and a prop; the compiler moves the
        // withCallback callback of Entering into a memo temporary, and it stays a worklet with its closure.
        let worklet_screen = code.split("function Box(").nth(1).expect("the component Box");
        let worklet_screen = &worklet_screen[..worklet_screen.find("function WorkletScreen(").expect("the component WorkletScreen")];
        let (boxed, entering) = worklet_screen.split_once("function Entering(").expect("the component Entering");
        for (component, text) in [("Box", boxed), ("Entering", entering)] {
            assert!(text.contains("import_compiler_runtime") && text.contains(".c)("), "{name}: {component} is not compiled: {text}");
        }
        assert!(boxed.contains("useAnimatedStyle(function workletTsx1Factory("), "{name}: {boxed}");
        if let Err(problem) = callback_in_memo_temporary(entering, "workletTsx2Factory") {
            panic!("{name}: the withCallback worklet of Entering is not in a memo temporary ({problem}): {entering}");
        }
        // A negative control on the same output: Box passes its factory inline, so the check refuses it.
        assert!(callback_in_memo_temporary(boxed, "workletTsx1Factory").is_err(), "{name}: the shape check accepts an inline factory");
        for closure in [
            "(function workletTsx1() {\\n    const [size, scale] = this.__closure;",
            "(function workletTsx2(finished) {\\n    const [runOnJS, onDone] = this.__closure;",
        ] {
            assert!(code.contains(closure), "{name}: a worklet of app/worklet.tsx lost its closure: {closure}");
        }
        // The codegen ran on the specs of React Native, react-native-screens and gesture-handler, and no spec
        // kept its call. gesture-handler's root view is a native component on Android only.
        let gesture_spec = if platform == Platform::Ios { "RNGestureHandlerDetector" } else { "RNGestureHandlerRootView" };
        for spec in ["RCTSwitch", "RNSScreen", "RNGestureHandlerButton", gesture_spec] {
            assert!(code.contains(&format!("uiViewClassName: \"{spec}\"")), "{name}: no view config for {spec}");
        }
        assert!(!has_spec_call(&code), "{name}: a spec file kept its codegenNativeComponent call");
        // uniwind's native style module of global.css.
        assert!(code.contains("Uniwind.__reinit("), "{name}: no uniwind style module");
        // gesture-handler's `getShadowNodeFromRef` went through the build (a stale anchor fails it). Its only
        // caller in 3.5.0 runs under `__DEV__`, so a release bundle drops the function body; the guard itself
        // is checked on the installed file below.
        assert!(code.contains("init_getShadowNodeFromRef"), "{name}: gesture-handler's getShadowNodeFromRef is not in the bundle");
        assert!(code.contains("\"gesture-box\""), "{name}: the gesture screen is not in the bundle");
        // G41: the list probes of app/native-views.tsx (e2e-native/maestro/native-views.yaml).
        for probe in ["\"flatlist\"", "\"sectionlist\""] {
            assert!(code.contains(probe), "{name}: the probe {probe} is not in the bundle");
        }
        // G42 (e2e-native/maestro/safe-area.yaml): the routes of One's <Stack> and <Tabs> are in the bundle, and the
        // fixture, which does not list react-native-safe-area-context, gets One's copy and no view of the npm package.
        for marker in ["MARKER_SAFE_AREA_STACK", "MARKER_SAFE_AREA_TABS"] {
            assert!(code.contains(marker), "{name}: the route of {marker} is not in the bundle");
        }
        assert!(code.contains("OneNativeSafeAreaProvider"), "{name}: One's safe area provider is not in the bundle");
        for npm in ["RNCSafeAreaProvider", "RNCSafeAreaView"] {
            assert!(!code.contains(npm), "{name}: the bundle has {npm} of the npm package");
        }
        // G43: the pan box of the gesture screen, whose callbacks run on the UI runtime (e2e-native/maestro/gesture.yaml).
        assert!(code.contains("\"pan-box\""), "{name}: the pan box of the gesture screen is not in the bundle");
        // The binary starts the component of its module name, `native.app.name` of vite.config.ts.
        assert!(code.contains("registerComponent(\"Fixture\","), "{name}: the app is not registered as Fixture");
        // Task 19: the fixture uses `@ferrobase/client/updates`, and the core of the client module is in the bundle.
        // The root layout (4e Task 14) also gives the package routes a context of `@ferrobase/client/react`, so the sync
        // client and its `@tanstack/db` are in this bundle too. `tests/updates_only.rs` checks an app with the updates
        // module alone.
        assert!(code.contains("E_UPDATES_NOT_APPLIED"), "{name}: the client updates core is not in the bundle");
        assert!(code.contains("function createFerrobaseContext("), "{name}: the client React module is not in the bundle");
    }
    let file = app.join("node_modules/react-native-gesture-handler/src/getShadowNodeFromRef.ts");
    let source = std::fs::read_to_string(&file).unwrap();
    let patched = ferrobase_build::depfix_for_tests(true, &file.to_string_lossy(), &source)
        .unwrap()
        .expect("the installed getShadowNodeFromRef.ts gets the guard");
    assert!(patched.contains("if (internalHandle === null || internalHandle === undefined) {"));
}

/// The client's `devServerUrl()` looks up React Native's `getDevServer` only in a debug bundle: the production
/// define makes `__DEV__` false, so the branch with the `require` is gone and the bundle has no such lookup.
#[tokio::test]
async fn a_production_bundle_has_no_dev_server_lookup() {
    let app = fixture();
    for platform in [Platform::Ios, Platform::Android] {
        let name = platform.as_str();
        let code = bundle(&app, &options(platform)).await.unwrap();
        // The fixture calls `devServerUrl()` (lib/server-url.ts), so the function is in the bundle.
        assert!(code.contains("devServerUrl"), "{name}: the fixture's call of devServerUrl is not in the bundle");
        // The client reads the answer of React Native's `getDevServer` from `__ferrobase_dev_server__`, which the dev
        // shell sets. The field name `bundleLoadedFromServer` is no sign of the client's lookup: the fixture's dev lab
        // imports React Native's `symbolicateStackTrace`, which calls `getDevServer` in a production bundle too.
        assert!(!code.contains("__ferrobase_dev_server__"), "{name}: the production bundle reads the dev shell's answer");
        assert!(!code.contains("Devtools/getDevServer"), "{name}: the production bundle has the module of the dev server lookup");
    }
}

/// A route that imports `useSafeAreaInsets` from One and from `react-native-safe-area-context`, and logs whether both
/// are the same function.
const SAFE_AREA_ROUTE: &str = "import { Stack, useSafeAreaInsets as oneInsets } from 'one'
import { useSafeAreaInsets as npmInsets } from 'react-native-safe-area-context'
export default function SafeArea() {
    console.log('MARKER_SAFE_AREA', npmInsets === oneInsets)
    return <Stack />
}
";

/// The number of modules in `code` that define `useSafeAreaInsets` (the bundle renames a second one with `$`).
fn safe_area_defs(code: &str) -> usize {
    code.matches("function useSafeAreaInsets(").count() + code.matches("function useSafeAreaInsets$").count()
}

/// G42: an app that does not list `react-native-safe-area-context` gets One's own copy, as One aliases it. One's
/// autolinking leaves the npm package's native code out of the binary, so its view configs must not be in the bundle.
#[tokio::test]
async fn safe_area_unlisted_resolves_to_ones_copy() {
    let (_work, app) = app();
    std::fs::write(app.join("app/safe-area.tsx"), SAFE_AREA_ROUTE).unwrap();
    for platform in [Platform::Ios, Platform::Android] {
        let name = platform.as_str();
        let code = bundle(&app, &options(platform)).await.unwrap();
        assert!(code.contains("MARKER_SAFE_AREA"), "{name}: the route is not in the bundle");
        assert!(code.contains("OneNativeSafeAreaProvider"), "{name}: One's safe area provider is not in the bundle");
        for npm in ["RNCSafeAreaProvider", "RNCSafeAreaView"] {
            assert!(!code.contains(npm), "{name}: the bundle has {npm} of the npm package");
        }
        assert_eq!(safe_area_defs(&code), 1, "{name}: the number of modules that define useSafeAreaInsets");
    }
}

/// R1: an app that lists `react-native-safe-area-context` keeps the npm copy, as One does.
#[tokio::test]
async fn safe_area_listed_keeps_the_npm_copy() {
    let (_work, app) = app();
    std::fs::write(app.join("app/safe-area.tsx"), SAFE_AREA_ROUTE).unwrap();
    let file = app.join("package.json");
    let mut package: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    package["dependencies"]["react-native-safe-area-context"] = serde_json::Value::from("5.11.1");
    std::fs::write(&file, serde_json::to_string_pretty(&package).unwrap()).unwrap();
    for platform in [Platform::Ios, Platform::Android] {
        let name = platform.as_str();
        let code = bundle(&app, &options(platform)).await.unwrap();
        assert!(code.contains("MARKER_SAFE_AREA"), "{name}: the route is not in the bundle");
        assert!(code.contains("RNCSafeAreaProvider"), "{name}: the bundle has no RNCSafeAreaProvider of the npm package");
        assert_eq!(safe_area_defs(&code), 2, "{name}: the npm copy and One's copy each define useSafeAreaInsets");
    }
}
