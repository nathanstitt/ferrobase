//! The cap on the change bytes of one transaction (`Options::max_change_bytes`, `writes.maxChangeBytes`): the stored
//! bytes of the old and new values of each row change count, the changes of foreign-key actions and of raw SQL
//! included. A transaction over the cap rolls back with `write_too_large`.
use crate::scripted::{self, Scripted, record_of};
use crate::support;
use crate::timer::TestTimer;

use std::sync::{Arc, Mutex};

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, HookReply, HookTable, Op, Operation, Options, Origin, PackageName, Row, Schema,
    SqlValue, TxReply, TxRequest, Value,
};

/// The cap of each test: 2 MiB.
const CAP: u64 = 2 * 1024 * 1024;

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "folders": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "items": {
            "fields": {
                "folder": { "type": "relation", "target": "folders", "required": true, "onDelete": "cascade" },
                "body": { "type": "text", "required": false }
            },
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

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{collection}")).unwrap()
}

fn id(short: &str) -> String {
    ferrobase_data::test_id(short)
}

fn folder(short: &str) -> Op {
    let row: Row = [("id".to_string(), Value::Text(id(short)))].into();
    Op::Insert { collection: name("folders"), row }
}

fn item(short: &str, bytes: usize) -> Op {
    let row: Row = [
        ("id".to_string(), Value::Text(id(short))),
        ("folder".to_string(), Value::Text(id("f1"))),
        ("body".to_string(), Value::Text("x".repeat(bytes))),
    ]
    .into();
    Op::Insert { collection: name("items"), row }
}

struct Fx {
    db: Database,
    _dir: tempfile::TempDir,
}

impl Fx {
    /// A database with the cap [`CAP`] and the folder `f1`.
    fn new() -> Fx {
        let dir = ferrobase_testlog::private_tempdir();
        // A held timer: no hook limit comes by real time.
        let options = Options {
            max_change_bytes: CAP,
            durability: Durability::Off,
            hook_timer: Arc::new(TestTimer::default()),
            ..Options::default()
        };
        let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
        let ddl = support::ddl(&schema());
        db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
        db.write_as(&Authority::Full, vec![folder("f1")]).unwrap();
        Fx { db, _dir: dir }
    }

    /// 30 items of 100 KiB in the folder `f1`, each in its own write: 3 MiB, over the cap in one transaction.
    fn filled() -> Fx {
        let fx = Fx::new();
        for index in 0..30 {
            fx.db.write_as(&Authority::Full, vec![item(&format!("i{index}"), 100 * 1024)]).unwrap();
        }
        fx
    }

    fn there(&self, collection: &str, short: &str) -> bool {
        let row = self.db.get_record(&Authority::Full, &name(collection), &id(short).into()).unwrap();
        row.is_some()
    }

    fn all_there(&self) -> bool {
        self.there("folders", "f1") && (0..30).all(|index| self.there("items", &format!("i{index}")))
    }
}

/// The message names the key, the cap and the count.
fn check_message(message: &str) {
    assert!(message.contains("writes.maxChangeBytes") && message.contains("2097152"), "{message}");
    let count = message.split(|c: char| !c.is_ascii_digit()).filter_map(|part| part.parse::<u64>().ok()).any(|number| number > CAP);
    assert!(count, "no count over the cap: {message}");
}

#[test]
fn a_cascade_delete_over_the_cap_rolls_back() {
    let fx = Fx::filled();
    let delete = Op::Delete { collection: name("folders"), id: id("f1").into() };
    let error = fx.db.write_as(&Authority::Full, vec![delete]).expect_err("the cascade is over the cap");
    assert_eq!(error.code(), "write_too_large", "{error}");
    check_message(&error.to_string());
    assert!(fx.all_there(), "the delete rolled back");
    // The count is of one transaction: the next one starts at zero.
    fx.db.write_as(&Authority::Full, vec![item("after", 1024)]).unwrap();
}

#[test]
fn a_raw_sql_delete_over_the_cap_rolls_back() {
    let fx = Fx::filled();
    let origin = Origin::new("raw".into(), None);
    let error =
        fx.db.sql(origin, "DELETE FROM demo_folders WHERE id = ?", &[SqlValue::Text(id("f1"))]).expect_err("the cascade is over the cap");
    assert_eq!(error.code, "write_too_large", "{}", error.message);
    check_message(&error.message);
    assert!(fx.all_there(), "the delete rolled back");
}

#[test]
fn the_statements_of_one_transaction_count_together() {
    let fx = Fx::new();
    let ops = (0..3).map(|index| item(&format!("i{index}"), 800 * 1024)).collect();
    let error = fx.db.write_as(&Authority::Full, ops).expect_err("2.4 MiB of one transaction");
    assert_eq!(error.code(), "write_too_large", "{error}");
    assert!((0..3).all(|index| !fx.there("items", &format!("i{index}"))), "nothing is stored");
}

