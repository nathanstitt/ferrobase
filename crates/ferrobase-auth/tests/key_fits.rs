//! Task 7 of part 1e-6: `key_fits` compares the master key of a data directory with a database file, and makes no file.
use std::{
    collections::BTreeMap,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use data_encoding::BASE64URL_NOPAD;
use ferrobase_auth::{
    keys::SigningKeys,
    secrets::{EnvValues, KeyFit, MasterKey, key_fits},
};
use ferrobase_data::{Database, Options, Schema, database_file};
use ferrobase_sync::test_support::TestClock;

const SIGNING_KEYS: &str = "CREATE TABLE _signing_keys (kid TEXT PRIMARY KEY NOT NULL, public BLOB NOT NULL, secret BLOB, \
     created_at INTEGER NOT NULL, retired_at INTEGER) STRICT";

fn key_text(byte: u8) -> String {
    BASE64URL_NOPAD.encode(&[byte; 32])
}

fn env_of(value: Option<&str>) -> EnvValues {
    let process = value.map(|value| ("FERROBASE_SECRET_KEY".to_string(), value.to_string()));
    EnvValues::new(process.into_iter().collect::<BTreeMap<_, _>>(), BTreeMap::new())
}

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("chmod");
    dir
}

fn write_key_file(dir: &Path, byte: u8) {
    let path = dir.join("secret.key");
    std::fs::write(&path, [byte; 32]).expect("write the key file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
}

/// A data directory with a database that key `bound_to` made (a TOTP row), or a database with no keyed row.
fn data_dir(bound_to: Option<u8>) -> (tempfile::TempDir, PathBuf) {
    let dir = private_dir();
    let db_dir = dir.path().join("db");
    let database = Database::open(&db_dir, Schema::default(), Options::default()).expect("open the database");
    database.with_writer(|conn| conn.execute_batch(SIGNING_KEYS)).expect("the writer").expect("make _signing_keys");
    if let Some(byte) = bound_to {
        let (key, _) = MasterKey::load(dir.path(), &env_of(Some(&key_text(byte))), &[]).expect("a key");
        let clock = Arc::new(TestClock::at(1_000_000_000_000));
        SigningKeys::load(&database, &key, clock).expect("the first signing key binds the key");
        // The wrapped secret of the database is a TOTP row; the signing key only made the check value.
        let totp = "DELETE FROM _signing_keys; CREATE TABLE _totp (user TEXT, secret BLOB); INSERT INTO _totp VALUES ('u', x'00')";
        database.with_writer(|conn| conn.execute_batch(totp)).expect("the writer").expect("a TOTP row");
    }
    drop(database);
    let file = database_file(&db_dir);
    (dir, file)
}

/// Each path below `root`, with its length.
fn listing(root: &Path) -> BTreeMap<PathBuf, u64> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            let meta = std::fs::symlink_metadata(&path).expect("metadata");
            if meta.is_dir() {
                stack.push(path.clone());
            }
            out.insert(path, meta.len());
        }
    }
    out
}

/// KF1 and KF2: each case gives its answer, and the directory has no new file after the call.
#[test]
fn the_key_check_gives_one_answer_for_each_case_and_makes_no_file() {
    let (dir, file) = data_dir(Some(1));
    let data = dir.path();

    // A key in the file.
    write_key_file(data, 1);
    let mut seen = Vec::new();
    let before = listing(data);
    seen.push(("file A", key_fits(data, &env_of(None), &file, &[]).expect("an answer"), KeyFit::Fits));
    assert_eq!(listing(data), before, "file A: the call changed the directory");
    write_key_file(data, 2);
    let before = listing(data);
    seen.push(("file B", key_fits(data, &env_of(None), &file, &[]).expect("an answer"), KeyFit::OtherKey));
    // The env wins over the file.
    seen.push(("env A, file B", key_fits(data, &env_of(Some(&key_text(1))), &file, &[]).expect("an answer"), KeyFit::Fits));
    seen.push(("env B", key_fits(data, &env_of(Some(&key_text(2))), &file, &[]).expect("an answer"), KeyFit::OtherKey));
    assert_eq!(listing(data), before, "the directory changed");

    // No key at all.
    std::fs::remove_file(data.join("secret.key")).expect("remove");
    let before = listing(data);
    seen.push(("no key", key_fits(data, &env_of(None), &file, &[]).expect("an answer"), KeyFit::NoKey));
    assert_eq!(listing(data), before, "the directory changed");

    assert!(seen.len() >= 5);
    for (name, got, expect) in seen {
        assert_eq!(got, expect, "{name}");
    }
}

#[test]
fn a_database_with_no_keyed_row_fits_each_key() {
    let (dir, file) = data_dir(None);
    let data = dir.path();
    let before = listing(data);
    assert_eq!(key_fits(data, &env_of(Some(&key_text(1))), &file, &[]).expect("an answer"), KeyFit::NoWrappedSecrets);
    assert_eq!(listing(data), before, "the directory changed");
    // The twin: the same key with a keyed row is not this answer.
    let (dir, file) = data_dir(Some(1));
    assert_eq!(key_fits(dir.path(), &env_of(Some(&key_text(1))), &file, &[]).expect("an answer"), KeyFit::Fits);
}

/// The marker of a rotation to the environment is not a key; a bad variable or file is an error that holds no key byte.
#[test]
fn the_marker_is_no_key_and_a_bad_key_is_an_error_without_key_bytes() {
    let (dir, file) = data_dir(Some(1));
    let data = dir.path();
    let marker = data.join("secret.key");
    std::fs::write(&marker, ferrobase_auth::secrets::ENV_MARKER).expect("write the marker");
    std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    assert_eq!(key_fits(data, &env_of(None), &file, &[]).expect("an answer"), KeyFit::NoKey);

    let short = BASE64URL_NOPAD.encode(&[7_u8; 31]);
    let error = key_fits(data, &env_of(Some(&short)), &file, &[]).expect_err("a short key");
    assert!(error.message.contains("FERROBASE_SECRET_KEY") && !error.message.contains(&short), "{}", error.message);
}
