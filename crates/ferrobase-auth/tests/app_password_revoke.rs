//! A delete of a row of `app_passwords` revokes its secret (plan dav-1a, Task 2, ruling 11): the trigger
//! `app_passwords_revoke` marks the secret row in the transaction of the delete, on each delete path, and the change
//! worker then writes the time of its run and one event `app_password.revoked`. The other revoke paths of Task 3
//! (ruling 14: R14, `user.set_password`, a disable, a master key rotation, `secrets.reset`) and the ops of ruling 13
//! delete the rows, so they use the same trigger. No test waits on real time: the
//! server's clock is a `TestClock`, a socket test waits on a frame, and the worker is held or waited on with
//! `user_changes_settled`.
use std::sync::{Arc, Mutex, OnceLock};

use ferrobase_auth::{
    Actor,
    mail::{Mail, MailKind},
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

/// A member and a new session of it (R54 needs a fresh proof). A second member comes first: `member` is the owner role
/// of the default settings (the first role), and the disable of the last owner is `last_owner` (plan mail-1b, ruling 8).
async fn member(auth: &TestAuth) -> (TestUser, Signed) {
    auth.make_user("member").await;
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
    assert_eq!(events[0].actor.as_deref(), Some("system"), "the worker is the actor of a delete by a client");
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

/// D6 (plan Task 3): the effect of a disable writes the time of the API tokens of the kind
/// `personal`, and deletes the user's rows of `app_passwords` in its transaction: the delete of each row writes the time
/// of its secret and its one event `app_password.revoked`. No secret stays marked with no path that writes its time.
/// A record write of server code (`Op::Delete`) revokes a secret too.
#[tokio::test]
async fn a_disable_deletes_the_rows_and_the_secrets_get_their_time() {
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
    let now = auth.clock().now_ms();
    let personal = count(&auth, "SELECT count(*) FROM _api_tokens WHERE user = ?1 AND kind = 'personal' AND revoked_at > 0", &alice.id);
    assert_eq!(personal, 1, "the positive control: the disable wrote the time of the API token");
    assert_eq!(count(&auth, "SELECT count(*) FROM app_passwords WHERE user = ?1", &alice.id), 0, "the disable deletes the row");
    assert_eq!(revoked_at(&auth, &id), Some(Some(now)), "the delete of the row writes the time of the secret");
    let events = revoked_events(&auth);
    assert_eq!(events.len(), 1, "one event: {events:?}");
    assert_eq!(events[0].detail, json!({"appPasswordId": id}));
    // A record write of server code: the trigger runs on this path too.
    let (_, bob) = member(&auth).await;
    let other = app_password(&auth, &bob).await;
    let delete = ferrobase_data::Op::Delete {
        collection: ferrobase_data::CollectionName::parse("app_passwords").expect("name"),
        id: other.clone().into(),
    };
    let database = auth.database().clone();
    tokio::task::spawn_blocking(move || database.system_write(vec![delete], |_| Ok::<(), WriteError>(())))
        .await
        .expect("the write ends")
        .expect("the delete");
    auth.user_changes_settled().await;
    assert_eq!(revoked_at(&auth, &other), Some(Some(auth.clock().now_ms())), "the record delete writes the time");
    assert_eq!(revoked_events(&auth).len(), 2, "one more event");
}

/// The ids of `n` deletes of the subscription `s1` that `client` gets next; other frames are skipped.
async fn deleted_ids(client: &mut Client, n: usize) -> Vec<String> {
    let mut ids = Vec::new();
    while ids.len() < n {
        let frame = client.next().await;
        if frame["t"] == "change" && frame["sub"] == "s1" && frame["event"] == "delete" {
            ids.push(frame["id"].as_str().unwrap_or_else(|| panic!("a delete has an id: {frame}")).to_string());
        }
    }
    ids.sort();
    ids
}

/// The ids of two new app passwords of `signed`, sorted.
async fn two_app_passwords(auth: &TestAuth, signed: &Signed) -> Vec<String> {
    let mut ids = vec![app_password(auth, signed).await, app_password(auth, signed).await];
    ids.sort();
    ids
}

/// The events `app_password.revoked` that name `id`.
fn events_of(auth: &TestAuth, id: &str) -> usize {
    revoked_events(auth).iter().filter(|event| event.detail["appPasswordId"] == json!(id)).count()
}

/// Asserts that `user` has no row of `app_passwords`, and that each secret of `ids` has a time of revoke and one event.
fn assert_removed(auth: &TestAuth, user: &str, ids: &[String], what: &str) {
    assert!(!ids.is_empty(), "{what}: a list of ids");
    assert_eq!(count(auth, "SELECT count(*) FROM app_passwords WHERE user = ?1", user), 0, "{what}: no row is left");
    for id in ids {
        let at = revoked_at(auth, id).flatten();
        assert!(at.is_some_and(|at| at > DISABLE_REVOKED), "{what}: the secret {id} has the time of its revoke ({at:?})");
        assert_eq!(events_of(auth, id), 1, "{what}: one event for {id}");
    }
}

/// Asserts that each id of `ids` has its row of `app_passwords` and a live secret.
fn assert_kept(auth: &TestAuth, ids: &[String], what: &str) {
    assert!(!ids.is_empty(), "{what}: a list of ids");
    for id in ids {
        assert_eq!(count(auth, "SELECT count(*) FROM app_passwords WHERE id = ?1", id), 1, "{what}: the row {id} stays");
        assert_eq!(revoked_at(auth, id), Some(None), "{what}: the secret {id} stays live");
    }
}

/// The token of the last reset mail to `to`.
async fn reset_token(auth: &TestAuth, to: &str) -> String {
    let mails: Vec<Mail> = auth.mails().await.into_iter().filter(|mail| mail.to == to && mail.kind == MailKind::Reset).collect();
    let mail = mails.last().unwrap_or_else(|| panic!("no reset mail"));
    let start = mail.text.find("fb_reset_").unwrap_or_else(|| panic!("the reset mail has no token"));
    mail.text[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect()
}

/// R1 (plan Task 3, ruling 14): R14 with a reset token deletes each row of the user and revokes each secret, and
/// `user.set_password` does too; a socket of the user (an API token, which both keep) gets each delete. The twin: R12,
/// a change by the user, keeps them.
#[tokio::test]
async fn a_reset_and_a_set_remove_them() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (alice, signed) = member(&auth).await;
    let kept = two_app_passwords(&auth, &signed).await;
    let token = auth.api_token(&alice, &["read"]).await;
    let mut client = subscribed(&auth, &token).await;
    let change = json!({"password": "a new long password of alice"});
    let changed = auth.http().with_bearer(&signed.access_token).post("/api/auth/password/change", &change).await;
    assert_eq!(changed.status, 204, "R12 (status {})", changed.status);
    auth.user_changes_settled().await;
    assert_kept(&auth, &kept, "R12");
    let requested = auth.http().post("/api/auth/password/reset/request", &json!({"email": alice.email})).await;
    assert_eq!(requested.status, 202, "R13 (status {})", requested.status);
    let reset = reset_token(&auth, &alice.email).await;
    let confirm = json!({"token": reset, "password": "a reset long password of alice"});
    let confirmed = auth.http().post("/api/auth/password/reset/confirm", &confirm).await;
    assert_eq!(confirmed.status, 204, "R14 (status {})", confirmed.status);
    auth.user_changes_settled().await;
    assert_removed(&auth, &alice.id, &kept, "R14");
    assert_eq!(deleted_ids(&mut client, kept.len()).await, kept, "the socket gets each delete of R14");
    let reset_alice = TestUser { password: "a reset long password of alice".into(), ..alice.clone() };
    let signed = auth.sign_in(&reset_alice).await;
    let set = two_app_passwords(&auth, &signed).await;
    ferrobase_auth::ops::user_set_password(auth.auth(), &CLI, &alice.id, "a set long password of alice").await.expect("the set");
    auth.user_changes_settled().await;
    assert_removed(&auth, &alice.id, &set, "user.set_password");
    assert_eq!(deleted_ids(&mut client, set.len()).await, set, "the socket gets each delete of the set");
}

/// R2 (plan Task 3, ruling 14): a disable deletes the rows, and each secret gets its time and
/// exactly one event `app_password.revoked` (no `api_token.revoked`); an enable brings back no row and no live secret.
#[tokio::test]
async fn a_disable_removes_them_and_an_enable_does_not_bring_them_back() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (alice, signed) = member(&auth).await;
    let ids = two_app_passwords(&auth, &signed).await;
    let set_disabled = |disabled: bool| {
        let (service, user) = (auth.auth().clone(), alice.id.clone());
        tokio::task::spawn_blocking(move || ferrobase_auth::ops::user_set_disabled(&service, &CLI, &user, disabled))
    };
    set_disabled(true).await.expect("the disable ends").expect("the disable");
    auth.user_changes_settled().await;
    assert_removed(&auth, &alice.id, &ids, "the disable");
    // Each event of alice that names an app password: its create and exactly one `app_password.revoked`; no
    // `api_token.revoked` and no other event names it.
    let events: Vec<TestEvent> = auth.events().into_iter().filter(|event| event.user.as_deref() == Some(alice.id.as_str())).collect();
    assert!(!events.is_empty(), "alice has events");
    for id in &ids {
        let mut names: Vec<&str> =
            events.iter().filter(|event| event.detail.to_string().contains(id.as_str())).map(|event| event.event.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["app_password.created", "app_password.revoked"], "the events that name {id}");
    }
    set_disabled(false).await.expect("the enable ends").expect("the enable");
    auth.user_changes_settled().await;
    assert_eq!(count(&auth, "SELECT count(*) FROM app_passwords WHERE user = ?1", &alice.id), 0, "the enable brings back no row");
    let live = count(&auth, "SELECT count(*) FROM _api_tokens WHERE user = ?1 AND kind = 'app_password' AND revoked_at IS NULL", &alice.id);
    assert_eq!(live, 0, "no live secret after the enable");
    for id in &ids {
        assert_eq!(events_of(&auth, id), 1, "still one event for {id}");
    }
}

/// R2b (plan Task 3, review 16, item 6): the effect of a disable that runs after an enable (its first run failed)
/// deletes only the rows whose secret the disable marked; an app password made after the enable stays live.
#[tokio::test]
async fn a_late_disable_effect_keeps_a_new_app_password() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (alice, signed) = member(&auth).await;
    let old = app_password(&auth, &signed).await;
    let set_disabled = |disabled: bool| {
        let (service, user) = (auth.auth().clone(), alice.id.clone());
        tokio::task::spawn_blocking(move || ferrobase_auth::ops::user_set_disabled(&service, &CLI, &user, disabled))
    };
    auth.auth().fail_next_user_change();
    set_disabled(true).await.expect("the disable ends").expect("the disable");
    auth.user_changes_settled().await;
    assert_eq!(revoked_at(&auth, &old), Some(Some(DISABLE_REVOKED)), "the disable marked the secret; its effect failed");
    // The enable is the next write: the writer gives the change row again, and the worker holds before its effect.
    let (reached, release) = auth.auth().hold_user_change_end();
    set_disabled(false).await.expect("the enable ends").expect("the enable");
    let held = tokio::task::spawn_blocking(move || reached.recv_timeout(HANG_GUARD)).await.expect("the wait ends");
    assert!(held.is_ok(), "the worker reached the hold");
    let new = app_password(&auth, &auth.sign_in(&alice).await).await;
    release.send(()).expect("the release");
    auth.user_changes_settled().await;
    assert_eq!(count(&auth, "SELECT count(*) FROM app_passwords WHERE id = ?1", &old), 0, "the marked row goes");
    assert!(revoked_at(&auth, &old).flatten().is_some_and(|at| at > DISABLE_REVOKED), "the marked secret gets its time");
    assert_eq!(events_of(&auth, &old), 1, "one event for the marked secret");
    assert_kept(&auth, &[new], "an app password made after the enable");
}

