//! A delete of a row of `app_passwords` revokes its secret (plan dav-1a, Task 2, ruling 11): the trigger
//! `app_passwords_revoke` marks the secret row in the transaction of the delete, on each delete path, and the change
//! worker then writes the time of its run and one event `app_password.revoked`. No test waits on real time: the
//! server's clock is a `TestClock`, a socket test waits on a frame, and the worker is held or waited on with
//! `user_changes_settled`.
use std::sync::{Arc, Mutex, OnceLock};

use ferrobase_auth::{
    Actor,
    schema::{DISABLE_REVOKED, TRIGGERS, install},
    test_support::{Reply, SettingsPatch, Signed, TestAuth, TestEvent, TestUser},
};
use ferrobase_data::{Clock as _, Origin, SqlValue, WriteError};
use ferrobase_sync::test_support::{Client, HANG_GUARD};
use rusqlite::OptionalExtension as _;
use serde_json::{Value, json};

/// The actor of the ops that a test calls: the CLI.
const CLI: Actor = Actor::Cli { uid: 0 };

/// The name of the trigger of ruling 11.
const TRIGGER: &str = "app_passwords_revoke";

/// The text of the error line of the change worker for a kind that it does not know (`user_changes.rs`).
const UNKNOWN_KIND: &str = "a user change of an unknown kind";

/// One day in milliseconds.
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The log lines of this test binary: one subscriber for the whole process, so that the lines of the worker thread of
/// the user changes are in it too.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn log_lines() -> &'static Lines {
    static LINES: OnceLock<Lines> = OnceLock::new();
    LINES.get_or_init(|| {
        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::TRACE)
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("one subscriber for the process");
        lines
    })
}

/// The log of this process so far, as text.
fn logged(lines: &Lines) -> String {
    String::from_utf8_lossy(&lines.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)).into_owned()
}

/// A member and a new session of it (R54 needs a fresh proof).
async fn member(auth: &TestAuth) -> (TestUser, Signed) {
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    (user, signed)
}

/// The id of a new app password of the session `signed` (R54).
async fn app_password(auth: &TestAuth, signed: &Signed) -> String {
    let reply: Reply = auth.http().with_bearer(&signed.access_token).post("/api/auth/app-passwords", &json!({"name": "a phone"})).await;
    assert_eq!(reply.status, 200, "R54 answers 200 (status {})", reply.status);
    // The body of a 200 holds the text: the message gives no part of it.
    reply.json()["id"].as_str().unwrap_or_else(|| panic!("the answer of 200 has no id")).to_string()
}

/// The `revoked_at` of the secret row `id`: `None` when the row is gone.
fn revoked_at(auth: &TestAuth, id: &str) -> Option<Option<i64>> {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT revoked_at FROM _api_tokens WHERE id = ?1", [id], |row| row.get(0)).optional())
        .expect("the read")
}

/// The count of rows that `sql` (one bound value) counts.
fn count(auth: &TestAuth, sql: &'static str, value: &str) -> i64 {
    let value = value.to_string();
    auth.database().auth_read(move |conn| conn.query_row(sql, [value], |row| row.get(0))).expect("the count")
}

/// The events `app_password.revoked`.
fn revoked_events(auth: &TestAuth) -> Vec<TestEvent> {
    auth.events().into_iter().filter(|event| event.event == "app_password.revoked").collect()
}

/// A socket of `access`, subscribed (`s1`) to `app_passwords`.
async fn subscribed(auth: &TestAuth, access: &str) -> Client {
    subscribed_with_snapshot(auth, access).await.0
}

/// [`subscribed`], with the snapshot of the subscription.
async fn subscribed_with_snapshot(auth: &TestAuth, access: &str) -> (Client, Value) {
    let (mut client, ready) = auth.socket(access).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client.send(json!({"t": "sub", "id": "s1", "collection": "app_passwords", "where": null})).await;
    let snapshot = client.next().await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    (client, snapshot)
}

/// The ids of the rows of a snapshot.
fn snapshot_ids(snapshot: &Value) -> Vec<String> {
    let rows = snapshot["rows"].as_array().unwrap_or_else(|| panic!("a snapshot has rows: {snapshot}"));
    rows.iter().filter_map(|row| row["id"].as_str().map(ToString::to_string)).collect()
}

