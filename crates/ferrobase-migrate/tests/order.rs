//! The order of the packages of a run, and the refusal of a change to a table of another package (plan 4a-1, Task 8).
use std::collections::BTreeSet;

use ferrobase_data::{PackageName, table_owner};
use ferrobase_migrate::{DataStep, Direction, MigrationFile, PackageMigrations, RunError, down, down_in, read_shape, status, up, up_with};
use rusqlite::{
    Connection,
    hooks::{AuthContext, Authorization},
};

/// The text of a migration file is the input of the runner under test. Each test gives its SQL as a static text, and
/// only the header and the section markers are joined to it (here and in the files below).
const HEADER: &str = "-- ferrobase migration, format 1\n";

fn name(text: &str) -> PackageName {
    PackageName::parse(text).expect("package")
}

fn package(text: &str, files: Vec<(&str, &str)>) -> PackageMigrations {
    let files = files.into_iter().map(|(file, sql)| MigrationFile::new(file, format!("{HEADER}-- up\n{sql}\n"))).collect();
    PackageMigrations { package: name(text), files, private_tables: None }
}

fn core() -> PackageMigrations {
    PackageMigrations {
        package: PackageName::builtin(),
        files: vec![MigrationFile::new(
            "0001_users.sql",
            format!("{HEADER}-- up\nCREATE TABLE users (id TEXT PRIMARY KEY, _version INTEGER NOT NULL DEFAULT 1) STRICT;\n"),
        )],
        private_tables: None,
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
    assert_eq!(order, ["ferrobase", "zeta", "alpha"]);
    assert_eq!(ledger(&conn), pairs(&[("ferrobase", "0001_users.sql"), ("zeta", "0001_init.sql"), ("alpha", "0001_init.sql")]));

    // A caller that gives core last still gets core first.
    let mut conn = open();
    let applied = up(&mut conn, &[zeta(), alpha(), core()]).expect("up");
    let order: Vec<&str> = applied.iter().map(|item| item.package.as_str()).collect();
    assert_eq!(order, ["ferrobase", "zeta", "alpha"]);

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
    assert_eq!(names, ["ferrobase", "zeta", "alpha"]);
    let given = [alpha(), zeta(), core()];
    let names: Vec<String> = status(&conn, &given).expect("status").iter().map(|item| item.package.to_string()).collect();
    assert_eq!(names, ["ferrobase", "alpha", "zeta"]);
}

/// A package `core` and the built-in package are two packages with two ledger values.
#[test]
fn a_package_core_and_the_builtin_have_two_ledger_values() {
    let mut conn = open();
    let package_core = package("core", vec![("0001_init.sql", "CREATE TABLE core_things (id TEXT PRIMARY KEY) STRICT;")]);
    up(&mut conn, &[core(), package_core]).expect("up");
    let packages: BTreeSet<String> = ledger(&conn).into_iter().map(|(package, _)| package).collect();
    assert_eq!(packages, BTreeSet::from(["ferrobase".to_string(), "core".to_string()]));
    let tables: BTreeSet<String> = read_shape(&conn).expect("shape").tables.keys().cloned().collect();
    assert!(tables.contains("core_things"), "{tables:?}");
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
        pairs(&[("ferrobase", "0001_users.sql"), ("notes", "0001_init.sql"), ("crm", "0001_init.sql"), ("crm", "0002_x.sql")])
    );
}

/// The set of the run is every package given, also one that has nothing pending.
#[test]
fn a_package_with_no_pending_file_still_owns_its_tables() {
    let mut conn = open();
    up(&mut conn, &[core(), notes()]).expect("notes first");
    let error = up(&mut conn, &[core(), notes(), crm_with("ALTER TABLE notes_notes ADD COLUMN x TEXT;")]).expect_err("refused");
    assert_eq!(foreign_change(&error).3, "notes");
    assert_eq!(ledger(&conn), pairs(&[("ferrobase", "0001_users.sql"), ("notes", "0001_init.sql")]));
}

