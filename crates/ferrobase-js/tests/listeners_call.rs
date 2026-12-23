//! The listener call (plan 3c-2, Task 5, a security task; spec 7, 8.5 to 8.8): the context, the state that Rust holds,
//! the identity through `ctx.authenticate` and its recheck, `ctx.write` and its frame, the result check, the places of
//! `Class::Listener`, and the failures.
//!
//! Test rules: no sleep, no bound on elapsed time. The pool has a held timer: no limit and no wait ends by real time. A
//! test holds a call at a gate (`__test.wait`) and opens it; it waits on an answer, a count of the pool, a request that the
//! pool recorded, or a log line. `HANG_GUARD` is a failure path only. The input has no random part.
use crate::data_support;
use crate::support;

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::{
    Authority, CollectionName, CommitMark, Database, Durability, Grants, HookTimer, Op, Options, Origin, PackageName, Row, Schema, User,
    Value, test_id,
};
use ferrobase_js::listener_call::{AuthFuture, MAX_STATE_BYTES, MAX_TOKEN_BYTES, WriteFuture};
use ferrobase_js::{
    CallError, CallerCheck, CallerGone, Class, ConnIdentity, EngineCounts, ListenerAnswer, ListenerAuth, ListenerAuthError,
    ListenerCallFailure, ListenerCallInput, ListenerOutput, ListenerSlot, NextFrame, OutputGone, Pool, PoolSettings, Recheck,
    RouteIdentity, RouteScopes, TopCall, TopTarget,
};
use ferrobase_listen::framed::{ByteBudget, HeldFrame, Recorder, Writer};
use support::{HANG_GUARD, TestTimer, bundle, collect_events, job_result, seen, shared_settings, spawn_job, tokio_runtime_with, wait_for};
use zeroize::Zeroizing;

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } } },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        }
    }
}"#;

const PRELUDE: &str = "import { listeners, jobs, db } from 'ferrobase:server'
jobs.define('noop', () => 'ok')
jobs.define('boom', () => { __test.panic() })
";

/// The listener of each test.
const NAME: &str = "notes.hello";

const HOUR: Duration = Duration::from_secs(3600);

fn notes() -> PackageName {
    PackageName::parse("notes").unwrap()
}

fn schema() -> Schema {
    Schema::from_compiled(&notes(), SCHEMA).unwrap()
}

fn user(name: &str) -> User {
    ferrobase_data::test_user(test_id(name), "member")
}

fn settings() -> PoolSettings {
    PoolSettings { route_calls: 8, listener_calls: 4, ..shared_settings(1, 16) }
}

/// The recheck of one identity: the test makes the user gone, or makes the check fail (a fault).
struct Switch {
    user: User,
    scopes: Option<RouteScopes>,
    gone: AtomicBool,
    fault: AtomicBool,
}

impl CallerCheck for Switch {
    fn check(&self) -> Result<RouteIdentity, CallerGone> {
        if self.fault.load(Ordering::SeqCst) {
            return Err(CallerGone::Fault);
        }
        if self.gone.load(Ordering::SeqCst) {
            return Err(CallerGone::Ended);
        }
        Ok(RouteIdentity { user: self.user.clone(), scopes: self.scopes, mark: None, session: None, recheck: None })
    }
}

/// The fake bearer check: it knows the tokens `alice-token`, `alice-read` (read only), `alice-write` (write only),
/// `alice-marked` (an impersonation session with a mark) and `bob-token`. It counts the tokens that it checked and the
/// failures that Rust refused before the check.
struct Tokens {
    known: BTreeMap<&'static str, (Arc<Switch>, Option<CommitMark>)>,
    asked: AtomicUsize,
    refused: AtomicUsize,
}

impl ListenerAuth for Tokens {
    fn authenticate(&self, token: Zeroizing<String>, _peer: IpAddr) -> AuthFuture {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let found = self.known.get(token.as_str()).cloned();
        Box::pin(async move {
            let (switch, mark) = found.ok_or(ListenerAuthError::Invalid)?;
            Ok(ConnIdentity { user: switch.user.clone(), scopes: switch.scopes, recheck: Recheck(switch), mark })
        })
    }

    fn refused(&self, _peer: IpAddr) {
        self.refused.fetch_add(1, Ordering::SeqCst);
    }
}

impl Tokens {
    /// The tokens checked and the failures refused before the check, so far.
    fn counts(&self) -> (usize, usize) {
        (self.asked.load(Ordering::SeqCst), self.refused.load(Ordering::SeqCst))
    }
}

/// The output of a connection over a recording `Writer` of `ferrobase-listen`.
struct Out(Writer);

impl ListenerOutput for Out {
    fn write<'a>(&'a self, bytes: &'a [u8]) -> WriteFuture<'a> {
        Box::pin(async move { self.0.write(bytes).await.map_err(|_| OutputGone) })
    }
}

/// An output that keeps each write as one piece, with no buffer limit.
#[derive(Default)]
struct Pieces(Mutex<Vec<Vec<u8>>>);

impl ListenerOutput for Pieces {
    fn write<'a>(&'a self, bytes: &'a [u8]) -> WriteFuture<'a> {
        self.0.lock().unwrap().push(bytes.to_vec());
        Box::pin(async { Ok(()) })
    }
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    runtime: tokio::runtime::Runtime,
    events: support::Events,
    alice: Arc<Switch>,
    auth: Arc<Tokens>,
}

/// One connection: its slot, the bytes that its calls wrote, and the state that Rust keeps for it.
struct Conn {
    slot: Arc<ListenerSlot>,
    recorder: Recorder,
    state: Option<String>,
    peer: String,
}

impl Conn {
    /// The bytes that the calls wrote since the last read, as text.
    fn written(&self) -> String {
        String::from_utf8(self.recorder.take()).unwrap()
    }
}

fn server(code: &str) -> Server {
    server_with(code, settings())
}

fn server_with(code: &str, settings: PoolSettings) -> Server {
    server_timed(code, settings, TestTimer::held())
}

