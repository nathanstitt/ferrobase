//! Facts about the native dev build that part 5e depends on (`docs/specs/2026-12-10-native-dev-5e-design.md`, section
//! 5). An upgrade that changes one of them fails here.
//!
//! N2 (ESM form, ruling R18): a Rolldown dev build (`experimental.dev_mode`, `lazy` off, no code splitting, ESM, dead
//! code removed) of the native entry, with the native plugin of the product, gives one chunk with each route and the
//! development values; its lowered text (the text for Hermes) compiles with Hermes and runs in the Hermes VM of the host,
//! with no strict mode that the production IIFE does not have; a change gives a lowered patch; `import()` and `React.lazy` of app code are in the one chunk, and
//! they work at run time.
//!
//! N4 (the build half): the native preamble runs before React Native, with one copy of react-refresh.
use crate::hermes_vm;
use crate::native_app;

use std::path::{Path, PathBuf};

use ferrobase_build::dev::{ChangeKind, ClientUpdate, FileChange};
use ferrobase_build::{
    DevNative, HermesCompiler, NativeDevOptions, NativeDevOutput, NativeTask, Platform, hermes_compile_for_tests, lower, lower_mapped,
    lower_patch,
};
use native_app::{App, fixture, options, repo};
use rquickjs::CatchResultExt;

const PLATFORMS: [Platform; 2] = [Platform::Ios, Platform::Android];

/// The one client id of part A (plan, Task 2).
const CLIENT: &str = "spike";

/// The marker text of each route file with a marker of `e2e-native/fixture/app`.
const MARKERS: [(&str, &str); 17] = [
    ("app/_layout.tsx", "MARKER_LAYOUT"),
    ("app/assets.tsx", "MARKER_ASSETS"),
    ("app/depfix.tsx", "MARKER_DEPFIX"),
    ("app/dev.tsx", "MARKER_DEV"),
    ("app/gesture.tsx", "MARKER_GESTURE"),
    ("app/index.tsx", "MARKER_HOME"),
    ("app/location.tsx", "MARKER_LOCATION"),
    // The lab page of React Compiler is one file in three places (`react_compiler.rs`), so it has no marker of its own.
    ("app/memo.tsx", "opted-out-tick"),
    ("app/native-views.tsx", "MARKER_NATIVE_VIEWS"),
    ("app/q6.tsx", "MARKER_Q6"),
    ("app/queue.tsx", "MARKER_QUEUE"),
    ("app/safe-area-tabs/index.tsx", "MARKER_SAFE_AREA_TABS"),
    ("app/safe-area/index.tsx", "MARKER_SAFE_AREA_STACK"),
    ("app/second.tsx", "MARKER_SECOND"),
    ("app/sqlite.tsx", "MARKER_SQLITE"),
    ("app/styled.tsx", "MARKER_STYLED"),
    ("app/worklet.tsx", "MARKER_WORKLET"),
];

async fn start(app: &App, platform: Platform) -> (DevNative, NativeTask) {
    DevNative::start(&app.root, options(platform)).await.unwrap()
}

fn output(platform: Platform, task: &NativeTask) -> &NativeDevOutput {
    match &task.build {
        Ok(output) => output,
        Err(errors) => panic!("{platform}: the task failed: {errors:#?}"),
    }
}

fn update(path: PathBuf) -> FileChange {
    FileChange { path, kind: ChangeKind::Update }
}

/// Task 11: the chunk runs React Native's set-up, then the native shell (phase 2), then the routes. The three are
/// statements at the top level of the chunk (column 0), which run in the order of the text: Rolldown puts the entry's
/// require of the set-up (a CommonJS module) first in the region of the next module that the entry imports, the shell
/// (an ESM module with no exports, not wrapped), and the entry's own code, with `createApp`, is last.
#[tokio::test]
async fn the_shell_module_is_after_react_natives_setup_and_before_the_routes() {
    let app = App::new();
    for platform in PLATFORMS {
        let (dev, task) = start(&app, platform).await;
        let chunk = &output(platform, &task).chunk;
        let at = |needle: &str| {
            let found: Vec<usize> = chunk.match_indices(needle).map(|(at, _)| at).collect();
            let [one] = found.as_slice() else { panic!("{platform}: {needle:?} at the top level {} times", found.len()) };
            *one
        };
        let setup = at("\nvar import_setup_env = /* @__PURE__ */ __toESM(require_setup_env());");
        let shell = at("\nglobalThis.__ferrobase_dev__.connect = start");
        let routes = at("\ncreateApp({");
        assert!(setup < shell && shell < routes, "{platform}: set-up {setup}, shell {shell}, routes {routes}");
        dev.close().await.unwrap();
    }
}

/// Task 11: phase 1 of the shell is in the prelude, before Rolldown's runtime makes the dev runtime, which reads the shell.
#[tokio::test]
async fn the_prelude_has_the_shell_head_before_the_runtime() {
    let app = App::new();
    let (dev, task) = start(&app, Platform::Android).await;
    let chunk = &output(Platform::Android, &task).chunk;
    let head = chunk.find("globalThis.__ferrobase_dev__ = shell").expect("no phase 1 of the shell");
    let runtime = chunk.find("new FerrobaseDevRuntime(").expect("no dev runtime");
    assert!(head < runtime, "phase 1 at {head}, the runtime at {runtime}");
    assert!(chunk.find("__ferrobase_dev__ =").is_some_and(|first| first == head + "globalThis.".len()), "another shell is set first");
    dev.close().await.unwrap();
}

/// The one patch of the task, for the client `spike`.
fn the_patch(platform: Platform, task: &NativeTask) -> &ferrobase_build::dev::Patch {
    match task.updates.as_slice() {
        [ClientUpdate::Patch { client, patch }] if client == CLIENT => patch,
        other => panic!("{platform}: one patch for {CLIENT}: {other:#?}"),
    }
}

#[tokio::test]
async fn n2_the_first_dev_build_is_one_chunk_with_each_route() {
    let app = App::new();
    for platform in PLATFORMS {
        let (dev, task) = start(&app, platform).await;
        let chunk = &output(platform, &task).chunk;
        assert!(chunk.contains("registerModule("), "{platform}: no registerModule( in the chunk");
        for (file, marker) in MARKERS {
            assert!(chunk.contains(marker), "{platform}: the marker of {file} is not in the chunk");
        }
        // A second chunk would be loaded by a relative import of a `.js` file. (React's own text has
        // `import('./MyComponent')` in an error message, with no extension.)
        for quote in ['"', '\''] {
            let second = chunk
                .match_indices(&format!("import({quote}./"))
                .any(|(at, found)| chunk[at + found.len()..].split(quote).next().is_some_and(|name| name.ends_with(".js")));
            assert!(!second, "{platform}: the chunk imports a second file");
        }
        dev.close().await.unwrap();
    }
}

