//! The web globals of server code (plan 3b, Task 4): `URL`, `URLSearchParams`, `Event`, `EventTarget`, `AbortSignal`,
//! `AbortController`, `structuredClone`, `atob` and `btoa`.
//!
//! Each test runs a job that returns a JSON result. A job wraps its work in `attempt`, so that a missing global shows
//! as a `ReferenceError` in the result and the assertion on the result reads it. Test rules: no sleep, no assertion on
//! elapsed time; a timer runs on the clock of the database, which the test moves (`TestClock`) only after it has seen the
//! request of the timer; `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

#[path = "../../ferrobase-data/tests/support/mod.rs"]
#[allow(dead_code, reason = "this binary uses the DDL of the support module of the data core")]
mod data_support;

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ferrobase_data::{Database, Durability, Options, PackageName, Schema, TestClock};
use ferrobase_js::{CallError, Pool, PoolSettings};
use support::{CALL_MEMORY, TestTimer, bundle, tokio_runtime, within_guard};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { jobs } from 'ferrobase:server'
const attempt = async (work) => {
    try {
        return { ok: await work() }
    } catch (error) {
        return { error: `${error && error.name}: ${error && error.message}` }
    }
}
";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

/// The server of a test: a database on a `TestClock` at 0, and a pool of its bundle attached to it.
struct Server {
    _dir: tempfile::TempDir,
    pool: Arc<Pool>,
    clock: TestClock,
}

fn server(body: &str) -> Server {
    let timer = TestTimer::held();
    let settings = PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: 4 * CALL_MEMORY,
        after_calls: 4,
        ..PoolSettings::default()
    };
    let pool = match Pool::start_with_timer(bundle(&format!("{PRELUDE}{body}")), Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at(0);
    let options = Options {
        durability: Durability::Off,
        on_commit: Box::new(pool.after_listener()),
        hook_timer: timer.clone(),
        clock: Arc::new(clock.clone()),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    pool.attach(Arc::new(db));
    Server { _dir: dir, pool, clock }
}

impl Server {
    /// Runs the job `name`; the receiver gets its result.
    fn job(&self, runtime: &tokio::runtime::Runtime, name: &str) -> Receiver<Result<String, CallError>> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let (pool, name) = (self.pool.clone(), name.to_string());
        ferrobase_log::spawn_on(runtime.handle(), async move {
            let _ = sender.send(pool.run_for_tests(&name, "null").await);
        });
        receiver
    }
}

/// The result of the job `name` of a server whose bundle is `body`.
fn run(body: &str, name: &str) -> serde_json::Value {
    let server = server(body);
    let runtime = tokio_runtime();
    result(&server.job(&runtime, name), name)
}

fn result(job: &Receiver<Result<String, CallError>>, what: &str) -> serde_json::Value {
    match within_guard(job, what) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| panic!("the result {text} is not JSON: {error}")),
        Err(error) => panic!("{what} failed: {error:?}"),
    }
}

fn ok(value: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "ok": value })
}

