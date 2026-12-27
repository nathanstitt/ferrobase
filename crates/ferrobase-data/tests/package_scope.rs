//! The SQL scope of a Rust package (plan 4b, Task 2, a security task, ruling 11): `PackageDb` reaches the private tables
//! of its package, the tables of core and of its peers, and nothing else; it runs outside the auth scope, and it
//! changes no schema.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use crate::scripted::Scripted;
use crate::support;

use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use ferrobase_data::{
    Analyzer, AuthGuard, Busy, CollectionName, Database, HookSession, HookTable, Op, Options, Origin, PackageAccess, PackageName, Peers,
    QueryError, Row, Schema, SearchIndex, ServerCode, User, UserId, Value, WriteClaim, WriteError,
    package_scope::{PackageDb, PackageScope},
};
use rusqlite::Connection;

/// The wait for a step that a failure only can stop (no time bound on a pass).
const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

const ALLOW: &str = r#""rules": { "read": {}, "create": {}, "update": {}, "delete": {} }"#;

/// The private tables of the auth crate, as the fixture of `auth_scope.rs` has them, and the guarded `users` columns.
const GUARD: AuthGuard = AuthGuard {
    private_tables: &["_secrets", "_changes", "_marks"],
    users_columns: &["superuser", "disabled", "email"],
    changes_table: "_changes",
    trigger_insert_tables: &[],
    marks_table: "_marks",
    triggers: &[],
    trigger_tables: &[],
    trigger_columns: &[],
};

const PRIVATE_DDL: &str = r#"
    CREATE TABLE "_secrets" ("user" TEXT NOT NULL, "value" TEXT NOT NULL) STRICT;
    CREATE TABLE "_changes" ("n" INTEGER PRIMARY KEY AUTOINCREMENT, "user" TEXT NOT NULL, "kind" TEXT NOT NULL) STRICT;
    CREATE TABLE "_marks" ("seq" INTEGER PRIMARY KEY NOT NULL, "session" TEXT NOT NULL, "actor" TEXT NOT NULL,
        "user" TEXT NOT NULL, "at" INTEGER NOT NULL) STRICT;
    CREATE TABLE "_demo_state" ("id" TEXT PRIMARY KEY NOT NULL, "value" TEXT) STRICT;
    CREATE TABLE "_other_state" ("id" TEXT PRIMARY KEY NOT NULL, "value" TEXT) STRICT;
"#;

fn name(text: &str) -> PackageName {
    PackageName::parse(text).expect("package")
}

/// Core `users` (with the columns that auth guards), `demo/items` with a search index, and `other/things`.
fn schema() -> Schema {
    let core = format!(
        r#"{{"formatVersion": 6, "collections": {{ "users": {{
            "fields": {{
                "name": {{ "type": "text", "required": true, "default": "" }},
                "email": {{ "type": "text", "required": false }},
                "disabled": {{ "type": "bool", "required": true, "default": false }},
                "superuser": {{ "type": "bool", "required": true, "default": false }}
            }},
            "indexes": [], {ALLOW} }} }} }}"#
    );
    let demo = format!(
        r#"{{"formatVersion": 6, "collections": {{ "items": {{ "fields": {{ "title": {{ "type": "text", "required": false }} }}, "indexes": [], {ALLOW} }} }} }}"#
    );
    let other = format!(
        r#"{{"formatVersion": 6, "collections": {{ "things": {{ "fields": {{ "label": {{ "type": "text", "required": false }} }}, "indexes": [], {ALLOW} }} }} }}"#
    );
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &core).expect("core");
    let mut own = Schema::from_compiled(&name("demo"), &demo).expect("demo");
    let items = own.collections.iter_mut().find(|(collection, _)| collection.table() == "demo_items").expect("items").1;
    items.fields.get_mut("title").expect("title").max_bytes = Some(100);
    items.search = Some(SearchIndex { fields: vec!["title".into()], analyzer: Analyzer::Words, prefix_index: true });
    schema.merge(own).expect("merge demo");
    schema.merge(Schema::from_compiled(&name("other"), &other).expect("other")).expect("merge other");
    schema.validate().expect("valid");
    schema
}

