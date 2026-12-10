//! Each connection that the data core opens reads a double-quoted name as a name only. SQLite's default reads
//! `"x"` as the text 'x' when no column `x` exists, so a migration that copies a missing column copied that
//! text and applied with no error. With `SQLITE_DBCONFIG_DQS_DML` and `SQLITE_DBCONFIG_DQS_DDL` off, the name
//! of a missing column is an error.
use std::fs;
use std::path::{Path, PathBuf};

use ferrobase_data::{Database, Options, Schema, connection};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};

/// The two settings, as the connection reads them: `true` means that double-quoted text is permitted.
fn quotes(conn: &Connection) -> (bool, bool) {
    let read = |config| conn.db_config(config).expect("the setting reads");
    (read(DbConfig::SQLITE_DBCONFIG_DQS_DML), read(DbConfig::SQLITE_DBCONFIG_DQS_DDL))
}

#[test]
fn sqlite_permits_double_quoted_text_by_default() {
    let plain = Connection::open_in_memory().expect("open");
    assert_eq!(quotes(&plain), (true, true), "the default of the bundled SQLite: else this file proves nothing");
}

#[test]
fn each_open_function_of_the_data_core_turns_double_quoted_text_off() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let file = dir.path().join("a.sqlite");
    assert_eq!(quotes(&connection::open(&file).expect("open")), (false, false));
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    assert_eq!(quotes(&connection::open_with_flags(&file, flags).expect("open read-only")), (false, false));
    assert_eq!(quotes(&connection::open_in_memory().expect("open in memory")), (false, false));
}

#[test]
fn the_writer_of_a_database_has_double_quoted_text_off() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let db = Database::open(dir.path(), Schema::default(), Options::default()).expect("open");
    assert_eq!(db.with_writer(|conn| quotes(conn)).expect("the writer runs the closure"), (false, false));
}

#[test]
fn a_double_quoted_missing_name_is_an_error_in_a_query_and_in_ddl() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let db = Database::open(dir.path(), Schema::default(), Options::default()).expect("open");
    let (query, ddl, copy) = db
        .with_writer(|conn| {
            conn.execute_batch(r#"CREATE TABLE "t" ("a" TEXT) STRICT; CREATE TABLE "u" ("a" TEXT, "b" TEXT) STRICT;"#)
                .expect("the tables are made");
            let query = conn.query_row(r#"SELECT "missing""#, [], |r| r.get::<_, String>(0)).map_err(|e| e.to_string());
            let ddl = conn.execute_batch(r#"CREATE INDEX "ix" ON "t" ("missing")"#).map_err(|e| e.to_string());
            // The form of a migration that rebuilds a table: it copies a column that the old table lacks.
            let copy = conn.execute_batch(r#"INSERT INTO "u" ("a", "b") SELECT "a", "b" FROM "t""#).map_err(|e| e.to_string());
            (query, ddl, copy)
        })
        .expect("the writer runs the closure");
    missing(&query, "missing");
    missing(&ddl, "missing");
    missing(&copy, "b");
}

/// The result is SQLite's error for the missing column `name`, in double quotes as the statement wrote it.
fn missing<T: std::fmt::Debug>(result: &Result<T, String>, name: &str) {
    let prefix = format!("no such column: \"{name}\"");
    assert!(matches!(result, Err(message) if message.starts_with(&prefix)), "{result:?} is not the error {prefix:?}");
}

fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("{} cannot be read: {e}", dir.display()));
    for entry in entries {
        let path = entry.unwrap_or_else(|e| panic!("an entry of {} cannot be read: {e}", dir.display())).path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

/// The open functions are the one place that opens a connection: no other source file of a crate calls
/// rusqlite's `Connection::open*`, so no connection of the product misses the settings.
#[test]
fn every_connection_of_the_product_is_opened_by_the_data_core() {
    const ONE_PLACE: &str = "crates/ferrobase-data/src/connection.rs";
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for krate in fs::read_dir(root.join("crates")).expect("the crates directory") {
        let src = krate.expect("an entry of crates").path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files);
        }
    }
    assert!(files.len() > 50, "the walk read {} files only", files.len());
    let one_place = root.join(ONE_PLACE).canonicalize().unwrap_or_else(|e| panic!("{ONE_PLACE}: {e}"));
    let text = fs::read_to_string(&one_place).expect("the file reads");
    assert!(text.contains("Connection::open"), "{ONE_PLACE} does not open a connection");
    for file in &files {
        if file.canonicalize().expect("the path resolves") == one_place {
            continue;
        }
        let text = fs::read_to_string(file).unwrap_or_else(|e| panic!("{} cannot be read: {e}", file.display()));
        for (number, line) in text.lines().enumerate() {
            assert!(!line.contains("Connection::open"), "{}:{} opens a connection: {line}", file.display(), number + 1);
        }
    }
}