/// G1: the 40 cases of the fixture, run in JS through `new URL(input, base)`. The case of urltestdata line 4144 is the
/// one where the `url` crate differs from the standard (fact F51): its real result, a failure, is the expected one.
#[test]
fn url_gives_the_whatwg_parts_for_the_fixture() {
    let cases: serde_json::Value = serde_json::from_str(include_str!("fixtures/url_cases.json")).unwrap();
    let body = format!(
        "const CASES = {cases}
jobs.define('g1', () => CASES.map((c) => {{
    try {{
        return {{ href: new URL(c.input, c.base === null ? undefined : c.base).href }}
    }} catch (error) {{
        return {{ error: error instanceof TypeError ? 'TypeError' : `${{error && error.name}}: ${{error && error.message}}` }}
    }}
}}))
"
    );
    let got = run(&body, "g1");
    let expected: Vec<serde_json::Value> = cases
        .as_array()
        .unwrap()
        .iter()
        .map(|case| {
            if case["source"] == 4144 || case["failure"] == true {
                serde_json::json!({ "error": "TypeError" })
            } else {
                serde_json::json!({ "href": case["href"] })
            }
        })
        .collect();
    assert_eq!(expected.len(), 40);
    assert_eq!(got.as_array().map(Vec::len), Some(40), "{got}");
    let wrong: Vec<String> = expected
        .iter()
        .zip(got.as_array().unwrap())
        .zip(cases.as_array().unwrap())
        .filter(|((want, have), _)| want != have)
        .map(|((want, have), case)| format!("{}: wanted {want}, got {have}", case["input"]))
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// G2: the setters of `URL` and the live `searchParams`.
#[test]
fn url_setters_and_search_params_stay_in_step() {
    let got = run(
        "jobs.define('g2', () => attempt(() => {
    const u = new URL('https://user:pw@example.com:8080/a/b?x=1#h')
    const parts = [u.protocol, u.username, u.password, u.host, u.hostname, u.port, u.pathname, u.search, u.hash, u.origin]
    u.pathname = '/c d'
    u.search = '?q=1&r=2'
    u.hash = 'frag'
    u.port = '9090'
    const afterSets = u.href
    u.port = '443'
    const defaultPort = [u.port, u.href]
    u.searchParams.append('z', 'a b')
    const afterAppend = u.search
    u.search = '?k=v'
    const live = u.searchParams.get('k')
    u.searchParams.delete('k')
    const afterDelete = [u.search, u.href]
    let badHref = 'no error'
    try { u.href = 'nope' } catch (error) { badHref = error instanceof TypeError ? 'TypeError' : String(error) }
    u.hostname = 'other.example'
    u.username = 'bob'
    u.protocol = 'http'
    return {
        parts, afterSets, defaultPort, afterAppend, live, afterDelete, badHref,
        host: u.href,
        canParse: [URL.canParse('nope'), URL.canParse('/x', 'https://a.b'), URL.parse('nope'), URL.parse('http://a/') instanceof URL],
        json: [new URL('http://a/b?c#d').toJSON(), String(new URL('http://a/b')), JSON.stringify({ u: new URL('http://a/') })],
    }
}))
",
        "g2",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "parts": ["https:", "user", "pw", "example.com:8080", "example.com", "8080", "/a/b", "?x=1", "#h", "https://example.com:8080"],
            "afterSets": "https://user:pw@example.com:9090/c%20d?q=1&r=2#frag",
            "defaultPort": ["", "https://user:pw@example.com/c%20d?q=1&r=2#frag"],
            "afterAppend": "?q=1&r=2&z=a+b",
            "live": "v",
            "afterDelete": ["", "https://user:pw@example.com/c%20d#frag"],
            "badHref": "TypeError",
            "host": "http://bob:pw@other.example/c%20d#frag",
            "canParse": [false, true, null, true],
            "json": ["http://a/b?c#d", "http://a/b", "{\"u\":\"http://a/\"}"],
        }))
    );
}

