//! Protocol 7: the generation of the hub (the schema version and the builds that a client must have), the refusal of a
//! stale `hello` and the close 4005 (ruling 18, 19 and 21 of plan 4c).
use std::sync::{Arc, mpsc};

use ferrobase_data::{NextGeneration, Op, test_user};
use ferrobase_sync::{
    limits::HubConfig,
    protocol::{ClientPlatform, WriteOp},
    server::{BuildCheck, CLOSE_GENERATION_CHANGED, CLOSE_UNSUPPORTED_PROTOCOL},
    test_support::{Client, HANG_GUARD, TestAuthenticator, TestServer, start, start_with_config, test_id},
};
use serde_json::{Value, json};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        }
    }
}"#;

/// The reason of the close 4005.
const REASON: &str = "generation_changed";

fn token(name: &str) -> String {
    TestAuthenticator::token(&test_id(name))
}

/// A schema version of 32 characters made of `letter`.
fn version(letter: &str) -> String {
    letter.repeat(32)
}

/// A hello of alice with the members of `extra` added.
fn hello_of(extra: Value) -> Value {
    let mut hello = json!({"t": "hello", "protocol": 9, "token": token("alice")});
    for (key, value) in extra.as_object().into_iter().flatten() {
        hello[key] = value.clone();
    }
    hello
}

/// Opens a socket, sends the hello, and returns the socket and the first answer.
async fn say_hello(server: &TestServer, extra: Value) -> (Client, Value) {
    let mut client = Client::connect_raw(server.port).await;
    client.send(hello_of(extra)).await;
    let answer = client.next().await;
    (client, answer)
}

/// A hello that must get `ready`; returns the socket.
async fn ready_socket(server: &TestServer, extra: Value) -> Client {
    let (client, answer) = say_hello(server, extra.clone()).await;
    assert_eq!(answer["t"], "ready", "{extra}: {answer}");
    client
}

/// A hello that must get the error `generation_changed` and then the close 4005.
async fn assert_refused(server: &TestServer, extra: Value) {
    let (mut client, answer) = say_hello(server, extra.clone()).await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some(REASON)), "{extra}: {answer}");
    assert_eq!(client.read_close().await, Some((CLOSE_GENERATION_CHANGED, REASON.to_string())), "{extra}");
}

async fn assert_closed(client: &mut Client, what: &str) {
    assert_eq!(client.read_close().await, Some((CLOSE_GENERATION_CHANGED, REASON.to_string())), "{what}");
}

/// The socket is open: it answers a `ping`.
async fn assert_serves(client: &mut Client, what: &str) {
    assert_eq!(client.next_ping().await, json!({"t": "pong"}), "{what}");
}

/// G1.
#[tokio::test]
async fn a_stale_schema_version_gets_4005() {
    let server = start(SCHEMA).await;
    server.hub.set_generation(version("a"), "b1".into());
    assert_refused(&server, json!({"schemaVersion": version("c")})).await;
    // The twins: the current version, and none.
    ready_socket(&server, json!({"schemaVersion": version("a")})).await;
    ready_socket(&server, json!({})).await;
}

/// G2.
#[tokio::test]
async fn a_stale_web_build_gets_4005() {
    let server = start(SCHEMA).await;
    server.hub.set_generation(version("a"), "b1".into());
    assert_refused(&server, json!({"platform": "web", "build": "b0"})).await;
    ready_socket(&server, json!({"platform": "web", "build": "b1"})).await;
}

/// A store with the lines `(platform, known update ids, current update id)`.
struct Lines(Vec<(ClientPlatform, Vec<&'static str>, &'static str)>);

impl BuildCheck for Lines {
    fn stale(&self, platform: ClientPlatform, build: &str) -> bool {
        self.0.iter().any(|(line, known, current)| *line == platform && known.contains(&build) && *current != build)
    }
}

