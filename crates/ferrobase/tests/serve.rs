//! Starts the real binary on the example app and talks to it.
mod common;
mod dev_socket;

use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::Stdio,
};

use common::dev_users;
use common::{
    EXAMPLE, PUBLIC_URL, Server, copy_dir, example_copy, exit_output, ferrobase, serve_command, serve_command_public, start_app,
    start_app_with, start_command,
};
use dev_socket::dev_connect;
use ferrobase_sync::test_support::{Client, test_id};
use serde_json::json;

fn start() -> (Server, tempfile::TempDir) {
    let data = tempfile::tempdir().unwrap();
    (start_on(data.path()), data)
}

fn start_on(data: &Path) -> Server {
    start_app(Path::new(EXAMPLE), data)
}

#[test]
fn serve_gives_the_spa_for_a_route_and_404_for_a_missing_file() {
    let (server, _data) = start();
    let index = ureq::get(&format!("{}/", server.url)).call().unwrap().into_string().unwrap();
    assert!(index.contains("<script type=\"module\""));
    let route = ureq::get(&format!("{}/some/route", server.url)).call().unwrap();
    assert_eq!(route.header("Cache-Control"), Some("no-cache"));
    assert_eq!(route.into_string().unwrap(), index);
    let missing = ureq::get(&format!("{}/assets/nope.js", server.url)).call();
    assert!(matches!(missing, Err(ureq::Error::Status(404, _))));
}

#[test]
fn serve_refuses_to_start_without_the_insecure_flag() {
    let output = exit_output(&mut ferrobase(&["serve", "--app", EXAMPLE, "--data", "/tmp/unused", "--port", "0"]));
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--insecure-dev-auth"));
}

#[test]
fn build_writes_index_html_and_assets() {
    let out = tempfile::tempdir().unwrap();
    let output = ferrobase(&["build", "--app", EXAMPLE, "--out", out.path().to_str().unwrap()]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(out.path().join("index.html").is_file());
    let assets: Vec<_> = std::fs::read_dir(out.path().join("assets")).unwrap().collect();
    assert!(!assets.is_empty());
}

#[test]
fn build_accepts_a_relative_app_path() {
    let out = tempfile::tempdir().unwrap();
    let output = ferrobase(&["build", "--app", "example", "--out", out.path().to_str().unwrap()])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(out.path().join("index.html").is_file());
}

fn fails_with(args: &[&str], needle: &str) {
    let output = exit_output(&mut ferrobase(args));
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.lines().any(|l| l.starts_with("error: ") && l.contains(needle)), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
}

#[test]
fn serve_names_a_missing_app_directory() {
    let data = tempfile::tempdir().unwrap();
    fails_with(
        &[
            "serve",
            "--app",
            "/no/such/app",
            "--data",
            data.path().to_str().unwrap(),
            "--port",
            "0",
            "--public-url",
            PUBLIC_URL,
            "--insecure-dev-auth",
        ],
        "/no/such/app",
    );
}

#[test]
fn serve_refuses_keepalive_times_below_100_ms_or_a_ping_interval_not_below_the_idle_time() {
    let data = tempfile::tempdir().unwrap();
    let data = data.path().to_str().unwrap();
    let base = ["serve", "--app", EXAMPLE, "--data", data, "--port", "0", "--insecure-dev-auth"];
    let with = |more: &[&'static str]| -> Vec<&str> { base.iter().copied().chain(more.iter().copied()).collect() };
    fails_with(&with(&["--ping-interval-ms", "99"]), "--ping-interval-ms");
    fails_with(&with(&["--idle-timeout-ms", "99"]), "--idle-timeout-ms");
    fails_with(&with(&["--ping-interval-ms", "500", "--idle-timeout-ms", "500"]), "below the idle time");
    fails_with(&with(&["--ping-interval-ms", "80000"]), "below the idle time");
}

/// Writes each migration of the package in `package` again with the table name `from` replaced by `to`.
fn rename_tables(package: &Path, from: &str, to: &str) {
    for entry in std::fs::read_dir(package.join("migrations")).unwrap() {
        let path = entry.unwrap().path();
        std::fs::write(&path, std::fs::read_to_string(&path).unwrap().replace(from, to)).unwrap();
    }
}

fn serve_fails(app: &Path, port: u16, needles: &[&str]) {
    let data = tempfile::tempdir().unwrap();
    let port = port.to_string();
    let output = exit_output(
        ferrobase(&[
            "serve",
            "--app",
            app.to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "--port",
            &port,
            "--public-url",
            PUBLIC_URL,
            "--insecure-dev-auth",
        ])
        .args(dev_users()),
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    for needle in needles {
        assert!(stderr.lines().any(|l| l.starts_with("error: ") && l.contains(needle)), "missing {needle:?} in: {stderr}");
    }
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
}

#[test]
fn serve_names_the_package_and_file_of_a_migration_with_a_sql_error_and_applies_nothing() {
    let app = example_copy();
    let bad = "-- ferrobase migration, format 1\n-- up\nINSERT INTO no_such_table VALUES (1);\n";
    std::fs::write(app.path().join("packages/notes/migrations/0005_bad.sql"), bad).unwrap();
    let data = tempfile::tempdir().unwrap();
    let output = exit_output(&mut serve_command(app.path(), data.path()));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line");
    let error = stderr.lines().find(|l| l.starts_with("error: ")).unwrap_or_else(|| panic!("no error line: {stderr}"));
    for needle in ["notes", "0005_bad.sql", "no_such_table"] {
        assert!(error.contains(needle), "missing {needle:?} in: {stderr}");
    }
    // One transaction: no migration of core or notes is applied; only the bookkeeping tables of the database exist.
    let conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(tables, ["_meta", "_tombstones", "_writes"], "{stderr}");
}

#[test]
fn serve_names_the_file_of_a_migration_that_does_not_parse() {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/migrations/0005_bad.sql"), "THIS IS NOT SQL;").unwrap();
    serve_fails(app.path(), 0, &["notes", "0005_bad.sql", "ferrobase migration"]);
}

#[test]
fn serve_names_a_migration_file_with_a_bad_name() {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/migrations/2_more.sql"), "").unwrap();
    std::fs::write(app.path().join("packages/notes/migrations/README.md"), "ignored").unwrap();
    serve_fails(app.path(), 0, &["notes", "2_more.sql", "NNNN_<name>.sql"]);
}

/// A shape mismatch prints each difference on its own line and the command to run for the package.
fn mismatch_stderr(app: &Path) -> String {
    let data = tempfile::tempdir().unwrap();
    let output = exit_output(&mut serve_command(app, data.path()));
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
    stderr
}

/// A server that starts where a test expects a refusal fails the test with a named line and does not make it
/// wait: `exit_output` stops the server, so a second server can then take the same data directory.
#[test]
fn a_server_that_starts_fails_a_refusal_test_and_is_stopped() {
    let data = tempfile::tempdir().unwrap();
    let failure = std::panic::catch_unwind(|| exit_output(&mut serve_command(Path::new(EXAMPLE), data.path())))
        .expect_err("a server that starts must fail exit_output");
    let message = failure.downcast_ref::<String>().map_or("", String::as_str);
    assert!(message.starts_with("the server started (ready line {"), "{message}");
    assert!(message.contains("the test expects it to stop with no server"), "{message}");
    drop(start_on(data.path()));
}

#[test]
fn serve_prints_each_difference_and_the_generate_command_when_the_tables_do_not_match() {
    let app = example_copy();
    let schema = app.path().join("packages/notes/schema.ts");
    let source = std::fs::read_to_string(&schema).unwrap();
    let pinned = source.replace("private: bool({ required: true }),", "private: bool({ required: true }),\n            pinned: bool(),");
    assert_ne!(pinned, source);
    std::fs::write(&schema, pinned).unwrap();
    let stderr = mismatch_stderr(app.path());
    eprintln!("{stderr}");
    let lines: Vec<&str> = stderr.lines().collect();
    let first = lines.iter().position(|l| l.starts_with("error: ")).unwrap_or_else(|| panic!("no error line: {stderr}"));
    assert!(lines[first].contains("do not match the schema"), "{stderr}");
    assert_eq!(lines[first + 1], "  the table notes_notes has no column pinned", "{stderr}");
    assert_eq!(lines[first + 2], "run: ferrobase migrate generate --package notes --name <name>", "{stderr}");
}

/// A migration that copies a column that the table lacks is an SQL error that names the file and the column,
/// and not a copy of the column's name as text (the ruling in the data core spec on double-quoted text).
#[test]
fn serve_refuses_a_migration_that_copies_a_missing_column() {
    let app = example_copy();
    let first = app.path().join("packages/notes/migrations/0001_init.sql");
    let sql = std::fs::read_to_string(&first).unwrap();
    let without_version = sql.replace(",\n    \"_version\" INTEGER NOT NULL DEFAULT 1\n", "\n");
    assert_ne!(without_version, sql, "the first example migration declares _version");
    std::fs::write(&first, without_version).unwrap();
    // 0004_search.sql is the first up step that rebuilds the table, so it is the first to copy `_version`.
    serve_fails(app.path(), 0, &["notes", "0004_search.sql", r#"no such column: "_version""#]);
}

#[test]
fn serve_names_the_table_and_column_that_the_tables_lack() {
    let app = example_copy();
    // The last migration that makes `notes_notes` (the search index rebuilds the table): its up step without `_version`.
    let migration = app.path().join("packages/notes/migrations/0004_search.sql");
    let sql = std::fs::read_to_string(&migration).unwrap();
    let (up, down) = sql.split_at(sql.find("-- down").expect("a down step"));
    let without_version = up
        .replace("    \"_version\" INTEGER NOT NULL DEFAULT 1,\n", "")
        .replace("\"title\", \"_version\", \"_seq\"", "\"title\", \"_seq\"");
    assert_ne!(without_version, up, "the example migration declares _version");
    std::fs::write(&migration, format!("{without_version}{down}")).unwrap();
    let stderr = mismatch_stderr(app.path());
    assert!(stderr.lines().any(|l| l == "  the table notes_notes has no column _version"), "{stderr}");
    assert!(stderr.lines().any(|l| l == "run: ferrobase migrate generate --package notes --name <name>"), "{stderr}");
}

#[test]
fn a_table_of_a_package_that_is_gone_is_named_with_its_package() {
    let app = example_copy();
    let journal = app.path().join("packages/journal");
    copy_dir(&app.path().join("packages/notes"), &journal);
    std::fs::remove_file(journal.join("server.ts")).unwrap();
    for table in ["notes", "authors"] {
        rename_tables(&journal, &format!("notes_{table}"), &format!("journal_{table}"));
    }
    let data = tempfile::tempdir().unwrap();
    drop(start_app(app.path(), data.path()));
    std::fs::remove_dir_all(&journal).unwrap();
    let output = exit_output(&mut serve_command(app.path(), data.path()));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr
            .lines()
            .any(|l| l
                == "  the database has the table journal_notes, which the schema does not declare (no package `journal` is installed)"),
        "{stderr}"
    );
    assert!(!stderr.contains("--package journal"), "{stderr}");
}

#[test]
fn dev_user_without_the_insecure_flag_is_an_argument_error() {
    let base = ["serve", "--app", EXAMPLE, "--data", "/tmp/unused", "--port", "0"];
    let alice = test_id("alice");
    let output = exit_output(&mut ferrobase(&[&base[..], &["--dev-user", &alice]].concat()));
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--dev-user needs --insecure-dev-auth"), "{stderr}");
    let output = exit_output(&mut ferrobase(&[&base[..], &["--insecure-dev-auth", "--dev-user", ""]].concat()));
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("a user id cannot be empty"));
}

#[tokio::test]
async fn dev_users_are_added_once_and_a_hello_by_a_user_that_is_not_in_users_is_refused() {
    let data = tempfile::tempdir().unwrap();
    let server = start_on(data.path());
    let (mut alice, _) = dev_connect(server.port(), &test_id("alice"), None).await;
    let note = |id: &str, owner: &str| json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id(id), "title": "x", "private": false, "owner": test_id(owner)}}]);
    let ok = alice.write("w1", note("n1", "alice")).await;
    assert_eq!(ok["ok"], true, "{ok}");
    // The create rule needs the owner to be the caller, so a note of a user that is not in `users` cannot
    // be written any more: the hello of that user is refused.
    let mut carol = Client::connect_raw(server.port()).await;
    carol.send(json!({"t": "hello", "protocol": 6, "userId": test_id("carol")})).await;
    assert_eq!(carol.next().await["code"], "unknown_user");
    drop((alice, carol, server));
    // A second start with the same users adds none and keeps the note.
    let again = start_on(data.path());
    let (mut bob, _) = dev_connect(again.port(), &test_id("bob"), None).await;
    bob.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    assert_eq!(bob.next().await["rows"][0]["id"], test_id("n1"));
    drop((bob, again));
    let conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
    let users: Vec<String> =
        conn.prepare("SELECT id FROM users ORDER BY id").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(users, [test_id("alice"), test_id("bob")]);
}