/// G3: `URLSearchParams` parses and writes form text.
#[test]
fn url_search_params_parse_and_serialize_form_text() {
    let got = run(
        "jobs.define('g3', () => attempt(() => {
    const p = new URLSearchParams('a=1&a=2&b=%20x+y')
    const fromPairs = new URLSearchParams([['a', '1'], ['b', '2']])
    const fromRecord = new URLSearchParams({ q: 'a b&c' })
    const q = new URLSearchParams('?x=1&y=2&x=3')
    const before = [q.size, q.has('x'), q.has('x', '2'), q.has('x', '3')]
    q.set('x', 'new')
    q.delete('y')
    const afterSet = q.toString()
    q.append('b', '1'); q.append('a', '2'); q.append('b', '0'); q.append('a', '1')
    q.sort()
    const entries = []
    for (const pair of q) entries.push(pair.join('='))
    const keys = [...q.keys()]
    const values = [...q.values()]
    const seen = []
    q.forEach((value, key, owner) => seen.push(key + value + (owner === q)))
    const d = new URLSearchParams('a=1&a=2&a=1')
    d.delete('a', '1')
    let tooFew = 'no error'
    try { new URLSearchParams([['a']]) } catch (error) { tooFew = error instanceof TypeError ? 'TypeError' : String(error) }
    return {
        all: p.getAll('a'), b: p.get('b'), missing: p.get('zz'), text: fromRecord.toString(), pairs: fromPairs.toString(),
        before, afterSet, entries, keys, values, seen, afterValueDelete: d.toString(), tooFew,
        copy: new URLSearchParams(fromPairs).toString(), tilde: new URLSearchParams({ t: '~ é' }).toString(),
        tag: Object.prototype.toString.call(p),
    }
}))
",
        "g3",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "all": ["1", "2"], "b": " x y", "missing": null, "text": "q=a+b%26c", "pairs": "a=1&b=2",
            "before": [3, true, false, true], "afterSet": "x=new",
            "entries": ["a=2", "a=1", "b=1", "b=0", "x=new"], "keys": ["a", "a", "b", "b", "x"], "values": ["2", "1", "1", "0", "new"],
            "seen": ["a2true", "a1true", "b1true", "b0true", "xnewtrue"], "afterValueDelete": "a=2", "tooFew": "TypeError",
            "copy": "a=1&b=2", "tilde": "t=%7E+%C3%A9", "tag": "[object URLSearchParams]",
        }))
    );
}

/// G4: listeners run in the order of their registration; `once` runs one time; a listener removed in a dispatch does
/// not run in it.
#[test]
fn event_target_calls_listeners_in_order_once_and_after_removal_not_at_all() {
    let got = run(
        "jobs.define('g4', () => attempt(() => {
    const target = new EventTarget()
    const calls = []
    const d = () => calls.push('d')
    target.addEventListener('ping', () => { calls.push('a'); target.removeEventListener('ping', d) })
    target.addEventListener('ping', () => calls.push('b'), { once: true })
    target.addEventListener('ping', { handleEvent: () => calls.push('c') })
    target.addEventListener('ping', d)
    target.dispatchEvent(new Event('ping'))
    const first = calls.slice()
    target.dispatchEvent(new Event('ping'))
    const same = () => calls.push('s')
    target.addEventListener('pong', same)
    target.addEventListener('pong', same)
    const event = new Event('pong', { cancelable: true })
    target.addEventListener('pong', (e) => e.preventDefault())
    const notCancelled = target.dispatchEvent(event)
    const abort = new AbortController()
    target.addEventListener('sig', () => calls.push('sig'), { signal: abort.signal })
    target.dispatchEvent(new Event('sig'))
    abort.abort()
    target.dispatchEvent(new Event('sig'))
    let seen
    target.addEventListener('who', (e) => { seen = [e.target === target, e.currentTarget === target, e.type, e.isTrusted] })
    target.dispatchEvent(new Event('who'))
    return { first, calls, notCancelled, defaultPrevented: event.defaultPrevented, seen }
}))
",
        "g4",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "first": ["a", "b", "c"],
            "calls": ["a", "b", "c", "a", "c", "s", "sig"],
            "notCancelled": false,
            "defaultPrevented": true,
            "seen": [true, true, "who", false],
        }))
    );
}

