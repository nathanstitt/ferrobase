//! A function of a Rust package that a client calls over the sync socket (plan 2d-1, Task 8, a security task; spec 2d section
//! 8; rulings 10, 15, 16, 17): the test package `fbtest` gives the functions, and the call service runs them with the rules of a
//! JS function: the scope of the function, the rules of the caller for `db()`, the recheck of the caller before each write, the
//! call limit and the commit sequence.
//!
//! The scene (`Scene::start`) is a hub and a socket with the test authenticator (a test ends a session without a message to
//! the hub, as an end that the hub does not know yet), the database of `fbtest`, and the call service with the functions of
//! the package: no pool, no JS. U8 runs the binary: `serve` installs the functions of an active package, and only those.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time. A test waits on a frame or a process line. The gate of
//! `fbtest.slow` is `fbtest.release`, a call. `HANG_GUARD` is a failure path only.
use crate::common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ferrobase::calls_service::{LiveCalls, PoolSource, RustFunctions};
use ferrobase::routes_http::RouteSettings;
use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::{
    Busy, CollectionName, HookCall, HookDeadline, HookError, HookInput, HookOutcome, HookReply, HookSession, HookTable, Op, Operation,
    PackageAccess, PackageName, Peers, Row, ServerCode, TestClock, TxServer, User, Value as RowValue, WriteError,
};
use ferrobase_js::{PackageSecretError, PackageSecrets};
use ferrobase_packages::rust_package::{PackageContext, RustPackage};
use ferrobase_pkg_fbtest::{DECL, Fbtest, Probes};
use ferrobase_sync::auth::SessionKind;
use ferrobase_sync::test_support::{Client, HANG_GUARD, TestAuthenticator, TestServer, start_with_schemas, test_id};
use serde_json::{Value, json};
use zeroize::Zeroizing;

struct NoSecrets;

impl PackageSecrets for NoSecrets {
    fn get(&self, _package: &PackageName, _key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        Ok(None)
    }
}

/// The title that the guard of [`TestCode`] refuses.
const GUARDED: &str = "guarded";
/// The title whose `before` hook waits in the writer until a test releases it.
const HELD: &str = "held";

/// What the `before` hook of [`TestCode`] does for the title `HELD`: it tells the test that the write is in the writer (the
/// write has begun), then waits for the release.
struct Hold {
    started: std::sync::mpsc::Sender<()>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

/// The server code of the scene: a guard that refuses the title `GUARDED`, and a `before` hook that waits for the title `HELD`.
struct TestCode {
    hold: Arc<Hold>,
}

struct TestSession {
    table: HookTable,
    hold: Arc<Hold>,
}

impl HookSession for TestSession {
    fn table(&self) -> &HookTable {
        &self.table
    }

    fn call(&mut self, call: HookCall, _tx: &mut dyn TxServer, _deadline: HookDeadline) -> HookOutcome {
        HookOutcome { reply: self.answer(call), cpu: std::time::Duration::ZERO }
    }
}

impl TestSession {
    fn answer(&self, call: HookCall) -> Result<HookReply, HookError> {
        let HookInput::Before { record, .. } = call.input else { return Ok(HookReply::Done) };
        if record.get("title") == Some(&RowValue::Text(HELD.into())) {
            let _ = self.hold.started.send(());
            let _ = self.hold.release.lock().unwrap().recv();
        }
        Ok(HookReply::Record(record))
    }
}

impl ServerCode for TestCode {
    fn session(&self, _ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        let mut table = HookTable::default();
        let items = CollectionName::parse("fbtest/items").unwrap();
        table.before.insert((items, Operation::Create), vec![0]);
        Ok(Some(Box::new(TestSession { table, hold: self.hold.clone() })))
    }

