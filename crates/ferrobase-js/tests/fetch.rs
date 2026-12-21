//! `fetch` of server code and its egress limits (plan 3b, Task 7; ruling 18).
//!
//! The tests run local HTTP servers (axum on 127.0.0.1, one for each test) and never reach the internet. Most open
//! `127.0.0.1/32` for the fetch; the tests of a refusal use the default settings. Test rules: no sleep, no assertion on
//! elapsed time; a test waits on a result, on a gate, or on what a test server recorded; `HANG_GUARD` is a failure path
//! only. A test of a refusal also looks at a listener that the fetch must not reach: an accept that is still queued is
//! found by a non-blocking `accept` after the fetch ended.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

#[path = "../../ferrobase-data/tests/support/mod.rs"]
#[allow(dead_code, reason = "this binary uses the DDL of the support module of the data core")]
mod data_support;

#[path = "../../ferrobase-data/tests/support/events.rs"]
#[allow(dead_code, reason = "this binary uses a part of the log capture of the data core")]
mod events;

use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, Request, Response};
use ferrobase_data::{
    Authority, CollectionName, Database, Durability, Grants, Op, Options, Origin, PackageGrants, PackageName, Schema, ServerCode, Value,
    test_id,
};
use ferrobase_js::{Bundle, CallError, EgressSettings, Pool, PoolSettings};
use support::{CALL_MEMORY, HANG_GUARD, TestTimer, bundle, in_child, tokio_runtime, within_guard};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { hooks, jobs, db } from 'ferrobase:server'
const attempt = async (work) => {
    try {
        return { ok: await work() }
    } catch (error) {
        return { error: `${error && error.name}: ${error && error.message}` }
    }
}
const failed = async (work) => {
    try {
        await work()
        return 'no error'
    } catch (error) {
        return { name: error && error.name, code: error && error.code, cause: error && error.cause && error.cause.code, message: error && error.message }
    }
}
";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

// ---------------------------------------------------------------------------------------------------------------------
// The server of server code: a database and a pool, as in the other tests of the web globals.

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    timer: Arc<TestTimer>,
}

fn server(body: &str, egress: EgressSettings) -> Server {
    server_of(bundle(&format!("{PRELUDE}{body}")), egress)
}

/// The bundle of `body` whose package `notes` has the grants `grants`.
fn granted(body: &str, grants: Grants) -> Bundle {
    let notes = PackageName::parse("notes").unwrap();
    Bundle { grants: PackageGrants::new([(notes, grants)].into()), ..bundle(&format!("{PRELUDE}{body}")) }
}

fn server_of(bundle: Bundle, egress: EgressSettings) -> Server {
    events::start();
    let timer = TestTimer::held();
    let settings = PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: 4 * CALL_MEMORY,
        after_calls: 4,
        egress,
        ..PoolSettings::default()
    };
    let pool = match Pool::start_with_timer(bundle, Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = tempfile::tempdir().unwrap();
    let options = Options {
        durability: Durability::Off,
        on_commit: Box::new(pool.after_listener()),
        hook_timer: timer.clone(),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    Server { _dir: dir, db, pool, timer }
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

    /// A write of one note, as a client makes it, through the guards and the hooks.
    fn write_note(&self, id: &str) -> Result<ferrobase_data::Written, ferrobase_data::WriteError> {
        let user = ferrobase_data::test_user(test_id("alice"), "member");
        let row = [
            ("id".to_string(), Value::Text(test_id(id))),
            ("owner".to_string(), Value::Text(test_id("alice"))),
            ("private".to_string(), Value::Bool(false)),
        ]
        .into();
        let ops = vec![Op::Insert { collection: CollectionName::parse("notes/notes").unwrap(), row }];
        let mut session = self.pool.session(&ops).map_err(|_| ferrobase_data::WriteError::Busy)?;
        if let Some(session) = session.as_mut() {
            let old = vec![None];
            self.pool.guard(session.as_mut(), &user, "fetch-test", &ops, &old)?;
        }
        let origin = Origin { request_id: "fetch-test".to_string(), caller: Some(user.clone()), depth: 0, chain: Vec::new(), mark: None };
        self.db.write_keyed_with(&Authority::User(user), origin, None, ops, session)
    }
}

fn result(job: &Receiver<Result<String, CallError>>, what: &str) -> serde_json::Value {
    match within_guard(job, what) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| panic!("the result {text} is not JSON: {error}")),
        Err(error) => panic!("{what} failed: {error:?}"),
    }
}

/// The settings of a test that fetches from a local server: only `127.0.0.1` is open.
fn loopback() -> EgressSettings {
    EgressSettings { allow: vec!["127.0.0.1/32".parse().unwrap()], ..EgressSettings::default() }
}

/// `template` with each `$NAME` of `ports` replaced by its port.
fn code(template: &str, ports: &[(&str, u16)]) -> String {
    ports.iter().fold(template.to_string(), |text, (name, port)| text.replace(name, &port.to_string()))
}

// ---------------------------------------------------------------------------------------------------------------------
// The local HTTP server of the tests, and what it saw.

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }
}

#[derive(Default)]
struct Data {
    seen: Vec<Seen>,
    holding: usize,
    max_holding: usize,
    closed: usize,
    uploads: Vec<String>,
}

struct Site {
    data: Mutex<Data>,
    changed: Condvar,
    /// The requests of `/hold` wait for a permit of this gate.
    gate: tokio::sync::Semaphore,
}

impl Site {
    fn update(&self, change: impl FnOnce(&mut Data)) {
        change(&mut self.data.lock().unwrap());
        self.changed.notify_all();
    }

    /// Blocks until `done` is true for the data; a wait past `HANG_GUARD` fails the test.
    fn wait_for<T>(&self, what: &str, done: impl Fn(&Data) -> Option<T>) -> T {
        let data = self.data.lock().unwrap();
        let (data, timeout) = self.changed.wait_timeout_while(data, HANG_GUARD, |data| done(data).is_none()).unwrap();
        assert!(!timeout.timed_out(), "{what} did not happen in {HANG_GUARD:?}; the server saw {:?}", data.seen);
        done(&data).unwrap()
    }

    fn seen(&self) -> Vec<Seen> {
        self.data.lock().unwrap().seen.clone()
    }

    fn requests_for(&self, path: &str) -> Vec<Seen> {
        self.seen().into_iter().filter(|seen| seen.target.split('?').next() == Some(path)).collect()
    }

    fn open_gate(&self, count: usize) {
        self.gate.add_permits(count);
    }
}

/// Counts a closed connection: it is dropped with the handler or the body stream of a request that the client cut.
struct Closes(Arc<Site>);

impl Drop for Closes {
    fn drop(&mut self) {
        self.0.update(|data| data.closed += 1);
    }
}

/// Records an upload that ended: complete, or cut (also when the handler is dropped before it knows).
struct Upload {
    site: Arc<Site>,
    done: Option<String>,
}

impl Drop for Upload {
    fn drop(&mut self) {
        let outcome = self.done.take().unwrap_or_else(|| "cut".to_string());
        self.site.update(|data| data.uploads.push(outcome));
    }
}

fn reply(status: u16) -> axum::http::response::Builder {
    Response::builder().status(status)
}