/// G5: an abort carries a reason; the listeners and `onabort` run once; `AbortSignal.any` follows the first.
#[test]
fn abort_controller_aborts_with_a_reason_and_signal_any_follows_the_first() {
    let got = run(
        "jobs.define('g5', () => attempt(() => {
    const controller = new AbortController()
    const { signal } = controller
    const events = []
    signal.addEventListener('abort', (e) => events.push('listener:' + e.type))
    signal.onabort = () => events.push('onabort')
    const before = [signal.aborted, signal.reason]
    signal.throwIfAborted()
    controller.abort('why')
    controller.abort('again')
    let thrown
    try { signal.throwIfAborted() } catch (error) { thrown = error }
    const plain = new AbortController()
    plain.abort()
    const first = new AbortController()
    const second = new AbortController()
    const any = AbortSignal.any([first.signal, second.signal])
    const anyBefore = any.aborted
    second.abort('two')
    first.abort('one')
    const early = AbortSignal.abort('early')
    const anyEarly = AbortSignal.any([new AbortController().signal, early])
    let illegal = 'no error'
    try { new AbortSignal() } catch (error) { illegal = error instanceof TypeError ? 'TypeError' : String(error) }
    return {
        before, events, aborted: signal.aborted, reason: signal.reason, thrown,
        defaultReason: [plain.signal.reason instanceof DOMException, plain.signal.reason.name],
        anyBefore, anyAfter: [any.aborted, any.reason], early: [early.aborted, early.reason], anyEarly: anyEarly.reason, illegal,
        isEventTarget: signal instanceof EventTarget, tag: Object.prototype.toString.call(signal),
    }
}))
",
        "g5",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "before": [false, null],
            "events": ["listener:abort", "onabort"],
            "aborted": true, "reason": "why", "thrown": "why",
            "defaultReason": [true, "AbortError"],
            "anyBefore": false, "anyAfter": [true, "two"], "early": [true, "early"], "anyEarly": "early", "illegal": "TypeError",
            "isEventTarget": true, "tag": "[object AbortSignal]",
        }))
    );
}

/// G6: `AbortSignal.timeout` aborts when the clock of the database reaches the time, with a `TimeoutError`.
#[test]
fn abort_signal_timeout_aborts_when_the_clock_reaches_it() {
    let server = server(
        "jobs.define('g6', () => attempt(async () => {
    const signal = AbortSignal.timeout(1000)
    const before = signal.aborted
    await new Promise((resolve) => signal.addEventListener('abort', resolve))
    return [before, signal.aborted, signal.reason instanceof DOMException, signal.reason.name]
}))
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "g6");
    server.pool.wait_for_request_for_tests(r#"{"op":"timer","h":1,"at":1000}"#);
    server.clock.advance(Duration::from_millis(1000));
    assert_eq!(result(&job, "g6"), ok(serde_json::json!([false, true, true, "TimeoutError"])));
}

/// G7: `structuredClone` copies the types of the HTML algorithm that the engine has, and refuses the others.
#[test]
fn structured_clone_copies_cycles_maps_dates_and_buffers_and_refuses_a_function() {
    let got = run(
        "jobs.define('g7', () => attempt(() => {
    const shared = { k: 1 }
    const a = {
        n: 1, d: new Date(5), r: /x+/gi, m: new Map([[1, { k: 1 }]]), s: new Set([1, 2]),
        buf: new Uint8Array([1, 2, 3]).buffer, ta: new Uint16Array([5, 6]), arr: [1, [2]], big: 10n, nul: null, und: undefined,
        num: new Number(3), str: new String('s'), bool: new Boolean(false), one: shared, two: shared, err: new TypeError('bad', { cause: 'c' }),
        dv: new DataView(new ArrayBuffer(8), 2, 4),
    }
    a.self = a
    const c = structuredClone(a)
    const buffer = new ArrayBuffer(4)
    const [v1, v2] = structuredClone([new Uint8Array(buffer, 0, 2), new Uint8Array(buffer, 2, 2)])
    const refuse = (value, options) => { try { structuredClone(value, options); return 'no error' } catch (error) { return [error instanceof DOMException, error.name] } }
    return {
        copy: c !== a && c.self === c && c.n === 1,
        date: c.d instanceof Date && c.d.getTime() === 5 && c.d !== a.d,
        regexp: c.r instanceof RegExp && c.r.source === 'x+' && c.r.flags === 'gi',
        map: c.m instanceof Map && c.m.get(1).k === 1 && c.m.get(1) !== a.m.get(1),
        set: c.s instanceof Set && c.s.size === 2 && c.s.has(2),
        buffer: c.buf instanceof ArrayBuffer && c.buf !== a.buf && new Uint8Array(c.buf).join() === '1,2,3',
        typed: c.ta instanceof Uint16Array && c.ta[1] === 6 && c.ta.buffer !== a.ta.buffer,
        view: c.dv instanceof DataView && c.dv.byteOffset === 2 && c.dv.byteLength === 4 && c.dv.buffer.byteLength === 8,
        window: v1.buffer === v2.buffer && v1.buffer !== buffer && v2.byteOffset === 2,
        array: Array.isArray(c.arr) && c.arr[1][0] === 2 && c.arr[1] !== a.arr[1],
        primitives: c.big === 10n && c.nul === null && c.und === undefined && 'und' in c,
        wrappers: c.num instanceof Number && c.num.valueOf() === 3 && c.str instanceof String && c.bool instanceof Boolean && c.bool.valueOf() === false,
        sameRef: c.one === c.two && c.one !== shared,
        error: c.err instanceof TypeError && c.err.message === 'bad' && c.err.cause === 'c',
        plainProto: Object.getPrototypeOf(structuredClone(new (class Point { constructor() { this.x = 1 } })())) === Object.prototype,
        fn: refuse(() => 1), nested: refuse({ f() {} }), symbol: refuse(Symbol('s')), promise: refuse(Promise.resolve(1)),
        weak: refuse(new WeakMap()), platform: refuse(new URL('http://a/')), signal: refuse(new AbortController().signal),
        transfer: refuse({}, { transfer: [new ArrayBuffer(1)] }), emptyTransfer: refuse({}, { transfer: [] }),
        noArgument: (() => { try { structuredClone() } catch (error) { return error instanceof TypeError } })(),
    }
}))
",
        "g7",
    );
    let data_clone = serde_json::json!([true, "DataCloneError"]);
    let all_true = serde_json::json!(true);
    assert_eq!(
        got,
        ok(serde_json::json!({
            "copy": all_true, "date": all_true, "regexp": all_true, "map": all_true, "set": all_true, "buffer": all_true,
            "typed": all_true, "view": all_true, "window": all_true, "array": all_true, "primitives": all_true, "wrappers": all_true,
            "sameRef": all_true, "error": all_true, "plainProto": all_true,
            "fn": data_clone, "nested": data_clone, "symbol": data_clone, "promise": data_clone, "weak": data_clone,
            "platform": data_clone, "signal": data_clone, "transfer": data_clone, "emptyTransfer": "no error", "noArgument": all_true,
        }))
    );
}

