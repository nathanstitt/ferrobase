//! The lockfile table of npm packages (plan 4g, Task 6): `replace_lock_on` makes the table hold exactly the rows it is
//! given, the edge text is kept byte for byte, `resolved` is never printed, and raw SQL cannot reach the table.
use crate::support;

use std::sync::Arc;

use ferrobase_data::package_lock::{LockChange, LockRow, lock_rows_on, replace_lock_on};
use ferrobase_data::{Database, Options, Origin, PackageName, Schema, TestClock};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const NOW: i64 = 1_796_860_800_000;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

struct Fx {
    db: Arc<Database>,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { clock: Arc::new(TestClock::at(NOW)), durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db: Arc::new(db), _dir: dir }
}

fn origin() -> Origin {
    Origin { request_id: "lock-test".into(), caller: None, depth: 0, chain: Vec::new(), mark: None }
}

fn row(name: &str, version: &str, peers: &str) -> LockRow {
    LockRow {
        name: name.into(),
        version: version.into(),
        integrity: format!("sha512-{name}-{version}"),
        resolved: format!("https://r.test/{name}-{version}.tgz"),
        package: None,
        dependencies: "{}".into(),
        peers: peers.into(),
        optional: false,
        os: Vec::new(),
        cpu: Vec::new(),
        libc: Vec::new(),
    }
}

fn replace(fx: &Fx, rows: Vec<LockRow>) -> LockChange {
    fx.db
        .with_writer(move |conn| {
            let tx = conn.transaction()?;
            let change = replace_lock_on(&tx, &rows)?;
            tx.commit()?;
            Ok::<_, rusqlite::Error>(change)
        })
        .unwrap()
        .unwrap()
}

/// What `replace_lock_on` says about `rows` on a transaction that the test then drops (a rollback): the error code, or
/// `None` for a success.
fn failed_code(fx: &Fx, rows: Vec<LockRow>) -> Option<rusqlite::ErrorCode> {
    fx.db
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            match replace_lock_on(&tx, &rows) {
                Err(rusqlite::Error::SqliteFailure(error, _)) => Some(error.code),
                Err(other) => panic!("{other}"),
                Ok(_) => None,
            }
        })
        .unwrap()
}

fn read(fx: &Fx) -> Vec<LockRow> {
    fx.db.lock_rows().unwrap()
}

/// The write needs an open transaction (the migration transaction of an operation is `BEGIN IMMEDIATE` on the
/// connection): with none, it is refused and writes nothing; inside `BEGIN IMMEDIATE` it passes.
#[test]
fn a_write_needs_an_open_transaction_on_the_connection() {
    let fx = open();
    let rows = vec![row("debug", "4.0.0", "{}")];
    let refused = fx.db.with_writer({
        let rows = rows.clone();
        move |conn| replace_lock_on(conn, &rows).map(drop)
    });
    assert!(matches!(refused.unwrap(), Err(rusqlite::Error::SqliteFailure(error, _)) if error.code == rusqlite::ErrorCode::ApiMisuse));
    assert!(read(&fx).is_empty(), "a refused write leaves no row");
    let written = fx
        .db
        .with_writer(move |conn| {
            conn.execute_batch("BEGIN IMMEDIATE")?;
            let change = replace_lock_on(conn, &rows)?;
            conn.execute_batch("COMMIT")?;
            Ok::<_, rusqlite::Error>(change)
        })
        .unwrap()
        .unwrap();
    assert_eq!(written.added, [pair("debug", "4.0.0")]);
    assert_eq!(read(&fx).len(), 1);
}

fn pair(name: &str, version: &str) -> (String, String) {
    (name.to_string(), version.to_string())
}

const ALIAS: &str = r#"{"string-width":{"range":"^5.1.2","to":"5.1.2"},"string-width-cjs":{"range":"npm:string-width@^4","name":"string-width","to":"4.2.3"}}"#;

/// LK5: the edge text, an alias edge included, comes back byte for byte; the same rows again change nothing; a changed
/// `to` is an update.
#[test]
fn an_alias_edge_is_kept_byte_for_byte() {
    let fx = open();
    let mut cliui = row("@isaacs/cliui", "8.0.2", "{}");
    cliui.dependencies = ALIAS.into();
    let rows = vec![cliui.clone(), row("string-width", "4.2.3", "{}"), row("string-width", "5.1.2", "{}")];
    replace(&fx, rows.clone());
    assert_eq!(read(&fx), rows);
    assert_eq!(read(&fx)[0].dependencies, ALIAS);

    assert_eq!(replace(&fx, rows.clone()), LockChange::default());

    let mut changed = rows;
    changed[0].dependencies = ALIAS.replace("\"to\":\"4.2.3\"", "\"to\":\"4.2.4\"");
    assert_ne!(changed[0].dependencies, ALIAS);
    assert_eq!(replace(&fx, changed.clone()), LockChange::default(), "an update is neither added nor removed");
    assert_eq!(read(&fx), changed);
}