/// The id and role of each user, read from the database file of a server that has stopped.
fn roles(data: &Path) -> Vec<(String, String)> {
    let conn = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
    conn.prepare("SELECT id, role FROM users ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The pairs of the test id of each user name and its role.
fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(name, role)| (test_id(name), (*role).to_string())).collect()
}

/// The `--dev-user` value that gives the user `name` (its test id) the role `role`.
fn with_role(name: &str, role: &str) -> String {
    format!("{}:{role}", test_id(name))
}

/// Starts the example on `data` with more `--dev-user` flags, then stops it.
fn start_and_stop(data: &Path, more: &[&str]) {
    drop(start_app_with(Path::new(EXAMPLE), data, more));
}

/// `id:role` creates the user with the role, or sets the role of an existing user. A bare id never
/// changes a role: it adds a missing user with the default role `member` and leaves an existing one.
#[tokio::test]
async fn a_dev_user_with_a_role_creates_or_sets_it_and_a_bare_id_never_changes_a_role() {
    let data = tempfile::tempdir().unwrap();
    let server = start_app_with(Path::new(EXAMPLE), data.path(), &["--dev-user", &with_role("carol", "admin")]);
    let (mut carol, _) = dev_connect(server.port(), &test_id("carol"), None).await;
    let own = json!({"id": {"_eq": test_id("carol")}});
    carol.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": own})).await;
    let snapshot = carol.next().await;
    let row = json!({
        "id": test_id("carol"), "name": "", "role": "admin", "email": null, "username": null,
        "email_verified": false, "disabled": false, "superuser": false, "_version": 1
    });
    assert_eq!(snapshot["rows"], json!([row]), "{snapshot}");
    drop((carol, server));
    assert_eq!(roles(data.path()), pairs(&[("alice", "member"), ("bob", "member"), ("carol", "admin")]));

    start_and_stop(data.path(), &["--dev-user", &test_id("carol")]);
    assert_eq!(roles(data.path()), pairs(&[("alice", "member"), ("bob", "member"), ("carol", "admin")]), "a bare id keeps the role");

    start_and_stop(data.path(), &["--dev-user", &with_role("carol", "member"), "--dev-user", &with_role("alice", "admin")]);
    assert_eq!(roles(data.path()), pairs(&[("alice", "admin"), ("bob", "member"), ("carol", "member")]));
    let conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
    let version: i64 = conn.query_row("SELECT _version FROM users WHERE id = ?1", [test_id("carol")], |r| r.get(0)).unwrap();
    assert_eq!(version, 2, "a changed role raises the version of the row");
}