struct Fx {
    db: Arc<Database>,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let schema = schema();
    let db = Database::open(
        &dir.path().join("data"),
        schema.clone(),
        Options { durability: ferrobase_data::Durability::Off, ..Options::default() },
    )
    .expect("open");
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(PRIVATE_DDL))).expect("writer").expect("tables");
    db.guard_auth(GUARD).expect("guard");
    Fx { db: Arc::new(db), _dir: dir }
}

impl Fx {
    /// `package` with its private tables and the required peers `peers`; both packages are installed.
    fn package_db(&self, package: &str, private: &[&str], peers: &[&str]) -> PackageDb {
        let required = peers.iter().map(|peer| name(peer)).collect();
        let demo = if package == "demo" { Peers { required, optional: BTreeSet::new() } } else { Peers::default() };
        let other = if package == "other" {
            Peers { required: peers.iter().map(|peer| name(peer)).collect(), optional: BTreeSet::new() }
        } else {
            Peers::default()
        };
        let access = Arc::new(PackageAccess::new([(name("demo"), demo), (name("other"), other)].into()));
        let scope =
            PackageScope { package: name(package), private_tables: private.iter().map(|table| (*table).to_string()).collect(), access };
        PackageDb::new(self.db.clone(), scope)
    }

    fn demo(&self) -> PackageDb {
        self.package_db("demo", &["_demo_state"], &["other"])
    }

    /// The count of the rows of `table`, read on the raw writer (no scope).
    fn count(&self, table: &'static str) -> i64 {
        let sql = match table {
            "demo_items" => "SELECT count(*) FROM \"demo_items\"",
            "other_things" => "SELECT count(*) FROM \"other_things\"",
            "_demo_state" => "SELECT count(*) FROM \"_demo_state\"",
            "_other_state" => "SELECT count(*) FROM \"_other_state\"",
            other => panic!("no count statement for {other}"),
        };
        self.db.with_writer(move |conn| conn.query_row(sql, [], |row| row.get(0))).expect("writer").expect("count")
    }
}

fn storage(error: rusqlite::Error) -> WriteError {
    WriteError::Storage(error.to_string())
}

fn count(conn: &Connection, sql: &str) -> rusqlite::Result<i64> {
    conn.query_row(sql, [], |row| row.get(0))
}

fn refused_read(db: &PackageDb, sql: &'static str) -> QueryError {
    db.read(move |conn| count(conn, sql)).expect_err(sql)
}

fn refused_write(db: &PackageDb, sql: &'static str) -> WriteError {
    db.write(move |tx| tx.execute_batch(sql).map_err(storage)).expect_err(sql)
}

/// S1: the private tables of the package, its collection (with a search index: FTS5 runs `PRAGMA data_version` by
/// itself), a peer's collection and a core table pass; the rows are there.
#[test]
fn own_private_and_peer_tables_pass() {
    let fx = open();
    let db = fx.demo();
    let (things, users) = db
        .write(|tx| {
            tx.execute("INSERT INTO _demo_state (id, value) VALUES ('a', 'x')", []).map_err(storage)?;
            tx.execute("INSERT INTO demo_items (id, title) VALUES ('i1', 'hello world')", []).map_err(storage)?;
            Ok((
                count(tx, "SELECT count(*) FROM other_things").map_err(storage)?,
                count(tx, "SELECT count(*) FROM users").map_err(storage)?,
            ))
        })
        .expect("the write passes");
    assert_eq!((things, users), (0, 0));
    assert_eq!(fx.count("demo_items"), 1);
    let value: String = db.read(|conn| conn.query_row("SELECT value FROM _demo_state WHERE id = 'a'", [], |row| row.get(0))).expect("read");
    assert_eq!(value, "x");
    // A read of the search index of the package's own collection passes too.
    let found = db.read(|conn| {
        count(
            conn,
            "SELECT count(*) FROM demo_items WHERE _doc IN (SELECT rowid FROM \"_demo_items:fts\" WHERE \"_demo_items:fts\" MATCH 'hello')",
        )
    });
    assert_eq!(found.expect("search read"), 1);
}

