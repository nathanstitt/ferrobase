//! The order of the packages of a run, and the refusal of a change to a table of another package (plan 4a-1, Task 8).
use std::collections::BTreeSet;

use ferrobase_data::{PackageName, table_owner};
use ferrobase_migrate::{MigrationFile, PackageMigrations, RunError, read_shape, status, up};
use rusqlite::Connection;

const HEADER: &str = "-- ferrobase migration, format 1\n";

fn name(text: &str) -> PackageName {
    PackageName::parse(text).expect("package")
}

fn package(text: &str, files: Vec<(&str, &str)>) -> PackageMigrations {
    let files = files.into_iter().map(|(file, sql)| MigrationFile::new(file, format!("{HEADER}-- up\n{sql}\n"))).collect();
    PackageMigrations { package: name(text), files }
}

fn core() -> PackageMigrations {
    PackageMigrations {
        package: PackageName::core(),
        files: vec![MigrationFile::new(
            "0001_users.sql",
            format!("{HEADER}-- up\nCREATE TABLE users (id TEXT PRIMARY KEY, _version INTEGER NOT NULL DEFAULT 1) STRICT;\n"),
        )],
    }
}

fn zeta() -> PackageMigrations {
    package("zeta", vec![("0001_init.sql", "CREATE TABLE zeta_a (id TEXT PRIMARY KEY) STRICT;")])
}

/// `alpha` reads the table of `zeta` in its own file, so it fails when it runs before `zeta`: SQLite does not
/// check a `REFERENCES` target while the file runs (foreign keys are off during a migration).
fn alpha() -> PackageMigrations {
    package(
        "alpha",
        vec![(
            "0001_init.sql",
            "CREATE TABLE alpha_b (id TEXT PRIMARY KEY, z TEXT NOT NULL REFERENCES zeta_a (id)) STRICT;\n\
             INSERT INTO alpha_b (id, z) SELECT id, id FROM zeta_a;",
        )],
    )
}

fn open() -> Connection {
    ferrobase_data::connection::open_in_memory().expect("open")
}

/// The ledger rows in the order that they were written.
fn ledger(conn: &Connection) -> Vec<(String, String)> {
    let exists: bool =
        conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = '_migrations')", [], |r| r.get(0)).expect("exists");
    if !exists {
        return Vec::new();
    }
    conn.prepare("SELECT package, name FROM _migrations ORDER BY rowid")
        .expect("prepare")
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

fn pairs(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    rows.iter().map(|(package, file)| ((*package).to_string(), (*file).to_string())).collect()
}

/// G1: the runner keeps the order that the caller gives, after core.
#[test]
fn packages_run_in_the_given_order() {
    let mut conn = open();
    let applied = up(&mut conn, &[core(), zeta(), alpha()]).expect("up");
    let order: Vec<&str> = applied.iter().map(|item| item.package.as_str()).collect();
    assert_eq!(order, ["core", "zeta", "alpha"]);
    assert_eq!(ledger(&conn), pairs(&[("core", "0001_users.sql"), ("zeta", "0001_init.sql"), ("alpha", "0001_init.sql")]));

    // A caller that gives core last still gets core first.
    let mut conn = open();
    let applied = up(&mut conn, &[zeta(), alpha(), core()]).expect("up");
    let order: Vec<&str> = applied.iter().map(|item| item.package.as_str()).collect();
    assert_eq!(order, ["core", "zeta", "alpha"]);

    // The other order fails in the file of `alpha`, and nothing is applied.
    let mut conn = open();
    let error = up(&mut conn, &[core(), alpha(), zeta()]).expect_err("wrong order");
    let RunError::Sql { package, file, source } = &error else { panic!("{error:?}") };
    assert_eq!((package.as_str(), file.as_str()), ("alpha", "0001_init.sql"));
    assert!(source.to_string().contains("no such table: zeta_a"), "{source}");
    assert!(ledger(&conn).is_empty());
    assert!(read_shape(&conn).expect("shape").tables.is_empty());
}

#[test]
fn status_keeps_the_given_order() {
    let conn = open();
    let given = [core(), zeta(), alpha()];
    let names: Vec<String> = status(&conn, &given).expect("status").iter().map(|item| item.package.to_string()).collect();
    assert_eq!(names, ["core", "zeta", "alpha"]);
    let given = [alpha(), zeta(), core()];
    let names: Vec<String> = status(&conn, &given).expect("status").iter().map(|item| item.package.to_string()).collect();
    assert_eq!(names, ["core", "alpha", "zeta"]);
}

