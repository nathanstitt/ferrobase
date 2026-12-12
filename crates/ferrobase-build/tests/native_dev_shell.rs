//! The native shell of the dev client (spec 9 of part 5e) in QuickJS: phase 1 (`dev_shell_head.js`, in the prelude) and
//! phase 2 (`dev_shell.js`, the module `virtual:ferrobase-dev-native-shell`), with stand-ins for React Native's parts: a
//! `FakeSocket` that records what was sent and lets the test call `onopen`, `onmessage` and `onclose`, a `fetch` that
//! answers from a map, a `setTimeout` that only records, and `DevSettings` and `LogBox` that count calls.
#[path = "support/generate_app.rs"]
#[expect(dead_code, reason = "these tests take only link_node_modules of the proof app's support")]
mod generate_app;
#[path = "support/native_app.rs"]
mod native_app;

use ferrobase_build::dev::{ChangeKind, ClientUpdate, FileChange, payload_url};
use ferrobase_build::{DevNative, NativeDevOptions, Platform, lower};
use native_app::{App, options};
use rquickjs::{CatchResultExt, Context, Module, Runtime};

const HEAD: &str = include_str!("../src/native/dev_shell_head.js");
const SHELL: &str = include_str!("../src/native/dev_shell.js");

/// The head line of the bundle, as `head_line` writes it.
const HEAD_LINE: &str = r#"var __FERROBASE_DEV__={"session":"s-1","build":4,"platform":"ios","client":"c-1","secret":"k-secret"};"#;