/// R2c (plan Task 3, fix round 1, M2): a delete of one app password whose change runs before a late disable effect
/// writes the time of each marked secret of the user, also of a secret that the disable marked. The late effect (the
/// user is enabled by now) still deletes each row whose secret is revoked; an app password made after the enable stays.
/// The hold seam gives the order: the worker holds on the change of the delete while the disable and the enable commit.
#[tokio::test]
async fn a_late_disable_effect_after_a_revoke_leaves_no_dead_row() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (alice, signed) = member(&auth).await;
    let (deleted, marked) = (app_password(&auth, &signed).await, app_password(&auth, &signed).await);
    let set_disabled = |disabled: bool| {
        let (service, user) = (auth.auth().clone(), alice.id.clone());
        tokio::task::spawn_blocking(move || ferrobase_auth::ops::user_set_disabled(&service, &CLI, &user, disabled))
    };
    let (reached, release) = auth.auth().hold_user_change_end();
    let delete = ferrobase_data::Op::Delete {
        collection: ferrobase_data::CollectionName::parse("app_passwords").expect("name"),
        id: deleted.clone().into(),
    };
    let database = auth.database().clone();
    tokio::task::spawn_blocking(move || database.system_write(vec![delete], |_| Ok::<(), WriteError>(())))
        .await
        .expect("the write ends")
        .expect("the delete");
    let held = tokio::task::spawn_blocking(move || reached.recv_timeout(HANG_GUARD)).await.expect("the wait ends");
    assert!(held.is_ok(), "the worker holds on the change of the delete");
    set_disabled(true).await.expect("the disable ends").expect("the disable");
    set_disabled(false).await.expect("the enable ends").expect("the enable");
    assert_eq!(revoked_at(&auth, &marked), Some(Some(DISABLE_REVOKED)), "the disable marked the other secret");
    let new = app_password(&auth, &auth.sign_in(&alice).await).await;
    release.send(()).expect("the release");
    auth.user_changes_settled().await;
    for id in [&deleted, &marked] {
        assert_eq!(count(&auth, "SELECT count(*) FROM app_passwords WHERE id = ?1", id), 0, "no dead row is left: {id}");
        assert!(revoked_at(&auth, id).flatten().is_some_and(|at| at > DISABLE_REVOKED), "the secret {id} has its time");
        assert_eq!(events_of(&auth, id), 1, "one event for {id}");
    }
    assert_kept(&auth, &[new], "an app password made after the enable");
}