/// G3.
#[tokio::test]
async fn a_native_build_is_checked_by_the_store() {
    let server = start(SCHEMA).await;
    server.hub.set_generation(version("a"), "b1".into());
    server.hub.attach_build_check(Arc::new(Lines(vec![(ClientPlatform::Ios, vec!["u0", "u1"], "u1")])));
    assert_refused(&server, json!({"platform": "ios", "build": "u0"})).await;
    ready_socket(&server, json!({"platform": "ios", "build": "u1"})).await;
    // The embedded bundle of a store binary: an id that the store does not know.
    ready_socket(&server, json!({"platform": "ios", "build": "u9"})).await;
    // A platform with no line.
    ready_socket(&server, json!({"platform": "android", "build": "u0"})).await;
}

/// G4.
#[tokio::test]
async fn close_generation_closes_each_socket_and_serves_on() {
    let server = start(SCHEMA).await;
    let mut first = ready_socket(&server, json!({})).await;
    let mut second = ready_socket(&server, json!({})).await;
    let mut silent = Client::connect_raw(server.port).await;
    server.hub.set_generation(version("e"), "b2".into());
    server.hub.close_generation();
    assert_closed(&mut first, "a socket after ready").await;
    assert_closed(&mut second, "a second socket after ready").await;
    assert_closed(&mut silent, "a socket with no hello").await;
    let (_client, ready) = say_hello(&server, json!({})).await;
    assert_eq!((ready["t"].as_str(), ready["schemaVersion"].as_str()), (Some("ready"), Some(version("e").as_str())), "{ready}");
}

/// G5.
#[tokio::test]
async fn checks_off_accept_each_hello() {
    let server = start_with_config(SCHEMA, HubConfig { generation_checks: false, ..HubConfig::default() }).await;
    server.hub.set_generation(version("a"), "b1".into());
    ready_socket(&server, json!({"schemaVersion": version("c")})).await;
    ready_socket(&server, json!({"platform": "web", "build": "b0"})).await;
}

/// G6.
#[tokio::test]
async fn protocol_6_is_refused() {
    let server = start(SCHEMA).await;
    let mut client = Client::connect_raw(server.port).await;
    client.send(json!({"t": "hello", "protocol": 6, "token": token("alice")})).await;
    let error = client.next().await;
    assert_eq!(error["code"], "unsupported_protocol", "{error}");
    assert_eq!(error["supported"], json!({"min": 9, "max": 9}), "{error}");
    assert_eq!(client.close_code().await, Some(CLOSE_UNSUPPORTED_PROTOCOL));
}

