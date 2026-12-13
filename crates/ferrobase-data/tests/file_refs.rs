//! The attach, the settle and the sweep of the references of files (part 1e-2, Task 4; plan rulings 7 to 12 and 26).
//!
//! Test rules: no sleep, no poll, no bound on elapsed time. The clock of the database is a `TestClock` that only the test
//! moves, and the ids and the bytes are fixed texts.
mod support;

use std::sync::Arc;

use ferrobase_data::files::{FilePlace, FileRecord, FilesAnswer, FilesOp, NewFile};
use ferrobase_data::{
    Authority, CollectionName, Database, Durability, Op, Options, Origin, PackageName, Row, RowId, Schema, SqlValue, TestClock, User,
    Value, WriteError, test_id, test_user,
};

/// The text of the one refusal of ruling 11.
const ONE_ANSWER: &str = "field \"doc\": no file with this id can be attached here";

/// The start of the test clock: 2026-12-10 in milliseconds.
const NOW: i64 = 1_796_860_800_000;

fn schema_text(public_photo: bool, with_doc: bool) -> String {
    let doc = r#""doc": { "type": "file", "required": false, "public": false, "maxBytes": 10, "types": ["text/plain"], "thumbs": [] },"#;
    format!(
        r#"{{
    "formatVersion": 6,
    "collections": {{
        "parents": {{
            "fields": {{ "title": {{ "type": "text", "required": false }} }},
            "indexes": [],
            "rules": {{ "read": {{}}, "create": {{}}, "update": {{}}, "delete": {{}} }}
        }},
        "notes": {{
            "fields": {{
                {doc_field}
                "owner": {{ "type": "text", "required": false }},
                "parent": {{ "type": "relation", "target": "parents", "required": false, "onDelete": "cascade" }},
                "other_parent": {{ "type": "relation", "target": "parents", "required": false, "onDelete": "setNull" }},
                "photo": {{ "type": "file", "required": false, "public": {public_photo}, "maxBytes": null, "types": [], "thumbs": [] }}
            }},
            "indexes": [],
            "rules": {{ "read": {{}}, "create": {{}}, "update": {{}}, "delete": {{}} }}
        }}
    }}
}}"#,
        doc_field = if with_doc { doc } else { "" },
    )
}

fn schema(public_photo: bool, with_doc: bool) -> Schema {
    Schema::from_compiled(&PackageName::parse("app").unwrap(), &schema_text(public_photo, with_doc)).unwrap()
}

struct Fx {
    db: Database,
    dir: tempfile::TempDir,
}

fn options() -> Options {
    Options { clock: Arc::new(TestClock::at(NOW)), durability: Durability::Off, ..Options::default() }
}

fn open() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let schema = schema(true, true);
    let db = Database::open(&dir.path().join("data"), schema.clone(), options()).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db, dir }
}

/// Opens the same files again with another schema; the tables stay.
fn reopen(fx: Fx, schema: Schema) -> Fx {
    let Fx { db, dir } = fx;
    drop(db);
    let db = Database::open(&dir.path().join("data"), schema, options()).unwrap();
    Fx { db, dir }
}

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("app/{collection}")).unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn user(short: &str) -> User {
    test_user(test_id(short), "member")
}

fn origin() -> Origin {
    Origin { request_id: "t".into(), caller: None, depth: 0, chain: Vec::new(), mark: None }
}

