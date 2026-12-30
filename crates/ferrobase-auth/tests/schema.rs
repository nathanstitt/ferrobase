//! The private tables, the triggers on `users` and the guard that `install` makes (spec 5.2, 5.5 and 6; rulings R-f,
//! R-g and R-i).
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, Mutex},
};

use ferrobase_auth::{
    schema::{AUTH_GUARD, PRIVATE_OBJECTS, PRIVATE_TABLES, TRIGGERS, install},
    settings::OrgSettings,
};
use ferrobase_data::{Database, Op, Options, PackageName, Row, Schema, UserChange, Value, WriteError, explain_denied, test_id};
use ferrobase_migrate::{Difference, ObjectKind, ShapeCheckError, check_shape, create_statements};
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

/// The database in `dir` with the core tables (`users`, the two group tables, `app_passwords`, `audit`) as the
/// generator makes them; `install` is not run.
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
    let tables = ["users", "user_groups", "group_members", "app_passwords", "audit"]
        .map(|table| (table, create_statements(&schema, table).expect("ddl")));
    db.with_writer(move |conn| -> rusqlite::Result<()> {
        for (table, statements) in tables {
            let made: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = ?1)", [table], |r| r.get(0))?;
            if !made {
                for statement in statements {
                    conn.execute_batch(&statement)?;
                }
            }
        }
        Ok(())
    })
    .expect("writer")
    .expect("the core tables");
    (db, changes)
}

fn open(dir: &Path) -> (Database, Changes) {
    let (db, changes) = open_bare(dir);
    install(&db).expect("install");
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

fn update(name: &str, field: &str, value: Value) -> Op {
    Op::Update { collection: users(), id: id(name).into(), set: [(field.to_string(), value)].into_iter().collect() }
}

fn delete(name: &str) -> Op {
    Op::Delete { collection: users(), id: id(name).into() }
}

fn system(db: &Database, ops: Vec<Op>) -> Result<u64, WriteError> {
    db.system_write(ops, |_| Ok(())).map(|(seq, ())| seq)
}

/// `sql` with `with_writer` (server code), with the guard's message.
fn raw(db: &Database, sql: String) -> Result<usize, String> {
    db.with_writer(move |conn| conn.execute(&sql, []).map_err(|error| explain_denied(error).to_string())).expect("writer")
}

/// `sql` with `with_writer`, with the id of `name` bound as `?1`.
fn raw_for(db: &Database, sql: &'static str, name: &str) -> Result<usize, String> {
    let id = id(name);
    db.with_writer(move |conn| conn.execute(sql, [id]).map_err(|error| explain_denied(error).to_string())).expect("writer")
}

fn count(db: &Database, sql: &'static str) -> i64 {
    db.auth_read(move |conn| conn.query_row(sql, [], |r| r.get(0))).expect("read")
}

/// Each object of the database: (type, name, sql).
fn objects(db: &Database) -> Vec<(String, String, Option<String>)> {
    db.auth_read(|conn| {
        conn.prepare("SELECT type, name, sql FROM sqlite_schema ORDER BY type, name")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()
    })
    .expect("read")
}

fn triggers(db: &Database) -> BTreeSet<String> {
    objects(db).into_iter().filter(|(kind, _, _)| kind == "trigger").map(|(_, name, _)| name).collect()
}

/// The indexes of `table` that are not the primary key: (unique, columns).
fn indexes(db: &Database, table: &'static str) -> BTreeSet<(bool, String)> {
    db.auth_read(move |conn| {
        conn.prepare(
            "SELECT il.\"unique\", (SELECT group_concat(name, ',') FROM (SELECT name FROM pragma_index_info(il.name) ORDER BY seqno)) \
             FROM pragma_index_list(?1) il WHERE il.origin <> 'pk'",
        )?
        .query_map([table], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()
    })
    .expect("read")
}

#[test]
fn install_makes_each_table() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    let listed: BTreeSet<&str> = PRIVATE_TABLES.iter().copied().collect();
    let wanted_tables: BTreeSet<&str> = BTreeSet::from([
        "_credentials",
        "_sessions",
        "_auth_tokens",
        "_pending",
        "_otp",
        "_totp",
        "_recovery_codes",
        "_api_tokens",
        "_signing_keys",
        "_oauth_providers",
        "_oauth_identities",
        "_oauth_flows",
        "_auth_events",
        "_impersonation_commits",
        "_settings",
        "_auth_changes",
        "_push_devices",
        "_session_seq",
        "_user_tags",
        "_secrets",
        "_tls_certs",
        "_acme_accounts",
        "_tls_names",
        "_operator_grants",
        "_session_dead_pairs",
    ]);
    assert_eq!(listed, wanted_tables);
    assert_eq!(listed.len(), PRIVATE_TABLES.len(), "each private table is listed one time");
    let tables: BTreeSet<String> = objects(&db).into_iter().filter(|(kind, _, _)| kind == "table").map(|(_, name, _)| name).collect();
    for table in PRIVATE_TABLES {
        assert!(tables.contains(*table), "{table} is missing: {tables:?}");
    }
    let strict: i64 = db
        .auth_read(|conn| {
            conn.query_row("SELECT count(*) FROM pragma_table_list WHERE name LIKE '\\_%' ESCAPE '\\' AND strict = 1", [], |r| r.get(0))
        })
        .expect("read");
    assert!(usize::try_from(strict).is_ok_and(|strict| strict >= PRIVATE_TABLES.len()), "each private table is STRICT: {strict}");
    let expected: [(&'static str, &[(bool, &str)]); 12] = [
        ("_session_dead_pairs", &[(false, "until")]),
        ("_credentials", &[(true, "email"), (true, "username")]),
        (
            "_sessions",
            &[
                (true, "refresh_hash"),
                (false, "prev_hash"),
                (false, "user,ended_at"),
                (false, "ended_at"),
                (false, "actor_session"),
                (false, "prev_until"),
            ],
        ),
        ("_auth_tokens", &[(true, "user,kind"), (false, "expires_at")]),
        ("_pending", &[(false, "user"), (false, "expires_at")]),
        ("_otp", &[(true, "user"), (false, "expires_at")]),
        ("_api_tokens", &[(false, "user")]),
        ("_oauth_identities", &[(false, "user")]),
        ("_oauth_flows", &[(true, "code_hash"), (false, "expires_at")]),
        ("_auth_events", &[(false, "user,at"), (false, "at")]),
        ("_impersonation_commits", &[(false, "session")]),
        ("_operator_grants", &[(false, "user")]),
    ];
    for (table, wanted) in expected {
        let wanted: BTreeSet<(bool, String)> = wanted.iter().map(|(unique, columns)| (*unique, (*columns).to_string())).collect();
        assert_eq!(indexes(&db, table), wanted, "{table}");
    }
    assert_eq!(triggers(&db), PRIVATE_OBJECTS.iter().map(|name| (*name).to_string()).collect());
    // A second install changes nothing: the same objects with the same text, and no new commit number.
    let (before, seq) = (objects(&db), db.seq().expect("seq"));
    install(&db).expect("again");
    assert_eq!(objects(&db), before);
    assert_eq!(db.seq().expect("seq"), seq);
}

#[test]
fn install_repairs_its_objects() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_bare(dir.path());
    // Before the first install: a listed trigger with another text, and a trigger that is not in the list.
    raw(&db, "CREATE TRIGGER users_auth_change_role AFTER UPDATE ON users BEGIN SELECT 1; END".into()).expect("a changed trigger");
    raw(&db, "CREATE TRIGGER users_other AFTER UPDATE ON users BEGIN SELECT 2; END".into()).expect("another trigger");
    let other = |db: &Database| objects(db).into_iter().find(|(_, name, _)| name == "users_other").and_then(|(_, _, sql)| sql);
    let other_before = other(&db);
    install(&db).expect("install");
    let texts = |db: &Database| -> Vec<(String, String)> {
        let found = objects(db);
        TRIGGERS
            .iter()
            .map(|(name, _)| {
                let sql = found.iter().find(|(_, found, _)| found == name).and_then(|(_, _, sql)| sql.clone()).unwrap_or_default();
                ((*name).to_string(), sql)
            })
            .collect()
    };
    let wanted: Vec<(String, String)> = TRIGGERS.iter().map(|(name, sql)| ((*name).to_string(), (*sql).to_string())).collect();
    assert_eq!(texts(&db), wanted);
    assert_eq!(other(&db), other_before, "a trigger that is not in the list is not touched");
    // Outside the scope server code cannot drop a listed trigger (review of Task 6, item 1).
    let error = raw(&db, "DROP TRIGGER users_last_superuser_delete".into()).expect_err("the guard refuses a drop");
    assert!(error.contains("users"), "{error}");
    // A migration runs before the guard (a new process before `install`): a listed trigger that it drops comes back at
    // the next install.
    drop(db);
    let (db, _) = open_bare(dir.path());
    raw(&db, "DROP TRIGGER users_last_superuser_delete".into()).expect("a migration");
    assert!(!triggers(&db).contains("users_last_superuser_delete"));
    install(&db).expect("install");
    assert_eq!(texts(&db), wanted);
}

/// The plan of the read by managers, Task 1: an `_auth_events` of the older shape (no `subject_superuser`) stops
/// `install` with `storage`; no `ALTER TABLE` adds the column. The positive control: a new database installs.
#[test]
fn an_older_events_table_stops_install() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_bare(dir.path());
    raw(
        &db,
        "CREATE TABLE \"_auth_events\" (\"id\" INTEGER PRIMARY KEY, \"at\" INTEGER NOT NULL, \"event\" TEXT NOT NULL, \
         \"user\" TEXT, \"actor\" TEXT, \"session\" TEXT, \"api_token\" TEXT, \"ip\" TEXT NOT NULL, \
         \"user_agent\" TEXT NOT NULL, \"detail\" TEXT NOT NULL) STRICT"
            .into(),
    )
    .expect("the older table");
    let error = install(&db).expect_err("an older _auth_events stops install");
    assert_eq!(error.code, "storage", "{error:?}");
    assert!(
        error.message.contains("the table _auth_events has an older shape (no subject_superuser); start with a new data directory"),
        "{error:?}"
    );
    let columns = columns(&db, "_auth_events");
    assert!(!columns.iter().any(|(name, _, _)| name == "subject_superuser"), "no column is added: {columns:?}");
    // The fix round of Task 2: a table with `subject_superuser` but no `impersonation` stops too, with its own message.
    let marked = ferrobase_testlog::private_tempdir();
    let (db, _) = open_bare(marked.path());
    raw(
        &db,
        "CREATE TABLE \"_auth_events\" (\"id\" INTEGER PRIMARY KEY, \"at\" INTEGER NOT NULL, \"event\" TEXT NOT NULL, \
         \"user\" TEXT, \"actor\" TEXT, \"session\" TEXT, \"api_token\" TEXT, \"ip\" TEXT NOT NULL, \
         \"user_agent\" TEXT NOT NULL, \"detail\" TEXT NOT NULL, \
         \"subject_superuser\" INTEGER NOT NULL CHECK (\"subject_superuser\" IN (0, 1))) STRICT"
            .into(),
    )
    .expect("the table with no impersonation");
    let error = install(&db).expect_err("an _auth_events with no impersonation stops install");
    assert_eq!(error.code, "storage", "{error:?}");
    assert!(
        error.message.contains("the table _auth_events has an older shape (no impersonation); start with a new data directory"),
        "{error:?}"
    );
    let shape = crate::schema::columns(&db, "_auth_events");
    assert!(!shape.iter().any(|(name, _, _)| name == "impersonation"), "no column is added: {shape:?}");
    let fresh = ferrobase_testlog::private_tempdir();
    let (db, _) = open_bare(fresh.path());
    install(&db).expect("a new database installs");
}

