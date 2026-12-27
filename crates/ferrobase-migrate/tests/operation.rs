//! One operation of the runner: downs from the ledger, the clean-up of an uninstall and the ups, in one transaction.
//!
//! Each refusal has a twin that sees the same work pass, and each refusal checks that the database is as it was.
use std::collections::BTreeSet;

use ferrobase_data::PackageName;
use ferrobase_migrate::{
    DataStep, Direction, FileError, LedgerDown, LedgerEntry, Loss, MigrationFile, OperationRun, OperationWork, PackageMigrations, RunError,
    SkipDataSteps, down_losses, downgrade_downs, files_with_no_down, ledger, leftover_objects, run_operation, up, up_with,
};
use rusqlite::Connection;

const HEADER: &str = "-- ferrobase migration, format 1\n";

fn name(text: &str) -> PackageName {
    PackageName::parse(text).expect("package")
}

fn package(text: &str, files: Vec<MigrationFile>) -> PackageMigrations {
    PackageMigrations { package: name(text), files, private_tables: None }
}

fn empty_core() -> PackageMigrations {
    PackageMigrations { package: PackageName::builtin(), files: Vec::new(), private_tables: None }
}

fn open() -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch("PRAGMA foreign_keys = ON").expect("on");
    conn
}

// The text of a migration file is the input of the runner under test: the SQL of each test is static, and only the
// header and the section markers are joined to it.
fn file(file_name: &str, up_sql: &str, down_sql: Option<&str>) -> MigrationFile {
    let down_part = down_sql.map_or_default(|sql| format!("-- down\n{sql}\n"));
    MigrationFile::new(file_name, format!("{HEADER}-- up\n{up_sql}\n{down_part}"))
}

fn demo_one() -> MigrationFile {
    file("0001_init.sql", "CREATE TABLE demo_notes (id TEXT PRIMARY KEY, body TEXT) STRICT;", Some("DROP TABLE demo_notes;"))
}

fn demo_two() -> MigrationFile {
    file("0002_pinned.sql", "ALTER TABLE demo_notes ADD COLUMN pinned INTEGER;", Some("ALTER TABLE demo_notes DROP COLUMN pinned;"))
}

fn demo_bad_three() -> MigrationFile {
    file("0003_bad.sql", "INSERT INTO demo_missing (id) VALUES ('a');", Some("DELETE FROM demo_notes;"))
}

fn demo_good_three() -> MigrationFile {
    file("0003_more.sql", "ALTER TABLE demo_notes ADD COLUMN extra_text TEXT;", Some("ALTER TABLE demo_notes DROP COLUMN extra_text;"))
}

fn extra_one() -> MigrationFile {
    file("0001_init.sql", "CREATE TABLE extra_things (id TEXT PRIMARY KEY) STRICT;", Some("DROP TABLE extra_things;"))
}

fn extra_two() -> MigrationFile {
    file("0002_flag.sql", "ALTER TABLE extra_things ADD COLUMN flag INTEGER;", Some("ALTER TABLE extra_things DROP COLUMN flag;"))
}

fn columns(conn: &Connection, table: &str) -> Vec<String> {
    conn.prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")
        .and_then(|mut statement| statement.query_map([table], |r| r.get(0))?.collect())
        .expect("columns")
}

fn applied_names(conn: &Connection, package_name: &str) -> Vec<String> {
    ledger(conn).expect("ledger").into_iter().filter(|row| row.package == package_name).map(|row| row.name).collect()
}

/// Everything that an operation can change: the ledger and the schema text of each object.
fn fingerprint(conn: &Connection) -> String {
    let objects: Vec<String> = conn
        .prepare("SELECT type || ' ' || name || ' ' || coalesce(sql, '') FROM sqlite_schema ORDER BY type, name")
        .and_then(|mut statement| statement.query_map([], |r| r.get(0))?.collect())
        .expect("schema");
    format!("{:?}\n{}", ledger(conn).expect("ledger"), objects.join("\n"))
}

fn down_of(package_name: &str, names: &[&str], sql_only: bool) -> LedgerDown {
    LedgerDown { package: name(package_name), names: names.iter().map(|n| (*n).to_string()).collect(), sql_only, private_tables: None }
}

fn operate(
    conn: &mut Connection,
    downs: Vec<LedgerDown>,
    uninstall: Vec<PackageName>,
    ups: &[PackageMigrations],
) -> Result<OperationRun, RunError> {
    let expected = ledger(conn).expect("ledger");
    operate_expecting(conn, downs, uninstall, ups, expected)
}

fn operate_expecting(
    conn: &mut Connection,
    downs: Vec<LedgerDown>,
    uninstall: Vec<PackageName>,
    ups: &[PackageMigrations],
    expected: Vec<LedgerEntry>,
) -> Result<OperationRun, RunError> {
    let work = OperationWork { downs, uninstall, ups, expected };
    run_operation(conn, &work, &mut SkipDataSteps, &empty_core(), &mut |_| Ok(()), &mut |_| Ok(()))
}