#[test]
fn a_dev_user_with_a_bad_role_or_two_roles_for_one_id_is_an_argument_error() {
    let long = with_role("alice", &"a".repeat(33));
    let (upper, empty, digit) = (with_role("alice", "Admin"), with_role("alice", ""), with_role("alice", "1st"));
    let (two_colons, admin, member) =
        (format!("team:{}", with_role("alice", "admin")), with_role("alice", "admin"), with_role("alice", "member"));
    let cases: [(&[&str], &str); 6] = [
        (&["--dev-user", &upper], "[a-z][a-z0-9_]*"),
        (&["--dev-user", &empty], "[a-z][a-z0-9_]*"),
        (&["--dev-user", &digit], "[a-z][a-z0-9_]*"),
        (&["--dev-user", &long], "32"),
        (&["--dev-user", &two_colons], "cannot contain"),
        (&["--dev-user", &admin, "--dev-user", &member], "two roles"),
    ];
    // A missing app: an argument that clap wrongly accepted ends in exit 1 at once, not in a server that runs.
    let data = tempfile::tempdir().unwrap();
    let missing = data.path().join("no-app");
    for (more, needle) in cases {
        let mut args = vec![
            "serve",
            "--app",
            missing.to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "--port",
            "0",
            "--insecure-dev-auth",
        ];
        args.extend_from_slice(more);
        let output = exit_output(&mut ferrobase(&args));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{more:?}: {stderr}");
        assert!(stderr.contains("--dev-user") && stderr.contains(needle), "{more:?}: {stderr}");
    }
    // The same id twice with the same role is not a conflict.
    start_and_stop(data.path(), &["--dev-user", &with_role("carol", "admin"), "--dev-user", &with_role("carol", "admin")]);
    assert_eq!(roles(data.path())[2], (test_id("carol"), "admin".to_string()));
}

/// A data directory of a binary before roles: only core's `0001_users.sql` is applied, with users in it.
#[test]
fn a_data_directory_with_the_first_core_migration_only_gets_the_role_at_start() {
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(data.path().join("db")).unwrap();
    let mut conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
    let core = ferrobase::core_package::migrations();
    let first = ferrobase_migrate::PackageMigrations { package: core.package, files: core.files[..1].to_vec() };
    ferrobase_migrate::up(&mut conn, &[first]).unwrap();
    for name in ["dave", "erin"] {
        conn.execute("INSERT INTO users (id) VALUES (?1)", [test_id(name)]).unwrap();
    }
    drop(conn);

    start_and_stop(data.path(), &[]);
    let all_members = pairs(&[("alice", "member"), ("bob", "member"), ("dave", "member"), ("erin", "member")]);
    assert_eq!(roles(data.path()), all_members);
    let status = ferrobase(&["migrate", "status", "--app", EXAMPLE, "--data", data.path().to_str().unwrap(), "--json"]).output().unwrap();
    let json: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(json["packages"][0]["package"], "core");
    let applied: Vec<&str> = json["packages"][0]["applied"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(applied, ["0001_users.sql", "0002_role.sql", "0003_seq.sql", "0004_users_auth.sql"]);

    start_and_stop(data.path(), &["--dev-user", &with_role("dave", "admin")]);
    assert_eq!(roles(data.path()), pairs(&[("alice", "member"), ("bob", "member"), ("dave", "admin"), ("erin", "member")]));
}

fn meta(data: &Path, key: &str) -> Option<i64> {
    let conn = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
    conn.query_row("SELECT value FROM _meta WHERE key = ?1", [key], |r| r.get(0)).ok()
}

fn note_seqs(data: &Path) -> Vec<(String, i64)> {
    let conn = ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap();
    conn.prepare("SELECT id, _seq FROM notes_notes ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The insert of the note with the test id of `id`, owned by the user with the test id of `owner`.
fn note(id: &str, owner: &str) -> serde_json::Value {
    json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id(id), "title": "x", "private": false, "owner": test_id(owner)}}])
}

