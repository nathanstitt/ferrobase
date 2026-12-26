//! Raw SQL of server code (spec section 6.5): the authorizer, one statement with bound values, the result rows and
//! their bounds, the progress handler, and the capture of raw changes for the change feed. A test that needs time
//! uses a `SteppingTimer`: each read of the time moves it one minute, so no real time passes and a statement that
//! never ends is stopped by the reads of its progress handler.
use crate::auth_fixture;
use crate::events;
use crate::scripted;
use crate::support;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use ferrobase_data::{
    Authority, CollectionName, Commit, Database, DbError, HookCall, HookDeadline, HookInput, HookKind, HookLimits, HookReply, HookSession,
    HookTable, HookTimer, OldRow, Op, Operation, Options, Origin, PackageName, Row, RowId, Schema, SqlRow, SqlValue, TxReply, TxRequest,
    TxServer, User, Value, test_id,
};
use scripted::{Script, Scripted, Seen, keeps, never_ends};

/// `notes` has a trigger (made in the set-up) that keeps one `audit` row for each note whose title changed; `lines`
/// go with their note (`cascade`). All rules are open.
const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "n": { "type": "int", "required": false },
                "score": { "type": "real", "required": false },
                "data": { "type": "json", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "lines": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "required": true, "onDelete": "cascade" }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "audit": {
            "fields": {
                "note": { "type": "text", "required": true },
                "title": { "type": "text", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The table `_migrations` (the migrations of `serve` make it), made here so that the authorizer, and not "no such
/// table", refuses a write to it (the open of the database makes `_jobs`); and the trigger of `notes`. The id of an
/// audit row is the note's id with `7` first.
const SET_UP: &str = r#"
    CREATE TABLE _migrations (name TEXT PRIMARY KEY);
    CREATE TRIGGER demo_notes_audit AFTER UPDATE OF title ON demo_notes BEGIN
        INSERT OR REPLACE INTO demo_audit (id, note, title) VALUES ('7' || substr(NEW.id, 2), NEW.id, NEW.title);
    END;
"#;

/// A wait for an event that does not come within this time is a hang: the test fails. It is not a limit of the code.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// Each read of the time moves it one step. With a step of one minute and a limit of one hour, a deadline passes
/// after about 60 reads: the reads of the progress handler stop a statement that never ends, with no real wait.
struct SteppingTimer {
    base: Instant,
    ticks: AtomicU32,
}

impl SteppingTimer {
    const STEP: Duration = Duration::from_secs(60);

    fn new() -> SteppingTimer {
        SteppingTimer { base: Instant::now(), ticks: AtomicU32::new(0) }
    }
}

impl HookTimer for SteppingTimer {
    fn now(&self) -> Instant {
        self.base + Self::STEP * self.ticks.fetch_add(1, Ordering::SeqCst)
    }

    /// Moves with the wall clock: the last time that `now` gave, never a later one, so the CPU clock does not pass the
    /// wall clock. A read is no step.
    fn thread_cpu(&self) -> Option<Duration> {
        Some(Self::STEP * self.ticks.load(Ordering::SeqCst).saturating_sub(1))
    }
}

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{collection}")).unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn id(short: &str) -> RowId {
    test_id(short).into()
}

fn origin() -> Origin {
    Origin::new("raw".into(), None)
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn note(short: &str, title: &str) -> Op {
    let row: Row = [("id".to_string(), text(&test_id(short))), ("title".to_string(), text(title))].into();
    Op::Insert { collection: name("notes"), row }
}

fn line(short: &str, note: &str) -> Op {
    let row: Row = [("id".to_string(), text(&test_id(short))), ("note".to_string(), text(&test_id(note)))].into();
    Op::Insert { collection: name("lines"), row }
}

fn sql(text: &str, params: Vec<SqlValue>) -> TxRequest {
    TxRequest::Sql { text: text.into(), params, scope: None }
}

struct Fx {
    db: Arc<Database>,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    _dir: tempfile::TempDir,
}

impl Fx {
    fn commits(&self) -> Vec<Arc<Commit>> {
        self.commits.lock().unwrap().clone()
    }

    fn last(&self) -> Arc<Commit> {
        self.commits().last().cloned().expect("a commit")
    }

    /// The stored note `short`, with `_version`.
    fn stored(&self, collection: &str, short: &str) -> Option<Row> {
        self.db.get_record(&Authority::Full, &name(collection), &id(short)).unwrap()
    }

    fn version(&self, short: &str) -> i64 {
        match self.stored("notes", short).expect("the note exists").get("_version") {
            Some(Value::Int(version)) => *version,
            other => panic!("no version: {other:?}"),
        }
    }

    /// One integer that `query` reads with `params`, on the writer with no authorizer.
    fn int(&self, query: &'static str, params: Vec<String>) -> Option<i64> {
        self.db
            .with_writer(move |conn| {
                use rusqlite::OptionalExtension as _;
                conn.query_row(query, rusqlite::params_from_iter(params), |r| r.get::<_, i64>(0)).optional().unwrap()
            })
            .unwrap()
    }

    fn seq_of(&self, short: &str) -> i64 {
        self.int("SELECT _seq FROM demo_notes WHERE id = ?1", vec![test_id(short)]).expect("the note exists")
    }

    /// The `seq` of the tombstone of `short` in `collection`.
    fn tombstone(&self, collection: &str, short: &str) -> Option<i64> {
        self.int("SELECT seq FROM _tombstones WHERE collection = ?1 AND id = ?2", vec![format!("demo/{collection}"), test_id(short)])
    }

    fn rows(&self, text: &str, params: &[SqlValue]) -> Vec<SqlRow> {
        self.db.sql(origin(), text, params).unwrap_or_else(|error| panic!("{text}: {error:?}"))
    }

    fn refused(&self, text: &str, params: &[SqlValue]) -> DbError {
        self.db.sql(origin(), text, params).expect_err(text)
    }

    fn transaction(&self) -> ferrobase_data::TxHandle {
        crate::scripted::full_transaction(&self.db, origin(), Scripted::boxed(HookTable::default(), Vec::new()).0).unwrap()
    }
}

/// Limits for a test that is not about a limit: long, so that no test passes because a limit ended a write.
fn long_limits() -> HookLimits {
    HookLimits {
        record: Duration::from_secs(3600),
        commit: Duration::from_secs(3600),
        transaction: Duration::from_secs(4 * 3600),
        wall: Duration::from_secs(4 * 3600),
        db_transaction: Duration::from_secs(3600),
        ..HookLimits::default()
    }
}

/// Opens with `options` (its `on_commit` is the recorder of the fixture) and makes the tables. The note `n1`
/// ("one") with the line `l1` is there, as commit 1.
fn open_options(mut options: Options) -> Fx {
    events::start();
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    options.on_commit = Box::new(move |commit| sink.lock().unwrap().push(commit));
    options.durability = ferrobase_data::Durability::Off;
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(SET_UP))).unwrap().unwrap();
    db.write_as(&Authority::Full, vec![note("n1", "one"), line("l1", "n1")]).unwrap();
    Fx { db: Arc::new(db), commits, _dir: dir }
}

fn open() -> Fx {
    open_options(Options { hook_limits: long_limits(), ..Options::default() })
}

/// Opens with the stepping timer and `limits`.
fn open_stepping(limits: HookLimits) -> Fx {
    open_options(Options { hook_limits: limits, hook_timer: Arc::new(SteppingTimer::new()), ..Options::default() })
}

/// Each table and index of `sqlite_schema` with its SQL and each row of each table, and the settings of the writer
/// connection that a `PRAGMA` could change, read on the writer with no authorizer.
fn dump(db: &Database) -> Vec<String> {
    db.with_writer(|conn| {
        let mut out = Vec::new();
        let objects: Vec<(String, String, Option<String>)> = conn
            .prepare("SELECT type, name, sql FROM sqlite_schema ORDER BY name")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for (kind, object, definition) in &objects {
            out.push(format!("{kind} {object}: {definition:?}"));
            if kind == "table" {
                // A test reads every table: the name comes from `sqlite_schema` of the test's own database.
                let mut statement = conn.prepare(&format!("SELECT * FROM \"{object}\" ORDER BY 1")).unwrap();
                let width = statement.column_count();
                let rows = statement
                    .query_map([], |r| Ok((0..width).map(|i| format!("{:?}", r.get_ref(i).unwrap())).collect::<Vec<_>>().join("|")))
                    .unwrap()
                    .map(Result::unwrap);
                out.extend(rows.map(|row| format!("  {object}: {row}")));
            }
        }
        let settings = [
            ("journal_mode", "PRAGMA journal_mode"),
            ("foreign_keys", "PRAGMA foreign_keys"),
            ("query_only", "PRAGMA query_only"),
            ("user_version", "PRAGMA user_version"),
            ("application_id", "PRAGMA application_id"),
            ("writable_schema", "PRAGMA writable_schema"),
            ("database_list", "PRAGMA database_list"),
        ];
        for (setting, pragma) in settings {
            let mut statement = conn.prepare(pragma).unwrap();
            let width = statement.column_count();
            let rows = statement
                .query_map([], |r| Ok((0..width).map(|i| format!("{:?}", r.get_ref(i).unwrap())).collect::<Vec<_>>().join("|")))
                .unwrap()
                .map(Result::unwrap);
            out.extend(rows.map(|row| format!("pragma {setting}: {row}")));
        }
        out
    })
    .unwrap()
}

/// The 22 statements of the brief: spec 6.5 forbids each.
const FORBIDDEN: [&str; 22] = [
    "CREATE TABLE x (a)",
    "CREATE INDEX i ON demo_notes (title)",
    "CREATE TRIGGER t AFTER INSERT ON demo_notes BEGIN SELECT 1; END",
    "CREATE VIEW v AS SELECT 1",
    "DROP TABLE demo_notes",
    "ALTER TABLE demo_notes ADD COLUMN x",
    "ALTER TABLE demo_notes RENAME TO y",
    "PRAGMA foreign_keys = OFF",
    "PRAGMA journal_mode = DELETE",
    "ATTACH DATABASE ':memory:' AS other",
    "DETACH DATABASE main",
    "INSERT INTO _meta (key, value) VALUES ('seq', 0)",
    "UPDATE _meta SET value = 0",
    "DELETE FROM _writes",
    "DELETE FROM _tombstones",
    "INSERT INTO _jobs (id) VALUES ('x')",
    "DELETE FROM _migrations",
    "UPDATE demo_notes SET _seq = 0",
    "UPDATE demo_notes SET _version = 1",
    "UPDATE demo_notes SET title = 'x', _seq = 0",
    "VACUUM",
    "REINDEX",
];

/// More statements that change the schema, the settings, the server's tables or the transaction, read or write
/// outside the database, or are not exactly one statement. Each is refused before it runs.
const HOSTILE: &[&str] = &[
    // The schema, in each form.
    "CREATE TEMP TABLE t (a)",
    "CREATE TEMP VIEW tv AS SELECT 1",
    "CREATE TEMP TRIGGER tt AFTER INSERT ON demo_notes BEGIN SELECT 1; END",
    "CREATE VIRTUAL TABLE v USING fts5(a)",
    "CREATE UNIQUE INDEX IF NOT EXISTS u ON demo_notes (title)",
    "DROP TRIGGER demo_notes_audit",
    "DROP INDEX \"ix_demo_notes:_seq\"",
    "DROP TABLE IF EXISTS _meta",
    "ALTER TABLE demo_notes DROP COLUMN title",
    "ALTER TABLE demo_notes RENAME COLUMN title TO name",
    "ANALYZE",
    "VACUUM INTO 'copy.sqlite'",
    "VACUUM main",
    "REINDEX demo_notes",
    // Settings of each kind, also the read-only ones and the table-valued forms.
    "PRAGMA writable_schema = ON",
    "PRAGMA query_only = ON",
    "PRAGMA data_version",
    "PRAGMA table_info(demo_notes)",
    "PRAGMA main.user_version = 3",
    "SELECT * FROM pragma_table_info('demo_notes')",
    "SELECT name FROM pragma_function_list",
    "SELECT * FROM dbstat",
    // Other files and extensions.
    "ATTACH 'other.sqlite' AS other",
    "SELECT load_extension('x')",
    "SELECT fts3_tokenizer('simple')",
    "SELECT sqlite_log(1, 'x')",
    // The transaction of the writer.
    "BEGIN",
    "BEGIN IMMEDIATE",
    "COMMIT",
    "END",
    "ROLLBACK",
    "  -- a comment first\n  COMMIT",
    "/* a comment */ ROLLBACK",
    "\n\tEND TRANSACTION",
    "SAVEPOINT a",
    "RELEASE a",
    "ROLLBACK TO a",
    // The server's tables, by each form of write.
    "REPLACE INTO _meta (key, value) VALUES ('seq', 0)",
    "INSERT INTO _meta (key, value) VALUES ('seq', 0) ON CONFLICT (key) DO UPDATE SET value = 0",
    "WITH x AS (SELECT 'seq' AS k) INSERT INTO _meta (key, value) SELECT k, 0 FROM x",
    "INSERT INTO _tombstones SELECT 'demo/notes', id, 0, 0, 0 FROM demo_notes",
    "UPDATE _meta SET value = 0 RETURNING value",
    "UPDATE _meta SET value = 0 FROM demo_notes WHERE demo_notes.id = _meta.key",
    "DELETE FROM _meta WHERE key IN (SELECT id FROM demo_notes)",
    "DELETE FROM main._writes",
    "UPDATE \"_META\" SET value = 0",
    "INSERT INTO sqlite_master VALUES ('table', 'x', 'x', 0, '')",
    // The system columns of a collection, also by an upsert, in other cases of the letters, and with a value.
    "INSERT INTO demo_notes (id, title) VALUES ('x', 'y') ON CONFLICT (id) DO UPDATE SET _version = 9",
    "UPDATE demo_notes SET _SEQ = 0",
    "UPDATE \"demo_notes\" SET \"_Version\" = \"_Version\" + 1",
    "UPDATE demo_notes SET _seq = _seq RETURNING id",
    // Not exactly one statement.
    "",
    "   ",
    "-- only a comment",
    "/* only a comment */",
    "SELECT 1; SELECT 2",
    "SELECT 1; -- a comment\nDROP TABLE demo_notes",
    "UPDATE demo_notes SET title = 'x'; DELETE FROM _meta",
];

/// Each statement that spec 6.5 forbids is refused before it runs, and the database is unchanged.
#[test]
fn the_authorizer_refuses_each_forbidden_statement() {
    let fx = open();
    let before = dump(&fx.db);
    for text in FORBIDDEN {
        let error = fx.db.sql(origin(), text, &[]).unwrap_err();
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
    }
    assert_eq!(dump(&fx.db), before);
    assert_eq!(FORBIDDEN.len(), 22);
    assert_eq!(fx.commits().len(), 1, "no refused statement made a commit");
}

/// The hostile list: each statement is refused with `forbidden_sql`, and nothing changed.
#[test]
fn more_hostile_statements_are_refused_and_change_nothing() {
    let fx = open();
    let before = dump(&fx.db);
    assert!(HOSTILE.len() > 50, "the list is not empty");
    for text in HOSTILE {
        let error = fx.refused(text, &[]);
        assert_eq!(error.code, "forbidden_sql", "{text:?}: {}", error.message);
    }
    assert_eq!(dump(&fx.db), before);
    assert_eq!(fx.commits().len(), 1);
}

/// A write to SQLite's own schema table is refused by SQLite itself before the authorizer sees it ("may not be
/// modified"): it is a refusal (`storage`, nothing ran), and nothing changed.
#[test]
fn a_write_to_the_schema_table_is_refused_by_sqlite_before_the_authorizer() {
    let fx = open();
    let before = dump(&fx.db);
    for text in ["DELETE FROM sqlite_master", "UPDATE sqlite_schema SET sql = ''"] {
        let error = fx.refused(text, &[]);
        assert_eq!(error.code, "storage", "{text}: {}", error.message);
        assert!(error.message.contains("may not be modified"), "{text}: {}", error.message);
    }
    let tx = fx.transaction();
    assert!(matches!(tx.request(sql("DELETE FROM sqlite_master", Vec::new())), TxReply::Failed(DbError { code: "storage", .. })));
    assert!(matches!(
        tx.request(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![note("n2", "two")] }),
        TxReply::Written(_)
    ));
    assert!(matches!(tx.request(TxRequest::Rollback), TxReply::Done));
    assert_eq!(dump(&fx.db), before);
}

