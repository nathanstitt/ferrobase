//! A migration that renames or drops a `file` field carries the references of its files (part 1e-2, final review
//! finding 1): the generated file runs through the runner on a database of the data core, and the start sweep after it
//! keeps a renamed file and finds a dropped one gone.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time; the clock of the database is a `TestClock`.
use std::sync::Arc;

use ferrobase_data::files::{FilePlace, FileRecord, FilesAnswer, FilesOp, NewFile};
use ferrobase_data::{
    CollectionName, Database, Durability, Op, Options, PackageName, Row, RowId, Schema, TestClock, Value, test_id, test_user,
};
use ferrobase_migrate::{Decisions, MigrationFile, PackageMigrations, down, generate, read_shape, render, up};

const NOW: i64 = 1_796_860_800_000;

const RULES: &str = r#""rules": { "read": {}, "create": {}, "update": {}, "delete": {} }"#;

fn package() -> PackageName {
    PackageName::parse("app").unwrap()
}

/// The schema of the package `app` with one collection `collection` whose `file` field is `field` (none for `None`).
fn schema(collection: &str, field: Option<&str>) -> Schema {
    let file = field.map_or_else(String::new, |field| {
        format!(r#""{field}": {{ "type": "file", "required": false, "public": false, "maxBytes": null, "types": [], "thumbs": [] }},"#)
    });
    let text = format!(
        r#"{{ "formatVersion": 6, "collections": {{ "{collection}": {{
            "fields": {{ {file} "title": {{ "type": "text", "required": false }} }},
            "indexes": [], {RULES} }} }} }}"#
    );
    Schema::from_compiled(&package(), &text).unwrap()
}

fn options() -> Options {
    Options { clock: Arc::new(TestClock::at(NOW)), durability: Durability::Off, ..Options::default() }
}

struct Fx {
    db: Database,
    dir: tempfile::TempDir,
    files: Vec<MigrationFile>,
}

impl Fx {
    /// A database of the data core whose tables the first migration of `schema` makes, through the runner.
    fn new(schema: Schema) -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("data"), schema.clone(), options()).unwrap();
        let mut fx = Fx { db, dir, files: Vec::new() };
        fx.migrate(schema, &[]);
        fx
    }

    /// Generates the next migration to `schema` with these decision flags, and runs it with the runner.
    fn migrate(&mut self, schema: Schema, flags: &[&str]) {
        let decisions = Decisions::from_args(flags).unwrap();
        let name = format!("{:04}_step.sql", self.files.len() + 1);
        let migration = self
            .db
            .with_writer(move |conn| generate(&read_shape(conn).unwrap(), &schema, &package(), &decisions).unwrap().unwrap())
            .unwrap();
        self.files.push(MigrationFile::new(name, render(&migration)));
        let all = PackageMigrations { package: package(), files: self.files.clone() };
        self.db.with_writer(move |conn| up(conn, &[all]).unwrap()).unwrap();
    }

    /// Reverses the last migration with the runner.
    fn down_one(&mut self) {
        let to = self.files[self.files.len() - 2].name.clone();
        let all = PackageMigrations { package: package(), files: self.files.clone() };
        self.db.with_writer(move |conn| down(conn, &all, Some(&to)).unwrap()).unwrap();
        self.files.pop();
    }

    /// Stops the database and starts it with `schema`, then runs the start sweep: its count of freed references.
    fn restart(self, schema: Schema) -> (Fx, usize) {
        let Fx { db, dir, files } = self;
        drop(db);
        let db = Database::open(&dir.path().join("data"), schema, options()).unwrap();
        let swept = match db.files(FilesOp::SweepRefs) {
            Ok(FilesAnswer::Swept(count)) => count,
            other => panic!("the sweep gave {other:?}"),
        };
        (Fx { db, dir, files }, swept)
    }

    fn get(&self, file: &str) -> Option<FileRecord> {
        match self.db.files(FilesOp::Get { id: test_id(file) }) {
            Ok(FilesAnswer::Found(record)) => record,
            other => panic!("get of {file} gave {other:?}"),
        }
    }

    fn trash(&self) -> Vec<String> {
        match self.db.files(FilesOp::TrashPage { limit: 100 }) {
            Ok(FilesAnswer::Hashes(hashes)) => hashes,
            other => panic!("the trash page gave {other:?}"),
        }
    }

    /// Uploads `file` as the user `u1` and attaches it to the record `n1` of `collection` in `field`.
    fn attach(&self, file: &str, collection: &str, field: &str) {
        let new = NewFile {
            id: test_id(file),
            hash: hash_of(file),
            size: 3,
            file_type: "text/plain".into(),
            name: "a.txt".into(),
            owner: Some(test_id("u1").into()),
        };
        assert!(matches!(self.db.files(FilesOp::Create(new)), Ok(FilesAnswer::Created(_))));
        let mut row: Row = Row::new();
        row.insert("id".into(), Value::Text(test_id("n1")));
        row.insert(field.into(), Value::Text(test_id(file)));
        self.db.write(&test_user(test_id("u1"), "member"), vec![Op::Insert { collection: name(collection), row }]).unwrap();
    }
}

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("app/{collection}")).unwrap()
}

