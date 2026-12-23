//! A function that a client calls over the sync socket (plan 2d-1, Task 5, a security task; spec 2d section 8): the call
//! service of the binary over the pool of the live generation, with the rights of the caller, and the setting
//! `rpc.maxInFlight`.
//!
//! The scene (`Scene::start`) is the pool of the fixture app `tests/fixtures/rpc` with a hub and a socket, the call
//! service `LiveCalls` on the hub, and the test authenticator: a test ends a session without a message to the hub, as an
//! end that the hub does not know yet. The gates are the `__test.wait(name)` requests of the pool (`Scene::at_gate`
//! waits until a call reached one; `Pool::open_for_tests` lets it go). M1 runs the binary.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time. The limits of the pool are held: the call limit of L1 is a
//! setting, and the test moves the clock of the limits. A test waits on a frame, on a request of the pool or on a process
//! line. `HANG_GUARD` is a failure path only.
use crate::server_code;

use crate::common;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use ferrobase::calls_service::{LiveCalls, PoolSource};
use ferrobase::routes_http::RouteSettings;
use ferrobase_js::{JobSettings, PoolSettings};
use ferrobase_sync::auth::SessionKind;
use ferrobase_sync::test_support::{Client, HANG_GUARD, TestAuthenticator, test_id};
use serde_json::{Value, json};

/// Waits for `future`; a future that does not end in `HANG_GUARD` fails the test.
async fn guard<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not end in {HANG_GUARD:?}"),
    }
}

fn pool_settings(route_calls: usize) -> PoolSettings {
    PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 2, route_calls, after_calls: 4, ..PoolSettings::default() }
}

/// The text of the file `server/rpc.ts` of the fixture without `notes.slow`: the generation of W1 after the swap.
const RPC_WITHOUT_SLOW: &str = "import { rpc } from 'ferrobase:server'
rpc.define('notes.list', async (args: unknown, ctx) => (await ctx.db.find('notes/notes', {})).length, { scope: 'read' })
";

/// The served app of these tests (the helper that starts one): the fixture `rpc` on a pool, a hub with a socket, and the
/// call service of the binary on that hub.
struct Scene {
    built: server_code::Built,
}

impl Scene {
    /// A scene with `route_calls` places, the wait `wait` for a place and the call limit `call_limit`.
    async fn start(route_calls: usize, wait: Duration, call_limit: Duration) -> Scene {
        let pool = pool_settings(route_calls);
        let jobs = JobSettings::for_pool(&pool);
        let built = server_code::start_built("rpc", pool, jobs).await;
        let mut settings = RouteSettings::standard(call_limit);
        settings.limits.wait = wait;
        let current = built.pool.clone();
        let source: PoolSource = Arc::new(move || Some(current.clone()));
        let authenticator = built.server.authenticator.clone();
        built.server.hub.attach_calls(Arc::new(LiveCalls::new(source, authenticator, &settings)));
        Scene { built }
    }

    /// The usual scene: places for each call of a test, no wait, a call limit that no test reaches.
    async fn usual() -> Scene {
        Scene::start(4, Duration::ZERO, Duration::from_secs(60)).await
    }

    async fn connect_with(&self, token: &str) -> Client {
        Client::connect_with_token(self.built.server.port, token).await.0
    }

    async fn alice(&self) -> Client {
        Client::connect(self.built.server.port, &test_id("alice")).await
    }

    /// The gate that holds a call (the helper of S3, W1 and B1): waits until a call has reached `__test.wait(name)`.
    async fn at_gate(&self, name: &str) {
        self.at_request(format!("wait:{name}")).await;
    }

    /// Waits until a call has made the request `text` (a `__test.mark`).
    async fn at_mark(&self, text: &str) {
        self.at_request(text.to_string()).await;
    }