fn demo_applied() -> Connection {
    let mut conn = open();
    up(&mut conn, &[package("demo", vec![demo_one(), demo_two()])]).expect("up");
    conn
}

/// A ledger of an older Ferrobase (package rows, no row of the built-in `ferrobase`) and a built-in set with a file: the
/// operation is refused with `ledger_old_builtin_name`, and the rollback leaves the ledger and the schema as they were.
#[test]
fn an_old_ledger_is_refused_with_a_built_in_set_that_has_files() {
    let mut conn = demo_applied();
    let before = fingerprint(&conn);
    let builtin = PackageMigrations {
        package: PackageName::builtin(),
        files: vec![file("0001_init.sql", "CREATE TABLE builtin_marker (id TEXT PRIMARY KEY) STRICT;", Some("DROP TABLE builtin_marker;"))],
        private_tables: None,
    };
    let ups = [package("demo", vec![demo_one(), demo_two()]), package("extra", vec![extra_one()])];
    let work = OperationWork { downs: Vec::new(), uninstall: Vec::new(), ups: &ups, expected: ledger(&conn).expect("ledger") };
    let error = run_operation(&mut conn, &work, &mut SkipDataSteps, &builtin, &mut |_| Ok(()), &mut |_| Ok(())).expect_err("refused");
    assert_eq!(error.code(), "ledger_old_builtin_name", "{error}");
    assert_eq!(fingerprint(&conn), before, "the rollback left the ledger and the schema as they were");
}

#[test]
fn a_down_runs_from_the_ledger_with_the_file_gone() {
    let mut conn = demo_applied();
    assert_eq!(columns(&conn, "demo_notes"), ["id", "body", "pinned"]);
    // The older package has only 0001: the file of 0002 is gone, its down text is in the ledger.
    let older = [package("demo", vec![demo_one()])];
    let run = operate(&mut conn, vec![down_of("demo", &["0002_pinned"], false)], Vec::new(), &older).expect("operation");
    assert_eq!(run.downs.len(), 1, "{run:?}");
    assert_eq!(run.downs[0].name, "0002_pinned.sql");
    assert!(run.ups.is_empty(), "{run:?}");
    assert_eq!(columns(&conn, "demo_notes"), ["id", "body"]);
    assert_eq!(applied_names(&conn, "demo"), ["0001_init.sql"]);
}

#[test]
fn a_row_with_no_down_text_is_refused() {
    let mut conn = demo_applied();
    conn.execute("UPDATE _migrations SET down = NULL WHERE name = ?1", ["0002_pinned.sql"]).expect("null");
    let before = fingerprint(&conn);
    let older = [package("demo", vec![demo_one()])];
    let error = operate(&mut conn, vec![down_of("demo", &["0002_pinned"], false)], Vec::new(), &older).expect_err("no down");
    assert_eq!(error.code(), "no_down", "{error}");
    assert_eq!(columns(&conn, "demo_notes"), ["id", "body", "pinned"]);
    assert_eq!(fingerprint(&conn), before);
}

#[test]
fn an_irreversible_file_is_refused() {
    let mut conn = demo_applied();
    conn.execute("UPDATE _migrations SET data_step = 1, down_step = NULL WHERE name = ?1", ["0002_pinned.sql"]).expect("mark");
    let before = fingerprint(&conn);
    let older = [package("demo", vec![demo_one()])];
    let error = operate(&mut conn, vec![down_of("demo", &["0002_pinned"], false)], Vec::new(), &older).expect_err("irreversible");
    assert_eq!(error.code(), "irreversible_migration", "{error}");
    assert_eq!(fingerprint(&conn), before);
    // Twin: an operation that runs no data step does not need the stored step.
    let run = operate(&mut conn, vec![down_of("demo", &["0002_pinned"], true)], Vec::new(), &older).expect("sql only");
    assert_eq!(run.downs.len(), 1);
    assert_eq!(columns(&conn, "demo_notes"), ["id", "body"]);
}

fn demo_and_extra_applied() -> Connection {
    let mut conn = open();
    up(&mut conn, &[package("demo", vec![demo_one(), demo_two()]), package("extra", vec![extra_one(), extra_two()])]).expect("up");
    conn
}

#[test]
fn downs_run_before_ups_in_one_transaction() {
    let mut conn = demo_and_extra_applied();
    let before = fingerprint(&conn);
    let bad = [package("demo", vec![demo_one(), demo_two(), demo_bad_three()]), package("extra", vec![extra_one()])];
    let error = operate(&mut conn, vec![down_of("extra", &["0002_flag"], false)], Vec::new(), &bad).expect_err("bad up");
    assert_eq!(error.code(), "sql", "{error}");
    assert_eq!(columns(&conn, "extra_things"), ["id", "flag"], "the down of extra rolled back with the failed up");
    assert_eq!(fingerprint(&conn), before);
    // Twin: the same work with a good file 0003 runs both halves.
    let good = [package("demo", vec![demo_one(), demo_two(), demo_good_three()]), package("extra", vec![extra_one()])];
    let run = operate(&mut conn, vec![down_of("extra", &["0002_flag"], false)], Vec::new(), &good).expect("operation");
    assert_eq!(run.downs.len(), 1, "{run:?}");
    assert_eq!(run.ups.len(), 1, "{run:?}");
    assert_eq!(columns(&conn, "extra_things"), ["id"]);
    assert_eq!(applied_names(&conn, "demo"), ["0001_init.sql", "0002_pinned.sql", "0003_more.sql"]);
}

