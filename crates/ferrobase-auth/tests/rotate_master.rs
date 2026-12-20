//! The master key rotation and `reset-secrets` (spec 10, 26.2, 28; plan Task 12): the op `key.rotate_master` beside a
//! running server, its roll back, the crash window of the key file, the list of wrapped values, and the offline reset.
//! No test waits on real time.
use std::{
    io::Write as _,
    os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _},
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

use ferrobase_auth::{
    ops,
    schema::PRIVATE_TABLES,
    secrets::{WRAPPED, WrapLabel},
    test_provider::{Browser, TEST_OAUTH_RETURN, TestProvider, fragment, pkce},
    test_support::{Reply, SettingsPatch, TestAuth, TestEvent},
    tls_store::{load_account, load_certs, save_account, save_cert},
    totp,
};
use ferrobase_data::{Clock as _, WriteError};
use hmac::{Hmac, Mac as _};
use serde_json::{Value, json};
use sha2::Sha256;

const WHOAMI: &str = "/api/auth/_test/whoami";
const REFRESH: &str = "/api/auth/refresh";

/// The log lines of the process, for the check that no line holds a key.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(bytes);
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
        let subscriber =
            tracing_subscriber::fmt().with_writer(move || writer.clone()).with_ansi(false).with_max_level(tracing::Level::TRACE).finish();
        tracing::subscriber::set_global_default(subscriber).expect("one subscriber for the process");
        lines
    })
}

fn result(answer: &Value) -> &Value {
    assert_eq!(answer["ok"], true, "{answer}");
    &answer["result"]
}

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

async fn whoami(auth: &TestAuth, access: &str) -> Reply {
    auth.http().with_bearer(access).post(WHOAMI, &json!({})).await
}

/// R3 with a body token: the new access token after a check that it works.
async fn refresh_works(auth: &TestAuth, token: &str) -> String {
    let reply = auth.http().post(REFRESH, &json!({"refreshToken": token})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let access = reply.json()["accessToken"].as_str().expect("accessToken").to_string();
    assert_eq!(whoami(auth, &access).await.status, 200, "the new access token works");
    reply.json()["refreshToken"].as_str().expect("refreshToken").to_string()
}

/// The keyed hash that `_meta('auth_key_check')` holds for `key` (spec 10).
fn check_of(key: &[u8]) -> Vec<u8> {
    let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(key).expect("a key");
    mac.update(b"ferrobase/1/key-check");
    mac.finalize().into_bytes().to_vec()
}

fn stored_check(auth: &TestAuth) -> Vec<u8> {
    auth.database()
        .auth_read(|conn| conn.query_row("SELECT value FROM _meta WHERE key = 'auth_key_check'", [], |row| row.get(0)))
        .expect("the check value")
}

/// Each regular file of `dir` (not below it) with its bytes.
fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .expect("the directory")
        .filter_map(|entry| {
            let entry = entry.expect("an entry");
            let meta = std::fs::symlink_metadata(entry.path()).expect("metadata");
            meta.is_file().then(|| (entry.file_name().to_string_lossy().into_owned(), std::fs::read(entry.path()).expect("the file")))
        })
        .collect();
    files.sort();
    files
}

/// Writes `bytes` to `path` with mode 0600, in place of what is there.
fn write_key(path: &Path, bytes: &[u8]) {
    let _ = std::fs::remove_file(path);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).expect("the key file");
    file.write_all(bytes).expect("the key");
}

fn events_named<'a>(events: &'a [TestEvent], name: &str) -> Vec<&'a TestEvent> {
    events.iter().filter(|event| event.event == name).collect()
}