/// LK6: the platform lists of a row (`os`, `cpu`, `libc`) come back as stored, empty lists too; a changed list is an
/// update.
#[test]
fn the_platform_lists_are_kept() {
    let fx = open();
    let mut darwin = row("@esb/darwin", "1.0.0", "{}");
    darwin.os = vec!["darwin".into()];
    darwin.cpu = vec!["arm64".into(), "!ia32".into()];
    darwin.libc = vec!["glibc".into()];
    let rows = vec![darwin.clone(), row("esb", "1.0.0", "{}")];
    replace(&fx, rows.clone());
    assert_eq!(read(&fx), rows);

    let mut changed = rows;
    changed[0].os = vec!["darwin".into(), "linux".into()];
    assert_eq!(replace(&fx, changed.clone()), LockChange::default(), "an update is neither added nor removed");
    assert_eq!(read(&fx), changed);
}

/// LK1: the table holds exactly the given rows.
#[test]
fn replace_gives_the_set() {
    let fx = open();
    let (a, b, c) = (row("a", "1.0.0", "{}"), row("b", "1.0.0", "{}"), row("c", "2.0.0", "{}"));
    replace(&fx, vec![a, b.clone()]);
    let mut b2 = b;
    b2.peers = r#"{"react":{"range":"^18","to":"18.2.0"}}"#.into();
    let change = replace(&fx, vec![c.clone(), b2.clone()]);
    assert_eq!(read(&fx), vec![b2, c]);
    assert_eq!(change, LockChange { added: vec![pair("c", "2.0.0")], removed: vec![pair("a", "1.0.0")] });

    let change = replace(&fx, Vec::new());
    assert!(read(&fx).is_empty());
    assert_eq!(change.removed, vec![pair("b", "1.0.0"), pair("c", "2.0.0")]);
    assert!(change.added.is_empty());
}

/// Two rows for one `(name, version)` are refused, and the lock stays as it was; the twin with distinct versions passes.
#[test]
fn a_duplicate_key_is_refused() {
    let fx = open();
    let before = vec![row("a", "1.0.0", "{}")];
    replace(&fx, before.clone());
    let mut other = row("b", "1.0.0", "{}");
    let mut twin = other.clone();
    twin.integrity = "sha512-other".into();
    assert_eq!(failed_code(&fx, vec![other.clone(), twin.clone()]), Some(rusqlite::ErrorCode::ConstraintViolation));
    assert_eq!(read(&fx), before, "nothing was written");

    other.version = "1.0.1".into();
    assert_eq!(failed_code(&fx, vec![other, twin]), None, "distinct versions are no duplicates");
}

/// A transaction that is not committed leaves the previous lock: a failure after a write undoes it.
#[test]
fn a_failed_replace_leaves_the_previous_lock() {
    let fx = open();
    let before = vec![row("a", "1.0.0", "{}"), row("b", "1.0.0", "{}")];
    replace(&fx, before.clone());
    let next = vec![row("c", "1.0.0", "{}")];
    let dup = vec![row("d", "1.0.0", "{}"), row("d", "1.0.0", "{}")];
    let refused = fx
        .db
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            replace_lock_on(&tx, &next).unwrap();
            // The error ends the operation: the transaction drops with no commit.
            replace_lock_on(&tx, &dup).is_err()
        })
        .unwrap();
    assert!(refused);
    assert_eq!(read(&fx), before);
}

/// LK2: raw SQL of a package cannot touch the table; the same statement on its own collection runs.
#[test]
fn the_lock_is_closed_to_server_code() {
    let fx = open();
    replace(&fx, vec![row("a", "1.0.0", "{}")]);
    let statements = [
        "SELECT * FROM _package_lock",
        "SELECT count(*) FROM main._package_lock",
        "SELECT * FROM \"_PACKAGE_LOCK\"",
        "UPDATE _package_lock SET resolved = 'x'",
        "DELETE FROM _package_lock",
        "DROP TABLE _package_lock",
    ];
    for text in statements {
        let error = fx.db.sql(origin(), text, &[]).unwrap_err();
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
    }
    assert!(fx.db.sql(origin(), "SELECT count(*) FROM demo_notes", &[]).is_ok(), "the twin reads its own collection");
    assert_eq!(read(&fx).len(), 1, "nothing changed");
}

/// LK3: a new database has the table, empty.
#[test]
fn a_new_database_has_the_table() {
    let fx = open();
    assert_eq!(read(&fx), Vec::<LockRow>::new());
    assert!(fx.db.reader_read(lock_rows_on).unwrap().is_empty());
}

/// LK4: `Debug` does not print the URL.
#[test]
fn resolved_is_not_printed() {
    let mut locked = row("a", "1.0.0", "{}");
    locked.resolved = "https://r.test/x.tgz?sig=secret".into();
    let text = format!("{locked:?}");
    assert!(!text.contains("secret"), "{text}");
    assert!(text.contains("resolved: <url>"), "{text}");
}
