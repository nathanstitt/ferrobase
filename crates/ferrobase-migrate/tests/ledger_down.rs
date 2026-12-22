//! The ledger keeps the down text of each applied file (and the stored module of its data step), so that a migration can
//! be reversed when its file is gone; a ledger of an older format stops the runner before it writes.
use ferrobase_data::PackageName;
use ferrobase_migrate::{
    DataStep, Direction, LedgerEntry, MigrationFile, PackageMigrations, RunError, down_in, down_section, file_checksum, ledger, parse,
    parse_down, status, up, up_with,
};
use rusqlite::Connection;

const HEADER: &str = "-- ferrobase migration, format 1\n";

fn demo() -> PackageName {
    PackageName::parse("demo").expect("package")
}

fn package(files: Vec<MigrationFile>) -> PackageMigrations {
    PackageMigrations { package: demo(), files, private_tables: None }
}

fn open() -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch("PRAGMA foreign_keys = ON").expect("on");
    conn
}

const INIT_UP: &str = "CREATE TABLE demo_notes (id TEXT PRIMARY KEY) STRICT;\n";
const INIT_DOWN: &str = "-- This step loses the data of: demo_notes\nDROP TABLE demo_notes;\n";

// The text of a migration file is the input of the runner under test: each SQL part is a static constant, and only the
// header and the section markers are joined to it (the same in the files below).
fn init_with_down() -> MigrationFile {
    MigrationFile::new("0001_init.sql", format!("{HEADER}-- up\n{INIT_UP}-- down\n{INIT_DOWN}"))
}

#[test]
fn an_applied_file_keeps_its_down_text() {
    let mut conn = open();
    let file = init_with_down();
    let sum = file_checksum(&file);
    up(&mut conn, &[package(vec![file])]).expect("up");
    let rows = ledger(&conn).expect("ledger");
    assert_eq!(rows.len(), 1, "one applied file: {rows:?}");
    let row = &rows[0];
    assert_eq!(row.package, "demo");
    assert_eq!(row.name, "0001_init.sql");
    assert_eq!(row.down.as_deref(), Some(INIT_DOWN));
    assert_eq!(row.down_step, None);
    assert!(!row.data_step);
    assert_eq!(row.checksum, sum, "the checksum is that of the file bytes, unchanged by the down column");
}

#[test]
fn a_file_with_no_down_section_stores_null() {
    let mut conn = open();
    let file = MigrationFile::new("0001_init.sql", format!("{HEADER}-- up\n{INIT_UP}"));
    up(&mut conn, &[package(vec![file])]).expect("up");
    let rows = ledger(&conn).expect("ledger");
    assert_eq!(rows.len(), 1, "one applied file: {rows:?}");
    assert_eq!(rows[0].down, None);
}

/// A runner of data steps with a fixed answer for `has_down` and `down_code`.
struct Fixture {
    has_down: bool,
    code: Option<&'static str>,
}

impl DataStep for Fixture {
    fn run(&mut self, _: &Connection, _: &PackageName, _: &str, _: Direction) -> Result<(), String> {
        Ok(())
    }

    fn has_down(&self, _: &PackageName, _: &str) -> bool {
        self.has_down
    }

    fn down_code(&self, _: &PackageName, _: &str) -> Option<String> {
        self.code.map(str::to_string)
    }
}

fn step_file() -> MigrationFile {
    MigrationFile::new("0001_init.sql", format!("{HEADER}-- up\n{INIT_UP}-- down\n{INIT_DOWN}")).with_data("export default {}")
}

fn applied_with(steps: &mut Fixture) -> Result<Vec<LedgerEntry>, RunError> {
    let mut conn = open();
    up_with(&mut conn, &[package(vec![step_file()])], steps)?;
    ledger(&conn)
}

