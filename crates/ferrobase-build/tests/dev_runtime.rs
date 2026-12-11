//! The runtime part of the dev client (`src/dev/runtime.js`, spec 13) in QuickJS: the entry of a real dev build runs
//! with it, and it talks to the shell only through the contract of `tools/dev-client/types.d.ts`.
use std::path::{Path, PathBuf};

use ferrobase_build::ReactCompiler;
use ferrobase_build::dev::{ChangeKind, ClientUpdate, DEV_RUNTIME, DevOptions, DevOutput, DevWeb, FileChange, Task};
use rquickjs::{CatchResultExt, Context, Module, Runtime};

/// The client id of the page in the harness: a UUID, as the shell makes it.
const CLIENT: &str = "6f1c2b9e-4a7d-4e2f-9b3a-0c5d8e7f1a2b";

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
        let dir = tempfile::tempdir().unwrap();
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

/// The globals that the preamble sets in a page with Fast Refresh.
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
    assert_eq!(page.json("globalThis.__runs"), serde_json::json!(["leaf.js", "a.js", "b.js", "cycle2.js", "cycle1.js", "main.js"]));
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
    assert_eq!(page.json("globalThis.__runs.length"), 6);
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
    // `dispose` records its function.
    assert_eq!(
        page.json(&format!("(() => {{ const f = () => {{}}; {context}.dispose(f); return {context}.disposers[0] === f }})()")),
        true
    );
    // `ferrobaseEnd` has no effect in stage 1.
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

/// Required by the review of Task 14 (Tasks 27 and 28): the entry of a dev build with the real preamble and the real
/// `react-refresh` (the example's) runs with this runtime: the preamble puts the refresh runtime into React's global
/// hook and gives it to the dev runtime, `$RefreshReg$` reaches the runtime for the component of app code, and no
/// exception goes out (an exception fails `run_entry`) and nothing is written to the console.
#[tokio::test]
async fn the_real_preamble_and_react_refresh_run_with_this_runtime() {
    let app = App::of("tests/fixture-dev-react");
    let (dev, task) = DevWeb::start_plain_for_tests(&app.root, "main.jsx", options(true)).await.unwrap();
    assert!(dev.fast_refresh(), "the app has react-refresh: Fast Refresh is on");
    let page = Page::new(REACT_PRELUDE);
    page.run_entry(output(&task));
    assert_eq!(page.json("globalThis.__runs"), serde_json::json!(["Comp.jsx", "main.jsx"]));
    // The component of app code reached the runtime through `$RefreshReg$`.
    assert_eq!(page.json("globalThis.__registered"), serde_json::json!([["function", "Comp"]]));
    // The runtime holds React's refresh runtime, which the preamble put into React's global hook.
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
    assert_eq!(entry.matches(".ferrobaseEnd();").count(), 6, "{entry}");
    assert_eq!(page.json("globalThis.__runs.length"), 6);
    assert_eq!(page.json("[...__rolldown_runtime__.contexts.keys()].sort()").as_array().unwrap().len(), 6);
}
