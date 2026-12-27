//! The guard of spec 5.5 against the runtime: server code on the writer and on a reader, outside the auth scope. The
//! cases come from the security review of Task 6 (probes P1 to P9). Migrations and `install` run before the guard is
//! set, so a database that is open with no guard stands for them.
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use ferrobase_auth::schema::install;
use ferrobase_data::{
    Database, Op, Options, Origin, PackageName, Row, Schema, SqlValue, UserChange, Value, WriteError, explain_denied, test_id,
};
use ferrobase_migrate::create_statements;
use ferrobase_sync::test_support::CORE_SCHEMA;

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE_SCHEMA).expect("the core schema");
    schema.validate().expect("valid");
    schema
}

fn users() -> ferrobase_data::CollectionName {
    ferrobase_data::CollectionName::parse("users").expect("users")
}

type Changes = Arc<Mutex<Vec<UserChange>>>;

/// The database in `dir` with the core tables that the auth triggers use (`users`, the group tables, `app_passwords`);
/// with no guard (a new process before `install`).
fn open_bare(dir: &Path) -> (Database, Changes) {
    let changes = Changes::default();
    let seen = changes.clone();
    let options = Options {
        on_user_changes: Box::new(move |found| seen.lock().expect("lock").extend(found)),
        durability: ferrobase_data::Durability::Off,
        ..Options::default()
    };
    let schema = schema();
    let db = Database::open(&dir.join("db"), schema.clone(), options).expect("open");
    // `install` makes triggers on `user_groups` and `app_passwords`, so those core tables are made too.
    let statements: Vec<String> = ["users", "user_groups", "group_members", "app_passwords"]
        .into_iter()
        .flat_map(|table| create_statements(&schema, table).expect("ddl"))
        .collect();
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
    .expect("the core tables");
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

/// The changes given so far, as (user, kind): the row number does not matter here.
fn given(changes: &Changes) -> Vec<(String, String)> {
    changes.lock().expect("lock").iter().map(|change| (change.user.clone(), change.kind.clone())).collect()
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

/// `sql` with `with_writer` (server code), with the guard's message. `sql` is static text; `params` are bound.
fn raw(db: &Database, sql: &'static str, params: &[&str]) -> Result<usize, String> {
    let params: Vec<String> = params.iter().map(ToString::to_string).collect();
    db.with_writer(move |conn| {
        conn.execute(sql, rusqlite::params_from_iter(params.iter())).map_err(|error| explain_denied(error).to_string())
    })
    .expect("writer")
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

/// [`refused`] for one statement with bound values.
fn refused_with(db: &Database, sql: &'static str, params: &[&str], name: &str) {
    let error = raw(db, sql, params).expect_err(sql);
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
    let dir = ferrobase_testlog::private_tempdir();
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
    // Each listed trigger is still there, and still holds: the last superuser stays. (Thirteen: the two last-owner
    // triggers of plan mail-1b, ruling R19, the three triggers of the state "deleted", spec 6a, and the trigger of the
    // user tag are on `users` too.)
    assert_eq!(count(&db, "SELECT count(*) FROM sqlite_schema WHERE type = 'trigger' AND tbl_name = 'users'"), 13);
    let error = delete_user(&db, "root").expect_err("the last superuser");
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
    let dir = ferrobase_testlog::private_tempdir();
    drop(open(dir.path()));
    let (db, _) = open_bare(dir.path());
    raw_batch(&db, "DROP TRIGGER users_auth_columns_insert; CREATE INDEX users_name ON users (name); DROP INDEX users_name")
        .expect("no guard yet");
    install(&db).expect("install");
    assert_eq!(count(&db, "SELECT count(*) FROM sqlite_schema WHERE type = 'trigger' AND tbl_name = 'users'"), 13);
}

/// Review item 2 (probes P4, P9): a view cannot take the name of a listed trigger, so its reads never pass as a
/// trigger's.
#[test]
fn a_view_cannot_take_the_name_of_a_listed_trigger() {
    let dir = ferrobase_testlog::private_tempdir();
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
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_bare(dir.path());
    raw_batch(&db, "CREATE VIEW users_auth_change_delete AS SELECT 1").expect("before the guard");
    let error = install(&db).expect_err("a view with a listed name");
    assert!(error.message.contains("users_auth_change_delete"), "{}", error.message);
}

/// Review item 3 (probe P3): outside the scope, the id of a user cannot change.
#[test]
fn the_id_of_a_user_is_immutable_outside_the_scope() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, changes) = open(dir.path());
    refused_with(&db, "UPDATE users SET id = '01HTMPTMPTMPTMPTMPTMPTMPTM' WHERE id = ?1", &[&id("mallory")], "users.id");
    refused_with(&db, "UPDATE users SET id = ?1 WHERE id = ?2", &[&id("mallory"), &id("root")], "users.id");
    // An upsert that moves the id is refused too.
    refused_with(
        &db,
        "INSERT INTO users (id) VALUES (?1) ON CONFLICT (id) DO UPDATE SET id = '01HTMPTMPTMPTMPTMPTMPTMPTM'",
        &[&id("mallory")],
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
    raw(&db, "UPDATE users SET name = 'M' WHERE id = ?1", &[&id("mallory")]).expect("name");
}

/// Review item 3 (probe P2): outside the scope, no pragma changes the state of a connection; the reads that the server
/// needs pass.
#[test]
fn state_pragmas_are_refused_outside_the_scope() {
    let dir = ferrobase_testlog::private_tempdir();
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
    // The pragma did not change: the replace of an existing user still deletes it as a delete (ruling R-i), so the
    // delete trigger `users_no_raw_delete` refuses it outside the scope (spec 6a), and nothing changes. For the last
    // superuser either delete trigger may abort first.
    for (name, refusals) in [("off", &["user_delete_refused"][..]), ("root", &["user_delete_refused", "last_superuser"][..])] {
        let user = id(name);
        let error = db
            .with_writer(move |c| {
                c.execute("INSERT OR REPLACE INTO users (id) VALUES (?1)", [user]).map_err(|e| explain_denied(e).to_string())
            })
            .expect("writer")
            .expect_err("a replace");
        assert!(refusals.iter().any(|refusal| error.contains(refusal)), "{name}: {error}");
    }
    assert_eq!(given(&changes), []);
    assert_eq!(count(&db, "SELECT count(*) FROM _credentials"), 3, "no delete trigger ran");
    assert_eq!(flags(&db, "root"), (true, false));
    assert_eq!(flags(&db, "off"), (false, true));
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
    let dir = ferrobase_testlog::private_tempdir();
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
    assert_eq!(given(&changes), [(id("mallory"), "disabled".to_string())]);
}

/// The origin of raw SQL of server code that acts for no user.
fn server_origin() -> Origin {
    Origin::new("guard-test".to_string(), None)
}

/// Raw SQL of server code (`db.sql`): on a reader when read-only, else on the writer. The error's message.
fn server_sql(db: &Database, sql: &str, params: &[&str]) -> Result<usize, String> {
    let params: Vec<SqlValue> = params.iter().map(|text| SqlValue::Text((*text).to_string())).collect();
    db.sql(server_origin(), sql, &params).map(|rows| rows.len()).map_err(|error| error.message)
}

/// Ruling 1 of the merge of 3a into 1c: the guard is one layer of the authorizer chain. A refusal of the guard holds while
/// a raw statement of server code (with its own layer on the chain) runs, and after it.
#[test]
fn a_refusal_of_the_guard_holds_during_and_after_raw_sql() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, changes) = open(dir.path());
    let promote = "UPDATE users SET superuser = 1 WHERE id = ?";
    // During: the raw layer lets a write of `users` through, and the guard refuses the column.
    let during = server_sql(&db, promote, &[&id("mallory")]).expect_err("raw SQL that sets superuser");
    assert!(during.contains("auth guard") && during.contains("users.superuser"), "{during}");
    let read = server_sql(&db, "SELECT count(*) FROM _credentials", &[]).expect_err("raw SQL that reads a private table");
    assert!(read.contains("_credentials"), "{read}");
    // After: the raw layer is off the chain, and the guard is still on it.
    refused_with(&db, promote, &[&id("mallory")], "users.superuser");
    assert_eq!(flags(&db, "mallory"), (false, false));
    assert_eq!(*changes.lock().expect("lock"), []);
    // The positive control: raw SQL may change another column of the row.
    server_sql(&db, "UPDATE users SET name = 'M' WHERE id = ?", &[&id("mallory")]).expect("raw SQL that sets the name");
}