#[test]
fn a_data_step_with_a_down_stores_its_module() {
    let rows = applied_with(&mut Fixture { has_down: true, code: Some("export default 1") }).expect("applied");
    assert_eq!(rows.len(), 1, "one applied file: {rows:?}");
    assert_eq!(rows[0].down_step.as_deref(), Some("export default 1"));
    assert!(rows[0].data_step);
}

#[test]
fn a_data_step_with_no_down_is_marked() {
    let rows = applied_with(&mut Fixture { has_down: false, code: None }).expect("applied");
    assert_eq!(rows.len(), 1, "one applied file: {rows:?}");
    assert_eq!(rows[0].down_step, None);
    assert!(rows[0].data_step);
}

#[test]
fn a_data_step_with_a_down_and_no_module_is_refused() {
    let error = applied_with(&mut Fixture { has_down: true, code: None }).expect_err("refused");
    assert!(matches!(error, RunError::DataStep { .. }), "{error:?}");
    assert!(error.to_string().contains("no stored module"), "{error}");
}

#[test]
fn an_old_ledger_stops_the_runner() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().expect("dir");
    let path = dir.path().join("old.sqlite");
    {
        let conn = ferrobase_data::connection::open(&path).expect("open");
        conn.execute_batch(
            "CREATE TABLE _migrations (package TEXT NOT NULL, name TEXT NOT NULL, checksum TEXT NOT NULL, applied_at INTEGER NOT NULL, PRIMARY KEY (package, name)) STRICT;",
        )
        .expect("old ledger");
    }
    let before = std::fs::read(&path).expect("bytes");
    let mut conn = ferrobase_data::connection::open(&path).expect("open");
    let error = up(&mut conn, &[package(vec![init_with_down()])]).expect_err("old ledger");
    assert_eq!(error.code(), "ledger_old_format", "{error}");
    let message = error.to_string();
    assert!(message.contains("delete the data directory"), "{message}");
    assert!(message.contains("older than"), "{message}");
    assert!(matches!(ledger(&conn), Err(RunError::LedgerOldFormat)));
    drop(conn);
    assert_eq!(std::fs::read(&path).expect("bytes"), before, "the database file is unchanged");
}

/// The text of the current ledger (`LEDGER` of run.rs, private there) and one row of the built-in package as an older
/// Ferrobase named it: `core`.
const OLD_BUILTIN_LEDGER: &str = "CREATE TABLE _migrations (package TEXT NOT NULL, name TEXT NOT NULL, checksum TEXT NOT NULL, applied_at INTEGER NOT NULL, down TEXT, down_step TEXT, data_step INTEGER NOT NULL CHECK (data_step IN (0, 1)), PRIMARY KEY (package, name)) STRICT;
INSERT INTO _migrations (package, name, checksum, applied_at, down, down_step, data_step) VALUES ('core', '0001_users.sql', 'x', 0, NULL, NULL, 0);";

/// A built-in package with one file, as the binary always gives it.
fn builtin() -> PackageMigrations {
    let file = MigrationFile::new("0001_users.sql", format!("{HEADER}-- up\nCREATE TABLE users (id TEXT PRIMARY KEY) STRICT;\n"));
    PackageMigrations { package: PackageName::builtin(), files: vec![file], private_tables: None }
}

/// A 0700 directory with a file database that holds the ledger of an older Ferrobase.
fn old_builtin_database() -> (tempfile::TempDir, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().expect("dir");
    let path = dir.path().join("old.sqlite");
    ferrobase_data::connection::open(&path).expect("open").execute_batch(OLD_BUILTIN_LEDGER).expect("old ledger");
    (dir, path)
}

fn assert_old_builtin(error: &RunError) {
    assert_eq!(error.code(), "ledger_old_builtin_name", "{error}");
    let message = error.to_string();
    assert!(message.contains("older Ferrobase"), "{message}");
    assert!(message.contains("fresh data directory"), "{message}");
}