/// The message of a refusal names the action and the table or column, and never a value of the statement.
#[test]
fn a_refusal_names_the_action_and_the_table_and_no_value() {
    let fx = open();
    let error = fx.refused("UPDATE _meta SET value = 424242 WHERE key = 'secret-value'", &[]);
    assert_eq!(error.code, "forbidden_sql");
    assert!(error.message.contains("_meta"), "{}", error.message);
    assert!(!error.message.contains("424242") && !error.message.contains("secret-value"), "{}", error.message);
    let column = fx.refused("UPDATE demo_notes SET _version = 77", &[]);
    assert!(column.message.contains("_version") && column.message.contains("demo_notes"), "{}", column.message);
    assert!(!column.message.contains("77"), "{}", column.message);
    let two = fx.refused("SELECT 1; SELECT 2", &[]);
    assert!(two.message.contains("one statement for each call"), "{}", two.message);
}

/// Inside a transaction each statement is refused too, and the transaction stays usable: a statement that would
/// end it (`COMMIT`, `ROLLBACK`, `END`) did not run, so each write of the transaction is in its one commit.
#[test]
fn the_same_statements_are_refused_inside_a_transaction() {
    let fx = open();
    let tx = fx.transaction();
    let texts: Vec<&str> = FORBIDDEN.iter().chain(HOSTILE).copied().collect();
    for (index, text) in texts.iter().enumerate() {
        let TxReply::Failed(error) = tx.request(sql(text, Vec::new())) else { panic!("{text:?} is not refused") };
        assert_eq!(error.code, "forbidden_sql", "{text:?}: {}", error.message);
        let title = format!("after {index}");
        let written =
            tx.request(sql("UPDATE demo_notes SET title = ? WHERE id = ?", vec![SqlValue::Text(title), SqlValue::Text(test_id("n1"))]));
        assert_eq!(written, TxReply::SqlRows(Vec::new()), "the transaction is usable after {text:?}");
    }
    // A statement that had ended the transaction would make each later statement fail (`transaction_gone`).
    let TxReply::Committed(seq) = tx.request(TxRequest::Commit { key: None }) else { panic!("the commit fails") };
    assert_eq!(seq, 2);
    assert_eq!(fx.commits().len(), 2, "one commit for the whole transaction");
    assert_eq!(fx.stored("notes", "n1").unwrap().get("title"), Some(&text(&format!("after {}", texts.len() - 1))));
}