fn text(status: u16, body: &'static str) -> Response<Body> {
    reply(status).body(Body::from(body)).unwrap()
}

async fn handle(State(site): State<Arc<Site>>, request: Request<Body>) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let target = parts.uri.path_and_query().map_or_else(|| parts.uri.path().to_string(), ToString::to_string);
    let headers = parts
        .headers
        .iter()
        .map(|(name, value)| (name.as_str().to_string(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
        .collect();
    site.update(|data| data.seen.push(Seen { method: parts.method.to_string(), target, headers }));
    let path = parts.uri.path().to_string();
    let query: Vec<(String, String)> = url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes()).into_owned().collect();
    let parts_of_path: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match parts_of_path.as_slice() {
        ["hello"] => reply(200).header("x-test", "yes").body(Body::from("hello")).unwrap(),
        ["echo"] => {
            let content_type = parts.headers.get("content-type").cloned().unwrap_or(HeaderValue::from_static(""));
            let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap_or_default();
            reply(200)
                .header("x-method", parts.method.as_str())
                .header("x-seen-content-type", content_type)
                .body(Body::from(bytes))
                .unwrap()
        }
        ["redirect", status] => {
            let to = query.iter().find(|(key, _)| key == "to").map(|(_, value)| value.clone()).unwrap_or_default();
            // The upload ends before the redirect goes out: an answer that comes while the client still sends the body can
            // end the connection under the request, which then fails with a network error instead of the redirect.
            let _ = axum::body::to_bytes(body, usize::MAX).await;
            reply(status.parse().unwrap_or(302)).header("location", to).body(Body::empty()).unwrap()
        }
        ["chain", left] => match left.parse::<u32>().unwrap_or(0) {
            0 => text(200, "end"),
            left => reply(302).header("location", format!("/chain/{}", left - 1)).body(Body::empty()).unwrap(),
        },
        ["hold"] => {
            site.update(|data| {
                data.holding += 1;
                data.max_holding = data.max_holding.max(data.holding);
            });
            if let Ok(permit) = site.gate.acquire().await {
                permit.forget();
            }
            site.update(|data| data.holding -= 1);
            text(200, "held")
        }
        ["hang"] => {
            let _closes = Closes(site.clone());
            std::future::pending::<()>().await;
            text(200, "never")
        }
        ["stall"] => {
            // The headers and one chunk, then nothing: the answer body stalls until the client goes away.
            let closes = Closes(site.clone());
            let stream = futures_util::stream::unfold((true, closes), |(first, closes)| async move {
                if first {
                    Some((Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"first")), (false, closes)))
                } else {
                    std::future::pending::<Option<(Result<bytes::Bytes, std::io::Error>, (bool, Closes))>>().await
                }
            });
            Response::builder().status(200).body(Body::from_stream(stream)).unwrap()
        }
        ["big", mebibytes] => {
            let chunks = mebibytes.parse::<usize>().unwrap_or(1) * 16;
            let stream =
                futures_util::stream::iter((0..chunks).map(|_| Ok::<_, std::io::Error>(bytes::Bytes::from(vec![7_u8; 64 * 1024]))));
            Response::builder().status(200).body(Body::from_stream(stream)).unwrap()
        }
        ["upload"] => {
            let mut upload = Upload { site: site.clone(), done: None };
            if let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await {
                upload.done = Some(format!("complete:{}", bytes.len()));
            }
            text(200, "got")
        }
        _ => text(404, "no"),
    }
}

/// A local server on 127.0.0.1 with a free port, on `runtime`.
fn serve(runtime: &tokio::runtime::Runtime) -> (u16, Arc<Site>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let site = Arc::new(Site { data: Mutex::new(Data::default()), changed: Condvar::new(), gate: tokio::sync::Semaphore::new(0) });
    let app = Router::new().fallback(handle).with_state(site.clone());
    let _entered = runtime.enter();
    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
    ferrobase_log::spawn_on(runtime.handle(), async move {
        let _ = axum::serve(listener, app).await;
    });
    (port, site)
}

/// A listener that nobody serves. `connections` counts the connections that are queued at it.
struct Watch(TcpListener);

impl Watch {
    fn on(address: &str) -> (Watch, u16) {
        let listener = TcpListener::bind(address).unwrap_or_else(|error| panic!("no listener on {address}: {error}"));
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        (Watch(listener), port)
    }

    fn connections(&self) -> usize {
        let mut count = 0;
        while self.0.accept().is_ok() {
            count += 1;
        }
        count
    }
}

fn json_of(value: &serde_json::Value, key: &str) -> serde_json::Value {
    value[key].clone()
}

// ---------------------------------------------------------------------------------------------------------------------
// W2: a fetch gives status, headers and body.

#[test]
fn a_fetch_gets_status_headers_and_body() {
    let runtime = tokio_runtime();
    let (port, site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('w2', () => attempt(async () => {
    const res = await fetch('http://127.0.0.1:$PORT/hello')
    const text = await res.text()
    const post = await fetch('http://127.0.0.1:$PORT/echo', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ a: [1, 2] }) })
    const bytes = await fetch(new Request('http://127.0.0.1:$PORT/echo', { method: 'PUT', body: new Uint8Array([1, 2, 3]) }))
    return {
        status: res.status, ok: res.ok, header: res.headers.get('x-test'), text, url: res.url, redirected: res.redirected, type: res.type,
        bodyUsed: res.bodyUsed, immutable: await failed(async () => res.headers.set('x', 'y')),
        postMethod: post.headers.get('x-method'), postType: post.headers.get('x-seen-content-type'), echoed: await post.json(),
        putMethod: bytes.headers.get('x-method'), putBytes: Array.from(await bytes.bytes()),
    }
}))",
            &[("$PORT", port)],
        ),
        loopback(),
    );
    let got = result(&server.job(&runtime, "w2"), "w2");
    let ok = &got["ok"];
    assert_eq!(ok["status"], 200, "{got}");
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["header"], "yes");
    assert_eq!(ok["text"], "hello");
    assert_eq!(ok["url"], format!("http://127.0.0.1:{port}/hello"));
    assert_eq!((json_of(ok, "redirected"), json_of(ok, "type")), (false.into(), "basic".into()));
    assert_eq!(ok["immutable"]["name"], "TypeError");
    assert_eq!((json_of(ok, "postMethod"), json_of(ok, "postType")), ("POST".into(), "application/json".into()));
    assert_eq!(ok["echoed"], serde_json::json!({ "a": [1, 2] }));
    assert_eq!((json_of(ok, "putMethod"), json_of(ok, "putBytes")), ("PUT".into(), serde_json::json!([1, 2, 3])));
    let hello = site.requests_for("/hello");
    assert_eq!(hello[0].header("user-agent"), Some("ferrobase"), "the default User-Agent");
    assert_eq!(hello[0].header("host"), Some(format!("127.0.0.1:{port}").as_str()));
}

// ---------------------------------------------------------------------------------------------------------------------
// W3, W4, W5, W13: the refusals.