/// Spec 10 and plan Task 12 `rotate_master_key_signing_keys`: the op beside a server with a signed-in user. On the
/// same process, the old access token, a refresh and a new access token work. `secret.key` holds a new key,
/// `secret.key.new` is gone, and the check value fits the new key. A restart works; a start with the old key fails.
#[tokio::test]
async fn rotate_master_key_signing_keys() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let key_file = auth.data_dir().join("secret.key");
    let old_key = std::fs::read(&key_file).expect("the key file");
    assert_eq!(stored_check(&auth), check_of(&old_key), "the positive control of the check");
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    let rotated = result(&rotated);
    assert!(rotated["rewrapped"].as_u64().is_some_and(|count| count >= 1), "{rotated}");
    assert!(rotated.get("key").is_none(), "no key in the answer without toEnv: {rotated}");
    assert_eq!(whoami(&auth, &signed.access_token).await.status, 200, "the old access token");
    let family_keys = |auth: &TestAuth| -> i64 {
        auth.database()
            .auth_read(|conn| conn.query_row("SELECT count(*) FROM _sessions WHERE family_key IS NOT NULL", [], |row| row.get(0)))
            .expect("a count")
    };
    assert_eq!(family_keys(&auth), 1, "the rotation sealed the family key again (the ruling after Task 12)");
    refresh_works(&auth, &signed.refresh_token).await;
    let new_key = std::fs::read(&key_file).expect("the key file");
    assert_eq!(new_key.len(), 32);
    assert_ne!(new_key, old_key, "a new key");
    assert_eq!(std::fs::symlink_metadata(&key_file).expect("the key file").permissions().mode() & 0o777, 0o600);
    assert!(!auth.data_dir().join("secret.key.new").exists(), "one key file");
    assert_eq!(stored_check(&auth), check_of(&new_key), "the check value fits the new key");
    let events = auth.events();
    let done = events_named(&events, "key.master_rotated");
    assert_eq!(done.len(), 1, "{events:?}");
    assert_eq!(done[0].actor.as_deref(), Some("cli"));
    assert_eq!(done[0].detail["rewrapped"], rotated["rewrapped"]);
    // A new session signs with the same signing key, now wrapped with the new key.
    let again = auth.sign_in(&user).await;
    assert_eq!(whoami(&auth, &again.access_token).await.status, 200);
    let auth = auth.restart().await;
    assert_eq!(whoami(&auth, &auth.sign_in(&user).await.access_token).await.status, 200, "a restart with the new key");
    let stopped = auth.stop().await;
    write_key(&stopped.data_dir().join("secret.key"), &old_key);
    let (refused, _) = stopped.start().await.err().expect("a start with the old key fails");
    assert!(refused.contains("reset-secrets"), "{refused}");
}

/// The ruling after Task 12 (it corrects the ruling after Task 11): a master key rotation seals each family key again, so
/// the reuse of a token from before the rotation is still detected. The current token refreshes after the rotation (the
/// positive control); then a verified token of an older generation, from before the rotation, is reuse and ends the
/// session.
#[tokio::test]
async fn rotate_master_key_keeps_reuse_detection() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let first = signed.refresh_token.clone();
    let second = refresh_works(&auth, &first).await;
    let current = refresh_works(&auth, &second).await;
    let family_keys = |auth: &TestAuth| -> i64 {
        auth.database()
            .auth_read(|conn| conn.query_row("SELECT count(*) FROM _sessions WHERE family_key IS NOT NULL", [], |row| row.get(0)))
            .expect("a count")
    };
    assert_eq!(family_keys(&auth), 1);
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    assert!(result(&rotated)["rewrapped"].as_u64().is_some_and(|count| count >= 2), "the signing key and the family key: {rotated}");
    assert_eq!(family_keys(&auth), 1, "the rotation sealed the family key again");
    let after = refresh_works(&auth, &current).await;
    let reuse = auth.http().post(REFRESH, &json!({"refreshToken": first})).await;
    assert_eq!(code(&reuse), "invalid_refresh", "{reuse:?}");
    let session = signed.session.clone();
    let reason: Option<String> = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT ended_reason FROM _sessions WHERE id = ?1", [session], |row| row.get(0)))
        .expect("the session row");
    assert_eq!(reason.as_deref(), Some("reuse"), "a verified token of generation 0 from before the rotation ends the session");
    let ended = auth.http().post(REFRESH, &json!({"refreshToken": after})).await;
    assert_eq!(code(&ended), "invalid_refresh", "the session ended: {ended:?}");
}

/// A new master key of the test, as base64url with no padding (the form of `FERROBASE_SECRET_KEY`).
fn env_key(byte: u8) -> String {
    data_encoding::BASE64URL_NOPAD.encode(&[byte; 32])
}