#[test]
fn two_statements_in_one_text_are_refused() {
    let fx = open();
    let error = fx.refused("SELECT 1; DROP TABLE demo_notes", &[]);
    assert_eq!(error.code, "forbidden_sql");
    assert_eq!(fx.rows("SELECT count(*) AS n FROM demo_notes", &[]), vec![row_of(&[("n", 1.into())])]);
    // A comment after the one statement is not a second statement.
    assert_eq!(fx.rows("SELECT 1 AS one; -- the end", &[]), vec![row_of(&[("one", 1.into())])]);
}

fn row_of(fields: &[(&str, serde_json::Value)]) -> SqlRow {
    fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

/// A session with a `before` hook of `notes` (it keeps the record) and the `beforeCommit` hook `commit` of `notes`;
/// `Seen` counts the calls.
fn hooked(commit: Script) -> (Box<dyn HookSession>, Seen) {
    let mut table = HookTable::default();
    for operation in [Operation::Create, Operation::Update, Operation::Delete] {
        table.before.insert((name("notes"), operation), vec![0]);
    }
    table.before_commit.push((1, name("notes")));
    Scripted::boxed(table, vec![keeps(), commit])
}

fn done() -> Script {
    Arc::new(|_: &HookCall, _: &mut dyn TxServer, _: &mut dyn HookSession, _: HookDeadline| Ok(HookReply::Done))
}

/// A raw write makes one commit: its change is not a record change, the row has the commit's `_seq`, and its
/// `_version` went up by one. No hook runs, also in a transaction whose session has hooks. A raw delete leaves a
/// tombstone, and the row's line goes with it (a foreign-key action of a raw statement).
#[test]
fn a_raw_write_feeds_the_commit_and_runs_no_hook() {
    let fx = open();
    // The `beforeCommit` hook never ends: a call of it would fail the commit.
    let (session, seen) = hooked(never_ends());
    let version = fx.version("n1");
    let tx = crate::scripted::full_transaction(&fx.db, origin(), session).unwrap();
    let reply = tx.request(sql("UPDATE demo_notes SET n = 5 WHERE id = ?", vec![SqlValue::Text(test_id("n1"))]));
    assert_eq!(reply, TxReply::SqlRows(Vec::new()));
    let TxReply::Committed(seq) = tx.request(TxRequest::Commit { key: None }) else { panic!("the commit fails") };
    assert_eq!(seen.count(), 0, "a raw write runs no hook");
    let commit = fx.last();
    assert_eq!(commit.seq, seq);
    assert_eq!(commit.changes.len(), 1, "{:?}", commit.changes);
    let change = &commit.changes[0];
    assert!(!change.by_record);
    assert_eq!(change.new.as_ref().unwrap().get("n"), Some(&Value::Int(5)));
    assert_eq!(change.new.as_ref().unwrap().get("_version"), Some(&Value::Int(version + 1)));
    assert!(matches!(&change.old, OldRow::Row(old) if old.get("n") == Some(&Value::Null)));
    assert_eq!(fx.version("n1"), version + 1);
    assert_eq!(fx.seq_of("n1"), i64::try_from(seq).unwrap());

    // Outside a transaction: one statement is one commit.
    assert!(fx.rows("DELETE FROM demo_notes WHERE id = ?", &[SqlValue::Text(test_id("n1"))]).is_empty());
    let commit = fx.last();
    assert_eq!(commit.seq, seq + 1);
    assert_eq!(commit.origin, origin());
    let mut deleted: Vec<(String, bool)> = commit.changes.iter().map(|change| (change.collection.to_string(), change.by_record)).collect();
    deleted.sort();
    assert_eq!(deleted, vec![("demo/lines".to_string(), false), ("demo/notes".to_string(), false)]);
    assert!(commit.changes.iter().all(|change| change.new.is_none()));
    assert_eq!(fx.tombstone("notes", "n1"), Some(i64::try_from(seq + 1).unwrap()));
    assert_eq!(fx.tombstone("lines", "l1"), Some(i64::try_from(seq + 1).unwrap()));
}

/// A row that a record write and a raw statement both changed in one transaction is a record change: the
/// `beforeCommit` hook gets it, and the commit says `by_record`.
#[test]
fn a_row_that_a_record_write_and_raw_sql_both_changed_is_a_record_change() {
    let fx = open();
    let (session, seen) = hooked(done());
    let tx = crate::scripted::full_transaction(&fx.db, origin(), session).unwrap();
    let set: Row = [("n".to_string(), Value::Int(1))].into();
    let write = TxRequest::Write {
        records: true,
        authority: Authority::Full,
        ops: vec![Op::Update { collection: name("notes"), id: id("n1"), set }],
    };
    assert!(matches!(tx.request(write), TxReply::Written(_)));
    assert_eq!(tx.request(sql("UPDATE demo_notes SET n = n + 1", Vec::new())), TxReply::SqlRows(Vec::new()));
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    let kinds: Vec<HookKind> = seen.calls().into_iter().map(|(call, _, _)| call.kind).collect();
    assert_eq!(kinds, vec![HookKind::Before, HookKind::BeforeCommit], "the before hook of the record write and one beforeCommit call");
    let Some((call, _, _)) = seen.calls().pop() else { panic!("no call") };
    let HookInput::BeforeCommit { changes } = call.input else { panic!("not a beforeCommit call") };
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].record.as_ref().unwrap().get("n"), Some(&Value::Int(2)), "the hook sees the row after the raw statement");
    let commit = fx.last();
    let notes: Vec<_> = commit.changes.iter().filter(|change| change.collection == name("notes")).collect();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].by_record);
    assert_eq!(notes[0].new.as_ref().unwrap().get("n"), Some(&Value::Int(2)));
    assert_eq!(
        notes[0].new.as_ref().unwrap().get("_version"),
        Some(&Value::Int(2)),
        "the record write raised it; raw SQL did not raise it again"
    );
}

#[test]
fn the_version_goes_up_by_exactly_one_for_two_raw_updates_of_one_row_in_one_transaction() {
    let fx = open();
    let version = fx.version("n1");
    let tx = fx.transaction();
    for value in [1, 2] {
        assert_eq!(tx.request(sql("UPDATE demo_notes SET n = ?", vec![SqlValue::Int(value)])), TxReply::SqlRows(Vec::new()));
    }
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert_eq!(fx.version("n1"), version + 1);
    let commit = fx.last();
    assert_eq!(commit.changes.len(), 1);
    assert_eq!(commit.changes[0].new.as_ref().unwrap().get("_version"), Some(&Value::Int(version + 1)));
}

/// A read-only statement runs on a reader: it answers while an open transaction holds the writer, it does not see
/// that transaction's write, and it makes no commit.
#[test]
fn a_read_only_statement_runs_on_a_reader_and_makes_no_commit() {
    let fx = open();
    let seq = fx.db.seq().unwrap();
    let tx = fx.transaction();
    assert!(matches!(
        tx.request(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![note("n2", "two")] }),
        TxReply::Written(_)
    ));
    let db = fx.db.clone();
    let (sent, answer) = mpsc::channel();
    ferrobase_spawn::spawn_thread(move || {
        let _ = sent.send(db.sql(origin(), "SELECT count(*) AS n FROM demo_notes WHERE title != ?", &[SqlValue::Text("x".into())]));
    });
    let rows = answer.recv_timeout(HANG_GUARD).expect("the read does not wait for the writer").unwrap();
    assert_eq!(rows, vec![row_of(&[("n", 1.into())])]);
    assert!(matches!(tx.request(TxRequest::Rollback), TxReply::Done));
    assert_eq!(fx.db.seq().unwrap(), seq);
    assert_eq!(fx.commits().len(), 1);
}