    fn guard(
        &self,
        _session: &mut dyn HookSession,
        _user: &User,
        _origin: &ferrobase_data::Origin,
        ops: &[Op],
        _old: &[Option<Row>],
    ) -> Result<(), WriteError> {
        for op in ops {
            if let Op::Insert { row, .. } = op
                && row.get("title") == Some(&RowValue::Text(GUARDED.into()))
            {
                return Err(WriteError::Rejected {
                    reason: "guarded".into(),
                    message: "a guard refuses this title".into(),
                    field: Some("title".into()),
                });
            }
        }
        Ok(())
    }
}

/// The ends of the hold of a scene, for the test.
struct Held {
    started: std::sync::mpsc::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
}

/// The served `fbtest` of these tests: a test server with the schema of the package, and the call service with its functions.
struct Scene {
    server: TestServer,
    held: Option<Held>,
    probes: Arc<Probes>,
    /// The clock of the wall limit of a Rust function: the limit comes only when a test moves it.
    clock: TestClock,
    call_limit: Duration,
}

impl Scene {
    /// A scene with the call limit `call_limit`. A Rust function ends at the wall backstop of it on the test clock.
    async fn start(call_limit: Duration) -> Scene {
        let (started_tx, started) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let hold = Arc::new(Hold { started: started_tx, release: std::sync::Mutex::new(release_rx) });
        let code: Arc<dyn ServerCode> = Arc::new(TestCode { hold });
        let schema = DECL.schema.expect("fbtest has a schema");
        let server = start_with_schemas(&[("fbtest", schema, Peers::default())]).await;
        let name = PackageName::parse("fbtest").unwrap();
        let scope = PackageScope {
            package: name.clone(),
            private_tables: Default::default(),
            access: Arc::new(PackageAccess::single(name.clone())),
        };
        let cx = Arc::new(PackageContext::new(
            name.clone(),
            PackageDb::new(server.database.clone(), scope),
            Arc::new(|| None),
            BTreeMap::new(),
            Arc::new(NoSecrets),
            BTreeMap::new(),
        ));
        let functions = RustFunctions::default();
        let fbtest = Fbtest::default();
        functions.install(&name, &cx, fbtest.functions());
        let source: PoolSource = Arc::new(|| None);
        let settings = RouteSettings::standard(call_limit);
        let clock = TestClock::default();
        let calls = LiveCalls::new(source, server.authenticator.clone(), &settings)
            .with_rust(functions)
            .with_code(code)
            .with_clock(Arc::new(clock.clone()));
        server.hub.attach_calls(Arc::new(calls));
        Scene { server, held: Some(Held { started, release }), probes: fbtest.probes(), clock, call_limit }
    }

    /// Moves the test clock to the wall backstop of the call limit, after the limit of the one running call is set.
    async fn pass_the_wall_limit(&self) {
        tokio::time::timeout(HANG_GUARD, self.clock.wait_for_sleepers(1)).await.expect("the call sets its wall limit");
        self.clock.advance(ferrobase_js::call_backstop(self.call_limit));
    }

    /// Waits until the write of a `HELD` item is in the writer, inside its `before` hook.
    async fn until_held(&mut self) {
        let held = self.held.take().expect("one hold for each scene");
        let held = ferrobase_log::spawn_blocking(move || {
            held.started.recv().expect("the hook starts");
            held
        })
        .await
        .unwrap();
        self.held = Some(held);
    }

    /// Lets the held write go on.
    fn release(&self) {
        self.held.as_ref().expect("a hold").release.send(()).expect("the hook waits");
    }

    /// The usual scene: a call limit that no test reaches.
    async fn usual() -> Scene {
        Scene::start(Duration::from_secs(60)).await
    }

    async fn alice(&self) -> Client {
        Client::connect(self.server.port, &test_id("alice")).await
    }

    async fn connect_with(&self, token: &str) -> Client {
        Client::connect_with_token(self.server.port, token).await.0
    }

    /// A socket of alice that has the subscription `s1` on the items.
    async fn subscribed(&self) -> Client {
        let mut alice = self.alice().await;
        subscribe(&mut alice).await;
        alice
    }