/// Spec 10 and plan Task 12, with `toEnv` (review 12, items 1 and 5): the caller gives the new key, and the answer
/// never holds it; no event row and no log line holds it. The server uses it at once. `secret.key` becomes a marker
/// that names `FERROBASE_SECRET_KEY`: a start without the variable names it (and not `reset-secrets`), and a start
/// with it works.
#[tokio::test]
async fn rotate_master_key_to_env() {
    let lines = log_lines();
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let before = files(auth.data_dir());
    assert!(!before.is_empty());
    let key = env_key(5);
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master", "args": {"toEnv": true, "key": key}})).await;
    assert!(result(&rotated).get("key").is_none(), "the answer never holds a key: {rotated}");
    assert!(!rotated.to_string().contains(&key));
    let marker = String::from_utf8(std::fs::read(auth.data_dir().join("secret.key")).expect("the key file")).expect("text");
    assert!(marker.contains("FERROBASE_SECRET_KEY"), "{marker}");
    assert_eq!(std::fs::symlink_metadata(auth.data_dir().join("secret.key")).expect("meta").permissions().mode() & 0o777, 0o600);
    assert!(!auth.data_dir().join("secret.key.new").exists());
    let events = auth.events();
    assert_eq!(events_named(&events, "key.master_rotated").len(), 1);
    assert_eq!(events_named(&events, "key.master_rotated")[0].detail["toEnv"], true);
    assert!(!format!("{events:?}").contains(&key), "an event holds the key");
    let logged = String::from_utf8(lines.0.lock().expect("lock").clone()).expect("text");
    assert!(logged.contains("key.rotate_master"), "the op is logged");
    assert!(!logged.contains(&key), "a log line holds the key");
    assert_eq!(whoami(&auth, &signed.access_token).await.status, 200);
    refresh_works(&auth, &signed.refresh_token).await;
    let stopped = auth.stop().await;
    let stopped = match stopped.start().await {
        Ok(_) => panic!("a start with no FERROBASE_SECRET_KEY must fail after a rotation to the environment"),
        Err((message, stopped)) => {
            assert!(message.contains("FERROBASE_SECRET_KEY"), "{message}");
            assert!(!message.contains("reset-secrets"), "a start never advises reset-secrets for a key in the environment: {message}");
            stopped
        }
    };
    let auth = stopped.with_env_key(&key).start().await.expect("a start with the new key in the environment");
    assert_eq!(whoami(&auth, &auth.sign_in(&user).await.access_token).await.status, 200);
}

/// Review 14, item 2: a rotation with `toEnv` writes its pending file before the commit, so a data directory that
/// cannot take a file refuses the rotation before anything changes: the key file still opens the data. (Before review
/// 14 this case committed and then failed at the marker.) The positive control: the same rotation in a writable
/// directory is `ok`.
#[tokio::test]
async fn rotate_master_key_to_env_in_a_read_only_directory_changes_nothing() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let data = auth.data_dir().to_path_buf();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o500)).expect("a read-only directory");
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master", "args": {"toEnv": true, "key": env_key(7)}})).await;
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).expect("a writable directory");
    assert_eq!(rotated["error"]["code"], "storage", "{rotated}");
    assert!(events_named(&auth.events(), "key.master_rotated").is_empty(), "no rotation committed");
    let auth = auth.restart().await;
    assert_eq!(whoami(&auth, &auth.sign_in(&user).await.access_token).await.status, 200, "the key file opens the data");
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master", "args": {"toEnv": true, "key": env_key(8)}})).await;
    assert_eq!(rotated["ok"], true, "{rotated}");
}

/// Review 13, item 3 and review 14, item 2: when a rotation with `toEnv` commits and only the marker cannot be written
/// (here `secret.key` is a directory that is not empty, so the marker cannot take its name), the answer has its own code
/// (`key_marker_failed`) and a message that ends its sentence. The pending file stays, so the state is not lost: a start
/// without the variable names `FERROBASE_SECRET_KEY` and the `--key-out` file (never `reset-secrets`) and makes no new
/// key, and `reset-secrets` refuses. A start with the key of the rotation opens the data and writes the marker.
#[tokio::test]
async fn a_marker_failure_after_the_commit_keeps_its_state() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let data = auth.data_dir().to_path_buf();
    let key_file = data.join("secret.key");
    std::fs::remove_file(&key_file).expect("the key file goes");
    std::fs::create_dir(&key_file).expect("a directory in its place");
    std::fs::write(key_file.join("keep"), b"x").expect("a file in it");
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master", "args": {"toEnv": true, "key": env_key(9)}})).await;
    assert_eq!(rotated["error"]["code"], ops::KEY_MARKER_FAILED, "{rotated}");
    let message = rotated["error"]["message"].as_str().expect("a message").to_string();
    assert!(message.contains("committed") && message.ends_with('.'), "{message}");
    let stopped = auth.stop().await;
    std::fs::remove_dir_all(&key_file).expect("the directory goes");
    let Err((refused, stopped)) = stopped.start().await else { panic!("a start without the variable must fail") };
    assert!(refused.contains("FERROBASE_SECRET_KEY") && refused.contains("--key-out"), "{refused}");
    assert!(!refused.contains("reset-secrets"), "{refused}");
    assert!(!key_file.exists(), "no new key file");
    {
        let (db, clock) = stopped.open_database();
        let reset = ops::reset_secrets(stopped.data_dir(), &db, &clock, &[]).expect_err("the key is in the environment");
        assert_eq!(reset.code, "invalid_request");
        assert!(reset.message.contains("FERROBASE_SECRET_KEY"), "{}", reset.message);
    }
    let auth = stopped.with_env_key(&env_key(9)).start().await.expect("a start with the key of the committed rotation");
    assert_eq!(whoami(&auth, &auth.sign_in(&user).await.access_token).await.status, 200);
    assert!(std::fs::read(&key_file).is_ok_and(|bytes| bytes.starts_with(b"ferrobase: this file holds no key")), "the marker is written");
}

