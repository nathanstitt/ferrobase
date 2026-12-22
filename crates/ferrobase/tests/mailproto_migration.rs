//! The first migration of the mail package `mailproto` (plan mail-2, Task 3; rulings 52 and 60; facts B2 and B4):
//! the collection part of `0001_mail.sql` is what the generator gives, `migrate check` finds no difference, the server
//! fills the manager marker of the schema, and `mailproto` and an app package `mail` share one database with no table
//! name in common.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. A test waits on the ready line and on the exit of the
//! process. Each bind uses port 0.
use crate::common;

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use common::{EXAMPLE, PUBLIC_URL, ferrobase, ferrobase_test, start_command};
use ferrobase_data::PackageName;
use ferrobase_migrate::{Decisions, generate, read_shape, render, up};
use ferrobase_pkg_mailproto::DECL;
use ferrobase_pkg_mailproto::test_support::PRIVATE_MARK;
use serde_json::json;

const DOWN: &str = "-- down\n";

/// The path of `0001_mail.sql`.
fn migration_path() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-pkg-mailproto/migrations/0001_mail.sql")
}

/// The two sections of a migration text: `up` (with its header) and `down` (after the `-- down` line).
fn sections(text: &str) -> (&str, &str) {
    text.split_once(DOWN).expect("a migration has a down section")
}

/// The text of a section before the private part, and the private part (with its mark line).
fn split_private(section: &str) -> (&str, &str) {
    match section.find(PRIVATE_MARK) {
        Some(at) => section.split_at(at),
        None => (section, ""),
    }
}

/// `file` with no private part: the part that the generator writes.
fn collection_part(file: &str) -> String {
    let (up, down) = sections(file);
    format!("{}{DOWN}{}", split_private(up).0, split_private(down).0)
}

/// `generated` with the private parts of `file` at the end of each section.
fn with_private_part(generated: &str, file: &str) -> String {
    let (up, down) = sections(file);
    let (generated_up, generated_down) = sections(generated);
    format!("{generated_up}{}{DOWN}{generated_down}{}", split_private(up).1, split_private(down).1)
}

/// What the generator gives for the schema of `mailproto` on a database with the core migrations only.
fn generated() -> String {
    let mut schema = ferrobase::core_package::schema(&[]).expect("core schema");
    let mailproto = PackageName::parse(DECL.name).expect("name");
    schema
        .merge(ferrobase_data::Schema::from_compiled(&mailproto, DECL.schema.expect("schema")).expect("mailproto schema"))
        .expect("merge");
    schema.validate().expect("valid");
    let mut conn = ferrobase_data::connection::open_in_memory().expect("database");
    up(&mut conn, &[ferrobase::core_package::migrations()]).expect("the core migrations run");
    let migration = generate(&read_shape(&conn).expect("shape"), &schema, &mailproto, &Decisions::default()).expect("generate");
    migration.map(|migration| render(&migration)).unwrap_or_default()
}

/// SC2 (fact B2): the collection part of `0001_mail.sql` is what the generator gives, with the FTS objects of the search
/// index of `messages`; the private part names each private table of the decl. Set `FERROBASE_BLESS=1` to write the
/// collection part again (the private part stays).
#[test]
fn the_migration_is_what_the_generator_gives() {
    let text = generated();
    assert!(!text.is_empty(), "the generator gives a migration");
    let path = migration_path();
    let file = std::fs::read_to_string(&path).expect("0001_mail.sql");
    if std::env::var_os("FERROBASE_BLESS").is_some() {
        std::fs::write(&path, with_private_part(&text, &file)).expect("write");
        return;
    }
    assert_eq!(DECL.migrations.len(), 1, "one migration");
    assert_eq!(DECL.migrations[0].sql, file, "the decl holds the file");
    assert_eq!(collection_part(&file), text, "0001_mail.sql is not what the generator gives; run with FERROBASE_BLESS=1");
    assert!(text.contains("CREATE TABLE \"mailproto_messages\""), "the messages table");
    assert!(text.contains("USING fts5"), "the FTS objects of the search index of messages:\n{text}");
    let (up, down) = sections(&file);
    let (private_up, private_down) = (split_private(up).1, split_private(down).1);
    let made: BTreeSet<&str> = private_up.lines().filter_map(|line| line.strip_prefix("CREATE TABLE \"")?.split('"').next()).collect();
    let dropped: BTreeSet<&str> = private_down.lines().filter_map(|line| line.strip_prefix("DROP TABLE \"")?.split('"').next()).collect();
    let declared: BTreeSet<&str> = DECL.private_tables.iter().copied().collect();
    assert!(!declared.is_empty());
    assert_eq!(made, declared, "the private part makes each private table of the decl");
    assert_eq!(dropped, declared, "the down section drops each private table");
}