#[test]
fn a_fetch_to_a_host_whose_address_is_private_is_refused_and_no_connection_is_made() {
    let runtime = tokio_runtime();
    let (watch, port) = Watch::on("127.0.0.1:0");
    let hosts = vec![("inside.example".to_string(), IpAddr::V4(Ipv4Addr::LOCALHOST))];
    let closed = server(
        &code("jobs.define('w3', () => failed(() => fetch('http://inside.example:$PORT/')))", &[("$PORT", port)]),
        EgressSettings { hosts: hosts.clone(), ..EgressSettings::default() },
    );
    let got = result(&closed.job(&runtime, "w3"), "w3");
    assert_eq!((got["name"].as_str(), got["cause"].as_str()), (Some("TypeError"), Some("egress_refused")), "{got}");
    let message = got["message"].as_str().unwrap();
    assert!(message.contains("inside.example") && !message.contains("127.0.0.1"), "the message names the host, not the address: {message}");
    assert_eq!(watch.connections(), 0, "a refused host gets no connection");
    // The twin: the range is open, the same fetch connects one time.
    let (site_port, site) = serve(&runtime);
    let open = server(
        &code("jobs.define('w3', async () => (await fetch('http://inside.example:$PORT/hello')).status)", &[("$PORT", site_port)]),
        EgressSettings { hosts, ..loopback() },
    );
    assert_eq!(result(&open.job(&runtime, "w3"), "w3 twin"), 200);
    let seen = site.requests_for("/hello");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].header("host"), Some(format!("inside.example:{site_port}").as_str()), "the connection went to the checked address");
}

#[test]
fn an_ip_literal_of_a_private_range_is_refused() {
    let runtime = tokio_runtime();
    let (watch, port) = Watch::on("127.0.0.1:0");
    let urls = [
        format!("http://127.0.0.1:{port}/"),
        format!("http://[::1]:{port}/"),
        format!("http://[::ffff:127.0.0.1]:{port}/"),
        "http://169.254.169.254/".to_string(),
        format!("http://2130706433:{port}/"),
        format!("http://0x7f.1:{port}/"),
        format!("http://0177.0.0.1:{port}/"),
        format!("http://[64:ff9b::7f00:1]:{port}/"),
        format!("http://[2002:7f00:1::1]:{port}/"),
    ];
    let list = serde_json::to_string(&urls).unwrap();
    let server = server(
        &format!(
            "jobs.define('w4', async () => {{
    const out = []
    for (const url of {list}) out.push([url, await failed(() => fetch(url))])
    return out
}})"
        ),
        EgressSettings::default(),
    );
    let got = result(&server.job(&runtime, "w4"), "w4");
    for entry in got.as_array().unwrap() {
        assert_eq!(entry[1]["name"], "TypeError", "{entry}");
        assert_eq!(entry[1]["cause"], "egress_refused", "{entry}");
    }
    assert_eq!(got.as_array().unwrap().len(), urls.len());
    assert_eq!(watch.connections(), 0);
}

#[test]
fn a_redirect_to_a_private_address_is_refused() {
    let runtime = tokio_runtime();
    let (port, site) = serve(&runtime);
    // Only 127.0.0.1 is up on the loopback of macOS, and the IPv6 loopback is a different address: it is refused.
    let (watch, v6_port) = Watch::on("[::1]:0");
    let server = server(
        &code(
            "jobs.define('w5', () => failed(() => fetch('http://127.0.0.1:$PORT/redirect/302?to=' + encodeURIComponent('http://[::1]:$V6/'))))",
            &[("$PORT", port), ("$V6", v6_port)],
        ),
        loopback(),
    );
    let got = result(&server.job(&runtime, "w5"), "w5");
    assert_eq!((got["name"].as_str(), got["cause"].as_str()), (Some("TypeError"), Some("egress_refused")), "{got}");
    assert_eq!(site.requests_for("/redirect/302").len(), 1);
    assert_eq!(watch.connections(), 0, "the redirect target got no connection");
}

#[test]
fn a_proxy_of_the_environment_is_not_used() {
    const NAME: &str = "a_proxy_of_the_environment_is_not_used";
    if in_child(NAME) {
        let runtime = tokio_runtime();
        let hosts = vec![("inside.example".to_string(), IpAddr::V4(Ipv4Addr::LOCALHOST))];
        let server = server(
            "jobs.define('w13', () => failed(() => fetch('http://inside.example/')))",
            EgressSettings { hosts, ..EgressSettings::default() },
        );
        let got = result(&server.job(&runtime, "w13"), "w13");
        println!("CODE {}", got["cause"].as_str().unwrap_or("none"));
        return;
    }
    let (proxy, port) = Watch::on("127.0.0.1:0");
    let address = format!("http://127.0.0.1:{port}");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture", "--test-threads", "1"])
        .env(support::CHILD_CASE, NAME)
        .env("HTTP_PROXY", &address)
        .env("http_proxy", &address)
        .env("HTTPS_PROXY", &address)
        .env("https_proxy", &address)
        .env("ALL_PROXY", &address)
        .env("all_proxy", &address)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.lines().any(|line| line.trim() == "CODE egress_refused"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success());
    assert_eq!(proxy.connections(), 0, "the proxy of the environment got a connection");
}

// ---------------------------------------------------------------------------------------------------------------------
// W6, W14: redirects.

#[test]
fn redirects_follow_at_most_twenty_and_manual_gives_the_3xx() {
    let runtime = tokio_runtime();
    let (port, site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('w6', async () => {
    const twenty = await fetch('http://127.0.0.1:$PORT/chain/20')
    const out = { twenty: [twenty.status, twenty.redirected, twenty.url, await twenty.text()] }
    out.twentyOne = await failed(() => fetch('http://127.0.0.1:$PORT/chain/21'))
    const manual = await fetch('http://127.0.0.1:$PORT/redirect/302?to=/hello', { redirect: 'manual' })
    out.manual = [manual.status, manual.headers.get('location'), manual.redirected]
    out.error = await failed(() => fetch('http://127.0.0.1:$PORT/redirect/302?to=/hello', { redirect: 'error' }))
    out.file = await failed(() => fetch('http://127.0.0.1:$PORT/redirect/302?to=' + encodeURIComponent('file:///etc/passwd')))
    out.data = await failed(() => fetch('http://127.0.0.1:$PORT/redirect/302?to=' + encodeURIComponent('data:text/plain,x')))
    return out
})",
            &[("$PORT", port)],
        ),
        loopback(),
    );
    let got = result(&server.job(&runtime, "w6"), "w6");
    assert_eq!(got["twenty"], serde_json::json!([200, true, format!("http://127.0.0.1:{port}/chain/0"), "end"]), "{got}");
    assert_eq!((got["twentyOne"]["name"].as_str(), got["twentyOne"]["cause"].as_str()), (Some("TypeError"), Some("too_many_redirects")));
    assert_eq!(got["manual"], serde_json::json!([302, "/hello", false]));
    assert_eq!(got["error"]["cause"], "redirect_refused");
    assert_eq!(got["error"]["name"], "TypeError");
    assert_eq!(got["file"]["cause"], "scheme_refused");
    assert_eq!(got["data"]["cause"], "scheme_refused");
    assert_eq!(site.requests_for("/hello").len(), 0, "manual and error mode never follow");
}

