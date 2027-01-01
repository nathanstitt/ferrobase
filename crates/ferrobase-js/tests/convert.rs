//! `convert` of `ferrobase:server` (plan 2d-4, Task 6, a security task): the four functions reach the service with their
//! fields, the refusals in a hook, a transaction and the load, `write` with a source (one buffer for each request, fact
//! B6), the codes of the service, a pool with no convert service, and the checks of Rust on a request that the JS half
//! did not make.
//!
//! Test rules: no sleep, no bound on elapsed time, no random input. The database has a held timer that only the test
//! moves. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::files::TestKey;
use crate::support;

use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_data::files::{FileLimits, Files};
use ferrobase_data::{Database, Durability, Options, PackageName, Schema};
use ferrobase_js::convert::{AppConvert, ConvertCall, ConvertFuture, ConvertReply, UNSUPPORTED_MESSAGE};
use ferrobase_js::{Pool, PoolError, PoolSettings, RouteLimits, RouteLookup, RouteRequest, RouteResponse, RouteResponseBody};
use serde_json::{Value, json};
use support::{HANG_GUARD, TestTimer, bundle};
use tokio::sync::watch;

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": {},
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { jobs, hooks, routes, db, convert, files, reject } from 'ferrobase:server'\n";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

type Answer = Result<ConvertReply, (&'static str, String)>;

/// A convert service that keeps each call and answers from a queue of results, else with a fixed reply of the kind.
struct RecordingConvert {
    /// Each call, with the wait for a place that it got.
    calls: Mutex<Vec<(ConvertCall, Duration)>>,
    answers: Mutex<VecDeque<Answer>>,
    /// The number of calls that reached the service: a test waits on this count (an event, not a time).
    arrivals: watch::Sender<usize>,
    /// While false, a call does not end until the test opens the gate.
    gate: watch::Sender<bool>,
}

impl Default for RecordingConvert {
    fn default() -> Self {
        Self { calls: Mutex::default(), answers: Mutex::default(), arrivals: watch::channel(0).0, gate: watch::channel(true).0 }
    }
}

/// The fixed reply of a call of the kind of `call`.
fn reply_of(call: &ConvertCall) -> ConvertReply {
    let warnings = vec![("omnidoc_xlsx".to_string(), "a merged cell is not kept".to_string())];
    match call {
        ConvertCall::File { .. } => ConvertReply { bytes: Some(b"%PDF-out".to_vec()), warnings, ..ConvertReply::default() },
        ConvertCall::Read { .. } => {
            ConvertReply { model: Some(r#"{"blocks":[1,"two"]}"#.to_string()), warnings, ..ConvertReply::default() }
        }
        ConvertCall::Write { .. } => ConvertReply { bytes: Some(vec![0, 255, 7]), warnings: Vec::new(), ..ConvertReply::default() },
        ConvertCall::Text { .. } => ConvertReply { text: Some("Hello".to_string()), warnings: Vec::new(), ..ConvertReply::default() },
    }
}

impl AppConvert for RecordingConvert {
    fn convert(&self, call: ConvertCall, wait: Duration) -> ConvertFuture {
        let queued = self.answers.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
        let answer = queued.unwrap_or_else(|| Ok(reply_of(&call)));
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).push((call, wait));
        self.arrivals.send_modify(|count| *count += 1);
        let mut gate = self.gate.subscribe();
        Box::pin(async move {
            // The sender lives as long as the service, which outlives each call.
            let _ = gate.wait_for(|open| *open).await;
            answer
        })
    }
}

impl RecordingConvert {
    fn hold(&self) {
        self.gate.send_replace(false);
    }

    fn release(&self) {
        self.gate.send_replace(true);
    }

    /// Waits until `count` calls have reached the service.
    async fn arrived(&self, count: usize) {
        let mut arrivals = self.arrivals.subscribe();
        if tokio::time::timeout(HANG_GUARD, arrivals.wait_for(|arrived| *arrived >= count)).await.is_err() {
            panic!("{count} calls did not reach the service in {HANG_GUARD:?}");
        }
    }

    fn recorded(&self) -> Vec<ConvertCall> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|(call, _)| call.clone()).collect()
    }

    /// The wait for a place of each call, in the order of the calls.
    fn waits(&self) -> Vec<Duration> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|(_, wait)| *wait).collect()
    }

    fn queue(&self, answer: Answer) {
        self.answers.lock().unwrap_or_else(PoisonError::into_inner).push_back(answer);
    }
}

