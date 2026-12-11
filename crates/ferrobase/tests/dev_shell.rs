//! The shell of the dev client (`src/dev/shell.js`, spec 13) in QuickJS, with a small page around it: a DOM with the
//! elements that the shell uses, `location`, `sessionStorage`, and a `WebSocket` that the test drives. Each test checks
//! what the shell does (a reload, an overlay, a new socket), not its text (review of Task 23).
use ferrobase::dev::clients::{CLOSE_BEHIND, DEV_SHELL};
use rquickjs::{CatchResultExt, Context, Runtime};
use serde_json::{Value, json};

/// The page around the shell. `__storage` is the text of `sessionStorage` from the page before (the same tab).
const PAGE: &str = r#"
class El {
    constructor(tag) { this.tag = tag; this.attrs = {}; this.children = []; this.parent = null; this.listeners = {}; this.style = {}; this.textContent = ''; this.id = ''; }
    setAttribute(name, value) { this.attrs[name] = String(value); }
    getAttribute(name) { return name in this.attrs ? this.attrs[name] : null; }
    attachShadow() { this.shadow = new El('#shadow'); return this.shadow; }
    append(...children) { for (const child of children) { child.parent = this; this.children.push(child); } }
    remove() { if (this.parent) { this.parent.children = this.parent.children.filter((c) => c !== this); this.parent = null; } }
    addEventListener(type, listener) { (this.listeners[type] ??= []).push(listener); }
}
function find(root, test) {
    for (const child of root.children) {
        if (test(child)) return child;
        const below = find(child, test);
        if (below) return below;
    }
    return null;
}
const meta = new El('meta');
meta.setAttribute('content', __content);
globalThis.window = globalThis;
globalThis.document = {
    head: new El('head'),
    body: new El('body'),
    createElement: (tag) => new El(tag),
    querySelector: (selector) => (selector === 'meta[name="ferrobase-dev"]' ? meta : null),
    querySelectorAll: () => [],
    getElementById(id) { return find(this.body, (el) => el.id === id); },
};
document.documentElement = document.body;
globalThis.location = { protocol: 'http:', host: '127.0.0.1:1', reloads: 0, reload() { this.reloads += 1; } };
globalThis.sessionStorage = {
    items: JSON.parse(__storage),
    getItem(key) { return key in this.items ? this.items[key] : null; },
    setItem(key, value) { this.items[key] = String(value); },
};
globalThis.crypto = { randomUUID: () => '6f1c2b9e-4a7d-4e2f-9b3a-0c5d8e7f1a2b' };
globalThis.console = { info() {}, error() {}, log() {} };
globalThis.timers = [];
globalThis.setTimeout = (callback, ms) => { timers.push(ms); };
globalThis.windowListeners = {};
globalThis.addEventListener = (type, listener) => { (windowListeners[type] ??= []).push(listener); };
globalThis.fireWindow = (type, event) => { for (const listener of windowListeners[type] ?? []) listener(event); };
globalThis.dispatched = [];
globalThis.dispatchEvent = (event) => { dispatched.push(event.detail); };
globalThis.CustomEvent = class { constructor(type, init) { this.type = type; this.detail = init?.detail; } };
globalThis.sockets = [];
globalThis.WebSocket = class {
    static OPEN = 1;
    constructor(url) { this.url = url; this.readyState = 0; this.sent = []; this.listeners = {}; sockets.push(this); }
    send(text) { this.sent.push(JSON.parse(text)); }
    addEventListener(type, listener) { (this.listeners[type] ??= []).push(listener); }
    fire(type, event) { for (const listener of this.listeners[type] ?? []) listener(event); }
};
globalThis.overlay = () => {
    const shown = document.getElementById('ferrobase-dev-overlay');
    if (!shown) return null;
    const codes = [];
    const walk = (el) => { if (el.getAttribute('data-code')) codes.push(el.getAttribute('data-code')); el.children.forEach(walk); };
    walk(shown.shadow);
    return { kind: shown.getAttribute('data-kind'), codes };
};
"#;

/// One load of a page with the shell.
struct Page {
    runtime: Runtime,
    context: Context,
}

