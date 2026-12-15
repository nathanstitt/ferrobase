//! The attach, the settle and the sweep of the references of files (part 1e-2, Task 4; plan rulings 7 to 12 and 26).
//!
//! Test rules: no sleep, no poll, no bound on elapsed time. The clock of the database is a `TestClock` that only the test
//! moves, and the ids and the bytes are fixed texts.
#[path = "support/before.rs"]
#[allow(dead_code, reason = "this binary uses a part of the hook support")]
mod before;
#[path = "support/scripted.rs"]
#[allow(dead_code, reason = "this binary uses a part of the hook support")]
mod scripted;
mod support;

use std::sync::Arc;

use ferrobase_data::files::{FilePlace, FileRecord, FilesAnswer, FilesOp, NewFile};
use ferrobase_data::{
    Authority, CollectionName, Database, Durability, HookTable, Op, Options, Origin, PackageName, Row, RowId, Schema, SqlValue, TestClock,
    TxReply, TxRequest, User, Value, WriteError, test_id, test_user,
};
use scripted::Scripted;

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
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), &schema_text(public_photo, with_doc)).unwrap()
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
    CollectionName::parse(&format!("demo/{collection}")).unwrap()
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
    db.sql(origin(), "UPDATE demo_notes SET doc = NULL WHERE id = ?", &[SqlValue::Text(test_id("n1"))]).unwrap();
    assert!(get(db, "f1").is_none(), "a raw clear frees the file");
    assert_eq!(trash(db), vec![hash_of("f1")]);
    let error = db
        .sql(origin(), "UPDATE demo_notes SET doc = ? WHERE id = ?", &[SqlValue::Text(test_id("f2")), SqlValue::Text(test_id("n2"))])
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
        .sql(origin(), "UPDATE demo_notes SET doc = ? WHERE id = ?", &[SqlValue::Text(test_id("f1")), SqlValue::Text(test_id("n2"))])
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
        db.with_writer(move |conn| conn.execute("DELETE FROM demo_notes WHERE id = ?1", [id])).unwrap().unwrap();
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
    // The schema no longer names `doc` (a rename or a drop that no migration step carried to the references): the
    // sweep cannot tell a rename from a drop, so it keeps the file.
    let fx = reopen(fx, schema(false, false));
    assert_eq!(swept(&fx.db), 0);
    assert_eq!(get(&fx.db, "f_doc").expect("the file is kept").place, Some(place("notes", "n1", "doc")));
    assert!(get(&fx.db, "f_photo").is_some());
    assert!(trash(&fx.db).iter().all(|hash| *hash != hash_of("f_doc")));
}

#[test]
fn a7b_the_sweep_keeps_a_reference_of_an_unknown_collection_and_frees_a_mark() {
    let fx = open();
    let db = &fx.db;
    small(db, "f_moved", "u1");
    small(db, "f_mark", "u1");
    let (moved, mark) = (test_id("f_moved"), test_id("f_mark"));
    let record = test_id("n1");
    db.with_writer(move |conn| {
        conn.execute("INSERT INTO _file_refs (file, collection, record, field) VALUES (?1, 'demo/gone', ?2, 'photo')", [&moved, &record])?;
        conn.execute(
            "INSERT INTO _file_refs (file, collection, record, field) VALUES (?1, 'demo/notes', ?2, '!photo:' || ?1)",
            [&mark, &record],
        )
    })
    .unwrap()
    .unwrap();
    assert_eq!(swept(db), 1, "the unsettled mark goes");
    assert!(get(db, "f_mark").is_none());
    assert!(get(db, "f_moved").is_some(), "a reference of a collection that the schema does not name stays");
}

#[test]
fn b1_a_stray_value_cannot_free_a_file_that_another_record_holds() {
    let fx = open();
    let db = &fx.db;
    let (u1, u2) = (user("u1"), user("u2"));
    small(db, "victim", "u2");
    db.write(&u2, vec![insert("notes", "nv", &[("doc", text(&test_id("victim")))])]).unwrap();
    db.write(&u1, vec![insert("notes", "na", &[])]).unwrap();
    // A path that no capture sees (a data step, a kind change) leaves the id in a field with no reference.
    let (stray, note) = (test_id("victim"), test_id("na"));
    db.with_writer(move |conn| conn.execute("UPDATE demo_notes SET photo = ?1 WHERE id = ?2", [stray, note])).unwrap().unwrap();
    db.write(&u1, vec![set("notes", "na", &[("photo", Value::Null)])]).unwrap();
    let kept = get(db, "victim").expect("the file that nv holds is not freed");
    assert_eq!(kept.place, Some(place("notes", "nv", "doc")));
    assert!(!trash(db).contains(&hash_of("victim")));
    // The twin: the holder of the reference frees the file.
    db.write(&u2, vec![set("notes", "nv", &[("doc", Value::Null)])]).unwrap();
    assert!(get(db, "victim").is_none());
}