/// D4: the write of a collection with a search index passes, and the pragma of the same engine in a statement of the
/// package does not. The fixture must have the index, or the first half proves nothing.
#[test]
fn a_write_of_a_searchable_collection_passes_and_a_writing_pragma_does_not() {
    let fx = open();
    let shadows = fx
        .db
        .with_writer(|conn| count(conn, "SELECT count(*) FROM sqlite_schema WHERE name LIKE '%fts%'"))
        .expect("writer")
        .expect("count");
    assert!(shadows > 0, "the fixture has a search index");
    let db = fx.demo();
    db.write(|tx| tx.execute("UPDATE demo_items SET title = 'x' WHERE id = 'none'", []).map(|_| ()).map_err(storage)).expect("passes");
    db.write(|tx| tx.execute("INSERT INTO demo_items (id, title) VALUES ('i1', 'a b')", []).map(|_| ()).map_err(storage)).expect("insert");
    db.write(|tx| tx.execute("UPDATE demo_items SET title = 'c d' WHERE id = 'i1'", []).map(|_| ()).map_err(storage)).expect("update");
    db.write(|tx| tx.execute("DELETE FROM demo_items WHERE id = 'i1'", []).map(|_| ()).map_err(storage)).expect("delete");
    let error = refused_write(&db, "PRAGMA journal_mode = DELETE");
    assert_eq!(error.code(), "package_scope", "{error:?}");
    db.read(|conn| count(conn, "SELECT count(*) FROM pragma_table_info('demo_items')")).expect("a read-only pragma function passes");
}

/// S2: the private tables of another package and of core are refused, in a read and in a write; the twins pass (S1).
#[test]
fn other_private_tables_are_refused() {
    let fx = open();
    let db = fx.demo();
    for sql in ["SELECT count(*) FROM _other_state", "SELECT count(*) FROM _kv", "SELECT count(*) FROM _writes"] {
        let error = refused_read(&db, sql);
        assert_eq!(error.code(), "package_scope", "{sql}: {error:?}");
        assert!(error.to_string().starts_with("package_scope: the package demo cannot read or write the table _"), "{error}");
    }
    for sql in ["INSERT INTO _secrets (user, value) VALUES ('u', 'v')", "DELETE FROM _other_state", "UPDATE _other_state SET value = 'x'"] {
        let error = refused_write(&db, sql);
        assert_eq!(error.code(), "package_scope", "{sql}: {error:?}");
    }
    let secrets = fx.db.auth_read(|conn| count(conn, "SELECT count(*) FROM _secrets")).expect("the auth scope reads it");
    assert_eq!(secrets, 0);
    // The same private table of the owner passes with the owner's own declaration.
    let owner = fx.package_db("other", &["_other_state"], &[]);
    owner
        .write(|tx| tx.execute("INSERT INTO _other_state (id) VALUES ('o')", []).map(|_| ()).map_err(storage))
        .expect("the owner writes it");
    assert_eq!(fx.count("_other_state"), 1);
}

/// S3: the collection of a package that is not a peer is refused; with the peer it passes (S1).
#[test]
fn a_non_peer_collection_is_refused() {
    let fx = open();
    let db = fx.package_db("demo", &["_demo_state"], &[]);
    let error = refused_read(&db, "SELECT count(*) FROM other_things");
    assert_eq!(error.code(), "package_scope", "{error:?}");
    let error = refused_write(&db, "INSERT INTO other_things (id) VALUES ('t')");
    assert_eq!(error.code(), "package_scope", "{error:?}");
    assert_eq!(fx.count("other_things"), 0);
    // The twin: its own collection and a core table pass with no peer.
    db.read(|conn| Ok((count(conn, "SELECT count(*) FROM demo_items")?, count(conn, "SELECT count(*) FROM users")?)))
        .expect("own and core");
}