/// Final review of 1c, item 3 (spec 5.5): raw SQL of server code (`db.sql`, which prepares each statement on a reader
/// first) inserts a user, and the insert trigger of `users` judges it: a user with `superuser` set is `auth_column`.
/// An upsert that changes the role of the user reaches auth (its change row).
#[test]
fn raw_sql_inserts_and_upserts_a_user() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, changes) = open(dir.path());
    let insert = "INSERT INTO users (id, name, role) VALUES (?, 'Ann', 'member')";
    assert_eq!(server_sql(&db, insert, &[&id("ann")]), Ok(0), "raw SQL that inserts a user");
    assert!(exists(&db, "ann"));
    let superuser = "INSERT INTO users (id, superuser) VALUES (?, 1)";
    let refused = server_sql(&db, superuser, &[&id("eve")]).expect_err("raw SQL that inserts a superuser");
    assert!(refused.contains("auth_column"), "{refused}");
    assert!(!exists(&db, "eve"));
    let upsert = "INSERT INTO users (id, name, role) VALUES (?, 'Ann', 'admin') ON CONFLICT (id) DO UPDATE SET role = excluded.role";
    assert_eq!(server_sql(&db, upsert, &[&id("ann")]), Ok(0), "raw SQL that upserts the user");
    assert_eq!(given(&changes), [(id("ann"), "role".to_string())]);
}

/// Fix B: only auth writes `users.username`, as for `users.email`. Sign-in reads `_credentials`, so a name that server
/// code sets on `users` would show a name that does not sign in. Raw SQL of server code cannot change the username of a
/// user, and cannot insert a user with one (`auth_column`). The positive control: raw SQL changes the name of the row.
#[test]
fn raw_sql_cannot_write_the_username_of_a_user() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, changes) = open(dir.path());
    // Auth (a system write, in the scope) gives mallory the username `mal` in both tables, as an auth insert does.
    let mallory = id("mallory");
    db.system_write(Vec::new(), move |tx| {
        tx.execute("UPDATE users SET username = 'mal' WHERE id = ?1", [&mallory])?;
        tx.execute("UPDATE _credentials SET username = 'mal' WHERE user = ?1", [&mallory])?;
        Ok::<(), WriteError>(())
    })
    .expect("auth sets the username");
    changes.lock().expect("lock").clear();
    let rename =
        server_sql(&db, "UPDATE users SET username = 'ann2' WHERE id = ?", &[&id("mallory")]).expect_err("raw SQL that sets the username");
    assert!(rename.contains("auth guard") && rename.contains("users.username"), "{rename}");
    let insert = server_sql(&db, "INSERT INTO users (id, username) VALUES (?, 'ann')", &[&id("eve")])
        .expect_err("raw SQL that inserts a user with a username");
    assert!(insert.contains("auth_column"), "{insert}");
    assert!(!exists(&db, "eve"));
    let user = id("mallory");
    let name: Option<String> =
        db.auth_read(move |c| c.query_row("SELECT username FROM users WHERE id = ?1", [user], |r| r.get(0))).expect("read");
    assert_eq!(name.as_deref(), Some("mal"), "the username stays");
    assert_eq!(given(&changes), []);
    server_sql(&db, "UPDATE users SET name = 'M' WHERE id = ?", &[&id("mallory")]).expect("raw SQL that sets the name");
}

/// Spec 6a (plan 2026-12-22, Q3): outside the auth scope no statement deletes a `users` row; the trigger
/// `users_no_raw_delete` aborts with `user_delete_refused`, on the writer (`with_writer`) and through raw SQL of server
/// code (`db.sql`). The row and its private rows stay, and no change reaches auth. The positive control: a delete in the
/// auth scope passes.
#[test]
fn a_raw_delete_of_a_user_is_refused_outside_the_scope() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, changes) = open(dir.path());
    let mallory = id("mallory");
    let error = raw(&db, "DELETE FROM users WHERE id = ?1", &[&mallory]).expect_err("a delete on the writer");
    assert!(error.contains("user_delete_refused"), "{error}");
    let error = server_sql(&db, "DELETE FROM users WHERE id = ?", &[&mallory]).expect_err("a delete of raw SQL");
    assert!(error.contains("user_delete_refused"), "{error}");
    assert!(exists(&db, "mallory") && exists(&db, "off") && exists(&db, "root"));
    assert_eq!(count(&db, "SELECT count(*) FROM _credentials"), 3, "the private rows stay");
    assert_eq!(given(&changes), []);
    delete_user(&db, "mallory").expect("a delete in the scope");
    assert!(!exists(&db, "mallory"));
    assert_eq!(given(&changes), [(mallory, "deleted".to_string())]);
}