/// "No change, no commit": a raw write that changes no row makes no commit and moves no number, outside and inside
/// a transaction.
#[test]
fn a_raw_write_that_changes_no_row_makes_no_commit() {
    let fx = open();
    let seq = fx.db.seq().unwrap();
    assert!(fx.rows("UPDATE demo_notes SET title = 'x' WHERE id = ?", &[SqlValue::Text(test_id("none"))]).is_empty());
    assert_eq!(fx.db.seq().unwrap(), seq);
    let tx = fx.transaction();
    assert_eq!(tx.request(sql("DELETE FROM demo_notes WHERE id = ?", vec![SqlValue::Text(test_id("none"))])), TxReply::SqlRows(Vec::new()));
    assert_eq!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(seq));
    assert_eq!(fx.commits().len(), 1);
}

/// The statement that never ends, as the brief gives it.
const FOR_EVER: &str =
    "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) UPDATE demo_notes SET title = (SELECT count(*) FROM c)";

/// Runs `work` on another thread and waits for its answer; a hang fails the test.
fn answer_of<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (sent, answer) = mpsc::channel();
    ferrobase_spawn::spawn_thread(move || {
        let _ = sent.send(work());
    });
    answer.recv_timeout(HANG_GUARD).expect("the statement was not stopped")
}

/// The progress handler stops a statement that never ends at the limit of `db.transaction`: the error is
/// `hook_timeout` with that limit, nothing is stored, and the writer serves the next write. A read on a reader and
/// a statement in an explicit transaction are stopped too.
#[test]
fn a_statement_that_never_ends_is_stopped_at_the_limit_and_the_writer_serves_the_next_write() {
    // The CPU of this timer lags its wall clock: the wall backstop is far above the CPU limit, which ends first.
    let fx = open_stepping(HookLimits {
        db_transaction: Duration::from_secs(3600),
        db_transaction_wall: Duration::from_secs(4 * 3600),
        ..long_limits()
    });
    let db = fx.db.clone();
    let error = answer_of(move || db.sql(origin(), FOR_EVER, &[])).unwrap_err();
    assert_eq!((error.code, error.reason.as_deref()), ("hook_timeout", Some("db_transaction")), "{}", error.message);
    assert_eq!(fx.stored("notes", "n1").unwrap().get("title"), Some(&text("one")));
    let written = fx.db.write_as(&Authority::Full, vec![note("n2", "two")]).expect("the writer serves the next write");
    assert_eq!(written, 2);

    let db = fx.db.clone();
    let read =
        answer_of(move || db.sql(origin(), "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c", &[]));
    assert_eq!(read.unwrap_err().code, "hook_timeout");

    let tx = fx.transaction();
    let TxReply::Failed(error) = answer_of(move || tx.request(sql(FOR_EVER, Vec::new()))) else {
        panic!("the statement in the transaction is not stopped")
    };
    assert_eq!((error.code, error.reason.as_deref()), ("hook_timeout", Some("db_transaction")));
    assert_eq!(fx.db.write_as(&Authority::Full, vec![note("n3", "three")]).unwrap(), 3, "the transaction rolled back");
    assert_eq!(fx.commits().len(), 3);
    let logged = events::with_field("limit", "db_transaction");
    assert!(
        logged
            .iter()
            .any(|event| event.level == tracing::Level::ERROR && event.fields.get("event").is_some_and(|name| name == "hook_timeout")),
        "{logged:?}"
    );
}

/// A raw statement of a `before` hook is stopped at the wall end of the hook's deadline (the wall limit for hooks), not
/// at its CPU budget (the record limit, which is shorter here): the CPU of the statement is charged when its serve
/// answers. The hook's write fails with `hook_timeout`, and nothing of it is stored.
#[test]
fn a_raw_statement_of_a_hook_is_stopped_at_the_deadline_of_the_hook() {
    let fx = open_stepping(HookLimits {
        record: Duration::from_secs(3600),
        transaction: Duration::from_secs(5 * 3600),
        wall: Duration::from_secs(2 * 3600),
        ..long_limits()
    });
    let seen = Arc::new(Mutex::new(None));
    let sink = seen.clone();
    let mut table = HookTable::default();
    table.before.insert((name("notes"), Operation::Update), vec![0]);
    let script: Script = Arc::new(move |call: &HookCall, tx: &mut dyn TxServer, session: &mut dyn HookSession, deadline: HookDeadline| {
        *sink.lock().unwrap() = Some(
            tx.serve(sql("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c", Vec::new()), session),
        );
        keeps()(call, tx, session, deadline)
    });
    let session = Scripted::boxed(table, vec![script]).0;
    let set: Row = [("title".to_string(), text("changed"))].into();
    let db = fx.db.clone();
    let ops = vec![Op::Update { collection: name("notes"), id: id("n1"), set }];
    let result = answer_of(move || db.write_keyed_with(&Authority::Full, origin(), None, ops, Some(session)));
    assert_eq!(result.unwrap_err().code(), "hook_timeout");
    let Some(TxReply::Failed(error)) = seen.lock().unwrap().clone() else { panic!("the hook's statement was not stopped") };
    assert_eq!((error.code, error.reason.as_deref()), ("hook_timeout", Some("hook_wall")));
    assert_eq!(fx.stored("notes", "n1").unwrap().get("title"), Some(&text("one")));
}

/// A value is bound: a text that looks like SQL is stored as that text.
#[test]
fn values_bind_and_never_become_text() {
    let fx = open();
    let evil = "x'); DROP TABLE demo_notes; --";
    fx.rows("UPDATE demo_notes SET title = ? WHERE id = ?", &[SqlValue::Text(evil.into()), SqlValue::Text(test_id("n1"))]);
    assert_eq!(fx.stored("notes", "n1").unwrap().get("title"), Some(&text(evil)));
    let kinds = fx.rows(
        "SELECT ? AS a, ? AS b, ? AS c, ? AS d, ? AS e, ? AS f",
        &[
            SqlValue::Null,
            SqlValue::Bool(true),
            SqlValue::Bool(false),
            SqlValue::Int(-7),
            SqlValue::Real(2.5),
            SqlValue::Text("[1,2]".into()),
        ],
    );
    assert_eq!(
        kinds,
        vec![row_of(&[
            ("a", serde_json::Value::Null),
            ("b", 1.into()),
            ("c", 0.into()),
            ("d", (-7).into()),
            ("e", 2.5.into()),
            ("f", "[1,2]".into())
        ])]
    );
    // An array arrives as its JSON text, for json_each (spec 6.5).
    let ids = fx.rows(
        "SELECT count(*) AS n FROM demo_notes WHERE id IN (SELECT value FROM json_each(?))",
        &[SqlValue::Text(format!("[\"{}\"]", test_id("n1")))],
    );
    assert_eq!(ids, vec![row_of(&[("n", 1.into())])]);
}

/// The values must fit the statement's `?` markers exactly; a named or numbered marker is refused (the template of
/// server code makes only `?`).
#[test]
fn the_values_must_fit_the_markers_of_the_statement() {
    let fx = open();
    let one = [SqlValue::Int(1)];
    for (text, params) in [
        ("SELECT ? AS a, ? AS b", &one[..]),
        ("SELECT 1 AS a", &one[..]),
        ("SELECT ? AS a", &[][..]),
        ("SELECT ?1 AS a", &one[..]),
        ("SELECT :a AS a", &one[..]),
        ("SELECT @a AS a", &one[..]),
        ("SELECT $a AS a", &one[..]),
    ] {
        assert_eq!(fx.refused(text, params).code, "forbidden_sql", "{text}");
    }
}

/// The result: an object for each row, keyed by column name; each SQLite type maps as the brief says, and a value
/// that JSON or a JS number cannot hold is `invalid_row` naming the column.
#[test]
fn result_rows_map_each_type_and_refuse_what_js_cannot_hold() {
    let fx = open();
    let rows = fx.rows("SELECT 9007199254740991 AS max, -9007199254740991 AS min, 0.5 AS r, 'é' AS t, NULL AS n", &[]);
    assert_eq!(
        rows,
        vec![row_of(&[
            ("max", 9_007_199_254_740_991_i64.into()),
            ("min", (-9_007_199_254_740_991_i64).into()),
            ("r", 0.5.into()),
            ("t", "é".into()),
            ("n", serde_json::Value::Null)
        ])]
    );
    assert!(fx.rows("SELECT id FROM demo_notes WHERE id = 'none'", &[]).is_empty());
    for (text, column) in [
        ("SELECT 9007199254740992 AS big", "big"),
        ("SELECT -9007199254740992 AS small", "small"),
        ("SELECT x'00' AS bytes", "bytes"),
        ("SELECT 1e999 AS inf", "inf"),
        ("SELECT -1e999 AS ninf", "ninf"),
        ("SELECT CAST(x'ff' AS TEXT) AS bad", "bad"),
    ] {
        let error = fx.refused(text, &[]);
        assert_eq!(error.code, "invalid_row", "{text}: {}", error.message);
        assert_eq!(error.field.as_deref(), Some(column), "{text}");
    }
    let duplicate = fx.refused("SELECT 1 AS a, 2 AS a", &[]);
    assert_eq!(duplicate.code, "invalid_row");
    assert!(duplicate.message.contains("\"a\""), "{}", duplicate.message);
}

