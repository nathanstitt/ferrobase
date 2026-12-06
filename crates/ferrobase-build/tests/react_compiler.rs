//! React Compiler in the web build: the setting (option, `package.json` key, React version), the files that
//! the step compiles, its place before Rolldown's TypeScript and JSX transform, and the report.
use std::path::{Path, PathBuf};

use ferrobase_build::{BuildOptions, ReactCompiler, build_web};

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

#[tokio::test]
async fn the_lab_page_is_compiled_and_the_report_counts_it() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fixture_app("fixture-react-compiler", &app);
    let output = build_web(&app, &root.path().join("out"), &plain()).await.unwrap();
    let report = &output.react_compiler;
    assert_eq!(report.state, "on");
    assert_eq!(report.compiler.as_deref(), Some("oxc_react_compiler 0.143.0"));
    // _layout, index, memo are compiled; render-log has no component.
    assert_eq!((report.compiled_files, report.unchanged_files, report.failed_files), (3, 1, 0), "{report:?}");
    assert_eq!(report.opted_out_functions, 1, "OptedOut has 'use no memo': {report:?}");
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(output.warnings.iter().all(|w| !w.code.starts_with("react_compiler")), "{:?}", output.warnings);
    let code = scripts(&root.path().join("out"));
    assert!(code.contains("react/compiler-runtime") || code.contains("compiler-runtime.js"), "the runtime module is not in the bundle");
}

#[tokio::test]
async fn the_violation_is_reported_with_its_place_and_is_no_warning() {
    let root = tempfile::tempdir().unwrap();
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
    let root = tempfile::tempdir().unwrap();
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
    let root = tempfile::tempdir().unwrap();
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
    let root = tempfile::tempdir().unwrap();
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
    let root = tempfile::tempdir().unwrap();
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
    let root = tempfile::tempdir().unwrap();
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
    let root = tempfile::tempdir().unwrap();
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
    let root = tempfile::tempdir().unwrap();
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
    let root = tempfile::tempdir().unwrap();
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

/// Nested JSX that overflows a 2 MiB thread in the compiler (261 levels in a debug build, see the compiler
/// crate's `tests/stack.rs`): the step compiles it on a thread with its own stack, and the build goes on.
#[tokio::test]
async fn deeply_nested_jsx_is_compiled_on_the_steps_own_stack() {
    const DEPTH: usize = 400;
    let root = tempfile::tempdir().unwrap();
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
/// `enum`) is in `skipped` with the reason `NO_REASON`.
#[tokio::test]
async fn an_already_compiled_file_and_a_silent_skip_are_in_the_report() {
    let root = tempfile::tempdir().unwrap();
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
        "import { Text } from 'react-native'\n\nexport default function Tones() {\n    enum Tone {\n        Plain = 'MARKER_TONE',\n    }\n    return <Text>{Tone.Plain}</Text>\n}\n",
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