    /// The number of rows of `fbtest_items` with the title `title`.
    fn rows(&self, title: &str) -> i64 {
        let title = title.to_string();
        self.server
            .database
            .read_for_tests(move |conn| conn.query_row("SELECT count(*) FROM fbtest_items WHERE title = ?1", [title], |row| row.get(0)))
            .unwrap()
    }
}

/// Subscribes to `fbtest/items` as `s1` and reads the frames until the first answer of it.
async fn subscribe(client: &mut Client) {
    client.send(json!({ "t": "sub", "id": "s1", "collection": "fbtest/items", "where": null })).await;
    loop {
        let frame = client.next().await;
        if frame["id"] == "s1" || frame["sub"] == "s1" {
            break;
        }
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

/// Reads frames until a `change` that holds the row `id`.
async fn until_row(client: &mut Client, id: &str) {
    loop {
        let frame = client.next().await;
        if frame["t"] == "change" && frame.to_string().contains(id) {
            return;
        }
    }
}

fn alice_id() -> String {
    test_id("alice")
}

/// The token of a session of alice, named `session`: a test ends it with `end_session`.
fn session_of(session: &str) -> String {
    TestAuthenticator::token_with(&alice_id(), SessionKind::User, false, session)
}

fn note(id: &str, title: &str) -> Value {
    json!({ "id": test_id(id), "title": title })
}

/// U1: a Rust function answers. `fbtest.echo` gives the text back; an argument of the wrong type is `invalid_request`, and the
/// function does not run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rust_function_answers() {
    let scene = Scene::usual().await;
    let mut alice = scene.alice().await;
    let answer = ok_of(&mut alice, "c1", "fbtest.echo", &json!({ "text": "hello" })).await;
    assert_eq!(answer["value"], json!({ "text": "hello" }));
    assert!(answer["seq"].is_null(), "a function that writes nothing has no sequence: {answer}");

    alice.send(call("c2", "fbtest.echo", &json!({ "text": 1 }))).await;
    let (answer, _) = result_of(&mut alice, "c2").await;
    assert_eq!(error_code(&answer), "invalid_request", "{answer}");
    alice.send(call("c3", "fbtest.nothing", &json!({}))).await;
    let (answer, _) = result_of(&mut alice, "c3").await;
    assert_eq!(error_code(&answer), "unknown_function", "{answer}");
}

/// U2: a write through `db()` has the rules of the caller and gives the commit sequence. The insert of alice passes, with a
/// `seq`, and her subscription has the row and the commit before the answer. An insert that the rule refuses for alice is
/// `rule_denied` with no `seq`, and no row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_caller_write_obeys_the_rules_and_gives_seq() {
    let scene = Scene::usual().await;
    let mut alice = scene.subscribed().await;
    alice.send(call("c1", "fbtest.addNote", &note("n1", "first"))).await;
    let (answer, before) = result_of(&mut alice, "c1").await;
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["value"]["id"], test_id("n1"));
    assert!(answer["seq"].as_u64().is_some(), "the answer has the commit sequence: {answer}");
    assert!(
        before.iter().any(|frame| frame["t"] == "change" && frame.to_string().contains(&test_id("n1"))),
        "the row came first: {before:?}"
    );
    let commit = before.iter().find(|frame| frame["t"] == "commit").unwrap_or_else(|| panic!("no commit frame in {before:?}"));
    assert_eq!(commit["seq"], answer["seq"], "the commit frame of the answer came first");
    assert_eq!(scene.rows("first"), 1);

    alice.send(call("c2", "fbtest.addNote", &note("n2", "locked"))).await;
    let (answer, _) = result_of(&mut alice, "c2").await;
    assert_eq!(error_code(&answer), "rule_denied", "{answer}");
    assert!(answer["error"]["seq"].is_null() && answer["seq"].is_null(), "a refused write has no sequence: {answer}");
    assert_eq!(scene.rows("locked"), 0, "the rule of the caller held");
}