/// R3 (plan Task 3, ruling 13): `app_password.list` gives the views with no secret; `app_password.revoke` with `id`
/// deletes one row, with no `id` each row; a member on another member is `forbidden` (the twin: the CLI passes); an
/// unknown user is `not_found`.
#[tokio::test]
async fn the_ops_list_and_revoke() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (alice, signed) = member(&auth).await;
    let (bob, bob_signed) = member(&auth).await;
    let first = app_password(&auth, &signed).await;
    // A later time: the order of the list is the order of `created`.
    auth.clock().advance(std::time::Duration::from_secs(1));
    let rest = two_app_passwords(&auth, &signed).await;
    let listed = auth.control(&json!({"v": 1, "op": "app_password.list", "args": {"user": alice.email}})).await;
    assert_eq!(listed["ok"], true, "{listed}");
    let rows = listed["result"]["appPasswords"].as_array().cloned().unwrap_or_default();
    let ids: Vec<&str> = rows.iter().filter_map(|row| row["id"].as_str()).collect();
    assert_eq!(ids.len(), 3, "each row of alice: {listed}");
    assert_eq!(ids[0], first.as_str(), "oldest first");
    for row in &rows {
        let mut keys: Vec<&str> = row.as_object().map(|row| row.keys().map(String::as_str).collect()).unwrap_or_default();
        keys.sort_unstable();
        assert_eq!(keys, ["created", "id", "lastUsed", "name", "scopes"], "no secret in a view");
        assert_eq!(row["name"], "a phone");
        assert_eq!(row["scopes"], json!(["dav", "mail"]));
        assert!(row["created"].as_i64().is_some_and(|at| at > 0), "{row}");
    }
    let member_actor = Actor::User {
        id: ferrobase_data::UserId::from(bob.id.clone()),
        session: bob_signed.session.clone(),
        superuser: false,
        role: "member".into(),
        api_token: false,
    };
    let refused = ferrobase_auth::ops::app_password_list(auth.auth(), &member_actor, &alice.id).expect_err("a member");
    assert_eq!(refused.code, "forbidden");
    let refused = ferrobase_auth::ops::app_password_revoke(auth.auth(), &member_actor, &alice.id, None).expect_err("a member");
    assert_eq!(refused.code, "forbidden");
    assert_kept(&auth, std::slice::from_ref(&first), "a refused revoke");
    let unknown = auth.control(&json!({"v": 1, "op": "app_password.list", "args": {"user": "nobody@example.test"}})).await;
    assert_eq!(unknown["error"]["code"], "not_found", "{unknown}");
    let unknown = auth.control(&json!({"v": 1, "op": "app_password.revoke", "args": {"user": "nobody@example.test"}})).await;
    assert_eq!(unknown["error"]["code"], "not_found", "{unknown}");
    // An id of another user's app password: the revoke for alice deletes nothing, and bob's row and secret stay.
    let bobs = app_password(&auth, &bob_signed).await;
    let cross = auth.control(&json!({"v": 1, "op": "app_password.revoke", "args": {"user": alice.id, "id": bobs}})).await;
    assert_eq!(cross["result"], json!({"revoked": 0}), "{cross}");
    auth.user_changes_settled().await;
    assert_kept(&auth, std::slice::from_ref(&bobs), "the id of another user");
    let one = auth.control(&json!({"v": 1, "op": "app_password.revoke", "args": {"user": alice.id, "id": first}})).await;
    assert_eq!(one["result"], json!({"revoked": 1}), "{one}");
    auth.user_changes_settled().await;
    assert_eq!(revoked_at(&auth, &first).flatten().map(|at| at > DISABLE_REVOKED), Some(true), "the revoke of one");
    assert_kept(&auth, &rest, "the revoke of one keeps the others");
    let events = revoked_events(&auth);
    let actors: Vec<Option<&str>> =
        events.iter().filter(|event| event.detail["appPasswordId"] == json!(first)).map(|event| event.actor.as_deref()).collect();
    assert_eq!(actors, [Some("cli")], "one event of the revoke, with the operator as the actor");
    let each = auth.control(&json!({"v": 1, "op": "app_password.revoke", "args": {"user": alice.email}})).await;
    assert_eq!(each["result"], json!({"revoked": 2}), "{each}");
    auth.user_changes_settled().await;
    assert_removed(&auth, &alice.id, &rest, "the revoke of each");
    let after = auth.control(&json!({"v": 1, "op": "app_password.list", "args": {"user": alice.id}})).await;
    assert_eq!(after["result"], json!({"appPasswords": []}), "{after}");
}