#[test]
fn a_redirect_changes_the_method_and_drops_the_body_as_the_standard_says() {
    let runtime = tokio_runtime();
    let (port, site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('w6b', async () => {
    const go = async (status, init) => {
        const res = await fetch('http://127.0.0.1:$PORT/redirect/' + status + '?to=/echo', init)
        return [res.headers.get('x-method'), Array.from(await res.bytes()), res.headers.get('x-seen-content-type')]
    }
    const post = { method: 'POST', headers: { 'content-type': 'text/x' }, body: new Uint8Array([9, 9]) }
    const stream = () => ({ method: 'POST', body: new ReadableStream({ start(c) { c.enqueue(new Uint8Array([1])); c.close() } }) })
    return {
        s303: await go(303, post), s302: await go(302, post), s301: await go(301, post),
        s307: await go(307, post), s308: await go(308, post),
        put302: await go(302, { method: 'PUT', body: new Uint8Array([5]) }),
        stream307: await failed(() => fetch('http://127.0.0.1:$PORT/redirect/307?to=/echo', stream())),
        stream303: await go(303, stream()),
    }
})",
            &[("$PORT", port)],
        ),
        loopback(),
    );
    let got = result(&server.job(&runtime, "w6b"), "w6b");
    // 301, 302 and 303 of a POST become a GET with no body (and no content type); 307 and 308 keep both.
    for key in ["s303", "s302", "s301"] {
        assert_eq!(got[key], serde_json::json!(["GET", [], ""]), "{key}: {got}");
    }
    for key in ["s307", "s308"] {
        assert_eq!(got[key], serde_json::json!(["POST", [9, 9], "text/x"]), "{key}: {got}");
    }
    assert_eq!(got["put302"], serde_json::json!(["PUT", [5], ""]), "a 302 changes only a POST");
    assert_eq!(got["stream307"]["cause"], "body_not_replayable", "{got}");
    assert_eq!(got["stream303"][0], "GET");
    assert!(site.requests_for("/echo").len() >= 7);
}

#[test]
fn a_redirect_to_another_origin_drops_the_credentials() {
    let runtime = tokio_runtime();
    let (port_a, site_a) = serve(&runtime);
    let (port_b, site_b) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('w14', async () => {
    const headers = { authorization: 'Bearer secret', cookie: 'a=b', 'proxy-authorization': 'Basic x', 'x-keep': 'kept' }
    const across = await fetch('http://127.0.0.1:$A/redirect/302?to=' + encodeURIComponent('http://127.0.0.1:$B/hello'), { headers })
    const same = await fetch('http://127.0.0.1:$A/redirect/302?to=' + encodeURIComponent('http://127.0.0.1:$A/hello'), { headers })
    return [across.status, same.status]
})",
            &[("$A", port_a), ("$B", port_b)],
        ),
        loopback(),
    );
    assert_eq!(result(&server.job(&runtime, "w14"), "w14"), serde_json::json!([200, 200]));
    let across = site_b.requests_for("/hello");
    assert_eq!(across.len(), 1);
    for name in ["authorization", "cookie", "proxy-authorization"] {
        assert_eq!(across[0].header(name), None, "{name} must not reach another origin");
    }
    assert_eq!(across[0].header("x-keep"), Some("kept"), "the other headers go on");
    let same = site_a.requests_for("/hello");
    assert_eq!(same.len(), 1);
    assert_eq!(same[0].header("authorization"), Some("Bearer secret"));
    assert_eq!(same[0].header("cookie"), Some("a=b"));
    assert_eq!(same[0].header("proxy-authorization"), None, "a Proxy-* header never leaves");
}

// ---------------------------------------------------------------------------------------------------------------------
// W7, W8: the permits and the abort.

#[test]
fn the_ninth_fetch_of_a_call_is_refused_at_once_and_a_finished_fetch_frees_its_permit() {
    let runtime = tokio_runtime();
    let (port, site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('w7', async () => {
    const all = []
    for (let i = 0; i < 8; i++) all.push(fetch('http://127.0.0.1:$PORT/hold?n=' + i).then(async (res) => (await res.text(), res.status)))
    const ninth = await failed(() => fetch('http://127.0.0.1:$PORT/hold?n=8'))
    const statuses = await Promise.all(all)
    const tenth = await fetch('http://127.0.0.1:$PORT/hold?n=9')
    return { ninth, statuses, tenth: tenth.status }
})",
            &[("$PORT", port)],
        ),
        loopback(),
    );
    let job = server.job(&runtime, "w7");
    site.wait_for("8 requests in flight", |data| (data.holding == 8).then_some(()));
    site.open_gate(9);
    let got = result(&job, "w7");
    assert_eq!((got["ninth"]["name"].as_str(), got["ninth"]["code"].as_str()), (Some("FerrobaseError"), Some("limit_exceeded")), "{got}");
    assert_eq!(got["statuses"], serde_json::json!(vec![200; 8]));
    assert_eq!(got["tenth"], 200, "the permits of the finished fetches are free");
    assert_eq!(site.requests_for("/hold").len(), 9, "the refused fetch sent no request");
    assert_eq!(site.data.lock().unwrap().max_holding, 8, "never more than 8 at one time");
}

/// Controller ruling (review I1): a call keeps its permit until the body is read to its end, cancelled, or dropped at
/// the end of the call. A call that leaves bodies unread and fetches again is refused with `limit_exceeded`; it does not
/// hang.
#[test]
fn unread_bodies_hold_the_permits_of_their_call() {
    let runtime = tokio_runtime();
    let (port, _site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('unread', async () => {
    const kept = []
    for (let i = 0; i < 8; i++) kept.push(await fetch('http://127.0.0.1:$PORT/big/20'))
    return await failed(() => fetch('http://127.0.0.1:$PORT/hello'))
})",
            &[("$PORT", port)],
        ),
        loopback(),
    );
    let got = result(&server.job(&runtime, "unread"), "unread");
    assert_eq!((got["name"].as_str(), got["code"].as_str()), (Some("FerrobaseError"), Some("limit_exceeded")), "{got}");
}

#[test]
fn reading_or_cancelling_a_body_frees_its_permit() {
    let runtime = tokio_runtime();
    let (port, _site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('free', async () => {
    const out = {}
    const big = await fetch('http://127.0.0.1:$PORT/big/20')
    out.held = (await failed(() => fetch('http://127.0.0.1:$PORT/hello'))).code
    await big.body.cancel()
    const read = await fetch('http://127.0.0.1:$PORT/hello')
    out.afterCancel = await read.text()
    const again = await fetch('http://127.0.0.1:$PORT/hello')
    out.afterRead = await again.text()
    const second = await fetch('http://127.0.0.1:$PORT/big/20')
    const reader = second.body.getReader()
    let total = 0
    for (;;) {
        const step = await reader.read()
        if (step.done) break
        total += step.value.length
    }
    out.total = total
    out.afterBig = (await fetch('http://127.0.0.1:$PORT/hello')).status
    return out
})",
            &[("$PORT", port)],
        ),
        EgressSettings { per_call: 1, ..loopback() },
    );
    let got = result(&server.job(&runtime, "free"), "free");
    assert_eq!(
        got,
        serde_json::json!({ "held": "limit_exceeded", "afterCancel": "hello", "afterRead": "hello", "total": 20 * 1024 * 1024, "afterBig": 200 })
    );
}