/// As `server_with`, with the clock `timer` for the limits of the pool and of the database.
fn server_timed(code: &str, settings: PoolSettings, timer: Arc<dyn HookTimer>) -> Server {
    let events = collect_events();
    let mut bundle = bundle(&format!("{PRELUDE}{code}"));
    bundle.grants.set(notes(), Grants { listen: vec!["hello".to_string(), "other".to_string()], ..Grants::app_code() });
    let pool = match Pool::start_with_timer(bundle, Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer.clone(),
        on_commit: Box::new(pool.after_listener()),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    let runtime = tokio_runtime_with(&events);
    let switch = |user: User, scopes| Arc::new(Switch { user, scopes, gone: AtomicBool::new(false), fault: AtomicBool::new(false) });
    let alice = switch(self::user("alice"), None);
    let acting = User {
        session: ferrobase_data::SessionValues { kind: ferrobase_data::SessionKindValue::Impersonation, mfa: false },
        ..self::user("alice")
    };
    let mark = CommitMark { session: "s1".into(), actor: test_id("root").into(), user: test_id("alice").into() };
    let known = BTreeMap::from([
        ("alice-token", (alice.clone(), None)),
        ("alice-read", (switch(self::user("alice"), Some(RouteScopes { read: true, write: false })), None)),
        ("alice-write", (switch(self::user("alice"), Some(RouteScopes { read: false, write: true })), None)),
        ("alice-marked", (switch(acting, None), Some(mark))),
        ("bob-token", (switch(self::user("bob"), None), None)),
    ]);
    let auth = Arc::new(Tokens { known, asked: AtomicUsize::new(0), refused: AtomicUsize::new(0) });
    Server { _dir: dir, db, pool, runtime, events, alice, auth }
}

impl Server {
    /// A new connection whose output takes bytes from `budget`.
    fn conn_with(&self, budget: Arc<ByteBudget>) -> Conn {
        let (writer, recorder) = Writer::recording(budget);
        self.conn_to(Arc::new(Out(writer)), recorder)
    }

    /// A new connection whose calls write to `output`; `recorder` reads nothing then.
    fn conn_to(&self, output: Arc<dyn ListenerOutput>, recorder: Recorder) -> Conn {
        let slot = Arc::new(ListenerSlot::new(output, self.auth.clone()));
        Conn { slot, recorder, state: None, peer: "127.0.0.1:5000".to_string() }
    }

    fn conn(&self) -> Conn {
        self.conn_with(ByteBudget::new(16 * 1024 * 1024))
    }

    fn input(conn: &Conn, frame: Option<Bytes>) -> ListenerCallInput {
        ListenerCallInput {
            listener: NAME.to_string(),
            connection: "conn-1".to_string(),
            peer: conn.peer.clone(),
            state: conn.state.clone(),
            frame,
        }
    }

    /// One call with `frame` (`None`: `onConnect`) and a wait of `wait`; a valid result's state is kept for the next.
    fn call_with(&self, conn: &mut Conn, frame: Option<Bytes>, wait: Duration) -> Result<ListenerAnswer, ListenerCallFailure> {
        let (hold, entry) = self.pool.hold_listener(NAME).expect("the generation defines the listener");
        let input = Server::input(conn, frame);
        let (pool, slot) = (self.pool.clone(), conn.slot.clone());
        let result = self.runtime.block_on(async move {
            let call = pool.listener_call(&hold, &entry, input, slot, HOUR, wait);
            tokio::time::timeout(HANG_GUARD, call).await.expect("the listener call ended")
        });
        if let Ok(ListenerAnswer { state: Some(state), .. }) = &result {
            conn.state = Some(state.clone());
        }
        result
    }

    fn call(&self, conn: &mut Conn, frame: &str) -> Result<ListenerAnswer, ListenerCallFailure> {
        self.call_with(conn, Some(Bytes::copy_from_slice(frame.as_bytes())), HOUR)
    }

    /// The same call on a task: the test goes on while it runs.
    fn spawn(&self, conn: &Conn, frame: &str) -> tokio::task::JoinHandle<Result<ListenerAnswer, ListenerCallFailure>> {
        let input = Server::input(conn, Some(Bytes::copy_from_slice(frame.as_bytes())));
        let (pool, slot) = (self.pool.clone(), conn.slot.clone());
        ferrobase_log::spawn_on(self.runtime.handle(), async move {
            let (hold, entry) = pool.hold_listener(NAME).expect("the generation defines the listener");
            pool.listener_call(&hold, &entry, input, slot, HOUR, HOUR).await
        })
    }

    fn join(
        &self,
        task: tokio::task::JoinHandle<Result<ListenerAnswer, ListenerCallFailure>>,
    ) -> Result<ListenerAnswer, ListenerCallFailure> {
        self.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, task).await.expect("the call ended").unwrap() })
    }

    fn insert(&self, id: &str, title: &str, owner: &str) {
        let row: Row = [
            ("id".to_string(), Value::Text(test_id(id))),
            ("title".to_string(), Value::Text(title.to_string())),
            ("owner".to_string(), Value::Text(owner.to_string())),
        ]
        .into();
        let collection = CollectionName::parse("notes/notes").unwrap();
        self.db.write_as(&Authority::Full, vec![Op::Insert { collection, row }]).unwrap();
    }

    fn count_notes_of(&self, owner: &str) -> i64 {
        let owner = owner.to_string();
        self.db
            .read_for_tests(move |conn| conn.query_row("SELECT count(*) FROM \"notes_notes\" WHERE owner = ?1", [owner], |row| row.get(0)))
            .unwrap()
    }
}

fn empty() -> ListenerAnswer {
    ListenerAnswer { state: None, next: NextFrame::Line, close: false }
}

/// The definition of `notes.hello` with `onFrame` as the body of `async (frame, ctx) => { ... }`, where `line` is the
/// frame as text.
fn on_frame(body: &str) -> String {
    format!(
        "listeners.define('notes.hello', {{ port: 7000, maxFrame: 100, async onFrame(frame, ctx) {{ const line = new TextDecoder().decode(frame)\n{body}\n}} }})\n"
    )
}

/// The frames of D4 to D8: `AUTH <token>`, `WHO` (the user and the read of `ctx.db`), `MAKE` (a write of `ctx.db`).
const IDENTITY: &str = "if (line.startsWith('AUTH ')) {
    try { const user = await ctx.authenticate(line.slice(5)); await ctx.write('OK ' + user.id) } catch (error) { await ctx.write(error.code) }
    return
}
if (line === 'WHO') {
    let read
    try { read = (await ctx.db.find('notes/notes', {})).map((row) => row.title).join(',') } catch (error) { read = error.code }
    await ctx.write(JSON.stringify({ user: ctx.user, read }))
    return
}
if (line.startsWith('MAKE')) {
    if (line === 'MAKE held') await __test.wait('make')
    try { await ctx.db.create('notes/notes', { owner: ctx.user.id, title: 'made' }); await ctx.write('made') } catch (error) { await ctx.write(error.code) }
    return
}";

/// D1 (B2): `onConnect` writes and sets the state and the next frame; the context has each member of spec 7, frozen.
#[test]
fn on_connect_writes_and_sets_state() {
    let server = server(
        "listeners.define('notes.hello', { port: 7000, maxFrame: 100,
    async onConnect(ctx) {
        await ctx.write('HELLO\\r\\n')
        const seen = { frozen: Object.isFrozen(ctx), listener: ctx.listener, connection: ctx.connection, peer: ctx.peer.address,
            tls: ctx.tls, user: ctx.user, state: ctx.state, admin: typeof ctx.admin.db.find, keys: Object.keys(ctx).sort().join(',') }
        return { state: { greeted: true, seen }, next: { bytes: 3 } }
    },
    onFrame() {},
})\n",
    );
    let mut conn = server.conn();
    let answer = server.call_with(&mut conn, None, HOUR).unwrap();
    assert_eq!(conn.written(), "HELLO\r\n");
    assert_eq!((answer.next.clone(), answer.close), (NextFrame::Bytes(3), false));
    let state: serde_json::Value = serde_json::from_str(answer.state.as_deref().unwrap()).unwrap();
    assert_eq!(
        state,
        serde_json::json!({
            "greeted": true,
            "seen": {
                "frozen": true, "listener": NAME, "connection": "conn-1", "peer": "127.0.0.1:5000", "tls": null, "user": null,
                "state": null, "admin": "function", "keys": "admin,authenticate,connection,db,listener,peer,state,tls,user,write"
            }
        })
    );
    let captured = server.events.captured();
    let spans = captured.spans_named("ferrobase.listener");
    assert_eq!(spans.len(), 1, "{:?}", captured.spans);
    assert_eq!(spans[0].fields.get("call").map(String::as_str), Some("connect"));
    assert_eq!(spans[0].fields.get("listener").map(String::as_str), Some(NAME));
    assert_eq!(spans[0].fields.get("outcome").map(String::as_str), Some("ok"));
}

