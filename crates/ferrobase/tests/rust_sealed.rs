//! The wrapped tables of a Rust package (plan mail-1b, Task 2): the private table `_fbtest_sealed` of the test package
//! `fbtest` holds values sealed with its package key (label `sealed`). A master key rotation seals them again,
//! `secrets.reset` clears them, and a start with no key file stops when one is there.
//!
//! W1, W2 and W5 run on a `TestAuth` server: the row is sealed with `Auth::package_seal` and written with full
//! authority. W1's second part, W3 and W4 run on `ferrobase-test serve` and its CLI, so that the binary gives the decls
//! of its packages to each start path.
//!
//! Task 3 adds the key handles of the context: M1-M3 and R1 call the key routes of `fbtest` (`cx.seal()`, `cx.mac()`) on
//! `ferrobase-test serve`; R2 runs `PackageSeal::write` on a `TestAuth` server.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. No failure message holds a value, a MAC or key bytes.
use crate::common;

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;

use common::{PUBLIC_URL, Server, example_copy, exit_output, ferrobase, ferrobase_test, start_command};
use data_encoding::BASE64URL_NOPAD;
use ferrobase_auth::secrets::{EnvValues, KeyFit, MasterKey, PackageKeyError};
use ferrobase_auth::test_support::{SettingsPatch, TestAuth};
use ferrobase_data::package_scope::PackageScope;
use ferrobase_data::{PackageAccess, PackageName, WriteError};
use ferrobase_packages::package_handles::{PackageSeal, SealWriteError};
use ferrobase_packages::rust::{PackageDecl, WrappedTable, compile_rust, wrapped_of};
use ferrobase_pkg_fbtest::{DECL, SEALED};
use serde_json::{Value, json};

/// The plain value of each sealed row.
const PLAIN: &[u8] = b"the plain value of a sealed row";

/// The table text of the associated data of a package seal (`associated("pkg", aad)`, ruling 3).
const PACKAGE_TABLE: &str = "pkg";

/// The table of `0004_sealed.sql`, for a `TestAuth` server (which runs no package migration).
const SEALED_TABLE: &str = "CREATE TABLE _fbtest_sealed (id TEXT PRIMARY KEY NOT NULL, aad BLOB NOT NULL, value BLOB) STRICT";

/// A row of `_fbtest_sealed`: id, aad, value.
type SealedRow = (String, Vec<u8>, Option<Vec<u8>>);

/// A `TestAuth` server with the table `_fbtest_sealed` and the wrapped tables `tables` (in its `AuthParts`).
async fn sealed_server(tables: Vec<ferrobase_auth::secrets::PackageWrapped>) -> TestAuth {
    let auth = TestAuth::start(SettingsPatch::default().package_wrapped(tables)).await;
    auth.database().with_writer(|conn| conn.execute_batch(SEALED_TABLE)).expect("the writer").expect("the table");
    auth
}

/// Seals [`PLAIN`] for the row `id` with `Auth::package_seal`, and writes the row with full authority.
fn put(auth: &TestAuth, id: &str, aad: &[u8]) {
    let sealed = auth.auth().package_seal("fbtest", "sealed", aad, PLAIN).expect("a seal");
    let (id, aad) = (id.to_string(), aad.to_vec());
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("INSERT INTO _fbtest_sealed (id, aad, value) VALUES (?1, ?2, ?3)", rusqlite::params![id, aad, sealed])?;
            Ok::<(), WriteError>(())
        })
        .expect("the row");
}

/// The rows of `_fbtest_sealed`, by id.
fn rows(auth: &TestAuth) -> Vec<SealedRow> {
    auth.database()
        .with_writer(|conn| {
            conn.prepare("SELECT id, aad, value FROM _fbtest_sealed ORDER BY id")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<Vec<SealedRow>>>()
        })
        .expect("the writer")
        .expect("the rows")
}

/// True when `sealed` opens to [`PLAIN`] with the package key of `master` and `aad`.
fn opens(master: &MasterKey, aad: &[u8], sealed: &[u8]) -> bool {
    let key = master.package_wrap("fbtest", "sealed").expect("the sub-key");
    key.open(PACKAGE_TABLE, aad, sealed).is_ok_and(|plain| plain.as_slice() == PLAIN)
}

async fn rotate(auth: &TestAuth) -> Value {
    auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await
}