/// Controller ruling: the bodies of one call hold process permits only until that call ends, and a fetch that waits for a
/// process permit ends at the deadline of its call.
#[test]
fn a_wait_for_a_process_permit_ends_with_the_other_call_or_at_the_deadline() {
    let runtime = tokio_runtime();
    let (port, _site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('holder', async () => {
    const kept = [await fetch('http://127.0.0.1:$PORT/big/20')]
    __test.mark('holder-ready')
    await __test.wait('release')
    return kept.length
})
jobs.define('waiter', async () => (await fetch('http://127.0.0.1:$PORT/hello')).status)
jobs.define('self', async () => {
    await fetch('http://127.0.0.1:$PORT/big/20')
    return (await fetch('http://127.0.0.1:$PORT/hello')).status
})",
            &[("$PORT", port)],
        ),
        EgressSettings { connections: 1, ..loopback() },
    );
    let holder = server.job(&runtime, "holder");
    server.pool.wait_for_request_for_tests("mark:holder-ready");
    let waiter = server.job(&runtime, "waiter");
    server.pool.wait_for_requests_containing_for_tests("/hello", 1);
    // The waiter holds no permit; it gets the connection when the call of the holder ends and drops its body.
    server.pool.open_for_tests("release");
    assert_eq!(within_guard(&holder, "the holder"), Ok("1".to_string()));
    assert_eq!(within_guard(&waiter, "the waiter"), Ok("200".to_string()));
    // A call that waits for a permit that only it holds ends at its own deadline.
    let own = server.job(&runtime, "self");
    server.pool.wait_for_requests_containing_for_tests("/hello", 2);
    server.timer.advance(std::time::Duration::from_secs(11));
    server.pool.wake_limits_for_tests();
    assert_eq!(within_guard(&own, "the end of the call"), Err(CallError::Timeout(ferrobase_js::TimeoutOf::Call)));
}

#[test]
fn an_abort_rejects_with_abort_error_and_closes_the_request() {
    let runtime = tokio_runtime();
    let (port, site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('w8', async () => {
    const out = {}
    const controller = new AbortController()
    const pending = fetch('http://127.0.0.1:$PORT/hang', { signal: controller.signal })
    await __test.wait('go')
    controller.abort()
    out.abort = await failed(() => pending)
    const reason = new Error('boom')
    const second = new AbortController()
    const other = fetch('http://127.0.0.1:$PORT/hang', { signal: second.signal })
    await __test.wait('go2')
    second.abort(reason)
    try { await other } catch (error) { out.sameReason = error === reason }
    out.before = await failed(() => fetch('http://127.0.0.1:$PORT/never', { signal: AbortSignal.abort() }))
    return out
})",
            &[("$PORT", port)],
        ),
        loopback(),
    );
    let job = server.job(&runtime, "w8");
    site.wait_for("the first request", |data| (data.seen.len() == 1).then_some(()));
    server.pool.open_for_tests("go");
    site.wait_for("the first connection closed", |data| (data.closed == 1).then_some(()));
    site.wait_for("the second request", |data| (data.seen.len() == 2).then_some(()));
    server.pool.open_for_tests("go2");
    let got = result(&job, "w8");
    assert_eq!((got["abort"]["name"].as_str(), got["abort"]["code"].as_i64()), (Some("AbortError"), Some(20)), "{got}");
    assert_eq!(got["sameReason"], true, "the promise rejects with the reason of the signal");
    assert_eq!(got["before"]["name"], "AbortError");
    site.wait_for("the second connection closed", |data| (data.closed == 2).then_some(()));
    assert!(site.requests_for("/never").is_empty(), "an aborted signal sends no request");
}

#[test]
fn an_abort_after_the_headers_errors_the_body_and_closes_the_request() {
    let runtime = tokio_runtime();
    let (port, site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('w8b', async () => {
    const controller = new AbortController()
    const res = await fetch('http://127.0.0.1:$PORT/stall', { signal: controller.signal })
    const reader = res.body.getReader()
    const first = await reader.read()
    const next = reader.read()
    await __test.wait('go')
    controller.abort()
    return { first: new TextDecoder().decode(first.value), next: await failed(() => next) }
})",
            &[("$PORT", port)],
        ),
        loopback(),
    );
    let job = server.job(&runtime, "w8b");
    site.wait_for("the request", |data| (!data.seen.is_empty()).then_some(()));
    server.pool.open_for_tests("go");
    let got = result(&job, "w8b");
    assert_eq!(got["first"], "first");
    assert_eq!(got["next"]["name"], "AbortError", "{got}");
    site.wait_for("the connection closed", |data| (data.closed == 1).then_some(()));
}

// ---------------------------------------------------------------------------------------------------------------------
// The upload of a stream body.

#[test]
fn a_stream_body_is_uploaded_in_chunks() {
    let runtime = tokio_runtime();
    let (port, site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('u1', async () => {
    const parts = ['one', 'two', 'three']
    const stream = new ReadableStream({ pull(c) { if (parts.length) c.enqueue(new TextEncoder().encode(parts.shift())); else c.close() } })
    const res = await fetch('http://127.0.0.1:$PORT/upload', { method: 'POST', body: stream })
    return [res.status, await res.text()]
})",
            &[("$PORT", port)],
        ),
        loopback(),
    );
    assert_eq!(result(&server.job(&runtime, "u1"), "u1"), serde_json::json!([200, "got"]));
    assert_eq!(site.wait_for("the upload", |data| data.uploads.first().cloned()), "complete:11");
}

#[test]
fn a_cut_upload_aborts_the_request_and_is_never_sent_as_complete() {
    let runtime = tokio_runtime();
    let (port, site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('u2', async () => {
    const stream = new ReadableStream({
        start(c) { c.enqueue(new Uint8Array(10)) },
        async pull(c) { await __test.wait('cut'); c.error(new Error('boom')) },
    })
    return await failed(() => fetch('http://127.0.0.1:$PORT/upload', { method: 'POST', body: stream }))
})",
            &[("$PORT", port)],
        ),
        loopback(),
    );
    let job = server.job(&runtime, "u2");
    site.wait_for("the upload to start", |data| (!data.seen.is_empty()).then_some(()));
    server.pool.open_for_tests("cut");
    let got = result(&job, "u2");
    assert_eq!((got["name"].as_str(), got["cause"].as_str()), (Some("TypeError"), Some("upload_cut")), "{got}");
    assert_eq!(site.wait_for("the upload to end", |data| data.uploads.first().cloned()), "cut", "the server must not see a complete body");
}

// ---------------------------------------------------------------------------------------------------------------------
// W9: the answer body streams, and counts against the memory of the call.

#[test]
fn a_response_body_streams_in_chunks_and_counts_against_the_call_memory() {
    let runtime = tokio_runtime();
    let (port, _site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('whole', async () => (await (await fetch('http://127.0.0.1:$PORT/big/20')).arrayBuffer()).byteLength)
jobs.define('chunks', async () => {
    const reader = (await fetch('http://127.0.0.1:$PORT/big/20')).body.getReader()
    let total = 0
    for (;;) {
        const step = await reader.read()
        if (step.done) return total
        total += step.value.length
    }
})",
            &[("$PORT", port)],
        ),
        loopback(),
    );
    assert_eq!(within_guard(&server.job(&runtime, "whole"), "whole"), Err(CallError::OutOfMemory));
    assert_eq!(result(&server.job(&runtime, "chunks"), "chunks"), 20 * 1024 * 1024);
}