#[tokio::test]
async fn n2_the_chunk_has_development_values() {
    let app = App::new();
    for platform in PLATFORMS {
        let (dev, task) = start(&app, platform).await;
        let chunk = &output(platform, &task).chunk;
        for wanted in ["globalThis.__DEV__ = true;", "process.env.NODE_ENV = \"development\";", "react.development"] {
            assert!(chunk.contains(wanted), "{platform}: the chunk has no {wanted}");
        }
        for unwanted in ["__DEV_VALUE__", "__NODE_ENV_VALUE__"] {
            assert!(!chunk.contains(unwanted), "{platform}: the chunk has {unwanted}");
        }
        // The dev engine keeps each module of the graph, so React's production build stays as a factory; the dead-code
        // step removes the branch that would call it, and React's `index.js` calls only the development build.
        assert!(chunk.contains("require_react_development()"), "{platform}: React's development build is not called");
        assert!(!chunk.contains("require_react_production()"), "{platform}: React's production build is called");
        assert_eq!(chunk.matches("Copied from vxrn").count(), 1, "{platform}: the prelude notice is not in the chunk one time");
        dev.close().await.unwrap();
    }
}

/// Spec 8 (ESM form, ruling R18): the text that Hermes runs has no `export` statement and no `import.meta`, and the
/// modules run in a function scope after the prelude.
#[tokio::test]
async fn n2_the_hermes_text_has_no_module_syntax_and_a_module_scope() {
    let app = App::new();
    for platform in PLATFORMS {
        let (dev, task) = start(&app, platform).await;
        let lowered = lower(&output(platform, &task).chunk).unwrap();
        // The ruling of 2026-12-11: the notice line of a dev bundle says development values.
        assert_eq!(
            lowered.lines().next(),
            Some("// Copied from vxrn 2.24.0 src/runtime/native-prelude.ts (MIT), development values."),
            "{platform}"
        );
        assert!(!lowered.lines().any(|line| line.trim_start().starts_with("export ")), "{platform}: an export statement");
        assert!(!lowered.contains("import.meta"), "{platform}: import.meta");
        let prelude_end = lowered.find("process.env.TAMAGUI_TARGET").expect("the prelude");
        let scope = lowered.find("(function() {").expect("the module scope");
        assert!(prelude_end < scope, "{platform}: the module scope starts before the end of the prelude");
        assert!(lowered.trim_end().ends_with("})();"), "{platform}: the module scope does not close at the end");
        dev.close().await.unwrap();
    }
}

#[tokio::test]
async fn n2_a_changed_file_gives_a_lowered_patch() {
    let app = App::new();
    let original = app.read("app/index.tsx");
    for platform in PLATFORMS {
        app.write("app/index.tsx", &original);
        let (dev, _) = start(&app, platform).await;
        dev.register_client(CLIENT).await;
        let index = app.write("app/index.tsx", original.replace("MARKER_HOME", "MARKER_HOME_CHANGED"));
        let task = dev.change(&[update(index)]).await;
        output(platform, &task);
        let patch = the_patch(platform, &task);
        assert_eq!(patch.seq, 1, "{platform}");
        assert!(patch.code.contains("registerFactory("), "{platform}: {}", patch.code);
        assert!(patch.code.contains("MARKER_HOME_CHANGED"), "{platform}: {}", patch.code);
        dev.close().await.unwrap();
    }
}

#[tokio::test]
async fn n2_a_dynamic_import_of_app_code_is_in_the_chunk() {
    let app = App::new();
    assert!(app.read("app/index.tsx").contains("import('../lib/lazy')"), "the fixture's home page has no dynamic import");
    for platform in PLATFORMS {
        let (dev, task) = start(&app, platform).await;
        let chunk = &output(platform, &task).chunk;
        assert!(chunk.contains("lib/lazy.ts"), "{platform}: the module of the dynamic import is not in the chunk");
        assert!(chunk.contains("lazyResult"), "{platform}: the text of lib/lazy.ts is not in the chunk");
        dev.close().await.unwrap();
    }
}

#[tokio::test]
async fn n2_react_lazy_of_app_code_is_in_the_chunk() {
    let app = App::new();
    app.write(
        "lib/lazy-part.tsx",
        "import { Text } from 'react-native'\n\nexport default function LazyPart() {\n    return <Text>MARKER_LAZY_PART</Text>\n}\n",
    );
    let second = app.read("app/second.tsx");
    app.write(
        "app/second.tsx",
        format!("import {{ lazy }} from 'react'\n{second}\nexport const LazyPart = lazy(() => import('../lib/lazy-part'))\n"),
    );
    for platform in PLATFORMS {
        let (dev, task) = start(&app, platform).await;
        let chunk = &output(platform, &task).chunk;
        assert!(chunk.contains("MARKER_LAZY_PART"), "{platform}: the module of React.lazy is not in the chunk");
        dev.close().await.unwrap();
    }
}

/// Compiles the script `js` with the Hermes compiler of the repo through the compile step of the production build
/// (its flags); `what` names the script in a failure.
async fn assert_compiles_with_hermes(what: &str, js: &str) {
    let path = repo().join("target/hermesc/hermesc");
    assert!(path.is_file(), "no Hermes compiler at {}; run tools/build-hermesc.sh", path.display());
    let work = ferrobase_testlog::private_tempdir();
    let file = work.path().join("bundle.js");
    std::fs::write(&file, js).unwrap();
    let out = work.path().join("bundle.hbc");
    if let Err(error) = hermes_compile_for_tests(&HermesCompiler { path }, &file, &out).await {
        panic!("{what}: hermesc failed: {error}");
    }
    assert!(out.metadata().unwrap().len() > 0, "{what}: hermesc wrote no bytecode");
}

#[tokio::test]
async fn n2_the_lowered_chunk_compiles_with_hermes() {
    let app = App::new();
    for platform in PLATFORMS {
        let (dev, task) = start(&app, platform).await;
        let lowered = lower(&output(platform, &task).chunk).unwrap();
        assert_compiles_with_hermes(&format!("{platform}: the chunk"), &lowered).await;
        dev.close().await.unwrap();
    }
}

/// G39: Hermes has no async generators, so the lowered chunk has none: an app module with an async generator compiles.
#[tokio::test]
async fn n2_a_chunk_with_an_async_generator_compiles_with_hermes() {
    let app = App::new();
    let index = app.read("app/index.tsx");
    app.write("app/index.tsx", format!("import {{ numbers }} from '../lib/agen'\n{index}\nexport const agenResult = numbers()\n"));
    app.write("lib/agen.ts", "export async function* numbers() {\n    yield 1\n    yield 2\n}\n");
    for platform in PLATFORMS {
        let (dev, task) = start(&app, platform).await;
        let lowered = lower(&output(platform, &task).chunk).unwrap();
        assert_compiles_with_hermes(&format!("{platform}: the chunk"), &lowered).await;
        dev.close().await.unwrap();
    }
}

