//! The master key and its sources, the sub-keys, the encryption at rest and the signing keys (spec section 10).
//! The tables are made here with the DDL of spec 5.2; Task 6 makes them for the product.
use std::{
    collections::BTreeMap,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use data_encoding::BASE64URL_NOPAD;
use ferrobase_auth::{
    keys::SigningKeys,
    secrets::{self, EnvValues, KeySource, MacLabel, MasterKey, WrapLabel},
};
use ferrobase_data::{Database, Options, Schema};
use ferrobase_sync::test_support::TestClock;

/// The DDL of `_signing_keys` in spec 5.2.
const SIGNING_KEYS: &str = "CREATE TABLE _signing_keys (kid TEXT PRIMARY KEY NOT NULL, public BLOB NOT NULL, secret BLOB, \
     created_at INTEGER NOT NULL, retired_at INTEGER) STRICT";

const START: i64 = 1_000_000_000_000;
const MINUTE: u64 = 60_000;

const WRAP_LABELS: [WrapLabel; 7] = [
    WrapLabel::SigningKey,
    WrapLabel::Totp,
    WrapLabel::Oauth,
    WrapLabel::RefreshGrace,
    WrapLabel::RefreshFamily,
    WrapLabel::ConfigSecret,
    WrapLabel::Tls,
];
const MAC_LABELS: [MacLabel; 6] =
    [MacLabel::Code, MacLabel::Throttle, MacLabel::FileUrl, MacLabel::LogName, MacLabel::RouteToken, MacLabel::RouteCode];

fn key_text(byte: u8) -> String {
    BASE64URL_NOPAD.encode(&[byte; 32])
}

/// [`MasterKey::load`] with no wrapped table of a package.
fn load_key(data: &Path, env: &EnvValues) -> ferrobase_auth::AuthResult<(MasterKey, KeySource)> {
    MasterKey::load(data, env, &[])
}

/// [`MasterKey::load_offline`] with no wrapped table of a package.
fn load_key_offline(data: &Path, env: &EnvValues) -> ferrobase_auth::AuthResult<(MasterKey, KeySource)> {
    MasterKey::load_offline(data, env, &[])
}

fn process_env(value: &str) -> EnvValues {
    EnvValues::new(BTreeMap::from([("FERROBASE_SECRET_KEY".to_string(), value.to_string())]), BTreeMap::new())
}

fn file_env(value: &str) -> EnvValues {
    EnvValues::new(BTreeMap::new(), BTreeMap::from([("FERROBASE_SECRET_KEY".to_string(), value.to_string())]))
}

fn no_env() -> EnvValues {
    EnvValues::new(BTreeMap::new(), BTreeMap::new())
}

/// A fingerprint of a master key that the test can compare: the keyed hash of a fixed text with one sub-key.
fn fingerprint(key: &MasterKey) -> [u8; 32] {
    key.mac_key(MacLabel::Throttle).mac(&[b"fingerprint"])
}

/// Each file of `dir` with its bytes and its mode, to prove that a step made or changed none.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, u32)> {
    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(dir).expect("read the directory") {
        let path = entry.expect("an entry").path();
        let meta = std::fs::symlink_metadata(&path).expect("metadata");
        let bytes = if meta.is_file() { std::fs::read(&path).unwrap_or_default() } else { Vec::new() };
        files.insert(path, (bytes, meta.permissions().mode()));
    }
    files
}

