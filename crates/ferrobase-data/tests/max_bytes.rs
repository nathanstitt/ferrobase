//! `maxBytes` of a `json` and a `text` field, and the hooks: a value that a write sends above the limit is refused
//! before any hook gets a copy of it, and an update is checked only for the fields that it writes. A `json` value
//! counts the bytes of its JSON text.
use std::path::Path;

use ferrobase_data::{
    Authority, CollectionName, Database, HookError, HookInput, HookReply, HookSession, HookTable, Op, Operation, Options, Origin,
    PackageName, Row, Schema, TxReply, TxRequest, User, Value, WriteError, test_id,
};
use serde_json::json;

use crate::{
    before,
    scripted::{Script, Scripted, Seen},
    support,
};

const DATA_MAX: usize = 128 * 1024;

fn schema(body: &str, data: &str) -> Schema {
    let compiled = format!(
        r#"{{"formatVersion":6,"collections":{{"notes":{{"fields":{{
            "title":{{"type":"text","required":true}},
            "body":{{"type":"text","required":false{body}}},
            "data":{{"type":"json","required":false{data}}}
        }},"indexes":[],"rules":{{"read":{{}},"create":{{}},"update":{{}},"delete":{{}}}}}}}}}}"#
    );
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), &compiled).unwrap()
}

fn limited() -> Schema {
    schema(r#","maxBytes":10"#, &format!(r#","maxBytes":{DATA_MAX}"#))
}

fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

/// The database in `dir` with the schema `loaded`; `tables`: the schema whose tables it makes, `None` when they exist.
fn open(dir: &Path, loaded: Schema, tables: Option<&Schema>) -> Database {
    let options = Options { durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.join("data"), loaded, options).unwrap();
    if let Some(tables) = tables {
        let ddl = support::ddl(tables);
        db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    }
    db
}

fn open_limited(dir: &Path) -> Database {
    open(dir, limited(), Some(&limited()))
}

/// A session with a `before` hook for each create and update of the notes, which does `change` to the record. A data
/// write runs no guard of a client batch: the sync and the server code tests cover the guards.
fn hooks(change: fn(&mut Row)) -> (Box<dyn HookSession>, Seen) {
    let mut table = HookTable::default();
    for operation in [Operation::Create, Operation::Update] {
        table.before.insert((notes(), operation), vec![0]);
    }
    let before: Script = std::sync::Arc::new(move |call, _, _, _| match &call.input {
        HookInput::Before { record, .. } => {
            let mut record = record.clone();
            change(&mut record);
            Ok(HookReply::Record(record))
        }
        _ => Ok::<_, HookError>(HookReply::Done),
    });
    Scripted::boxed(table, vec![before])
}

/// The write of `op` as a user, with the hooks: the result, and the number of hook calls.
fn write_with_hooks(db: &Database, op: Op, change: fn(&mut Row)) -> (Result<(), WriteError>, usize) {
    let (session, seen) = hooks(change);
    let result = before::write_with(db, &alice(), None, vec![op], session).map(|_| ());
    (result, seen.count())
}

fn insert(id: &str, field: &str, value: Value) -> Op {
    let row: Row =
        [("id".to_string(), Value::Text(test_id(id))), ("title".to_string(), Value::Text("t".into())), (field.to_string(), value)].into();
    Op::Insert { collection: notes(), row }
}

fn update(id: &str, field: &str, value: Value) -> Op {
    let set: Row = [(field.to_string(), value)].into();
    Op::Update { collection: notes(), id: test_id(id).into(), set }
}

/// A `json` string whose JSON text, with the two quotes, has `bytes` bytes.
fn string_of(bytes: usize) -> Value {
    Value::Text("x".repeat(bytes - 2))
}

/// An array of one string whose JSON text has `bytes` bytes.
fn array_of(bytes: usize) -> Value {
    Value::Json(json!(["x".repeat(bytes - 4)]))
}

/// The code, the field and the end of the message of a refused write.
fn refusal(result: Result<(), WriteError>) -> Option<(&'static str, Option<String>, String)> {
    let error = result.err()?;
    let message = error.to_string();
    let end = message.split_once("field \"").map_or(message.clone(), |(_, end)| format!("field \"{end}"));
    let field = match &error {
        WriteError::InvalidRow { field, .. } => field.clone(),
        _ => None,
    };
    Some((error.code(), field, end))
}

fn too_long(field: &str, bytes: usize, kind: &str, max: usize) -> Option<(&'static str, Option<String>, String)> {
    Some(("invalid_row", Some(field.to_string()), format!("field \"{field}\" is {bytes} bytes of {kind}; the most is {max}")))
}

fn stored(db: &Database, id: &str) -> Option<Row> {
    db.get_record(&Authority::Full, &notes(), &test_id(id).into()).unwrap()
}

/// The stored JSON text of `data` of the note `id`.
fn data_text(db: &Database, id: &str) -> String {
    match &stored(db, id).unwrap()["data"] {
        Value::StoredJson(json) => json.text().to_string(),
        other => panic!("not a stored json value: {other:?}"),
    }
}

#[test]
fn a_json_field_above_max_bytes_is_refused_before_any_hook() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_limited(dir.path());
    assert_eq!(write_with_hooks(&db, insert("n1", "data", Value::Null), |_| {}).1, 1, "the hook is in place");

    for value in [array_of(256 * 1024), string_of(256 * 1024)] {
        for op in [insert("n2", "data", value.clone()), update("n1", "data", value.clone())] {
            let (result, calls) = write_with_hooks(&db, op, |_| {});
            assert_eq!((refusal(result), calls), (too_long("data", 256 * 1024, "JSON text", DATA_MAX), 0));
        }
    }
    assert_eq!(stored(&db, "n1").unwrap()["data"], Value::Null);
    assert_eq!(stored(&db, "n2"), None);
}