/// Review 13, item 2 (probe R6): after a rotation with `toEnv`, `secret.key` holds the marker and the key is in
/// `FERROBASE_SECRET_KEY`: the key is not lost, so `reset-secrets` refuses, names the variable, and changes nothing.
/// The positive control: a file with a key that does not fit is a lost key, and the reset runs.
#[tokio::test]
async fn reset_secrets_refuses_the_env_marker() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let _signed = auth.sign_in(&user).await;
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master", "args": {"toEnv": true, "key": env_key(6)}})).await;
    assert_eq!(rotated["ok"], true, "{rotated}");
    let stopped = auth.stop().await;
    {
        let (db, clock) = stopped.open_database();
        let before = files(stopped.data_dir());
        let refused = ops::reset_secrets(stopped.data_dir(), &db, &clock, &[]).expect_err("the key is in the environment");
        assert_eq!(refused.code, "invalid_request");
        assert!(refused.message.contains("FERROBASE_SECRET_KEY"), "{}", refused.message);
        assert_eq!(files(stopped.data_dir()), before, "nothing changed");
        let ended: i64 = db
            .auth_read(|conn| conn.query_row("SELECT count(*) FROM _sessions WHERE ended_at IS NOT NULL", [], |row| row.get(0)))
            .expect("a count");
        assert_eq!(ended, 0);
    }
    write_key(&stopped.data_dir().join("secret.key"), &[4_u8; 32]);
    let (db, clock) = stopped.open_database();
    ops::reset_secrets(stopped.data_dir(), &db, &clock, &[]).expect("the reset of a lost key");
}

/// Review 12, item 1 (probe R2): with `toEnv` the caller holds the key before it sends the op, so an answer that is
/// never read loses nothing: the rotation commits, the client goes away without a read, and a start with the key
/// that the client sent opens the data.
#[tokio::test]
async fn rotate_master_key_to_env_answer_never_read() {
    use tokio::io::AsyncWriteExt as _;
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let gate = ferrobase_auth::test_support::ControlGate::passing();
    auth.set_control_gate(Some(gate.clone()));
    gate.stall_writes(true);
    let key = env_key(6);
    let line = format!("{}\n", json!({"v": 1, "op": "key.rotate_master", "args": {"toEnv": true, "key": key}}));
    let mut stream = tokio::net::UnixStream::connect(auth.data_dir().join("control.sock")).await.expect("a connection");
    stream.write_all(line.as_bytes()).await.expect("the request");
    // The answer is made (the rotation is done) and waits at the write gate; the client goes away unread.
    gate.stalled(1).await;
    drop(stream);
    gate.stall_writes(false);
    gate.open_writes(1);
    assert_eq!(events_named(&auth.events(), "key.master_rotated").len(), 1);
    let stopped = auth.stop().await;
    let auth = stopped.with_env_key(&key).start().await.expect("the key of the client opens the data");
    assert_eq!(whoami(&auth, &auth.sign_in(&user).await.access_token).await.status, 200);
}

/// Review 12, item 1: `toEnv` needs the key, and a key needs `toEnv`; a key that is not base64url of 32 bytes is
/// refused. Each refusal is `invalid_request` and changes nothing. The positive control is the right request.
#[tokio::test]
async fn rotate_master_key_to_env_needs_its_key() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let before = files(auth.data_dir());
    for args in [
        json!({"toEnv": true}),
        json!({"key": env_key(7)}),
        json!({"toEnv": true, "key": "short"}),
        json!({"toEnv": true, "key": data_encoding::BASE64URL_NOPAD.encode(&[7_u8; 31])}),
    ] {
        let answer = auth.control(&json!({"v": 1, "op": "key.rotate_master", "args": args})).await;
        assert_eq!(answer["error"]["code"], "invalid_request", "{args}: {answer}");
    }
    assert_eq!(files(auth.data_dir()), before, "nothing changed");
    assert!(auth.events().iter().all(|event| event.event != "key.master_rotated"));
    let answer = auth.control(&json!({"v": 1, "op": "key.rotate_master", "args": {"toEnv": true, "key": env_key(7)}})).await;
    assert_eq!(answer["ok"], true, "{answer}");
}