struct Server {
    dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    convert: Arc<RecordingConvert>,
}

fn settings() -> PoolSettings {
    PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: support::CALL_MEMORY,
        shared_thread_memory_bytes: 8 * support::CALL_MEMORY,
        ..PoolSettings::default()
    }
}

fn start_pool(code: &str, timer: &Arc<TestTimer>) -> Result<Arc<Pool>, PoolError> {
    start_pool_with(code, timer, settings())
}

fn start_pool_with(code: &str, timer: &Arc<TestTimer>, settings: PoolSettings) -> Result<Arc<Pool>, PoolError> {
    Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(schema()), settings, timer.clone())
}

/// A server of `code` over a database; with `attach`, the pool has the recording convert service.
fn server_with(code: &str, attach: bool) -> Server {
    server_of(code, attach, settings())
}

/// [`server_with`] with the pool settings `settings`.
fn server_of(code: &str, attach: bool, settings: PoolSettings) -> Server {
    let timer = TestTimer::held();
    let pool = match start_pool_with(code, &timer, settings) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let options = Options { durability: Durability::Off, hook_timer: timer.clone(), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    let convert = Arc::new(RecordingConvert::default());
    if attach {
        pool.attach_convert(convert.clone());
    }
    Server { dir, db, pool, convert }
}

fn server(code: &str) -> Server {
    server_with(code, true)
}

impl Server {
    async fn json(&self, name: &str, payload: &str) -> Value {
        match tokio::time::timeout(HANG_GUARD, self.pool.run_for_tests(name, payload)).await {
            Ok(Ok(result)) => serde_json::from_str(&result).unwrap(),
            Ok(Err(error)) => panic!("the job {name} failed: {error:?}"),
            Err(_) => panic!("the job {name} did not end in {HANG_GUARD:?}"),
        }
    }

    /// The JSON body of the public route `GET <path>` of the package `notes`.
    async fn route_json(&self, path: &str) -> Value {
        let matched = match self.pool.find_route("notes", "GET", path) {
            RouteLookup::Found(found) => found,
            other => panic!("GET {path} finds no route: {other:?}"),
        };
        let request = RouteRequest {
            matched,
            method: "GET".to_string(),
            url: format!("https://app.test{path}"),
            headers: Vec::new(),
            caller: None,
            client: None,
            body: None,
            request_id: "request-1".to_string(),
            session_slot: None,
        };
        let limits = RouteLimits {
            call: Duration::from_secs(10),
            call_wall: Duration::from_secs(30),
            stream_call: Duration::from_secs(10),
            wait: Duration::ZERO,
        };
        let Ok(answer) = tokio::time::timeout(HANG_GUARD, self.pool.route(request, limits)).await else {
            panic!("the route did not answer in {HANG_GUARD:?}")
        };
        let body = match answer {
            RouteResponse::Head { status: 200, body, .. } => read_all(body).await,
            RouteResponse::Head { status, .. } => panic!("the route answered {status}"),
            RouteResponse::Error { status, code, message, .. } => panic!("an error answer: {status} {code}: {message}"),
        };
        serde_json::from_slice(&body).unwrap()
    }
}

/// The whole body of an answer of a route.
async fn read_all(body: RouteResponseBody) -> Vec<u8> {
    match body {
        RouteResponseBody::Empty => Vec::new(),
        RouteResponseBody::Bytes(bytes) => bytes.to_vec(),
        RouteResponseBody::Stream(mut chunks) => {
            let mut all = Vec::new();
            loop {
                match tokio::time::timeout(HANG_GUARD, chunks.recv()).await {
                    Ok(Some(Ok(chunk))) => all.extend_from_slice(&chunk),
                    Ok(Some(Err(error))) => panic!("the body was cut: {error}"),
                    Ok(None) => return all,
                    Err(_) => panic!("the body did not go on in {HANG_GUARD:?}"),
                }
            }
        }
    }
}

/// The call of each function with the input `[1, 2, 3]` (`code` of a job: `return` the four answers).
const FOUR_CALLS: &str = r"
const input = new Uint8Array([1, 2, 3])
const all = async () => {
    const file = await convert.file(input, { from: 'docx', to: 'pdf' })
    const read = await convert.read(input.buffer, { format: 'docx' })
    const write = await convert.write({ blocks: [1, 'two', null, { deep: true }] }, { format: 'xlsx' })
    const text = await convert.text(new DataView(input.buffer), { format: 'html' })
    return {
        file: [file.bytes instanceof Uint8Array, Array.from(file.bytes), file.warnings],
        read,
        write: [write.bytes instanceof Uint8Array, Array.from(write.bytes), write.warnings],
        text,
    }
}
";

/// J1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_function_reaches_the_service() {
    let server = server(&format!("{FOUR_CALLS}\njobs.define('j', all)\n"));
    let warning = json!([{ "target": "omnidoc_xlsx", "message": "a merged cell is not kept" }]);
    assert_eq!(
        server.json("j", "{}").await,
        json!({
            "file": [true, b"%PDF-out".to_vec(), warning],
            "read": { "model": { "blocks": [1, "two"] }, "warnings": warning },
            "write": [true, [0, 255, 7], []],
            "text": { "text": "Hello", "warnings": [] },
        })
    );
    let input = vec![1, 2, 3];
    assert_eq!(
        server.convert.recorded(),
        vec![
            ConvertCall::File { from: "docx".to_string(), to: "pdf".to_string(), bytes: input.clone(), store: None },
            ConvertCall::Read { format: "docx".to_string(), bytes: input.clone() },
            ConvertCall::Write {
                format: "xlsx".to_string(),
                model: r#"{"blocks":[1,"two",null,{"deep":true}]}"#.to_string(),
                source: None
            },
            ConvertCall::Text { format: "html".to_string(), bytes: input },
        ]
    );
}