/// Core with a private table of a Rust package (`_notes_priv`): core may make a `_` table, a package migration may not.
fn core_with_private() -> PackageMigrations {
    let mut core = core();
    core.files.push(MigrationFile::new(
        "0002_priv.sql",
        format!(
            "{HEADER}-- up\nCREATE TABLE _notes_priv (id TEXT PRIMARY KEY) STRICT;\nCREATE TABLE _secret (id TEXT PRIMARY KEY) STRICT;\n"
        ),
    ));
    core
}

/// The error of `change` as the second file of `crm`, on a database with core, `notes` and `crm`'s first file.
fn refused_change(change: &str) -> RunError {
    let mut conn = open();
    let error = up(&mut conn, &[core_with_private(), notes(), crm_with(change)]).expect_err(change);
    assert!(ledger(&conn).is_empty(), "{change}");
    error
}

/// The core with the table of the audit log, as its migration `0008_audit.sql` makes it (the columns that the tests read).
fn core_with_audit() -> PackageMigrations {
    let mut core = core_with_private();
    core.files.push(MigrationFile::new(
        "0003_audit.sql",
        format!("{HEADER}-- up\nCREATE TABLE audit (id TEXT PRIMARY KEY, record TEXT, _version INTEGER NOT NULL DEFAULT 1) STRICT;\n"),
    ));
    core
}

/// Plan risk R7 of the audit log (design 4.4): a trigger that a package migration makes on its own table and whose SQL
/// names the table `audit` (bare, quoted, in any letter case, also only to read it) is refused at the migration, and
/// nothing of the run stays. The twin: the word in a string literal and in a longer name passes.
#[test]
fn a_package_trigger_that_names_audit_is_refused() {
    for change in [
        "CREATE TRIGGER crm_a AFTER INSERT ON crm_deals BEGIN DELETE FROM audit; END;",
        "CREATE TRIGGER crm_a AFTER UPDATE ON crm_deals BEGIN UPDATE \"AUDIT\" SET record = NEW.id; END;",
        "CREATE TRIGGER crm_a AFTER UPDATE ON crm_deals BEGIN SELECT count(*) FROM main.audit; END;",
        "CREATE TRIGGER crm_a AFTER DELETE ON crm_deals BEGIN INSERT INTO [audit] (id) VALUES (OLD.id); END;",
        "CREATE TRIGGER crm_a AFTER INSERT ON crm_deals BEGIN INSERT INTO `Audit` (id) SELECT NEW.id; END;",
    ] {
        let mut conn = open();
        let error = up(&mut conn, &[core_with_audit(), notes(), crm_with(change)]).expect_err(change);
        assert!(
            matches!(&error, RunError::AuditTrigger { package, trigger, .. } if package.as_str() == "crm" && trigger == "crm_a"),
            "{change}: {error:?}"
        );
        assert_eq!(error.code(), "audit_trigger");
        assert!(error.to_string().starts_with("migration_audit_trigger:"), "{error}");
        assert!(ledger(&conn).is_empty(), "{change}");
    }
    let mut conn = open();
    let twin =
        "CREATE TRIGGER crm_a AFTER INSERT ON crm_deals BEGIN UPDATE crm_deals SET title = 'audit audit_note' WHERE id = NEW.id; END;";
    up(&mut conn, &[core_with_audit(), notes(), crm_with(twin)]).expect("a literal passes");
}

/// Design 4.4: a package migration cannot alter or drop the table `audit` (a table of core), nor write its rows; nothing
/// of the run stays.
#[test]
fn a_package_migration_cannot_alter_drop_or_write_audit() {
    for change in
        ["ALTER TABLE audit ADD COLUMN crm_x TEXT;", "ALTER TABLE audit RENAME TO crm_audit;", "DROP TABLE audit;", "DELETE FROM audit;"]
    {
        let mut conn = open();
        let error = up(&mut conn, &[core_with_audit(), notes(), crm_with(change)]).expect_err(change);
        let refused = match &error {
            RunError::CoreTableChanged { table, .. } => table == "audit",
            RunError::Sql { source, .. } => source.to_string().contains("audit_read_only") || source.to_string().contains("not authorized"),
            _ => false,
        };
        assert!(refused, "{change}: {error:?}");
        assert!(ledger(&conn).is_empty(), "{change}");
    }
}