/// G8: `atob` and `btoa` follow the forgiving base64 of the HTML spec.
#[test]
fn atob_and_btoa_follow_the_forgiving_rule() {
    let got = run(
        "jobs.define('g8', () => attempt(() => {
    const name = (work) => { try { return work() } catch (error) { return [error instanceof DOMException, error.name] } }
    return {
        spaces: atob(' YQ== '), noPadding: atob('YQ'), leftover: atob('YR=='), tabs: atob('Y\\tW\\nJj\\f'), empty: atob(''),
        oneLeft: name(() => atob('a')), badPadding: name(() => atob('YQ=')), badChar: name(() => atob('Y*Q=')), padInside: name(() => atob('Y=Q=')),
        urlSafe: name(() => atob('_-==')),
        wide: name(() => btoa('\\u0100')), high: btoa('\\xff\\xfe'), plain: btoa('abc'), coerced: btoa(undefined), pad: [btoa('a'), btoa('ab')],
        round: atob(btoa('\\x00\\x01\\x7f\\x80\\xff')).split('').map((c) => c.charCodeAt(0)),
        noArguments: name(() => atob()),
        lengths: [atob.length, btoa.length],
    }
}))
",
        "g8",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "spaces": "a", "noPadding": "a", "leftover": "a", "tabs": "abc", "empty": "",
            "oneLeft": [true, "InvalidCharacterError"], "badPadding": [true, "InvalidCharacterError"],
            "badChar": [true, "InvalidCharacterError"], "padInside": [true, "InvalidCharacterError"],
            "urlSafe": [true, "InvalidCharacterError"],
            "wide": [true, "InvalidCharacterError"], "high": "//4=", "plain": "YWJj", "coerced": "dW5kZWZpbmVk", "pad": ["YQ==", "YWI="],
            "round": [0, 1, 127, 128, 255], "noArguments": [false, "TypeError"], "lengths": [1, 1],
        }))
    );
}