/// J2.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_in_a_hook_and_a_transaction() {
    let server = server(
        r"
        const input = new Uint8Array([1])
        const calls = [
            () => convert.file(input, { from: 'docx', to: 'pdf' }),
            () => convert.read(input, { format: 'docx' }),
            () => convert.write({}, { format: 'docx' }),
            () => convert.text(input, { format: 'docx' }),
        ]
        const code = async (run) => { try { await run(); return 'worked' } catch (error) { return `${error.code}:${error.message}` } }
        const each = async (wrap) => { const out = []; for (const call of calls) out.push(await code(() => wrap(call))); return out }
        hooks.before('notes/notes', 'create', async () => {
            throw reject('seen', JSON.stringify(await each((call) => call())))
        })
        jobs.define('tx', async () => each((call) => db.transaction(async () => call())))
        jobs.define('hook', async () => {
            try { await db.create('notes/notes', {}); return 'created' } catch (error) { return JSON.parse(error.message) }
        })
        routes.get('/twin', async () => Response.json(await each((call) => call())), { public: true })
        ",
    );
    let names = ["convert.file", "convert.read", "convert.write", "convert.text"];
    let refused = |why: &str| -> Value {
        json!(names.iter().map(|name| format!("unavailable_here:{name} does not work here: {why}")).collect::<Vec<_>>())
    };
    assert_eq!(server.json("tx", "{}").await, refused("a transaction is open: the call holds the single writer"));
    assert_eq!(server.json("hook", "{}").await, refused("a guard or a hook holds a write runtime"));
    assert!(server.convert.recorded().is_empty(), "no call reached the service");
    // The twin: the same calls in a route work.
    assert_eq!(server.route_json("/twin").await, json!(["worked", "worked", "worked", "worked"]));
    assert_eq!(server.convert.recorded().len(), 4);

    let timer = TestTimer::held();
    let load = start_pool("await convert.text(new Uint8Array(1), { format: 'docx' })\njobs.define('j', () => 1)\n", &timer);
    let Err(error) = load else { panic!("a module that calls convert.text at its load started") };
    assert!(error.to_string().contains("convert.text does not work here"), "{error}");
    let twin = start_pool("jobs.define('j', () => 1)\n", &timer);
    assert!(twin.is_ok(), "twin: the same module with no call starts");
}

