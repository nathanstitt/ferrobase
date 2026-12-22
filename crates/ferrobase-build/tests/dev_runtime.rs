//! The runtime part of the dev client (`src/dev/runtime.js`, spec 13) in QuickJS: the entry of a real dev build runs
//! with it, and it talks to the shell only through the contract of `tools/dev-client/types.d.ts`.
use std::path::{Path, PathBuf};

use ferrobase_build::ReactCompiler;
use ferrobase_build::dev::{ChangeKind, ClientUpdate, DEV_RUNTIME, DevOptions, DevOutput, DevWeb, FileChange, Patch, Task};
use rquickjs::{CatchResultExt, Context, Module, Runtime};

/// The client id of the page in the harness: a UUID, as the shell makes it.
const CLIENT: &str = "6f1c2b9e-4a7d-4e2f-9b3a-0c5d8e7f1a2b";

/// The modules of the entry of `tests/fixture-dev-plain`, in the order in which they run first.
const FIRST_RUNS: [&str; 10] =
    ["leaf.js", "connects.js", "a.js", "b.js", "cycle2.js", "cycle1.js", "hook.js", "Comp.jsx", "Mixed.jsx", "main.js"];

/// A copy of a fixture in a temporary directory, by its canonical path. Its `node_modules` is a link to the example
/// app's, so the build finds `react-refresh` (Fast Refresh is off with no `react-refresh`, spec 9).
struct App {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl App {
    /// A copy of `tests/fixture-dev-plain`.
    fn new() -> Self {
        Self::of("tests/fixture-dev-plain")
    }

    /// A copy of the fixture `fixture` (a directory of files, relative to the crate).
    fn of(fixture: &str) -> Self {
        let dir = ferrobase_testlog::private_tempdir();
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        for entry in std::fs::read_dir(manifest.join(fixture)).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), dir.path().join(entry.file_name())).unwrap();
        }
        let modules = manifest.join("../../example/node_modules").canonicalize().unwrap();
        std::os::unix::fs::symlink(modules, dir.path().join("node_modules")).unwrap();
        let root = dir.path().canonicalize().unwrap();
        Self { _dir: dir, root }
    }
}

fn options(fast_refresh: bool) -> DevOptions {
    DevOptions { fast_refresh, react_compiler: ReactCompiler::Off, ..DevOptions::default() }
}

/// The output of a task that built.
fn output(task: &Task) -> &DevOutput {
    match &task.build {
        Ok(output) => output,
        Err(errors) => panic!("the build failed: {errors:#?}"),
    }
}

/// The shell of the harness: it records what the runtime asks of it.
const SHELL: &str = r"
globalThis.__ferrobase_dev__ = {
    client: '6f1c2b9e-4a7d-4e2f-9b3a-0c5d8e7f1a2b', build: 1, frames: [], loads: [], reloads: [], errors: [],
    send(f) { this.frames.push(f) },
    load(u) { this.loads.push(u); return Promise.resolve() },
    reload(r) { this.reloads.push(r) },
    showError(k, e) { this.errors.push([k, e]) },
};
";

/// The globals that the refresh script and the dev runtime set in a page with Fast Refresh.
const REFRESH_GLOBALS: &str = r"
globalThis.$RefreshReg$ = () => {};
globalThis.$RefreshSig$ = () => () => {};
";

/// A QuickJS context with the shell of the harness.
struct Page {
    _runtime: Runtime,
    context: Context,
}

impl Page {
    fn new(prelude: &str) -> Self {
        let runtime = Runtime::new().unwrap();
        let context = Context::full(&runtime).unwrap();
        context.with(|ctx| {
            ctx.eval::<(), _>(SHELL).catch(&ctx).unwrap();
            ctx.eval::<(), _>(prelude).catch(&ctx).unwrap();
        });
        Self { _runtime: runtime, context }
    }

    /// Runs the entry chunk of `output` as a module, with each job it queues. Each other chunk of `output` is declared
    /// first by its path (`assets/<name>`), so that the entry's imports of them resolve as in a page.
    fn run_entry(&self, output: &DevOutput) {
        self.context.with(|ctx| {
            // QuickJS frees a declared module with its last handle, so each handle lives until the entry ran.
            // A declare resolves the imports of the module, so Rolldown's runtime chunk, which imports nothing, is first.
            let mut chunks: Vec<&String> = output.files.keys().filter(|name| name.ends_with(".js") && **name != output.entry).collect();
            chunks.sort_by_key(|name| !name.ends_with("/chunk-rolldown-runtime.js"));
            let mut declared = Vec::new();
            for name in chunks {
                declared.push(Module::declare(ctx.clone(), name.as_str(), output.files[name].to_vec()).catch(&ctx).unwrap());
            }
            let promise = Module::evaluate(ctx.clone(), output.entry.as_str(), output.files[&output.entry].to_vec()).catch(&ctx).unwrap();
            promise.finish::<()>().catch(&ctx).unwrap();
        });
    }

    /// Runs `code` as the module `name` (the refresh script of the dev page), with each job it queues.
    fn run_module(&self, name: &str, code: &str) {
        self.context.with(|ctx| {
            let promise = Module::evaluate(ctx.clone(), name, code.as_bytes().to_vec()).catch(&ctx).unwrap();
            promise.finish::<()>().catch(&ctx).unwrap();
        });
    }

    /// Runs the script `code` (a patch).
    fn run_script(&self, code: &str) {
        self.context.with(|ctx| ctx.eval::<(), _>(code).catch(&ctx).unwrap());
    }

    /// The value of the expression `code`, as JSON.
    fn json(&self, code: &str) -> serde_json::Value {
        self.context.with(|ctx| {
            let text: String = ctx.eval(format!("JSON.stringify({code})")).catch(&ctx).unwrap();
            serde_json::from_str(&text).unwrap()
        })
    }

    /// Runs the expression `code`, which gives a promise, to its end.
    fn wait(&self, code: &str) {
        self.context.with(|ctx| {
            let promise: rquickjs::Promise = ctx.eval(code).catch(&ctx).unwrap();
            promise.finish::<()>().catch(&ctx).unwrap();
        });
    }
}

