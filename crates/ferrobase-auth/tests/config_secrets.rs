//! The `Secrets` service (Task 9 of part 1e-1): the stored configuration secrets. No test sleeps or polls with a
//! deadline; the one time bound is `HANG_GUARD`, on a wait that must end.
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

use ferrobase_auth::{
    Actor,
    config_secrets::{MAX_SECRET_BYTES, SecretSource, list_offline, list_offline_for},
    control,
    test_support::{NewTestUser, SettingsPatch, TestAuth},
};
use ferrobase_data::UserId;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::json;
use zeroize::Zeroizing;

const STORED: &str = "fb-marker-stored-7c25";
const ENV: &str = "fb-marker-env-7c26";
const KEY: &str = "probe.secret";

fn cli() -> Actor {
    Actor::Cli { uid: control::own_uid() }
}

fn value(text: &str) -> Zeroizing<String> {
    Zeroizing::new(text.to_string())
}

fn rows(auth: &TestAuth) -> i64 {
    auth.database().auth_read(|conn| conn.query_row("SELECT count(*) FROM _secrets", [], |row| row.get(0))).expect("a count")
}

/// The details of the events `event`, without `uid`: the events module adds the uid of the CLI to the detail of each
/// event of the CLI actor; what the service gives is the rest.
fn event_details(auth: &TestAuth, event: &str) -> Vec<serde_json::Value> {
    let strip = |mut detail: serde_json::Value| {
        if let Some(fields) = detail.as_object_mut() {
            fields.remove("uid");
        }
        detail
    };
    auth.events().into_iter().filter(|row| row.event == event).map(|row| strip(row.detail)).collect()
}

/// S1: a stored value is read back with its source; the event and the row name the key and the actor, never the value.
#[tokio::test]
async fn s1_set_then_get() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let secrets = auth.auth().secrets();
    assert!(secrets.get(auth.auth(), KEY).expect("a read").is_none(), "nothing is stored yet");
    let view = secrets.set(auth.auth(), &cli(), KEY, value(STORED)).expect("a set");
    assert_eq!((view.key.as_str(), view.source, view.updated_by.as_deref()), (KEY, Some(SecretSource::Database), Some("cli")));
    let (plain, source) = secrets.get(auth.auth(), KEY).expect("a read").expect("a value");
    assert_eq!((plain.as_str(), source), (STORED, SecretSource::Database));
    assert_eq!(event_details(&auth, "secret.set"), [json!({"key": KEY})]);
    let by: String = auth
        .database()
        .auth_read(|conn| conn.query_row("SELECT updated_by FROM _secrets WHERE key = 'probe.secret'", [], |row| row.get(0)))
        .expect("the row");
    assert_eq!(by, "cli");
    // A second set replaces the value in the one row.
    secrets.set(auth.auth(), &cli(), KEY, value("fb-marker-second-7c27")).expect("a second set");
    assert_eq!(rows(&auth), 1);
    assert_eq!(secrets.get(auth.auth(), KEY).expect("a read").expect("a value").0.as_str(), "fb-marker-second-7c27");
}