/// The stand-ins of the parts that `start` takes.
const STAND_INS: &str = r"
globalThis.sockets = [];
globalThis.FakeSocket = class FakeSocket {
    constructor(url) { this.url = url; this.sent = []; this.onopen = null; this.onmessage = null; this.onclose = null; sockets.push(this); }
    send(text) { this.sent.push(JSON.parse(text)); trail.push('send:' + this.sent[this.sent.length - 1].t); if (globalThis.logInSend) { console.log('inside send'); } }
    close() {}
};
globalThis.WebSocket = FakeSocket;
globalThis.timers = [];
globalThis.setTimeout = function (run, ms) { timers.push({ run, ms }); return timers.length; };
// The ids that `clearTimeout` got (a timer id is its place in `timers`, from 1).
globalThis.clearedTimers = [];
globalThis.clearTimeout = function (id) { clearedTimers.push(id); };
globalThis.fetches = [];
globalThis.answers = {};
// A URL in `holds` answers when its promise settles (a fetch that hangs has a promise that never does).
globalThis.holds = {};
globalThis.fetch = function (url, init) {
    fetches.push({ url, init });
    const answer = answers[url] || { status: 404, text: '' };
    const reply = { ok: answer.status === 200, status: answer.status, text: () => Promise.resolve(answer.text) };
    return holds[url] ? holds[url].then(() => reply) : Promise.resolve(reply);
};
globalThis.reloads = [];
// The order of the calls that matter at a reload: `hide` of the native LogBox and `reload` of DevSettings.
globalThis.order = [];
// The frames that the socket sent and the reloads, in the order of their calls.
globalThis.trail = [];
globalThis.exceptions = [];
globalThis.cleared = 0;
globalThis.selected = [];
// LogBox's entries (`LogBoxData`): a set of logs and its observers. With `deferAdd`, an exception becomes an entry only
// when the test runs `pendingAdds` (React Native adds it in `setImmediate`).
globalThis.logs = new Set();
globalThis.observers = [];
globalThis.notify = function () { for (const observer of observers.slice()) { observer({ logs }); } };
globalThis.pendingAdds = [];
// A URL with the origin rule of the WHATWG parser for the URLs of the tests: the scheme and the host, after a user part.
globalThis.URL = class URL {
    constructor(text) {
        const parts = /^([a-z][a-z0-9+.-]*:)\/\/([^\/?#]*)/i.exec(text);
        if (!parts) { throw new TypeError('Invalid URL: ' + text); }
        this.origin = parts[1].toLowerCase() + '//' + parts[2].slice(parts[2].lastIndexOf('@') + 1).toLowerCase();
    }
};
globalThis.printed = [];
globalThis.console = {};
for (const level of ['log', 'info', 'warn', 'error', 'debug']) {
    console[level] = function (...args) { printed.push([level, ...args]); };
}
";

/// React Native's modules that phase 2 imports, as stand-ins.
const REACT_NATIVE: &str = r"
export const DevSettings = { reload(reason) { order.push('reload'); trail.push('reload'); reloads.push(reason === undefined ? null : reason); } };
// The native LogBox module (a dialog of its own on Android, `RCTLogBox` on iOS), which `hide` closes.
export const TurboModuleRegistry = { get(name) { return name === 'LogBox' ? { hide() { order.push('hide'); if (globalThis.hideThrows) { throw new Error('hide'); } } } : null; } };
export const LogBox = {
    addException(error) {
        exceptions.push(error);
        const add = () => { logs.add({ message: error.message, extraData: error.extraData }); notify(); };
        if (globalThis.deferAdd) { pendingAdds.push(add); } else { add(); }
    },
    clearAllLogs() { cleared += 1; logs.clear(); notify(); },
};
";
const LOGBOX_DATA: &str = r"
export function observe(observer) { observers.push(observer); observer({ logs }); return { unsubscribe() {} }; }
export function dismiss(log) { if (logs.has(log)) { logs.delete(log); notify(); } }
export function setSelectedLog(index) { selected.push(index); }
";

/// React Native's `LogBox` in dev over the real `LogBoxData` (`LogBox.addException` and `clearAllLogs` call it), and an
/// observer that keeps the last state in `box`.
const REACT_NATIVE_REAL_LOGBOX: &str = r"
import * as LogBoxData from 'react-native/Libraries/LogBox/Data/LogBoxData';
export const DevSettings = { reload(reason) { order.push('reload'); reloads.push(reason === undefined ? null : reason); } };
export const TurboModuleRegistry = { get(name) { return name === 'LogBox' ? { hide() { order.push('hide'); } } : null; } };
export const LogBox = {
    addException(error) { exceptions.push(error); LogBoxData.addException(error); },
    clearAllLogs() { cleared += 1; LogBoxData.clear(); },
};
globalThis.box = { logs: [], selectedLogIndex: -1 };
LogBoxData.observe((state) => { globalThis.box = { logs: Array.from(state.logs), selectedLogIndex: state.selectedLogIndex }; });
globalThis.LogBoxDataModule = LogBoxData;
";

/// The stand-ins of the imports of React Native's `parseLogBoxLog` (the module itself is React Native's own text).
const PARSE_LOGBOX_LOG_IMPORTS: &[(&str, &str)] = &[
    ("react-native/Libraries/UTFSequence", "export default { BOM: '\\ufeff', BULLET: '\\u2022', NBSP: '\\u00a0' };"),
    ("react-native/Libraries/Utilities/stringifySafe", "export default (value) => String(value);"),
    ("ansi-regex", "export default () => /\\u001b\\[[0-9;]*m/g;"),
];

/// The text of React Native's module `specifier` (in the example's `node_modules`), with no Flow and no JSX.
fn react_native_module(specifier: &str) -> String {
    let react_native = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules/react-native");
    let file = react_native.join(format!("{}.js", specifier.strip_prefix("react-native/").unwrap()));
    let source = std::fs::read_to_string(&file)
        .unwrap_or_else(|e| panic!("{}: {e}: run `pnpm install --frozen-lockfile` in example/", file.display()));
    jsx_to_script(&ferrobase_build::strip_flow_for_tests(specifier, &source).unwrap())
}
const GET_DEV_SERVER: &str =
    "export default function getDevServer() { return { url: 'http://127.0.0.1:8081/', bundleLoadedFromServer: true }; }\n";
// The stand-in of One: `One.Updates.runtimeVersion` is the fingerprint of the binary (a test sets
// `globalThis.runtimeVersion` before phase 2 runs; with none, the binary gives no version). The namespace of `one` has
// no `Updates` member in a real bundle, so the stand-in has none either: only the `One` object has it.
const ONE: &str = "export const createApp = () => {};\nexport const One = { Updates: { runtimeVersion: globalThis.runtimeVersion } };\n";

/// A QuickJS context with the stand-ins and phase 1 of the shell.
struct Phone {
    _runtime: Runtime,
    context: Context,
}

impl Phone {
    /// Phase 1 only: the head line, the stand-ins, then `dev_shell_head.js`.
    fn head() -> Self {
        let runtime = Runtime::new().unwrap();
        let context = Context::full(&runtime).unwrap();
        context.with(|ctx| {
            ctx.eval::<(), _>(HEAD_LINE).catch(&ctx).unwrap();
            ctx.eval::<(), _>(STAND_INS).catch(&ctx).unwrap();
            ctx.eval::<(), _>(HEAD).catch(&ctx).unwrap();
        });
        Self { _runtime: runtime, context }
    }

    /// Phase 1, then phase 2 (the module, with React Native's modules as stand-ins).
    fn started() -> Self {
        let phone = Self::head();
        phone.connect();
        phone
    }

    /// The chunk of a dev build (its own phase 1 and its dev runtime; `lowered` is the text for Hermes), then phase 2.
    fn with_chunk(lowered: &str) -> Self {
        let runtime = Runtime::new().unwrap();
        let context = Context::full(&runtime).unwrap();
        context.with(|ctx| {
            ctx.eval::<(), _>(HEAD_LINE).catch(&ctx).unwrap();
            ctx.eval::<(), _>(STAND_INS).catch(&ctx).unwrap();
            ctx.eval::<(), _>(lowered).catch(&ctx).unwrap();
            ctx.drain_jobs().unwrap();
        });
        let phone = Self { _runtime: runtime, context };
        phone.connect();
        phone
    }

    /// Phase 1, then phase 2 with React Native's real `LogBoxData` and `parseLogBoxLog` (stand-ins for their own
    /// imports). `flush()` runs what LogBox put in `setImmediate`; `box` is the last state of LogBox.
    fn with_logbox() -> Self {
        let phone = Self::head();
        phone.context.with(|ctx| {
            ctx.eval::<(), _>(
                "globalThis.global = globalThis; globalThis.immediates = []; globalThis.setImmediate = (run) => { immediates.push(run); return immediates.length; }; globalThis.clearTimeout = () => {};
                 globalThis.flush = () => { while (immediates.length > 0) { for (const run of immediates.splice(0)) { run(); } } };",
            )
            .catch(&ctx)
            .unwrap();
            for (name, text) in LOGBOX_DATA_IMPORTS.iter().filter(|(name, _)| !name.ends_with("parseLogBoxLog")).chain(PARSE_LOGBOX_LOG_IMPORTS) {
                Module::evaluate(ctx.clone(), *name, *text).catch(&ctx).unwrap().finish::<()>().catch(&ctx).unwrap();
            }
        });
        phone.connect_with(true);
        phone
    }

    /// Runs phase 2: the module `dev_shell.js`, which starts the shell at its top level.
    fn connect(&self) {
        self.connect_with(false);
    }

    /// Runs phase 2, with React Native's real `LogBoxData` when `real_logbox`.
    fn connect_with(&self, real_logbox: bool) {
        const DATA: &str = "react-native/Libraries/LogBox/Data/LogBoxData";
        const PARSE: &str = "react-native/Libraries/LogBox/Data/parseLogBoxLog";
        self.context.with(|ctx| {
            let mut declared = Vec::new();
            if real_logbox {
                declared.push(Module::declare(ctx.clone(), PARSE, react_native_module(PARSE)).catch(&ctx).unwrap());
                declared.push(Module::declare(ctx.clone(), DATA, react_native_module(DATA)).catch(&ctx).unwrap());
                declared.push(Module::declare(ctx.clone(), "react-native", REACT_NATIVE_REAL_LOGBOX).catch(&ctx).unwrap());
            } else {
                declared.push(Module::declare(ctx.clone(), DATA, LOGBOX_DATA).catch(&ctx).unwrap());
                declared.push(Module::declare(ctx.clone(), "react-native", REACT_NATIVE).catch(&ctx).unwrap());
            }
            declared.extend([
                Module::declare(ctx.clone(), "react-native/Libraries/Core/Devtools/getDevServer", GET_DEV_SERVER).catch(&ctx).unwrap(),
                Module::declare(ctx.clone(), "one", ONE).catch(&ctx).unwrap(),
            ]);
            let promise = Module::evaluate(ctx.clone(), "virtual:ferrobase-dev-native-shell", SHELL).catch(&ctx).unwrap();
            promise.finish::<()>().catch(&ctx).unwrap();
            drop(declared);
        });
        self.jobs();
    }

    /// Runs `code` as a script, then each job that it queued.
    fn run(&self, code: &str) {
        self.context.with(|ctx| ctx.eval::<(), _>(code).catch(&ctx).unwrap());
        self.jobs();
    }

    fn jobs(&self) {
        self.context.with(|ctx| ctx.drain_jobs().unwrap());
    }

    /// The value of the expression `code`, as JSON.
    fn json(&self, code: &str) -> serde_json::Value {
        self.context.with(|ctx| {
            let text: String = ctx.eval(format!("JSON.stringify({code})")).catch(&ctx).unwrap();
            serde_json::from_str(&text).unwrap()
        })
    }

    /// The frames that the socket `n` got.
    fn sent(&self, n: usize) -> Vec<serde_json::Value> {
        self.json(&format!("sockets[{n}].sent")).as_array().unwrap().clone()
    }

    /// Opens the socket `n`.
    fn open(&self, n: usize) {
        self.run(&format!("sockets[{n}].onopen()"));
    }

    /// The server sends `frame` on the socket `n`.
    fn frame(&self, n: usize, frame: &serde_json::Value) {
        self.run(&format!("sockets[{n}].onmessage({{ data: {} }})", serde_json::Value::String(frame.to_string())));
    }
}

fn types(frames: &[serde_json::Value]) -> Vec<&str> {
    frames.iter().map(|frame| frame["t"].as_str().unwrap()).collect()
}

#[test]
fn frames_before_the_socket_wait_in_the_queue() {
    let phone = Phone::head();
    phone.run("__ferrobase_dev__.send({ t: 'delivered', file: 'a' })");
    phone.connect();
    assert_eq!(phone.sent(0), Vec::<serde_json::Value>::new(), "a frame went before the socket opened");
    phone.open(0);
    let sent = phone.sent(0);
    assert_eq!(types(&sent), ["hello", "delivered"]);
    assert_eq!(sent[1], serde_json::json!({ "t": "delivered", "file": "a" }));
    assert_eq!(phone.json("__ferrobase_dev__.queue.length"), 0);
}

/// `devServerUrl()` of `@ferrobase/client` reads React Native's `getDevServer()` answer, which the shell keeps on
/// `globalThis` (the client cannot import React Native when an app links it).
#[test]
fn the_shell_keeps_the_dev_server_answer_for_the_client() {
    let phone = Phone::started();
    assert_eq!(
        phone.json("globalThis.__ferrobase_dev_server__"),
        serde_json::json!({ "url": "http://127.0.0.1:8081/", "bundleLoadedFromServer": true })
    );
}

#[test]
fn hello_has_the_platform_the_secret_and_the_build() {
    let phone = Phone::started();
    assert_eq!(phone.json("sockets[0].url"), "ws://127.0.0.1:8081/__ferrobase/dev/ws");
    phone.open(0);
    assert_eq!(
        phone.sent(0)[0],
        serde_json::json!({ "t": "hello", "client": "c-1", "session": "s-1", "build": 4, "platform": "ios", "secret": "k-secret" })
    );
}

#[test]
fn the_fingerprint_of_the_binary_is_in_hello() {
    let phone = Phone::head();
    phone.run("globalThis.runtimeVersion = '0123456789abcdef0123'");
    phone.connect();
    phone.open(0);
    assert_eq!(
        phone.sent(0)[0],
        serde_json::json!({
            "t": "hello", "client": "c-1", "session": "s-1", "build": 4, "platform": "ios", "secret": "k-secret",
            "fingerprint": "0123456789abcdef0123"
        })
    );
}

/// F3: the `warn` frame of the server is one `console.warn` on the phone.
#[test]
fn a_warn_frame_is_one_console_warn() {
    let phone = Phone::started();
    phone.open(0);
    phone.frame(0, &serde_json::json!({ "t": "warn", "message": "build the debug binary again" }));
    assert_eq!(phone.json("printed"), serde_json::json!([["warn", "build the debug binary again"]]));
    assert_eq!(phone.json("reloads.length"), 0);
    // The shell never answers a `warn` with `applied`.
    assert_eq!(types(&phone.sent(0)), ["hello", "log"]);
}

#[test]
fn a_console_call_is_a_log_frame_and_still_reaches_the_console() {
    let phone = Phone::started();
    phone.open(0);
    phone.run("console.warn('a', { b: 1 }, 3, undefined)");
    assert_eq!(phone.sent(0)[1], serde_json::json!({ "t": "log", "level": "warn", "message": "a {\"b\":1} 3 undefined" }));
    assert_eq!(phone.json("printed"), serde_json::json!([["warn", "a", { "b": 1 }, 3, null]]));
    for level in ["log", "info", "error", "debug"] {
        phone.run(&format!("console.{level}('x')"));
        assert_eq!(phone.sent(0).last().unwrap()["level"], level);
    }
}

/// Review 13, item 2: the cut of a long message keeps whole code points. A cut in a surrogate pair would give the server
/// a lone surrogate, which no JSON text of a Rust `String` can hold.
#[test]
fn a_long_message_is_cut_by_code_point() {
    let phone = Phone::started();
    phone.open(0);
    phone.run("console.log('a' + '\\u{1F600}'.repeat(5000))");
    let checks = phone.json(
        "(() => { const m = sockets[0].sent[1].message; const last = m.charCodeAt(m.length - 1); return { points: Array.from(m).length, lone: last >= 0xd800 && last <= 0xdbff, end: m.slice(-2) === '\\u{1F600}' }; })()",
    );
    assert_eq!(checks, serde_json::json!({ "points": 4096, "lone": false, "end": true }));
    // A text of one-unit characters is cut at 4096 characters, as before.
    phone.run("console.log('b'.repeat(5000))");
    assert_eq!(phone.json("sockets[0].sent[2].message.length"), 4096);
}

#[test]
fn a_long_message_is_cut_and_the_queue_drops_the_oldest() {
    let phone = Phone::started();
    phone.run("console.log('x'.repeat(1000000))");
    phone.run("__ferrobase_dev__.send({ t: 'delivered', file: 'kept' })");
    phone.run("for (let i = 0; i < 300; i++) { console.log('line ' + i) }");
    let queue = phone.json("__ferrobase_dev__.queue");
    let queue = queue.as_array().unwrap();
    let logs: Vec<&serde_json::Value> = queue.iter().filter(|frame| frame["t"] == "log").collect();
    assert_eq!(logs.len(), 256);
    assert_eq!(logs[0]["message"], "line 44", "the oldest log frames are not the ones dropped");
    assert!(queue.iter().any(|frame| frame["t"] == "delivered"), "a frame that is not a log was dropped");
    let phone = Phone::started();
    phone.open(0);
    phone.run("console.log('x'.repeat(1000000))");
    assert_eq!(phone.sent(0)[1]["message"].as_str().unwrap().len(), 4096);
}

#[test]
fn a_console_call_inside_send_does_not_loop() {
    let phone = Phone::started();
    phone.open(0);
    phone.run("globalThis.logInSend = true; console.log('outside')");
    let logs: Vec<serde_json::Value> = phone.sent(0).into_iter().filter(|frame| frame["t"] == "log").collect();
    assert_eq!(logs, [serde_json::json!({ "t": "log", "level": "log", "message": "outside" })]);
    assert_eq!(phone.json("printed.length"), 2, "the console call inside send did not reach the console");
}

#[test]
fn a_reload_frame_calls_devsettings_reload() {
    let phone = Phone::started();
    phone.open(0);
    phone.frame(0, &serde_json::json!({ "t": "reload", "build": 5, "reason": "a full build" }));
    assert_eq!(phone.json("reloads.length"), 1);
    assert_eq!(phone.json("__ferrobase_dev__.build"), 5);
}

#[test]
fn a_reload_frame_is_applied_one_time_for_one_build() {
    let phone = Phone::started();
    phone.open(0);
    for _ in 0..2 {
        phone.frame(0, &serde_json::json!({ "t": "reload", "build": 4, "reason": "r" }));
    }
    assert_eq!(phone.json("reloads.length"), 1);
    phone.frame(0, &serde_json::json!({ "t": "reload", "build": 6, "reason": "r" }));
    assert_eq!(phone.json("reloads.length"), 2);
}

#[test]
fn load_sends_the_secret_and_runs_the_text_with_a_source_url() {
    let phone = Phone::started();
    phone.open(0);
    phone.run(
        "answers['http://127.0.0.1:8081/__ferrobase/dev/payload/1/p.js'] = { status: 200, text: 'globalThis.__ran = 1;' };
         answers['http://127.0.0.1:8081/__ferrobase/dev/payload/1/t.js'] = { status: 200, text: 'throw new Error(\"in the patch\")' };
         globalThis.evaluated = [];
         const realEval = globalThis.eval;
         globalThis.eval = function (text) { evaluated.push(text); return realEval(text); };
         globalThis.results = [];
         __ferrobase_dev__.load('/__ferrobase/dev/payload/1/p.js').then(() => results.push('ok'), (e) => results.push('failed ' + e.message));
         __ferrobase_dev__.load('/__ferrobase/dev/payload/1/t.js').then(() => results.push('ok'), (e) => results.push('failed ' + e.message));",
    );
    assert_eq!(phone.json("globalThis.__ran"), 1);
    assert_eq!(phone.json("results"), serde_json::json!(["ok", "failed in the patch"]));
    assert_eq!(phone.json("fetches[0].init.headers['X-Ferrobase-Dev-Secret']"), "k-secret");
    assert_eq!(phone.json("evaluated[0]"), "globalThis.__ran = 1;\n//# sourceURL=http://127.0.0.1:8081/__ferrobase/dev/payload/1/p.js");
    // A host with `globalEvalWithSourceUrl` (no device of the facts has it) gets the text and the URL.
    phone.run(
        "globalThis.globalEvalWithSourceUrl = function (text, url) { globalThis.withUrl = [text, url]; };
         __ferrobase_dev__.load('/__ferrobase/dev/payload/1/p.js');",
    );
    assert_eq!(phone.json("withUrl"), serde_json::json!(["globalThis.__ran = 1;", "http://127.0.0.1:8081/__ferrobase/dev/payload/1/p.js"]));
}

#[test]
fn a_failed_load_rejects() {
    let phone = Phone::started();
    phone.run(
        "answers['http://127.0.0.1:8081/x.js'] = { status: 403, text: 'no' };
         globalThis.results = [];
         __ferrobase_dev__.load('/x.js').then(() => results.push('ok'), (e) => results.push('rejected ' + e.message));",
    );
    let results = phone.json("results");
    let text = results[0].as_str().unwrap();
    assert!(text.starts_with("rejected ") && text.contains("403") && text.contains("/x.js"), "{results}");
}

#[test]
fn a_reconnect_keeps_the_client_id() {
    let phone = Phone::started();
    phone.open(0);
    phone.run("sockets[0].onclose({ code: 1006 })");
    assert_eq!(phone.json("sockets.length"), 1, "a socket opened before the delay");
    phone.run("timers[0].run()");
    assert_eq!(phone.json("sockets.length"), 2);
    phone.open(1);
    assert_eq!(phone.sent(1)[0]["client"], "c-1");
    assert_eq!(phone.sent(1)[0]["t"], "hello");
}

#[test]
fn a_reconnect_uses_the_one_delay() {
    let phone = Phone::started();
    phone.open(0);
    phone.run("sockets[0].onclose({ code: 1001 })");
    assert_eq!(phone.json("timers.map((t) => t.ms)"), serde_json::json!([1000]));
    phone.run("timers[0].run()");
    phone.open(1);
    phone.run("sockets[1].onclose({ code: 1006 })");
    assert_eq!(phone.json("timers.map((t) => t.ms)"), serde_json::json!([1000, 1000]));
}

#[test]
fn a_close_with_4003_reloads_one_time() {
    let phone = Phone::started();
    phone.open(0);
    phone.run("sockets[0].onclose({ code: 4003 })");
    phone.run("sockets[0].onclose({ code: 4003 })");
    assert_eq!(phone.json("reloads"), serde_json::json!(["secret"]));
    assert_eq!(phone.json("timers.length"), 0, "a new socket was planned");
    assert_eq!(phone.json("sockets.length"), 1);
}

#[test]
fn an_update_with_a_patch_and_no_runtime_reloads() {
    let phone = Phone::started();
    phone.open(0);
    let update = serde_json::json!({ "t": "update", "build": 5, "js": { "url": "/p.js", "seq": 1, "changedIds": ["a"] } });
    phone.frame(0, &update);
    assert_eq!(phone.json("reloads.length"), 1);
    assert_eq!(phone.sent(0).last().unwrap(), &serde_json::json!({ "t": "applied", "build": 5, "result": "reload" }));
}

/// On Android the LogBox screen of an error is a dialog of its own. LogBox closes it in a `setTimeout`, which a reload in
/// the same turn never lets run, so the dialog stayed over the app that loaded again (a black screen, found by
/// `e2e-native/run-dev.sh android error`). The shell closes the dialog itself, just before it reloads.
#[test]
fn a_reload_closes_the_native_logbox_before_it_reloads() {
    let phone = Phone::with_logbox();
    phone.open(0);
    phone.frame(0, &build_error());
    phone.run("flush()");
    phone.frame(0, &serde_json::json!({ "t": "update", "build": 5, "js": { "url": "/p.js", "seq": 1, "changedIds": ["a"] } }));
    assert_eq!(phone.json("order"), serde_json::json!(["hide", "reload"]));
    phone.frame(0, &serde_json::json!({ "t": "reload", "build": 6, "reason": "r" }));
    assert_eq!(phone.json("order"), serde_json::json!(["hide", "reload", "hide", "reload"]));
}

#[test]
fn a_throwing_logbox_hide_does_not_stop_the_reload() {
    let phone = Phone::started();
    phone.open(0);
    phone.run("globalThis.hideThrows = true");
    phone.frame(0, &serde_json::json!({ "t": "reload", "build": 6, "reason": "r" }));
    assert_eq!(phone.json("order"), serde_json::json!(["hide", "reload"]));
}

#[test]
fn the_head_has_each_member_of_the_shell_contract() {
    let phone = Phone::head();
    let kinds = phone.json(
        "[typeof __ferrobase_dev__.client, typeof __ferrobase_dev__.build, typeof __ferrobase_dev__.send,
          typeof __ferrobase_dev__.load, typeof __ferrobase_dev__.reload, typeof __ferrobase_dev__.showError,
          __ferrobase_dev__.client, __ferrobase_dev__.build, __ferrobase_dev__.session, __ferrobase_dev__.platform,
          __ferrobase_dev__.connect]",
    );
    assert_eq!(
        kinds,
        serde_json::json!(["string", "number", "function", "function", "function", "function", "c-1", 4, "s-1", "ios", null])
    );
    // Phase 1 uses nothing of React Native and opens nothing.
    assert_eq!(phone.json("sockets.length"), 0);
}

#[test]
fn show_error_before_phase_2_is_kept_and_runs_at_connect() {
    let phone = Phone::head();
    phone.run("__ferrobase_dev__.showError('update', [{ code: 'update_error', message: 'boom' }])");
    assert_eq!(phone.json("exceptions.length"), 0);
    phone.connect();
    assert_eq!(phone.json("exceptions.length"), 1);
    assert_eq!(phone.json("typeof __ferrobase_dev__.connect"), "function");
}

#[test]
fn show_error_of_the_kind_update_is_a_logbox_exception_that_is_not_fatal() {
    let phone = Phone::started();
    phone.run(
        "__ferrobase_dev__.showError('update', [{ code: 'update_error', message: 'first' }, { code: 'update_error', message: 'second' }])",
    );
    assert_eq!(phone.json("exceptions.length"), 1);
    assert_eq!(phone.json("exceptions[0].isFatal"), false);
    let message = phone.json("exceptions[0].message");
    assert!(message.as_str().unwrap().contains("first"), "{message}");
    assert_eq!(phone.json("reloads.length"), 0);
}

/// Review 11, item 3: `load` fetches only from the origin of the bundle, and sends the secret nowhere else.
#[test]
fn load_fetches_only_from_the_origin_of_the_bundle() {
    let phone = Phone::started();
    phone.open(0);
    let refused = [
        "@evil.example/p.js",
        "//evil.example/p.js",
        "http://evil.example/p.js",
        "https://127.0.0.1:8081/p.js",
        "evil.example/p.js",
        ".evil.example/p.js",
        "\\\\evil.example/p.js",
    ];
    for url in refused {
        phone.run(&format!(
            "globalThis.results = []; __ferrobase_dev__.load({}).then(() => results.push('ok'), (e) => results.push('rejected ' + e.message));",
            serde_json::Value::from(url)
        ));
        let results = phone.json("results");
        let text = results[0].as_str().unwrap_or_default();
        assert!(text.starts_with("rejected ") && text.contains("origin"), "{url}: {results}");
        assert_eq!(phone.json("fetches.length"), 0, "{url}: a request left the origin");
    }
    // A path of the origin is fetched.
    phone.run("__ferrobase_dev__.load('/__ferrobase/dev/payload/1/p.js').catch(() => {});");
    assert_eq!(phone.json("fetches.map((f) => f.url)"), serde_json::json!(["http://127.0.0.1:8081/__ferrobase/dev/payload/1/p.js"]));
}

/// Review 11, item 4: a close with 4001 (the client fell behind the frames of the server) reloads, as the 5d shell
/// does, and plans no new socket.
#[test]
fn a_close_with_4001_reloads() {
    let phone = Phone::started();
    phone.open(0);
    phone.run("sockets[0].onclose({ code: 4001 })");
    assert_eq!(phone.json("reloads"), serde_json::json!(["behind"]));
    assert_eq!(phone.json("timers.length"), 0, "a new socket was planned");
}

/// Review 11, item 6: `clear` removes only the LogBox entries that the shell added, of its kind, also one that LogBox
/// adds after the `clear`; the app's own entries stay.
#[test]
fn clear_removes_only_the_entries_of_the_shell_of_that_kind() {
    let phone = Phone::started();
    phone.open(0);
    phone.run("logs.add({ message: 'of the app' }); notify();");
    let error =
        |kind: &str, message: &str| serde_json::json!({ "t": "error", "kind": kind, "errors": [{ "code": "x", "message": message }] });
    phone.frame(0, &error("build", "build one"));
    phone.frame(0, &error("update", "update one"));
    // An entry that LogBox adds after the clear of its kind.
    phone.run("globalThis.deferAdd = true;");
    phone.frame(0, &error("build", "build late"));
    phone.frame(0, &serde_json::json!({ "t": "clear", "kind": "build" }));
    phone.run("globalThis.deferAdd = false; for (const add of pendingAdds.splice(0)) { add(); }");
    assert_eq!(phone.json("Array.from(logs).map((log) => log.message)"), serde_json::json!(["of the app", "update one"]));
    assert_eq!(phone.json("cleared"), 0, "the shell cleared each entry of LogBox");
    // A later entry of the kind stays until the next clear.
    phone.frame(0, &error("build", "build two"));
    // A build error with no file has the form of a transform error (Task 16).
    assert_eq!(
        phone.json("Array.from(logs).map((log) => log.message)"),
        serde_json::json!(["of the app", "update one", "TransformError build two"])
    );
}

/// Review 11, item 7: a frame that is not JSON is logged and dropped; the socket goes on.
#[test]
fn a_frame_that_is_not_json_is_dropped() {
    let phone = Phone::started();
    phone.open(0);
    phone.run("globalThis.threw = null; try { sockets[0].onmessage({ data: 'not json' }); } catch (e) { threw = String(e); }");
    assert_eq!(phone.json("threw"), serde_json::Value::Null, "a bad frame threw out of the handler");
    let printed = phone.json("printed");
    assert!(printed.as_array().unwrap().iter().any(|line| line[0] == "warn" && line.to_string().contains("not json")), "{printed}");
    phone.frame(0, &serde_json::json!({ "t": "reload", "build": 9, "reason": "r" }));
    assert_eq!(phone.json("reloads.length"), 1, "the socket did not go on after the bad frame");
}

/// The modules that React Native's `LogBoxData` imports, as stand-ins, by the names that QuickJS gives its relative
/// imports. Only the module under test is React Native's own text.
const LOGBOX_DATA_IMPORTS: &[(&str, &str)] = &[
    (
        "react-native/src/private/devsupport/rndevtools/FuseboxSessionObserver",
        "export default { subscribe() { return { unsubscribe() {} }; }, hasActiveSession() { return false; } };",
    ),
    (
        "react-native/src/private/devsupport/rndevtools/TracingStateObserver",
        "export default { subscribe() { return { unsubscribe() {} }; }, isTracing() { return false; } };",
    ),
    ("react-native/src/private/utilities/toExtendedError", "export default (error) => error;"),
    ("react-native/Libraries/Core/Devtools/parseErrorStack", "export default () => [];"),
    ("react-native/Libraries/NativeModules/specs/NativeLogBox", "export default null;"),
    (
        "react-native/Libraries/LogBox/Data/LogBoxLog",
        "export default class LogBoxLog { constructor(data) { Object.assign(this, data); this.count = 1; } incrementCount() { this.count += 1; } };",
    ),
    (
        "react-native/Libraries/LogBox/Data/parseLogBoxLog",
        "export function parseLogBoxException(error) { return { level: 'error', category: error.message, message: { content: error.message, substitutions: [] }, extraData: error.extraData }; }",
    ),
    ("react", "export const createElement = () => null;"),
];

/// `code` with its JSX compiled to `React.createElement` calls (QuickJS has no JSX; the module has one component).
fn jsx_to_script(code: &str) -> String {
    let path = std::path::Path::new("LogBoxData.jsx");
    let allocator = oxc::allocator::Allocator::default();
    let parsed = oxc::parser::Parser::new(&allocator, code, oxc::span::SourceType::from_path(path).unwrap()).parse();
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let mut program = parsed.program;
    let scoping = oxc::semantic::SemanticBuilder::new().build(&program).semantic.into_scoping();
    let mut options = oxc::transformer::TransformOptions::default();
    options.jsx.runtime = oxc::transformer::JsxRuntime::Classic;
    let transformed = oxc::transformer::Transformer::new(&allocator, path, &options).build_with_scoping(scoping, &mut program);
    assert!(transformed.diagnostics.is_empty(), "{:?}", transformed.diagnostics);
    oxc::codegen::Codegen::new().build(&program).code
}

/// The note after Task 12: the shell imports React Native's private module `LogBoxData`, which is no public API. This
/// test runs the module of the pinned React Native (the example's `node_modules`, Flow stripped by the native build) in
/// QuickJS, at the path that the shell imports, and calls each function that the shell calls on it, as the shell does.
/// A version of React Native that moves the module, removes one of the functions, or changes what `observe` gives makes
/// this test fail. The stand-ins of the module's own imports are the minimum to load it.
#[test]
fn the_logbox_data_module_of_the_pinned_react_native_has_what_the_shell_calls() {
    let specifier = SHELL
        .lines()
        .find_map(|line| line.strip_prefix("import * as LogBoxData from '")?.strip_suffix("';"))
        .expect("the shell imports no LogBoxData");
    let react_native = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules/react-native");
    let package = std::fs::read_to_string(react_native.join("package.json"))
        .unwrap_or_else(|e| panic!("{}: {e}: run `pnpm install --frozen-lockfile` in example/", react_native.display()));
    let version = serde_json::from_str::<serde_json::Value>(&package).unwrap()["version"].clone();
    let file = react_native.join(format!("{}.js", specifier.strip_prefix("react-native/").unwrap()));
    let source =
        std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("React Native {version} has no {specifier} ({}): {e}", file.display()));
    let code = jsx_to_script(&ferrobase_build::strip_flow_for_tests(specifier, &source).unwrap());
    let mut called: Vec<&str> = SHELL
        .split("parts.LogBoxData.")
        .skip(1)
        .map(|rest| &rest[..rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(rest.len())])
        .collect();
    called.sort_unstable();
    called.dedup();
    assert_eq!(called, ["dismiss", "observe", "setSelectedLog"], "the shell calls other functions of LogBoxData: extend this test");

    let runtime = Runtime::new().unwrap();
    let context = Context::full(&runtime).unwrap();
    let result = context.with(|ctx| {
        ctx.eval::<(), _>(
            "globalThis.global = globalThis; globalThis.immediates = []; globalThis.setImmediate = (run) => { immediates.push(run); return immediates.length; }; globalThis.setTimeout = () => 0; globalThis.clearTimeout = () => {};",
        )
        .catch(&ctx)
        .unwrap();
        for (name, text) in LOGBOX_DATA_IMPORTS {
            Module::evaluate(ctx.clone(), *name, *text).catch(&ctx).unwrap().finish::<()>().catch(&ctx).unwrap();
        }
        let declared = Module::declare(ctx.clone(), specifier, code.as_str()).catch(&ctx).unwrap();
        // The calls of the shell: `observe` with an observer that keeps `state.logs`; an entry that LogBox adds (by
        // `addException`, as `LogBox.addException` does) in `setImmediate`; then `dismiss` of that entry.
        let probe = format!(
            r"
import * as LogBoxData from '{specifier}';
const kinds = {{}};
for (const name of {called:?}) {{ kinds[name] = typeof LogBoxData[name]; }}
const seen = [];
let entries = [];
LogBoxData.observe((state) => {{
    entries = Array.from(state.logs);
    seen.push(entries.map((entry) => entry.extraData && entry.extraData.ferrobaseDev));
}});
const flush = () => {{ while (immediates.length > 0) {{ for (const run of immediates.splice(0)) {{ run(); }} }} }};
LogBoxData.addException({{ message: 'm', extraData: {{ ferrobaseDev: {{ kind: 'build', clears: 0 }} }} }});
flush();
for (const entry of entries) {{ LogBoxData.dismiss(entry); }}
flush();
globalThis.result = JSON.stringify({{ kinds, seen }});
"
        );
        let promise = Module::evaluate(ctx.clone(), "probe", probe).catch(&ctx).unwrap();
        promise.finish::<()>().catch(&ctx).unwrap();
        drop(declared);
        ctx.eval::<String, _>("result").catch(&ctx).unwrap()
    });
    let result: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(
        result["kinds"],
        serde_json::json!({ "dismiss": "function", "observe": "function", "setSelectedLog": "function" }),
        "React Native {version}"
    );
    // The call at `observe`, the call after the entry came, and the call after `dismiss`: the entry is in
    // `state.logs` with its `extraData`, and `dismiss` removes it.
    let entry = serde_json::json!({ "kind": "build", "clears": 0 });
    assert_eq!(result["seen"], serde_json::json!([[], [entry], []]), "React Native {version}");
}