impl Page {
    /// A page of the session `session` at the build `build`, in a tab whose `sessionStorage` holds `storage` (JSON).
    fn load(session: &str, build: u64, storage: &Value) -> Page {
        let runtime = Runtime::new().unwrap();
        let context = Context::full(&runtime).unwrap();
        context.with(|ctx| {
            let globals = ctx.globals();
            globals.set("__content", format!("{session} {build}")).unwrap();
            globals.set("__storage", storage.to_string()).unwrap();
            ctx.eval::<(), _>(PAGE).catch(&ctx).unwrap();
            ctx.eval::<(), _>(DEV_SHELL).catch(&ctx).unwrap();
        });
        let page = Page { runtime, context };
        page.run("sockets[0].readyState = 1; sockets[0].fire('open', {})");
        page
    }

    /// Runs `code`, then the jobs that it queued (the frames run in a promise chain): a promise that ends after many
    /// turns of the job queue, run to its end.
    fn run(&self, code: &str) {
        self.context.with(|ctx| {
            ctx.eval::<(), _>(code).catch(&ctx).unwrap();
            let turns: rquickjs::Promise = ctx.eval("(async () => { for (let i = 0; i < 100; i += 1) await null })()").catch(&ctx).unwrap();
            turns.finish::<()>().catch(&ctx).unwrap();
        });
        assert!(!self.runtime.is_job_pending(), "a job of the shell still waits");
    }

    /// Gives the frame `frame` to the socket `socket`.
    fn frame(&self, socket: usize, frame: &Value) {
        self.run(&format!("sockets[{socket}].fire('message', {{ data: {} }})", serde_json::to_string(&frame.to_string()).unwrap()));
    }

    /// The value of the expression `code`, as JSON.
    fn json(&self, code: &str) -> Value {
        self.context.with(|ctx| {
            let text: String = ctx.eval(format!("JSON.stringify({code})")).catch(&ctx).unwrap();
            serde_json::from_str(&text).unwrap()
        })
    }

    fn reloads(&self) -> u64 {
        self.json("location.reloads").as_u64().unwrap()
    }

    /// The `sessionStorage` of the tab, for the next load.
    fn storage(&self) -> Value {
        self.json("sessionStorage.items")
    }
}

/// A `reload` frame reloads the page once for its build. When the next load of the tab gets `reload` for the same build
/// again (a server whose page and sockets do not agree), the shell does not reload again: it shows `reload_loop`.
#[test]
fn a_reload_frame_reloads_once_for_each_build() {
    let first = Page::load("s-1", 1, &json!({}));
    first.frame(0, &json!({"t": "ready", "build": 1}));
    first.frame(0, &json!({"t": "reload", "build": 2, "reason": "a change"}));
    assert_eq!(first.reloads(), 1);
    let second = Page::load("s-1", 2, &first.storage());
    second.frame(0, &json!({"t": "reload", "build": 2, "reason": "a change"}));
    assert_eq!(second.reloads(), 0, "a second reload for the same build");
    assert_eq!(second.json("overlay()"), json!({"kind": "update", "codes": ["reload_loop"]}));
    // A later build reloads again.
    second.frame(0, &json!({"t": "reload", "build": 3, "reason": "a change"}));
    assert_eq!(second.reloads(), 1);
}

/// Review of Task 23 (item 2): the guard is for a build of one session. A `ferrobase dev` that starts again counts its
/// builds from 1 again: the tab that reloaded for build 2 of the old session reloads for build 2 of the new one.
#[test]
fn a_new_session_reloads_for_a_build_number_that_an_old_session_reloaded_for() {
    let old = Page::load("s-old", 1, &json!({}));
    old.frame(0, &json!({"t": "reload", "build": 2, "reason": "a change"}));
    assert_eq!(old.reloads(), 1);
    let new = Page::load("s-new", 1, &old.storage());
    new.frame(0, &json!({"t": "reload", "build": 2, "reason": "a change"}));
    assert_eq!(new.reloads(), 1, "the build 2 of another session");
    assert_eq!(new.json("overlay()"), Value::Null);
}

/// A socket that the server closes with `CLOSE_BEHIND` reloads the page; another close connects again later with the
/// same client id (spec D34), and does not reload.
#[test]
fn a_close_for_a_page_that_fell_behind_reloads_and_another_close_connects_again() {
    let behind = Page::load("s-1", 1, &json!({}));
    behind.run(&format!("sockets[0].fire('close', {{ code: {CLOSE_BEHIND} }})"));
    assert_eq!((behind.reloads(), behind.json("timers.length")), (1, json!(0)));
    let lost = Page::load("s-1", 1, &json!({}));
    lost.run("sockets[0].fire('close', { code: 1006 })");
    assert_eq!((lost.reloads(), lost.json("timers.length")), (0, json!(1)));
}

