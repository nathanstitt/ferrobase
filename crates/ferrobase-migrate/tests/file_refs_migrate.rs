//! A migration that renames or drops a `file` field carries the references of its files (part 1e-2, final review
//! finding 1): the generated file runs through the runner on a database of the data core, and the start sweep after it
//! keeps a renamed file and finds a dropped one gone.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time; the clock of the database is a `TestClock`.
use std::sync::Arc;

use ferrobase_data::files::{FilePlace, FileRecord, FilesAnswer, FilesOp, NewFile};
use ferrobase_data::{
    AppendBatch, BatchSource, CollectionName, Database, DocTarget, DocumentId, Durability, Op, Options, PackageName, Row, RowId, Schema,
    TestClock, Value, test_id, test_user,
};
use ferrobase_migrate::{Decisions, MigrationFile, PackageMigrations, down, generate, read_shape, render, up};
use rusqlite::OptionalExtension;

const NOW: i64 = 1_796_860_800_000;

const RULES: &str = r#""rules": { "read": {}, "create": {}, "update": {}, "delete": {} }"#;

fn package() -> PackageName {
    PackageName::parse("demo").unwrap()
}

/// The schema of the package `app` with one collection `collection` whose `file` field is `field` (none for `None`).
fn schema(collection: &str, field: Option<&str>) -> Schema {
    let file = field.map_or_else(String::new, |field| {
        format!(r#""{field}": {{ "type": "file", "required": false, "public": false, "maxBytes": null, "types": [], "thumbs": [] }},"#)
    });
    let text = format!(
        r#"{{ "formatVersion": 7, "collections": {{ "{collection}": {{
            "fields": {{ {file} "title": {{ "type": "text", "required": false }} }},
            "indexes": [], {RULES} }} }} }}"#
    );
    Schema::from_compiled(&package(), &text).unwrap()
}