/// The `writeResult` of a sync delete of the row `id` of `app_passwords` on `client`.
async fn sync_delete(client: &mut Client, write: &str, id: &str) -> Value {
    let op = json!({"op": "delete", "collection": "app_passwords", "id": id});
    client.send(json!({"t": "write", "id": write, "key": format!("{write:0>16}"), "ops": [op]})).await;
    loop {
        let message = client.next().await;
        if message["t"] == "writeResult" {
            return message;
        }
    }
}

/// The text of the trigger of ruling 11 in `TRIGGERS`.
fn trigger_text() -> &'static str {
    TRIGGERS.iter().find(|(name, _)| *name == TRIGGER).map(|(_, text)| *text).unwrap_or_default()
}

/// The text that SQLite keeps for the trigger of ruling 11, `None` when it is missing.
fn stored_trigger(auth: &TestAuth) -> Option<String> {
    auth.database()
        .auth_read(|conn| {
            conn.query_row("SELECT sql FROM sqlite_schema WHERE type = 'trigger' AND name = ?1", [TRIGGER], |row| row.get(0)).optional()
        })
        .expect("the read")
}

/// D1 (fact B4): the owner's sync delete revokes the secret in the commit of the delete (`revoked_at = 0`, while the
/// worker is held); after the worker, the secret has the time of its run and one event `app_password.revoked` names
/// the id.
#[tokio::test]
async fn a_sync_delete_revokes_the_secret_at_once() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (alice, signed) = member(&auth).await;
    let id = app_password(&auth, &signed).await;
    assert_eq!(revoked_at(&auth, &id), Some(None), "the new secret is live");
    let mut client = subscribed(&auth, &signed.access_token).await;
    auth.clock().advance(std::time::Duration::from_secs(5));
    let (reached, release) = auth.auth().hold_user_change_end();
    let delete = sync_delete(&mut client, "w1", &id).await;
    assert!(delete["error"].is_null(), "the owner deletes the row: {delete}");
    assert_eq!(count(&auth, "SELECT count(*) FROM app_passwords WHERE id = ?1", &id), 0, "the row is gone");
    assert_eq!(revoked_at(&auth, &id), Some(Some(DISABLE_REVOKED)), "the commit of the delete revokes the secret");
    let held = tokio::task::spawn_blocking(move || reached.recv_timeout(HANG_GUARD)).await.expect("the wait ends");
    assert!(held.is_ok(), "the worker reached the hold");
    assert_eq!(revoked_at(&auth, &id), Some(Some(DISABLE_REVOKED)), "the secret is revoked while the worker is held");
    assert!(revoked_events(&auth).is_empty(), "no event before the worker runs");
    release.send(()).expect("the release");
    auth.user_changes_settled().await;
    let now = auth.clock().now_ms();
    assert_eq!(revoked_at(&auth, &id), Some(Some(now)), "the worker writes the time of its run");
    let events = revoked_events(&auth);
    assert_eq!(events.len(), 1, "one event: {events:?}");
    assert_eq!(events[0].detail, json!({"appPasswordId": id}));
    assert_eq!(events[0].user.as_deref(), Some(alice.id.as_str()));
    assert_eq!(events[0].at, now);
    assert_eq!(count(&auth, "SELECT count(*) FROM _auth_changes WHERE user = ?1", &alice.id), 0, "the change row is handled");
}

/// D1b (review M5): raw SQL of server code (`db.sql`, the raw layer that JS raw SQL uses) deletes the row: the secret
/// is revoked in the commit of the statement (read while the worker is held), then the worker writes the time and one
/// event.
#[tokio::test]
async fn a_raw_sql_delete_revokes_the_secret() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (alice, signed) = member(&auth).await;
    let id = app_password(&auth, &signed).await;
    auth.clock().advance(std::time::Duration::from_secs(5));
    let (reached, release) = auth.auth().hold_user_change_end();
    let (database, row) = (auth.database().clone(), id.clone());
    let deleted = tokio::task::spawn_blocking(move || {
        let origin = Origin { request_id: "raw-delete".to_string(), caller: None, depth: 0, chain: Vec::new(), mark: None };
        database.sql(origin, "DELETE FROM app_passwords WHERE id = ?", &[SqlValue::Text(row)]).map(|rows| rows.len())
    })
    .await
    .expect("the statement ends");
    assert_eq!(deleted.as_ref().map_err(|error| error.message.clone()), Ok(&0), "the raw delete runs");
    assert_eq!(count(&auth, "SELECT count(*) FROM app_passwords WHERE id = ?1", &id), 0, "the row is gone");
    assert_eq!(revoked_at(&auth, &id), Some(Some(DISABLE_REVOKED)), "the commit of the statement revokes the secret");
    let held = tokio::task::spawn_blocking(move || reached.recv_timeout(HANG_GUARD)).await.expect("the wait ends");
    assert!(held.is_ok(), "the worker reached the hold");
    assert_eq!(revoked_at(&auth, &id), Some(Some(DISABLE_REVOKED)), "the secret is revoked while the worker is held");
    release.send(()).expect("the release");
    auth.user_changes_settled().await;
    let now = auth.clock().now_ms();
    assert_eq!(revoked_at(&auth, &id), Some(Some(now)), "the worker writes the time of its run");
    let events = revoked_events(&auth);
    assert_eq!(events.len(), 1, "one event: {events:?}");
    assert_eq!(events[0].detail, json!({"appPasswordId": id}));
    assert_eq!(events[0].user.as_deref(), Some(alice.id.as_str()));
}

