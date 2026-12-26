//! The store limit of one row: a larger row, and a larger stored answer of a job key, is refused by its own code.
use std::path::Path;
use std::sync::Arc;

use ferrobase_data::{
    AfterSet, Authority, CollectionName, Database, Decided, HookRef, HookTable, JobCommit, JobWriteKey, MAX_STORED_VALUE_BYTES, Op,
    Operation, Options, Origin, PackageName, Row, Schema, SqlValue, TxReply, TxRequest, User, Value, WriteClaim, WriteError, test_id,
};

use crate::{scripted::Scripted, support};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "body": { "type": "text", "required": false },
                "meta": { "type": "json", "required": false },
                "secret": { "type": "text", "required": false, "read": { "_user": { "role": { "_eq": "admin" } } } }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").unwrap()
}

fn user() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn open(dir: &Path) -> Database {
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
    let db = Database::open(&dir.join("data"), schema.clone(), Options::default()).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn row(pairs: &[(&str, Value)]) -> Row {
    pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn long(bytes: usize) -> Value {
    Value::Text("x".repeat(bytes))
}

/// A JSON string whose stored text (with its two quotes) has `bytes` bytes.
fn long_json(bytes: usize) -> Value {
    Value::Json(serde_json::Value::String("x".repeat(bytes - 2)))
}

fn insert(id: &str, pairs: &[(&str, Value)]) -> Op {
    let mut row = row(pairs);
    row.insert("id".into(), Value::Text(test_id(id)));
    Op::Insert { collection: notes(), row }
}

/// The field of a refusal with the code `code`, whose message names the bound.
fn refused_as(result: Result<impl std::fmt::Debug, WriteError>, code: &str) -> Option<String> {
    let error = result.unwrap_err();
    let message = error.to_string();
    assert_eq!(error.code(), code, "{message}");
    assert!(message.contains(&MAX_STORED_VALUE_BYTES.to_string()), "the message names no bound: {message}");
    error.field().map(str::to_string)
}

fn update(id: &str, pairs: &[(&str, Value)]) -> Op {
    Op::Update { collection: notes(), id: test_id(id).into(), set: row(pairs) }
}

#[test]
fn a_value_above_the_store_limit_is_refused_and_names_its_field() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let over = MAX_STORED_VALUE_BYTES + 1;
    db.write(&user(), vec![insert("n1", &[("title", long(1))])]).unwrap();
    for (field, value) in [("body", long(over)), ("meta", long_json(over))] {
        let inserted = db.write(&user(), vec![insert("n2", &[(field, value.clone())])]);
        assert_eq!(refused_as(inserted, "row_too_large").as_deref(), Some(field), "insert of {field}");
        let updated = db.write(&user(), vec![update("n1", &[(field, value)])]);
        assert_eq!(refused_as(updated, "row_too_large").as_deref(), Some(field), "update of {field}");
    }
}

/// A row near the limit is stored. A row above it, with each value below it, is refused and names its largest field:
/// also an update whose new value is above it only with the stored values of the row.
#[test]
fn the_store_limit_bounds_the_whole_row_too() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let near = MAX_STORED_VALUE_BYTES - 1024;
    db.write(&user(), vec![insert("n1", &[("body", long(near))])]).unwrap();
    db.write(&user(), vec![insert("n2", &[("meta", long_json(near))])]).unwrap();
    let half = MAX_STORED_VALUE_BYTES / 2;
    let both = db.write(&user(), vec![insert("n3", &[("title", long(half)), ("body", long(half + 1))])]);
    assert_eq!(refused_as(both, "row_too_large").as_deref(), Some("body"));
    db.write(&user(), vec![insert("n4", &[("body", long(half + 1))])]).unwrap();
    let merged = db.write(&user(), vec![update("n4", &[("title", long(half))])]);
    assert_eq!(refused_as(merged, "row_too_large").as_deref(), Some("body"));
}

/// A `json` value that a write does not change is its stored text (`StoredJson`): it counts in the size of the row.
#[test]
fn the_store_limit_counts_the_stored_text_of_an_unchanged_json_field() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let half = MAX_STORED_VALUE_BYTES / 2;
    db.write(&user(), vec![insert("n1", &[("meta", long_json(half + 1))])]).unwrap();
    let merged = db.write(&user(), vec![update("n1", &[("body", long(half))])]);
    assert_eq!(refused_as(merged, "row_too_large").as_deref(), Some("meta"));
}

/// A field that a read rule hides can be what makes the row too large. The refusal does not name it, also not for
/// server code, whose refusal can reach a client: it names a field of the write.
#[test]
fn row_too_large_never_names_a_hidden_field_that_the_write_did_not_send() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    db.write(&user(), vec![insert("n1", &[("secret", long(MAX_STORED_VALUE_BYTES - 1024))])]).unwrap();
    let grow = || vec![update("n1", &[("title", long(2048))])];
    assert_eq!(refused_as(db.write(&user(), grow()), "row_too_large").as_deref(), Some("title"));
    let origin = Origin::new("server".into(), None);
    let full = db.write_job_unless_gone(&Authority::Full, origin, &job(0), grow(), None, true, (WriteClaim::new(), Decided::default()));
    assert_eq!(refused_as(full, "row_too_large").as_deref(), Some("title"));
}