/// G7.
#[tokio::test]
async fn close_stale_keeps_a_matching_socket() {
    let server = start(SCHEMA).await;
    // No web build is known yet: each hello passes its check.
    server.hub.set_generation(version("a"), String::new());
    let mut a = ready_socket(&server, json!({"schemaVersion": version("a"), "platform": "web", "build": "b1"})).await;
    let mut b = ready_socket(&server, json!({"platform": "web", "build": "b0"})).await;
    let mut c = ready_socket(&server, json!({})).await;
    let mut silent = Client::connect_raw(server.port).await;
    server.hub.set_generation(version("a"), "b1".into());
    server.hub.close_stale();
    assert_closed(&mut b, "the stale web build").await;
    // A socket with no field cannot prove that it is current: the web build changed, so it closes too.
    assert_closed(&mut c, "a socket with no field, after a change of the generation").await;
    assert_serves(&mut a, "a matching socket").await;
    server.hub.set_generation(version("d"), "b1".into());
    server.hub.close_stale();
    assert_closed(&mut a, "the stale schema version").await;
    // A socket with no hello has nothing that differs.
    silent.send(json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    assert_eq!(silent.next().await["schemaVersion"], version("d"));
}

/// A socket whose hello had no `build` and no `schemaVersion` closes when the generation changes, and only then.
#[tokio::test]
async fn close_stale_closes_a_field_less_socket_only_when_the_generation_changed() {
    let server = start(SCHEMA).await;
    server.hub.set_generation(version("a"), "b1".into());
    let mut client = ready_socket(&server, json!({})).await;
    server.hub.set_generation(version("a"), "b1".into());
    server.hub.close_stale();
    assert_serves(&mut client, "the generation is the same").await;
    server.hub.set_generation(version("d"), "b1".into());
    server.hub.close_stale();
    assert_closed(&mut client, "the schema version changed").await;
    // It reconnects and is told the new version.
    let (_client, ready) = say_hello(&server, json!({})).await;
    assert_eq!(ready["schemaVersion"], version("d"));
}

/// G8.
#[tokio::test]
async fn an_unknown_platform_is_an_invalid_message() {
    let server = start(SCHEMA).await;
    let (mut client, answer) = say_hello(&server, json!({"platform": "tv"})).await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_message")), "{answer}");
    // The server stays up and the socket stays open: the parse error is not a close.
    client.send(hello_of(json!({"platform": "web"}))).await;
    assert_eq!(client.next().await["t"], "ready");
}

/// G9. The swap of an operation runs on the writer thread, with a write waiting behind the operation.
#[tokio::test]
async fn close_generation_inside_a_swap() {
    let server = start(SCHEMA).await;
    let mut first = Client::connect(server.port, &test_id("alice")).await;
    let mut second = Client::connect(server.port, &test_id("bob")).await;
    for (client, id) in [(&mut first, "s1"), (&mut second, "s2")] {
        client.send(json!({"t": "sub", "id": id, "collection": "notes/notes", "where": null})).await;
        assert_eq!(client.next().await["t"], "snapshot");
    }
    let (entered_tx, entered) = mpsc::channel::<()>();
    let (release, release_rx) = mpsc::channel::<()>();
    let (database, hub) = (server.database.clone(), server.hub.clone());
    let next = NextGeneration { schema: (*database.schema()).clone(), access: None };
    let operation = ferrobase_spawn::spawn_thread(move || {
        database.operation(
            move |_| {
                entered_tx.send(()).map_err(|error| error.to_string())?;
                release_rx.recv().map_err(|error| error.to_string())
            },
            next,
            move || {
                hub.set_generation(version("d"), "b2".into());
                hub.close_generation();
            },
        )
    });
    assert!(ferrobase_spawn::spawn_blocking(move || entered.recv_timeout(HANG_GUARD)).await.unwrap().is_ok(), "the work starts");
    let ops: Vec<WriteOp> =
        serde_json::from_value(json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n1"), "title": "held"}}]))
            .unwrap();
    let ops: Vec<Op> = ops.into_iter().map(|op| Op::try_from(op).unwrap()).collect();
    let database = server.database.clone();
    let write = ferrobase_spawn::spawn_thread(move || database.write(&test_user(test_id("alice"), "member"), ops));
    release.send(()).unwrap();
    let ran = ferrobase_spawn::spawn_blocking(move || operation.join()).await.unwrap();
    assert!(matches!(ran, Ok(Ok(()))), "{ran:?}");
    let written = ferrobase_spawn::spawn_blocking(move || write.join()).await.unwrap();
    assert!(matches!(written, Ok(Ok(_))), "the held write commits: {written:?}");
    assert_closed(&mut first, "the first subscriber").await;
    assert_closed(&mut second, "the second subscriber").await;
}

/// The hub keeps the `build` and the `schemaVersion` of each socket, so a long or non-printable one is refused.
#[tokio::test]
async fn a_long_or_unprintable_build_or_schema_version_is_an_invalid_message() {
    let server = start(SCHEMA).await;
    // At the bound the field passes the size check: a build with the web platform is not stale while no web build is known.
    ready_socket(&server, json!({"platform": "web", "build": "x".repeat(128)})).await;
    // A schema version at the bound passes the size check and then fails the generation check.
    assert_refused(&server, json!({"schemaVersion": "x".repeat(128)})).await;
    for extra in [
        json!({"platform": "web", "build": "x".repeat(129)}),
        json!({"schemaVersion": "x".repeat(129)}),
        json!({"platform": "web", "build": "b\n1"}),
        json!({"platform": "web", "build": "b\u{e9}"}),
        json!({"schemaVersion": "a\u{7f}"}),
    ] {
        let (mut client, answer) = say_hello(&server, extra.clone()).await;
        assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_message")), "{extra}: {answer}");
        // The socket stays open and takes a good hello.
        client.send(hello_of(json!({}))).await;
        assert_eq!(client.next().await["t"], "ready", "{extra}");
    }
}

/// A `set_generation` between the first check of a hello and its join: the second check refuses a stale field.
#[tokio::test]
async fn a_hello_that_a_set_generation_overtakes_at_the_join_is_refused() {
    let server = start(SCHEMA).await;
    server.hub.set_generation(version("a"), String::new());
    let gate = server.hub.hold_hello_joins().await;
    let mut client = Client::connect_raw(server.port).await;
    client.send(hello_of(json!({"schemaVersion": version("a")}))).await;
    server.hub.until("the hello waits at the join", |hub| hub.hellos_at_join() == 1).await;
    server.hub.set_generation(version("d"), String::new());
    drop(gate);
    let answer = client.next().await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some(REASON)), "{answer}");
    assert_eq!(client.read_close().await, Some((CLOSE_GENERATION_CHANGED, REASON.to_string())));
}

