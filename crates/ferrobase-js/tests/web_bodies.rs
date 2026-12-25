//! The streams, `Blob`, `Headers`, `Request` and `Response` of server code (plan 3b, Task 5), and the body streams that
//! Rust backs (`body.read`, `body.write`).
//!
//! Each test runs a job that returns a JSON result. A job wraps its work in `attempt`, so that a missing global shows as
//! an error in the result and the assertion on the result reads it. Test rules: no sleep, no assertion on elapsed time;
//! a test waits on a result or on a request that the test server of the pool recorded; `HANG_GUARD` is a failure path
//! only.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::sync::mpsc::Receiver;

use ferrobase_data::{Database, Durability, Options, PackageName, Schema};
use ferrobase_js::{CallError, OutgoingEvent, Pool, PoolSettings};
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
const failure = async (work) => {
    try {
        await work()
        return 'no error'
    } catch (error) {
        return { name: error && error.name, code: error && error.code, cause: error && error.cause && error.cause.name, message: error && error.message }
    }
}
const drain = async (stream) => {
    const reader = stream.getReader()
    const chunks = []
    for (;;) {
        const step = await reader.read()
        if (step.done) return chunks
        chunks.push(step.value)
    }
}
";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

/// The server of a test: a database in a temporary directory, and a pool of its bundle attached to it.
struct Server {
    _dir: tempfile::TempDir,
    pool: Arc<Pool>,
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
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options {
        durability: Durability::Off,
        on_commit: Box::new(pool.after_listener()),
        hook_timer: timer.clone(),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    pool.attach(Arc::new(db));
    Server { _dir: dir, pool }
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

/// B1: a stream gives its chunks in order and ends; `pull` runs on demand with a high-water mark of 0; `cancel` reaches
/// the source; a stream made of an iterable; an error of the source rejects the read and `closed`; a lock is released.
#[test]
fn a_readable_stream_reads_its_chunks_in_order_and_ends() {
    let got = run(
        "jobs.define('b1', () => attempt(async () => {
    const out = {}
    const stream = new ReadableStream({ start(c) { c.enqueue('a'); c.enqueue('b'); c.close() } })
    out.lockedBefore = stream.locked
    const reader = stream.getReader()
    out.lockedAfter = stream.locked
    out.secondReader = await failure(async () => stream.getReader())
    const chunks = []
    for (;;) {
        const step = await reader.read()
        if (step.done) { out.final = step; break }
        chunks.push(step.value)
    }
    out.chunks = chunks
    out.closed = await reader.closed
    reader.releaseLock()
    out.lockedEnd = stream.locked

    let n = 0
    const log = []
    const pulled = new ReadableStream({ pull(c) { n += 1; log.push('pull' + n); if (n > 3) c.close(); else c.enqueue(n) } }, { highWaterMark: 0 })
    const got = []
    for await (const value of pulled) got.push(value)
    out.pulled = got
    out.log = log

    let reason = null
    const source = new ReadableStream({ cancel(why) { reason = why } })
    await source.cancel('why')
    out.reason = reason

    const from = []
    for await (const value of ReadableStream.from([1, 2, 3])) from.push(value)
    async function* generate() { yield 'x'; yield 'y' }
    const fromAsync = []
    for await (const value of ReadableStream.from(generate())) fromAsync.push(value)
    out.from = [from, fromAsync]

    const broken = new ReadableStream({ start(c) { c.error(new Error('boom')) } })
    const brokenReader = broken.getReader()
    out.read = await failure(() => brokenReader.read())
    out.brokenClosed = await failure(() => brokenReader.closed)

    const early = new ReadableStream({ start(c) { c.enqueue(1); c.enqueue(2); c.close() } })
    for await (const value of early.values({ preventCancel: true })) { out.early = value; break }
    out.earlyLocked = early.locked

    const pending = new ReadableStream({})
    const waiting = pending.getReader()
    const wait = waiting.read()
    waiting.releaseLock()
    out.released = await failure(() => wait)
    out.tag = [Object.prototype.toString.call(stream), typeof ReadableStream.prototype.pipeThrough]
    return out
}))
",
        "b1",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "lockedBefore": false,
            "lockedAfter": true,
            "secondReader": { "name": "TypeError", "message": got["ok"]["secondReader"]["message"] },
            "chunks": ["a", "b"],
            "final": { "done": true },
            "lockedEnd": false,
            "pulled": [1, 2, 3],
            "log": ["pull1", "pull2", "pull3", "pull4"],
            "reason": "why",
            "from": [[1, 2, 3], ["x", "y"]],
            "read": { "name": "Error", "message": "boom" },
            "brokenClosed": { "name": "Error", "message": "boom" },
            "early": 1,
            "earlyLocked": false,
            "released": { "name": "TypeError", "message": got["ok"]["released"]["message"] },
            "tag": ["[object ReadableStream]", "function"],
        }))
    );
}

/// B2: `tee` gives two streams the same chunks, also when one branch is read to its end before the other starts, and
/// the cancel of one branch leaves the other.
#[test]
fn tee_gives_two_readers_the_same_chunks() {
    let got = run(
        "jobs.define('b2', () => attempt(async () => {
    const stream = new ReadableStream({ start(c) { c.enqueue(1); c.enqueue(2); c.enqueue(3); c.close() } })
    const [a, b] = stream.tee()
    const out = { locked: stream.locked }
    out.together = await Promise.all([drain(a), drain(b)])
    const again = new ReadableStream({ start(c) { c.enqueue('x'); c.enqueue('y'); c.close() } })
    const [c, d] = again.tee()
    out.first = await drain(c)
    out.second = await drain(d)
    let cancelled = null
    const watched = new ReadableStream({ start(c) { c.enqueue('p') }, cancel(why) { cancelled = why } })
    const [e, f] = watched.tee()
    const cancelOne = e.cancel('one')
    const survivor = f.getReader()
    out.survivor = (await survivor.read()).value
    survivor.releaseLock()
    out.cancelledAfterOne = cancelled
    await Promise.all([cancelOne, f.cancel('two')])
    out.cancelled = cancelled
    const failing = new ReadableStream({ start(c) { c.enqueue(1); c.error(new Error('bad')) } })
    const [g, h] = failing.tee()
    out.failed = [await failure(() => drain(g)), await failure(() => drain(h))]
    return out
}))
",
        "b2",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "locked": true,
            "together": [[1, 2, 3], [1, 2, 3]],
            "first": ["x", "y"],
            "second": ["x", "y"],
            "survivor": "p",
            "cancelledAfterOne": null,
            "cancelled": ["one", "two"],
            "failed": [
                { "name": "Error", "message": "bad" },
                { "name": "Error", "message": "bad" },
            ],
        }))
    );
}