/// The names of a table are SQLite identifiers: case does not matter, and `main.` names the same table.
#[test]
fn the_owner_checks_ignore_case_and_the_schema_prefix() {
    let changes = [
        "CREATE TRIGGER crm_t AFTER INSERT ON NOTES_NOTES BEGIN SELECT 1; END;",
        "CREATE TRIGGER crm_t AFTER INSERT ON main.Notes_Notes BEGIN SELECT 1; END;",
        "CREATE INDEX main.crm_x ON NOTES_NOTES (title);",
        "ALTER TABLE Notes_Notes ADD COLUMN x TEXT;",
    ];
    for change in changes {
        let error = refused_change(change);
        assert_eq!(foreign_change(&error).3, "notes", "{change}: {error:?}");
    }
    let error = refused_change("CREATE TRIGGER crm_t AFTER INSERT ON USERS BEGIN SELECT 1; END;");
    assert!(matches!(&error, RunError::CoreTableChanged { table, .. } if table == "users"), "{error:?}");
    let packages: BTreeSet<PackageName> = [name("notes")].into_iter().collect();
    assert_eq!(table_owner("NOTES_x", &packages).map(PackageName::as_str), Some("notes"));
    assert_eq!(table_owner("_Notes_x", &packages).map(PackageName::as_str), Some("notes"));
}

/// A package migration may not make, change or drop a table whose name starts with `_`.
#[test]
fn a_package_migration_leaves_the_private_tables_alone() {
    for change in ["DROP TABLE _notes_priv;", "ALTER TABLE _notes_priv ADD COLUMN x TEXT;", "CREATE TABLE _notes_new (id TEXT) STRICT;"] {
        let error = refused_change(change);
        let (package, _, table, owner) = foreign_change(&error);
        assert_eq!((package, owner), ("crm", "notes"), "{change}");
        assert!(table.starts_with("_notes_"), "{change}: {table}");
    }
    for change in ["CREATE TABLE _users (id TEXT) STRICT;", "CREATE TABLE _crm_own (id TEXT) STRICT;"] {
        let error = refused_change(change);
        assert!(
            matches!(&error, RunError::ObjectNotOwned { package, object, .. } if package.as_str() == "crm" && object.starts_with('_')),
            "{change}: {error:?}"
        );
    }
}

/// Each object that a package migration makes has the package's own prefix, in the name and on the table.
#[test]
fn an_object_of_a_package_has_its_own_name() {
    let squats = [
        "CREATE TRIGGER notes_t AFTER INSERT ON crm_deals BEGIN SELECT 1; END;",
        "CREATE INDEX notes_ix ON crm_deals (title);",
        "CREATE VIEW NOTES_v AS SELECT 1 AS a;",
        "CREATE TABLE Notes_other (id TEXT) STRICT;",
    ];
    for change in squats {
        let error = refused_change(change);
        let (package, _, _, owner) = foreign_change(&error);
        assert_eq!((package, owner), ("crm", "notes"), "{change}");
    }
    for change in
        ["CREATE INDEX other_ix ON crm_deals (title);", "CREATE TABLE other_t (id TEXT) STRICT;", "CREATE VIEW v AS SELECT 1 AS a;"]
    {
        let error = refused_change(change);
        assert!(matches!(&error, RunError::ObjectNotOwned { package, .. } if package.as_str() == "crm"), "{change}: {error:?}");
    }
    // The twins: the package's own names, in any case, also the generator's `ix_<table>:<column>` form.
    for change in [
        "CREATE INDEX CRM_x ON crm_deals (title);",
        r#"CREATE INDEX "ix_crm_deals:title" ON crm_deals (title);"#,
        "CREATE VIEW crm_v AS SELECT 1 AS a;",
        "CREATE TRIGGER Crm_t AFTER INSERT ON crm_deals BEGIN SELECT 1; END;",
    ] {
        let mut conn = open();
        up(&mut conn, &[core_with_private(), notes(), crm_with(change)]).unwrap_or_else(|error| panic!("{change}: {error:?}"));
    }
}

