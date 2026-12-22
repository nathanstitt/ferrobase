//! A function that a client calls over the sync socket, with the authenticator of 1c (plan 2d-1, final review, Critical
//! finding): the recheck of the caller before each write of a call reads the row that the socket is bound to (the
//! session row or the API token row), not the access token of the `hello`. The socket lives for the session row, so a
//! call after `auth.accessTokenSeconds` still writes; a session or an API token that ended stops the write, and the socket
//! closes with 4003.
//!
//! The scene is the pool of the fixture app `tests/fixtures/rpc` on the database of a `TestAuth` of 1c, and the call
//! service `LiveCalls` on its hub. The clock of the auth service is a `TestClock`: a test moves it.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time. A test waits on a frame; `HANG_GUARD` is a failure path only.
use crate::server_code;

use std::sync::Arc;
use std::time::Duration;

use ferrobase::calls_service::{LiveCalls, PoolSource};
use ferrobase::routes_http::RouteSettings;
use ferrobase_auth::authenticator::AuthAuthenticator;
use ferrobase_auth::test_support::{SettingsPatch, TestAuth};
use ferrobase_data::{Clock as _, FrozenTimer, PackageName, Schema, WriteError};
use ferrobase_js::{Pool, PoolSettings};
use ferrobase_sync::test_support::{CORE_SCHEMA, Client};
use serde_json::{Value, json};

/// The auth server of 1c with the fixture app `rpc`, and the call service of the binary on its hub.
struct Scene {
    auth: TestAuth,
    /// The pool and the copy of the fixture stay as long as the scene.
    _pool: Arc<Pool>,
    _app: tempfile::TempDir,
}

impl Scene {
    async fn start() -> Scene {
        let app = server_code::fixture_copy("rpc");
        let bundle = server_code::built_bundle(app.path()).await;
        let schema_json = server_code::compiled_schema(app.path()).await;
        let auth = TestAuth::start(SettingsPatch::default().app_package_schema("notes", &schema_json)).await;
        let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE_SCHEMA).unwrap();
        schema.merge(Schema::from_compiled(&PackageName::parse("notes").unwrap(), &schema_json).unwrap()).unwrap();
        let settings = PoolSettings {
            write_runtimes: 2,
            server_sessions: 1,
            shared_threads: 2,
            route_calls: 4,
            after_calls: 4,
            ..PoolSettings::default()
        };
        let timer = Arc::new(FrozenTimer::new());
        let schema = Arc::new(schema);
        let pool = ferrobase_log::spawn_blocking(move || Pool::start_with_timer(bundle, schema, settings, timer))
            .await
            .unwrap()
            .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
        pool.attach(auth.database().clone());
        pool.hold_limits_for_tests();
        let current = pool.clone();
        let source: PoolSource = Arc::new(move || Some(current.clone()));
        let authenticator = Arc::new(AuthAuthenticator::new(auth.auth().clone()));
        let settings = RouteSettings::standard(Duration::from_secs(60));
        auth.hub().attach_calls(Arc::new(LiveCalls::new(source, authenticator, &settings)));
        Scene { auth, _pool: pool, _app: app }
    }

    /// A socket with the token `token`, after its `ready`.
    async fn socket(&self, token: &str) -> Client {
        let (client, ready) = self.auth.socket(token).await;
        assert_eq!(ready["t"], "ready", "{ready}");
        client
    }

    /// A move of the clock of the auth service past the life of an access token.
    fn past_the_access_token(&self) {
        let seconds = u64::from(self.auth.auth().settings().access_token_seconds);
        self.auth.clock().advance(Duration::from_secs(seconds + 60));
    }

    /// The number of rows of `notes_notes` with the title `title`.
    fn rows(&self, title: &str) -> i64 {
        let title = title.to_string();
        self.auth
            .database()
            .read_for_tests(move |conn| conn.query_row("SELECT count(*) FROM notes_notes WHERE title = ?1", [title], |row| row.get(0)))
            .unwrap()
    }

    /// A system write of the static statement `sql` with the value `at` and the id `id`, so that the hub gets no message of
    /// the end (no revoke reaches the sockets).
    async fn end_row(&self, sql: &'static str, id: &str) {
        let (database, id, at) = (self.auth.database().clone(), id.to_string(), self.auth.clock().now_ms());
        ferrobase_log::spawn_blocking(move || {
            database.system_write(Vec::new(), move |tx| {
                tx.execute(sql, rusqlite::params![at, id])?;
                Ok::<(), WriteError>(())
            })
        })
        .await
        .unwrap()
        .unwrap();
    }
}

fn call(id: &str, title: &str) -> Value {
    call_of(id, "notes.add", json!({ "title": title }))
}

/// A `call` frame of the function `name` with the arguments `args`.
fn call_of(id: &str, name: &str, args: Value) -> Value {
    json!({ "t": "call", "id": id, "name": name, "args": args })
}