fn notes() -> PackageMigrations {
    package("notes", vec![("0001_init.sql", "CREATE TABLE notes_notes (id TEXT PRIMARY KEY, title TEXT) STRICT;")])
}

fn crm_with(second: &str) -> PackageMigrations {
    package("crm", vec![("0001_init.sql", "CREATE TABLE crm_deals (id TEXT PRIMARY KEY, title TEXT) STRICT;"), ("0002_x.sql", second)])
}

fn foreign_change(error: &RunError) -> (&str, &str, &str, &str) {
    let RunError::ForeignTableChanged { package, file, table, owner } = error else { panic!("{error:?}") };
    (package.as_str(), file.as_str(), table.as_str(), owner.as_str())
}

/// G2: a package changes only its own tables.
#[test]
fn a_change_of_a_foreign_table_is_refused() {
    let changes = [
        "CREATE INDEX crm_x ON notes_notes (title);",
        "ALTER TABLE notes_notes ADD COLUMN x TEXT;",
        "DROP TABLE notes_notes;",
        "CREATE TRIGGER crm_t AFTER INSERT ON notes_notes BEGIN SELECT 1; END;",
        "CREATE TABLE notes_other (id TEXT PRIMARY KEY) STRICT;",
    ];
    for change in changes {
        let mut conn = open();
        let error = up(&mut conn, &[core(), notes(), crm_with(change)]).expect_err("refused");
        let (package, file, table, owner) = foreign_change(&error);
        assert_eq!((package, file, owner), ("crm", "0002_x.sql", "notes"), "{change}");
        assert!(table.starts_with("notes_"), "{change}: {table}");
        assert!(ledger(&conn).is_empty(), "{change}");
        assert!(read_shape(&conn).expect("shape").tables.is_empty(), "{change}");
    }
    let mut conn = open();
    let error = up(&mut conn, &[core(), notes(), crm_with("CREATE INDEX crm_x ON notes_notes (title);")]).expect_err("refused");
    assert_eq!(foreign_change(&error), ("crm", "0002_x.sql", "notes_notes", "notes"));
    assert_eq!(
        error.to_string(),
        "migration_foreign_table: the migration packages/crm/migrations/0002_x.sql changes the table notes_notes of the package notes; a package changes only its own tables"
    );

    // The twin: the same index on a table of `crm` passes.
    let mut conn = open();
    up(&mut conn, &[core(), notes(), crm_with("CREATE INDEX crm_x ON crm_deals (title);")]).expect("own table");
    assert_eq!(
        ledger(&conn),
        pairs(&[("core", "0001_users.sql"), ("notes", "0001_init.sql"), ("crm", "0001_init.sql"), ("crm", "0002_x.sql")])
    );
}

/// The set of the run is every package given, also one that has nothing pending.
#[test]
fn a_package_with_no_pending_file_still_owns_its_tables() {
    let mut conn = open();
    up(&mut conn, &[core(), notes()]).expect("notes first");
    let error = up(&mut conn, &[core(), notes(), crm_with("ALTER TABLE notes_notes ADD COLUMN x TEXT;")]).expect_err("refused");
    assert_eq!(foreign_change(&error).3, "notes");
    assert_eq!(ledger(&conn), pairs(&[("core", "0001_users.sql"), ("notes", "0001_init.sql")]));
}

/// G3: the owner of a table comes from its name.
#[test]
fn table_owner_reads_the_name() {
    let packages: BTreeSet<PackageName> = [name("notes"), name("no")].into_iter().collect();
    let owner = |table: &str| table_owner(table, &packages).map(PackageName::as_str);
    assert_eq!(owner("notes_x"), Some("notes"));
    assert_eq!(owner("_notes_x"), Some("notes"));
    assert_eq!(owner("_notes_x:fts"), Some("notes"));
    assert_eq!(owner("no_x"), Some("no"));
    assert_eq!(owner("notesx_y"), None);
    assert_eq!(owner("users"), None);
    assert_eq!(owner("_files"), None);
    assert_eq!(owner("other_x"), None);
    assert_eq!(owner("notes"), None);
}