    async fn at_request(&self, text: String) {
        let pool = self.built.pool.clone();
        let waited =
            guard("a call at its request", ferrobase_log::spawn_blocking(move || pool.wait_for_requests_for_tests(&text, 1))).await;
        waited.unwrap_or_else(|error| panic!("the wait for a request failed: {error}"));
    }

    fn open(&self, gate: &str) {
        self.built.pool.open_for_tests(gate);
    }

    /// The swap helper (W1): the generation of the pool changes to one whose `server/rpc.ts` is `text`. The calls that run
    /// go on in the generation that they started in.
    async fn swap_to(&self, text: &str) {
        server_code::package_server::write_server(self.built.app.path(), "notes", "rpc.ts", text);
        let bundle = server_code::built_bundle(self.built.app.path()).await;
        let pool = self.built.pool.clone();
        guard("the swap", async { ferrobase_log::spawn_blocking(move || pool.swap(bundle)).await.unwrap() }).await.unwrap();
    }

    /// The number of rows of `notes_notes` with the title `title`.
    fn rows(&self, title: &str) -> i64 {
        let title = title.to_string();
        self.built
            .server
            .database
            .read_for_tests(move |conn| conn.query_row("SELECT count(*) FROM notes_notes WHERE title = ?1", [title], |row| row.get(0)))
            .unwrap()
    }
}

fn call(id: &str, name: &str, args: &Value) -> Value {
    json!({ "t": "call", "id": id, "name": name, "args": args })
}

/// The `callResult` of `id`: the frames before it (a `commit`, a `change`) are returned too.
async fn result_of(client: &mut Client, id: &str) -> (Value, Vec<Value>) {
    let mut before = Vec::new();
    loop {
        let frame = client.next().await;
        if frame["t"] == "callResult" && frame["id"] == id {
            return (frame, before);
        }
        before.push(frame);
    }
}

fn error_code(answer: &Value) -> String {
    assert_eq!(answer["ok"], false, "{answer}");
    answer["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code in {answer}")).to_string()
}

/// A call of `name` with `args` that must give a value.
async fn ok_of(client: &mut Client, id: &str, name: &str, args: &Value) -> Value {
    client.send(call(id, name, args)).await;
    let (answer, _) = result_of(client, id).await;
    assert_eq!(answer["ok"], true, "{answer}");
    answer
}

fn alice_id() -> String {
    test_id("alice")
}

/// The token of a session of alice, named `session`: a test ends it with `end_session`.
fn session_of(session: &str) -> String {
    TestAuthenticator::token_with(&alice_id(), SessionKind::User, false, session)
}

/// S0: a call runs the function. It inserts a row and returns its id; the answer has `value` and `seq`; a subscription of
/// alice gets the row (and the commit) before the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_socket_call_runs_the_function() {
    let scene = Scene::usual().await;
    let mut alice = scene.alice().await;
    alice.send(json!({ "t": "sub", "id": "s1", "collection": "notes/notes", "where": null })).await;
    loop {
        let frame = alice.next().await;
        if frame["id"] == "s1" || frame["sub"] == "s1" {
            break;
        }
    }
    alice.send(call("c1", "notes.add", &json!({ "title": "first" }))).await;
    let (answer, before) = result_of(&mut alice, "c1").await;
    assert_eq!(answer["ok"], true, "{answer}");
    let id = answer["value"]["id"].as_str().unwrap_or_else(|| panic!("no id in {answer}")).to_string();
    assert!(answer["seq"].as_u64().is_some(), "the answer has the commit sequence: {answer}");
    assert!(before.iter().any(|frame| frame["t"] == "change" && frame.to_string().contains(&id)), "the row came first: {before:?}");
    let commit = before.iter().find(|frame| frame["t"] == "commit").unwrap_or_else(|| panic!("no commit frame in {before:?}"));
    assert_eq!(commit["seq"], answer["seq"], "the commit frame of the answer came first");
    assert_eq!(scene.rows("first"), 1);
}

