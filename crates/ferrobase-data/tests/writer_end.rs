//! The end of the writer thread (review M3 and M4, part 1 fixes): a writer that dies is seen by its owner, which then
//! stops the server so that its supervisor starts it again; and a write that reaches a writer that has stopped (an
//! orderly stop on SIGTERM, or a writer that died) is `server_busy`, so that the client sends it again after the
//! restart.
use crate::support;

use std::path::Path;

use ferrobase_data::{Authority, Database, Op, Options, PackageName, Row, Schema, Value, WriterEnd, test_id};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": { "fields": { "title": { "type": "text", "required": true } }, "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} } }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn open(dir: &Path) -> Database {
    let db = Database::open(&dir.join("data"), schema(), Options::default()).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn insert(id: &str) -> Vec<Op> {
    let row: Row = [("id".to_string(), Value::Text(test_id(id))), ("title".to_string(), Value::Text("t".into()))].into();
    vec![Op::Insert { collection: ferrobase_data::CollectionName::parse("demo/notes").unwrap(), row }]
}

/// Mutation: the writer thread records no end after a panic → `wait_for_writer_end` never returns (the test hangs:
/// it runs on a thread that the test waits for with a guard).
#[test]
fn a_writer_that_dies_is_seen_and_each_later_write_is_server_busy() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = std::sync::Arc::new(open(dir.path()));
    db.write_as(&Authority::Full, insert("n1")).unwrap();
    let watcher = db.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    ferrobase_spawn::spawn_thread(move || {
        let _ = sender.send(watcher.wait_for_writer_end());
    });
    db.kill_writer_for_tests();
    let end = receiver.recv_timeout(std::time::Duration::from_secs(60)).expect("the end of the writer is seen in the guard time");
    assert_eq!(end, WriterEnd::Died);
    let refused = db.write_as(&Authority::Full, insert("n2")).unwrap_err();
    assert_eq!(refused.code(), "server_busy", "{refused}");
}

/// Mutation: a write sent after the orderly stop keeps `storage` → the code is `storage`.
#[test]
fn a_write_after_the_orderly_stop_is_server_busy() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    db.close().unwrap();
    assert_eq!(db.wait_for_writer_end(), WriterEnd::Closed);
    let refused = db.write_as(&Authority::Full, insert("n1")).unwrap_err();
    assert_eq!(refused.code(), "server_busy", "{refused}");
}