/// G39: a patch is lowered as the chunk is: a changed async generator gives a patch with no async generator, and the
/// patch compiles with Hermes.
#[tokio::test]
async fn n2_a_lowered_patch_has_no_async_generator() {
    let app = App::new();
    let index = app.read("app/index.tsx");
    app.write("app/index.tsx", format!("import {{ g }} from '../lib/agen'\n{index}\nexport const agenResult = g()\n"));
    for platform in PLATFORMS {
        let file = app.write("lib/agen.ts", "export async function* g() {\n    yield 1\n}\n");
        let (dev, _) = start(&app, platform).await;
        dev.register_client(CLIENT).await;
        app.write("lib/agen.ts", "export async function* g() {\n    yield 2\n}\n");
        let task = dev.change(&[update(file)]).await;
        output(platform, &task);
        let patch = the_patch(platform, &task);
        assert!(patch.code.contains("yield 2"), "{platform}: the patch does not hold the change: {}", patch.code);
        assert!(!patch.code.contains("async function*"), "{platform}: the patch has an async generator: {}", patch.code);
        // A patch runs on its own, so it carries the helpers that its lowered code calls (ruling R2).
        assert!(patch.code.contains("function _wrap_async_generator("), "{platform}: the patch has no helper: {}", patch.code);
        assert_compiles_with_hermes(&format!("{platform}: the patch"), &patch.code).await;
        dev.close().await.unwrap();
    }
}

/// G39: a lowered patch of an async generator runs in the Hermes VM after the lowered chunk: the patch defines the
/// helpers again (ruling R2), and the new generator gives the new value.
#[tokio::test]
async fn n2_a_lowered_patch_with_an_async_generator_runs_in_the_hermes_vm() {
    let index = "import { g } from './agen.js';\nasync function main() { const out = []; for await (const n of g()) out.push(n); print('chunk ' + out.join(',')) }\nmain().catch((e) => print('error ' + e));\n";
    let (_dir, root) = plain_app_with_packages(&[], index);
    let agen = root.join("agen.js");
    std::fs::write(&agen, "export async function* g() { yield 1 }\nif (import.meta.hot) import.meta.hot.accept();\n").unwrap();
    let (dev, task) = DevNative::start_plain_for_tests(&root, "index.js", options(Platform::Ios)).await.unwrap();
    let lowered = lower(&output(Platform::Ios, &task).chunk).unwrap();
    dev.register_client(CLIENT).await;
    std::fs::write(&agen, "export async function* g() { yield 2 }\nif (import.meta.hot) import.meta.hot.accept();\n").unwrap();
    let task = dev.change(&[update(agen)]).await;
    output(Platform::Ios, &task);
    let patch = the_patch(Platform::Ios, &task);
    assert!(patch.code.contains("function _wrap_async_generator("), "the patch has no helper: {}", patch.code);
    let url = ferrobase_build::dev::payload_url(1, &patch.file);
    let apply = format!(
        "globalThis.__payloads[{url}] = {code};\nglobalThis.__ferrobase_dev__.applyJs({{ url: {url}, seq: {seq}, changedIds: {ids} }}).then(function (r) {{ return globalThis.__rolldown_runtime__.loadExports('agen.js').g().next().then(function (s) {{ print('applied ' + r + ' ' + s.value); }}); }}).then(null, function (e) {{ print('failed ' + e); }});\n",
        url = serde_json::Value::from(url.as_str()),
        code = serde_json::Value::from(patch.code.as_str()),
        seq = patch.seq,
        ids = serde_json::Value::from(patch.changed_ids.clone()),
    );
    let printed = run_in_vm(&format!("{HEAD_LINE}\n{FETCH}\n{lowered}\n{PHASE_2}\n{apply}"));
    assert_eq!(printed.trim_end(), "chunk 1\napplied refresh 2", "{printed}");
    dev.close().await.unwrap();
}

#[tokio::test]
async fn n2_a_lowered_patch_has_no_block_scoped_loop_binding() {
    let app = App::new();
    let loops = |n: u32| {
        format!(
            "export function loopValues() {{\n    const fns = []\n    for (let i = 0; i < {n}; i++) fns.push(() => i)\n    return fns.map((f) => f())\n}}\n"
        )
    };
    let index = app.read("app/index.tsx");
    app.write("app/index.tsx", format!("import {{ loopValues }} from '../lib/loops'\n{index}\nexport const loopResult = loopValues()\n"));
    for platform in PLATFORMS {
        let file = app.write("lib/loops.ts", loops(3));
        let (dev, _) = start(&app, platform).await;
        dev.register_client(CLIENT).await;
        app.write("lib/loops.ts", loops(4));
        let task = dev.change(&[update(file)]).await;
        output(platform, &task);
        let patch = the_patch(platform, &task);
        assert!(patch.code.contains("i < 4"), "{platform}: the patch does not hold the change: {}", patch.code);
        assert!(!patch.code.contains("let i"), "{platform}: the patch has a block-scoped loop binding: {}", patch.code);
        dev.close().await.unwrap();
    }
}

#[tokio::test]
async fn n2_a_syntax_error_then_the_fix() {
    let app = App::new();
    let original = app.read("app/index.tsx");
    for platform in PLATFORMS {
        app.write("app/index.tsx", &original);
        let (dev, _) = start(&app, platform).await;
        dev.register_client(CLIENT).await;
        let index = app.write("app/index.tsx", "export default function (");
        let task = dev.change(&[update(index.clone())]).await;
        let Err(errors) = &task.build else { panic!("{platform}: the task built; it must fail") };
        let [error] = errors.as_slice() else { panic!("{platform}: one error: {errors:#?}") };
        assert_eq!(
            (error.code.as_str(), error.file.as_deref(), error.line),
            ("syntax_error", Some("app/index.tsx"), Some(1)),
            "{platform}: {error:#?}"
        );

        app.write("app/index.tsx", original.replace("MARKER_HOME", "MARKER_HOME_FIXED"));
        let task = dev.change(&[update(index)]).await;
        output(platform, &task);
        assert!(
            task.updates.iter().any(
                |u| matches!(u, ClientUpdate::Patch { client, patch } if client == CLIENT && patch.code.contains("MARKER_HOME_FIXED"))
            ),
            "{platform}: {:#?}",
            task.updates
        );
        dev.close().await.unwrap();
    }
}

/// The head line of a bundle (`head_line`), for the client `spike`.
const HEAD_LINE: &str = r#"var __FERROBASE_DEV__={"session":"s","build":1,"platform":"ios","client":"spike","secret":"k"};"#;