/// S1: a token with the scope `read` only cannot call a `write` function (the hub refuses before the call takes a place),
/// and the function does not run. Twins: the same token calls a `read` function, and a session calls the `write` function.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_token_cannot_call_a_write_function() {
    let scene = Scene::usual().await;
    let mut reader = scene.connect_with(&TestAuthenticator::read_only_api_token(&alice_id(), "r1")).await;
    reader.send(call("c1", "notes.add", &json!({ "title": "refused" }))).await;
    let (answer, _) = result_of(&mut reader, "c1").await;
    assert_eq!(error_code(&answer), "insufficient_scope");
    assert_eq!(scene.rows("refused"), 0, "the function did not run");

    let listed = ok_of(&mut reader, "c2", "notes.list", &json!(null)).await;
    assert_eq!(listed["value"], 0, "a read function passes with a read token");

    let mut session = scene.alice().await;
    ok_of(&mut session, "c3", "notes.add", &json!({ "title": "passes" })).await;
    assert_eq!(scene.rows("passes"), 1);
}

/// S2: a `read` function that tries a write with a read token: `insufficient_scope`, and nothing is written. The twin: the
/// same function with a session writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_function_cannot_write_with_a_read_token() {
    let scene = Scene::usual().await;
    let mut reader = scene.connect_with(&TestAuthenticator::read_only_api_token(&alice_id(), "r2")).await;
    reader.send(call("c1", "notes.tryWrite", &json!(null))).await;
    let (answer, _) = result_of(&mut reader, "c1").await;
    assert_eq!(error_code(&answer), "insufficient_scope");
    assert_eq!(scene.rows("try"), 0);

    let mut session = scene.alice().await;
    ok_of(&mut session, "c2", "notes.tryWrite", &json!(null)).await;
    assert_eq!(scene.rows("try"), 1, "the twin writes");
}

/// S3 (B4): a session that ends while a call waits. The function waits at a gate, the session ends (the hub gets no
/// message of it), the gate opens, and the insert of the function fails with `session_ended`: nothing is written, and the
/// socket closes with 4003 after the answer (spec 8.2 step 6). The twin: a session that stays gets its row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_ends_during_a_call() {
    let scene = Scene::usual().await;
    let (stays, leaves) = (session_of("stays"), session_of("leaves"));
    let mut twin = scene.connect_with(&stays).await;
    twin.send(call("t1", "notes.slow", &json!({ "gate": "stays", "title": "stayed" }))).await;
    scene.at_gate("stays").await;
    scene.open("stays");
    let (answer, _) = result_of(&mut twin, "t1").await;
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(scene.rows("stayed"), 1);

    let mut client = scene.connect_with(&leaves).await;
    client.send(call("c1", "notes.slow", &json!({ "gate": "leaves", "title": "late" }))).await;
    scene.at_gate("leaves").await;
    scene.built.server.authenticator.end_session(&leaves);
    scene.open("leaves");
    let (answer, _) = result_of(&mut client, "c1").await;
    assert_eq!(error_code(&answer), "session_ended");
    assert_eq!(scene.rows("late"), 0, "a caller that is gone cannot write");
    assert_eq!(client.close_before_pong().await, Some(4003), "the socket closes with 4003");
}

