//! Budget checks inside long native calls (G137). QuickJS calls the interrupt handler once for each 10,000 polls, and a
//! loop of native calls polls only a few times for each one, so a call could run far past its CPU budget. Each native
//! that grows with its input, and `JSON.stringify` and `JSON.parse`, now check the budget themselves. The check throws
//! an `InternalError`, which QuickJS does not let JS catch: no `catch` of the app runs after it, so the tests see no
//! mark after the budget passed.
//!
//! Test rules: no sleep and no bound of time. The CPU clock is the test timer's; it moves while a gate holds the JS.

use std::sync::Arc;

use ferrobase_data::{
    Authority, HookDeadline, HookError, HookKind, HookSession, HookTimer, MAX_FIND_ROWS, TimeoutKind, TxReply, TxRequest, TxServer,
};
use ferrobase_js::{CallEnd, CallEvent, CallTarget, EngineCounts, RuntimeKind, RuntimeThread, TimeoutOf};
use serde_json::json;

use crate::read_fields;
use crate::support::{self, Driver, Gate, MemoryTx, TestTimer};

/// A CPU budget that a hook of a test uses up.
const SHORT: std::time::Duration = std::time::Duration::from_millis(30);

/// A module whose one hook is the function `body`.
fn hook(body: &str) -> String {
    format!("import {{ hooks }} from 'ferrobase:server'\nhooks.before('notes/notes', 'create', {body})\n")
}

/// Begins the call 1 of the hook of `thread`, with the CPU budget `cpu`.
fn begin(thread: &RuntimeThread, driver: &mut Driver, cpu: Option<std::time::Duration>) {
    let target = CallTarget::Hook { kind: HookKind::Before, index: 0 };
    let mut call = driver.call(1, None, target, "{\"record\":{}}", driver.far());
    call.cpu = cpu;
    assert!(thread.begin(call).is_ok());
    driver.started(1);
}

/// Reads the call 1 to its end: the texts of its requests and its end.
fn rest(driver: &mut Driver) -> (Vec<String>, CallEnd) {
    let mut marks = Vec::new();
    loop {
        match driver.next(1) {
            Some(CallEvent::Request { text, .. }) => marks.push(text.strip_prefix("mark:").map_or_else(|| text.clone(), str::to_string)),
            Some(CallEvent::Used { .. }) => {}
            Some(CallEvent::Ended(end)) => return (marks, end),
            other => panic!("unexpected event after the marks {marks:?}: {other:?}"),
        }
    }
}

/// Runs the hook `body` with the CPU budget `SHORT`, which passes while the JS waits at `__test.block('in')`. Gives the
/// marks after the block and the end.
fn past_budget(body: &str) -> (Vec<String>, CallEnd) {
    let timer = TestTimer::new();
    let thread = support::start(&hook(body), RuntimeKind::Write, timer.clone());
    let gate = Gate::new(&thread, "in");
    let mut driver = Driver::new(timer.clone());
    begin(&thread, &mut driver, Some(SHORT));
    assert_eq!(driver.request(1).1, "block:in", "{body}");
    timer.advance(SHORT);
    gate.open();
    rest(&mut driver)
}

const CPU_END: CallEnd = CallEnd::Timeout(TimeoutOf::Cpu);

#[test]
fn a_caught_budget_throw_does_not_keep_a_stringify_loop_alive() {
    let timer = TestTimer::new();
    let body = "() => {
        const rows = []
        for (let i = 0; i < 500; i++) rows.push({ i })
        for (let i = 0; ; i++) {
            if (i === 3) __test.block('b')
            try {
                JSON.stringify(rows)
                __test.mark('done:' + i)
            } catch {
                __test.mark('caught:' + i)
            }
        }
    }";
    let thread = support::start(&hook(body), RuntimeKind::Write, timer.clone());
    let gate = Gate::new(&thread, "b");
    let mut driver = Driver::new(timer.clone());
    begin(&thread, &mut driver, Some(SHORT));
    for expected in ["mark:done:0", "mark:done:1", "mark:done:2", "block:b"] {
        assert_eq!(driver.request(1).1, expected);
    }
    timer.advance(SHORT);
    gate.open();
    // No `done:3` (the stringify after the budget did not run) and no `caught` (the `catch` cannot keep the loop).
    assert_eq!(driver.next(1), Some(CallEvent::Used { cpu: SHORT }));
    assert_eq!(driver.ended(1), CPU_END);
}