/// B3: a stream that Rust backs reads the chunks that Rust sent and stops at its limit: three chunks of 40 KiB with a
/// limit of 100 KiB give two reads of 40 KiB, and the third read rejects with a `FerrobaseError` with the code
/// `too_large` and a `TypeError` as its `cause`.
#[test]
fn an_incoming_stream_reads_rust_chunks_and_stops_at_its_limit() {
    let got = run(
        "jobs.define('b3', () => attempt(async () => {
    const stream = await __test.incoming([40960, 40960, 40960], { limit: 102400 })
    const reader = stream.getReader()
    const first = await reader.read()
    const second = await reader.read()
    const out = { lengths: [first.value.length, second.value.length], total: first.value.length + second.value.length }
    out.sample = [first.value[0], first.value[1], first.value[250], first.value[251]]
    out.third = await failure(() => reader.read())
    out.again = await failure(() => reader.read())
    return out
}))
",
        "b3",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "lengths": [40960, 40960],
            "total": 81920,
            "sample": [0, 1, 250, 0],
            "third": {
                "name": "FerrobaseError",
                "code": "too_large",
                "cause": "TypeError",
                "message": got["ok"]["third"]["message"],
            },
            "again": {
                "name": "FerrobaseError",
                "code": "too_large",
                "cause": "TypeError",
                "message": got["ok"]["again"]["message"],
            },
        }))
    );
}

/// A chunk that Rust sent above 64 KiB comes in pieces of at most `CHUNK_BYTES`; a stream whose sender is gone ends; a
/// string chunk is its UTF-8 bytes; a `cut` of the peer rejects with the code `cut`.
#[test]
fn an_incoming_chunk_comes_in_pieces_of_at_most_64_kib() {
    let got = run(
        "jobs.define('pieces', () => attempt(async () => {
    const stream = await __test.incoming([200000, 'h\u{e9}llo'])
    const chunks = await drain(stream)
    const text = new TextDecoder().decode(chunks[chunks.length - 1])
    const cut = await __test.incoming([10, { error: 'cut' }])
    const reader = cut.getReader()
    const before = await reader.read()
    return { lengths: chunks.map((c) => c.length), text, before: before.value.length, cut: await failure(() => reader.read()) }
}))
",
        "pieces",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "lengths": [65536, 65536, 65536, 3392, 6],
            "text": "h\u{e9}llo",
            "before": 10,
            "cut": { "name": "FerrobaseError", "code": "cut", "cause": "TypeError", "message": got["ok"]["cut"]["message"] },
        }))
    );
}

/// The cancel of a stream with a read in flight ends that read: the read is no work left behind at the end of the call
/// (no `floating_promise` event).
#[test]
fn cancelling_a_stream_with_a_read_in_flight_ends_the_read() {
    let events = support::collect_events();
    let server = server(
        "jobs.define('cancel', () => attempt(async () => {
    const stream = await __test.incoming([], { open: true })
    const reader = stream.getReader()
    const pending = reader.read()
    await reader.cancel('stop')
    return { pending: await pending, again: (await reader.read()).done }
}))
",
    );
    let runtime = support::tokio_runtime_with(&events);
    let got = result(&server.job(&runtime, "cancel"), "cancel");
    assert_eq!(got, ok(serde_json::json!({ "pending": { "done": true }, "again": true })));
    assert_eq!(events.named("floating_promise").len(), 0, "{:?}", events.all());
}

/// B4: the JS writes 10 chunks to a stream that Rust takes, then the end. The channel holds 4 chunks. The sink has one
/// write in flight, so the request of a write is in the log after the answer of the write before it. The test holds
/// the reader: when it took `k` chunks and the request of write `k + 5` is there, exactly `k + 4` writes are answered
/// (write `k + 5` waits for a place). The end takes no place: it is answered while 4 chunks wait in the channel.
#[test]
fn an_outgoing_stream_writes_with_back_pressure() {
    let server = server(
        "jobs.define('pipe', () => attempt(async () => {
    const sink = await __test.outgoing()
    let n = 0
    const source = new ReadableStream({
        pull(c) {
            n += 1
            __test.mark('pull' + n)
            if (n > 10) c.close()
            else c.enqueue(new Uint8Array([n]))
        },
    }, { highWaterMark: 0 })
    await source.pipeTo(sink)
    return 'piped'
}))
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "pipe");
    let answered = || server.pool.requests_for_tests().iter().filter(|seen| *seen == "answer:body.write").count();
    let mut chunks = Vec::new();
    for taken in 0..6 {
        server.pool.wait_for_requests_containing_for_tests(r#""op":"body.write""#, taken + 5);
        assert_eq!(answered(), taken + 4, "{taken} chunks taken: {:?}", server.pool.requests_for_tests());
        let OutgoingEvent::Chunk(chunk) = server.pool.outgoing_event_for_tests() else { panic!("a chunk") };
        chunks.push(chunk);
    }
    // The eleventh request is the end. The job ends while chunks 7 to 10 wait in the channel.
    server.pool.wait_for_requests_containing_for_tests(r#""op":"body.write""#, 11);
    assert_eq!(result(&job, "pipe"), ok(serde_json::json!("piped")));
    assert_eq!(answered(), 11, "ten chunks and the end, 6 chunks taken: {:?}", server.pool.requests_for_tests());
    for _ in 6..10 {
        let OutgoingEvent::Chunk(chunk) = server.pool.outgoing_event_for_tests() else { panic!("a chunk") };
        chunks.push(chunk);
    }
    assert_eq!(server.pool.outgoing_event_for_tests(), OutgoingEvent::Complete, "the end of the stream");
    assert_eq!(chunks, (1..=10u8).map(|n| vec![n]).collect::<Vec<_>>());
}

/// I1: the source of `pipeTo` errors after one chunk. The call goes on (it waits for a promise that the test never
/// settles), so only the abort that the JS sent can cut the body: the consumer sees the chunk, then a cut.
#[test]
fn a_source_that_errors_cuts_the_outgoing_body() {
    let server = server(
        "jobs.define('cut', () => attempt(async () => {
    const sink = await __test.outgoing()
    let n = 0
    const source = new ReadableStream({
        pull(c) {
            n += 1
            if (n === 1) c.enqueue(new Uint8Array([1]))
            else c.error(new Error('source failed'))
        },
    }, { highWaterMark: 0 })
    const piped = await failure(() => source.pipeTo(sink))
    // An open stream that is never read to its end keeps the call open, so only the abort can cut the body.
    await (await __test.incoming([], { open: true })).getReader().read()
    return piped
}))
",
    );
    let runtime = tokio_runtime();
    let _job = server.job(&runtime, "cut");
    server.pool.wait_for_requests_containing_for_tests(r#""op":"body.read""#, 1);
    assert_eq!(server.pool.outgoing_event_for_tests(), OutgoingEvent::Chunk(vec![1]));
    assert_eq!(server.pool.outgoing_event_for_tests(), OutgoingEvent::Cut);
}