fn kv_rows(conn: &Connection) -> i64 {
    conn.query_row("SELECT count(*) FROM _kv WHERE package = 'extra'", [], |r| r.get(0)).expect("count")
}

#[test]
fn the_clean_up_runs_in_the_transaction() {
    let mut conn = demo_and_extra_applied();
    conn.execute_batch("CREATE TABLE _kv (package TEXT NOT NULL, key TEXT NOT NULL) STRICT; INSERT INTO _kv VALUES ('extra', 'k');")
        .expect("kv");
    let before = fingerprint(&conn);
    let ups = [package("demo", vec![demo_one(), demo_two(), demo_good_three()])];
    let expected = ledger(&conn).expect("ledger");
    let work = OperationWork { downs: Vec::new(), uninstall: Vec::new(), ups: &ups, expected: expected.clone() };
    let mut clean = |c: &Connection| c.execute("DELETE FROM _kv WHERE package = 'extra'", []).map(|_| ()).map_err(|e| e.to_string());
    let error = run_operation(&mut conn, &work, &mut SkipDataSteps, &empty_core(), &mut clean, &mut |_| Err("shape_mismatch".into()))
        .expect_err("also");
    assert!(matches!(&error, RunError::Also(text) if text == "shape_mismatch"), "{error:?}");
    assert_eq!(error.code(), "operation_also");
    assert_eq!(kv_rows(&conn), 1, "the clean-up rolled back");
    assert_eq!(fingerprint(&conn), before);
    // Twin: a clean-up that passes commits.
    run_operation(&mut conn, &work, &mut SkipDataSteps, &empty_core(), &mut clean, &mut |_| Ok(())).expect("operation");
    assert_eq!(kv_rows(&conn), 0);
    assert_eq!(applied_names(&conn, "demo").len(), 3);
}

fn three_applied() -> Vec<LedgerEntry> {
    let mut conn = open();
    let files = vec![
        file("0001_a.sql", "CREATE TABLE demo_a (id TEXT PRIMARY KEY) STRICT;", Some("DROP TABLE demo_a;")),
        file("0002_b.sql", "CREATE TABLE demo_b (id TEXT PRIMARY KEY) STRICT;", Some("DROP TABLE demo_b;")),
        file("0003_c.sql", "CREATE TABLE demo_c (id TEXT PRIMARY KEY) STRICT;", Some("DROP TABLE demo_c;")),
    ];
    up(&mut conn, &[package("demo", files)]).expect("up");
    ledger(&conn).expect("ledger")
}

#[test]
fn downgrade_downs_needs_a_prefix() {
    let applied = three_applied();
    let one = file("0001_a.sql", "CREATE TABLE demo_a (id TEXT PRIMARY KEY) STRICT;", Some("DROP TABLE demo_a;"));
    let two = file("0002_b.sql", "CREATE TABLE demo_b (id TEXT PRIMARY KEY) STRICT;", Some("DROP TABLE demo_b;"));
    let older = package("demo", vec![one.clone(), two.clone()]);
    assert_eq!(downgrade_downs(&applied, &older).expect("prefix"), ["0003_c.sql"]);
    // Twin: the same files give nothing to reverse, and a longer older set is no downgrade.
    let same = package(
        "demo",
        vec![one.clone(), two.clone(), file("0003_c.sql", "CREATE TABLE demo_c (id TEXT PRIMARY KEY) STRICT;", Some("DROP TABLE demo_c;"))],
    );
    assert_eq!(downgrade_downs(&applied, &same).expect("same"), Vec::<String>::new());

    let changed = file("0002_b.sql", "CREATE TABLE demo_b (id TEXT PRIMARY KEY, x TEXT) STRICT;", Some("DROP TABLE demo_b;"));
    let error = downgrade_downs(&applied, &package("demo", vec![one.clone(), changed])).expect_err("changed");
    assert!(matches!(&error, RunError::DowngradeDiverged { file, .. } if file == "0002_b.sql"), "{error:?}");
    assert_eq!(error.code(), "downgrade_diverged");

    let other = file("0004_d.sql", "CREATE TABLE demo_d (id TEXT PRIMARY KEY) STRICT;", Some("DROP TABLE demo_d;"));
    let error = downgrade_downs(&applied, &package("demo", vec![one, two, other])).expect_err("other file");
    assert!(matches!(&error, RunError::DowngradeDiverged { file, .. } if file == "0004_d.sql"), "{error:?}");
}