/// U3: a write through `admin()` gives the commit sequence too: the row and the commit come before the answer. It has full
/// authority in the scope of the package: the title that the rule refuses for a caller passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_admin_write_gives_seq() {
    let scene = Scene::usual().await;
    let mut alice = scene.subscribed().await;
    alice.send(call("c1", "fbtest.adminNote", &note("n1", "admin"))).await;
    let (answer, before) = result_of(&mut alice, "c1").await;
    assert_eq!(answer["ok"], true, "{answer}");
    assert!(answer["seq"].as_u64().is_some(), "the answer has the commit sequence: {answer}");
    assert!(
        before.iter().any(|frame| frame["t"] == "change" && frame.to_string().contains(&test_id("n1"))),
        "the row came first: {before:?}"
    );
    let commit = before.iter().find(|frame| frame["t"] == "commit").unwrap_or_else(|| panic!("no commit frame in {before:?}"));
    assert_eq!(commit["seq"], answer["seq"]);
    assert_eq!(scene.rows("admin"), 1);

    ok_of(&mut alice, "c2", "fbtest.adminNote", &note("n2", "locked")).await;
    assert_eq!(scene.rows("locked"), 1, "the package has full authority: no rule of the caller holds");
}

/// U4: a token with the scope `read` only cannot call a `write` function: the hub refuses before the call starts, and the
/// function does not run. Twins: the same token calls a `read` function, and a session calls the `write` function. A `read`
/// function that writes with a read token gets `insufficient_scope` from `db()`, and writes with a session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_token_cannot_call_a_write_function() {
    let scene = Scene::usual().await;
    let mut reader = scene.connect_with(&TestAuthenticator::read_only_api_token(&alice_id(), "r1")).await;
    reader.send(call("c1", "fbtest.addNote", &note("n1", "refused"))).await;
    let (answer, _) = result_of(&mut reader, "c1").await;
    assert_eq!(error_code(&answer), "insufficient_scope", "{answer}");
    assert_eq!(scene.rows("refused"), 0, "the function did not run");
    reader.send(call("c2", "fbtest.adminNote", &note("n2", "refused"))).await;
    let (answer, _) = result_of(&mut reader, "c2").await;
    assert_eq!(error_code(&answer), "insufficient_scope", "{answer}");

    let answer = ok_of(&mut reader, "c3", "fbtest.echo", &json!({ "text": "read" })).await;
    assert_eq!(answer["value"]["text"], "read", "a read function passes with a read token");

    reader.send(call("c4", "fbtest.tryWrite", &note("n3", "try"))).await;
    let (answer, _) = result_of(&mut reader, "c4").await;
    assert_eq!(error_code(&answer), "insufficient_scope", "{answer}");
    assert_eq!(scene.rows("try"), 0, "a read function cannot write with a read token");

    let mut session = scene.alice().await;
    ok_of(&mut session, "c5", "fbtest.addNote", &note("n4", "passes")).await;
    assert_eq!(scene.rows("passes"), 1);
    ok_of(&mut session, "c6", "fbtest.tryWrite", &note("n5", "try")).await;
    assert_eq!(scene.rows("try"), 1, "the twin writes");
}

/// U5: the call limit ends a call that wrote and now waits at the gate: `timeout` with the `seq` of the write, and the row
/// stays. The gate is never opened. The limit is on the test clock: the test moves it after the row of the first write
/// came, and measures no time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_call_limit_keeps_the_commit() {
    let scene = Scene::start(Duration::from_secs(1)).await;
    let mut alice = scene.subscribed().await;
    alice.send(call("c1", "fbtest.slow", &json!({ "id": test_id("n1"), "late": test_id("n2"), "title": "kept" }))).await;
    until_row(&mut alice, &test_id("n1")).await;
    scene.pass_the_wall_limit().await;
    let (answer, _) = result_of(&mut alice, "c1").await;
    assert_eq!(error_code(&answer), "timeout", "{answer}");
    let committed = scene.server.database.seq().unwrap();
    assert_eq!(answer["error"]["seq"], committed, "the error has the sequence of the write: {answer}");
    assert_eq!(scene.rows("kept"), 1, "the write before the limit stays, and the late write did not happen");
}

