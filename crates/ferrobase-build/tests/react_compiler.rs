//! React Compiler in the web build: the setting (option, `package.json` key, React version), the files that
//! the step compiles, its place before Rolldown's TypeScript and JSX transform, and the report.
use std::path::{Path, PathBuf};

use ferrobase_build::{BuildOptions, Bytecode, Cancel, NativeOptions, Platform, ReactCompiler, SourceMaps, build_native, build_web};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn write(root: &Path, name: &str, bytes: impl AsRef<[u8]>) {
    let file = root.join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, bytes).unwrap();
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

/// The example's `node_modules`, which the fixtures use.
fn example_modules() -> PathBuf {
    let modules = repo().join("example/node_modules");
    assert!(modules.join("react/package.json").is_file(), "run pnpm install --frozen-lockfile in example/");
    modules
}

/// A copy of the fixture `name` at `to`, with the example's `node_modules`.
fn fixture_app(name: &str, to: &Path) {
    let modules = example_modules();
    copy_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(name), to);
    std::os::unix::fs::symlink(modules, to.join("node_modules")).unwrap();
}

/// A small app with a stand-in `one` package, at `root`, with `files`.
fn tiny_app(root: &Path, files: &[(&str, &str)]) {
    write(root, "package.json", "{\"name\": \"tiny\"}");
    write(root, "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(root, "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    for (name, text) in files {
        write(root, name, text);
    }
}

/// The text of every `.js` file of the output.
fn scripts(out: &Path) -> String {
    let mut text = String::new();
    for entry in walkdir::WalkDir::new(out.join("assets")).sort_by_file_name() {
        let entry = entry.unwrap();
        if entry.path().extension().is_some_and(|e| e == "js") {
            text.push_str(&std::fs::read_to_string(entry.path()).unwrap());
        }
    }
    assert!(!text.is_empty(), "the output has no script");
    text
}

fn plain() -> BuildOptions {
    BuildOptions { minify: false, ..Default::default() }
}

/// The options of `tests/native.rs`: plain JavaScript, no minify.
fn native_options(platform: Platform, react_compiler: ReactCompiler) -> NativeOptions {
    NativeOptions {
        platform,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: None,
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler,
        cache: None,
        watch: ferrobase_build::CompileWatch::default(),
        known_bytecode: Vec::new(),
        schema_version: None,
    }
}

#[tokio::test]
async fn the_lab_page_is_compiled_and_the_report_counts_it() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let output = build_web(&app, &root.path().join("out"), &plain()).await.unwrap();
    let report = &output.react_compiler;
    assert_eq!(report.state, "on");
    assert_eq!(report.compiler.as_deref(), Some("oxc_react_compiler 0.158.0"));
    // _layout, index, memo are compiled; render-log has no component.
    assert_eq!((report.compiled_files, report.unchanged_files, report.failed_files), (3, 1, 0), "{report:?}");
    assert_eq!(report.opted_out_functions, 1, "OptedOut has 'use no memo': {report:?}");
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(output.warnings.iter().all(|w| !w.code.starts_with("react_compiler")), "{:?}", output.warnings);
    let code = scripts(&root.path().join("out"));
    // The runtime's own text: the bundle has no `// <path>` line at a module (final review of 4e, I3).
    assert!(code.contains("useMemoCache(size)"), "the runtime module is not in the bundle");
}

/// The watch of the build has each file while the compiler reads it, and reports a compile that reaches its
/// threshold, once for each file: with a threshold of zero, each file that the compiler read, in the web build and in
/// the native build. After the build no file runs.
#[tokio::test]
async fn a_slow_compile_is_reported_once_for_each_file_and_no_file_runs_after_the_build() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let read = ["app/_layout.tsx", "app/index.tsx", "app/memo.tsx", "lib/render-log.ts"];

    let watch = ferrobase_build::CompileWatch::slow_after(std::time::Duration::ZERO);
    let options = BuildOptions { watch: watch.clone(), ..plain() };
    let output = build_web(&app, &root.path().join("out"), &options).await.unwrap();
    assert_eq!(output.react_compiler.compiled_files + output.react_compiler.unchanged_files, 4);
    assert_eq!(watch.slow(), read);
    assert!(watch.running().is_empty(), "{:?}", watch.running());

    let watch = ferrobase_build::CompileWatch::slow_after(std::time::Duration::ZERO);
    let options = NativeOptions { watch: watch.clone(), ..native_options(Platform::Ios, ReactCompiler::FromApp) };
    build_native(&app, &root.path().join("native"), &options).await.unwrap();
    assert_eq!(watch.slow(), read);
    assert!(watch.running().is_empty(), "{:?}", watch.running());

    // The default threshold is the product's.
    assert_eq!(BuildOptions::default().watch.threshold(), ferrobase_build::SLOW_COMPILE);
    assert_eq!(ferrobase_build::SLOW_COMPILE, std::time::Duration::from_secs(10));
}

/// The lab page of the browser and device tests (e2e/react-compiler.spec.ts, e2e-native/maestro/memo.yaml) is
/// the file that the tests of this crate build. Its counter module is equal in the example app; in the native
/// fixture only `said` is different (it writes to the app log).
#[test]
fn the_lab_page_is_one_file_in_three_places() {
    let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-react-compiler");
    let fixture = std::fs::read(fixture_dir.join("app/memo.tsx")).unwrap();
    assert!(!fixture.is_empty());
    for copy in ["example/app/memo.tsx", "e2e-native/fixture/app/memo.tsx"] {
        assert_eq!(std::fs::read(repo().join(copy)).unwrap(), fixture, "{copy} differs from the fixture's memo.tsx");
    }
    let log = std::fs::read_to_string(fixture_dir.join("lib/render-log.ts")).unwrap();
    assert_eq!(std::fs::read_to_string(repo().join("example/lib/render-log.ts")).unwrap(), log, "example/lib/render-log.ts differs");
    let counters = &log[..log.find("export function said").unwrap()];
    let native = std::fs::read_to_string(repo().join("e2e-native/fixture/lib/render-log.ts")).unwrap();
    assert!(native.contains(counters), "the counters of e2e-native/fixture/lib/render-log.ts differ from the fixture's");
}