/// S3, the swallow twin: a function that catches the refusal of its write and returns a value cannot keep the socket of a
/// caller that is gone. The recheck marks the call, the answer is `session_ended`, nothing is written, and the socket closes
/// with 4003. The twin: with a session that stays, the same function writes, answers its value, and the socket stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_function_that_swallows_session_ended_does_not_keep_the_socket() {
    let scene = Scene::usual().await;
    let (stays, leaves) = (session_of("sw-stays"), session_of("sw-leaves"));
    let mut twin = scene.connect_with(&stays).await;
    twin.send(call("t1", "notes.swallow", &json!({ "gate": "sw-stays", "title": "kept" }))).await;
    scene.at_gate("sw-stays").await;
    scene.open("sw-stays");
    let (answer, _) = result_of(&mut twin, "t1").await;
    assert_eq!((answer["ok"].as_bool(), &answer["value"]), (Some(true), &json!("swallowed")), "{answer}");
    assert_eq!(scene.rows("kept"), 1);
    twin.expect_nothing_before_pong().await;

    let mut client = scene.connect_with(&leaves).await;
    client.send(call("c1", "notes.swallow", &json!({ "gate": "sw-leaves", "title": "swallowed" }))).await;
    scene.at_gate("sw-leaves").await;
    scene.built.server.authenticator.end_session(&leaves);
    scene.open("sw-leaves");
    let (answer, _) = result_of(&mut client, "c1").await;
    assert_eq!(error_code(&answer), "session_ended", "{answer}");
    assert_eq!(scene.rows("swallowed"), 0, "a caller that is gone cannot write");
    assert_eq!(client.close_before_pong().await, Some(4003), "the socket closes with 4003");
}

/// The close follows the recheck, not the code: a function that throws `session_ended` itself, while its caller is still
/// there, gets that error as its answer, and the socket stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_function_that_throws_session_ended_keeps_the_socket() {
    let scene = Scene::usual().await;
    let mut alice = scene.alice().await;
    alice.send(call("c1", "notes.throwEnded", &json!(null))).await;
    let (answer, _) = result_of(&mut alice, "c1").await;
    assert_eq!(error_code(&answer), "session_ended", "{answer}");
    alice.expect_nothing_before_pong().await;
}

/// S3, the fault twin: the recheck of a write cannot read the session (a storage fault of the authenticator). That says
/// nothing about the caller, so the write is refused with `server_busy`, nothing is written, and the socket stays open: a
/// ping after the answer gets its pong. A close with 4003 would end a session that the client does not reconnect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fault_of_the_recheck_refuses_the_write_and_keeps_the_socket() {
    use ferrobase_sync::auth::AuthRefusal;

    let scene = Scene::usual().await;
    // A storage fault, and a read that a stop round of the WAL ceiling stopped (`Busy`): both say nothing of the caller.
    for (gate, fault) in [("faulty", AuthRefusal::Storage("the read failed".to_string())), ("busy", AuthRefusal::Busy)] {
        let token = session_of(gate);
        let mut client = scene.connect_with(&token).await;
        client.send(call("c1", "notes.slow", &json!({ "gate": gate, "title": "unread" }))).await;
        scene.at_gate(gate).await;
        scene.built.server.authenticator.refuse(&token, fault);
        scene.open(gate);
        let (answer, _) = result_of(&mut client, "c1").await;
        assert_eq!(error_code(&answer), "server_busy", "{gate}: {answer}");
        assert_eq!(scene.rows("unread"), 0, "{gate}: a write that could not check its caller does not happen");
        client.expect_nothing_before_pong().await;
    }
}

/// L1: the call limit ends a call that writes and then loops: `timeout` with the `seq` of the write, and the row stays. The
/// limit is a setting of the scene (50 ms of the clock of the limits); the test moves that clock and measures no time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_call_limit_keeps_the_commit() {
    let scene = Scene::start(4, Duration::ZERO, Duration::from_millis(50)).await;
    let mut alice = scene.alice().await;
    alice.send(call("c1", "notes.loop", &json!({ "title": "kept" }))).await;
    scene.at_mark("mark:loop").await;
    scene.built.timer.advance(Duration::from_millis(200));
    let (answer, _) = result_of(&mut alice, "c1").await;
    assert_eq!(error_code(&answer), "timeout");
    let committed = scene.built.server.database.seq().unwrap();
    assert_eq!(answer["error"]["seq"], committed, "the error has the sequence of the insert: {answer}");
    assert_eq!(scene.rows("kept"), 1, "the write before the limit stays");
}

