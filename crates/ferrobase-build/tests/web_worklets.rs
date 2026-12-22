//! The Reanimated worklets transform in the web build (gap G52): the same gate and the same version source as the
//! native build, the web option of the plugin (no init data), the `'worklet'` directives before React Compiler, and
//! the `web_transform` error.
use std::path::{Path, PathBuf};

use ferrobase_build::{BuildError, BuildOptions, ReactCompiler, build_web};

use crate::worklets;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn write(root: &Path, name: &str, text: &str) {
    let file = root.join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// A small app at `root` with a stand-in `one` package, the example's `react` (so React Compiler is on when the build
/// asks for it), and `files`.
fn app(root: &Path, files: &[(&str, &str)]) {
    write(root, "package.json", "{\"name\": \"tiny\"}");
    write(root, "node_modules/one/package.json", "{\"name\": \"one\", \"main\": \"index.js\"}");
    write(root, "node_modules/one/index.js", "export function createApp() {}\nexport function registerPreloadedRoute() {}\n");
    let react = repo().join("example/node_modules/react");
    assert!(react.join("package.json").is_file(), "run pnpm install --frozen-lockfile in example/");
    std::os::unix::fs::symlink(react, root.join("node_modules/react")).unwrap();
    for (name, text) in files {
        write(root, name, text);
    }
}

/// The worklets package with the version `0.13.0`: a version after the compat path of 0.4 to 0.8.
const WORKLETS: (&str, &str) = (
    "node_modules/react-native-worklets/package.json",
    "{\"name\": \"react-native-worklets\", \"version\": \"0.13.0\", \"main\": \"index.js\"}",
);
const WORKLETS_INDEX: (&str, &str) = ("node_modules/react-native-worklets/index.js", "export {}\n");

/// A stand-in for Reanimated: its hooks with no worklet of their own.
const REANIMATED: (&str, &str) = (
    "node_modules/react-native-reanimated/package.json",
    "{\"name\": \"react-native-reanimated\", \"version\": \"4.1.0\", \"main\": \"index.js\"}",
);
const REANIMATED_INDEX: (&str, &str) = (
    "node_modules/react-native-reanimated/index.js",
    "export function useSharedValue(value) { return { value } }\nexport function useAnimatedStyle(updater) { return updater() }\n\
export const FadeIn = { withCallback(callback) { return callback } }\n",
);

/// A route that calls `useAnimatedStyle` with no dependency array.
const ROUTE: &str = "import { useAnimatedStyle, useSharedValue } from 'react-native-reanimated'\n\n\
export default function Page() {\n\
    const sv = useSharedValue(0)\n\
    const style = useAnimatedStyle(() => ({ width: sv.value, height: 'MARKER_ROUTE' }))\n\
    return <div style={style} />\n\
}\n";

fn options(react_compiler: ReactCompiler) -> BuildOptions {
    BuildOptions { minify: false, react_compiler, ..Default::default() }
}

/// The text of the output's `.js` file that holds `marker`.
fn chunk_with(out: &Path, marker: &str) -> String {
    let mut found = Vec::new();
    for entry in walkdir::WalkDir::new(out.join("assets")).sort_by_file_name() {
        let entry = entry.unwrap();
        if entry.path().extension().is_some_and(|e| e == "js") {
            let text = std::fs::read_to_string(entry.path()).unwrap();
            if text.contains(marker) {
                found.push(text);
            }
        }
    }
    assert_eq!(found.len(), 1, "{marker} is not in exactly one script of the output");
    found.remove(0)
}

/// The chunk has one worklet whose closure names `name`, its hash, and no init data (the web option of the plugin).
fn assert_web_worklet(chunk: &str, name: &str) {
    let found = worklets::check(chunk);
    assert!(found.problems.is_empty(), "{:?}\n{chunk}", found.problems);
    assert!(chunk.contains("__closure"), "no __closure:\n{chunk}");
    assert!(chunk.contains("__workletHash"), "no __workletHash:\n{chunk}");
    assert!(found.closures.iter().any(|closure| closure.iter().any(|n| n == name)), "no closure names {name}: {found:?}\n{chunk}");
    assert!(!chunk.contains("__initData"), "the web bundle has the init data:\n{chunk}");
}

#[tokio::test]
async fn a_route_with_a_worklet_and_no_dependency_array_gets_its_closure() {
    let root = ferrobase_testlog::private_tempdir();
    let app_dir = root.path().join("app");
    app(&app_dir, &[("app/index.tsx", ROUTE), REANIMATED, REANIMATED_INDEX, WORKLETS, WORKLETS_INDEX]);
    let out = root.path().join("out");
    build_web(&app_dir, &out, &options(ReactCompiler::Off)).await.unwrap();
    assert_web_worklet(&chunk_with(&out, "MARKER_ROUTE"), "sv");
}

#[tokio::test]
async fn a_package_that_ships_built_files_gets_the_closure_of_its_worklet() {
    let root = ferrobase_testlog::private_tempdir();
    let app_dir = root.path().join("app");
    let route = "import { useDrag } from 'drag-kit'\n\nexport default function Page() { return <div style={useDrag()} /> }\n";
    app(
        &app_dir,
        &[
            ("app/index.tsx", route),
            ("node_modules/drag-kit/package.json", "{\"name\": \"drag-kit\", \"version\": \"1.0.0\", \"main\": \"lib/module/index.js\"}"),
            (
                "node_modules/drag-kit/lib/module/index.js",
                "import { useAnimatedStyle, useSharedValue } from 'react-native-reanimated'\n\
export function useDrag() {\n\
  const offset = useSharedValue(0)\n\
  return useAnimatedStyle(() => ({ left: offset.value, top: 'MARKER_PACKAGE' }))\n\
}\n",
            ),
            REANIMATED,
            REANIMATED_INDEX,
            WORKLETS,
            WORKLETS_INDEX,
        ],
    );
    let out = root.path().join("out");
    build_web(&app_dir, &out, &options(ReactCompiler::Off)).await.unwrap();
    assert_web_worklet(&chunk_with(&out, "MARKER_PACKAGE"), "offset");
}

/// With React Compiler on, the updater keeps its closure, and a layout-animation callback that reads no value of the
/// component stays a worklet: the web build keeps outlining on, so the compiler moves the callback to a module-level
/// `_temp`, which the worklets transform does not follow in a `withCallback` argument; the `'worklet'` directive that
/// the build writes before the compiler keeps it a worklet.
#[tokio::test]
async fn a_compiled_component_keeps_its_worklets() {
    let root = ferrobase_testlog::private_tempdir();
    let app_dir = root.path().join("app");
    let route = "import { FadeIn, useAnimatedStyle, useSharedValue } from 'react-native-reanimated'\n\n\
export default function Page() {\n\
    const sv = useSharedValue(0)\n\
    const style = useAnimatedStyle(() => ({ width: sv.value, height: 'MARKER_ROUTE' }))\n\
    const entering = FadeIn.withCallback((finished) => {\n\
        console.log('MARKER_CALLBACK', finished)\n\
    })\n\
    return <div style={style} data-entering={entering} />\n\
}\n";
    app(&app_dir, &[("app/index.tsx", route), REANIMATED, REANIMATED_INDEX, WORKLETS, WORKLETS_INDEX]);
    let out = root.path().join("out");
    let output = build_web(&app_dir, &out, &options(ReactCompiler::FromApp)).await.unwrap();
    assert_eq!(output.react_compiler.state, "on");
    assert_eq!(output.react_compiler.compiled_files, 1, "{:?}", output.react_compiler);
    let chunk = chunk_with(&out, "MARKER_ROUTE");
    assert!(chunk.contains("compiler-runtime"), "the route is not compiled:\n{chunk}");
    assert!(chunk.contains("FadeIn.withCallback(_temp)"), "the compiler did not move the callback:\n{chunk}");
    let found = worklets::check(&chunk);
    assert_eq!(found.worklets, 2, "the updater and the callback are worklets:\n{chunk}");
    assert!(found.closures.iter().any(|closure| closure == &["sv"]), "{found:?}\n{chunk}");
    // The factory of the callback, which reads no outer name, takes no closure argument.
    let problems: Vec<&String> = found.problems.iter().filter(|p| p.as_str() != "a factory call has no closure array").collect();
    assert!(problems.is_empty(), "{problems:?}\n{chunk}");
    assert!(!chunk.contains("__initData"), "{chunk}");
}

#[tokio::test]
async fn an_app_without_the_worklets_package_gets_no_worklets_transform() {
    let root = ferrobase_testlog::private_tempdir();
    let app_dir = root.path().join("app");
    let route = ROUTE.replace("'react-native-reanimated'", "'../lib/animated'");
    let stub = "export function useSharedValue(value: number) { return { value } }\n\
export function useAnimatedStyle<T>(updater: () => T): T { return updater() }\n";
    app(&app_dir, &[("app/index.tsx", &route), ("lib/animated.ts", stub)]);
    let out = root.path().join("out");
    build_web(&app_dir, &out, &options(ReactCompiler::Off)).await.unwrap();
    let chunk = chunk_with(&out, "MARKER_ROUTE");
    assert!(!chunk.contains("__workletHash") && !chunk.contains("__closure"), "{chunk}");
}

#[tokio::test]
async fn reanimated_without_the_worklets_package_fails_the_build() {
    let root = ferrobase_testlog::private_tempdir();
    let app_dir = root.path().join("app");
    app(&app_dir, &[("app/index.tsx", ROUTE), REANIMATED, REANIMATED_INDEX]);
    let error = build_web(&app_dir, &root.path().join("out"), &options(ReactCompiler::Off)).await.unwrap_err();
    assert_eq!(error.code(), "web_transform", "{error}");
    let BuildError::WebTransform { step, file, reason } = &error else { panic!("{error:?}") };
    assert_eq!((*step, file.as_str()), ("worklets", "node_modules/react-native-reanimated/index.js"), "{error}");
    assert!(reason.contains("react-native-worklets"), "{reason}");
}

/// A module that the gate takes and SWC cannot read (types in a `.js` file, which the web build reads as JavaScript)
/// fails the build: the web build has no Flow strip, and the transform is never skipped.
#[tokio::test]
async fn a_module_that_the_transform_cannot_read_fails_the_build() {
    let work = ferrobase_testlog::private_tempdir();
    let route = "import { twice } from '../lib/typed'\n\nexport default function Page() { return <div>{twice(1)}</div> }\n";
    let typed = "export function twice(x: number) {\n  'worklet'\n  return x * 2\n}\n";
    for (name, react_compiler) in [("off", ReactCompiler::Off), ("on", ReactCompiler::FromApp)] {
        let root = work.path().join(name);
        let app_dir = root.join("app");
        app(&app_dir, &[("app/index.tsx", route), ("lib/typed.js", typed), WORKLETS, WORKLETS_INDEX]);
        let error = build_web(&app_dir, &root.join("out"), &options(react_compiler)).await.unwrap_err();
        assert_eq!(error.code(), "web_transform", "{error}");
        let BuildError::WebTransform { step, file, .. } = &error else { panic!("{error:?}") };
        assert!(["worklets", "worklet-directives"].contains(step), "{error}");
        assert_eq!(file, "lib/typed.js", "{error}");
        assert!(error.to_string().starts_with("lib/typed.js: the web step "), "{error}");
    }
}
