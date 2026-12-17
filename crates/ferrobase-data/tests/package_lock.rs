//! The lockfile table of npm packages (plan 4g, Task 6): `replace_lock_on` makes the table hold exactly the rows it is
//! given, the edge text is kept byte for byte, `resolved` is never printed, and raw SQL cannot reach the table.
mod support;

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
    let dir = tempfile::tempdir().unwrap();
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
    }
}

fn replace(fx: &Fx, rows: Vec<LockRow>) -> LockChange {
    fx.db.with_writer(move |conn| replace_lock_on(conn, &rows)).unwrap().unwrap()
}

fn read(fx: &Fx) -> Vec<LockRow> {
    fx.db.lock_rows().unwrap()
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