/// R5 (plan Task 3, ruling 14): a master key rotation deletes the rows of each user and revokes each secret, and a
/// subscribed socket of the user gets each delete. A new app password after the rotation has a live secret (the check
/// of such a password with `verify_basic` is the work of Task 5).
#[tokio::test]
async fn a_master_key_rotation_removes_them() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (alice, signed) = member(&auth).await;
    let (bob, bob_signed) = member(&auth).await;
    let alice_ids = two_app_passwords(&auth, &signed).await;
    let bob_ids = vec![app_password(&auth, &bob_signed).await];
    let token = auth.api_token(&alice, &["read"]).await;
    let mut client = subscribed(&auth, &token).await;
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    assert_eq!(rotated["ok"], true, "{rotated}");
    auth.user_changes_settled().await;
    assert_eq!(deleted_ids(&mut client, alice_ids.len()).await, alice_ids, "the socket gets each delete of the rotation");
    assert_removed(&auth, &alice.id, &alice_ids, "the rotation, alice");
    assert_removed(&auth, &bob.id, &bob_ids, "the rotation, bob");
    let signed = auth.sign_in(&alice).await;
    let new = app_password(&auth, &signed).await;
    assert_eq!(revoked_at(&auth, &new), Some(None), "a new app password after the rotation is live");
}

