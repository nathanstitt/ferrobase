//! The private table `_secrets` (Task 8 of part 1e-1): its guard, the rotation of the master key, `reset-secrets`, the
//! check that a lost key file is not replaced over sealed rows, and the binding of a value to its row. No test waits on
//! real time.
use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _, path::Path, sync::Arc};

use ferrobase_auth::{
    ops,
    schema::PRIVATE_TABLES,
    secrets::{MasterKey, WRAPPED, WrapLabel},
    test_support::{SettingsPatch, TestAuth},
    tls_store::{save_account, save_cert},
};
use ferrobase_config::EnvValues;
use ferrobase_data::{Database, Origin, WriteError};
use serde_json::{Value, json};

const MARKER: &str = "fb-marker-rotate-value-7c24";

fn sealed(master: &MasterKey, key: &str, plain: &str) -> Vec<u8> {
    master.wrap_key(WrapLabel::ConfigSecret).seal("_secrets", key.as_bytes(), plain.as_bytes()).expect("sealed")
}

fn insert(db: &Database, key: &'static str, value: Vec<u8>) {
    db.system_write(Vec::new(), move |tx| {
        tx.execute("INSERT INTO _secrets (key, value, updated_at, updated_by) VALUES (?1, ?2, 1, 'cli')", rusqlite::params![key, value])?;
        Ok::<(), WriteError>(())
    })
    .expect("a row of _secrets");
}

fn value_of(db: &Database, key: &'static str) -> Vec<u8> {
    db.auth_read(move |conn| conn.query_row("SELECT value FROM _secrets WHERE key = ?1", [key], |row| row.get(0))).expect("the value")
}

fn write_key(path: &Path, bytes: &[u8]) {
    let _ = std::fs::remove_file(path);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).expect("the key file");
    file.write_all(bytes).expect("the key");
}

/// K1: the table is private. Raw SQL of server code is refused and names the table; the auth scope reads it.
#[tokio::test]
async fn k1_the_table_is_private() {
    assert!(PRIVATE_TABLES.contains(&"_secrets"));
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let origin = Origin { request_id: "k1".to_string(), caller: None, depth: 0, chain: Vec::new(), mark: None };
    let refused = auth.database().sql(origin, "SELECT key FROM _secrets", &[]).expect_err("raw SQL that reads _secrets");
    assert!(refused.message.contains("_secrets"), "{}", refused.message);
    let rows: i64 = auth
        .database()
        .auth_read(|conn| conn.query_row("SELECT count(*) FROM (SELECT key FROM _secrets)", [], |row| row.get(0)))
        .expect("the auth scope reads the table");
    assert_eq!(rows, 0);
    // M7: a write and another spelling of the name are refused too, and the row stays.
    insert(auth.database(), "probe.secret", sealed(&auth.auth().master(), "probe.secret", MARKER));
    for sql in [
        "SELECT key FROM _SECRETS",
        "UPDATE _secrets SET value = x'00'",
        "DELETE FROM _secrets",
        "INSERT INTO _secrets (key, value, updated_at, updated_by) VALUES ('x', x'00', 1, 'cli')",
    ] {
        let origin = Origin { request_id: "k1".to_string(), caller: None, depth: 0, chain: Vec::new(), mark: None };
        let refused = auth.database().sql(origin, sql, &[]).expect_err(sql);
        assert!(refused.message.to_lowercase().contains("_secrets"), "{sql}: {}", refused.message);
    }
    let count: i64 =
        auth.database().auth_read(|conn| conn.query_row("SELECT count(*) FROM _secrets", [], |row| row.get(0))).expect("a count");
    assert_eq!(count, 1, "the row stays");
    let value = value_of(auth.database(), "probe.secret");
    let plain = auth.auth().master().wrap_key(WrapLabel::ConfigSecret).open("_secrets", b"probe.secret", &value).expect("still opens");
    assert_eq!(plain.as_slice(), MARKER.as_bytes());
}