/// Ruling after Task 28: the shell sends `applied` with `reload` before the page goes. The runtime asks for the reload
/// with `shell.reload` inside `applyJs` (as `src/dev/runtime.js` does); the shell holds it until `applied` is sent.
#[test]
fn applied_with_reload_goes_out_before_the_reload() {
    let page = Page::load("s-1", 1, &json!({}));
    page.frame(0, &json!({"t": "ready", "build": 1}));
    page.run(
        "location.reload = function () { this.reloads += 1; globalThis.sentAtReload = sockets[0].sent.slice(1); };
         __ferrobase_dev__.applyJs = async () => { __ferrobase_dev__.reload('no boundary'); return 'reload'; };",
    );
    let js = json!({"url": "/__ferrobase/dev/payload/1/p.js", "seq": 1, "changedIds": ["a.js"]});
    page.frame(0, &json!({"t": "update", "build": 2, "js": js}));
    assert_eq!(page.reloads(), 1);
    assert_eq!(page.json("sentAtReload"), json!([{"t": "applied", "build": 2, "result": "reload"}]));
    // With no runtime, the same order.
    let bare = Page::load("s-1", 1, &json!({}));
    bare.run("location.reload = function () { this.reloads += 1; globalThis.sentAtReload = sockets[0].sent.slice(1); };");
    bare.frame(0, &json!({"t": "update", "build": 2, "js": js}));
    assert_eq!(bare.reloads(), 1);
    assert_eq!(bare.json("sentAtReload"), json!([{"t": "applied", "build": 2, "result": "reload"}]));
}

/// A reload that the runtime asks for while an update runs (`invalidate` in an `accept` function) is a reload of that
/// update, though `applyJs` gives another result: `applied` says `reload`, then the page goes.
#[test]
fn a_reload_asked_during_an_update_is_its_result() {
    let page = Page::load("s-1", 1, &json!({}));
    page.run(
        "location.reload = function () { this.reloads += 1; globalThis.sentAtReload = sockets[0].sent.slice(1); };
         __ferrobase_dev__.applyJs = async () => { __ferrobase_dev__.reload('invalidate a.js'); return 'refresh'; };",
    );
    let js = json!({"url": "/__ferrobase/dev/payload/1/p.js", "seq": 1, "changedIds": ["a.js"]});
    page.frame(0, &json!({"t": "update", "build": 2, "js": js}));
    assert_eq!(page.reloads(), 1);
    assert_eq!(page.json("sentAtReload"), json!([{"t": "applied", "build": 2, "result": "reload"}]));
    assert_eq!(page.json("dispatched"), json!([{"build": 2, "result": "reload"}]));
}

/// Review 29, item 4: an `applyJs` that rejects does not drop the reload that it asked for: `applied` says `reload`, then
/// the page goes with that reason. With no reload asked, the reason is the rejection.
#[test]
fn a_rejected_update_sends_applied_with_reload_and_reloads() {
    for (body, reason) in
        [("__ferrobase_dev__.reload('HELD_REASON'); throw new Error('BOOM');", "HELD_REASON"), ("throw new Error('BOOM');", "BOOM")]
    {
        let page = Page::load("s-1", 1, &json!({}));
        page.run(&format!(
            "globalThis.reasons = [];
             console.info = (text) => reasons.push(text);
             location.reload = function () {{ this.reloads += 1; globalThis.sentAtReload = sockets[0].sent.slice(1); }};
             __ferrobase_dev__.applyJs = async () => {{ {body} }};"
        ));
        let js = json!({"url": "/__ferrobase/dev/payload/1/p.js", "seq": 1, "changedIds": ["a.js"]});
        page.frame(0, &json!({"t": "update", "build": 2, "js": js}));
        assert_eq!(page.reloads(), 1, "{body}");
        assert_eq!(page.json("sentAtReload"), json!([{"t": "applied", "build": 2, "result": "reload"}]), "{body}");
        let reasons = page.json("reasons");
        assert!(reasons.as_array().unwrap().iter().any(|text| text.as_str().unwrap().contains(reason)), "{body}: {reasons}");
    }
}