/// The package-sessions plan, Task 5: a `_credentials` of the older shape (no `package_made_at`) stops `install` with
/// `storage`; no `ALTER TABLE` adds the column. The positive control: a new database installs and has the column.
#[test]
fn an_older_credentials_table_stops_install() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_bare(dir.path());
    raw(
        &db,
        "CREATE TABLE \"_credentials\" (\"user\" TEXT PRIMARY KEY NOT NULL, \"email\" TEXT, \"username\" TEXT, \
         \"password\" TEXT, \"password_at\" INTEGER NOT NULL, \"lost_method_at\" INTEGER) STRICT"
            .into(),
    )
    .expect("the older table");
    let error = install(&db).expect_err("an older _credentials stops install");
    assert_eq!(error.code, "storage", "{error:?}");
    assert!(
        error.message.contains("the table _credentials has an older shape (no package_made_at); start with a new data directory"),
        "{error:?}"
    );
    let shape = columns(&db, "_credentials");
    assert!(!shape.iter().any(|(name, _, _)| name == "package_made_at"), "no column is added: {shape:?}");
    let fresh = ferrobase_testlog::private_tempdir();
    let (db, _) = open_bare(fresh.path());
    install(&db).expect("a new database installs");
    let names: BTreeSet<String> = columns(&db, "_credentials").into_iter().map(|(name, _, _)| name).collect();
    assert!(names.contains("package_made_at"), "{names:?}");
}