/// W1 `a_rotation_seals_package_values_again`: after the op `key.rotate_master`, each sealed value opens with the new
/// master key and not with the old one.
#[tokio::test]
async fn a_rotation_seals_package_values_again() {
    let auth = sealed_server(wrapped_of(&DECL)).await;
    put(&auth, "s1", b"aad-1");
    put(&auth, "s2", b"aad-2");
    let old = auth.auth().master();
    let before = rows(&auth);
    assert_eq!(before.len(), 2);
    for (id, aad, value) in &before {
        assert!(opens(&old, aad, value.as_deref().expect("a value")), "{id}: the positive control: the value opens with the old key");
    }
    let answer = rotate(&auth).await;
    assert_eq!(answer["ok"], true, "{answer}");
    assert!(answer["result"]["rewrapped"].as_u64().is_some_and(|count| count >= 3), "the core rows and the two package rows: {answer}");
    let new = auth.auth().master();
    assert!(!Arc::ptr_eq(&old, &new), "a new master key");
    let after = rows(&auth);
    assert_eq!(after.len(), 2);
    for (id, aad, value) in &after {
        let value = value.as_deref().expect("a value");
        assert!(opens(&new, aad, value), "{id}: the value opens with the new key");
        assert!(!opens(&old, aad, value), "{id}: the value does not open with the old key");
        let opened = auth.auth().package_open("fbtest", "sealed", aad, value);
        assert!(matches!(&opened, Ok(plain) if plain.as_slice() == PLAIN), "{id}: Auth::package_open opens it");
    }
}

/// W2 `a_value_that_does_not_open_stops_the_rotation`: one changed byte in a sealed value: the rotation fails, rolls
/// back, and each row keeps its bytes; the key stays.
#[tokio::test]
async fn a_value_that_does_not_open_stops_the_rotation() {
    let auth = sealed_server(wrapped_of(&DECL)).await;
    put(&auth, "s1", b"aad-1");
    put(&auth, "s2", b"aad-2");
    auth.database()
        .system_write(Vec::new(), |tx| {
            let mut value: Vec<u8> = tx.query_row("SELECT value FROM _fbtest_sealed WHERE id = 's2'", [], |row| row.get(0))?;
            value[30] ^= 1;
            tx.execute("UPDATE _fbtest_sealed SET value = ?1 WHERE id = 's2'", [value])?;
            Ok::<(), WriteError>(())
        })
        .expect("one changed byte");
    let old = auth.auth().master();
    let key_file = auth.data_dir().join("secret.key");
    let (before, key_before) = (rows(&auth), std::fs::read(&key_file).expect("the key file"));
    let answer = rotate(&auth).await;
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "storage", "{answer}");
    let message = answer["error"]["message"].as_str().expect("a message");
    assert!(message.contains("_fbtest_sealed") && message.contains("does not open"), "{message}");
    assert!(!message.contains(std::str::from_utf8(PLAIN).expect("text")), "the message holds no value");
    assert!(rows(&auth) == before, "each row keeps its bytes");
    assert!(std::fs::read(&key_file).expect("the key file") == key_before, "the key file did not change");
    assert!(!auth.data_dir().join("secret.key.new").exists(), "no new key file stays");
    assert!(Arc::ptr_eq(&old, &auth.auth().master()), "the master key did not change");
    let (_, aad, value) = &rows(&auth)[0];
    assert!(opens(&old, aad, value.as_deref().expect("a value")), "the row that was not changed opens with the key");
}

/// The wrapped table of a probe decl: its `select` names `_fbtest_sealed` first, so `compile_rust` passes it, and joins
/// `users`, which the layer of the statement refuses.
const JOINED: WrappedTable = WrappedTable {
    select: "SELECT s.id, s.aad, s.value FROM _fbtest_sealed s JOIN users u ON u.id = s.id WHERE s.value IS NOT NULL",
    ..SEALED
};

/// `fbtest` with the wrapped table [`JOINED`].
const JOIN_PROBE: PackageDecl = PackageDecl { wrapped_tables: &[JOINED], ..DECL };

/// W5 `a_statement_reaches_its_table_only` (fact B2): a `select` that joins `users` fails with the error of the layer
/// of the authorizer, inside the auth transaction of the rotation; the rotation rolls back and no row changes. The
/// twin: the statements of the decl of `fbtest` pass.
#[tokio::test]
async fn a_statement_reaches_its_table_only() {
    compile_rust(&JOIN_PROBE).expect("the probe passes the check of the decl");
    let auth = sealed_server(wrapped_of(&JOIN_PROBE)).await;
    let user = auth.make_user("member").await;
    put(&auth, &user.id, b"aad-1");
    let old = auth.auth().master();
    let before = rows(&auth);
    assert_eq!(before.len(), 1);
    let answer = rotate(&auth).await;
    assert_eq!(answer["ok"], false, "{answer}");
    let message = answer["error"]["message"].as_str().expect("a message");
    assert!(message.contains("wrapped_table") && message.contains("users"), "the error of the layer: {message}");
    assert!(rows(&auth) == before, "no row changed");
    assert!(Arc::ptr_eq(&old, &auth.auth().master()), "the master key did not change");

    // The twin: the same row on a server with the statements of `fbtest`.
    let twin = sealed_server(wrapped_of(&DECL)).await;
    let user = twin.make_user("member").await;
    put(&twin, &user.id, b"aad-1");
    let answer = rotate(&twin).await;
    assert_eq!(answer["ok"], true, "the twin: the statements of fbtest pass: {answer}");
    let (_, aad, value) = &rows(&twin)[0];
    assert!(opens(&twin.auth().master(), aad, value.as_deref().expect("a value")), "the twin seals the row again");
}