/// I1: `sink.abort()` cuts the body at once, also while the call goes on.
#[test]
fn a_sink_abort_cuts_the_outgoing_body() {
    let server = server(
        "jobs.define('cut', () => attempt(async () => {
    const sink = await __test.outgoing()
    await sink.abort(new Error('stop'))
    await (await __test.incoming([], { open: true })).getReader().read()
}))
",
    );
    let runtime = tokio_runtime();
    let _job = server.job(&runtime, "cut");
    server.pool.wait_for_requests_containing_for_tests(r#""op":"body.read""#, 1);
    assert_eq!(server.pool.outgoing_event_for_tests(), OutgoingEvent::Cut);
}

/// I1: a route that catches the rejection of `pipeTo` and ends `Done` still gives a cut body.
#[test]
fn a_caught_pipe_rejection_and_a_clean_end_is_still_a_cut_body() {
    let server = server(
        "jobs.define('caught', () => attempt(async () => {
    const sink = await __test.outgoing()
    const source = new ReadableStream({ pull(c) { c.error(new Error('source failed')) } }, { highWaterMark: 0 })
    try {
        await source.pipeTo(sink)
    } catch {}
    return 'done'
}))
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "caught");
    assert_eq!(result(&job, "caught"), ok(serde_json::json!("done")));
    assert_eq!(server.pool.outgoing_event_for_tests(), OutgoingEvent::Cut);
}

/// I1: a body whose pipe finished is complete, and a call that ends with its sink never ended is cut.
#[test]
fn a_normal_close_is_complete_and_an_unended_sink_is_cut() {
    let server = server(
        "jobs.define('closed', () => attempt(async () => {
    const sink = await __test.outgoing()
    const source = new ReadableStream({ start(c) { c.enqueue(new Uint8Array([7])); c.close() } })
    await source.pipeTo(sink)
    return 'closed'
}))
jobs.define('unended', () => attempt(async () => {
    await __test.outgoing()
    return 'unended'
}))
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "closed");
    assert_eq!(result(&job, "closed"), ok(serde_json::json!("closed")));
    assert_eq!(server.pool.outgoing_event_for_tests(), OutgoingEvent::Chunk(vec![7]));
    assert_eq!(server.pool.outgoing_event_for_tests(), OutgoingEvent::Complete);
    let job = server.job(&runtime, "unended");
    assert_eq!(result(&job, "unended"), ok(serde_json::json!("unended")));
    assert_eq!(server.pool.outgoing_event_for_tests(), OutgoingEvent::Cut);
}

/// Minor 8: an `Incoming` that the call never reads and never cancels is released when the call ends (its sender sees
/// the receiver gone), not held until the pool goes away.
#[test]
fn an_incoming_that_is_never_read_is_released_at_call_end() {
    let server = server(
        "jobs.define('ignored', () => attempt(async () => {
    await __test.incoming([1, 2], { open: true })
    return 'ignored'
}))
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "ignored");
    assert_eq!(result(&job, "ignored"), ok(serde_json::json!("ignored")));
    assert!(server.pool.incoming_released_for_tests(), "the receiver was not dropped at the end of the call");
}

/// A JS `WritableStream` and a sink of Rust both take `pipeTo`; any other value is a `TypeError`.
#[test]
fn pipe_to_takes_a_writable_stream_or_a_sink_of_rust() {
    let server = server(
        "jobs.define('sink', () => attempt(async () => {
    const source = () => new ReadableStream({ start(c) { c.enqueue(new Uint8Array([1])); c.enqueue(new Uint8Array([2])); c.close() } })
    const out = { chunks: [], closed: false }
    const writable = new WritableStream({ write(chunk) { out.chunks.push(chunk[0]) }, close() { out.closed = true } })
    await source().pipeTo(writable)
    out.locked = writable.locked
    await source().pipeTo(await __test.outgoing())
    out.other = (await failure(() => source().pipeTo({}))).name
    out.pipeThrough = (await failure(async () => source().pipeThrough({}))).name
    return out
}))
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "sink");
    let expected =
        serde_json::json!({ "chunks": [1, 2], "closed": true, "locked": false, "other": "TypeError", "pipeThrough": "TypeError" });
    // The Outgoing is there when the job writes into it.
    server.pool.wait_for_requests_containing_for_tests(r#""op":"body.write""#, 1);
    for chunk in [1, 2] {
        assert_eq!(server.pool.outgoing_event_for_tests(), OutgoingEvent::Chunk(vec![chunk]));
    }
    assert_eq!(server.pool.outgoing_event_for_tests(), OutgoingEvent::Complete);
    assert_eq!(result(&job, "sink"), ok(expected));
}

/// Waits until each microtask that can run has run: the streams of a test use no timer and no request.
const SETTLE: &str = "const settle = async () => { for (let i = 0; i < 500; i++) await null }
";