/// S2: the env wins over the stored value; the list names what hides the row.
#[tokio::test]
async fn s2_the_env_wins() {
    let auth = TestAuth::start(SettingsPatch::default().env("FERROBASE_PROBE_SECRET", ENV)).await;
    let secrets = auth.auth().secrets();
    let (plain, source) = secrets.get(auth.auth(), KEY).expect("a read").expect("the env value");
    assert_eq!((plain.as_str(), source), (ENV, SecretSource::Env));
    secrets.set(auth.auth(), &cli(), KEY, value(STORED)).expect("a set");
    let (plain, source) = secrets.get(auth.auth(), KEY).expect("a read").expect("the env value");
    assert_eq!((plain.as_str(), source), (ENV, SecretSource::Env), "the stored value stays hidden");
    let listed = secrets.list(auth.auth()).expect("a list");
    let view = listed.iter().find(|view| view.key == KEY).expect("the key is listed");
    assert_eq!((view.source, view.hidden_by), (Some(SecretSource::Env), Some(SecretSource::Env)));
    assert!(view.updated_at.is_some());
    let shown = serde_json::to_value(view).expect("JSON");
    assert_eq!(shown["hiddenBy"], "env", "{shown}");
    assert!(!shown.to_string().contains(ENV) && !shown.to_string().contains(STORED));
    assert_eq!(serde_json::to_value(SecretSource::EnvFile).expect("JSON"), json!(".env"));
    assert_eq!(serde_json::to_value(SecretSource::Database).expect("JSON"), json!("database"));
    // The twin: with no env value the row is the source and nothing hides it.
    let plain_auth = TestAuth::start(SettingsPatch::default()).await;
    plain_auth.auth().secrets().set(plain_auth.auth(), &cli(), KEY, value(STORED)).expect("a set");
    let listed = plain_auth.auth().secrets().list(plain_auth.auth()).expect("a list");
    let view = listed.iter().find(|view| view.key == KEY).expect("the key is listed");
    assert_eq!((view.source, view.hidden_by), (Some(SecretSource::Database), None));
}

/// S3: the stored bytes are sealed.
#[tokio::test]
async fn s3_the_row_is_sealed() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    auth.auth().secrets().set(auth.auth(), &cli(), KEY, value(STORED)).expect("a set");
    let raw: Vec<u8> = auth
        .database()
        .auth_read(|conn| conn.query_row("SELECT value FROM _secrets WHERE key = 'probe.secret'", [], |row| row.get(0)))
        .expect("the row");
    assert!(raw.len() > STORED.len(), "a nonce and a tag come with the value");
    assert!(!raw.windows(STORED.len()).any(|window| window == STORED.as_bytes()), "the plain value is in the row");
}

/// S4: a key that no part of the server reads is refused, and no row is written.
#[tokio::test]
async fn s4_an_unknown_key_is_refused() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let secrets = auth.auth().secrets();
    let refused = secrets.set(auth.auth(), &cli(), "probe.secrte", value(STORED)).expect_err("a typo");
    assert_eq!(refused.code, "invalid_request");
    assert!(refused.message.contains("probe.secrte") && refused.message.contains(KEY), "{}", refused.message);
    assert!(!refused.message.contains(STORED));
    assert_eq!(rows(&auth), 0);
    assert_eq!(secrets.get(auth.auth(), "probe.secrte").expect_err("a typo").code, "invalid_request");
    assert_eq!(secrets.remove(auth.auth(), &cli(), "probe.secrte").expect_err("a typo").code, "invalid_request");
    assert!(event_details(&auth, "secret.set").is_empty(), "a refused set leaves no event");
    secrets.set(auth.auth(), &cli(), KEY, value(STORED)).expect("the twin: the real key");
    assert_eq!(rows(&auth), 1);
}

/// S5: the limits of a value.
#[tokio::test]
async fn s5_value_limits() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let secrets = auth.auth().secrets();
    let nul = format!("{STORED}\0");
    for (name, bad) in [("empty", String::new()), ("too long", "a".repeat(MAX_SECRET_BYTES + 1)), ("a NUL", nul)] {
        let refused = secrets.set(auth.auth(), &cli(), KEY, Zeroizing::new(bad)).expect_err(name);
        assert_eq!(refused.code, "invalid_request", "{name}");
        assert!(!refused.message.contains(STORED) && !refused.message.contains("aaaaaaaa"), "{name}: {}", refused.message);
    }
    assert_eq!(rows(&auth), 0);
    secrets.set(auth.auth(), &cli(), KEY, Zeroizing::new("a".repeat(MAX_SECRET_BYTES))).expect("the longest value");
    assert_eq!(secrets.get(auth.auth(), KEY).expect("a read").expect("a value").0.len(), MAX_SECRET_BYTES);
}

const LIST: &str = "probe.secrets";

/// The key of a host as the settings of npm give it, in short: lower case, a port 443 dropped, a space or a slash refused.
fn host_key(host: &str) -> Option<String> {
    let host = host.to_ascii_lowercase();
    let bad = host.is_empty() || host.contains(|c: char| c.is_whitespace() || c == '/') || host.contains("://");
    (!bad).then(|| host.trim_end_matches(":443").to_string())
}

