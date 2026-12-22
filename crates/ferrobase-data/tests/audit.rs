//! The record audit log in the data layer (design `docs/specs/2026-12-22-audit-core-design.md`, section 4): the rows of
//! the core collection `audit` that a commit writes for a registered collection, how they go out with the commit, and
//! the refusal of a commit whose changed row cannot be recorded.
//!
//! Test rules: no sleep, no time bound, no random input. Each data directory is a private (0700) tempdir.
use crate::events;
use crate::support;

use std::sync::{Arc, Mutex};

use ferrobase_data::{
    AuditEntry, AuditSet, Authority, CollectionName, Commit, Database, Op, Options, Origin, PackageName, Row, Schema, SqlValue, Value,
    test_id,
};

/// The core collection `audit`, as `crates/ferrobase/core/schema.compiled.json` has it.
const CORE: &str = r#"{"formatVersion":6,"collections":{"audit":{"fields":{"at":{"type":"date","required":true},"op":{"type":"enum","values":["create","update","delete"],"required":true},"collection":{"type":"text","required":true},"record":{"type":"text","required":true},"parent":{"type":"text","required":false},"actor_kind":{"type":"enum","values":["user","system","cli","job"],"required":true},"actor":{"type":"text","required":false},"changes":{"type":"json","required":true}},"indexes":[{"fields":["collection","record","at"],"unique":false},{"fields":["collection","parent","at"],"unique":false},{"fields":["at"],"unique":false}],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}}}}"#;

/// `demo/items`, registered with its field `title`.
const DEMO: &str = r#"{"formatVersion":6,"collections":{"items":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

fn items() -> CollectionName {
    CollectionName::parse("demo/items").unwrap()
}

fn audit() -> CollectionName {
    CollectionName::parse("audit").unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("demo").unwrap(), DEMO).unwrap()).unwrap();
    schema.set_audit(AuditSet::new([(items(), AuditEntry { fields: vec!["title".into()], parent: None })]));
    schema.validate().unwrap();
    schema
}

struct Fx {
    db: Database,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    events::start();
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options {
        on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)),
        durability: ferrobase_data::Durability::Off,
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db, commits, _dir: dir }
}

fn insert(short: &str, title: &str) -> Op {
    let row: Row = [("id".to_string(), Value::Text(test_id(short))), ("title".to_string(), Value::Text(title.into()))].into();
    Op::Insert { collection: items(), row }
}

fn origin() -> Origin {
    Origin { request_id: "audit".into(), caller: None, depth: 0, chain: Vec::new(), mark: None }
}

/// The `(op, record, _seq)` of each stored audit row, read on the writer.
fn stored(db: &Database) -> Vec<(String, String, i64)> {
    db.with_writer(|conn| {
        let mut statement = conn.prepare("SELECT op, record, _seq FROM audit ORDER BY _seq").unwrap();
        statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    })
    .unwrap()
}

/// D1: the audit row of a commit gets the commit's `_seq` from the stamping pass, and the commit's published changes
/// hold it, as a change that no hook sees (not `by_record`).
#[test]
fn the_audit_row_goes_out_with_its_commit() {
    let fx = open();
    let seq = fx.db.write_as(&Authority::Full, vec![insert("i1", "first")]).unwrap();

    assert_eq!(stored(&fx.db), [("create".to_string(), test_id("i1"), i64::try_from(seq).unwrap())]);
    let commits = fx.commits.lock().unwrap();
    let commit = commits.iter().find(|commit| commit.seq == seq).expect("the commit is published");
    let rows: Vec<(String, bool)> = commit
        .changes
        .iter()
        .filter(|change| change.collection == audit())
        .map(|change| {
            let new = change.new.as_ref().expect("a new audit row");
            (format!("{:?}|{:?}", new.get("op"), new.get("record")), change.by_record)
        })
        .collect();
    assert_eq!(rows, [(format!("{:?}|{:?}", Some(Value::Text("create".into())), Some(Value::Text(test_id("i1")))), false)]);
}

/// D2 (fail closed): a raw statement that changes a row of a registered collection whose stored value its field cannot
/// hold (text that is not UTF-8, written outside server code) is refused with `storage`, the log names
/// `audit_unrecordable` with the record, and nothing of the statement stays.
#[test]
fn a_change_that_the_audit_log_cannot_record_fails_the_commit() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![insert("bad-item", "first")]).unwrap();
    let id = test_id("bad-item");
    let bad = id.clone();
    // Outside server code: the capture is off, so this change is no commit.
    fx.db
        .with_writer(move |conn| conn.execute("UPDATE demo_items SET title = CAST(x'ff' AS TEXT) WHERE id = ?1", [&bad]))
        .unwrap()
        .unwrap();
    let before = stored(&fx.db);

    let refused = fx.db.sql(origin(), "UPDATE demo_items SET title = 'fixed' WHERE id = ?", &[SqlValue::Text(id.clone())]);

    assert_eq!(refused.err().map(|error| error.code), Some("storage"));
    assert_eq!(stored(&fx.db), before, "no audit row");
    let title = fx
        .db
        .with_writer(move |conn| conn.query_row("SELECT hex(title) FROM demo_items WHERE id = ?1", [&id], |r| r.get::<_, String>(0)))
        .unwrap()
        .unwrap();
    assert_eq!(title, "FF", "the statement rolled back");
    let logged = events::with_field("record", &test_id("bad-item"));
    assert!(logged.iter().any(|event| event.fields.get("code").map(String::as_str) == Some("audit_unrecordable")), "{logged:?}");
}