/// A dev build of the fixture with `main.js` as its entry, the page `CLIENT` registered, and a page that ran the entry.
async fn started(fast_refresh: bool, prelude: &str) -> (App, DevWeb, Page, String) {
    let app = App::new();
    let (dev, task) = DevWeb::start_plain_for_tests(&app.root, "main.js", options(fast_refresh)).await.unwrap();
    let output = output(&task);
    dev.register_client(CLIENT).await;
    let page = Page::new(prelude);
    page.run_entry(output);
    // The code of the build: each chunk.
    let code: Vec<String> = output
        .files
        .iter()
        .filter(|(name, _)| name.ends_with(".js"))
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
        .collect();
    (app, dev, page, code.join("\n"))
}

#[tokio::test]
async fn the_entry_runs_and_each_module_is_registered() {
    let (_app, _dev, page, _) = started(false, "").await;
    assert_eq!(page.json("__rolldown_runtime__.isExecuted('main.js')"), true);
    assert_eq!(page.json("__rolldown_runtime__.isExecuted('a.js')"), true);
    assert_eq!(page.json("__rolldown_runtime__.clientId"), CLIENT);
    // The modules ran, each one time, in import order.
    assert_eq!(page.json("globalThis.__runs"), serde_json::json!(FIRST_RUNS));
    // The runtime is the one of the dev client.
    assert_eq!(page.json("__rolldown_runtime__.constructor.name"), "FerrobaseDevRuntime");
}

#[tokio::test]
async fn a_patch_reports_its_delivery() {
    let (app, dev, page, _) = started(false, "").await;
    let leaf = app.root.join("leaf.js");
    std::fs::write(&leaf, "(globalThis.__runs ??= []).push('leaf.js');\n\nexport const leaf = 'leaf 2';\n").unwrap();
    let task = dev.change(&[FileChange { path: leaf, kind: ChangeKind::Update }]).await;
    let patch = match task.updates.as_slice() {
        [ClientUpdate::Patch { client, patch }] if client == CLIENT => patch.clone(),
        other => panic!("the page must get one patch: {other:#?}"),
    };
    assert!(patch.changed_ids.iter().any(|id| id == "leaf.js"), "{:?}", patch.changed_ids);
    assert_eq!(page.json("__ferrobase_dev__.frames"), serde_json::json!([]));
    page.run_script(&patch.code);
    assert_eq!(page.json("__ferrobase_dev__.frames"), serde_json::json!([{ "t": "delivered", "file": patch.file }]));
    // The patch registered its factory and ran no module: the walk is the work of stage 2.
    assert_eq!(page.json("__rolldown_runtime__.hasFactory('leaf.js')"), true);
    assert_eq!(page.json("globalThis.__runs.length"), FIRST_RUNS.len());
}

#[tokio::test]
async fn a_lazy_request_asks_the_shell_for_the_chunk() {
    let (app, dev, page, _) = started(false, "").await;
    assert_eq!(page.json("__ferrobase_dev__.loads"), serde_json::json!([]));
    // The shell of the harness loads nothing, so the module of the request has no factory: the promise rejects.
    page.wait("__rolldown_runtime__.loadExports('main.js').later().catch((error) => { globalThis.__lazyError = String(error) })");
    let loads = page.json("__ferrobase_dev__.loads");
    // The page sees the id relative to the app (D31).
    let proxy = "lazy.js?rolldown-lazy=1".to_string();
    let _ = &app;
    let encoded = page.json(&format!("encodeURIComponent({})", serde_json::Value::String(proxy.clone())));
    let expected = format!("/__ferrobase/dev/lazy?id={}&client={CLIENT}", encoded.as_str().unwrap());
    assert_eq!(loads, serde_json::json!([expected]));
    assert!(page.json("globalThis.__lazyError").as_str().unwrap().contains("lazy.js"), "{}", page.json("globalThis.__lazyError"));
    // The server accepts the id that the runtime asks for.
    let chunk = dev.lazy(&proxy, CLIENT).await.unwrap_or_else(|error| panic!("the engine does not know {proxy}: {error:?}"));
    assert!(chunk.code.contains("lazy.js"), "{}", chunk.code);
}

#[tokio::test]
async fn a_hot_context_has_the_five_members() {
    let (_app, _dev, page, _) = started(false, "").await;
    let context = "__rolldown_runtime__.contexts.get('a.js')";
    let kinds = page.json(&format!(
        "(() => {{ const c = {context}; return [typeof c.accept, typeof c.dispose, typeof c.data, typeof c.invalidate, typeof c.ferrobaseEnd] }})()"
    ));
    assert_eq!(kinds, serde_json::json!(["function", "function", "object", "function", "function"]));
    // `a.js` called `accept()` one time; the context of an id is one object.
    assert_eq!(page.json(&format!("{context}.accepts.length")), 1);
    assert_eq!(page.json(&format!("{context} === __rolldown_runtime__.createModuleHotContext('a.js')")), true);
    // `dispose` records its function (after the one that `a.js` gave).
    assert_eq!(
        page.json(&format!("(() => {{ const f = () => {{}}; {context}.dispose(f); return {context}.disposers.length === 2 && {context}.disposers[1] === f }})()")),
        true
    );
    assert_eq!(page.json(&format!("{context}.ferrobaseEnd() === undefined")), true);
    let shell = "[__ferrobase_dev__.frames, __ferrobase_dev__.loads, __ferrobase_dev__.reloads, __ferrobase_dev__.errors]";
    assert_eq!(page.json(shell), serde_json::json!([[], [], [], []]));
    assert_eq!(page.json(&format!("{context}.invalidate() === undefined")), true);
    assert_eq!(page.json("__ferrobase_dev__.reloads"), serde_json::json!(["invalidate a.js"]));
}