#[test]
fn down_losses_reads_lines_and_drops() {
    let section = "-- This step loses the data of: demo_notes.pinned\nDROP TABLE demo_old;\nINSERT INTO demo_notes (id) VALUES ('DROP TABLE nope');\nALTER TABLE demo_notes DROP COLUMN body;\n";
    let losses = down_losses(section).expect("losses");
    let loss = |table: &str, column: Option<&str>| Loss { table: table.into(), column: column.map(str::to_string) };
    assert_eq!(losses, [loss("demo_notes", Some("pinned")), loss("demo_old", None), loss("demo_notes", Some("body"))]);
    // A loss line with no column, and a drop with no `COLUMN` word.
    let plain = "-- This step loses the data of: demo_old, demo_notes.x\nALTER TABLE demo_notes DROP y;\n";
    assert_eq!(down_losses(plain).expect("plain"), [loss("demo_old", None), loss("demo_notes", Some("x")), loss("demo_notes", Some("y"))]);
    assert_eq!(down_losses("CREATE INDEX demo_i ON demo_notes (id);\n").expect("none"), Vec::<Loss>::new());
}

#[test]
fn a_stale_plan_is_refused() {
    let mut conn = demo_applied();
    let before = fingerprint(&conn);
    let mut expected = ledger(&conn).expect("ledger");
    expected.pop();
    let older = [package("demo", vec![demo_one()])];
    let error =
        operate_expecting(&mut conn, vec![down_of("demo", &["0002_pinned"], false)], Vec::new(), &older, expected).expect_err("stale");
    assert_eq!(error.code(), "plan_stale", "{error}");
    assert_eq!(fingerprint(&conn), before);
}

/// A runner whose stored down step writes a marker row.
struct Marker;

impl DataStep for Marker {
    fn run(&mut self, _: &Connection, _: &PackageName, _: &str, _: Direction) -> Result<(), String> {
        Ok(())
    }

    fn down_code(&self, _: &PackageName, _: &str) -> Option<String> {
        Some("export default function down() {}".to_string())
    }

    fn run_stored(&mut self, conn: &Connection, _: &PackageName, _: &str, _: &str) -> Result<(), String> {
        conn.execute("INSERT INTO extra_marks (m) VALUES ('down')", []).map(|_| ()).map_err(|e| e.to_string())
    }
}

fn extra_with_step() -> Vec<MigrationFile> {
    vec![
        file(
            "0001_init.sql",
            "CREATE TABLE extra_things (id TEXT PRIMARY KEY) STRICT;\nCREATE TABLE extra_marks (m TEXT NOT NULL) STRICT;",
            Some("DROP TABLE extra_marks;\nDROP TABLE extra_things;"),
        ),
        file("0002_flag.sql", "ALTER TABLE extra_things ADD COLUMN flag INTEGER;", Some("ALTER TABLE extra_things DROP COLUMN flag;"))
            .with_data("export function up() {}"),
    ]
}

fn marks(conn: &Connection) -> i64 {
    conn.query_row("SELECT count(*) FROM extra_marks", [], |r| r.get(0)).expect("count")
}

#[test]
fn a_sql_only_down_runs_no_data_step() {
    for (sql_only, expected_marks) in [(true, 0), (false, 1)] {
        let mut conn = open();
        let files = [package("extra", extra_with_step())];
        up_with(&mut conn, &files, &mut Marker).expect("up");
        assert_eq!(ledger(&conn).expect("ledger").iter().filter(|row| row.data_step && row.down_step.is_some()).count(), 1);
        let older = [package("extra", vec![extra_with_step().remove(0)])];
        let work = OperationWork {
            downs: vec![down_of("extra", &["0002_flag"], sql_only)],
            uninstall: Vec::new(),
            ups: &older,
            expected: ledger(&conn).expect("ledger"),
        };
        run_operation(&mut conn, &work, &mut Marker, &empty_core(), &mut |_| Ok(()), &mut |_| Ok(())).expect("operation");
        assert_eq!(columns(&conn, "extra_things"), ["id"], "the SQL down ran (sql_only {sql_only})");
        assert_eq!(marks(&conn), expected_marks, "sql_only {sql_only}");
    }
}

const EXTRA_ONE_UP: &str = "CREATE TABLE extra_items (id TEXT PRIMARY KEY, name TEXT NOT NULL, _doc INTEGER NOT NULL UNIQUE) STRICT;\n\
CREATE TABLE extra_log (n TEXT NOT NULL) STRICT;\n\
CREATE TRIGGER extra_items_log AFTER INSERT ON extra_items BEGIN INSERT INTO extra_log (n) VALUES (new.id); END;\n\
CREATE VIRTUAL TABLE \"_extra_items:fts\" USING fts5(\"name\", content='extra_items', content_rowid='_doc');";
const EXTRA_ONE_DOWN: &str =
    "DROP TABLE \"_extra_items:fts\";\nDROP TRIGGER extra_items_log;\nDROP TABLE extra_log;\nDROP TABLE extra_items;";
const EXTRA_TWO_UP: &str = "CREATE TABLE extra_more (id TEXT PRIMARY KEY) STRICT;\nCREATE INDEX extra_items_by_name ON extra_items (name);";