/// At most `MAX_FIND_ROWS` rows. A recursive statement is allowed; its rows are bounded.
#[test]
fn a_result_has_at_most_max_find_rows_rows() {
    let fx = open();
    let count = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < ?) SELECT x FROM c";
    let bound = |n: usize| [SqlValue::Int(i64::try_from(n).unwrap())];
    assert_eq!(fx.rows(count, &bound(ferrobase_data::MAX_FIND_ROWS)).len(), ferrobase_data::MAX_FIND_ROWS);
    let error = fx.refused(count, &bound(ferrobase_data::MAX_FIND_ROWS + 1));
    assert_eq!(error.code, "too_many_rows");
    let endless = fx.refused("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT x FROM c", &[]);
    assert_eq!(endless.code, "too_many_rows");
    // A write whose RETURNING passes the bound stores nothing.
    let many = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 10001) \
                INSERT INTO demo_audit (id, note) SELECT printf('7%025d', x), 'n' FROM c RETURNING id";
    assert_eq!(fx.refused(many, &[]).code, "too_many_rows");
    assert_eq!(fx.rows("SELECT count(*) AS n FROM demo_audit", &[]), vec![row_of(&[("n", 0.into())])]);
    assert_eq!(fx.commits().len(), 1);
}

/// The size of a result is bounded too: `too_many_rows`, as for rows (the caller narrows it the same way).
#[test]
fn a_result_has_at_most_max_sql_result_bytes() {
    let fx = open();
    let half = ferrobase_data::MAX_SQL_RESULT_BYTES / 2 + 1;
    let width = [SqlValue::Int(i64::try_from(half).unwrap()), SqlValue::Int(i64::try_from(half).unwrap())];
    let error = fx.refused("SELECT printf('%.*c', ?, 'x') AS a, printf('%.*c', ?, 'y') AS b", &width);
    assert_eq!(error.code, "too_many_rows", "{}", error.message);
}

/// A trigger that a raw statement fires is captured as raw too, and its rows get the commit's number.
#[test]
fn a_trigger_of_a_raw_statement_is_captured_and_stamped() {
    let fx = open();
    fx.rows("UPDATE demo_notes SET title = 'raw' WHERE id = ?", &[SqlValue::Text(test_id("n1"))]);
    let commit = fx.last();
    let mut changes: Vec<(String, bool, bool)> =
        commit.changes.iter().map(|change| (change.collection.to_string(), change.by_record, change.new.is_some())).collect();
    changes.sort();
    assert_eq!(changes, vec![("demo/audit".into(), false, true), ("demo/notes".into(), false, true)]);
    let audit = format!("7{}", &test_id("n1")[1..]);
    assert_eq!(fx.int("SELECT _seq FROM demo_audit WHERE id = ?1", vec![audit]), Some(i64::try_from(commit.seq).unwrap()));
}

/// `INSERT OR REPLACE` of a stored id is a delete and an insert in SQLite: the commit has one change of the row
/// (an update for clients), and its `_version` is above the old one.
#[test]
fn insert_or_replace_and_upsert_are_captured_with_a_higher_version() {
    let fx = open();
    let version = fx.version("n1");
    fx.rows("INSERT OR REPLACE INTO demo_notes (id, title) VALUES (?, 'replaced')", &[SqlValue::Text(test_id("n1"))]);
    let commit = fx.last();
    let notes: Vec<_> = commit.changes.iter().filter(|change| change.collection == name("notes")).collect();
    assert_eq!(notes.len(), 1, "{:?}", commit.changes);
    assert!(matches!(notes[0].old, OldRow::Row(_)));
    assert_eq!(notes[0].new.as_ref().unwrap().get("_version"), Some(&Value::Int(version + 1)));
    assert_eq!(fx.version("n1"), version + 1);

    fx.rows(
        "INSERT INTO demo_notes (id, title) VALUES (?, 'new') ON CONFLICT (id) DO UPDATE SET title = 'upserted'",
        &[SqlValue::Text(test_id("n1"))],
    );
    assert_eq!(fx.stored("notes", "n1").unwrap().get("title"), Some(&text("upserted")));
    assert_eq!(fx.version("n1"), version + 2);
    assert_eq!(fx.seq_of("n1"), i64::try_from(fx.last().seq).unwrap());
}

/// A raw insert sets the system columns that it names, but the commit puts them right: `_seq` is the commit's number,
/// and `_version` is above the version of a tombstone of the id.
#[test]
fn a_raw_insert_gets_the_commits_seq_and_a_version_above_its_tombstone() {
    let fx = open();
    for _ in 0..3 {
        fx.rows("UPDATE demo_notes SET n = coalesce(n, 0) + 1", &[]);
    }
    let version = fx.version("n1");
    fx.db.write_as(&Authority::Full, vec![Op::Delete { collection: name("notes"), id: id("n1") }]).unwrap();
    fx.rows("INSERT INTO demo_notes (id, title, _version, _seq) VALUES (?, 'again', 1, 999)", &[SqlValue::Text(test_id("n1"))]);
    assert_eq!(fx.version("n1"), version + 1, "a client that holds the tombstone takes the new row");
    assert_eq!(fx.seq_of("n1"), i64::try_from(fx.last().seq).unwrap());
}

/// Final review of 3a, item 2: an update of `id` is refused in any table (a collection, a table of the app, in each
/// spelling), and nothing changes. A row gets a new id only by a delete and a create.
#[test]
fn an_update_of_the_id_is_refused_in_any_table() {
    let fx = open();
    fx.db
        .with_writer(|conn| conn.execute_batch("CREATE TABLE extra (id TEXT PRIMARY KEY, a TEXT); INSERT INTO extra VALUES ('x', 'y')"))
        .unwrap()
        .unwrap();
    let before = dump(&fx.db);
    for text in [
        "UPDATE demo_notes SET id = ? WHERE id = ?",
        "UPDATE demo_notes SET \"ID\" = ? WHERE id = ?",
        "UPDATE extra SET id = ? WHERE a = ?",
    ] {
        let error = fx.refused(text, &[SqlValue::Text(test_id("n9")), SqlValue::Text(test_id("n1"))]);
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
        assert!(error.message.to_ascii_lowercase().contains("\"id\""), "{text}: {}", error.message);
    }
    assert_eq!(dump(&fx.db), before);
    assert_eq!(fx.commits().len(), 1);
}

/// Final review of 3a, item 7: `VACUUM` is refused by its keyword. SQLite asks the authorizer nothing about it, and
/// `VACUUM INTO f(x)` shows the authorizer only the call of `f`: it used to copy the database to the file.
#[test]
fn vacuum_into_a_file_is_refused_and_writes_no_file() {
    let fx = open();
    let target = fx._dir.path().join("copy.sqlite");
    let path = target.to_str().unwrap().to_string();
    let texts = [
        ("VACUUM INTO lower(?)", vec![SqlValue::Text(path.clone())]),
        ("VACUUM INTO trim(?)", vec![SqlValue::Text(path.clone())]),
        (" -- a comment\n /* and one more */ ; vacuum main INTO trim(?)", vec![SqlValue::Text(path)]),
    ];
    for (text, params) in &texts {
        let error = fx.refused(text, params);
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
        assert!(error.message.contains("VACUUM"), "{text}: {}", error.message);
        assert!(!target.exists(), "{text} wrote the database to a file");
    }
}

/// Final review of 3a, item 8, and the ruling after it: raw SQL reads no table whose name starts with `_` (the server's
/// tables, the private tables of the auth crate such as `_credentials`) or `sqlite_` (SQLite's own), in each spelling.
/// Server code reaches an internal table only through a primitive.
#[test]
fn a_read_of_a_server_or_sqlite_table_is_refused() {
    let fx = open();
    fx.db.with_writer(|conn| conn.execute_batch("CREATE TABLE _credentials (user TEXT PRIMARY KEY, password TEXT)")).unwrap().unwrap();
    for (text, table) in [
        ("SELECT password FROM _credentials", "_credentials"),
        ("SELECT count(*) AS n FROM \"_CREDENTIALS\"", "_credentials"),
        ("SELECT id FROM demo_notes WHERE id IN (SELECT user FROM _credentials)", "_credentials"),
        ("SELECT name FROM sqlite_master", "sqlite_master"),
        ("SELECT count(*) AS n FROM sqlite_schema WHERE name = 'demo_notes'", "sqlite_"),
        ("SELECT count(*) AS n FROM _writes", "_writes"),
        ("SELECT value FROM _meta WHERE key = 'seq'", "_meta"),
    ] {
        let error = fx.refused(text, &[]);
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
        assert!(error.message.to_ascii_lowercase().contains(table), "{text}: {}", error.message);
    }
    assert_eq!(fx.rows("SELECT count(*) AS n FROM demo_notes", &[]).len(), 1);
}