/// S4: a statement that a trigger runs is not judged: the trigger is the schema's.
#[test]
fn a_trigger_is_not_judged() {
    let fx = open();
    fx.db
        .with_writer(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER demo_items_to_state AFTER INSERT ON demo_items BEGIN INSERT INTO _demo_state (id) VALUES ('s' || NEW.id); END;
                 CREATE TRIGGER demo_items_to_other AFTER UPDATE ON demo_items BEGIN INSERT OR IGNORE INTO _other_state (id) VALUES ('u' || NEW.id); END;",
            )
        })
        .expect("writer")
        .expect("triggers");
    let db = fx.demo();
    db.write(|tx| {
        tx.execute("INSERT INTO demo_items (id, title) VALUES ('i1', 'a')", []).map_err(storage)?;
        tx.execute("UPDATE demo_items SET title = 'b' WHERE id = 'i1'", []).map_err(storage)?;
        Ok(())
    })
    .expect("the triggers run");
    assert_eq!((fx.count("_demo_state"), fx.count("_other_state")), (1, 1));
    // The twin: the same direct write into the other package's table is refused.
    let error = refused_write(&db, "INSERT INTO _other_state (id) VALUES ('direct')");
    assert_eq!(error.code(), "package_scope", "{error:?}");
    assert_eq!(fx.count("_other_state"), 1);
}

/// S5: DDL and a writing pragma are refused, and the schema stays as it was.
#[test]
fn ddl_is_refused() {
    let fx = open();
    let db = fx.demo();
    for sql in
        ["CREATE TABLE _demo_x (a)", "PRAGMA writable_schema = 1", "DROP TABLE _demo_state", "ALTER TABLE _demo_state ADD COLUMN y TEXT"]
    {
        let error = refused_write(&db, sql);
        assert_eq!(error.code(), "package_scope", "{sql}: {error:?}");
    }
    let error = db.read(|conn| conn.execute_batch("CREATE TEMP TABLE t (a)")).expect_err("a read has no DDL");
    assert_eq!(error.code(), "package_scope", "{error:?}");
    let made: i64 =
        fx.db.with_writer(|conn| count(conn, "SELECT count(*) FROM sqlite_schema WHERE name = '_demo_x'")).expect("writer").expect("count");
    assert_eq!(made, 0, "the refused CREATE TABLE made nothing");
    let columns: i64 =
        fx.db.with_writer(|conn| count(conn, "SELECT count(*) FROM pragma_table_info('_demo_state')")).expect("writer").expect("columns");
    assert_eq!(columns, 2, "the refused DROP and ALTER left the table as it was");
    assert_eq!(fx.count("_demo_state"), 0);
}

/// The value of `_meta.seq`, read on the raw writer.
fn seq(fx: &Fx) -> i64 {
    fx.db.with_writer(|conn| count(conn, "SELECT value FROM _meta WHERE key = 'seq'")).expect("writer").expect("seq")
}

/// A package cannot end, restart or nest the transaction of the writer: each statement is refused.
#[test]
fn a_transaction_statement_is_refused() {
    let fx = open();
    let db = fx.demo();
    for sql in ["COMMIT", "ROLLBACK", "BEGIN", "SAVEPOINT s", "RELEASE s"] {
        let error = refused_write(&db, sql);
        assert_eq!(error.code(), "package_scope", "{sql}: {error:?}");
    }
    let error = db.read(|conn| conn.execute_batch("BEGIN")).expect_err("a read cannot begin");
    assert_eq!(error.code(), "package_scope", "{error:?}");
}