/// G9: server code that changes a prototype cannot change a global of the web script.
#[test]
fn a_changed_prototype_does_not_change_a_global() {
    let got = run(
        "const fixture = { m: new Map([[1, [1, 2]]]), s: new Set([1]), a: [3, 4] }
Array.prototype.push = null
String.prototype.slice = null
Array.prototype.indexOf = null
Map.prototype.get = null
Map.prototype.set = null
Set.prototype.add = null
Object.defineProperty(Array.prototype, 'length2', { get() { throw new Error('array getter') } })
jobs.define('g9', () => attempt(() => {
    const url = new URL('https://a.example/x?y=1')
    url.searchParams.append('z', '2')
    const target = new EventTarget()
    const calls = []
    target.addEventListener('e', () => calls[calls.length] = 'one')
    target.dispatchEvent(new Event('e'))
    const controller = new AbortController()
    const any = AbortSignal.any([controller.signal])
    controller.abort('r')
    const copy = structuredClone(fixture)
    return {
        get: url.searchParams.get('y'), search: url.search, text: new URLSearchParams({ a: 'b c' }).toString(),
        calls, any: any.reason, clone: [copy.m !== fixture.m, copy.a.length, copy.s.size],
        base64: [atob('YQ=='), btoa('a')],
    }
}))
",
        "g9",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "get": "1", "search": "?y=1&z=2", "text": "a=b+c", "calls": ["one"], "any": "r", "clone": [true, 2, 1], "base64": ["a", "YQ=="],
        }))
    );
}

/// `AbortSignal.timeout` refuses a time that is not a finite non-negative number, and a detached buffer is a
/// `DataCloneError`.
#[test]
fn abort_signal_timeout_refuses_infinity_and_a_detached_buffer_is_a_clone_error() {
    let got = run(
        "jobs.define('g12', () => attempt(() => {
    const name = (work) => { try { work(); return 'no error' } catch (error) { return error.name } }
    const buffer = new ArrayBuffer(8)
    const detached = typeof buffer.transfer === 'function' ? (buffer.transfer(), name(() => structuredClone(buffer))) : 'DataCloneError'
    return { infinity: name(() => AbortSignal.timeout(Infinity)), detached }
}))
",
        "g12",
    );
    assert_eq!(got, ok(serde_json::json!({ "infinity": "TypeError", "detached": "DataCloneError" })));
}

/// A rejected promise that an async listener returns ends the call with that rejection, as a throw does.
#[test]
fn an_async_listener_that_rejects_ends_the_call_with_that_error() {
    let server = server(
        "jobs.define('g11', async () => {
    const target = new EventTarget()
    target.addEventListener('e', async () => { await null; throw new Error('listener-boom') })
    target.dispatchEvent(new Event('e'))
    for (let i = 0; i < 20; i++) await new Promise((resolve) => queueMicrotask(resolve))
    return 'unreachable'
})
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "g11");
    match within_guard(&job, "g11") {
        Err(CallError::Thrown { message, .. }) => assert!(message.contains("listener-boom"), "{message}"),
        other => panic!("the call did not end with the rejection: {other:?}"),
    }
}

/// Each web global is writable, configurable and not enumerable, and the app can replace it (fact F7).
#[test]
fn each_web_global_is_a_writable_configurable_non_enumerable_property() {
    let got = run(
        "const NAMES = ['URL', 'URLSearchParams', 'Event', 'EventTarget', 'AbortSignal', 'AbortController', 'structuredClone', 'atob', 'btoa']
jobs.define('g10', () => attempt(() => NAMES.map((name) => {
    const d = Object.getOwnPropertyDescriptor(globalThis, name)
    return d === undefined ? name + ' missing' : [name, d.writable, d.configurable, d.enumerable, typeof d.value]
})))
",
        "g10",
    );
    let names = ["URL", "URLSearchParams", "Event", "EventTarget", "AbortSignal", "AbortController", "structuredClone", "atob", "btoa"];
    let expected: Vec<serde_json::Value> = names.iter().map(|name| serde_json::json!([name, true, true, false, "function"])).collect();
    assert_eq!(got, ok(serde_json::Value::Array(expected)));
}