/// A build error of two files, as the server sends it: the first has a code frame. Its message has `: `, which
/// LogBox's pattern of a syntax error would take as the end of the file name.
fn build_error() -> serde_json::Value {
    serde_json::json!({ "t": "error", "kind": "build", "errors": [
        { "code": "syntax_error", "message": "Unexpected token: expected '>'", "file": "app/index.tsx", "line": 3, "column": 5,
          "frame": "  2 | export default function Home() {\n> 3 |     return <View\n    |     ^\n  4 | }" },
        { "code": "syntax_error", "message": "second", "file": "app/b.tsx", "line": 1, "column": 1 },
    ] })
}

/// The kept test of spec 16 (the form of the run: the real `LogBoxData` and `parseLogBoxLog` of the pinned React
/// Native, Flow stripped, in QuickJS): the shell's form of a build error is a syntax entry of LogBox, which LogBox shows
/// as a screen that the developer cannot close, with the file and the place of the error.
#[test]
fn a_build_error_is_a_syntax_entry_of_logbox() {
    let phone = Phone::with_logbox();
    phone.open(0);
    phone.frame(0, &build_error());
    phone.run("flush()");
    assert_eq!(phone.json("box.logs.length"), 1, "{}", phone.json("box"));
    let log = phone.json("box.logs[0]");
    assert_eq!(log["level"], "syntax", "{log}");
    assert_eq!(log["codeFrame"]["fileName"], "app/index.tsx", "{log}");
    assert_eq!(log["codeFrame"]["location"], serde_json::json!({ "row": 3, "column": 5 }), "{log}");
    assert!(log["message"]["content"].as_str().unwrap().starts_with("Unexpected token"), "{log}");
    let content = log["codeFrame"]["content"].as_str().unwrap();
    assert!(content.contains("> 3 |     return <View") && content.ends_with("and 1 more error"), "{content}");
    assert_eq!(phone.json("box.selectedLogIndex"), 0, "the syntax entry is not the one that shows");
    assert_eq!(phone.json("exceptions[0].isFatal"), true);
    assert_eq!(phone.json("reloads.length"), 0);
}

