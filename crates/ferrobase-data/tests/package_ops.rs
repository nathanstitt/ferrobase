//! The record of package operations (plan 4c, Task 4): one operation at a time, the mark of an operation that a stop
//! left, and the refusal of raw SQL of server code.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use crate::support;

use std::{sync::Arc, time::Duration};

use ferrobase_data::package_ops::OpState;
use ferrobase_data::{Database, Durability, Options, Origin, PackageName, Schema, SqlRow, TestClock};
use serde_json::json;

const NOW: i64 = 1_796_860_800_000;

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

struct Fx {
    db: Database,
    clock: Arc<TestClock>,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
    let clock = Arc::new(TestClock::at(NOW));
    let options = Options { clock: clock.clone(), durability: Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema.clone(), options).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db, clock, _dir: dir }
}

fn origin() -> Origin {
    Origin::new("ops-test".into(), None)
}

fn begin(db: &Database) -> Result<String, ferrobase_data::WriteError> {
    db.op_begin("install", &json!({"changes": []}), "cli")
}

/// P1: one operation is active at a time, `planned` or `running`; a new one starts after the end of the first.
#[test]
fn one_operation_at_a_time() {
    let fx = open();
    let id = begin(&fx.db).unwrap();
    assert!(ferrobase_data::is_ulid(&id), "{id}");
    let row = fx.db.op(&id).unwrap().expect("the row");
    assert_eq!(row.state, OpState::Planned);
    assert_eq!((row.kind.as_str(), row.actor.as_str(), row.started_at), ("install", "cli", NOW));
    assert_eq!(row.plan, json!({"changes": []}));

    assert_eq!(begin(&fx.db).unwrap_err().code(), "operation_running", "a second one while planned");
    fx.db.op_set(&id, OpState::Running, "plan").unwrap();
    assert_eq!(fx.db.op(&id).unwrap().unwrap().step.as_deref(), Some("plan"));
    assert_eq!(begin(&fx.db).unwrap_err().code(), "operation_running", "a second one while running (ruling 39)");
    assert_eq!(fx.db.ops(10).unwrap().len(), 1, "the refused one left no row");

    fx.db.op_backup(&id, &json!({"set": "S1"})).unwrap();
    // M2, M3: an end state goes only through `op_end`, an active one only through `op_set`; each has its own code.
    assert_eq!(fx.db.op_set(&id, OpState::Done, "x").unwrap_err().code(), "operation_bad_state");
    assert_eq!(fx.db.op_end(&id, OpState::Running, None).unwrap_err().code(), "operation_bad_state");
    assert_eq!(fx.db.op(&id).unwrap().unwrap().state, OpState::Running, "the refusals changed nothing");
    assert_eq!(fx.db.op_set("no-such-id", OpState::Running, "x").unwrap_err().code(), "operation_not_active");
    fx.clock.advance(Duration::from_secs(5));
    fx.db.op_end(&id, OpState::Done, None).unwrap();
    let ended = fx.db.op(&id).unwrap().unwrap();
    assert_eq!((ended.state, ended.backup), (OpState::Done, Some(json!({"set": "S1"}))));
    assert_eq!(ended.ended_at, Some(NOW + 5_000), "I1: the end time is the time of the injected clock");
    assert_eq!(fx.db.op_end(&id, OpState::Done, None).unwrap_err().code(), "operation_not_active", "an ended row");
    let next = begin(&fx.db).expect("a new operation after the end");
    assert_ne!(next, id);
    let listed: Vec<String> = fx.db.ops(10).unwrap().into_iter().map(|row| row.id).collect();
    assert_eq!(listed, [next, id], "newest first");
}

