//! The guard of spec 5.5 against the runtime: server code on the writer and on a reader, outside the auth scope. The
//! cases come from the security review of Task 6 (probes P1 to P9). Migrations and `install` run before the guard is
//! set, so a database that is open with no guard stands for them.
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use ferrobase_auth::schema::install;
use ferrobase_data::{Database, Op, Options, PackageName, Row, Schema, UserChange, Value, WriteError, explain_denied, test_id};
use ferrobase_migrate::create_statements;
use ferrobase_sync::test_support::CORE_SCHEMA;

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::core(), CORE_SCHEMA).expect("the core schema");
    schema.validate().expect("valid");
    schema
}

fn users() -> ferrobase_data::CollectionName {
    ferrobase_data::CollectionName::parse("users").expect("users")
}

type Changes = Arc<Mutex<Vec<UserChange>>>;

/// The database in `dir` with the core `users` table; with no guard (a new process before `install`).
fn open_bare(dir: &Path) -> (Database, Changes) {
    let changes = Changes::default();
    let seen = changes.clone();
    let options = Options {
        on_user_changes: Box::new(move |found| seen.lock().expect("lock").extend(found)),
        wait_for_disk: false,
        ..Options::default()
    };
    let schema = schema();
    let db = Database::open(&dir.join("db"), schema.clone(), options).expect("open");
    let statements = create_statements(&schema, "users").expect("ddl");
    db.with_writer(move |conn| -> rusqlite::Result<()> {
        let made: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'users')", [], |r| r.get(0))?;
        if !made {
            for statement in statements {
                conn.execute_batch(&statement)?;
            }
        }
        Ok(())
    })
    .expect("writer")
    .expect("users");
    (db, changes)
}

/// The database with the auth tables, the triggers and the guard, and three users: `root` (the one superuser),
/// `mallory` and `off` (disabled), each with a credentials row.
fn open(dir: &Path) -> (Database, Changes) {
    let (db, changes) = open_bare(dir);
    install(&db).expect("install");
    db.system_write(vec![user("root", true, false), user("mallory", false, false), user("off", false, true)], |tx| {
        for name in ["root", "mallory", "off"] {
            tx.execute(
                "INSERT INTO _credentials (user, email, password, password_at) VALUES (?1, ?2, 'phc', 0)",
                [id(name), format!("{name}@x.test")],
            )?;
        }
        Ok::<(), WriteError>(())
    })
    .expect("users");
    changes.lock().expect("lock").clear();
    (db, changes)
}

fn id(name: &str) -> String {
    test_id(name)
}

fn user(name: &str, superuser: bool, disabled: bool) -> Op {
    let row: Row = [
        ("id".to_string(), Value::Text(id(name))),
        ("superuser".to_string(), Value::Bool(superuser)),
        ("disabled".to_string(), Value::Bool(disabled)),
    ]
    .into_iter()
    .collect();
    Op::Insert { collection: users(), row }
}

/// `sql` with `with_writer` (server code), with the guard's message.
fn raw(db: &Database, sql: &str) -> Result<usize, String> {
    let sql = sql.to_string();
    db.with_writer(move |conn| conn.execute(&sql, []).map_err(|error| explain_denied(error).to_string())).expect("writer")
}

/// `sql` with `with_writer`, as one batch (a statement that gives rows, such as a pragma that sets a value).
fn raw_batch(db: &Database, sql: &str) -> Result<(), String> {
    let sql = sql.to_string();
    db.with_writer(move |conn| conn.execute_batch(&sql).map_err(|error| explain_denied(error).to_string())).expect("writer")
}

fn refused(db: &Database, sql: &str, name: &str) {
    let error = raw_batch(db, sql).expect_err(sql);
    assert!(error.contains("auth guard") && error.contains(name), "{sql}: {error}");
}

fn count(db: &Database, sql: &'static str) -> i64 {
    db.auth_read(move |conn| conn.query_row(sql, [], |r| r.get(0))).expect("read")
}