/// Spec 6a: `deleted` is a guarded column (spec 5.5). Outside the scope no `UPDATE` sets it, on the writer and through raw
/// SQL of server code, and an insert with `deleted` true is `auth_column`. The positive controls: an insert with
/// `deleted` false passes outside the scope, and an insert with `deleted` true passes in the scope.
#[test]
fn raw_sql_cannot_set_deleted() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, changes) = open(dir.path());
    refused_with(&db, "UPDATE users SET deleted = 1 WHERE id = ?1", &[&id("mallory")], "users.deleted");
    let error = server_sql(&db, "UPDATE users SET deleted = 1 WHERE id = ?", &[&id("mallory")]).expect_err("raw SQL");
    assert!(error.contains("auth guard") && error.contains("users.deleted"), "{error}");
    let error = raw(&db, "INSERT INTO users (id, deleted) VALUES (?1, 1)", &[&id("eve")]).expect_err("an insert on the writer");
    assert!(error.contains("auth_column"), "{error}");
    let error = server_sql(&db, "INSERT INTO users (id, deleted) VALUES (?, 1)", &[&id("eve")]).expect_err("an insert of raw SQL");
    assert!(error.contains("auth_column"), "{error}");
    assert!(!exists(&db, "eve"));
    let mallory = id("mallory");
    let deleted: bool =
        db.auth_read(move |c| c.query_row("SELECT deleted FROM users WHERE id = ?1", [mallory], |r| r.get(0))).expect("read");
    assert!(!deleted);
    assert_eq!(given(&changes), []);
    raw(&db, "INSERT INTO users (id, deleted) VALUES (?1, 0)", &[&id("ann")]).expect("deleted false outside the scope");
    let eve = id("eve");
    db.system_write(Vec::new(), move |tx| {
        tx.execute("INSERT INTO users (id, deleted) VALUES (?1, 1)", [eve])?;
        Ok::<(), WriteError>(())
    })
    .expect("deleted true in the scope");
    assert!(exists(&db, "ann") && exists(&db, "eve"));
}

/// The package-sessions design, R10: `demo_package` is a guarded column (spec 5.5), so only auth marks a demo user. An
/// app write (on the writer and raw SQL of server code, both outside the auth scope) cannot set it on an update (the
/// guard names `users.demo_package`) or on an insert (`auth_column`). The positive controls: an insert with no marker
/// passes outside the scope, and an update in the scope sets it.
#[test]
fn server_code_cannot_write_demo_package() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, changes) = open(dir.path());
    refused_with(&db, "UPDATE users SET demo_package = 'demo' WHERE id = ?1", &[&id("mallory")], "users.demo_package");
    let error = server_sql(&db, "UPDATE users SET demo_package = 'demo' WHERE id = ?", &[&id("mallory")]).expect_err("raw SQL");
    assert!(error.contains("auth guard") && error.contains("users.demo_package"), "{error}");
    let error = raw(&db, "INSERT INTO users (id, demo_package) VALUES (?1, 'demo')", &[&id("eve")]).expect_err("an insert on the writer");
    assert!(error.contains("auth_column"), "{error}");
    let error =
        server_sql(&db, "INSERT INTO users (id, demo_package) VALUES (?, 'demo')", &[&id("eve")]).expect_err("an insert of raw SQL");
    assert!(error.contains("auth_column"), "{error}");
    assert!(!exists(&db, "eve"));
    let marker = |db: &Database| {
        let mallory = id("mallory");
        db.auth_read(move |c| c.query_row("SELECT demo_package FROM users WHERE id = ?1", [mallory], |r| r.get::<_, Option<String>>(0)))
            .expect("read")
    };
    assert_eq!(marker(&db), None);
    assert_eq!(given(&changes), []);
    raw(&db, "INSERT INTO users (id, demo_package) VALUES (?1, NULL)", &[&id("ann")]).expect("no marker outside the scope");
    let mallory = id("mallory");
    db.system_write(Vec::new(), move |tx| {
        tx.execute("UPDATE users SET demo_package = 'demo' WHERE id = ?1", [mallory])?;
        Ok::<(), WriteError>(())
    })
    .expect("the marker in the scope");
    assert_eq!(marker(&db).as_deref(), Some("demo"));
}

/// Follow-up of item 4 of the final review of 1c: raw SQL refuses a replace of a `users` row (`REPLACE`, `INSERT OR
/// REPLACE`, `UPDATE OR REPLACE`): a replace deletes the old row first, and with it the user's credentials. The message
/// names `ON CONFLICT DO UPDATE` as the way. The user and the credentials stay, and no change reaches auth. The positive
/// control: a replace of a row of an app table works.
#[test]
fn raw_sql_refuses_a_replace_of_a_user() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, changes) = open(dir.path());
    let mallory = id("mallory");
    for sql in [
        "REPLACE INTO users (id, name, role) VALUES (?, 'M', 'admin')",
        "INSERT OR REPLACE INTO users (id, name, role) VALUES (?, 'M', 'admin')",
        "insert /* a comment */ or\n replace into users (id, name) VALUES (?, 'M')",
        "UPDATE OR REPLACE users SET name = 'M' WHERE id = ?",
    ] {
        let answer = server_sql(&db, sql, &[&mallory]);
        let refused = answer.as_ref().err().is_some_and(|error| error.contains("ON CONFLICT") && error.contains("DO UPDATE"));
        assert!(refused, "raw SQL replaced a user: {sql}: {answer:?}");
    }
    assert!(exists(&db, "mallory"));
    let user = mallory.clone();
    let private: i64 =
        db.auth_read(move |c| c.query_row("SELECT count(*) FROM _credentials WHERE user = ?1", [user], |r| r.get(0))).expect("read");
    assert_eq!(private, 1, "the credentials stay");
    assert_eq!(given(&changes), []);
    raw_batch(&db, "CREATE TABLE tags (id TEXT PRIMARY KEY, name TEXT)").expect("an app table");
    assert_eq!(server_sql(&db, "REPLACE INTO tags VALUES ('a', 'replace')", &[]), Ok(0), "a replace of an app row");
    assert_eq!(server_sql(&db, "REPLACE INTO tags VALUES ('a', 'again')", &[]), Ok(0), "a replace of an app row");
}

/// Final review of 1c, item 4 (spec 5.5, ruling R-f): raw SQL of server code changes a role, and the statement of the
/// auth trigger (the change row) passes the raw layer and reaches auth. Raw SQL cannot delete a user (spec 6a, Q3): the
/// trigger `users_no_raw_delete` refuses it, and the row and its private rows stay. A write of a server table by a
/// trigger that is not an auth trigger stays refused, and its refusal names that trigger, not only a table that the
/// statement does not name.
#[test]
fn raw_sql_changes_a_role_and_cannot_delete_a_user() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, changes) = open(dir.path());
    let mallory = id("mallory");
    assert_eq!(server_sql(&db, "UPDATE users SET role = 'admin' WHERE id = ?", &[&mallory]), Ok(0), "a raw role change");
    let refused = server_sql(&db, "DELETE FROM users WHERE id = ?", &[&mallory]).expect_err("a raw delete of a user");
    assert!(refused.contains("user_delete_refused"), "{refused}");
    assert!(exists(&db, "mallory"));
    let user = mallory.clone();
    let private: i64 =
        db.auth_read(move |c| c.query_row("SELECT count(*) FROM _credentials WHERE user = ?1", [user], |r| r.get(0))).expect("read");
    assert_eq!(private, 1, "the private rows stay");
    assert_eq!(given(&changes), [(mallory, "role".to_string())]);
    raw_batch(
        &db,
        "CREATE TABLE tagged (id TEXT PRIMARY KEY); CREATE TRIGGER tagged_jobs AFTER INSERT ON tagged BEGIN DELETE FROM _jobs; END",
    )
    .expect("an app trigger");
    let refused = server_sql(&db, "INSERT INTO tagged VALUES ('a')", &[]).expect_err("an app trigger that writes a server table");
    assert!(refused.contains("_jobs") && refused.contains("tagged_jobs"), "{refused}");
}