fn row(pairs: &[(&str, Value)]) -> Row {
    pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn insert(collection: &str, short: &str, pairs: &[(&str, Value)]) -> Op {
    let mut fields = row(pairs);
    fields.insert("id".into(), text(&test_id(short)));
    Op::Insert { collection: name(collection), row: fields }
}

fn set(collection: &str, short: &str, pairs: &[(&str, Value)]) -> Op {
    Op::Update { collection: name(collection), id: RowId::from(test_id(short)), set: row(pairs) }
}

fn delete(collection: &str, short: &str) -> Op {
    Op::Delete { collection: name(collection), id: RowId::from(test_id(short)) }
}

/// The id of a file `file`: the hash is the hex of its name, padded with `0`.
fn upload(db: &Database, file: &str, owner: Option<&str>, size: u64, file_type: &str) -> String {
    let hex: String = file.bytes().map(|byte| format!("{byte:02x}")).collect();
    let new = NewFile {
        id: test_id(file),
        hash: format!("{hex:0<64}"),
        size,
        file_type: file_type.into(),
        name: "a.txt".into(),
        owner: owner.map(|owner| test_id(owner).into()),
    };
    match db.files(FilesOp::Create(new)) {
        Ok(FilesAnswer::Created(record)) => record.id,
        other => panic!("create of {file} gave {other:?}"),
    }
}

fn small(db: &Database, file: &str, owner: &str) -> String {
    upload(db, file, Some(owner), 3, "text/plain")
}

fn get(db: &Database, file: &str) -> Option<FileRecord> {
    match db.files(FilesOp::Get { id: test_id(file) }) {
        Ok(FilesAnswer::Found(record)) => record,
        other => panic!("get of {file} gave {other:?}"),
    }
}

fn trash(db: &Database) -> Vec<String> {
    match db.files(FilesOp::TrashPage { limit: 100 }) {
        Ok(FilesAnswer::Hashes(hashes)) => hashes,
        other => panic!("the trash page gave {other:?}"),
    }
}

fn hash_of(file: &str) -> String {
    let hex: String = file.bytes().map(|byte| format!("{byte:02x}")).collect();
    format!("{hex:0<64}")
}

fn refs(db: &Database) -> i64 {
    db.read_for_tests(|conn| conn.query_row("SELECT count(*) FROM _file_refs", [], |r| r.get(0))).unwrap()
}

fn refused(result: Result<u64, WriteError>) -> (String, Option<String>) {
    match result {
        Err(WriteError::InvalidRow { message, field, .. }) => (message, field),
        other => panic!("expected invalid_row, got {other:?}"),
    }
}

fn place(collection: &str, record: &str, field: &str) -> FilePlace {
    FilePlace { collection: name(collection), record: RowId::from(test_id(record)), field: field.into() }
}

fn swept(db: &Database) -> usize {
    match db.files(FilesOp::SweepRefs) {
        Ok(FilesAnswer::Swept(count)) => count,
        other => panic!("the sweep gave {other:?}"),
    }
}

#[test]
fn a1_attach_by_insert_and_update() {
    let fx = open();
    let db = &fx.db;
    let u1 = user("u1");
    small(db, "f1", "u1");
    small(db, "f2", "u1");
    db.write(&u1, vec![insert("notes", "n1", &[("doc", text(&test_id("f1")))])]).unwrap();
    let file = get(db, "f1").expect("the file");
    assert_eq!(file.attached_at, Some(NOW));
    assert!(!file.public);
    assert_eq!(file.place, Some(place("notes", "n1", "doc")));
    db.write(&u1, vec![set("notes", "n1", &[("photo", text(&test_id("f2")))])]).unwrap();
    let photo = get(db, "f2").expect("the file");
    assert_eq!(photo.attached_at, Some(NOW));
    assert!(photo.public);
    assert_eq!(photo.place, Some(place("notes", "n1", "photo")));
}

#[test]
fn a2_one_answer_for_no_file_another_users_file_and_an_attached_file() {
    let fx = open();
    let db = &fx.db;
    let u1 = user("u1");
    small(db, "f_other", "u2");
    small(db, "f_att", "u1");
    small(db, "f_fresh", "u1");
    db.write(&u1, vec![insert("notes", "n_att", &[("doc", text(&test_id("f_att")))]), insert("notes", "n1", &[])]).unwrap();
    assert_eq!(refs(db), 1);
    let mut answers = Vec::new();
    for file in ["none", "f_other", "f_att"] {
        let (message, field) = refused(db.write(&u1, vec![set("notes", "n1", &[("doc", text(&test_id(file)))])]));
        assert_eq!(field.as_deref(), Some("doc"), "{file}");
        answers.push(message);
    }
    assert_eq!(answers[0], ONE_ANSWER);
    assert!(answers.iter().all(|answer| *answer == answers[0]), "{answers:?}");
    assert_eq!(refs(db), 1, "no refusal wrote a reference");
    assert_eq!(get(db, "f_other").expect("the file").attached_at, None);
    db.write(&u1, vec![set("notes", "n1", &[("doc", text(&test_id("f_fresh")))])]).unwrap();
    assert_eq!(refs(db), 2);
}

#[test]
fn a3_limits_of_the_field() {
    let fx = open();
    let db = &fx.db;
    let u1 = user("u1");
    upload(db, "f_big", Some("u1"), 11, "text/plain");
    upload(db, "f_png", Some("u1"), 3, "image/png");
    upload(db, "f_u2", Some("u2"), 3, "text/plain");
    upload(db, "f_null", None, 3, "text/plain");
    db.write(&u1, vec![insert("notes", "n1", &[])]).unwrap();
    let (message, field) = refused(db.write(&u1, vec![set("notes", "n1", &[("doc", text(&test_id("f_big")))])]));
    assert_eq!(field.as_deref(), Some("doc"));
    assert!(message.contains("10 bytes"), "{message}");
    let (message, _) = refused(db.write(&u1, vec![set("notes", "n1", &[("doc", text(&test_id("f_png")))])]));
    assert!(message.contains("text/plain"), "{message}");
    assert_eq!(refs(db), 0);
    // A user who is not the owner never learns of the limits: the owner check comes first (see A2).
    let (message, _) = refused(db.write(&user("u3"), vec![set("notes", "n1", &[("doc", text(&test_id("f_big")))])]));
    assert_eq!(message, ONE_ANSWER);
    db.write_as(&Authority::Full, vec![set("notes", "n1", &[("doc", text(&test_id("f_u2")))])]).unwrap();
    db.write_as(&Authority::Full, vec![set("notes", "n1", &[("photo", text(&test_id("f_null")))])]).unwrap();
    assert_eq!(refs(db), 2);
    // A user cannot attach a file of the server (no owner).
    upload(db, "f_null2", None, 3, "text/plain");
    let (message, _) = refused(db.write(&u1, vec![set("notes", "n1", &[("photo", text(&test_id("f_null2")))])]));
    assert_eq!(message, ONE_ANSWER.replace("doc", "photo"));
}

#[test]
fn a4_a_delete_a_cascade_and_a_set_null_free_the_files() {
    let fx = open();
    let db = &fx.db;
    let u1 = user("u1");
    for file in ["f_doc", "f_photo", "f_a", "f_b", "f_c"] {
        small(db, file, "u1");
    }
    db.write(
        &u1,
        vec![
            insert("parents", "p1", &[]),
            insert("parents", "p2", &[]),
            insert("notes", "n1", &[("doc", text(&test_id("f_doc"))), ("parent", text(&test_id("p1")))]),
            insert("notes", "n2", &[("photo", text(&test_id("f_photo"))), ("other_parent", text(&test_id("p2")))]),
        ],
    )
    .unwrap();
    db.write(&u1, vec![delete("parents", "p1")]).unwrap();
    assert!(get(db, "f_doc").is_none(), "a cascade frees the file");
    assert!(trash(db).contains(&hash_of("f_doc")));
    db.write(&u1, vec![delete("parents", "p2")]).unwrap();
    let kept = get(db, "f_photo").expect("a set null leaves the file of another field");
    assert_eq!(kept.place, Some(place("notes", "n2", "photo")));
    db.write(&u1, vec![delete("notes", "n2")]).unwrap();
    assert!(get(db, "f_photo").is_none(), "the delete of the note frees its file");
    db.write(&u1, vec![insert("notes", "n3", &[("doc", text(&test_id("f_a")))])]).unwrap();
    db.write(&u1, vec![set("notes", "n3", &[("doc", Value::Null)])]).unwrap();
    assert!(get(db, "f_a").is_none(), "a clear frees the file");
    db.write(&u1, vec![insert("notes", "n4", &[("doc", text(&test_id("f_b")))])]).unwrap();
    db.write(&u1, vec![set("notes", "n4", &[("doc", text(&test_id("f_c")))])]).unwrap();
    assert!(get(db, "f_b").is_none(), "a change frees the old file");
    assert_eq!(get(db, "f_c").expect("the file").place, Some(place("notes", "n4", "doc")));
    assert_eq!(refs(db), 1);
}

#[test]
fn a5_raw_sql_clears_and_cannot_set() {
    let fx = open();
    let db = &fx.db;
    let u1 = user("u1");
    small(db, "f1", "u1");
    small(db, "f2", "u1");
    db.write(&u1, vec![insert("notes", "n1", &[("doc", text(&test_id("f1")))]), insert("notes", "n2", &[])]).unwrap();
    db.sql(origin(), "UPDATE app_notes SET doc = NULL WHERE id = ?", &[SqlValue::Text(test_id("n1"))]).unwrap();
    assert!(get(db, "f1").is_none(), "a raw clear frees the file");
    assert_eq!(trash(db), vec![hash_of("f1")]);
    let error = db
        .sql(origin(), "UPDATE app_notes SET doc = ? WHERE id = ?", &[SqlValue::Text(test_id("f2")), SqlValue::Text(test_id("n2"))])
        .expect_err("a raw set is refused");
    assert_eq!(error.code, "invalid_row");
    assert!(error.message.contains("set only by a record write"), "{}", error.message);
    let stored = db.get_record(&Authority::Full, &name("notes"), &RowId::from(test_id("n2"))).unwrap().expect("the note");
    assert_eq!(stored.get("doc"), Some(&Value::Null), "the note keeps its value");
    assert_eq!(get(db, "f2").expect("the file").attached_at, None);
}

#[test]
fn a5b_raw_sql_cannot_copy_an_attached_file_to_another_record() {
    let fx = open();
    let db = &fx.db;
    let u1 = user("u1");
    small(db, "f1", "u1");
    db.write(&u1, vec![insert("notes", "n1", &[("doc", text(&test_id("f1")))]), insert("notes", "n2", &[])]).unwrap();
    let error = db
        .sql(origin(), "UPDATE app_notes SET doc = ? WHERE id = ?", &[SqlValue::Text(test_id("f1")), SqlValue::Text(test_id("n2"))])
        .expect_err("a copy is refused");
    assert_eq!(error.code, "invalid_row");
    assert_eq!(get(db, "f1").expect("the file").place, Some(place("notes", "n1", "doc")));
}

#[test]
fn a6_two_places_in_one_batch() {
    let fx = open();
    let db = &fx.db;
    let u1 = user("u1");
    for file in ["f_one", "f_a", "f_b", "f_c"] {
        small(db, file, "u1");
    }
    let (message, _) = refused(db.write(
        &u1,
        vec![insert("notes", "n1", &[("doc", text(&test_id("f_one")))]), insert("notes", "n2", &[("doc", text(&test_id("f_one")))])],
    ));
    assert_eq!(message, ONE_ANSWER);
    assert_eq!(refs(db), 0, "nothing of the batch committed");
    assert_eq!(get(db, "f_one").expect("the file").attached_at, None);
    db.write(&u1, vec![insert("notes", "n1", &[("doc", text(&test_id("f_a")))]), set("notes", "n1", &[("doc", text(&test_id("f_b")))])])
        .unwrap();
    assert!(get(db, "f_a").is_none(), "the file that the batch replaced is freed");
    assert_eq!(get(db, "f_b").expect("the file").place, Some(place("notes", "n1", "doc")));
    // A batch with no net change rolls back whole: the file stays an unattached upload.
    db.write(&u1, vec![insert("notes", "n2", &[("doc", text(&test_id("f_c")))]), delete("notes", "n2")]).unwrap();
    assert_eq!(get(db, "f_c").expect("the file").attached_at, None);
    assert_eq!(refs(db), 1);
    // With a net change (the second note), the insert and the delete free the file.
    db.write(&u1, vec![insert("notes", "n2", &[("doc", text(&test_id("f_c")))]), delete("notes", "n2"), insert("notes", "n3", &[])])
        .unwrap();
    assert!(get(db, "f_c").is_none(), "an insert and a delete in one batch free the file");
    assert_eq!(refs(db), 1);
}

#[test]
fn a7_the_sweep_of_references() {
    let fx = open();
    {
        let db = &fx.db;
        let u1 = user("u1");
        small(db, "f_photo", "u1");
        small(db, "f_doc", "u1");
        small(db, "f_gone", "u1");
        db.write(
            &u1,
            vec![
                insert("notes", "n1", &[("photo", text(&test_id("f_photo"))), ("doc", text(&test_id("f_doc")))]),
                insert("notes", "n2", &[("photo", text(&test_id("f_gone")))]),
            ],
        )
        .unwrap();
        assert!(get(db, "f_photo").expect("the file").public);
        assert_eq!(swept(db), 0, "a true reference stays");
        // A path that the settle does not see: a closure on the writer sees no capture.
        let id = test_id("n2");
        db.with_writer(move |conn| conn.execute("DELETE FROM app_notes WHERE id = ?1", [id])).unwrap().unwrap();
        assert_eq!(swept(db), 1);
        assert!(get(db, "f_gone").is_none(), "the record is gone: the file is freed");
        assert!(trash(db).contains(&hash_of("f_gone")));
    }
    // The schema turns `photo` private: the sweep follows.
    let fx = reopen(fx, schema(false, true));
    assert_eq!(swept(&fx.db), 0);
    let photo = get(&fx.db, "f_photo").expect("the file");
    assert!(!photo.public);
    assert_eq!(photo.place, Some(place("notes", "n1", "photo")));
    // A migration dropped `doc`.
    let fx = reopen(fx, schema(false, false));
    assert_eq!(swept(&fx.db), 1);
    assert!(get(&fx.db, "f_doc").is_none(), "no field names the file any more");
    assert!(get(&fx.db, "f_photo").is_some());
}