fn extra_files(two_down: &str) -> Vec<MigrationFile> {
    vec![file("0001_a.sql", EXTRA_ONE_UP, Some(EXTRA_ONE_DOWN)), file("0002_b.sql", EXTRA_TWO_UP, Some(two_down))]
}

const EXTRA_TWO_DOWN: &str = "DROP INDEX extra_items_by_name;\nDROP TABLE extra_more;";

fn ex_files() -> Vec<MigrationFile> {
    vec![file("0001_a.sql", "CREATE TABLE ex_t (id TEXT PRIMARY KEY) STRICT;", Some("DROP TABLE ex_t;"))]
}

fn uninstall_db(two_down: &str) -> Connection {
    let mut conn = open();
    up(&mut conn, &[package("demo", vec![demo_one()]), package("ex", ex_files()), package("extra", extra_files(two_down))]).expect("up");
    conn
}

fn object_names(conn: &Connection) -> Vec<String> {
    conn.prepare("SELECT name FROM sqlite_schema ORDER BY name")
        .and_then(|mut statement| statement.query_map([], |r| r.get(0))?.collect())
        .expect("names")
}

fn has_extra_object(conn: &Connection) -> bool {
    object_names(conn).iter().any(|object| object.contains("extra_") && !object.starts_with("ex_"))
}

#[test]
fn an_uninstall_through_the_downs() {
    let mut conn = uninstall_db(EXTRA_TWO_DOWN);
    assert!(has_extra_object(&conn));
    assert!(!leftover_objects(&conn, &name("extra")).expect("leftovers").is_empty(), "the package has objects before");
    let work_ups: [PackageMigrations; 0] = [];
    let run = operate(&mut conn, vec![down_of("extra", &["0002_b", "0001_a"], true)], vec![name("extra")], &work_ups).expect("uninstall");
    assert_eq!(run.downs.len(), 2, "{run:?}");
    assert!(!has_extra_object(&conn), "{:?}", object_names(&conn));
    assert!(applied_names(&conn, "extra").is_empty());
    assert_eq!(applied_names(&conn, "demo"), ["0001_init.sql"], "another package keeps its row");
    assert!(object_names(&conn).contains(&"demo_notes".to_string()));
}

#[test]
fn an_uninstall_with_a_file_with_no_down_is_refused() {
    let mut conn = uninstall_db(EXTRA_TWO_DOWN);
    conn.execute("UPDATE _migrations SET down = NULL WHERE package = 'extra' AND name = ?1", ["0001_a.sql"]).expect("null");
    let before = fingerprint(&conn);
    let applied = ledger(&conn).expect("ledger");
    assert_eq!(files_with_no_down(&applied, &name("extra")), ["0001_a.sql"]);
    let work_ups: [PackageMigrations; 0] = [];
    let error =
        operate(&mut conn, vec![down_of("extra", &["0002_b", "0001_a"], true)], vec![name("extra")], &work_ups).expect_err("no down");
    assert!(matches!(&error, RunError::UninstallNeedsDown { files, .. } if files == &["0001_a.sql"]), "{error:?}");
    assert_eq!(error.code(), "uninstall_needs_down");
    assert_eq!(fingerprint(&conn), before, "no down of the package ran");
}

#[test]
fn an_uninstall_that_leaves_an_object_rolls_back() {
    let mut conn = uninstall_db("DROP INDEX extra_items_by_name;");
    let before = fingerprint(&conn);
    let work_ups: [PackageMigrations; 0] = [];
    let error = operate(&mut conn, vec![down_of("extra", &["0002_b", "0001_a"], true)], vec![name("extra")], &work_ups).expect_err("left");
    assert!(matches!(&error, RunError::UninstallLeftObjects { names, .. } if names == &["extra_more"]), "{error:?}");
    assert_eq!(error.code(), "uninstall_left_objects");
    assert_eq!(fingerprint(&conn), before, "every object of extra is still there");
    assert!(has_extra_object(&conn));
}

#[test]
fn an_uninstall_of_ex_keeps_the_objects_of_extra() {
    let mut conn = uninstall_db(EXTRA_TWO_DOWN);
    let extra_before: BTreeSet<String> = object_names(&conn).into_iter().filter(|object| object.contains("extra_")).collect();
    assert!(!extra_before.is_empty());
    assert_eq!(leftover_objects(&conn, &name("ex")).expect("leftovers"), ["ex_t"]);
    let work_ups: [PackageMigrations; 0] = [];
    operate(&mut conn, vec![down_of("ex", &["0001_a"], true)], vec![name("ex")], &work_ups).expect("uninstall ex");
    let extra_after: BTreeSet<String> = object_names(&conn).into_iter().filter(|object| object.contains("extra_")).collect();
    assert_eq!(extra_after, extra_before);
    assert!(applied_names(&conn, "ex").is_empty());
    assert_eq!(applied_names(&conn, "extra").len(), 2);
}

fn uninstall_extra(conn: &mut Connection, names: &[&str]) -> Result<OperationRun, RunError> {
    let work_ups: [PackageMigrations; 0] = [];
    operate(conn, vec![down_of("extra", names, true)], vec![name("extra")], &work_ups)
}