/// With no replacer the native would not poll in the 30,000 numbers, and `tail` would run.
#[test]
fn a_long_stringify_ends_inside_the_native() {
    let (marks, end) = past_budget(
        "() => {
            const blocker = { toJSON() { __test.block('in'); return 0 } }
            const tail = { toJSON() { __test.mark('tail'); return 0 } }
            const value = [blocker, ...Array(30000).fill(1), tail]
            try {
                JSON.stringify(value)
                __test.mark('done')
            } catch {}
        }",
    );
    assert_eq!(marks, Vec::<String>::new());
    assert_eq!(end, CPU_END);
}

#[test]
fn a_parse_after_the_budget_throws_at_once() {
    let (marks, end) = past_budget(
        "() => {
            const text = '[1,2,3]'
            __test.block('in')
            try {
                JSON.parse(text)
                __test.mark('parsed')
            } catch {
                __test.mark('threw')
            }
        }",
    );
    assert_eq!(marks, Vec::<String>::new());
    assert_eq!(end, CPU_END);
}

#[test]
fn each_input_sized_native_checks_the_budget() {
    // (name, what the hook makes before the budget passes, the work after it)
    // The `digest` row and the other calls of `crypto.subtle` stringify first, so the wrapper refuses them;
    // `a_digest_of_8_mib_checks_the_budget_each_mib` counts the checks of `subtle` itself.
    let rows = [
        ("digest", "const buf = new Uint8Array(64)", "crypto.subtle.digest('SHA-256', buf)"),
        // The shared native with no `JSON` call before it: only the check of the native refuses it.
        ("request bytes", "const buf = new Uint8Array(64)", "void __test.sharedRequestBytes('{\"op\":\"timer\"}', buf)"),
        ("utf8 encode", "const s = 'x'.repeat(64)", "new TextEncoder().encode(s)"),
        ("utf8 decode", "const buf = new Uint8Array(64)", "new TextDecoder().decode(buf)"),
        ("form", "const s = 'a=1&b=2'", "new URLSearchParams(s).toString()"),
        (
            "compress",
            "const buf = new Uint8Array(64)
             const stream = new CompressionStream('gzip')
             const writer = stream.writable.getWriter()
             stream.readable.getReader().read()",
            "writer.write(buf)",
        ),
    ];
    let outcomes: Vec<(&str, Vec<String>, CallEnd)> = rows
        .iter()
        .map(|(name, setup, work)| {
            let (marks, end) = past_budget(&format!(
                "async () => {{
                    {setup}
                    __test.block('in')
                    try {{
                        await {work}
                        __test.mark('ran')
                    }} catch {{
                        __test.mark('threw')
                    }}
                }}"
            ));
            (*name, marks, end)
        })
        .collect();
    let expected: Vec<(&str, Vec<String>, CallEnd)> = rows.iter().map(|(name, ..)| (*name, Vec::new(), CPU_END)).collect();
    assert_eq!(outcomes, expected);
}

/// The budget checks of the natives during `work`, in a hook with no CPU budget.
fn checks_of(work: &str) -> u64 {
    let timer = TestTimer::new();
    let counts = EngineCounts::new();
    let body = format!(
        "async () => {{
        const one = new Uint8Array(1)
        const large = new Uint8Array(8 * 1024 * 1024)
        __test.block('a')
        {work}
        __test.block('b')
    }}"
    );
    let thread = support::start_counted(&hook(&body), RuntimeKind::Write, timer.clone(), Arc::clone(&counts));
    let before_gate = Gate::new(&thread, "a");
    let after_gate = Gate::new(&thread, "b");
    let mut driver = Driver::new(timer);
    begin(&thread, &mut driver, None);
    assert_eq!(driver.request(1).1, "block:a");
    let before = counts.native_budget_checks();
    before_gate.open();
    assert_eq!(driver.request(1).1, "block:b");
    let checks = counts.native_budget_checks() - before;
    after_gate.open();
    checks
}