/// D2 (Review Focus 2): another user's query does not hold the row, and his sync delete of it is `not_found` (the
/// read rule hides it); the secret stays live. The twins: alice's snapshot holds the row, and D1 is the owner's delete.
#[tokio::test]
async fn another_user_cannot_delete_it() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (alice, signed) = member(&auth).await;
    let (_, bob) = member(&auth).await;
    let id = app_password(&auth, &signed).await;
    let (_, own) = subscribed_with_snapshot(&auth, &signed.access_token).await;
    assert_eq!(snapshot_ids(&own), std::slice::from_ref(&id), "the twin: alice's query holds her row");
    let (mut client, snapshot) = subscribed_with_snapshot(&auth, &bob.access_token).await;
    assert!(snapshot_ids(&snapshot).is_empty(), "bob's query does not hold the row of alice: {snapshot}");
    let delete = sync_delete(&mut client, "w1", &id).await;
    assert_eq!(delete["error"]["code"], "not_found", "{delete}");
    assert_eq!(count(&auth, "SELECT count(*) FROM app_passwords WHERE user = ?1", &alice.id), 1, "the row stays");
    auth.user_changes_settled().await;
    assert_eq!(revoked_at(&auth, &id), Some(None), "the secret stays live");
    assert!(revoked_events(&auth).is_empty(), "no event");
}

/// D3: a dropped trigger comes back at the next `install`, with its text, and revokes again.
#[tokio::test]
async fn the_trigger_is_made_again() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    assert!(!trigger_text().is_empty(), "the trigger is listed");
    assert_eq!(stored_trigger(&auth).as_deref(), Some(trigger_text()), "install made the trigger");
    auth.database()
        .system_write(Vec::new(), |tx| tx.execute_batch("DROP TRIGGER \"app_passwords_revoke\"").map_err(WriteError::from))
        .expect("the drop");
    assert_eq!(stored_trigger(&auth), None, "the trigger is gone");
    install(auth.database()).expect("install");
    assert_eq!(stored_trigger(&auth).as_deref(), Some(trigger_text()), "install made the trigger again");
    let (_, signed) = member(&auth).await;
    let id = app_password(&auth, &signed).await;
    let mut client = subscribed(&auth, &signed.access_token).await;
    let delete = sync_delete(&mut client, "w1", &id).await;
    assert!(delete["error"].is_null(), "{delete}");
    auth.user_changes_settled().await;
    assert!(revoked_at(&auth, &id).flatten().is_some_and(|at| at > DISABLE_REVOKED), "the trigger made again revokes");
}