/// Phase 2 of the native shell in a VM with no React Native (Task 11): a `load` that fetches a payload by its URL (the
/// stand-in `fetch`, no origin) and runs it, as `dev_shell.js` does, then each call that waited for phase 2.
const PHASE_2: &str = r"(function () {
    var shell = globalThis.__ferrobase_dev__;
    shell.load = function (url) {
        return fetch(url)
            .then(function (answer) { if (!answer.ok) throw new Error('load ' + answer.status + ' ' + url); return answer.text(); })
            .then(function (text) { return (0, eval)(text + '\n//# sourceURL=' + url); });
    };
    shell.kept.splice(0).forEach(function (call) { call(shell); });
})();
";

/// A stand-in `fetch` that answers from `globalThis.__payloads` (a map of URL to text that a test can fill).
const FETCH: &str = r"globalThis.__payloads = globalThis.__payloads || {};
globalThis.fetch = function (url) {
    var text = globalThis.__payloads[url];
    return Promise.resolve({ ok: text !== undefined, status: text === undefined ? 404 : 200, text: function () { return Promise.resolve(text); } });
};
";

/// A copy of `tests/fixture-native-dev-plain` with `node_modules` linked to the native fixture's (for the real `react`).
fn plain_app() -> (tempfile::TempDir, PathBuf) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-native-dev-plain");
    let dir = ferrobase_testlog::private_tempdir();
    for entry in std::fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), dir.path().join(entry.file_name())).unwrap();
    }
    std::os::unix::fs::symlink(fixture().join("node_modules"), dir.path().join("node_modules")).unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

/// Runs `script` in the Hermes VM and gives what it printed.
fn run_in_vm(script: &str) -> String {
    let (ok, stdout, stderr) = run_in_vm_raw(script);
    assert!(ok, "the VM failed: {stderr}\n{stdout}");
    stdout
}

/// Spec 5, N2: `import()` and `React.lazy` of app code work at run time in the one chunk, a loop closure reads its own
/// turn after the lowering step, and a class keeps its name.
#[tokio::test]
async fn n2_the_plain_fixture_runs_in_the_hermes_vm() {
    let (_dir, root) = plain_app();
    for platform in PLATFORMS {
        let (dev, task) = DevNative::start_plain_for_tests(&root, "index.js", options(platform)).await.unwrap();
        let lowered = lower(&output(platform, &task).chunk).unwrap();
        // The script line after the bundle runs before the jobs of `main`: a module's function is not a global.
        let printed = run_in_vm(&format!("{HEAD_LINE}\n{FETCH}\n{lowered}\nprint('global ' + typeof loopValues);\n"));
        // Review 7, item 1: no added strict mode, as in the production IIFE, so a plain call gives the global `this`.
        assert_eq!(printed.trim_end(), "global undefined\n0,1,2 lazy Klass lazy-default sloppy", "{platform}");
        dev.close().await.unwrap();
    }
}

/// Runs `script` in the Hermes VM and gives its status, stdout and stderr (a script that may throw).
fn run_in_vm_raw(script: &str) -> (bool, String, String) {
    let vm = hermes_vm::hermes_vm().expect("no Hermes VM at target/hermesc/hermes; run tools/build-hermesc.sh");
    let work = ferrobase_testlog::private_tempdir();
    let file = work.path().join("bundle.js");
    std::fs::write(&file, script).unwrap();
    let run = std::process::Command::new(&vm).arg(&file).output().unwrap();
    (run.status.success(), String::from_utf8_lossy(&run.stdout).into_owned(), String::from_utf8_lossy(&run.stderr).into_owned())
}

/// Review 3, item 9: the lowered chunk of the real fixture runs in the Hermes VM of the host: the prelude, the dev
/// runtime and each module up to React Native's set-up run, and the first error is React Native's own, because the host
/// VM has no native modules (no `__fbBatchedBridgeConfig`). A syntax error of the text for Hermes, a reference to a
/// name that the lowering step lost, or a strict-mode error would be another error, before that one.
#[tokio::test]
async fn n2_the_fixture_chunk_runs_in_the_hermes_vm_up_to_the_native_modules() {
    let app = App::new();
    for platform in PLATFORMS {
        let (dev, task) = start(&app, platform).await;
        let lowered = lower(&output(platform, &task).chunk).unwrap();
        let (ok, stdout, stderr) = run_in_vm_raw(&format!("{HEAD_LINE}\n{FETCH}\n{lowered}\nprint('ran');\n"));
        let uncaught: Vec<&str> = stderr.lines().filter(|line| line.starts_with("Uncaught ")).collect();
        assert!(!ok && stdout.is_empty(), "{platform}: the VM ran to the end with no native modules:\n{stdout}");
        assert_eq!(
            uncaught,
            ["Uncaught Invariant Violation: __fbBatchedBridgeConfig is not set, cannot invoke native modules"],
            "{platform}"
        );
        assert!(stderr.contains("at setUpDefaultReactNativeEnvironment ("), "{platform}: not in React Native's set-up");
        dev.close().await.unwrap();
    }
}

/// Task 2 Step 5, the patch half (moved to Task 5, which has `applyJs`): a lowered patch of `loop.js` runs in the
/// Hermes VM through the runtime's `applyJs` and the `load` of `PHASE_2` (phase 2 of the shell with no React Native),
/// after the chunk.
#[tokio::test]
async fn n2_a_lowered_patch_runs_through_apply_js_in_the_hermes_vm() {
    let (_dir, root) = plain_app();
    let (dev, task) = DevNative::start_plain_for_tests(&root, "index.js", options(Platform::Ios)).await.unwrap();
    let lowered = lower(&output(Platform::Ios, &task).chunk).unwrap();
    dev.register_client(CLIENT).await;
    let loop_file = root.join("loop.js");
    std::fs::write(&loop_file, std::fs::read_to_string(&loop_file).unwrap().replace("i < 3", "i < 4")).unwrap();
    let task = dev.change(&[update(loop_file)]).await;
    output(Platform::Ios, &task);
    let patch = the_patch(Platform::Ios, &task);
    let url = ferrobase_build::dev::payload_url(1, &patch.file);
    let apply = format!(
        "globalThis.__payloads[{url}] = {code};\nglobalThis.__ferrobase_dev__.applyJs({{ url: {url}, seq: {seq}, changedIds: {ids} }}).then(function (r) {{ print('applied ' + r + ' ' + globalThis.__rolldown_runtime__.loadExports('loop.js').loopValues().join(',')); }}, function (e) {{ print('failed ' + e); }});\n",
        url = serde_json::Value::from(url.as_str()),
        code = serde_json::Value::from(patch.code.as_str()),
        seq = patch.seq,
        ids = serde_json::Value::from(patch.changed_ids.clone()),
    );
    let printed = run_in_vm(&format!("{HEAD_LINE}\n{FETCH}\n{lowered}\n{PHASE_2}\n{apply}"));
    // The chunk's own line, then the patch: `loop.js` accepts itself, so it runs again with the new loop.
    assert_eq!(printed.trim_end(), "0,1,2 lazy Klass lazy-default sloppy\napplied refresh 0,1,2,3", "{printed}");
    dev.close().await.unwrap();
}