fn list_patch() -> SettingsPatch {
    SettingsPatch::default().repeat_secret_key(LIST, host_key)
}

/// L4: one host has one key (`h` and `h:443`), for `set` and for `remove`; a text that is not a host is refused.
#[tokio::test]
async fn l4_a_host_has_one_key() {
    let auth = TestAuth::start(list_patch()).await;
    let secrets = auth.auth().secrets();
    secrets.set(auth.auth(), &cli(), LIST, value("h.test=t1")).expect("an item");
    secrets.set(auth.auth(), &cli(), LIST, value("H.test:443=t2")).expect("the same host");
    assert_eq!(items_of(&auth).expect("items").0, ["H.test:443=t2"]);
    secrets.set(auth.auth(), &cli(), LIST, value("g.test:8443=t3")).expect("another host");
    assert!(secrets.remove_item(auth.auth(), &cli(), LIST, "h.test").expect("a removal by the short form"));
    assert_eq!(items_of(&auth).expect("items").0, ["g.test:8443=t3"]);
    secrets.set(auth.auth(), &cli(), LIST, value("k.test=t4")).expect("an item");
    assert!(secrets.remove_item(auth.auth(), &cli(), LIST, "K.test:443").expect("a removal by the long form"));
    assert_eq!(items_of(&auth).expect("items").0, ["g.test:8443=t3"]);
    for bad in ["https://x=tkn9", "a b=tkn9", "//host/=tkn9"] {
        let refused = secrets.set(auth.auth(), &cli(), LIST, value(bad)).expect_err(bad);
        assert_eq!(refused.code, "invalid_request", "{bad}");
        assert!(!refused.message.contains("tkn9"), "{}", refused.message);
    }
    assert_eq!(secrets.remove_item(auth.auth(), &cli(), LIST, "a b").expect_err("not a host").code, "invalid_request");
    assert_eq!(items_of(&auth).expect("items").0, ["g.test:8443=t3"]);
}

fn items_of(auth: &TestAuth) -> Option<(Vec<String>, SecretSource)> {
    let (items, source) = auth.auth().secrets().items(auth.auth(), LIST).expect("a read")?;
    Some((items.iter().map(|item| item.to_string()).collect(), source))
}

/// L1: each `set` of a list key stores one item; an item of the same host (in any case) replaces the old one in its
/// place; the row goes with the last item; the events name the key only.
#[tokio::test]
async fn l1_a_list_key_holds_one_item_for_each_set() {
    let auth = TestAuth::start(list_patch()).await;
    let secrets = auth.auth().secrets();
    assert!(items_of(&auth).is_none());
    secrets.set(auth.auth(), &cli(), LIST, value("a.test=t1")).expect("the first item");
    secrets.set(auth.auth(), &cli(), LIST, value("B.test:8443=t2")).expect("the second item");
    assert_eq!(items_of(&auth), Some((vec!["a.test=t1".into(), "B.test:8443=t2".into()], SecretSource::Database)));
    assert_eq!(rows(&auth), 1);
    secrets.set(auth.auth(), &cli(), LIST, value("A.TEST=t3")).expect("a replacement");
    assert_eq!(items_of(&auth).expect("items").0, ["A.TEST=t3", "B.test:8443=t2"]);
    let listed = secrets.list(auth.auth()).expect("a list");
    assert_eq!(listed.iter().filter(|view| view.key == LIST).count(), 1);
    assert!(!secrets.remove_item(auth.auth(), &cli(), LIST, "nowhere.test").expect("an unknown host"));
    assert!(secrets.remove_item(auth.auth(), &cli(), LIST, "a.TEST").expect("a removal"));
    assert_eq!(items_of(&auth).expect("items").0, ["B.test:8443=t2"]);
    assert!(!secrets.remove_item(auth.auth(), &cli(), LIST, "a.test").expect("a second removal"));
    assert!(secrets.remove_item(auth.auth(), &cli(), LIST, "b.test:8443").expect("the last"));
    assert_eq!((items_of(&auth), rows(&auth)), (None, 0));
    let named = |count: usize| vec![json!({"key": LIST}); count];
    assert_eq!(event_details(&auth, "secret.set"), named(3));
    assert_eq!(event_details(&auth, "secret.removed"), named(2));
    // The twin: `remove` with no host takes the whole list.
    secrets.set(auth.auth(), &cli(), LIST, value("c.test=t4")).expect("an item");
    secrets.set(auth.auth(), &cli(), LIST, value("d.test=t5")).expect("an item");
    assert!(secrets.remove(auth.auth(), &cli(), LIST).expect("the whole list"));
    assert_eq!(rows(&auth), 0);
}