/// A temporary directory with mode 0700.
fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("dir");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("mode");
    dir
}

/// A minimal app: a `package.json` that names `mailproto`, and the dependencies of the example.
fn mail_app() -> tempfile::TempDir {
    let app = private_dir();
    std::fs::write(app.path().join("package.json"), json!({"ferrobase": {"packages": ["mailproto"]}}).to_string()).expect("package.json");
    let modules = Path::new(EXAMPLE).join("node_modules").canonicalize().expect("node_modules");
    std::os::unix::fs::symlink(modules, app.path().join("node_modules")).expect("link");
    app
}

/// SC3 (fact B2): `ferrobase migrate check` on an app that names `mailproto` finds no difference between the schema and
/// the migrations of the package.
#[test]
fn migrate_check_finds_no_difference() {
    let app = mail_app();
    let output = ferrobase(&["migrate", "check", "--app", app.path().to_str().expect("path"), "--package", "mailproto"])
        .output()
        .expect("the command runs");
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.status.code(), Some(0), "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("the migrations match the schema: ") && stdout.contains("mailproto"), "{stdout}");
}

/// Fact B4: the server fills the manager marker of the schema of `mailproto` (plan mail-2, Task 1c): each list is filled,
/// and no marker stays. The twin: the schema text holds the marker before the fill.
#[test]
fn the_server_fills_the_manager_marker() {
    let schema = DECL.schema.expect("schema");
    assert!(schema.contains("\"$managerRoles\""), "the schema has the marker");
    let roles = ["owner".to_string(), "admin".to_string()];
    let filled = ferrobase::core_package::fill_package_manager_roles(schema, &roles).expect("filled");
    assert!(!filled.contains("$managerRoles"), "no marker stays");
    assert!(filled.contains(r#"{"_in":["owner","admin"]}"#), "the roles are in place of the marker");
}

/// The JS package `mail` of the app: one collection `messages` and its migration.
fn write_mail_package(app: &Path) {
    common::manifest::write_manifest(app, "mail", &[]);
    let dir = app.join("packages/mail");
    std::fs::write(
        dir.join("schema.ts"),
        "import { and, collection, defineSchema, text } from '@ferrobase/client/schema'\n\
         export default defineSchema({ messages: collection({ fields: { subject: text() }, rules: { read: () => and() } }) })\n",
    )
    .expect("schema.ts");
    std::fs::create_dir_all(dir.join("migrations")).expect("migrations");
    std::fs::write(
        dir.join("migrations/0001_init.sql"),
        "-- ferrobase migration, format 1\n-- up\n\
         CREATE TABLE \"mail_messages\" (\n    \"id\" TEXT PRIMARY KEY NOT NULL,\n    \"subject\" TEXT,\n    \"_version\" INTEGER NOT NULL DEFAULT 1,\n    \"_seq\" INTEGER NOT NULL DEFAULT 0\n) STRICT;\n\
         CREATE INDEX \"ix_mail_messages:_seq\" ON \"mail_messages\" (\"_seq\");\n\
         -- down\nDROP TABLE \"mail_messages\";\n",
    )
    .expect("0001_init.sql");
}

/// SC4 (ruling 60): an app that names `mailproto` and has a JS package `mail` with a collection `messages` serves with the
/// migrations of both in one database. The tables of `mailproto` (`mailproto_*`, `_mailproto_*`) and of `mail`
/// (`mail_*`) have no name in common, and neither set is empty.
#[test]
fn mailproto_and_an_app_package_mail_share_one_database() {
    let app = mail_app();
    write_mail_package(app.path());
    let data = private_dir();
    let mut command = ferrobase_test(&[
        "serve",
        "--app",
        app.path().to_str().expect("path"),
        "--data",
        data.path().to_str().expect("path"),
        "--port",
        "0",
        "--public-url",
        PUBLIC_URL,
    ]);
    let server = start_command(&mut command);
    drop(server);
    let db = ferrobase_data::connection::open_with_flags(data.path().join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("the database");
    let mut statement = db.prepare("SELECT name FROM sqlite_schema WHERE type = 'table'").expect("statement");
    let names: Vec<String> = statement.query_map([], |row| row.get(0)).expect("rows").collect::<Result<_, _>>().expect("names");
    let mailproto: BTreeSet<&str> =
        names.iter().map(String::as_str).filter(|name| name.starts_with("mailproto_") || name.starts_with("_mailproto_")).collect();
    let mail: BTreeSet<&str> = names.iter().map(String::as_str).filter(|name| name.starts_with("mail_")).collect();
    assert!(mailproto.contains("mailproto_messages") && mailproto.contains("_mailproto_cursors"), "{mailproto:?}");
    assert!(mail.contains("mail_messages"), "{mail:?}");
    assert!(mailproto.is_disjoint(&mail), "{mailproto:?} and {mail:?}");
}