/// A `TransformStream` maps each chunk, and `flush` adds a last one; the default transformer is the identity.
#[test]
fn a_transform_stream_maps_chunks_and_runs_flush() {
    let got = run(
        "jobs.define('upper', () => attempt(async () => {
    const source = () => new ReadableStream({ start(c) { c.enqueue('a'); c.enqueue('b'); c.close() } })
    const upper = new TransformStream({
        transform(chunk, controller) { controller.enqueue(chunk.toUpperCase()) },
        flush(controller) { controller.enqueue('end') },
    })
    const out = { upper: await drain(source().pipeThrough(upper)) }
    out.identity = await drain(source().pipeThrough(new TransformStream()))
    const direct = new TransformStream()
    const writer = direct.writable.getWriter()
    const written = writer.write('w')
    const closed = writer.close()
    out.direct = await drain(direct.readable)
    await written
    await closed
    out.tags = [upper, upper.writable, writer].map((value) => Object.prototype.toString.call(value))
    return out
}))
",
        "upper",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "upper": ["A", "B", "end"],
            "identity": ["a", "b"],
            "direct": ["w"],
            "tags": ["[object TransformStream]", "[object WritableStream]", "[object WritableStreamDefaultWriter]"],
        }))
    );
}

/// Back-pressure: with two transforms after a source of high-water mark 0, one read takes at most one chunk for each
/// stage from the source.
#[test]
fn pipe_through_stops_the_source_while_the_reader_waits() {
    let got = run(
        &format!(
            "{SETTLE}jobs.define('slow', () => attempt(async () => {{
    let pulls = 0
    const source = new ReadableStream({{ pull(c) {{ pulls += 1; c.enqueue(pulls) }} }}, {{ highWaterMark: 0 }})
    const reader = source.pipeThrough(new TransformStream()).pipeThrough(new TransformStream()).getReader()
    await settle()
    const unread = pulls
    const first = (await reader.read()).value
    await settle()
    const read = pulls
    await settle()
    return {{ unread, first, read, later: pulls }}
}}))
"
        ),
        "slow",
    );
    assert_eq!(got["ok"]["first"], 1, "{got}");
    let unread = got["ok"]["unread"].as_u64().unwrap();
    let read = got["ok"]["read"].as_u64().unwrap();
    assert!(unread <= 2, "{got}");
    assert!(read <= 3, "{got}");
    assert_eq!(got["ok"]["later"], got["ok"]["read"], "{got}");
}

/// `writer.ready` stays pending while the sink holds a write.
#[test]
fn a_writable_stream_write_waits_for_ready() {
    let got = run(
        &format!(
            "{SETTLE}jobs.define('ready', () => attempt(async () => {{
    let release
    const stream = new WritableStream({{ write: () => new Promise((resolve) => {{ release = resolve }}) }})
    const writer = stream.getWriter()
    const out = {{ before: writer.desiredSize }}
    let written = false
    const write = writer.write(1).then(() => {{ written = true }})
    let ready = false
    const waits = writer.ready.then(() => {{ ready = true }})
    await settle()
    out.held = [writer.desiredSize, ready, written]
    release()
    await write
    await waits
    out.after = [writer.desiredSize, ready, written]
    await writer.close()
    await writer.closed
    out.closed = writer.desiredSize
    return out
}}))
"
        ),
        "ready",
    );
    assert_eq!(got, ok(serde_json::json!({ "before": 1, "held": [0, false, false], "after": [1, true, true], "closed": 0 })));
}

/// A transform that throws errors the readable side, and the pipe cancels the source with the same reason.
#[test]
fn an_error_in_the_transform_errors_the_readable_and_cancels_the_source() {
    let got = run(
        "jobs.define('broken', () => attempt(async () => {
    let cancelled
    const reason = new Promise((resolve) => { cancelled = resolve })
    const boom = new Error('boom')
    const source = new ReadableStream({ start(c) { c.enqueue(1) }, cancel(why) { cancelled(why) } })
    const reader = source.pipeThrough(new TransformStream({ transform() { throw boom } })).getReader()
    const read = await failure(() => reader.read())
    return { read: read.message, same: (await reason) === boom }
}))
",
        "broken",
    );
    assert_eq!(got, ok(serde_json::json!({ "read": "boom", "same": true })));
}

/// The errors, the close and an abort signal go from one end of `pipeTo` to the other, and each `prevent` option stops
/// one of them.
#[test]
fn pipe_to_propagates_errors_and_an_abort_signal() {
    let got = run(
        &format!(
            "{SETTLE}jobs.define('ends', () => attempt(async () => {{
    const out = {{}}
    const log = []
    const source = (start) => new ReadableStream({{ start, cancel(why) {{ log.push('cancel ' + why) }} }})
    const sink = (write) => new WritableStream({{ write, close() {{ log.push('close') }}, abort(why) {{ log.push('abort ' + (why.message || why)) }} }})
    const take = () => {{ const taken = log.splice(0); return taken }}

    out.sourceError = (await failure(() => source((c) => c.error(new Error('bad source'))).pipeTo(sink()))).message
    out.sourceErrorLog = take()
    await failure(() => source((c) => c.error(new Error('kept'))).pipeTo(sink(), {{ preventAbort: true }}))
    out.preventAbort = take()
    out.sinkError = await source((c) => c.enqueue(1)).pipeTo(sink(() => {{ throw 'full' }})).catch((why) => why)
    out.sinkErrorLog = take()
    const controller = new AbortController()
    const pending = source((c) => c.enqueue(1)).pipeTo(sink(), {{ signal: controller.signal }})
    await settle()
    controller.abort('stop')
    out.aborted = await pending.catch((why) => why)
    out.abortedLog = take().sort()
    await source((c) => c.close()).pipeTo(sink(), {{ preventClose: true }})
    out.preventClose = take()
    out.badSignal = (await failure(() => source().pipeTo(sink(), {{ signal: {{}} }}))).name
    const locked = sink()
    locked.getWriter()
    out.locked = (await failure(() => source().pipeTo(locked))).name
    out.sizes = [
        (await failure(async () => new WritableStream({{}}, {{ size: () => 1 }}))).name,
        (await failure(async () => new ReadableStream({{}}, {{ size: () => 1 }}))).name,
        (await failure(async () => new TransformStream({{}}, {{ size: () => 1 }}))).name,
        (await failure(async () => new TransformStream({{}}, undefined, {{ size: () => 1 }}))).name,
    ]
    return out
}}))
"
        ),
        "ends",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "sourceError": "bad source",
            "sourceErrorLog": ["abort bad source"],
            "preventAbort": [],
            "sinkError": "full",
            "sinkErrorLog": ["cancel full"],
            "aborted": "stop",
            "abortedLog": ["abort stop", "cancel stop"],
            "preventClose": [],
            "badSignal": "TypeError",
            "locked": "TypeError",
            "sizes": ["TypeError", "TypeError", "TypeError", "TypeError"],
        }))
    );
}