fn write_key_file(dir: &Path, bytes: &[u8], mode: u32) -> PathBuf {
    let path = dir.join("secret.key");
    std::fs::write(&path, bytes).expect("write the key file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("set the mode");
    path
}

fn open_database(dir: &Path) -> Database {
    let database = Database::open(&dir.join("db"), Schema::default(), Options::default()).expect("open the database");
    database.with_writer(|conn| conn.execute_batch(SIGNING_KEYS)).expect("the writer").expect("make _signing_keys");
    database
}

fn clock_at(ms: i64) -> (TestClock, Arc<TestClock>) {
    let clock = TestClock::at(ms);
    (clock.clone(), Arc::new(clock))
}

/// The value of `_meta('auth_key_check')`, when there is one.
fn key_check(database: &Database) -> Option<Vec<u8>> {
    database
        .with_writer(|conn| {
            use rusqlite::OptionalExtension;
            conn.query_row("SELECT value FROM _meta WHERE key = 'auth_key_check'", [], |row| row.get::<_, Vec<u8>>(0)).optional()
        })
        .expect("the writer")
        .expect("read _meta")
}

/// Asserts that `message` names `name` and holds none of the `secrets` texts.
fn assert_names(message: &str, name: &str, secrets: &[&str]) {
    assert!(message.contains(name), "the message does not name {name}: {message}");
    for secret in secrets {
        assert!(!secret.is_empty() && !message.contains(secret), "the message holds a secret: {message}");
    }
}

/// Puts a wrong key file (or a directory or a link) into a data directory and returns its path.
type MakeKeyFile = fn(&Path) -> PathBuf;

#[test]
fn key_sources_fail_closed() {
    let short = BASE64URL_NOPAD.encode(&[7_u8; 31]);
    let bad = "!!!".to_string();
    // The environment: each refusal names the variable, and no file is made.
    for (case, env, secret) in [
        ("env, 31 bytes", process_env(&short), short.clone()),
        ("env, not base64url", process_env(&bad), bad.clone()),
        (".env, 31 bytes", file_env(&short), short.clone()),
        (".env, not base64url", file_env(&bad), bad.clone()),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let before = snapshot(dir.path());
        let error = load_key(dir.path(), &env).err().unwrap_or_else(|| panic!("{case}: the key was taken"));
        assert_names(&error.message, "FERROBASE_SECRET_KEY", &[&secret]);
        assert_eq!(snapshot(dir.path()), before, "{case}: a file was made or changed");
    }
    // The positive controls of the environment: a right key from each.
    for env in [process_env(&key_text(1)), file_env(&key_text(1))] {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_key, source) = load_key(dir.path(), &env).expect("a right key");
        assert!(matches!(source, KeySource::Env | KeySource::EnvFile), "{source:?}");
        assert!(snapshot(dir.path()).is_empty(), "a key file was made beside a key of the environment");
    }

    // The file: each refusal names the path, and nothing changes. A file of mode 000 is refused by every process: a
    // process that cannot open it gets the open error, and one that can (root) gets the mode error.
    let cases: [(&str, MakeKeyFile); 6] = [
        ("an empty file", |dir| write_key_file(dir, &[], 0o600)),
        ("a file of 31 bytes", |dir| write_key_file(dir, &[9; 31], 0o600)),
        ("a directory", |dir| {
            let path = dir.join("secret.key");
            std::fs::create_dir(&path).expect("mkdir");
            path
        }),
        ("a file of mode 000", |dir| write_key_file(dir, &[9; 32], 0o000)),
        ("a file of mode 0400", |dir| write_key_file(dir, &[9; 32], 0o400)),
        ("a symbolic link to a right key file", |dir| {
            let target = dir.join("elsewhere.key");
            std::fs::write(&target, [9_u8; 32]).expect("write");
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).expect("chmod");
            let path = dir.join("secret.key");
            std::os::unix::fs::symlink(&target, &path).expect("symlink");
            path
        }),
    ];
    for (case, make) in cases {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = make(dir.path());
        let before = snapshot(dir.path());
        let error = load_key(dir.path(), &no_env()).err().unwrap_or_else(|| panic!("{case}: the key was taken"));
        assert_names(&error.message, &path.display().to_string(), &[&BASE64URL_NOPAD.encode(&[9_u8; 32])]);
        assert_eq!(snapshot(dir.path()), before, "{case}: a file was made or changed");
    }
    let dir = tempfile::tempdir().expect("tempdir");
    write_key_file(dir.path(), &[9; 32], 0o600);
    let (_key, source) = load_key(dir.path(), &no_env()).expect("a right key file");
    assert_eq!(source, KeySource::File(dir.path().join("secret.key")));

    // A key that does not match the check value of a database that holds a signing key.
    let dir = tempfile::tempdir().expect("tempdir");
    let database = open_database(dir.path());
    let (first, _) = load_key(dir.path(), &process_env(&key_text(1))).expect("key 1");
    first.check(&database, &[]).expect("a database with no auth rows takes each key");
    SigningKeys::load(&database, &first, clock_at(START).1).expect("the first signing key");
    let before = snapshot(dir.path());
    let (second, _) = load_key(dir.path(), &process_env(&key_text(2))).expect("key 2 is a valid key");
    let error = second.check(&database, &[]).expect_err("another key was taken by a database with a signing key");
    assert_names(&error.message, "ferrobase auth reset-secrets", &[&key_text(1), &key_text(2)]);
    assert_eq!(snapshot(dir.path()).keys().collect::<Vec<_>>(), before.keys().collect::<Vec<_>>(), "a file was made");
    // The positive control: the right key passes the check.
    first.check(&database, &[]).expect("the right key");
}

