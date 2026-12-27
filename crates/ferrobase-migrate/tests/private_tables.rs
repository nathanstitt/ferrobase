//! The private tables of a Rust package in the migration runner (plan 4b, Task 2, ruling 10).
use std::collections::BTreeSet;

use ferrobase_data::{PackageName, Schema};
use ferrobase_migrate::{Decisions, MigrationFile, PackageMigrations, RunError, Shape, check_shape, generate, read_shape, render, up};
use rusqlite::Connection;

const HEADER: &str = "-- ferrobase migration, format 1\n";
const NO_RULES: &str = r#""rules":{"read":null,"create":null,"update":null,"delete":null}"#;

fn name(text: &str) -> PackageName {
    PackageName::parse(text).expect("package")
}

fn open() -> Connection {
    ferrobase_data::connection::open_in_memory().expect("open")
}

fn core() -> PackageMigrations {
    // The text of a migration file is the input of the runner under test: the SQL is static, and only the header and
    // the section markers are joined to it (the same below).
    PackageMigrations {
        package: PackageName::builtin(),
        files: vec![MigrationFile::new(
            "0001_users.sql",
            format!("{HEADER}-- up\nCREATE TABLE users (id TEXT PRIMARY KEY, _version INTEGER NOT NULL DEFAULT 1) STRICT;\n"),
        )],
        private_tables: None,
    }
}

fn tables(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|table| (*table).to_string()).collect()
}

/// A package with one file; `private_tables` is `None` for a JS package.
fn package(text: &str, private_tables: Option<BTreeSet<String>>, sql: &str) -> PackageMigrations {
    PackageMigrations {
        package: name(text),
        files: vec![MigrationFile::new("0001_init.sql", format!("{HEADER}-- up\n{sql}\n"))],
        private_tables,
    }
}

/// The ledger rows as (package, name).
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

const MAKE_STATE: &str = "CREATE TABLE demo_items (id TEXT PRIMARY KEY) STRICT;\n\
    CREATE TABLE _demo_state (id TEXT PRIMARY KEY) STRICT;\n\
    CREATE INDEX _demo_state_ix ON _demo_state (id);\n\
    CREATE TRIGGER _demo_state_t AFTER INSERT ON _demo_state BEGIN SELECT 1; END;";