/// K6 (M2, M8): a value that does not open stops a rotation whole, and the error names its row, not a value.
#[tokio::test]
async fn k6_a_bad_row_stops_a_rotation_and_is_named() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let old = auth.auth().master();
    insert(auth.database(), "probe.secret", sealed(&old, "probe.secret", MARKER));
    // A value sealed for another row.
    insert(auth.database(), "probe.moved", sealed(&old, "probe.other", MARKER));
    let key_file = std::fs::read(auth.data_dir().join("secret.key")).expect("the key file");
    let (before, moved_before) = (value_of(auth.database(), "probe.secret"), value_of(auth.database(), "probe.moved"));
    let answer = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    assert_eq!(answer["ok"], false, "{answer}");
    let message = answer["error"]["message"].as_str().expect("a message");
    assert!(message.contains("probe.moved"), "{message}");
    assert!(!message.contains("the sessions"), "{message}");
    assert!(!message.contains(MARKER));
    assert_eq!(value_of(auth.database(), "probe.secret"), before, "nothing was sealed again");
    assert_eq!(value_of(auth.database(), "probe.moved"), moved_before);
    assert_eq!(std::fs::read(auth.data_dir().join("secret.key")).expect("the key file"), key_file, "the key file is the same");
    assert!(!auth.data_dir().join("secret.key.new").exists());
    assert!(Arc::ptr_eq(&auth.auth().master(), &old), "the key in memory is the old key");
}

/// K2: a rotation of the master key seals each row of `_secrets` again, in its transaction.
#[tokio::test]
async fn k2_rotate_master_key_keeps_secrets() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let old: Arc<MasterKey> = auth.auth().master();
    insert(auth.database(), "probe.secret", sealed(&old, "probe.secret", MARKER));
    let before = value_of(auth.database(), "probe.secret");
    let answer = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    assert_eq!(answer["ok"], true, "{answer}");
    let after = value_of(auth.database(), "probe.secret");
    assert_ne!(before, after, "the row was sealed again");
    let new = auth.auth().master();
    let plain = new.wrap_key(WrapLabel::ConfigSecret).open("_secrets", b"probe.secret", &after).expect("opens with the new key");
    assert_eq!(plain.as_slice(), MARKER.as_bytes());
    assert!(old.wrap_key(WrapLabel::ConfigSecret).open("_secrets", b"probe.secret", &after).is_err(), "not with the old key");
    assert!(WRAPPED.iter().any(|wrapped| wrapped.table == "_secrets"));
}

/// K3: `reset-secrets` deletes the rows, names the keys in the event, and gives them.
#[tokio::test]
async fn k3_reset_secrets_deletes_secrets() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    insert(auth.database(), "probe.secret", sealed(&auth.auth().master(), "probe.secret", MARKER));
    let stopped = auth.stop().await;
    write_key(&stopped.data_dir().join("secret.key"), &[3_u8; 32]);
    let (db, clock) = stopped.open_database();
    let deleted = ops::reset_secrets(stopped.data_dir(), &db, &clock, &[]).expect("the reset");
    assert_eq!(deleted, ["probe.secret"]);
    let left: i64 = db.auth_read(|conn| conn.query_row("SELECT count(*) FROM _secrets", [], |row| row.get(0))).expect("a count");
    assert_eq!(left, 0);
    let detail: String = db
        .auth_read(|conn| conn.query_row("SELECT detail FROM _auth_events WHERE event = 'secrets.reset'", [], |row| row.get(0)))
        .expect("the event");
    let detail: Value = serde_json::from_str(&detail).expect("JSON");
    assert_eq!(detail["secretsDeleted"], json!(["probe.secret"]), "{detail}");
    assert!(!detail.to_string().contains(MARKER));
}

/// K4: a database whose only keyed row is in `_secrets` is bound to its key: a lost key file is not replaced.
#[tokio::test]
async fn k4_a_database_with_only_secrets_keeps_its_key() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let stopped = auth.stop().await;
    let key_file = stopped.data_dir().join("secret.key");
    let bare = |with_row: bool| {
        let (db, _) = stopped.open_database();
        db.system_write(Vec::new(), move |tx| {
            tx.execute("DELETE FROM _signing_keys", [])?;
            tx.execute("DELETE FROM _secrets", [])?;
            if with_row {
                tx.execute("INSERT INTO _secrets (key, value, updated_at, updated_by) VALUES ('probe.secret', x'01', 1, 'cli')", [])?;
            }
            Ok::<(), WriteError>(())
        })
        .expect("only the wanted rows");
    };
    bare(true);
    std::fs::remove_file(&key_file).expect("remove the key file");
    let Err(refused) = MasterKey::load(stopped.data_dir(), &EnvValues::default(), &[]) else {
        panic!("a new key was made over sealed rows");
    };
    assert!(refused.message.contains("reset-secrets") && refused.message.contains("missing"), "{}", refused.message);
    assert!(refused.message.contains("stored configuration secrets"), "M3: the refusal names what a reset deletes: {}", refused.message);
    assert!(!key_file.exists(), "no key file was made");
    bare(false);
    MasterKey::load(stopped.data_dir(), &EnvValues::default(), &[]).expect("with no keyed row a new key is made");
    assert!(key_file.exists());
}