/// A ledger with rows and none of the built-in package `ferrobase` was made by an older Ferrobase, whose built-in package
/// was named `core`: each entry of the runner that has the built-in set refuses it and writes nothing.
#[test]
fn an_old_builtin_ledger_stops_the_runner() {
    let (_dir, path) = old_builtin_database();
    let before = std::fs::read(&path).expect("bytes");
    let mut conn = ferrobase_data::connection::open(&path).expect("open");
    let set = [builtin(), package(vec![init_with_down()])];
    assert_old_builtin(&up(&mut conn, &set).expect_err("old ledger"));
    assert_old_builtin(&status(&conn, &set).expect_err("old ledger"));
    assert_old_builtin(&down_in(&mut conn, &package(vec![init_with_down()]), None, None, &builtin()).expect_err("old ledger"));
    drop(conn);
    assert_eq!(std::fs::read(&path).expect("bytes"), before, "the database file is unchanged");
}

/// The twin: with no built-in package in the run, the same ledger is read (only tests run so).
#[test]
fn a_package_ledger_with_no_builtin_run_is_read() {
    let (_dir, path) = old_builtin_database();
    let mut conn = ferrobase_data::connection::open(&path).expect("open");
    let applied = up(&mut conn, &[package(vec![init_with_down()])]).expect("not refused");
    assert_eq!(applied.len(), 1, "{applied:?}");
}

#[test]
fn a_database_with_no_ledger_has_no_rows() {
    let conn = open();
    assert_eq!(ledger(&conn).expect("ledger"), Vec::new());
}

#[test]
fn the_codes_are_in_one_place() {
    let irreversible = RunError::Irreversible { package: demo(), name: "0001_init.sql".into() };
    assert_eq!(irreversible.code(), "irreversible_migration");
    assert_eq!(RunError::TransactionOpen.code(), "transaction_open");
}

const LOSS_FILE: &str = "-- ferrobase migration, format 1\n-- up\nCREATE TABLE demo_notes (id TEXT PRIMARY KEY, body TEXT) STRICT;\n-- down\n-- This step loses the data of: demo_notes.body\nALTER TABLE demo_notes DROP COLUMN body;\n";

const FILE_STEP_FILE: &str = "-- ferrobase migration, format 1\n-- up\nCREATE TABLE demo_notes (id TEXT PRIMARY KEY) STRICT;\n-- down\n-- This step frees the files of: demo/notes.photo\nDROP TABLE demo_notes;\n";

const TRIGGER_FILE: &str = "-- ferrobase migration, format 1\n-- up\nCREATE TABLE demo_notes (id TEXT PRIMARY KEY) STRICT;\n-- down\nCREATE TRIGGER demo_notes_t AFTER INSERT ON demo_notes BEGIN SELECT 1; SELECT 2; END;\nDROP TABLE demo_notes;\n";

#[test]
fn the_down_section_parses_back() {
    for text in [LOSS_FILE, FILE_STEP_FILE, TRIGGER_FILE] {
        let whole = parse(text).expect("parse");
        let section = down_section(text).expect("section").expect("a down section");
        let (statements, files) = parse_down(&section).expect("parse_down");
        assert!(!statements.is_empty(), "the down has statements: {text}");
        assert_eq!(Some(statements), whole.down, "{text}");
        assert_eq!(files, whole.down_files, "{text}");
    }
    assert!(!parse(FILE_STEP_FILE).expect("parse").down_files.is_empty(), "the fixture has a file step");
}

/// A line number of an error counts the lines of the stored section, not the lines that `parse_down` adds before it.
#[test]
fn an_error_of_a_stored_section_names_the_line_of_the_section() {
    let section = "SELECT 1;\nSELECT 'no end;\n";
    let error = parse_down(section).expect_err("the string has no end");
    assert_eq!(error, ferrobase_migrate::FileError::Unterminated { line: 2, what: "string" }, "{error}");
}

#[test]
fn a_file_with_no_down_has_no_section() {
    let text = format!("{HEADER}-- up\n{INIT_UP}");
    assert_eq!(down_section(&text).expect("section"), None);
}
