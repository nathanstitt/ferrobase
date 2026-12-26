//! The runner: `up`, `down`, `status`, `run_statements` and `check_shape` (spec section 7).
//!
//! Each refusal names the package and the file; a failed `up` or `down` leaves the database as it was
//! (compared by its shape, its rows and its `_migrations` rows: a WAL database file is not comparable
//! byte for byte); foreign keys are off during the transaction and on after it, on every path.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use ferrobase_data::{FieldType, PackageName, Schema, test_id};
use ferrobase_migrate::{
    Decisions, MigrationFile, PackageMigrations, RunError, Shape, ShapeCheckError, check_shape as check_shape_with, checksum, down,
    generate, read_shape, render, run_statements, status, up,
};
use rusqlite::{Connection, functions::FunctionFlags, types::Value as Sql};

const HEADER: &str = "-- ferrobase migration, format 1\n";

fn notes_package() -> PackageName {
    PackageName::parse("notes").expect("package")
}

/// A migration file with this up text and, when given, this down text. The file text is the input of the runner under
/// test: its SQL is static in each test, and only the file header and the markers are joined to it.
fn file(name: &str, up_sql: &str, down_sql: Option<&str>) -> MigrationFile {
    let down_part = down_sql.map_or_default(|sql| format!("-- down\n{sql}\n"));
    MigrationFile::new(name, format!("{HEADER}-- up\n{up_sql}\n{down_part}"))
}

/// `check_shape` for databases with no private table of a Rust package (`tests/private_tables.rs` has those).
fn check_shape(conn: &Connection, schema: &Schema, skip_objects: &[&str]) -> Result<(), ShapeCheckError> {
    check_shape_with(conn, schema, skip_objects, &std::collections::BTreeSet::new())
}

fn package(name: &PackageName, files: Vec<MigrationFile>) -> PackageMigrations {
    PackageMigrations { package: name.clone(), files, private_tables: None }
}

fn core(files: Vec<MigrationFile>) -> PackageMigrations {
    package(&PackageName::builtin(), files)
}

fn notes(files: Vec<MigrationFile>) -> PackageMigrations {
    package(&notes_package(), files)
}

fn users_file() -> MigrationFile {
    file(
        "0001_users.sql",
        "CREATE TABLE users (id TEXT PRIMARY KEY, _version INTEGER NOT NULL DEFAULT 1) STRICT;",
        Some("DROP TABLE users;"),
    )
}

fn notes_file() -> MigrationFile {
    file(
        "0001_init.sql",
        "CREATE TABLE notes_notes (id TEXT PRIMARY KEY, owner TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE, _version INTEGER NOT NULL DEFAULT 1) STRICT;",
        Some("DROP TABLE notes_notes;"),
    )
}

fn open() -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch("PRAGMA foreign_keys = ON").expect("on");
    conn
}

fn foreign_keys(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).expect("pragma")
}

/// The `_migrations` rows as (package, name, checksum).
fn ledger(conn: &Connection) -> Vec<(String, String, String)> {
    let exists: bool =
        conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = '_migrations')", [], |r| r.get(0)).expect("exists");
    if !exists {
        return Vec::new();
    }
    conn.prepare("SELECT package, name, checksum FROM _migrations ORDER BY applied_at, package, name")
        .expect("prepare")
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// The logical content of a database: its shape, every row of every table (the ledger included), and
/// the stored SQL of every object.
#[derive(Debug, PartialEq)]
struct Content {
    shape: Shape,
    rows: BTreeMap<String, Vec<Vec<Sql>>>,
    sql: Vec<(String, Option<String>)>,
}

fn content(conn: &Connection) -> Content {
    let sql: Vec<(String, Option<String>)> = conn
        .prepare("SELECT name, sql FROM sqlite_schema ORDER BY name")
        .expect("prepare")
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    let mut rows = BTreeMap::new();
    for table in tables {
        // The table names are read back from the database itself (`sqlite_schema`), so the dump covers every table
        // that a migration made; a name cannot be written as a bound value.
        let mut statement = conn.prepare(&format!("SELECT * FROM \"{table}\" ORDER BY 1")).expect("select");
        let count = statement.column_count();
        let values: Vec<Vec<Sql>> =
            statement.query_map([], |r| (0..count).map(|i| r.get(i)).collect()).expect("query").collect::<Result<_, _>>().expect("rows");
        rows.insert(table, values);
    }
    Content { shape: read_shape(conn).expect("shape"), rows, sql }
}

fn names(applied: &[ferrobase_migrate::Applied]) -> Vec<String> {
    applied.iter().map(|a| format!("{}/{}", a.package, a.name)).collect()
}

/// The error and its sources, joined with ": ".
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

// ---- up ----

#[test]
fn up_applies_core_first_then_the_packages_in_file_order_and_records_each_file() {
    let mut conn = open();
    let second =
        file("0002_title.sql", "ALTER TABLE notes_notes ADD COLUMN title TEXT;", Some("ALTER TABLE notes_notes DROP COLUMN title;"));
    let second_checksum = checksum(&second.bytes);
    // The packages are given out of order: core runs first all the same.
    let applied = up(&mut conn, &[notes(vec![second, notes_file()]), core(vec![users_file()])]).expect("up");
    assert_eq!(names(&applied), ["ferrobase/0001_users.sql", "notes/0001_init.sql", "notes/0002_title.sql"]);
    let rows = ledger(&conn);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2], ("notes".into(), "0002_title.sql".into(), second_checksum.clone()));
    assert_eq!(second_checksum.len(), 64);
    assert!(second_checksum.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{second_checksum}");
    let applied_at: i64 = conn.query_row("SELECT min(applied_at) FROM _migrations", [], |r| r.get(0)).expect("time");
    let now = i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_millis()).expect("ms");
    assert!((now - 60_000..=now).contains(&applied_at), "applied_at {applied_at} is milliseconds since the epoch");
    assert_eq!(foreign_keys(&conn), 1);
}

#[test]
fn the_ledger_is_a_strict_table_with_the_package_and_name_as_its_key() {
    let mut conn = open();
    up(&mut conn, &[core(vec![users_file()])]).expect("up");
    let sql: String = conn.query_row("SELECT sql FROM sqlite_schema WHERE name = '_migrations'", [], |r| r.get(0)).expect("sql");
    for part in [
        "package TEXT NOT NULL",
        "name TEXT NOT NULL",
        "checksum TEXT NOT NULL",
        "applied_at INTEGER NOT NULL",
        "PRIMARY KEY (package, name)",
        "STRICT",
    ] {
        assert!(sql.contains(part), "{part} in {sql}");
    }
}

#[test]
fn a_second_up_applies_only_the_new_files() {
    let mut conn = open();
    up(&mut conn, &[core(vec![users_file()]), notes(vec![notes_file()])]).expect("up");
    assert!(up(&mut conn, &[core(vec![users_file()]), notes(vec![notes_file()])]).expect("again").is_empty());
    let second = file("0002_title.sql", "ALTER TABLE notes_notes ADD COLUMN title TEXT;", None);
    let applied = up(&mut conn, &[core(vec![users_file()]), notes(vec![notes_file(), second])]).expect("new file");
    assert_eq!(names(&applied), ["notes/0002_title.sql"]);
}

#[test]
fn a_package_with_no_files_and_no_packages_change_nothing() {
    let mut conn = open();
    assert!(up(&mut conn, &[]).expect("up").is_empty());
    assert!(up(&mut conn, &[notes(Vec::new())]).expect("up").is_empty());
    assert!(ledger(&conn).is_empty());
}