#[test]
fn clear_removes_the_entry() {
    let phone = Phone::with_logbox();
    phone.open(0);
    phone.run(
        "LogBoxDataModule.addException({ message: 'of the app', originalMessage: 'of the app', name: 'Error', componentStack: null, stack: [], id: 1, isFatal: false, isComponentError: false }); flush();",
    );
    phone.frame(0, &build_error());
    phone.run("flush()");
    assert_eq!(phone.json("box.logs.map((log) => log.level)"), serde_json::json!(["error", "syntax"]));
    assert_eq!(phone.json("box.selectedLogIndex"), 1);
    phone.frame(0, &serde_json::json!({ "t": "clear", "kind": "build" }));
    phone.run("flush()");
    // The app's own entry stays, and the syntax screen closes.
    assert_eq!(phone.json("box.logs.map((log) => log.message.content)"), serde_json::json!(["of the app"]));
    assert_eq!(phone.json("box.selectedLogIndex"), -1, "the syntax screen still shows");
    assert_eq!(phone.json("cleared"), 0, "the shell cleared each entry of LogBox");
}

#[test]
fn a_schema_error_is_a_warning() {
    let phone = Phone::with_logbox();
    phone.open(0);
    let message = "the schemas have a change with no migration file: posts.title. Run `ferrobase migrate new`";
    phone.frame(0, &serde_json::json!({ "t": "error", "kind": "schema", "errors": [{ "code": "schema_pending", "message": message }] }));
    phone.run("flush()");
    assert_eq!(phone.json("box.logs.length"), 0, "a schema error is an entry of LogBox");
    assert_eq!(phone.json("exceptions.length"), 0);
    let printed = phone.json("printed");
    let warns: Vec<&serde_json::Value> = printed.as_array().unwrap().iter().filter(|line| line[0] == "warn").collect();
    assert_eq!(warns.len(), 1, "{printed}");
    assert!(warns[0].to_string().contains("ferrobase migrate new"), "{printed}");
    // The warning is the shell's own line: no `log` frame sends the server its own text back.
    assert!(phone.sent(0).iter().all(|frame| frame["t"] != "log"), "{:?}", phone.sent(0));
}