/// The answer of a rotation of a server with one sealed row and the wrapped table `table`, and whether each row kept
/// its bytes. `temp` also makes a temporary table `_fbtest_sealed` with the same row on the writer connection.
async fn rotate_with(table: WrappedTable, temp: bool) -> (Value, bool) {
    let decl = PackageDecl { wrapped_tables: Box::leak(Box::new([table])), ..DECL };
    compile_rust(&decl).expect("the probe passes the check of the decl");
    let auth = sealed_server(wrapped_of(&decl)).await;
    put(&auth, "s1", b"aad-1");
    if temp {
        auth.database()
            .with_writer(|conn| {
                conn.execute_batch(
                    "CREATE TEMP TABLE _fbtest_sealed (id TEXT PRIMARY KEY NOT NULL, aad BLOB NOT NULL, value BLOB); \
                     INSERT INTO temp._fbtest_sealed SELECT id, aad, value FROM main._fbtest_sealed;",
                )
            })
            .expect("the writer")
            .expect("the temporary table");
    }
    let before = rows(&auth);
    let answer = rotate(&auth).await;
    (answer, rows(&auth) == before)
}

/// M1 (fix round 1): a statement of a wrapped table cannot call a function of `DENIED_SQL_FUNCTIONS` (here
/// `sqlite_log`, which would write to the log of the server). The twin: an allowed function (`length`) passes.
#[tokio::test]
async fn a_statement_cannot_call_a_denied_function() {
    let logged = WrappedTable { select: "SELECT id, aad, value FROM _fbtest_sealed WHERE sqlite_log(1, 'probe') IS NULL", ..SEALED };
    let (answer, kept) = rotate_with(logged, false).await;
    assert_eq!(answer["ok"], false, "{answer}");
    let message = answer["error"]["message"].as_str().expect("a message");
    assert!(message.contains("wrapped_table") && message.contains("sqlite_log"), "the error of the layer: {message}");
    assert!(kept, "no row changed");
    let measured = WrappedTable { select: "SELECT id, aad, value FROM _fbtest_sealed WHERE length(value) > 0", ..SEALED };
    let (answer, _) = rotate_with(measured, false).await;
    assert_eq!(answer["ok"], true, "the twin: an allowed function passes: {answer}");
}

/// M2 (fix round 1): a statement of a wrapped table reaches its table in the database `main` only: the same name in
/// `temp` is refused. The twin is W1 (the table of `main`).
#[tokio::test]
async fn a_statement_reaches_the_main_database_only() {
    let temp = WrappedTable {
        select: "SELECT id, aad, value FROM temp._fbtest_sealed",
        update: "UPDATE temp._fbtest_sealed SET value = ?1 WHERE id = ?2",
        ..SEALED
    };
    let (answer, kept) = rotate_with(temp, true).await;
    assert_eq!(answer["ok"], false, "{answer}");
    let message = answer["error"]["message"].as_str().expect("a message");
    assert!(message.contains("wrapped_table") && message.contains("temp"), "the error of the layer: {message}");
    assert!(kept, "no row changed");
}

/// The key of a fresh directory whose key file holds `byte` 32 times.
fn other_key(byte: u8) -> MasterKey {
    let dir = ferrobase_testlog::private_tempdir();
    write_key(dir.path(), byte);
    MasterKey::load(dir.path(), &EnvValues::default(), &[]).expect("the key").0
}

/// Writes a key file of `byte` 32 times, mode 0600, in `data`.
fn write_key(data: &Path, byte: u8) {
    let file = data.join("secret.key");
    std::fs::write(&file, [byte; 32]).expect("the key file");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("mode 0600");
}