#[test]
fn a_write_just_under_the_cap_commits() {
    let fx = Fx::new();
    let bytes = usize::try_from(CAP).unwrap() - 4096;
    // Two times: the second write does not add to the count of the first.
    fx.db.write_as(&Authority::Full, vec![item("i1", bytes)]).unwrap();
    fx.db.write_as(&Authority::Full, vec![item("i2", bytes)]).unwrap();
    assert!(fx.there("items", "i1") && fx.there("items", "i2"));
}

#[test]
fn a_set_null_action_over_the_cap_rolls_back() {
    let fx = Fx::new();
    for index in 0..30 {
        let row: Row = [
            ("id".to_string(), Value::Text(id(&format!("l{index}")))),
            ("folder".to_string(), Value::Text(id("f1"))),
            ("body".to_string(), Value::Text("x".repeat(100 * 1024))),
        ]
        .into();
        fx.db.write_as(&Authority::Full, vec![Op::Insert { collection: name("links"), row }]).unwrap();
    }
    let delete = Op::Delete { collection: name("folders"), id: id("f1").into() };
    let error = fx.db.write_as(&Authority::Full, vec![delete]).expect_err("the set-null updates are over the cap");
    assert_eq!(error.code(), "write_too_large", "{error}");
    check_message(&error.to_string());
    assert!(fx.there("folders", "f1"), "the delete rolled back");
    let link = fx.db.get_record(&Authority::Full, &name("links"), &id("l0").into()).unwrap().unwrap();
    assert_eq!(link["folder"], Value::Text(id("f1")), "the set-null rolled back");
}

/// `count` links of 100 KiB that point to the folder `f1`, each in its own write.
fn links(fx: &Fx, count: usize) {
    for index in 0..count {
        let row: Row = [
            ("id".to_string(), Value::Text(id(&format!("l{index}")))),
            ("folder".to_string(), Value::Text(id("f1"))),
            ("body".to_string(), Value::Text("x".repeat(100 * 1024))),
        ]
        .into();
        fx.db.write_as(&Authority::Full, vec![Op::Insert { collection: name("links"), row }]).unwrap();
    }
}

/// Each of the first `count` links has no folder and the version 2.
fn assert_nulled(fx: &Fx, count: usize) {
    for index in 0..count {
        let link = fx.db.get_record(&Authority::Full, &name("links"), &id(&format!("l{index}")).into()).unwrap().unwrap();
        assert_eq!((&link["folder"], &link["_version"]), (&Value::Null, &Value::Int(2)), "link {index}");
    }
}

/// A set-null changes one small value of each row, and raises its version. The wide `body` of a row counts one time
/// (the row before the change), not for each image of the row: 15 rows of 100 KiB are 1.5 MiB, under the cap.
#[test]
fn a_set_null_action_that_changes_small_values_commits() {
    let fx = Fx::new();
    links(&fx, 15);
    let delete = Op::Delete { collection: name("folders"), id: id("f1").into() };
    fx.db.write_as(&Authority::Full, vec![delete]).unwrap();
    assert!(!fx.there("folders", "f1"));
    assert_nulled(&fx, 15);
}

/// A raw statement that changes one small column: the stamp of the commit changes each row again, and the row still
/// counts one time.
#[test]
fn a_raw_update_of_a_small_column_counts_each_row_once() {
    let fx = Fx::new();
    links(&fx, 15);
    fx.db.sql(Origin::new("raw".into(), None), "UPDATE demo_links SET folder = NULL", &[]).unwrap();
    assert_nulled(&fx, 15);
}

/// A hook cannot keep a transaction that a write of the hook put over the cap: the count is of the whole transaction.
#[test]
fn a_nested_write_over_the_cap_that_the_hook_catches_still_fails_the_transaction() {
    let fx = Fx::new();
    let caught: Arc<Mutex<Option<String>>> = Arc::default();
    let slot = caught.clone();
    let hook: scripted::Script = Arc::new(move |call, tx, session, _| {
        let ops = (0..3).map(|index| item(&format!("i{index}"), 800 * 1024)).collect();
        let reply = tx.serve(TxRequest::Write { records: true, authority: Authority::Full, ops }, session);
        let TxReply::Failed(error) = reply else { panic!("{reply:?}") };
        *slot.lock().unwrap() = Some(error.code.to_string());
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let mut table = HookTable::default();
    table.before.insert((name("folders"), Operation::Create), vec![0]);
    let (session, seen) = Scripted::boxed(table, vec![hook]);
    let user = ferrobase_data::test_user(id("alice"), "member");
    let error = fx
        .db
        .write_keyed_with(&Authority::User(user), Origin::new("nested".into(), None), None, vec![folder("f2")], Some(session))
        .expect_err("the nested write is over the cap");
    assert_eq!(seen.count(), 1);
    assert_eq!(caught.lock().unwrap().as_deref(), Some("write_too_large"));
    assert_eq!(error.code(), "write_too_large", "{error}");
    assert!(!fx.there("folders", "f2"), "nothing of the outer write is stored");
    assert!((0..3).all(|index| !fx.there("items", &format!("i{index}"))), "nothing of the nested write is stored");
}