/// A data directory of a binary of part 1b: the core and example migrations of that time, rows, and a
/// `_meta` with `seq` 5 and no horizon. At start the later migrations run, the `_seq` migrations among them: the
/// old rows get 0, and the horizon is the sequence number at that start, so no delta crosses the migration.
#[tokio::test]
async fn a_data_directory_of_part_1b_starts_after_the_seq_migration_with_old_rows_at_0_and_the_horizon_at_its_number() {
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(data.path().join("db")).unwrap();
    let mut conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
    let core = ferrobase::core_package::migrations();
    let core_1b = ferrobase_migrate::PackageMigrations { package: core.package, files: core.files[..2].to_vec() };
    let notes = ferrobase_migrate::PackageMigrations::from_dir(
        ferrobase_data::PackageName::parse("notes").unwrap(),
        &Path::new(EXAMPLE).join("packages/notes/migrations"),
    )
    .unwrap();
    let notes_1b = ferrobase_migrate::PackageMigrations { package: notes.package, files: notes.files[..1].to_vec() };
    ferrobase_migrate::up(&mut conn, &[core_1b, notes_1b]).unwrap();
    conn.execute_batch(
        "CREATE TABLE _meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
         INSERT INTO _meta (key, value) VALUES ('seq', 5), ('database_id', 7);",
    )
    .unwrap();
    for user in [test_id("alice"), test_id("bob")] {
        conn.execute("INSERT INTO users (id) VALUES (?1)", [user]).unwrap();
    }
    for (id, title, private, owner) in [(test_id("old1"), "a", 0, test_id("alice")), (test_id("old2"), "b", 1, test_id("bob"))] {
        conn.execute(
            "INSERT INTO notes_notes (id, title, private, owner) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![id, title, private, owner],
        )
        .unwrap();
    }
    drop(conn);

    let server = start_on(data.path());
    let (mut alice, _) = dev_connect(server.port(), &test_id("alice"), None).await;
    let written = alice.write("w1", note("new1", "alice")).await;
    assert_eq!((written["ok"].clone(), written["seq"].clone()), (json!(true), json!(6)), "{written}");
    drop((alice, server));
    assert_eq!(note_seqs(data.path()), [(test_id("new1"), 6), (test_id("old1"), 0), (test_id("old2"), 0)]);
    assert_eq!(meta(data.path(), "horizon"), Some(5));
    assert_eq!(meta(data.path(), "database_id"), Some(7));
    let status = ferrobase(&["migrate", "status", "--app", EXAMPLE, "--data", data.path().to_str().unwrap(), "--json"]).output().unwrap();
    let json: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    let applied = |package: usize| -> Vec<String> {
        json["packages"][package]["applied"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(applied(0), ["0001_users.sql", "0002_role.sql", "0003_seq.sql", "0004_users_auth.sql"]);
    assert_eq!(applied(1), ["0001_init.sql", "0002_seq.sql", "0003_authors.sql", "0004_search.sql"]);
}

/// The dev users are written with `with_writer`, which gives no `_seq` and no tombstone: when they add
/// or change a row, the horizon rises to the current number, and every client takes snapshots.
#[tokio::test]
async fn dev_users_that_add_or_change_a_row_raise_the_horizon_and_others_do_not() {
    let data = tempfile::tempdir().unwrap();
    let server = start_on(data.path());
    let (mut alice, _) = dev_connect(server.port(), &test_id("alice"), None).await;
    assert_eq!(alice.write("w1", note("n1", "alice")).await["seq"], 1);
    drop((alice, server));
    assert_eq!(meta(data.path(), "horizon"), Some(0));
    start_and_stop(data.path(), &[]);
    assert_eq!(meta(data.path(), "horizon"), Some(0), "the same users change no row");
    start_and_stop(data.path(), &["--dev-user", &test_id("carol")]);
    assert_eq!(meta(data.path(), "horizon"), Some(1), "a new user");
    let server = start_on(data.path());
    let (mut alice, _) = dev_connect(server.port(), &test_id("alice"), None).await;
    assert_eq!(alice.write("w2", note("n2", "alice")).await["seq"], 2);
    drop((alice, server));
    start_and_stop(data.path(), &["--dev-user", &with_role("alice", "admin")]);
    assert_eq!(meta(data.path(), "horizon"), Some(2), "a changed role");
}

#[test]
fn a_retention_of_0_days_is_a_usage_error_and_1_day_starts() {
    let data = tempfile::tempdir().unwrap();
    for flag in ["--tombstone-retention-days", "--write-key-retention-days"] {
        for bad in ["0", "-1", "x"] {
            let output = exit_output(serve_command(Path::new(EXAMPLE), data.path()).arg(format!("{flag}={bad}")));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(2), "{flag} {bad}: {stderr}");
            assert!(stderr.contains(flag) && !stderr.contains("unexpected argument"), "{flag} {bad}: {stderr}");
        }
    }
    start_and_stop(data.path(), &["--tombstone-retention-days", "1", "--write-key-retention-days", "30"]);
}

#[test]
fn a_negative_or_text_aggregate_interval_is_a_usage_error() {
    let data = tempfile::tempdir().unwrap();
    let flag = "--aggregate-interval-ms";
    for bad in ["-1", "x", "0.5"] {
        let output = exit_output(serve_command(Path::new(EXAMPLE), data.path()).arg(format!("{flag}={bad}")));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{bad}: {stderr}");
        assert!(stderr.contains(flag) && !stderr.contains("unexpected argument"), "{bad}: {stderr}");
    }
}

/// Starts the example with `--aggregate-interval-ms <interval>`, makes alice's aggregate of the notes live,
/// writes a note, and returns the client after the write's `commit` frame.
async fn live_count_after_a_write(data: &Path, interval: &str) -> (Server, Client) {
    let server = start_app_with(Path::new(EXAMPLE), data, &["--aggregate-interval-ms", interval]);
    let (mut alice, _) = dev_connect(server.port(), &test_id("alice"), None).await;
    alice.send(json!({"t": "agg", "id": "a1", "collection": "notes/notes", "where": null, "measures": [{"fn": "count", "as": "n"}]})).await;
    let snapshot = alice.next().await;
    assert_eq!(snapshot["groups"], json!([{"key": [], "values": {"n": 0}}]), "{snapshot}");
    let written = alice.write("w1", note("n1", "alice")).await;
    assert_eq!(written["ok"], true, "{written}");
    assert_eq!(alice.next().await, json!({"t": "commit", "seq": written["seq"]}));
    (server, alice)
}

/// The hidden flag reaches the hub: with 0 the aggregate's change comes after the write; with an hour no
/// change comes in a second (the default of 250 ms would send it).
#[tokio::test]
async fn the_aggregate_interval_flag_sets_the_time_between_the_queries_of_an_aggregate() {
    let data = tempfile::tempdir().unwrap();
    let (server, mut alice) = live_count_after_a_write(data.path(), "0").await;
    let change = alice.next().await;
    assert_eq!(
        (change["t"].as_str(), change["upserts"].clone()),
        (Some("aggChange"), json!([{"key": [], "values": {"n": 1}}])),
        "{change}"
    );
    drop((alice, server));

    let data = tempfile::tempdir().unwrap();
    let (server, mut alice) = live_count_after_a_write(data.path(), "3600000").await;
    alice.expect_none(std::time::Duration::from_secs(1)).await;
    drop((alice, server));
}

#[test]
fn serve_reports_a_server_ts_that_throws_at_load() {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/server.ts"), "throw new Error('boom at load')\nexport default {}\n").unwrap();
    serve_fails(app.path(), 0, &["boom at load"]);
}

#[test]
fn serve_names_a_missing_import_of_a_server_ts() {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/server.ts"), "import './no-such-file'\nexport default {}\n").unwrap();
    serve_fails(app.path(), 0, &["no-such-file"]);
}

#[test]
fn serve_names_the_address_when_the_port_is_in_use() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    serve_fails(Path::new(EXAMPLE), port, &[&format!("127.0.0.1:{port}")]);
}

#[test]
fn serve_names_a_package_directory_that_is_not_a_valid_package_name() {
    let app = example_copy();
    std::fs::create_dir_all(app.path().join("packages/my_notes")).unwrap();
    serve_fails(app.path(), 0, &["my_notes"]);
}

const BUILDER: &str = "import { bool, collection, defineSchema, relation, text } from '@ferrobase/client/schema'\n";

/// Each needle must be on exactly one line of stderr, an `error: ` line: the error is printed once.
fn printed_once(stderr: &str, needles: &[&str]) {
    for needle in needles {
        let lines = stderr.lines().filter(|l| l.contains(needle)).count();
        assert!(stderr.lines().any(|l| l.starts_with("error: ") && l.contains(needle)), "missing {needle:?} in: {stderr}");
        assert_eq!(lines, 1, "{needle:?} must be printed once: {stderr}");
    }
}