/// Raw SQL of server code is a write path too. SQLite refuses the row, so no field is named.
#[test]
fn a_raw_write_of_a_row_above_the_store_limit_is_row_too_large() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let half = MAX_STORED_VALUE_BYTES / 2 + 1;
    let text = format!("INSERT INTO demo_notes (id, title, body) VALUES (?, printf('%.*c', {half}, 'x'), printf('%.*c', {half}, 'x'))");
    let origin = Origin::new("raw".into(), None);
    let error = db.sql(origin, &text, &[SqlValue::Text(test_id("n1"))]).unwrap_err();
    assert_eq!(error.code, "row_too_large", "{}", error.message);
}

fn job(number: u32) -> JobWriteKey {
    JobWriteKey::Order { job: test_id("job1"), number }
}

/// The key of a job write stores the records of the write: an answer above the limit is refused by its name, and the
/// write does not run.
#[test]
fn a_job_write_whose_answer_is_above_the_limit_is_answer_too_large() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let ops = (0..17).map(|n| insert(&format!("n{n}"), &[("body", long(1_048_576))])).collect();
    let origin = Origin::new("job".into(), None);
    let written = db.write_job_unless_gone(&Authority::Full, origin, &job(0), ops, None, true, (WriteClaim::new(), Decided::default()));
    assert_eq!(refused_as(written, "answer_too_large"), None);
    assert!(db.query(&user(), &notes(), None).unwrap().rows.is_empty(), "no row was written");
}

/// The key of a job transaction that writes stores the result of its callback: a first run, a run that diverged (its
/// key replaces the stored one), and a commit with no `JobBegin`, where the writer cannot know that nothing was written.
#[test]
fn a_job_transaction_whose_result_is_above_the_limit_is_answer_too_large() {
    for (begin, key) in [(None, job(0)), (Some(job(0)), job(0)), (Some(job(0).replacing_place()), job(0).replacing_place())] {
        let dir = ferrobase_testlog::private_tempdir();
        let db = Arc::new(open(dir.path()));
        let session = Scripted::boxed(HookTable::default(), Vec::new()).0;
        let tx = crate::scripted::full_transaction(&db, Origin::new("job".into(), None), session).unwrap();
        if let Some(key) = begin {
            let begun = tx.request(TxRequest::JobBegin { key });
            assert!(matches!(begun, TxReply::Allowed(_)), "{begun:?}");
        }
        let write = tx.request(TxRequest::Write { authority: Authority::Full, ops: vec![insert("n1", &[])], records: true });
        assert!(matches!(write, TxReply::Written(_)), "{write:?}");
        let result = format!("\"{}\"", "x".repeat(MAX_STORED_VALUE_BYTES));
        let reply = tx.request(TxRequest::Commit { key: Some(JobCommit { key: key.clone(), result }) });
        let TxReply::Failed(error) = reply else { panic!("{key:?}: the commit passed: {reply:?}") };
        assert_eq!(error.code, "answer_too_large", "{key:?}: {}", error.message);
        assert!(db.query(&user(), &notes(), None).unwrap().rows.is_empty(), "{key:?}: a row was written");
    }
}

/// An `after` hook refuses no write: the values of its run are not in one row, also when the JSON text of one value is
/// longer than the limit (an escape of a control character takes 6 bytes). The values go with the row of their run.
#[test]
fn a_write_with_an_after_hook_stores_values_longer_than_the_store_limit() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let big = MAX_STORED_VALUE_BYTES / 2 + 1;
    db.write(&user(), vec![insert("n1", &[("body", Value::Text("\u{1}".repeat(big)))])]).unwrap();
    let hook = HookRef { package: PackageName::parse("demo").unwrap(), ordinal: 0, fingerprint: "f".into() };
    db.set_after_hooks(Arc::new(AfterSet::new([((notes(), Operation::Update), vec![hook])].into())), 1);
    db.write(&user(), vec![update("n1", &[("title", long(1))])]).unwrap();
    let stored = || {
        db.with_writer(|conn| {
            conn.query_row(
                "SELECT count(*), coalesce(sum(length(CAST(text AS BLOB))), 0), coalesce(max(length(CAST(text AS BLOB))), 0) \
                 FROM _jobs_after_values",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, usize>(1)?, row.get::<_, usize>(2)?)),
            )
        })
        .unwrap()
        .unwrap()
    };
    let (rows, total, longest) = stored();
    assert!(total > 2 * 6 * big, "the old row and the new row are stored: {total}");
    assert!(longest < MAX_STORED_VALUE_BYTES, "{longest}");
    assert!(rows > 2, "a value longer than one row is in pieces: {rows}");
    db.with_writer(|conn| conn.execute("DELETE FROM _jobs", [])).unwrap().unwrap();
    assert_eq!(stored(), (0, 0, 0));
}