/// Spec 10 and plan Task 12 `rotate_master_key_rolls_back`: one byte of a wrapped value is changed, so it does not
/// open: the op answers an error, no row and no file changes, and the server still signs and verifies.
#[tokio::test]
async fn rotate_master_key_rolls_back() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    auth.database()
        .system_write(Vec::new(), |tx| {
            let (kid, mut secret): (String, Vec<u8>) =
                tx.query_row("SELECT kid, secret FROM _signing_keys WHERE secret IS NOT NULL", [], |row| Ok((row.get(0)?, row.get(1)?)))?;
            secret[30] ^= 1;
            tx.execute("UPDATE _signing_keys SET secret = ?1 WHERE kid = ?2", rusqlite::params![secret, kid])?;
            Ok::<(), WriteError>(())
        })
        .expect("one changed byte");
    let rows = |auth: &TestAuth| -> String {
        auth.database()
            .auth_read(|conn| {
                conn.query_row(
                    "SELECT (SELECT group_concat(kid || ':' || hex(secret), ',') FROM _signing_keys) || '|' || \
                     (SELECT hex(value) FROM _meta WHERE key = 'auth_key_check') || '|' || \
                     (SELECT group_concat(id || ':' || ifnull(hex(family_key), '') || ':' || ifnull(hex(grace_pair), ''), ',') FROM _sessions)",
                    [],
                    |row| row.get(0),
                )
            })
            .expect("the rows")
    };
    let (before_rows, before_files) = (rows(&auth), files(auth.data_dir()));
    let answer = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "storage", "{answer}");
    assert_eq!(rows(&auth), before_rows, "no row changed");
    assert_eq!(files(auth.data_dir()), before_files, "no file changed");
    assert!(!auth.data_dir().join("secret.key.new").exists());
    assert!(auth.events().iter().all(|event| event.event != "key.master_rotated"));
    assert_eq!(whoami(&auth, &signed.access_token).await.status, 200, "the server verifies");
    let again = auth.sign_in(&user).await;
    assert_eq!(whoami(&auth, &again.access_token).await.status, 200, "the server signs");
    refresh_works(&auth, &again.refresh_token).await;
}

/// Spec 10 and plan Task 12 `rotate_master_key_crash_window`: a start that finds `secret.key.new` beside `secret.key`
/// keeps the key that fits the check value, and leaves one file: before the commit, the old key; after it, the new.
#[tokio::test]
async fn rotate_master_key_crash_window() {
    // Before the commit: the new file is there, and the database still has the old check value.
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let old_key = std::fs::read(auth.data_dir().join("secret.key")).expect("the key file");
    let stopped = auth.stop().await;
    write_key(&stopped.data_dir().join("secret.key.new"), &[7_u8; 32]);
    let auth = stopped.start().await.expect("a start before the commit");
    assert_eq!(std::fs::read(auth.data_dir().join("secret.key")).expect("the key file"), old_key, "the old key stays");
    assert!(!auth.data_dir().join("secret.key.new").exists(), "one file");
    assert_eq!(whoami(&auth, &auth.sign_in(&user).await.access_token).await.status, 200);
    // After the commit: the database has the new check value, and the rename did not happen.
    let result = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    assert_eq!(result["ok"], true, "{result}");
    let new_key = std::fs::read(auth.data_dir().join("secret.key")).expect("the key file");
    let stopped = auth.stop().await;
    std::fs::rename(stopped.data_dir().join("secret.key"), stopped.data_dir().join("secret.key.new")).expect("the new file");
    write_key(&stopped.data_dir().join("secret.key"), &old_key);
    let auth = stopped.start().await.expect("a start after the commit");
    assert_eq!(std::fs::read(auth.data_dir().join("secret.key")).expect("the key file"), new_key, "the new key is the key");
    assert!(!auth.data_dir().join("secret.key.new").exists(), "one file");
    assert_eq!(whoami(&auth, &auth.sign_in(&user).await.access_token).await.status, 200);
}

/// Review 12, item 2 (probe R1): a crash inside the write of `secret.key.new` can leave a short file. It cannot be a
/// committed key, so a start removes it (with a warn line) and keeps `secret.key`. A file of 32 bytes is the
/// positive control: the start tries it against the check value (`rotate_master_key_crash_window`).
#[tokio::test]
async fn a_short_new_key_file_is_removed_at_start() {
    for length in [0_usize, 31, 33] {
        let auth = TestAuth::start(SettingsPatch::default()).await;
        let user = auth.make_user("member").await;
        let old_key = std::fs::read(auth.data_dir().join("secret.key")).expect("the key file");
        let stopped = auth.stop().await;
        write_key(&stopped.data_dir().join("secret.key.new"), &vec![9_u8; length]);
        let auth = stopped.start().await.unwrap_or_else(|(message, _)| panic!("a start with a new key file of {length} bytes: {message}"));
        assert!(!auth.data_dir().join("secret.key.new").exists(), "{length} bytes: one file");
        assert_eq!(std::fs::read(auth.data_dir().join("secret.key")).expect("the key file"), old_key);
        assert_eq!(whoami(&auth, &auth.sign_in(&user).await.access_token).await.status, 200);
    }
}