/// The package-sessions plan, Task 1: a `_sessions` of the older shape (no `package`) stops `install` with `storage`;
/// no `ALTER TABLE` adds the column. The positive control: a new database installs and has the column.
#[test]
fn an_older_sessions_table_stops_install() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_bare(dir.path());
    raw(
        &db,
        "CREATE TABLE \"_sessions\" (\"id\" TEXT PRIMARY KEY NOT NULL, \"user\" TEXT NOT NULL, \"kind\" TEXT NOT NULL, \
         \"actor\" TEXT, \"actor_session\" TEXT, \"method\" TEXT NOT NULL, \"created_at\" INTEGER NOT NULL, \
         \"last_used_at\" INTEGER NOT NULL, \"proved_at\" INTEGER NOT NULL, \"mfa_at\" INTEGER, \"refresh_hash\" BLOB, \
         \"prev_hash\" BLOB, \"prev_until\" INTEGER, \"expires_at\" INTEGER NOT NULL, \"ended_at\" INTEGER, \
         \"ended_reason\" TEXT, \"user_agent\" TEXT NOT NULL, \"ip\" TEXT NOT NULL, \"grace_pair\" BLOB, \
         \"tokens_until\" INTEGER NOT NULL, \"grace_replays\" INTEGER NOT NULL DEFAULT 0, \
         \"generation\" INTEGER NOT NULL DEFAULT 0, \"family_key\" BLOB, \"seq\" INTEGER NOT NULL) STRICT"
            .into(),
    )
    .expect("the older table");
    let error = install(&db).expect_err("an older _sessions stops install");
    assert_eq!(error.code, "storage", "{error:?}");
    assert!(error.message.contains("the table _sessions has an older shape (no package); start with a new data directory"), "{error:?}");
    let shape = columns(&db, "_sessions");
    assert!(!shape.iter().any(|(name, _, _)| name == "package"), "no column is added: {shape:?}");
    let fresh = ferrobase_testlog::private_tempdir();
    let (db, _) = open_bare(fresh.path());
    install(&db).expect("a new database installs");
    let names: BTreeSet<String> = columns(&db, "_sessions").into_iter().map(|(name, _, _)| name).collect();
    assert!(names.contains("package") && names.contains("reason"), "{names:?}");
}

/// G114: a `_sessions` with no `high_generation` (the shape before the state of an open anchor) stops `install` with
/// `storage`; no `ALTER TABLE` adds the column. The positive control: a new database installs and has the column.
#[test]
fn an_older_sessions_table_without_generations_stops_install() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_bare(dir.path());
    raw(
        &db,
        "CREATE TABLE \"_sessions\" (\"id\" TEXT PRIMARY KEY NOT NULL, \"user\" TEXT NOT NULL, \"kind\" TEXT NOT NULL, \
         \"actor\" TEXT, \"actor_session\" TEXT, \"method\" TEXT NOT NULL, \"created_at\" INTEGER NOT NULL, \
         \"last_used_at\" INTEGER NOT NULL, \"proved_at\" INTEGER NOT NULL, \"mfa_at\" INTEGER, \"refresh_hash\" BLOB, \
         \"prev_hash\" BLOB, \"prev_until\" INTEGER, \"expires_at\" INTEGER NOT NULL, \"ended_at\" INTEGER, \
         \"ended_reason\" TEXT, \"user_agent\" TEXT NOT NULL, \"ip\" TEXT NOT NULL, \"grace_pair\" BLOB, \
         \"tokens_until\" INTEGER NOT NULL, \"grace_replays\" INTEGER NOT NULL DEFAULT 0, \
         \"generation\" INTEGER NOT NULL DEFAULT 0, \"family_key\" BLOB, \"seq\" INTEGER NOT NULL, \"package\" TEXT, \
         \"reason\" TEXT) STRICT"
            .into(),
    )
    .expect("the older table");
    let error = install(&db).expect_err("an older _sessions stops install");
    assert_eq!(error.code, "storage", "{error:?}");
    assert!(
        error.message.contains("the table _sessions has an older shape (no high_generation); start with a new data directory"),
        "{error:?}"
    );
    let shape = columns(&db, "_sessions");
    assert!(!shape.iter().any(|(name, _, _)| name == "high_generation"), "no column is added: {shape:?}");
    let fresh = ferrobase_testlog::private_tempdir();
    let (db, _) = open_bare(fresh.path());
    install(&db).expect("a new database installs");
    let names: BTreeSet<String> = columns(&db, "_sessions").into_iter().map(|(name, _, _)| name).collect();
    assert!(names.contains("high_generation"), "{names:?}");
}

/// The package-sessions plan, Task 1: a row of kind `package` has both a package and a reason, and a row of another
/// kind has neither (the CHECK of `_sessions`). The positive controls: each right row is written.
#[test]
fn a_package_row_needs_package_and_reason() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    let insert = |id: &'static str, kind: &'static str, package: Option<&'static str>, reason: Option<&'static str>| {
        db.system_write(Vec::new(), move |tx| {
            tx.execute(
                "INSERT INTO _sessions (id, user, kind, package, reason, method, created_at, last_used_at, proved_at, \
                 expires_at, user_agent, ip, tokens_until, seq) VALUES (?1, 'u', ?2, ?3, ?4, 'package', 0, 0, 0, 1, '', '', 0, 0)",
                rusqlite::params![id, kind, package, reason],
            )?;
            Ok::<(), WriteError>(())
        })
    };
    insert("right-package", "package", Some("demo"), Some("demo visit")).expect("a package row with both");
    insert("right-user", "user", None, None).expect("a user row with neither");
    let refused = [
        ("no-reason", "package", Some("demo"), None),
        ("no-package", "package", None, Some("demo visit")),
        ("neither", "package", None, None),
        ("user-with-package", "user", Some("demo"), None),
        ("user-with-both", "user", Some("demo"), Some("demo visit")),
        ("impersonation-with-reason", "impersonation", None, Some("demo visit")),
    ];
    for (id, kind, package, reason) in refused {
        let error = insert(id, kind, package, reason).expect_err(id);
        assert!(error.to_string().contains("CHECK constraint failed"), "{id}: {error}");
    }
}