#[test]
fn an_update_after_an_error_clears_it() {
    let phone = Phone::with_logbox();
    phone.open(0);
    phone.frame(0, &build_error());
    phone.run("flush()");
    assert_eq!(phone.json("box.logs.length"), 1);
    phone.frame(0, &serde_json::json!({ "t": "update", "build": 5, "js": { "url": "/p.js", "seq": 1, "changedIds": ["a"] } }));
    phone.run("flush()");
    assert_eq!(phone.json("box.logs.length"), 0, "the build error stays after a good update");
    assert_eq!(phone.json("box.selectedLogIndex"), -1);
    assert_eq!(phone.json("reloads.length"), 1);
}

/// An error with no file and no line (a backend that did not start) is still a syntax entry, with the message only.
#[test]
fn a_backend_error_with_no_file_is_a_syntax_entry() {
    let phone = Phone::with_logbox();
    phone.open(0);
    phone.frame(
        0,
        &serde_json::json!({ "t": "error", "kind": "backend", "errors": [{ "code": "backend_failed", "message": "the port is taken:\n8090" }] }),
    );
    phone.run("flush()");
    let log = phone.json("box.logs[0]");
    assert_eq!(log["level"], "syntax", "{log}");
    assert!(log["message"]["content"].as_str().unwrap().contains("the port is taken"), "{log}");
}

/// The syntax entry of LogBox for a build error of `file` with `message` at line 3, column 5: its level, file name and
/// place, and the text of its message.
fn syntax_entry(file: &str, message: &str) -> (serde_json::Value, serde_json::Value, serde_json::Value, String) {
    let phone = Phone::with_logbox();
    phone.open(0);
    let error = serde_json::json!({ "t": "error", "kind": "build", "errors": [
        { "code": "syntax_error", "message": message, "file": file, "line": 3, "column": 5, "frame": "> 3 | x" },
    ] });
    phone.frame(0, &error);
    phone.run("flush()");
    let log = phone.json("box.logs[0]");
    let content = log["message"]["content"].as_str().unwrap_or_default().to_string();
    (log["level"].clone(), log["codeFrame"]["fileName"].clone(), log["codeFrame"]["location"].clone(), content)
}

/// Review 16, item 3: each line break of a message (`\r\n`, `\n`, a lone `\r`, U+2028, U+2029) becomes a space, and an
/// empty message gets a fixed text, so LogBox's pattern of a syntax error always matches.
#[test]
fn each_line_break_and_an_empty_message_still_give_a_syntax_entry() {
    for message in ["one\r\ntwo", "one\ntwo", "one\rtwo", "one\u{2028}two", "one\u{2029}two", "", "   "] {
        let (level, file, place, content) = syntax_entry("app/index.tsx", message);
        assert_eq!(level, "syntax", "{message:?}");
        assert_eq!(file, "app/index.tsx", "{message:?}");
        assert_eq!(place, serde_json::json!({ "row": 3, "column": 5 }), "{message:?}");
        if message.trim().is_empty() {
            assert!(!content.trim().is_empty(), "{message:?}");
        } else {
            assert_eq!(content, "one two", "{message:?}");
        }
    }
}

/// Review 16, item 4: the file name of the entry is the file of the error as it is (the no-break space of the message
/// is not put into it).
#[test]
fn the_file_name_of_a_syntax_entry_is_the_file_as_it_is() {
    let (level, file, _, content) = syntax_entry("app/a: b.tsx", "bad: token");
    assert_eq!(level, "syntax");
    assert_eq!(file, "app/a: b.tsx");
    assert_eq!(content, "bad:\u{a0}token");
}

/// Review 16, item 5: when the shell dismisses its entry and the entry that shows comes after it, the same entry shows
/// after the dismiss (its index is one less).
#[test]
fn a_dismiss_before_the_entry_that_shows_keeps_that_entry_shown() {
    let phone = Phone::with_logbox();
    phone.open(0);
    phone.frame(
        0,
        &serde_json::json!({ "t": "error", "kind": "update", "errors": [{ "code": "update_error", "message": "of the shell" }] }),
    );
    phone.run("flush()");
    phone.run(
        "LogBoxDataModule.addException({ message: 'of the app', originalMessage: 'of the app', name: 'Error', componentStack: null, stack: [], id: 1, isFatal: false, isComponentError: false }); flush(); LogBoxDataModule.setSelectedLog(1); flush();",
    );
    assert_eq!(phone.json("box.logs.map((log) => log.message.content)"), serde_json::json!(["of the shell", "of the app"]));
    assert_eq!(phone.json("box.selectedLogIndex"), 1);
    phone.frame(0, &serde_json::json!({ "t": "clear", "kind": "update" }));
    phone.run("flush()");
    assert_eq!(phone.json("box.logs.map((log) => log.message.content)"), serde_json::json!(["of the app"]));
    assert_eq!(phone.json("box.selectedLogIndex"), 0, "the entry that showed is not the one that shows");
}