#[test]
fn an_uninstall_does_not_trust_the_list_of_downs() {
    // A row with no down text that the list leaves out is still refused.
    let mut conn = uninstall_db(EXTRA_TWO_DOWN);
    conn.execute("UPDATE _migrations SET down = NULL WHERE package = 'extra' AND name = ?1", ["0001_a.sql"]).expect("null");
    let before = fingerprint(&conn);
    let error = uninstall_extra(&mut conn, &["0002_b"]).expect_err("no down");
    assert!(matches!(&error, RunError::UninstallNeedsDown { files, .. } if files == &["0001_a.sql"]), "{error:?}");
    assert_eq!(fingerprint(&conn), before);
    // A row with a down that the list leaves out would stay in the ledger: refused before any write.
    let mut conn = uninstall_db(EXTRA_TWO_DOWN);
    let before = fingerprint(&conn);
    let error = uninstall_extra(&mut conn, &["0002_b"]).expect_err("not covered");
    assert!(matches!(&error, RunError::UninstallLeftObjects { names, .. } if names == &["0001_a.sql"]), "{error:?}");
    assert_eq!(fingerprint(&conn), before);
    // Twin: the list that covers each row passes and leaves no row of the package.
    uninstall_extra(&mut conn, &["0002_b", "0001_a"]).expect("uninstall");
    assert!(applied_names(&conn, "extra").is_empty());
}

#[test]
fn a_sql_only_down_that_is_no_uninstall_gives_no_down() {
    let mut conn = demo_applied();
    conn.execute("UPDATE _migrations SET down = NULL WHERE name = ?1", ["0002_pinned.sql"]).expect("null");
    let before = fingerprint(&conn);
    let older = [package("demo", vec![demo_one()])];
    let error = operate(&mut conn, vec![down_of("demo", &["0002_pinned"], true)], Vec::new(), &older).expect_err("no down");
    assert_eq!(error.code(), "no_down", "{error}");
    assert_eq!(fingerprint(&conn), before);
}

fn child_file() -> MigrationFile {
    file("0001_child.sql", "CREATE TABLE ex_t (id TEXT PRIMARY KEY, p TEXT REFERENCES extra_things(id)) STRICT;", Some("DROP TABLE ex_t;"))
}

#[test]
fn a_foreign_key_violation_rolls_back_and_names_the_files() {
    let mut conn = open();
    up(&mut conn, &[package("extra", vec![extra_one()]), package("ex", vec![child_file()])]).expect("up");
    conn.execute_batch("INSERT INTO extra_things (id) VALUES ('a'); INSERT INTO ex_t (id, p) VALUES ('1', 'a');").expect("rows");
    let before = fingerprint(&conn);
    let error = uninstall_extra(&mut conn, &["0001_init"]).expect_err("dangling");
    assert_eq!(error.code(), "foreign_keys", "{error}");
    let RunError::ForeignKeys { files, .. } = &error else { panic!("{error:?}") };
    assert_eq!(files.iter().map(|applied| applied.name.as_str()).collect::<Vec<_>>(), ["0001_init.sql"]);
    assert_eq!(fingerprint(&conn), before);
    assert_eq!(columns(&conn, "extra_things"), ["id"], "the drop rolled back");
    // Twin: with no child row the same uninstall passes.
    conn.execute_batch("DELETE FROM ex_t;").expect("delete");
    uninstall_extra(&mut conn, &["0001_init"]).expect("uninstall");
    assert!(applied_names(&conn, "extra").is_empty());
}

/// A runner whose stored down step fails.
struct Failing;

impl DataStep for Failing {
    fn run(&mut self, _: &Connection, _: &PackageName, _: &str, _: Direction) -> Result<(), String> {
        Ok(())
    }

    fn run_stored(&mut self, conn: &Connection, _: &PackageName, _: &str, _: &str) -> Result<(), String> {
        conn.execute("INSERT INTO extra_marks (m) VALUES ('before the failure')", []).map_err(|e| e.to_string())?;
        Err("boom".to_string())
    }
}

#[test]
fn a_failing_stored_down_step_rolls_back_the_operation() {
    let mut conn = open();
    up_with(&mut conn, &[package("extra", extra_with_step())], &mut Marker).expect("up");
    let before = fingerprint(&conn);
    let older = [package("extra", vec![extra_with_step().remove(0)])];
    let work = OperationWork {
        downs: vec![down_of("extra", &["0002_flag"], false)],
        uninstall: Vec::new(),
        ups: &older,
        expected: ledger(&conn).expect("ledger"),
    };
    let error = run_operation(&mut conn, &work, &mut Failing, &empty_core(), &mut |_| Ok(()), &mut |_| Ok(())).expect_err("step fails");
    assert_eq!(error.code(), "data_step", "{error}");
    assert_eq!(fingerprint(&conn), before);
    assert_eq!(columns(&conn, "extra_things"), ["id", "flag"]);
    assert_eq!(marks(&conn), 0, "the row of the step rolled back");
}