/// U6: a refusal keeps its reason and field (`rejected`); a code that the whitelist does not know is `server_error` with a
/// fixed text and no detail of the function.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reject_keeps_reason() {
    let scene = Scene::usual().await;
    let mut alice = scene.alice().await;
    alice.send(call("c1", "fbtest.refuse", &json!({}))).await;
    let (answer, _) = result_of(&mut alice, "c1").await;
    assert_eq!(error_code(&answer), "rejected", "{answer}");
    assert_eq!((answer["error"]["reason"].as_str(), answer["error"]["field"].as_str()), (Some("locked"), Some("title")), "{answer}");
    assert_eq!(answer["error"]["message"], "the thing is locked");

    alice.send(call("c2", "fbtest.refuse", &json!({ "code": "weird_code" }))).await;
    let (answer, _) = result_of(&mut alice, "c2").await;
    assert_eq!(error_code(&answer), "server_error", "{answer}");
    assert!(
        !answer.to_string().contains("detail") && !answer.to_string().contains("weird_code"),
        "no text of the function leaves: {answer}"
    );
}

/// A call `slow` of `fbtest.slow` on a socket with the token `token`, until its first row: the call waits at the gate. The
/// ids of the two rows come from `title`, which is also the title of both.
async fn slow_at_gate(scene: &Scene, token: &str, title: &str, swallow: bool) -> Client {
    let mut client = scene.connect_with(token).await;
    subscribe(&mut client).await;
    let (first, late) = (test_id(&format!("{title}f")), test_id(&format!("{title}l")));
    client.send(call("slow", "fbtest.slow", &json!({ "id": first, "late": late, "title": title, "swallow": swallow }))).await;
    until_row(&mut client, &first).await;
    client
}

/// U7 (S3 of Task 5): a session that ends while a call waits. The function wrote, the session ends (the hub gets no message of
/// it), the gate opens, and the late write fails with `session_ended`: nothing more is written, and the socket closes with
/// 4003. The twin: a session that stays gets both rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_ends_during_a_call() {
    let scene = Scene::usual().await;
    let mut opener = scene.alice().await;

    let mut twin = slow_at_gate(&scene, &session_of("stays"), "stayed", false).await;
    ok_of(&mut opener, "o1", "fbtest.release", &json!({})).await;
    let (answer, _) = result_of(&mut twin, "slow").await;
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(scene.rows("stayed"), 2, "a caller that stays writes both rows");

    let leaves = session_of("leaves");
    let mut client = slow_at_gate(&scene, &leaves, "gone", false).await;
    scene.server.authenticator.end_session(&leaves);
    ok_of(&mut opener, "o2", "fbtest.release", &json!({})).await;
    let (answer, _) = result_of(&mut client, "slow").await;
    assert_eq!(error_code(&answer), "session_ended", "{answer}");
    assert_eq!(scene.rows("gone"), 1, "a caller that is gone cannot write the late row");
    assert_eq!(client.close_before_pong().await, Some(4003), "the socket closes with 4003");
}

/// U7, the swallow twin: a handler that ignores the refusal of its late write still gets `session_ended` as its answer, and the
/// socket closes. The late write did not happen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handler_that_swallows_session_ended_does_not_keep_the_socket() {
    let scene = Scene::usual().await;
    let mut opener = scene.alice().await;
    let leaves = session_of("swallows");
    let mut client = slow_at_gate(&scene, &leaves, "swallowed", true).await;
    scene.server.authenticator.end_session(&leaves);
    ok_of(&mut opener, "o1", "fbtest.release", &json!({})).await;
    let (answer, _) = result_of(&mut client, "slow").await;
    assert_eq!(error_code(&answer), "session_ended", "{answer}");
    assert_eq!(scene.rows("swallowed"), 1, "only the write before the end happened");
    assert_eq!(client.close_before_pong().await, Some(4003), "the socket closes with 4003");
}

/// U7, the fault twin: the recheck of a write cannot read the session (a storage fault of the authenticator). That says nothing
/// about the caller, so the write is refused with `server_busy`, and the socket stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fault_of_the_recheck_refuses_the_write_and_keeps_the_socket() {
    use ferrobase_sync::auth::AuthRefusal;

    let scene = Scene::usual().await;
    let mut opener = scene.alice().await;
    let faulty = session_of("faulty");
    let mut client = slow_at_gate(&scene, &faulty, "unread", false).await;
    scene.server.authenticator.refuse(&faulty, AuthRefusal::Storage("the read failed".to_string()));
    ok_of(&mut opener, "o1", "fbtest.release", &json!({})).await;
    let (answer, _) = result_of(&mut client, "slow").await;
    assert_eq!(error_code(&answer), "server_busy", "{answer}");
    assert_eq!(scene.rows("unread"), 1, "the late write did not happen");
    client.expect_nothing_before_pong().await;
}