// ---------------------------------------------------------------------------------------------------------------------
// W10, W11, W12.

#[test]
fn fetch_is_unavailable_in_a_hook_and_in_db_transaction() {
    let server = server(
        "const probe = async () => (await failed(() => fetch('http://127.0.0.1:1/'))).code
let atLoad
try { fetch('http://127.0.0.1:1/') } catch (error) { atLoad = error.code }
hooks.before('notes/notes', 'create', async ({ record }) => { record.title = await probe() })
jobs.define('w10', () => db.transaction(async () => ({ transaction: await probe(), atLoad })))
jobs.define('outside', async () => (await failed(() => fetch('http://127.0.0.1:1/'))).cause)
",
        EgressSettings::default(),
    );
    let runtime = tokio_runtime();
    let got = result(&server.job(&runtime, "w10"), "w10");
    assert_eq!(got, serde_json::json!({ "transaction": "unavailable_here", "atLoad": "unavailable_here" }));
    server.write_note("n1").unwrap();
    let title =
        server.db.with_writer(|conn| conn.query_row("SELECT title FROM notes_notes", [], |row| row.get::<_, String>(0))).unwrap().unwrap();
    assert_eq!(title, "unavailable_here", "the hook");
    // Outside a hook and a transaction the same fetch is not refused for that reason: it fails on the network.
    assert_eq!(result(&server.job(&runtime, "outside"), "outside"), "egress_refused");
}

#[test]
fn a_scheme_that_is_not_http_is_refused() {
    let server = server(
        "jobs.define('w11', async () => {
    const out = []
    for (const url of ['file:///etc/passwd', 'data:text/plain,x', 'blob:http://127.0.0.1/abc', 'ftp://127.0.0.1/x', 'ws://127.0.0.1/x']) {
        out.push((await failed(() => fetch(url))).cause)
    }
    return out
})",
        loopback(),
    );
    let runtime = tokio_runtime();
    assert_eq!(result(&server.job(&runtime, "w11"), "w11"), serde_json::json!(vec!["scheme_refused"; 5]));
}

/// Review M2: the Fetch standard refuses a URL with credentials; the request is not sent.
#[test]
fn a_url_with_credentials_is_refused() {
    let runtime = tokio_runtime();
    let (port, site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('creds', async () => (await failed(() => fetch('http://user:pass@127.0.0.1:$PORT/hello'))).cause)",
            &[("$PORT", port)],
        ),
        loopback(),
    );
    assert_eq!(result(&server.job(&runtime, "creds"), "creds"), "credentials_refused");
    assert!(site.seen().is_empty());
}

#[test]
fn forbidden_request_headers_are_dropped() {
    let runtime = tokio_runtime();
    let (port, site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('w12', async () => {
    await fetch('http://127.0.0.1:$PORT/hello', { headers: {
        host: 'evil.example', connection: 'upgrade', upgrade: 'websocket', 'proxy-authorization': 'Basic x', 'proxy-x': '1',
        'transfer-encoding': 'chunked', 'content-length': '999', 'x-keep': 'kept', 'user-agent': 'mine',
    } })
    await fetch('http://127.0.0.1:$PORT/echo', { method: 'POST', body: 'abc', headers: { 'content-length': '999' } })
    return 'sent'
})",
            &[("$PORT", port)],
        ),
        loopback(),
    );
    assert_eq!(result(&server.job(&runtime, "w12"), "w12"), "sent");
    let get = &site.requests_for("/hello")[0];
    assert_eq!(get.header("host"), Some(format!("127.0.0.1:{port}").as_str()));
    for name in ["proxy-authorization", "proxy-x", "upgrade", "transfer-encoding", "content-length"] {
        assert_eq!(get.header(name), None, "{name}");
    }
    assert_ne!(get.header("connection"), Some("upgrade"));
    assert_eq!(
        (get.header("x-keep"), get.header("user-agent")),
        (Some("kept"), Some("mine")),
        "a header of the JS stays; its own User-Agent too"
    );
    let post = &site.requests_for("/echo")[0];
    assert_eq!(post.header("content-length"), Some("3"), "the length is the length of the body");
}

// ---------------------------------------------------------------------------------------------------------------------
// The log.

#[test]
fn the_log_has_one_event_with_the_method_scheme_host_status_and_never_the_path_or_a_header() {
    let runtime = tokio_runtime();
    let (port, _site) = serve(&runtime);
    let hosts = vec![("log-test.example".to_string(), IpAddr::V4(Ipv4Addr::LOCALHOST))];
    let server = server(
        &code(
            "jobs.define('log', async () => (await fetch('http://log-test.example:$PORT/hello?token=querysecret', { headers: { 'x-secret': 'headersecret' } })).status)",
            &[("$PORT", port)],
        ),
        EgressSettings { hosts, ..loopback() },
    );
    assert_eq!(result(&server.job(&runtime, "log"), "log"), 200);
    let logged = events::with_field("host", "log-test.example");
    assert_eq!(logged.len(), 1, "{logged:?}");
    let fields = &logged[0].fields;
    assert_eq!(logged[0].level, tracing::Level::DEBUG);
    assert_eq!(fields.get("event").map(String::as_str), Some("fetch"));
    assert_eq!((fields.get("method").map(String::as_str), fields.get("scheme").map(String::as_str)), (Some("GET"), Some("http")));
    assert_eq!(fields.get("status").map(String::as_str), Some("200"));
    assert!(fields.contains_key("elapsed_ms"));
    let everything = format!("{fields:?}");
    for secret in ["hello", "querysecret", "headersecret", "token", "x-secret"] {
        assert!(!everything.contains(secret), "the log has {secret}: {everything}");
    }
}

/// Controller ruling: a request to Rust is built from null-prototype objects with primitive values, so a `toJSON` that
/// app code puts on `Object.prototype` or `Array.prototype` changes nothing of what the server receives.
#[test]
fn a_tojson_of_the_app_cannot_change_a_request() {
    let runtime = tokio_runtime();
    let (port, site) = serve(&runtime);
    let server = server(
        &code(
            "jobs.define('tojson', async () => {
    Object.prototype.toJSON = () => ({ op: 'cancel', h: 1, url: 'http://127.0.0.1:1/evil', method: 'DELETE', headers: 'x: y', body: 'none', redirect: 'follow' })
    Array.prototype.toJSON = () => ['evil']
    try {
        const res = await fetch('http://127.0.0.1:$PORT/echo', { method: 'POST', headers: { 'x-one': 'a', 'x-two': 'b' }, body: 'abc' })
        const streamed = await fetch('http://127.0.0.1:$PORT/echo', { method: 'POST', redirect: 'manual', body: new ReadableStream({ start(c) { c.enqueue(new TextEncoder().encode('xyz')); c.close() } }) })
        return [res.status, await res.text(), await streamed.text()]
    } finally {
        delete Object.prototype.toJSON
        delete Array.prototype.toJSON
    }
})",
            &[("$PORT", port)],
        ),
        loopback(),
    );
    assert_eq!(result(&server.job(&runtime, "tojson"), "tojson"), serde_json::json!([200, "abc", "xyz"]));
    let seen = &site.requests_for("/echo")[0];
    assert_eq!((seen.method.as_str(), seen.header("x-one"), seen.header("x-two")), ("POST", Some("a"), Some("b")));
}