/// W1: a swap during a call. The call waits at a gate; the generation changes to one without `notes.slow`; the gate opens;
/// the call answers from the old generation. A new call of `notes.slow` is `unknown_function`; the twin `notes.list` runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_swap_during_a_call() {
    let scene = Scene::usual().await;
    let mut alice = scene.alice().await;
    alice.send(call("c1", "notes.slow", &json!({ "gate": "w1", "title": "old" }))).await;
    scene.at_gate("w1").await;
    scene.swap_to(RPC_WITHOUT_SLOW).await;
    scene.open("w1");
    let (answer, _) = result_of(&mut alice, "c1").await;
    assert_eq!(answer["ok"], true, "the call ends in its generation: {answer}");
    assert_eq!(scene.rows("old"), 1);

    alice.send(call("c2", "notes.slow", &json!({ "gate": "w1b", "title": "new" }))).await;
    let (answer, _) = result_of(&mut alice, "c2").await;
    assert_eq!(error_code(&answer), "unknown_function");
    assert_eq!(scene.rows("new"), 0);
    ok_of(&mut alice, "c3", "notes.list", &json!(null)).await;
}

/// B1: no place in the wait is `server_busy`. One place, held by a call at a gate; a second call is refused; after the
/// gate the place is free and the next call runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_place_is_server_busy() {
    let scene = Scene::start(1, Duration::ZERO, Duration::from_secs(60)).await;
    let mut holder = scene.alice().await;
    holder.send(call("h1", "notes.hold", &json!({ "gate": "b1" }))).await;
    scene.at_gate("b1").await;
    let mut other = scene.alice().await;
    other.send(call("o1", "notes.list", &json!(null))).await;
    let (answer, _) = result_of(&mut other, "o1").await;
    assert_eq!(error_code(&answer), "server_busy");
    scene.open("b1");
    let (answer, _) = result_of(&mut holder, "h1").await;
    assert_eq!((answer["ok"].as_bool(), &answer["value"]), (Some(true), &json!("held")), "{answer}");
    scene.built.pool.wait_for_counts(|counts| counts.shared_calls == 0);
    ok_of(&mut other, "o2", "notes.list", &json!(null)).await;
}

/// The `ready` of a new socket of alice on the binary at `port`, and the socket.
async fn alice_on_binary(port: u16, data: &std::path::Path) -> (Client, Value) {
    common::connect_as(port, data, "alice", None).await
}

/// M1: `rpc.maxInFlight` is a setting of the binary. With `--rpc-max-in-flight 2` the `ready` says 2, and a third call that
/// has no answer is `too_many_calls` (the two calls wait at a gate that the test never opens). `ferrobase config show`
/// lists the key with its default 16, and a server with no flag says 16.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rpc_max_in_flight_is_a_setting() {
    let app = server_code::fixture_copy("rpc");
    let data = ferrobase_testlog::private_tempdir();
    let server = common::start_app_with(app.path(), data.path(), &["--rpc-max-in-flight", "2"]);
    let (mut client, ready) = alice_on_binary(server.port(), data.path()).await;
    assert_eq!(ready["limits"]["maxCallsInFlight"], 2, "{ready}");
    for n in 0..3 {
        client.send(call(&format!("c{n}"), "notes.hold", &json!({ "gate": "m1" }))).await;
    }
    // The first frame is the refusal of the third call: the first two were accepted (they wait at the gate, with no
    // answer). With a limit of 1, the refusal of c1 would come before it.
    let (answer, before) = result_of(&mut client, "c2").await;
    assert_eq!(error_code(&answer), "too_many_calls");
    assert!(before.is_empty(), "c0 and c1 were accepted, so no frame comes before the refusal of c2: {before:?}");
    drop(client);
    drop(server);

    let mut command = common::ferrobase(&["config", "show", "--data"]);
    command.arg(data.path()).args(["--public-url", "https://a.example"]);
    let shown = common::guarded_output(&mut command);
    assert!(shown.status.success(), "{}", String::from_utf8_lossy(&shown.stderr));
    let shown = String::from_utf8(shown.stdout).unwrap();
    assert!(shown.lines().any(|line| line == "rpc.maxInFlight = 16  # the default"), "{shown}");

    let other = common::start_app(app.path(), data.path());
    let (_client, ready) = alice_on_binary(other.port(), data.path()).await;
    assert_eq!(ready["limits"]["maxCallsInFlight"], 16, "{ready}");
}

