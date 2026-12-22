//! The runner rules of the app files (`<app>/migrations/`): they run after the built-in files and before the packages,
//! they only add or drop their own columns of `users`, and a built-in file never loses an app column.
use ferrobase_data::PackageName;
use ferrobase_migrate::{
    LedgerDown, MigrationFile, OperationWork, PackageMigrations, RunError, SkipDataSteps, down, down_in, down_with, file_checksum,
    ledger as ledger_entries, run_operation, up,
};
use rusqlite::Connection;

const HEADER: &str = "-- ferrobase migration, format 1\n";

/// A migration file with this up text and, when given, this down text. The SQL is static in each test.
fn file(name: &str, up_sql: &str, down_sql: Option<&str>) -> MigrationFile {
    let down_part = down_sql.map(|sql| format!("-- down\n{sql}\n")).unwrap_or_default();
    MigrationFile::new(name, format!("{HEADER}-- up\n{up_sql}\n{down_part}"))
}

fn package(name: &str, files: Vec<MigrationFile>) -> PackageMigrations {
    PackageMigrations { package: PackageName::parse(name).expect("package"), files, private_tables: None }
}

fn builtin(files: Vec<MigrationFile>) -> PackageMigrations {
    PackageMigrations { package: PackageName::builtin(), files, private_tables: None }
}

fn app(files: Vec<MigrationFile>) -> PackageMigrations {
    PackageMigrations { package: PackageName::app(), files, private_tables: None }
}

fn users_file() -> MigrationFile {
    file(
        "0001_users.sql",
        r#"CREATE TABLE "users" ("id" TEXT PRIMARY KEY, "_version" INTEGER NOT NULL DEFAULT 1, "name" TEXT) STRICT;"#,
        None,
    )
}

fn nickname_file() -> MigrationFile {
    file("0001_nickname.sql", r#"ALTER TABLE "users" ADD COLUMN "nickname" TEXT;"#, Some(r#"ALTER TABLE "users" DROP COLUMN "nickname";"#))
}

/// A 0700 directory with a file database.
fn database() -> (tempfile::TempDir, Connection) {
    let dir = ferrobase_testlog::private_tempdir();
    let conn = ferrobase_data::connection::open(dir.path().join("data.sqlite")).expect("open");
    (dir, conn)
}

/// The rows of `sqlite_schema`, in a fixed order.
fn schema_rows(conn: &Connection) -> Vec<(String, String, String, Option<String>)> {
    let mut statement = conn.prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name").expect("prepare");
    statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).expect("query").collect::<Result<_, _>>().expect("rows")
}

/// The ledger rows as (package, name); none before the first `up` made the ledger.
fn ledger(conn: &Connection) -> Vec<(String, String)> {
    let exists: bool =
        conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = '_migrations')", [], |r| r.get(0)).expect("exists");
    if !exists {
        return Vec::new();
    }
    let mut statement = conn.prepare("SELECT package, name FROM _migrations ORDER BY package, name").expect("prepare");
    statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).expect("query").collect::<Result<_, _>>().expect("rows")
}

fn app_rows(conn: &Connection) -> Vec<(String, String)> {
    ledger(conn).into_iter().filter(|(package, _)| package == "app").collect()
}