/// U7, the admin door: a write of `admin()` reads the caller too. The authenticator cannot read the session (a storage
/// fault), so the write of `fbtest.adminNote` is refused with `server_busy`. The twin: the call before the fault writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_admin_write_reads_the_caller_too() {
    use ferrobase_sync::auth::AuthRefusal;

    let scene = Scene::usual().await;
    let faulty = session_of("admin-faulty");
    let mut client = scene.connect_with(&faulty).await;
    ok_of(&mut client, "c1", "fbtest.adminNote", &note("n1", "before")).await;
    scene.server.authenticator.refuse(&faulty, AuthRefusal::Storage("the read failed".to_string()));
    client.send(call("c2", "fbtest.adminNote", &note("n2", "after"))).await;
    let (answer, _) = result_of(&mut client, "c2").await;
    assert_eq!(error_code(&answer), "server_busy", "{answer}");
    assert_eq!(scene.rows("after"), 0, "a caller that cannot be read cannot write through admin()");
    assert_eq!(scene.rows("before"), 1);
}

/// Fix 1: a write of `db()` runs the guards of the server code, as a client write does. The guard refuses the title
/// `guarded` for the caller, with its reason; the twin title passes. `admin()` is the database of the package: no guard.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guard_refuses_a_caller_write() {
    let scene = Scene::usual().await;
    let mut alice = scene.alice().await;
    alice.send(call("c1", "fbtest.addNote", &note("n1", GUARDED))).await;
    let (answer, _) = result_of(&mut alice, "c1").await;
    assert_eq!(error_code(&answer), "rejected", "{answer}");
    assert_eq!(answer["error"]["reason"], "guarded", "{answer}");
    assert_eq!(scene.rows(GUARDED), 0, "the guard held");

    ok_of(&mut alice, "c2", "fbtest.addNote", &note("n2", "unguarded")).await;
    assert_eq!(scene.rows("unguarded"), 1, "the twin passes the guard");

    ok_of(&mut alice, "c3", "fbtest.adminNote", &note("n3", GUARDED)).await;
    assert_eq!(scene.rows(GUARDED), 1, "the package itself has no guard");
}

/// Fix 2: the limit ends a call while its write is in the writer (inside a `before` hook). The write has begun, so the end
/// waits for it: no answer comes while the write waits, the write commits before the answer, and the answer has its `seq`.
/// The test waits on events only: the hook tells that the write began (`until_held`), and a detached watcher of the call
/// tells that the call is over (`over_seen`: the limit dropped the handler and `end` ran). Only then does the test release
/// the write. A call that answered without waiting would answer before the release, with no `seq`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_that_began_at_the_limit_commits_before_the_answer() {
    let mut scene = Scene::start(Duration::from_secs(1)).await;
    let mut alice = scene.alice().await;
    alice.send(call("c1", "fbtest.watchNote", &note("n1", HELD))).await;
    scene.until_held().await;
    scene.pass_the_wall_limit().await;
    tokio::time::timeout(HANG_GUARD, scene.probes.over_seen()).await.expect("the call ends at its limit");
    scene.release();
    let (answer, _) = result_of(&mut alice, "c1").await;
    assert_eq!(error_code(&answer), "timeout", "{answer}");
    assert_eq!(scene.rows(HELD), 1, "the write that began committed");
    assert_eq!(answer["error"]["seq"], scene.server.database.seq().unwrap(), "the answer has the sequence of that commit: {answer}");
}