/// `serve` and `build` of `app` both fail and name each needle once, and `serve` prints no ready line.
fn serve_and_build_fail(app: &Path, needles: &[&str]) {
    let data = tempfile::tempdir().unwrap();
    let output = exit_output(&mut serve_command(app, data.path()));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
    printed_once(&stderr, needles);

    let out = tempfile::tempdir().unwrap();
    let output = ferrobase(&["build", "--app", app.to_str().unwrap(), "--out", out.path().to_str().unwrap()]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    printed_once(&stderr, needles);
}

#[test]
fn a_schema_that_reads_the_clock_stops_serve_and_build_with_the_file_and_pure() {
    let app = example_copy();
    let schema = app.path().join("packages/notes/schema.ts");
    let source = std::fs::read_to_string(&schema).unwrap();
    // An unused `export const made = Date.now()` would be dropped by the bundler: it has no effect.
    std::fs::write(&schema, format!("{source}\nglobalThis.made = Date.now()\n")).unwrap();
    serve_and_build_fail(app.path(), &["packages/notes/schema.ts", "a schema must be pure"]);
}

#[test]
fn a_relation_to_a_missing_collection_stops_serve_and_build_with_the_collection_and_field() {
    let app = example_copy();
    std::fs::write(
        app.path().join("packages/notes/schema.ts"),
        format!(
            "{BUILDER}export default defineSchema({{ notes: collection({{ fields: {{ title: text({{ required: true }}), private: bool({{ required: true }}), owner: text({{ required: true }}), folder: relation('folders') }} }}) }})\n"
        ),
    )
    .unwrap();
    serve_and_build_fail(app.path(), &["\"notes/notes\"", "\"folder\"", "\"folders\""]);
}

#[test]
fn an_invalid_collection_name_stops_serve_and_build_with_the_file_and_the_name() {
    let app = example_copy();
    std::fs::create_dir_all(app.path().join("packages/bad")).unwrap();
    std::fs::write(
        app.path().join("packages/bad/schema.ts"),
        format!("{BUILDER}export default defineSchema({{ 'Bad-Name': collection({{ fields: {{}} }}) }})\n"),
    )
    .unwrap();
    serve_and_build_fail(app.path(), &["packages/bad/schema.ts", "Bad-Name"]);
}

#[test]
fn a_schema_import_that_is_not_allowed_stops_serve_and_build_with_the_file_and_the_import() {
    let app = example_copy();
    let schema = app.path().join("packages/notes/schema.ts");
    let source = std::fs::read_to_string(&schema).unwrap();
    std::fs::write(&schema, format!("import 'react'\n{source}")).unwrap();
    serve_and_build_fail(app.path(), &["packages/notes/schema.ts", "\"react\""]);
}

#[test]
fn hooks_for_a_collection_that_the_schema_does_not_declare_stop_serve_and_build() {
    let app = example_copy();
    std::fs::write(
        app.path().join("packages/notes/server.ts"),
        "import { defineHooks } from 'ferrobase:server'\nexport default defineHooks({ tasks: { beforeCreate: (row) => row } })\n",
    )
    .unwrap();
    serve_and_build_fail(app.path(), &["packages/notes/server.ts", "\"tasks\""]);
}

#[test]
fn a_schema_json_beside_schema_ts_is_ignored() {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/schema.json"), "this is not json").unwrap();
    let data = tempfile::tempdir().unwrap();
    let _server = start_app(app.path(), data.path());
}

/// A raw HTTP request, because a client library cleans up `..` before it sends the path.
fn raw_get(server: &Server, path: &str) -> (u16, String, String) {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    write!(stream, "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, head.to_string(), body.to_string())
}

#[test]
fn a_path_never_leaves_the_web_directory() {
    let (server, _data) = start();
    let index = ureq::get(&format!("{}/", server.url)).call().unwrap().into_string().unwrap();
    for path in ["/../db/data.sqlite", "/%2e%2e/db/data.sqlite", "//etc/passwd", "/..%2fdb/data.sqlite"] {
        let (status, _, body) = raw_get(&server, path);
        assert!(!body.starts_with("SQLite format"), "{path} gave the database");
        assert!(!body.contains("root:"), "{path} gave a system file");
        assert!((status == 404 && body.is_empty()) || (status == 200 && body == index), "{path}: {status} {body:?}");
    }
}

#[test]
fn the_index_page_is_no_cache_and_a_hashed_asset_is_immutable() {
    let (server, _data) = start();
    let index = ureq::get(&format!("{}/", server.url)).call().unwrap().into_string().unwrap();
    let script = index.split("src=\"").nth(1).unwrap().split('"').next().unwrap().to_string();
    let asset = ureq::get(&format!("{}{script}", server.url)).call().unwrap();
    assert_eq!(asset.header("Cache-Control"), Some("public, max-age=31536000, immutable"));
    assert_eq!(ureq::get(&format!("{}/", server.url)).call().unwrap().header("Cache-Control"), Some("no-cache"));
}

#[tokio::test]
async fn a_write_through_the_websocket_runs_the_typescript_hook() {
    let (server, _data) = start();
    let (mut alice, _) = dev_connect(server.port(), &test_id("alice"), None).await;

    let note = |id: &str, title: &str| json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id(id), "title": title, "private": false, "owner": test_id("alice")}}]);

    let ok = alice.write("w1", note("n1", "  padded  ")).await;
    assert_eq!(ok["ok"], true, "{ok}");

    alice.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    let snapshot = loop {
        let message = alice.next().await;
        if message["t"] == "snapshot" {
            break message;
        }
    };
    assert_eq!(snapshot["rows"][0]["title"], "padded");

    let rejected = alice.write("w2", note("n2", "   ")).await;
    assert_eq!(rejected["ok"], false);
    assert_eq!(rejected["error"]["code"], "hook_rejected");
    assert_eq!(rejected["error"]["message"], "A note needs a title");
}

/// Two packages with a collection named `notes`: the example's, with its hook, and `journal`'s, with none.
#[tokio::test]
async fn a_hook_runs_only_for_the_collection_of_its_own_package() {
    let app = example_copy();
    let journal = app.path().join("packages/journal");
    copy_dir(&app.path().join("packages/notes"), &journal);
    std::fs::remove_file(journal.join("server.ts")).unwrap();
    for table in ["notes", "authors"] {
        rename_tables(&journal, &format!("notes_{table}"), &format!("journal_{table}"));
    }
    let data = tempfile::tempdir().unwrap();
    let server = start_app(app.path(), data.path());
    let (mut alice, _) = dev_connect(server.port(), &test_id("alice"), None).await;
    for collection in ["notes/notes", "journal/notes"] {
        let row = json!({"id": test_id("n1"), "title": "  padded  ", "private": false, "owner": test_id("alice")});
        let ok = alice.write(collection, json!([{"op": "insert", "collection": collection, "row": row}])).await;
        assert_eq!(ok["ok"], true, "{ok}");
        alice.send(json!({"t": "sub", "id": collection, "collection": collection, "where": null})).await;
        let snapshot = loop {
            let message = alice.next().await;
            if message["t"] == "snapshot" {
                break message;
            }
        };
        let expected = if collection == "notes/notes" { "padded" } else { "  padded  " };
        assert_eq!(snapshot["rows"][0]["title"], expected, "{collection}");
    }
}

#[tokio::test]
async fn a_second_server_on_the_same_data_directory_refuses_to_start() {
    let (first, data) = start();
    let output = exit_output(&mut serve_command(Path::new(EXAMPLE), data.path()));
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
    let stderr = String::from_utf8_lossy(&output.stderr);
    let data_dir = data.path().to_str().unwrap();
    assert!(stderr.lines().any(|l| l.starts_with("error: ") && l.contains(data_dir) && l.contains("another ferrobase server")), "{stderr}");

    // The first server still serves its page and takes a write.
    let index = ureq::get(&format!("{}/", first.url)).call().unwrap().into_string().unwrap();
    assert!(index.contains("<script type=\"module\""));
    let script = index.split("src=\"").nth(1).unwrap().split('"').next().unwrap().to_string();
    assert!(ureq::get(&format!("{}{script}", first.url)).call().is_ok(), "the first server's assets are still there");
    let (mut alice, _) = dev_connect(first.port(), &test_id("alice"), None).await;
    let ok = alice
        .write(
            "w1",
            json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n1"), "title": "x", "private": false, "owner": test_id("alice")}}]),
        )
        .await;
    assert_eq!(ok["ok"], true, "{ok}");

    // When the first server stops, the lock goes with it.
    drop(alice);
    drop(first);
    let third = start_on(data.path());
    let (mut bob, _) = dev_connect(third.port(), &test_id("bob"), None).await;
    bob.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    assert_eq!(bob.next().await["rows"][0]["id"], test_id("n1"));
}