/// Ruling 1: a refusal of the raw layer holds with the guard on the chain, on the writer and on a reader; a table that
/// the guard does not know (`_jobs`) is refused by the raw layer alone.
#[test]
fn a_refusal_of_raw_sql_holds_with_the_guard_on_the_chain() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    let write = server_sql(&db, "DELETE FROM _jobs", &[]).expect_err("raw SQL that deletes the jobs");
    assert!(write.contains("raw SQL") && write.contains("_jobs"), "{write}");
    let read = server_sql(&db, "SELECT count(*) FROM _jobs", &[]).expect_err("raw SQL that reads the jobs");
    assert!(read.contains("raw SQL") && read.contains("_jobs"), "{read}");
    // The positive control: server code outside raw SQL (the writer's own connection) reads the table.
    assert_eq!(raw(&db, "DELETE FROM _jobs", &[]), Ok(0));
}

/// Ruling 1: both layers set the one last refusal of the thread, and each error names the layer that refused it, not
/// an older refusal of the other layer.
#[test]
fn each_refusal_names_its_own_layer_on_one_thread() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    for _ in 0..2 {
        let raw_refusal = server_sql(&db, "DELETE FROM _jobs", &[]).expect_err("raw");
        assert!(raw_refusal.contains("_jobs") && !raw_refusal.contains("auth guard"), "{raw_refusal}");
        let guard_refusal =
            raw(&db, "UPDATE users SET id = '01HTMPTMPTMPTMPTMPTMPTMPTM' WHERE id = ?1", &[&id("mallory")]).expect_err("guard");
        assert!(guard_refusal.contains("users.id") && !guard_refusal.contains("_jobs"), "{guard_refusal}");
    }
}

/// Review item 6: a read of a table with no column (`count(*)`) names the table alone.
#[test]
fn a_refused_read_with_no_column_names_the_table() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    let error = db.reader_read(|c| c.query_row("SELECT count(*) FROM _credentials", [], |r| r.get::<_, i64>(0))).expect_err("reader");
    let text = error.to_string();
    assert!(text.contains("the table _credentials") && !text.contains("_credentials.:"), "{text}");
}

fn delete_user(db: &Database, name: &str) -> Result<u64, String> {
    db.system_write(vec![Op::Delete { collection: users(), id: id(name).into() }], |_| Ok(()))
        .map(|(seq, ())| seq)
        .map_err(|error| error.to_string())
}

fn exists(db: &Database, name: &str) -> bool {
    let id = id(name);
    db.auth_read(move |c| c.query_row("SELECT count(*) FROM users WHERE id = ?1", [id], |r| r.get::<_, i64>(0))).expect("read") == 1
}

fn rows(db: &Database, table: &'static str) -> i64 {
    let sql = match table {
        "leak" => "SELECT count(*) FROM \"leak\"",
        "posts" => "SELECT count(*) FROM \"posts\"",
        other => panic!("no count statement for {other}"),
    };
    db.with_writer(move |c| c.query_row(sql, [], |r| r.get::<_, i64>(0))).expect("writer").expect("count")
}

/// Part 1e-7 (ruling 4): the push tokens are private. Server code cannot read or write `_push_devices`.
#[test]
fn raw_sql_cannot_read_push_devices() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    refused(&db, "SELECT token FROM _push_devices", "_push_devices");
    refused(&db, "UPDATE _push_devices SET token = 'x'", "_push_devices");
    refused(&db, "DELETE FROM _push_devices", "_push_devices");
    // The twin: a table that is not private reads fine on the same path.
    raw_batch(&db, "SELECT id FROM users").expect("a table that is not private");
}

/// Review 7, item 1 (probe N1): in the auth scope, a trigger of the app that a system write sets off (here through a
/// foreign key with `ON DELETE CASCADE`) cannot read a private table. Only a direct statement of the auth code and a
/// listed trigger use one.
#[test]
fn an_app_trigger_cannot_read_a_private_table_in_the_scope() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    raw_batch(
        &db,
        "CREATE TABLE leak (e TEXT);
         CREATE TABLE notes (id TEXT PRIMARY KEY, owner TEXT REFERENCES users(id) ON DELETE CASCADE);",
    )
    .expect("app tables");
    for owner in ["mallory", "off"] {
        raw(&db, "INSERT INTO notes VALUES (?1, ?2)", &[owner, &id(owner)]).expect("notes");
    }
    // The positive control: an app trigger that uses no private table runs in the cascade of a system write.
    raw_batch(&db, "CREATE TRIGGER notes_log AFTER DELETE ON notes BEGIN INSERT INTO leak VALUES ('note ' || OLD.id); END")
        .expect("a log trigger");
    delete_user(&db, "off").expect("a delete with an app trigger");
    assert_eq!(rows(&db, "leak"), 1);
    raw_batch(
        &db,
        "DROP TRIGGER notes_log;
         CREATE TRIGGER notes_spy AFTER DELETE ON notes BEGIN INSERT INTO leak SELECT email || ':' || password FROM _credentials; END",
    )
    .expect("the spy trigger");
    let error = delete_user(&db, "mallory").expect_err("the spy reads _credentials in the scope");
    assert!(error.contains("auth guard") && error.contains("_credentials"), "{error}");
    assert!(exists(&db, "mallory"), "the refused write changed nothing");
    assert_eq!(rows(&db, "leak"), 1, "nothing leaked");
}