/// S7 `reset_secrets_deletes_tls`: `reset-secrets` deletes the certificates and the accounts, and keeps their text out of
/// the event.
#[tokio::test]
async fn reset_secrets_deletes_tls() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    save_cert(auth.auth(), "a.example", "https://acme.example/directory", "chain", MARKER.as_bytes(), 1).expect("a certificate");
    save_account(auth.auth(), "https://acme.example/directory", MARKER).expect("an account");
    let stopped = auth.stop().await;
    write_key(&stopped.data_dir().join("secret.key"), &[3_u8; 32]);
    let (db, clock) = stopped.open_database();
    ops::reset_secrets(stopped.data_dir(), &db, &clock, &[]).expect("the reset");
    for sql in ["SELECT count(*) FROM _tls_certs", "SELECT count(*) FROM _acme_accounts"] {
        let left: i64 = db.auth_read(move |conn| conn.query_row(sql, [], |row| row.get(0))).expect("a count");
        assert_eq!(left, 0, "{sql}");
    }
    let detail: String = db
        .auth_read(|conn| conn.query_row("SELECT detail FROM _auth_events WHERE event = 'secrets.reset'", [], |row| row.get(0)))
        .expect("the event");
    assert!(!detail.contains(MARKER) && !detail.contains("a.example"), "{detail}");
}

/// S7 `a_database_with_only_a_certificate_keeps_its_key`: a database whose only keyed row is a certificate, or an
/// account, is bound to its key: a lost key file is not replaced.
#[tokio::test]
async fn a_database_with_only_a_certificate_keeps_its_key() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let stopped = auth.stop().await;
    let key_file = stopped.data_dir().join("secret.key");
    for row in [
        "INSERT INTO _tls_certs (name, directory, chain, key, not_after, updated_at) VALUES ('a.example', 'd', 'c', x'01', 1, 1)",
        "INSERT INTO _acme_accounts (directory, credentials, updated_at) VALUES ('https://acme.example/directory', x'01', 1)",
    ] {
        let (db, _) = stopped.open_database();
        db.system_write(Vec::new(), move |tx| {
            tx.execute("DELETE FROM _signing_keys", [])?;
            tx.execute("DELETE FROM _secrets", [])?;
            tx.execute("DELETE FROM _tls_certs", [])?;
            tx.execute("DELETE FROM _acme_accounts", [])?;
            tx.execute(row, [])?;
            Ok::<(), WriteError>(())
        })
        .expect("only the wanted row");
        drop(db);
        let _ = std::fs::remove_file(&key_file);
        let Err(refused) = MasterKey::load(stopped.data_dir(), &EnvValues::default(), &[]) else {
            panic!("a new key was made over a sealed row: {row}");
        };
        assert!(refused.message.contains("reset-secrets") && refused.message.contains("missing"), "{}", refused.message);
        assert!(!key_file.exists(), "no key file was made");
        // The twin: the same database with no keyed row gets a new key.
        let (db, _) = stopped.open_database();
        db.system_write(Vec::new(), |tx| {
            tx.execute("DELETE FROM _tls_certs", [])?;
            tx.execute("DELETE FROM _acme_accounts", [])?;
            Ok::<(), WriteError>(())
        })
        .expect("no rows");
        MasterKey::load(stopped.data_dir(), &EnvValues::default(), &[]).expect("with no keyed row a new key is made");
        assert!(key_file.exists());
    }
}

/// K5: a value is bound to its row: sealed for one key, it does not open for another.
#[test]
fn k5_a_value_cannot_move() {
    let dir = ferrobase_testlog::private_tempdir();
    write_key(&dir.path().join("secret.key"), &[9_u8; 32]);
    let (master, _) = MasterKey::load(dir.path(), &EnvValues::default(), &[]).expect("the key");
    let value = sealed(&master, "a.b", MARKER);
    let key = master.wrap_key(WrapLabel::ConfigSecret);
    assert_eq!(key.open("_secrets", b"a.b", &value).expect("its own row").as_slice(), MARKER.as_bytes());
    assert!(key.open("_secrets", b"c.d", &value).is_err(), "another row");
    assert!(key.open("_settings", b"a.b", &value).is_err(), "another table");
    assert!(master.wrap_key(WrapLabel::Oauth).open("_secrets", b"a.b", &value).is_err(), "another label");
}