/// The `callResult` of `id`; the frames before it are dropped.
async fn result_of(client: &mut Client, id: &str) -> Value {
    loop {
        let frame = client.next().await;
        if frame["t"] == "callResult" && frame["id"] == id {
            return frame;
        }
    }
}

/// The id of the API token text `token` of the server of `scene`.
fn api_token_id(scene: &Scene, token: &str) -> String {
    let prefix = scene.auth.auth().settings().api_token_prefix.clone();
    let (id, _) = ferrobase_auth::api_tokens::parse(&prefix, token).unwrap_or_else(|| panic!("not an API token: {token}"));
    id.to_string()
}

/// The Critical finding: the access token of the `hello` ended (`auth.accessTokenSeconds` went by), and the session row is
/// live. A call that writes passes: the socket lives for the session row, and the recheck reads that row. The twin: a
/// session that ended (its row, with no message to the hub) gets `session_ended`, writes nothing, and the socket closes
/// with 4003.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_after_the_access_token_ended_writes_while_the_session_lives() {
    let scene = Scene::start().await;
    let user = scene.auth.make_user("member").await;
    let signed = scene.auth.sign_in(&user).await;
    let mut client = scene.socket(&signed.access_token).await;
    scene.past_the_access_token();
    client.send(call("c1", "after-exp")).await;
    let answer = result_of(&mut client, "c1").await;
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(scene.rows("after-exp"), 1, "the write of a live session passes");

    scene.end_row("UPDATE _sessions SET ended_at = ?1 WHERE id = ?2", &signed.session).await;
    client.send(call("c2", "after-end")).await;
    let answer = result_of(&mut client, "c2").await;
    assert_eq!(answer["error"]["code"], "session_ended", "{answer}");
    assert_eq!(scene.rows("after-end"), 0, "a session that ended cannot write");
    assert_eq!(client.close_before_pong().await, Some(4003), "the socket closes with 4003");
}

/// The binding of an API token: a socket of an API token writes while its row is live. The twin: a revoked token (its row,
/// with no message to the hub) gets `session_ended`, writes nothing, and the socket closes with 4003.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_of_an_api_token_writes_until_the_token_is_revoked() {
    let scene = Scene::start().await;
    let user = scene.auth.make_user("member").await;
    let token = scene.auth.api_token(&user, &["read", "write"]).await;
    let mut client = scene.socket(&token).await;
    scene.past_the_access_token();
    client.send(call("c1", "token-live")).await;
    let answer = result_of(&mut client, "c1").await;
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(scene.rows("token-live"), 1, "the write of a live API token passes");

    scene.end_row("UPDATE _api_tokens SET revoked_at = ?1 WHERE id = ?2", &api_token_id(&scene, &token)).await;
    client.send(call("c2", "token-revoked")).await;
    let answer = result_of(&mut client, "c2").await;
    assert_eq!(answer["error"]["code"], "session_ended", "{answer}");
    assert_eq!(scene.rows("token-revoked"), 0, "a revoked API token cannot write");
    assert_eq!(client.close_before_pong().await, Some(4003), "the socket closes with 4003");
}

/// Fix H: an answer that carries data needs `read`. A token with only `write` calls a `read` function and a `write`
/// function: each gets `insufficient_scope` with no value, and the write function writes nothing. The twin: a token with
/// `read` and `write` gets the titles.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_only_api_token_gets_no_data_from_a_function() {
    let scene = Scene::start().await;
    let user = scene.auth.make_user("member").await;
    let rw = scene.auth.api_token(&user, &["read", "write"]).await;
    let mut both = scene.socket(&rw).await;
    both.send(call("c1", "secret")).await;
    let answer = result_of(&mut both, "c1").await;
    assert_eq!(answer["ok"], true, "{answer}");

    let w = scene.auth.api_token(&user, &["write"]).await;
    let mut writer = scene.socket(&w).await;
    writer.send(call_of("w1", "notes.titles", json!({}))).await;
    let answer = result_of(&mut writer, "w1").await;
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "insufficient_scope", "{answer}");
    assert!(answer.get("value").is_none_or(Value::is_null), "no data in the refusal: {answer}");
    writer.send(call("w2", "by-writer")).await;
    let answer = result_of(&mut writer, "w2").await;
    assert_eq!(answer["error"]["code"], "insufficient_scope", "{answer}");
    assert!(answer.get("value").is_none_or(Value::is_null), "no data in the refusal: {answer}");
    assert_eq!(scene.rows("by-writer"), 0, "a refused call writes nothing");

    both.send(call_of("c2", "notes.titles", json!({}))).await;
    let answer = result_of(&mut both, "c2").await;
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["value"], json!(["secret"]), "{answer}");
}