/// Review 7, item 1 (it replaces the strict patch of Review 3, item 2): the lowering step adds no strict mode to a patch,
/// as to the chunk; the production IIFE has none either.
#[test]
fn n2_a_lowered_patch_adds_no_strict_mode_in_the_hermes_vm() {
    let patch = lower_patch("export const a = 1;\nglobalThis.patchStrict = (function () { return this === undefined; })();\n").unwrap();
    let printed = run_in_vm(&format!("(0, eval)({});\nprint('patch strict ' + globalThis.patchStrict);\n", serde_json::Value::from(patch)));
    assert_eq!(printed.trim_end(), "patch strict false");
}

/// A copy of the plain fixture with a `node_modules` of its own: a link to each package of the fixture's, and the
/// packages `packages` (`(path below node_modules, text)`).
fn plain_app_with_packages(packages: &[(&str, &str)], index: &str) -> (tempfile::TempDir, PathBuf) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-native-dev-plain");
    let dir = ferrobase_testlog::private_tempdir();
    for entry in std::fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), dir.path().join(entry.file_name())).unwrap();
    }
    std::fs::write(dir.path().join("index.js"), index).unwrap();
    let modules = dir.path().join("node_modules");
    std::fs::create_dir(&modules).unwrap();
    for entry in std::fs::read_dir(fixture().join("node_modules")).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
    }
    for (path, text) in packages {
        let path = modules.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

/// Review 7, item 1: a CommonJS package in sloppy mode runs as in production (and as Metro runs it): an assignment to an
/// undeclared name makes a global, `arguments.callee` works, and a plain call gives the global `this`. An ESM module of the app has the same `this` as in the production IIFE, which adds no strict mode.
#[tokio::test]
async fn n2_a_sloppy_commonjs_package_runs_sloppy_in_the_hermes_vm() {
    let package = |name: &str| format!("{{\"name\":\"{name}\",\"version\":\"1.0.0\",\"main\":\"index.js\"}}");
    let packages = [
        ("sloppy-this/package.json", package("sloppy-this")),
        ("sloppy-this/index.js", "leakedGlobal = 5;\nmodule.exports = function () { return typeof this; };\n".to_string()),
        // A legacy octal number is not here: Rolldown's own parse refuses it (`'0'-prefixed octal literals … are
        // deprecated`) in the dev build and in the production build alike; the text step keeps one (the unit test
        // `the_text_for_hermes_keeps_the_sloppy_code_of_a_commonjs_body`).
        ("sloppy-callee/package.json", package("sloppy-callee")),
        ("sloppy-callee/index.js", "module.exports = function f() { return typeof arguments.callee; };\n".to_string()),
    ];
    let packages: Vec<(&str, &str)> = packages.iter().map(|(path, text)| (*path, text.as_str())).collect();
    let index = "import sloppy from 'sloppy-this';\nimport callee from 'sloppy-callee';\nimport { strictThis } from './loop.js';\n\
                 print('this=' + sloppy() + ' leaked=' + typeof globalThis.leakedGlobal + ' callee=' + callee() + ' esm=' + (strictThis() ? 'strict' : 'sloppy'));\n";
    let (_dir, root) = plain_app_with_packages(&packages, index);
    let (dev, task) = DevNative::start_plain_for_tests(&root, "index.js", options(Platform::Ios)).await.unwrap();
    let lowered = lower(&output(Platform::Ios, &task).chunk).unwrap();
    let printed = run_in_vm(&format!("{HEAD_LINE}\n{FETCH}\n{lowered}\n"));
    assert_eq!(printed.trim_end(), "this=object leaked=number callee=function esm=sloppy");
    dev.close().await.unwrap();
}

/// G41: a typed Flow field with no value is removed, as Babel's Flow strip removes it, so the class does not define it
/// over the base class's property. Kept, the class transform defines it as `undefined`, and a property that the base
/// class made not configurable (as `VirtualizedList`'s `state`) throws.
#[tokio::test]
async fn n2_a_typed_field_does_not_redefine_a_property_of_the_base_class() {
    let package = |name: &str| format!("{{\"name\":\"{name}\",\"version\":\"1.0.0\",\"main\":\"index.js\"}}");
    let packages = [
        ("lists/package.json", package("lists")),
        (
            "lists/index.js",
            "// @flow\nclass Base { constructor() { let s = 1; Object.defineProperty(this, 'state', { get() { return s }, set(v) { s = v } }) } }\nexport class List extends Base { state: number; }\n"
                .to_string(),
        ),
    ];
    let packages: Vec<(&str, &str)> = packages.iter().map(|(path, text)| (*path, text.as_str())).collect();
    let index = "import { List } from 'lists';\ntry { print('state=' + new List().state) } catch (e) { print('error ' + e) }\n";
    let (_dir, root) = plain_app_with_packages(&packages, index);
    let (dev, task) = DevNative::start_plain_for_tests(&root, "index.js", options(Platform::Ios)).await.unwrap();
    let lowered = lower(&output(Platform::Ios, &task).chunk).unwrap();
    let printed = run_in_vm(&format!("{HEAD_LINE}\n{FETCH}\n{lowered}\n"));
    assert_eq!(printed.trim_end(), "state=1");
    dev.close().await.unwrap();
}

/// G39: async generators of a package and of the app run in the Hermes VM from the lowered chunk, with `yield*` and
/// `for await`.
#[tokio::test]
async fn n2_async_generators_run_in_the_hermes_vm() {
    let package = |name: &str| format!("{{\"name\":\"{name}\",\"version\":\"1.0.0\",\"main\":\"index.js\"}}");
    let packages = [
        ("agen/package.json", package("agen")),
        (
            "agen/index.js",
            "export async function* numbers() { yield 1; yield* inner() }\nasync function* inner() { yield 2 }\n".to_string(),
        ),
    ];
    let packages: Vec<(&str, &str)> = packages.iter().map(|(path, text)| (*path, text.as_str())).collect();
    let index = "import { numbers } from 'agen';\nasync function* local() { yield 3 }\nasync function main() { const out = []; for await (const n of numbers()) out.push(n); for await (const n of local()) out.push(n); print(out.join(',')) }\nmain().catch((e) => print('error ' + e));\n";
    let (_dir, root) = plain_app_with_packages(&packages, index);
    let (dev, task) = DevNative::start_plain_for_tests(&root, "index.js", options(Platform::Ios)).await.unwrap();
    let lowered = lower(&output(Platform::Ios, &task).chunk).unwrap();
    let printed = run_in_vm(&format!("{HEAD_LINE}\n{FETCH}\n{lowered}\n"));
    assert_eq!(printed.trim_end(), "1,2,3");
    dev.close().await.unwrap();
}

/// Review 7, item 2: a change that adds a top-level await to a module is refused when its patch is lowered, so no
/// client gets a patch that `applyJs` would report as applied.
#[tokio::test]
async fn n2_a_patch_with_a_top_level_await_is_refused() {
    let (_dir, root) = plain_app();
    let (dev, _) = DevNative::start_plain_for_tests(&root, "index.js", options(Platform::Ios)).await.unwrap();
    dev.register_client(CLIENT).await;
    let loop_file = root.join("loop.js");
    std::fs::write(&loop_file, format!("{}\nexport const tla = await Promise.resolve(1);\n", std::fs::read_to_string(&loop_file).unwrap()))
        .unwrap();
    let task = dev.change(&[update(loop_file)]).await;
    let Err(errors) = &task.build else { panic!("the task built: {:#?}", task.updates) };
    assert!(errors.iter().any(|e| e.message.contains("top-level await") && e.message.contains("loop.js")), "{errors:#?}");
    assert!(!task.updates.iter().any(|u| matches!(u, ClientUpdate::Patch { .. })), "{:#?}", task.updates);
    dev.close().await.unwrap();
}

/// Review 3, item 9: the one `import()` of the chunk, in Rolldown's `DevRuntime.loadLazyChunk` (which the runtime of the
/// dev client overrides), runs through the shell's `load` after the lowering step: the `load` of `PHASE_2` fetches the
/// payload and runs it.
#[tokio::test]
async fn n2_the_runtimes_import_runs_through_the_shells_load() {
    let (_dir, root) = plain_app();
    let (dev, task) = DevNative::start_plain_for_tests(&root, "index.js", options(Platform::Ios)).await.unwrap();
    let lowered = lower(&output(Platform::Ios, &task).chunk).unwrap();
    let call = r"globalThis.__payloads['/@vite/lazy?id=x&clientId=spike'] = 'globalThis.lazyRan = 7;';
var base = Object.getPrototypeOf(Object.getPrototypeOf(globalThis.__rolldown_runtime__));
base.loadLazyChunk.call({ clientId: 'spike' }, 'x').then(function () { print('lazy ' + globalThis.lazyRan); }, function (e) { print('failed ' + e); });
";
    let printed = run_in_vm(&format!("{HEAD_LINE}\n{FETCH}\n{lowered}\n{PHASE_2}\n{call}"));
    assert!(printed.lines().any(|line| line == "lazy 7"), "{printed}");
    dev.close().await.unwrap();
}

// N4 (the build half): the native preamble runs before React Native, with one copy of react-refresh.

fn refresh_options(platform: Platform, fast_refresh: bool) -> NativeDevOptions {
    NativeDevOptions { fast_refresh, ..options(platform) }
}

/// A copy of `tests/fixture-native-dev-order`, with its stand-in packages, by its canonical path.
fn order_app() -> (tempfile::TempDir, PathBuf) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-native-dev-order");
    let dir = ferrobase_testlog::private_tempdir();
    for entry in walkdir::WalkDir::new(&source) {
        let entry = entry.unwrap();
        let target = dir.path().join(entry.path().strip_prefix(&source).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

/// Runs `script` in QuickJS and gives the value of `result`, a JSON text that the script makes.
fn run_in_quickjs(script: &str, result: &str) -> String {
    let runtime = rquickjs::Runtime::new().unwrap();
    let context = rquickjs::Context::full(&runtime).unwrap();
    context.with(|ctx| {
        ctx.eval::<(), _>(script).catch(&ctx).unwrap();
        ctx.drain_jobs().unwrap();
        ctx.eval::<String, _>(result).catch(&ctx).unwrap()
    })
}

/// Spec 10 and fact N4: the preamble's `injectIntoGlobalHook` runs before React Native's module, and the entry's own
/// code runs last. The order in which the factories run, not their place in the chunk.
#[tokio::test]
async fn n4_the_preamble_runs_before_react_natives_module() {
    let (_dir, root) = order_app();
    for platform in PLATFORMS {
        let (dev, task) = DevNative::start_plain_for_tests(&root, "index.js", refresh_options(platform, true)).await.unwrap();
        let lowered = lower(&output(platform, &task).chunk).unwrap();
        let result = run_in_quickjs(
            &format!("{HEAD_LINE}\n{FETCH}\n{lowered}\n"),
            "JSON.stringify([globalThis.__order, globalThis.__ferrobase_refresh_hook === globalThis.__REACT_DEVTOOLS_GLOBAL_HOOK__, \
             typeof globalThis.__ferrobase_refresh_hook])",
        );
        assert_eq!(result, r#"[["inject","react-native","entry"],true,"object"]"#, "{platform}");
        dev.close().await.unwrap();
    }
}

/// Spec 10: the bundle has one copy of react-refresh, the one beside React Native, which React Native's own set-up
/// loads too.
#[tokio::test]
async fn n4_the_bundle_has_one_copy_of_react_refresh() {
    let app = App::new();
    for platform in PLATFORMS {
        let (dev, task) = DevNative::start(&app.root, refresh_options(platform, true)).await.unwrap();
        output(platform, &task);
        assert_eq!(dev.refresh_copies_for_tests(), 1, "{platform}");
        dev.close().await.unwrap();
    }
}

/// The text of the module `id` in the first chunk: from its `createModuleHotContext("<id>"` to the next one.
fn module_text<'a>(chunk: &'a str, id: &str) -> &'a str {
    const CALL: &str = "createModuleHotContext(";
    let starts: Vec<usize> = chunk.match_indices(CALL).map(|(at, _)| at).collect();
    let quoted = format!("\"{id}\"");
    let start = starts
        .iter()
        .copied()
        .find(|at| chunk[at + CALL.len()..].trim_start().starts_with(&quoted))
        .unwrap_or_else(|| panic!("no module {id} in the chunk"));
    let end = starts.iter().copied().find(|at| *at > start).unwrap_or(chunk.len());
    &chunk[start..end]
}

/// The id of each module of the first chunk: the first argument of each `createModuleHotContext(`.
fn module_ids(chunk: &str) -> Vec<String> {
    chunk
        .split("createModuleHotContext(")
        .skip(1)
        .filter_map(|rest| rest.trim_start().strip_prefix('"').and_then(|rest| rest.split('"').next()).map(String::from))
        .collect()
}

/// Spec 8 and 5d spec 9: the dev footer is in each module of app and package source, and in no module of
/// `node_modules`.
#[tokio::test]
async fn n4_the_footer_is_only_in_app_and_package_source() {
    let app = App::new();
    for platform in PLATFORMS {
        let (dev, task) = DevNative::start(&app.root, refresh_options(platform, true)).await.unwrap();
        let chunk = &output(platform, &task).chunk;
        assert!(module_text(chunk, "app/index.tsx").contains(".ferrobaseEnd()"), "{platform}: no footer in app/index.tsx");
        let packages: Vec<String> = module_ids(chunk).into_iter().filter(|id| id.contains("node_modules/")).collect();
        assert!(packages.len() > 100, "{platform}: {} modules of node_modules", packages.len());
        for id in &packages {
            assert!(!module_text(chunk, id).contains(".ferrobaseEnd()"), "{platform}: a footer in {id}");
        }
        dev.close().await.unwrap();
    }
}

/// Spec 10: with Fast Refresh off, the chunk has no refresh registration, no footer and no preamble.
#[tokio::test]
async fn n4_with_fast_refresh_off_the_chunk_has_no_refresh_code() {
    let app = App::new();
    for platform in PLATFORMS {
        let (dev, task) = DevNative::start(&app.root, refresh_options(platform, false)).await.unwrap();
        let chunk = &output(platform, &task).chunk;
        // The dev runtime defines `ferrobaseEnd() {}`; a footer calls it on a module's hot context.
        // The preamble's own statement (the lab app/dev.tsx reads the global, so the name alone is in the chunk).
        for unwanted in ["$RefreshReg$(", ".ferrobaseEnd()", "ferrobase-native-preamble", "__ferrobase_refresh_hook = "] {
            assert!(!chunk.contains(unwanted), "{platform}: the chunk has {unwanted}");
        }
        assert_eq!(dev.refresh_copies_for_tests(), 1, "{platform}: React Native's own copy is still one");
        dev.close().await.unwrap();
    }
}

// N6: the source map of a native dev bundle and of a patch, through the SWC steps, React Compiler and the lowering step.

fn map_options(platform: Platform) -> NativeDevOptions {
    NativeDevOptions { maps: true, fast_refresh: true, ..options(platform) }
}

/// The 0-based line and the column (in bytes, the texts are ASCII there) of the first `needle` in `text`.
fn position_of(text: &str, needle: &str) -> (u32, u32) {
    position_at(text, text.find(needle).unwrap_or_else(|| panic!("no {needle} in the text")))
}

/// The 0-based line and the column (in bytes) of the byte `at` of `text`.
fn position_at(text: &str, at: usize) -> (u32, u32) {
    let line = text[..at].matches('\n').count();
    let column = at - text[..at].rfind('\n').map_or(0, |end| end + 1);
    (u32::try_from(line).unwrap(), u32::try_from(column).unwrap())
}

/// The source name, the 1-based source line and the 0-based source column of the generated place (0-based `line`,
/// `column`) in `map`.
fn source_place(map: &str, line: u32, column: u32) -> (String, u32, u32) {
    let map = oxc_sourcemap::SourceMap::from_json_string(map).unwrap();
    let table = map.generate_lookup_table();
    let token = map.lookup_token(&table, line, column).unwrap_or_else(|| panic!("no token at {line}:{column}"));
    let source = token.get_source_id().and_then(|id| map.get_source(id)).unwrap_or_default().to_string();
    (source, token.get_src_line() + 1, token.get_src_col())
}

/// The source name and the 1-based source line of the generated place (0-based `line`, `column`) in `map`.
fn source_position(map: &str, line: u32, column: u32) -> (String, u32) {
    let (source, line, _) = source_place(map, line, column);
    (source, line)
}

/// The source of the generated place of `needle` (its first place) in `text`.
fn source_of(text: &str, map: &str, needle: &str) -> (String, u32) {
    let (line, column) = position_of(text, needle);
    source_position(map, line, column)
}

/// The bundle as a phone gets it (the head line, then the lowered text) and its map.
fn bundle_and_map(platform: Platform, task: &NativeTask) -> (String, String) {
    let out = output(platform, task);
    let chunk_map = out.map.as_deref().unwrap_or_else(|| panic!("{platform}: the chunk has no map"));
    let (lowered, map) = lower_mapped(&out.chunk, Some(chunk_map)).unwrap();
    (format!("{HEAD_LINE}\n{lowered}"), map.unwrap_or_else(|| panic!("{platform}: the lowered text has no map")))
}

/// Writes `line` into the app file `file` after the first line that starts with `after`, and gives its 1-based line.
fn insert_line(app: &App, file: &str, after: &str, line: &str) -> u32 {
    let text = app.read(file);
    let mut lines: Vec<&str> = text.lines().collect();
    let at = lines.iter().position(|l| l.starts_with(after)).unwrap_or_else(|| panic!("no line {after} in {file}"));
    lines.insert(at + 1, line);
    app.write(file, format!("{}\n", lines.join("\n")));
    u32::try_from(at + 2).unwrap()
}

/// The guard of the native dev build follows the `server` of the compiled manifest that the options carry in the watch.
#[tokio::test]
async fn n2_a_file_of_the_manifest_server_graph_is_refused() {
    let entries =
        ferrobase_build::ServerEntries::from([("notes".to_string(), ferrobase_build::ServerStart::of(Some("src/main.ts"), None))]);
    for platform in PLATFORMS {
        let app = App::new();
        app.write("packages/notes/src/main.ts", "import './lib/secret'\n");
        app.write("packages/notes/src/lib/secret.ts", "export const secret = 'MARKER_SERVER_ONLY'\n");
        app.write(
            "app/srv.tsx",
            "import { secret } from '../packages/notes/src/lib/secret'\nexport default function Page() { return secret }\n",
        );
        let options =
            NativeDevOptions { watch: ferrobase_build::CompileWatch::default().with_server_entries(entries.clone()), ..options(platform) };
        let (dev, task) = DevNative::start(&app.root, options).await.unwrap();
        let Err(errors) = &task.build else { panic!("{platform}: the task built; it must fail") };
        assert!(errors.iter().any(|e| e.code == "server_code_imported"), "{platform}: {errors:#?}");
        dev.close().await.unwrap();
    }
}

#[tokio::test]
async fn n6_a_throw_in_a_compiled_component_maps_to_its_line() {
    let app = App::new();
    let line = insert_line(&app, "app/memo.tsx", "function Compiled() {", "    if (globalThis.__n6) throw new Error('N6_COMPILED')");
    let (dev, task) = DevNative::start(&app.root, map_options(Platform::Ios)).await.unwrap();
    let (bundle, map) = bundle_and_map(Platform::Ios, &task);
    assert_eq!(source_of(&bundle, &map, "\"N6_COMPILED\""), ("app/memo.tsx".to_string(), line));
    dev.close().await.unwrap();
}

#[tokio::test]
async fn n6_a_throw_in_a_worklet_file_maps_to_its_line() {
    let app = App::new();
    let line = insert_line(&app, "app/worklet.tsx", "function Box(", "    if (globalThis.__n6) throw new Error('N6_WORKLET')");
    let (dev, task) = DevNative::start(&app.root, map_options(Platform::Ios)).await.unwrap();
    let (bundle, map) = bundle_and_map(Platform::Ios, &task);
    assert_eq!(source_of(&bundle, &map, "\"N6_WORKLET\""), ("app/worklet.tsx".to_string(), line));
    dev.close().await.unwrap();
}

/// G39: the Hermes lowering turns an async function into a generator; a throw in its body still maps to its line.
#[tokio::test]
async fn n6_a_throw_in_an_async_function_maps_to_its_line() {
    let app = App::new();
    app.write(
        "lib/async-n6.ts",
        "export async function asyncN6(value: number) {\n    await null\n    if (globalThis.__n6) throw new Error('N6_ASYNC')\n    return value\n}\n",
    );
    let index = app.read("app/index.tsx");
    app.write("app/index.tsx", format!("import {{ asyncN6 }} from '../lib/async-n6'\n{index}\nexport const n6Async = asyncN6(1)\n"));
    let (dev, task) = DevNative::start(&app.root, map_options(Platform::Ios)).await.unwrap();
    let (bundle, map) = bundle_and_map(Platform::Ios, &task);
    assert!(!bundle.contains("async function asyncN6"), "the async function is not lowered");
    assert_eq!(source_of(&bundle, &map, "\"N6_ASYNC\""), ("lib/async-n6.ts".to_string(), 3));
    dev.close().await.unwrap();
}

#[tokio::test]
async fn n6_a_line_of_a_flow_file_maps_to_its_line() {
    let app = App::new();
    app.write(
        "lib/flow-sample.js",
        "// @flow\nexport function flowSample(value: number): string {\n    return 'N6_FLOW' + String(value);\n}\n",
    );
    let index = app.read("app/index.tsx");
    app.write(
        "app/index.tsx",
        format!("import {{ flowSample }} from '../lib/flow-sample'\n{index}\nexport const n6Flow = flowSample(1)\n"),
    );
    let (dev, task) = DevNative::start(&app.root, map_options(Platform::Ios)).await.unwrap();
    let (bundle, map) = bundle_and_map(Platform::Ios, &task);
    assert!(!bundle.contains("flowSample(value: number)"), "the Flow types are not stripped");
    assert_eq!(source_of(&bundle, &map, "\"N6_FLOW\""), ("lib/flow-sample.js".to_string(), 3));
    dev.close().await.unwrap();
}

#[tokio::test]
async fn n6_a_codegen_spec_file_still_maps() {
    let app = App::new();
    let (dev, task) = DevNative::start(&app.root, map_options(Platform::Ios)).await.unwrap();
    let (bundle, map) = bundle_and_map(Platform::Ios, &task);
    // The codegen replaces the default export of `ScreenNativeComponent.ts` with its view config: the component name
    // of the view config, in that module's text, maps into that file.
    let module = bundle
        .match_indices("createModuleHotContext(\"")
        .map(|(at, _)| at)
        .find(|at| bundle[*at..].split(')').next().is_some_and(|call| call.ends_with("/src/fabric/ScreenNativeComponent.ts\"")))
        .expect("the spec module is in the bundle");
    let at = module + bundle[module..].find("\"RNSScreen\"").expect("the view config's name in the spec module");
    let (line, column) = position_at(&bundle, at);
    let (source, source_line, source_column) = source_place(&map, line, column);
    assert!(source.contains("react-native-screens") && source.ends_with("src/fabric/ScreenNativeComponent.ts"), "{source}");
    // Review 7, item 7: the place of the default export that the view config replaces, line and column.
    let spec = std::fs::read_to_string(fixture().join("node_modules/react-native-screens/src/fabric/ScreenNativeComponent.ts")).unwrap();
    let (export_line, export_column) = position_of(&spec, "export default codegenNativeComponent");
    assert_eq!((source_line, source_column), (export_line + 1, export_column), "{source}");
    dev.close().await.unwrap();
}

#[tokio::test]
async fn n6_a_patch_maps_through_the_lowering_step() {
    let app = App::new();
    let (dev, _) = DevNative::start(&app.root, map_options(Platform::Ios)).await.unwrap();
    dev.register_client(CLIENT).await;
    let line = insert_line(&app, "app/memo.tsx", "function Compiled() {", "    if (globalThis.__n6) throw new Error('N6_PATCH')");
    let task = dev.change(&[update(app.root.join("app/memo.tsx"))]).await;
    output(Platform::Ios, &task);
    let patch = the_patch(Platform::Ios, &task);
    let map = patch.map.as_deref().expect("the patch has a map");
    assert_eq!(source_of(&patch.code, map, "\"N6_PATCH\""), ("app/memo.tsx".to_string(), line));
    dev.close().await.unwrap();
}

/// Spec 8: the head line is line 1 of a bundle and the notice line is line 2; the map counts both, and maps neither.
#[tokio::test]
async fn n6_the_head_line_and_the_notice_line_move_each_line_by_two() {
    let app = App::new();
    let line =
        insert_line(&app, "app/index.tsx", "export default function Home() {", "    if (globalThis.__n6) throw new Error('N6_HOME')");
    let (dev, task) = DevNative::start(&app.root, map_options(Platform::Ios)).await.unwrap();
    let (bundle, map) = bundle_and_map(Platform::Ios, &task);
    assert!(bundle.lines().nth(1).is_some_and(|l| l.starts_with("// Copied from vxrn")), "line 2 is not the notice line");
    assert_eq!(source_of(&bundle, &map, "\"N6_HOME\""), ("app/index.tsx".to_string(), line));
    let parsed = oxc_sourcemap::SourceMap::from_json_string(&map).unwrap();
    assert!(parsed.get_tokens().all(|token| token.get_dst_line() >= 2), "a token maps the head line or the notice line");
    dev.close().await.unwrap();
}

/// Spec 7 and the Global Constraints: no source name of a map is absolute, and an app file is named relative to the app.
#[tokio::test]
async fn n6_no_source_name_is_absolute_or_has_two_dots_at_the_start_for_an_app_file() {
    let app = App::new();
    let (dev, task) = DevNative::start(&app.root, map_options(Platform::Ios)).await.unwrap();
    let (_, map) = bundle_and_map(Platform::Ios, &task);
    let parsed = oxc_sourcemap::SourceMap::from_json_string(&map).unwrap();
    let sources: Vec<&str> = parsed.get_sources().collect();
    assert!(sources.iter().all(|s| !s.starts_with('/') && !s.contains(":\\")), "an absolute source: {sources:?}");
    for file in ["app/index.tsx", "app/memo.tsx", "app/_layout.tsx", "lib/app-log.ts"] {
        assert!(sources.contains(&file), "no source {file}: {sources:?}");
    }
    assert!(
        !sources.iter().any(|s| s.starts_with("../") && (s.contains("/app/") || s.contains("/lib/")) && !s.contains("node_modules")),
        "{sources:?}"
    );
    dev.close().await.unwrap();
}
