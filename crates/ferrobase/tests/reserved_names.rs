//! The reserved package names (plan 4a-1, Task 2, spec 6.1): each name of the core that a package could take is in
//! `RESERVED_PACKAGE_NAMES`. The first word of each `_` table of a data directory that `serve` opened and the first
//! segment of each core path below `/api/` are checked against it, so a new core table or path that has no entry in the
//! list fails here.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. The data directory is a `tempdir` with mode 0700; the
//! test waits on the ready line of the server.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use ferrobase::CORE_API_SEGMENTS;
use ferrobase_data::{NameError, PackageName, first_table_word};

/// The names of the `_` tables of the database of a data directory that `serve` has opened on the example app: the open
/// of the data core, auth, the files store, push, TLS and backup make their tables before the ready line.
fn core_tables() -> Vec<String> {
    let data = tempfile::tempdir().unwrap();
    std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let server = common::start_app(Path::new(common::EXAMPLE), data.path());
    let conn = ferrobase_data::connection::open_with_flags(data.path().join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap();
    let tables = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE '\\_%' ESCAPE '\\' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<Vec<String>, _>>()
        .unwrap();
    drop(server);
    // A package of the example app has `_` tables too (its search tables, `_<package>_<collection>:fts`): they are not
    // tables of the core, and the name of a package is not reserved.
    let packages: Vec<String> = std::fs::read_dir(Path::new(common::EXAMPLE).join("packages"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(!packages.is_empty());
    tables.into_iter().filter(|table| !packages.iter().any(|package| table.starts_with(&format!("_{package}_")))).collect()
}

/// R1: the first word of each core table is reserved.
#[test]
fn each_core_table_word_is_reserved() {
    let tables = core_tables();
    assert!(!tables.is_empty());
    for table in ["_jobs", "_kv"] {
        assert!(tables.iter().any(|name| name == table), "{table} is not in {tables:?}");
    }
    for table in &tables {
        let word = first_table_word(table).unwrap_or_else(|| panic!("{table} has no first word"));
        assert_eq!(PackageName::parse(word), Err(NameError::ReservedPackage(word.to_string())), "{table}");
    }
}

/// R2: the first segment of each core path below `/api/` is reserved.
#[test]
fn each_core_api_segment_is_reserved() {
    assert!(!CORE_API_SEGMENTS.is_empty());
    for segment in CORE_API_SEGMENTS {
        assert_eq!(PackageName::parse(segment), Err(NameError::ReservedPackage((*segment).to_string())), "{segment}");
    }
}