/// J3 (fact B6): the model goes in the text of the request and the source in its one buffer; the output comes back as
/// the buffer of the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_with_a_source_sends_both() {
    let server = server(
        r"
        jobs.define('j', async () => {
            const source = new Uint8Array([9, 8, 7, 6]).subarray(1, 3)
            const kept = await convert.write({ title: 'T', cells: [[1.5, 'x']] }, { format: 'docx', source })
            const none = await convert.write({ title: 'U' }, { format: 'docx' })
            return [Array.from(kept.bytes), Array.from(none.bytes)]
        })
        ",
    );
    assert_eq!(server.json("j", "{}").await, json!([[0, 255, 7], [0, 255, 7]]));
    assert_eq!(
        server.convert.recorded(),
        vec![
            ConvertCall::Write {
                format: "docx".to_string(),
                model: r#"{"title":"T","cells":[[1.5,"x"]]}"#.to_string(),
                source: Some(vec![8, 7])
            },
            ConvertCall::Write { format: "docx".to_string(), model: r#"{"title":"U"}"#.to_string(), source: None },
        ]
    );
}

/// J4.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_service_error_keeps_its_code() {
    let server = server(
        r"
        jobs.define('j', async () => {
            try { await convert.file(new Uint8Array(2), { from: 'docx', to: 'pdf' }); return 'worked' } catch (error) {
                return [error.name, error.code, error.message]
            }
        })
        ",
    );
    let failures: [(&'static str, &str); 3] =
        [("unsupported_format", UNSUPPORTED_MESSAGE), ("server_busy", "the server is busy"), ("convert_failed", "the conversion failed")];
    for (code, message) in failures {
        server.convert.queue(Err((code, message.to_string())));
        assert_eq!(server.json("j", "{}").await, json!(["FerrobaseError", code, message]));
    }
    assert_eq!(server.convert.recorded().len(), 3, "each request reached the service");
    // The twin: with no queued failure the same job works.
    assert_eq!(server.json("j", "{}").await, json!("worked"));
}

/// J5.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_service_is_unavailable_here() {
    let code = r"
        const input = new Uint8Array([1])
        const code = async (run) => { try { await run(); return 'worked' } catch (error) { return `${error.code}:${error.message}` } }
        jobs.define('j', async () => [
            await code(() => convert.file(input, { from: 'docx', to: 'pdf' })),
            await code(() => convert.read(input, { format: 'docx' })),
            await code(() => convert.write({}, { format: 'docx' })),
            await code(() => convert.text(input, { format: 'docx' })),
        ])
    ";
    let server = server_with(code, false);
    assert_eq!(server.json("j", "{}").await, json!(vec!["unavailable_here:convert needs a server"; 4]));
    // The twin: the same code on a pool with the service works.
    assert_eq!(server_with(code, true).json("j", "{}").await, json!(vec!["worked"; 4]));
}