#[tokio::test]
async fn the_violation_is_reported_with_its_place_and_is_no_warning() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let output = build_web(&app, &root.path().join("out"), &plain()).await.unwrap();
    let source = std::fs::read_to_string(app.join("app/memo.tsx")).unwrap();
    let violator = u32::try_from(source.lines().position(|l| l.starts_with("function Violator")).unwrap()).unwrap() + 1;
    let skipped = &output.react_compiler.skipped;
    assert_eq!(output.react_compiler.skipped_functions, 1, "{skipped:?}");
    assert_eq!(skipped[0].file, "app/memo.tsx");
    assert!((violator..=violator + 2).contains(&skipped[0].line), "line {} is not in Violator (line {violator})", skipped[0].line);
    assert_eq!(skipped[0].name.as_deref(), Some("Violator"));
    assert!(!skipped[0].diagnostics.is_empty() && skipped[0].reason == skipped[0].diagnostics[0].reason, "{skipped:?}");
    assert!(output.warnings.iter().all(|w| w.code != "react_compiler_failed"));
    // The JSON form: camelCase names, paths relative to the app.
    let json = serde_json::to_value(&output.react_compiler).unwrap();
    assert_eq!(json["skipped"][0]["file"], "app/memo.tsx");
    assert_eq!(json["skippedFunctions"], 1);
    assert_eq!(json["compiledFiles"], 3);
}

#[tokio::test]
async fn off_by_the_option_and_off_by_the_key_give_one_output_and_another_id() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let on = build_web(&app, &root.path().join("on"), &plain()).await.unwrap();
    let option = BuildOptions { react_compiler: ReactCompiler::Off, ..plain() };
    let by_option = build_web(&app, &root.path().join("off1"), &option).await.unwrap();
    std::fs::write(app.join("package.json"), r#"{"name": "fixture-react-compiler", "ferrobase": {"reactCompiler": false}}"#).unwrap();
    let by_key = build_web(&app, &root.path().join("off2"), &plain()).await.unwrap();
    assert_eq!(on.react_compiler.state, "on");
    assert_eq!(by_option.react_compiler.state, "off (option)");
    assert_eq!(by_key.react_compiler.state, "off (package.json)");
    assert_eq!((by_option.react_compiler.compiled_files, by_key.react_compiler.compiled_files), (0, 0));
    assert_eq!(by_option.manifest.files, by_key.manifest.files, "the two ways to turn it off give other bytes");
    assert_eq!(by_option.manifest.build_id, by_key.manifest.build_id);
    assert_ne!(on.manifest.build_id, by_option.manifest.build_id);
    assert!(!scripts(&root.path().join("off1")).contains("compiler-runtime"));
}

#[tokio::test]
async fn the_id_changes_with_the_option_when_no_file_changes() {
    // An app in which the compiler changes no file: the output bytes are equal, and the ids are not.
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    for file in ["app/_layout.tsx", "app/index.tsx", "app/memo.tsx"] {
        let text = std::fs::read_to_string(app.join(file)).unwrap();
        std::fs::write(app.join(file), format!("'use no memo'\n{text}")).unwrap();
    }
    let on = build_web(&app, &root.path().join("on"), &plain()).await.unwrap();
    let off = build_web(&app, &root.path().join("off"), &BuildOptions { react_compiler: ReactCompiler::Off, ..plain() }).await.unwrap();
    assert_eq!((on.react_compiler.state.as_str(), on.react_compiler.compiled_files), ("on", 0));
    assert_eq!(on.react_compiler.unchanged_files, 4, "the step ran on each file: {:?}", on.react_compiler);
    assert_eq!(on.manifest.files, off.manifest.files);
    assert_ne!(on.manifest.build_id, off.manifest.build_id);
}

#[tokio::test]
async fn a_key_of_a_wrong_form_is_an_error() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    std::fs::write(app.join("package.json"), r#"{"ferrobase": {"reactCompiler": "no"}}"#).unwrap();
    let error = build_web(&app, &root.path().join("out"), &plain()).await.unwrap_err();
    assert_eq!(error.code(), "react_compiler_config");
    assert!(error.to_string().contains("ferrobase.reactCompiler must be true or false"), "{error}");
    assert!(!root.path().join("out").exists(), "the build wrote before it refused");
    for (text, expected) in [("{\"ferrobase\": 3}", "ferrobase must be an object"), ("{", "not valid JSON")] {
        std::fs::write(app.join("package.json"), text).unwrap();
        let error = build_web(&app, &root.path().join("out"), &plain()).await.unwrap_err();
        assert_eq!(error.code(), "react_compiler_config", "{text}");
        assert!(error.to_string().contains(expected), "{text}: {error}");
    }
}

#[tokio::test]
async fn a_syntax_error_is_rolldowns_error() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    std::fs::write(app.join("app/index.tsx"), "export default function Home() {\n    return <View>\n}\n").unwrap();
    let error = build_web(&app, &root.path().join("out"), &plain()).await.unwrap_err();
    let all = error.diagnostics();
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].file.as_deref(), Some("app/index.tsx"));
    assert!(!all[0].code.starts_with("react_compiler"), "{all:?}");
}

const PAGE: &str = "export default function Page() { return 'MARKER_PAGE' }\n";

#[tokio::test]
async fn an_app_without_react_builds_with_the_step_off() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    tiny_app(&app, &[("app/index.tsx", PAGE)]);
    let output = build_web(&app, &root.path().join("out"), &plain()).await.unwrap();
    assert_eq!(output.react_compiler.state, "off (no react)");
    assert_eq!(output.react_compiler.compiled_files, 0);
    let code = scripts(&root.path().join("out"));
    assert!(code.contains("MARKER_PAGE") && !code.contains("compiler-runtime"));
}