/// A pipe into a destination that a writer holds changes nothing: the source has no reader after the refusal.
#[test]
fn a_refused_pipe_into_a_locked_destination_leaves_the_source_unlocked() {
    let got = run(
        "jobs.define('locked', () => attempt(async () => {
    const source = new ReadableStream({ start(c) { c.enqueue(1); c.close() } })
    const transform = new TransformStream()
    transform.writable.getWriter()
    const piped = await failure(() => source.pipeTo(transform.writable))
    const afterPipeTo = source.locked
    const through = await failure(async () => source.pipeThrough(transform))
    return { piped: piped.name, afterPipeTo, through: through.name, afterPipeThrough: source.locked, chunks: await drain(source) }
}))
",
        "locked",
    );
    assert_eq!(
        got,
        ok(
            serde_json::json!({ "piped": "TypeError", "afterPipeTo": false, "through": "TypeError", "afterPipeThrough": false, "chunks": [1] })
        )
    );
}

/// The end of a source with no chunk left needs no room in the destination: a destination with a high-water mark of 0,
/// which is never ready, closes, when the source is closed already and when it closes later.
#[test]
fn an_empty_closed_source_closes_a_destination_that_is_never_ready() {
    let got = run(
        &format!(
            "{SETTLE}jobs.define('empty', () => attempt(async () => {{
    let closed = 0
    const sink = () => new WritableStream({{ close() {{ closed += 1 }} }}, {{ highWaterMark: 0 }})
    await new ReadableStream({{ start(c) {{ c.close() }} }}, {{ highWaterMark: 0 }}).pipeTo(sink())
    const atOnce = closed
    let controller
    const later = new ReadableStream({{ start(c) {{ controller = c }} }}, {{ highWaterMark: 0 }}).pipeTo(sink())
    await settle()
    const before = closed
    controller.close()
    await later
    return [atOnce, before, closed]
}}))
"
        ),
        "empty",
    );
    assert_eq!(got, ok(serde_json::json!([1, 1, 2])));
}

/// The functions of the tests of `CompressionStream`: `compressed(format, chunks)` gives the base64 of the output.
const COMPRESS: &str = "const compressed = async (format, chunks) => {
    const source = new ReadableStream({ start(c) { for (const chunk of chunks) c.enqueue(chunk); c.close() } })
    const parts = await drain(source.pipeThrough(new CompressionStream(format)))
    let binary = ''
    for (const part of parts) for (const byte of part) binary += String.fromCharCode(byte)
    return btoa(binary)
}
const line = new TextEncoder().encode('the quick brown fox jumps over the lazy dog. '.repeat(228).slice(0, 10240))
";

/// The bytes of the base64 text of a result, decompressed by `decoder`.
fn inflated(text: &serde_json::Value, decoder: impl for<'a> FnOnce(&'a [u8]) -> Box<dyn std::io::Read + 'a>) -> (usize, Vec<u8>) {
    let compressed = data_encoding::BASE64.decode(text.as_str().unwrap_or_else(|| panic!("not a text: {text}")).as_bytes()).unwrap();
    let mut all = Vec::new();
    std::io::Read::read_to_end(&mut decoder(&compressed), &mut all).unwrap();
    (compressed.len(), all)
}

/// The line of `COMPRESS`, `times` times.
fn lines(times: usize) -> Vec<u8> {
    "the quick brown fox jumps over the lazy dog. ".repeat(228).as_bytes()[..10240].repeat(times)
}

#[test]
fn compression_stream_deflate_raw_round_trips() {
    let got = run(&format!("{COMPRESS}jobs.define('raw', () => attempt(() => compressed('deflate-raw', Array(20).fill(line))))\n"), "raw");
    let (length, all) = inflated(&got["ok"], |bytes| Box::new(flate2::read::DeflateDecoder::new(bytes)));
    assert!(all == lines(20), "the inflated bytes are the input");
    assert!(length < all.len() * 3 / 10, "{length} bytes of {}", all.len());
}

#[test]
fn deflate_and_gzip_have_their_headers() {
    let got = run(
        &format!(
            "{COMPRESS}jobs.define('both', () => attempt(async () => [await compressed('deflate', [line]), await compressed('gzip', [line])]))\n"
        ),
        "both",
    );
    let head = |text: &serde_json::Value| data_encoding::BASE64.decode(text.as_str().unwrap().as_bytes()).unwrap()[..2].to_vec();
    assert_eq!(head(&got["ok"][0])[0], 0x78, "{got}");
    assert_eq!(head(&got["ok"][1]), [0x1f, 0x8b], "{got}");
    assert!(inflated(&got["ok"][0], |bytes| Box::new(flate2::read::ZlibDecoder::new(bytes))).1 == lines(1));
    assert!(inflated(&got["ok"][1], |bytes| Box::new(flate2::read::GzDecoder::new(bytes))).1 == lines(1));
}

#[test]
fn an_unknown_format_is_a_type_error() {
    let got = run(
        "jobs.define('format', () => attempt(async () => {
    return [await failure(async () => new CompressionStream('br')), await failure(async () => new CompressionStream()),
        Object.prototype.toString.call(new CompressionStream('gzip')), typeof DecompressionStream]
}))
",
        "format",
    );
    assert_eq!(got["ok"][0]["name"], "TypeError", "{got}");
    assert_eq!(got["ok"][1]["name"], "TypeError", "{got}");
    assert_eq!(got["ok"][2], "[object CompressionStream]", "{got}");
    assert_eq!(got["ok"][3], "undefined", "{got}");
}

#[test]
fn a_chunk_over_64_kib_is_compressed_in_pieces() {
    let server = server(&format!(
        "{COMPRESS}jobs.define('large', () => attempt(async () => {{
    const large = new Uint8Array(1024 * 1024)
    for (let i = 0; i < large.length; i++) large[i] = i % 251
    return compressed('gzip', [large])
}}))
"
    ));
    let runtime = tokio_runtime();
    let got = result(&server.job(&runtime, "large"), "large");
    let (_, all) = inflated(&got["ok"], |bytes| Box::new(flate2::read::GzDecoder::new(bytes)));
    let expected: Vec<u8> = (0..=250u8).cycle().take(1024 * 1024).collect();
    assert!(all == expected, "the inflated bytes are the input");
    let (_, pieces) = server.pool.compressors_for_tests();
    assert!(pieces >= 16, "{pieces} pieces");
}