/// I2 (fix round 1, ruling R8): a database whose only keyed row is a sealed package value is bound to its key:
/// `MasterKey::check` refuses another key, `Auth::open` (the list in `AuthParts`) refuses it, and `key_fits` says
/// `OtherKey`, not "each key fits". The twin: with no sealed value, `check` takes the key and `key_fits` says
/// `NoWrappedSecrets`.
#[tokio::test]
async fn a_package_row_binds_the_key() {
    let packages = wrapped_of(&DECL);
    let auth = sealed_server(packages.clone()).await;
    put(&auth, "s1", b"aad-1");
    let stopped = auth.stop().await;
    let (db, _) = stopped.open_database();
    db.system_write(Vec::new(), |tx| {
        tx.execute_batch(NO_CORE_KEYED_ROWS)?;
        Ok::<(), WriteError>(())
    })
    .expect("only the package row");
    let wrong = other_key(9);
    assert!(wrong.check(&db, &packages).is_err(), "check refuses another key over a package row");
    write_key(stopped.data_dir(), 9);
    let file = ferrobase_data::database_file(&stopped.data_dir().join("db"));
    let fit = ferrobase_auth::secrets::key_fits(stopped.data_dir(), &EnvValues::default(), &file, &packages).expect("an answer");
    assert_eq!(fit, KeyFit::OtherKey, "key_fits sees the package row");
    drop(db);
    let Err((refused, stopped)) = stopped.start().await else { panic!("Auth::open took another key over a package row") };
    // The text of the key check of `Auth::open` (a later keyed write would also refuse, with another text).
    assert!(refused.contains("does not fit") && refused.contains("holds wrapped secrets"), "{refused}");

    let (db, _) = stopped.open_database();
    db.system_write(Vec::new(), |tx| {
        tx.execute("UPDATE _fbtest_sealed SET value = NULL", [])?;
        Ok::<(), WriteError>(())
    })
    .expect("no sealed value");
    assert!(wrong.check(&db, &packages).is_ok(), "the twin: with no sealed value each key fits");
    let fit = ferrobase_auth::secrets::key_fits(stopped.data_dir(), &EnvValues::default(), &file, &packages).expect("an answer");
    assert_eq!(fit, KeyFit::NoWrappedSecrets, "the twin of key_fits");
}

/// The app of the example with `fbtest` installed.
fn fbtest_app() -> tempfile::TempDir {
    let app = example_copy();
    let file = app.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).expect("package.json")).expect("JSON");
    package["ferrobase"]["packages"] = json!(["fbtest"]);
    std::fs::write(file, package.to_string()).expect("package.json");
    app
}

fn serve(app: &Path, data: &Path) -> std::process::Command {
    let (app, data) = (app.to_str().expect("a path"), data.to_str().expect("a path"));
    ferrobase_test(&["serve", "--app", app, "--data", data, "--port", "0", "--public-url", PUBLIC_URL])
}

fn start(app: &Path, data: &Path) -> Server {
    start_command(&mut serve(app, data))
}

/// The JSON answer of `ferrobase auth <args> --json` on `data` (the test binary has no `auth` command; both binaries
/// of this test build hold `fbtest`).
fn cli(data: &Path, args: &[&str]) -> Value {
    cli_with(data, args, &[])
}

/// [`cli`] with more variables of the environment of the command.
fn cli_with(data: &Path, args: &[&str], env: &[(&str, &str)]) -> Value {
    let mut command = ferrobase(&["auth"]);
    command.args(args).args(["--data", data.to_str().expect("a path"), "--public-url", PUBLIC_URL, "--json"]);
    for (name, value) in env {
        command.env(name, value);
    }
    let output = exit_output(&mut command);
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("not one JSON line; stderr {}", String::from_utf8_lossy(&output.stderr)))
}

/// The seam of a binary that lacks `fbtest` (`FERROBASE_TEST_WITHOUT_RUST_PACKAGE`, the variable form of
/// `serve --test-without-rust-package fbtest`: the `auth` command has no such flag).
const WITHOUT_FBTEST: &[(&str, &str)] = &[("FERROBASE_TEST_WITHOUT_RUST_PACKAGE", "fbtest")];