#[tokio::test]
async fn react_18_is_an_error_that_names_the_version() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    tiny_app(&app, &[("app/index.tsx", PAGE), ("node_modules/react/package.json", r#"{"name": "react", "version": "18.3.1"}"#)]);
    let out = root.path().join("out");
    let error = build_web(&app, &out, &plain()).await.unwrap_err();
    assert_eq!(error.code(), "react_compiler_react_version");
    let message = error.to_string();
    for part in ["18.3.1", "reactCompiler", "--no-react-compiler"] {
        assert!(message.contains(part), "{part} is not in: {message}");
    }
    assert!(!out.exists(), "the build wrote before it refused");
    let output = build_web(&app, &out, &BuildOptions { react_compiler: ReactCompiler::Off, ..plain() }).await.unwrap();
    assert_eq!(output.react_compiler.state, "off (option)");
}

/// A package that the app links from a directory outside it (`packages/widgets` and
/// `node_modules/fixture-widgets` lead to it, as in a workspace) is compiled; a file of `node_modules` is not.
#[tokio::test]
async fn a_linked_package_is_compiled_and_a_dependency_is_not() {
    let root = ferrobase_testlog::private_tempdir();
    let root_path = root.path().canonicalize().unwrap();
    let app = root_path.join("app");
    let modules = example_modules();
    copy_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-react-compiler"), &app);
    // The app's node_modules: the example's packages, and the link to the workspace package.
    std::fs::create_dir_all(app.join("node_modules")).unwrap();
    for entry in std::fs::read_dir(&modules).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), app.join("node_modules").join(entry.file_name())).unwrap();
    }
    let widgets = root_path.join("outside/widgets");
    write(&widgets, "package.json", r#"{"name": "fixture-widgets", "type": "module", "main": "index.tsx"}"#);
    write(
        &widgets,
        "index.tsx",
        "import { Text } from 'react-native'\n\nexport function Widget({ label }: { label: string }) {\n    const text = `${label} MARKER_LINKED_PACKAGE`\n    return <Text>{text}</Text>\n}\n",
    );
    // The workspace's own node_modules, from which the package's imports resolve.
    std::os::unix::fs::symlink(&modules, root_path.join("node_modules")).unwrap();
    std::fs::create_dir_all(app.join("packages")).unwrap();
    std::os::unix::fs::symlink(&widgets, app.join("packages/widgets")).unwrap();
    std::os::unix::fs::symlink(&widgets, app.join("node_modules/fixture-widgets")).unwrap();
    write(
        &app,
        "app/index.tsx",
        "import { Widget } from 'fixture-widgets'\n\nexport default function Home() {\n    return <Widget label=\"home\" />\n}\n",
    );
    let output = build_web(&app, &root_path.join("out"), &plain()).await.unwrap();
    assert_eq!(output.react_compiler.compiled_files, 4, "{:?}", output.react_compiler);
    assert!(scripts(&root_path.join("out")).contains("MARKER_LINKED_PACKAGE"));
    let dependency = app.join("node_modules/react-native-web/dist/exports/Text/index.js");
    assert!(dependency.is_file(), "{} is missing", dependency.display());
    let wants = |id: &Path| ferrobase_build::react_compiler_wants_for_tests(&app, &id.display().to_string()).unwrap();
    assert!(wants(&app.join("packages/widgets/index.tsx")), "the package file through its link");
    assert!(wants(&widgets.join("index.tsx")), "the package file at its canonical path");
    assert!(!wants(&dependency), "a file of node_modules");
    assert!(!wants(&dependency.canonicalize().unwrap()), "a file of node_modules at its canonical path");
}

/// The step runs on the source as the app wrote it, before Rolldown's TypeScript and JSX transform, and
/// Rolldown still reads the compiled module as TypeScript. `Home` calls no hook: the compiler finds it as a
/// component only by its JSX, so after the JSX transform it would be unchanged. The interface, the enum and
/// the `as const` stay outside the component, and are a syntax error if Rolldown read the module as plain
/// JavaScript.
#[tokio::test]
async fn the_compiler_reads_the_source_before_the_typescript_and_jsx_transform() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let source = "import { Text } from 'react-native'\n\ninterface Props {\n    label?: string\n}\n\nenum Tone {\n    Plain = 'MARKER_TONE',\n}\n\nconst fallback = 'MARKER_ORDER' as const\n\nexport default function Home(props: Props) {\n    const text: string = `${props.label ?? fallback} ${Tone.Plain}`\n    return <Text>{text}</Text>\n}\n";
    write(&app, "app/index.tsx", source);
    let output = build_web(&app, &root.path().join("out"), &plain()).await.unwrap();
    let report = &output.react_compiler;
    assert_eq!((report.compiled_files, report.unchanged_files, report.failed_files), (3, 1, 0), "{report:?}");
    let code = scripts(&root.path().join("out"));
    assert!(code.contains("MARKER_ORDER") && code.contains("MARKER_TONE"));
    assert!(!code.contains("interface Props"), "TypeScript is in the output");
}

/// Nested JSX that overflows a 2 MiB thread in the compiler (255 levels in a debug build, see the compiler
/// crate's `tests/stack.rs`): the step compiles it on a thread with its own stack, and the build goes on.
#[tokio::test]
async fn deeply_nested_jsx_is_compiled_on_the_steps_own_stack() {
    const DEPTH: usize = 400;
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let deep = format!(
        "import {{ View }} from 'react-native'\n\nexport default function Deep() {{\n    return {}MARKER_DEEP{}\n}}\n",
        "<View>".repeat(DEPTH),
        "</View>".repeat(DEPTH)
    );
    write(&app, "app/deep.tsx", &deep);
    let output = build_web(&app, &root.path().join("out"), &plain()).await.unwrap();
    let report = &output.react_compiler;
    // _layout, index, memo and deep are compiled.
    assert_eq!((report.compiled_files, report.unchanged_files, report.failed_files), (4, 1, 0), "{report:?}");
    assert!(scripts(&root.path().join("out")).contains("MARKER_DEEP"));
}

/// A file that already imports the memo cache function is counted as already compiled, not as unchanged, and
/// none of its functions is in the report. A function that the port skips with no diagnostic (an inline
/// `enum` in an inner block) is in `skipped` with the reason `NO_REASON`.
#[tokio::test]
async fn an_already_compiled_file_and_a_silent_skip_are_in_the_report() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    write(
        &app,
        "app/precompiled.tsx",
        "import { c as _c } from 'react/compiler-runtime'\nimport { Text } from 'react-native'\n\nexport default function Precompiled() {\n    const $ = _c(1)\n    let t0\n    if ($[0] === Symbol.for('react.memo_cache_sentinel')) {\n        t0 = <Text>MARKER_PRECOMPILED</Text>\n        $[0] = t0\n    } else {\n        t0 = $[0]\n    }\n    const renders = { current: 0 }\n    renders.current += 1\n    return t0\n}\n",
    );
    write(
        &app,
        "app/tones.tsx",
        "import { Text } from 'react-native'\n\nexport default function Tones({ plain }: { plain: boolean }) {\n    if (plain) {\n        enum Tone {\n            Plain = 'MARKER_TONE',\n        }\n        return <Text>{Tone.Plain}</Text>\n    }\n    return null\n}\n",
    );
    let output = build_web(&app, &root.path().join("out"), &plain()).await.unwrap();
    let report = &output.react_compiler;
    // _layout, index, memo are compiled; render-log and tones are unchanged; precompiled is already compiled.
    assert_eq!(
        (report.compiled_files, report.unchanged_files, report.already_compiled_files, report.failed_files),
        (3, 2, 1, 0),
        "{report:?}"
    );
    assert!(report.skipped.iter().all(|s| s.file != "app/precompiled.tsx"), "{report:?}");
    let tones: Vec<_> = report.skipped.iter().filter(|s| s.file == "app/tones.tsx").collect();
    assert_eq!(tones.len(), 1, "{report:?}");
    assert_eq!((tones[0].name.as_deref(), tones[0].reason.as_str()), (Some("Tones"), ferrobase_react_compiler::NO_REASON));
    assert_eq!(serde_json::to_value(report).unwrap()["alreadyCompiledFiles"], 1);
    let code = scripts(&root.path().join("out"));
    assert!(code.contains("MARKER_PRECOMPILED") && code.contains("MARKER_TONE"));
}