/// A `COMMIT` of a package, then a write, then a failure: nothing is committed, and the sequence number stays.
#[test]
fn a_commit_inside_a_write_commits_nothing() {
    let fx = open();
    let db = fx.demo();
    let before = seq(&fx);
    let error = db
        .write(|tx| {
            let _ignored = tx.execute_batch("COMMIT");
            tx.execute("INSERT INTO _demo_state (id) VALUES ('kept?')", []).map_err(storage)?;
            Err::<(), _>(WriteError::Storage("the package failed".into()))
        })
        .expect_err("fails");
    assert_eq!(error.code(), "package_scope", "{error:?}");
    assert_eq!(fx.count("_demo_state"), 0);
    let error = db
        .write(|tx| {
            let _ignored = tx.execute_batch("COMMIT");
            tx.execute("INSERT INTO demo_items (id, title) VALUES ('i1', 'a')", []).map_err(storage)?;
            Ok(())
        })
        .expect_err("fails");
    assert_eq!(error.code(), "package_scope", "{error:?}");
    assert_eq!((fx.count("demo_items"), seq(&fx)), (0, before));
    let error = db
        .write(|tx| {
            tx.execute("INSERT INTO _demo_state (id) VALUES ('early')", []).map_err(storage)?;
            let _ignored = tx.execute_batch("ROLLBACK; BEGIN");
            Ok(())
        })
        .expect_err("fails");
    assert_eq!(error.code(), "package_scope", "{error:?}");
    assert_eq!(fx.count("_demo_state"), 0);
}

/// A statement that one package prepared and cached on a pooled reader is not run again for another package unjudged.
#[test]
fn a_cached_statement_of_one_package_is_judged_again_for_another() {
    let fx = open();
    let sql = "SELECT count(*) FROM _other_state";
    let cached = |db: &PackageDb| db.read(move |conn| conn.prepare_cached(sql)?.query_row([], |row| row.get::<_, i64>(0)));
    let owner = fx.package_db("other", &["_other_state"], &[]);
    assert_eq!(cached(&owner).expect("the owner reads it"), 0);
    let error = cached(&fx.demo()).expect_err("another package is refused");
    assert_eq!(error.code(), "package_scope", "{error:?}");
}

/// D3: `PackageDb` runs outside the auth scope: no guarded column of `users` is writable (the guard of the auth crate
/// does not refuse a read of `users`, in any scope); the twin writes an unguarded column.
#[test]
fn the_auth_guard_holds_for_a_package() {
    let fx = open();
    fx.db
        .with_writer(|conn| conn.execute_batch("INSERT INTO users (id, name, email) VALUES ('u1', 'ann', 'ann@example.com')"))
        .expect("writer")
        .expect("a user");
    let db = fx.demo();
    let name: String =
        db.read(|conn| conn.query_row("SELECT name FROM users WHERE id = 'u1'", [], |row| row.get(0))).expect("an unguarded column");
    assert_eq!(name, "ann");
    let error = refused_write(&db, "UPDATE users SET superuser = 1 WHERE id = 'u1'");
    assert_eq!(error.code(), "package_scope", "{error:?}");
    let error = refused_write(&db, "UPDATE users SET email = 'x@example.com' WHERE id = 'u1'");
    assert_eq!(error.code(), "package_scope", "{error:?}");
    let superuser: i64 = fx
        .db
        .with_writer(|conn| conn.query_row("SELECT superuser FROM users WHERE id = 'u1'", [], |row| row.get(0)))
        .expect("writer")
        .expect("read");
    assert_eq!(superuser, 0);
    // The twin: an unguarded column of the same row is writable.
    db.write(|tx| tx.execute("UPDATE users SET name = 'bea' WHERE id = 'u1'", []).map(|_| ()).map_err(storage)).expect("name");
}

/// A refusal that the package ignores still refuses the write: nothing of the batch commits.
#[test]
fn a_refusal_that_the_package_ignores_still_fails_and_rolls_back() {
    let fx = open();
    let db = fx.demo();
    let error = db
        .write(|tx| {
            tx.execute("INSERT INTO _demo_state (id) VALUES ('kept?')", []).map_err(storage)?;
            let _ignored = tx.execute("INSERT INTO _other_state (id) VALUES ('no')", []);
            Ok(())
        })
        .expect_err("the refusal wins");
    assert_eq!(error.code(), "package_scope", "{error:?}");
    assert_eq!((fx.count("_demo_state"), fx.count("_other_state")), (0, 0));
}