/// L2: the env gives all the items as one value split on `,`, and hides the stored items.
#[tokio::test]
async fn l2_the_env_gives_items_split_on_commas() {
    let auth = TestAuth::start(list_patch().env("FERROBASE_PROBE_SECRETS", "x.test=1, y.test=2 ,,")).await;
    assert_eq!(items_of(&auth), Some((vec!["x.test=1".into(), "y.test=2".into()], SecretSource::Env)));
    auth.auth().secrets().set(auth.auth(), &cli(), LIST, value("z.test=3")).expect("a stored item");
    assert_eq!(items_of(&auth).expect("items").1, SecretSource::Env, "the env hides the stored items");
    // The twin: a key that is not a list gives its value as one item, commas and all.
    let plain = TestAuth::start(SettingsPatch::default().env("FERROBASE_PROBE_SECRET", "p,q")).await;
    let (items, source) = plain.auth().secrets().items(plain.auth(), KEY).expect("a read").expect("the env value");
    assert_eq!((items.iter().map(|item| item.to_string()).collect::<Vec<_>>(), source), (vec!["p,q".to_string()], SecretSource::Env));
}

/// L3: a bad item is refused with no row, and the message never holds the token.
#[tokio::test]
async fn l3_a_bad_item_is_refused() {
    let auth = TestAuth::start(list_patch()).await;
    let secrets = auth.auth().secrets();
    for (name, bad) in
        [("no =", "tokenonlyvalue"), ("no token", "a.test="), ("no host", "=tokenonlyvalue"), ("a line break", "a.test=t\nb.test=u")]
    {
        let refused = secrets.set(auth.auth(), &cli(), LIST, value(bad)).expect_err(name);
        assert_eq!(refused.code, "invalid_request", "{name}");
        assert!(!refused.message.contains("tokenonlyvalue") && !refused.message.contains("b.test"), "{name}: {}", refused.message);
    }
    assert_eq!(rows(&auth), 0);
    let refused = secrets.remove_item(auth.auth(), &cli(), KEY, "a.test").expect_err("not a list");
    assert_eq!(refused.code, "invalid_request");
    let plain = secrets.set(auth.auth(), &cli(), KEY, value("not=an item list")).expect("a plain key keeps any text");
    assert_eq!(plain.key, KEY);
}

/// The log lines of the process.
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

/// S6: no log line and no `Debug` text holds a value.
#[tokio::test]
async fn s6_secret_values_never_logged() {
    let lines = log_lines();
    let auth = TestAuth::start(SettingsPatch::default().env("FERROBASE_PROBE_SECRET", ENV)).await;
    let secrets = auth.auth().secrets();
    secrets.set(auth.auth(), &cli(), KEY, value(STORED)).expect("a set");
    secrets.get(auth.auth(), KEY).expect("a read");
    secrets.set(auth.auth(), &cli(), "probe.secrte", value(STORED)).expect_err("a typo");
    secrets.list(auth.auth()).expect("a list");
    assert!(secrets.remove(auth.auth(), &cli(), KEY).expect("a remove"));
    let text = String::from_utf8_lossy(&lines.0.lock().expect("lock")).to_string();
    assert!(!text.contains(STORED), "a log line holds the stored value");
    assert!(!text.contains(ENV), "a log line holds the env value");
    assert!(text.contains(KEY), "twin: the lines name the key: {text}");
    let debug = format!("{secrets:?}");
    assert!(!debug.contains(STORED) && !debug.contains(ENV), "{debug}");
    assert!(debug.contains(KEY), "twin: Debug names the key: {debug}");
}