/// The same overtaking, for a hello with no field: its `ready` names the new schema version, not the one that it read first.
#[tokio::test]
async fn a_ready_after_an_overtaking_set_generation_names_the_new_schema_version() {
    let server = start(SCHEMA).await;
    server.hub.set_generation(version("a"), String::new());
    let gate = server.hub.hold_hello_joins().await;
    let mut client = Client::connect_raw(server.port).await;
    client.send(hello_of(json!({}))).await;
    server.hub.until("the hello waits at the join", |hub| hub.hellos_at_join() == 1).await;
    server.hub.set_generation(version("d"), String::new());
    drop(gate);
    let ready = client.next().await;
    assert_eq!((ready["t"].as_str(), ready["schemaVersion"].as_str()), (Some("ready"), Some(version("d").as_str())), "{ready}");
}

/// Server code that names the generation of the writer under which its guards decide (`ServerCode::pinned`), with no guard.
struct Pinned(u64);

impl ferrobase_data::ServerCode for Pinned {
    fn session(&self, _ops: &[Op]) -> Result<Option<Box<dyn ferrobase_data::HookSession>>, ferrobase_data::Busy> {
        Ok(None)
    }

    fn guard(
        &self,
        _session: &mut dyn ferrobase_data::HookSession,
        _user: &ferrobase_data::User,
        _origin: &ferrobase_data::Origin,
        _ops: &[Op],
        _old: &[Option<ferrobase_data::Row>],
    ) -> Result<(), ferrobase_data::WriteError> {
        Ok(())
    }

    fn pinned(&self) -> Option<(Arc<dyn ferrobase_data::ServerCode>, u64)> {
        Some((Arc::new(Pinned(self.0)), self.0))
    }
}

/// I1 of the review of Task 12 of plan 4c: the hub sends a write with the generation of the writer under which its server
/// code decided the guards, and the writer refuses a write of another generation with `server_busy` (not committed). The
/// twin: the generation of the writer now commits.
#[tokio::test]
async fn a_write_decided_under_another_generation_is_busy() {
    for (stamp, committed) in [(0, true), (1, false)] {
        let server = ferrobase_sync::test_support::start_with_server_code(SCHEMA, Arc::new(Pinned(stamp))).await;
        assert_eq!(server.database.write_generation(), 0);
        let mut client = ready_socket(&server, json!({})).await;
        let ops = json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n1"), "title": "decided"}}]);
        let answer = client.write("w1", ops).await;
        if committed {
            assert_eq!(answer["ok"], true, "{answer}");
        } else {
            assert_eq!((answer["ok"].as_bool(), answer["error"]["code"].as_str()), (Some(false), Some("server_busy")), "{answer}");
        }
        let rows: i64 =
            server.database.with_writer(|conn| conn.query_row("SELECT count(*) FROM notes_notes", [], |row| row.get(0))).unwrap().unwrap();
        assert_eq!(rows, i64::from(committed), "stamp {stamp}");
    }
}