// ---------------------------------------------------------------------------------------------------------------------
// Plan 4f, Task 3: the grant `fetch` of the package of the call.

/// A fetch of `url` that gives the status, or the code of the cause of the failure.
const PROBE: &str = "const probe = async (url) => {
    try {
        const res = await fetch(url)
        await res.text()
        return res.status
    } catch (error) {
        return error.cause ? error.cause.code : error.name
    }
}
";

/// `PROBE` and the job code `template` with the ports.
fn probing(template: &str, ports: &[(&str, u16)]) -> String {
    format!("{PROBE}{}", code(template, ports))
}

fn fetch_grant(patterns: &[&str]) -> Grants {
    Grants { fetch: patterns.iter().map(ToString::to_string).collect(), ..Grants::default() }
}

fn to_localhost(names: &[&str]) -> Vec<(String, IpAddr)> {
    names.iter().map(|name| ((*name).to_string(), IpAddr::V4(Ipv4Addr::LOCALHOST))).collect()
}

/// Q1 (B1). The host text of a URL keeps one trailing `.`, and the test resolver looks a name up by its exact text.
#[test]
fn the_host_text_of_a_url() {
    let runtime = tokio_runtime();
    let (port, _site) = serve(&runtime);
    let job = "jobs.define('q1', () => probe('http://A.EXAMPLE.TEST.:$PORT/hello'))";
    let with_dot = server(&probing(job, &[("$PORT", port)]), EgressSettings { hosts: to_localhost(&["a.example.test."]), ..loopback() });
    assert_eq!(result(&with_dot.job(&runtime, "q1"), "q1 with the dot"), 200);
    let without_dot = server(&probing(job, &[("$PORT", port)]), EgressSettings { hosts: to_localhost(&["a.example.test"]), ..loopback() });
    assert_eq!(result(&without_dot.job(&runtime, "q1"), "q1 without the dot"), "network");
}

/// A redirect to a URL with a user name or a password is refused (the Fetch standard), so that the credentials never go
/// to the next hop; the first hop is the only request that the site sees.
#[test]
fn a_redirect_to_a_url_with_credentials_is_refused() {
    let runtime = tokio_runtime();
    let (port, site) = serve(&runtime);
    let job = "jobs.define('creds', async () => (await failed(() => fetch('http://127.0.0.1:$PORT/redirect/302?to=' + encodeURIComponent('http://user:pass@127.0.0.1:$PORT/hello')))).cause)";
    let server = server(&code(job, &[("$PORT", port)]), loopback());
    assert_eq!(result(&server.job(&runtime, "creds"), "creds"), "credentials_refused");
    assert_eq!(site.requests_for("/redirect/302").len(), 1);
    assert!(site.requests_for("/hello").is_empty(), "the redirect was followed with credentials");
}

/// WG3, scheme-relative form: a `Location` of `//host/path` names a host, and the grant is checked for it.
#[test]
fn a_scheme_relative_redirect_is_checked_for_its_host() {
    let runtime = tokio_runtime();
    let job = "jobs.define('wg3r', () => failed(() => fetch('http://api.example.test:$PORT/redirect/302?to=' + encodeURIComponent('//other.example.test:$PORT/hello'))))";
    let egress = || EgressSettings { hosts: to_localhost(&["api.example.test", "other.example.test"]), ..loopback() };
    let (port, site) = serve(&runtime);
    let refused = server_of(granted(&code(job, &[("$PORT", port)]), fetch_grant(&["api.example.test"])), egress());
    let got = result(&refused.job(&runtime, "wg3r"), "wg3r refused");
    assert_eq!(got["cause"], "capability_missing", "{got}");
    assert!(got["message"].as_str().unwrap().contains("other.example.test"), "{got}");
    assert!(site.requests_for("/hello").is_empty(), "the redirect was followed to a host with no grant");

    let (port, site) = serve(&runtime);
    let twin_job = "jobs.define('wg3r', async () => (await fetch('http://api.example.test:$PORT/redirect/302?to=' + encodeURIComponent('//other.example.test:$PORT/hello'))).status)";
    let twin = server_of(granted(&code(twin_job, &[("$PORT", port)]), fetch_grant(&["*.example.test"])), egress());
    assert_eq!(result(&twin.job(&runtime, "wg3r"), "wg3r twin"), 200);
    assert_eq!(site.requests_for("/hello").len(), 1);
}

/// Q6 (B6). A fetch that the grant refuses gives its permit back: nine refused fetches do not use the eight permits.
#[test]
fn refused_fetches_take_no_permit() {
    let runtime = tokio_runtime();
    let (port, _site) = serve(&runtime);
    let body = probing(
        "jobs.define('q6', async () => {
    const refused = []
    for (let i = 0; i < 9; i++) refused.push(await probe('http://other.example.test:$PORT/hello'))
    return { refused, allowed: await probe('http://api.example.test:$PORT/hello') }
})",
        &[("$PORT", port)],
    );
    let egress = EgressSettings { hosts: to_localhost(&["api.example.test", "other.example.test"]), ..loopback() };
    let server = server_of(granted(&body, fetch_grant(&["api.example.test"])), egress);
    let got = result(&server.job(&runtime, "q6"), "q6");
    assert_eq!(got["refused"], serde_json::json!(vec!["capability_missing"; 9]), "{got}");
    assert_eq!(got["allowed"], 200, "{got}");
}

/// WG1. A fetch needs a grant for its host; the message names the package and the host, never the path or the query.
#[test]
fn a_fetch_needs_a_grant_for_its_host() {
    let runtime = tokio_runtime();
    let body = "jobs.define('wg1', () => failed(() => fetch('http://api.example.test:$PORT/hello?token=secret')))";
    let egress = || EgressSettings { hosts: to_localhost(&["api.example.test"]), ..loopback() };

    let (port, site) = serve(&runtime);
    let allowed = server_of(
        granted(
            &code(
                "jobs.define('wg1', async () => (await fetch('http://api.example.test:$PORT/hello?token=secret')).status)",
                &[("$PORT", port)],
            ),
            fetch_grant(&["api.example.test"]),
        ),
        egress(),
    );
    assert_eq!(result(&allowed.job(&runtime, "wg1"), "wg1 granted"), 200);
    assert_eq!(site.requests_for("/hello").len(), 1);

    let (port, site) = serve(&runtime);
    let refused = server_of(granted(&code(body, &[("$PORT", port)]), Grants::default()), egress());
    let got = result(&refused.job(&runtime, "wg1"), "wg1 refused");
    assert_eq!((got["name"].as_str(), got["cause"].as_str()), (Some("TypeError"), Some("capability_missing")), "{got}");
    let message = got["message"].as_str().unwrap();
    assert!(message.contains("notes") && message.contains("api.example.test"), "{message}");
    assert!(!message.contains("/hello") && !message.contains("secret"), "the message has the path or the query: {message}");
    assert!(site.requests_for("/hello").is_empty(), "a refused fetch reached the site");
}

