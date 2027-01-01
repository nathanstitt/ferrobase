//! The memory bar of a set-null: the delete of a row that 200 rows of 100 KiB point to adds at most three times the
//! stored bytes of those rows to the peak heap. The change capture holds each row about one time (its images share
//! their equal values), and the commit holds the row before and the row after.
//!
//! This file is its own test binary: it holds the counting global allocator, as `tests/reassign_memory.rs` (ruling R4),
//! and the binary has one test only. The allocator counts Rust heap only: SQLite's own `malloc` is not in it.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
#[path = "support/mod.rs"]
mod support;

use ferrobase_data::{Authority, CollectionName, Database, Durability, Op, Options, PackageName, Row, Schema, Value, test_id};
use peak_alloc::PeakAlloc;

#[global_allocator]
static HEAP: PeakAlloc = PeakAlloc;

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "folders": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "links": {
            "fields": {
                "folder": { "type": "relation", "target": "folders", "required": false, "onDelete": "setNull" },
                "body": { "type": "text", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The rows that point to the folder.
const ROWS: usize = 200;

/// The length of the `body` of each row.
const BODY_BYTES: usize = 100 * 1024;

/// The most heap that the delete may add: three times the stored bytes of the rows.
const MAX_ADDED: usize = 3 * ROWS * BODY_BYTES;

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{collection}")).unwrap()
}

#[test]
fn a_set_null_of_wide_rows_adds_at_most_three_times_their_bytes() {
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    // No client follows the collection: each commit is dropped at once.
    let options = Options { on_commit: Box::new(|_| {}), durability: Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema.clone(), options).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();

    let folder: Row = [("id".to_string(), Value::Text(test_id("f1")))].into();
    db.write_as(&Authority::Full, vec![Op::Insert { collection: name("folders"), row: folder }]).unwrap();
    for index in 0..ROWS {
        let row: Row = [
            ("id".to_string(), Value::Text(test_id(&format!("l{index}")))),
            ("folder".to_string(), Value::Text(test_id("f1"))),
            ("body".to_string(), Value::Text("x".repeat(BODY_BYTES))),
        ]
        .into();
        db.write_as(&Authority::Full, vec![Op::Insert { collection: name("links"), row }]).unwrap();
    }

    HEAP.reset_peak_usage();
    let base = HEAP.current_usage();
    db.write_as(&Authority::Full, vec![Op::Delete { collection: name("folders"), id: test_id("f1").into() }]).unwrap();
    // A second write: the writer thread has dropped the commit of the delete before it answers this one.
    let spare: Row = [("id".to_string(), Value::Text(test_id("f2")))].into();
    db.write_as(&Authority::Full, vec![Op::Insert { collection: name("folders"), row: spare }]).unwrap();
    let added = HEAP.peak_usage().saturating_sub(base);
    eprintln!("the set-null of {} stored bytes added {added} bytes of heap", ROWS * BODY_BYTES);

    let last = db.get_record(&Authority::Full, &name("links"), &test_id(&format!("l{}", ROWS - 1)).into()).unwrap().unwrap();
    assert_eq!((&last["folder"], &last["_version"]), (&Value::Null, &Value::Int(2)));
    assert!(added < MAX_ADDED, "the set-null added {added} bytes of heap, more than {MAX_ADDED}");
}