#[test]
fn a_database_with_no_auth_rows_takes_each_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let database = open_database(dir.path());
    for byte in [1, 2, 1] {
        let (key, _) = load_key(dir.path(), &process_env(&key_text(byte))).expect("a key");
        key.check(&database, &[]).expect("no auth rows: each key is taken");
    }
    // The check binds nothing: only the first keyed write does.
    assert_eq!(key_check(&database), None, "a check with no keyed row wrote a check value");
}

/// The security review of Task 3: the database is bound to its key in the transaction of the first keyed write.
#[test]
fn the_first_keyed_write_binds_the_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let database = open_database(dir.path());
    let (first, _) = load_key(dir.path(), &process_env(&key_text(1))).expect("key 1");
    assert_eq!(key_check(&database), None);
    SigningKeys::load(&database, &first, clock_at(START).1).expect("the first signing key");
    assert!(key_check(&database).is_some(), "the first signing key did not bind the key");
    let (second, _) = load_key(dir.path(), &process_env(&key_text(2))).expect("key 2");
    assert!(second.check(&database, &[]).is_err(), "another key was taken after the first keyed write");
    first.check(&database, &[]).expect("the bound key");
}

#[test]
fn master_key_file_is_made_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("secret.key");
    let (first, source) = load_key(dir.path(), &no_env()).expect("a new key file");
    assert_eq!(source, KeySource::NewFile(path.clone()));
    let bytes = std::fs::read(&path).expect("the key file");
    assert_eq!(bytes.len(), 32);
    let (second, source) = load_key(dir.path(), &no_env()).expect("the same key file");
    assert_eq!(source, KeySource::File(path.clone()));
    assert_eq!(fingerprint(&first), fingerprint(&second));
    assert_eq!(std::fs::read(&path).expect("the key file"), bytes, "the second load changed the file");
    // Another directory gets another key.
    let other = tempfile::tempdir().expect("tempdir");
    let (third, _) = load_key(other.path(), &no_env()).expect("a new key file");
    assert_ne!(fingerprint(&first), fingerprint(&third));
    // Only the key file is left: no temporary file.
    assert_eq!(std::fs::read_dir(dir.path()).expect("read").count(), 1);
}

/// Final review of 1c, item 2: the key file of a data directory whose database holds keyed rows is gone (a backup that
/// was restored without it). No new key is made beside those rows: the load fails, names the missing file and where to
/// restore it from, and names `reset-secrets` after that, as the last resort. The offline load does the same. The
/// positive control: beside a database with no keyed row the load makes the key file.
#[test]
fn no_new_key_beside_keyed_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    let database = open_database(dir.path());
    let path = dir.path().join("secret.key");
    let (first, source) = load_key(dir.path(), &no_env()).expect("a new key file beside a database with no keyed row");
    assert_eq!(source, KeySource::NewFile(path.clone()));
    SigningKeys::load(&database, &first, clock_at(START).1).expect("a signing key: a keyed row");
    std::fs::remove_file(&path).expect("the key file goes");
    for (what, loaded) in [("load", load_key(dir.path(), &no_env())), ("load_offline", load_key_offline(dir.path(), &no_env()))] {
        assert!(!path.exists(), "{what} made a new key file beside a database with keyed rows");
        let message = loaded.err().unwrap_or_else(|| panic!("{what} gave a key beside keyed rows")).message;
        let restore = message.find("Restore").unwrap_or_else(|| panic!("{what} does not say to restore the file: {message}"));
        let reset = message.find("reset-secrets").unwrap_or_else(|| panic!("{what} does not name reset-secrets: {message}"));
        assert!(message.contains(&path.display().to_string()) && message.contains("missing"), "{what}: {message}");
        assert!(message.contains("backup") && restore < reset && message.contains("last resort"), "{what}: {message}");
    }
}