/// J6: Rust checks the format names and the fields again, on a request that the JS half did not make; and a format
/// name that the JS half passes (a string) is refused by Rust with the fixed message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_format_name_is_refused_in_rust() {
    let server = server(
        r"
        const raw = async (fields) => {
            // `op` is the first key: Rust tells a side request by the prefix of its text.
            const answer = JSON.parse(await __test.request(JSON.stringify({ op: fields.op, h: 1, ...fields })))
            return answer.error === undefined ? 'answered' : `${answer.error.code}:${answer.error.message}`
        }
        jobs.define('raw', async ({ payload }) => {
            const out = []
            for (const fields of payload) out.push(await raw(fields))
            return out
        })
        jobs.define('api', async () => {
            try { await convert.text(new Uint8Array(1), { format: '../etc' }); return 'worked' } catch (error) { return `${error.code}:${error.message}` }
        })
        ",
    );
    let file = |from: &str| json!({ "op": "convert.file", "from": from, "to": "pdf" });
    let bad_names = [
        file("DOCX"),
        file(""),
        file(&"x".repeat(17)),
        file("pd f"),
        file("pdf1"),
        file("d\u{f6}cx"),
        json!({ "op": "convert.file", "from": "docx", "to": "p.df" }),
        json!({ "op": "convert.read", "format": "Docx" }),
        json!({ "op": "convert.write", "format": "x/y", "model": "{}", "source": false }),
        json!({ "op": "convert.text", "format": "-" }),
    ];
    let unsupported = format!("unsupported_format:{UNSUPPORTED_MESSAGE}");
    assert_eq!(server.json("raw", &json!(bad_names).to_string()).await, json!(vec![unsupported.as_str(); bad_names.len()]));
    let bad_fields = [
        json!({ "op": "convert.file", "from": 5, "to": "pdf" }),
        json!({ "op": "convert.file", "to": "pdf" }),
        json!({ "op": "convert.read" }),
        json!({ "op": "convert.write", "format": "docx", "source": false }),
        json!({ "op": "convert.write", "format": "docx", "model": "{", "source": false }),
        json!({ "op": "convert.write", "format": "docx", "model": "{}" }),
        json!({ "op": "convert.write", "format": "docx", "model": "{}", "source": "yes" }),
        json!({ "op": "convert.text", "format": ["docx"] }),
    ];
    let answers = server.json("raw", &json!(bad_fields).to_string()).await;
    let answers = answers.as_array().unwrap();
    assert_eq!(answers.len(), bad_fields.len());
    for (fields, answer) in bad_fields.iter().zip(answers) {
        assert!(answer.as_str().unwrap().starts_with("invalid_request:"), "{fields}: {answer}");
    }
    assert_eq!(server.json("api", "{}").await, json!(unsupported));
    assert!(server.convert.recorded().is_empty(), "Rust refused each one");
    // The twins: the same raw requests with good names and fields reach the service.
    let good = [
        file("docx"),
        json!({ "op": "convert.read", "format": "xlsx" }),
        json!({ "op": "convert.write", "format": "docx", "model": "{\"a\":[1]}", "source": false }),
        json!({ "op": "convert.text", "format": "abcdefghijklmnop" }),
    ];
    assert_eq!(server.json("raw", &json!(good).to_string()).await, json!(vec!["answered"; good.len()]));
    assert_eq!(
        server.convert.recorded(),
        vec![
            ConvertCall::File { from: "docx".to_string(), to: "pdf".to_string(), bytes: Vec::new(), store: None },
            ConvertCall::Read { format: "xlsx".to_string(), bytes: Vec::new() },
            ConvertCall::Write { format: "docx".to_string(), model: r#"{"a":[1]}"#.to_string(), source: None },
            ConvertCall::Text { format: "abcdefghijklmnop".to_string(), bytes: Vec::new() },
        ]
    );
}