fn flags(db: &Database, name: &str) -> (bool, bool) {
    let id = id(name);
    db.auth_read(move |c| c.query_row("SELECT superuser, disabled FROM users WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))))
        .expect("read")
}

/// Review item 1 (probes P1, P5, P7): outside the scope, no DDL touches `users` or a private table, and no trigger of
/// any name goes on `users`.
#[test]
fn ddl_on_users_and_private_tables_is_refused_outside_the_scope() {
    let dir = tempfile::tempdir().expect("dir");
    let (db, _) = open(dir.path());
    for sql in [
        "DROP TRIGGER users_auth_columns_insert",
        "DROP TRIGGER users_last_superuser_delete",
        "DROP TRIGGER users_auth_change_delete",
        "CREATE TRIGGER users_other AFTER UPDATE ON users BEGIN SELECT 1; END",
        "CREATE TEMP TRIGGER users_temp AFTER UPDATE ON users BEGIN SELECT 1; END",
        "CREATE TRIGGER app_spy AFTER UPDATE OF name ON users BEGIN SELECT 1; END",
        "CREATE INDEX users_name ON users (name)",
        "DROP INDEX \"ix_users:_seq\"",
        "ALTER TABLE users RENAME TO users_old",
        "ALTER TABLE users ADD COLUMN extra TEXT",
        "ALTER TABLE users RENAME COLUMN name TO shown",
        "DROP TABLE users",
    ] {
        refused(&db, sql, "users");
    }
    for sql in [
        "CREATE INDEX _credentials_password ON _credentials (password)",
        "DROP INDEX _credentials_email",
        "ALTER TABLE _credentials RENAME TO c2",
        "ALTER TABLE _credentials ADD COLUMN extra TEXT",
        "DROP TABLE _credentials",
        "CREATE TRIGGER spy AFTER INSERT ON _sessions BEGIN SELECT 1; END",
    ] {
        let table = if sql.contains("_sessions") { "_sessions" } else { "_credentials" };
        refused(&db, sql, table);
    }
    // Each listed trigger is still there, and still holds: the last superuser stays.
    assert_eq!(count(&db, "SELECT count(*) FROM sqlite_schema WHERE type = 'trigger' AND tbl_name = 'users'"), 7);
    let error = raw(&db, &format!("DELETE FROM users WHERE id = '{}'", id("root"))).expect_err("the last superuser");
    assert!(error.contains("last_superuser"), "{error}");
    // The positive control: the same DDL on a table of the app passes.
    for sql in [
        "CREATE TABLE notes (id TEXT PRIMARY KEY, body TEXT)",
        "CREATE INDEX notes_body ON notes (body)",
        "CREATE TRIGGER notes_spy AFTER INSERT ON notes BEGIN SELECT 1; END",
        "DROP TRIGGER notes_spy",
        "DROP INDEX notes_body",
        "ALTER TABLE notes ADD COLUMN extra TEXT",
        "ALTER TABLE notes RENAME TO notes2",
        "DROP TABLE notes2",
    ] {
        raw_batch(&db, sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

/// Review item 1: a migration runs before the guard, so it can rebuild `users`; `install` then makes the triggers again.
#[test]
fn ddl_before_the_guard_passes() {
    let dir = tempfile::tempdir().expect("dir");
    drop(open(dir.path()));
    let (db, _) = open_bare(dir.path());
    raw_batch(&db, "DROP TRIGGER users_auth_columns_insert; CREATE INDEX users_name ON users (name); DROP INDEX users_name")
        .expect("no guard yet");
    install(&db).expect("install");
    assert_eq!(count(&db, "SELECT count(*) FROM sqlite_schema WHERE type = 'trigger' AND tbl_name = 'users'"), 7);
}

/// Review item 2 (probes P4, P9): a view cannot take the name of a listed trigger, so its reads never pass as a
/// trigger's.
#[test]
fn a_view_cannot_take_the_name_of_a_listed_trigger() {
    let dir = tempfile::tempdir().expect("dir");
    let (db, _) = open(dir.path());
    refused(&db, "CREATE VIEW users_auth_change_delete AS SELECT email, password FROM _credentials", "users_auth_change_delete");
    refused(&db, "CREATE TEMP VIEW users_auth_change_role AS SELECT email FROM _credentials", "users_auth_change_role");
    // A view of another name over a private table can exist, but no read through it passes, on the writer or a reader.
    raw_batch(&db, "CREATE VIEW leak AS SELECT email FROM _credentials").expect("a view of another name");
    let error = db
        .with_writer(|c| {
            c.query_row("SELECT group_concat(email) FROM leak", [], |r| r.get::<_, String>(0)).map_err(|e| explain_denied(e).to_string())
        })
        .expect("writer")
        .expect_err("a read through the view");
    assert!(error.contains("_credentials"), "{error}");
    let error = db.reader_read(|c| c.query_row("SELECT count(*) FROM leak", [], |r| r.get::<_, i64>(0))).expect_err("reader");
    assert!(error.to_string().contains("_credentials"), "{error}");
    // The positive control: a view over `users` reads.
    raw_batch(&db, "CREATE VIEW names AS SELECT id, name FROM users").expect("a view of users");
    assert_eq!(db.reader_read(|c| c.query_row("SELECT count(*) FROM names", [], |r| r.get::<_, i64>(0))).expect("read"), 3);
}

/// Review item 2: `install` refuses a database where an object that is not a trigger has the name of a listed trigger:
/// its reads would pass as the trigger's.
#[test]
fn install_refuses_another_object_with_a_listed_name() {
    let dir = tempfile::tempdir().expect("dir");
    let (db, _) = open_bare(dir.path());
    raw_batch(&db, "CREATE VIEW users_auth_change_delete AS SELECT 1").expect("before the guard");
    let error = install(&db).expect_err("a view with a listed name");
    assert!(error.message.contains("users_auth_change_delete"), "{}", error.message);
}

/// Review item 3 (probe P3): outside the scope, the id of a user cannot change.
#[test]
fn the_id_of_a_user_is_immutable_outside_the_scope() {
    let dir = tempfile::tempdir().expect("dir");
    let (db, changes) = open(dir.path());
    refused(&db, &format!("UPDATE users SET id = '01HTMPTMPTMPTMPTMPTMPTMPTM' WHERE id = '{}'", id("mallory")), "users.id");
    refused(&db, &format!("UPDATE users SET id = '{}' WHERE id = '{}'", id("mallory"), id("root")), "users.id");
    // An upsert that moves the id is refused too.
    refused(
        &db,
        &format!("INSERT INTO users (id) VALUES ('{}') ON CONFLICT (id) DO UPDATE SET id = '01HTMPTMPTMPTMPTMPTMPTMPTM'", id("mallory")),
        "users.id",
    );
    let owner = |name: &str| -> String {
        let id = id(name);
        db.auth_read(move |c| c.query_row("SELECT email FROM _credentials WHERE user = ?1", [id], |r| r.get(0))).expect("read")
    };
    assert_eq!(owner("mallory"), "mallory@x.test");
    assert_eq!(flags(&db, "mallory"), (false, false));
    assert_eq!(*changes.lock().expect("lock"), []);
    // The positive control: another column of the same row.
    raw(&db, &format!("UPDATE users SET name = 'M' WHERE id = '{}'", id("mallory"))).expect("name");
}

/// Review item 3 (probe P2): outside the scope, no pragma changes the state of a connection; the reads that the server
/// needs pass.
#[test]
fn state_pragmas_are_refused_outside_the_scope() {
    let dir = tempfile::tempdir().expect("dir");
    let (db, changes) = open(dir.path());
    for sql in [
        "PRAGMA recursive_triggers = OFF",
        "PRAGMA foreign_keys = OFF",
        "PRAGMA writable_schema = ON",
        "PRAGMA main.writable_schema = 1",
        "PRAGMA journal_mode = DELETE",
        "PRAGMA synchronous = FULL",
        "PRAGMA query_only = ON",
        "PRAGMA defer_foreign_keys = ON",
        "PRAGMA ignore_check_constraints = ON",
        "PRAGMA trusted_schema = ON",
        "PRAGMA cell_size_check = OFF",
        "PRAGMA user_version = 7",
        "PRAGMA schema_version = 1",
        "PRAGMA application_id = 7",
        "PRAGMA wal_checkpoint(TRUNCATE)",
        "PRAGMA optimize",
        "PRAGMA incremental_vacuum",
        "PRAGMA shrink_memory",
        "PRAGMA case_sensitive_like = ON",
        "PRAGMA reverse_unordered_selects = ON",
    ] {
        let error = raw_batch(&db, sql).expect_err(sql);
        assert!(error.contains("auth guard") && error.contains("pragma"), "{sql}: {error}");
    }
    // The pragma did not change: the replace of an existing user still deletes it as a delete (ruling R-i), and the
    // replace of the last superuser still aborts.
    let off = id("off");
    let replaced = db
        .with_writer(move |c| c.execute("INSERT OR REPLACE INTO users (id) VALUES (?1)", [off]).map_err(|e| explain_denied(e).to_string()));
    replaced.expect("writer").expect("replace");
    assert_eq!(*changes.lock().expect("lock"), [UserChange { user: id("off"), kind: "deleted".into() }]);
    assert_eq!(count(&db, "SELECT count(*) FROM _credentials"), 2, "the delete trigger ran");
    let root = id("root");
    let error = db
        .with_writer(move |c| c.execute("INSERT OR REPLACE INTO users (id) VALUES (?1)", [root]).map_err(|e| explain_denied(e).to_string()))
        .expect("writer")
        .expect_err("the last superuser");
    assert!(error.contains("last_superuser"), "{error}");
    assert_eq!(flags(&db, "root"), (true, false));
    // A reader cannot leave query-only.
    let error = db.reader_read(|c| c.execute_batch("PRAGMA query_only = OFF")).expect_err("reader");
    assert!(error.to_string().contains("pragma"), "{error}");
    // The positive control: the reads of the server.
    for sql in [
        "PRAGMA recursive_triggers",
        "PRAGMA foreign_keys",
        "PRAGMA synchronous",
        "PRAGMA journal_mode",
        "PRAGMA table_info(users)",
        "PRAGMA table_xinfo(\"users\")",
        "PRAGMA index_list(users)",
        "PRAGMA foreign_key_list(users)",
        "PRAGMA compile_options",
        "PRAGMA data_version",
    ] {
        raw_batch(&db, sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    let tables: i64 = db
        .with_writer(|c| c.query_row("SELECT count(*) FROM pragma_table_list WHERE schema = 'main'", [], |r| r.get(0)))
        .expect("writer")
        .expect("pragma_table_list");
    assert!(tables > 0);
}

/// Review item 5 (probe P8): no private table counts in `sqlite_sequence`, and server code cannot write the counters.
#[test]
fn sqlite_sequence_holds_no_private_counter() {
    let dir = tempfile::tempdir().expect("dir");
    let (db, changes) = open(dir.path());
    db.system_write(
        vec![Op::Update {
            collection: users(),
            id: id("mallory").into(),
            set: [("role".to_string(), Value::Text("admin".into()))].into_iter().collect(),
        }],
        |_| Ok(()),
    )
    .expect("role");
    let private: i64 = db
        .auth_read(|c| {
            c.query_row("SELECT count(*) FROM sqlite_schema WHERE name = 'sqlite_sequence'", [], |r| r.get::<_, i64>(0)).and_then(|made| {
                if made == 0 {
                    Ok(0)
                } else {
                    c.query_row("SELECT count(*) FROM sqlite_sequence WHERE name LIKE '\\_%' ESCAPE '\\'", [], |r| r.get(0))
                }
            })
        })
        .expect("read");
    assert_eq!(private, 0, "a private table has an AUTOINCREMENT counter");
    // An app table with AUTOINCREMENT has a counter, which server code cannot write outside the scope.
    raw_batch(&db, "CREATE TABLE log (n INTEGER PRIMARY KEY AUTOINCREMENT, x TEXT); INSERT INTO log (x) VALUES ('a')").expect("app table");
    refused(&db, "UPDATE sqlite_sequence SET seq = 9223372036854775807 WHERE name = '_auth_changes'", "sqlite_sequence");
    refused(&db, "INSERT INTO sqlite_sequence (name, seq) VALUES ('_auth_changes', 9223372036854775807)", "sqlite_sequence");
    refused(&db, "DELETE FROM sqlite_sequence", "sqlite_sequence");
    // The positive control: AUTOINCREMENT itself still works, and the next change reaches auth.
    raw_batch(&db, "INSERT INTO log (x) VALUES ('b')").expect("autoincrement");
    changes.lock().expect("lock").clear();
    db.system_write(
        vec![Op::Update {
            collection: users(),
            id: id("mallory").into(),
            set: [("disabled".to_string(), Value::Bool(true))].into_iter().collect(),
        }],
        |_| Ok(()),
    )
    .expect("disable");
    assert_eq!(*changes.lock().expect("lock"), [UserChange { user: id("mallory"), kind: "disabled".into() }]);
}

/// Review item 6: a read of a table with no column (`count(*)`) names the table alone.
#[test]
fn a_refused_read_with_no_column_names_the_table() {
    let dir = tempfile::tempdir().expect("dir");
    let (db, _) = open(dir.path());
    let error = db.reader_read(|c| c.query_row("SELECT count(*) FROM _credentials", [], |r| r.get::<_, i64>(0))).expect_err("reader");
    let text = error.to_string();
    assert!(text.contains("the table _credentials") && !text.contains("_credentials.:"), "{text}");
}