/// Plan Task 24 `rotate_master_rewraps_totp`: after `key.rotate_master`, a code of an enrolment made before the
/// rotation passes `verify_and_mark`, and the TOTP secret of an open enrolment step (`_pending.secret`) opens with the
/// new key. `WRAPPED` has the signing keys, the family keys, `_totp.secret` and `_pending.secret`.
#[tokio::test]
async fn rotate_master_rewraps_totp() {
    let pairs: Vec<(&str, &str)> = WRAPPED.iter().map(|wrapped| (wrapped.table, wrapped.value_column)).collect();
    assert!(pairs.starts_with(&[("_signing_keys", "secret"), ("_sessions", "family_key"), ("_totp", "secret"), ("_pending", "secret")]));
    assert!(WRAPPED.iter().filter(|wrapped| wrapped.label == WrapLabel::Totp).count() == 2, "the TOTP sub-key seals both");
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let secret = auth.enrol_totp(&user.id).await;
    let (service, user_id, pending_secret) = (auth.auth().clone(), user.id.clone(), [7_u8; 20]);
    let hash = vec![1_u8; 32];
    // The step's secret is bound to its hash, its user and its purpose (review 24, item 4).
    let bound = ferrobase_auth::secrets::row_parts(&[&hash, user.id.as_bytes(), b"mfa_enrol"]);
    let (row, seal_bound) = (hash.clone(), bound.clone());
    auth.database()
        .system_write(Vec::new(), move |tx| {
            let sealed = service
                .master()
                .wrap_key(WrapLabel::Totp)
                .seal("_pending", &seal_bound, &pending_secret)
                .map_err(|error| WriteError::Storage(error.message))?;
            tx.execute(
                "INSERT INTO _pending (hash, user, purpose, method, tries, secret, created_at, expires_at) \
                 VALUES (?1, ?2, 'mfa_enrol', 'password', 0, ?3, 1, 9999999999999)",
                rusqlite::params![row, user_id, sealed],
            )?;
            Ok::<(), WriteError>(())
        })
        .expect("an open enrolment step");
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    // The signing key, the enrolment and the enrolment step (no session: the user did not sign in).
    assert_eq!(result(&rotated)["rewrapped"], 3, "{rotated}");
    let now = auth.clock().now_ms();
    let code = format!("{:06}", totp::code_at(secret.as_slice(), u64::try_from(now / 30_000).expect("a step")));
    assert!(auth.totp_verify(&user.id, &code, now).await, "a code of the enrolment from before the rotation");
    let read = hash.clone();
    let stored: Vec<u8> = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT secret FROM _pending WHERE hash = ?1", [read], |row| row.get(0)))
        .expect("the pending row");
    let opened = auth.auth().master().wrap_key(WrapLabel::Totp).open("_pending", &bound, &stored).expect("it opens with the new key");
    assert_eq!(opened.as_slice(), pending_secret.as_slice());
}

/// Plan Task 32 `rotate_master_rewraps_provider_secret`: a client secret stored before `key.rotate_master` opens with
/// the new key after it, on the same process and after a restart. `WRAPPED` has 7 rows (the last one is `_secrets`, Task 8 of
/// 1e-1): the plan's counts were written before the family keys of the sessions joined the list (the ruling after
/// Task 12).
#[tokio::test]
async fn rotate_master_rewraps_provider_secret() {
    assert_eq!(WRAPPED.len(), 9);
    let provider = WRAPPED.iter().find(|wrapped| wrapped.table == "_oauth_providers").expect("the provider secrets");
    assert_eq!((provider.key_column, provider.value_column, provider.label), ("id", "client_secret", WrapLabel::Oauth));
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let marked = "MARKrotated-client-secret";
    let set = auth
        .control(&json!({"v": 1, "op": "provider.set", "args": {"id": "gh", "kind": "github", "clientId": "c", "clientSecret": marked}}))
        .await;
    result(&set);
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    // The signing key and the provider secret.
    assert_eq!(result(&rotated)["rewrapped"], 2, "{rotated}");
    assert_eq!(auth.auth().provider_secret("gh").expect("the secret").as_str(), marked);
    let auth = auth.restart().await;
    assert_eq!(auth.auth().provider_secret("gh").expect("the secret after a restart").as_str(), marked);
}