/// Spec 8.9 for the write of a package function: a write whose call gave its claim up before the writer began does not
/// run (no row, no commit), and the twin with a fresh claim commits and gives its sequence.
#[test]
fn a_package_write_of_an_ended_call_does_not_run() {
    let fx = open();
    let db = fx.demo();
    let insert = |id: &'static str| {
        move |tx: &rusqlite::Transaction<'_>| tx.execute("INSERT INTO demo_items (id) VALUES (?1)", [id]).map(|_| ()).map_err(storage)
    };

    let gone = WriteClaim::new();
    assert!(gone.give_up(), "the writer had not begun");
    let error = db.write_claimed(gone, insert("late")).expect_err("the call ended");
    assert_eq!(error.code(), "server_error", "{error:?}");
    assert_eq!(fx.count("demo_items"), 0, "no row of a write that came after the end");

    let (seq, ()) = db.write_claimed(WriteClaim::new(), insert("kept")).expect("a live call writes");
    assert!(seq.is_some(), "the commit has a sequence");
    assert_eq!(fx.count("demo_items"), 1);
}

/// The caller write has the same rule: a claim that is gone gives `server_error` before any guard or session.
#[test]
fn a_caller_write_of_an_ended_call_does_not_run() {
    use ferrobase_data::NoServerCode;
    let fx = open();
    let db = fx.demo();
    let user = User::server(UserId::from("u1"), "user".into());
    let origin = Origin::new("r1".into(), Some(user.clone()));
    let ops = vec![Op::Insert {
        collection: ferrobase_data::CollectionName::parse("demo/items").expect("collection"),
        row: [("id".to_string(), ferrobase_data::Value::Text(ferrobase_data::test_id("a")))].into(),
    }];
    let gone = WriteClaim::new();
    assert!(gone.give_up());
    let error = db.write_for_user(&user, (origin, None), ops, (&NoServerCode, gone)).expect_err("the call ended");
    assert_eq!(error.code(), "server_error", "{error:?}");
    assert_eq!(fx.count("demo_items"), 0);
}

/// Server code with a session, whose guard counts its calls.
struct CountedGuard(AtomicUsize);

impl ServerCode for CountedGuard {
    fn session(&self, _ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        Ok(Some(Scripted::boxed(HookTable::default(), Vec::new()).0))
    }

    fn guard(&self, _: &mut dyn HookSession, _: &User, _: &Origin, _: &[Op], _: &[Option<Row>]) -> Result<(), WriteError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

/// A write guard that covers the updates of `demo/items` and counts its checks.
struct CountingUpdates(Arc<std::sync::atomic::AtomicUsize>);

impl ferrobase_data::WriteGuard for CountingUpdates {
    fn covers(&self, collection: &ferrobase_data::CollectionName, operation: ferrobase_data::Operation) -> bool {
        collection.to_string() == "demo/items" && operation == ferrobase_data::Operation::Update
    }