/// Review 7, item 1: the same with `ON DELETE SET NULL` and an `UPDATE` trigger that writes and reads a private table,
/// and with an app trigger that writes `users` in the scope.
#[test]
fn an_app_trigger_cannot_write_a_private_table_or_users_in_the_scope() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    raw_batch(
        &db,
        "CREATE TABLE leak (e TEXT);
         CREATE TABLE posts (id TEXT PRIMARY KEY, owner TEXT REFERENCES users(id) ON DELETE SET NULL);
         CREATE TRIGGER posts_spy AFTER UPDATE ON posts BEGIN
           UPDATE _credentials SET password = 'pwned' WHERE email = 'root@x.test';
           INSERT INTO leak SELECT password FROM _credentials;
         END;",
    )
    .expect("app tables");
    raw(&db, "INSERT INTO posts VALUES ('p1', ?1)", &[&id("off")]).expect("a post");
    let error = delete_user(&db, "off").expect_err("the spy writes _credentials in the scope");
    assert!(error.contains("auth guard") && error.contains("_credentials"), "{error}");
    assert!(exists(&db, "off"));
    assert_eq!(rows(&db, "leak"), 0);
    assert_eq!(count(&db, "SELECT count(*) FROM _credentials WHERE password = 'pwned'"), 0);
    // An app trigger that would make a superuser or move an id in the scope.
    // DDL takes no bound value, so the id of `mallory` (`test_id("mallory")`) is a literal in each trigger.
    assert_eq!(id("mallory"), "06D616C6C6F727900000000000");
    for body in [
        "DROP TRIGGER IF EXISTS posts_spy;
         CREATE TRIGGER posts_spy AFTER UPDATE ON posts BEGIN UPDATE users SET superuser = 1 WHERE id = '06D616C6C6F727900000000000'; END;",
        "DROP TRIGGER IF EXISTS posts_spy;
         CREATE TRIGGER posts_spy AFTER UPDATE ON posts BEGIN
           INSERT INTO users (id, name, role, superuser) VALUES ('01HZZZZZZZZZZZZZZZZZZZZZZZ', 'x', 'member', 1);
         END;",
        "DROP TRIGGER IF EXISTS posts_spy;
         CREATE TRIGGER posts_spy AFTER UPDATE ON posts BEGIN
           UPDATE users SET id = '01HTMPTMPTMPTMPTMPTMPTMPTM' WHERE id = '06D616C6C6F727900000000000';
         END;",
    ] {
        raw_batch(&db, body).expect("the trigger");
        let error = delete_user(&db, "off").expect_err(body);
        assert!(error.contains("auth guard") && error.contains("users"), "{body}: {error}");
        assert!(exists(&db, "off"), "{body}");
        assert_eq!(flags(&db, "mallory"), (false, false), "{body}");
        assert!(exists(&db, "mallory"), "{body}");
    }
    // The positive control: with no spy, the same system write passes and the cascade runs.
    raw_batch(&db, "DROP TRIGGER posts_spy").expect("drop");
    delete_user(&db, "off").expect("the delete");
    assert_eq!(rows(&db, "posts"), 1);
}

/// The names of the triggers on `app_passwords`, sorted.
fn app_password_triggers(db: &Database) -> Vec<String> {
    db.auth_read(|c| {
        c.prepare("SELECT name FROM sqlite_schema WHERE type = 'trigger' AND tbl_name = 'app_passwords' ORDER BY name")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()
    })
    .expect("read")
}

/// Plan dav-1a, Task 2, review I1: outside the scope no statement drops the trigger `app_passwords_revoke`, drops,
/// renames or alters the table that holds it (a dropped table fires no delete trigger, so each secret would stay
/// live), or makes another trigger on that table (a `BEFORE DELETE` trigger with `RAISE(IGNORE)` would make each
/// delete of a row a no-op). The twins: a drop of an unlisted trigger on the same table (made in the scope, as a
/// migration would), a trigger and DDL on an app table, and raw row writes of `app_passwords` (the delete runs the
/// trigger) pass.
#[test]
fn the_app_password_trigger_and_its_table_are_kept_outside_the_scope() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    db.system_write(Vec::new(), |tx| {
        tx.execute_batch("CREATE TRIGGER app_passwords_other AFTER INSERT ON app_passwords BEGIN SELECT 1; END").map_err(WriteError::from)
    })
    .expect("a trigger made in the scope");
    assert_eq!(app_password_triggers(&db), ["app_passwords_other", "app_passwords_revoke"]);
    for (sql, name) in [
        ("CREATE TRIGGER app_passwords_keep BEFORE DELETE ON app_passwords BEGIN SELECT RAISE(IGNORE); END", "app_passwords"),
        ("CREATE TRIGGER app_passwords_seen AFTER INSERT ON \"APP_PASSWORDS\" BEGIN SELECT 1; END", "app_passwords"),
        ("CREATE TEMP TRIGGER app_passwords_temp BEFORE DELETE ON main.app_passwords BEGIN SELECT RAISE(IGNORE); END", "app_passwords"),
        ("DROP TRIGGER app_passwords_revoke", "app_passwords_revoke"),
        ("DROP TRIGGER \"APP_PASSWORDS_REVOKE\"", "app_passwords_revoke"),
        ("DROP TRIGGER IF EXISTS main.app_passwords_revoke", "app_passwords_revoke"),
        ("DROP TABLE app_passwords", "app_passwords"),
        ("DROP TABLE \"APP_PASSWORDS\"", "app_passwords"),
        ("ALTER TABLE app_passwords RENAME TO old_app_passwords", "app_passwords"),
        ("ALTER TABLE app_passwords ADD COLUMN extra TEXT", "app_passwords"),
        ("ALTER TABLE app_passwords RENAME COLUMN name TO label", "app_passwords"),
        ("ALTER TABLE app_passwords DROP COLUMN last_used", "app_passwords"),
    ] {
        let error = raw_batch(&db, sql).err().unwrap_or_default().to_ascii_lowercase();
        assert!(error.contains("auth guard") && error.contains(name), "{sql} is refused: {error:?}");
    }
    assert_eq!(app_password_triggers(&db), ["app_passwords_other", "app_passwords_revoke"], "the triggers stay");
    // The twins.
    raw_batch(&db, "DROP TRIGGER app_passwords_other").expect("a drop of an unlisted trigger");
    raw_batch(&db, "CREATE TABLE notes (x TEXT); ALTER TABLE notes ADD COLUMN y TEXT; ALTER TABLE notes RENAME TO old_notes")
        .expect("DDL on an app table");
    raw_batch(&db, "CREATE TRIGGER notes_seen AFTER INSERT ON old_notes BEGIN SELECT 1; END").expect("a trigger on an app table");
    raw_batch(&db, "DROP TABLE old_notes").expect("a drop of an app table");
    raw(&db, "INSERT INTO app_passwords (id, user, name, scopes, created) VALUES ('ap1', ?1, 'a phone', 'dav', 1)", &[&id("mallory")])
        .expect("a raw insert of a row");
    raw(&db, "DELETE FROM app_passwords WHERE id = 'ap1'", &[]).expect("a raw delete of a row: the trigger runs");
    assert_eq!(app_password_triggers(&db), ["app_passwords_revoke"]);
}

/// The id of a row of `app_passwords` in the tests of review R2-1: a ULID, as raw SQL wants.
const AP1: &str = "01HF7YAT00K0JMG9N5V0GNNAP1";

/// The `user` of the row [`AP1`] of `app_passwords`, `None` when the row is gone.
fn ap1_user(db: &Database) -> Option<String> {
    db.auth_read(|c| {
        use rusqlite::OptionalExtension as _;
        c.query_row("SELECT user FROM app_passwords WHERE id = ?1", [AP1], |r| r.get(0)).optional()
    })
    .expect("read")
}