fn build_fails(app: &Path, needles: &[&str]) {
    let out = tempfile::tempdir().unwrap();
    let output = ferrobase(&["build", "--app", app.to_str().unwrap(), "--out", out.path().to_str().unwrap()]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    for needle in needles {
        assert!(stderr.lines().any(|l| l.starts_with("error: ") && l.contains(needle)), "missing {needle:?} in: {stderr}");
    }
}

#[test]
fn build_names_a_missing_import_of_a_server_ts() {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/server.ts"), "import './no-such-file'\nexport default {}\n").unwrap();
    build_fails(app.path(), &["no-such-file"]);
}

#[test]
fn build_reports_a_server_ts_that_throws_at_load_or_has_a_wrong_export() {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/server.ts"), "throw new Error('boom at load')\nexport default {}\n").unwrap();
    build_fails(app.path(), &["boom at load"]);
    std::fs::write(app.path().join("packages/notes/server.ts"), "export default 42\n").unwrap();
    build_fails(app.path(), &["defineHooks"]);
}

/// Three broken forms of `app/index.tsx`, with what stderr must name for each.
fn broken_index_pages() -> Vec<(&'static str, String, Vec<&'static str>)> {
    let index = std::fs::read_to_string(Path::new(EXAMPLE).join("app/index.tsx")).unwrap();
    vec![
        ("a syntax error", format!("{index}\nconst = ;\n"), vec!["index.tsx"]),
        (
            "an unknown package",
            format!("import missingPackage from 'no-such-pkg'\n{index}\nexport const probe = missingPackage\n"),
            vec!["index.tsx", "no-such-pkg"],
        ),
        (
            "a missing relative file",
            format!("import missingFile from './no-such-file'\n{index}\nexport const probe = missingFile\n"),
            vec!["index.tsx", "no-such-file"],
        ),
    ]
}

#[test]
fn serve_stops_on_a_web_build_error_and_names_the_file() {
    for (case, page, needles) in broken_index_pages() {
        let app = example_copy();
        std::fs::write(app.path().join("app/index.tsx"), page).unwrap();
        eprintln!("case: {case}");
        serve_fails(app.path(), 0, &needles);
    }
}

/// A web build error of `serve` names an import with an escape sequence and a right-to-left override. The `error:`
/// line has both escaped, and no line of stderr has them raw.
#[test]
fn serve_escapes_the_control_and_format_characters_of_a_build_error() {
    let app = example_copy();
    let index = std::fs::read_to_string(Path::new(EXAMPLE).join("app/index.tsx")).unwrap();
    let page = format!("import missingFile from './no\u{1b}[31m\u{202e}-file'\n{index}\nexport const probe = missingFile\n");
    std::fs::write(app.path().join("app/index.tsx"), page).unwrap();
    let data = tempfile::tempdir().unwrap();
    let output = exit_output(
        ferrobase(&["serve", "--app", app.path().to_str().unwrap(), "--data", data.path().to_str().unwrap(), "--port", "0"])
            .args(["--public-url", PUBLIC_URL, "--insecure-dev-auth"])
            .args(dev_users()),
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.lines().any(|l| l.starts_with("error: ") && l.contains(r"./no\u{1b}[31m\u{202e}-file")),
        "no escaped error line in: {stderr}"
    );
    assert!(!stderr.contains('\u{1b}') && !stderr.contains('\u{202e}'), "a raw character in: {stderr:?}");
}

#[test]
fn build_stops_on_a_web_build_error_and_names_the_file() {
    for (case, page, needles) in broken_index_pages() {
        let app = example_copy();
        std::fs::write(app.path().join("app/index.tsx"), page).unwrap();
        eprintln!("case: {case}");
        build_fails(app.path(), &needles);
    }
}

/// Starts `serve` on the example with `extra` arguments and waits for its ready line.
fn start_with(data: &Path, extra: &[&str]) -> Server {
    let mut child = serve_command(Path::new(EXAMPLE), data).args(extra).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).expect(&line);
    assert_eq!(ready["event"], "ready");
    Server { child, url: ready["url"].as_str().unwrap().to_string() }
}

fn map_files(web: &Path) -> Vec<String> {
    let mut maps: Vec<String> = std::fs::read_dir(web.join("assets"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".map"))
        .collect();
    maps.sort();
    maps
}

#[test]
fn serve_publishes_no_source_maps_unless_asked() {
    let data = tempfile::tempdir().unwrap();
    let server = start_with(data.path(), &[]);
    assert_eq!(map_files(&data.path().join("web")), Vec::<String>::new());
    let index = ureq::get(&format!("{}/", server.url)).call().unwrap().into_string().unwrap();
    assert!(!index.contains("sourceMappingURL"));
    let script = index.split("src=\"").nth(1).unwrap().split('"').next().unwrap().to_string();
    let code = ureq::get(&format!("{}{script}", server.url)).call().unwrap().into_string().unwrap();
    assert!(!code.contains("sourceMappingURL"), "no map comment in the entry");
    let missing = ureq::get(&format!("{}{script}.map", server.url)).call();
    assert!(matches!(missing, Err(ureq::Error::Status(404, _))));
}

#[test]
fn serve_with_source_maps_serves_the_maps_with_the_source_text_of_the_client_modules() {
    let data = tempfile::tempdir().unwrap();
    let server = start_with(data.path(), &["--source-maps"]);
    let maps = map_files(&data.path().join("web"));
    assert!(!maps.is_empty());
    let map = ureq::get(&format!("{}/assets/{}", server.url, maps[0])).call().unwrap().into_string().unwrap();
    let map: serde_json::Value = serde_json::from_str(&map).unwrap();
    assert!(map["sourcesContent"].as_array().is_some_and(|c| !c.is_empty()), "a served map holds source text");
    let help = ferrobase(&["serve", "--help"]).output().unwrap();
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(help.contains("--source-maps") && help.contains("public"), "{help}");
}

/// Starts `serve` of `app` on `data`, waits for its ready line, stops it, and gives its log (stderr).
fn log_of_a_start(app: &Path, data: &Path) -> String {
    let mut child = serve_command(app, data).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready");
    child.kill().unwrap();
    String::from_utf8_lossy(&child.wait_with_output().unwrap().stderr).into_owned()
}

/// The files below `dir`, at any depth.
fn files_below(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(files_below(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// `serve` builds the web app with the React Compiler cache in `<data>/cache`, logs what the compiler did, and the
/// next start reads the entries.
#[test]
fn serve_fills_the_cache_of_its_data_directory() {
    let app = tempfile::tempdir().unwrap();
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-build/tests/fixture-react-compiler"), app.path());
    std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.path().join("node_modules")).unwrap();
    let data = tempfile::tempdir().unwrap();
    let log = log_of_a_start(app.path(), data.path());
    let cache = data.path().join("cache");
    assert_eq!(files_below(&cache.join("react-compiler")).len(), 4, "{log}");
    assert!(cache.join("CACHEDIR.TAG").is_file());
    let line = log.lines().find(|l| l.contains("react compiler")).unwrap_or_else(|| panic!("no log line of the compiler: {log}"));
    for field in ["state=on", "compiled_files=3", "skipped_functions=1", "cache_hits=0", "cache_misses=4"] {
        assert!(line.contains(field), "{field} is not in: {line}");
    }
    let again = log_of_a_start(app.path(), data.path());
    let line = again.lines().find(|l| l.contains("react compiler")).unwrap_or_else(|| panic!("no log line of the compiler: {again}"));
    assert!(line.contains("cache_hits=4") && line.contains("cache_misses=0"), "{line}");
}

/// A copy of the React Compiler fixture of the build crate in `app`, with the example's `node_modules`.
fn compiler_app_in(app: &Path) {
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-build/tests/fixture-react-compiler"), app);
    std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.join("node_modules")).unwrap();
}

/// A data directory with mode 0700, as `serve` wants it (auth spec 1, review 11 item 2): a temporary directory can
/// have another mode under some umask, and `serve` then sets 0700 with one more warning.
fn private_data_dir() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt as _;
    let data = tempfile::tempdir().unwrap();
    std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    data
}