#[test]
fn a_down_of_an_unknown_file_is_refused_before_any_write() {
    let mut conn = demo_applied();
    let before = fingerprint(&conn);
    let older = [package("demo", vec![demo_one()])];
    let error = operate(&mut conn, vec![down_of("demo", &["0002_pinned", "0009_none"], false)], Vec::new(), &older).expect_err("unknown");
    assert_eq!(error.code(), "unknown_target", "{error}");
    assert_eq!(fingerprint(&conn), before, "the known file did not run down either");
}

#[test]
fn a_private_name_of_the_package_is_a_leftover() {
    let secret = |down: &str| {
        let up_sql = "CREATE TABLE extra_things (id TEXT PRIMARY KEY) STRICT;\nCREATE TABLE _extra_secret (id TEXT PRIMARY KEY) STRICT;";
        PackageMigrations {
            package: name("extra"),
            files: vec![file("0001_init.sql", up_sql, Some(down))],
            private_tables: Some(BTreeSet::from(["_extra_secret".to_string()])),
        }
    };
    let mut conn = open();
    up(&mut conn, &[secret("DROP TABLE extra_things;")]).expect("up");
    assert_eq!(leftover_objects(&conn, &name("extra")).expect("leftovers"), ["_extra_secret", "extra_things"]);
    let before = fingerprint(&conn);
    let error = uninstall_extra(&mut conn, &["0001_init"]).expect_err("left");
    assert!(matches!(&error, RunError::UninstallLeftObjects { names, .. } if names == &["_extra_secret"]), "{error:?}");
    assert_eq!(fingerprint(&conn), before);
    // Twin: a down that drops the private table passes.
    let mut conn = open();
    up(&mut conn, &[secret("DROP TABLE _extra_secret;\nDROP TABLE extra_things;")]).expect("up");
    let mut down = down_of("extra", &["0001_init"], true);
    down.private_tables = Some(BTreeSet::from(["_extra_secret".to_string()]));
    let work_ups: [PackageMigrations; 0] = [];
    operate(&mut conn, vec![down], vec![name("extra")], &work_ups).expect("uninstall");
    assert!(leftover_objects(&conn, &name("extra")).expect("leftovers").is_empty());
}

#[test]
fn a_generated_down_reports_each_loss_once() {
    let section =
        "-- This step loses the data of: demo_old, demo_notes.pinned\nDROP TABLE demo_old;\nALTER TABLE demo_notes DROP COLUMN pinned;\n";
    let loss = |table: &str, column: Option<&str>| Loss { table: table.into(), column: column.map(str::to_string) };
    assert_eq!(down_losses(section).expect("losses"), [loss("demo_old", None), loss("demo_notes", Some("pinned"))]);
}

#[test]
fn a_bad_section_gives_the_file_error() {
    let error = down_losses("DROP TABLE demo_old\n").expect_err("no semicolon");
    assert!(matches!(error, FileError::NoSemicolon { line: 1 }), "{error:?}");
}

/// The `_meta` number and horizon of a database file.
fn seq_and_horizon(conn: &Connection) -> (i64, i64) {
    let read = |key: &str| conn.query_row("SELECT value FROM _meta WHERE key = ?1", [key], |r| r.get(0)).expect("meta");
    (read("seq"), read("horizon"))
}

/// The schema of `demo/notes` with `body` and `pinned`.
fn notes_schema() -> ferrobase_data::Schema {
    let schema_json = r#"{"formatVersion":7,"collections":{
        "notes":{"fields":{"body":{"type":"text","required":false},"pinned":{"type":"int","required":false}},"indexes":[],
            "rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;
    ferrobase_data::Schema::from_compiled(&name("demo"), schema_json).expect("schema")
}

/// The files of `demo/notes` as a server table: 0001 makes it, 0002 adds `pinned`.
fn notes_files() -> Vec<MigrationFile> {
    let init = "CREATE TABLE demo_notes (id TEXT PRIMARY KEY NOT NULL, body TEXT, \"_version\" INTEGER NOT NULL DEFAULT 1, \
                \"_seq\" INTEGER NOT NULL DEFAULT 0) STRICT;";
    vec![
        file("0001_init.sql", init, Some("DROP TABLE demo_notes;")),
        file("0002_pinned.sql", "ALTER TABLE demo_notes ADD COLUMN pinned INTEGER;", Some("ALTER TABLE demo_notes DROP COLUMN pinned;")),
    ]
}

/// A database in `data` (in a private directory) with the files of `notes_files` applied and one row written; gives the
/// database and the number of that write.
fn notes_database(data: &std::path::Path) -> (ferrobase_data::Database, u64) {
    use ferrobase_data::{Authority, Database, Op, Options, Value};
    let db = Database::open(data, notes_schema(), Options::default()).expect("open");
    let migrations = vec![package("demo", notes_files())];
    db.with_writer(move |conn| up(conn, &migrations)).expect("writer").expect("up");
    let row = [("id".to_string(), Value::Text(ferrobase_data::test_id("n1")))].into_iter().collect();
    let s = db
        .write_as(
            &Authority::Full,
            vec![Op::Insert { collection: ferrobase_data::CollectionName::parse("demo/notes").expect("name"), row }],
        )
        .expect("write");
    (db, s)
}

/// Fix A: a down step that changes no row (a `DROP COLUMN`, for which SQLite calls no change hook) still loses data
/// that no client can get as a delta, so the operation moves the number up by 1 and the horizon follows it. The twin:
/// an operation with only ups and no data step leaves both as they were.
#[test]
fn a_down_raises_the_number_and_the_horizon() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    let s = i64::try_from(notes_database(&data).1).expect("seq");
    let files = notes_files;
    let mut conn = ferrobase_data::connection::open(ferrobase_data::database_file(&data)).expect("open the file");
    // Twin: ups only, no data step.
    let more =
        file("0003_more.sql", "ALTER TABLE demo_notes ADD COLUMN extra_text TEXT;", Some("ALTER TABLE demo_notes DROP COLUMN extra_text;"));
    let mut with_more = files();
    with_more.push(more);
    operate(&mut conn, Vec::new(), Vec::new(), &[package("demo", with_more)]).expect("ups");
    assert_eq!(seq_and_horizon(&conn), (s, 0), "ups with no data step move neither");
    // The down of 0003 and of 0002: no row changes, and the number and the horizon move.
    operate(
        &mut conn,
        vec![down_of("demo", &["0003_more", "0002_pinned"], false)],
        Vec::new(),
        &[package("demo", vec![files().remove(0)])],
    )
    .expect("downs");
    assert_eq!(columns(&conn, "demo_notes"), ["id", "body", "_version", "_seq"]);
    assert_eq!(seq_and_horizon(&conn), (s + 1, s + 1));
}