/// A clone of the call that a handler detached writes after the answer: the write is refused and nothing commits, with the
/// `seq` of the answer unchanged. The twin: a write of the call itself, before its end, commits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_detached_write_after_the_answer_does_not_commit() {
    let scene = Scene::usual().await;
    let mut alice = scene.alice().await;
    let answer = ok_of(&mut alice, "c1", "fbtest.lateNote", &note("n1", "late")).await;
    assert!(answer["seq"].is_null(), "the call itself wrote nothing: {answer}");
    let outcome = tokio::time::timeout(HANG_GUARD, scene.probes.late_outcome()).await.expect("the detached write ends");
    assert_eq!(outcome, "server_error", "the write after the end is refused");
    assert_eq!(scene.rows("late"), 0, "nothing committed after the answer");

    ok_of(&mut alice, "c2", "fbtest.addNote", &note("n2", "inline")).await;
    assert_eq!(scene.rows("inline"), 1, "the twin writes before the end");
}

/// Fix 3: arguments that do not fit give `invalid_request` from the service itself, and a handler that returns that code is
/// `server_error` (the whitelist of a route is as before).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_request_is_the_service_not_the_whitelist() {
    let scene = Scene::usual().await;
    let mut alice = scene.alice().await;
    alice.send(call("c1", "fbtest.addNote", &json!({ "id": 5 }))).await;
    let (answer, _) = result_of(&mut alice, "c1").await;
    assert_eq!(error_code(&answer), "invalid_request", "{answer}");
    assert_eq!(scene.rows("5"), 0);
    alice.send(call("c2", "fbtest.refuse", &json!({ "code": "invalid_request" }))).await;
    let (answer, _) = result_of(&mut alice, "c2").await;
    assert_eq!(error_code(&answer), "server_error", "{answer}");
}

/// The names of the app of a process test.
fn app_naming(names: &[&str]) -> tempfile::TempDir {
    let app = common::example_copy();
    let file = app.path().join("package.json");
    let mut package: Value = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).unwrap(),
        Err(_) => json!({}),
    };
    package["ferrobase"]["packages"] = json!(names);
    std::fs::write(file, package.to_string()).unwrap();
    app
}

/// `ferrobase-test serve` of `app` on `data` with the env `env`, at its ready line.
fn start_binary(app: &Path, data: &Path, env: &[(&str, &str)]) -> common::Server {
    let mut command = common::ferrobase_test(&[
        "serve",
        "--app",
        app.to_str().unwrap(),
        "--data",
        data.to_str().unwrap(),
        "--port",
        "0",
        "--public-url",
        common::PUBLIC_URL,
    ]);
    for (name, value) in env {
        command.env(name, value);
    }
    common::start_command(&mut command)
}

/// U8: the binary installs the functions of an active Rust package only. With no value for the secret `token` the package is
/// inactive and `fbtest.echo` is `unknown_function`; with a value, `serve` gives the function, and a write of the caller has
/// the rules of the caller and the commit sequence, as in the scene above.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_inactive_package_has_no_functions() {
    let app = app_naming(&["fbtest"]);

    let data = ferrobase_testlog::private_tempdir();
    let inactive = start_binary(app.path(), data.path(), &[]);
    let (mut client, _) = common::connect_as(inactive.port(), data.path(), "alice", None).await;
    client.send(call("c1", "fbtest.echo", &json!({ "text": "x" }))).await;
    let (answer, _) = result_of(&mut client, "c1").await;
    assert_eq!(error_code(&answer), "unknown_function", "{answer}");
    drop(client);
    drop(inactive);

    let data = ferrobase_testlog::private_tempdir();
    let active = start_binary(app.path(), data.path(), &[("FERROBASE_PKG_FBTEST_TOKEN", "t1")]);
    let (mut client, _) = common::connect_as(active.port(), data.path(), "alice", None).await;
    let answer = ok_of(&mut client, "c1", "fbtest.echo", &json!({ "text": "x" })).await;
    assert_eq!(answer["value"]["text"], "x");
    let answer = ok_of(&mut client, "c2", "fbtest.addNote", &note("n1", "served")).await;
    assert!(answer["seq"].as_u64().is_some(), "{answer}");
    client.send(call("c3", "fbtest.addNote", &note("n2", "locked"))).await;
    let (answer, _) = result_of(&mut client, "c3").await;
    assert_eq!(error_code(&answer), "rule_denied", "the real rules of the caller hold on the binary: {answer}");
}