/// S6 `rotate_master_key_keeps_tls`: a stored certificate and an ACME account open with the new key after a rotation, and
/// are the same; the rows were sealed again.
#[tokio::test]
async fn rotate_master_key_keeps_tls() {
    const CHAIN: &str = "-----BEGIN CERTIFICATE-----\nfb-marker-rotate-chain\n-----END CERTIFICATE-----\n";
    const KEY: &[u8] = b"fb-marker-rotate-tls-key";
    const CREDS: &str = r#"{"id":"fb-marker-rotate-account"}"#;
    let auth = TestAuth::start(SettingsPatch::default()).await;
    save_cert(auth.auth(), "a.example", "https://acme.example/directory", CHAIN, KEY, 5_000).expect("a certificate");
    save_account(auth.auth(), "https://acme.example/directory", CREDS).expect("an account");
    let sealed_key = |auth: &TestAuth| -> Vec<u8> {
        auth.database().auth_read(|conn| conn.query_row("SELECT key FROM _tls_certs", [], |row| row.get(0))).expect("the key column")
    };
    let before = sealed_key(&auth);
    let old = auth.auth().master();
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    // The signing key, the certificate key and the account credentials.
    assert_eq!(result(&rotated)["rewrapped"], 3, "{rotated}");
    assert_ne!(before, sealed_key(&auth), "the key was sealed again");
    assert!(!Arc::ptr_eq(&old, &auth.auth().master()), "a new master key");
    let check = |auth: &TestAuth| {
        let (found, bad) = load_certs(auth.auth()).expect("loaded");
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].chain_pem.as_str(), found[0].key_der.as_slice(), found[0].not_after_ms), (CHAIN, KEY, 5_000));
        let account = load_account(auth.auth(), "https://acme.example/directory").expect("loaded");
        assert_eq!(account.as_deref().map(String::as_str), Some(CREDS));
    };
    check(&auth);
    check(&auth.restart().await);
}

/// Plan Task 33 `rotate_master_keeps_open_flows`: the PKCE verifier of a provider flow is sealed (`WRAPPED`). A flow
/// that passed R35 before `key.rotate_master` ends with a session after it: R36 opens the verifier with the new key.
#[tokio::test]
async fn rotate_master_keeps_open_flows() {
    let flows = WRAPPED.iter().find(|wrapped| wrapped.table == "_oauth_flows").expect("the flow verifiers");
    assert_eq!((flows.key_column, flows.value_column, flows.label), ("state_hash", "verifier", WrapLabel::Oauth));
    let auth = TestAuth::start(SettingsPatch::default().set("auth.urls.oauthReturn", TEST_OAUTH_RETURN)).await;
    let provider = TestProvider::start().await;
    auth.use_test_provider(&provider);
    auth.oidc_provider(&provider, "test").await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    provider.set_person("rotated-subject", json!({}));
    assert_eq!(auth.oauth_run("test", "link", Some(&signed.access_token), json!({}), json!({})).await.status, 200);

    let (verifier, challenge) = pkce();
    let started =
        auth.http().post("/api/auth/oauth/start", &json!({"provider": "test", "purpose": "sign_in", "clientChallenge": challenge})).await;
    assert_eq!(started.status, 200, "{started:?}");
    let mut browser = Browser::new();
    let at_go = browser.server(&auth, started.json()["url"].as_str().expect("the URL")).await;
    assert_eq!(at_go.status, 302, "{at_go:?}");
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    // The signing key, the family key of the session, the provider secret and the flow's verifier.
    assert_eq!(result(&rotated)["rewrapped"], 4, "{rotated}");
    let (_, back) = browser.provider(at_go.header("location").expect("to the provider")).await;
    let at_callback = browser.server(&auth, &back.expect("back")).await;
    let code = fragment(at_callback.header("location").expect("a redirect"))["code"].clone();
    let session = auth.http().post("/api/auth/oauth/exchange", &json!({"code": code, "clientVerifier": verifier})).await;
    assert_eq!(session.status, 200, "{session:?}");
    assert_eq!(session.json()["user"]["id"], user.id.as_str());
}

/// Plan Task 12 `wrapped_list`: the list of wrapped values is not empty, and each row names a private table and two of
/// its columns.
#[tokio::test]
async fn wrapped_list() {
    assert!(!WRAPPED.is_empty());
    let auth = TestAuth::start(SettingsPatch::default()).await;
    for wrapped in WRAPPED {
        assert!(PRIVATE_TABLES.contains(&wrapped.table), "{} is not a private table", wrapped.table);
        let table = wrapped.table.to_string();
        let columns: Vec<String> = auth
            .database()
            .auth_read(move |conn| conn.prepare("SELECT name FROM pragma_table_info(?1)")?.query_map([table], |row| row.get(0))?.collect())
            .expect("the columns");
        for column in [wrapped.key_column, wrapped.value_column].iter().chain(wrapped.bound_columns) {
            assert!(columns.iter().any(|name| name == column), "{}.{column} does not exist: {columns:?}", wrapped.table);
        }
    }
}