/// I1 (fix round 1): with `fbtest` installed and a binary that lacks it, the direct `rotate-master-key` and
/// `reset-secrets` are `package_unavailable`, and they change no file and no row. The twin: the binary that has it runs
/// both.
#[test]
fn a_direct_operation_needs_each_installed_package() {
    let (app, data) = (fbtest_app(), ferrobase_testlog::private_tempdir());
    drop(start(app.path(), data.path()));
    database(data.path()).execute_batch("INSERT INTO _fbtest_sealed (id, aad, value) VALUES ('s1', x'01', x'02')").expect("the row");
    let key_file = data.path().join("secret.key");
    let key = std::fs::read(&key_file).expect("the key file");
    let rotated = cli_with(data.path(), &["rotate-master-key"], WITHOUT_FBTEST);
    assert_eq!(rotated["error"]["code"], "package_unavailable", "{rotated}");
    assert!(std::fs::read(&key_file).expect("the key file") == key, "the rotation changed no key");
    // A key that does not fit, so that only the check of the packages stops the reset.
    write_key(data.path(), 7);
    let reset = cli_with(data.path(), &["reset-secrets", "--yes"], WITHOUT_FBTEST);
    assert_eq!(reset["error"]["code"], "package_unavailable", "{reset}");
    assert!(sealed_row(data.path()).1.is_some(), "the reset changed no row");

    let reset = cli(data.path(), &["reset-secrets", "--yes"]);
    assert_eq!(reset["ok"], true, "the twin: the binary with fbtest resets: {reset}");
    assert!(sealed_row(data.path()).1.is_none(), "the twin cleared the value");
    let rotated = cli(data.path(), &["rotate-master-key"]);
    assert_eq!(rotated["ok"], true, "the twin: the binary with fbtest rotates: {rotated}");
}

/// The key files of `data` (each name that starts with `secret.key`), by name, with their bytes.
fn key_files(data: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(data)
        .expect("the data directory")
        .map(|entry| entry.expect("an entry"))
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.starts_with("secret.key").then(|| (name, std::fs::read(entry.path()).expect("a key file")))
        })
        .collect();
    files.sort();
    files
}

/// R11 (fix round 1 of Task 3): a direct command that the package check refuses changes nothing on disk: a stale
/// temporary key file (`secret.key.new-<x>`) and the key file stay, with the same names and bytes. The twins: the binary
/// with `fbtest` runs the rotation, which removes the stale file; and it runs the reset (final wave of mail-1b, item
/// T3), which removes a new stale file and writes a new key file.
#[test]
fn a_refused_direct_command_changes_no_key_file() {
    let (app, data) = (fbtest_app(), ferrobase_testlog::private_tempdir());
    drop(start(app.path(), data.path()));
    let stale = data.path().join("secret.key.new-stale");
    std::fs::write(&stale, [5_u8; 32]).expect("a stale key file");
    std::fs::set_permissions(&stale, std::fs::Permissions::from_mode(0o600)).expect("mode 0600");
    let before = key_files(data.path());
    assert_eq!(before.len(), 2, "the positive control: the key file and the stale file");
    let rotated = cli_with(data.path(), &["rotate-master-key"], WITHOUT_FBTEST);
    assert_eq!(rotated["error"]["code"], "package_unavailable", "{rotated}");
    assert!(key_files(data.path()) == before, "a refused rotation changes no key file");
    let reset = cli_with(data.path(), &["reset-secrets", "--yes"], WITHOUT_FBTEST);
    assert_eq!(reset["error"]["code"], "package_unavailable", "{reset}");
    assert!(key_files(data.path()) == before, "a refused reset changes no key file");

    let rotated = cli(data.path(), &["rotate-master-key"]);
    assert_eq!(rotated["ok"], true, "the twin: the binary with fbtest rotates: {rotated}");
    assert!(!stale.exists(), "the twin removes the stale key file");

    // A key that does not fit (the key is lost), so that the reset runs.
    write_key(data.path(), 7);
    std::fs::write(&stale, [6_u8; 32]).expect("a stale key file");
    std::fs::set_permissions(&stale, std::fs::Permissions::from_mode(0o600)).expect("mode 0600");
    let before = key_files(data.path());
    assert_eq!(before.len(), 2, "the positive control of the reset: the key file and the stale file");
    let reset = cli(data.path(), &["reset-secrets", "--yes"]);
    assert_eq!(reset["ok"], true, "the twin: the binary with fbtest resets: {reset}");
    assert!(!stale.exists(), "the reset twin removes the stale key file");
    let after = key_files(data.path());
    assert_eq!(after.len(), 1, "the reset twin leaves one key file");
    assert!(after[0].0 == before[0].0 && after[0].1 != before[0].1, "the reset twin writes a new key file");
}

/// A connection to the database of `data` with write access, while no server runs.
fn database(data: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        .expect("the database")
}