/// D4 (fact B4): the delete of a user takes the rows of `app_passwords` (the cascade) and the secret rows; the trigger
/// runs in the cascade (the writer gives its change), and the worker handles that change with no error line.
#[tokio::test]
async fn a_user_delete_removes_rows_and_secrets() {
    let lines = log_lines();
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (alice, signed) = member(&auth).await;
    let id = app_password(&auth, &signed).await;
    let service = auth.auth().clone();
    let user = alice.id.clone();
    tokio::task::spawn_blocking(move || ferrobase_auth::ops::user_delete(&service, &CLI, &user))
        .await
        .expect("the delete ends")
        .expect("the delete");
    auth.user_changes_settled().await;
    assert_eq!(count(&auth, "SELECT count(*) FROM app_passwords WHERE user = ?1", &alice.id), 0, "no row is left");
    assert_eq!(count(&auth, "SELECT count(*) FROM _api_tokens WHERE user = ?1", &alice.id), 0, "no secret row is left");
    assert_eq!(revoked_at(&auth, &id), None);
    let kinds: Vec<String> = auth.user_changes().into_iter().filter(|change| change.user == alice.id).map(|change| change.kind).collect();
    assert!(kinds.iter().any(|kind| kind == "deleted"), "the delete of the user: {kinds:?}");
    assert!(kinds.iter().any(|kind| kind == "app_password_revoked"), "the trigger ran in the cascade: {kinds:?}");
    assert_eq!(count(&auth, "SELECT count(*) FROM _auth_changes WHERE user = ?1", &alice.id), 0, "each change row is handled");
    let log = logged(lines);
    assert!(log.contains("ferrobase"), "the log has lines of the server");
    // The subscriber is global: only the error line of an unknown kind for this kind counts, not a line of another test.
    let errors: Vec<&str> =
        log.lines().filter(|line| line.contains("ERROR") && line.contains(UNKNOWN_KIND) && line.contains("app_password_revoked")).collect();
    assert!(errors.is_empty(), "the kind is known: {errors:?}");
}

/// D5 (fact A18): the trim keeps a revoked secret for the retention, then deletes it.
#[tokio::test]
async fn a_revoked_secret_is_trimmed() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (_, signed) = member(&auth).await;
    let id = app_password(&auth, &signed).await;
    let mut client = subscribed(&auth, &signed.access_token).await;
    let delete = sync_delete(&mut client, "w1", &id).await;
    assert!(delete["error"].is_null(), "{delete}");
    auth.user_changes_settled().await;
    assert!(revoked_at(&auth, &id).flatten().is_some_and(|at| at > DISABLE_REVOKED), "the worker wrote the time of the revoke");
    auth.auth().trim().expect("the trim");
    assert!(revoked_at(&auth, &id).is_some(), "the trim keeps the secret during the retention");
    auth.clock().advance(std::time::Duration::from_millis(u64::try_from(30 * DAY_MS).expect("a duration") + 1));
    auth.auth().trim().expect("the trim");
    assert_eq!(revoked_at(&auth, &id), None, "the trim deletes the secret after the retention");
}

/// D6 (controller ruling C1): the effect of a disable writes the time only to the API tokens of the kind `personal`.
/// An app password secret that the disable trigger marked keeps the mark until the revoke of its row, which writes the
/// time and the one event `app_password.revoked`.
#[tokio::test]
async fn a_disable_leaves_the_secret_to_the_revoke_of_its_row() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (alice, signed) = member(&auth).await;
    let id = app_password(&auth, &signed).await;
    auth.api_token(&alice, &["read"]).await;
    auth.clock().advance(std::time::Duration::from_secs(5));
    let (service, user) = (auth.auth().clone(), alice.id.clone());
    tokio::task::spawn_blocking(move || ferrobase_auth::ops::user_set_disabled(&service, &CLI, &user, true))
        .await
        .expect("the disable ends")
        .expect("the disable");
    auth.user_changes_settled().await;
    let personal = count(&auth, "SELECT count(*) FROM _api_tokens WHERE user = ?1 AND kind = 'personal' AND revoked_at > 0", &alice.id);
    assert_eq!(personal, 1, "the positive control: the disable wrote the time of the API token");
    assert_eq!(revoked_at(&auth, &id), Some(Some(DISABLE_REVOKED)), "the disable marks the app password and writes no time");
    assert!(revoked_events(&auth).is_empty(), "no event before the revoke of the row");
    // A record write of server code: the trigger runs on this path too.
    let delete = ferrobase_data::Op::Delete {
        collection: ferrobase_data::CollectionName::parse("app_passwords").expect("name"),
        id: id.clone().into(),
    };
    let database = auth.database().clone();
    tokio::task::spawn_blocking(move || database.system_write(vec![delete], |_| Ok::<(), WriteError>(())))
        .await
        .expect("the write ends")
        .expect("the delete");
    auth.user_changes_settled().await;
    let now = auth.clock().now_ms();
    assert_eq!(revoked_at(&auth, &id), Some(Some(now)), "the revoke of the row writes the time");
    let events = revoked_events(&auth);
    assert_eq!(events.len(), 1, "one event: {events:?}");
    assert_eq!(events[0].detail, json!({"appPasswordId": id}));
}