/// A `.js` component with JSX, as React Native apps write it, and a page (a route is a `.ts` or `.tsx` file)
/// that shows it.
fn js_component_app(app: &Path) {
    fixture_app("fixture-react-compiler", app);
    write(
        app,
        "lib/js-label.js",
        "import { Text } from 'react-native'\n\nexport default function JsLabel({ label }) {\n    return <Text>{label} MARKER_JS_LABEL</Text>\n}\n",
    );
    write(
        app,
        "app/js-host.tsx",
        "import JsLabel from '../lib/js-label'\n\nexport default function JsHost() {\n    return <JsLabel label=\"x\" />\n}\n",
    );
}

/// The text of the module-level function `name` in the output (no minify): from its declaration to the first line
/// that starts with `}`.
fn function_text<'a>(code: &'a str, name: &str) -> &'a str {
    let start = code.find(&format!("function {name}(")).unwrap_or_else(|| panic!("no function {name} in the output"));
    let rest = &code[start..];
    let end = rest.find("\n}").unwrap_or_else(|| panic!("no end of the function {name}: {rest}"));
    &rest[..end]
}

/// The web build reads `.js` with JSX, as the native build does: the compiler compiles the component and Rolldown
/// transforms its JSX.
#[tokio::test]
async fn a_js_file_with_jsx_is_compiled_in_the_web_build() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    js_component_app(&app);
    let output = build_web(&app, &root.path().join("out"), &plain()).await.unwrap();
    let report = &output.react_compiler;
    // _layout, index, memo, js-host and js-label are compiled.
    assert_eq!((report.compiled_files, report.unchanged_files, report.failed_files), (5, 1, 0), "{report:?}");
    assert!(report.skipped.iter().all(|s| s.file != "lib/js-label.js"), "{report:?}");
    assert!(output.warnings.iter().all(|w| !w.code.starts_with("react_compiler")), "{:?}", output.warnings);
    let code = scripts(&root.path().join("out"));
    let label = function_text(&code, "JsLabel");
    // The compiler's cache (`c` of the runtime, a block that depends on `label`) and Rolldown's JSX call are in the
    // component; no JSX element is left.
    assert!(label.contains("import_compiler_runtime.c)(2)") && label.contains("if ($[0] !== label)"), "{label}");
    assert!(label.contains("import_jsx_runtime.jsxs)(Text") && label.contains("MARKER_JS_LABEL") && !label.contains("<Text"), "{label}");

    // A `.js` file with no JSX is compiled on the web: a hook.
    write(
        &app,
        "lib/js-label.js",
        "import { useState } from 'react'\n\nexport function useLabel(label) {\n    const [shown] = useState(label)\n    return { shown }\n}\nexport default function JsLabel() { return null }\n",
    );
    let output = build_web(&app, &root.path().join("out"), &plain()).await.unwrap();
    let report = &output.react_compiler;
    // _layout, index, memo, js-host and js-label are compiled.
    assert_eq!((report.compiled_files, report.unchanged_files, report.failed_files), (5, 1, 0), "{report:?}");
}

/// JSX in a `.mjs` or a `.cjs` file is the bundler's `syntax_error` at its place in the source, in both builds: these
/// files are JavaScript with no JSX.
#[tokio::test]
async fn jsx_in_an_mjs_or_cjs_file_is_a_syntax_error_at_its_place_in_both_builds() {
    let module =
        "import { Text } from 'react-native'\n\nexport default function JsLabel({ label }) {\n    return <Text>{label}</Text>\n}\n";
    let common =
        "const { Text } = require('react-native')\n\nmodule.exports = function JsLabel({ label }) {\n    return <Text>{label}</Text>\n}\n";
    for (ext, source) in [("mjs", module), ("cjs", common)] {
        let root = ferrobase_testlog::private_tempdir();
        let app = root.path().join("app");
        js_component_app(&app);
        std::fs::remove_file(app.join("lib/js-label.js")).unwrap();
        write(&app, &format!("lib/js-label.{ext}"), source);
        write(
            &app,
            "app/js-host.tsx",
            format!(
                "import JsLabel from '../lib/js-label.{ext}'\n\nexport default function JsHost() {{\n    return <JsLabel label=\"x\" />\n}}\n"
            ),
        );
        let file = format!("lib/js-label.{ext}");
        let expected = [("syntax_error", Some(file.as_str()), Some(4), Some(12))];

        let Err(ferrobase_build::BuildError::Web(errors)) = build_web(&app, &root.path().join("out"), &plain()).await else {
            panic!("{ext}: the web build read JSX")
        };
        let places: Vec<_> = errors.iter().map(|e| (e.code.as_str(), e.file.as_deref(), e.line, e.column)).collect();
        assert_eq!(places, expected, "{ext} web");

        let native = build_native(&app, &root.path().join("native"), &native_options(Platform::Android, ReactCompiler::FromApp)).await;
        let Err(ferrobase_build::BuildError::Native(errors)) = native else { panic!("{ext}: the native build read JSX") };
        let places: Vec<_> = errors.iter().map(|e| (e.code.as_str(), e.file.as_deref(), e.line, e.column)).collect();
        assert_eq!(places, expected, "{ext} native");
    }
}

// The native build.

#[tokio::test]
async fn a_js_file_with_jsx_is_compiled_in_the_native_build() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    js_component_app(&app);
    let output = build_native(&app, &root.path().join("out"), &native_options(Platform::Android, ReactCompiler::FromApp)).await.unwrap();
    let report = &output.react_compiler;
    assert_eq!((report.compiled_files, report.unchanged_files, report.failed_files), (5, 1, 0), "{report:?}");
    assert!(output.warnings.iter().all(|w| !w.code.starts_with("react_compiler")), "{:?}", output.warnings);
    assert!(std::fs::read_to_string(root.path().join("out/bundle.js")).unwrap().contains("MARKER_JS_LABEL"));
}