/// The objects of `sqlite_schema` with a name that starts with `demo` or `_demo`, sorted.
fn demo_objects(conn: &Connection) -> Vec<String> {
    conn.prepare("SELECT name FROM sqlite_schema WHERE name LIKE 'demo%' OR name LIKE '\\_demo%' ESCAPE '\\' ORDER BY name")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// M1: a declared private table, its index and its trigger are made.
#[test]
fn a_declared_private_table_is_made() {
    let mut conn = open();
    up(&mut conn, &[core(), package("demo", Some(tables(&["_demo_state"])), MAKE_STATE)]).expect("up");
    let objects = demo_objects(&conn);
    for wanted in ["demo_items", "_demo_state", "_demo_state_ix", "_demo_state_t"] {
        assert!(objects.iter().any(|object| object == wanted), "{wanted} in {objects:?}");
    }
    assert!(ledger(&conn).contains(&("demo".to_string(), "0001_init.sql".to_string())), "{:?}", ledger(&conn));
}

/// M2: a private table that the package does not declare is refused, and the ledger stays empty.
#[test]
fn an_undeclared_private_table_is_refused() {
    let declared = || Some(tables(&["_demo_state"]));
    let refused = |sql: &str| {
        let mut conn = open();
        let error = up(&mut conn, &[core(), package("demo", declared(), sql)]).expect_err(sql);
        assert!(ledger(&conn).is_empty(), "{sql}");
        assert!(demo_objects(&conn).is_empty(), "{sql}");
        error
    };
    let error = refused("CREATE TABLE _demo_other (id TEXT PRIMARY KEY) STRICT;");
    assert!(
        matches!(&error, RunError::PrivateTableUndeclared { package, table, .. } if package.as_str() == "demo" && table == "_demo_other"),
        "{error:?}"
    );
    assert!(error.to_string().starts_with("migration_private_table"), "{error}");
    for (other, sql) in [
        ("_other_state", "CREATE TABLE _other_state (id TEXT PRIMARY KEY) STRICT;"),
        ("_secrets", "CREATE TABLE _secrets (id TEXT PRIMARY KEY) STRICT;"),
    ] {
        let error = refused(sql);
        assert!(matches!(&error, RunError::ObjectNotOwned { object, .. } if object == other), "{other}: {error:?}");
    }
}

/// M3: a JS package (no set) keeps `ObjectNotOwned`; a Rust package with an empty set gets the private-table code.
#[test]
fn a_js_package_has_no_private_table() {
    let make = "CREATE TABLE _notes_x (id TEXT PRIMARY KEY) STRICT;";
    let mut conn = open();
    let error = up(&mut conn, &[core(), package("notes", None, make)]).expect_err("js");
    assert!(matches!(&error, RunError::ObjectNotOwned { object, .. } if object == "_notes_x"), "{error:?}");
    assert!(!error.to_string().contains("private_tables"), "{error}");
    assert!(ledger(&conn).is_empty());

    let mut conn = open();
    let error = up(&mut conn, &[core(), package("notes", Some(BTreeSet::new()), make)]).expect_err("rust, empty set");
    assert!(matches!(&error, RunError::PrivateTableUndeclared { table, .. } if table == "_notes_x"), "{error:?}");
    assert!(ledger(&conn).is_empty());
}

fn demo_schema() -> Schema {
    let mut schema = Schema::from_compiled(
        &PackageName::builtin(),
        &format!(r#"{{"formatVersion":7,"collections":{{"users":{{"fields":{{}},"indexes":[],{NO_RULES}}}}}}}"#),
    )
    .expect("core");
    let demo = format!(
        r#"{{"formatVersion":7,"collections":{{"items":{{"fields":{{"title":{{"type":"text","required":true}}}},"indexes":[],{NO_RULES}}}}}}}"#
    );
    schema.merge(Schema::from_compiled(&name("demo"), &demo).expect("demo")).expect("merge");
    schema.validate().expect("valid");
    schema
}

/// M4: the shape check skips the triggers of the declared private tables, and only those.
#[test]
fn the_shape_check_skips_private_triggers() {
    let schema = demo_schema();
    let generated = |package: &PackageName| {
        let migration = generate(&Shape::default(), &schema, package, &Decisions::default()).expect("generate").expect("a migration");
        MigrationFile::new("0001_init.sql", render(&migration))
    };
    let mut demo =
        PackageMigrations { package: name("demo"), files: vec![generated(&name("demo"))], private_tables: Some(tables(&["_demo_state"])) };
    demo.files.push(MigrationFile::new(
        "0002_state.sql",
        format!(
            "{HEADER}-- up\nCREATE TABLE _demo_state (id TEXT PRIMARY KEY) STRICT;\nCREATE INDEX _demo_state_ix ON _demo_state (id);\nCREATE TRIGGER _demo_state_t AFTER INSERT ON _demo_state BEGIN SELECT 1; END;\n"
        ),
    ));
    let core = PackageMigrations { package: PackageName::builtin(), files: vec![generated(&PackageName::builtin())], private_tables: None };
    let mut conn = open();
    up(&mut conn, &[core, demo]).expect("up");
    assert!(read_shape(&conn).is_ok());

    check_shape(&conn, &schema, &[], &tables(&["_demo_state"])).expect("the private trigger is skipped");
    let error = check_shape(&conn, &schema, &[], &BTreeSet::new()).expect_err("an extra trigger");
    assert!(error.to_string().contains("_demo_state_t"), "{error}");
    // A set that names another table skips nothing here.
    let error = check_shape(&conn, &schema, &[], &tables(&["_demo_other"])).expect_err("another table");
    assert!(error.to_string().contains("_demo_state_t"), "{error}");
}