/// The value of the row `s1` of `_fbtest_sealed`, with its aad.
fn sealed_row(data: &Path) -> (Vec<u8>, Option<Vec<u8>>) {
    database(data)
        .query_row("SELECT aad, value FROM _fbtest_sealed WHERE id = 's1'", [], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("the row s1")
}

/// The master key of the key file of `data`.
fn key_of(data: &Path) -> MasterKey {
    MasterKey::load(data, &EnvValues::default(), &[]).expect("the key file").0
}

/// W1, the binary: a rotation through the socket of a running server, then one with no server (the direct path),
/// each seals the value again.
#[test]
fn a_cli_rotation_seals_package_values_again() {
    let (app, data) = (fbtest_app(), ferrobase_testlog::private_tempdir());
    drop(start(app.path(), data.path()));
    let first = key_of(data.path());
    let sealed = first.package_wrap("fbtest", "sealed").expect("the sub-key").seal(PACKAGE_TABLE, b"aad-1", PLAIN).expect("a seal");
    database(data.path())
        .execute("INSERT INTO _fbtest_sealed (id, aad, value) VALUES ('s1', x'6161642d31', ?1)", [sealed])
        .expect("the row");
    let server = start(app.path(), data.path());
    let rotated = cli(data.path(), &["rotate-master-key"]);
    assert_eq!(rotated["ok"], true, "{rotated}");
    drop(server);
    let second = key_of(data.path());
    let (aad, value) = sealed_row(data.path());
    let value = value.expect("a value");
    assert!(opens(&second, &aad, &value), "the server sealed the value again");
    assert!(!opens(&first, &aad, &value), "the old key does not open it");
    let rotated = cli(data.path(), &["rotate-master-key"]);
    assert_eq!(rotated["ok"], true, "{rotated}");
    let third = key_of(data.path());
    let (aad, value) = sealed_row(data.path());
    let value = value.expect("a value");
    assert!(opens(&third, &aad, &value), "the direct path sealed the value again");
    assert!(!opens(&second, &aad, &value), "the key of before does not open it");
}

/// The statements that empty each core table of keyed rows, so that only the package row binds the key.
const NO_CORE_KEYED_ROWS: &str = "DELETE FROM _signing_keys; DELETE FROM _totp; DELETE FROM _oauth_providers; \
     DELETE FROM _oauth_flows; DELETE FROM _pending; DELETE FROM _otp; DELETE FROM _secrets; DELETE FROM _tls_certs; \
     DELETE FROM _acme_accounts;";

/// W3 `reset_clears_package_values`: `secrets.reset` sets `value` to NULL in `_fbtest_sealed`.
#[test]
fn reset_clears_package_values() {
    let (app, data) = (fbtest_app(), ferrobase_testlog::private_tempdir());
    drop(start(app.path(), data.path()));
    database(data.path()).execute_batch("INSERT INTO _fbtest_sealed (id, aad, value) VALUES ('s1', x'01', x'02')").expect("the row");
    assert!(sealed_row(data.path()).1.is_some(), "the positive control: the row has a value");
    // A key that does not fit the database: the key is lost, so the reset runs.
    let key_file = data.path().join("secret.key");
    std::fs::write(&key_file, [7_u8; 32]).expect("the key file");
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).expect("mode 0600");
    let reset = cli(data.path(), &["reset-secrets", "--yes"]);
    assert_eq!(reset["ok"], true, "{reset}");
    assert!(sealed_row(data.path()).1.is_none(), "the reset cleared the value");
}

/// W4 `a_sealed_value_needs_the_key_file` (fact B6): with a sealed value and no `secret.key`, a start stops with the
/// message of the keyed rows and makes no key; with no sealed value the start makes a key (the twin).
#[test]
fn a_sealed_value_needs_the_key_file() {
    let (app, data) = (fbtest_app(), ferrobase_testlog::private_tempdir());
    drop(start(app.path(), data.path()));
    database(data.path())
        .execute_batch(NO_CORE_KEYED_ROWS)
        .and_then(|()| database(data.path()).execute_batch("INSERT INTO _fbtest_sealed (id, aad, value) VALUES ('s1', x'01', x'02')"))
        .expect("only the package row");
    let key_file = data.path().join("secret.key");
    std::fs::remove_file(&key_file).expect("remove the key file");
    let output = exit_output(&mut serve(app.path(), data.path()));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "the start stops");
    assert!(stderr.contains("is missing") && stderr.contains("reset-secrets"), "the message of the keyed rows: {stderr}");
    assert!(!key_file.exists(), "no key file was made");
    // The key check of the lost key goes too: with no keyed row, the database is not bound to a key.
    database(data.path())
        .execute_batch("UPDATE _fbtest_sealed SET value = NULL; DELETE FROM _meta WHERE key = 'auth_key_check';")
        .expect("no sealed value");
    drop(start(app.path(), data.path()));
    assert!(key_file.exists(), "the twin: with no sealed value the start makes a key");
}