#[tokio::test]
async fn the_native_bundle_is_compiled_for_each_platform_and_the_id_follows_the_option() {
    for platform in [Platform::Ios, Platform::Android] {
        let root = ferrobase_testlog::private_tempdir();
        let app = root.path().join("app");
        fixture_app("fixture-react-compiler", &app);
        let on = build_native(&app, &root.path().join("on"), &native_options(platform, ReactCompiler::FromApp)).await.unwrap();
        let off = build_native(&app, &root.path().join("off"), &native_options(platform, ReactCompiler::Off)).await.unwrap();
        assert_eq!((on.react_compiler.state.as_str(), on.react_compiler.compiled_files), ("on", 3), "{platform}");
        assert_eq!(on.react_compiler.skipped_functions, 1);
        assert_eq!(off.react_compiler.state, "off (option)");
        assert_ne!(on.manifest.bundle_id, off.manifest.bundle_id);
        // The native chunk has no module comments: the runtime module is the CommonJS wrapper of
        // `react/compiler-runtime.js`, `require_compiler_runtime`.
        let bundle = std::fs::read_to_string(root.path().join("on/bundle.js")).unwrap();
        let plain = std::fs::read_to_string(root.path().join("off/bundle.js")).unwrap();
        assert_eq!(
            bundle.matches("var require_compiler_runtime = ").count(),
            1,
            "{platform}: the runtime module is not in the bundle once"
        );
        assert!(!plain.contains("require_compiler_runtime"), "{platform}");
        assert_one_react(&bundle, &plain, platform);
    }
}

/// The runtime module reads React's internals from the bundle's one React: there is one React module, the runtime
/// calls it before it gives `c` (a CommonJS module runs at its first `require`, so React's internals are ready
/// first), and the compiler adds exactly one more reader of the internals (the runtime) to the bundle with the step
/// off.
fn assert_one_react(on: &str, off: &str, platform: Platform) {
    const INTERNALS: &str = "__CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE";
    for bundle in [on, off] {
        assert_eq!(bundle.matches("var require_react = ").count(), 1, "{platform}: not one React module");
    }
    assert_eq!(on.matches(INTERNALS).count(), off.matches(INTERNALS).count() + 1, "{platform}: another copy of React");
    let runtime = on.split("var require_react_compiler_runtime_production = ").nth(1).expect("the runtime's production module");
    let body = &runtime[..runtime.find("\n    });").expect("the end of the module")];
    assert!(body.contains(&format!("require_react().{INTERNALS}")), "{platform}: the runtime does not read the bundle's React: {body}");
}

#[tokio::test]
async fn the_native_report_is_the_web_report() {
    // One compiler, one file set: the same counts and the same skipped functions on the three targets.
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let web = build_web(&app, &root.path().join("web"), &plain()).await.unwrap().react_compiler;
    let ios =
        build_native(&app, &root.path().join("ios"), &native_options(Platform::Ios, ReactCompiler::FromApp)).await.unwrap().react_compiler;
    assert_eq!(web, ios);
}

/// The key of `package.json` turns the native step off too, and an app in which the compiler changes no file
/// still gets another native bundle id with the step on: the id hashes the compiler's state.
#[tokio::test]
async fn the_key_turns_the_native_step_off_and_the_id_follows_the_state() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    for file in ["app/_layout.tsx", "app/index.tsx", "app/memo.tsx"] {
        let text = std::fs::read_to_string(app.join(file)).unwrap();
        std::fs::write(app.join(file), format!("'use no memo'\n{text}")).unwrap();
    }
    let options = native_options(Platform::Android, ReactCompiler::FromApp);
    let on = build_native(&app, &root.path().join("on"), &options).await.unwrap();
    assert_eq!((on.react_compiler.state.as_str(), on.react_compiler.compiled_files, on.react_compiler.unchanged_files), ("on", 0, 4));
    std::fs::write(app.join("package.json"), r#"{"name": "fixture-react-compiler", "ferrobase": {"reactCompiler": false}}"#).unwrap();
    let off = build_native(&app, &root.path().join("off"), &options).await.unwrap();
    assert_eq!(off.react_compiler.state, "off (package.json)");
    let bundle = |dir: &str| std::fs::read_to_string(root.path().join(dir).join("bundle.js")).unwrap();
    assert_eq!(bundle("on"), bundle("off"), "the compiler changed no file, so the bytes are equal");
    assert_ne!(on.manifest.bundle_id, off.manifest.bundle_id);
}

/// The fingerprint describes the native code only: the step and its key do not change it.
#[tokio::test]
async fn the_fingerprint_does_not_change_with_the_step() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    // The iOS value of a binary reads the groups that its pod links (`native_link_set`).
    std::fs::create_dir_all(app.join("ios")).unwrap();
    std::fs::write(app.join("ios/one-link-set.json"), r#"{"groups": [], "frameworks": []}"#).unwrap();
    let version = ferrobase_build::BYTECODE_VERSION;
    let platforms = [Platform::Ios, Platform::Android];
    let on: Vec<_> = platforms.iter().map(|&platform| ferrobase_build::fingerprint(&app, platform, version).unwrap()).collect();
    let built = build_native(&app, &root.path().join("on"), &native_options(Platform::Ios, ReactCompiler::FromApp)).await.unwrap();
    assert!(built.react_compiler.compiled_files > 0, "{:?}", built.react_compiler);
    std::fs::write(app.join("package.json"), r#"{"name": "fixture-react-compiler", "ferrobase": {"reactCompiler": false}}"#).unwrap();
    let off: Vec<_> = platforms.iter().map(|&platform| ferrobase_build::fingerprint(&app, platform, version).unwrap()).collect();
    assert_eq!(on, off);
    assert_ne!(on[0], on[1], "the two platforms must have two fingerprints, or the test compares one value");
}

/// A platform file (`x.ios.tsx`, `x.android.tsx`, `x.native.tsx`) is compiled in the build of its platform, and the
/// report names it by its own file name. Each file has a component that the compiler skips (it writes a ref in
/// render), so the report names the file; the other file of the pair is not read.
#[tokio::test]
async fn a_platform_file_is_compiled_on_its_platform_and_the_report_names_it() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let component = |name: &str, label: &str| {
        format!(
            "import {{ useRef }} from 'react'\nimport {{ Text }} from 'react-native'\nexport function {name}({{ n }}: {{ n: number }}) {{\n    const text = `{label} ${{n}}`\n    return <Text>{{text}}</Text>\n}}\nexport function {name}Bad() {{\n    const renders = useRef(0)\n    renders.current += 1\n    return <Text>{{renders.current}}</Text>\n}}\n"
        )
    };
    write(&app, "app/x.ios.tsx", component("X", "label-of-ios"));
    write(&app, "app/x.android.tsx", component("X", "label-of-android"));
    // The build requires the plain file next to a platform file (the web's file).
    write(&app, "app/x.tsx", component("X", "label-of-web"));
    write(&app, "app/y.native.tsx", component("Y", "label-of-native"));
    write(&app, "app/y.tsx", component("Y", "label-of-web"));
    write(
        &app,
        "app/index.tsx",
        "import { View } from 'react-native'\nimport { X, XBad } from './x'\nimport { Y, YBad } from './y'\nexport default function Home() {\n    return (\n        <View>\n            <X n={1} />\n            <XBad />\n            <Y n={2} />\n            <YBad />\n        </View>\n    )\n}\n",
    );
    for (platform, dir, own, other) in [(Platform::Ios, "ios", "ios", "android"), (Platform::Android, "android", "android", "ios")] {
        let built = build_native(&app, &root.path().join(dir), &native_options(platform, ReactCompiler::FromApp)).await.unwrap();
        let report = &built.react_compiler;
        let mut files: Vec<_> = report.skipped.iter().map(|s| s.file.as_str()).filter(|f| *f != "app/memo.tsx").collect();
        files.sort_unstable();
        assert_eq!(files, [format!("app/x.{own}.tsx").as_str(), "app/y.native.tsx"], "{dir}: {report:?}");
        let bundle = std::fs::read_to_string(root.path().join(dir).join("bundle.js")).unwrap();
        assert!(bundle.contains(&format!("label-of-{own}")) && bundle.contains("label-of-native"), "{dir}");
        assert!(!bundle.contains(&format!("label-of-{other}")) && !bundle.contains("label-of-web"), "{dir}");
        // The compiled component of each platform file: its label is in a memo block.
        assert!(bundle.contains("$[0] !== n"), "{dir}: the platform files are not compiled");
    }
}