/// Spec 10 and plan Task 12 `reset_secrets_offline`: with no server, a new master key and a new signing key; the rows
/// of the other keyed tables are gone; each session ends; the event `secrets.reset`; a password sign-in works after a
/// start, and an old access token does not.
#[tokio::test]
async fn reset_secrets_offline() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let other = auth.sign_in(&user).await;
    let user_id = user.id.clone();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("INSERT INTO _totp (user, secret, last_step, confirmed_at) VALUES (?1, x'01', NULL, 1)", [&user_id])?;
            tx.execute(
                "INSERT INTO _oauth_providers (id, kind, name, issuer, client_id, client_secret, apple, scopes, enabled, updated_at) \
                 VALUES ('google', 'oidc', 'Google', 'https://accounts.google.com', 'id', x'01', NULL, 'openid', 1, 1)",
                [],
            )?;
            Ok::<(), WriteError>(())
        })
        .expect("keyed rows");
    let old_key = std::fs::read(auth.data_dir().join("secret.key")).expect("the key file");
    let old_kid = auth.auth().keys().signer_kid();
    let stopped = auth.stop().await;
    {
        // Review 12, item 8 (probe D4): a key file that fits the check value is not lost; the reset is refused and
        // changes nothing.
        let (db, clock) = stopped.open_database();
        let before = files(stopped.data_dir());
        let refused = ops::reset_secrets(stopped.data_dir(), &db, &clock, &[]).expect_err("the key fits");
        assert_eq!(refused.code, "invalid_request");
        assert!(refused.message.contains("fits"), "{}", refused.message);
        assert_eq!(files(stopped.data_dir()), before, "nothing changed");
        let ended: i64 = db
            .auth_read(|conn| conn.query_row("SELECT count(*) FROM _sessions WHERE ended_at IS NOT NULL", [], |row| row.get(0)))
            .expect("a count");
        assert_eq!(ended, 0);
    }
    // The key is lost: the file holds another key.
    write_key(&stopped.data_dir().join("secret.key"), &[3_u8; 32]);
    {
        let (db, clock) = stopped.open_database();
        ops::reset_secrets(stopped.data_dir(), &db, &clock, &[]).expect("the reset");
        let count = |sql: &'static str| -> i64 { db.auth_read(move |conn| conn.query_row(sql, [], |row| row.get(0))).expect("a count") };
        assert_eq!(count("SELECT count(*) FROM _totp"), 0);
        assert_eq!(count("SELECT count(*) FROM _oauth_providers"), 0);
        assert_eq!(count("SELECT count(*) FROM _signing_keys"), 1, "one new signing key");
        assert_eq!(count("SELECT count(*) FROM _sessions WHERE ended_at IS NULL"), 0, "each session ended");
        assert_eq!(count("SELECT count(*) FROM _sessions WHERE ended_reason = 'secrets_reset'"), 2);
        assert_eq!(count("SELECT count(*) FROM _sessions WHERE family_key IS NOT NULL OR grace_pair IS NOT NULL"), 0);
        assert_eq!(count("SELECT count(*) FROM _auth_events WHERE event = 'secrets.reset' AND actor = 'cli'"), 1);
        assert_eq!(count("SELECT count(*) FROM users"), 1, "the users stay");
    }
    let new_key = std::fs::read(stopped.data_dir().join("secret.key")).expect("the key file");
    assert_ne!(new_key, old_key, "a new master key");
    assert!(!stopped.data_dir().join("secret.key.new").exists());
    let auth = stopped.start().await.expect("a start after the reset");
    assert_ne!(auth.auth().keys().signer_kid(), old_kid, "a new signing key");
    for access in [&signed.access_token, &other.access_token] {
        let reply = whoami(&auth, access).await;
        assert_eq!(reply.status, 401, "{reply:?}");
    }
    let refused = auth.http().post(REFRESH, &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(code(&refused), "invalid_refresh");
    assert_eq!(whoami(&auth, &auth.sign_in(&user).await.access_token).await.status, 200, "a password sign-in");
}

/// Plan Correction 9: a database with the check value of another key and no keyed row. `reset-secrets` replaces the
/// check value, and the next start with the key of the directory works.
#[tokio::test]
async fn reset_secrets_over_another_check_value() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let stopped = auth.stop().await;
    {
        let (db, _) = stopped.open_database();
        db.system_write(Vec::new(), |tx| {
            tx.execute("DELETE FROM _signing_keys", [])?;
            tx.execute("UPDATE _meta SET value = x'0102' WHERE key = 'auth_key_check'", [])?;
            Ok::<(), WriteError>(())
        })
        .expect("another check value");
    }
    let stopped = match stopped.start().await {
        Ok(_) => panic!("the first keyed write over another check value fails"),
        Err((message, stopped)) => {
            assert!(message.contains("reset-secrets"), "{message}");
            stopped
        }
    };
    {
        let (db, clock) = stopped.open_database();
        ops::reset_secrets(stopped.data_dir(), &db, &clock, &[]).expect("the reset");
    }
    let auth = stopped.start().await.expect("a start after the reset");
    assert_eq!(whoami(&auth, &auth.sign_in(&user).await.access_token).await.status, 200);
}
