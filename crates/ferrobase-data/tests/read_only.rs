//! The read-only mode at the writer (plan 9-1, Task 2, ruling 14): each write command is refused with `read_only` while the
//! mode is on, a read still passes, nothing moves the sequence number, and each write passes again after `leave`. The
//! tests of the binary (`crates/ferrobase/tests/read_only.rs`) cover the surfaces; this file covers each command of the
//! writer, one by one, so that a mutation of one refusal fails here on its assertion.
mod support;

use std::path::Path;

use ferrobase_data::{Authority, CollectionName, Database, KvOp, Op, Options, PackageName, Row, Schema, Value, test_id};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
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
    vec![Op::Insert { collection: CollectionName::parse("demo/notes").unwrap(), row }]
}

fn kv_set(key: &str) -> KvOp {
    KvOp::Set { package: "demo".to_string(), key: key.to_string(), value: "1".to_string(), ttl_ms: None, if_absent: false }
}

fn enter(db: &Database) -> u64 {
    tokio::runtime::Runtime::new().unwrap().block_on(db.enter_read_only()).unwrap()
}

/// The code of each write command of the writer for the row or key `tag`: a batch (`Write`), a system write (`System`), a
/// write of a Rust package's kind with no op (`System`), a key-value write (`Kv`), a claim of a job (`Jobs`), a closure
/// (`Run`) and a trim (`Trim`). `ok` when it passed.
fn write_each(db: &Database, tag: &str) -> Vec<(&'static str, String)> {
    let code = |result: Result<(), String>| result.map_or_else(|code| code, |()| "ok".to_string());
    vec![
        ("write", code(db.write_as(&Authority::Full, insert(&format!("{tag}-w"))).map(drop).map_err(|e| e.code().to_string()))),
        ("system", code(db.system_write(insert(&format!("{tag}-s")), |_| Ok(())).map(drop).map_err(|e| e.code().to_string()))),
        ("kv", code(db.kv(kv_set(tag), None).map(drop).map_err(|e| e.code.to_string()))),
        ("jobs", code(db.claim_job().map(drop).map_err(|e| e.code().to_string()))),
        ("run", code(db.with_writer(|_| ()).map_err(|e| format!("{e:?}")))),
        ("trim", code(db.trim_now().map(drop).map_err(|e| format!("{e:?}")))),
    ]
}

fn all_ok() -> Vec<(&'static str, String)> {
    ["write", "system", "kv", "jobs", "run", "trim"].into_iter().map(|kind| (kind, "ok".to_string())).collect()
}

fn all_refused() -> Vec<(&'static str, String)> {
    let mut refused: Vec<(&'static str, String)> =
        ["write", "system", "kv", "jobs"].into_iter().map(|kind| (kind, "read_only".to_string())).collect();
    refused.push(("run", "ReadOnly".to_string()));
    refused.push(("trim", "ReadOnly".to_string()));
    refused
}

/// Mutation: remove the refusal of one command kind (`WriterCommand::writes` gives false for it) → its entry is `ok`.
#[test]
fn each_write_command_is_refused_while_the_mode_is_on() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    assert_eq!(write_each(&db, "before"), all_ok(), "each command passes before the mode");
    let seq = enter(&db);
    assert!(db.read_only().is_on());
    assert_eq!(db.seq().unwrap(), seq, "the enter gives the number of the last commit");
    assert_eq!(write_each(&db, "during"), all_refused(), "each command is refused in the mode");
    assert_eq!(db.seq().unwrap(), seq, "no refused command moved the number");
    // A read passes; an empty batch with no key only reads the number.
    assert_eq!(db.kv(KvOp::Get { package: "demo".to_string(), key: "before".to_string() }, None).map(drop).map_err(|e| e.code), Ok(()));
    assert_eq!(db.write_as(&Authority::Full, Vec::new()).unwrap(), seq);
    db.leave_read_only();
    assert!(!db.read_only().is_on());
    assert_eq!(write_each(&db, "after"), all_ok(), "each command passes after the mode");
    assert!(db.seq().unwrap() > seq);
}

/// Mutation: the writer refuses the command of the enter → the enter fails; it runs the hooks before the mode → a hook
/// sees the mode off.
#[test]
fn the_enter_runs_the_hooks_after_the_mode_is_on() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let read_only = db.read_only();
    let (seen, saw) = std::sync::mpsc::channel();
    let watched = read_only.clone();
    read_only.on_enter(Box::new(move || {
        let (seen, watched) = (seen.clone(), watched.clone());
        Box::pin(async move {
            let _ = seen.send(watched.is_on());
        })
    }));
    enter(&db);
    assert_eq!(saw.try_recv(), Ok(true), "the hook ran once, with the mode on");
    assert!(saw.try_recv().is_err(), "the hook ran once");
    enter(&db);
    assert_eq!(saw.try_recv(), Ok(true), "a second enter runs the hook again");
}