/// In the native build, as on the web: a package that the app links from outside through `packages/` is compiled;
/// a dependency in `node_modules` and a package that only `node_modules` links (a workspace package that is not one
/// of the app's packages) are not.
#[tokio::test]
async fn the_native_step_reads_app_and_package_source_only() {
    let root = ferrobase_testlog::private_tempdir();
    let root_path = root.path().canonicalize().unwrap();
    let app = root_path.join("app");
    let modules = example_modules();
    copy_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-react-compiler"), &app);
    std::fs::create_dir_all(app.join("node_modules")).unwrap();
    for entry in std::fs::read_dir(&modules).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), app.join("node_modules").join(entry.file_name())).unwrap();
    }
    std::os::unix::fs::symlink(&modules, root_path.join("node_modules")).unwrap();
    let component = |name: &str, marker: &str| {
        format!(
            "import {{ Text }} from 'react-native'\n\nexport function {name}({{ label }}: {{ label: string }}) {{\n    const text = `${{label}} {marker}`\n    return <Text>{{text}}</Text>\n}}\n"
        )
    };
    let widgets = root_path.join("outside/widgets");
    write(&widgets, "package.json", r#"{"name": "fixture-widgets", "type": "module", "main": "index.tsx"}"#);
    write(&widgets, "index.tsx", component("Widget", "MARKER_PACKAGE"));
    let linked = root_path.join("outside/linked");
    write(&linked, "package.json", r#"{"name": "fixture-linked", "type": "module", "main": "index.tsx"}"#);
    write(&linked, "index.tsx", component("Linked", "MARKER_LINKED_ONLY"));
    let dependency = app.join("node_modules/fixture-dependency");
    write(&dependency, "package.json", r#"{"name": "fixture-dependency", "type": "module", "main": "index.tsx"}"#);
    write(&dependency, "index.tsx", component("Dependency", "MARKER_DEPENDENCY"));
    std::fs::create_dir_all(app.join("packages")).unwrap();
    std::os::unix::fs::symlink(&widgets, app.join("packages/widgets")).unwrap();
    std::os::unix::fs::symlink(&widgets, app.join("node_modules/fixture-widgets")).unwrap();
    std::os::unix::fs::symlink(&linked, app.join("node_modules/fixture-linked")).unwrap();
    write(
        &app,
        "app/index.tsx",
        "import { Widget } from 'fixture-widgets'\nimport { Linked } from 'fixture-linked'\nimport { Dependency } from 'fixture-dependency'\n\nexport default function Home() {\n    'use no memo'\n    return (\n        <>\n            <Widget label=\"a\" />\n            <Linked label=\"b\" />\n            <Dependency label=\"c\" />\n        </>\n    )\n}\n",
    );
    let output = build_native(&app, &root_path.join("out"), &native_options(Platform::Ios, ReactCompiler::FromApp)).await.unwrap();
    let report = &output.react_compiler;
    // Compiled: _layout, memo, the package; unchanged: index ('use no memo') and render-log. Not read: the
    // dependency and the package that only node_modules links.
    assert_eq!((report.compiled_files, report.unchanged_files, report.failed_files), (3, 2, 0), "{report:?}");
    let bundle = std::fs::read_to_string(root_path.join("out/bundle.js")).unwrap();
    for marker in ["MARKER_PACKAGE", "MARKER_LINKED_ONLY", "MARKER_DEPENDENCY"] {
        assert!(bundle.contains(marker), "{marker} is not in the bundle");
    }
}

// Source maps.

fn map_of(out: &Path, name: &str) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(out.join(format!("{name}.map"))).unwrap()).unwrap()
}