fn place(collection: &str, field: &str) -> Option<FilePlace> {
    Some(FilePlace { collection: name(collection), record: RowId::from(test_id("n1")), field: field.into() })
}

fn hash_of(file: &str) -> String {
    let hex: String = file.bytes().map(|byte| format!("{byte:02x}")).collect();
    format!("{hex:0<64}")
}

#[test]
fn m1_a_renamed_file_field_keeps_its_files() {
    let mut fx = Fx::new(schema("notes", Some("photo")));
    fx.attach("f1", "notes", "photo");
    fx.migrate(schema("notes", Some("picture")), &["--rename", "notes.photo:notes.picture"]);
    assert_eq!(fx.get("f1").expect("the file").place, place("notes", "picture"), "the migration moved the reference");
    let (fx, swept) = fx.restart(schema("notes", Some("picture")));
    assert_eq!(swept, 0);
    let file = fx.get("f1").expect("the file stays after the start sweep");
    assert_eq!(file.place, place("notes", "picture"));
    assert!(fx.trash().is_empty());
}

#[test]
fn m2_a_renamed_collection_keeps_its_files() {
    let mut fx = Fx::new(schema("notes", Some("photo")));
    fx.attach("f1", "notes", "photo");
    fx.migrate(schema("memos", Some("photo")), &["--rename", "notes:memos"]);
    let (fx, swept) = fx.restart(schema("memos", Some("photo")));
    assert_eq!(swept, 0);
    assert_eq!(fx.get("f1").expect("the file stays after the start sweep").place, place("memos", "photo"));
    assert!(fx.trash().is_empty());
}

#[test]
fn m3_a_renamed_collection_and_field_keep_their_files_and_the_down_moves_them_back() {
    let mut fx = Fx::new(schema("notes", Some("photo")));
    fx.attach("f1", "notes", "photo");
    fx.migrate(schema("memos", Some("image")), &["--rename", "notes:memos", "--rename", "notes.photo:memos.image"]);
    assert_eq!(fx.get("f1").expect("the file").place, place("memos", "image"));
    fx.down_one();
    let (fx, swept) = fx.restart(schema("notes", Some("photo")));
    assert_eq!(swept, 0);
    assert_eq!(fx.get("f1").expect("the file stays after the down").place, place("notes", "photo"));
}

#[test]
fn m4_a_dropped_file_field_frees_its_files_in_the_migration() {
    let mut fx = Fx::new(schema("notes", Some("photo")));
    fx.attach("f1", "notes", "photo");
    fx.migrate(schema("notes", None), &["--allow-drop", "notes.photo"]);
    assert!(fx.get("f1").is_none(), "the migration freed the file");
    assert_eq!(fx.trash(), vec![hash_of("f1")]);
}

#[test]
fn m5_a_dropped_collection_frees_its_files_in_the_migration() {
    let mut fx = Fx::new(schema("notes", Some("photo")));
    fx.attach("f1", "notes", "photo");
    fx.migrate(schema("memos", None), &["--allow-drop", "notes"]);
    assert!(fx.get("f1").is_none(), "the migration freed the file");
    assert_eq!(fx.trash(), vec![hash_of("f1")]);
}

#[test]
fn m6_the_down_of_an_added_file_field_frees_its_files() {
    let mut fx = Fx::new(schema("notes", None));
    fx.migrate(schema("notes", Some("photo")), &[]);
    let (mut fx, _) = fx.restart(schema("notes", Some("photo")));
    fx.attach("f1", "notes", "photo");
    fx.down_one();
    assert!(fx.get("f1").is_none(), "the down freed the file");
    assert_eq!(fx.trash(), vec![hash_of("f1")]);
}