/// Final review of 3a, item 2: the layers of the connection (the guard of the auth tables of part 1c is one) stay
/// after a raw statement, and they judge the raw statement too. The fence pushes and takes off only its own layer; it
/// used to replace the authorizer of the connection and clear it at its drop.
#[test]
fn a_layer_of_the_connection_stays_after_a_raw_statement_and_judges_it() {
    use rusqlite::hooks::AuthAction;
    let fx = open();
    fx.db
        .with_writer(|conn| {
            conn.execute_batch("CREATE TABLE secret (a TEXT)").unwrap();
            ferrobase_data::authorizer::install(
                conn,
                vec![Box::new(|context: &rusqlite::hooks::AuthContext<'_>| match context.action {
                    AuthAction::CreateTable { table_name } => Err(format!("the outer layer refuses the table {table_name}")),
                    AuthAction::Read { table_name: "secret", .. } => Err("the outer layer refuses secret".to_string()),
                    _ => Ok(()),
                })],
            );
        })
        .unwrap();
    let create = |statement: &'static str| fx.db.with_writer(move |conn| conn.execute_batch(statement).is_ok()).unwrap();
    assert!(!create("CREATE TABLE z1 (a)"), "the outer layer refuses before a raw statement");
    fx.rows("UPDATE demo_notes SET title = ? WHERE id = ?", &[SqlValue::Text("two".into()), SqlValue::Text(test_id("n1"))]);
    assert_eq!(fx.refused("SELECT 1 FROM nothing_here", &[]).code, "storage");
    assert!(!create("CREATE TABLE z2 (a)"), "the outer layer still refuses after a raw write and a raw refusal");
    // A write runs on the writer, whose layer this is (a read alone runs on a reader).
    let error = fx.refused("UPDATE demo_notes SET title = (SELECT a FROM secret)", &[]);
    assert_eq!(error.code, "forbidden_sql", "{}", error.message);
    assert!(error.message.contains("the outer layer refuses secret"), "{}", error.message);
    assert!(!create("CREATE TABLE z3 (a)"), "the outer layer still refuses after its own refusal of a raw statement");
}

/// A delete with no `WHERE` (which SQLite can run with no row-by-row delete) is captured row by row.
#[test]
fn a_delete_of_every_row_is_captured_row_by_row() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![line("l2", "n1")]).unwrap();
    fx.rows("DELETE FROM demo_lines", &[]);
    let commit = fx.last();
    assert_eq!(commit.changes.len(), 2);
    assert_eq!(fx.tombstone("lines", "l2"), Some(i64::try_from(commit.seq).unwrap()));
}

/// A raw write must leave each changed row of a collection in a form that the change feed can send: an id that is
/// a ULID, and values that their fields can hold. Else the statement is refused (`invalid_row` with the field),
/// nothing of it is stored, and in a transaction the transaction goes on.
#[test]
fn a_raw_write_that_leaves_a_row_that_its_schema_cannot_hold_is_refused() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![note("n2", "two")]).unwrap();
    let before = dump(&fx.db);
    // An update of the id is refused before it runs (`an_update_of_the_id_is_refused_in_any_table`).
    for (text, field) in [
        ("INSERT INTO demo_notes (id, title) VALUES ('not-a-ulid', 'x')", "id"),
        ("INSERT INTO demo_notes (id, title) VALUES (lower(?), 'x')", "id"),
        ("INSERT INTO demo_notes (id, title) VALUES (42, 'x')", "id"),
        ("UPDATE demo_notes SET score = 1e999", "score"),
        ("UPDATE demo_notes SET title = CAST(x'ff' AS TEXT)", "title"),
        ("INSERT OR REPLACE INTO demo_notes (id, title) VALUES ('bad', ?)", "id"),
    ] {
        let params: Vec<SqlValue> = if text.contains('?') { vec![SqlValue::Text(test_id("n2"))] } else { Vec::new() };
        let error = fx.refused(text, &params);
        assert_eq!((error.code, error.field.as_deref()), ("invalid_row", Some(field)), "{text}: {}", error.message);
    }
    // A constraint of the table refuses the statement in SQLite (the id of a `STRICT` table is `NOT NULL`).
    for text in [
        "UPDATE demo_notes SET data = 'not json'",
        "UPDATE demo_notes SET n = 'text'",
        "INSERT INTO demo_notes (id) VALUES ('x')",
        "INSERT INTO demo_notes (title) VALUES ('no id')",
    ] {
        assert_eq!(fx.refused(text, &[]).code, "invalid_row", "{text}");
    }
    assert_eq!(fx.refused("INSERT INTO demo_notes (id, title) VALUES (?, 'twice')", &[SqlValue::Text(test_id("n1"))]).code, "conflict");
    assert_eq!(dump(&fx.db), before);
    assert_eq!(fx.commits().len(), 2);

    let tx = fx.transaction();
    let TxReply::Failed(error) = tx.request(sql("UPDATE demo_notes SET score = 1e999", Vec::new())) else { panic!("not refused") };
    assert_eq!(error.code, "invalid_row");
    assert_eq!(
        tx.request(sql("UPDATE demo_notes SET n = 3 WHERE id = ?", vec![SqlValue::Text(test_id("n1"))])),
        TxReply::SqlRows(Vec::new())
    );
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(3)));
    assert_eq!(fx.last().changes.len(), 1, "the refused statement left nothing in the capture");
    assert_eq!(fx.stored("notes", "n1").unwrap().get("n"), Some(&Value::Int(3)));
}

/// After a refused statement the authorizer is off: the server's own statements (a migration's DDL, a record write
/// with its stamp and tombstone) run.
#[test]
fn the_authorizer_is_off_for_the_servers_own_statements() {
    let fx = open();
    assert_eq!(fx.refused("CREATE TABLE x (a)", &[]).code, "forbidden_sql");
    fx.db.with_writer(|c| c.execute_batch("CREATE TABLE ok (a)")).unwrap().unwrap();
    assert_eq!(fx.refused("UPDATE demo_notes SET _seq = 0", &[]).code, "forbidden_sql");
    fx.db
        .write_as(&Authority::Full, vec![Op::Delete { collection: name("notes"), id: id("n1") }])
        .expect("a record delete stamps and writes tombstones");
    assert!(fx.tombstone("notes", "n1").is_some());
    let tx = fx.transaction();
    assert!(matches!(tx.request(sql("PRAGMA foreign_keys = OFF", Vec::new())), TxReply::Failed(DbError { code: "forbidden_sql", .. })));
    assert!(matches!(
        tx.request(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![note("n2", "two")] }),
        TxReply::Written(_)
    ));
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
}

/// A raw statement is never served from the statement cache of the server: after a commit whose stamp prepared
/// (and cached) its update of `_seq`, the same text as a raw statement is still refused.
#[test]
fn a_raw_statement_is_never_served_from_the_statement_cache() {
    let fx = open();
    fx.rows("UPDATE demo_notes SET n = 1", &[]);
    let seq = SqlValue::Int(0);
    let note = SqlValue::Text(test_id("n1"));
    for text in [r#"UPDATE "demo_notes" SET "_seq" = ?1 WHERE "id" = ?2"#, r#"UPDATE "demo_notes" SET "_seq" = ? WHERE "id" = ?"#] {
        assert_eq!(fx.refused(text, &[seq.clone(), note.clone()]).code, "forbidden_sql", "{text}");
    }
    assert_eq!(fx.seq_of("n1"), i64::try_from(fx.last().seq).unwrap());
}

/// A guard's database handle is the caller's view: raw SQL is not available in it.
#[test]
fn a_guard_cannot_run_raw_sql() {
    let fx = open();
    let seen = Arc::new(Mutex::new(None));
    let sink = seen.clone();
    let mut table = HookTable::default();
    table.guard.insert((name("notes"), Operation::Create), vec![0]);
    let script: Script = Arc::new(move |_: &HookCall, tx: &mut dyn TxServer, session: &mut dyn HookSession, _: HookDeadline| {
        *sink.lock().unwrap() = Some(tx.serve(sql("SELECT 1 AS one", Vec::new()), session));
        Ok(HookReply::Done)
    });
    let tx = crate::scripted::full_transaction(&fx.db, origin(), Scripted::boxed(table, vec![script]).0).unwrap();
    let write = TxRequest::Write { records: true, authority: Authority::User(alice()), ops: vec![note("n2", "two")] };
    assert!(matches!(tx.request(write), TxReply::Written(_)));
    let Some(TxReply::Failed(error)) = seen.lock().unwrap().clone() else { panic!("the guard ran no statement") };
    assert_eq!(error.code, "unavailable_here");
}