/// Review 8, item 5: a trigger on a private table that `install` does not list (a migration made it before the guard,
/// probe T2 of the review) is dropped at the next `install`: it would run with the rights of each auth write. A
/// trigger on an app table stays (the positive control).
#[test]
fn install_drops_unlisted_triggers_on_private_tables() {
    let dir = ferrobase_testlog::private_tempdir();
    drop(open(dir.path()));
    let (db, _) = open_bare(dir.path());
    raw(&db, "CREATE TABLE leak (e TEXT)".into()).expect("an app table");
    raw(
        &db,
        "CREATE TRIGGER app_on_changes AFTER INSERT ON _auth_changes BEGIN INSERT INTO leak SELECT password FROM _credentials; END".into(),
    )
    .expect("a migration");
    raw(&db, "CREATE TRIGGER App_On_Sessions AFTER DELETE ON \"_SESSIONS\" BEGIN SELECT 1; END".into()).expect("a migration");
    raw(&db, "CREATE TRIGGER app_on_leak AFTER INSERT ON leak BEGIN SELECT 1; END".into()).expect("a migration");
    install(&db).expect("install");
    let found = triggers(&db);
    assert!(!found.contains("app_on_changes") && !found.contains("App_On_Sessions"), "{found:?}");
    assert!(found.contains("app_on_leak"), "a trigger on an app table stays: {found:?}");
    // The listed triggers still work: a role change reaches `_auth_changes`, and nothing reaches `leak`.
    system(&db, vec![user("ann", false, false)]).expect("a user");
    system(&db, vec![update("ann", "role", Value::Text("admin".into()))]).expect("a role change");
    assert_eq!(count(&db, "SELECT count(*) FROM leak"), 0);
}

#[test]
fn auth_changes_on_each_path() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, changes) = open(dir.path());
    let seen = || std::mem::take(&mut *changes.lock().expect("lock")).into_iter().map(|c| (c.user, c.kind)).collect::<Vec<_>>();
    let change = |name: &str, kind: &str| (id(name), kind.to_string());
    // The writer never deletes a row (review 15, item 1): the auth service deletes it with its effect, and this test
    // has no service. Each change is given one time all the same.
    let kept = |db: &Database, rows: i64| assert_eq!(count(db, "SELECT count(*) FROM _auth_changes"), rows);
    system(&db, vec![user("root", true, false), user("bob", true, false), user("alice", false, false), user("carol", false, false)])
        .expect("users");
    db.system_write(Vec::new(), move |tx| {
        tx.execute("INSERT INTO _credentials (user, email, password_at) VALUES (?1, 'carol@x.test', 1)", [id("carol")])?;
        Ok(())
    })
    .expect("credentials");
    assert_eq!(seen(), []);
    // Raw SQL of server code is outside the scope: its new row gets a tag too, and a start gives one to a row with none.
    raw_for(&db, "INSERT INTO users (id) VALUES (?1)", "dora").expect("raw insert");
    assert_eq!(count(&db, "SELECT count(*) FROM _user_tags WHERE length(tag) = 32"), 5);
    db.system_write(Vec::new(), |tx| {
        tx.execute("DELETE FROM _user_tags", [])?;
        Ok::<(), WriteError>(())
    })
    .expect("no tags");
    install(&db).expect("install");
    assert_eq!(count(&db, "SELECT count(DISTINCT tag) FROM _user_tags"), 5);
    // A system write.
    system(&db, vec![update("alice", "role", Value::Text("admin".into()))]).expect("role");
    assert_eq!(seen(), [change("alice", "role")]);
    kept(&db, 1);
    // Raw SQL of server code, where spec 5.5 allows the statement.
    raw_for(&db, "UPDATE users SET role = 'owner' WHERE id = ?1", "alice").expect("raw role");
    assert_eq!(seen(), [change("alice", "role")]);
    kept(&db, 2);
    // The same value again: nothing.
    raw_for(&db, "UPDATE users SET role = 'owner' WHERE id = ?1", "alice").expect("same role");
    system(&db, vec![update("alice", "role", Value::Text("owner".into()))]).expect("same role");
    assert_eq!(seen(), []);
    system(&db, vec![update("alice", "disabled", Value::Bool(true))]).expect("disabled");
    assert_eq!(seen(), [change("alice", "disabled")]);
    system(&db, vec![update("bob", "superuser", Value::Bool(false))]).expect("superuser");
    assert_eq!(seen(), [change("bob", "superuser_removed")]);
    kept(&db, 4);
    // Raw SQL cannot delete a user (plan 2026-12-22, Q3), and cannot set `deleted`: nothing changes.
    let error = raw_for(&db, "DELETE FROM users WHERE id = ?1", "carol").expect_err("raw delete");
    assert!(error.contains("user_delete_refused"), "{error}");
    let error = raw_for(&db, "UPDATE users SET deleted = 1 WHERE id = ?1", "carol").expect_err("raw deleted");
    assert!(error.contains("users.deleted"), "{error}");
    // `INSERT OR REPLACE` of an existing id deletes the old row (ruling R-i), so it is refused too.
    let error = raw_for(&db, "INSERT OR REPLACE INTO users (id) VALUES (?1)", "alice").expect_err("replace");
    assert!(error.contains("user_delete_refused"), "{error}");
    assert_eq!(seen(), []);
    assert_eq!(count(&db, "SELECT count(*) FROM _credentials"), 1);
    kept(&db, 4);
    // The state "deleted" in the scope: the change, and the private rows of the user go too.
    system(&db, vec![update("carol", "deleted", Value::Bool(true))]).expect("the state deleted");
    assert_eq!(seen(), [change("carol", "deleted")]);
    assert_eq!(count(&db, "SELECT count(*) FROM _credentials"), 0);
    system(&db, vec![delete("alice")]).expect("system delete");
    assert_eq!(seen(), [change("alice", "deleted")]);
    kept(&db, 6);
    // Raw SQL cannot write the table itself.
    for sql in ["INSERT INTO _auth_changes (user, kind) VALUES ('x', 'role')", "DELETE FROM _auth_changes"] {
        let error = raw(&db, sql.into()).expect_err(sql);
        assert!(error.contains("_auth_changes"), "{sql}: {error}");
    }
}

#[test]
fn rows_left_in_auth_changes_are_given_at_the_next_open() {
    let dir = ferrobase_testlog::private_tempdir();
    drop(open(dir.path()));
    {
        // A stop between a commit and its drain: a new process that has not installed yet holds no guard.
        let (db, _) = open_bare(dir.path());
        raw(&db, "INSERT INTO _auth_changes (user, kind) VALUES ('u1', 'disabled')".into()).expect("left row");
    }
    let (db, changes) = open_bare(dir.path());
    assert_eq!(*changes.lock().expect("lock"), []);
    install(&db).expect("install");
    let given: Vec<(String, String)> = changes.lock().expect("lock").iter().map(|c| (c.user.clone(), c.kind.clone())).collect();
    assert_eq!(given, [("u1".to_string(), "disabled".to_string())]);
    // The row stays until the auth service does its effect (review 15, item 1); this test has no service.
    assert_eq!(count(&db, "SELECT count(*) FROM _auth_changes"), 1);
}

fn last_superuser(result: Result<u64, WriteError>) {
    let error = result.expect_err("the last superuser");
    assert!(error.to_string().contains("last_superuser"), "{error}");
}