/// The schema of the package with one collection `collection`: the `yjs` field `field` (none for `None`), the `file`
/// field `photo` and the text field `title`.
fn yjs_schema(collection: &str, field: Option<&str>) -> Schema {
    let yjs = field.map_or_else(String::new, |field| format!(r#""{field}": {{ "type": "yjs", "required": true, "protectedKeys": [] }},"#));
    let text = format!(
        r#"{{ "formatVersion": 7, "collections": {{ "{collection}": {{
            "fields": {{ {yjs}
                "photo": {{ "type": "file", "required": false, "public": false, "maxBytes": null, "types": [], "thumbs": [] }},
                "title": {{ "type": "text", "required": false }} }},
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
        let dir = ferrobase_testlog::private_tempdir();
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
        let all = PackageMigrations { package: package(), files: self.files.clone(), private_tables: None };
        self.db.with_writer(move |conn| up(conn, &[all]).unwrap()).unwrap();
    }

    /// Runs a hand-written migration with this up section; gives the error of the runner, and keeps the file when it ran.
    fn hand_written(&mut self, up_section: &str) -> Result<(), String> {
        let name = format!("{:04}_hand.sql", self.files.len() + 1);
        let file = MigrationFile::new(name, format!("-- ferrobase migration, format 1\n-- up\n{up_section}\n"));
        let mut files = self.files.clone();
        files.push(file.clone());
        let all = PackageMigrations { package: package(), files, private_tables: None };
        let result = self.db.with_writer(move |conn| up(conn, &[all]).map(|_| ()).map_err(|error| error.to_string())).unwrap();
        if result.is_ok() {
            self.files.push(file);
        }
        result
    }

    /// Reverses the last migration with the runner.
    fn down_one(&mut self) {
        let to = self.files[self.files.len() - 2].name.clone();
        let all = PackageMigrations { package: package(), files: self.files.clone(), private_tables: None };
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

    /// Inserts the rows `records` into `demo/notes` as the user `u1`; each gets a new document.
    fn insert_notes(&self, records: &[&str]) {
        let user = test_user(test_id("u1"), "member");
        for record in records {
            let row: Row = [("id".to_string(), Value::Text(test_id(record)))].into_iter().collect();
            self.db.write(&user, vec![Op::Insert { collection: name("notes"), row }]).unwrap();
        }
    }

    /// The document of the row `record` of `collection` in `field`, from the table of documents.
    fn document(&self, collection: &str, record: &str, field: &str) -> Option<String> {
        let (collection, record, field) = (name(collection).to_string(), test_id(record), field.to_string());
        self.db
            .with_writer(move |conn| {
                conn.query_row(
                    "SELECT id FROM _yjs_documents WHERE collection = ?1 AND record = ?2 AND field = ?3",
                    [collection, record, field],
                    |row| row.get(0),
                )
                .optional()
            })
            .unwrap()
            .unwrap()
    }

    /// The count of rows of each of the four tables of the store.
    fn store_rows(&self) -> [i64; 4] {
        self.db
            .with_writer(|conn| {
                let count = |sql: &str| conn.query_row(sql, [], |row| row.get(0));
                Ok::<_, rusqlite::Error>([
                    count("SELECT COUNT(*) FROM _yjs_documents")?,
                    count("SELECT COUNT(*) FROM _yjs_updates")?,
                    count("SELECT COUNT(*) FROM _yjs_checkpoints")?,
                    count("SELECT COUNT(*) FROM _yjs_versions")?,
                ])
            })
            .unwrap()
            .unwrap()
    }

    /// Appends one update of server code to `document`.
    fn append(&self, document: &str) {
        let batch = AppendBatch {
            document: DocumentId::from(document.to_string()),
            data: b"update".to_vec(),
            source: BatchSource::Server { notify_from: None },
            expect_seq: None,
            version: None,
            database_id: None,
        };
        let appended = self.db.yjs_append(vec![batch]).unwrap();
        assert!(appended.iter().all(|one| one.outcome.is_ok()), "{appended:?}");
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
    CollectionName::parse(&format!("demo/{collection}")).unwrap()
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

/// A hand-written step line is checked before it runs (re-review N1): its collection is of the package of the file, a
/// free names a field that is no `file` column after the SQL of the section, and a move goes from a field that is no
/// longer a `file` column to one that is. A refused step fails the migration, which changes nothing.
#[test]
fn m7_a_step_line_that_does_not_fit_the_tables_is_refused() {
    let mut fx = Fx::new(schema("notes", Some("photo")));
    fx.attach("f1", "notes", "photo");
    let refusals = [
        ("-- This step frees the files of: users.avatar\nSELECT 1;", "of another package"),
        ("-- This step frees the files of: demo/notes.photo\nSELECT 1;", "is still a file field"),
        ("-- This step moves the files of: demo/notes.photo to demo/notes.title\nSELECT 1;", "is still a file field"),
        (
            "-- This step moves the files of: demo/notes.photo to demo/notes.title\n\
             ALTER TABLE demo_notes RENAME COLUMN photo TO old_photo;",
            "is not a file field",
        ),
    ];
    for (section, reason) in refusals {
        let error = fx.hand_written(section).expect_err(section);
        let line = section.lines().next().unwrap();
        assert!(error.contains(line) && error.contains(reason), "{section}: {error}");
        assert_eq!(fx.get("f1").expect("nothing changed").place, place("notes", "photo"), "{section}");
        assert!(fx.trash().is_empty(), "{section}");
    }
}

/// A migration that adds a `yjs` field to a collection with rows (plan 2d-3 Task 6): the generator asks for no backfill,
/// each row gets its own new document id, and the step after the SQL makes the `_yjs_documents` row of each.
#[test]
fn a_migration_that_adds_a_yjs_field_gives_each_row_a_document() {
    let mut fx = Fx::new(schema("notes", None));
    let user = test_user(test_id("u1"), "member");
    for record in ["n1", "n2"] {
        let row: Row = [("id".to_string(), Value::Text(test_id(record)))].into_iter().collect();
        fx.db.write(&user, vec![Op::Insert { collection: name("notes"), row }]).unwrap();
    }
    let with_body = Schema::from_compiled(
        &package(),
        &format!(
            r#"{{ "formatVersion": 7, "collections": {{ "notes": {{
                "fields": {{ "body": {{ "type": "yjs", "required": true, "protectedKeys": [] }},
                             "title": {{ "type": "text", "required": false }} }},
                "indexes": [], {RULES} }} }} }}"#
        ),
    )
    .unwrap();
    // No flag: the generator asks for no backfill.
    fx.migrate(with_body, &[]);
    let rows: Vec<(String, String, Option<String>)> = fx
        .db
        .with_writer(|conn| {
            let mut statement = conn.prepare(
                "SELECT n.id, n.body, d.record FROM demo_notes AS n
                 LEFT JOIN _yjs_documents AS d ON d.id = n.body AND d.collection = 'demo/notes' AND d.field = 'body'
                 ORDER BY n.id",
            )?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap()
        .unwrap();
    assert_eq!(rows.len(), 2);
    for (id, body, record) in &rows {
        assert!(ferrobase_data::is_ulid(body), "{body}");
        assert_eq!(record.as_deref(), Some(id.as_str()), "the document row of {id}");
    }
    assert_ne!(rows[0].1, rows[1].1, "each row has its own document");
    // The down drops the field and its documents (review I4).
    fx.down_one();
    assert_eq!(fx.store_rows(), [0, 0, 0, 0]);
}

/// Review I4: a migration that drops a `yjs` field deletes its documents with their content. A row delete after the drop
/// leaves no document content, and the field can be added again under the same name: each row gets a new document.
#[test]
fn a_dropped_yjs_field_drops_its_documents_and_can_be_added_again() {
    let mut fx = Fx::new(yjs_schema("notes", Some("body")));
    fx.insert_notes(&["n1", "n2"]);
    let first = fx.document("notes", "n2", "body").expect("the document of n2");
    fx.append(&first);
    assert_eq!(fx.store_rows(), [2, 1, 0, 0]);
    fx.migrate(yjs_schema("notes", None), &["--allow-drop", "notes.body"]);
    assert_eq!(fx.store_rows(), [0, 0, 0, 0], "the migration dropped the documents with their content");
    let (mut fx, _) = fx.restart(yjs_schema("notes", None));
    fx.db
        .write(&test_user(test_id("u1"), "member"), vec![Op::Delete { collection: name("notes"), id: RowId::from(test_id("n1")) }])
        .unwrap();
    assert_eq!(fx.store_rows(), [0, 0, 0, 0]);
    // The twin: the field comes back under the same name, with a new document for the row that is left.
    fx.migrate(yjs_schema("notes", Some("body")), &[]);
    let second = fx.document("notes", "n2", "body").expect("a new document of n2");
    assert_ne!(second, first);
    assert_eq!(fx.store_rows(), [1, 0, 0, 0]);
}

/// Review I4: a migration that renames a `yjs` field and its collection moves the documents: the document is found
/// under the new name, with its content, and the down moves it back.
#[test]
fn a_renamed_yjs_field_keeps_its_documents() {
    let mut fx = Fx::new(yjs_schema("notes", Some("body")));
    fx.insert_notes(&["n1"]);
    let document = fx.document("notes", "n1", "body").expect("the document of n1");
    fx.append(&document);
    fx.migrate(yjs_schema("memos", Some("content")), &["--rename", "notes:memos", "--rename", "notes.body:memos.content"]);
    let (mut fx, _) = fx.restart(yjs_schema("memos", Some("content")));
    let target = |collection: &str, field: &str| DocTarget {
        collection: name(collection),
        record: RowId::from(test_id("n1")),
        field: field.to_string(),
    };
    let id = DocumentId::from(document.clone());
    assert_eq!(fx.db.yjs_document_of(&target("memos", "content")).unwrap(), Some(id.clone()));
    assert_eq!(fx.db.yjs_document_of(&target("notes", "body")).unwrap(), None);
    let loaded = fx.db.yjs_load(&id).unwrap();
    assert_eq!((loaded.target, loaded.log), (target("memos", "content"), vec![(1, b"update".to_vec())]));
    fx.down_one();
    assert_eq!(fx.document("notes", "n1", "body"), Some(document));
}

/// Review I3b and I3c: a hand-written step of documents is checked before it runs. A make of the documents names a
/// `yjs` column after the SQL (not a `file` or a text column, whose shape it once shared), and a document id of another
/// row is an error, never a silent skip; a drop names no `yjs` column, and a move goes from no `yjs` column to one. A
/// refused step fails the migration, which changes nothing.
#[test]
fn a_document_step_that_does_not_fit_is_refused() {
    let mut fx = Fx::new(yjs_schema("notes", Some("body")));
    fx.insert_notes(&["n1", "n2"]);
    let (n1, n2) = (test_id("n1"), test_id("n2"));
    let refusals = [
        ("-- This step makes the documents of: demo/notes.photo\nSELECT 1;".to_string(), "is not a yjs field"),
        ("-- This step makes the documents of: demo/notes.title\nSELECT 1;".to_string(), "is not a yjs field"),
        (
            format!(
                "-- This step makes the documents of: demo/notes.body\n\
                 UPDATE demo_notes SET body = (SELECT body FROM demo_notes WHERE id = '{n1}') WHERE id = '{n2}';"
            ),
            "is the id of a document of another row",
        ),
        ("-- This step drops the documents of: demo/notes.body\nSELECT 1;".to_string(), "is still a yjs field"),
        (
            "-- This step moves the documents of: demo/notes.body to demo/notes.title\n\
             ALTER TABLE demo_notes RENAME COLUMN body TO old_body;"
                .to_string(),
            "is not a yjs field",
        ),
    ];
    for (section, reason) in &refusals {
        let error = fx.hand_written(section).expect_err(section);
        let line = section.lines().next().unwrap();
        assert!(error.contains(line) && error.contains(reason), "{section}: {error}");
        assert_eq!(fx.store_rows(), [2, 0, 0, 0], "{section}");
    }
    // The twin: the step on the `yjs` field, with no change, passes and makes nothing new.
    fx.hand_written("-- This step makes the documents of: demo/notes.body\nSELECT 1;").unwrap();
    assert_eq!(fx.store_rows(), [2, 0, 0, 0]);
}

/// The twin of m7: a hand-written rename with its move line passes the checks and keeps the file.
#[test]
fn m8_a_hand_written_rename_with_its_move_line_keeps_the_file() {
    let mut fx = Fx::new(schema("notes", Some("photo")));
    fx.attach("f1", "notes", "photo");
    fx.hand_written(
        "-- This step moves the files of: demo/notes.photo to demo/notes.picture\n\
         ALTER TABLE demo_notes RENAME COLUMN photo TO picture;",
    )
    .unwrap();
    assert_eq!(fx.get("f1").expect("the file").place, place("notes", "picture"));
}