/// The security review of Task 3: starts that race to make the key file all get the one key, and none stops.
#[test]
fn starts_that_race_to_make_the_key_file_get_one_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().to_path_buf();
    let loads: Vec<_> = (0..8)
        .map(|_| {
            let path = path.clone();
            ferrobase_spawn::spawn_thread(move || load_key(&path, &no_env()).map(|(key, source)| (fingerprint(&key), source)))
        })
        .collect();
    let results: Vec<_> = loads.into_iter().map(|load| load.join().expect("a thread").expect("each start gets the key")).collect();
    assert!(results.iter().all(|(print, _)| *print == results[0].0), "two starts got two keys");
    let made = results.iter().filter(|(_, source)| matches!(source, KeySource::NewFile(_))).count();
    assert_eq!(made, 1, "{results:?}");
    let left: Vec<_> = std::fs::read_dir(dir.path()).expect("read").map(|entry| entry.expect("entry").file_name()).collect();
    assert_eq!(left, ["secret.key"], "a temporary file was left");
}

/// The security review of Task 3: a CLI with no key of its own does not make a key file while a server holds the
/// data directory; with the directory free it does.
#[test]
fn an_offline_load_makes_no_key_file_while_the_directory_is_held() {
    let dir = tempfile::tempdir().expect("tempdir");
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.path().join("lock")).expect("the lock file");
    lock.try_lock().expect("take the lock as a server does");
    let error = load_key_offline(dir.path(), &no_env()).expect_err("a key file was made beside a running server");
    assert_names(&error.message, "server", &[]);
    assert!(!dir.path().join("secret.key").exists());
    // A key of the environment needs no file and is taken.
    load_key_offline(dir.path(), &process_env(&key_text(1))).expect("a key of the environment");
    drop(lock);
    let (_key, source) = load_key_offline(dir.path(), &no_env()).expect("the directory is free");
    assert_eq!(source, KeySource::NewFile(dir.path().join("secret.key")));
}

/// Task 5 review 4: the offline load takes the lock of the data directory while it makes the key file, so that a server
/// that starts then cannot remove its temporary file as a stale one; it gives the lock back after.
#[test]
fn an_offline_load_holds_the_directory_lock_while_it_makes_the_key_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data = dir.path().join("data");
    let (_key, source) = load_key_offline(&data, &no_env()).expect("a new key file");
    assert_eq!(source, KeySource::NewFile(data.join("secret.key")));
    // The load made the lock file to take the lock; a server takes it after.
    let lock = std::fs::OpenOptions::new().write(true).open(data.join("lock")).expect("the lock file of the load");
    lock.try_lock().expect("the lock is free again");
    // With the key file there, a second offline load takes no lock: it only reads the file.
    load_key_offline(&data, &no_env()).expect("the file is read while a server holds the lock");
}

#[test]
fn env_wins_over_envfile_over_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    write_key_file(dir.path(), &[3; 32], 0o600);
    let both = EnvValues::new(
        BTreeMap::from([("FERROBASE_SECRET_KEY".to_string(), key_text(1))]),
        BTreeMap::from([("FERROBASE_SECRET_KEY".to_string(), key_text(2))]),
    );
    let reference = |byte: u8| {
        let empty = tempfile::tempdir().expect("tempdir");
        fingerprint(&load_key(empty.path(), &process_env(&key_text(byte))).expect("a key").0)
    };
    let (key, source) = load_key(dir.path(), &both).expect("the process env");
    assert_eq!((source, fingerprint(&key)), (KeySource::Env, reference(1)));
    let (key, source) = load_key(dir.path(), &file_env(&key_text(2))).expect("the .env file");
    assert_eq!((source, fingerprint(&key)), (KeySource::EnvFile, reference(2)));
    let (key, source) = load_key(dir.path(), &no_env()).expect("the key file");
    assert_eq!((source, fingerprint(&key)), (KeySource::File(dir.path().join("secret.key")), reference(3)));
}