/// A down section is checked as an up section is.
#[test]
fn a_down_section_changes_only_its_own_tables() {
    let crm = |down_sql: &str| PackageMigrations {
        package: name("crm"),
        files: vec![MigrationFile::new(
            "0001_init.sql",
            format!("{HEADER}-- up\nCREATE TABLE crm_deals (id TEXT PRIMARY KEY) STRICT;\n-- down\n{down_sql}\n"),
        )],
        private_tables: None,
    };
    let bad = crm("ALTER TABLE notes_notes ADD COLUMN x TEXT;\nDROP TABLE crm_deals;");
    let mut conn = open();
    up(&mut conn, &[core(), notes(), bad.clone()]).expect("up");
    let error = down(&mut conn, &bad, None).expect_err("refused");
    assert_eq!(foreign_change(&error), ("crm", "0001_init.sql", "notes_notes", "notes"));
    assert_eq!(ledger(&conn).len(), 3, "nothing was reversed");

    let good = crm("DROP TABLE crm_deals;");
    let mut conn = open();
    up(&mut conn, &[core(), notes(), good.clone()]).expect("up");
    down(&mut conn, &good, None).expect("own table");
    assert_eq!(ledger(&conn).len(), 2);
}

/// A down section is also held to the tables of core, when the caller gives core's files.
#[test]
fn a_down_section_does_not_change_a_core_table() {
    let crm = |down_sql: &str| PackageMigrations {
        package: name("crm"),
        files: vec![MigrationFile::new(
            "0001_init.sql",
            format!("{HEADER}-- up\nCREATE TABLE crm_deals (id TEXT PRIMARY KEY) STRICT;\n-- down\n{down_sql}\n"),
        )],
        private_tables: None,
    };
    let bad = crm("ALTER TABLE users ADD COLUMN x TEXT;\nDROP TABLE crm_deals;");
    let mut conn = open();
    up(&mut conn, &[core(), bad.clone()]).expect("up");
    let error = down_in(&mut conn, &bad, None, None, &core()).expect_err("refused");
    assert!(
        matches!(&error, RunError::CoreTableChanged { package, table, .. } if package.as_str() == "crm" && table == "users"),
        "{error:?}"
    );
    assert_eq!(ledger(&conn).len(), 2, "nothing was reversed");

    // The twin: a down section of the package's own table passes with core given.
    let good = crm("DROP TABLE crm_deals;");
    let mut conn = open();
    up(&mut conn, &[core(), good.clone()]).expect("up");
    down_in(&mut conn, &good, None, None, &core()).expect("own table");
    assert_eq!(ledger(&conn).len(), 1);
}

/// A step that swaps the authorizer of the connection would drop the guard of the migration: the step is refused.
struct Swap {
    sql: Option<&'static str>,
    swap: bool,
}