/// `text` with its comments removed; strings, template texts and regular expressions are kept as they are.
fn without_comments(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            '/' if next == Some('/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if next == Some('*') => {
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                    i += 1;
                }
                i += 2;
            }
            '\'' | '"' | '`' => {
                out.push(c);
                i += 1;
                while i < chars.len() && chars[i] != c {
                    if chars[i] == '\\' {
                        out.push(chars[i]);
                        i += 1;
                    }
                    out.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

#[test]
fn the_runtime_text_names_no_window_no_document_and_no_import() {
    let code = without_comments(DEV_RUNTIME);
    // The test of the test: the comments go, the code stays.
    assert!(without_comments("a /* window */ b // document\nc 'x // y'").eq("a  b \nc 'x // y'"));
    assert!(code.contains("class FerrobaseDevRuntime extends DevRuntime"), "{code}");
    let words: Vec<&str> = code.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).collect();
    for name in ["window", "document", "location"] {
        assert!(!words.contains(&name), "the runtime names `{name}`:\n{code}");
    }
    for text in ["import ", "export ", "import("] {
        assert!(!code.contains(text), "the runtime has `{text}`:\n{code}");
    }
}

/// The prelude of the React test: a spy on the runtime's `refreshRegister` (set when Rolldown's runtime module makes
/// `__rolldown_runtime__`, before any module runs), and a `console` that keeps each error and warning (QuickJS has
/// none).
const REACT_PRELUDE: &str = r"
globalThis.__registered = [];
Object.defineProperty(globalThis, '__rolldown_runtime__', {
    configurable: true,
    get() { return globalThis.__runtime },
    set(runtime) {
        globalThis.__runtime = runtime;
        const register = runtime.refreshRegister.bind(runtime);
        runtime.refreshRegister = (type, name) => {
            globalThis.__registered.push([typeof type, name]);
            return register(type, name);
        };
    },
});
globalThis.__console = [];
globalThis.console = {
    error(...parts) { globalThis.__console.push(parts.map(String).join(' ')) },
    warn(...parts) { globalThis.__console.push(parts.map(String).join(' ')) },
    log() {}, info() {}, debug() {},
};
";

/// Required by the review of Task 14 (Tasks 27 and 28), and the blocker fix of Task 30 (spec 22): the refresh script
/// with the real `react-refresh` (the example's) runs as a module before the entry, as the dev page has it. It puts the
/// refresh runtime into React's global hook and keeps it for the dev runtime, which takes it when it starts;
/// `$RefreshReg$` reaches the runtime for the component of app code, and no exception goes out (an exception fails
/// `run_entry`) and nothing is written to the console. The entry holds no preamble.
#[tokio::test]
async fn the_refresh_script_and_react_refresh_run_with_this_runtime() {
    let app = App::of("tests/fixture-dev-react");
    let (dev, task) = DevWeb::start_plain_for_tests(&app.root, "main.jsx", options(true)).await.unwrap();
    assert!(dev.fast_refresh(), "the app has react-refresh: Fast Refresh is on");
    let script = dev.refresh_script().expect("a build with Fast Refresh has a refresh script");
    let output = output(&task);
    assert!(!String::from_utf8_lossy(&output.files[&output.entry]).contains("ferrobase-preamble"), "the entry has a preamble");
    let page = Page::new(REACT_PRELUDE);
    page.run_module("refresh.js", &script);
    page.run_entry(output);
    assert_eq!(page.json("globalThis.__runs"), serde_json::json!(["Comp.jsx", "main.jsx"]));
    // The component of app code reached the runtime through `$RefreshReg$`.
    assert_eq!(page.json("globalThis.__registered"), serde_json::json!([["function", "Comp"]]));
    // The runtime holds React's refresh runtime, which the refresh script put into React's global hook.
    let refresh = "__rolldown_runtime__.refresh";
    assert_eq!(page.json(&format!("typeof {refresh}.performReactRefresh")), "function");
    assert_eq!(page.json(&format!("$RefreshSig$ === {refresh}.createSignatureFunctionForTransform")), true);
    assert_eq!(page.json("typeof __REACT_DEVTOOLS_GLOBAL_HOOK__.inject"), "function");
    assert_eq!(page.json("'__hookInjected' in globalThis"), false, "the mark of the deleted spike test is gone");
    assert_eq!(page.json("globalThis.__console"), serde_json::json!([]));
    let shell = "[__ferrobase_dev__.reloads, __ferrobase_dev__.errors]";
    assert_eq!(page.json(shell), serde_json::json!([[], []]));
}

#[tokio::test]
async fn a_build_with_fast_refresh_runs_with_this_runtime() {
    let (_app, _dev, page, entry) = started(true, REFRESH_GLOBALS).await;
    // The dev footer is in each module of the entry (all but `lazy.js`), so each calls `ferrobaseEnd()`.
    assert_eq!(entry.matches(".ferrobaseEnd();").count(), FIRST_RUNS.len(), "{entry}");
    assert_eq!(page.json("globalThis.__runs.length"), FIRST_RUNS.len());
    assert_eq!(page.json("[...__rolldown_runtime__.contexts.keys()].sort()").as_array().unwrap().len(), FIRST_RUNS.len());
}

// The Fast Refresh rules of spec 11 (Task 28).

/// The prelude of the Fast Refresh tests. The shell's `load` evaluates the code that the test stored under the URL (a
/// URL with no stored code rejects). A stub refresh runtime goes to the dev runtime when Rolldown's runtime module makes
/// it, before any module runs, as the refresh script of a page gives it.
const FAST_PRELUDE: &str = r"
globalThis.__ferrobase_dev__.patches = {};
globalThis.__ferrobase_dev__.load = function (url) {
    this.loads.push(url);
    const code = this.patches[url];
    if (code === undefined) return Promise.reject(new Error('no patch at ' + url));
    (0, eval)(code);
    return Promise.resolve();
};
globalThis.$RefreshSig$ = () => () => {};
globalThis.__refresh = {
    registered: [],
    refreshes: 0,
    register(t, id) { this.registered.push(id) },
    performReactRefresh() { this.refreshes++ },
    isLikelyComponentType: (t) => typeof t === 'function' && /^[A-Z]/.test(t.name),
    createSignatureFunctionForTransform: () => () => {},
};
Object.defineProperty(globalThis, '__rolldown_runtime__', {
    configurable: true,
    get() { return globalThis.__runtime },
    set(runtime) {
        globalThis.__runtime = runtime;
        runtime.setRefresh(globalThis.__refresh);
    },
});
";

/// The prelude of a native host (ruling for part 5e): the refresh runtime is in `__ferrobase_refresh__` only after
/// Rolldown's runtime chunk made the dev runtime (a native preamble is the entry's first import), and no one calls
/// `setRefresh`. The shell's `load` is that of [`FAST_PRELUDE`].
const LATE_REFRESH_PRELUDE: &str = r"
globalThis.__ferrobase_dev__.patches = {};
globalThis.__ferrobase_dev__.load = function (url) {
    this.loads.push(url);
    const code = this.patches[url];
    if (code === undefined) return Promise.reject(new Error('no patch at ' + url));
    (0, eval)(code);
    return Promise.resolve();
};
globalThis.$RefreshSig$ = () => () => {};
globalThis.__refresh = {
    registered: [],
    refreshes: 0,
    register(t, id) { this.registered.push(id) },
    performReactRefresh() { this.refreshes++ },
    isLikelyComponentType: (t) => typeof t === 'function' && /^[A-Z]/.test(t.name),
    createSignatureFunctionForTransform: () => () => {},
};
Object.defineProperty(globalThis, '__rolldown_runtime__', {
    configurable: true,
    get() { return globalThis.__runtime },
    set(runtime) {
        globalThis.__runtime = runtime;
        globalThis.__ferrobase_refresh__ = globalThis.__refresh;
    },
});
";

/// Ruling for part 5e: the dev runtime reads `__ferrobase_refresh__` when it first needs it, not when its chunk
/// starts. A refresh runtime that a native preamble sets after the runtime chunk started still registers each component
/// of the first run, and a component change refreshes.
#[tokio::test]
async fn a_refresh_runtime_set_after_the_runtime_started_still_refreshes() {
    let (app, dev, page, _) = started(true, LATE_REFRESH_PRELUDE).await;
    assert_eq!(page.json("globalThis.__runs"), serde_json::json!(FIRST_RUNS));
    assert_eq!(
        page.json("__rolldown_runtime__.refresh === globalThis.__refresh"),
        true,
        "the runtime did not take the late refresh runtime"
    );
    assert!(
        page.json("__refresh.registered").as_array().unwrap().iter().any(|id| id == "Comp.jsx Comp"),
        "the component of the first run is not registered: {}",
        page.json("__refresh.registered")
    );
    assert_eq!(page.apply(&patch(&app, &dev, "Comp.jsx", COMP_TWO).await), "refresh");
    assert_eq!(page.json("__refresh.refreshes"), 1);
    assert_eq!(page.json("__rolldown_runtime__.loadExports('Comp.jsx').Comp()"), "label 1 2");
    page.assert_stayed();
}

/// A page with Fast Refresh that ran the entry of the plain fixture.
async fn fast() -> (App, DevWeb, Page) {
    let (app, dev, page, _) = started(true, FAST_PRELUDE).await;
    assert_eq!(page.json("globalThis.__runs"), serde_json::json!(FIRST_RUNS));
    (app, dev, page)
}

/// Writes `text` to the file `name` of the app and gives the patch of the page.
async fn patch(app: &App, dev: &DevWeb, name: &str, text: &str) -> Patch {
    let path = app.root.join(name);
    std::fs::write(&path, text).unwrap();
    let task = dev.change(&[FileChange { path, kind: ChangeKind::Update }]).await;
    match task.updates.as_slice() {
        [ClientUpdate::Patch { client, patch }] if client == CLIENT => patch.clone(),
        other => panic!("the page must get one patch for {name}: {other:#?}"),
    }
}

/// The URL of a patch on the dev server.
fn url(patch: &Patch) -> String {
    format!("/__ferrobase/dev/payload/{}", patch.file)
}

impl Page {
    /// Calls `applyJs` with `url`, `seq` and `changed_ids`, and gives its result.
    fn apply_js(&self, url: &str, seq: u32, changed_ids: &[String]) -> serde_json::Value {
        let js = serde_json::json!({ "url": url, "seq": seq, "changedIds": changed_ids });
        self.wait(&format!("__rolldown_runtime__.applyJs({js}).then((result) => {{ globalThis.__result = result }})"));
        self.json("globalThis.__result")
    }

    /// Stores the code of `patch` under its URL and calls `applyJs` for it.
    fn apply(&self, patch: &Patch) -> serde_json::Value {
        let code = serde_json::Value::String(patch.code.clone());
        let at = serde_json::Value::String(url(patch));
        self.context.with(|ctx| ctx.eval::<(), _>(format!("__ferrobase_dev__.patches[{at}] = {code};")).catch(&ctx).unwrap());
        self.apply_js(&url(patch), patch.seq, &patch.changed_ids)
    }

    /// The modules that ran after the first `from` runs.
    fn runs_after(&self, from: usize) -> serde_json::Value {
        self.json(&format!("globalThis.__runs.slice({from})"))
    }

    /// The number of `performReactRefresh` calls.
    fn refreshes(&self) -> serde_json::Value {
        self.json("globalThis.__refresh.refreshes")
    }

    /// Asserts that `result` is a reload that went through the shell one time, with no error: an exception in the walk
    /// cannot pass as a reload. The reason of the reload has the text `why`.
    fn assert_reload(&self, result: &serde_json::Value, why: &str) {
        assert_eq!(result, "reload");
        let reloads = self.json("__ferrobase_dev__.reloads");
        assert_eq!(page_len(self, "__ferrobase_dev__.reloads"), 1, "{reloads}");
        assert!(reloads[0].as_str().unwrap().contains(why), "the reason must have `{why}`: {reloads}");
        assert_eq!(self.json("__ferrobase_dev__.errors"), serde_json::json!([]));
    }

    /// Asserts that the page did not reload and showed no error.
    fn assert_stayed(&self) {
        assert_eq!(self.json("[__ferrobase_dev__.reloads, __ferrobase_dev__.errors]"), serde_json::json!([[], []]));
    }
}

fn page_len(page: &Page, code: &str) -> usize {
    page.json(&format!("{code}.length")).as_u64().unwrap().try_into().unwrap()
}

const A_TWO: &str = "import { leaf } from './leaf.js';
import { connects } from './connects.js';

(globalThis.__runs ??= []).push('a.js');
(globalThis.__aData ??= []).push(import.meta.hot.data.n ?? null);

export const a = 'a 2' + leaf + connects;

import.meta.hot.dispose((data) => {
    data.n = (data.n ?? 0) + 1;
});
import.meta.hot.accept();
";

#[tokio::test]
async fn a_self_accepting_module_runs_again() {
    let (app, dev, page) = fast().await;
    let result = page.apply(&patch(&app, &dev, "a.js", A_TWO).await);
    assert_eq!(result, "refresh");
    assert_eq!(page.runs_after(FIRST_RUNS.len()), serde_json::json!(["a.js"]));
    assert_eq!(page.refreshes(), 1);
    assert_eq!(page.json("__rolldown_runtime__.loadExports('a.js').a"), "a 2leaf 1 connects 1");
    page.assert_stayed();
}

#[tokio::test]
async fn a_component_module_is_a_boundary() {
    let (app, dev, page) = fast().await;
    assert_eq!(page.json("__refresh.registered"), serde_json::json!(["Comp.jsx Comp", "Mixed.jsx Mixed"]));
    let text = COMP_TWO;
    let result = page.apply(&patch(&app, &dev, "Comp.jsx", text).await);
    assert_eq!(result, "refresh");
    assert_eq!(page.runs_after(FIRST_RUNS.len()), serde_json::json!(["Comp.jsx"]));
    assert_eq!(page.json("__refresh.registered.slice(2)"), serde_json::json!(["Comp.jsx Comp"]));
    assert_eq!(page.refreshes(), 1);
    page.assert_stayed();
}

#[tokio::test]
async fn a_change_below_a_boundary_runs_the_chain() {
    let (app, dev, page) = fast().await;
    let hook = "(globalThis.__runs ??= []).push('hook.js');

export function useLabel() {
    return 'label 2';
}
";
    assert_eq!(page.apply(&patch(&app, &dev, "hook.js", hook).await), "refresh");
    assert_eq!(page.runs_after(FIRST_RUNS.len()), serde_json::json!(["hook.js", "Comp.jsx"]));
    assert_eq!(page.json("__rolldown_runtime__.loadExports('Comp.jsx').Comp()"), "label 2");
    let leaf = "(globalThis.__runs ??= []).push('leaf.js');

export const leaf = 'leaf 2';
";
    assert_eq!(page.apply(&patch(&app, &dev, "leaf.js", leaf).await), "refresh");
    assert_eq!(page.runs_after(FIRST_RUNS.len() + 2), serde_json::json!(["leaf.js", "a.js"]));
    assert_eq!(page.refreshes(), 2);
    page.assert_stayed();
}

#[tokio::test]
async fn no_boundary_asks_for_a_reload() {
    let (app, dev, page) = fast().await;
    let text = "(globalThis.__runs ??= []).push('Mixed.jsx');

export function Mixed() {
    return 'mixed 2';
}

export const LIMIT = 4;
";
    let result = page.apply(&patch(&app, &dev, "Mixed.jsx", text).await);
    page.assert_reload(&result, "the update of main.js reaches the entry");
    assert_eq!(page.refreshes(), 0);
    assert_eq!(page.runs_after(FIRST_RUNS.len()), serde_json::json!([]));
}

#[tokio::test]
async fn an_import_cycle_asks_for_a_reload() {
    let (app, dev, page) = fast().await;
    let text = "import { cycle1 } from './cycle1.js';

(globalThis.__runs ??= []).push('cycle2.js');

export const cycle2 = 'cycle2 2';
export const both = () => cycle2 + cycle1;
";
    let result = page.apply(&patch(&app, &dev, "cycle2.js", text).await);
    page.assert_reload(&result, "a cycle of imports");
    assert_eq!(page.runs_after(FIRST_RUNS.len()), serde_json::json!([]));
}

const COMP_TWO: &str = "import { useLabel } from './hook.js';

(globalThis.__runs ??= []).push('Comp.jsx');

export function Comp() {
    return useLabel() + ' 2';
}
";

#[tokio::test]
async fn a_missing_factory_asks_for_a_reload() {
    let (app, dev, page) = fast().await;
    page.run_script(
        "const load = __ferrobase_dev__.load;
         __ferrobase_dev__.load = function (url) {
             return load.call(this, url).then(() => { __rolldown_runtime__.factories.delete('Comp.jsx') });
         };",
    );
    let result = page.apply(&patch(&app, &dev, "Comp.jsx", COMP_TWO).await);
    page.assert_reload(&result, "no factory for Comp.jsx");
    assert_eq!(page.runs_after(FIRST_RUNS.len()), serde_json::json!([]));
}

#[tokio::test]
async fn a_seq_gap_asks_for_a_reload() {
    let (app, dev, page) = fast().await;
    let first = patch(&app, &dev, "a.js", A_TWO).await;
    assert_eq!(first.seq, 1);
    assert_eq!(page.apply(&first), "refresh");
    let second = patch(&app, &dev, "Comp.jsx", COMP_TWO).await;
    let loads = page_len(&page, "__ferrobase_dev__.loads");
    let result = page.apply_js(&url(&second), 3, &second.changed_ids);
    page.assert_reload(&result, "the update 3 does not follow the update 1");
    assert_eq!(page_len(&page, "__ferrobase_dev__.loads"), loads, "the patch is not loaded");
}

#[tokio::test]
async fn a_patch_that_does_not_load_asks_for_a_reload() {
    let (app, dev, page) = fast().await;
    let patch = patch(&app, &dev, "a.js", A_TWO).await;
    // The code of the patch is not stored: the load rejects.
    let result = page.apply_js(&url(&patch), patch.seq, &patch.changed_ids);
    page.assert_reload(&result, "did not load");
    assert_eq!(page.json("__ferrobase_dev__.loads"), serde_json::json!([url(&patch)]));
    assert_eq!(page.runs_after(FIRST_RUNS.len()), serde_json::json!([]));
}

#[tokio::test]
async fn a_changed_id_that_did_not_run_is_skipped() {
    let (app, dev, page) = fast().await;
    // The engine patches only the modules that the page holds: a change of a module that no page asked for gives no
    // patch. So the server gives the page the lazy chunk of `lazy.js`, and the page did not run it (a lazy request on
    // its way, or a chunk that did not load).
    let chunk = dev.lazy("lazy.js?rolldown-lazy=1", CLIENT).await.unwrap();
    dev.delivered(&chunk.file).await;
    let text = "(globalThis.__runs ??= []).push('lazy.js');

export const lazy = 'lazy 2';
";
    let patch = patch(&app, &dev, "lazy.js", text).await;
    assert!(patch.changed_ids.iter().any(|id| id == "lazy.js"), "{:?}", patch.changed_ids);
    assert_eq!(page.apply(&patch), "none");
    assert_eq!(page.runs_after(FIRST_RUNS.len()), serde_json::json!([]));
    assert_eq!(page.refreshes(), 0);
    assert_eq!(page.json("__rolldown_runtime__.lastSeq"), patch.seq);
    page.assert_stayed();
}

#[tokio::test]
async fn dispose_runs_for_each_removed_module_and_data_stays() {
    let (app, dev, page) = fast().await;
    assert_eq!(page.json("globalThis.__aData"), serde_json::json!([null]));
    let leaf = "(globalThis.__runs ??= []).push('leaf.js');

export const leaf = 'leaf 2';

import.meta.hot.dispose((data) => {
    data.n = (data.n ?? 0) + 1;
});
";
    assert_eq!(page.apply(&patch(&app, &dev, "leaf.js", leaf).await), "refresh");
    assert_eq!(page.json("__rolldown_runtime__.contexts.get('leaf.js').data.n"), 1);
    assert_eq!(page.json("__rolldown_runtime__.contexts.get('a.js').data.n"), 1);
    // The second run of `a.js` read the data that its first run kept.
    assert_eq!(page.json("globalThis.__aData"), serde_json::json!([null, 1]));
    page.assert_stayed();
}

#[tokio::test]
async fn a_boundary_that_is_no_longer_only_components_walks_on() {
    let (app, dev, page) = fast().await;
    let text = "import { useLabel } from './hook.js';

(globalThis.__runs ??= []).push('Comp.jsx');

export function Comp() {
    return useLabel();
}

export const X = 1;
";
    let result = page.apply(&patch(&app, &dev, "Comp.jsx", text).await);
    page.assert_reload(&result, "the update of main.js reaches the entry");
    // `Comp.jsx` ran as a boundary first (rule 7); its new exports sent the walk on (rule 8).
    assert_eq!(page.runs_after(FIRST_RUNS.len()), serde_json::json!(["Comp.jsx"]));
    assert_eq!(page.refreshes(), 0);
}

/// Ruling (after Task 29): rule 8 compares the names of the exports as a set. A component module whose exports change
/// their order only stays a boundary.
#[tokio::test]
async fn a_boundary_whose_exports_change_their_order_only_stays_a_boundary() {
    let (app, dev, page) = fast().await;
    let two = "import { useLabel } from './hook.js';

(globalThis.__runs ??= []).push('Comp.jsx');

export function Comp() {
    return useLabel();
}

export function Alpha() {
    return 'alpha';
}
";
    // A new name: the walk goes on to the entry (rule 8).
    page.assert_reload(&page.apply(&patch(&app, &dev, "Comp.jsx", two).await), "the update of main.js reaches the entry");
    let before = page.json("Object.keys(__rolldown_runtime__.loadExports('Comp.jsx'))");
    let swapped = "import { useLabel } from './hook.js';

(globalThis.__runs ??= []).push('Comp.jsx');

export function Alpha() {
    return 'alpha';
}

export function Comp() {
    return useLabel();
}
";
    let result = page.apply(&patch(&app, &dev, "Comp.jsx", swapped).await);
    let after = page.json("Object.keys(__rolldown_runtime__.loadExports('Comp.jsx'))");
    assert_ne!(before, after, "the order of the exports must change for this test");
    assert_eq!(result, "refresh", "the same names in another order: {before} then {after}");
    assert_eq!(page_len(&page, "__ferrobase_dev__.reloads"), 1, "only the first patch reloaded");
    assert_eq!(page.refreshes(), 1);
}

#[tokio::test]
async fn a_module_that_throws_shows_an_update_error_and_the_next_update_runs_it() {
    let (app, dev, page) = fast().await;
    let throws = "import { leaf } from './leaf.js';
import { connects } from './connects.js';

(globalThis.__runs ??= []).push('a.js');

throw new Error('A_THROWS');
";
    assert_eq!(page.apply(&patch(&app, &dev, "a.js", throws).await), "none");
    let errors = page.json("__ferrobase_dev__.errors");
    assert_eq!(page_len(&page, "__ferrobase_dev__.errors"), 1, "{errors}");
    assert_eq!(errors[0][0], "update", "{errors}");
    assert_eq!(errors[0][1].as_array().unwrap().len(), 1, "{errors}");
    assert!(errors[0][1][0]["message"].as_str().unwrap().contains("A_THROWS"), "{errors}");
    assert_eq!(page.json("__ferrobase_dev__.reloads"), serde_json::json!([]));
    assert_eq!(page.refreshes(), 0);
    assert_eq!(page.apply(&patch(&app, &dev, "a.js", A_TWO).await), "refresh");
    assert_eq!(page.runs_after(FIRST_RUNS.len()), serde_json::json!(["a.js", "a.js"]));
    assert_eq!(page.json("__rolldown_runtime__.loadExports('a.js').a"), "a 2leaf 1 connects 1");
    assert_eq!(page.refreshes(), 1);
}

/// `a.js` with a run that throws.
const A_THROWS: &str = "import { leaf } from './leaf.js';
import { connects } from './connects.js';

(globalThis.__runs ??= []).push('a.js');

throw new Error('A_THROWS');
";

/// Ruling after Task 28 (rule 9): one update with two boundaries, `a.js` and `Comp.jsx`, where `a.js` runs first and
/// throws. `Comp.jsx` did not run, and it is out of the module cache: it is stale. The page shows the error and stays.
async fn a_boundary_left_stale() -> (App, DevWeb, Page) {
    let (app, dev, page) = fast().await;
    std::fs::write(app.root.join("a.js"), A_THROWS).unwrap();
    std::fs::write(app.root.join("Comp.jsx"), COMP_TWO).unwrap();
    let changes: Vec<FileChange> =
        ["a.js", "Comp.jsx"].iter().map(|name| FileChange { path: app.root.join(name), kind: ChangeKind::Update }).collect();
    let task = dev.change(&changes).await;
    let patch = match task.updates.as_slice() {
        [ClientUpdate::Patch { client, patch }] if client == CLIENT => patch.clone(),
        other => panic!("the page must get one patch: {other:#?}"),
    };
    let code = serde_json::Value::String(patch.code.clone());
    let at = serde_json::Value::String(url(&patch));
    page.run_script(&format!("__ferrobase_dev__.patches[{at}] = {code};"));
    // The walk takes the changed ids from the last one, so `a.js` is the first boundary that runs.
    let ids = ["Comp.jsx".to_string(), "a.js".to_string()];
    assert!(ids.iter().all(|id| patch.changed_ids.contains(id)), "{:?}", patch.changed_ids);
    assert_eq!(page.apply_js(&url(&patch), patch.seq, &ids), "none");
    assert_eq!(page.runs_after(FIRST_RUNS.len()), serde_json::json!(["a.js"]));
    assert_eq!(page.json("__rolldown_runtime__.isExecuted('Comp.jsx')"), false);
    assert_eq!(page.json("__ferrobase_dev__.reloads"), serde_json::json!([]));
    assert_eq!(page_len(&page, "__ferrobase_dev__.errors"), 1);
    // The test of the reload asserts that no other error came.
    page.run_script("__ferrobase_dev__.errors = [];");
    (app, dev, page)
}

/// The messages of the errors that the page showed.
fn error_messages(page: &Page) -> Vec<String> {
    let errors = page.json("__ferrobase_dev__.errors");
    errors.as_array().unwrap().iter().flat_map(|entry| entry[1].as_array().unwrap().clone()).map(|e| e["message"].to_string()).collect()
}

/// Review 29, item 2 (probe P9): the fix of the module that threw runs the stale boundary too, with its new code; then a
/// further edit of that boundary applies.
#[tokio::test]
async fn the_fix_of_the_module_that_threw_runs_the_stale_boundary_again() {
    let (app, dev, page) = a_boundary_left_stale().await;
    assert_eq!(page.apply(&patch(&app, &dev, "a.js", A_TWO).await), "refresh");
    let runs = page.runs_after(FIRST_RUNS.len() + 1);
    assert!(runs.as_array().unwrap().contains(&serde_json::json!("Comp.jsx")), "Comp.jsx did not run again: {runs}");
    assert_eq!(page.json("__rolldown_runtime__.loadExports('Comp.jsx').Comp()"), "label 1 2");
    assert_eq!(page.json("__rolldown_runtime__.loadExports('a.js').a"), "a 2leaf 1 connects 1");
    page.assert_stayed();
    let text = COMP_TWO.replace("' 2'", "' 3'");
    assert_eq!(page.apply(&patch(&app, &dev, "Comp.jsx", &text).await), "refresh");
    assert_eq!(page.json("__rolldown_runtime__.loadExports('Comp.jsx').Comp()"), "label 1 3");
    page.assert_stayed();
}

/// Review 29, item 2: a change of the stale boundary while the module that threw is not fixed runs that module again:
/// it throws again, the page shows the error, and no change is lost in silence.
#[tokio::test]
async fn a_change_of_a_stale_boundary_runs_the_module_that_threw_again() {
    let (app, dev, page) = a_boundary_left_stale().await;
    let text = COMP_TWO.replace("' 2'", "' 3'");
    assert_eq!(page.apply(&patch(&app, &dev, "Comp.jsx", &text).await), "none");
    assert!(error_messages(&page).iter().any(|m| m.contains("A_THROWS")), "{:?}", error_messages(&page));
    assert_eq!(page.json("__ferrobase_dev__.reloads"), serde_json::json!([]));
    page.run_script("__ferrobase_dev__.errors = [];");
    // The fix applies both.
    assert_eq!(page.apply(&patch(&app, &dev, "a.js", A_TWO).await), "refresh");
    assert_eq!(page.json("__rolldown_runtime__.loadExports('Comp.jsx').Comp()"), "label 1 3");
    page.assert_stayed();
}

/// `hook.js` whose run throws before its export is set (probe P1).
const HOOK_THROWS: &str = "(globalThis.__runs ??= []).push('hook.js');

throw new Error('HOOK_THROWS');

export const useLabel = () => 'label 2';
";

/// Review 29, item 1 (probe P1): a module that threw stays half run in the module cache. The next update does not use
/// it as it is: it runs it again (and it throws again). The fix applies, and a further edit applies.
#[tokio::test]
async fn a_module_that_threw_runs_again_in_the_next_update() {
    let (app, dev, page) = fast().await;
    assert_eq!(page.apply(&patch(&app, &dev, "hook.js", HOOK_THROWS).await), "none");
    page.run_script("__ferrobase_dev__.errors = [];");
    let from = page_len(&page, "globalThis.__runs");
    assert_eq!(page.apply(&patch(&app, &dev, "Comp.jsx", COMP_TWO).await), "none", "the half run hook.js was used");
    assert_eq!(page.runs_after(from)[0], "hook.js", "hook.js did not run again");
    assert!(error_messages(&page).iter().any(|m| m.contains("HOOK_THROWS")), "{:?}", error_messages(&page));
    assert_eq!(page.json("__ferrobase_dev__.reloads"), serde_json::json!([]));
    page.run_script("__ferrobase_dev__.errors = [];");
    let hook = "(globalThis.__runs ??= []).push('hook.js');

export const useLabel = () => 'label 3';
";
    assert_eq!(page.apply(&patch(&app, &dev, "hook.js", hook).await), "refresh");
    assert_eq!(page.json("__rolldown_runtime__.loadExports('Comp.jsx').Comp()"), "label 3 2");
    page.assert_stayed();
    let text = COMP_TWO.replace("' 2'", "' 4'");
    assert_eq!(page.apply(&patch(&app, &dev, "Comp.jsx", &text).await), "refresh");
    assert_eq!(page.json("__rolldown_runtime__.loadExports('Comp.jsx').Comp()"), "label 3 4");
    page.assert_stayed();
}

/// Writes each file of `files` (name, text, kind) in one change and gives the patch of the page.
async fn patch_files(app: &App, dev: &DevWeb, files: &[(&str, &str, ChangeKind)]) -> Patch {
    let mut changes = Vec::new();
    for (name, text, kind) in files {
        let path = app.root.join(name);
        std::fs::write(&path, text).unwrap();
        changes.push(FileChange { path, kind: *kind });
    }
    let task = dev.change(&changes).await;
    match task.updates.as_slice() {
        [ClientUpdate::Patch { client, patch }] if client == CLIENT => patch.clone(),
        other => panic!("the page must get one patch: {other:#?}"),
    }
}

/// Review 30, item 1 (probes N1 and N2): a module that an update imports for the first time, and that throws, is
/// pending. Its half run leaves the module cache, so no later run uses it; the next update runs it again, and its fix
/// refreshes.
#[tokio::test]
async fn a_new_module_that_throws_is_pending_and_its_half_run_is_never_used() {
    let (app, dev, page) = fast().await;
    let y = |body: &str| format!("(globalThis.__runs ??= []).push('y.js');\n{body}\nexport const y = 'y';\n");
    let comp = |v: &str| {
        format!(
            "import {{ useLabel }} from './hook.js';
import {{ y }} from './y.js';
(globalThis.__runs ??= []).push('Comp.jsx');
export function Comp() {{ return useLabel() + y + '{v}' }}
"
        )
    };
    let first = patch_files(
        &app,
        &dev,
        &[("y.js", &y("throw new Error('Y_THROWS');"), ChangeKind::Create), ("Comp.jsx", &comp(" 2"), ChangeKind::Update)],
    )
    .await;
    assert_eq!(page.apply(&first), "none");
    assert_eq!(page.json("__rolldown_runtime__.isExecuted('y.js')"), false, "the half run of y.js is in the module cache");
    assert_eq!(page.json("__rolldown_runtime__.pending.has('y.js')"), true, "y.js is not pending");
    page.run_script("__ferrobase_dev__.errors = [];");
    let from = page_len(&page, "globalThis.__runs");
    // A change of the boundary alone: y.js runs again (and throws again); it is never used half run.
    assert_eq!(page.apply(&patch(&app, &dev, "Comp.jsx", &comp(" 3")).await), "none", "the half run y.js was used");
    assert!(page.runs_after(from).as_array().unwrap().iter().any(|id| id == "y.js"), "y.js did not run again");
    assert!(error_messages(&page).iter().any(|m| m.contains("Y_THROWS")), "{:?}", error_messages(&page));
    page.run_script("__ferrobase_dev__.errors = [];");
    // The fix of y.js refreshes, and the boundary has the new code of both.
    assert_eq!(page.apply(&patch(&app, &dev, "y.js", &y("")).await), "refresh");
    assert_eq!(page.json("__rolldown_runtime__.loadExports('Comp.jsx').Comp()"), "label 1y 3");
    assert_eq!(page.json("__ferrobase_dev__.errors"), serde_json::json!([]));
    page.assert_stayed();
}

/// Review 29, item 3 (probe P3): an `accept` function that throws does not hold off the other boundaries of the update
/// nor `performReactRefresh`; the page shows the error after the refresh.
#[tokio::test]
async fn an_accept_function_that_throws_still_refreshes_then_shows_the_error() {
    let (app, dev, page) = fast().await;
    let a = |v: &str| {
        format!(
            "import {{ leaf }} from './leaf.js';
import {{ connects }} from './connects.js';
(globalThis.__runs ??= []).push('a.js');
export const a = '{v}';
import.meta.hot.accept(() => {{ throw new Error('ACCEPT') }});
"
        )
    };
    assert_eq!(page.apply(&patch(&app, &dev, "a.js", &a("a2")).await), "refresh");
    page.run_script(
        "globalThis.__order = [];
         const refresh = __refresh.performReactRefresh;
         __refresh.performReactRefresh = function () { __order.push('refresh'); return refresh.call(this); };
         const show = __ferrobase_dev__.showError;
         __ferrobase_dev__.showError = function (kind, errors) { __order.push('error'); return show.call(this, kind, errors); };",
    );
    std::fs::write(app.root.join("a.js"), a("a3")).unwrap();
    std::fs::write(app.root.join("Comp.jsx"), COMP_TWO).unwrap();
    let changes: Vec<FileChange> =
        ["a.js", "Comp.jsx"].iter().map(|name| FileChange { path: app.root.join(name), kind: ChangeKind::Update }).collect();
    let task = dev.change(&changes).await;
    let [ClientUpdate::Patch { patch, .. }] = task.updates.as_slice() else { panic!("{:#?}", task.updates) };
    assert_eq!(page.apply(patch), "refresh");
    assert_eq!(page.json("__rolldown_runtime__.loadExports('Comp.jsx').Comp()"), "label 1 2", "Comp.jsx did not run");
    assert_eq!(page.json("__order"), serde_json::json!(["refresh", "error"]));
    assert!(error_messages(&page).iter().any(|m| m.contains("ACCEPT")), "{:?}", error_messages(&page));
    assert_eq!(page.json("__ferrobase_dev__.reloads"), serde_json::json!([]));
}

#[tokio::test]
async fn a_sync_connection_opened_during_an_update_asks_for_a_reload() {
    let (app, dev, page) = fast().await;
    // The call of the first load asked for nothing.
    assert_eq!(page.json("typeof globalThis.__ferrobase_dev_connection__"), "function");
    page.assert_stayed();
    let text = "(globalThis.__runs ??= []).push('connects.js');

globalThis.__ferrobase_dev_connection__?.();

export const connects = ' connects 2';
";
    let result = page.apply(&patch(&app, &dev, "connects.js", text).await);
    page.assert_reload(&result, "the update opened a sync connection");
    // The modules ran (rule 7), then the connection asked for the reload (rule 10).
    assert_eq!(page.runs_after(FIRST_RUNS.len()), serde_json::json!(["connects.js", "a.js"]));
    assert_eq!(page.refreshes(), 0);
}

#[tokio::test]
async fn a_module_with_no_footer_registers_no_component() {
    let (_app, _dev, page) = fast().await;
    let before = page_len(&page, "__refresh.registered");
    // The control: a module whose footer ran registers its component.
    page.run_script(
        "__rolldown_runtime__.registerModule('y');
         __rolldown_runtime__.createModuleHotContext('y').ferrobaseEnd();
         $RefreshReg$(function Lib() {}, 'Lib');",
    );
    assert_eq!(page.json(&format!("__refresh.registered.slice({before})")), serde_json::json!(["y Lib"]));
    assert_eq!(page.json("__rolldown_runtime__.componentModules.has('y')"), true);
    page.run_script(
        "__rolldown_runtime__.registerModule('x');
         $RefreshReg$(function Lib() {}, 'Lib');",
    );
    assert_eq!(page_len(&page, "__refresh.registered"), before + 1);
    assert_eq!(page.json("__rolldown_runtime__.componentModules.has('x')"), false);
}

#[tokio::test]
async fn accept_with_a_function_gets_the_new_exports() {
    let (app, dev, page) = fast().await;
    let with_function = |value: &str| {
        format!(
            "import {{ leaf }} from './leaf.js';
import {{ connects }} from './connects.js';

(globalThis.__runs ??= []).push('a.js');

export const a = '{value}';

import.meta.hot.accept((exports) => {{
    (globalThis.__accepted ??= []).push(['{value}', exports.a]);
}});
"
        )
    };
    assert_eq!(page.apply(&patch(&app, &dev, "a.js", &with_function("a 2")).await), "refresh");
    // The run that this update replaced called `accept()` with no function.
    assert_eq!(page.json("globalThis.__accepted ?? null"), serde_json::Value::Null);
    assert_eq!(page.apply(&patch(&app, &dev, "a.js", &with_function("a 3")).await), "refresh");
    // The function of the run that the update replaced gets the exports of the new run.
    assert_eq!(page.json("globalThis.__accepted"), serde_json::json!([["a 2", "a 3"]]));
    page.assert_stayed();
}