#[test]
fn b2_a_file_does_not_move_between_records_in_one_batch() {
    let fx = open();
    let db = &fx.db;
    let u1 = user("u1");
    small(db, "f_a", "u1");
    small(db, "f_b", "u1");
    db.write(&u1, vec![insert("notes", "n1", &[("doc", text(&test_id("f_a")))])]).unwrap();
    let (message, field) =
        refused(db.write(
            &u1,
            vec![set("notes", "n1", &[("doc", text(&test_id("f_b")))]), insert("notes", "n2", &[("doc", text(&test_id("f_a")))])],
        ));
    assert_eq!(field.as_deref(), Some("doc"));
    assert_eq!(message, ONE_ANSWER);
    assert_eq!(get(db, "f_a").expect("the file").place, Some(place("notes", "n1", "doc")));
    assert_eq!(refs(db), 1);
    // The twin: the change alone commits and frees the first file.
    db.write(&u1, vec![set("notes", "n1", &[("doc", text(&test_id("f_b")))])]).unwrap();
    assert!(get(db, "f_a").is_none());
    assert_eq!(get(db, "f_b").expect("the file").place, Some(place("notes", "n1", "doc")));
}

#[test]
fn b3_full_authority_is_held_to_the_limits_of_the_field() {
    let fx = open();
    let db = &fx.db;
    upload(db, "f_big", Some("u2"), 11, "text/plain");
    upload(db, "f_png", None, 3, "image/png");
    db.write_as(&Authority::Full, vec![insert("notes", "n1", &[])]).unwrap();
    let (message, _) = refused(db.write_as(&Authority::Full, vec![set("notes", "n1", &[("doc", text(&test_id("f_big")))])]));
    assert!(message.contains("10 bytes"), "{message}");
    let (message, _) = refused(db.write_as(&Authority::Full, vec![set("notes", "n1", &[("doc", text(&test_id("f_png")))])]));
    assert!(message.contains("text/plain"), "{message}");
    assert_eq!(refs(db), 0);
}

#[test]
fn b6_the_mark_of_a_replaced_file_names_its_field() {
    let fx = open();
    let db = &fx.db;
    let u1 = user("u1");
    small(db, "f_a", "u1");
    small(db, "f_b", "u1");
    db.write(&u1, vec![insert("notes", "n1", &[("doc", text(&test_id("f_a")))])]).unwrap();
    let (session, _) = Scripted::boxed(HookTable::default(), Vec::new());
    let tx = db.transaction(origin(), session).unwrap();
    // A raw copy to another field of the same record, then a record write that replaces the file in `doc`.
    let copy = TxRequest::Sql {
        text: "UPDATE demo_notes SET photo = doc WHERE id = ?".into(),
        params: vec![SqlValue::Text(test_id("n1"))],
        scope: None,
    };
    assert!(matches!(tx.request(copy), TxReply::SqlRows(_)), "the copy runs inside the transaction");
    let replace =
        TxRequest::Write { authority: Authority::User(u1.clone()), ops: vec![set("notes", "n1", &[("doc", text(&test_id("f_b")))])] };
    assert!(matches!(tx.request(replace), TxReply::Written(_)));
    match tx.request(TxRequest::Commit { key: None }) {
        TxReply::Failed(error) => assert_eq!(error.code, "invalid_row"),
        other => panic!("the commit leaves photo with a file that no reference names: {other:?}"),
    }
    assert_eq!(get(db, "f_a").expect("the file").place, Some(place("notes", "n1", "doc")));
}

#[test]
fn b4_a_refused_attach_in_a_transaction_leaves_no_reference_and_the_transaction_goes_on() {
    let fx = open();
    let db = &fx.db;
    let u1 = user("u1");
    small(db, "f_other", "u2");
    small(db, "f_mine", "u1");
    let (session, _) = Scripted::boxed(HookTable::default(), Vec::new());
    let tx = db.transaction(origin(), session).unwrap();
    let write = |ops: Vec<Op>| TxRequest::Write { authority: Authority::User(u1.clone()), ops };
    assert!(matches!(tx.request(write(vec![insert("notes", "n1", &[])])), TxReply::Written(_)));
    match tx.request(write(vec![set("notes", "n1", &[("doc", text(&test_id("f_other")))])])) {
        TxReply::Failed(error) => assert_eq!(error.code, "invalid_row"),
        other => panic!("expected a failure, got {other:?}"),
    }
    assert!(matches!(tx.request(write(vec![set("notes", "n1", &[("doc", text(&test_id("f_mine")))])])), TxReply::Written(_)));
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert_eq!(refs(db), 1);
    assert_eq!(get(db, "f_other").expect("the file").attached_at, None);
    assert_eq!(get(db, "f_mine").expect("the file").place, Some(place("notes", "n1", "doc")));
}

#[test]
fn b5_a_before_hook_that_sets_a_file_field_is_checked_with_the_authority_of_the_op() {
    let fx = open();
    let db = &fx.db;
    let u1 = user("u1");
    small(db, "f_other", "u2");
    small(db, "f_mine", "u1");
    let notes = [name("notes")];
    let sets = |file: &'static str| -> before::Hook {
        Box::new(move |mut record| {
            record.insert("doc".into(), text(&test_id(file)));
            Ok(record)
        })
    };
    let (message, field) = refused(before::write(db, &u1, None, &notes, vec![insert("notes", "n1", &[])], sets("f_other")));
    assert_eq!(field.as_deref(), Some("doc"));
    assert_eq!(message, ONE_ANSWER);
    assert_eq!(refs(db), 0);
    before::write(db, &u1, None, &notes, vec![insert("notes", "n1", &[])], sets("f_mine")).unwrap();
    assert_eq!(get(db, "f_mine").expect("the file").place, Some(place("notes", "n1", "doc")));
}