#[test]
fn last_superuser_trigger() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    system(&db, vec![user("root", true, false), user("bob", true, true), user("alice", false, false)]).expect("users");
    // One enabled superuser (bob is disabled, so he does not count).
    last_superuser(system(&db, vec![update("root", "superuser", Value::Bool(false))]));
    last_superuser(system(&db, vec![update("root", "disabled", Value::Bool(true))]));
    last_superuser(system(&db, vec![delete("root")]));
    // Raw SQL cannot set the two columns at all: the guard refuses it first. It cannot delete a user either (plan
    // 2026-12-22, Q3).
    let error = raw_for(&db, "UPDATE users SET superuser = 0 WHERE id = ?1", "root").expect_err("guard");
    assert!(error.contains("users.superuser"), "{error}");
    let error = raw_for(&db, "DELETE FROM users WHERE id = ?1", "alice").expect_err("a raw delete");
    assert!(error.contains("user_delete_refused"), "{error}");
    // A delete of a user who is not a superuser passes.
    system(&db, vec![delete("alice")]).expect("not a superuser");
    // With a second enabled superuser each passes.
    system(&db, vec![update("bob", "disabled", Value::Bool(false))]).expect("enable bob");
    system(&db, vec![update("root", "superuser", Value::Bool(false))]).expect("demote");
    system(&db, vec![update("root", "superuser", Value::Bool(true))]).expect("promote");
    system(&db, vec![update("root", "disabled", Value::Bool(true))]).expect("disable");
    system(&db, vec![update("root", "disabled", Value::Bool(false))]).expect("enable");
    system(&db, vec![delete("root")]).expect("delete");
    // Bob is the last one now.
    last_superuser(system(&db, vec![delete("bob")]));
}

#[test]
fn guard_survives_a_table_rebuild() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    system(&db, vec![user("root", true, false)]).expect("root");
    // A migration runs before the guard: the next process, before `install`.
    drop(db);
    let (db, _) = open_bare(dir.path());
    // The generator's rebuild sequence for `users`: a new table, a copy, a drop and a rename. The drop takes the triggers.
    // Allowed text built from a variable: the new table's DDL is the database's own `users` DDL, read back from
    // `sqlite_schema`, with the table renamed.
    let create: String = db
        .auth_read(|conn| conn.query_row("SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'users'", [], |r| r.get(0)))
        .expect("users DDL");
    let create = create.replacen("CREATE TABLE \"users\"", "CREATE TABLE \"_new_users\"", 1).replacen(
        "CREATE TABLE users",
        "CREATE TABLE \"_new_users\"",
        1,
    );
    let rebuild = format!(
        "{create}; INSERT INTO \"_new_users\" SELECT * FROM \"users\"; DROP TABLE \"users\"; ALTER TABLE \"_new_users\" RENAME TO \"users\"; \
         CREATE INDEX \"ix_users:_seq\" ON \"users\" (\"_seq\");"
    );
    db.with_writer(move |conn| conn.execute_batch(&rebuild).map_err(|error| explain_denied(error).to_string()))
        .expect("writer")
        .expect("rebuild");
    // The drop takes each trigger on `users`; the two triggers on `user_groups` and the trigger on `app_passwords` stay.
    let kept: BTreeSet<String> =
        ["user_groups_name_check_insert", "user_groups_name_check_update", "app_passwords_revoke"].map(String::from).into();
    assert_eq!(triggers(&db), kept);
    install(&db).expect("install");
    assert_eq!(triggers(&db), PRIVATE_OBJECTS.iter().map(|name| (*name).to_string()).collect());
    last_superuser(system(&db, vec![delete("root")]));
}