#[test]
fn the_seventeenth_compressor_is_limit_exceeded() {
    let got = run(
        "jobs.define('many', () => attempt(async () => {
    const open = []
    for (let i = 0; i < 16; i++) open.push(new CompressionStream('gzip'))
    const refused = await failure(async () => new CompressionStream('gzip'))
    await open[0].writable.abort()
    new CompressionStream('gzip')
    return refused
}))
",
        "many",
    );
    assert_eq!(got["ok"]["code"], "limit_exceeded", "{got}");
}

/// A cancel, an abort and a chunk that is no bytes free a compressor at once; the end of the call frees the rest.
#[test]
fn the_compressors_of_a_call_are_freed_at_its_end() {
    let server = server(
        "jobs.define('held', () => attempt(async () => {
    const kept = new CompressionStream('gzip')
    await new CompressionStream('gzip').writable.abort('no')
    await new CompressionStream('deflate').readable.cancel('no')
    const text = new ReadableStream({ start(c) { c.enqueue('text'); c.close() } })
    const refused = await failure(() => drain(text.pipeThrough(new CompressionStream('deflate-raw'))))
    await __test.wait('held')
    return refused.name
}))
",
    );
    let runtime = tokio_runtime();
    let job = server.job(&runtime, "held");
    server.pool.wait_for_request_for_tests("wait:held");
    assert_eq!(server.pool.compressors_for_tests().0, 1, "only the kept one is open");
    server.pool.open_for_tests("held");
    assert_eq!(result(&job, "held"), ok(serde_json::json!("TypeError")));
    assert_eq!(server.pool.compressors_for_tests().0, 0);
}

/// The output of a compressor is memory of the call. Noise does not compress, so 512 chunks of 64 KiB that the job
/// keeps are more than `CALL_MEMORY`.
#[test]
fn kept_compression_output_counts_in_the_memory_of_the_call() {
    let server = server(
        "jobs.define('keep', async () => {
    const noise = crypto.getRandomValues(new Uint8Array(65536))
    let left = 512
    const source = new ReadableStream({ pull(c) { if (left-- > 0) c.enqueue(noise); else c.close() } })
    const kept = await drain(source.pipeThrough(new CompressionStream('deflate-raw')))
    return kept.length
})
",
    );
    let runtime = tokio_runtime();
    assert_eq!(within_guard(&server.job(&runtime, "keep"), "keep"), Err(CallError::OutOfMemory));
}

/// B5: `Headers` is case insensitive, joins repeated values with a comma and a space, keeps `set-cookie` apart, iterates
/// in the order of the names, checks names and values, and has the guard of its owner.
#[test]
fn headers_are_case_insensitive_and_join_repeated_values() {
    let got = run(
        "jobs.define('b5', () => attempt(async () => {
    const h = new Headers([['Content-Type', 'text/plain'], ['X-A', '1']])
    h.append('x-a', '2')
    h.append('Set-Cookie', 'a=1')
    h.append('set-cookie', 'b=2')
    const out = { get: h.get('X-A'), has: [h.has('CONTENT-TYPE'), h.has('nope')], missing: h.get('nope'), cookies: h.getSetCookie() }
    out.entries = [...h]
    out.keys = [...h.keys()]
    out.values = [...h.values()]
    out.joined = h.get('set-cookie')
    h.set('x-a', '3')
    h.delete('content-type')
    out.after = [...h]
    const seen = []
    h.forEach((value, name, owner) => seen.push([name, value, owner === h]))
    out.forEach = seen
    out.record = [...new Headers({ B: '2', a: '1' })]
    out.copy = [...new Headers(new Headers({ Z: ' padded ' }))]
    out.badName = await failure(async () => new Headers({ 'bad name': 'x' }))
    out.badValue = await failure(async () => h.append('a', 'x\\ny'))
    out.badPair = await failure(async () => new Headers([['a']]))
    out.empty = await failure(async () => h.append('', 'x'))
    out.immutable = await failure(async () => Response.error().headers.set('a', 'b'))
    out.tag = Object.prototype.toString.call(h)
    return out
}))
",
        "b5",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "get": "1, 2",
            "has": [true, false],
            "missing": null,
            "cookies": ["a=1", "b=2"],
            "entries": [["content-type", "text/plain"], ["set-cookie", "a=1"], ["set-cookie", "b=2"], ["x-a", "1, 2"]],
            "keys": ["content-type", "set-cookie", "set-cookie", "x-a"],
            "values": ["text/plain", "a=1", "b=2", "1, 2"],
            "joined": "a=1, b=2",
            "after": [["set-cookie", "a=1"], ["set-cookie", "b=2"], ["x-a", "3"]],
            "forEach": [["set-cookie", "a=1", true], ["set-cookie", "b=2", true], ["x-a", "3", true]],
            "record": [["a", "1"], ["b", "2"]],
            "copy": [["z", "padded"]],
            "badName": { "name": "TypeError", "message": got["ok"]["badName"]["message"] },
            "badValue": { "name": "TypeError", "message": got["ok"]["badValue"]["message"] },
            "badPair": { "name": "TypeError", "message": got["ok"]["badPair"]["message"] },
            "empty": { "name": "TypeError", "message": got["ok"]["empty"]["message"] },
            "immutable": { "name": "TypeError", "message": got["ok"]["immutable"]["message"] },
            "tag": "[object Headers]",
        }))
    );
}