#[test]
fn sub_keys_differ() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (key, _) = load_key(dir.path(), &process_env(&key_text(1))).expect("a key");
    let macs: Vec<[u8; 32]> = MAC_LABELS.iter().map(|label| key.mac_key(*label).mac(&[b"x"])).collect();
    for (i, a) in macs.iter().enumerate() {
        for b in &macs[i + 1..] {
            assert_ne!(a, b, "two labels give one sub-key");
        }
    }
    for (i, sealer) in WRAP_LABELS.iter().enumerate() {
        let sealed = key.wrap_key(*sealer).seal("_totp", b"u1", b"secret").expect("seal");
        for (j, opener) in WRAP_LABELS.iter().enumerate() {
            let opened = key.wrap_key(*opener).open("_totp", b"u1", &sealed);
            assert_eq!(opened.is_ok(), i == j, "{sealer:?} sealed and {opener:?} opened");
        }
    }
    // The parts of a mac are length-prefixed: ("ab", "c") and ("a", "bc") differ.
    let throttle = key.mac_key(MacLabel::Throttle);
    assert_ne!(throttle.mac(&[b"ab", b"c"]), throttle.mac(&[b"a", b"bc"]));
}

/// The security review of Task 3: the types that hold key bytes erase them on drop (the `zeroize` features of the
/// crates are on). This test does not compile when a feature is off. An HMAC key is kept as two SHA-256 states
/// (`hmac::block_api::HmacCore`), so the HMAC is erased when the SHA-256 state is.
#[test]
fn key_holders_erase_their_bytes_on_drop() {
    fn erased_on_drop<T: zeroize::ZeroizeOnDrop>() {}
    erased_on_drop::<chacha20poly1305::XChaCha20Poly1305>();
    erased_on_drop::<sha2::Sha256>();
    erased_on_drop::<ed25519_dalek::SigningKey>();
}

#[test]
fn seal_binds_table_and_row() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (key, _) = load_key(dir.path(), &process_env(&key_text(1))).expect("a key");
    let wrap = key.wrap_key(WrapLabel::Totp);
    let sealed = wrap.seal("_totp", b"u1", b"the secret").expect("seal");
    assert_eq!(wrap.open("_totp", b"u1", &sealed).expect("open").as_slice(), b"the secret");
    assert!(wrap.open("_oauth_providers", b"u1", &sealed).is_err(), "another table");
    assert!(wrap.open("_totp", b"u2", &sealed).is_err(), "another row");
    // The table name and the row key are not mixed up: ("_totp", "u1") is not ("_tot", "pu1").
    assert!(wrap.open("_tot", b"pu1", &sealed).is_err(), "a moved boundary between table and row");
    for at in [0, 23, 24, sealed.len() - 1] {
        let mut changed = sealed.clone();
        changed[at] ^= 1;
        assert!(wrap.open("_totp", b"u1", &changed).is_err(), "a changed byte at {at}");
    }
    assert!(wrap.open("_totp", b"u1", &sealed[..20]).is_err(), "a short value");
    let again = wrap.seal("_totp", b"u1", b"the secret").expect("seal");
    assert_ne!(sealed, again, "two seals of one text are equal");
    let blob_row: &[u8] = &[0, 255, 7, 0];
    let sealed = wrap.seal("_pending", blob_row, b"x").expect("seal with a blob row key");
    assert_eq!(wrap.open("_pending", blob_row, &sealed).expect("open").as_slice(), b"x");
    assert!(wrap.open("_pending", &[0, 255, 7], &sealed).is_err(), "a shorter row key");
}

