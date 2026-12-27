//! The writer and the disk (spec section 8.10): the setting of the writer connection, the mark of an open
//! database, a new database id after a stop that was not clean, and `Database::close`.
use std::path::Path;

use ferrobase_data::{
    Authority, CollectionName, DEFAULT_WAL_CEILING, Database, Durability, Op, Options, PackageName, Row, RowId, Schema, Value, WriteError,
    test_id,
};
use rusqlite::OptionalExtension;

use crate::events;
use crate::support;

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

/// A `Database` on `dir` with the schema of the test; its tables are made at the first open.
fn open(dir: &Path, options: Options) -> Database {
    let db = Database::open(dir, schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| -> rusqlite::Result<()> {
        let made: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'notes_notes')", [], |r| r.get(0))?;
        if made { Ok(()) } else { conn.execute_batch(&ddl) }
    })
    .unwrap()
    .unwrap();
    db
}

fn off() -> Options {
    Options { durability: Durability::Off, ..Options::default() }
}

/// Whether `_meta` has the row `open`, read with a plain connection on the file.
fn open_mark(dir: &Path) -> bool {
    let conn = ferrobase_data::connection::open(dir.join("data.sqlite")).unwrap();
    conn.query_row("SELECT 1 FROM _meta WHERE key = 'open'", [], |_| Ok(())).optional().unwrap().is_some()
}

fn unclean_stops_from(old_id: u64) -> Vec<events::Logged> {
    events::with_field("old_id", &old_id.to_string())
        .into_iter()
        .filter(|e| e.fields.get("event").is_some_and(|v| v == "unclean_stop"))
        .collect()
}

#[test]
fn the_writer_runs_with_normal_and_no_automatic_checkpoint() {
    let pragma = |options: Options, name: &'static str| {
        let dir = ferrobase_testlog::private_tempdir();
        let db = open(dir.path(), options);
        let sql = match name {
            "synchronous" => "PRAGMA synchronous",
            "wal_autocheckpoint" => "PRAGMA wal_autocheckpoint",
            "journal_size_limit" => "PRAGMA journal_size_limit",
            other => panic!("no pragma statement for {other}"),
        };
        db.with_writer(move |conn| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap()).unwrap()
    };
    // 1 is NORMAL, 0 is OFF.
    assert_eq!(pragma(Options::default(), "synchronous"), 1);
    // The checkpoint task of the database checkpoints, not the writer's commits (plan 2d-3 ruling 30).
    assert_eq!(pragma(Options::default(), "wal_autocheckpoint"), 0);
    assert_eq!(pragma(Options::default(), "journal_size_limit"), i64::try_from(DEFAULT_WAL_CEILING).unwrap());
    assert_eq!(pragma(off(), "synchronous"), 0);
}

#[test]
fn a_database_that_was_closed_in_order_keeps_its_id() {
    events::start();
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path(), off());
    let a = db.database_id().unwrap();
    let marked =
        db.with_writer(|conn| conn.query_row("SELECT 1 FROM _meta WHERE key = 'open'", [], |_| Ok(())).optional().unwrap()).unwrap();
    assert!(marked.is_some(), "an open database has the row `open`");
    drop(db);
    assert!(!open_mark(dir.path()), "an orderly stop removes the row `open`");
    let db = open(dir.path(), off());
    assert_eq!(db.database_id().unwrap(), a);
    assert!(unclean_stops_from(a).is_empty(), "no unclean_stop: {:?}", unclean_stops_from(a));
}

#[test]
fn a_database_that_was_not_closed_in_order_gets_a_new_id_at_the_next_open() {
    events::start();
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path(), off());
    let a = db.database_id().unwrap();
    db.stop_unclean_for_tests();
    assert!(open_mark(dir.path()), "a stop that was not clean leaves the row `open`");
    let db = open(dir.path(), off());
    let b = db.database_id().unwrap();
    assert_ne!(b, a, "a new id after a stop that was not clean");
    let logged = unclean_stops_from(a);
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0].level, tracing::Level::WARN);
    assert_eq!(logged[0].fields.get("new_id"), Some(&b.to_string()));
    drop(db);
    let db = open(dir.path(), off());
    assert_eq!(db.database_id().unwrap(), b, "an orderly stop keeps the new id");
}

#[test]
fn a_commit_survives_a_stop_of_the_process_that_was_not_clean() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path(), Options::default());
    let id = test_id("n1");
    let row: Row = [("id".to_string(), Value::Text(id.clone())), ("title".to_string(), Value::Text("Milk".into()))].into_iter().collect();
    db.write_as(&Authority::Full, vec![Op::Insert { collection: notes(), row }]).unwrap();
    db.stop_unclean_for_tests();
    let db = open(dir.path(), Options::default());
    let found = db.get_record(&Authority::Full, &notes(), &RowId::from(id.as_str())).unwrap().expect("the row of the commit");
    assert_eq!(found.get("title"), Some(&Value::Text("Milk".into())));
}

#[test]
fn close_ends_the_writer_and_a_later_write_fails() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path(), off());
    db.close().unwrap();
    let row: Row =
        [("id".to_string(), Value::Text(test_id("n1"))), ("title".to_string(), Value::Text("Milk".into()))].into_iter().collect();
    let error = db.write_as(&Authority::Full, vec![Op::Insert { collection: notes(), row }]).unwrap_err();
    // `server_busy`: the client sends it again after the restart (part 1 fixes, M4).
    assert!(matches!(error, WriteError::Busy), "{error:?}");
    assert!(!open_mark(dir.path()), "close removes the row `open`");
}