/// B6: a body is read one time. A second read, and a read of a locked stream, reject with a `TypeError`.
#[test]
fn a_body_is_read_one_time() {
    let got = run(
        "jobs.define('b6', () => attempt(async () => {
    const out = {}
    const response = new Response('hello')
    out.before = response.bodyUsed
    out.text = await response.text()
    out.after = response.bodyUsed
    out.second = await failure(() => response.text())
    out.secondArray = await failure(() => response.arrayBuffer())
    const request = new Request('http://example.com/', { method: 'POST', body: 'xy' })
    out.bytes = Array.from(await request.bytes())
    out.requestSecond = await failure(() => request.json())
    const locked = new Response(new ReadableStream({ start(c) { c.enqueue(new Uint8Array([104, 105])); c.close() } }))
    const reader = locked.body.getReader()
    out.locked = await failure(() => locked.text())
    reader.releaseLock()
    out.unlocked = await locked.text()
    out.nullBody = [new Response(null).body, new Response().bodyUsed, await new Response(null).text()]
    out.body = new Response('x').body instanceof ReadableStream
    const json = new Response('{\"a\":[1,2]}')
    out.json = await json.json()
    out.badJson = await failure(() => new Response('nope').json())
    const buffer = await new Response(new Uint8Array([1, 2, 3])).arrayBuffer()
    out.buffer = [buffer instanceof ArrayBuffer, buffer.byteLength]
    out.blob = await (await new Response('blob!', { headers: { 'content-type': 'text/x' } }).blob()).text()
    return out
}))
",
        "b6",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "before": false,
            "text": "hello",
            "after": true,
            "second": { "name": "TypeError", "message": got["ok"]["second"]["message"] },
            "secondArray": { "name": "TypeError", "message": got["ok"]["secondArray"]["message"] },
            "bytes": [120, 121],
            "requestSecond": { "name": "TypeError", "message": got["ok"]["requestSecond"]["message"] },
            "locked": { "name": "TypeError", "message": got["ok"]["locked"]["message"] },
            "unlocked": "hi",
            "nullBody": [null, false, ""],
            "body": true,
            "json": { "a": [1, 2] },
            "badJson": { "name": "SyntaxError", "message": got["ok"]["badJson"]["message"] },
            "buffer": [true, 3],
            "blob": "blob!",
        }))
    );
}

/// B7: `Response.json` sets its content type and its status; the status range is checked; `redirect` and `error`.
#[test]
fn response_json_sets_its_content_type_and_status_range_is_checked() {
    let got = run(
        "jobs.define('b7', () => attempt(async () => {
    const out = {}
    const json = Response.json({ a: 1 }, { status: 201, statusText: 'Made', headers: { 'x-k': 'v' } })
    out.json = [json.status, json.statusText, json.ok, json.headers.get('content-type'), json.headers.get('x-k'), await json.text()]
    out.explicit = Response.json(1, { headers: { 'Content-Type': 'application/vnd.api+json' } }).headers.get('content-type')
    out.undefinedJson = await failure(async () => Response.json(undefined))
    out.plain = (() => { const r = new Response('t'); return [r.status, r.statusText, r.ok, r.redirected, r.type, r.url, r.headers.get('content-type')] })()
    out.low = await failure(async () => new Response('', { status: 99 }))
    out.high = await failure(async () => new Response('', { status: 600 }))
    out.edges = [new Response('', { status: 200 }).status, new Response('', { status: 599 }).status, new Response('', { status: 404 }).ok]
    out.nullBody = await failure(async () => new Response('x', { status: 204 }))
    out.redirect = (() => { const r = Response.redirect('http://a.test/x y', 301); return [r.status, r.headers.get('location')] })()
    out.defaultRedirect = Response.redirect('http://a.test/').status
    out.badRedirect = await failure(async () => Response.redirect('http://a.test/', 200))
    out.error = (() => { const r = Response.error(); return [r.status, r.type, r.ok, r.statusText] })()
    out.params = await (async () => { const r = new Response(new URLSearchParams({ a: '1 2' })); return [r.headers.get('content-type'), await r.text()] })()
    out.statusText = await failure(async () => new Response('', { statusText: 'a\\nb' }))
    out.tag = Object.prototype.toString.call(json)
    return out
}))
",
        "b7",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "json": [201, "Made", true, "application/json", "v", "{\"a\":1}"],
            "explicit": "application/vnd.api+json",
            "undefinedJson": { "name": "TypeError", "message": got["ok"]["undefinedJson"]["message"] },
            "plain": [200, "", true, false, "default", "", "text/plain;charset=UTF-8"],
            "low": { "name": "RangeError", "message": got["ok"]["low"]["message"] },
            "high": { "name": "RangeError", "message": got["ok"]["high"]["message"] },
            "edges": [200, 599, false],
            "nullBody": { "name": "TypeError", "message": got["ok"]["nullBody"]["message"] },
            "redirect": [301, "http://a.test/x%20y"],
            "defaultRedirect": 302,
            "badRedirect": { "name": "RangeError", "message": got["ok"]["badRedirect"]["message"] },
            "error": [0, "error", false, ""],
            "params": ["application/x-www-form-urlencoded;charset=UTF-8", "a=1+2"],
            "statusText": { "name": "TypeError", "message": got["ok"]["statusText"]["message"] },
            "tag": "[object Response]",
        }))
    );
}

/// B8: `clone` of a `Request` and of a `Response` gives a second body with the same bytes; a body that was read, or a
/// stream body, clones as the standard says.
#[test]
fn request_and_response_clone_their_bodies() {
    let got = run(
        "jobs.define('b8', () => attempt(async () => {
    const out = {}
    const response = new Response('shared', { status: 202, headers: { 'x-a': '1' } })
    const copy = response.clone()
    out.copy = [copy.status, copy.headers.get('x-a'), copy.headers !== response.headers]
    out.texts = [await response.text(), await copy.text()]
    const stream = new ReadableStream({ start(c) { c.enqueue(new TextEncoder().encode('ab')); c.enqueue(new TextEncoder().encode('cd')); c.close() } })
    const streamed = new Response(stream)
    const streamedCopy = streamed.clone()
    out.streams = [await streamedCopy.text(), await streamed.text()]
    const request = new Request('http://example.com/p?q=1', { method: 'put', body: 'zz', headers: { 'x-k': 'v' } })
    const requestCopy = request.clone()
    out.request = [requestCopy.method, requestCopy.url, requestCopy.headers.get('x-k'), await requestCopy.text(), await request.text()]
    out.used = await failure(async () => request.clone())
    out.usedResponse = await failure(async () => response.clone())
    const empty = new Response(null).clone()
    out.empty = [empty.body, await empty.text()]
    return out
}))
",
        "b8",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "copy": [202, "1", true],
            "texts": ["shared", "shared"],
            "streams": ["abcd", "abcd"],
            "request": ["PUT", "http://example.com/p?q=1", "v", "zz", "zz"],
            "used": { "name": "TypeError", "message": got["ok"]["used"]["message"] },
            "usedResponse": { "name": "TypeError", "message": got["ok"]["usedResponse"]["message"] },
            "empty": [null, ""],
        }))
    );
}