#[test]
fn secrets_wrapped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let master_bytes = [5_u8; 32];
    let (key, _) = load_key(dir.path(), &process_env(&BASE64URL_NOPAD.encode(&master_bytes))).expect("a key");
    let database = open_database(dir.path());
    key.check(&database, &[]).expect("check");
    SigningKeys::load(&database, &key, clock_at(START).1).expect("the first signing key");
    let rows: Vec<(String, Vec<u8>)> = database
        .with_writer(|conn| {
            conn.prepare("SELECT kid, secret FROM _signing_keys")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .expect("the writer")
        .expect("read the keys");
    assert_eq!(rows.len(), 1);
    let (kid, sealed) = &rows[0];
    let secret = key.wrap_key(WrapLabel::SigningKey).open("_signing_keys", kid.as_bytes(), sealed).expect("the secret opens");
    assert_eq!(secret.len(), 32);
    // The bytes on disk: the database file and its WAL.
    let mut stored = Vec::new();
    for entry in std::fs::read_dir(dir.path().join("db")).expect("the database directory") {
        let path = entry.expect("an entry").path();
        if path.is_file() {
            stored.extend(std::fs::read(&path).expect("read"));
        }
    }
    assert!(!stored.is_empty(), "no database bytes were read");
    assert!(
        stored.windows(sealed.len()).any(|window| window == sealed.as_slice()),
        "the sealed value is not on disk: the scan reads the wrong files"
    );
    for (name, plain) in [("the signing secret", secret.as_slice()), ("the master key", &master_bytes[..])] {
        assert!(!stored.windows(32).any(|window| window == plain), "{name} is on disk in clear");
    }
}

#[test]
fn rotate_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (master, _) = load_key(dir.path(), &process_env(&key_text(1))).expect("a key");
    let database = open_database(dir.path());
    let (clock, shared) = clock_at(START);
    let keys = SigningKeys::load(&database, &master, shared.clone()).expect("the first signing key");
    let (old_kid, old_signature) = keys.sign(b"before");
    assert_eq!(old_kid.len(), 8);
    assert!(keys.verify(&old_kid, b"before", &old_signature));
    assert!(!keys.verify(&old_kid, b"changed", &old_signature), "a changed message verified");

    clock.advance(Duration::from_millis(MINUTE));
    let new_kid = keys.rotate(&database, &master).expect("rotate");
    assert_ne!(new_kid, old_kid);
    // The process that rotates signs with the new key at once, with no reload.
    let (kid, signature) = keys.sign(b"after");
    assert_eq!(kid, new_kid, "the new key does not sign");
    assert!(keys.verify(&new_kid, b"after", &signature));
    assert!(keys.verify(&old_kid, b"before", &old_signature), "the old key stopped at once");
    assert!(!keys.verify(&new_kid, b"before", &old_signature), "a signature verified under another kid");
    let secrets: BTreeMap<String, Option<Vec<u8>>> = database
        .with_writer(|conn| {
            conn.prepare("SELECT kid, secret FROM _signing_keys")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<BTreeMap<_, _>>>()
        })
        .expect("the writer")
        .expect("read the keys");
    assert_eq!(secrets.len(), 2);
    assert_eq!(secrets[&old_kid], None, "the old secret is kept");
    assert!(secrets[&new_kid].is_some());
    // Another server of the same database gets the new key at its reload.
    let other = SigningKeys::load(&database, &master, shared.clone()).expect("load");
    assert_eq!(other.sign(b"x").0, new_kid);

    // The old key verifies for 60 minutes after the rotation, then the trim removes it.
    clock.advance(Duration::from_millis(60 * MINUTE - 1));
    assert_eq!(keys.remove_retired(&database).expect("trim"), 0, "removed before 60 minutes");
    keys.reload(&database, &master).expect("reload");
    assert!(keys.verify(&old_kid, b"before", &old_signature));
    clock.advance(Duration::from_millis(1));
    assert_eq!(keys.remove_retired(&database).expect("trim"), 1);
    keys.reload(&database, &master).expect("reload");
    assert!(!keys.verify(&old_kid, b"before", &old_signature), "a removed key verified");
    assert!(keys.verify(&new_kid, b"after", &signature), "the new key stopped");
    assert!(!keys.verify("nokid000", b"after", &signature), "an unknown kid verified");

    // A second load takes the stored key and makes none.
    let again = SigningKeys::load(&database, &master, shared).expect("load again");
    assert_eq!(again.sign(b"x").0, new_kid);
    let count: i64 = database
        .with_writer(|conn| conn.query_row("SELECT count(*) FROM _signing_keys", [], |row| row.get(0)))
        .expect("the writer")
        .expect("count");
    assert_eq!(count, 1);
    // A clock that went back does not remove a key early.
    keys.rotate(&database, &master).expect("rotate");
    clock.set(START);
    assert_eq!(keys.remove_retired(&database).expect("trim"), 0);
}