fn sources_of(map: &serde_json::Value) -> Vec<String> {
    map["sources"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect()
}

/// The line and the column (bytes), from 0, of the byte `offset` of `text`.
fn position(text: &str, offset: usize) -> (u32, u32) {
    let line = text[..offset].matches('\n').count();
    let column = offset - text[..offset].rfind('\n').map_or(0, |n| n + 1);
    (u32::try_from(line).unwrap(), u32::try_from(column).unwrap())
}

/// The source and the source line (from 1) that the map gives for the first place of `marker` in the chunk that
/// holds it.
fn source_line_of(out: &Path, marker: &str) -> (String, u32) {
    let chunk = walkdir::WalkDir::new(out.join("assets"))
        .sort_by_file_name()
        .into_iter()
        .filter_map(Result::ok)
        .find(|e| e.path().extension().is_some_and(|x| x == "js") && std::fs::read_to_string(e.path()).unwrap().contains(marker))
        .unwrap_or_else(|| panic!("no chunk holds {marker}"));
    let code = std::fs::read_to_string(chunk.path()).unwrap();
    let (line, column) = position(&code, code.find(marker).unwrap());
    let map_text = std::fs::read_to_string(format!("{}.map", chunk.path().display())).unwrap();
    let map = oxc_sourcemap::SourceMap::from_json_string(&map_text).unwrap();
    let table = map.generate_lookup_table();
    let token = map.lookup_token(&table, line, column).unwrap_or_else(|| panic!("no token at {marker}"));
    let source = token.get_source_id().unwrap_or_else(|| panic!("the token at {marker} has no source"));
    (map.get_source(source).unwrap().to_string(), token.get_src_line() + 1)
}

fn line_in(source: &str, marker: &str) -> u32 {
    u32::try_from(source.lines().position(|l| l.contains(marker)).unwrap()).unwrap() + 1
}

/// The minified web build with maps: code of a compiled file maps to the file that the developer wrote, outside a
/// component, inside a memo block of a compiled component and inside a function that the compiler left as it is.
#[tokio::test]
async fn the_map_of_a_compiled_file_points_at_the_source() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let out = root.path().join("out");
    let options = BuildOptions { minify: true, source_maps: SourceMaps::Served, ..Default::default() };
    let output = build_web(&app, &out, &options).await.unwrap();
    assert_eq!(output.react_compiler.compiled_files, 3, "the files must be compiled, or this test proves nothing");
    let index = std::fs::read_to_string(app.join("app/index.tsx")).unwrap();
    let memo = std::fs::read_to_string(app.join("app/memo.tsx")).unwrap();
    // Outside a component: the compiler only prints this line again.
    assert_eq!(
        source_line_of(&out, "lab-marker-outside-a-component"),
        ("app/index.tsx".to_string(), line_in(&index, "lab-marker-outside-a-component"))
    );
    // Inside a memo block of a compiled component.
    assert_eq!(source_line_of(&out, "compiled-fixed"), ("app/memo.tsx".to_string(), line_in(&memo, "\"compiled-fixed\"")));
    // Inside a function that the compiler left as it is.
    assert_eq!(source_line_of(&out, "violator-fixed"), ("app/memo.tsx".to_string(), line_in(&memo, "\"violator-fixed\"")));
    // The map holds the source that the developer wrote, not the compiler's output.
    let mut found = 0;
    for name in output.manifest.files.keys().filter(|name| name.ends_with(".js.map")) {
        let map = map_of(&out, &name[..name.len() - 4]);
        for (at, source) in sources_of(&map).iter().enumerate() {
            if source == "app/memo.tsx" {
                assert_eq!(map["sourcesContent"][at].as_str().unwrap(), memo);
                found += 1;
            }
        }
    }
    assert!(found > 0, "no map names app/memo.tsx");
}

// Flow.

/// Only a `@flow` or `@noflow` pragma in the comments before the first code keeps a file from the compiler, and
/// the report counts those files, on the web and in the native build. The text `@flow` elsewhere (a string, a
/// comment after code) does not.
#[tokio::test]
async fn a_flow_pragma_keeps_a_file_from_the_compiler_and_the_report_counts_it() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let component = |name: &str| {
        format!(
            "import {{ useState }} from 'react'\nimport {{ Text }} from 'react-native'\n\nexport default function {name}() {{\n    const [n] = useState(0)\n    return <Text>{{`{name} ${{n}}`}}</Text>\n}}\n"
        )
    };
    write(&app, "app/flow.tsx", format!("/**\n * A licence.\n */\n// @flow strict\n{}", component("Flow")));
    write(&app, "app/noflow.tsx", format!("/* @noflow */\n{}", component("NoFlow")));
    write(
        &app,
        "app/text.tsx",
        format!("// See the docs of @flowtype.\n{}\nexport const note = 'a @flow file'\n// @flow\n", component("Text2")),
    );
    let web = build_web(&app, &root.path().join("web"), &plain()).await.unwrap().react_compiler;
    // The fixture's 3 compiled files and `app/text.tsx`; `lib/render-log.ts` is unchanged.
    assert_eq!((web.compiled_files, web.unchanged_files, web.flow_files), (4, 1, 2), "{web:?}");
    let ios =
        build_native(&app, &root.path().join("ios"), &native_options(Platform::Ios, ReactCompiler::FromApp)).await.unwrap().react_compiler;
    assert_eq!(web, ios);
}

/// On native, a module that the build reads as Flow (the Flow strip's own test: a `.js` file with `@flow` in its
/// text) does not go to the compiler, and the report counts it: a `'use strict'` before the pragma, and Flow types
/// with the text `@flow` after code, give no `react_compiler_failed` warning.
#[tokio::test]
async fn a_module_that_the_native_build_reads_as_flow_is_not_compiled_and_is_counted() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    write(
        &app,
        "lib/strict-flow.js",
        "'use strict'\n// @flow\nimport { useState } from 'react'\n\nexport function useStrictCount(start: number): number {\n    const [n] = useState(start)\n    return n\n}\n",
    );
    write(
        &app,
        "lib/late-flow.js",
        "import { useState } from 'react'\n\n// Types as in @flow files.\nexport function useLate(start: string): string {\n    const [text] = useState(start)\n    return text\n}\n",
    );
    write(
        &app,
        "app/flowy.tsx",
        "import { Text } from 'react-native'\nimport { useStrictCount } from '../lib/strict-flow'\nimport { useLate } from '../lib/late-flow'\n\nexport default function Flowy() {\n    return <Text>{`${useStrictCount(1)} ${useLate('a')}`}</Text>\n}\n",
    );
    for platform in [Platform::Ios, Platform::Android] {
        let output =
            build_native(&app, &root.path().join(platform.as_str()), &native_options(platform, ReactCompiler::FromApp)).await.unwrap();
        let failed: Vec<_> = output.warnings.iter().filter(|w| w.code == "react_compiler_failed").collect();
        assert!(failed.is_empty(), "{platform}: {failed:?}");
        let report = &output.react_compiler;
        // The fixture's 3 compiled files and `app/flowy.tsx`; `lib/render-log.ts` is unchanged; the two Flow modules.
        assert_eq!((report.compiled_files, report.unchanged_files, report.failed_files, report.flow_files), (4, 1, 0, 2), "{report:?}");
    }
}

// The React of a package.

/// The text of the stand-in React 18 that [`app_with_widgets`] gives the package: it is in an output only when the
/// build bundles that copy.
const OWN_REACT_MARK: &str = "own-react-18-copy";