/// D2 (spec 8.15, test 3): three calls; each sees the state of the call before; a call with no `state` keeps it.
#[test]
fn the_state_goes_to_the_next_call() {
    let server = server(&on_frame(
        "const n = ctx.state === null ? 0 : ctx.state.n
await ctx.write(String(n))
if (line === 'keep') return
return { state: { n: n + 1 } }",
    ));
    let mut conn = server.conn();
    assert_eq!(server.call(&mut conn, "inc").unwrap().state.as_deref(), Some(r#"{"n":1}"#));
    assert_eq!(server.call(&mut conn, "keep").unwrap(), empty(), "a call with no state keeps the one there");
    assert_eq!(conn.state.as_deref(), Some(r#"{"n":1}"#));
    assert_eq!(server.call(&mut conn, "inc").unwrap().state.as_deref(), Some(r#"{"n":2}"#));
    assert_eq!(conn.written(), "011");
}

/// D3 (spec 8.15, test 3): a state of 64 KiB of JSON passes; one byte more is `Invalid("state")` with one warn line.
#[test]
fn a_state_over_64_kib_is_invalid() {
    let server = server(&on_frame("return { state: 'a'.repeat(Number(line)) }"));
    let mut conn = server.conn();
    // The JSON of a text has its two quotes.
    let at_limit = MAX_STATE_BYTES - 2;
    let answer = server.call(&mut conn, &at_limit.to_string()).unwrap();
    assert_eq!(answer.state.map(|state| state.len()), Some(MAX_STATE_BYTES));
    assert!(server.events.named("listener_result_invalid").is_empty());
    let over = server.call(&mut conn, &(at_limit + 1).to_string());
    assert_eq!(over, Err(ListenerCallFailure::Invalid("state".to_string())));
    let lines = server.events.named("listener_result_invalid");
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].level, tracing::Level::WARN);
    assert_eq!(lines[0].field("member"), Some("state"));
    assert_eq!(conn.state.map(|state| state.len()), Some(MAX_STATE_BYTES), "a wrong result keeps no state");
}

/// D3b (spec 8.5): each wrong result names its member; the twins at the limits pass.
#[test]
fn a_wrong_result_names_its_member() {
    let server = server(&on_frame(
        "const results = {
    nul: null, num: 5, list: [1], foo: { foo: 1 }, bytes0: { next: { bytes: 0 } }, bytes101: { next: { bytes: 101 } },
    untilEmpty: { next: { until: '' } }, untilCr: { next: { until: 'a\\r' } }, untilLong: { next: { until: 'a'.repeat(65) } },
    closeText: { close: 'yes' }, stateFn: { state: { f: () => 1 } }, lines: { next: 'lines' },
    bytes100: { next: { bytes: 100 } }, until64: { next: { until: '.'.repeat(64) } }, close: { close: true }, line: { next: 'line' },
}
return results[line]",
    ));
    let mut conn = server.conn();
    let wrong = [
        ("nul", "$"),
        ("num", "$"),
        ("list", "$"),
        ("foo", "foo"),
        ("bytes0", "next"),
        ("bytes101", "next"),
        ("untilEmpty", "next"),
        ("untilCr", "next"),
        ("untilLong", "next"),
        ("closeText", "close"),
        ("stateFn", "state"),
        ("lines", "next"),
    ];
    for (frame, member) in wrong {
        assert_eq!(server.call(&mut conn, frame), Err(ListenerCallFailure::Invalid(member.to_string())), "{frame}");
    }
    assert_eq!(server.events.named("listener_result_invalid").len(), wrong.len());
    assert_eq!(server.call(&mut conn, "bytes100").unwrap().next, NextFrame::Bytes(100));
    assert_eq!(server.call(&mut conn, "until64").unwrap().next, NextFrame::Until(vec![b'.'; 64]));
    assert!(server.call(&mut conn, "close").unwrap().close);
    assert_eq!(server.call(&mut conn, "line").unwrap(), empty());
    assert_eq!(server.call(&mut conn, "none").unwrap(), empty(), "undefined is the empty result");
}

/// D4 (spec 8.15, test 5, first half): before `authenticate`, `ctx.db` throws; a wrong token throws `invalid_token`; after
/// a good one, the next call reads with the rules of the user.
#[test]
fn authenticate_then_db_reads_with_the_rules() {
    let server = server(&on_frame(IDENTITY));
    server.insert("a1", "alice note", &test_id("alice"));
    server.insert("b1", "bob note", &test_id("bob"));
    let mut conn = server.conn();
    server.call(&mut conn, "WHO").unwrap();
    assert_eq!(conn.written(), r#"{"user":null,"read":"unavailable_here"}"#);
    server.call(&mut conn, "AUTH wrong-token").unwrap();
    assert_eq!(conn.written(), "invalid_token");
    assert_eq!(conn.slot.identity(), None);
    server.call(&mut conn, "AUTH alice-token").unwrap();
    assert_eq!(conn.written(), format!("OK {}", test_id("alice")));
    server.call(&mut conn, "WHO").unwrap();
    assert_eq!(conn.written(), format!(r#"{{"user":{{"id":"{}","role":"member"}},"read":"alice note"}}"#, test_id("alice")));
    assert_eq!(conn.state, None, "the identity is not in the state");
    // A later authenticate replaces the identity.
    server.call(&mut conn, "AUTH bob-token").unwrap();
    server.call(&mut conn, "WHO").unwrap();
    assert_eq!(conn.written(), format!(r#"OK {bob}{{"user":{{"id":"{bob}","role":"member"}},"read":"bob note"}}"#, bob = test_id("bob")));
}

/// `ctx.db.read` of a listener call (ruling 25 of plan user-sql-read): with no user it is `unavailable_here`, also in the
/// call of the authenticate (its context has no user yet); after
/// `authenticate` it reads with SQL as the user, with the rules of the user.
#[test]
fn a_listener_call_with_a_user_reads_with_sql() {
    let server = server(&on_frame(
        "if (line.startsWith('AUTH ')) {
    await ctx.authenticate(line.slice(5))
    try { await ctx.db.read(async () => 'read'); await ctx.write('read') } catch (error) { await ctx.write('same call: ' + error.code) }
    return
}
let read
try {
    read = (await ctx.db.read(async (read) => read.all(read.sql`SELECT title FROM ${read.table('notes/notes')} AS n ORDER BY title`)))
        .map((row) => row.title).join(',')
} catch (error) { read = error.code }
await ctx.write(read)",
    ));
    server.insert("a1", "alice note", &test_id("alice"));
    server.insert("b1", "bob note", &test_id("bob"));
    let mut conn = server.conn();
    server.call(&mut conn, "SQL").unwrap();
    assert_eq!(conn.written(), "unavailable_here");
    server.call(&mut conn, "AUTH alice-token").unwrap();
    assert_eq!(conn.written(), "same call: unavailable_here", "ctx.db of the call of the authenticate has no user");
    server.call(&mut conn, "SQL").unwrap();
    assert_eq!(conn.written(), "alice note");
}

/// D4b (spec 8.8): a token that may not write gets `insufficient_scope` for a write of `ctx.db`; the twin writes.
#[test]
fn a_read_only_token_cannot_write() {
    let server = server(&on_frame(IDENTITY));
    let mut conn = server.conn();
    server.call(&mut conn, "AUTH alice-read").unwrap();
    server.call(&mut conn, "MAKE").unwrap();
    assert!(conn.written().ends_with("insufficient_scope"));
    assert_eq!(server.count_notes_of(&test_id("alice")), 0);
    let mut twin = server.conn();
    server.call(&mut twin, "AUTH alice-token").unwrap();
    server.call(&mut twin, "MAKE").unwrap();
    assert!(twin.written().ends_with("made"));
    assert_eq!(server.count_notes_of(&test_id("alice")), 1);
}

/// Fix H ruling R8: `ctx.authenticate` of a valid token with no `read` scope throws `insufficient_scope`; the connection
/// keeps the identity it had (none, or an earlier user), and no throttle failure is counted (the token is valid). The
/// twin: `alice-token` reads.
#[test]
fn a_token_with_no_read_scope_cannot_sign_in() {
    let server = server(&on_frame(IDENTITY));
    server.insert("a1", "alice note", &test_id("alice"));
    let mut conn = server.conn();
    let (_, refused) = server.auth.counts();
    server.call(&mut conn, "AUTH alice-write").unwrap();
    assert!(conn.written().ends_with("insufficient_scope"));
    assert_eq!(conn.slot.identity(), None);
    server.call(&mut conn, "WHO").unwrap();
    assert_eq!(conn.written(), r#"{"user":null,"read":"unavailable_here"}"#);
    assert_eq!(server.auth.counts().1, refused, "a valid token is no throttle failure");

    let mut twin = server.conn();
    server.call(&mut twin, "AUTH alice-token").unwrap();
    server.call(&mut twin, "AUTH alice-write").unwrap();
    assert!(twin.written().ends_with("insufficient_scope"));
    server.call(&mut twin, "WHO").unwrap();
    assert_eq!(twin.written(), format!(r#"{{"user":{{"id":"{}","role":"member"}},"read":"alice note"}}"#, test_id("alice")));
}

/// D5 (spec 8.15, test 6): a state that names another user changes nothing: `ctx.user` stays null, `ctx.db` throws, and
/// Rust refuses a request of the view `route` that names that user. The twin: with that user signed in, Rust reads.
#[test]
fn a_state_cannot_forge_a_user() {
    let server = server(&on_frame(&format!(
        "if (line === 'FORGE') return {{ state: {{ user: {{ id: '{bob}', role: 'admin' }}, userId: '{bob}' }} }}
if (line.startsWith('AUTH ')) {{ await ctx.authenticate(line.slice(5)); return }}
let read
try {{ read = (await ctx.db.find('notes/notes', {{}})).length }} catch (error) {{ read = error.code }}
const raw = JSON.parse(await __test.request(JSON.stringify({{ op: 'get', name: 'x', view: 'route', as: ctx.state.user, collection: 'notes/notes', id: '{note}' }})))
await ctx.write(JSON.stringify({{ user: ctx.user, read, raw: raw.error === undefined ? raw.record.title : raw.error.code }}))",
        bob = test_id("bob"),
        note = test_id("b1"),
    )));
    server.insert("b1", "bob note", &test_id("bob"));
    let mut conn = server.conn();
    server.call(&mut conn, "FORGE").unwrap();
    server.call(&mut conn, "READ").unwrap();
    assert_eq!(conn.written(), r#"{"user":null,"read":"unavailable_here","raw":"unavailable_here"}"#);
    assert_eq!(conn.slot.identity(), None);
    // The twin: the same state, with bob signed in.
    server.call(&mut conn, "AUTH bob-token").unwrap();
    server.call(&mut conn, "READ").unwrap();
    assert_eq!(conn.written(), format!(r#"{{"user":{{"id":"{}","role":"member"}},"read":1,"raw":"bob note"}}"#, test_id("bob")));
}

/// D6 (spec 8.15, test 5): a revoke between two calls: the recheck before the next call drops the identity, and that call
/// has `ctx.user` null and a `ctx.db` that throws. The twin: with no revoke, the user stays.
#[test]
fn a_revoke_between_calls_clears_the_user() {
    let server = server(&on_frame(IDENTITY));
    let mut conn = server.conn();
    server.call(&mut conn, "AUTH alice-token").unwrap();
    server.call(&mut conn, "WHO").unwrap();
    assert_eq!(conn.written(), format!(r#"OK {alice}{{"user":{{"id":"{alice}","role":"member"}},"read":""}}"#, alice = test_id("alice")));
    server.alice.gone.store(true, Ordering::SeqCst);
    server.call(&mut conn, "WHO").unwrap();
    assert_eq!(conn.written(), r#"{"user":null,"read":"unavailable_here"}"#);
    assert_eq!(conn.slot.identity(), None);
    assert_eq!(server.events.named("session_ended").len(), 1);
}

/// D7 (spec 8.15, test 5): a disable during a call: the next write of the call fails with `session_ended`, the call ends
/// `SessionEnded` though it caught the refusal, and the connection has no identity. The twin: a user that stays writes.
#[test]
fn a_disable_during_a_call_fails_the_next_write() {
    let server = server(&on_frame(IDENTITY));
    let mut conn = server.conn();
    server.call(&mut conn, "AUTH alice-token").unwrap();
    assert_eq!(server.call(&mut conn, "MAKE").unwrap(), empty());
    assert_eq!(conn.written(), format!("OK {}made", test_id("alice")));
    let held = server.spawn(&conn, "MAKE held");
    seen(&server.pool, "wait:make");
    server.alice.gone.store(true, Ordering::SeqCst);
    server.pool.open_for_tests("make");
    assert_eq!(server.join(held), Err(ListenerCallFailure::SessionEnded));
    assert_eq!(conn.written(), "session_ended");
    assert_eq!(conn.slot.identity(), None);
    assert_eq!(server.count_notes_of(&test_id("alice")), 1, "the write of a caller that is gone does not happen");
}

/// D8 (ruling 16, spec 8.5): in the writer scope, `ctx.write` and `ctx.authenticate` throw `unavailable_here`; the twin
/// outside the transaction writes.
#[test]
fn write_in_a_transaction_is_unavailable_here() {
    let server = server(&on_frame(
        "const codes = []
await ctx.admin.db.transaction(async () => {
    try { await ctx.write('in') } catch (error) { codes.push(error.code) }
    try { await ctx.authenticate('alice-token') } catch (error) { codes.push(error.code) }
})
await ctx.write(codes.join(','))",
    ));
    let mut conn = server.conn();
    assert_eq!(server.call(&mut conn, "TX").unwrap(), empty());
    assert_eq!(conn.written(), "unavailable_here,unavailable_here");
    assert_eq!(conn.slot.identity(), None);
}

/// D9 (spec 8.15, test 8): with the `listener_calls` place held by a gate, a call with a wait of 0 is `Busy` with one warn
/// line; an `after` run still gets a place. The twin: when the gate opens, a call with a wait of 0 runs.
#[test]
fn listener_places() {
    let server = server_with(
        &on_frame("if (line === 'hold') await __test.wait('d9')\nawait ctx.write(line)"),
        PoolSettings { listener_calls: 1, ..settings() },
    );
    let first = server.conn();
    let held = server.spawn(&first, "hold");
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    let mut second = server.conn();
    assert_eq!(server.call_with(&mut second, Some(Bytes::from_static(b"next")), Duration::ZERO), Err(ListenerCallFailure::Busy));
    let busy = server.events.named("listener_busy");
    assert_eq!(busy.len(), 1);
    assert_eq!(busy[0].level, tracing::Level::WARN);
    let pool = server.pool.clone();
    let after =
        server.runtime.block_on(async move { tokio::time::timeout(HANG_GUARD, pool.place(Class::After)).await.ok().flatten().is_some() });
    assert!(after, "an after run must find a place while the listener calls hold theirs");
    server.pool.open_for_tests("d9");
    assert_eq!(server.join(held), Ok(empty()));
    assert_eq!(first.written(), "hold");
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    assert_eq!(server.call_with(&mut second, Some(Bytes::from_static(b"next")), Duration::ZERO), Ok(empty()));
    assert_eq!(second.written(), "next");
}

/// D9b (ruling 11): route calls and listener calls share one half of the places; with the half held by listener calls, a
/// route call finds no place, and an `after` run finds one. The twin: with the half free, a route call finds a place.
#[test]
fn listener_calls_and_route_calls_share_one_half() {
    let server =
        server_with(&on_frame("await __test.wait(line)"), PoolSettings { route_calls: 2, listener_calls: 2, after_calls: 2, ..settings() });
    let (one, two) = (server.conn(), server.conn());
    let first = server.spawn(&one, "h1");
    let second = server.spawn(&two, "h2");
    wait_for(&server.pool, |counts| counts.shared_calls == 2);
    let pool = server.pool.clone();
    let (route, after) = server.runtime.block_on(async move {
        let route = tokio::time::timeout(Duration::ZERO, pool.place(Class::Route)).await.ok().flatten();
        let after = tokio::time::timeout(HANG_GUARD, pool.place(Class::After)).await.ok().flatten();
        (route.is_some(), after.is_some())
    });
    assert!(!route, "a route call must find no place while listener calls hold the half");
    assert!(after, "an after run must find a place");
    server.pool.open_for_tests("h1");
    server.pool.open_for_tests("h2");
    assert_eq!(server.join(first), Ok(empty()));
    assert_eq!(server.join(second), Ok(empty()));
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    let pool = server.pool.clone();
    let route = server.runtime.block_on(async move { tokio::time::timeout(Duration::ZERO, pool.place(Class::Route)).await.ok().flatten() });
    assert!(route.is_some());
}

/// D9c: `listener_calls` is a quarter of the places by default, the wait 5 s, and 0 is refused.
#[test]
fn the_default_listener_calls_are_a_quarter_of_the_places_and_zero_is_refused() {
    let defaults = PoolSettings::default();
    assert_eq!(defaults.listener_calls, defaults.quarter_of_the_places());
    assert_eq!(defaults.listener_wait, Duration::from_secs(5));
    let refused =
        Pool::start_with_timer(bundle(PRELUDE), Arc::new(schema()), PoolSettings { listener_calls: 0, ..settings() }, TestTimer::held());
    match refused {
        Err(error) => assert_eq!(error.code(), "settings", "{error}"),
        Ok(_) => panic!("listener_calls 0 must be refused"),
    }
    assert!(
        Pool::start_with_timer(bundle(PRELUDE), Arc::new(schema()), PoolSettings { listener_calls: 1, ..settings() }, TestTimer::held())
            .is_ok()
    );
}

/// D10 (spec 8.15, test 4): a panic of another call restarts the shared thread; the state that Rust holds goes to the next
/// call of the connection.
#[test]
fn a_thread_restart_keeps_the_state() {
    let server = server(&on_frame(
        "if (line === 'set') return { state: { kept: 'yes' } }\nawait ctx.write(ctx.state === null ? 'none' : ctx.state.kept)",
    ));
    let mut conn = server.conn();
    server.call(&mut conn, "set").unwrap();
    let boom = spawn_job(&server.runtime, &server.pool, "boom", HOUR);
    assert_eq!(job_result(&boom, "boom"), Err(CallError::Recreated("panic")));
    wait_for(&server.pool, |counts| counts.shared_recreations >= 1);
    assert_eq!(server.call(&mut conn, "read").unwrap(), empty());
    assert_eq!(conn.written(), "yes");
}

/// D11 (spec 8.7): a `write` that the call did not await is work in flight: the call fails `Floating`. The twin awaits.
#[test]
fn an_unawaited_write_fails_the_call() {
    let server = server(&on_frame("if (line === 'float') { ctx.write('x'); return }\nawait ctx.write('y')"));
    let mut conn = server.conn();
    assert_eq!(server.call(&mut conn, "float"), Err(ListenerCallFailure::Failed(CallError::Floating)));
    assert_eq!(server.events.named("listener_call_failed").len(), 1);
    assert_eq!(server.call(&mut conn, "await"), Ok(empty()));
    assert!(conn.written().ends_with('y'));
}

/// D12 (the carry of Task 3): the frame leaves the byte budget when its bytes are in the JS heap, before the handler runs:
/// a call that writes as many bytes as its frame holds, with a budget of the size of the frame, does not wait on its own
/// frame. The budget is full again when the output is read.
#[test]
fn a_call_that_writes_does_not_wait_on_its_own_frame() {
    let server = server(&on_frame("await ctx.write(frame)"));
    let budget = ByteBudget::new(8);
    let mut conn = server.conn_with(budget.clone());
    let reserved = server.runtime.block_on(budget.reserve(8));
    let frame = HeldFrame::new(b"12345678".to_vec(), reserved);
    assert_eq!(budget.free(), 0, "the frame holds the whole budget");
    assert_eq!(server.call_with(&mut conn, Some(Bytes::from_owner(frame)), HOUR), Ok(empty()));
    assert_eq!(conn.written(), "12345678");
    assert_eq!(budget.free(), 8);
}

/// D13 (ruling 16): a listener request outside a listener call has no connection: `unavailable_here`. The twin: the same
/// raw request in a listener call is served.
#[test]
fn a_listener_request_outside_a_listener_call_is_unavailable_here() {
    let raw = r#"JSON.parse(await __test.request(JSON.stringify({ op: 'listener.write', h: 1 })))"#;
    let auth = r#"JSON.parse(await __test.request(JSON.stringify({ op: 'listener.authenticate', h: 2, token: 'alice-token' })))"#;
    let server = server(&format!(
        "jobs.define('outside', async () => ({{ write: {raw}, auth: {auth} }}))\n{}",
        on_frame(&format!("await ctx.write(JSON.stringify({raw}))"))
    ));
    let outside = server.runtime.block_on(server.pool.run_for_tests("outside", "null")).unwrap();
    let outside: serde_json::Value = serde_json::from_str(&outside).unwrap();
    assert_eq!(outside["write"]["error"]["code"], "unavailable_here", "{outside}");
    assert_eq!(outside["auth"]["error"]["code"], "unavailable_here", "{outside}");
    let mut conn = server.conn();
    server.call(&mut conn, "RAW").unwrap();
    assert_eq!(conn.written(), r#"{"done":true}"#);
}

/// A listener call has no read of the auth event log (the read of the auth event log by managers, Task 4): also with an identity,
/// it has no `ctx.auth`, and the raw request `auth.events` is `unavailable_here`. The service is never called.
#[test]
fn a_listener_call_has_no_read_of_the_auth_event_log() {
    let raw = r#"JSON.parse(await __test.request(JSON.stringify({ op: 'auth.events', h: 1 })))"#;
    let server = server(&on_frame(&format!(
        "if (line.startsWith('AUTH ')) {{ await ctx.authenticate(line.slice(5)); await ctx.write('OK'); return }}
const answer = {raw}
await ctx.write(JSON.stringify({{ auth: ctx.auth === undefined, user: ctx.user !== null, code: answer.error.code }}))"
    )));
    let events = Arc::new(support::RecordingEvents::default());
    server.pool.attach_auth_events(events.clone());
    let mut conn = server.conn();
    server.call(&mut conn, "AUTH alice-token").unwrap();
    assert_eq!(conn.written(), "OK");
    server.call(&mut conn, "EVENTS").unwrap();
    assert_eq!(conn.written(), r#"{"auth":true,"user":true,"code":"unavailable_here"}"#);
    assert!(events.calls().is_empty(), "a listener call never reaches the service");
}

/// Fix L, the table of the two `db`s of the README: the imported `db` throws `unavailable_here` in a listener, also after
/// `ctx.authenticate`, and Rust refuses a raw request of the global view there. The twin: a job serves the same raw text.
#[test]
fn db_table_imported_db_throws_in_a_listener() {
    let raw = r#"JSON.parse(await __test.request(JSON.stringify({ op: 'get', name: 'db.get', view: 'global', as: null, collection: 'notes/notes', id: 'x' })))"#;
    let server = server(&format!(
        "jobs.define('twin', async () => {raw})\n{}",
        on_frame(&format!(
            "if (line.startsWith('AUTH ')) {{ await ctx.authenticate(line.slice(5)); return }}
let thrown = null
try {{ await db.find('notes/notes', {{}}) }} catch (error) {{ thrown = {{ code: error.code, message: error.message }} }}
await ctx.write(JSON.stringify({{ thrown, raw: {raw} }}))"
        ))
    ));
    let mut conn = server.conn();
    server.call(&mut conn, "AUTH alice-token").unwrap();
    server.call(&mut conn, "GLOBAL").unwrap();
    let body: serde_json::Value = serde_json::from_str(&conn.written()).unwrap();
    assert_eq!(body["thrown"]["code"], "unavailable_here", "{body}");
    assert!(body["thrown"]["message"].as_str().unwrap().contains("ctx.db"), "{body}");
    assert_eq!(body["raw"]["error"]["code"], "unavailable_here", "{body}");
    assert!(body["raw"]["error"]["message"].as_str().unwrap().contains("ctx.db"), "{body}");
    let twin = server.runtime.block_on(server.pool.run_for_tests("twin", "null")).unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&twin).unwrap(), serde_json::json!({ "record": null }));
}

/// Fix L, the table: `ctx.admin.db` of a listener has full authority. Alice signs in; in the call of the authenticate
/// `ctx.db` still throws (the context is frozen at the start of the call). In the next call `ctx.db` reads none of the
/// notes of bob, and `ctx.admin.db` reads his note.
#[test]
fn db_table_admin_db_of_a_listener_has_full_authority() {
    let server = server(&on_frame(
        "const titles = async (view) => { try { return (await view.find('notes/notes', {})).map((row) => row.title).join(',') } catch (error) { return error.code } }
if (line.startsWith('AUTH ')) {
    await ctx.authenticate(line.slice(5))
    await ctx.write('same call: ' + (await titles(ctx.db)))
    return
}
await ctx.write(JSON.stringify({ own: await titles(ctx.db), admin: await titles(ctx.admin.db) }))",
    ));
    server.insert("b1", "bob note", &test_id("bob"));
    let mut conn = server.conn();
    server.call(&mut conn, "AUTH alice-token").unwrap();
    assert_eq!(conn.written(), "same call: unavailable_here", "ctx.db of the call of the authenticate has no user");
    server.call(&mut conn, "READ").unwrap();
    assert_eq!(conn.written(), r#"{"own":"","admin":"bob note"}"#);
}

/// D14: `onConnect` runs only when the table entry has one: a call of `onConnect` for a listener with none fails with a
/// `TypeError`. The twin with `onConnect` answers.
#[test]
fn on_connect_of_a_listener_with_none_fails() {
    let server = server(&on_frame(""));
    let mut conn = server.conn();
    match server.call_with(&mut conn, None, HOUR) {
        Err(ListenerCallFailure::Failed(CallError::Thrown { message, .. })) => assert!(message.contains("has no onConnect"), "{message}"),
        other => panic!("{other:?}"),
    }
    let twin = server_with("listeners.define('notes.hello', { port: 7000, onConnect() {}, onFrame() {} })\n", settings());
    let mut conn = twin.conn();
    assert_eq!(twin.call_with(&mut conn, None, HOUR), Ok(empty()));
}

/// D15 (spec 8.5, 8.12): a throw fails the call with one `error` event in the span `ferrobase.listener`, with its stack.
#[test]
fn a_throw_fails_the_call_with_an_error_event() {
    let server = server(&on_frame("throw new Error('the frame is bad')"));
    let mut conn = server.conn();
    match server.call(&mut conn, "x") {
        Err(ListenerCallFailure::Failed(CallError::Thrown { message, .. })) => assert!(message.contains("the frame is bad")),
        other => panic!("{other:?}"),
    }
    let captured = server.events.captured();
    let failed = captured.events_named("listener_call_failed");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].level, tracing::Level::ERROR);
    assert!(failed[0].field("stack").is_some_and(|stack| stack.contains("onFrame")), "{:?}", failed[0]);
    let span = captured.span(failed[0], "ferrobase.listener").expect("the event is in the span of the call");
    assert_eq!(span.get("connection").map(String::as_str), Some("conn-1"));
    assert_eq!(span.get("call").map(String::as_str), Some("frame"));
}

/// F1 (fix round 1, item 1a): a listener call whose target does not name a listener of the table of its place at that
/// index fails closed: it never runs the handlers of another listener. The twin: the listener at its own index runs.
#[test]
fn a_listener_call_whose_target_is_not_its_listener_of_the_table_fails_closed() {
    let server = server(
        "listeners.define('notes.hello', { port: 7000, onConnect: () => ({ state: 'hello' }), onFrame() {} })
listeners.define('notes.other', { port: 7001, onConnect: () => ({ state: 'other' }), onFrame() {} })\n",
    );
    let table = server.pool.registrations();
    let (hello, other) = (table.listeners["notes.hello"].index, table.listeners["notes.other"].index);
    assert_ne!(hello, other);
    let run = |name: &str, index: usize| {
        let (pool, name) = (server.pool.clone(), name.to_string());
        server.runtime.block_on(async move {
            let place = tokio::time::timeout(HANG_GUARD, pool.place(Class::Listener)).await.expect("a place").expect("a place");
            let input = serde_json::json!({
                "listener": name, "connection": "c", "peer": "127.0.0.1:1", "state": null, "user": null, "call": "connect",
            });
            let call = TopCall {
                target: TopTarget::Listener { name, index },
                input: input.to_string(),
                origin: Origin::new(String::new(), None),
                limit: HOUR,
                job: None,
                route: None,
                seq: None,
                listener: None,
            };
            place.run(call).await
        })
    };
    assert_eq!(run("notes.hello", hello).unwrap(), r#"{"value":{"state":"hello"}}"#);
    for (name, index) in [("notes.hello", other), ("notes.nobody", hello), ("notes.hello", 99)] {
        assert_eq!(run(name, index), Err(CallError::UnknownJob(format!("listener {name}"))), "{name} {index}");
    }
}

/// F2 (items 1b and 6): a token that is empty or longer than 4096 bytes is `invalid_token` before the check, and counts
/// one failure for the peer; a peer address that does not parse is `invalid_token` and is not counted (no key). The
/// twins: a token of 4096 bytes and a good peer reach the check.
#[test]
fn a_token_refused_before_the_check_counts_as_a_failure() {
    let server = server(&on_frame(IDENTITY));
    let mut conn = server.conn();
    server.call(&mut conn, "AUTH ").unwrap();
    assert_eq!(conn.written(), "invalid_token");
    assert_eq!(server.auth.counts(), (0, 1), "an empty token is refused and counted");
    server.call(&mut conn, &format!("AUTH {}", "x".repeat(MAX_TOKEN_BYTES + 1))).unwrap();
    assert_eq!(conn.written(), "invalid_token");
    assert_eq!(server.auth.counts(), (0, 2), "a token over the limit is refused and counted");
    server.call(&mut conn, &format!("AUTH {}", "x".repeat(MAX_TOKEN_BYTES))).unwrap();
    assert_eq!(conn.written(), "invalid_token");
    assert_eq!(server.auth.counts(), (1, 2), "a token at the limit goes to the check");
    let mut lost = server.conn();
    lost.peer = "not-an-address".to_string();
    server.call(&mut lost, "AUTH alice-token").unwrap();
    assert_eq!(lost.written(), "invalid_token");
    assert_eq!(lost.slot.identity(), None);
    assert_eq!(server.auth.counts(), (1, 2), "a peer with no address is neither checked nor counted");
    server.call(&mut conn, "AUTH alice-token").unwrap();
    assert_eq!(conn.written(), format!("OK {}", test_id("alice")));
    assert_eq!(server.auth.counts(), (2, 2));
}

/// F3 (item 1c): a recheck that could not run (a fault) gives the call no user (`ctx.db` throws), keeps the identity of
/// the connection, and writes one warn line; the next call after the recovery has the user again.
#[test]
fn a_fault_of_the_recheck_gives_no_user_and_keeps_the_identity() {
    let server = server(&on_frame(IDENTITY));
    let mut conn = server.conn();
    server.call(&mut conn, "AUTH alice-token").unwrap();
    conn.written();
    server.alice.fault.store(true, Ordering::SeqCst);
    server.call(&mut conn, "WHO").unwrap();
    assert_eq!(conn.written(), r#"{"user":null,"read":"unavailable_here"}"#);
    assert_eq!(conn.slot.identity().map(|identity| identity.user.id), Some(test_id("alice").into()));
    let lines = server.events.named("session_unchecked");
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].level, tracing::Level::WARN);
    server.alice.fault.store(false, Ordering::SeqCst);
    server.call(&mut conn, "WHO").unwrap();
    assert_eq!(conn.written(), format!(r#"{{"user":{{"id":"{}","role":"member"}},"read":""}}"#, test_id("alice")));
}

/// The guard of part 1c in a small form: the marks table and the changes table that `guard_auth` needs.
const GUARD: ferrobase_data::AuthGuard = ferrobase_data::AuthGuard {
    private_tables: &["_marks", "_changes"],
    users_columns: &[],
    changes_table: "_changes",
    marks_table: "_marks",
    triggers: &[],
    trigger_tables: &[],
    trigger_columns: &[],
};

/// F4 (item 2): a write of `ctx.db` of an impersonation identity carries its mark (one row of the marks table), also
/// after the recheck before the call. The twin: a write of an identity with no mark writes no mark.
#[test]
fn a_write_of_a_marked_identity_carries_its_mark() {
    let server = server(&on_frame(IDENTITY));
    let ddl = "CREATE TABLE _marks (seq INTEGER PRIMARY KEY NOT NULL, session TEXT NOT NULL, actor TEXT NOT NULL, \
               user TEXT NOT NULL, at INTEGER NOT NULL) STRICT; \
               CREATE TABLE _changes (n INTEGER PRIMARY KEY AUTOINCREMENT, user TEXT NOT NULL, kind TEXT NOT NULL) STRICT;";
    server.db.with_writer(move |conn| conn.execute_batch(ddl)).unwrap().unwrap();
    server.db.guard_auth(GUARD).unwrap();
    let marks = || -> Vec<String> {
        server
            .db
            .auth_read(|conn| conn.prepare("SELECT session FROM _marks ORDER BY seq")?.query_map([], |row| row.get(0))?.collect())
            .unwrap()
    };
    let mut plain = server.conn();
    server.call(&mut plain, "AUTH alice-token").unwrap();
    server.call(&mut plain, "MAKE").unwrap();
    assert!(plain.written().ends_with("made"));
    assert_eq!(marks(), Vec::<String>::new(), "a write with no mark writes none");
    let mut marked = server.conn();
    server.call(&mut marked, "AUTH alice-marked").unwrap();
    server.call(&mut marked, "MAKE").unwrap();
    assert!(marked.written().ends_with("made"));
    assert_eq!(marks(), vec!["s1".to_string()]);
    assert_eq!(server.count_notes_of(&test_id("alice")), 2);
}

/// F5 (item 8, spec 8.7): a write of more than 1 MiB goes to the output in pieces of 64 KiB, in order, and the pieces
/// make the input again. The twin: a write of 1 MiB is one piece.
#[test]
fn a_write_over_1_mib_goes_in_64_kib_pieces() {
    let server = server(&on_frame(
        "const bytes = new Uint8Array(Number(line))\nfor (let i = 0; i < bytes.length; i++) bytes[i] = i % 251\nawait ctx.write(bytes)",
    ));
    let pattern = |size: usize| -> Vec<u8> { (0..size).map(|at| u8::try_from(at % 251).unwrap()).collect() };
    let mib = 1024 * 1024;
    for (size, count) in [(mib + 100, 17), (mib, 1)] {
        let pieces = Arc::new(Pieces::default());
        let (_, recorder) = Writer::recording(ByteBudget::new(1));
        let mut conn = server.conn_to(pieces.clone(), recorder);
        assert_eq!(server.call(&mut conn, &size.to_string()), Ok(empty()));
        let pieces = pieces.0.lock().unwrap().clone();
        assert_eq!(pieces.len(), count, "{size}");
        if count > 1 {
            assert!(pieces[..count - 1].iter().all(|piece| piece.len() == 64 * 1024), "{size}");
            assert_eq!(pieces[count - 1].len(), 100);
        }
        assert_eq!(pieces.concat(), pattern(size), "{size}");
    }
}

/// The WHATWG UTF-8 of the code units `units` (`TextEncoder.encode`): a lone surrogate is U+FFFD, a pair one character.
fn whatwg_utf8(units: &[u16]) -> Vec<u8> {
    char::decode_utf16(units.iter().copied()).map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER)).collect::<String>().into_bytes()
}

/// The JS text of `String.fromCharCode` for `units`.
fn from_char_code(units: &[u16]) -> String {
    let list: Vec<String> = units.iter().map(u16::to_string).collect();
    format!("String.fromCharCode({})", list.join(", "))
}

/// The settings of a call that writes 16 MiB of text: the text and its bytes are each 16 MiB of the call's memory.
fn big_settings() -> PoolSettings {
    let call = 128 * 1024 * 1024;
    PoolSettings { shared_call_memory_bytes: call, shared_thread_memory_bytes: 16 * call, ..settings() }
}

/// The text of the frame `<kind> <count>` of F6: `count` times `é` (two bytes each) for `w`, else `a`.
const SIZED_TEXT: &str = "const [kind, count] = line.split(' ')\nawait ctx.write((kind === 'w' ? '\\u00e9' : 'a').repeat(Number(count)))";

/// The frames of F6 and their bytes: 1 MiB of two-byte text and 16 MiB of ASCII.
fn sized_writes() -> [(String, Vec<u8>); 2] {
    let mib = 1024 * 1024;
    [(format!("w {}", mib / 2), "\u{e9}".repeat(mib / 2).into_bytes()), (format!("a {}", 16 * mib), vec![b'a'; 16 * mib])]
}

/// F5b (owner decision of 2026-12-21): a text `ctx.write` gives the bytes of WHATWG `TextEncoder.encode`: one to four
/// bytes for each character, U+FFFD for a lone high or low surrogate (also at the end of the text), and one four-byte
/// character for a pair that sits across the 64 KiB piece boundary of a write of more than 1 MiB.
#[test]
fn a_text_write_gives_the_whatwg_utf8_bytes() {
    // ... `x`, a lone low, then two highs before a low: U+FFFD, then one four-byte character.
    let head: [u16; 11] = [0x41, 0xe9, 0x20ac, 0xd83d, 0xde00, 0xd800, 0x78, 0xdc00, 0xd800, 0xd83d, 0xde00];
    let head_bytes = whatwg_utf8(&head).len();
    // The pair starts two bytes before the end of the first piece.
    let pad = 64 * 1024 - 2 - head_bytes;
    let tail = 1024 * 1024;
    let server = server(&on_frame(&format!(
        "const head = {}\nawait ctx.write(head)\nawait ctx.write(head + 'a'.repeat({pad}) + {} + 'b'.repeat({tail}) + {})",
        from_char_code(&head),
        from_char_code(&[0xd83d, 0xde00]),
        from_char_code(&[0xdc00, 0xd800]),
    )));
    let mut text: Vec<u16> = head.to_vec();
    text.extend(std::iter::repeat_n(0x61, pad));
    text.extend([0xd83d, 0xde00]);
    text.extend(std::iter::repeat_n(0x62, tail));
    text.extend([0xdc00, 0xd800]);
    let big = whatwg_utf8(&text);
    assert_eq!(&big[head_bytes - 7..head_bytes], &[0xef, 0xbf, 0xbd, 0xf0, 0x9f, 0x98, 0x80], "two highs before a low");
    assert_eq!(&big[64 * 1024 - 2..64 * 1024 + 2], &[0xf0, 0x9f, 0x98, 0x80], "the pair is across the piece boundary");
    let pieces = Arc::new(Pieces::default());
    let (_, recorder) = Writer::recording(ByteBudget::new(1));
    let mut conn = server.conn_to(pieces.clone(), recorder);
    assert_eq!(server.call(&mut conn, "go"), Ok(empty()));
    let pieces = pieces.0.lock().unwrap().clone();
    assert_eq!(pieces[0], whatwg_utf8(&head), "the short write is one piece");
    assert_eq!(pieces[1].len(), 64 * 1024);
    assert!(pieces[1..].concat() == big, "the bytes of the long write differ");
}

/// F6 (owner decision of 2026-12-21): a text `ctx.write` runs no JS loop over the text. The engine polls the interrupt
/// handler once for each 10,000 steps of JS, so the polls of a call that writes 1 MiB or 16 MiB of text are the polls of
/// a call that writes one byte, plus a few for the loop of the 64 KiB pieces. A JS encoder polls many times for each
/// MiB. The bytes are exact.
#[test]
fn a_text_write_runs_no_js_loop_over_the_text() {
    let counts = EngineCounts::new();
    let server = server_with(&on_frame(SIZED_TEXT), PoolSettings { counts: counts.clone(), ..big_settings() });
    let polls_of = |frame: &str| -> (u64, Vec<u8>) {
        let pieces = Arc::new(Pieces::default());
        let (_, recorder) = Writer::recording(ByteBudget::new(1));
        let mut conn = server.conn_to(pieces.clone(), recorder);
        let before = counts.interrupt_polls();
        assert_eq!(server.call(&mut conn, frame), Ok(empty()), "{frame}");
        let polls = counts.interrupt_polls() - before;
        (polls, pieces.0.lock().unwrap().concat())
    };
    let (base, one) = polls_of("a 1");
    assert_eq!(one, b"a");
    for (frame, bytes) in sized_writes() {
        let (polls, written) = polls_of(&frame);
        // The margin of 4 polls is for the JS loop of the pieces: 256 iterations of 64 KiB for 16 MiB, each a side
        // request and an await, which is less than 40,000 steps of JS. A JS encoder adds hundreds of polls for 1 MiB.
        assert!(polls <= base + 4, "{frame}: {polls} polls; a write of one byte: {base}");
        assert!(written == bytes, "{frame}: the bytes differ");
    }
}

/// F8 (review of the encode fix): a wide text of 8 MiB (4 Mi times `€`) fits in a call memory of 16 MiB, but the 12 MiB
/// WTF-8 copy that the engine makes of it does not: the call ends `OutOfMemory`, not with an error that the handler
/// catches. The twin with 128 MiB writes the exact bytes.
#[test]
fn a_text_whose_bytes_do_not_fit_ends_out_of_memory() {
    let count = 4 * 1024 * 1024;
    let expected = "\u{20ac}".repeat(count).into_bytes();
    let cases = [(memory_settings(16 * 1024 * 1024), false), (big_settings(), true)];
    check_out_of_memory("\\u20ac", count, &expected, cases);
}

/// The settings of `settings()` with a call memory of `call` bytes.
fn memory_settings(call: usize) -> PoolSettings {
    PoolSettings { shared_call_memory_bytes: call, shared_thread_memory_bytes: 16 * call, ..settings() }
}

/// Runs a call that makes `'<unit>'.repeat(count)` (`unit` is JS text), writes its length and a space, then writes the
/// text, catches an error of that write, and writes `caught` after one. For each case: with `fits`, the call ends with
/// the length and `expected`; else it ends `OutOfMemory` after the length only. The length proves that the text was
/// made, so the memory ran out in the encode, not in `repeat`.
fn check_out_of_memory(unit: &str, count: usize, expected: &[u8], cases: [(PoolSettings, bool); 2]) {
    let code = on_frame(&format!(
        "const text = '{unit}'.repeat({count})\nawait ctx.write(text.length + ' ')\nlet caught = false
try {{ await ctx.write(text) }} catch {{ caught = true }}\nif (caught) await ctx.write('caught')"
    ));
    let length = format!("{count} ").into_bytes();
    for (settings, fits) in cases {
        let call_memory = settings.shared_call_memory_bytes;
        let server = server_with(&code, settings);
        let pieces = Arc::new(Pieces::default());
        let (_, recorder) = Writer::recording(ByteBudget::new(1));
        let mut conn = server.conn_to(pieces.clone(), recorder);
        let result = server.call(&mut conn, "go");
        let written = pieces.0.lock().unwrap().concat();
        if fits {
            assert_eq!(result, Ok(empty()), "{call_memory}");
            assert!(written == [length.as_slice(), expected].concat(), "{call_memory}: the bytes differ");
        } else {
            assert_eq!(result, Err(ListenerCallFailure::Failed(CallError::OutOfMemory)), "{call_memory}");
            assert_eq!(written, length, "{call_memory}: the text was made, then only the encode failed");
        }
    }
}

/// F9 (review of the encode fix): the memory limit counts the Rust `Vec` of a text with lone surrogates, through the
/// placeholder buffer. `'\ud800'.repeat(2 Mi)` is a 4 MiB string; its WTF-8 and its UTF-8 are each 6 MiB. The engine
/// memory at the peak is the string, the WTF-8 copy, the placeholder and the buffer (22 MiB and the baseline); with no
/// placeholder it is 16 MiB and the baseline. Measured on 2026-12-21: the call passes from 23 MiB with the placeholder,
/// and from 17 MiB without it. So 20 MiB ends `OutOfMemory` (3 MiB under the one, 3 MiB over the other), and the twin
/// at 26 MiB writes the exact bytes.
#[test]
fn the_memory_limit_counts_the_vec_of_lone_surrogates() {
    let count = 2 * 1024 * 1024;
    let expected = "\u{fffd}".repeat(count).into_bytes();
    let mib = 1024 * 1024;
    let cases = [(memory_settings(20 * mib), false), (memory_settings(26 * mib), true)];
    check_out_of_memory("\\ud800", count, &expected, cases);
}