/// The security review of Task 3: a retired key stops verifying at the end of its 60 minutes by the clock, also when
/// no trim and no reload ran.
#[test]
fn a_retired_key_stops_at_its_time_with_no_trim() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (master, _) = load_key(dir.path(), &process_env(&key_text(1))).expect("a key");
    let database = open_database(dir.path());
    let (clock, shared) = clock_at(START);
    let keys = SigningKeys::load(&database, &master, shared).expect("the first signing key");
    let (old_kid, old_signature) = keys.sign(b"before");
    keys.rotate(&database, &master).expect("rotate");
    clock.advance(Duration::from_millis(60 * MINUTE - 1));
    assert!(keys.verify(&old_kid, b"before", &old_signature), "the old key stopped before its time");
    clock.advance(Duration::from_millis(1));
    assert!(!keys.verify(&old_kid, b"before", &old_signature), "a retired key verified after its 60 minutes");
    // The positive control: the new key still verifies.
    let (kid, signature) = keys.sign(b"after");
    assert!(keys.verify(&kid, b"after", &signature));
}

fn check_key_file_mode() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_key, source) = load_key(dir.path(), &no_env()).expect("a new key file");
    let path = dir.path().join("secret.key");
    assert_eq!(source, KeySource::NewFile(path.clone()));
    assert_eq!(std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777, 0o600);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let bytes = std::fs::read(&path).expect("read");
    let error = load_key(dir.path(), &no_env()).expect_err("a key file that others can read was taken");
    assert_names(&error.message, &path.display().to_string(), &[&BASE64URL_NOPAD.encode(&bytes)]);
    assert_eq!(std::fs::read(&path).expect("read"), bytes, "the refused file changed");
    // The positive control: the same file with mode 0600.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    assert_eq!(load_key(dir.path(), &no_env()).expect("mode 0600").1, KeySource::File(path));
}

#[test]
fn key_file_mode() {
    check_key_file_mode();
}

#[cfg(target_os = "macos")]
#[test]
fn key_file_mode_on_macos() {
    check_key_file_mode();
}

// ---- The settings review of Task 4 (secrets items) ----

/// The check value that `master` binds into a database: read from a database that its first signing key bound.
fn bound_check(master: &MasterKey) -> Vec<u8> {
    let dir = tempfile::tempdir().expect("tempdir");
    let database = open_database(dir.path());
    SigningKeys::load(&database, master, clock_at(START).1).expect("the first signing key");
    key_check(&database).expect("a check value")
}

fn set_key_check(database: &Database, check: Vec<u8>) {
    database
        .with_writer(move |conn| conn.execute("INSERT OR REPLACE INTO _meta (key, value) VALUES ('auth_key_check', ?1)", [check]))
        .expect("the writer")
        .expect("write _meta");
}

fn signing_key_count(database: &Database) -> i64 {
    database
        .with_writer(|conn| conn.query_row("SELECT count(*) FROM _signing_keys", [], |row| row.get(0)))
        .expect("the writer")
        .expect("count")
}