/// `ferrobase-test serve` of [`fbtest_app`] with the token of `fbtest`, so that the package is active and its routes serve.
fn start_active(app: &Path, data: &Path) -> Server {
    start_command(serve(app, data).env("FERROBASE_PKG_FBTEST_TOKEN", "t1"))
}

/// The status and the JSON body (`null` for no body) of `POST <path>` with `body`.
fn post(server: &Server, path: &str, body: &Value) -> (u16, Value) {
    let response = match ureq::post(&format!("{}{path}", server.url)).set("Content-Type", "application/json").send_string(&body.to_string())
    {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("the request did not reach the server: {error}"),
    };
    let status = response.status();
    let text = response.into_string().expect("the body");
    (status, if text.is_empty() { Value::Null } else { serde_json::from_str(&text).expect("a JSON body") })
}

fn b64(bytes: &[u8]) -> String {
    BASE64URL_NOPAD.encode(bytes)
}

/// The MAC of `value` under `label`, from the route `keys/sign`.
fn sign(server: &Server, label: &str, value: &[u8]) -> Vec<u8> {
    let (status, body) = post(server, "/api/fbtest/keys/sign", &json!({ "label": label, "value": b64(value) }));
    assert_eq!(status, 200, "the sign route answers 200");
    BASE64URL_NOPAD.decode(body["mac"].as_str().expect("a mac").as_bytes()).expect("base64url")
}

/// The answer `valid` of the route `keys/verify`.
fn verify(server: &Server, label: &str, value: &[u8], mac: &[u8]) -> bool {
    let (status, body) = post(server, "/api/fbtest/keys/verify", &json!({ "label": label, "value": b64(value), "mac": b64(mac) }));
    assert_eq!(status, 200, "the verify route answers 200");
    body["valid"].as_bool().expect("a bool")
}

/// M1 `sign_and_verify`: the MAC of `token-1` verifies for the same bytes, and not for `token-2`, for a MAC with one
/// changed byte, or for its first 31 bytes.
#[test]
fn sign_and_verify() {
    let (app, data) = (fbtest_app(), ferrobase_testlog::private_tempdir());
    let server = start_active(app.path(), data.path());
    let mac = sign(&server, "a", b"token-1");
    assert_eq!(mac.len(), 32, "a MAC has 32 bytes");
    assert!(verify(&server, "a", b"token-1", &mac), "the same bytes verify");
    assert!(!verify(&server, "a", b"token-2", &mac), "other bytes do not verify");
    for index in [0, 17, 31] {
        let mut changed = mac.clone();
        changed[index] ^= 1;
        assert!(!verify(&server, "a", b"token-1", &changed), "a MAC with one changed byte ({index}) does not verify");
    }
    assert!(!verify(&server, "a", b"token-1", &mac[..31]), "a MAC of 31 bytes does not verify");
}

/// M2 `labels_separate_macs`: a MAC of label `a` does not verify under label `b`. The twin is M1 (label `a` verifies).
#[test]
fn labels_separate_macs() {
    let (app, data) = (fbtest_app(), ferrobase_testlog::private_tempdir());
    let server = start_active(app.path(), data.path());
    let mac = sign(&server, "a", b"token-1");
    assert!(verify(&server, "a", b"token-1", &mac), "the positive control: label a verifies");
    assert!(!verify(&server, "b", b"token-1", &mac), "the MAC of label a does not verify under label b");
    assert!(sign(&server, "b", b"token-1") != mac, "the two labels give two MACs");
}

/// M3 `the_route_seals_a_row_that_rotates`: the route `keys/store` seals a row through `cx.seal()`; W1's rotation (the
/// CLI through the socket of the server) seals it again, and the route `keys/open` opens it with the new key.
#[test]
fn the_route_seals_a_row_that_rotates() {
    let (app, data) = (fbtest_app(), ferrobase_testlog::private_tempdir());
    let server = start_active(app.path(), data.path());
    let stored = post(&server, "/api/fbtest/keys/store", &json!({ "id": "s1", "aad": b64(b"aad-1"), "value": b64(PLAIN) }));
    assert_eq!(stored.0, 204, "the route stores the row");
    let first = key_of(data.path());
    let (aad, value) = sealed_row(data.path());
    assert!(aad == b"aad-1", "the row has its aad");
    assert!(opens(&first, &aad, &value.expect("a value")), "the route sealed the row with the package key");
    let rotated = cli(data.path(), &["rotate-master-key"]);
    assert_eq!(rotated["ok"], true, "{rotated}");
    let second = key_of(data.path());
    let (aad, value) = sealed_row(data.path());
    let value = value.expect("a value");
    assert!(opens(&second, &aad, &value), "the rotation sealed the row again");
    assert!(!opens(&first, &aad, &value), "the old key does not open it");
    let (status, body) = post(&server, "/api/fbtest/keys/open", &json!({ "label": "sealed", "aad": b64(&aad), "sealed": b64(&value) }));
    assert_eq!(status, 200, "cx.seal() opens the row after the rotation");
    assert!(body["value"].as_str() == Some(b64(PLAIN).as_str()), "the plain value comes back");
}