impl DataStep for Swap {
    fn run(&mut self, conn: &Connection, _package: &PackageName, _migration: &str, _direction: Direction) -> Result<(), String> {
        if self.swap {
            conn.authorizer(Some(|_: AuthContext<'_>| Authorization::Allow));
        }
        match self.sql {
            Some(sql) => conn.execute_batch(sql).map_err(|error| error.to_string()),
            None => Ok(()),
        }
    }

    /// The step has only an `up`: the ledger then asks for no stored module.
    fn has_down(&self, _package: &PackageName, _migration: &str) -> bool {
        false
    }
}

fn crm_with_step() -> PackageMigrations {
    let mut crm = package("crm", vec![("0001_init.sql", "CREATE TABLE crm_deals (id TEXT PRIMARY KEY) STRICT;")]);
    crm.files[0] = crm.files[0].clone().with_data("export default {}");
    crm
}

#[test]
fn a_data_step_cannot_drop_the_write_guard() {
    let seeded = || {
        let mut conn = open();
        up(&mut conn, &[core(), notes()]).expect("notes");
        conn.execute("INSERT INTO notes_notes (id, title) VALUES ('a', 'x')", []).expect("row");
        conn
    };
    let titles = |conn: &Connection| -> Vec<String> {
        conn.prepare("SELECT title FROM notes_notes")
            .expect("prepare")
            .query_map([], |r| r.get(0))
            .expect("query")
            .map(|r| r.expect("row"))
            .collect()
    };
    // The step swaps the authorizer and then writes the table of `notes`: the run fails, and nothing changes.
    let mut conn = seeded();
    let mut step = Swap { sql: Some("UPDATE notes_notes SET title = 'changed'"), swap: true };
    let error = up_with(&mut conn, &[core(), notes(), crm_with_step()], &mut step).expect_err("refused");
    assert!(matches!(&error, RunError::DataStep { message, .. } if message.contains("authorizer")), "{error:?}");
    assert_eq!(titles(&conn), ["x"]);
    assert_eq!(ledger(&conn).len(), 2, "crm was not applied");
    // A step that swaps and writes nothing is refused too.
    let mut conn = seeded();
    let mut step = Swap { sql: None, swap: true };
    let error = up_with(&mut conn, &[core(), notes(), crm_with_step()], &mut step).expect_err("refused");
    assert!(matches!(&error, RunError::DataStep { message, .. } if message.contains("authorizer")), "{error:?}");
    // The twins: no swap, the guard refuses the foreign write; and a step that writes its own table passes.
    let mut conn = seeded();
    let mut step = Swap { sql: Some("UPDATE notes_notes SET title = 'changed'"), swap: false };
    let error = up_with(&mut conn, &[core(), notes(), crm_with_step()], &mut step).expect_err("guarded");
    assert!(matches!(&error, RunError::DataStep { message, .. } if message.contains("not authorized")), "{error:?}");
    let mut conn = seeded();
    let mut step = Swap { sql: Some("INSERT INTO crm_deals (id) VALUES ('d')"), swap: false };
    up_with(&mut conn, &[core(), notes(), crm_with_step()], &mut step).expect("own table");
    assert_eq!(ledger(&conn).len(), 3);
    assert_eq!(titles(&conn), ["x"]);
}

/// A package migration makes no TEMP object: it would live as long as the connection, and fire on the rows of another
/// package or of core.
#[test]
fn a_package_migration_makes_no_temp_object() {
    for change in [
        "CREATE TEMP TRIGGER crm_t AFTER INSERT ON main.notes_notes BEGIN DELETE FROM notes_notes; END;",
        "CREATE TEMP TRIGGER crm_u AFTER INSERT ON main.users BEGIN UPDATE users SET id = id; END;",
        "CREATE TEMP TRIGGER notes_t AFTER INSERT ON main.crm_deals BEGIN SELECT 1; END;",
        "CREATE TEMPORARY VIEW crm_v AS SELECT 1 AS a;",
        "CREATE TEMP TABLE crm_tmp (id TEXT);",
    ] {
        let error = refused_change(change);
        assert!(
            matches!(&error, RunError::TempObject { package, file, .. } if package.as_str() == "crm" && file == "0002_x.sql"),
            "{change}: {error:?}"
        );
        assert!(error.to_string().starts_with("migration_temp_object:"), "{error}");
    }
    // The twin: a temp table that the file drops again leaves nothing, and passes.
    let mut conn = open();
    up(&mut conn, &[core_with_private(), notes(), crm_with("CREATE TEMP TABLE crm_tmp (id TEXT);\nDROP TABLE crm_tmp;")])
        .expect("no survivor");
}

/// A package migration may not write the rows of a table that it does not own (core tables and its own are fine).
#[test]
fn a_package_migration_does_not_write_the_rows_of_another_package() {
    for change in [
        "INSERT INTO notes_notes (id) VALUES ('a');",
        "UPDATE notes_notes SET title = 'x';",
        "DELETE FROM notes_notes;",
        "INSERT INTO _notes_priv (id) VALUES ('a');",
        // Every table of core is refused, the `_` tables and the ledger too.
        "INSERT INTO _secret (id) VALUES ('a');",
        "DELETE FROM _migrations WHERE package = 'ferrobase';",
        "UPDATE _migrations SET checksum = 'x';",
        "INSERT INTO users (id) VALUES ('u');",
    ] {
        let error = refused_change(change);
        let RunError::Sql { package, file, source } = &error else { panic!("{change}: {error:?}") };
        assert_eq!((package.as_str(), file.as_str()), ("crm", "0002_x.sql"), "{change}");
        assert!(source.to_string().contains("not authorized"), "{change}: {source}");
    }
    for change in ["INSERT INTO crm_deals (id) VALUES ('a');", "UPDATE crm_deals SET id = id;", "DELETE FROM crm_deals;"] {
        let mut conn = open();
        up(&mut conn, &[core_with_private(), notes(), crm_with(change)]).unwrap_or_else(|error| panic!("{change}: {error:?}"));
        // The ledger rows are written after the file, with no authorizer in the way.
        assert_eq!(ledger(&conn).len(), 5, "{change}");
    }
}

/// The pragmas of the writer connection that a package file must not change.
fn flags(conn: &Connection) -> Vec<i64> {
    [
        ("writable_schema", "PRAGMA writable_schema"),
        ("trusted_schema", "PRAGMA trusted_schema"),
        ("recursive_triggers", "PRAGMA recursive_triggers"),
        ("query_only", "PRAGMA query_only"),
        ("foreign_keys", "PRAGMA foreign_keys"),
    ]
    .iter()
    .map(|(flag, pragma)| conn.query_row(pragma, [], |r| r.get(0)).expect(flag))
    .collect()
}

/// A package file sets no pragma, also behind `EXPLAIN` (a flag pragma takes effect while the statement is prepared). The
/// authorizer refuses the pragma action, so no way to write it past a check of the first word is left.
#[test]
fn a_package_file_sets_no_pragma() {
    let baseline = {
        let mut conn = open();
        up(&mut conn, &[core_with_private(), notes(), crm_with("SELECT * FROM no_such_table;")]).expect_err("fails");
        flags(&conn)
    };
    for change in [
        "EXPLAIN PRAGMA writable_schema = 1;",
        "EXPLAIN PRAGMA trusted_schema = 1;",
        "EXPLAIN PRAGMA recursive_triggers = 0;",
        "EXPLAIN PRAGMA query_only = 1;",
        "EXPLAIN QUERY PLAN PRAGMA query_only = 1;",
        "/* c */ EXPLAIN PRAGMA writable_schema = 1;",
    ] {
        let mut conn = open();
        let error = up(&mut conn, &[core_with_private(), notes(), crm_with(change)]).expect_err(change);
        let text = format!("{error:?}");
        assert!(text.contains("not authorized") || text.contains("PRAGMA"), "{change}: {text}");
        assert_eq!(flags(&conn), baseline, "{change}: the flags of the writer connection are as they were");
        assert!(ledger(&conn).is_empty(), "{change}");
    }
}

/// A package file writes no `sqlite_` table; its own AUTOINCREMENT table still works (the engine writes `sqlite_sequence`).
#[test]
fn a_package_file_writes_no_sqlite_table() {
    let make = "CREATE TABLE crm_a (id INTEGER PRIMARY KEY AUTOINCREMENT, v TEXT);\nINSERT INTO crm_a (v) VALUES ('x');\n";
    for change in
        ["UPDATE sqlite_sequence SET seq = 9;", "DELETE FROM sqlite_sequence;", "INSERT INTO sqlite_sequence VALUES ('crm_a', 5);"]
    {
        let error = refused_change(&format!("{make}{change}"));
        let RunError::Sql { source, .. } = &error else { panic!("{change}: {error:?}") };
        assert!(source.to_string().contains("not authorized"), "{change}: {source}");
    }
    let mut conn = open();
    up(&mut conn, &[core_with_private(), notes(), crm_with(make)]).expect("own autoincrement table");
    assert_eq!(ledger(&conn).len(), 5);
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