/// Settings review 6: a keyed write fails when the database holds the check value of another key; it never writes
/// its own check over it.
#[test]
fn a_keyed_write_does_not_replace_the_check_of_another_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let database = open_database(dir.path());
    let (first, _) = load_key(dir.path(), &process_env(&key_text(1))).expect("key 1");
    let (second, _) = load_key(dir.path(), &process_env(&key_text(2))).expect("key 2");
    let second_check = bound_check(&second);
    // The first signing key, with the check of another key in place.
    set_key_check(&database, second_check.clone());
    let Err(error) = SigningKeys::load(&database, &first, clock_at(START).1) else {
        panic!("a keyed write over the check of another key");
    };
    assert_names(&error.message, "master key", &[]);
    assert_eq!((key_check(&database), signing_key_count(&database)), (Some(second_check.clone()), 0), "the write changed the database");
    // A rotation, with the check of another key in place.
    let other = tempfile::tempdir().expect("tempdir");
    let database = open_database(other.path());
    let (clock, shared) = clock_at(START);
    let keys = SigningKeys::load(&database, &first, shared).expect("the first signing key");
    let own_check = key_check(&database).expect("bound");
    set_key_check(&database, second_check.clone());
    clock.advance(Duration::from_millis(MINUTE));
    let error = keys.rotate(&database, &first).expect_err("a rotation over the check of another key");
    assert_names(&error.message, "master key", &[]);
    assert_eq!((key_check(&database), signing_key_count(&database)), (Some(second_check), 1), "the rotation changed the database");
    // The positive control: with its own check in place, the rotation runs.
    set_key_check(&database, own_check.clone());
    keys.rotate(&database, &first).expect("a rotation with the own check");
    assert_eq!((key_check(&database), signing_key_count(&database)), (Some(own_check), 2));
}

/// Task 5 review 5: a database whose check value is of another key and that has no keyed rows yet passes the start
/// check; its first keyed write fails, and the message names `ferrobase auth reset-secrets`, the way out.
#[test]
fn the_first_keyed_write_over_another_check_names_reset_secrets() {
    let dir = tempfile::tempdir().expect("tempdir");
    let database = open_database(dir.path());
    let (first, _) = load_key(dir.path(), &process_env(&key_text(1))).expect("key 1");
    let (second, _) = load_key(dir.path(), &process_env(&key_text(2))).expect("key 2");
    set_key_check(&database, bound_check(&second));
    first.check(&database, &[]).expect("no keyed rows: the start check takes the key");
    let Err(error) = SigningKeys::load(&database, &first, clock_at(START).1) else {
        panic!("a keyed write over the check of another key");
    };
    assert!(error.message.contains("ferrobase auth reset-secrets"), "{}", error.message);
    // The positive control: the key of the check writes.
    SigningKeys::load(&database, &second, clock_at(START).1).expect("the key of the check");
}

/// Settings review 7: the start removes the temporary key files that a crash left (`secret.key.new-*`), and no other
/// file.
#[test]
fn stale_temporary_key_files_are_removed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_key, _) = load_key(dir.path(), &no_env()).expect("a key file");
    for name in ["secret.key.new-0123456789abcdef", "secret.key.new-ffff", "secret.key.newer", "other.new-1"] {
        std::fs::write(dir.path().join(name), b"x").expect("write");
    }
    assert_eq!(secrets::remove_stale_key_files(dir.path()).expect("removed"), 2);
    let mut left: Vec<_> = std::fs::read_dir(dir.path())
        .expect("read")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["other.new-1", "secret.key", "secret.key.newer"]);
    assert_eq!(secrets::remove_stale_key_files(dir.path()).expect("none left"), 0);
}

/// Settings review 8: a FIFO in place of the key file is refused at once; the open does not wait for a writer.
#[test]
fn a_fifo_key_file_is_refused_with_no_wait() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("secret.key");
    nix::unistd::mkfifo(&path, nix::sys::stat::Mode::from_bits_truncate(0o600)).expect("mkfifo");
    let data = dir.path().to_path_buf();
    let (done, result) = std::sync::mpsc::channel();
    ferrobase_spawn::spawn_thread(move || {
        let _ = done.send(load_key(&data, &no_env()).map(|_| ()).map_err(|error| error.message));
    });
    let outcome = result.recv_timeout(ferrobase_sync::test_support::HANG_GUARD).expect("the load of a FIFO key file hung");
    let message = outcome.expect_err("a FIFO was taken as the key file");
    assert_names(&message, "not a file", &[]);
}
