//! The private tables of files and their writer ops (part 1e-2, Task 3): `_files`, `_file_refs` and `_file_trash`.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time. The clock of the database is a `TestClock` that only the test
//! moves, and the ids and the bytes are fixed texts.
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::files::{FilePlace, FileRecord, FilesAnswer, FilesOp, NewFile};
use ferrobase_data::{CollectionName, Database, Durability, Options, Origin, PackageName, RowId, Schema, TestClock, test_id};

const SCHEMA: &str = r#"{"formatVersion": 6, "collections": {}}"#;

/// The start of the test clock: 2026-12-10 in milliseconds.
const NOW: i64 = 1_796_860_800_000;

struct Fx {
    db: Database,
    clock: TestClock,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(NOW);
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
    let options = Options { clock: Arc::new(clock.clone()), durability: Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema, options).unwrap();
    Fx { db, clock, _dir: dir }
}

fn origin() -> Origin {
    Origin { request_id: "t".into(), caller: None, depth: 0, chain: Vec::new(), mark: None }
}

fn hash() -> String {
    "a".repeat(64)
}

fn new_file(name: &str, hash: &str) -> NewFile {
    NewFile {
        id: test_id(name).clone(),
        hash: hash.into(),
        size: 3,
        file_type: "text/plain".into(),
        name: "a.txt".into(),
        owner: Some("u1".into()),
    }
}

impl Fx {
    fn create(&self, name: &str, hash: &str) -> FileRecord {
        match self.db.files(FilesOp::Create(new_file(name, hash))) {
            Ok(FilesAnswer::Created(record)) => record,
            other => panic!("create of {name} gave {other:?}"),
        }
    }

    fn get(&self, name: &str) -> Option<FileRecord> {
        match self.db.files(FilesOp::Get { id: test_id(name).clone() }) {
            Ok(FilesAnswer::Found(record)) => record,
            other => panic!("get of {name} gave {other:?}"),
        }
    }

    fn trash(&self) -> Vec<String> {
        match self.db.files(FilesOp::TrashPage { limit: 10 }) {
            Ok(FilesAnswer::Hashes(hashes)) => hashes,
            other => panic!("the trash page gave {other:?}"),
        }
    }

    /// A reference row, as Task 4 writes it: the one place that a test writes the table.
    fn attach(&self, name: &str) {
        let id = test_id(name).clone();
        self.db
            .with_writer(move |conn| {
                conn.execute("INSERT INTO _file_refs (file, collection, record, field) VALUES (?1, 'notes', 'r1', 'photo')", [id])
            })
            .unwrap()
            .unwrap();
    }

    fn count(&self, table: &'static str) -> i64 {
        self.db
            .read_for_tests(move |conn| match table {
                "_files" => conn.query_row("SELECT count(*) FROM _files", [], |row| row.get(0)),
                _ => conn.query_row("SELECT count(*) FROM _file_trash", [], |row| row.get(0)),
            })
            .unwrap()
    }
}

#[test]
fn r1_create_and_get() {
    let fx = open();
    let record = fx.create("f1", &hash());
    assert_eq!(record.id, test_id("f1").clone());
    assert_eq!((record.size, record.file_type.as_str(), record.name.as_str()), (3, "text/plain", "a.txt"));
    assert_eq!(record.owner, Some("u1".into()));
    assert_eq!(record.hash, hash());
    assert_eq!(record.created_at, NOW);
    assert_eq!((record.attached_at, record.public, record.place.clone()), (None, false, None));
    assert_eq!(fx.get("f1"), Some(record));
    assert_eq!(fx.get("nope"), None);
}

#[test]
fn r2_a_bad_hash_is_refused() {
    let fx = open();
    for bad in ["a".repeat(63), "A".repeat(64), format!("{}/", "a".repeat(63))] {
        let error = fx.db.files(FilesOp::Create(new_file("f1", &bad))).unwrap_err();
        assert_eq!(error.code, "invalid_row", "{bad}");
    }
    assert_eq!(fx.count("_files"), 0);
    let too_big = NewFile { size: u64::MAX, ..new_file("f1", &hash()) };
    assert_eq!(fx.db.files(FilesOp::Create(too_big)).unwrap_err().code, "invalid_row");
    // The twin: a good hash makes the row.
    fx.create("f1", &hash());
    assert_eq!(fx.count("_files"), 1);
}