/// The ids of the rows of `_fbtest_sealed` in the database of `data`.
fn sealed_ids(data: &Path) -> Vec<String> {
    database(data)
        .prepare("SELECT id FROM _fbtest_sealed ORDER BY id")
        .and_then(|mut statement| statement.query_map([], |row| row.get(0))?.collect())
        .expect("the ids")
}

/// R1 (ruling R10): a value that was sealed before a rotation (a client's copy of the row `s1`), and that `keys/store`
/// writes after the rotation committed, is refused (`open_failed`), and no row is stored. The twin: the value of the row
/// after the rotation is stored (opened and sealed again in the write) and opens with the key.
#[test]
fn a_seal_from_before_a_rotation_is_not_stored() {
    let (app, data) = (fbtest_app(), ferrobase_testlog::private_tempdir());
    let server = start_active(app.path(), data.path());
    let stored = post(&server, "/api/fbtest/keys/store", &json!({ "id": "s1", "aad": b64(b"aad-1"), "value": b64(PLAIN) }));
    assert_eq!(stored.0, 204, "the route stores the row s1");
    let early = sealed_row(data.path()).1.expect("a value");
    let rotated = cli(data.path(), &["rotate-master-key"]);
    assert_eq!(rotated["ok"], true, "{rotated}");
    let (status, body) = post(&server, "/api/fbtest/keys/store", &json!({ "id": "s2", "aad": b64(b"aad-1"), "sealed": b64(&early) }));
    assert_eq!((status, body["error"]["code"].as_str()), (400, Some("open_failed")), "a seal of the old key is refused");
    assert_eq!(sealed_ids(data.path()), ["s1"], "no stale row is stored");

    let now = sealed_row(data.path()).1.expect("a value");
    let (status, _) = post(&server, "/api/fbtest/keys/store", &json!({ "id": "s2", "aad": b64(b"aad-1"), "sealed": b64(&now) }));
    assert_eq!(status, 204, "the twin: a value of the current key is stored");
    assert_eq!(sealed_ids(data.path()), ["s1", "s2"], "the twin row is stored");
    let value: Vec<u8> =
        database(data.path()).query_row("SELECT value FROM _fbtest_sealed WHERE id = 's2'", [], |row| row.get(0)).expect("the row s2");
    assert!(opens(&key_of(data.path()), b"aad-1", &value), "the twin row opens with the key");
}

/// R2 (ruling R10): `PackageSeal::write` reads the key in its transaction and checks it against the key check of the
/// database. A key that was swapped in and never committed (as after a rotation whose commit failed) is refused, and
/// nothing is stored. The twin: with the key of the database the write stores a row that opens with it.
#[tokio::test]
async fn a_key_that_does_not_fit_the_database_seals_nothing() {
    let auth = sealed_server(wrapped_of(&DECL)).await;
    let package = PackageName::parse("fbtest").expect("a name");
    let scope = PackageScope {
        package: package.clone(),
        private_tables: ["_fbtest_sealed".to_owned()].into(),
        access: Arc::new(PackageAccess::new(Default::default())),
    };
    let seal = PackageSeal::new(package, auth.auth().clone(), auth.database().clone(), scope);
    let store = |id: &'static str| {
        seal.write(move |tx, keys| {
            let sealed = keys.seal("sealed", b"aad-1", PLAIN).map_err(|error| WriteError::Storage(error.to_string()))?;
            tx.execute(
                "INSERT INTO _fbtest_sealed (id, aad, value) VALUES (?1, ?2, ?3)",
                rusqlite::params![id, b"aad-1".as_slice(), sealed],
            )?;
            Ok(())
        })
    };
    store("s1").expect("the twin: the key of the database stores a row");
    let rows_before = rows(&auth);
    assert_eq!(rows_before.len(), 1);
    assert!(opens(&auth.auth().master(), b"aad-1", rows_before[0].2.as_deref().expect("a value")), "the twin row opens with the key");

    auth.auth().swap_master_key(other_key(9));
    let refused = store("s2");
    assert!(matches!(&refused, Err(SealWriteError::Key(PackageKeyError::OtherKey))), "a key that does not fit is refused");
    assert!(rows(&auth) == rows_before, "nothing is stored");
}