/// `crypto.subtle.digest` stringifies its request and parses the answer, so the checks of the wrappers are the
/// baseline. Above it, the native checks before, at each MiB and after.
#[test]
fn a_digest_of_8_mib_checks_the_budget_each_mib() {
    let json = checks_of("JSON.parse(JSON.stringify({}))");
    let one_byte = checks_of("await crypto.subtle.digest('SHA-256', one)");
    let large = checks_of("await crypto.subtle.digest('SHA-256', large)");
    assert!(one_byte >= json + 3, "a digest of 1 byte made {one_byte} checks, the JSON calls {json}");
    assert!(large >= one_byte + 7, "a digest of 8 MiB made {large} checks, of 1 byte {one_byte}");
}

/// The wrappers of `JSON.stringify` and `JSON.parse` give what the native gives, and have its shape. The literals are
/// the text that the native of the engine gives.
#[test]
fn the_json_wrappers_keep_the_native_output_and_shape() {
    let rows = [
        (
            "JSON.stringify({ a: [1, { b: null, c: true }], d: 'x\\u2028\\ud800' })",
            "{\"a\":[1,{\"b\":null,\"c\":true}],\"d\":\"x\u{2028}\\ud800\"}",
        ),
        ("JSON.stringify({ a: undefined, b() {}, c: Symbol('s'), d: 1 })", "{\"d\":1}"),
        ("JSON.stringify([undefined, () => 1, Symbol('s'), NaN, -0])", "[null,null,null,null,0]"),
        ("JSON.stringify(undefined)", "undefined"),
        ("JSON.stringify({ toJSON(key) { return { key } } })", "{\"key\":\"\"}"),
        ("JSON.stringify(new Date(0))", "\"1970-01-01T00:00:00.000Z\""),
        ("JSON.stringify({ a: [1] }, undefined, 2)", "{\n  \"a\": [\n    1\n  ]\n}"),
        ("JSON.stringify({ a: 1 }, null, '\\t')", "{\n\t\"a\": 1\n}"),
        ("JSON.stringify({ a: 1 }, null)", "{\"a\":1}"),
        ("JSON.stringify({ a: 1 }, 0)", "{\"a\":1}"),
        ("JSON.stringify({ a: 1 }, 'x')", "{\"a\":1}"),
        ("JSON.stringify({ a: 1, b: 's' }, (k, v) => typeof v === 'number' ? v + 1 : v)", "{\"a\":2,\"b\":\"s\"}"),
        ("JSON.stringify({ a: 1, b: { a: 2, c: 3 } }, ['a', 'b'])", "{\"a\":1,\"b\":{\"a\":2}}"),
        ("JSON.stringify({ a: 1, b: 2 }, new Proxy(['b'], {}))", "{\"b\":2}"),
        ("(() => { const o = {}; o.o = o; return JSON.stringify(o) })()", "TypeError: circular reference"),
        ("JSON.stringify({ a: 1n })", "TypeError: BigInt are forbidden in JSON.stringify"),
        ("JSON.parse('{\"a\":[1,\"x\"]}').a[1]", "x"),
        ("JSON.parse('{\"a\":1}', (k, v) => k === 'a' ? v + 1 : v).a", "2"),
        ("JSON.parse('[1]', undefined)[0]", "1"),
        ("JSON.parse(5)", "5"),
        ("JSON.stringify.length + ' ' + JSON.stringify.name", "3 stringify"),
        ("JSON.parse.length + ' ' + JSON.parse.name", "2 parse"),
        ("'prototype' in JSON.stringify", "false"),
        ("'prototype' in JSON.parse", "false"),
        ("(() => { try { new JSON.stringify() } catch (e) { return e.name } return 'constructed' })()", "TypeError"),
        ("(() => { try { new JSON.parse('1') } catch (e) { return e.name } return 'constructed' })()", "TypeError"),
        (
            "(() => { const d = Object.getOwnPropertyDescriptor(JSON, 'stringify'); return [d.writable, d.enumerable, d.configurable].join() })()",
            "true,false,true",
        ),
        (
            "(() => { const d = Object.getOwnPropertyDescriptor(JSON, 'parse'); return [d.writable, d.enumerable, d.configurable].join() })()",
            "true,false,true",
        ),
    ];
    let marks: String = rows.iter().map(|(expression, _)| format!("show(() => {expression})\n")).collect();
    let body = format!(
        "() => {{
            const show = (run) => {{
                let text
                try {{
                    text = String(run())
                }} catch (e) {{
                    text = e.name + ': ' + e.message
                }}
                __test.mark(text)
            }}
            {marks}
        }}"
    );
    let timer = TestTimer::new();
    let thread = support::start(&hook(&body), RuntimeKind::Write, timer.clone());
    let mut driver = Driver::new(timer);
    begin(&thread, &mut driver, None);
    let (given, end) = rest(&mut driver);
    for ((expression, expected), given) in rows.iter().zip(&given) {
        assert_eq!(given, expected, "{expression}");
    }
    assert_eq!(given.len(), rows.len(), "{end:?}");
    assert!(matches!(end, CallEnd::Done { .. }), "{end:?}");
}