/// G19: a socket with no peer address (the upgrade of the test scene) gives its calls `ctx.client` `null`. The whole value
/// is compared: `value["client"]` is `Null` also when the key is absent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_socket_call_with_no_peer_gives_ctx_client_null() {
    let scene = Scene::usual().await;
    let mut alice = scene.alice().await;
    let answer = ok_of(&mut alice, "c1", "notes.client", &json!(null)).await;
    assert_eq!(answer["value"], json!({ "client": null, "frozen": true }), "{answer}");
}

/// The `ctx.client` of `notes.client` over a socket of alice on the server at `port` of `data`, which sends the header
/// `X-Forwarded-For: 203.0.113.9` at the upgrade.
async fn socket_client(port: u16, data: &std::path::Path) -> Value {
    let token = common::token_for(data, "alice");
    let mut client = Client::connect_raw_with_headers(port, &[("x-forwarded-for", "203.0.113.9")]).await;
    client.send(json!({ "t": "hello", "protocol": ferrobase_sync::protocol::PROTOCOL_VERSION, "token": token })).await;
    let ready = client.next().await;
    assert_eq!(ready["t"], "ready", "{ready}");
    ok_of(&mut client, "c1", "notes.client", &json!(null)).await["value"]["client"].clone()
}

/// The `ctx.client` of `notes.client` through `POST /api/ferrobase/v1/call/notes.client` of the data API as alice, with the
/// header `X-Forwarded-For: 203.0.113.9`.
async fn data_api_client(url: &str, data: &std::path::Path) -> Value {
    let token = common::token_for(data, "alice");
    let http = ferrobase_client_tls::builder().unwrap().no_proxy().build().unwrap();
    let request = http
        .post(format!("{url}/api/ferrobase/v1/call/notes.client"))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-forwarded-for", "203.0.113.9")
        .body("null");
    let answer = guard("the call of the data API", request.send()).await.unwrap();
    assert_eq!(answer.status(), 200);
    let body: Value = guard("the body of the call", answer.json()).await.unwrap();
    body["value"]["client"].clone()
}

/// G19, security: the client address of a call over the socket and over the data API is the peer when the peer is not a
/// trusted proxy (a spoofed `X-Forwarded-For` has no effect), and the forwarded client when it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_client_of_a_call_is_the_peer_unless_a_trusted_proxy_forwards_it() {
    let app = server_code::fixture_copy("rpc");
    let data = ferrobase_testlog::private_tempdir();
    let server = common::start_app_with(app.path(), data.path(), &[]);
    let peer = json!({ "address": "127.0.0.1", "network": "127.0.0.1/32" });
    assert_eq!(socket_client(server.port(), data.path()).await, peer, "the socket of an untrusted peer");
    assert_eq!(data_api_client(&server.url, data.path()).await, peer, "the data API from an untrusted peer");
    drop(server);

    let data = ferrobase_testlog::private_tempdir();
    let server = common::start_app_with(app.path(), data.path(), &["--trusted-proxy", "127.0.0.1/32"]);
    let forwarded = json!({ "address": "203.0.113.9", "network": "203.0.113.9/32" });
    assert_eq!(socket_client(server.port(), data.path()).await, forwarded, "the socket behind a trusted proxy");
    assert_eq!(data_api_client(&server.url, data.path()).await, forwarded, "the data API behind a trusted proxy");
}