/// Recursive statements are allowed, and so are the functions of SQLite's default set that touch nothing outside
/// the database, the JSON functions included.
#[test]
fn recursive_statements_and_ordinary_functions_are_allowed() {
    let fx = open();
    let rows = fx.rows(
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3) \
         SELECT sum(x) AS s, json_extract('{\"a\":2}', '$.a') AS j, upper('a') AS u, coalesce(NULL, 4) AS k, \
         abs(-2) AS b, '{\"a\":1}' ->> '$.a' AS arrow FROM c",
        &[],
    );
    assert_eq!(
        rows,
        vec![row_of(&[("s", 6.into()), ("j", 2.into()), ("u", "A".into()), ("k", 4.into()), ("b", 2.into()), ("arrow", 1.into())])]
    );
}

/// The allow-list of functions covers each function of this SQLite build, so that a new SQLite with a new function
/// fails here until the function is put in one of the two lists.
#[test]
fn each_function_of_sqlite_is_in_the_allow_list_or_the_deny_list() {
    let fx = open();
    // Each function with the smallest count of arguments that it takes (a variadic one with one).
    let functions: Vec<(String, i64)> = fx
        .db
        .with_writer(|conn| {
            conn.prepare("SELECT name, max(min(narg), 1) FROM pragma_function_list GROUP BY name ORDER BY name")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        })
        .unwrap();
    assert!(functions.len() > 100, "{functions:?}");
    for (function, _) in &functions {
        let allowed = ferrobase_data::ALLOWED_SQL_FUNCTIONS.contains(&function.as_str());
        let denied = ferrobase_data::DENIED_SQL_FUNCTIONS.contains(&function.as_str());
        assert!(allowed != denied, "{function}: allowed {allowed}, denied {denied}");
    }
    assert!(!ferrobase_data::DENIED_SQL_FUNCTIONS.is_empty());
    // One static statement for each denied function, with the smallest count of arguments that it takes.
    let probes = [
        ("fts3_tokenizer", "SELECT fts3_tokenizer('x') AS x"),
        ("fts5", "SELECT fts5('x') AS x"),
        ("load_extension", "SELECT load_extension('x') AS x"),
        ("optimize", "SELECT optimize('x') AS x"),
        ("sqlite_log", "SELECT sqlite_log('x', 'x') AS x"),
    ];
    let probed: Vec<&str> = probes.iter().map(|(function, _)| *function).collect();
    assert_eq!(probed, ferrobase_data::DENIED_SQL_FUNCTIONS, "a probe for each denied function");
    for (function, statement) in probes {
        let error = fx.refused(statement, &[]);
        assert_eq!(error.code, "forbidden_sql", "{function}: {}", error.message);
        // The refusal is for the function, not for a wrong count of arguments.
        assert!(!error.message.contains("wrong number of arguments"), "{function}: {}", error.message);
        assert!(error.message.contains(function), "{function}: {}", error.message);
    }
}

/// The variable that makes this test binary, started again by a test, run the body of that test in the child.
const CHILD: &str = "FERROBASE_RAW_SQL_CHILD";

/// Runs the test `name` of this binary again in a child process, with `CHILD` set, and asserts that the child
/// passed. A body that overflows its stack aborts the child, not this run: the test then fails.
fn in_child(name: &str) {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--test-threads", "1"])
        .env(CHILD, "1")
        .status()
        .unwrap();
    assert!(status.success(), "the child run of {name} did not pass: {status}");
}

/// A stack that is much smaller than a thread's default: a check that recursed once for each statement of the text
/// would overflow it.
const SMALL_STACK: usize = 512 * 1024;

/// A text with many statements is refused with no recursion: the check of the tail does not prepare one statement
/// after the other. The body runs in a child process on a thread with a small stack, so that a recursion makes this
/// test fail and does not abort the test binary.
#[test]
fn many_statements_in_one_text_are_refused_with_no_recursion() {
    if std::env::var_os(CHILD).is_none() {
        in_child("raw_sql::many_statements_in_one_text_are_refused_with_no_recursion");
        return;
    }
    let fx = open();
    let db = fx.db.clone();
    let codes = ferrobase_spawn::thread("small-stack")
        .stack_size(SMALL_STACK)
        .spawn(move || {
            [7_000, 1_000_000].map(|count| db.sql(origin(), &"SELECT 1;".repeat(count), &[]).map(|_| ()).unwrap_err().code).to_vec()
        })
        .unwrap()
        .join()
        .expect("the check ran on the small stack");
    assert_eq!(codes, vec!["forbidden_sql", "forbidden_sql"]);
    let tx = fx.transaction();
    let TxReply::Failed(error) = tx.request(sql(&"SELECT 1;".repeat(7_000), Vec::new())) else { panic!("not refused") };
    assert_eq!(error.code, "forbidden_sql");
}

/// After the one statement, white space, comments and empty statements are allowed, also a comment that does not
/// end; any other text is a second statement.
#[test]
fn a_tail_of_white_space_and_comments_is_allowed_and_any_other_tail_is_refused() {
    let fx = open();
    let one = vec![row_of(&[("one", 1.into())])];
    for text in [
        "SELECT 1 AS one",
        "SELECT 1 AS one;",
        "SELECT 1 AS one; -- the end",
        "SELECT 1 AS one;\n\t/* a */ -- b\r\n  ",
        "SELECT 1 AS one; /* a comment that does not end",
        "SELECT 1 AS one; /* DROP TABLE demo_notes; still in the comment",
        "-- first a comment\nSELECT 1 AS one",
        // An empty statement is no statement for SQLite.
        "SELECT 1 AS one;;",
        "; SELECT 1 AS one",
    ] {
        assert_eq!(fx.rows(text, &[]), one, "{text:?}");
    }
    for text in [
        "SELECT 1 AS one; SELECT 2",
        "SELECT 1 AS one; /* a */ SELECT 2",
        "SELECT 1 AS one; -- a\nSELECT 2",
        "SELECT 1 AS one;; DELETE FROM _meta",
        "SELECT 1 AS one; x",
        "SELECT 1 AS one; 'text'",
        "SELECT 1 AS one; /* a */ VACUUM",
    ] {
        let error = fx.refused(text, &[]);
        assert_eq!(error.code, "forbidden_sql", "{text:?}: {}", error.message);
        assert!(error.message.contains("one statement for each call"), "{text:?}: {}", error.message);
    }
}

/// A text longer than `MAX_SQL_TEXT_BYTES` is refused before SQLite reads it; one of that length passes the bound.
#[test]
fn a_text_longer_than_the_bound_is_refused() {
    let fx = open();
    let max = ferrobase_data::MAX_SQL_TEXT_BYTES;
    // Allowed text built from a variable: the length of the SQL text is the subject of this test.
    let at_bound = format!("SELECT 1 AS one -- {}", "x".repeat(max - 19));
    assert_eq!(at_bound.len(), max);
    assert_eq!(fx.rows(&at_bound, &[]).len(), 1);
    let error = fx.refused(&format!("{at_bound}x"), &[]);
    assert_eq!(error.code, "forbidden_sql");
    assert!(error.message.contains("longer than"), "{}", error.message);
}

/// SQLite stops reading at a NUL byte and ignores the rest with no error: a text with a NUL is refused.
#[test]
fn a_text_with_a_nul_byte_is_refused() {
    let fx = open();
    for text in ["SELECT 1 AS one\0; DROP TABLE demo_notes", "SELECT 1 AS one\0", "\0"] {
        let error = fx.refused(text, &[]);
        assert_eq!(error.code, "forbidden_sql", "{text:?}");
        assert!(error.message.contains("NUL"), "{}", error.message);
    }
}