/// S7: a change raises the generation by one; a remove with no row does not.
#[tokio::test]
async fn s7_a_change_is_seen() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let secrets = auth.auth().secrets();
    let mut changes = secrets.changes();
    let before = *changes.borrow_and_update();
    secrets.set(auth.auth(), &cli(), KEY, value(STORED)).expect("a set");
    tokio::time::timeout(HANG_GUARD, changes.changed()).await.expect("the change arrives").expect("the sender lives");
    assert_eq!(*changes.borrow_and_update(), before + 1);
    assert!(secrets.remove(auth.auth(), &cli(), KEY).expect("a remove"), "the row goes");
    tokio::time::timeout(HANG_GUARD, changes.changed()).await.expect("the remove arrives").expect("the sender lives");
    assert_eq!(*changes.borrow_and_update(), before + 2);
    assert!(!secrets.remove(auth.auth(), &cli(), KEY).expect("a remove"), "no row");
    assert!(!changes.has_changed().expect("the sender lives"), "a remove with no row changes nothing");
    // A refused set changes nothing either.
    secrets.set(auth.auth(), &cli(), "probe.secrte", value(STORED)).expect_err("a typo");
    assert!(!changes.has_changed().expect("the sender lives"));
}

/// S8: remove.
#[tokio::test]
async fn s8_remove() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let secrets = auth.auth().secrets();
    secrets.set(auth.auth(), &cli(), KEY, value(STORED)).expect("a set");
    assert!(secrets.remove(auth.auth(), &cli(), KEY).expect("a remove"));
    assert!(!secrets.remove(auth.auth(), &cli(), KEY).expect("a second remove"));
    assert!(secrets.get(auth.auth(), KEY).expect("a read").is_none());
    assert_eq!(event_details(&auth, "secret.removed"), [json!({"key": KEY})]);
    assert_eq!(rows(&auth), 0);
}

/// The names and the sizes of the files below `dir`.
fn tree(dir: &Path) -> BTreeMap<String, u64> {
    let mut found = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("a directory") {
            let entry = entry.expect("an entry");
            let meta = entry.metadata().expect("metadata");
            if meta.is_dir() {
                pending.push(entry.path());
            } else {
                found.insert(entry.path().strip_prefix(dir).expect("below").display().to_string(), meta.len());
            }
        }
    }
    found
}

/// S9: the offline list reads no value and writes nothing.
#[tokio::test]
async fn s9_list_offline_reads_no_value_and_writes_nothing() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    auth.auth().secrets().set(auth.auth(), &cli(), KEY, value(STORED)).expect("a set");
    let stopped = auth.stop().await;
    let before = tree(stopped.data_dir());
    assert!(!before.is_empty());
    let views = list_offline(stopped.data_dir()).expect("the list");
    assert_eq!(views.len(), 1, "{views:?}");
    let view = &views[0];
    assert_eq!((view.key.as_str(), view.source, view.hidden_by), (KEY, Some(SecretSource::Database), None));
    assert_eq!(view.updated_by.as_deref(), Some("cli"));
    assert!(view.updated_at.is_some());
    assert!(!format!("{views:?}").contains(STORED));
    assert_eq!(tree(stopped.data_dir()), before, "no file was made, changed or removed");
    let empty = tempfile::tempdir().expect("a directory");
    assert!(list_offline(empty.path()).expect("an empty list").is_empty());
    assert!(tree(empty.path()).is_empty(), "no file was made");
}