/// The JS half: a wrong type is a `TypeError`, an option that the API does not have and a model that is not JSON are
/// `invalid_request`, and no app code runs while the model is copied.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_js_half_checks_the_types_and_the_model() {
    let server = server(
        r"
        const input = new Uint8Array(1)
        const attempt = async (run) => { try { await run(); return 'worked' } catch (error) { return `${error.name}:${error.code}` } }
        const deep = (levels) => { let value = 1; for (let i = 0; i < levels; i++) value = [value]; return value }
        jobs.define('types', async () => [
            await attempt(() => convert.file('text', { from: 'docx', to: 'pdf' })),
            await attempt(() => convert.file(input, { from: 'docx' })),
            await attempt(() => convert.file(input, { from: 'docx', to: 7 })),
            await attempt(() => convert.file(input, null)),
            await attempt(() => convert.read(input, { get format() { return 'docx' } })),
            await attempt(() => convert.text(input, { format: '\ud800' })),
            await attempt(() => convert.write({}, { format: 'docx', source: 'bytes' })),
        ])
        jobs.define('options', async () => [
            await attempt(() => convert.file(input, { from: 'docx', to: 'pdf', timeoutMs: 1 })),
            await attempt(() => convert.read(input, { format: 'docx', source: input })),
        ])
        jobs.define('model', async () => {
            let ran = 0
            const cycle = {}
            cycle.self = cycle
            const out = [
                await attempt(() => convert.write(undefined, { format: 'docx' })),
                await attempt(() => convert.write({ f() {} }, { format: 'docx' })),
                await attempt(() => convert.write(cycle, { format: 'docx' })),
                await attempt(() => convert.write(deep(513), { format: 'docx' })),
                await attempt(() => convert.write({ get x() { ran += 1; return 1 } }, { format: 'docx' })),
                await attempt(() => convert.write({ n: NaN }, { format: 'docx' })),
                await attempt(() => convert.write({ d: new Date(0) }, { format: 'docx' })),
                await attempt(() => convert.write([, 1], { format: 'docx' })),
            ]
            return [out, ran]
        })
        // The refusal of the JS half itself (the Rust half has its own text).
        jobs.define('deep', async () => {
            try {
                await convert.write(deep(513), { format: 'docx' })
                return 'worked'
            } catch (error) {
                return `${error.code}:${error.message}`
            }
        })
        jobs.define('twin', async () => [
            await attempt(() => convert.write(deep(512), { format: 'docx' })),
            await attempt(() => convert.write({ list: [1, 'a', null, true] }, { format: 'docx', source: input.buffer })),
        ])
        // The limit of a convert model (512) is not the general limit of the runtime: a value of a record at 101
        // levels is still refused.
        jobs.define('general', async () => {
            try {
                await db.create('notes/notes', { data: deep(101) })
                return 'worked'
            } catch (error) {
                return `${error.code}:${error.message}`
            }
        })
        ",
    );
    assert_eq!(server.json("types", "{}").await, json!(vec!["TypeError:undefined"; 7]));
    let refused = "FerrobaseError:invalid_request";
    assert_eq!(server.json("options", "{}").await, json!(vec![refused; 2]));
    assert_eq!(server.json("model", "{}").await, json!([vec![refused; 8], 0]));
    let deep = server.json("deep", "{}").await;
    assert_eq!(deep, json!("invalid_request:the model is nested deeper than 512 levels, or has a cycle"));
    assert!(server.convert.recorded().is_empty(), "a refused call reached no service");
    assert_eq!(server.json("twin", "{}").await, json!(["worked", "worked"]));
    let recorded = server.convert.recorded();
    assert_eq!(recorded.len(), 2);
    assert!(
        matches!(&recorded[0], ConvertCall::Write { model, .. } if depth(model) == 512),
        "the model at the limit reached the service whole"
    );
    let general = server.json("general", "{}").await;
    let general = general.as_str().unwrap_or_default();
    assert!(general.starts_with("invalid_row:") && general.contains("nested deeper than 64 levels"), "the general limit: {general}");
}

/// The nesting depth of the JSON text `text`. The parse has no recursion limit: the model nests deeper than 128 levels.
fn depth(text: &str) -> usize {
    let mut deserializer = serde_json::Deserializer::from_str(text);
    deserializer.disable_recursion_limit();
    let value = <Value as serde::Deserialize>::deserialize(&mut deserializer).expect("the model is JSON");
    value_depth(&value)
}

/// The nesting depth of a JSON value: a scalar is 0, and each array or object adds 1.
fn value_depth(value: &Value) -> usize {
    let inner = match value {
        Value::Array(items) => items.iter().map(value_depth).max(),
        Value::Object(map) => map.values().map(value_depth).max(),
        _ => return 0,
    };
    1 + inner.unwrap_or(0)
}

