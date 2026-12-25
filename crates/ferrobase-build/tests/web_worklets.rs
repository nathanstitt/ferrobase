//! The Reanimated worklets transform in the web build (gap G52): the same gate and the same version source as the
//! native build, the web option of the plugin (no init data), the `'worklet'` directives before React Compiler, and
//! the `web_transform` error.
use std::path::{Path, PathBuf};

use ferrobase_build::dev::{DevOptions, DevWeb, LazyChunk};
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
    // The factory of the callback, which reads no outer name, takes no closure: an empty closure.
    let mut closures = found.closures.clone();
    closures.sort();
    assert_eq!(closures, [Vec::<String>::new(), vec!["sv".to_string()]], "{found:?}\n{chunk}");
    assert!(found.problems.is_empty(), "{:?}\n{chunk}", found.problems);
    assert!(!chunk.contains("__initData"), "{chunk}");
}

/// A package file with Flow types, no `@flow` comment and a worklet gets the Flow strip, then the worklets transform,
/// as on native.
#[tokio::test]
async fn a_flow_package_with_a_worklet_gets_the_strip_then_the_worklets_pass() {
    let root = ferrobase_testlog::private_tempdir();
    let app_dir = root.path().join("app");
    let route = "import { pkgWorklet } from 'flow-worklets'\n\nexport default function Page() { return <div>{pkgWorklet(1)}</div> }\n";
    app(
        &app_dir,
        &[
            ("app/index.tsx", route),
            ("node_modules/flow-worklets/package.json", "{\"name\": \"flow-worklets\", \"version\": \"1.0.0\", \"main\": \"index.js\"}"),
            (
                "node_modules/flow-worklets/index.js",
                "export function pkgWorklet(x: number) {\n  'worklet';\n  return 'MARKER_PKG_WORKLET' + x;\n}\n",
            ),
            WORKLETS,
            WORKLETS_INDEX,
        ],
    );
    let out = root.path().join("out");
    build_web(&app_dir, &out, &options(ReactCompiler::Off)).await.unwrap();
    let chunk = chunk_with(&out, "MARKER_PKG_WORKLET");
    assert!(!chunk.contains("x: number"), "{chunk}");
    let found = worklets::check(&chunk);
    assert_eq!(found.worklets, 1, "{chunk}");
    assert!(found.problems.is_empty(), "{:?}\n{chunk}", found.problems);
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

/// A module of app source that the gate takes and SWC cannot read (types in a `.js` file with no `@flow` comment, which
/// the web build reads as JavaScript) fails the build: app source gets the Flow strip only with the comment, and the
/// transform is never skipped.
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

/// A copy of `tests/fixture-react-compiler` (React Compiler is on) with the route `app/anim.tsx` = `route`, a
/// `node_modules` of links to the example's packages, and the fake Reanimated and worklets packages: the temporary
/// directory and the app root (canonical).
fn dev_app(route: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().join("app");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-react-compiler");
    for entry in walkdir::WalkDir::new(&fixture).into_iter().filter_entry(|e| e.file_name() != "node_modules") {
        let entry = entry.unwrap();
        let target = root.join(entry.path().strip_prefix(&fixture).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
    let modules = root.join("node_modules");
    std::fs::create_dir_all(&modules).unwrap();
    for entry in std::fs::read_dir(repo().join("example/node_modules")).unwrap() {
        let entry = entry.unwrap();
        if !["react-native-reanimated", "react-native-worklets"].iter().any(|name| entry.file_name() == *name) {
            std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
        }
    }
    for (name, text) in [("app/anim.tsx", route), REANIMATED, REANIMATED_INDEX, WORKLETS, WORKLETS_INDEX] {
        write(&root, name, text);
    }
    let root = root.canonicalize().unwrap();
    (dir, root)
}

/// The lazy chunk of the route `app/anim.tsx` for the client `c1`, from the web dev engine of the app at `root` with
/// Fast Refresh on.
async fn dev_anim(root: &Path, react_compiler: ReactCompiler) -> LazyChunk {
    let options = DevOptions { fast_refresh: true, react_compiler, ..Default::default() };
    let (dev, first) = DevWeb::start(root, options).await.unwrap();
    if let Err(errors) = &first.build {
        panic!("the first build failed: {errors:#?}");
    }
    dev.register_client("c1").await;
    let lazy = match dev.lazy("app/anim.tsx?rolldown-lazy=1", "c1").await {
        Ok(chunk) => chunk,
        Err(error) => panic!("the lazy compile failed: {error:#?}"),
    };
    dev.close().await.unwrap();
    lazy
}

/// The text of the module `id` in the lazy chunk `code`: from its `registerFactory(` to the next one.
fn module_text<'a>(code: &'a str, id: &str) -> &'a str {
    let quoted = format!("\"{id}\"");
    let starts: Vec<usize> = code.match_indices("registerFactory(").map(|(at, _)| at).collect();
    let start = starts
        .iter()
        .copied()
        .find(|at| code[at + "registerFactory(".len()..].trim_start().starts_with(&quoted))
        .unwrap_or_else(|| panic!("no module {id} in:\n{code}"));
    let end = starts.iter().copied().find(|at| *at > start).unwrap_or(code.len());
    &code[start..end]
}

/// The web dev build (Fast Refresh on, React Compiler on) gives the worklet of a route its closure and its hash, with
/// no init data, and the dev footer follows the transformed code, before the registrations of the refresh transform.
#[tokio::test]
async fn the_dev_build_gives_a_worklet_its_closure_and_the_footer_follows_it() {
    let (_dir, root) = dev_app(ROUTE);
    let lazy = dev_anim(&root, ReactCompiler::FromApp).await;
    let module = module_text(&lazy.code, "app/anim.tsx");
    assert!(module.contains("compiler-runtime"), "the route is not compiled:\n{module}");
    let found = worklets::check(&lazy.code);
    assert!(found.problems.is_empty(), "{:?}\n{module}", found.problems);
    assert_eq!(found.worklets, 1, "the updater is the one worklet:\n{module}");
    assert_eq!(found.closures, [vec!["sv".to_string()]], "{found:?}\n{module}");
    assert!(!module.contains("__initData"), "{module}");
    let closure = module.find("__closure").unwrap_or_else(|| panic!("no __closure:\n{module}"));
    let hash = module.rfind("__workletHash").unwrap_or_else(|| panic!("no __workletHash:\n{module}"));
    let footer = module.find("ferrobaseEnd()").unwrap_or_else(|| panic!("no dev footer:\n{module}"));
    let registration = module.find("$RefreshReg$(").unwrap_or_else(|| panic!("no $RefreshReg$(:\n{module}"));
    assert!(closure < footer && hash < footer && footer < registration, "{closure} {hash} {footer} {registration}:\n{module}");
}

/// The route of the map test: a worklet, then a function whose `throw` is on line 11 (from 1).
const MAPPED_ROUTE: &str = "import { useAnimatedStyle, useSharedValue } from 'react-native-reanimated'\n\n\
export default function Page() {\n\
    const sv = useSharedValue(0)\n\
    const style = useAnimatedStyle(() => ({ width: sv.value, height: 'MARKER_ROUTE' }))\n\
    return <div style={style} />\n\
}\n\
\n\
export function after(n: number): number {\n\
    if (n < 0) {\n\
        throw new Error('MARKER_AFTER')\n\
    }\n\
    return n + 1\n\
}\n";

/// R5: the map of the web dev build maps a line after the worklet back to its line in the source, through the worklets
/// transform alone (compiler off) and through the compiler's map joined with the worklets map (compiler on).
#[tokio::test]
async fn a_line_after_a_worklet_maps_to_its_source_line() {
    assert_eq!(MAPPED_ROUTE.lines().position(|line| line.contains("MARKER_AFTER")), Some(10));
    for react_compiler in [ReactCompiler::Off, ReactCompiler::FromApp] {
        let (_dir, root) = dev_app(MAPPED_ROUTE);
        let lazy = dev_anim(&root, react_compiler).await;
        let module = module_text(&lazy.code, "app/anim.tsx");
        assert!(module.contains("__workletHash"), "{react_compiler:?}: no worklet:\n{module}");
        assert_eq!(module.contains("compiler-runtime"), react_compiler == ReactCompiler::FromApp, "{module}");
        let map = oxc_sourcemap::SourceMap::from_json_string(lazy.map.as_deref().expect("a map")).unwrap();
        let (line, text) = lazy.code.lines().enumerate().find(|(_, text)| text.contains("MARKER_AFTER")).expect("the throw");
        let column = text.find("throw").expect("the line has the throw");
        let table = map.generate_lookup_table();
        let place = map
            .lookup_token(&table, u32::try_from(line).unwrap(), u32::try_from(column).unwrap())
            .and_then(|token| Some((map.get_source(token.get_source_id()?)?.to_string(), token.get_src_line() + 1)));
        assert_eq!(place, Some(("app/anim.tsx".to_string(), 11)), "{react_compiler:?}:\n{module}");
    }
}