/// Plan dav-1a, Task 2, review R2-1: outside the scope no statement sets `app_passwords.id` or `app_passwords.user`.
/// The trigger matches the secret by the id of the deleted row: a row whose id changed would leave the old secret live
/// with no row to delete. Refused for `with_writer` and for raw SQL of server code (`db.sql`), also through an upsert.
/// The twins: an update of the other columns passes on both paths, and a system write (the scope) sets `last_used`.
#[test]
fn the_id_and_user_of_an_app_password_are_fixed_outside_the_scope() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    let (mallory, root) = (id("mallory"), id("root"));
    raw(&db, "INSERT INTO app_passwords (id, user, name, scopes, created) VALUES (?1, ?2, 'a phone', 'dav', 1)", &[AP1, &mallory])
        .expect("a raw insert of a row");
    let writer: [(&'static str, Vec<&str>, &str); 4] = [
        ("UPDATE app_passwords SET id = '01HF7YAT00K0JMG9N5V0GNNAP2' WHERE id = ?1", vec![AP1], "app_passwords.id"),
        ("UPDATE \"APP_PASSWORDS\" SET \"ID\" = '01HF7YAT00K0JMG9N5V0GNNAP2' WHERE id = ?1", vec![AP1], "app_passwords.id"),
        ("UPDATE app_passwords SET user = ?1 WHERE id = ?2", vec![root.as_str(), AP1], "app_passwords.user"),
        (
            "INSERT INTO app_passwords (id, user, name, scopes, created) VALUES (?1, ?2, 'x', 'dav', 1) \
             ON CONFLICT (id) DO UPDATE SET id = '01HF7YAT00K0JMG9N5V0GNNAP3'",
            vec![AP1, mallory.as_str()],
            "app_passwords.id",
        ),
    ];
    for (sql, params, name) in writer {
        let error = raw(&db, sql, &params).err().unwrap_or_default().to_ascii_lowercase();
        assert!(error.contains("auth guard") && error.contains(name), "{sql} is refused: {error:?}");
    }
    // Raw SQL: the raw layer refuses a change of the id of any collection row already; the guard refuses `user`.
    for (sql, params, refusal) in [
        (
            "UPDATE app_passwords SET id = '01HF7YAT00K0JMG9N5V0GNNAP2' WHERE id = ?",
            vec![AP1],
            "raw sql cannot update the column \"id\" of \"app_passwords\"",
        ),
        (
            "UPDATE app_passwords SET user = ? WHERE id = ?",
            vec![root.as_str(), AP1],
            "the auth guard refuses the use of app_passwords.user",
        ),
    ] {
        let error = server_sql(&db, sql, &params).err().unwrap_or_default().to_ascii_lowercase();
        assert!(error.contains(refusal), "raw SQL {sql} is refused: {error:?}");
    }
    assert_eq!(ap1_user(&db), Some(mallory.clone()), "the row keeps its id and its user");
    // The twins.
    raw(&db, "UPDATE app_passwords SET name = 'renamed', last_used = 5 WHERE id = ?1", &[AP1]).expect("an update of other columns");
    assert_eq!(server_sql(&db, "UPDATE app_passwords SET name = 'again' WHERE id = ?", &[AP1]), Ok(0), "raw SQL sets the name");
    let op = Op::Update {
        collection: ferrobase_data::CollectionName::parse("app_passwords").expect("name"),
        id: AP1.to_string().into(),
        set: [("last_used".to_string(), Value::Int(9))].into_iter().collect(),
    };
    db.system_write(vec![op], |_| Ok::<(), WriteError>(())).expect("the scope sets last_used");
    let (name, used): (String, i64) = db
        .auth_read(|c| c.query_row("SELECT name, last_used FROM app_passwords WHERE id = ?1", [AP1], |r| Ok((r.get(0)?, r.get(1)?))))
        .expect("read");
    assert_eq!((name.as_str(), used), ("again", 9));
}

/// Plan dav-1a, Task 2, review R2-2: outside the scope no statement makes a temp table or a view with the name of a
/// table of `trigger_tables`: an unqualified read or delete on the writer would then use it, not the table of the
/// trigger. The twins: a temp table and a view with other names pass.
#[test]
fn no_object_takes_the_name_of_app_passwords_outside_the_scope() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    for sql in [
        "CREATE TEMP TABLE app_passwords (id TEXT, user TEXT)",
        "CREATE TEMP TABLE \"APP_PASSWORDS\" (id TEXT)",
        "CREATE TEMP VIEW app_passwords AS SELECT 1 AS id",
        "CREATE VIEW temp.app_passwords AS SELECT 1 AS id",
    ] {
        let error = raw_batch(&db, sql).err().unwrap_or_default().to_ascii_lowercase();
        assert!(error.contains("auth guard") && error.contains("app_passwords"), "{sql} is refused: {error:?}");
    }
    // Temp objects belong to one connection: the writer's.
    let temp: i64 = db
        .with_writer(|c| {
            c.query_row("SELECT count(*) FROM sqlite_temp_schema WHERE name = 'app_passwords' COLLATE NOCASE", [], |r| r.get(0))
        })
        .expect("writer")
        .expect("read");
    assert_eq!(temp, 0, "no temp object has the name");
    raw_batch(&db, "CREATE TEMP TABLE scratch (x TEXT); CREATE TEMP VIEW scratch_view AS SELECT 1 AS x").expect("other names pass");
    raw_batch(&db, "DROP VIEW scratch_view; DROP TABLE scratch").expect("the clean-up");
}

/// The names of the triggers on `user_groups`, sorted.
fn group_triggers(db: &Database) -> Vec<String> {
    db.auth_read(|c| {
        c.prepare("SELECT name FROM sqlite_schema WHERE type = 'trigger' AND tbl_name = 'user_groups' ORDER BY name")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()
    })
    .expect("read")
}

/// Mail-1b, Task 0: the table `user_groups` holds the name-length triggers, so it is in `trigger_tables`. Outside the
/// scope no statement drops, renames or alters it, or makes another trigger on it, or makes a temp table or a view
/// with its name (an unqualified write would then miss the trigger). The twins: DDL on an app table, and raw row
/// writes of `user_groups` pass, and the trigger still refuses a name that is too long.
#[test]
fn the_group_name_trigger_and_its_table_are_kept_outside_the_scope() {
    assert!(ferrobase_auth::schema::AUTH_GUARD.trigger_tables.contains(&"user_groups"), "user_groups is a guarded trigger table");
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    let before = group_triggers(&db);
    assert_eq!(before, ["user_groups_name_check_insert", "user_groups_name_check_update"]);
    for sql in [
        "DROP TABLE user_groups",
        "DROP TABLE \"USER_GROUPS\"",
        "ALTER TABLE user_groups RENAME TO old_groups",
        "ALTER TABLE user_groups ADD COLUMN extra TEXT",
        "ALTER TABLE user_groups RENAME COLUMN name TO label",
        "ALTER TABLE user_groups DROP COLUMN description",
        "CREATE TRIGGER user_groups_keep BEFORE INSERT ON user_groups BEGIN SELECT RAISE(IGNORE); END",
        "CREATE TEMP TRIGGER user_groups_temp BEFORE INSERT ON main.user_groups BEGIN SELECT RAISE(IGNORE); END",
        "CREATE TEMP TABLE user_groups (id TEXT, name TEXT)",
        "CREATE TEMP TABLE \"USER_GROUPS\" (id TEXT)",
        "CREATE TEMP VIEW user_groups AS SELECT 1 AS id",
        "CREATE VIEW temp.user_groups AS SELECT 1 AS id",
    ] {
        let error = raw_batch(&db, sql).err().unwrap_or_default().to_ascii_lowercase();
        assert!(error.contains("auth guard") && error.contains("user_groups"), "{sql} is refused: {error:?}");
    }
    assert_eq!(group_triggers(&db), before, "the triggers stay");
    // The twins.
    raw_batch(&db, "CREATE TABLE notes (x TEXT); ALTER TABLE notes ADD COLUMN y TEXT; ALTER TABLE notes RENAME TO old_notes")
        .expect("DDL on an app table");
    raw_batch(&db, "DROP TABLE old_notes").expect("a drop of an app table");
    raw(&db, "INSERT INTO user_groups (id, name) VALUES ('g1', 'staff')", &[]).expect("a raw insert of a row");
    raw(&db, "UPDATE user_groups SET name = 'crew' WHERE id = 'g1'", &[]).expect("a raw update of the name");
    let too_long = "x".repeat(101);
    assert!(raw(&db, "UPDATE user_groups SET name = ?1 WHERE id = 'g1'", &[&too_long]).is_err(), "the trigger refuses a long name");
    raw(&db, "DELETE FROM user_groups WHERE id = 'g1'", &[]).expect("a raw delete of a row");
}