/// Final review, item 4 (spec 11, "A reload in these rules"): a `reload` frame that comes while a build error covers
/// the page does not reload it: the page waits. A next error keeps it waiting; the next other message reloads the page
/// in its place (the update does not run on the old code).
#[test]
fn a_reload_waits_while_a_build_error_covers_the_page() {
    let page = Page::load("s-1", 1, &json!({}));
    page.run("globalThis.applies = 0; __ferrobase_dev__.applyJs = async () => { applies += 1; return 'refresh'; };");
    page.frame(0, &json!({"t": "ready", "build": 1}));
    page.frame(0, &json!({"t": "error", "kind": "build", "errors": [{"code": "syntax_error", "message": "x"}]}));
    page.frame(0, &json!({"t": "reload", "build": 2, "reason": "a change"}));
    assert_eq!(page.reloads(), 0, "a reload while the build error shows");
    page.frame(0, &json!({"t": "error", "kind": "build", "errors": [{"code": "syntax_error", "message": "y"}]}));
    page.frame(0, &json!({"t": "ready", "build": 1, "error": {"kind": "build", "errors": [{"code": "syntax_error", "message": "y"}]}}));
    assert_eq!(page.reloads(), 0, "a reload while the build error still shows");
    let js = json!({"url": "/__ferrobase/dev/payload/1/p.js", "seq": 1, "changedIds": ["a.js"]});
    page.frame(0, &json!({"t": "update", "build": 3, "js": js}));
    assert_eq!((page.reloads(), page.json("applies")), (1, json!(0)));
    // With no error on the page, a reload frame reloads at once.
    let plain = Page::load("s-1", 1, &json!({}));
    plain.frame(0, &json!({"t": "reload", "build": 2, "reason": "a change"}));
    assert_eq!(plain.reloads(), 1);
}

/// Re-review item 4: the frame that starts a waiting reload is answered as each other frame: an `update` or a `reload`
/// sends `applied` with `reload` for its build before the page goes. A `ready` or a `clear` has no answer.
#[test]
fn the_frame_that_starts_a_waiting_reload_sends_applied_with_reload_first() {
    let error = json!({"t": "error", "kind": "build", "errors": [{"code": "syntax_error", "message": "x"}]});
    let js = json!({"url": "/__ferrobase/dev/payload/1/p.js", "seq": 1, "changedIds": ["a.js"]});
    let waited = json!({"t": "applied", "build": 2, "result": "reload"});
    let answer = json!({"t": "applied", "build": 3, "result": "reload"});
    let cases = [
        (json!({"t": "update", "build": 3, "js": js}), json!([waited, answer])),
        (json!({"t": "reload", "build": 3, "reason": "another change"}), json!([waited, answer])),
        (json!({"t": "ready", "build": 2}), json!([waited])),
        (json!({"t": "clear", "kind": "build"}), json!([waited])),
    ];
    for (frame, sent) in cases {
        let page = Page::load("s-1", 1, &json!({}));
        page.run("location.reload = function () { this.reloads += 1; globalThis.sentAtReload = sockets[0].sent.slice(1); };");
        page.frame(0, &json!({"t": "ready", "build": 1}));
        page.frame(0, &error);
        page.frame(0, &json!({"t": "reload", "build": 2, "reason": "a change"}));
        page.frame(0, &frame);
        assert_eq!(page.reloads(), 1, "{frame}");
        assert_eq!(page.json("sentAtReload"), sent, "{frame}");
    }
}

/// Final review, item 1: the server drops the state of a page whose socket closed with 1001, as the browser closes it
/// when it puts the page into the back-forward cache. A page restored from that cache loads again; a first show does not.
#[test]
fn a_page_restored_from_the_back_forward_cache_reloads() {
    let page = Page::load("s-1", 1, &json!({}));
    page.run("fireWindow('pageshow', { persisted: false })");
    assert_eq!(page.reloads(), 0);
    page.run("fireWindow('pageshow', { persisted: true })");
    assert_eq!(page.reloads(), 1);
}

/// Review of Task 23 (item 6): a `ready` with no error clears the overlay that shows (the error was fixed while the
/// socket was away).
#[test]
fn a_ready_with_no_error_clears_the_overlay() {
    let page = Page::load("s-1", 1, &json!({}));
    page.frame(0, &json!({"t": "error", "kind": "build", "errors": [{"code": "syntax_error", "message": "x"}]}));
    assert_eq!(page.json("overlay()"), json!({"kind": "build", "codes": ["syntax_error"]}));
    page.frame(0, &json!({"t": "ready", "build": 1}));
    assert_eq!(page.json("overlay()"), Value::Null);
    // A `ready` with an error shows it.
    page.frame(0, &json!({"t": "ready", "build": 1, "error": {"kind": "backend", "errors": [{"code": "boom", "message": "x"}]}}));
    assert_eq!(page.json("overlay()"), json!({"kind": "backend", "codes": ["boom"]}));
}