/// A call has as many conversions in flight as it has fetches (8): the ninth is `limit_exceeded` and never reaches the
/// service.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conversions_in_flight_are_capped_in_one_call() {
    let server = server(
        r"
        const input = new Uint8Array([1])
        const options = { from: 'docx', to: 'pdf' }
        jobs.define('j', async () => {
            const held = []
            for (let i = 0; i < 8; i++) held.push(convert.file(input, options))
            let code
            try { await convert.text(input, { format: 'docx' }); code = 'worked' } catch (error) { code = `${error.code}` }
            // The call stays open until the held calls end: the end of a call drops the requests that did not start.
            await Promise.all(held)
            return code
        })
        jobs.define('twin', async () => { await convert.file(input, options); return 'worked' })
        ",
    );
    server.convert.hold();
    let released = async {
        server.convert.arrived(8).await;
        assert_eq!(server.convert.recorded().len(), 8, "the eight held calls reached the service");
        server.convert.release();
    };
    let (answer, ()) = tokio::join!(server.json("j", "{}"), released);
    assert_eq!(answer, json!("limit_exceeded"));
    let recorded = server.convert.recorded();
    assert_eq!(recorded.len(), 8, "the ninth never reached the service");
    assert!(recorded.iter().all(|call| matches!(call, ConvertCall::File { .. })), "{recorded:?}");
    // The twin: with nothing held, the permits of the ended call are free and a conversion works.
    assert_eq!(server.json("twin", "{}").await, json!("worked"));
}

/// Attaches a files service with the upload limit `limit` to the pool of `server`.
fn attach_files(server: &Server, limit: u64, slots: usize) -> Arc<Files> {
    let limits = FileLimits { max_upload_bytes: limit, url_life: Duration::from_secs(3600), unattached: Duration::from_secs(86_400) };
    let root = server.dir.path().join("files");
    let opened = Files::open(&root, server.db.clone(), Arc::new(TestKey), limits, "https://a.example".to_string()).unwrap();
    let files = Arc::new(opened.with_upload_slots(slots));
    server.pool.attach_files(files.clone());
    files
}

/// G140: with `store`, the output is a file of the files service and the answer holds no bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn convert_file_with_store_gives_a_file() {
    let server = server(
        r"
        const input = new Uint8Array([1, 2, 3])
        const stored = async (store) => {
            const answer = await convert.file(input, { from: 'docx', to: 'pdf', store })
            const { body } = await files.get(answer.file.id)
            const bytes = [...new Uint8Array(await new Response(body).arrayBuffer())]
            return { keys: Object.keys(answer).sort(), name: answer.file.name, size: answer.file.size, warnings: answer.warnings, bytes }
        }
        jobs.define('j', async () => ({
            named: await stored({ name: 'out.pdf' }),
            unnamed: await stored({}),
            plain: [...(await convert.file(input, { from: 'docx', to: 'pdf' })).bytes],
        }))
        ",
    );
    attach_files(&server, 1024, 64);
    let answer = server.json("j", "{}").await;
    let warnings = json!([{ "target": "omnidoc_xlsx", "message": "a merged cell is not kept" }]);
    let expected =
        |name: &str| json!({ "keys": ["file", "warnings"], "name": name, "size": 8, "warnings": warnings, "bytes": b"%PDF-out".to_vec() });
    assert_eq!(answer, json!({ "named": expected("out.pdf"), "unnamed": expected("file"), "plain": b"%PDF-out".to_vec() }));
    // The service gets the same conversion with and without `store`.
    let call = ConvertCall::File { from: "docx".to_string(), to: "pdf".to_string(), bytes: vec![1, 2, 3], store: None };
    assert_eq!(server.convert.recorded(), vec![call; 3]);
}