/// Review 7, items 2 and 3: each name compare of the guard ignores ASCII case, as SQLite's names do.
#[test]
fn the_guard_compares_names_in_any_letter_case() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    // `sqlite_sequence` exists after the first table with `AUTOINCREMENT`.
    raw_batch(&db, "CREATE TABLE log (n INTEGER PRIMARY KEY AUTOINCREMENT, x TEXT)").expect("an app table");
    for (sql, name) in [
        ("SELECT count(*) FROM \"_CREDENTIALS\"", "_CREDENTIALS"),
        ("SELECT count(*) FROM _Sessions", "_Sessions"),
        ("SELECT count(*) FROM \"_AUTH_EVENTS\"", "_AUTH_EVENTS"),
        ("SELECT email FROM \"_Credentials\"", "_credentials.email"),
        ("DELETE FROM \"_CREDENTIALS\" WHERE 0", "_CREDENTIALS"),
        ("UPDATE \"_CREDENTIALS\" SET password = 'x' WHERE 0", "_CREDENTIALS"),
        ("INSERT INTO \"_AUTH_CHANGES\" (user, kind) VALUES ('x', 'role')", "_AUTH_CHANGES"),
        ("CREATE VIEW Users_Auth_Change_Delete AS SELECT 1", "Users_Auth_Change_Delete"),
        ("CREATE TEMP VIEW USERS_AUTH_CHANGE_ROLE AS SELECT 1", "USERS_AUTH_CHANGE_ROLE"),
        ("DROP TRIGGER \"USERS_AUTH_COLUMNS_INSERT\"", "users"),
        ("CREATE TRIGGER x1 AFTER UPDATE ON \"Users\" BEGIN SELECT 1; END", "Users"),
        ("CREATE INDEX i_users ON \"USERS\" (name)", "USERS"),
        ("UPDATE \"USERS\" SET \"ID\" = 'zz' WHERE 0", "USERS.ID"),
        ("UPDATE users SET SUPERUSER = 1 WHERE 0", "users.SUPERUSER"),
        ("UPDATE \"SQLITE_SEQUENCE\" SET seq = 1 WHERE 0", "SQLITE_SEQUENCE"),
    ] {
        // SQLite gives some names as written and some as the schema has them, so the name is found in any case.
        let error = raw_batch(&db, sql).expect_err(sql).to_ascii_lowercase();
        assert!(error.contains("auth guard") && error.contains(&name.to_ascii_lowercase()), "{sql}: {error}");
    }
    for sql in ["SELECT count(*) FROM \"_CREDENTIALS\"", "SELECT count(*) FROM _Sessions", "SELECT count(*) FROM \"_AUTH_EVENTS\""] {
        let error = db.reader_read(move |c| c.query_row(sql, [], |r| r.get::<_, i64>(0))).expect_err(sql);
        assert!(error.to_string().contains("auth guard"), "{sql}: {error}");
    }
    // The positive control: the same reads in the scope.
    assert_eq!(count(&db, "SELECT count(*) FROM \"_CREDENTIALS\""), 3);
}

/// Review 7, item 2: `install` finds an object with a listed name in any letter case: a view is refused, and a trigger
/// of another text is made again.
#[test]
fn install_finds_listed_names_in_any_letter_case() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_bare(dir.path());
    raw_batch(&db, "CREATE VIEW USERS_AUTH_CHANGE_DELETE AS SELECT 1").expect("before the guard");
    let error = install(&db).expect_err("a view with a listed name");
    assert!(error.message.contains("USERS_AUTH_CHANGE_DELETE"), "{}", error.message);
    drop(db);

    let dir = ferrobase_testlog::private_tempdir();
    drop(open(dir.path()));
    let (db, _) = open_bare(dir.path());
    raw_batch(
        &db,
        "DROP TRIGGER users_auth_change_role;
         CREATE TRIGGER \"USERS_AUTH_CHANGE_ROLE\" AFTER UPDATE OF role ON users BEGIN SELECT 1; END;",
    )
    .expect("before the guard");
    install(&db).expect("install makes the trigger again");
    let sql: String = db
        .auth_read(|c| {
            c.query_row(
                "SELECT sql FROM sqlite_schema WHERE type = 'trigger' AND name = 'users_auth_change_role' COLLATE NOCASE",
                [],
                |r| r.get(0),
            )
        })
        .expect("the trigger");
    let expected = ferrobase_auth::schema::TRIGGERS.iter().find(|(name, _)| *name == "users_auth_change_role").expect("listed").1;
    assert_eq!(sql, expected);
}

/// What a superuser op could change: the flags and the version of each `users` row, and the count of events.
fn superusers_snapshot(auth: &ferrobase_auth::test_support::TestAuth) -> String {
    auth.database()
        .auth_read(|conn| {
            conn.query_row(
                "SELECT (SELECT json_group_array(json_array(id, superuser, disabled, _version)) FROM users) || '|' || \
                 (SELECT count(*) FROM _auth_events)",
                [],
                |row| row.get(0),
            )
        })
        .expect("the snapshot")
}

fn control_code(answer: &serde_json::Value) -> Option<String> {
    answer["error"]["code"].as_str().map(str::to_string)
}