/// A read of a hook or of a transaction is served on the writer with no check of the CPU budget in it (owner decision
/// 7): its row limit and its byte bound bound what one read gives. A read past a limit gives no rows. The default byte
/// bound (a quarter of the call memory) is pinned by `read_fields`.
#[test]
fn a_read_on_the_writer_past_a_read_limit_is_refused() {
    let server = read_fields::server(
        "jobs.define('limits', () => db.transaction(async (tx) => {
            const code = async (options) => {
                try {
                    await tx.find('notes/notes', options)
                    return 'read'
                } catch (e) {
                    return e.code
                }
            }
            const most = await tx.find('notes/notes', { fields: ['title'], limit: 10000 })
            return [most.length, await code({ fields: ['title'] }), await code({ maxBytes: 100 })]
        }))",
    );
    server.db.write_as(&Authority::Full, (0..=MAX_FIND_ROWS).map(|index| read_fields::note(index, "small")).collect()).unwrap();
    assert_eq!(server.ran("limits"), Ok(json!([MAX_FIND_ROWS, "too_many_rows", "result_too_large"])));
}

/// A server whose each `find` uses up `SHORT` of CPU time of the serving thread.
struct CostlyFind {
    tx: MemoryTx,
    timer: Arc<TestTimer>,
    finds: usize,
}

impl TxServer for CostlyFind {
    fn serve(&mut self, request: TxRequest, session: &mut dyn HookSession) -> TxReply {
        let find = matches!(request, TxRequest::Find { .. });
        let reply = self.tx.serve(request, session);
        if find {
            self.finds += 1;
            self.timer.advance_cpu_of(std::thread::current().name().unwrap_or_default(), SHORT);
        }
        reply
    }
}

/// The CPU time of a read is charged after its serve: the read is served whole, and the call ends at the start of the
/// turn of its answer, before any JS.
#[test]
fn a_read_that_ends_past_the_cpu_budget_ends_the_call() {
    let (pool, timer) = support::pool_timed(
        "hooks.before('notes/notes', 'create', async ({ db }) => { await db.find('notes/notes'); __test.mark('ran') })",
        support::pool_settings(1),
    );
    let mut server = CostlyFind { tx: MemoryTx::default(), timer: timer.clone(), finds: 0 };
    let deadline = HookDeadline { cpu: Some(SHORT), wall: timer.now() + std::time::Duration::from_secs(3600) };
    let mut lease = pool.lease().unwrap_or_else(|_| panic!("the pool gave no lease"));
    let outcome = lease.call(support::before_create(support::note("n", "x")), &mut server, deadline);
    assert_eq!(outcome.reply, Err(HookError::Timeout(TimeoutKind::Cpu)));
    assert_eq!((server.finds, outcome.cpu), (1, SHORT));
    assert!(!pool.requests_for_tests().contains(&"mark:ran".to_string()), "JS of the call ran after its CPU budget");
}