/// G140: a stored output is not in the memory of the call. An output over the call memory is stored, and the same output
/// as bytes ends the call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_output_does_not_count_against_the_call_memory() {
    let server = server(
        r"
        const input = new Uint8Array([1])
        jobs.define('stored', async () => (await convert.file(input, { from: 'docx', to: 'pdf', store: {} })).file.size)
        jobs.define('plain', async () => (await convert.file(input, { from: 'docx', to: 'pdf' })).bytes.length)
        ",
    );
    attach_files(&server, 64 * 1024 * 1024, 64);
    let size = support::CALL_MEMORY + 1024 * 1024;
    for _ in 0..2 {
        server.convert.queue(Ok(ConvertReply { bytes: Some(vec![7; size]), ..ConvertReply::default() }));
    }
    assert_eq!(server.json("stored", "{}").await, json!(size));
    let plain = tokio::time::timeout(HANG_GUARD, server.pool.run_for_tests("plain", "{}")).await;
    let Ok(Err(error)) = plain else { panic!("the twin ends its call: {plain:?}") };
    assert!(format!("{error:?}").contains("OutOfMemory"), "{error:?}");
}

/// G140: `store` writes as `files.put` does: the same upload limit and upload slots, a checked name and no new path. A
/// server with no files service converts nothing for `store`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_that_the_files_service_refuses_is_refused() {
    let code = r"
        const input = new Uint8Array([1])
        const attempt = async (store) => {
            try { await convert.file(input, { from: 'docx', to: 'pdf', store }); return 'worked' } catch (error) { return `${error.name}:${error.code ?? error.message}` }
        }
        jobs.define('j', ({ payload }) => attempt(payload.store))
        jobs.define('types', async () => [
            await attempt(true),
            await attempt({ name: 1 }),
            await attempt({ type: 'text/plain' }),
        ])
    ";
    let payload = r#"{"store":{}}"#;
    let none = server_with(code, true);
    assert_eq!(none.json("j", payload).await, json!("FerrobaseError:unavailable_here"));
    assert!(none.convert.recorded().is_empty(), "nothing is converted with no files service");

    let small = server(code);
    attach_files(&small, 4, 64);
    assert_eq!(small.json("j", payload).await, json!("FerrobaseError:too_large"));
    assert_eq!(
        small.json("types", "{}").await,
        json!([
            "TypeError:convert.file: store must be an object",
            "TypeError:convert.file: name must be a string",
            "FerrobaseError:invalid_request"
        ])
    );

    let busy = server(code);
    attach_files(&busy, 1024, 0);
    assert_eq!(busy.json("j", payload).await, json!("FerrobaseError:limit_exceeded"));
}

/// A job and a route that each convert one text.
const ONE_TEXT: &str = r"
const one = async () => (await convert.text(new Uint8Array([1]), { format: 'html' })).text
jobs.define('j', one)
routes.get('/one', async () => Response.json(await one()), { public: true })
";

/// G222 (ruling 27 of lane mail-gaps): a conversion waits for a place at most the rest of its call less
/// `CONVERT_BUSY_MARGIN`. The timer is held, so the rest is the whole wall limit of the call: of the job (after the rearm
/// at its start) and of the route. A rest at the margin gives no wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conversion_waits_at_most_the_rest_of_the_call() {
    let job = server_of(ONE_TEXT, true, PoolSettings { call_wall_limit: Some(Duration::from_secs(20)), ..settings() });
    assert_eq!(job.json("j", "{}").await, json!("Hello"));
    assert_eq!(job.convert.waits(), vec![Duration::from_secs(19)], "a job: 20 s less the margin");

    // The twin of a route: `route_json` gives the route a wall limit of 30 s.
    let route = server(ONE_TEXT);
    assert_eq!(route.route_json("/one").await, json!("Hello"));
    assert_eq!(route.convert.waits(), vec![Duration::from_secs(29)], "a route: 30 s less the margin");

    // The twin at the margin: no time is left to wait.
    let at_margin = server_of(ONE_TEXT, true, PoolSettings { call_wall_limit: Some(Duration::from_millis(1000)), ..settings() });
    assert_eq!(at_margin.json("j", "{}").await, json!("Hello"));
    assert_eq!(at_margin.convert.waits(), vec![Duration::ZERO], "a rest at the margin waits zero");
}