/// One function call cannot make a value larger than `MAX_SQL_RESULT_BYTES` (SQLite's length limit while a raw
/// statement runs): `too_many_rows`, a refusal, and the transaction goes on.
#[test]
fn a_function_call_cannot_make_a_value_larger_than_the_result_bound() {
    let fx = open();
    // SQLite's printf stops at the limit and gives NULL, for each width above it: no memory is taken for the value.
    for width in [999_999_999, 20 * 1_048_576] {
        assert_eq!(fx.rows("SELECT printf('%.*c', ?, 'x') AS a", &[SqlValue::Int(width)]), vec![row_of(&[("a", serde_json::Value::Null)])]);
    }
    let big = [
        "SELECT printf('%.*c', ?, 'x') || printf('%.*c', ?, 'y') AS a",
        "SELECT randomblob(999999999) AS a",
        "SELECT hex(zeroblob(500000000)) AS a",
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3000) \
         SELECT group_concat(printf('%.*c', 10000, 'x')) AS a FROM c",
    ];
    for text in big {
        // The first statement joins two texts of 10 MiB, each below the limit.
        let half = SqlValue::Int(10 * 1_048_576);
        let params: Vec<SqlValue> = if text.contains('?') { vec![half.clone(), half] } else { Vec::new() };
        let error = fx.refused(text, &params);
        assert_eq!(error.code, "too_many_rows", "{text}: {}", error.message);
    }
    let tx = fx.transaction();
    let TxReply::Failed(error) = tx.request(sql(big[1], Vec::new())) else { panic!("not refused") };
    assert_eq!(error.code, "too_many_rows");
    assert_eq!(tx.request(sql("UPDATE demo_notes SET n = 1", Vec::new())), TxReply::SqlRows(Vec::new()), "the transaction goes on");
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(2)));
}

/// Raw SQL cannot reach `_version` (spec 15.2): whatever a raw statement writes there, the commit stores one above
/// the highest version that the server knew for the id (a tombstone included), and a later record write works.
#[test]
fn the_commit_writes_the_version_of_each_raw_row_whatever_the_statement_wrote() {
    let fx = open();
    let max = SqlValue::Int(i64::MAX);
    fx.rows("INSERT INTO demo_notes (id, title, _version) VALUES (?, 'x', ?)", &[SqlValue::Text(test_id("n2")), max.clone()]);
    assert_eq!(fx.version("n2"), 1);
    assert_eq!(fx.last().changes[0].new.as_ref().unwrap().get("_version"), Some(&Value::Int(1)), "the feed sends the stamped version");
    let set: Row = [("title".to_string(), text("by record"))].into();
    fx.db.write_as(&Authority::Full, vec![Op::Update { collection: name("notes"), id: id("n2"), set }]).expect("a record update works");
    assert_eq!(fx.version("n2"), 2);

    // REPLACE over a stored row: one above its version.
    fx.rows("REPLACE INTO demo_notes (id, title, _version) VALUES (?, 'r', 1000)", &[SqlValue::Text(test_id("n2"))]);
    assert_eq!(fx.version("n2"), 3);
    // An upsert: its insert names a version, its update changes the row.
    fx.rows(
        "INSERT INTO demo_notes (id, title, _version) VALUES (?, 'u', 77) ON CONFLICT (id) DO UPDATE SET n = 5",
        &[SqlValue::Text(test_id("n2"))],
    );
    assert_eq!(fx.stored("notes", "n2").unwrap().get("n"), Some(&Value::Int(5)));
    assert_eq!(fx.version("n2"), 4);
    fx.rows(
        "INSERT INTO demo_notes (id, title, _version) VALUES (?, 'u', 77) ON CONFLICT (id) DO NOTHING",
        &[SqlValue::Text(test_id("n3"))],
    );
    assert_eq!(fx.version("n3"), 1);
    // Over a tombstone: one above the tombstone's version, also when the statement wrote a higher one.
    fx.db.write_as(&Authority::Full, vec![Op::Delete { collection: name("notes"), id: id("n2") }]).unwrap();
    fx.rows("INSERT INTO demo_notes (id, title, _version) VALUES (?, 'again', 5000)", &[SqlValue::Text(test_id("n2"))]);
    assert_eq!(fx.version("n2"), 5);
    // A negative version; a NULL and a text version break the column's constraints.
    fx.rows("INSERT INTO demo_notes (id, title, _version) VALUES (?, 'neg', -9)", &[SqlValue::Text(test_id("n4"))]);
    assert_eq!(fx.version("n4"), 1);
    for value in [SqlValue::Null, SqlValue::Text("abc".into())] {
        let error =
            fx.refused("INSERT INTO demo_notes (id, title, _version) VALUES (?, 'bad', ?)", &[SqlValue::Text(test_id("n5")), value]);
        assert_eq!(error.code, "invalid_row");
    }
    // `_seq` too: a raw insert that names the commit's own number, or another one, keeps the commit's number.
    let next = i64::try_from(fx.db.seq().unwrap()).unwrap() + 1;
    for (short, seq) in [("n6", next), ("n7", 0)] {
        fx.rows("INSERT INTO demo_notes (id, title, _seq) VALUES (?, 's', ?)", &[SqlValue::Text(test_id(short)), SqlValue::Int(seq)]);
        assert_eq!(fx.seq_of(short), i64::try_from(fx.last().seq).unwrap());
    }
}

/// The stamp of a raw statement that changed many rows stops at the end of the statement's time, as the statement
/// does: the commit is `hook_timeout` and nothing is stored; outside and inside a transaction.
#[test]
fn the_stamp_of_many_raw_rows_stops_at_the_end_of_the_time() {
    let fx = open_stepping(HookLimits {
        db_transaction: Duration::from_secs(3600),
        db_transaction_wall: Duration::from_secs(4 * 3600),
        ..long_limits()
    });
    let many = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 200) \
                INSERT INTO demo_audit (id, note) SELECT printf('7%025d', x), 'n' FROM c";
    let db = fx.db.clone();
    let error = answer_of(move || db.sql(origin(), many, &[])).unwrap_err();
    assert_eq!((error.code, error.reason.as_deref()), ("hook_timeout", Some("db_transaction")), "{}", error.message);
    let tx = fx.transaction();
    assert_eq!(tx.request(sql(many, Vec::new())), TxReply::SqlRows(Vec::new()));
    let TxReply::Failed(error) = tx.request(TxRequest::Commit { key: None }) else { panic!("the commit is not stopped") };
    assert_eq!((error.code, error.reason.as_deref()), ("hook_timeout", Some("db_transaction")));
    assert_eq!(fx.rows("SELECT count(*) AS n FROM demo_audit", &[]), vec![row_of(&[("n", 0.into())])]);
    assert_eq!(fx.commits().len(), 1);
}

/// `maxBytes` of a text field binds raw SQL too, by the `CHECK` of its column: a raw statement of server code, and a
/// write inside the auth scope to an extra field of `users`, as the auth crate writes. Both pass the authorizer of the
/// auth guard at the limit, so it does not refuse the `octet_length` of the `CHECK`.
#[test]
fn a_raw_write_above_the_max_bytes_of_a_text_field_fails_and_keeps_the_value() {
    let mut schema = auth_fixture::schema();
    for (collection, field) in [(auth_fixture::notes(), "body"), (auth_fixture::users(), "nick")] {
        let limited = ferrobase_data::Field {
            field_type: ferrobase_data::FieldType::Text,
            required: false,
            default: None,
            read: None,
            write: None,
            derived: false,
            max_bytes: Some(10),
        };
        schema.collections.get_mut(&collection).expect("in the fixture").fields.insert(field.into(), limited);
    }
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = auth_fixture::open_with(dir.path(), true, schema);
    let note = auth_fixture::row(&[("id", text(&test_id("n1"))), ("title", text("t")), ("owner", text(&test_id("alice")))]);
    db.system_write(vec![auth_fixture::insert_user("alice", &[])], |_| Ok(())).unwrap();
    db.system_write(vec![Op::Insert { collection: auth_fixture::notes(), row: note }], |_| Ok(())).unwrap();
    // Ten bytes; and six characters of two bytes each, and three of four bytes each, which are twelve.
    let (fits, too_long) = ("0123456789", ["0123456789x".to_string(), "é".repeat(6), "😀".repeat(3)]);

    for (update, read) in [
        ("UPDATE demo_notes SET body = ?", "SELECT body AS v FROM demo_notes"),
        ("UPDATE users SET nick = ?", "SELECT nick AS v FROM users"),
    ] {
        db.sql(origin(), update, &[SqlValue::Text(fits.into())]).unwrap_or_else(|e| panic!("{update}: {e:?}"));
        for value in &too_long {
            let error = db.sql(origin(), update, &[SqlValue::Text(value.clone())]).expect_err(update);
            assert_eq!(error.code, "invalid_row", "{update}: {}", error.message);
        }
        assert_eq!(db.sql(origin(), read, &[]).unwrap(), vec![row_of(&[("v", fits.into())])], "{update}");
    }

    let set_nick = |value: String| {
        db.system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE users SET nick = ?1", [value])?;
            Ok(())
        })
    };
    set_nick("abcdefghij".into()).expect("at the limit, in the auth scope");
    let error = set_nick("abcdefghijk".into()).expect_err("above the limit, in the auth scope");
    assert!(format!("{error:?}").contains("ck_users_nick"), "{error:?}");
    let nick = db.sql(origin(), "SELECT nick AS v FROM users", &[]).unwrap();
    assert_eq!(nick, vec![row_of(&[("v", "abcdefghij".into())])]);
}