#[test]
fn r3_delete_unattached() {
    let fx = open();
    fx.create("f1", &hash());
    assert_eq!(fx.db.files(FilesOp::DeleteUnattached { id: test_id("f1").clone() }).unwrap(), FilesAnswer::Deleted);
    assert_eq!(fx.get("f1"), None);
    assert_eq!(fx.trash(), vec![hash()]);
    assert_eq!(fx.db.files(FilesOp::DeleteUnattached { id: test_id("f1").clone() }).unwrap_err().code, "not_found");
    // An attached file is a conflict and stays.
    fx.create("f2", &"b".repeat(64));
    fx.attach("f2");
    assert_eq!(fx.db.files(FilesOp::DeleteUnattached { id: test_id("f2").clone() }).unwrap_err().code, "conflict");
    let kept = fx.get("f2").unwrap();
    let place = kept.place.unwrap();
    assert_eq!(
        (place.collection.to_string(), place.record.to_string(), place.field),
        ("notes".to_string(), "r1".to_string(), "photo".to_string())
    );
    assert_eq!(fx.trash(), vec![hash()]);
}

#[test]
fn r4_trim_deletes_old_unattached_rows() {
    let fx = open();
    fx.clock.advance(Duration::from_millis(1_000));
    fx.create("old", &"1".repeat(64));
    fx.clock.advance(Duration::from_millis(1_000));
    fx.create("held", &"2".repeat(64));
    fx.attach("held");
    fx.clock.advance(Duration::from_millis(1_000));
    fx.create("new", &"3".repeat(64));
    assert_eq!(fx.db.files(FilesOp::Trim { before: NOW + 2_500 }).unwrap(), FilesAnswer::Trimmed(1));
    assert_eq!(fx.get("old"), None);
    assert!(fx.get("held").is_some() && fx.get("new").is_some());
    assert_eq!(fx.trash(), vec!["1".repeat(64)]);
}

#[test]
fn r5_intent_trash_and_use() {
    let fx = open();
    let h = hash();
    assert_eq!(fx.db.files(FilesOp::Intent { hash: h.clone() }).unwrap(), FilesAnswer::Done);
    assert_eq!(fx.db.files(FilesOp::Intent { hash: h.clone() }).unwrap(), FilesAnswer::Done);
    assert_eq!(fx.count("_file_trash"), 1);
    assert_eq!(fx.db.files(FilesOp::HashInUse { hash: h.clone() }).unwrap(), FilesAnswer::InUse(false));
    fx.create("f1", &h);
    assert_eq!(fx.db.files(FilesOp::HashInUse { hash: h.clone() }).unwrap(), FilesAnswer::InUse(true));
    assert_eq!(fx.trash(), vec![h.clone()], "the twin: the trash is not empty before");
    assert_eq!(fx.db.files(FilesOp::TrashDone { hash: h }).unwrap(), FilesAnswer::Done);
    assert_eq!(fx.trash(), Vec::<String>::new());
    assert_eq!(fx.db.files(FilesOp::SweepRefs).unwrap(), FilesAnswer::Swept(0));
}

#[test]
fn r6_raw_sql_cannot_reach_the_tables() {
    let fx = open();
    for text in ["SELECT count(*) FROM _files", "SELECT count(*) FROM _file_refs", "SELECT count(*) FROM _file_trash", "DELETE FROM _files"]
    {
        let error = fx.db.sql(origin(), text, &[]).unwrap_err();
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
    }
}

/// One rule for "a public file that a record holds" (final review of 1e-2, finding 6): the HTTP routes and `files.url`
/// of server code both ask it. A place that is a replace mark holds nothing, whatever the flag and the attach time say.
#[test]
fn r7_a_public_file_is_one_that_a_public_field_of_a_record_holds() {
    let place = |field: &str| FilePlace {
        collection: CollectionName::parse("demo/notes").unwrap(),
        record: RowId::from(test_id("n1")),
        field: field.into(),
    };
    let record = |public: bool, attached_at: Option<i64>, place: Option<FilePlace>| FileRecord {
        id: test_id("f1"),
        hash: "a".repeat(64),
        size: 1,
        file_type: "text/plain".into(),
        name: "a.txt".into(),
        owner: None,
        public,
        created_at: NOW,
        attached_at,
        place,
    };
    assert!(record(true, Some(NOW), Some(place("photo"))).is_public_and_held());
    assert!(!record(false, Some(NOW), Some(place("photo"))).is_public_and_held(), "a private field");
    assert!(!record(true, None, None).is_public_and_held(), "no place");
    let mark = format!("!photo:{}", test_id("f1"));
    assert!(place(&mark).is_mark());
    assert!(!record(true, Some(NOW), Some(place(&mark))).is_public_and_held(), "a mark holds nothing");
}