/// Removes the group and other bits below `dir`, as `serve` does at start (review 12, item 6), so that a test that
/// counts the warnings of a start sees no warning of that fix for the files that the test wrote.
fn make_private(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            make_private(&path);
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(meta.permissions().mode() & 0o7700)).unwrap();
    }
}

/// The `WARN` lines of a log, except the warning of each start that mail is captured (auth spec 15.1), which the
/// function checks is there one time.
fn warnings_of(log: &str) -> Vec<&str> {
    let (mail, others): (Vec<&str>, Vec<&str>) =
        log.lines().filter(|l| l.contains(" WARN ")).partition(|l| l.contains("mail is captured, not sent"));
    assert_eq!(mail.len(), 1, "one warning that mail is captured: {log}");
    others
}

/// Asserts that `log` has one warning, the refused cache with its code and its reason, and that the build ran with
/// no cache (the compiler on, no entry read or written).
fn assert_one_cache_warning(log: &str, reason: &str) {
    let warnings = warnings_of(log);
    assert_eq!(warnings.len(), 1, "{log}");
    assert!(warnings[0].contains("code=cache_dir_invalid") && warnings[0].contains(reason), "{log}");
    let line = log.lines().find(|l| l.contains("react compiler")).unwrap_or_else(|| panic!("no log line of the compiler: {log}"));
    for field in ["state=on", "compiled_files=3", "cache_hits=0", "cache_misses=0"] {
        assert!(line.contains(field), "{field} is not in: {line}");
    }
}

/// A file at `<data>/cache` does not stop `serve`: one warning, and the build runs with no cache.
#[test]
fn serve_starts_with_no_cache_when_a_file_is_at_the_cache_place() {
    let app = tempfile::tempdir().unwrap();
    compiler_app_in(app.path());
    let data = private_data_dir();
    std::fs::write(data.path().join("cache"), "a file").unwrap();
    make_private(data.path());
    let log = log_of_a_start(app.path(), data.path());
    assert_one_cache_warning(&log, "it is a file, not a directory");
    assert_eq!(std::fs::read_to_string(data.path().join("cache")).unwrap(), "a file");
}

/// A data directory whose `cache` is a place that the cache check refuses and the output check does not (the app
/// directory itself: `--app <dir>/cache --data <dir>`) does not stop `serve`: one warning, and the build runs with no
/// cache, so nothing is written into the app. (A data directory inside a source directory of the app, as `public/`
/// or `node_modules/`, is refused for the web output `<data>/web` before the cache, as before the cache existed.)
#[test]
fn serve_starts_with_no_cache_when_the_cache_place_is_refused() {
    let data = private_data_dir();
    let app = data.path().join("cache");
    compiler_app_in(&app);
    make_private(data.path());
    let log = log_of_a_start(&app, data.path());
    assert_one_cache_warning(&log, "it is the app directory or around it");
    assert!(!app.join("react-compiler").exists() && !app.join("CACHEDIR.TAG").exists(), "{log}");
}

/// The `ready` of a `hello` from alice.
async fn ready_of_alice(server: &Server) -> serde_json::Value {
    let mut client = Client::connect_raw(server.port()).await;
    client.send(json!({"t": "hello", "protocol": 6, "userId": test_id("alice")})).await;
    let ready = client.next().await;
    assert_eq!(ready["t"], "ready", "{ready}");
    ready
}