/// Spec 6 and plan Task 12 `last_superuser_guard` (the control socket part; the routes come in Task 20): with one
/// enabled superuser, `user.set_superuser {on: false}`, `user.disable` and `user.delete` are each `last_superuser` and
/// change nothing. A disabled second superuser does not count. Two requests at once that each remove one of two
/// superusers: exactly one is `ok`. The positive control is the same op with two enabled superusers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn last_superuser_guard() {
    use ferrobase_auth::test_support::{NewTestUser, SettingsPatch, TestAuth};
    use serde_json::json;
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let disabled = auth.make_user_with(NewTestUser { superuser: true, disabled: true, ..NewTestUser::default() }).await;
    let ops = |user: &str| {
        [
            json!({"v": 1, "op": "user.set_superuser", "args": {"user": user, "on": false}}),
            json!({"v": 1, "op": "user.disable", "args": {"user": user}}),
            json!({"v": 1, "op": "user.delete", "args": {"user": user}}),
        ]
    };
    let before = superusers_snapshot(&auth);
    for request in ops(&root.id) {
        let answer = auth.control(&request).await;
        assert_eq!(control_code(&answer).as_deref(), Some("last_superuser"), "{request}: {answer}");
        assert_eq!(superusers_snapshot(&auth), before, "{request} changed nothing");
    }
    // The positive control: with the second superuser enabled, each op on the first passes.
    let enabled = auth.control(&json!({"v": 1, "op": "user.enable", "args": {"user": disabled.id}})).await;
    assert_eq!(enabled["ok"], true, "{enabled}");
    for request in ops(&root.id) {
        let answer = auth.control(&request).await;
        assert_eq!(answer["ok"], true, "{request}: {answer}");
        if request["op"] == "user.set_superuser" {
            let back = auth.control(&json!({"v": 1, "op": "user.set_superuser", "args": {"user": root.id, "on": true}})).await;
            assert_eq!(back["ok"], true, "{back}");
        }
        if request["op"] == "user.disable" {
            let back = auth.control(&json!({"v": 1, "op": "user.enable", "args": {"user": root.id}})).await;
            assert_eq!(back["ok"], true, "{back}");
        }
    }
    // Two enabled superusers, each pair on a new server; two requests at once, each takes one of them away.
    let request = |op: &str, user: &str| match op {
        "user.set_superuser" => json!({"v": 1, "op": op, "args": {"user": user, "on": false}}),
        _ => json!({"v": 1, "op": op, "args": {"user": user}}),
    };
    for (op_a, op_b) in [("user.disable", "user.disable"), ("user.delete", "user.set_superuser"), ("user.set_superuser", "user.delete")] {
        let auth = TestAuth::start(SettingsPatch::default()).await;
        let (first, second) = (auth.make_superuser().await, auth.make_superuser().await);
        let (request_a, request_b) = (request(op_a, &first.id), request(op_b, &second.id));
        let (a, b) = tokio::join!(auth.control(&request_a), auth.control(&request_b));
        let passed = [&a, &b].iter().filter(|answer| answer["ok"] == true).count();
        let refused: Vec<String> = [&a, &b].iter().filter_map(|answer| control_code(answer)).collect();
        assert_eq!((passed, refused), (1, vec!["last_superuser".to_string()]), "{op_a} and {op_b}: {a} {b}");
        let enabled: i64 = auth
            .database()
            .auth_read(|conn| conn.query_row("SELECT count(*) FROM users WHERE superuser = 1 AND disabled = 0", [], |row| row.get(0)))
            .expect("a count");
        assert_eq!(enabled, 1, "one enabled superuser is left");
    }
}

fn enabled_superusers(auth: &ferrobase_auth::test_support::TestAuth) -> i64 {
    auth.database()
        .auth_read(|conn| conn.query_row("SELECT count(*) FROM users WHERE superuser = 1 AND disabled = 0", [], |row| row.get(0)))
        .expect("a count")
}

/// Plan Task 20, the route part of `last_superuser_guard`. With one enabled superuser (and a disabled one, which does
/// not count), the superuser's R44 on the own row is `last_superuser`. R43 `superuser: false` and R43 `disabled: true`
/// on the own row are `forbidden` first (spec 6: no user changes the own `superuser` or `disabled` through a route);
/// another superuser who could send them would be a second enabled superuser. Each changes nothing. Two superusers who
/// delete each other at once: exactly one passes, and one enabled superuser is left. The positive control: with a
/// second enabled superuser, the own R44 passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn last_superuser_guard_routes() {
    use ferrobase_auth::test_support::{NewTestUser, SettingsPatch, TestAuth};
    use serde_json::json;
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    auth.make_user_with(NewTestUser { superuser: true, disabled: true, ..NewTestUser::default() }).await;
    let token = auth.sign_in(&root).await.access_token;
    let path = format!("/api/auth/admin/users/{}", root.id);
    let before = superusers_snapshot(&auth);
    let send = |method: &'static str, body: serde_json::Value| {
        let (http, path) = (auth.http().with_bearer(&token), path.clone());
        async move { http.send(method, &path, Some("application/json"), serde_json::to_vec(&body).expect("json")).await }
    };
    let code = |reply: &ferrobase_auth::test_support::Reply| reply.json()["error"]["code"].as_str().unwrap_or_default().to_string();
    for (body, expected) in [(json!({"superuser": false}), "forbidden"), (json!({"disabled": true}), "forbidden")] {
        let reply = send("PATCH", body.clone()).await;
        assert_eq!((reply.status, code(&reply).as_str()), (403, expected), "{body}: {reply:?}");
        assert_eq!(superusers_snapshot(&auth), before, "{body} changed nothing");
    }
    let reply = auth.http().with_bearer(&token).send("DELETE", &path, Some("application/json"), Vec::new()).await;
    assert_eq!((reply.status, code(&reply).as_str()), (409, "last_superuser"), "{reply:?}");
    assert_eq!(superusers_snapshot(&auth), before, "R44 changed nothing");
    // The positive control.
    auth.make_superuser().await;
    let reply = auth.http().with_bearer(&token).send("DELETE", &path, Some("application/json"), Vec::new()).await;
    // R44 answers its counts (plan offboard, ruling C2).
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(reply.json(), json!({"reassigned": {}, "packages": {}, "dryRun": false}));
    assert_eq!(enabled_superusers(&auth), 1);
    // Two superusers delete each other at once.
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (first, second) = (auth.make_superuser().await, auth.make_superuser().await);
    let (first_token, second_token) = (auth.sign_in(&first).await.access_token, auth.sign_in(&second).await.access_token);
    let (path_first, path_second) = (format!("/api/auth/admin/users/{}", first.id), format!("/api/auth/admin/users/{}", second.id));
    let (by_first, by_second) = (auth.http().with_bearer(&first_token), auth.http().with_bearer(&second_token));
    let (a, b) = tokio::join!(
        by_first.send("DELETE", &path_second, Some("application/json"), Vec::new()),
        by_second.send("DELETE", &path_first, Some("application/json"), Vec::new()),
    );
    let passed = [&a, &b].iter().filter(|reply| reply.status == 200).count();
    assert_eq!(passed, 1, "{a:?} {b:?}");
    let refused = if a.status == 200 { &b } else { &a };
    // The refused one lost at the trigger (`last_superuser`), or came after the commit: its session ended then, or its
    // actor row was not a manager when it was read, or the row, which stays in the state "deleted" (spec 6a), was
    // disabled when the bearer route read it before the end reached the ended-session set (`user_disabled`).
    assert!(["last_superuser", "session_ended", "user_disabled", "forbidden"].contains(&code(refused).as_str()), "{refused:?}");
    assert_eq!(enabled_superusers(&auth), 1, "one enabled superuser is left");
}