/// A search index needs the delete trigger of an `INSERT OR REPLACE` in the data step of a migration too.
#[test]
fn a_migration_runs_with_recursive_triggers_on() {
    let mut conn = open();
    let app = PackageName::parse("demo").expect("package");
    let probe = file(
        "0001_probe.sql",
        r#"CREATE TABLE "demo_probe" ("x" INTEGER) STRICT; INSERT INTO "demo_probe" SELECT recursive_triggers FROM pragma_recursive_triggers;"#,
        None,
    );
    up(&mut conn, &[package(&app, vec![probe])]).expect("up");
    let found: Vec<i64> = conn
        .prepare(r#"SELECT "x" FROM "demo_probe""#)
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    assert_eq!(found, [1]);
}

/// Each refusal of `up`, on a database where core and notes 0001 are applied. Nothing changes.
fn refused(packages: &[PackageMigrations], needles: &[&str]) {
    let mut conn = open();
    up(&mut conn, &[core(vec![users_file()]), notes(vec![notes_file()])]).expect("setup");
    let before = content(&conn);
    let error = up(&mut conn, packages).expect_err("refused");
    let text = chain(&error);
    for needle in needles {
        assert!(text.contains(needle), "missing {needle:?} in: {text}");
    }
    assert_eq!(content(&conn), before, "{text}");
    assert_eq!(foreign_keys(&conn), 1);
}

/// A package cannot change a core table: an `ALTER`, a `DROP`, a new index or a trigger on one fails the
/// whole `up`, names the file and the table, and leaves the database as it was.
#[test]
fn up_refuses_a_package_migration_that_changes_a_core_table() {
    let changes = [
        "ALTER TABLE users ADD COLUMN x TEXT;",
        "DROP TABLE users;",
        "CREATE INDEX ix_users_version ON users (_version);",
        "CREATE TRIGGER users_touch AFTER INSERT ON users BEGIN SELECT 1; END;",
    ];
    for change in changes {
        let second = file("0002_x.sql", change, None);
        refused(
            &[core(vec![users_file()]), notes(vec![notes_file(), second])],
            &["the migration packages/notes/migrations/0002_x.sql changes the core table users; a package cannot change core tables"],
        );
    }
    // On a new database too: nothing of core or of the package is applied.
    let mut conn = open();
    let second = file("0002_x.sql", "ALTER TABLE users ADD COLUMN x TEXT;", None);
    let error = up(&mut conn, &[core(vec![users_file()]), notes(vec![notes_file(), second])]).expect_err("refused");
    assert!(matches!(error, RunError::CoreTableChanged { .. }), "{error:?}");
    assert!(ledger(&conn).is_empty());
    assert!(read_shape(&conn).expect("shape").tables.is_empty());
}

/// A search index on a core table is a change of that table (spec section 6.2): the shape reads the
/// virtual table `_users:fts` as a search object of `users`, although its name starts with `_`.
#[test]
fn a_package_migration_that_adds_search_objects_to_a_core_table_fails() {
    let second =
        file("0002_search.sql", r#"CREATE VIRTUAL TABLE "_users:fts" USING fts5("role", content='users', content_rowid='rowid');"#, None);
    refused(
        &[core(vec![users_file()]), notes(vec![notes_file(), second.clone()])],
        &["the migration packages/notes/migrations/0002_search.sql changes the core table users; a package cannot change core tables"],
    );
    let mut conn = open();
    up(&mut conn, &[core(vec![users_file()]), notes(vec![notes_file()])]).expect("setup");
    let error = up(&mut conn, &[core(vec![users_file()]), notes(vec![notes_file(), second])]).expect_err("refused");
    assert!(matches!(&error, RunError::CoreTableChanged { table, .. } if table == "users"), "{error:?}");
}

#[test]
fn a_package_table_may_reference_a_core_table() {
    let mut conn = open();
    let second = file(
        "0002_tags.sql",
        "CREATE TABLE notes_tags (id TEXT PRIMARY KEY, owner TEXT REFERENCES users (id) ON DELETE SET NULL, _version INTEGER NOT NULL DEFAULT 1) STRICT;",
        None,
    );
    let applied = up(&mut conn, &[core(vec![users_file()]), notes(vec![notes_file(), second])]).expect("up");
    assert_eq!(names(&applied), ["ferrobase/0001_users.sql", "notes/0001_init.sql", "notes/0002_tags.sql"]);
}

#[test]
fn up_refuses_a_changed_applied_file() {
    let changed = file(
        "0001_init.sql",
        "CREATE TABLE notes_notes (id TEXT PRIMARY KEY, owner TEXT, _version INTEGER NOT NULL DEFAULT 1) STRICT;",
        None,
    );
    refused(&[core(vec![users_file()]), notes(vec![changed])], &["notes", "0001_init.sql", "changed"]);
}

#[test]
fn up_refuses_a_missing_applied_file() {
    let second = file("0002_title.sql", "ALTER TABLE notes_notes ADD COLUMN title TEXT;", None);
    let mut conn = open();
    up(&mut conn, &[core(vec![users_file()]), notes(vec![notes_file(), second])]).expect("setup");
    let before = content(&conn);
    let error = up(&mut conn, &[core(vec![users_file()]), notes(vec![notes_file()])]).expect_err("missing");
    assert!(matches!(error, RunError::AppliedMissing { .. }), "{error:?}");
    let text = chain(&error);
    assert!(text.contains("notes") && text.contains("0002_title.sql"), "{text}");
    assert_eq!(content(&conn), before);
    // A missing built-in file names the built-in package.
    let error = up(&mut conn, &[core(Vec::new()), notes(vec![notes_file()])]).expect_err("missing");
    assert!(chain(&error).contains("ferrobase") && chain(&error).contains("0001_users.sql"), "{error}");
}

#[test]
fn up_refuses_a_file_that_sorts_before_an_applied_one() {
    let mut conn = open();
    let third = file("0003_title.sql", "ALTER TABLE notes_notes ADD COLUMN title TEXT;", None);
    let as_applied = file("0001_init.sql", "CREATE TABLE notes_notes (id TEXT PRIMARY KEY) STRICT;", None);
    up(&mut conn, &[notes(vec![as_applied])]).expect("setup");
    // Another branch renumbered: 0001 is new and the applied file is now 0002.
    let moved = MigrationFile::new("0002_init.sql", file("x", "CREATE TABLE notes_notes (id TEXT PRIMARY KEY) STRICT;", None).bytes);
    conn.execute("UPDATE _migrations SET name = '0002_init.sql'", []).expect("rename in ledger");
    let before = content(&conn);
    let error = up(&mut conn, &[notes(vec![file("0001_other.sql", "SELECT 1;", None), moved, third])]).expect_err("sorts before");
    assert!(matches!(error, RunError::OutOfOrder { .. }), "{error:?}");
    let text = chain(&error);
    assert!(text.contains("notes") && text.contains("0001_other.sql") && text.contains("0002_init.sql"), "{text}");
    assert_eq!(content(&conn), before);
}

#[test]
fn up_refuses_a_gap_or_a_duplicate_number() {
    let gap = file("0003_more.sql", "SELECT 1;", None);
    refused(&[core(vec![users_file()]), notes(vec![notes_file(), gap])], &["notes", "0002", "0003_more.sql", "gap"]);
    let duplicate = file("0001_again.sql", "SELECT 1;", None);
    refused(&[core(vec![users_file()]), notes(vec![notes_file(), duplicate])], &["notes", "0001_init.sql", "0001_again.sql"]);
    let first_missing = file("0002_start.sql", "SELECT 1;", None);
    let mut conn = open();
    let error = up(&mut conn, &[notes(vec![first_missing])]).expect_err("starts at 0002");
    assert!(matches!(error, RunError::Gap { .. }), "{error:?}");
}

#[test]
fn up_refuses_a_file_with_a_bad_name() {
    for bad in [
        "1_init.sql",
        "00001_init.sql",
        "0002-title.sql",
        "0002_Title.sql",
        "0002_.sql",
        "0002_title.SQL.sql",
        "0002 title.sql",
        "abcd_x.sql",
    ] {
        let error = up(&mut open(), &[notes(vec![notes_file(), file(bad, "SELECT 1;", None)])]).expect_err(bad);
        assert!(matches!(error, RunError::BadName { .. }), "{bad}: {error:?}");
        let text = chain(&error);
        assert!(text.contains("notes") && text.contains(bad), "{text}");
    }
}

#[test]
fn up_refuses_a_file_that_does_not_parse_and_names_it() {
    let bad = file("0002_bad.sql", "BEGIN;", None);
    refused(&[core(vec![users_file()]), notes(vec![notes_file(), bad])], &["notes", "0002_bad.sql", "BEGIN"]);
    let no_header = MigrationFile::new("0002_bad.sql", "CREATE TABLE x (id TEXT);");
    refused(&[core(vec![users_file()]), notes(vec![notes_file(), no_header])], &["notes", "0002_bad.sql", "ferrobase migration"]);
    let not_utf8 = MigrationFile::new("0002_bad.sql", vec![0xff, 0xfe]);
    refused(&[core(vec![users_file()]), notes(vec![notes_file(), not_utf8])], &["notes", "0002_bad.sql", "UTF-8"]);
}

#[test]
fn from_dir_ignores_other_files_and_names_a_bad_sql_file() {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::write(dir.path().join("0001_init.sql"), &notes_file().bytes).expect("write");
    std::fs::write(dir.path().join("README.md"), "notes").expect("write");
    std::fs::write(dir.path().join(".DS_Store"), [0u8, 1, 2]).expect("write");
    let loaded = PackageMigrations::from_dir(notes_package(), dir.path()).expect("load");
    assert_eq!(loaded.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["0001_init.sql"]);
    assert_eq!(loaded.files[0].bytes, notes_file().bytes);

    std::fs::write(dir.path().join("0002-typo.sql"), "SELECT 1;").expect("write");
    let error = PackageMigrations::from_dir(notes_package(), dir.path()).expect_err("bad name");
    assert!(matches!(error, RunError::BadName { .. }), "{error:?}");
    assert!(chain(&error).contains("0002-typo.sql") && chain(&error).contains("notes"), "{error}");

    let missing = PackageMigrations::from_dir(notes_package(), &dir.path().join("none")).expect("no directory");
    assert!(missing.files.is_empty());
}

/// Review focus 3: the second of two pending files fails. Core is pending too. Nothing persists.
fn nothing_persists(failing: &str, needles: &[&str]) {
    let mut conn = open();
    // A database with rows: core and notes 0001 applied, two users, one note.
    up(&mut conn, &[core(vec![users_file()]), notes(vec![notes_file()])]).expect("setup");
    conn.execute_batch(
        "INSERT INTO users (id) VALUES ('0616C696365000000000000000'), ('0626F620000000000000000000'); INSERT INTO notes_notes (id, owner) VALUES ('06E31000000000000000000000', '0616C696365000000000000000');",
    )
    .expect("rows");
    let before = content(&conn);
    let core_second = file("0002_tags.sql", "CREATE TABLE tags (id TEXT PRIMARY KEY) STRICT; INSERT INTO tags VALUES ('t');", None);
    let first = file("0002_title.sql", "ALTER TABLE notes_notes ADD COLUMN title TEXT; UPDATE notes_notes SET title = 'x';", None);
    let second = file("0003_bad.sql", failing, None);
    let error = up(&mut conn, &[core(vec![users_file(), core_second]), notes(vec![notes_file(), first, second])]).expect_err("fails");
    let text = chain(&error);
    for needle in needles {
        assert!(text.contains(needle), "missing {needle:?} in: {text}");
    }
    assert_eq!(content(&conn), before, "{text}");
    assert_eq!(ledger(&conn).len(), 2);
    assert_eq!(foreign_keys(&conn), 1);
    assert!(conn.is_autocommit(), "no transaction is left open");
}

#[test]
fn a_sql_error_in_the_second_file_leaves_the_database_as_it_was() {
    nothing_persists("INSERT INTO no_such_table VALUES (1);", &["notes", "0003_bad.sql", "no_such_table"]);
}

#[test]
fn a_foreign_key_violation_found_before_the_commit_leaves_the_database_as_it_was() {
    nothing_persists(
        "INSERT INTO notes_notes (id, owner) VALUES ('06E32000000000000000000000', '06E6F626F64790000000000000');",
        &["foreign_key_check", "notes_notes", "users"],
    );
}

#[test]
fn a_unique_conflict_leaves_the_database_as_it_was() {
    nothing_persists(
        "INSERT INTO notes_notes (id, owner) VALUES ('06E31000000000000000000000', '0616C696365000000000000000');",
        &["notes", "0003_bad.sql", "UNIQUE constraint failed"],
    );
}

#[test]
fn up_refuses_to_run_inside_an_open_transaction() {
    let mut conn = open();
    conn.execute_batch("BEGIN").expect("begin");
    let error = up(&mut conn, &[core(vec![users_file()])]).expect_err("open transaction");
    assert!(matches!(error, RunError::TransactionOpen), "{error:?}");
    conn.execute_batch("ROLLBACK").expect("rollback");
    assert!(ledger(&conn).is_empty());
}

// ---- The foreign-key procedure ----

/// A connection with the SQL function `spy(x)`, which records `x` and returns it.
fn spied() -> (Connection, Arc<Mutex<Vec<i64>>>) {
    let conn = open();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    conn.create_scalar_function("spy", 1, FunctionFlags::SQLITE_UTF8, move |ctx| {
        let value: i64 = ctx.get(0)?;
        sink.lock().expect("lock").push(value);
        Ok(value)
    })
    .expect("function");
    conn.execute_batch("CREATE TABLE p (id TEXT PRIMARY KEY); CREATE TABLE c (id TEXT PRIMARY KEY, p TEXT REFERENCES p (id));")
        .expect("tables");
    (conn, seen)
}

const SPY: &str = "SELECT spy((SELECT foreign_keys FROM pragma_foreign_keys));";

#[test]
fn foreign_keys_are_off_during_the_transaction_and_on_after_it_on_success_and_on_each_failure() {
    let cases: [(&str, &[&str], bool); 4] = [
        ("success", &[SPY, "INSERT INTO p VALUES ('06100000000000000000000000');"], true),
        ("a sql error", &[SPY, "INSERT INTO nowhere VALUES (1);"], false),
        ("a foreign key violation", &[SPY, "INSERT INTO c VALUES ('06331000000000000000000000', '06D697373696E6700000000000');"], false),
        ("a constraint error", &[SPY, "INSERT INTO p VALUES ('07800000000000000000000000'), ('07800000000000000000000000');"], false),
    ];
    for (case, statements, ok) in cases {
        let (conn, seen) = spied();
        let statements: Vec<String> = statements.iter().map(ToString::to_string).collect();
        let result = run_statements(&conn, &statements);
        assert_eq!(result.is_ok(), ok, "{case}: {result:?}");
        assert_eq!(*seen.lock().expect("lock"), [0], "{case}: off during the transaction");
        assert_eq!(foreign_keys(&conn), 1, "{case}: on after it");
        assert!(conn.is_autocommit(), "{case}: the transaction ended");
    }
    // The same through `up`.
    let (mut conn, seen) = spied();
    up(&mut conn, &[notes(vec![file("0001_spy.sql", SPY, None)])]).expect("up");
    assert_eq!(*seen.lock().expect("lock"), [0]);
    assert_eq!(foreign_keys(&conn), 1);
}

/// Twelve rows of `c` (the test ids of c1 to c12) whose parent `p` does not exist.
const TWELVE_ORPHANS: [&str; 12] = [
    "INSERT INTO c VALUES ('06331000000000000000000000', '06D697373696E6700000000000');",
    "INSERT INTO c VALUES ('06332000000000000000000000', '06D697373696E6700000000000');",
    "INSERT INTO c VALUES ('06333000000000000000000000', '06D697373696E6700000000000');",
    "INSERT INTO c VALUES ('06334000000000000000000000', '06D697373696E6700000000000');",
    "INSERT INTO c VALUES ('06335000000000000000000000', '06D697373696E6700000000000');",
    "INSERT INTO c VALUES ('06336000000000000000000000', '06D697373696E6700000000000');",
    "INSERT INTO c VALUES ('06337000000000000000000000', '06D697373696E6700000000000');",
    "INSERT INTO c VALUES ('06338000000000000000000000', '06D697373696E6700000000000');",
    "INSERT INTO c VALUES ('06339000000000000000000000', '06D697373696E6700000000000');",
    "INSERT INTO c VALUES ('06331300000000000000000000', '06D697373696E6700000000000');",
    "INSERT INTO c VALUES ('06331310000000000000000000', '06D697373696E6700000000000');",
    "INSERT INTO c VALUES ('06331320000000000000000000', '06D697373696E6700000000000');",
];

#[test]
fn a_foreign_key_violation_names_the_table_and_rowid_of_each_row_up_to_ten() {
    let (conn, _) = spied();
    let inserts: Vec<String> = TWELVE_ORPHANS.iter().map(ToString::to_string).collect();
    let error = run_statements(&conn, &inserts).expect_err("violations");
    let RunError::ForeignKeys { violations, total, files } = &error else { panic!("{error:?}") };
    assert_eq!(*total, 12);
    assert_eq!(violations.len(), 10);
    assert!(violations.iter().all(|v| v.table == "c" && v.parent == "p"), "{violations:?}");
    assert_eq!(violations[0].rowid, Some(1));
    assert!(files.is_empty(), "run_statements runs no file");
    let text = error.to_string();
    assert!(text.contains("c row 1") && text.contains("c row 10") && !text.contains("c row 11") && text.contains("2 more"), "{text}");
    let count: i64 = conn.query_row("SELECT count(*) FROM c", [], |r| r.get(0)).expect("count");
    assert_eq!(count, 0, "rolled back");
}

/// The data-loss scenario of spec section 12: a rebuild of a parent table whose children have
/// `ON DELETE CASCADE` and `ON DELETE SET NULL`. With foreign keys on, its `DROP TABLE` deletes or
/// nulls the children and the commit succeeds; the runner turns them off first.
#[test]
fn a_rebuild_of_a_referenced_table_keeps_every_child_row() {
    let mut conn = open();
    let setup = file(
        "0001_init.sql",
        "CREATE TABLE notes_parents (id TEXT PRIMARY KEY, name TEXT) STRICT;
CREATE TABLE notes_cascades (id TEXT PRIMARY KEY, parent TEXT NOT NULL REFERENCES notes_parents (id) ON DELETE CASCADE) STRICT;
CREATE TABLE notes_nulls (id TEXT PRIMARY KEY, parent TEXT REFERENCES notes_parents (id) ON DELETE SET NULL) STRICT;",
        None,
    );
    up(&mut conn, &[notes(vec![setup.clone()])]).expect("setup");
    conn.execute_batch("INSERT INTO notes_parents VALUES ('07031000000000000000000000', 'a'), ('07032000000000000000000000', 'b');
         INSERT INTO notes_cascades VALUES ('06331000000000000000000000', '07031000000000000000000000'), ('06332000000000000000000000', '07032000000000000000000000');
         INSERT INTO notes_nulls VALUES ('06E31000000000000000000000', '07031000000000000000000000'), ('06E32000000000000000000000', '07032000000000000000000000');")
        .expect("rows");
    let rebuild = file(
        "0002_rebuild.sql",
        "CREATE TABLE _new_notes_parents (id TEXT PRIMARY KEY, name TEXT NOT NULL DEFAULT '') STRICT;
INSERT INTO _new_notes_parents (id, name) SELECT id, coalesce(name, '') FROM notes_parents;
DROP TABLE notes_parents;
ALTER TABLE _new_notes_parents RENAME TO notes_parents;",
        None,
    );
    up(&mut conn, &[notes(vec![setup, rebuild])]).expect("rebuild");
    let pairs = |sql: &str| -> Vec<(String, Option<String>)> {
        conn.prepare(sql)
            .expect("prepare")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    };
    let some = |id: &str, parent: &str| (test_id(id), Some(test_id(parent)));
    assert_eq!(pairs("SELECT id, parent FROM notes_cascades ORDER BY id"), [some("c1", "p1"), some("c2", "p2")], "CASCADE children");
    assert_eq!(pairs("SELECT id, parent FROM notes_nulls ORDER BY id"), [some("n1", "p1"), some("n2", "p2")], "SET NULL children");
    // The keys are enforced again, on the rebuilt table.
    conn.execute("DELETE FROM notes_parents WHERE id = ?1", [test_id("p1")]).expect("delete");
    assert_eq!(pairs("SELECT id, parent FROM notes_cascades ORDER BY id"), [some("c2", "p2")]);
    assert_eq!(pairs("SELECT id, parent FROM notes_nulls ORDER BY id"), [(test_id("n1"), None), some("n2", "p2")]);
}

// ---- down ----

fn three_files() -> Vec<MigrationFile> {
    vec![
        notes_file(),
        file("0002_title.sql", "ALTER TABLE notes_notes ADD COLUMN title TEXT;", Some("ALTER TABLE notes_notes DROP COLUMN title;")),
        file(
            "0003_tags.sql",
            "CREATE TABLE notes_tags (id TEXT PRIMARY KEY, note TEXT REFERENCES notes_notes (id) ON DELETE CASCADE) STRICT;",
            Some("DROP TABLE notes_tags;"),
        ),
    ]
}

#[test]
fn down_reverses_in_order_to_the_named_file_and_removes_the_ledger_rows() {
    let mut conn = open();
    up(&mut conn, &[core(vec![users_file()]), notes(three_files())]).expect("up");
    let reversed = down(&mut conn, &notes(three_files()), Some("0001_init.sql")).expect("down");
    assert_eq!(names(&reversed), ["notes/0003_tags.sql", "notes/0002_title.sql"]);
    let rows: Vec<String> = ledger(&conn).into_iter().map(|(p, n, _)| format!("{p}/{n}")).collect();
    assert_eq!(rows, ["ferrobase/0001_users.sql", "notes/0001_init.sql"]);
    let shape = read_shape(&conn).expect("shape");
    assert!(!shape.tables.contains_key("notes_tags"));
    assert!(shape.tables["notes_notes"].column("title").is_none());
    assert_eq!(foreign_keys(&conn), 1);
    // `up` applies them again.
    assert_eq!(up(&mut conn, &[core(vec![users_file()]), notes(three_files())]).expect("up").len(), 2);
    // The name without `.sql` names the file too.
    assert_eq!(down(&mut conn, &notes(three_files()), Some("0002_title")).expect("down").len(), 1);
}

#[test]
fn down_to_none_removes_every_table_of_the_package_and_keeps_core() {
    let mut conn = open();
    up(&mut conn, &[core(vec![users_file()]), notes(three_files())]).expect("up");
    conn.execute("INSERT INTO users (id) VALUES (?1)", [test_id("alice")]).expect("user");
    let reversed = down(&mut conn, &notes(three_files()), None).expect("down");
    assert_eq!(reversed.len(), 3);
    let shape = read_shape(&conn).expect("shape");
    assert_eq!(shape.tables.keys().collect::<Vec<_>>(), ["users"]);
    assert_eq!(ledger(&conn).len(), 1);
    let users: i64 = conn.query_row("SELECT count(*) FROM users", [], |r| r.get(0)).expect("count");
    assert_eq!(users, 1);
}

#[test]
fn down_stops_at_a_file_with_no_down_section_and_changes_nothing() {
    let mut files = three_files();
    files[1] = file("0002_title.sql", "ALTER TABLE notes_notes ADD COLUMN title TEXT;", None);
    let mut conn = open();
    up(&mut conn, &[core(vec![users_file()]), notes(files.clone())]).expect("up");
    let before = content(&conn);
    let error = down(&mut conn, &notes(files), None).expect_err("no down");
    assert!(matches!(error, RunError::NoDown { .. }), "{error:?}");
    assert!(chain(&error).contains("notes") && chain(&error).contains("0002_title.sql"), "{error}");
    assert_eq!(content(&conn), before, "0003 was not reversed either");
}

#[test]
fn a_failing_down_changes_nothing() {
    let mut files = three_files();
    files[1] = file("0002_title.sql", "ALTER TABLE notes_notes ADD COLUMN title TEXT;", Some("DROP TABLE no_such_table;"));
    let mut conn = open();
    up(&mut conn, &[core(vec![users_file()]), notes(files.clone())]).expect("up");
    let before = content(&conn);
    let error = down(&mut conn, &notes(files), None).expect_err("fails");
    assert!(chain(&error).contains("0002_title.sql") && chain(&error).contains("no_such_table"), "{error}");
    assert_eq!(content(&conn), before);
    assert_eq!(foreign_keys(&conn), 1);
}

#[test]
fn down_refuses_a_target_that_is_not_applied_and_a_changed_file() {
    let mut conn = open();
    up(&mut conn, &[core(vec![users_file()]), notes(three_files())]).expect("up");
    let error = down(&mut conn, &notes(three_files()), Some("0009_nope")).expect_err("unknown target");
    assert!(matches!(error, RunError::UnknownTarget { .. }), "{error:?}");
    let mut changed = three_files();
    changed[2] = file("0003_tags.sql", "SELECT 1;", Some("SELECT 1;"));
    let error = down(&mut conn, &notes(changed), None).expect_err("changed");
    assert!(matches!(error, RunError::ChangedChecksum { .. }), "{error:?}");
    assert_eq!(ledger(&conn).len(), 4);
}

// ---- status ----

#[test]
fn status_lists_the_applied_and_the_pending_files_and_changes_nothing() {
    let mut conn = open();
    let empty = status(&conn, &[core(vec![users_file()]), notes(three_files())]).expect("status");
    assert!(empty.iter().all(|s| s.applied.is_empty()), "{empty:?}");
    assert_eq!(empty[1].pending, ["0001_init.sql", "0002_title.sql", "0003_tags.sql"]);
    assert!(ledger(&conn).is_empty(), "status does not create the ledger");

    up(&mut conn, &[core(vec![users_file()]), notes(three_files()[..2].to_vec())]).expect("up");
    let mut changed = three_files();
    changed[1] = file("0002_title.sql", "SELECT 2;", None);
    let report = status(&conn, &[notes(changed), core(vec![users_file()])]).expect("status");
    assert_eq!(report[0].package, PackageName::builtin(), "core first");
    assert_eq!(report[0].applied.len(), 1);
    assert!(report[0].applied[0].checksum_ok);
    let notes_status = &report[1];
    assert_eq!(
        notes_status.applied.iter().map(|a| (a.name.as_str(), a.checksum_ok)).collect::<Vec<_>>(),
        [("0001_init.sql", true), ("0002_title.sql", false)]
    );
    assert!(notes_status.applied[0].applied_at > 0);
    assert_eq!(notes_status.pending, ["0003_tags.sql"]);
}

// ---- check_shape ----

const NO_RULES: &str = r#""rules":{"read":null,"create":null,"update":null,"delete":null}"#;

/// Core `users` and a package `notes` with a collection `notes` that has an owner relation.
fn sample_schema() -> Schema {
    let mut schema = Schema::from_compiled(
        &PackageName::builtin(),
        &format!(r#"{{"formatVersion":7,"collections":{{"users":{{"fields":{{}},"indexes":[],{NO_RULES}}}}}}}"#),
    )
    .expect("core");
    let notes_json = format!(
        r#"{{"formatVersion":7,"collections":{{"notes":{{"fields":{{"title":{{"type":"text","required":true}},"owner":{{"type":"relation","target":"users","onDelete":"cascade","required":true}}}},"indexes":[{{"fields":["owner"],"unique":false}}],{NO_RULES}}}}}}}"#
    );
    schema.merge(Schema::from_compiled(&notes_package(), &notes_json).expect("notes")).expect("merge");
    schema.validate().expect("valid");
    schema
}

/// The generated first migration of a package of `schema`, as a file.
fn generated(schema: &Schema, package: &PackageName) -> MigrationFile {
    let migration = generate(&Shape::default(), schema, package, &Decisions::default()).expect("generate").expect("a migration");
    MigrationFile::new("0001_init.sql", render(&migration))
}

// ---- maxBytes of a text field ----

/// Core `users` and a collection `notes/notes` whose `body` holds at most `max` bytes.
fn limited(max: u32) -> Schema {
    let mut schema = Schema::from_compiled(
        &PackageName::builtin(),
        &format!(r#"{{"formatVersion":7,"collections":{{"users":{{"fields":{{}},"indexes":[],{NO_RULES}}}}}}}"#),
    )
    .expect("core");
    let notes_json = format!(
        r#"{{"formatVersion":7,"collections":{{"notes":{{"fields":{{"body":{{"type":"text","required":false,"maxBytes":{max}}}}},"indexes":[],{NO_RULES}}}}}}}"#
    );
    schema.merge(Schema::from_compiled(&notes_package(), &notes_json).expect("notes")).expect("merge");
    schema
}

/// A database at `old` by its first migrations, with a note of `bytes` bytes; and the package's files with the
/// migration to `new`.
fn limit_change(old: u32, bytes: usize, new: u32) -> (Connection, Vec<MigrationFile>) {
    let old = limited(old);
    let first = generated(&old, &notes_package());
    let mut conn = open();
    up(&mut conn, &[core(vec![generated(&old, &PackageName::builtin())]), notes(vec![first.clone()])]).expect("setup");
    conn.execute("INSERT INTO notes_notes (id, body) VALUES ('06E31000000000000000000000', ?1)", ["x".repeat(bytes)]).expect("row");
    let change = generate(&read_shape(&conn).expect("shape"), &limited(new), &notes_package(), &Decisions::default())
        .expect("generate")
        .expect("a migration");
    (conn, vec![first, MigrationFile::new("0002_limit.sql", render(&change))])
}

#[test]
fn a_lower_max_bytes_with_a_longer_stored_text_fails_the_migration_and_keeps_the_rows() {
    let (mut conn, files) = limit_change(20, 15, 10);
    let before = content(&conn);
    let error = up(&mut conn, &[notes(files)]).expect_err("a row above the limit");
    assert!(chain(&error).contains("ck_notes_notes_body"), "{}", chain(&error));
    assert_eq!(content(&conn), before);
}

/// The same for a `json` field: its `CHECK` counts the bytes of the stored JSON text.
#[test]
fn a_lower_max_bytes_with_a_longer_stored_json_value_fails_the_migration_and_keeps_the_rows() {
    let json = |max: u32| {
        let mut schema = limited(max);
        let notes = schema.collections.iter_mut().find(|(name, _)| name.table() == "notes_notes").expect("notes").1;
        notes.fields.get_mut("body").expect("body").field_type = FieldType::Json;
        schema
    };
    let first = generated(&json(20), &notes_package());
    let mut conn = open();
    up(&mut conn, &[core(vec![generated(&json(20), &PackageName::builtin())]), notes(vec![first.clone()])]).expect("setup");
    conn.execute(r#"INSERT INTO notes_notes (id, body) VALUES ('06E31000000000000000000000', '"0123456789abc"')"#, []).expect("row");
    let change = generate(&read_shape(&conn).expect("shape"), &json(10), &notes_package(), &Decisions::default())
        .expect("generate")
        .expect("a migration");
    let before = content(&conn);
    let files = vec![first, MigrationFile::new("0002_limit.sql", render(&change))];
    let error = up(&mut conn, &[notes(files)]).expect_err("a row above the limit");
    assert!(chain(&error).contains("ck_notes_notes_body"), "{}", chain(&error));
    assert_eq!(content(&conn), before);
}

#[test]
fn a_down_to_a_lower_max_bytes_with_a_longer_stored_text_fails_and_keeps_the_rows() {
    let (mut conn, files) = limit_change(10, 10, 20);
    up(&mut conn, &[notes(files.clone())]).expect("up");
    conn.execute("UPDATE notes_notes SET body = ?1", ["x".repeat(15)]).expect("below the new limit");
    let before = content(&conn);
    let error = down(&mut conn, &notes(files), None).expect_err("a row above the old limit");
    assert!(chain(&error).contains("ck_notes_notes_body"), "{}", chain(&error));
    assert_eq!(content(&conn), before);
}

#[test]
fn check_shape_passes_after_up_of_generated_migrations_and_lists_the_differences_after_a_hand_change() {
    let schema = sample_schema();
    let mut conn = open();
    let files = [core(vec![generated(&schema, &PackageName::builtin())]), notes(vec![generated(&schema, &notes_package())])];
    up(&mut conn, &files).expect("up");
    check_shape(&conn, &schema, &[]).expect("the tables match");

    conn.execute_batch("ALTER TABLE notes_notes ADD COLUMN extra TEXT; ALTER TABLE users ADD COLUMN nick TEXT;").expect("alter");
    let error = check_shape(&conn, &schema, &[]).expect_err("differs");
    let ShapeCheckError::Mismatch(mismatch) = &error else { panic!("{error:?}") };
    // A column of `users` that the schema does not declare is no built-in column: the app's migrations own it.
    assert_eq!(mismatch.packages(), [&PackageName::app(), &notes_package()]);
    let text = error.to_string();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert!(lines[1].contains("notes_notes") && lines[1].contains("extra"), "{text}");
    assert!(lines[2].contains("users") && lines[2].contains("nick"), "{text}");
}

#[test]
fn a_table_of_a_package_that_is_not_installed_is_a_difference_that_says_so() {
    let schema = sample_schema();
    let mut conn = open();
    let files = [core(vec![generated(&schema, &PackageName::builtin())]), notes(vec![generated(&schema, &notes_package())])];
    up(&mut conn, &files).expect("up");
    conn.execute_batch("CREATE TABLE journal_entries (id TEXT PRIMARY KEY) STRICT; CREATE TABLE notes_stray (id TEXT) STRICT;")
        .expect("tables");
    let error = check_shape(&conn, &schema, &[]).expect_err("extra tables");
    let ShapeCheckError::Mismatch(mismatch) = &error else { panic!("{error:?}") };
    assert_eq!(mismatch.packages(), [&notes_package()], "a table of no installed package needs no generate hint");
    let text = error.to_string();
    let journal = text.lines().find(|l| l.contains("journal_entries")).expect("journal line");
    assert!(journal.ends_with("(no package `journal` is installed)"), "{journal}");
    let stray = text.lines().find(|l| l.contains("notes_stray")).expect("stray line");
    assert!(!stray.contains("installed"), "{stray}");
}

/// A data directory of part 1b has tables without `_seq` and its index: the check refuses it until a
/// migration adds them.
#[test]
fn check_shape_refuses_a_table_without_seq_or_its_index() {
    let schema = sample_schema();
    let mut conn = open();
    let files = [core(vec![generated(&schema, &PackageName::builtin())]), notes(vec![generated(&schema, &notes_package())])];
    up(&mut conn, &files).expect("up");
    conn.execute_batch(r#"DROP INDEX "ix_notes_notes:_seq";"#).expect("drop index");
    let text = check_shape(&conn, &schema, &[]).expect_err("no index").to_string();
    assert!(text.contains("ix_notes_notes:_seq") || text.contains("_seq"), "{text}");
    conn.execute_batch(r#"ALTER TABLE notes_notes DROP COLUMN "_seq";"#).expect("drop column");
    let error = check_shape(&conn, &schema, &[]).expect_err("no column");
    let ShapeCheckError::Mismatch(mismatch) = &error else { panic!("{error:?}") };
    assert_eq!(mismatch.packages(), [&notes_package()]);
    assert!(error.to_string().lines().any(|line| line.contains("notes_notes") && line.contains("_seq")), "{error}");
}

/// `sample_schema` with a `Words` search index on `notes.title`.
fn search_schema(analyzer: ferrobase_data::Analyzer) -> Schema {
    let mut schema = sample_schema();
    let notes = schema.collections.iter_mut().find(|(name, _)| name.table() == "notes_notes").expect("notes").1;
    notes.search = Some(ferrobase_data::SearchIndex { fields: vec!["title".into()], analyzer, prefix_index: true });
    schema
}

/// A database made by `up` of the generated first migrations of `search_schema(Words)`.
fn searched_database() -> (Connection, Schema) {
    let schema = search_schema(ferrobase_data::Analyzer::Words);
    let mut conn = open();
    let files = [core(vec![generated(&schema, &PackageName::builtin())]), notes(vec![generated(&schema, &notes_package())])];
    up(&mut conn, &files).expect("up");
    (conn, schema)
}

fn only_difference(conn: &Connection, schema: &Schema) -> ferrobase_migrate::Mismatch {
    let error = check_shape(conn, schema, &[]).expect_err("differs");
    let ShapeCheckError::Mismatch(mismatch) = error else { panic!("{error:?}") };
    let [only] = <[ferrobase_migrate::Mismatch; 1]>::try_from(mismatch.differences).unwrap_or_else(|d| panic!("{d:?}"));
    only
}

#[test]
fn the_start_up_check_passes_for_the_canonical_objects() {
    let (conn, schema) = searched_database();
    let shape = read_shape(&conn).expect("read");
    assert_eq!(shape.tables["notes_notes"].search.len(), 4, "the generated file made the index");
    check_shape(&conn, &schema, &[]).expect("the tables and the index match");
}

#[test]
fn the_start_up_check_refuses_a_missing_search_trigger() {
    let (conn, schema) = searched_database();
    conn.execute_batch(r#"DROP TRIGGER "_notes_notes:fts_ai";"#).expect("drop");
    let only = only_difference(&conn, &schema);
    assert_eq!(only.package, Some(notes_package()));
    assert!(
        matches!(&only.difference, ferrobase_migrate::Difference::SearchMissing { table, object } if table == "notes_notes" && object.name == "_notes_notes:fts_ai"),
        "{only:?}"
    );
}

#[test]
fn the_start_up_check_refuses_another_tokenizer() {
    let (conn, schema) = searched_database();
    let english =
        ferrobase_migrate::search_statements(&search_schema(ferrobase_data::Analyzer::English), "notes_notes").expect("statements");
    conn.execute_batch(r#"DROP TABLE "_notes_notes:fts";"#).expect("drop");
    conn.execute_batch(&english[0]).expect("another tokenizer");
    let only = only_difference(&conn, &schema);
    assert_eq!(only.package, Some(notes_package()));
    assert!(
        matches!(&only.difference, ferrobase_migrate::Difference::SearchChanged { table, name, .. } if table == "notes_notes" && name == "_notes_notes:fts"),
        "{only:?}"
    );
}

/// The core's private objects (part 1c, ruling R-g): the check skips exactly the listed names, and only on a core table.
#[test]
fn the_shape_check_skips_the_listed_objects() {
    const LISTED: &[&str] = &["users_guard"];
    let schema = sample_schema();
    let mut conn = open();
    let files = [core(vec![generated(&schema, &PackageName::builtin())]), notes(vec![generated(&schema, &notes_package())])];
    up(&mut conn, &files).expect("up");
    conn.execute_batch("CREATE TRIGGER users_guard BEFORE DELETE ON users BEGIN SELECT 1; END").expect("a core trigger");
    check_shape(&conn, &schema, LISTED).expect("the listed trigger is skipped");
    // The control: with no list it is a difference.
    let error = check_shape(&conn, &schema, &[]).expect_err("an extra trigger");
    assert!(error.to_string().contains("users_guard"), "{error}");
    // A trigger on `users` that is not in the list still fails with the list.
    conn.execute_batch("CREATE TRIGGER users_other BEFORE DELETE ON users BEGIN SELECT 1; END").expect("another trigger");
    let error = check_shape(&conn, &schema, LISTED).expect_err("not listed");
    assert!(error.to_string().contains("users_other") && !error.to_string().contains("users_guard"), "{error}");
    conn.execute_batch("DROP TRIGGER users_other").expect("drop");
    // A package cannot use the list: the same name on a table of a package is not skipped.
    conn.execute_batch("DROP TRIGGER users_guard; CREATE TRIGGER users_guard BEFORE DELETE ON notes_notes BEGIN SELECT 1; END")
        .expect("a package trigger");
    let error = check_shape(&conn, &schema, LISTED).expect_err("a package's trigger");
    assert!(error.to_string().contains("users_guard"), "{error}");
}

#[test]
fn check_shape_reports_a_missing_table() {
    let schema = sample_schema();
    let mut conn = open();
    up(&mut conn, &[core(vec![generated(&schema, &PackageName::builtin())])]).expect("up");
    let error = check_shape(&conn, &schema, &[]).expect_err("no notes table");
    assert!(error.to_string().contains("the database has no table notes_notes"), "{error}");
}

/// The check runs once after every file, so the error lists the files that ran in the transaction.
#[test]
fn a_foreign_key_violation_of_up_lists_the_pending_files_that_ran() {
    let mut conn = open();
    let bad = file(
        "0001_init.sql",
        "CREATE TABLE notes_notes (id TEXT PRIMARY KEY, owner TEXT NOT NULL REFERENCES users (id), _version INTEGER NOT NULL DEFAULT 1) STRICT; INSERT INTO notes_notes (id, owner) VALUES ('06E31000000000000000000000', '06E6F626F64790000000000000');",
        None,
    );
    let error = up(&mut conn, &[core(vec![users_file()]), notes(vec![bad])]).expect_err("violation");
    let RunError::ForeignKeys { files, .. } = &error else { panic!("{error:?}") };
    let names: Vec<(String, String)> = files.iter().map(|f| (f.package.to_string(), f.name.clone())).collect();
    assert_eq!(names, vec![(PackageName::builtin().to_string(), "0001_users.sql".into()), ("notes".into(), "0001_init.sql".into())]);
    let text = error.to_string();
    assert!(text.contains("0001_users.sql") && text.contains("notes/0001_init.sql"), "{text}");
}

/// A file that writes its own ledger row makes the runner's ledger insert fail: nothing of the
/// transaction stays, core's pending file included.
#[test]
fn a_file_that_writes_its_own_ledger_row_fails_up_and_changes_nothing() {
    let mut conn = open();
    let before = content(&conn);
    let sneaky = file(
        "0001_init.sql",
        "CREATE TABLE notes_notes (id TEXT PRIMARY KEY, _version INTEGER NOT NULL DEFAULT 1) STRICT; INSERT INTO _migrations (package, name, checksum, applied_at) VALUES ('notes', '0001_init.sql', 'x', 0);",
        None,
    );
    let error = up(&mut conn, &[core(vec![users_file()]), notes(vec![sneaky])]).expect_err("the ledger write is refused");
    // A package migration writes only the tables of its package: the guard refuses the ledger before the runner's insert.
    assert!(matches!(&error, RunError::Sql { source, .. } if source.to_string().contains("not authorized")), "{error:?}");
    assert_eq!(content(&conn), before);
    assert!(ledger(&conn).is_empty());
    assert_eq!(foreign_keys(&conn), 1);
}

/// The migration procedure turns foreign keys off and on again on the writer connection of the
/// database: afterwards the writer still enforces them, and a client delete still cascades.
#[test]
fn after_up_through_the_writer_foreign_keys_are_on_and_a_delete_cascades() {
    use ferrobase_data::{Database, Op, Options, Value};
    let schema_json = r#"{"formatVersion":7,"collections":{
        "parents":{"fields":{},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
        "kids":{"fields":{"parent":{"type":"relation","target":"parents","onDelete":"cascade","required":true}},"indexes":[],"rules":{"read":{},"create":{},"update":null,"delete":null}}}}"#;
    let schema = Schema::from_compiled(&notes_package(), schema_json).expect("schema");
    let mut sql = String::new();
    for name in schema.collections.keys() {
        for statement in ferrobase_migrate::create_statements(&schema, &name.table()).expect("ddl") {
            sql.push_str(&statement);
            sql.push_str(";\n");
        }
    }
    let dir = ferrobase_testlog::private_tempdir();
    let db = Database::open(dir.path(), schema, Options::default()).expect("open");
    let migrations = vec![notes(vec![file("0001_init.sql", &sql, None)])];
    db.with_writer(move |conn| up(conn, &migrations)).expect("writer").expect("up");
    assert_eq!(db.with_writer(|conn| foreign_keys(conn)).expect("writer"), 1);

    let user = ferrobase_data::test_user(test_id("alice"), "member");
    // Each value here is the name of an id: the row holds its test id.
    let row = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), Value::Text(test_id(v)))).collect();
    let parents = ferrobase_data::CollectionName::parse("notes/parents").expect("name");
    let kids = ferrobase_data::CollectionName::parse("notes/kids").expect("name");
    db.write(
        &user,
        vec![
            Op::Insert { collection: parents.clone(), row: row(&[("id", "p1")]) },
            Op::Insert { collection: kids.clone(), row: row(&[("id", "k1"), ("parent", "p1")]) },
        ],
    )
    .expect("insert");
    db.write(&user, vec![Op::Delete { collection: parents, id: test_id("p1").into() }]).expect("delete");
    assert!(db.query(&user, &kids, None).expect("query").rows.is_empty(), "the kid is deleted by the cascade");
}

/// A migration directory of the package `notes`: `0001_init.sql`, and `0002_title.sql` with the data step
/// `0002_title.data.ts`.
fn directory_with_a_data_step() -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::write(dir.path().join("0001_init.sql"), &notes_file().bytes).expect("write");
    let second =
        file("0002_title.sql", "ALTER TABLE notes_notes ADD COLUMN title TEXT;", Some("ALTER TABLE notes_notes DROP COLUMN title;"));
    std::fs::write(dir.path().join("0002_title.sql"), &second.bytes).expect("write");
    std::fs::write(dir.path().join("0002_title.data.ts"), "export default { up() {} }\n").expect("write");
    dir
}

/// D9: `up` has no runner of data steps, so it refuses a pending migration that has one, before anything runs: a path
/// with no pool never skips a step.
#[test]
fn up_without_a_runner_refuses_a_pending_data_step() {
    let dir = directory_with_a_data_step();
    let loaded = PackageMigrations::from_dir(notes_package(), dir.path()).expect("load");
    let mut conn = open();
    let error = up(&mut conn, &[core(vec![users_file()]), loaded]).expect_err("a pending data step is refused");
    assert!(format!("{error:?}").starts_with("NeedsDataStep"), "{error:?}");
    for needle in ["notes", "0002_title.data.ts"] {
        assert!(chain(&error).contains(needle), "missing {needle:?} in {error}");
    }
    assert!(ledger(&conn).is_empty(), "nothing ran, not even the files before the step");
}

/// A runner whose `up` and `down` run the SQL `sql` (`None`: nothing).
struct SqlStep(Option<&'static str>);

impl ferrobase_migrate::DataStep for SqlStep {
    fn run(&mut self, conn: &Connection, _: &PackageName, _: &str, _: ferrobase_migrate::Direction) -> Result<(), String> {
        self.0.map_or(Ok(()), |sql| conn.execute_batch(sql).map_err(|error| error.to_string()))
    }

    fn down_code(&self, _: &PackageName, _: &str) -> Option<String> {
        Some("export default {}".to_string())
    }
}

fn database_id(conn: &Connection) -> i64 {
    conn.query_row("SELECT value FROM _meta WHERE key = 'database_id'", [], |r| r.get(0)).expect("id")
}

/// A connection with the bookkeeping of a server database that the runner writes: the id, the number and the horizon in
/// `_meta`, and `_horizons` (a down raises the number and each horizon).
fn with_meta() -> Connection {
    let conn = open();
    conn.execute_batch(
        "CREATE TABLE _meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL) STRICT;
         INSERT INTO _meta VALUES ('database_id', 7), ('seq', 3), ('horizon', 0);
         CREATE TABLE _horizons (collection TEXT PRIMARY KEY, seq INTEGER NOT NULL) STRICT;",
    )
    .expect("meta");
    conn
}

fn meta(conn: &Connection, key: &str) -> i64 {
    conn.query_row("SELECT value FROM _meta WHERE key = ?1", [key], |r| r.get(0)).expect("meta")
}

fn data_step_packages() -> Vec<PackageMigrations> {
    let dir = directory_with_a_data_step();
    let loaded = PackageMigrations::from_dir(notes_package(), dir.path()).expect("load");
    vec![core(vec![users_file()]), loaded]
}

/// I3: the database id changes in the transaction of the migration, for `up` and for `down`; a failure at the commit
/// leaves the old id and no ledger row.
#[test]
fn a_data_step_changes_the_database_id_in_the_migration_transaction() {
    let packages = data_step_packages();
    let mut conn = with_meta();
    ferrobase_migrate::up_with(&mut conn, &packages, &mut SqlStep(None)).expect("up");
    let after_up = database_id(&conn);
    assert_ne!(after_up, 7, "a data step ran: the id changed");
    assert_eq!((meta(&conn, "seq"), meta(&conn, "horizon")), (3, 0), "an up moves neither the number nor the horizon");
    ferrobase_migrate::down_with(&mut conn, &packages[1], Some("0001_init.sql"), &mut SqlStep(None)).expect("down");
    assert_ne!(database_id(&conn), after_up, "the down of a data step changes the id too");
    assert_eq!((meta(&conn, "seq"), meta(&conn, "horizon")), (4, 4), "a down moves the number and the horizon");

    // The step leaves a row that breaks a foreign key: the commit check fails after the id was written, and the whole
    // transaction (ledger, rows and id) rolls back.
    let mut conn = with_meta();
    let broken = SqlStep(Some("INSERT INTO notes_notes (id, owner) VALUES ('n', 'nobody');"));
    let error = ferrobase_migrate::up_with(&mut conn, &packages, &mut { broken }).expect_err("the foreign key breaks");
    assert!(matches!(error, RunError::ForeignKeys { .. }), "{error:?}");
    assert_eq!(database_id(&conn), 7, "the id is as it was");
    assert!(ledger(&conn).is_empty(), "no migration is recorded");
}

/// A migration with no data step leaves the id alone.
#[test]
fn a_migration_with_no_data_step_keeps_the_database_id() {
    let mut conn = with_meta();
    up(&mut conn, &[core(vec![users_file()]), notes(vec![notes_file()])]).expect("up");
    assert_eq!(database_id(&conn), 7);
}

/// `from_dir` reads `NNNN_<name>.data.ts` beside its SQL file, and refuses one with no SQL file of the same stem.
#[test]
fn from_dir_reads_the_data_step_beside_its_sql_file_and_refuses_one_with_no_sql_file() {
    let dir = directory_with_a_data_step();
    let loaded = PackageMigrations::from_dir(notes_package(), dir.path()).expect("load");
    assert_eq!(loaded.files.len(), 2, "the data step is not a file of its own");
    assert_eq!(loaded.files[0].data, None);
    assert_eq!(loaded.files[1].data.as_deref(), Some(b"export default { up() {} }\n".as_slice()));

    std::fs::write(dir.path().join("0003_lonely.data.ts"), "export default { up() {} }\n").expect("write");
    let error = PackageMigrations::from_dir(notes_package(), dir.path()).expect_err("no sql file");
    assert!(matches!(error, RunError::BadName { .. }), "{error:?}");
    assert!(chain(&error).contains("0003_lonely.data.ts") && chain(&error).contains("notes"), "{error}");
}