/// M1: the offline list of a directory that a crash left (database and `-wal`, no `-shm`) changes no byte and removes no
/// file.
#[test]
fn s9_list_offline_leaves_a_wal_alone() {
    let source = tempfile::tempdir().expect("source");
    let file = ferrobase_data::database_file(&source.path().join("db"));
    std::fs::create_dir_all(file.parent().expect("dir")).expect("dir");
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_CREATE;
    let conn = ferrobase_data::connection::open_with_flags(&file, flags).expect("a database");
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;").expect("wal");
    conn.execute_batch(
        "CREATE TABLE _secrets (key TEXT PRIMARY KEY, value BLOB NOT NULL, updated_at INTEGER NOT NULL, updated_by TEXT NOT NULL);",
    )
    .expect("table");
    conn.execute("INSERT INTO _secrets VALUES ('probe.secret', x'0102', 7, 'cli')", []).expect("row");
    // The copy is what a crash leaves: the frames are in the `-wal` file only.
    let crashed = tempfile::tempdir().expect("crashed");
    let target = ferrobase_data::database_file(&crashed.path().join("db"));
    std::fs::create_dir_all(target.parent().expect("dir")).expect("dir");
    std::fs::copy(&file, &target).expect("copy db");
    let with_wal = |path: &Path| {
        let mut name = path.to_path_buf().into_os_string();
        name.push("-wal");
        std::path::PathBuf::from(name)
    };
    std::fs::copy(with_wal(&file), with_wal(&target)).expect("copy wal");
    drop(conn);
    let before = tree(crashed.path());
    assert!(before.get("db/data.sqlite-wal").is_some_and(|size| *size > 0), "{before:?}");
    let views = list_offline(crashed.path()).expect("the list");
    assert_eq!(views.len(), 1, "{views:?}");
    assert_eq!(tree(crashed.path()), before, "no file was made, changed or removed");
}

/// A user who is a superuser writes under its id; one who is not is refused before any write.
#[tokio::test]
async fn s10_users_as_actors() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let secrets = auth.auth().secrets();
    let member = Actor::User {
        id: UserId::from("member".to_string()),
        session: "s".into(),
        superuser: false,
        role: "member".into(),
        api_token: false,
    };
    let refused = secrets.set(auth.auth(), &member, KEY, value(STORED)).expect_err("a member");
    assert_eq!(refused.code, "forbidden");
    assert_eq!(secrets.remove(auth.auth(), &member, KEY).expect_err("a member").code, "forbidden");
    assert_eq!(rows(&auth), 0);
    let user = auth
        .make_user_with(NewTestUser { superuser: true, password: Some("a-long-test-password-1".into()), ..NewTestUser::default() })
        .await;
    let signed = auth.sign_in(&user).await;
    let admin = Actor::User {
        id: UserId::from(user.id.clone()),
        session: signed.session,
        superuser: true,
        role: "member".into(),
        api_token: false,
    };
    secrets.set(auth.auth(), &admin, KEY, value(STORED)).expect("a superuser");
    let by: String = auth
        .database()
        .auth_read(|conn| conn.query_row("SELECT updated_by FROM _secrets WHERE key = 'probe.secret'", [], |row| row.get(0)))
        .expect("the row");
    assert_eq!(by, user.id);
}

/// Plan 9-1, ruling 3: in an org of a shard (`Auth::supervise`) a write of a held key is `shard_level_key`, also when
/// `held` names its env name. A user who is not a superuser gets `forbidden` first, so the refusal tells it nothing of
/// the held keys. The twin: a key that is not held passes.
#[tokio::test]
async fn s12_a_held_key_is_refused_after_the_role() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let secrets = auth.auth().secrets();
    let held = [KEY.to_string(), ferrobase_config::Registry::env_name("probe.other")].into_iter().collect();
    assert!(auth.auth().supervise(held), "the first call holds the keys");
    let member = Actor::User {
        id: UserId::from("member".to_string()),
        session: "s".into(),
        superuser: false,
        role: "member".into(),
        api_token: false,
    };
    assert_eq!(secrets.set(auth.auth(), &member, KEY, value(STORED)).expect_err("a member").code, "forbidden");
    assert_eq!(secrets.remove(auth.auth(), &member, KEY).expect_err("a member").code, "forbidden");
    assert_eq!(secrets.set(auth.auth(), &cli(), KEY, value(STORED)).expect_err("held").code, "shard_level_key");
    assert_eq!(secrets.remove(auth.auth(), &cli(), KEY).expect_err("held").code, "shard_level_key");
    assert_eq!(rows(&auth), 0);
    let by_env_name = ferrobase_auth::ops::settings_set(auth.auth(), &cli(), "probe.other", json!(true));
    assert_eq!(by_env_name.expect_err("held by its env name").code, "shard_level_key");
    ferrobase_auth::ops::settings_set(auth.auth(), &cli(), "requireMfa", json!(true)).expect("a key that is not held");
}