/// R6 (plan Task 3, ruling 14): `reset_secrets` on the database of a stopped server deletes the rows of each user and
/// marks each secret in its transaction; the change rows wait for the next start, which writes the times and events.
#[tokio::test]
async fn secrets_reset_removes_them() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (alice, signed) = member(&auth).await;
    let ids = two_app_passwords(&auth, &signed).await;
    let stopped = auth.stop().await;
    let key = stopped.data_dir().join("secret.key");
    std::fs::remove_file(&key).expect("the old key file goes");
    {
        use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&key).expect("the key file");
        file.write_all(&[3_u8; 32]).expect("another key: the key is lost");
    }
    {
        let (db, clock) = stopped.open_database();
        ferrobase_auth::ops::reset_secrets(stopped.data_dir(), &db, &clock, &[]).expect("the reset");
        let user = alice.id.clone();
        let (rows, marked, waiting): (i64, i64, i64) = db
            .auth_read(move |conn| {
                conn.query_row(
                    "SELECT (SELECT count(*) FROM app_passwords WHERE user = ?1), \
                     (SELECT count(*) FROM _api_tokens WHERE user = ?1 AND kind = 'app_password' AND revoked_at = ?2), \
                     (SELECT count(*) FROM _auth_changes WHERE user = ?1 AND kind = 'app_password_revoked')",
                    rusqlite::params![user, DISABLE_REVOKED],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
            })
            .expect("the counts");
        assert_eq!(rows, 0, "the reset deletes each row");
        assert_eq!(marked, 2, "the reset revokes each secret in its transaction");
        assert!(waiting > 0, "the change rows wait for the next start");
    }
    let auth = stopped.start().await.unwrap_or_else(|(message, _)| panic!("a start after the reset: {message}"));
    auth.user_changes_settled().await;
    assert_removed(&auth, &alice.id, &ids, "the next start");
    assert_eq!(count(&auth, "SELECT count(*) FROM _auth_changes WHERE user = ?1", &alice.id), 0, "each change row is handled");
}