/// A plain app (an entry and one JSX file) in a copy of the native fixture, built for dev with Fast Refresh on. The copy
/// has the real `react`, `react-native` and `react-refresh` of the fixture, so the preamble is the real one.
async fn refresh_app(files: &[(&str, &str)], entry: &str) -> (App, DevNative, String) {
    let app = App::new();
    assert!(app.read("node_modules/react-refresh/package.json").contains("\"react-refresh\""), "no react-refresh in the fixture");
    for (path, text) in files {
        app.write(path, text);
    }
    let options = NativeDevOptions { fast_refresh: true, ..options(Platform::Ios) };
    let (dev, task) = DevNative::start_plain_for_tests(&app.root, entry, options).await.unwrap();
    let chunk = match &task.build {
        Ok(output) => output.chunk.clone(),
        Err(errors) => panic!("the build failed: {errors:#?}"),
    };
    (app, dev, lower(&chunk).unwrap())
}

/// Spec C2: the real preamble (React's refresh runtime from the fixture) runs before the app's code, and the footer's
/// `$RefreshReg$` of a component of app code reaches the dev runtime, which registers it in that runtime.
#[tokio::test]
async fn the_real_preamble_reaches_the_runtime() {
    let (_app, dev, lowered) = refresh_app(
        &[
            ("widget.jsx", "export function Widget() { return <view />; }\n"),
            ("entry.js", "import { Widget } from './widget.jsx';\nglobalThis.widgetType = Widget;\n"),
        ],
        "entry.js",
    )
    .await;
    let runtime = Runtime::new().unwrap();
    let context = Context::full(&runtime).unwrap();
    let result: String = context.with(|ctx| {
        ctx.eval::<(), _>(HEAD_LINE).catch(&ctx).unwrap();
        ctx.eval::<(), _>(lowered.as_str()).catch(&ctx).unwrap();
        ctx.drain_jobs().unwrap();
        ctx.eval::<String, _>(
            "(() => { const r = globalThis.__ferrobase_refresh__; const family = r.getFamilyByType(globalThis.widgetType); \
             return JSON.stringify({ hasRuntime: typeof r.register === 'function', registered: family !== undefined, \
             byId: r.getFamilyByID('widget.jsx Widget') === family, hook: globalThis.__ferrobase_refresh_hook === globalThis.__REACT_DEVTOOLS_GLOBAL_HOOK__ }); })()",
        )
        .catch(&ctx)
        .unwrap()
    });
    assert_eq!(result, r#"{"hasRuntime":true,"registered":true,"byId":true,"hook":true}"#);
    dev.close().await.unwrap();
}

/// The component file of the update tests: one component and, at the top level, a loop whose closures read their own turn.
fn widget(turns: u32, extra: &str) -> String {
    format!(
        "export function Widget() {{ return <view />; }}\nconst values = [];\nfor (let i = 0; i < {turns}; i++) {{ values.push(() => i); }}\n\
         globalThis.__loop = values.map((value) => value()).join(',');\n{extra}\n"
    )
}

/// A phone that runs the real chunk of a plain app (its entry imports `widget.jsx`) with the real shell and the real
/// dev runtime; the refresh runtime counts `performReactRefresh` in `__refreshes`. The dev engine knows the phone's
/// client id `c-1`, so a change gives it a patch.
struct Live {
    phone: Phone,
    app: App,
    dev: DevNative,
}

impl Live {
    async fn start(first: &str) -> Self {
        let (app, dev, lowered) = refresh_app(&[("widget.jsx", first), ("entry.js", "import './widget.jsx';\n")], "entry.js").await;
        dev.register_client("c-1").await;
        let phone = Phone::with_chunk(&lowered);
        phone.run(
            "globalThis.__refreshes = 0; globalThis.__ferrobase_refresh__.performReactRefresh = () => { __refreshes += 1; };\
             globalThis.__mark = 7; globalThis.order.length = 0;",
        );
        phone.open(0);
        phone.run("globalThis.trail.length = 0;");
        Self { phone, app, dev }
    }

    /// Changes `widget.jsx`, answers its payload with `status` (the text of the patch with 200), and gives the `update`
    /// frame for it with `seq` (the patch's own when `None`).
    async fn update(&self, widget: &str, build: u64, status: u16, seq: Option<u32>) -> serde_json::Value {
        let file = self.app.write("widget.jsx", widget);
        let task = self.dev.change(&[FileChange { path: file, kind: ChangeKind::Update }]).await;
        let [ClientUpdate::Patch { patch, .. }] = task.updates.as_slice() else { panic!("one patch: {:#?}", task.updates) };
        let url = payload_url(1, &patch.file);
        let text = if status == 200 { patch.code.as_str() } else { "no" };
        self.phone.run(&format!(
            "answers['http://127.0.0.1:8081{url}'] = {{ status: {status}, text: {} }}",
            serde_json::Value::String(text.to_string())
        ));
        serde_json::json!({ "t": "update", "build": build, "js": { "url": url, "seq": seq.unwrap_or(patch.seq), "changedIds": patch.changed_ids } })
    }

    fn last_applied(&self) -> serde_json::Value {
        self.phone.sent(0).into_iter().rfind(|frame| frame["t"] == "applied").expect("no applied frame")
    }
}

#[tokio::test]
async fn an_update_runs_the_patch_and_refreshes_one_time() {
    let live = Live::start(&widget(2, "")).await;
    assert_eq!(live.phone.json("__loop"), "0,1");
    let frame = live.update(&widget(3, ""), 5, 200, None).await;
    live.phone.frame(0, &frame);
    assert_eq!(live.last_applied(), serde_json::json!({ "t": "applied", "build": 5, "result": "refresh" }));
    assert_eq!(live.phone.json("__refreshes"), 1);
    assert_eq!(live.phone.json("__mark"), 7, "the app started again");
    assert_eq!(live.phone.json("reloads.length"), 0);
    assert_eq!(live.phone.json("__loop"), "0,1,2");
    live.dev.close().await.unwrap();
}

#[tokio::test]
async fn a_seq_gap_reloads() {
    let live = Live::start(&widget(2, "")).await;
    let frame = live.update(&widget(3, ""), 5, 200, Some(4)).await;
    live.phone.frame(0, &frame);
    assert_eq!(live.last_applied(), serde_json::json!({ "t": "applied", "build": 5, "result": "reload" }));
    assert_eq!(live.phone.json("reloads"), serde_json::json!(["the update 4 does not follow the update 0"]));
    assert_eq!(live.phone.json("__refreshes"), 0);
    assert_eq!(live.phone.json("__loop"), "0,1", "a patch ran after a gap");
    live.dev.close().await.unwrap();
}

#[tokio::test]
async fn a_patch_that_does_not_load_reloads() {
    let live = Live::start(&widget(2, "")).await;
    let frame = live.update(&widget(3, ""), 5, 403, None).await;
    live.phone.frame(0, &frame);
    assert_eq!(live.last_applied(), serde_json::json!({ "t": "applied", "build": 5, "result": "reload" }));
    let reloads = live.phone.json("reloads");
    assert!(reloads[0].as_str().unwrap().contains("did not load: load 403"), "{reloads}");
    assert_eq!(reloads.as_array().unwrap().len(), 1);
    assert_eq!(live.phone.json("__refreshes"), 0);
    live.dev.close().await.unwrap();
}

#[tokio::test]
async fn a_module_that_throws_is_a_logbox_error_and_the_app_stays() {
    let live = Live::start(&widget(2, "")).await;
    let frame = live.update(&widget(3, "throw new Error('boom in the module');"), 5, 200, None).await;
    live.phone.frame(0, &frame);
    assert_eq!(live.phone.json("reloads.length"), 0, "a module that throws reloads the app");
    assert_eq!(live.phone.json("exceptions.length"), 1);
    assert_eq!(live.phone.json("exceptions[0].isFatal"), false);
    assert!(
        live.phone.json("exceptions[0].message").as_str().unwrap().contains("boom in the module"),
        "{:?}",
        live.phone.json("exceptions")
    );
    assert_eq!(live.phone.json("exceptions[0].extraData.ferrobaseDev.kind"), "update");
    assert_eq!(live.phone.json("__mark"), 7);
    assert_eq!(live.last_applied(), serde_json::json!({ "t": "applied", "build": 5, "result": "none" }));
    live.dev.close().await.unwrap();
}

#[tokio::test]
async fn an_update_during_which_a_sync_connection_opens_reloads() {
    let live = Live::start(&widget(2, "")).await;
    let frame = live.update(&widget(3, "globalThis.__ferrobase_dev_connection__?.();"), 5, 200, None).await;
    live.phone.frame(0, &frame);
    assert_eq!(live.last_applied(), serde_json::json!({ "t": "applied", "build": 5, "result": "reload" }));
    assert_eq!(live.phone.json("reloads"), serde_json::json!(["the update opened a sync connection"]));
    assert_eq!(live.phone.json("__refreshes"), 0);
    live.dev.close().await.unwrap();
}

/// The patch text is the lowered one: Hermes gives a loop one binding for all its turns, and the patch has the copy per
/// turn that makes each closure read its own value.
#[tokio::test]
async fn a_patch_with_a_loop_closure_runs_as_lowered_text() {
    let live = Live::start(&widget(2, "")).await;
    let frame = live.update(&widget(3, ""), 5, 200, None).await;
    let url = frame["js"]["url"].as_str().unwrap().to_string();
    let served = live.phone.json(&format!("answers['http://127.0.0.1:8081{url}'].text")).as_str().unwrap().to_string();
    assert!(!served.contains("let i"), "the loop of the patch keeps its let binding:\n{served}");
    live.phone.frame(0, &frame);
    assert_eq!(live.phone.json("__loop"), "0,1,2");
    live.dev.close().await.unwrap();
}

/// Spec C3, stage 2, on the real chunk and the real dev runtime: a new class changes the style module and a component in
/// one update. The update is a refresh (the style module is a boundary), the style module runs before the component
/// (the walk of the runtime takes the last of `changedIds` first, and the session puts the style module last), and the app does not start again.
/// `uniwind`'s own runtime is a stand-in that records its registrations: the real one needs React Native.
#[tokio::test]
async fn an_update_with_the_style_module_and_a_component_runs_the_style_module_first() {
    let app = App::new();
    app.write(
        "node_modules/uniwind/src/index.ts",
        "export const Uniwind = { __reinit() { (globalThis.__order ??= []).push('style'); } };\n",
    );
    let widget = |class: &str| {
        format!("(globalThis.__order ??= []).push('widget');\nexport function Widget() {{ return <view className=\"{class}\" />; }}\n")
    };
    app.write("widget.jsx", widget("p-4"));
    app.write("entry.js", "import './global.css';\nimport './widget.jsx';\n");
    let options = NativeDevOptions { fast_refresh: true, ..options(Platform::Ios) };
    let (dev, task) = DevNative::start_plain_for_tests(&app.root, "entry.js", options).await.unwrap();
    let chunk = match &task.build {
        Ok(output) => output.chunk.clone(),
        Err(errors) => panic!("the build failed: {errors:#?}"),
    };
    dev.register_client("c-1").await;
    let phone = Phone::with_chunk(&lower(&chunk).unwrap());
    phone.run(
        "globalThis.__refreshes = 0; globalThis.__ferrobase_refresh__.performReactRefresh = () => { __refreshes += 1; };\
         globalThis.__mark = 7; globalThis.order.length = 0;",
    );
    phone.open(0);
    assert_eq!(phone.json("__order"), serde_json::json!(["style", "widget"]));
    phone.run("globalThis.__order = [];");

    let file = app.write("widget.jsx", widget("p-4 pt-[37px]"));
    let task = dev.change(&[FileChange { path: file, kind: ChangeKind::Update }]).await;
    let [ClientUpdate::Patch { patch, .. }] = task.updates.as_slice() else { panic!("one patch: {:#?}", task.updates) };
    // The session's order (its own function): a CSS module last, because the runtime's walk takes the last changed id first.
    let ids = ferrobase_build::style_module_runs_first(&patch.changed_ids);
    assert!(ids[1].ends_with("global.css") && ids.len() == 2, "{ids:?}");
    let url = payload_url(1, &patch.file);
    phone.run(&format!(
        "answers['http://127.0.0.1:8081{url}'] = {{ status: 200, text: {} }}",
        serde_json::Value::String(patch.code.clone())
    ));
    phone.frame(0, &serde_json::json!({ "t": "update", "build": 5, "js": { "url": url, "seq": patch.seq, "changedIds": ids } }));
    let applied = phone.sent(0).into_iter().rfind(|frame| frame["t"] == "applied").expect("no applied frame");
    assert_eq!(applied, serde_json::json!({ "t": "applied", "build": 5, "result": "refresh" }), "reloads: {}", phone.json("reloads"));
    assert_eq!(phone.json("__order"), serde_json::json!(["style", "widget"]));
    assert_eq!(phone.json("__refreshes"), 1);
    assert_eq!(phone.json("__mark"), 7);
    assert_eq!(phone.json("reloads.length"), 0);
    dev.close().await.unwrap();
}

/// The number of the entries that LogBox holds now.
fn logs_now(live: &Live) -> serde_json::Value {
    live.phone.json("logs.size")
}

/// Review of stage 2, item 1: a module that threw is a LogBox entry of the kind `update`. The good update that fixes it
/// clears the entry, as the web shell's `removeOverlay()` does; the entry must not stay over a working app.
#[tokio::test]
async fn a_good_update_after_a_throwing_module_removes_its_logbox_entry() {
    let live = Live::start(&widget(2, "")).await;
    let broken = live.update(&widget(3, "throw new Error('boom1');"), 5, 200, None).await;
    live.phone.frame(0, &broken);
    assert_eq!((logs_now(&live), live.phone.json("exceptions.length")), (serde_json::json!(1), serde_json::json!(1)));
    let fixed = live.update(&widget(4, ""), 6, 200, None).await;
    live.phone.frame(0, &fixed);
    assert_eq!(live.last_applied(), serde_json::json!({ "t": "applied", "build": 6, "result": "refresh" }));
    assert_eq!(logs_now(&live), 0, "the entry of the module that threw stays after the fix");
    assert_eq!(live.phone.json("reloads.length"), 0);
    live.dev.close().await.unwrap();
}

/// Review of stage 2, item 2: two frames that come in one tick run one after the other. The second frame does not ask
/// for its patch before the first one ran, and the `applied` frames go in the order of the builds.
#[tokio::test]
async fn two_frames_in_one_tick_run_one_after_the_other() {
    let live = Live::start(&widget(2, "")).await;
    let first = live.update(&widget(3, ""), 5, 200, None).await;
    let second = live.update(&widget(4, ""), 6, 200, None).await;
    let url = |frame: &serde_json::Value| format!("http://127.0.0.1:8081{}", frame["js"]["url"].as_str().unwrap());
    // The patch of the first frame is slow.
    live.phone.run(&format!(
        "globalThis.release = null; holds[{}] = new Promise((resolve) => {{ release = resolve; }});",
        serde_json::json!(url(&first))
    ));
    live.phone.run(&format!(
        "sockets[0].onmessage({{ data: {} }}); sockets[0].onmessage({{ data: {} }});",
        serde_json::Value::String(first.to_string()),
        serde_json::Value::String(second.to_string())
    ));
    assert_eq!(
        live.phone.json("fetches.map((fetch) => fetch.url)"),
        serde_json::json!([url(&first)]),
        "the second patch was asked for early"
    );
    live.phone.run("release()");
    let applied: Vec<serde_json::Value> = live.phone.sent(0).into_iter().filter(|frame| frame["t"] == "applied").collect();
    assert_eq!(
        applied,
        [
            serde_json::json!({ "t": "applied", "build": 5, "result": "refresh" }),
            serde_json::json!({ "t": "applied", "build": 6, "result": "refresh" }),
        ]
    );
    assert_eq!(live.phone.json("__loop"), "0,1,2,3");
    assert_eq!(live.phone.json("reloads.length"), 0);
    live.dev.close().await.unwrap();
}

/// Review of stage 2, item 2: the shell tells the server `applied` before it asks React Native to reload, for an update
/// that the runtime turns into a reload, and for a `reload` frame.
#[tokio::test]
async fn applied_goes_to_the_server_before_the_reload() {
    let live = Live::start(&widget(2, "")).await;
    let gap = live.update(&widget(3, ""), 5, 200, Some(4)).await;
    live.phone.frame(0, &gap);
    assert_eq!(live.phone.json("trail"), serde_json::json!(["send:applied", "reload"]));
    live.phone.run("trail.length = 0");
    live.phone.frame(0, &serde_json::json!({ "t": "reload", "build": 9, "reason": "a full build" }));
    assert_eq!(live.phone.json("trail"), serde_json::json!(["send:applied", "reload"]));
    live.dev.close().await.unwrap();
}

/// Review of stage 2, item 3: a socket that throws at `send` (it is closing) must not keep the app on the old code.
#[tokio::test]
async fn a_failed_send_of_applied_does_not_stop_the_reload() {
    let live = Live::start(&widget(2, "")).await;
    live.phone.run("sockets[0].send = () => { throw new Error('socket closing'); };");
    let gap = live.update(&widget(3, ""), 5, 200, Some(4)).await;
    live.phone.frame(0, &gap);
    assert_eq!(live.phone.json("reloads"), serde_json::json!(["the update 4 does not follow the update 0"]));
    live.dev.close().await.unwrap();
}

/// The longest wait for a patch, in the shell (ms).
const LOAD_MS: u64 = 10_000;

/// Review of stage 2, item 3: a patch that never comes ends the update with a reload, and the frames after it run.
#[tokio::test]
async fn a_patch_that_hangs_fails_the_update_with_a_reload() {
    let live = Live::start(&widget(2, "")).await;
    let frame = live.update(&widget(3, ""), 5, 200, None).await;
    let url = format!("http://127.0.0.1:8081{}", frame["js"]["url"].as_str().unwrap());
    live.phone.run(&format!("holds[{}] = new Promise(() => {{}});", serde_json::json!(url)));
    live.phone.frame(0, &frame);
    assert_eq!(live.phone.json("reloads.length"), 0, "the update ended before its time limit");
    live.phone.run(&format!("timers.filter((timer) => timer.ms === {LOAD_MS}).forEach((timer) => timer.run());"));
    assert_eq!(live.last_applied(), serde_json::json!({ "t": "applied", "build": 5, "result": "reload" }));
    let reloads = live.phone.json("reloads");
    assert!(reloads[0].as_str().unwrap().contains("did not load"), "{reloads}");
    assert_eq!(live.phone.json("__loop"), "0,1", "a patch ran that was late");
    live.dev.close().await.unwrap();
}

/// Review 27, item 3: a load that succeeds clears its time limit, so no timer of the limit stays for each patch.
#[tokio::test]
async fn a_load_that_succeeds_clears_its_time_limit() {
    let live = Live::start(&widget(2, "")).await;
    let frame = live.update(&widget(3, ""), 5, 200, None).await;
    live.phone.frame(0, &frame);
    assert_eq!(live.last_applied(), serde_json::json!({ "t": "applied", "build": 5, "result": "refresh" }));
    let ids = live.phone.json(&format!("timers.map((timer, index) => (timer.ms === {LOAD_MS} ? index + 1 : 0)).filter((id) => id > 0)"));
    assert_eq!(ids.as_array().map(Vec::len), Some(1), "one limit for the one load: {ids}");
    assert_eq!(live.phone.json("clearedTimers"), ids, "the limit of the load was not cleared");
    live.dev.close().await.unwrap();
}

/// Review of stage 2, item 4: a style module that threw stays pending, and it runs before the components also when the
/// next update names only a component (the runtime orders the pending style module itself).
#[tokio::test]
async fn a_pending_style_module_runs_first_on_the_retry() {
    let app = App::new();
    app.write(
        "node_modules/uniwind/src/index.ts",
        "export const Uniwind = { __reinit() { if (globalThis.__styleThrows) { throw new Error('style boom'); } (globalThis.__order ??= []).push('style'); } };\n",
    );
    let widget = |class: &str, comment: &str| {
        format!(
            "(globalThis.__order ??= []).push('widget');\nglobalThis.__n = '{comment}';\nexport function Widget() {{ return <view className=\"{class}\" />; }}\n"
        )
    };
    app.write("widget.jsx", widget("p-4", "a"));
    app.write("entry.js", "import './global.css';\nimport './widget.jsx';\n");
    let options = NativeDevOptions { fast_refresh: true, ..options(Platform::Ios) };
    let (dev, task) = DevNative::start_plain_for_tests(&app.root, "entry.js", options).await.unwrap();
    let chunk = match &task.build {
        Ok(output) => output.chunk.clone(),
        Err(errors) => panic!("the build failed: {errors:#?}"),
    };
    dev.register_client("c-1").await;
    let phone = Phone::with_chunk(&lower(&chunk).unwrap());
    phone.run("globalThis.__refreshes = 0; globalThis.__ferrobase_refresh__.performReactRefresh = () => { __refreshes += 1; };");
    phone.open(0);
    phone.run("globalThis.__order = []; globalThis.__styleThrows = true;");
    let mut build = 5;
    let mut update = |class: &str, comment: &str| {
        let file = app.write("widget.jsx", widget(class, comment));
        build += 1;
        (file, build)
    };
    // A new class changes the style module and the component; the style module throws.
    let (file, number) = update("p-4 pt-[37px]", "a");
    let task = dev.change(&[FileChange { path: file, kind: ChangeKind::Update }]).await;
    let [ClientUpdate::Patch { patch, .. }] = task.updates.as_slice() else { panic!("one patch: {:#?}", task.updates) };
    let url = payload_url(1, &patch.file);
    phone.run(&format!(
        "answers['http://127.0.0.1:8081{url}'] = {{ status: 200, text: {} }}",
        serde_json::Value::String(patch.code.clone())
    ));
    let ids = ferrobase_build::style_module_runs_first(&patch.changed_ids);
    phone.frame(0, &serde_json::json!({ "t": "update", "build": number, "js": { "url": url, "seq": patch.seq, "changedIds": ids } }));
    assert_eq!(phone.json("exceptions.length"), 1, "the style module did not throw");
    // The retry names the component only, and the style module works now.
    phone.run("globalThis.__order = []; globalThis.__styleThrows = false;");
    let (file, number) = update("p-4 pt-[37px]", "b");
    let task = dev.change(&[FileChange { path: file, kind: ChangeKind::Update }]).await;
    let [ClientUpdate::Patch { patch, .. }] = task.updates.as_slice() else { panic!("one patch: {:#?}", task.updates) };
    assert!(patch.changed_ids.iter().all(|id| !id.ends_with(".css")), "{:?}", patch.changed_ids);
    let url = payload_url(1, &patch.file);
    phone.run(&format!(
        "answers['http://127.0.0.1:8081{url}'] = {{ status: 200, text: {} }}",
        serde_json::Value::String(patch.code.clone())
    ));
    phone.frame(
        0,
        &serde_json::json!({ "t": "update", "build": number, "js": { "url": url, "seq": patch.seq, "changedIds": patch.changed_ids } }),
    );
    assert_eq!(phone.json("reloads.length"), 0);
    assert_eq!(phone.json("__order"), serde_json::json!(["style", "widget"]));
    dev.close().await.unwrap();
}

/// A CommonJS loader over `FILES` (the text of uniwind's `dist/common`), with stand-ins for React Native and `culori`.
const UNIWIND_LOADER: &str = r"
globalThis.__DEV__ = true;
const stand_ins = {
    'react-native': {
        Platform: { OS: 'ios', isTV: false, constants: {} },
        Dimensions: { get: () => ({ width: 400, height: 800 }), addEventListener() {} },
        Appearance: { getColorScheme: () => 'light', addChangeListener() {}, setColorScheme() {} },
        PixelRatio: { get: () => 2, getFontScale: () => 1 },
        StyleSheet: { hairlineWidth: 1 },
        I18nManager: { isRTL: false },
    },
    culori: { parse() {}, formatHex() {}, formatHex8() {}, interpolate() {} },
    react: { createContext: (value) => ({ value }) },
};
const cache = {};
const resolve = (from, request) => {
    const parts = from.split('/'); parts.pop();
    for (const part of request.split('/')) {
        if (part === '..') { parts.pop(); } else if (part !== '.') { parts.push(part); }
    }
    const base = parts.join('/');
    return [base + '.js', base + '/index.js'].find((file) => file in FILES);
};
function load(file) {
    if (cache[file]) { return cache[file].exports; }
    const module = { exports: {} };
    cache[file] = module;
    try { new Function('require', 'module', 'exports', FILES[file])((request) => requireFrom(file, request), module, module.exports); }
    catch (error) { throw new Error(file + ': ' + error.message); }
    return module.exports;
}
function requireFrom(from, request) {
    if (request in stand_ins) { return stand_ins[request]; }
    // The app's `require('uniwind')`: the native runtime of the package.
    if (request === 'uniwind') { return load('core/config/config.native.js'); }
    return load(resolve(from, request));
}
globalThis.runStyleModule = (code) => { new Function('require', code)((request) => requireFrom('', request)); };
globalThis.store = () => load('core/native/store.js').UniwindStore;
";

/// Copies the sources of `from` (no `node_modules`) to `to`, with the `node_modules` of the example (React Native, One).
fn copy_app_with_links(from: &std::path::Path, to: &std::path::Path) {
    for entry in walkdir::WalkDir::new(from).into_iter().filter_entry(|e| e.file_name() != "node_modules") {
        let entry = entry.unwrap();
        let target = to.join(entry.path().strip_prefix(from).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
    generate_app::link_node_modules(to, &native_app::repo()).unwrap();
}

/// The facts file, "uniwind: a second registration": uniwind's native runtime takes the style module of build 2 after
/// the one of build 1 (`__reinit` of Metro's dev mode): the store resolves the new class and the old one.
#[tokio::test]
async fn uniwinds_native_runtime_takes_a_second_registration() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-uniwind");
    let work = tempfile::tempdir().unwrap();
    let app = work.path().join("app");
    std::fs::create_dir(&app).unwrap();
    copy_app_with_links(&fixture, &app);
    let first = ferrobase_build::uniwind_native_dev_module_for_tests(&app, Platform::Ios).await.unwrap();
    std::fs::write(app.join("app/extra.tsx"), "export default () => <View className=\"pt-[37px]\" />\n").unwrap();
    let second = ferrobase_build::uniwind_native_dev_module_for_tests(&app, Platform::Ios).await.unwrap();
    assert_ne!(first, second, "the new class changed nothing in the style module");

    let dist = fixture.join("node_modules/uniwind/dist/common");
    let files: serde_json::Map<String, serde_json::Value> = walkdir::WalkDir::new(&dist)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.path().extension().is_some_and(|x| x == "js"))
        .map(|e| {
            let name = e.path().strip_prefix(&dist).unwrap().to_string_lossy().into_owned();
            (name, serde_json::Value::String(std::fs::read_to_string(e.path()).unwrap()))
        })
        .collect();
    let runtime = Runtime::new().unwrap();
    let context = Context::full(&runtime).unwrap();
    context.with(|ctx| {
        ctx.eval::<(), _>(format!("globalThis.FILES = {};", serde_json::Value::Object(files))).catch(&ctx).unwrap();
        ctx.eval::<(), _>(UNIWIND_LOADER).catch(&ctx).unwrap();
        let styles = |class: &str| {
            let code =
                format!("JSON.stringify(store().getStyles('{class}', {{}}, undefined, {{ scopedTheme: null, variables: null }}).styles)");
            ctx.eval::<String, _>(code).catch(&ctx).unwrap()
        };
        ctx.eval::<(), _>(format!("runStyleModule({});", serde_json::Value::String(first))).catch(&ctx).unwrap();
        assert_eq!(styles("pt-[37px]"), "{}", "build 1 resolves a class that it does not have");
        assert_eq!(styles("p-4"), r#"{"padding":16}"#);
        ctx.eval::<(), _>(format!("runStyleModule({});", serde_json::Value::String(second))).catch(&ctx).unwrap();
        assert_eq!(styles("pt-[37px]"), r#"{"paddingTop":37}"#);
        assert_eq!(styles("p-4"), r#"{"padding":16}"#);
    });
}