/// B9: `formData()` throws a `TypeError` that names the server, and `FormData` is no global (ruling 15).
#[test]
fn form_data_throws_a_type_error_that_names_the_server() {
    let got = run(
        "jobs.define('b9', () => attempt(async () => {
    const response = await failure(() => new Response('a=1').formData())
    const request = await failure(() => new Request('http://example.com/', { method: 'POST', body: 'a=1' }).formData())
    return { response, request, global: typeof FormData }
}))
",
        "b9",
    );
    let expected = serde_json::json!({ "name": "TypeError", "message": "FormData is not in this server" });
    assert_eq!(got["ok"]["response"]["name"], expected["name"], "{got}");
    assert_eq!(got["ok"]["response"]["message"], expected["message"], "{got}");
    assert_eq!(got["ok"]["request"]["message"], expected["message"], "{got}");
    assert_eq!(got["ok"]["global"], "undefined", "{got}");
}

/// `Blob` keeps its parts in memory: the size in bytes, the lower-case type, `slice` with its index rules, and the four
/// readers.
#[test]
fn a_blob_keeps_its_parts_and_reads_them_back() {
    let got = run(
        "jobs.define('blob', () => attempt(async () => {
    const blob = new Blob(['h\u{e9}llo ', new Uint8Array([119, 111]), new Blob(['rld']), new DataView(new Uint8Array([33]).buffer)], { type: 'Text/Plain' })
    const out = { size: blob.size, type: blob.type }
    out.text = await blob.text()
    out.slice = [await blob.slice(0, 4).text(), await blob.slice(-6).text(), blob.slice(2, -2).size, blob.slice(0, 3, 'X/Y').type, blob.slice(5, 2).size]
    out.bytes = Array.from((await blob.slice(0, 3).bytes()))
    const buffer = await blob.arrayBuffer()
    out.buffer = [buffer instanceof ArrayBuffer, buffer.byteLength]
    out.stream = (await drain(blob.stream())).map((c) => c.length)
    out.empty = [new Blob().size, new Blob([]).type, new Blob(['x'], { type: 'a\\u0000' }).type]
    out.bad = await failure(async () => new Blob('abc'))
    out.tag = Object.prototype.toString.call(blob)
    return out
}))
",
        "blob",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "size": 13,
            "type": "text/plain",
            "text": "h\u{e9}llo world!",
            "slice": ["h\u{e9}l", "world!", 9, "x/y", 0],
            "bytes": [104, 195, 169],
            "buffer": [true, 13],
            "stream": [13],
            "empty": [0, "", ""],
            "bad": { "name": "TypeError", "message": got["ok"]["bad"]["message"] },
            "tag": "[object Blob]",
        }))
    );
}

/// `Request` normalises its method, resolves its url, checks its body and its options, and takes a body of each kind.
#[test]
fn a_request_has_its_method_url_headers_signal_and_body() {
    let got = run(
        "jobs.define('request', () => attempt(async () => {
    const out = {}
    const request = new Request('HTTP://Example.com/a b?x=1#f', { method: 'delete', headers: [['X-A', '1']] })
    out.basics = [request.method, request.url, request.headers.get('x-a'), request.redirect, request.signal instanceof AbortSignal, request.signal.aborted, request.body]
    out.methods = [new Request('http://a.test/', { method: 'patch' }).method, new Request('http://a.test/', { method: 'Put' }).method, new Request('http://a.test/').method]
    out.badMethod = await failure(async () => new Request('http://a.test/', { method: 'bad method' }))
    out.forbidden = await failure(async () => new Request('http://a.test/', { method: 'CONNECT' }))
    out.getBody = await failure(async () => new Request('http://a.test/', { body: 'x' }))
    out.badUrl = await failure(async () => new Request('not a url'))
    out.badRedirect = await failure(async () => new Request('http://a.test/', { redirect: 'sideways' }))
    out.fromUrl = new Request(new URL('http://a.test/u')).url
    const original = new Request('http://a.test/o', { method: 'POST', body: 'data', headers: { 'content-type': 'text/x' } })
    const derived = new Request(original, { method: 'PUT' })
    out.derived = [derived.method, derived.url, derived.headers.get('content-type'), original.bodyUsed, await derived.text()]
    out.params = await (async () => { const r = new Request('http://a.test/', { method: 'POST', body: new URLSearchParams({ q: 'a b' }) }); return [r.headers.get('content-type'), await r.text()] })()
    out.blob = await (async () => { const r = new Request('http://a.test/', { method: 'POST', body: new Blob(['bl'], { type: 'text/b' }) }); return [r.headers.get('content-type'), await r.text()] })()
    out.stringType = new Request('http://a.test/', { method: 'POST', body: 'x' }).headers.get('content-type')
    const controller = new AbortController()
    const withSignal = new Request('http://a.test/', { signal: controller.signal })
    controller.abort()
    out.signal = withSignal.signal.aborted
    out.keepsType = new Request('http://a.test/', { method: 'POST', body: 'x', headers: { 'Content-Type': 'text/mine' } }).headers.get('content-type')
    out.tag = Object.prototype.toString.call(request)
    return out
}))
",
        "request",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "basics": ["DELETE", "http://example.com/a%20b?x=1#f", "1", "follow", true, false, null],
            "methods": ["patch", "PUT", "GET"],
            "badMethod": { "name": "TypeError", "message": got["ok"]["badMethod"]["message"] },
            "forbidden": { "name": "TypeError", "message": got["ok"]["forbidden"]["message"] },
            "getBody": { "name": "TypeError", "message": got["ok"]["getBody"]["message"] },
            "badUrl": { "name": "TypeError", "message": got["ok"]["badUrl"]["message"] },
            "badRedirect": { "name": "TypeError", "message": got["ok"]["badRedirect"]["message"] },
            "fromUrl": "http://a.test/u",
            "derived": ["PUT", "http://a.test/o", "text/x", true, "data"],
            "params": ["application/x-www-form-urlencoded;charset=UTF-8", "q=a+b"],
            "blob": ["text/b", "bl"],
            "stringType": "text/plain;charset=UTF-8",
            "signal": true,
            "keepsType": "text/mine",
            "tag": "[object Request]",
        }))
    );
}