#[test]
fn the_shape_check_skips_the_listed_objects() {
    let dir = ferrobase_testlog::private_tempdir();
    let check = |db: &Database, skip: &'static [&'static str]| {
        db.with_writer(move |conn| check_shape(conn, &schema(), skip, &std::collections::BTreeSet::new())).expect("writer")
    };
    {
        let (db, _) = open(dir.path());
        check(&db, PRIVATE_OBJECTS).expect("the listed triggers are skipped");
        // The control: with no list, each listed trigger is a difference.
        let Err(ShapeCheckError::Mismatch(mismatch)) = check(&db, &[]) else { panic!("no mismatch with an empty list") };
        let extra: BTreeSet<String> = mismatch
            .differences
            .iter()
            .filter_map(|found| match &found.difference {
                Difference::ObjectExtra { object } if object.kind == ObjectKind::Trigger => Some(object.name.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(extra, PRIVATE_OBJECTS.iter().map(|name| (*name).to_string()).collect());
    }
    {
        // A trigger on `users` that is not in the list (made by a migration, before the guard) still stops the check.
        let (db, _) = open_bare(dir.path());
        raw(&db, "CREATE TRIGGER users_other AFTER UPDATE ON users BEGIN SELECT 1; END".into()).expect("another trigger");
        install(&db).expect("install");
        let error = check(&db, PRIVATE_OBJECTS).expect_err("an unlisted trigger");
        assert!(error.to_string().contains("users_other"), "{error}");
    }
    {
        let (db, _) = open_bare(dir.path());
        raw(&db, "DROP TRIGGER users_other".into()).expect("drop");
    }
    // A second start.
    let (db, _) = open(dir.path());
    check(&db, PRIVATE_OBJECTS).expect("the second start");
}

/// The two ways a user goes (spec 6a): the removal of the row (trigger `users_auth_change_delete`, a purge in the auth
/// scope) and the state "deleted" (trigger `users_auth_change_deleted`). Each must clean the same private rows.
const GOING: [&str; 2] = ["users_auth_change_delete", "users_auth_change_deleted"];

/// `name` goes by the way of the trigger `trigger` (one of [`GOING`]), in the auth scope.
fn go(db: &Database, trigger: &str, name: &str) {
    let op = if trigger == "users_auth_change_deleted" { update(name, "deleted", Value::Bool(true)) } else { delete(name) };
    system(db, vec![op]).unwrap_or_else(|error| panic!("{trigger}: {error}"));
}

/// The private tables whose rows of a user go with the user: the "cascade" of spec 5.2. The triggers of [`GOING`]
/// delete them, because the private tables have no foreign key (see `schema.rs`).
const USER_ROWS_DELETED: &[&str] = &[
    "_credentials",
    "_auth_tokens",
    "_pending",
    "_otp",
    "_totp",
    "_recovery_codes",
    "_api_tokens",
    "_oauth_identities",
    "_push_devices",
    "_operator_grants",
    "_user_tags",
];

/// The private tables with a `user` column whose rows stay after the user goes, by spec 5.2: ended sessions (the
/// ended-session set after a restart), history, a flow that ends by its own expiry, and the change itself.
const USER_ROWS_KEPT: &[&str] = &["_sessions", "_auth_events", "_oauth_flows", "_impersonation_commits", "_auth_changes"];

/// For a table with a `user` column: its name, the static `INSERT` of one row that gives a value to each column in
/// table order (the marks count the columns), and the static count of its rows of one user.
macro_rules! user_table {
    ($table:literal, $marks:literal) => {
        (
            $table,
            concat!("INSERT INTO \"", $table, "\" VALUES (", $marks, ")"),
            concat!("SELECT count(*) FROM \"", $table, "\" WHERE \"user\" = ?1"),
        )
    };
}

const USER_TABLES: &[(&str, &str, &str)] = &[
    user_table!("_credentials", "?1, ?2, ?3, ?4, ?5, ?6, ?7"),
    user_table!("_auth_tokens", "?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8"),
    user_table!("_pending", "?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8"),
    user_table!("_otp", "?1, ?2, ?3, ?4, ?5, ?6, ?7"),
    user_table!("_totp", "?1, ?2, ?3, ?4, ?5, ?6, ?7"),
    user_table!("_recovery_codes", "?1, ?2, ?3, ?4"),
    user_table!("_api_tokens", "?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10"),
    user_table!("_oauth_identities", "?1, ?2, ?3, ?4, ?5"),
    user_table!("_push_devices", "?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11"),
    user_table!("_operator_grants", "?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13"),
    user_table!(
        "_sessions",
        "?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, \
         ?27, ?28, ?29, ?30, ?31, ?32, ?33, ?34, ?35, ?36, ?37"
    ),
    user_table!("_oauth_flows", "?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13"),
    user_table!("_impersonation_commits", "?1, ?2, ?3, ?4, ?5"),
    user_table!("_auth_events", "?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12"),
    // The trigger of the new user made a row already.
    ("_user_tags", "INSERT OR REPLACE INTO \"_user_tags\" VALUES (?1, ?2)", "SELECT count(*) FROM \"_user_tags\" WHERE \"user\" = ?1"),
];

/// The columns of a table: (name, declared type, not null).
type Columns = Vec<(String, String, bool)>;

/// The columns of `table`.
fn columns(db: &Database, table: &'static str) -> Columns {
    db.auth_read(move |conn| {
        conn.prepare("SELECT name, type, \"notnull\" FROM pragma_table_info(?1) ORDER BY cid")?
            .query_map([table], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()
    })
    .expect("read")
}

#[test]
fn the_delete_trigger_covers_each_private_table_with_a_user_column() {
    for trigger in GOING {
        covers_each_private_table_with_a_user_column(trigger);
    }
}

/// The user `gone` goes by the way of `trigger`: one change row of kind `deleted`, each of its private rows goes, the
/// rows that spec 5.2 keeps stay, and the rows of another user stay.
fn covers_each_private_table_with_a_user_column(trigger: &str) {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    let with_user: Vec<&'static str> =
        PRIVATE_TABLES.iter().copied().filter(|table| columns(&db, table).iter().any(|(name, _, _)| name == "user")).collect();
    assert!(!with_user.is_empty());
    for table in &with_user {
        assert!(
            USER_ROWS_DELETED.contains(table) || USER_ROWS_KEPT.contains(table),
            "{table} has a user column: add it to {GOING:?}, or to the kept list with the reason of spec 5.2"
        );
    }
    for table in USER_ROWS_DELETED.iter().chain(USER_ROWS_KEPT) {
        assert!(with_user.contains(table), "{table} is listed but has no user column");
    }
    // One row of each table for each of two users. Each value is a fixed text, number or blob; the table name and the
    // column names come from the database's own list of the private tables.
    system(&db, vec![user("gone", false, false), user("stays", false, false)]).expect("users");
    // `_auth_changes` is the log of the changes, which the auth service empties with their effects: counted below.
    let tables: Vec<&'static str> = with_user.iter().copied().filter(|table| *table != "_auth_changes").collect();
    let listed: BTreeSet<&str> = USER_TABLES.iter().map(|(table, _, _)| *table).collect();
    assert_eq!(listed, tables.iter().copied().collect::<BTreeSet<_>>(), "a static statement for each table with a user column");
    let shapes: Vec<(&'static str, Columns)> = tables.iter().map(|table| (*table, columns(&db, table))).collect();
    db.system_write(Vec::new(), move |tx| {
        for (table, columns) in &shapes {
            let (_, insert, _) = USER_TABLES.iter().find(|(name, _, _)| name == table).expect("a statement");
            for (n, who) in ["gone", "stays"].into_iter().enumerate() {
                let values: Vec<rusqlite::types::Value> = columns
                    .iter()
                    .map(|(name, kind, _)| match (name.as_str(), kind.as_str()) {
                        ("user", _) => rusqlite::types::Value::Text(id(who)),
                        // The CHECKs of `_push_devices` take these names only.
                        ("platform", _) => rusqlite::types::Value::Text("ios".into()),
                        ("environment", _) => rusqlite::types::Value::Text("production".into()),
                        // The CHECK of `_sessions` gives a package and a reason to a row of kind `package` only.
                        ("package" | "reason", _) => rusqlite::types::Value::Null,
                        (_, "INTEGER") => rusqlite::types::Value::Integer(i64::try_from(n).unwrap_or(0)),
                        (_, "BLOB") => rusqlite::types::Value::Blob(vec![u8::try_from(n).unwrap_or(0)]),
                        _ => rusqlite::types::Value::Text(format!("{who}-{name}")),
                    })
                    .collect();
                tx.execute(insert, rusqlite::params_from_iter(values))?;
            }
        }
        Ok::<(), WriteError>(())
    })
    .expect("a row of each table");
    let changes = |who: &str| -> i64 {
        let who = id(who);
        db.auth_read(move |conn| {
            conn.query_row("SELECT count(*) FROM _auth_changes WHERE user = ?1 AND kind = 'deleted'", [who], |r| r.get(0))
        })
        .expect("count")
    };
    assert_eq!(changes("gone"), 0);
    go(&db, trigger, "gone");
    assert_eq!(changes("gone"), 1, "{trigger}: the change row of kind deleted");
    assert_eq!(changes("stays"), 0, "{trigger}: no change of another user");
    for table in tables {
        let rows = |who: &str| -> i64 {
            let (_, _, sql) = USER_TABLES.iter().find(|(name, _, _)| *name == table).expect("a statement");
            let sql: &'static str = sql;
            let who = id(who);
            db.auth_read(move |conn| conn.query_row(sql, [who], |r| r.get(0))).expect("count")
        };
        assert_eq!(rows("stays"), 1, "{trigger}: {table}: the rows of another user stay");
        if USER_ROWS_DELETED.contains(&table) {
            assert_eq!(rows("gone"), 0, "{trigger}: {table}: the trigger does not delete the rows of the user");
        } else {
            assert!(rows("gone") >= 1, "{trigger}: {table}: the rows of the user stay");
        }
    }
}

/// The private tables that point at a user through a session (a `session` column) and whose rows go with the user's
/// sessions: a push device ends with the session that registered it. The refresh token family is the sealed family key
/// of the session row (the ruling after Task 11), not rows of another table. A step-up grant names the session that
/// made it. Its rows go by their `user` column (see [`USER_ROWS_DELETED`]).
const SESSION_ROWS_DELETED: &[&str] = &["_push_devices", "_operator_grants", "_session_dead_pairs"];

/// The private tables with a `session` column whose rows stay after the user goes: history.
const SESSION_ROWS_KEPT: &[&str] = &["_auth_events", "_impersonation_commits"];

/// Review 10, item 1: a delete of a user, by each way of [`GOING`], erases the family key, the refresh hashes and the
/// sealed grace pair of each session of the user, so that no token of the user refreshes. The session rows stay (spec
/// 29a: "the rows stay as ended"); auth ends them with its clock, so that the ended-session set has them.
#[test]
fn the_delete_trigger_covers_each_table_that_points_at_a_session() {
    for trigger in GOING {
        covers_each_table_that_points_at_a_session(trigger);
    }
}

fn covers_each_table_that_points_at_a_session(trigger: &str) {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    let with_session: Vec<&'static str> =
        PRIVATE_TABLES.iter().copied().filter(|table| columns(&db, table).iter().any(|(name, _, _)| name == "session")).collect();
    assert!(!with_session.is_empty());
    for table in &with_session {
        assert!(
            SESSION_ROWS_DELETED.contains(table) || SESSION_ROWS_KEPT.contains(table),
            "{table} has a session column: add it to {GOING:?}, or to the kept list with the reason"
        );
    }
    for table in SESSION_ROWS_DELETED.iter().chain(SESSION_ROWS_KEPT) {
        assert!(with_session.contains(table), "{table} is listed but has no session column");
    }
    system(&db, vec![user("gone", false, false), user("stays", false, false)]).expect("users");
    let (gone, stays) = (id("gone"), id("stays"));
    db.system_write(Vec::new(), move |tx| {
        for (who, session) in [(&gone, "session-gone"), (&stays, "session-stays")] {
            tx.execute(
                "INSERT INTO _sessions (id, user, kind, method, created_at, last_used_at, proved_at, refresh_hash, prev_hash, \
                 prev_until, expires_at, user_agent, ip, grace_pair, tokens_until, family_key, seq) \
                 VALUES (?1, ?2, 'user', 'password', 0, 0, 0, ?3, ?4, 1, 1, '', '', x'01', 0, x'02', 0)",
                rusqlite::params![session, who, format!("{session}-current").into_bytes(), format!("{session}-prev").into_bytes()],
            )?;
            tx.execute(
                "INSERT INTO _push_devices (id, user, platform, token, bundle, environment, created_at, last_seen_at, session) \
                 VALUES (?1, ?2, 'ios', ?1, '', 'production', 0, 0, ?1)",
                rusqlite::params![session, who],
            )?;
            tx.execute("INSERT INTO _session_dead_pairs (session, low, high, until) VALUES (?1, 1, 1, 1)", [session])?;
        }
        Ok::<(), WriteError>(())
    })
    .expect("the sessions");
    go(&db, trigger, "gone");
    let family = |session: &'static str| -> i64 {
        db.auth_read(move |conn| {
            conn.query_row("SELECT count(*) FROM _sessions WHERE id = ?1 AND family_key IS NOT NULL", [session], |r| r.get(0))
        })
        .expect("count")
    };
    assert_eq!(family("session-gone"), 0, "{trigger}: the family key of a session of the gone user");
    assert_eq!(family("session-stays"), 1, "{trigger}: the family key of another user stays");
    let devices = |session: &'static str| -> i64 {
        db.auth_read(move |conn| conn.query_row("SELECT count(*) FROM _push_devices WHERE session = ?1", [session], |r| r.get(0)))
            .expect("count")
    };
    assert_eq!(devices("session-gone"), 0, "{trigger}: the push device of a session of the gone user");
    assert_eq!(devices("session-stays"), 1, "{trigger}: the push device of another user stays");
    let dead: Vec<String> = db
        .auth_read(|conn| {
            conn.prepare("SELECT session FROM _session_dead_pairs ORDER BY session")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .expect("read");
    assert_eq!(dead, ["session-stays"], "{trigger}: the dead pairs of the gone user go, those of another user stay");
    let secrets = |session: &'static str| -> (bool, i64) {
        db.auth_read(move |conn| {
            conn.query_row(
                "SELECT refresh_hash IS NULL AND prev_hash IS NULL AND prev_until IS NULL AND grace_pair IS NULL \
                 AND family_key IS NULL, count(*) FROM _sessions WHERE id = ?1",
                [session],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .expect("read")
    };
    assert_eq!(secrets("session-gone"), (true, 1), "{trigger}: the row stays, with no refresh hash and no grace pair");
    assert_eq!(secrets("session-stays"), (false, 1), "{trigger}: another user's session is not touched");
}

/// The columns of the row of `gone` that a test of [`deleted_is_final_on_each_path`] reads: `deleted`, `disabled`,
/// `superuser`, `role`, `email`, `username`, `name`, `email_verified`.
type GoneRow = (bool, bool, bool, String, Option<String>, Option<String>, String, bool);

fn gone_row(db: &Database) -> GoneRow {
    let gone = id("gone");
    db.auth_read(move |conn| {
        conn.query_row(
            "SELECT deleted, disabled, superuser, role, email, username, name, email_verified FROM users WHERE id = ?1",
            [gone],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
        )
    })
    .expect("read")
}

/// `sql` in the auth scope, with the id of `gone` bound as `?1`.
fn in_scope(db: &Database, sql: &'static str) -> Result<u64, WriteError> {
    let gone = id("gone");
    db.system_write(Vec::new(), move |tx| {
        tx.execute(sql, [&gone])?;
        Ok::<(), WriteError>(())
    })
    .map(|(seq, ())| seq)
}

/// Spec 6a: the trigger `users_auth_change_deleted` gives one change of kind `deleted`, only when `deleted` goes from
/// false to true: a write of false over false, and of true over true, gives none.
#[test]
fn the_deleted_change_comes_once() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, changes) = open(dir.path());
    let seen = || std::mem::take(&mut *changes.lock().expect("lock")).into_iter().map(|c| (c.user, c.kind)).collect::<Vec<_>>();
    system(&db, vec![user("gone", false, false)]).expect("a user");
    in_scope(&db, "UPDATE users SET deleted = 0 WHERE id = ?1").expect("false over false");
    assert_eq!(seen(), []);
    system(&db, vec![update("gone", "deleted", Value::Bool(true))]).expect("the state deleted");
    assert_eq!(seen(), [(id("gone"), "deleted".to_string())]);
    in_scope(&db, "UPDATE users SET deleted = 1 WHERE id = ?1").expect("true over true");
    assert_eq!(seen(), []);
}

/// Spec 6a, "Deleted is final": the trigger `users_deleted_final` refuses each change of `deleted`, `disabled`,
/// `superuser`, `role`, `email`, `username` and `email_verified` of a deleted row, in the auth scope and outside it
/// (where the guard refuses the guarded columns first; `email_verified` is not a guarded column, so the trigger refuses
/// it). `name` still changes. The change of the delete op (each of these columns at once,
/// from a row that is not deleted) passes.
#[test]
fn deleted_is_final_on_each_path() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, changes) = open(dir.path());
    system(&db, vec![user("root", true, false), user("gone", false, false)]).expect("users");
    in_scope(&db, "UPDATE users SET email = 'gone@x.test', username = 'gone', role = 'admin' WHERE id = ?1").expect("an address");
    in_scope(
        &db,
        "UPDATE users SET deleted = 1, disabled = 1, superuser = 0, role = '', email = NULL, username = NULL, email_verified = 0 \
         WHERE id = ?1",
    )
    .expect("the change of the delete op");
    changes.lock().expect("lock").clear();
    let before = gone_row(&db);
    assert_eq!(before, (true, true, false, String::new(), None, None, String::new(), false));
    for (what, sql) in [
        ("deleted", "UPDATE users SET deleted = 0 WHERE id = ?1"),
        ("disabled", "UPDATE users SET disabled = 0 WHERE id = ?1"),
        ("superuser", "UPDATE users SET superuser = 1 WHERE id = ?1"),
        ("role", "UPDATE users SET role = 'member' WHERE id = ?1"),
        ("email", "UPDATE users SET email = 'back@x.test' WHERE id = ?1"),
        ("username", "UPDATE users SET username = 'back' WHERE id = ?1"),
        ("email_verified", "UPDATE users SET email_verified = 1 WHERE id = ?1"),
        ("email and name", "UPDATE users SET email = 'back@x.test', name = 'Back' WHERE id = ?1"),
    ] {
        let error = in_scope(&db, sql).expect_err(what);
        assert!(error.to_string().contains("user_deleted"), "in the scope, {what}: {error}");
        assert_eq!(gone_row(&db), before, "in the scope, {what}: nothing changed");
    }
    // The same through the ops of a system write.
    for (field, value) in [
        ("deleted", Value::Bool(false)),
        ("disabled", Value::Bool(false)),
        ("superuser", Value::Bool(true)),
        ("role", Value::Text("member".into())),
        ("email", Value::Text("back@x.test".into())),
        ("username", Value::Text("back".into())),
        ("email_verified", Value::Bool(true)),
    ] {
        let error = system(&db, vec![update("gone", field, value)]).expect_err(field);
        assert!(error.to_string().contains("user_deleted"), "a system write of {field}: {error}");
        assert_eq!(gone_row(&db), before, "a system write of {field}: nothing changed");
    }
    // Outside the scope: the guard refuses the guarded columns, and the trigger refuses `role`.
    for (refusal, sql) in [
        ("users.deleted", "UPDATE users SET deleted = 0 WHERE id = ?1"),
        ("users.disabled", "UPDATE users SET disabled = 0 WHERE id = ?1"),
        ("users.superuser", "UPDATE users SET superuser = 1 WHERE id = ?1"),
        ("users.email", "UPDATE users SET email = 'back@x.test' WHERE id = ?1"),
        ("users.username", "UPDATE users SET username = 'back' WHERE id = ?1"),
        ("user_deleted", "UPDATE users SET role = 'member' WHERE id = ?1"),
        ("user_deleted", "UPDATE users SET email_verified = 1 WHERE id = ?1"),
    ] {
        let error = raw_for(&db, sql, "gone").expect_err(sql);
        assert!(error.contains(refusal), "outside the scope, {sql}: {error}");
        assert_eq!(gone_row(&db), before, "outside the scope, {sql}: nothing changed");
    }
    assert_eq!(*changes.lock().expect("lock"), []);
    // `name` changes on each path.
    raw_for(&db, "UPDATE users SET name = 'Gone' WHERE id = ?1", "gone").expect("a raw name");
    assert_eq!(gone_row(&db).6, "Gone");
    system(&db, vec![update("gone", "name", Value::Text("Gone again".into()))]).expect("a system name");
    assert_eq!(gone_row(&db).6, "Gone again");
    // The twin: a row that is not deleted takes each change.
    system(&db, vec![user("live", false, false)]).expect("live");
    for (field, value) in [
        ("role", Value::Text("admin".into())),
        ("email", Value::Text("live@x.test".into())),
        ("username", Value::Text("live".into())),
        ("superuser", Value::Bool(true)),
        ("superuser", Value::Bool(false)),
        ("disabled", Value::Bool(true)),
        ("disabled", Value::Bool(false)),
    ] {
        system(&db, vec![update("live", field, value)]).unwrap_or_else(|error| panic!("{field} of a live row: {error}"));
    }
}

#[test]
fn recursive_triggers_is_on() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    let writer: i64 =
        db.with_writer(|conn| conn.query_row("PRAGMA recursive_triggers", [], |r| r.get(0))).expect("writer").expect("pragma");
    assert_eq!(writer, 1);
    let reader: i64 = db.auth_read(|conn| conn.query_row("PRAGMA recursive_triggers", [], |r| r.get(0))).expect("reader");
    assert_eq!(reader, 0);
}

#[test]
fn org_settings() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open(dir.path());
    assert!(!OrgSettings::require_mfa(&db).expect("read"));
    db.system_write(Vec::new(), |tx| {
        OrgSettings::set(tx, "requireMfa", &serde_json::json!(true), 42).map_err(|error| WriteError::Storage(error.message))
    })
    .expect("set");
    assert!(OrgSettings::require_mfa(&db).expect("read"));
    let row: (String, i64) = db
        .auth_read(|conn| {
            conn.query_row("SELECT value, updated_at FROM _settings WHERE key = 'requireMfa'", [], |r| Ok((r.get(0)?, r.get(1)?)))
        })
        .expect("row");
    assert_eq!(row, ("true".to_string(), 42));
    // The guard holds the table too.
    assert!(AUTH_GUARD.private_tables.contains(&"_settings"));
    let error = raw(&db, "UPDATE _settings SET value = 'false'".into()).expect_err("outside the scope");
    assert!(error.contains("_settings"), "{error}");
}