#[test]
fn a_json_field_at_max_bytes_is_accepted() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_limited(dir.path());
    for (id, value) in [("n1", array_of(DATA_MAX)), ("n2", string_of(DATA_MAX))] {
        let (result, calls) = write_with_hooks(&db, insert(id, "data", value), |_| {});
        assert_eq!((refusal(result), calls), (None, 1), "{id}");
        assert_eq!(data_text(&db, id).len(), DATA_MAX, "{id}");
    }
    let (result, calls) = write_with_hooks(&db, insert("n3", "data", string_of(DATA_MAX + 1)), |_| {});
    assert_eq!((refusal(result), calls), (too_long("data", DATA_MAX + 1, "JSON text", DATA_MAX), 0));
}

#[test]
fn a_text_field_above_max_bytes_is_refused_before_any_hook() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_limited(dir.path());
    let (result, calls) = write_with_hooks(&db, insert("n1", "body", Value::Text("0123456789".into())), |_| {});
    assert_eq!((refusal(result), calls), (None, 1));

    let long = Value::Text("0123456789x".into());
    for op in [insert("n2", "body", long.clone()), update("n1", "body", long.clone())] {
        let (result, calls) = write_with_hooks(&db, op, |_| {});
        assert_eq!((refusal(result), calls), (too_long("body", 11, "text", 10), 0));
    }
    assert_eq!(stored(&db, "n2"), None);
}

#[test]
fn a_json_value_of_a_before_hook_above_max_bytes_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_limited(dir.path());
    let grow: fn(&mut Row) = |row| {
        row.insert("data".into(), string_of(DATA_MAX + 1));
    };
    let (result, calls) = write_with_hooks(&db, insert("n1", "data", Value::Null), grow);
    assert_eq!((refusal(result), calls), (too_long("data", DATA_MAX + 1, "JSON text", DATA_MAX), 1));
    assert_eq!(stored(&db, "n1"), None);

    write_with_hooks(&db, insert("n1", "data", Value::Null), |_| {}).0.unwrap();
    // The update does not send `data`: the hook writes it.
    let (result, _) = write_with_hooks(&db, update("n1", "title", Value::Text("u".into())), grow);
    assert_eq!(refusal(result), too_long("data", DATA_MAX + 1, "JSON text", DATA_MAX));
    assert_eq!(stored(&db, "n1").unwrap()["data"], Value::Null);
}

/// The rows are stored before the schema has a limit, and the tables have no `CHECK` of one.
#[test]
fn an_update_that_does_not_write_the_field_is_not_checked_against_it() {
    let dir = ferrobase_testlog::private_tempdir();
    let loose = schema("", "");
    let (body, data) = (Value::Text("0123456789x".into()), string_of(DATA_MAX + 1));
    {
        let db = open(dir.path(), loose.clone(), Some(&loose));
        db.write_as(&Authority::Full, vec![insert("n1", "body", body.clone())]).unwrap();
        db.write_as(&Authority::Full, vec![update("n1", "data", data.clone())]).unwrap();
    }
    let db = open(dir.path(), limited(), None);

    let (result, calls) = write_with_hooks(&db, update("n1", "title", Value::Text("u".into())), |_| {});
    assert_eq!((refusal(result), calls), (None, 1));
    let row = stored(&db, "n1").unwrap();
    assert_eq!((&row["title"], &row["body"]), (&Value::Text("u".into()), &body));
    assert_eq!(data_text(&db, "n1").len(), DATA_MAX + 1);

    // A write of the field is checked, also with the stored value.
    let (result, calls) = write_with_hooks(&db, update("n1", "data", data), |_| {});
    assert_eq!((refusal(result), calls), (too_long("data", DATA_MAX + 1, "JSON text", DATA_MAX), 0));
}

/// A good op, then an op above the limit.
fn good_then_long() -> Vec<Op> {
    vec![insert("n1", "data", Value::Null), insert("n2", "data", string_of(DATA_MAX + 1))]
}

#[test]
fn a_server_batch_is_checked_whole_before_its_first_hook() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_limited(dir.path());
    let (session, seen) = hooks(|_| {});
    let result = db.write_keyed_with(&Authority::Full, Origin::new(String::new(), None), None, good_then_long(), Some(session)).map(|_| ());
    assert_eq!((refusal(result), seen.count()), (too_long("data", DATA_MAX + 1, "JSON text", DATA_MAX), 0));
    assert_eq!(stored(&db, "n1"), None);
}

#[test]
fn a_write_of_a_transaction_is_checked_whole_before_its_first_hook() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_limited(dir.path());
    let (session, seen) = hooks(|_| {});
    let tx = crate::scripted::full_transaction(&db, Origin::new("max-bytes-tx".into(), None), session).unwrap();
    let write = |ops| tx.request(TxRequest::Write { records: true, authority: Authority::Full, ops });

    let reply = write(good_then_long());
    let TxReply::Failed(error) = reply else { panic!("not refused: {reply:?}") };
    assert_eq!((error.code, error.field.as_deref(), seen.count()), ("invalid_row", Some("data"), 0), "{}", error.message);

    // The refusal is a decision about the ops: the transaction goes on.
    let reply = write(vec![insert("n3", "data", Value::Null)]);
    assert!(matches!(reply, TxReply::Written(_)), "{reply:?}");
    let reply = tx.request(TxRequest::Commit { key: None });
    assert!(matches!(reply, TxReply::Committed(_)), "{reply:?}");
    assert_eq!(seen.count(), 1);
    assert_eq!(stored(&db, "n1"), None);
    assert!(stored(&db, "n3").is_some());
}