/// The schema version hashes the compiled schemas and the ledger, which do not change at a restart or between
/// two data directories; the session also holds the database id, which differs between data directories.
#[tokio::test]
async fn the_schema_version_and_the_session_of_ready_are_stable_across_a_restart() {
    let data = tempfile::tempdir().unwrap();
    let first = ready_of_alice(&start_on(data.path())).await;
    let version = first["schemaVersion"].as_str().unwrap();
    assert!(version.len() == 32 && version.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{first}");
    let again = ready_of_alice(&start_on(data.path())).await;
    assert_eq!((again["schemaVersion"].clone(), again["session"].clone()), (first["schemaVersion"].clone(), first["session"].clone()));
    let other = tempfile::tempdir().unwrap();
    let elsewhere = ready_of_alice(&start_on(other.path())).await;
    assert_eq!(elsewhere["schemaVersion"], first["schemaVersion"]);
    assert_ne!(elsewhere["session"], first["session"]);
}

// ---- The limits of the sync server (spec section 10) ----

#[tokio::test]
async fn allow_origin_lets_that_origin_in_and_refuses_a_look_alike_and_the_local_origins_stay() {
    let data = tempfile::tempdir().unwrap();
    let server = start_app_with(
        Path::new(EXAMPLE),
        data.path(),
        &["--allow-origin", "https://app.example.com", "--allow-origin", "http://other.example:8080"],
    );
    let port = server.port();
    let status = |origin: Option<&str>| {
        let origin = origin.map(str::to_string);
        async move { Client::try_connect_raw(port, origin.as_deref()).await.map(|_| ()) }
    };
    assert_eq!(status(Some("https://app.example.com")).await, Ok(()));
    assert_eq!(status(Some("http://other.example:8080")).await, Ok(()), "the flag can be repeated");
    assert_eq!(status(Some("https://app.example.com.evil.com")).await, Err(403));
    assert_eq!(status(Some("https://app.example.com:8443")).await, Err(403));
    assert_eq!(status(Some("http://app.example.com")).await, Err(403));
    assert_eq!(status(Some("https://evil.example")).await, Err(403));
    assert_eq!(status(Some("http://localhost:4200")).await, Ok(()));
    assert_eq!(status(None).await, Ok(()), "a client that is not a browser sends no Origin");
}

/// A public URL that is not local, so that the rule for local origins cannot let its origin in.
const REMOTE_PUBLIC_URL: &str = "https://app.example.test:8443";

/// The owner's decision of 2026-12-10: React Native on Android sends the endpoint's own origin, so the origin of the
/// public URL may open a socket.
#[tokio::test]
async fn public_url_origin_is_accepted() {
    let data = tempfile::tempdir().unwrap();
    let server = start_command(&mut serve_command_public(Path::new(EXAMPLE), data.path(), REMOTE_PUBLIC_URL));
    assert_eq!(Client::try_connect_raw(server.port(), Some("https://app.example.test:8443")).await.map(|_| ()), Ok(()));
}

/// Only the exact origin of the public URL: another host, port or scheme, or a host that starts with it, is refused.
#[tokio::test]
async fn other_origin_is_refused() {
    let data = tempfile::tempdir().unwrap();
    let server = start_command(&mut serve_command_public(Path::new(EXAMPLE), data.path(), REMOTE_PUBLIC_URL));
    let port = server.port();
    for origin in
        ["https://evil.example.test", "https://app.example.test", "http://app.example.test:8443", "https://app.example.test:8443.evil.test"]
    {
        assert_eq!(Client::try_connect_raw(port, Some(origin)).await.map(|_| ()), Err(403), "{origin}");
    }
    // The positive control on the same server.
    assert_eq!(Client::try_connect_raw(port, Some("https://app.example.test:8443")).await.map(|_| ()), Ok(()));
}

/// `serve` with the example, the insecure flag and the dev users, but no `--public-url`.
fn serve_without_public_url(data: &Path) -> std::process::Command {
    let mut command = ferrobase(&["serve", "--app", EXAMPLE, "--data", data.to_str().unwrap(), "--port", "0", "--insecure-dev-auth"]);
    command.args(dev_users());
    command
}

#[test]
fn serve_needs_public_url() {
    let data = tempfile::tempdir().unwrap();
    let output = serve_without_public_url(data.path()).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--public-url") && stderr.contains("FERROBASE_HTTP_PUBLIC_URL"), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
    // The positive control: the variable in the process env gives it.
    let _server = start_command(serve_without_public_url(data.path()).env("FERROBASE_HTTP_PUBLIC_URL", PUBLIC_URL));
}

fn write_env_file(path: &Path, text: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn start_fails(command: &mut std::process::Command, needles: &[&str]) {
    // A start that does not fail must fail the test, not wait for an exit that never comes (review 12 round).
    let output = exit_output(command);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    for needle in needles {
        assert!(stderr.contains(needle), "missing {needle:?} in: {stderr}");
    }
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
}

/// The server-start part of the rules of the `.env` file (spec 24.1).
#[test]
fn env_file_at_start() {
    // `<data>/.env` gives a setting: here the public URL, so that the start needs no flag.
    let data = tempfile::tempdir().unwrap();
    write_env_file(&data.path().join(".env"), &format!("FERROBASE_HTTP_PUBLIC_URL={PUBLIC_URL}\n"), 0o600);
    drop(start_command(&mut serve_without_public_url(data.path())));
    // `--env-file` wins over `<data>/.env`, which is then not read: its wrong value stops nothing.
    let data = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    write_env_file(&data.path().join(".env"), "FERROBASE_AUTH_OTP_MINUTES=99\n", 0o600);
    let chosen = other.path().join("chosen.env");
    write_env_file(&chosen, &format!("FERROBASE_HTTP_PUBLIC_URL={PUBLIC_URL}\n"), 0o600);
    drop(start_command(serve_without_public_url(data.path()).args(["--env-file", chosen.to_str().unwrap()])));
    // The proof that the wrong value would stop the start: `<data>/.env` alone.
    start_fails(&mut serve_command(Path::new(EXAMPLE), data.path()), &["FERROBASE_AUTH_OTP_MINUTES", ".env file"]);
    // A `.env` in the app directory stops the start.
    let app = example_copy();
    let inside = app.path().join(".env");
    write_env_file(&inside, &format!("FERROBASE_HTTP_PUBLIC_URL={PUBLIC_URL}\n"), 0o600);
    let data = tempfile::tempdir().unwrap();
    start_fails(
        serve_command(app.path(), data.path()).args(["--env-file", inside.to_str().unwrap()]),
        &[inside.to_str().unwrap(), "app directory"],
    );
    // A `.env` that another user can read stops the start.
    let data = tempfile::tempdir().unwrap();
    let open = data.path().join(".env");
    write_env_file(&open, &format!("FERROBASE_HTTP_PUBLIC_URL={PUBLIC_URL}\n"), 0o644);
    start_fails(&mut serve_command(Path::new(EXAMPLE), data.path()), &[open.to_str().unwrap(), "0600"]);
}

/// Settings review 2: an environment variable that is not UTF-8 does not panic the start. A `FERROBASE_` one stops it
/// with a message that names it; another one is not read.
#[test]
fn env_values_that_are_not_utf8() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let not_utf8 = OsStr::from_bytes(b"\xff\xfe");
    let data = tempfile::tempdir().unwrap();
    start_fails(
        serve_command(Path::new(EXAMPLE), data.path()).env("FERROBASE_AUTH_OTP_MINUTES", not_utf8),
        &["FERROBASE_AUTH_OTP_MINUTES", "UTF-8"],
    );
    // The positive control: a variable of another program with the same value.
    drop(start_command(serve_command(Path::new(EXAMPLE), data.path()).env("OTHER_PROGRAM_VALUE", not_utf8)));
}

/// Settings review 7: the start, under the lock of the data directory, removes the temporary key files that a crash
/// left, and no other file.
#[test]
fn stale_temporary_key_files_are_removed_at_start() {
    let data = tempfile::tempdir().unwrap();
    for name in ["secret.key.new-0123456789abcdef", "secret.key.newer"] {
        std::fs::write(data.path().join(name), b"x").unwrap();
    }
    drop(start_command(&mut serve_command(Path::new(EXAMPLE), data.path())));
    assert!(!data.path().join("secret.key.new-0123456789abcdef").exists(), "a stale temporary key file was left");
    assert!(data.path().join("secret.key.newer").exists(), "another file was removed");
}

#[tokio::test]
async fn without_the_flag_only_the_local_origins_are_let_in() {
    let (server, _data) = start();
    assert_eq!(Client::try_connect_raw(server.port(), Some("https://app.example.com")).await.map(|_| ()), Err(403));
}

#[test]
fn a_bad_limit_or_origin_is_a_usage_error() {
    let data = tempfile::tempdir().unwrap();
    let missing = data.path().join("no-app");
    // The text of each is the reason that the value is refused, not only the name of the flag.
    let cases: [(&[&str], &str); 8] = [
        (&["--max-connections", "0"], "0 is not in 1.."),
        (&["--max-connections-per-user", "0"], "0 is not in 1.."),
        (&["--max-closing-sockets", "0"], "0 is not in 1.."),
        (&["--max-connections", "many"], "invalid digit"),
        (&["--allow-origin", "https://app.example.com/path"], "nothing else"),
        (&["--allow-origin", "*"], "starts with http"),
        (&["--allow-origin", "https://*.example.com"], "nothing else"),
        (&["--allow-origin", "app.example.com"], "starts with http"),
    ];
    for (more, needle) in cases {
        let mut args = vec![
            "serve",
            "--app",
            missing.to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "--port",
            "0",
            "--insecure-dev-auth",
        ];
        args.extend_from_slice(more);
        let output = exit_output(&mut ferrobase(&args));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{more:?}: {stderr}");
        assert!(stderr.contains(needle), "{more:?}: {stderr}");
    }
}

#[tokio::test]
async fn the_connection_limits_of_the_flags_are_in_force_and_ready_tells_the_frame_limit() {
    let data = tempfile::tempdir().unwrap();
    let server = start_app_with(
        Path::new(EXAMPLE),
        data.path(),
        &["--max-connections", "3", "--max-connections-per-user", "2", "--max-closing-sockets", "4"],
    );
    let port = server.port();
    let (_a1, ready) = dev_connect(port, &test_id("alice"), None).await;
    assert_eq!(ready["limits"]["maxFrameBytes"], 1_048_576);
    assert_eq!(ready["limits"]["writeKeyRetentionSeconds"], 7 * 24 * 3600);
    let _a2 = dev_connect(port, &test_id("alice"), None).await;
    let mut a3 = Client::connect_raw(port).await;
    a3.send(json!({"t": "hello", "protocol": 6, "userId": test_id("alice")})).await;
    assert_eq!(a3.next().await["code"], "too_many_connections");
    assert_eq!(a3.read_close().await.map(|(code, _)| code), Some(1013));
    drop(a3);
    // alice holds 2 sockets; with bob's, the total limit of 3 is reached: the next upgrade gets 503.
    let _b1 = dev_connect(port, &test_id("bob"), None).await;
    assert_eq!(Client::try_connect_raw(port, None).await.map(|_| ()), Err(503));
}
