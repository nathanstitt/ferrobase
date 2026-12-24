//! Ruling R19 of G118: a job write key replayed with `records: false` gives no rows, whatever the key stores. `records`
//! is not in the hash of the key, so a run again can ask other than the first run did.
use ferrobase_data::{
    Authority, CollectionName, Database, JobWriteKey, Op, Options, Origin, PackageName, Row, RowId, Schema, Value, WriteClaim, test_id,
};

use crate::support;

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

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").unwrap()
}

fn title(text: &str) -> Row {
    [("title".to_string(), Value::Text(text.to_string()))].into()
}

#[test]
fn a_replay_of_a_job_key_with_no_records_gives_no_rows() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = Database::open(&dir.path().join("data"), schema(), Options::default()).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let id = test_id("n1");
    let mut seed = title("a");
    seed.insert("id".to_string(), Value::Text(id.clone()));
    db.write_as(&Authority::Full, vec![Op::Insert { collection: notes(), row: seed }]).unwrap();

    let key = JobWriteKey::Order { job: "01JKREPLAY0000000000000000".to_string(), number: 0 };
    let update = || vec![Op::Update { collection: notes(), id: RowId::from(id.as_str()), set: title("b") }];
    let write = |records: bool| {
        let origin = Origin::new("job-write-records".to_string(), None);
        db.write_job_unless_gone(&Authority::Full, origin, &key, update(), None, records, WriteClaim::new()).unwrap()
    };

    let first = write(true);
    assert_eq!(first.records.len(), 1, "the first run asks for the record");
    let again = write(false);
    assert_eq!(again.seq, first.seq, "the run again is a replay of the key");
    assert!(again.records.is_empty(), "a replay with records false gives no rows: {:?}", again.records);
    let answer: String =
        db.read_for_tests(|conn| conn.query_row("SELECT answer FROM _writes WHERE user = ''", [], |row| row.get(0))).unwrap();
    let answer: serde_json::Value = serde_json::from_str(&answer).unwrap();
    assert_eq!(answer[0]["title"], "b", "the key still stores the record: {answer}");
}
