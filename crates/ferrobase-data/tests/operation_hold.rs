//! One hold of the writer for an operation (plan 4c, Task 6, ruling 17, a security task): `Database::operation` runs its
//! work in the system scope, installs the next schema and record layer, and calls the swap before the writer takes the
//! next command. Facts B1 (Q1) and B7 (Q7) are here too.
//!
//! Test rules: no sleep, no poll, no time bound (`HANG_GUARD` is a wait that only a failure reaches), no random input.
//! Each SQL text is a static text with bound values.
use std::{
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use ferrobase_data::files::{FilesAnswer, FilesOp, NewFile};
use ferrobase_data::{
    AuthGuard, Authority, CollectionName, Commit, Database, Durability, NextGeneration, Op, OperationError, Options, PackageAccess,
    PackageName, Peers, Row, Schema, TestClock, User, Value, WriteError, WriterEnd, WriterError, database_file, test_id, test_user,
};
use rusqlite::{Connection, OptionalExtension, params};

/// A wait for an event that does not come within this time is a hang: the test fails.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The start of the test clock: 2026-12-10 in milliseconds.
const NOW: i64 = 1_796_860_800_000;

const ALLOW: &str = r#""rules": { "read": {}, "create": {}, "update": {}, "delete": {} }"#;

const NOTES_DDL: &str = r#"
    CREATE TABLE "demo_notes" ("id" TEXT PRIMARY KEY, "title" TEXT, "_version" INTEGER NOT NULL DEFAULT 1,
        "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
    CREATE INDEX "ix_demo_notes:_seq" ON "demo_notes" ("_seq");
"#;

/// The table that an operation makes.
const TAGS_DDL: &str = r#"
    CREATE TABLE "demo_tags" ("id" TEXT PRIMARY KEY, "label" TEXT, "_version" INTEGER NOT NULL DEFAULT 1,
        "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
    CREATE INDEX "ix_demo_tags:_seq" ON "demo_tags" ("_seq");
"#;

/// `extra/items` and its trigger, which writes the table of `demo`: the record layer of `extra` judges it.
const ITEMS_DDL: &str = r#"
    CREATE TABLE "demo_notes" ("id" TEXT PRIMARY KEY, "title" TEXT, "_version" INTEGER NOT NULL DEFAULT 1,
        "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
    CREATE INDEX "ix_demo_notes:_seq" ON "demo_notes" ("_seq");
    CREATE TABLE "extra_items" ("id" TEXT PRIMARY KEY, "title" TEXT, "_version" INTEGER NOT NULL DEFAULT 1,
        "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
    CREATE INDEX "ix_extra_items:_seq" ON "extra_items" ("_seq");
    CREATE TRIGGER "extra_items_copy" AFTER INSERT ON "extra_items" BEGIN
        INSERT INTO "demo_notes" ("id", "title") VALUES ('7' || substr(NEW."id", 2), NEW."title");
    END;
"#;

/// The table of `extra/docs` with its file field, which an operation makes.
const DOCS_DDL: &str = r#"
    CREATE TABLE "extra_docs" ("id" TEXT PRIMARY KEY, "doc" TEXT CHECK (length("doc") = 26), "_version" INTEGER NOT NULL DEFAULT 1,
        "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
    CREATE INDEX "ix_extra_docs:_seq" ON "extra_docs" ("_seq");
"#;

/// The private tables of the fixture guard, a secret of `demo` and one of `other`, and a search index of `demo_notes`.
const PRIVATE_DDL: &str = r#"
    CREATE TABLE "_secrets" ("key" TEXT PRIMARY KEY NOT NULL, "value" BLOB NOT NULL) STRICT;
    CREATE TABLE "_changes" ("n" INTEGER PRIMARY KEY AUTOINCREMENT, "user" TEXT NOT NULL, "kind" TEXT NOT NULL) STRICT;
    CREATE TABLE "_marks" ("seq" INTEGER PRIMARY KEY NOT NULL, "session" TEXT NOT NULL, "actor" TEXT NOT NULL,
        "user" TEXT NOT NULL, "at" INTEGER NOT NULL) STRICT;
    INSERT INTO "_secrets" ("key", "value") VALUES ('pkg.demo.key', x'01'), ('pkg.other.key', x'02');
    CREATE VIRTUAL TABLE "_demo_notes:fts" USING fts5("title", content = 'demo_notes');
"#;

const GUARD: AuthGuard = AuthGuard {
    private_tables: &["_secrets", "_changes", "_marks"],
    users_columns: &[],
    changes_table: "_changes",
    trigger_insert_tables: &[],
    marks_table: "_marks",
    triggers: &[],
    trigger_tables: &[],
    trigger_columns: &[],
};

/// The migration of Q1: each step that B1 names, in the system scope after the guard.
const MIGRATION: &str = r#"
    PRAGMA foreign_keys = OFF;
    BEGIN IMMEDIATE;
    CREATE TABLE "demo_tags" ("id" TEXT PRIMARY KEY, "label" TEXT, "_version" INTEGER NOT NULL DEFAULT 1,
        "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
    DELETE FROM "_secrets" WHERE "key" >= 'pkg.demo.' AND "key" < 'pkg.demo/';
    DROP TABLE "_demo_notes:fts";
    COMMIT;
"#;

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

fn address(text: &str) -> CollectionName {
    CollectionName::parse(text).unwrap()
}

fn package_schema(package: &str, collections: &str) -> Schema {
    let text = format!(r#"{{ "formatVersion": 6, "collections": {{ {collections} }} }}"#);
    Schema::from_compiled(&name(package), &text).unwrap()
}

fn text_field(field: &str) -> String {
    format!(r#""{field}": {{ "type": "text", "required": false }}"#)
}

fn collection(short: &str, fields: &str) -> String {
    format!(r#""{short}": {{ "fields": {{ {fields} }}, "indexes": [], {ALLOW} }}"#)
}

/// `demo/notes`.
fn notes_schema() -> Schema {
    package_schema("demo", &collection("notes", &text_field("title")))
}

/// `demo/notes` and `demo/tags`.
fn tags_schema() -> Schema {
    let both = format!("{}, {}", collection("notes", &text_field("title")), collection("tags", &text_field("label")));
    package_schema("demo", &both)
}

/// `demo/notes` and `extra/items`.
fn items_schema() -> Schema {
    let mut schema = notes_schema();
    schema.merge(package_schema("extra", &collection("items", &text_field("title")))).unwrap();
    schema
}

/// `demo/notes` and `extra/docs`, whose field `doc` is a file.
fn docs_schema() -> Schema {
    let file = r#""doc": { "type": "file", "required": false, "public": false, "maxBytes": null, "types": [], "thumbs": [] }"#;
    let mut schema = notes_schema();
    schema.merge(package_schema("extra", &collection("docs", file))).unwrap();
    schema
}

/// `demo` with no peer; `extra`, when given, requires `demo`.
fn access(with_extra: bool) -> Arc<PackageAccess> {
    let mut packages = vec![(name("demo"), Peers::default())];
    if with_extra {
        packages.push((name("extra"), Peers { required: [name("demo")].into(), optional: Default::default() }));
    }
    Arc::new(PackageAccess::new(packages.into_iter().collect()))
}

struct Fx {
    db: Arc<Database>,
    /// What `on_commit` saw, in order: each commit pushes `"commit"`.
    events: Arc<Mutex<Vec<&'static str>>>,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    file: PathBuf,
    _dir: tempfile::TempDir,
}

fn open(schema: Schema, packages: Option<Arc<PackageAccess>>, ddl: &'static str, guard: bool) -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let commits = Arc::new(Mutex::new(Vec::new()));
    let (seen, kept) = (events.clone(), commits.clone());
    let options = Options {
        on_commit: Box::new(move |commit| {
            seen.lock().unwrap().push("commit");
            kept.lock().unwrap().push(commit);
        }),
        clock: Arc::new(TestClock::at(NOW)),
        durability: Durability::Off,
        packages,
        ..Options::default()
    };
    let data = dir.path().join("data");
    let db = Database::open(&data, schema, options).unwrap();
    db.with_writer(move |conn| conn.execute_batch(ddl)).unwrap().unwrap();
    if guard {
        db.with_writer(|conn| conn.execute_batch(PRIVATE_DDL)).unwrap().unwrap();
        db.guard_auth(GUARD).unwrap();
    }
    Fx { db: Arc::new(db), events, commits, file: database_file(&data), _dir: dir }
}

impl Fx {
    /// A plain connection on the file, beside the database: it reads every table, also a private one.
    fn plain(&self) -> Connection {
        ferrobase_data::connection::open(&self.file).unwrap()
    }

    fn tags(&self) -> i64 {
        self.plain().query_row("SELECT count(*) FROM demo_tags", [], |row| row.get(0)).unwrap()
    }

    fn notes(&self) -> i64 {
        self.plain().query_row("SELECT count(*) FROM demo_notes", [], |row| row.get(0)).unwrap()
    }

    fn has_object(&self, object: &str) -> bool {
        self.plain().query_row("SELECT 1 FROM sqlite_schema WHERE name = ?1", params![object], |_| Ok(())).optional().unwrap().is_some()
    }
}

fn member() -> User {
    test_user(test_id("alice"), "member")
}

fn row(id: &str, pairs: &[(&str, Value)]) -> Row {
    let mut row: Row = pairs.iter().map(|(field, value)| ((*field).to_string(), value.clone())).collect();
    row.insert("id".into(), Value::Text(test_id(id)));
    row
}

fn insert_tag(id: &str) -> Op {
    Op::Insert { collection: address("demo/tags"), row: row(id, &[("label", Value::Text("red".into()))]) }
}

/// An operation whose work sends `entered`, makes `demo_tags`, then waits for `release`.
fn held(
    fx: &Fx,
    swap: impl FnOnce() + Send + 'static,
) -> (mpsc::Receiver<()>, mpsc::Sender<()>, std::thread::JoinHandle<Result<i32, OperationError>>) {
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let db = fx.db.clone();
    let op = ferrobase_spawn::spawn_thread(move || {
        db.operation(
            move |conn| {
                entered_tx.send(()).map_err(|error| error.to_string())?;
                conn.execute_batch(TAGS_DDL).map_err(|error| error.to_string())?;
                release_rx.recv().map_err(|error| error.to_string())?;
                Ok(7)
            },
            NextGeneration { schema: tags_schema(), access: None },
            swap,
        )
    });
    (entered, release, op)
}

/// Q1 (fact B1). After the guard, the work of an operation runs each step of a migration: `PRAGMA foreign_keys = OFF`,
/// `BEGIN IMMEDIATE`, the DDL of a package table, a delete of `_secrets` rows and the drop of a search index. After it
/// the foreign keys are on again.
#[test]
fn the_system_scope_runs_a_migration_after_the_guard() {
    let fx = open(notes_schema(), None, NOTES_DDL, true);
    let ran = fx.db.operation(
        |conn| conn.execute_batch(MIGRATION).map_err(|error| error.to_string()),
        NextGeneration { schema: tags_schema(), access: None },
        || {},
    );
    assert!(ran.is_ok(), "{ran:?}");
    let keys: Vec<String> = fx
        .plain()
        .prepare("SELECT key FROM _secrets ORDER BY key")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(keys, ["pkg.other.key"]);
    assert!(fx.has_object("demo_tags"));
    assert!(!fx.has_object("_demo_notes:fts"));
    let on = fx.db.with_writer(|conn| conn.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))).unwrap().unwrap();
    assert_eq!(on, 1, "the writer turns the foreign keys on again");
}

/// Q7 (fact B7). A table that an operation made is captured after the swap: the commit of a write of it has its change.
#[test]
fn a_new_table_is_captured_after_the_swap() {
    let fx = open(notes_schema(), None, NOTES_DDL, false);
    let ran = fx.db.operation(
        |conn| conn.execute_batch(TAGS_DDL).map_err(|error| error.to_string()),
        NextGeneration { schema: tags_schema(), access: None },
        || {},
    );
    assert!(ran.is_ok(), "{ran:?}");
    let written = fx.db.write(&member(), vec![insert_tag("t1")]);
    assert!(written.is_ok(), "{written:?}");
    let commits = fx.commits.lock().unwrap().clone();
    let last = commits.last().expect("the write made a commit");
    assert_eq!(last.changes.len(), 1, "{last:?}");
    assert_eq!(last.changes[0].collection, address("demo/tags"));
    let new = last.changes[0].new.as_ref().expect("the change has its row");
    assert_eq!(new.get("label"), Some(&Value::Text("red".into())));
}

/// H1. A client write sent while the operation holds the writer waits for it, and meets the new schema: it commits into
/// the table that the operation made, and the database serves the new schema.
#[test]
fn a_write_waits_for_the_hold_and_meets_the_new_schema() {
    let fx = open(notes_schema(), None, NOTES_DDL, false);
    let (entered, release, op) = held(&fx, || {});
    entered.recv_timeout(HANG_GUARD).expect("the work of the operation runs");
    let db = fx.db.clone();
    let write = ferrobase_spawn::spawn_thread(move || db.write(&member(), vec![insert_tag("t1")]));
    release.send(()).unwrap();
    let ran = op.join().unwrap();
    assert!(matches!(ran, Ok(7)), "{ran:?}");
    let written = write.join().unwrap();
    assert!(written.is_ok(), "the held write commits: {written:?}");
    assert_eq!(fx.tags(), 1);
    assert!(fx.db.schema().collections.contains_key(&address("demo/tags")));
}

/// H1 twin. The same write sent before the operation names a collection that the schema does not have.
#[test]
fn a_write_before_the_operation_is_unknown() {
    let fx = open(notes_schema(), None, NOTES_DDL, false);
    let written = fx.db.write(&member(), vec![insert_tag("t1")]);
    assert_eq!(written.map_err(|error| error.code()), Err("unknown_collection"));
}

/// H2. A work that fails installs nothing and calls no swap; the writer keeps the old schema.
#[test]
fn a_failed_work_installs_nothing() {
    let fx = open(notes_schema(), Some(access(false)), NOTES_DDL, false);
    let swapped = Arc::new(AtomicBool::new(false));
    let flag = swapped.clone();
    let ran = fx.db.operation(
        |conn| -> Result<(), String> {
            conn.execute_batch(TAGS_DDL).map_err(|error| error.to_string())?;
            Err("boom".to_string())
        },
        NextGeneration { schema: tags_schema(), access: Some(access(true)) },
        move || flag.store(true, Ordering::SeqCst),
    );
    assert!(matches!(&ran, Err(OperationError::Work(message)) if message == "boom"), "{ran:?}");
    assert!(!swapped.load(Ordering::SeqCst), "the swap of a failed work does not run");
    assert!(!fx.db.schema().collections.contains_key(&address("demo/tags")));
    assert!(fx.db.access().is_some_and(|access| !access.is_installed("extra")));
    // The writer has the old schema too: the table that the work made is not a collection.
    let written = fx.db.write(&member(), vec![insert_tag("t1")]);
    assert_eq!(written.map_err(|error| error.code()), Err("unknown_collection"));
}

/// The (number, horizon, commit watch) of the database.
fn numbers(fx: &Fx) -> (u64, u64, u64) {
    (fx.db.seq().unwrap(), fx.db.horizon().unwrap(), *fx.db.commit_wake().borrow())
}

/// An operation whose work changes a row (no `_seq`) moves the number up by 1, and the horizon and the watch follow it,
/// whether the work committed or panicked after the change. The twin: an operation that changes no row moves none.
#[test]
fn an_operation_that_changes_a_row_moves_the_number_the_horizon_and_the_watch() {
    let fx = open(notes_schema(), None, NOTES_DDL, false);
    let s = fx.db.write(&member(), vec![Op::Insert { collection: address("demo/notes"), row: row("n1", &[]) }]).unwrap();
    assert_eq!(numbers(&fx), (s, 0, s));
    let ran = fx.db.operation(|_| Ok(()), NextGeneration { schema: notes_schema(), access: None }, || {});
    assert!(ran.is_ok(), "{ran:?}");
    assert_eq!(numbers(&fx), (s, 0, s), "no row changed");
    let ran = fx.db.operation(
        |conn| conn.execute("UPDATE demo_notes SET title = 'x'", []).map(|_| ()).map_err(|error| error.to_string()),
        NextGeneration { schema: notes_schema(), access: None },
        || {},
    );
    assert!(ran.is_ok(), "{ran:?}");
    assert_eq!(numbers(&fx), (s + 1, s + 1, s + 1));
    let ran = fx.db.operation(
        |conn| -> Result<(), String> {
            conn.execute("UPDATE demo_notes SET title = 'y'", []).unwrap();
            panic!("the work broke after a change");
        },
        NextGeneration { schema: notes_schema(), access: None },
        || {},
    );
    assert!(matches!(ran, Err(OperationError::Writer(WriterError::Panicked(_)))), "{ran:?}");
    assert_eq!(numbers(&fx), (s + 2, s + 2, s + 2));
}

/// A keyed write of a member that the sync hub decided under the generation `stamp` of the writer.
fn stamped_write(db: &Database, key: &str, ops: Vec<Op>, stamp: u64) -> Result<u64, WriteError> {
    let origin = ferrobase_data::Origin::new("stamped".into(), Some(member()));
    let key = ferrobase_data::WriteKey::parse(key).unwrap();
    db.write_keyed_marked_stamped(
        &Authority::User(member()),
        origin,
        Some(&key),
        ops,
        None,
        None,
        ferrobase_data::Decided::generation(Some(stamp)),
    )
    .map(|written| written.seq)
}

/// I1 of the review of Task 12 (controller ruling): a write that the hub decided under an older generation of the writer
/// (its guards ran on the old pool) and that waited behind the hold is refused with `server_busy` after the swap. It is
/// not committed and not stored under its key: the same key, decided again under the new generation, commits.
#[test]
fn a_write_decided_before_the_swap_is_refused_after_it() {
    let fx = open(notes_schema(), None, NOTES_DDL, false);
    let decided = fx.db.write_generation();
    let (entered, release, op) = held(&fx, || {});
    entered.recv_timeout(HANG_GUARD).expect("the work of the operation runs");
    let db = fx.db.clone();
    let write = ferrobase_spawn::spawn_thread(move || stamped_write(&db, "0123456789abcde1", vec![insert_tag("t1")], decided));
    release.send(()).unwrap();
    assert!(matches!(op.join().unwrap(), Ok(7)));
    assert_eq!(write.join().unwrap().map_err(|error| error.code()), Err("server_busy"));
    assert_eq!(fx.tags(), 0, "the refused write is not committed");
    let now = fx.db.write_generation();
    assert_eq!(now, decided + 1, "the operation installed the next generation");
    let again = stamped_write(&fx.db, "0123456789abcde1", vec![insert_tag("t1")], now);
    assert!(again.is_ok(), "the key held no answer: {again:?}");
    assert_eq!(fx.tags(), 1);
}

/// The twin: with no swap (the work fails and installs nothing), the write decided before it commits.
#[test]
fn a_write_decided_before_a_failed_operation_commits() {
    let fx = open(notes_schema(), None, NOTES_DDL, false);
    let decided = fx.db.write_generation();
    let ran = fx.db.operation(
        |_conn| -> Result<(), String> { Err("boom".into()) },
        NextGeneration { schema: tags_schema(), access: None },
        || {},
    );
    assert!(matches!(ran, Err(OperationError::Work(_))), "{ran:?}");
    assert_eq!(fx.db.write_generation(), decided);
    let note = Op::Insert { collection: address("demo/notes"), row: row("n1", &[("title", Value::Text("kept".into()))]) };
    let written = stamped_write(&fx.db, "0123456789abcde2", vec![note], decided);
    assert!(written.is_ok(), "{written:?}");
    assert_eq!(fx.notes(), 1);
}

/// H2 twin. A work that succeeds installs the next generation and calls the swap.
#[test]
fn a_work_that_succeeds_installs_the_next_generation() {
    let fx = open(notes_schema(), Some(access(false)), NOTES_DDL, false);
    let swapped = Arc::new(AtomicBool::new(false));
    let flag = swapped.clone();
    let ran = fx.db.operation(
        |conn| conn.execute_batch(TAGS_DDL).map_err(|error| error.to_string()),
        NextGeneration { schema: tags_schema(), access: Some(access(true)) },
        move || flag.store(true, Ordering::SeqCst),
    );
    assert!(ran.is_ok(), "{ran:?}");
    assert!(swapped.load(Ordering::SeqCst));
    assert!(fx.db.schema().collections.contains_key(&address("demo/tags")));
    assert!(fx.db.access().is_some_and(|access| access.is_installed("extra")));
}

/// H3. The swap runs on the writer before the next command: the held write commits after it.
#[test]
fn swap_runs_before_the_next_command() {
    let fx = open(notes_schema(), None, NOTES_DDL, false);
    let events = fx.events.clone();
    let (entered, release, op) = held(&fx, move || events.lock().unwrap().push("swap"));
    entered.recv_timeout(HANG_GUARD).expect("the work of the operation runs");
    let db = fx.db.clone();
    let write = ferrobase_spawn::spawn_thread(move || db.write(&member(), vec![insert_tag("t1")]));
    release.send(()).unwrap();
    let ran = op.join().unwrap();
    assert!(ran.is_ok(), "{ran:?}");
    let written = write.join().unwrap();
    assert!(written.is_ok(), "{written:?}");
    assert_eq!(*fx.events.lock().unwrap(), ["swap", "commit"]);
}

/// H4. The record layer follows the swap: before, the trigger of `extra/items` cannot write the table of `demo` (no
/// package `extra` is installed); after an operation whose access adds `extra` (it requires `demo`), it can.
#[test]
fn the_record_layer_follows_the_swap() {
    let fx = open(items_schema(), Some(access(false)), ITEMS_DDL, false);
    let insert = |id: &str| Op::Insert { collection: address("extra/items"), row: row(id, &[("title", Value::Text("one".into()))]) };
    match fx.db.write_as(&Authority::Full, vec![insert("i1")]) {
        Err(error @ WriteError::NotAPeer(_)) => assert_eq!(error.code(), "sql_not_a_peer"),
        other => panic!("before the swap the trigger of extra is refused: {other:?}"),
    }
    assert_eq!(fx.notes(), 0);
    let ran = fx.db.operation(|_| Ok(()), NextGeneration { schema: items_schema(), access: Some(access(true)) }, || {});
    assert!(ran.is_ok(), "{ran:?}");
    let written = fx.db.write_as(&Authority::Full, vec![insert("i2")]);
    assert!(written.is_ok(), "after the swap the trigger of extra may write its peer: {written:?}");
    assert_eq!(fx.notes(), 1);
}

/// H5. The swap takes a lock that the thread of the held write took (and let go) before it sent the write: the
/// operation ends and the held write commits.
#[test]
fn swap_takes_no_lock_of_a_waiting_write() {
    let fx = open(notes_schema(), None, NOTES_DDL, false);
    let lock = Arc::new(Mutex::new(0_u32));
    let in_swap = lock.clone();
    let (entered, release, op) = held(&fx, move || *in_swap.lock().unwrap() += 1);
    entered.recv_timeout(HANG_GUARD).expect("the work of the operation runs");
    let (db, in_write) = (fx.db.clone(), lock.clone());
    let (sent_tx, sent) = mpsc::channel();
    let write = ferrobase_spawn::spawn_thread(move || {
        *in_write.lock().unwrap() += 1;
        sent_tx.send(()).unwrap();
        db.write(&member(), vec![insert_tag("t1")])
    });
    sent.recv_timeout(HANG_GUARD).expect("the write thread took the lock");
    release.send(()).unwrap();
    let ran = op.join().unwrap();
    assert!(ran.is_ok(), "{ran:?}");
    let written = write.join().unwrap();
    assert!(written.is_ok(), "{written:?}");
    assert_eq!(*lock.lock().unwrap(), 2);
}

/// The file of `file` with a fixed hash.
fn create_file(db: &Database, file: &str, hash: char) -> String {
    let new = NewFile {
        id: test_id(file),
        hash: hash.to_string().repeat(64),
        size: 3,
        file_type: "text/plain".into(),
        name: "a.txt".into(),
        owner: None,
    };
    match db.files(FilesOp::Create(new)) {
        Ok(FilesAnswer::Created(record)) => record.id,
        other => panic!("create of {file} gave {other:?}"),
    }
}

/// The `_files` rows of `id`, its `_file_refs` rows, and the rows of it that the settle of a commit marked attached.
fn files_of(fx: &Fx, id: &str) -> (i64, i64, i64) {
    let conn = fx.plain();
    let rows = conn.query_row("SELECT count(*) FROM _files WHERE id = ?1", params![id], |row| row.get(0)).unwrap();
    let refs = conn.query_row("SELECT count(*) FROM _file_refs WHERE file = ?1", params![id], |row| row.get(0)).unwrap();
    let attached =
        conn.query_row("SELECT count(*) FROM _files WHERE id = ?1 AND attached_at IS NOT NULL", params![id], |row| row.get(0)).unwrap();
    (rows, refs, attached)
}

/// H6 (ruling 40). A file field of a collection that an operation made keeps its file: the attach after the swap has a
/// `_file_refs` row, and the trim keeps the file. Twin: a file that no row attached is trimmed.
#[test]
fn a_new_file_field_keeps_its_refs() {
    let fx = open(notes_schema(), None, NOTES_DDL, false);
    let ran = fx.db.operation(
        |conn| conn.execute_batch(DOCS_DDL).map_err(|error| error.to_string()),
        NextGeneration { schema: docs_schema(), access: None },
        || {},
    );
    assert!(ran.is_ok(), "{ran:?}");
    let (kept, lost) = (create_file(&fx.db, "f1", 'a'), create_file(&fx.db, "f2", 'b'));
    let attach = Op::Insert { collection: address("extra/docs"), row: row("d1", &[("doc", Value::Text(kept.clone()))]) };
    let written = fx.db.write_as(&Authority::Full, vec![attach]);
    assert!(written.is_ok(), "{written:?}");
    assert_eq!(files_of(&fx, &kept), (1, 1, 1), "the attach of a new file field has its reference, and the commit settles it");
    let trimmed = fx.db.files(FilesOp::Trim { before: NOW + 1 });
    assert!(matches!(trimmed, Ok(FilesAnswer::Trimmed(1))), "{trimmed:?}");
    assert_eq!(files_of(&fx, &kept), (1, 1, 1), "the trim keeps the attached file");
    assert_eq!(files_of(&fx, &lost), (0, 0, 0), "the trim removes the file that no row attached");
}

/// H7 (fact B1, the twin of Q1). A plain writer closure cannot turn the foreign keys off after the guard; the same text
/// in the work of an operation can.
#[test]
fn a_plain_writer_closure_cannot_migrate_after_the_guard() {
    let fx = open(notes_schema(), None, NOTES_DDL, true);
    let plain = fx.db.with_writer(|conn| conn.execute_batch("PRAGMA foreign_keys = OFF").map_err(|error| error.to_string())).unwrap();
    assert!(plain.is_err(), "a plain closure is refused: {plain:?}");
    let ran = fx.db.operation(
        |conn| conn.execute_batch("PRAGMA foreign_keys = OFF").map_err(|error| error.to_string()),
        NextGeneration { schema: notes_schema(), access: None },
        || {},
    );
    assert!(ran.is_ok(), "{ran:?}");
}

/// H8. An operation called from the writer thread is refused: it would wait for itself.
#[test]
fn an_operation_from_the_writer_thread_is_refused() {
    let fx = open(notes_schema(), None, NOTES_DDL, false);
    let inner = fx.db.clone();
    let refused = fx
        .db
        .with_writer(move |_| {
            let ran = inner.operation(|_| Ok(()), NextGeneration { schema: tags_schema(), access: None }, || {});
            matches!(ran, Err(OperationError::Writer(WriterError::OnWriterThread)))
        })
        .unwrap();
    assert!(refused);
    assert!(!fx.db.schema().collections.contains_key(&address("demo/tags")));
}

/// Fix round 1, item 1. The work commits, then the columns of the new schema cannot be read (the work left an
/// authorizer that refuses `PRAGMA table_info`): the writer must not serve the new tables with the old columns. It
/// stops, the operation gets `Stopped`, and no swap runs.
#[test]
fn a_column_read_that_fails_after_the_commit_stops_the_writer() {
    let fx = open(notes_schema(), None, NOTES_DDL, false);
    let swapped = Arc::new(AtomicBool::new(false));
    let flag = swapped.clone();
    let ran = fx.db.operation(
        |conn| {
            conn.execute_batch(TAGS_DDL).map_err(|error| error.to_string())?;
            conn.authorizer(Some(|context: rusqlite::hooks::AuthContext<'_>| match context.action {
                rusqlite::hooks::AuthAction::Pragma { pragma_name, .. } if pragma_name.eq_ignore_ascii_case("table_info") => {
                    rusqlite::hooks::Authorization::Deny
                }
                _ => rusqlite::hooks::Authorization::Allow,
            }));
            Ok(())
        },
        NextGeneration { schema: tags_schema(), access: None },
        move || flag.store(true, Ordering::SeqCst),
    );
    assert!(matches!(ran, Err(OperationError::Writer(WriterError::Stopped))), "{ran:?}");
    assert_eq!(fx.db.wait_for_writer_end(), WriterEnd::Died);
    assert!(!swapped.load(Ordering::SeqCst), "a writer that stops does not swap");
    assert!(fx.has_object("demo_tags"), "the work committed");
}

/// Fix round 1, item 2. A reader takes the schema and the access from one snapshot: after an operation both are new.
/// They are one value behind one lock, so a reader cannot see the new schema with the old access (by construction).
#[test]
fn a_reader_takes_the_schema_and_the_access_together() {
    let fx = open(items_schema(), Some(access(false)), ITEMS_DDL, false);
    let (schema, before) = fx.db.served();
    assert!(schema.collections.contains_key(&address("extra/items")));
    assert!(before.is_some_and(|access| !access.is_installed("extra")));
    let ran = fx.db.operation(|_| Ok(()), NextGeneration { schema: tags_schema(), access: Some(access(true)) }, || {});
    assert!(ran.is_ok(), "{ran:?}");
    let (schema, after) = fx.db.served();
    assert!(schema.collections.contains_key(&address("demo/tags")));
    assert!(after.is_some_and(|access| access.is_installed("extra")));
}