/// S11: a stored row whose key is no longer a secret key of the server is listed (marked unknown, no value) and can be
/// removed, so a stale secret goes with no full reset. A key with no row stays refused.
#[tokio::test]
async fn s11_a_stale_row_is_listed_and_removed() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let secrets = auth.auth().secrets();
    auth.database()
        .system_write(Vec::new(), |tx| {
            tx.execute("INSERT INTO _secrets (key, value, updated_at, updated_by) VALUES ('old.key', x'0102', 7, 'cli')", [])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("a stale row");
    secrets.set(auth.auth(), &cli(), KEY, value(STORED)).expect("a set");
    let listed = secrets.list(auth.auth()).expect("a list");
    let stale = listed.iter().find(|view| view.key == "old.key").expect("the stale row is listed");
    assert_eq!((stale.unknown, stale.source, stale.updated_at, stale.hidden_by), (true, Some(SecretSource::Database), Some(7), None));
    assert!(listed.iter().filter(|view| view.key != "old.key").all(|view| !view.unknown), "a real key is not unknown");
    assert_eq!(serde_json::to_value(stale).expect("JSON")["unknown"], true);
    // The offline list marks it too, from the keys it is given.
    let offline = list_offline_for(auth.data_dir(), &[KEY]).expect("the offline list");
    assert_eq!(offline.iter().map(|view| (view.key.as_str(), view.unknown)).collect::<Vec<_>>(), [("old.key", true), (KEY, false)]);
    let mut changes = secrets.changes();
    let before = *changes.borrow_and_update();
    assert!(secrets.remove(auth.auth(), &cli(), "old.key").expect("a remove of a stale row"));
    assert_eq!(*changes.borrow_and_update(), before + 1);
    assert_eq!(event_details(&auth, "secret.removed"), [json!({"key": "old.key"})]);
    assert_eq!(secrets.remove(auth.auth(), &cli(), "old.key").expect_err("no row, no key").code, "invalid_request");
    assert!(secrets.list(auth.auth()).expect("a list").iter().all(|view| view.key != "old.key"));
}

/// K7: a key of a `required` list needs a restart after a set; the read of it needs none.
#[tokio::test]
async fn k7_restart_needed_for_a_required_key() {
    let auth = TestAuth::start(SettingsPatch::default().secret_key("pkg.fbtest.token", true).secret_key("pkg.crm.apiKey", false)).await;
    let secrets = auth.auth().secrets();
    let required = secrets.set(auth.auth(), &cli(), "pkg.fbtest.token", value(STORED)).expect("a set");
    assert!(required.restart_needed);
    assert_eq!(serde_json::to_value(&required).expect("JSON")["restartNeeded"], true);
    let (plain, source) = secrets.get(auth.auth(), "pkg.fbtest.token").expect("a read").expect("the value at once");
    assert_eq!((plain.as_str(), source), (STORED, SecretSource::Database));
    let other = secrets.set(auth.auth(), &cli(), "pkg.crm.apiKey", value(STORED)).expect("a set");
    assert!(!other.restart_needed);
    assert_eq!(serde_json::to_value(&other).expect("JSON")["restartNeeded"], false);
    let listed = secrets.list(auth.auth()).expect("a list");
    let flags: Vec<_> = listed.iter().map(|view| (view.key.as_str(), view.restart_needed)).collect();
    assert_eq!(flags, [("pkg.crm.apiKey", false), ("pkg.fbtest.token", true), (KEY, false)]);
    // The twin: a core secret, set the same way, needs no restart.
    assert!(!secrets.set(auth.auth(), &cli(), KEY, value(STORED)).expect("a set").restart_needed);
}