/// WG2. The patterns of a grant: `*.s` matches a name below `s`, a trailing dot and the case are not a way round it.
#[test]
fn the_host_patterns_of_a_grant() {
    let runtime = tokio_runtime();
    let (port, _site) = serve(&runtime);
    let body = probing(
        "jobs.define('wg2', async () => {
    const urls = [
        'http://a.example.test:$PORT/hello', 'http://a.example.test.:$PORT/hello', 'http://b.a.example.test:$PORT/hello',
        'http://example.test:$PORT/hello', 'http://evil-example.test:$PORT/hello', 'http://example.test.evil.test:$PORT/hello',
        'http://A.EXAMPLE.TEST:$PORT/hello',
    ]
    const out = []
    for (const url of urls) out.push(await probe(url))
    return out
})",
        &[("$PORT", port)],
    );
    let names = ["a.example.test", "a.example.test.", "b.a.example.test", "example.test", "evil-example.test", "example.test.evil.test"];
    let egress = EgressSettings { hosts: to_localhost(&names), ..loopback() };
    let server = server_of(granted(&body, fetch_grant(&["*.example.test"])), egress);
    let missing = "capability_missing";
    assert_eq!(result(&server.job(&runtime, "wg2"), "wg2"), serde_json::json!([200, 200, 200, missing, missing, missing, 200]));
}

/// WG3. A redirect to a host with no grant is refused before its connection; the twin has the grant.
#[test]
fn a_redirect_to_a_host_with_no_grant_is_refused() {
    let runtime = tokio_runtime();
    let job = "jobs.define('wg3', () => failed(() => fetch('http://api.example.test:$PORT/redirect/302?to=' + encodeURIComponent('http://other.example.test:$PORT/hello'))))";
    let egress = || EgressSettings { hosts: to_localhost(&["api.example.test", "other.example.test"]), ..loopback() };

    let (port, site) = serve(&runtime);
    let refused = server_of(granted(&code(job, &[("$PORT", port)]), fetch_grant(&["api.example.test"])), egress());
    let got = result(&refused.job(&runtime, "wg3"), "wg3 refused");
    assert_eq!(got["cause"], "capability_missing", "{got}");
    assert!(got["message"].as_str().unwrap().contains("other.example.test"), "{got}");
    assert_eq!(site.requests_for("/redirect/302").len(), 1);
    assert!(site.requests_for("/hello").is_empty(), "the redirect was followed to a host with no grant");

    let (port, site) = serve(&runtime);
    let twin = server_of(
        granted(
            &code(
                "jobs.define('wg3', async () => (await fetch('http://api.example.test:$PORT/redirect/302?to=' + encodeURIComponent('http://other.example.test:$PORT/hello'))).status)",
                &[("$PORT", port)],
            ),
            fetch_grant(&["*.example.test"]),
        ),
        egress(),
    );
    assert_eq!(result(&twin.job(&runtime, "wg3"), "wg3 twin"), 200);
    assert_eq!(site.requests_for("/hello").len(), 1);
}

/// WG4. An IP literal matches only itself or `*`.
#[test]
fn an_ip_literal_matches_only_itself() {
    let runtime = tokio_runtime();
    let (port, _site) = serve(&runtime);
    let status_with = |patterns: &[&str]| {
        let body = probing("jobs.define('wg4', () => probe('http://127.0.0.1:$PORT/hello'))", &[("$PORT", port)]);
        let server = server_of(granted(&body, fetch_grant(patterns)), loopback());
        result(&server.job(&runtime, "wg4"), "wg4")
    };
    assert_eq!(status_with(&["127.0.0.1"]), 200);
    assert_eq!(status_with(&["*.0.0.1"]), "capability_missing");
    assert_eq!(status_with(&["*"]), 200);

    let (watch, v6_port) = Watch::on("[::1]:0");
    let body = probing("jobs.define('wg4', () => probe('http://[::1]:$V6/'))", &[("$V6", v6_port)]);
    let server = server_of(granted(&body, fetch_grant(&["127.0.0.1"])), loopback());
    assert_eq!(result(&server.job(&runtime, "wg4"), "wg4 v6"), "capability_missing");
    assert_eq!(watch.connections(), 0);
}

/// WG5. The grant is checked before the egress rules: with no grant a closed range is `capability_missing` and gets no
/// connection; the twin has the grant, and the egress rule refuses.
#[test]
fn the_grant_is_checked_before_the_egress_rules() {
    let runtime = tokio_runtime();
    let (watch, port) = Watch::on("127.0.0.1:0");
    let body = probing("jobs.define('wg5', () => probe('http://inside.example:$PORT/'))", &[("$PORT", port)]);
    let closed = || EgressSettings { hosts: to_localhost(&["inside.example"]), ..EgressSettings::default() };
    let refused = server_of(granted(&body, Grants::default()), closed());
    assert_eq!(result(&refused.job(&runtime, "wg5"), "wg5 no grant"), "capability_missing");
    assert_eq!(watch.connections(), 0);
    let passed = server_of(granted(&body, fetch_grant(&["inside.example"])), closed());
    assert_eq!(result(&passed.job(&runtime, "wg5"), "wg5 grant"), "egress_refused");
    assert_eq!(watch.connections(), 0);

    // A redirect hop has the same order: the literal `10.0.0.1` is in a closed range, and no grant covers it.
    let (port, site) = serve(&runtime);
    let hop = probing(
        "jobs.define('wg5', () => probe('http://api.example.test:$PORT/redirect/302?to=' + encodeURIComponent('http://10.0.0.1/')))",
        &[("$PORT", port)],
    );
    let egress = EgressSettings { hosts: to_localhost(&["api.example.test"]), ..loopback() };
    let hop_server = server_of(granted(&hop, fetch_grant(&["api.example.test"])), egress);
    assert_eq!(result(&hop_server.job(&runtime, "wg5"), "wg5 hop"), "capability_missing");
    assert_eq!(site.requests_for("/redirect/302").len(), 1);
}

/// WG6 (plan 4f, Task 3 review). A call after `Pool::swap` reads the grants of the new generation: a swap that gives the
/// grant lets the next fetch through, and a swap that takes it back refuses the next one.
#[test]
fn a_swap_changes_the_grant_of_the_next_fetch() {
    let runtime = tokio_runtime();
    let (port, site) = serve(&runtime);
    let body = probing("jobs.define('wg6', () => probe('http://127.0.0.1:$PORT/hello'))", &[("$PORT", port)]);
    let server = server_of(granted(&body, Grants::default()), loopback());
    assert_eq!(result(&server.job(&runtime, "wg6"), "wg6 before"), "capability_missing");

    server.pool.swap(granted(&body, fetch_grant(&["127.0.0.1"]))).unwrap();
    assert_eq!(result(&server.job(&runtime, "wg6"), "wg6 granted"), 200);
    assert_eq!(site.requests_for("/hello").len(), 1);

    server.pool.swap(granted(&body, Grants::default())).unwrap();
    assert_eq!(result(&server.job(&runtime, "wg6"), "wg6 revoked"), "capability_missing");
    assert_eq!(site.requests_for("/hello").len(), 1, "a revoked fetch reached the site");
}
