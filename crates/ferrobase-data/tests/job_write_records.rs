//! Ruling R19 of G118: a job write key replayed with `records: false` gives no rows, whatever the key stores. `records`
//! is not in the hash of the key, so a run again can ask other than the first run did.
use ferrobase_data::{
    Authority, CollectionName, Database, Decided, JobWriteKey, Op, Options, Origin, PackageName, Row, RowId, Schema, Value, WriteClaim,
    WriteError, test_id,
};

use crate::support;

const SCHEMA: &str = r#"{
    "formatVersion": 7,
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
        db.write_job_unless_gone(&Authority::Full, origin, &key, update(), None, records, (WriteClaim::new(), Decided::default())).unwrap()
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

/// The stored answer and the stored creates of a job key are refused with a token key of serde_json, which a parse
/// would read as other JSON.
#[test]
fn a_stored_job_key_with_a_token_key_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = Database::open(&dir.path().join("data"), schema(), Options::default()).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let job = "01JKTOKEN00000000000000000".to_string();
    let key = JobWriteKey::Order { job: job.clone(), number: 0 };
    let id = test_id("n1");
    let insert = || {
        let mut row = title("a");
        row.insert("id".to_string(), Value::Text(id.clone()));
        vec![Op::Insert { collection: notes(), row }]
    };
    let write = || {
        let origin = Origin::new("job-write-records".to_string(), None);
        db.write_job_unless_gone(&Authority::Full, origin, &key, insert(), None, true, (WriteClaim::new(), Decided::default()))
    };
    write().unwrap();
    for marker in ["$serde_json::private::Number", "$serde_json::private::RawValue"] {
        let answer = format!(r#"[{{"data":{{"{marker}":"1"}}}}]"#);
        let created = format!(r#"[{{"{marker}":"1"}}]"#);
        db.with_writer(move |conn| conn.execute("UPDATE _writes SET answer = ?1, created = ?2 WHERE user = ''", [answer, created]))
            .unwrap()
            .unwrap();

        let replay = write();
        assert!(
            matches!(&replay, Err(WriteError::Storage(message)) if message.contains("the stored answer of a write key")),
            "{marker}: {replay:?}"
        );
        let held = db.job_answers_hold(&job, &notes(), &id).map_err(|error| error.to_string());
        assert!(matches!(&held, Err(message) if message.contains("reserved")), "{marker}: {held:?}");
    }
}