/// P2: a start marks the operations that a stop left: before the commit `interrupted` with the step, after it
/// `done_with_errors`; an ended row is not changed.
#[test]
fn a_start_marks_running_rows_interrupted() {
    let fx = open();
    let before = begin(&fx.db).unwrap();
    fx.db.op_set(&before, OpState::Running, "backup").unwrap();
    assert_eq!(fx.db.interrupt_ops().unwrap(), std::slice::from_ref(&before));
    let row = fx.db.op(&before).unwrap().unwrap();
    assert_eq!(row.state, OpState::Interrupted);
    assert_eq!(row.error, Some(json!({"code": "interrupted", "step": "backup"})));
    assert_eq!(row.ended_at, Some(NOW), "I1");

    let after = begin(&fx.db).unwrap();
    fx.db.op_set(&after, OpState::Running, "committed").unwrap();
    assert_eq!(fx.db.interrupt_ops().unwrap(), std::slice::from_ref(&after));
    let row = fx.db.op(&after).unwrap().unwrap();
    assert_eq!(row.state, OpState::DoneWithErrors);
    assert_eq!(row.error.as_ref().and_then(|error| error["code"].as_str()), Some("interrupted_after_commit"));

    // M8: a `planned` row has no step.
    let planned = begin(&fx.db).unwrap();
    assert_eq!(fx.db.interrupt_ops().unwrap(), std::slice::from_ref(&planned));
    let row = fx.db.op(&planned).unwrap().unwrap();
    assert_eq!((row.state, row.error), (OpState::Interrupted, Some(json!({"code": "interrupted", "step": null}))));

    let done = begin(&fx.db).unwrap();
    fx.db.op_end(&done, OpState::Done, None).unwrap();
    let kept = fx.db.op(&done).unwrap().unwrap();
    assert_eq!(fx.db.interrupt_ops().unwrap(), Vec::<String>::new(), "nothing is active");
    assert_eq!(fx.db.op(&done).unwrap().unwrap(), kept, "a done row is not changed");
}

/// The page of operations (G16 Task 5): newest first by id, and `next` leads to the older rows.
#[test]
fn the_op_page_is_newest_first() {
    let fx = open();
    let mut made = Vec::new();
    for _ in 0..3 {
        // One ms between the operations, so that the order of the ids (ULIDs) is the order of the starts.
        fx.clock.advance(Duration::from_millis(1));
        let id = begin(&fx.db).unwrap();
        fx.db.op_end(&id, OpState::Done, None).unwrap();
        made.push(id);
    }
    let (rows, next) = fx.db.ops_page(None, 2).unwrap();
    let listed: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(listed, [made[2].as_str(), made[1].as_str()], "the newest two");
    assert_eq!(next.as_deref(), Some(made[1].as_str()));
    let (rows, next) = fx.db.ops_page(next.as_deref(), 2).unwrap();
    let listed: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(listed, [made[0].as_str()], "the oldest");
    assert_eq!(next, None, "the last page");
}

/// Ruling 19: the page has the order of `ops_on` (the starts), also when a clock step back gives a newer operation the
/// smaller id.
#[test]
fn the_op_page_keeps_the_start_order_after_a_clock_step_back() {
    let dir = ferrobase_testlog::private_tempdir();
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
    let open_at = |ms: i64| {
        let options = Options { clock: Arc::new(TestClock::at(ms)), durability: Durability::Off, ..Options::default() };
        Database::open(&dir.path().join("data"), schema.clone(), options).unwrap()
    };
    let op = |db: &Database| {
        let id = begin(db).unwrap();
        db.op_end(&id, OpState::Done, None).unwrap();
        id
    };
    let first = {
        let db = open_at(NOW + 60_000);
        let id = op(&db);
        db.close().unwrap();
        id
    };
    let db = open_at(NOW);
    let second = op(&db);
    assert!(second < first, "the newer operation has the smaller id");

    let listed: Vec<String> = db.ops(10).unwrap().into_iter().map(|row| row.id).collect();
    assert_eq!(listed, [second.clone(), first.clone()], "the order of `ops_on`");
    let (rows, next) = db.ops_page(None, 1).unwrap();
    assert_eq!(rows.into_iter().map(|row| row.id).collect::<Vec<_>>(), std::slice::from_ref(&second), "the newest start first");
    assert_eq!(next.as_deref(), Some(second.as_str()));
    let (rows, next) = db.ops_page(next.as_deref(), 1).unwrap();
    assert_eq!(rows.into_iter().map(|row| row.id).collect::<Vec<_>>(), [first], "then the older start");
    assert_eq!(next, None);
}

/// P3: raw SQL of server code cannot read the record (`_` prefix); the twin reads its own collection.
#[test]
fn server_code_cannot_read_the_record() {
    let fx = open();
    begin(&fx.db).unwrap();
    for text in ["SELECT id FROM _package_ops", "SELECT * FROM main._package_ops", "SELECT count(*) FROM _package_ops"] {
        let error = fx.db.sql(origin(), text, &[]).unwrap_err();
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
    }
    let rows: Vec<SqlRow> = fx.db.sql(origin(), "SELECT id FROM demo_notes", &[]).unwrap();
    assert!(rows.is_empty(), "the twin: an own collection is readable");
}