fn users_columns(conn: &Connection) -> Vec<String> {
    let mut statement = conn.prepare(r#"PRAGMA table_info("users")"#).expect("prepare");
    statement.query_map([], |r| r.get(1)).expect("query").collect::<Result<_, _>>().expect("columns")
}

#[test]
fn app_files_run_after_the_builtin_and_before_the_packages() {
    let (_dir, mut conn) = database();
    let notes = package("notes", vec![file("0001_init.sql", "CREATE TABLE notes_x (id TEXT PRIMARY KEY) STRICT;", None)]);
    let applied = up(&mut conn, &[notes, app(vec![nickname_file()]), builtin(vec![users_file()])]).expect("up");
    let order: Vec<(String, String)> = applied.iter().map(|item| (item.package.to_string(), item.name.clone())).collect();
    assert_eq!(
        order,
        [
            ("ferrobase".to_string(), "0001_users.sql".to_string()),
            ("app".to_string(), "0001_nickname.sql".to_string()),
            ("notes".to_string(), "0001_init.sql".to_string()),
        ]
    );
}

#[test]
fn an_app_file_may_only_add_or_drop_its_own_columns() {
    let refused = [
        "CREATE TABLE app_x (id TEXT);",
        r#"ALTER TABLE "users" ADD COLUMN "name" TEXT;"#,
        r#"ALTER TABLE "users" DROP COLUMN "name";"#,
        r#"ALTER TABLE "users" RENAME TO "u2";"#,
        r#"CREATE INDEX "ix" ON "users" ("nickname");"#,
        r#"UPDATE "users" SET "name" = 'x';"#,
        r#"DROP TABLE "users";"#,
        r#"ALTER TABLE "app_passwords" ADD COLUMN "x" TEXT;"#,
    ];
    for text in refused {
        let (_dir, mut conn) = database();
        up(&mut conn, &[builtin(vec![users_file()]), app(vec![nickname_file()])]).expect("first up");
        let before = schema_rows(&conn);
        let second = file("0002_more.sql", text, None);
        let error = up(&mut conn, &[builtin(vec![users_file()]), app(vec![nickname_file(), second])]).expect_err(text);
        assert_eq!(error.code(), "app_file_refused", "{text}: {error}");
        let message = error.to_string();
        assert!(message.contains("migrations/0002_more.sql of the app"), "{message}");
        assert!(message.contains("an app file may only add or drop its own columns of users"), "{message}");
        assert_eq!(schema_rows(&conn), before, "{text}");
        assert_eq!(app_rows(&conn), [("app".to_string(), "0001_nickname.sql".to_string())], "{text}");
    }
}

#[test]
fn an_app_file_with_a_data_step_is_refused() {
    let (_dir, mut conn) = database();
    let with_step = nickname_file().with_data("export default {}");
    let error = up(&mut conn, &[builtin(vec![users_file()]), app(vec![with_step])]).expect_err("refused");
    assert_eq!(error.code(), "app_file_refused", "{error}");
    assert!(app_rows(&conn).is_empty());
}

#[test]
fn a_package_file_that_adds_a_users_column_is_still_refused() {
    let (_dir, mut conn) = database();
    let notes = package("notes", vec![file("0001_init.sql", r#"ALTER TABLE "users" ADD COLUMN "x" TEXT;"#, None)]);
    let error = up(&mut conn, &[builtin(vec![users_file()]), notes]).expect_err("refused");
    assert_eq!(error.code(), "core_table_changed", "{error}");
}

#[test]
fn the_app_down_drops_its_column_and_keeps_the_others() {
    let (_dir, mut conn) = database();
    up(&mut conn, &[builtin(vec![users_file()]), app(vec![nickname_file()])]).expect("up");
    // It stands for an auth trigger of `users`.
    conn.execute_batch("CREATE TRIGGER t AFTER UPDATE OF name ON users BEGIN SELECT 1; END;").expect("trigger");
    down_in(&mut conn, &app(vec![nickname_file()]), None, None, &builtin(vec![users_file()])).expect("down");
    let columns = users_columns(&conn);
    assert!(!columns.contains(&"nickname".to_string()), "{columns:?}");
    assert!(columns.contains(&"name".to_string()), "{columns:?}");
    let trigger: i64 =
        conn.query_row("SELECT count(*) FROM sqlite_schema WHERE type = 'trigger' AND name = 't'", [], |r| r.get(0)).expect("trigger");
    assert_eq!(trigger, 1);
    assert!(app_rows(&conn).is_empty());
}

#[test]
fn a_builtin_file_that_loses_an_app_column_is_refused() {
    let (_dir, mut conn) = database();
    up(&mut conn, &[builtin(vec![users_file()]), app(vec![nickname_file()])]).expect("up");
    let rebuild = file(
        "0002_rebuild.sql",
        r#"CREATE TABLE "_new_users" ("id" TEXT PRIMARY KEY, "_version" INTEGER NOT NULL DEFAULT 1, "name" TEXT) STRICT;
INSERT INTO "_new_users" ("id", "_version", "name") SELECT "id", "_version", "name" FROM "users";
DROP TABLE "users";
ALTER TABLE "_new_users" RENAME TO "users";"#,
        None,
    );
    let error = up(&mut conn, &[builtin(vec![users_file(), rebuild]), app(vec![nickname_file()])]).expect_err("refused");
    assert_eq!(error.code(), "app_columns_lost", "{error}");
    let message = error.to_string();
    assert!(message.contains("nickname"), "{message}");
    assert!(message.contains("0002"), "{message}");
    assert!(users_columns(&conn).contains(&"nickname".to_string()));
    assert!(!ledger(&conn).iter().any(|(_, name)| name == "0002_rebuild.sql"));
}

#[test]
fn an_app_free_step_of_users_is_accepted() {
    let (_dir, mut conn) = database();
    let avatar = file(
        "0001_avatar.sql",
        r#"ALTER TABLE "users" ADD COLUMN "avatar" TEXT CHECK (length("avatar") = 26);"#,
        Some("ALTER TABLE \"users\" DROP COLUMN \"avatar\";\n-- This step frees the files of: users.avatar"),
    );
    up(&mut conn, &[builtin(vec![users_file()]), app(vec![avatar.clone()])]).expect("up");
    down_in(&mut conn, &app(vec![avatar]), None, None, &builtin(vec![users_file()])).expect("down");
    assert!(!users_columns(&conn).contains(&"avatar".to_string()));
    assert!(app_rows(&conn).is_empty());
}

/// A ledger with the app row of `nickname_file` and the checksum of `file`: a data step that the up paths refuse can
/// only come from a ledger that another binary wrote, so the test writes the row (a bound value, no SQL text from data).
fn ledger_with_app_row_of(file: &MigrationFile) -> (tempfile::TempDir, Connection) {
    let (dir, mut conn) = database();
    up(&mut conn, &[builtin(vec![users_file()]), app(vec![nickname_file()])]).expect("up");
    conn.execute("UPDATE _migrations SET checksum = ?1 WHERE package = 'app'", [file_checksum(file)]).expect("checksum");
    (dir, conn)
}

#[test]
fn a_down_of_an_app_file_with_a_data_step_is_refused() {
    let with_step = nickname_file().with_data("export default {}");
    let (_dir, mut conn) = ledger_with_app_row_of(&with_step);
    let before = schema_rows(&conn);
    let error = down_in(&mut conn, &app(vec![with_step]), None, None, &builtin(vec![users_file()])).expect_err("refused");
    assert_eq!(error.code(), "app_file_refused", "{error}");
    assert!(error.to_string().contains("it has a data step"), "{error}");
    assert_eq!(schema_rows(&conn), before);
    assert_eq!(app_rows(&conn).len(), 1);
}

#[test]
fn an_operation_down_of_an_app_row_with_a_data_step_is_refused() {
    let (_dir, mut conn) = database();
    up(&mut conn, &[builtin(vec![users_file()]), app(vec![nickname_file()])]).expect("up");
    conn.execute_batch("UPDATE _migrations SET data_step = 1 WHERE package = 'app'").expect("data step");
    let before = schema_rows(&conn);
    let downs = vec![LedgerDown {
        package: PackageName::app(),
        names: vec!["0001_nickname.sql".to_string()],
        sql_only: false,
        private_tables: None,
    }];
    let work = OperationWork { downs, uninstall: Vec::new(), ups: &[], expected: ledger_entries(&conn).expect("ledger") };
    let error = run_operation(&mut conn, &work, &mut SkipDataSteps, &builtin(vec![users_file()]), &mut |_| Ok(()), &mut |_| Ok(()))
        .expect_err("refused");
    assert_eq!(error.code(), "app_file_refused", "{error}");
    assert!(error.to_string().contains("it has a data step"), "{error}");
    assert_eq!(schema_rows(&conn), before);
    assert_eq!(app_rows(&conn).len(), 1);
}

#[test]
fn a_down_of_an_app_file_with_no_builtin_set_is_refused() {
    let (_dir, mut conn) = database();
    up(&mut conn, &[builtin(vec![users_file()]), app(vec![nickname_file()])]).expect("up");
    let before = schema_rows(&conn);
    let error = down(&mut conn, &app(vec![nickname_file()]), None).expect_err("refused");
    assert_eq!(error.code(), "app_file_refused", "{error}");
    assert!(error.to_string().contains("the built-in migrations are needed"), "{error}");
    let error = down_with(&mut conn, &app(vec![nickname_file()]), None, &mut SkipDataSteps).expect_err("refused");
    assert_eq!(error.code(), "app_file_refused", "{error}");
    assert_eq!(schema_rows(&conn), before);
    assert_eq!(app_rows(&conn).len(), 1);
}

#[test]
fn app_ledger_rows_with_no_file_are_refused() {
    let (_dir, mut conn) = database();
    up(&mut conn, &[builtin(vec![users_file()]), app(vec![nickname_file()])]).expect("up");
    let error = up(&mut conn, &[builtin(vec![users_file()]), app(vec![])]).expect_err("refused");
    assert!(matches!(error, RunError::AppliedMissing { .. }), "{error:?}");
    assert_eq!(error.code(), "applied_missing");
}