/// Fix A, round 1 of Task 2: a down that changes no row, run in `Database::operation` as a server runs it, moves the
/// number with no change that the closure path counts; the commit watch still takes the new number, so it stays equal to
/// `_meta.seq`.
#[test]
fn a_down_in_an_operation_moves_the_commit_watch_to_the_new_number() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, s) = notes_database(&dir.path().join("data"));
    assert_eq!(*db.commit_wake().borrow(), s);
    let expected = db.with_writer(|conn| ledger(conn)).expect("writer").expect("ledger");
    let ran = db.operation(
        move |conn| {
            let ups = [package("demo", vec![notes_files().remove(0)])];
            let work = OperationWork { downs: vec![down_of("demo", &["0002_pinned"], false)], uninstall: Vec::new(), ups: &ups, expected };
            run_operation(conn, &work, &mut SkipDataSteps, &empty_core(), &mut |_| Ok(()), &mut |_| Ok(()))
                .map(|_| ())
                .map_err(|error| error.to_string())
        },
        ferrobase_data::NextGeneration { schema: notes_schema(), access: None },
        || {},
    );
    assert!(ran.is_ok(), "{ran:?}");
    assert_eq!((db.seq().expect("seq"), db.horizon().expect("horizon")), (s + 1, s + 1));
    assert_eq!(*db.commit_wake().borrow(), db.seq().expect("seq"), "the watch follows the raise of the down");
}

/// An uninstall raises twice, in one transaction: once after its downs and once in `uninstall_on`. So the number and the
/// horizon are S + 2; S + 1 is a number that no commit had, and the gap is accepted.
#[test]
fn an_uninstall_operation_raises_after_its_downs_and_in_uninstall_on() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    let (db, s) = notes_database(&data);
    // `uninstall_on` deletes the package's secrets and audit rows: the auth crate makes `_secrets`, and a core migration
    // makes `audit`, on a real server.
    db.with_writer(|conn| {
        conn.execute_batch(
            r#"CREATE TABLE "_secrets" ("key" TEXT PRIMARY KEY NOT NULL, "value" BLOB NOT NULL) STRICT;
               CREATE TABLE "audit" ("id" TEXT PRIMARY KEY NOT NULL, "collection" TEXT, "package" TEXT) STRICT;"#,
        )
    })
    .expect("writer")
    .expect("secrets");
    drop(db);
    let s = i64::try_from(s).expect("seq");
    let mut conn = ferrobase_data::connection::open(ferrobase_data::database_file(&data)).expect("open the file");
    let notes = ferrobase_data::CollectionName::parse("demo/notes").expect("name");
    let mut clean = |conn: &Connection| {
        ferrobase_data::uninstall::uninstall_on(conn, &name("demo"), std::slice::from_ref(&notes), &[], 0)
            .map(|_| ())
            .map_err(|error| error.to_string())
    };
    let work_ups: [PackageMigrations; 0] = [];
    let work = OperationWork {
        downs: vec![down_of("demo", &["0002_pinned", "0001_init"], true)],
        uninstall: vec![name("demo")],
        ups: &work_ups,
        expected: ledger(&conn).expect("ledger"),
    };
    run_operation(&mut conn, &work, &mut SkipDataSteps, &empty_core(), &mut clean, &mut |_| Ok(())).expect("uninstall");
    assert!(leftover_objects(&conn, &name("demo")).expect("leftovers").is_empty());
    assert_eq!(seq_and_horizon(&conn), (s + 2, s + 2));
}