/// The fixture app at `<root>/app` with a package `fixture-widgets` that it imports. `outside`: the package directory is
/// `<root>/outside/widgets`, and the app links it (`packages/widgets` and `node_modules/fixture-widgets`); else it is the
/// real directory `packages/widgets` of the app. `own_react`: the package has its own `node_modules/react` (React 18,
/// with no `react/compiler-runtime`), as a dev dependency.
fn app_with_widgets(root: &Path, outside: bool, own_react: bool) -> PathBuf {
    let app = root.join("app");
    let modules = example_modules();
    copy_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-react-compiler"), &app);
    std::fs::create_dir_all(app.join("node_modules")).unwrap();
    for entry in std::fs::read_dir(&modules).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), app.join("node_modules").join(entry.file_name())).unwrap();
    }
    let widgets = if outside { root.join("outside/widgets") } else { app.join("packages/widgets") };
    write(&widgets, "package.json", r#"{"name": "fixture-widgets", "type": "module", "main": "index.tsx"}"#);
    write(
        &widgets,
        "index.tsx",
        "import { useState } from 'react'\nimport { Text } from 'react-native'\n\nexport function Widget({ label }: { label: string }) {\n    const [n] = useState(0)\n    return <Text>{`${label} ${n}`}</Text>\n}\n",
    );
    if own_react {
        write(&widgets, "node_modules/react/package.json", r#"{"name": "react", "version": "18.3.1", "main": "index.js"}"#);
        write(
            &widgets,
            "node_modules/react/index.js",
            format!("exports.mark = '{OWN_REACT_MARK}'\nexports.useState = function (v) {{ return [v, function () {{}}] }}\n"),
        );
    }
    if outside {
        std::fs::create_dir_all(app.join("packages")).unwrap();
        std::os::unix::fs::symlink(&widgets, app.join("packages/widgets")).unwrap();
    }
    std::os::unix::fs::symlink(&widgets, app.join("node_modules/fixture-widgets")).unwrap();
    write(
        &app,
        "app/index.tsx",
        "import { Widget } from 'fixture-widgets'\n\nexport default function Home() {\n    return <Widget label=\"home\" />\n}\n",
    );
    app
}

/// A package that the app links from outside, with its own `node_modules/react` (React 18, a dev dependency). Since
/// Task 14 of plan 4e, a file outside the app resolves `react` and `react/compiler-runtime` from the app
/// (`sources::one_copy_origin`), so the compiled file imports the app's copy: the build passes with one React, and the
/// package's copy is not in the output.
#[tokio::test]
async fn a_package_outside_the_app_with_its_own_react_uses_the_apps() {
    let root = ferrobase_testlog::private_tempdir();
    let root_path = root.path().canonicalize().unwrap();
    let app = app_with_widgets(&root_path, true, true);
    let web = build_web(&app, &root_path.join("web"), &plain()).await.unwrap();
    assert!(web.react_compiler.compiled_files > 0, "{:?}", web.react_compiler);
    assert!(!scripts(&root_path.join("web")).contains(OWN_REACT_MARK));
    build_native(&app, &root_path.join("ios"), &native_options(Platform::Ios, ReactCompiler::FromApp)).await.unwrap();
}

/// The twin: a package directory inside the app with its own `node_modules/react` (React 18). The compiled file
/// imports `react/compiler-runtime`, which resolves from the package's directory to another copy of React. The build
/// refuses it with an error that names the package and the two copies.
#[tokio::test]
async fn a_package_inside_the_app_with_its_own_react_is_an_error_that_names_it() {
    let root = ferrobase_testlog::private_tempdir();
    let root_path = root.path().canonicalize().unwrap();
    let app = app_with_widgets(&root_path, false, true);
    let check = |error: ferrobase_build::BuildError| {
        assert_eq!(error.code(), "react_compiler_other_react", "{error}");
        let message = error.to_string();
        for part in ["packages/widgets/index.tsx", "18.3.1", "19.3.0", "one copy of React"] {
            assert!(message.contains(part), "{part} is not in: {message}");
        }
    };
    check(build_web(&app, &root_path.join("web"), &plain()).await.unwrap_err());
    check(build_native(&app, &root_path.join("ios"), &native_options(Platform::Ios, ReactCompiler::FromApp)).await.unwrap_err());
    // With the compiler off, nothing imports the runtime, but the package's own `import 'react'` still gives the build a
    // second copy of React: the backstop of the one-copy rule (final review of 4e, I1) names both copies.
    let off = BuildOptions { react_compiler: ReactCompiler::Off, ..plain() };
    let error = build_web(&app, &root_path.join("off"), &off).await.unwrap_err();
    assert_eq!(error.code(), "client_package_two_copies", "{error}");
    let message = error.to_string();
    for part in ["node_modules/react and packages/widgets/node_modules/react", "packages/widgets/index.tsx"] {
        assert!(message.contains(part), "{part} is not in: {message}");
    }
}

/// The twin (Task 15 of plan 4e): a package outside the app with no React of its own (an operator package, or a sibling
/// repository with no `node_modules`). Its import of `react/compiler-runtime` resolves from the app, as each bare React
/// import of a file outside the app does (`sources::one_copy_origin`), so the build has one copy of React and passes.
#[tokio::test]
async fn a_package_outside_the_app_with_no_react_uses_the_apps() {
    let root = ferrobase_testlog::private_tempdir();
    let root_path = root.path().canonicalize().unwrap();
    let app = app_with_widgets(&root_path, true, false);
    let web = build_web(&app, &root_path.join("web"), &plain()).await.unwrap();
    assert!(web.react_compiler.compiled_files > 0, "{:?}", web.react_compiler);
    build_native(&app, &root_path.join("ios"), &native_options(Platform::Ios, ReactCompiler::FromApp)).await.unwrap();
}

/// The compiler's source map of a file with a BOM counts the BOM as one column of the first line, and nothing else
/// moves. That is the column in the map's source content: the build step puts the source with its BOM there
/// (`module_map`), and Oxc's offsets count the BOM. (The report's places do not count it: they
/// are for an editor.)
#[test]
fn a_bom_is_one_column_of_the_first_line_in_the_compilers_map() {
    use ferrobase_react_compiler::{Input, Options, Outcome, Outlining, compile};
    let text =
        "export function A({ x }: { x: number }) { const y = x * 2; return <p>{y}</p> }\nexport function B() {\n    return <p>b</p>\n}\n";
    let places = |source: &str| {
        let options = Options { jsx_in_js: false, outlining: Outlining::On };
        let Outcome::Compiled { map: Some(map), .. } = compile(&Input { name: "app/a.tsx", source, map: true, options }) else {
            panic!("not compiled")
        };
        let map = oxc_sourcemap::SourceMap::from_json_string(&map).unwrap();
        let mut places: Vec<_> =
            map.get_tokens().filter(|t| t.get_source_id().is_some()).map(|t| (t.get_src_line(), t.get_src_col())).collect();
        places.sort_unstable();
        places
    };
    let plain = places(text);
    assert!(plain.iter().any(|(line, column)| *line == 0 && *column > 0), "the test needs a place on the first line: {plain:?}");
    let shifted: Vec<_> = plain.iter().map(|&(line, column)| (line, if line == 0 { column + 1 } else { column })).collect();
    assert_eq!(places(&format!("\u{feff}{text}")), shifted);
}