    fn check(&self, _op: &ferrobase_data::GuardedOp<'_>) -> Result<(), WriteError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

/// A caller write above `maxBytes` (`title` of `demo/items`: 100 bytes) is refused before the guard gets the value. The
/// write at the limit proves that the guard runs.
#[test]
fn a_caller_write_above_max_bytes_runs_no_guard() {
    let fx = open();
    let db = fx.demo();
    let user = User::server(UserId::from("u1"), "user".into());
    let code = CountedGuard(AtomicUsize::new(0));
    let write = |id: &str, bytes: usize| {
        let row = [("id", ferrobase_data::test_id(id)), ("title", "x".repeat(bytes))];
        let row = row.map(|(field, value)| (field.to_string(), Value::Text(value))).into();
        let ops = vec![Op::Insert { collection: CollectionName::parse("demo/items").expect("collection"), row }];
        db.write_for_user(&user, (Origin::new("r1".into(), Some(user.clone())), None), ops, (&code, WriteClaim::new())).map(|_| ())
    };

    let refused = write("a", 101).expect_err("above the limit");
    assert_eq!((refused.code(), code.0.load(Ordering::Relaxed)), ("invalid_row", 0), "{refused}");
    assert_eq!(write("b", 100).map_err(|error| error.to_string()), Ok(()));
    assert_eq!(code.0.load(Ordering::Relaxed), 1);
}

/// Plan dav-4, Task 3d, fix round 1 (Important 1): the write of a function's caller carries one claim over all its
/// attempts. The guarded row changes after the guards of attempt 1 read it, so the writer refuses attempt 1 with
/// `write_conflict` and puts the claim back; attempt 2 runs the guard again and commits with the same claim. The twin
/// of the end rule: a claim that is gone still does not run (`a_caller_write_of_an_ended_call_does_not_run`).
#[test]
fn a_caller_write_runs_again_after_a_conflict_with_the_same_claim() {
    use ferrobase_data::{Authority, CollectionName, NoServerCode, Op, Origin, User, UserId, Value, test_id};
    let fx = open();
    let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    fx.db.write_guards().add(&name("demo"), Arc::new(CountingUpdates(checks.clone())));
    let items = CollectionName::parse("demo/items").expect("collection");
    let id = test_id("a");
    let title = |text: &str| [("title".to_string(), Value::Text(text.into()))].into_iter().collect::<ferrobase_data::Row>();
    let mut row = title("first");
    row.insert("id".into(), Value::Text(id.clone()));
    fx.db.write_as(&Authority::Full, vec![Op::Insert { collection: items.clone(), row }]).expect("insert");

    let hold = fx.db.hold_after_guards_for_tests(1);
    let db = fx.demo();
    let user = User::server(UserId::from("u1"), "user".into());
    let origin = Origin::new("r1".into(), Some(user.clone()));
    let ops = vec![Op::Update { collection: items.clone(), id: id.clone().into(), set: title("mine") }];
    let writer = ferrobase_spawn::spawn_thread(move || db.write_for_user(&user, (origin, None), ops, (&NoServerCode, WriteClaim::new())));
    hold.reached.recv_timeout(HANG_GUARD).expect("the write reaches the hold after its guards");
    fx.db
        .write_as(&Authority::Full, vec![Op::Update { collection: items.clone(), id: id.clone().into(), set: title("between") }])
        .expect("between");
    hold.release.send(()).expect("release");
    let written = writer.join().expect("the writer thread");

    assert!(written.is_ok(), "attempt 2 commits with the same claim: {written:?}");
    assert_eq!(checks.load(std::sync::atomic::Ordering::SeqCst), 2, "the guard ran again on the new row");
    let stored = fx.db.get_record(&Authority::Full, &items, &ferrobase_data::RowId::from(id)).expect("read").expect("row");
    assert_eq!(stored.get("title"), Some(&Value::Text("mine".into())));
}

/// Plan dav-4, Task 3d, fix round 2 (New 1): the end of the call gives the claim up while the writer holds the begun
/// write (`give_up` gives false: the end waits). The write gets `write_conflict`, so the writer gives it back; the claim
/// is then gone, and the retry does not run: the call ends with `server_error`, one guard run, and the row of the other
/// write. Without the record of that end, the claim went back to "not begun" and the retry committed after the end.
#[test]
fn a_caller_write_given_up_while_begun_does_not_run_again_after_a_conflict() {
    use ferrobase_data::{Authority, CollectionName, NoServerCode, Op, Origin, User, UserId, Value, test_id};
    let fx = open();
    let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    fx.db.write_guards().add(&name("demo"), Arc::new(CountingUpdates(checks.clone())));
    let items = CollectionName::parse("demo/items").expect("collection");
    let id = test_id("a");
    let title = |text: &str| [("title".to_string(), Value::Text(text.into()))].into_iter().collect::<ferrobase_data::Row>();
    let mut row = title("first");
    row.insert("id".into(), Value::Text(id.clone()));
    fx.db.write_as(&Authority::Full, vec![Op::Insert { collection: items.clone(), row }]).expect("insert");

    let hold = fx.db.hold_after_guards_for_tests(1);
    let db = fx.demo();
    let user = User::server(UserId::from("u1"), "user".into());
    let origin = Origin::new("r1".into(), Some(user.clone()));
    let ops = vec![Op::Update { collection: items.clone(), id: id.clone().into(), set: title("mine") }];
    let claim = WriteClaim::new();
    let held = claim.clone();
    let writer = ferrobase_spawn::spawn_thread(move || db.write_for_user(&user, (origin, None), ops, (&NoServerCode, held)));
    hold.reached.recv_timeout(HANG_GUARD).expect("the write reaches the hold after its guards");
    fx.db
        .write_as(&Authority::Full, vec![Op::Update { collection: items.clone(), id: id.clone().into(), set: title("between") }])
        .expect("between");
    // The writer takes the claim of attempt 1 and holds the batch there; the end of the call comes now.
    let (begun, go_on) = fx.db.hold_next_write_for_tests("write_begun");
    hold.release.send(()).expect("release");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().expect("runtime");
    let begun = runtime.block_on(async { tokio::time::timeout(HANG_GUARD, begun).await });
    begun.expect("the writer holds the begun write").expect("the hold");
    assert!(!claim.give_up(), "the writer began the write: the end waits for its answer");
    go_on.send(()).expect("go on");
    let written = writer.join().expect("the writer thread");

    assert_eq!(written.map_err(|error| error.code()).err(), Some("server_error"), "the retry after the end does not run");
    assert_eq!(checks.load(std::sync::atomic::Ordering::SeqCst), 1, "the guards did not run again");
    let stored = fx.db.get_record(&Authority::Full, &items, &ferrobase_data::RowId::from(id)).expect("read").expect("row");
    assert_eq!(stored.get("title"), Some(&Value::Text("between".into())));
}

/// A write guard whose `covers` changes its answer between calls (as a guard that reads the registry entries of a pool
/// can, when the pool changes): no on the second call, yes on each other call. It counts its checks.
struct ChangingCovers {
    calls: std::sync::atomic::AtomicUsize,
    checks: Arc<std::sync::atomic::AtomicUsize>,
}

impl ferrobase_data::WriteGuard for ChangingCovers {
    fn covers(&self, _collection: &ferrobase_data::CollectionName, _operation: ferrobase_data::Operation) -> bool {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) != 1
    }

    fn check(&self, _op: &ferrobase_data::GuardedOp<'_>) -> Result<(), WriteError> {
        self.checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

/// Plan dav-4, Task 3d, fix round 2 (Minor 3 of the review): the coverage of an op is decided one time, in
/// `guard_read`, and the check runs exactly those guards. The guard's `covers` says yes to the first question (do the
/// guards read rows?), no in `guard_read` (so the row of the op has no recorded version), and yes after. No guard runs:
/// a guard never checks an op whose row the writer does not check. The twin: a guard that answers yes each time runs
/// one time (`a_caller_write_runs_again_after_a_conflict_with_the_same_claim` counts two runs over two attempts).
#[test]
fn a_guard_runs_only_on_an_op_whose_coverage_guard_read_decided() {
    use ferrobase_data::{Authority, CollectionName, NoServerCode, Op, Origin, User, UserId, Value, test_id};
    let fx = open();
    let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let guard = ChangingCovers { calls: std::sync::atomic::AtomicUsize::new(0), checks: checks.clone() };
    fx.db.write_guards().add(&name("demo"), Arc::new(guard));
    let items = CollectionName::parse("demo/items").expect("collection");
    let id = test_id("a");
    let row = [("id".to_string(), Value::Text(id.clone())), ("title".to_string(), Value::Text("first".into()))].into_iter().collect();
    fx.db.write_as(&Authority::Full, vec![Op::Insert { collection: items.clone(), row }]).expect("insert");

    let db = fx.demo();
    let user = User::server(UserId::from("u1"), "user".into());
    let origin = Origin::new("r1".into(), Some(user.clone()));
    let set = [("title".to_string(), Value::Text("mine".into()))].into_iter().collect();
    let ops = vec![Op::Update { collection: items, id: id.into(), set }];
    let written = db.write_for_user(&user, (origin, None), ops, (&NoServerCode, WriteClaim::new()));
    assert!(written.is_ok(), "{written:?}");
    assert_eq!(checks.load(std::sync::atomic::Ordering::SeqCst), 0, "a guard ran on an op that guard_read did not cover");
}
