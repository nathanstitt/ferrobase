//! Starts the real binary on the example app and talks to it.
use crate::common;

use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::Stdio,
};

use common::{
    EXAMPLE, PUBLIC_URL, Server, connect_as, copy_dir, example_copy, exit_output, ferrobase,
    in_process::{backup_in, serve_counted},
    serve_command, serve_command_public, start_app, start_app_with, start_command, wait_guarded,
};
use ferrobase_sync::test_support::{Client, test_id};
use serde_json::json;

fn start() -> (Server, tempfile::TempDir) {
    let data = ferrobase_testlog::private_tempdir();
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

/// Part 1e-7, ruling 2: the workspace turns on `hyper/http2` for the push client, and `serve` stays on HTTP/1.1. A client
/// with HTTP/2 prior knowledge gets no answer; the twin on HTTP/1.1 is answered by the same server.
#[tokio::test]
async fn serve_gives_no_http2_answer() {
    let (server, _data) = start();
    let url = format!("{}/", server.url);
    let h2 = ferrobase_client_tls::builder().unwrap().no_proxy().http2_prior_knowledge().build().unwrap();
    let answer = h2.get(&url).send().await;
    assert!(answer.is_err(), "an HTTP/2 request with prior knowledge is not answered: {:?}", answer.map(|r| r.version()));
    let h1 = ferrobase_client_tls::builder().unwrap().no_proxy().http1_only().build().unwrap();
    let answer = h1.get(&url).send().await.unwrap();
    assert_eq!(answer.status(), 200);
    assert_eq!(answer.version(), reqwest::Version::HTTP_11);
}

/// Spec 4 and spec 28 "The dev mode is gone" (plan Task 19): the two flags of the removed dev mode (the user flag with a
/// value, and the auth flag) are usage errors (exit 2, an unexpected argument). The positive control: `serve` starts
/// without them. The flags are put together, so that no file names them (`readme.rs`, `no_file_names_the_dev_mode`).
#[test]
fn dev_flags_are_gone() {
    let data = ferrobase_testlog::private_tempdir();
    let base = ["serve", "--app", EXAMPLE, "--data", data.path().to_str().unwrap(), "--port", "0", "--public-url", PUBLIC_URL];
    let alice = test_id("alice");
    let (user_flag, auth_flag) = (["--dev", "-user"].concat(), ["--insecure", "-dev-auth"].concat());
    for more in [vec![user_flag.as_str(), alice.as_str()], vec![auth_flag.as_str()]] {
        let output = exit_output(&mut ferrobase(&[&base[..], &more[..]].concat()));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{more:?}: {stderr}");
        assert!(stderr.contains("unexpected argument") && stderr.contains(more[0]), "{more:?}: {stderr}");
    }
    drop(start_command(&mut ferrobase(&base)));
}

#[test]
fn build_writes_index_html_and_assets() {
    let out = ferrobase_testlog::private_tempdir();
    let output = ferrobase(&["build", "--app", EXAMPLE, "--out", out.path().to_str().unwrap()]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(out.path().join("index.html").is_file());
    let assets: Vec<_> = std::fs::read_dir(out.path().join("assets")).unwrap().collect();
    assert!(!assets.is_empty());
}

#[test]
fn build_accepts_a_relative_app_path() {
    let out = ferrobase_testlog::private_tempdir();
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
    let data = ferrobase_testlog::private_tempdir();
    fails_with(
        &["serve", "--app", "/no/such/app", "--data", data.path().to_str().unwrap(), "--port", "0", "--public-url", PUBLIC_URL],
        "/no/such/app",
    );
}

#[test]
fn serve_refuses_keepalive_times_below_100_ms_or_a_ping_interval_not_below_the_idle_time() {
    let data = ferrobase_testlog::private_tempdir();
    let data = data.path().to_str().unwrap();
    let base = ["serve", "--app", EXAMPLE, "--data", data, "--port", "0"];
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
    let data = ferrobase_testlog::private_tempdir();
    let port = port.to_string();
    let output = exit_output(&mut ferrobase(&[
        "serve",
        "--app",
        app.to_str().unwrap(),
        "--data",
        data.path().to_str().unwrap(),
        "--port",
        &port,
        "--public-url",
        PUBLIC_URL,
    ]));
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
    std::fs::write(app.path().join("packages/notes/migrations/0006_bad.sql"), bad).unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let output = exit_output(&mut serve_command(app.path(), data.path()));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line");
    let error = stderr.lines().find(|l| l.starts_with("error: ")).unwrap_or_else(|| panic!("no error line: {stderr}"));
    for needle in ["notes", "0006_bad.sql", "no_such_table"] {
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
    // The tables of the database itself (the open makes `_jobs`, `_kv`, `_kv_limits`, `_cron`, `_route_codes`, `_packages`, `_departures`, `_horizons`,
    // `_operator_runs`, `_operator_upgrades`, the record of seeding,the marks of the build hooks, the tables of files and the Yjs tables too),
    // and none of a migration.
    assert_eq!(
        tables,
        [
            "_cron",
            "_departures",
            "_drains",
            "_file_refs",
            "_file_store",
            "_file_thumbs",
            "_file_trash",
            "_files",
            "_horizons",
            "_jobs",
            "_jobs_after_values",
            "_kv",
            "_kv_limits",
            "_meta",
            "_operator_runs",
            "_operator_upgrades",
            "_package_builds",
            "_package_lock",
            "_package_ops",
            "_packages",
            "_route_codes",
            "_seed_runs",
            "_seeded",
            "_tombstones",
            "_writes",
            "_yjs_checkpoints",
            "_yjs_documents",
            "_yjs_updates",
            "_yjs_versions"
        ],
        "{stderr}"
    );
}

#[test]
fn serve_names_the_file_of_a_migration_that_does_not_parse() {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/migrations/0006_bad.sql"), "THIS IS NOT SQL;").unwrap();
    serve_fails(app.path(), 0, &["notes", "0006_bad.sql", "ferrobase migration"]);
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
    let data = ferrobase_testlog::private_tempdir();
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
    let data = ferrobase_testlog::private_tempdir();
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
    // The copy has no server code of its own: its routes would conflict with those of `notes`. Nor has it the help of
    // `notes`: the help uses the token and the setting that only the client part of the notes manifest declares. Nor has
    // it the `package.json` of `notes` (an npm name is of one package, `package_npm_name_taken`), its emoji module, or the
    // route that imports that module by the npm name of `notes` (`package_not_a_peer`).
    std::fs::remove_dir_all(journal.join("server")).unwrap();
    std::fs::remove_dir_all(journal.join("help")).unwrap();
    std::fs::remove_file(journal.join("package.json")).unwrap();
    std::fs::remove_dir_all(journal.join("lib")).unwrap();
    std::fs::remove_file(journal.join("routes/about.tsx")).unwrap();
    common::manifest::write_manifest(app.path(), "journal", &[]);
    for table in ["notes", "authors"] {
        rename_tables(&journal, &format!("notes_{table}"), &format!("journal_{table}"));
    }
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    std::fs::remove_dir_all(&journal).unwrap();
    // A start stops at `package_removed` while `_packages` still names the package (`package_command.rs`, P2). The row goes
    // here, so that this test keeps the message of the shape check for a table that no package declares.
    let output = exit_output(&mut serve_command(app.path(), data.path()));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("package_removed") && stderr.contains("journal"), "{stderr}");
    let conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
    assert_eq!(conn.execute("DELETE FROM _packages WHERE name = 'journal'", []).unwrap(), 1);
    drop(conn);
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

/// A note that alice writes stays over a restart, and bob reads it; a token that does not verify is refused at
/// `hello` (spec 9.3).
#[tokio::test]
async fn a_note_stays_over_a_restart_and_a_token_that_does_not_verify_is_refused() {
    let data = ferrobase_testlog::private_tempdir();
    let server = start_on(data.path());
    let (mut alice, _) = connect_as(server.port(), data.path(), "alice", None).await;
    let ok = alice.write("w1", note("n1", "alice")).await;
    assert_eq!(ok["ok"], true, "{ok}");
    let (mut refused, error) = Client::hello_with_token(server.port(), "not a token").await;
    assert_eq!(error["code"], "invalid_token", "{error}");
    assert_eq!(refused.close_code().await, Some(4002));
    drop((alice, refused, server));
    let again = start_on(data.path());
    let (mut bob, _) = connect_as(again.port(), data.path(), "bob", None).await;
    bob.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    assert_eq!(bob.next().await["rows"][0]["id"], test_id("n1"));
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

/// Starts the example on `data` with more flags, then stops it.
fn start_and_stop(data: &Path, more: &[&str]) {
    drop(start_app_with(Path::new(EXAMPLE), data, more));
}

/// A data directory of a binary before roles: only core's `0001_users.sql` is applied, with users in it.
#[test]
fn a_data_directory_with_the_first_core_migration_only_gets_the_role_at_start() {
    let data = ferrobase_testlog::private_tempdir();
    std::fs::create_dir_all(data.path().join("db")).unwrap();
    let mut conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
    let core = ferrobase::core_package::migrations();
    let first = ferrobase_migrate::PackageMigrations { package: core.package, files: core.files[..1].to_vec(), private_tables: None };
    ferrobase_migrate::up(&mut conn, &[first]).unwrap();
    for name in ["dave", "erin"] {
        conn.execute("INSERT INTO users (id) VALUES (?1)", [test_id(name)]).unwrap();
    }
    drop(conn);

    start_and_stop(data.path(), &[]);
    assert_eq!(roles(data.path()), pairs(&[("dave", "member"), ("erin", "member")]));
    let status = ferrobase(&["migrate", "status", "--app", EXAMPLE, "--data", data.path().to_str().unwrap(), "--json"]).output().unwrap();
    let json: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(json["packages"][0]["package"], "ferrobase");
    let applied: Vec<&str> = json["packages"][0]["applied"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(
        applied,
        [
            "0001_users.sql",
            "0002_role.sql",
            "0003_seq.sql",
            "0004_users_auth.sql",
            "0005_groups.sql",
            "0006_app_passwords.sql",
            "0007_users_deleted.sql",
            "0008_audit.sql",
            "0009_users_demo_package.sql",
            "0010_users_role_id.sql"
        ]
    );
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
    let data = ferrobase_testlog::private_tempdir();
    std::fs::create_dir_all(data.path().join("db")).unwrap();
    let mut conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
    let core = ferrobase::core_package::migrations();
    let core_1b = ferrobase_migrate::PackageMigrations { package: core.package, files: core.files[..2].to_vec(), private_tables: None };
    let notes = ferrobase_migrate::PackageMigrations::from_dir(
        ferrobase_data::PackageName::parse("notes").unwrap(),
        &Path::new(EXAMPLE).join("packages/notes/migrations"),
    )
    .unwrap();
    let notes_1b = ferrobase_migrate::PackageMigrations { package: notes.package, files: notes.files[..1].to_vec(), private_tables: None };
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
    let (mut alice, _) = connect_as(server.port(), data.path(), "alice", None).await;
    let written = alice.write("w1", note("new1", "alice")).await;
    assert_eq!((written["ok"].clone(), written["seq"].clone()), (json!(true), json!(6)), "{written}");
    drop((alice, server));
    assert_eq!(note_seqs(data.path()), [(test_id("new1"), 6), (test_id("old1"), 0), (test_id("old2"), 0)]);
    assert_eq!(meta(data.path(), "horizon"), Some(5));
    assert_eq!(meta(data.path(), "database_id"), Some(7));
    let status = ferrobase(&["migrate", "status", "--app", EXAMPLE, "--data", data.path().to_str().unwrap(), "--json"]).output().unwrap();
    let json: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    // The example has more packages than `notes` (`dav` and `drive`): each one is found by its name.
    let applied = |package: &str| -> Vec<String> {
        let packages = json["packages"].as_array().unwrap();
        let entry = packages.iter().find(|entry| entry["package"] == package).unwrap_or_else(|| panic!("no {package} in {json}"));
        entry["applied"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(
        applied("ferrobase"),
        [
            "0001_users.sql",
            "0002_role.sql",
            "0003_seq.sql",
            "0004_users_auth.sql",
            "0005_groups.sql",
            "0006_app_passwords.sql",
            "0007_users_deleted.sql",
            "0008_audit.sql",
            "0009_users_demo_package.sql",
            "0010_users_role_id.sql"
        ]
    );
    assert_eq!(applied("notes"), ["0001_init.sql", "0002_seq.sql", "0003_authors.sql", "0004_search.sql", "0005_author_note_count.sql"]);
}

#[test]
fn a_retention_of_0_days_is_a_usage_error_and_1_day_starts() {
    let data = ferrobase_testlog::private_tempdir();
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

/// Sends SIGTERM to the process.
#[cfg(unix)]
fn sigterm(child: &std::process::Child) {
    let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
}

/// Sends SIGTERM to the server and waits for its end (with the hang guard): an orderly stop ends the process with
/// success.
#[cfg(unix)]
fn stop_with_sigterm(mut server: Server) {
    sigterm(&server.child);
    let status = wait_guarded(&mut server.child).unwrap_or_else(|message| panic!("{message}"));
    assert!(status.success(), "SIGTERM ends serve with success: {status:?}");
}

/// The merge of 3a and 2c: an orderly stop closes each sync socket with 1001 before the database closes, as the final
/// stop of `dev` does. A write on the way then gets its real answer or none (the client sends it again with its key
/// after the next `ready`), never the `server_busy` of a closed writer: a queued write that gets a transient answer
/// while a later write is on the wire ends as overtaken (spec 2c), so each restart would refuse such writes.
#[cfg(unix)]
#[tokio::test]
async fn sigterm_closes_each_sync_socket_with_1001_before_the_database_closes() {
    let (mut server, data) = start();
    let (mut alice, _) = connect_as(server.port(), data.path(), "alice", None).await;
    assert_eq!(alice.write("w1", note("n1", "alice")).await["ok"], true);
    sigterm(&server.child);
    assert_eq!(alice.read_close().await, Some((1001, "the server stops".to_string())));
    let status = wait_guarded(&mut server.child).unwrap_or_else(|message| panic!("{message}"));
    assert!(status.success(), "SIGTERM ends serve with success: {status:?}");
}

/// An orderly stop ends the runtime while its tasks can still hold the rooms, such as the task of a connection that a
/// client keeps open: that is no death of the Yjs writer.
#[cfg(unix)]
#[test]
fn an_orderly_stop_writes_no_writer_error() {
    let data = ferrobase_testlog::private_tempdir();
    let logged = crate::stored_settings::Logged::start(serve_command(Path::new(EXAMPLE), data.path()));
    let crate::stored_settings::Logged { mut server, stderr } = logged;
    // The agent holds the connection of this request until the end of the test.
    let agent = ureq::Agent::new();
    agent.get(&format!("{}/", server.url)).call().unwrap().into_string().unwrap();
    sigterm(&server.child);
    let status = wait_guarded(&mut server.child).unwrap_or_else(|message| panic!("{message}"));
    let lines = stderr.join().unwrap();
    assert!(status.success(), "{status:?}: {lines:?}");
    assert!(!lines.iter().any(|line| line.contains("the Yjs writer task ended")), "{lines:?}");
}

/// Spec section 8.10: SIGTERM during the start, after the database opened and before the ready line, is an orderly
/// stop too: the process ends with success, the mark of an open database is gone, and the next start keeps the id.
/// The seam is the hidden test flag `--test-hold-start`: after the event "database open", the start waits for a line
/// on stdin, so the signal comes while the start waits (an event of the child, no time).
#[cfg(unix)]
#[test]
fn sigterm_during_the_start_is_an_orderly_stop() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    stop_with_sigterm(start_app(app.path(), data.path()));
    let a = database_id(data.path());

    let mut child = serve_command(app.path(), data.path())
        .arg("--test-hold-start")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut log = String::new();
    let mut lines = BufReader::new(child.stderr.take().unwrap());
    loop {
        let mut line = String::new();
        assert_ne!(lines.read_line(&mut line).unwrap(), 0, "serve ended before the database opened:\n{log}");
        log.push_str(&line);
        if line.contains("the start waits for a line on stdin") {
            break;
        }
    }
    assert!(log.contains("database open"), "{log}");
    // `Child::wait` closes the child's stdin before it waits, and the end of stdin also ends the hold. Held here, stdin
    // stays open until the child ends, so only the signal can end the start.
    let stdin = child.stdin.take();
    sigterm(&child);
    let status = wait_guarded(&mut child).unwrap_or_else(|message| panic!("{message}"));
    drop(stdin);
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut lines, &mut rest).unwrap();
    assert!(status.success(), "SIGTERM during the start ends serve with success: {status:?}\n{log}{rest}");
    let mut stdout = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut stdout).unwrap();
    assert!(!stdout.contains("ready"), "the start was stopped before its ready line: {stdout}");
    assert!(!open_mark(data.path()), "the stop removed the row `open`");
    assert_eq!(database_id(data.path()), a);

    stop_with_sigterm(start_app(app.path(), data.path()));
    assert_eq!(database_id(data.path()), a, "the next start keeps the id");
}

/// Review M3: a writer that dies does not leave a server that answers `storage` to each write. The server stops and
/// ends with a failure status, so that its supervisor starts it again. The seam is the hidden test flag
/// `--test-kill-writer` (feature `test-support`): after the ready line, a line on stdin makes the writer thread panic.
/// Mutation: `serve_until` does not wait for the end of the writer → the server serves on, and the test fails at the
/// hang guard of `wait_guarded`.
#[cfg(unix)]
#[test]
fn a_writer_that_dies_stops_the_server_with_a_failure_status() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let mut child = serve_command(app.path(), data.path())
        .arg("--test-kill-writer")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut ready).unwrap();
    assert!(ready.contains("\"ready\""), "{ready}");
    let mut stdin = child.stdin.take().unwrap();
    std::io::Write::write_all(&mut stdin, b"kill\n").unwrap();
    let status = wait_guarded(&mut child).unwrap_or_else(|message| panic!("{message}"));
    drop(stdin);
    let mut log = String::new();
    std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut log).unwrap();
    assert!(!status.success(), "a dead writer ends serve with a failure status: {status:?}\n{log}");
    assert!(log.contains("writer_died"), "{log}");
    // W5 (Task 1 review, item 5): the dead writer could not remove the mark of an open database, so the next start
    // gives the database a new id, and each client takes new snapshots.
    assert!(open_mark(data.path()), "the row `open` stays after a dead writer");
    let before = database_id(data.path());
    stop_with_sigterm(start_app(app.path(), data.path()));
    assert_ne!(database_id(data.path()), before, "the next start gives the database a new id");
}

/// Task 8 follow-up (the open failure of `the_example_job_runs`): a server whose stderr was closed (a log pipe whose
/// reader ended) still stops in order at SIGTERM, with success, and removes the mark of an open database. The log line
/// of the stop cannot be written; that is no reason to fail or to hang.
/// Red before the fix: the line of the stop panicked on the main thread (`eprintln!` of the subscriber into the closed
/// pipe), and the drop of the runtime waited for ever for the blocking wait on the writer: `did not end within 60s`.
/// Mutation: drop `.log_internal_errors(false)` from `init_tracing` → the panic ends the process with a failure status
/// (`catch_unwind` in `main`), not with success.
#[cfg(unix)]
#[test]
fn a_server_whose_stderr_closed_stops_in_order() {
    let data = ferrobase_testlog::private_tempdir();
    let mut child = serve_command(Path::new(EXAMPLE), data.path())
        .env("RUST_LOG", "info")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The log is read up to the line before the ready line (a full pipe would hold the start).
    let mut log = BufReader::new(child.stderr.take().unwrap());
    let mut kept = String::new();
    loop {
        let mut line = String::new();
        assert_ne!(log.read_line(&mut line).unwrap(), 0, "serve ended before it listened:\n{kept}");
        kept.push_str(&line);
        if line.contains("listening") {
            break;
        }
    }
    let mut ready = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut ready).unwrap();
    assert!(ready.contains("\"ready\""), "{ready}\n{kept}");
    // The reader of the log ends: each later write of the server to stderr fails with a broken pipe.
    drop(log);
    sigterm(&child);
    let status = wait_guarded(&mut child).unwrap_or_else(|message| panic!("{message}"));
    assert!(status.success(), "SIGTERM ends serve with success also when its stderr is closed: {status:?}");
    assert!(!open_mark(data.path()), "the stop removed the row `open`");
}

/// Task 8 follow-up: a panic of the main thread during the stop (here the seam `--test-panic-at-stop`) ends the process
/// with a failure status. It never leaves the process waiting for ever for the blocking wait on the writer, which only
/// a closed database ends.
/// Mutation: `main` runs the command without `catch_unwind` → the panic unwinds through the drop of the tokio runtime,
/// which waits for that blocking task with no limit: the test fails at the hang guard.
#[cfg(unix)]
#[test]
fn a_panic_at_the_stop_ends_the_process_with_a_failure_status() {
    let data = ferrobase_testlog::private_tempdir();
    let (server, log) = start_logged(Path::new(EXAMPLE), data.path(), &["--test-panic-at-stop"]);
    let (status, text) = log.stop_with(server, |_| {});
    assert!(!status.success(), "a panic at the stop ends serve with a failure status: {status:?}\n{text}");
    assert!(text.contains("a test panic at the stop"), "{text}");
    assert!(!open_mark(data.path()), "a panic of the main thread still closes the database in order:\n{text}");
}

/// Task 8 follow-up (the open failure of `the_example_job_runs`, made deterministic): a job run held at the end of its
/// run (its call ended, its place given back, its row not yet ended) when SIGTERM comes; the test lets it go on after
/// the signal. The stop ends in order, with success, and the mark of an open database is gone. The release races with
/// the stop on purpose (the run ends its row, or the stop cuts it and the next start recovers it, spec 11.5): the stop
/// ends in both orders. This test passed before the fix: the end of a job run does not hold the stop; the cause of the
/// failure was the closed stderr (`a_server_whose_stderr_closed_stops_in_order`).
#[cfg(unix)]
#[tokio::test]
async fn a_stop_while_a_job_run_ends_is_an_orderly_stop() {
    let data = ferrobase_testlog::private_tempdir();
    let (server, log) = start_logged(Path::new(EXAMPLE), data.path(), &["--test-hold-job-ends"]);
    let (mut alice, _) = connect_as(server.port(), data.path(), "alice", None).await;
    assert!(alice.write("a1", author_insert("alice", "Alice")).await["error"].is_null());
    log.wait_for("the digest of an author").await;
    log.wait_for("job_end_held").await;
    drop(alice);
    let (status, text) = log.stop_with(server, |child| {
        let mut stdin = child.stdin.take().unwrap();
        std::io::Write::write_all(&mut stdin, b"release\n").unwrap();
    });
    assert!(status.success(), "SIGTERM while a job run ends ends serve with success: {status:?}\n{text}");
    assert!(!open_mark(data.path()), "the stop removed the row `open`:\n{text}");
}

/// Whether `_meta` has the row `open`: the mark of a database that is open, or that did not close in order.
#[cfg(unix)]
fn open_mark(data: &Path) -> bool {
    meta(data, "open").is_some()
}

/// The id of the database, as `_meta` holds it.
#[cfg(unix)]
fn database_id(data: &Path) -> i64 {
    meta(data, "database_id").expect("the database has an id")
}

/// Spec section 8.10: SIGTERM is an orderly stop, which keeps the database id; a kill leaves the mark of an open
/// database, and the next start gives the database a new id.
#[cfg(unix)]
#[test]
fn serve_keeps_the_database_id_over_sigterm_and_changes_it_over_a_kill() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    stop_with_sigterm(start_app(app.path(), data.path()));
    let a = database_id(data.path());
    assert!(!open_mark(data.path()), "an orderly stop removes the row `open`");

    stop_with_sigterm(start_app(app.path(), data.path()));
    assert_eq!(database_id(data.path()), a, "an orderly stop keeps the id");

    let mut killed = start_app(app.path(), data.path());
    killed.child.kill().unwrap();
    killed.child.wait().unwrap();
    assert!(open_mark(data.path()), "a kill leaves the row `open`");

    stop_with_sigterm(start_app(app.path(), data.path()));
    assert_ne!(database_id(data.path()), a, "the start after a kill gives a new id");
    assert!(!open_mark(data.path()));
}

/// Spec section 7.4, row A6: when the engine keeps too many runtimes, `serve` makes the orderly stop and ends with a
/// failure status (the `Err` that `main` turns into exit code 1). The server runs in this process; the test takes the
/// engine counts of the start past their bound (`EngineCounts::note_kept_for_tests`), so that their own `full()` stops it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_stops_in_order_with_a_failure_status_when_the_kept_runtimes_are_full() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let counts = ferrobase_js::EngineCounts::new();
    let (server, url, _stop) = serve_counted(app.path(), data.path(), &counts);
    let url = tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, url).await.expect("the server is ready").unwrap();
    let port: u16 = url.rsplit(':').next().unwrap().parse().unwrap();
    let (mut alice, _) = connect_as(port, data.path(), "alice", None).await;
    let written = alice.write("w1", note("n1", "alice")).await;
    assert_eq!(written["ok"], true, "{written}");
    drop(alice);
    for _ in 0..=ferrobase_js::MAX_KEPT_RUNTIMES {
        counts.note_kept_for_tests();
    }
    let ended = tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, server)
        .await
        .expect("serve ended after the kept runtimes were full")
        .unwrap();
    let error = ended.expect_err("serve ends with a failure status");
    assert!(format!("{error:#}").contains("kept_runtimes_full"), "{error:#}");
    assert!(!open_mark(data.path()), "the stop removed the row `open`");
    let a = database_id(data.path());
    assert_eq!(note_seqs(data.path()).len(), 1, "the row is stored");
    stop_with_sigterm(start_app(app.path(), data.path()));
    assert_eq!(database_id(data.path()), a, "the next start keeps the id");
}

/// K3 of plan 9-0 (ruling 6, review focus 4): two serves in one process, each with its own engine counts. The counts of
/// A go past the bound: A makes its orderly stop with `kept_runtimes_full`; B counts nothing, keeps serving and answers
/// a write after A ended.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_kept_bound_of_one_serve_does_not_stop_another() {
    let guard = ferrobase_sync::test_support::HANG_GUARD;
    let (app_a, app_b) = (example_copy(), example_copy());
    let (data_a, data_b) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let (counts_a, counts_b) = (ferrobase_js::EngineCounts::new(), ferrobase_js::EngineCounts::new());
    let (server_a, url_a, _stop_a) = serve_counted(app_a.path(), data_a.path(), &counts_a);
    let (server_b, url_b, stop_b) = serve_counted(app_b.path(), data_b.path(), &counts_b);
    tokio::time::timeout(guard, url_a).await.expect("A is ready").unwrap();
    let url_b = tokio::time::timeout(guard, url_b).await.expect("B is ready").unwrap();
    for _ in 0..=ferrobase_js::MAX_KEPT_RUNTIMES {
        counts_a.note_kept_for_tests();
    }
    assert_eq!(counts_a.kept(), ferrobase_js::MAX_KEPT_RUNTIMES + 1);
    let ended = tokio::time::timeout(guard, server_a).await.expect("A ended after its kept runtimes were full").unwrap();
    let error = ended.expect_err("A ends with a failure status");
    assert!(format!("{error:#}").contains("kept_runtimes_full"), "{error:#}");
    // The twin: B counts nothing, so its `full()` did not resolve, and it answers a write.
    assert_eq!(counts_b.kept(), 0, "the counts of A reached B");
    let port: u16 = url_b.rsplit(':').next().unwrap().parse().unwrap();
    let (mut alice, _) = connect_as(port, data_b.path(), "alice", None).await;
    let written = alice.write("w1", note("n1", "alice")).await;
    assert_eq!(written["ok"], true, "{written}");
    drop(alice);
    let _ = stop_b.send(());
    let stopped = tokio::time::timeout(guard, server_b).await.expect("B stopped").unwrap();
    assert!(stopped.is_ok(), "B stops in order with no error: {stopped:?}");
    assert_eq!(note_seqs(data_b.path()).len(), 1, "B stored the row");
}

/// A copy of the example whose server code keeps a runtime aside: a `before` hook of a note with the title `leak` leaves
/// a JS value in the write runtime (`__test.leak()`, feature `test-support` of the engine). The drop of the pool at the
/// stop keeps that runtime aside and counts it.
fn leaking_example() -> tempfile::TempDir {
    let app = example_copy();
    let index = app.path().join("packages/notes/server/index.ts");
    let source = std::fs::read_to_string(&index).unwrap();
    let hook = "\ndeclare const __test: { leak(): void }\n\
                hooks.before('notes/notes', 'create', ({ record }) => {\n    if (record.title === 'leak') __test.leak()\n})\n";
    std::fs::write(&index, source + hook).unwrap();
    app
}

/// F1 of the review of Task 2 of plan 9-0: the pool of a start of `serve` counts into the engine counts of that start,
/// the value whose `full()` stops it. A write to A runs a hook that leaves a value in a write runtime of A's pool; at
/// the orderly stop of A that runtime is kept aside and counted in A's counts. B has the same code and no such write,
/// and its counts stay at 0.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_runtime_that_a_serve_keeps_counts_in_the_counts_of_that_serve() {
    let guard = ferrobase_sync::test_support::HANG_GUARD;
    let (app_a, app_b) = (leaking_example(), leaking_example());
    let (data_a, data_b) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let (counts_a, counts_b) = (ferrobase_js::EngineCounts::new(), ferrobase_js::EngineCounts::new());
    let (server_a, url_a, stop_a) = serve_counted(app_a.path(), data_a.path(), &counts_a);
    let (server_b, url_b, stop_b) = serve_counted(app_b.path(), data_b.path(), &counts_b);
    let url_a = tokio::time::timeout(guard, url_a).await.expect("A is ready").unwrap();
    let url_b = tokio::time::timeout(guard, url_b).await.expect("B is ready").unwrap();
    let port_a: u16 = url_a.rsplit(':').next().unwrap().parse().unwrap();
    let (mut alice, _) = connect_as(port_a, data_a.path(), "alice", None).await;
    let leak = json!([{"op": "insert", "collection": "notes/notes",
        "row": {"id": test_id("n1"), "title": "leak", "private": false, "owner": test_id("alice")}}]);
    let written = alice.write("w1", leak).await;
    assert_eq!(written["ok"], true, "{written}");
    drop(alice);
    let port_b: u16 = url_b.rsplit(':').next().unwrap().parse().unwrap();
    let (mut bob, _) = connect_as(port_b, data_b.path(), "bob", None).await;
    let written = bob.write("w1", note("n2", "bob")).await;
    assert_eq!(written["ok"], true, "{written}");
    drop(bob);
    for (stop, server, name) in [(stop_a, server_a, "A"), (stop_b, server_b, "B")] {
        let _ = stop.send(());
        let stopped = tokio::time::timeout(guard, server).await.expect("the serve stopped").unwrap();
        assert!(stopped.is_ok(), "{name} stops in order with no error: {stopped:?}");
    }
    assert_eq!(counts_a.kept(), 1, "the runtime that A kept is not in the counts of A");
    assert_eq!(counts_b.kept(), 0, "B counted a runtime");
}

#[test]
fn a_negative_or_text_aggregate_interval_is_a_usage_error() {
    let data = ferrobase_testlog::private_tempdir();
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
    let (mut alice, _) = connect_as(server.port(), data, "alice", None).await;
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
    let data = ferrobase_testlog::private_tempdir();
    let (server, mut alice) = live_count_after_a_write(data.path(), "0").await;
    let change = alice.next().await;
    assert_eq!(
        (change["t"].as_str(), change["upserts"].clone()),
        (Some("aggChange"), json!([{"key": [], "values": {"n": 1}}])),
        "{change}"
    );
    drop((alice, server));

    let data = ferrobase_testlog::private_tempdir();
    let (server, mut alice) = live_count_after_a_write(data.path(), "3600000").await;
    alice.expect_none(std::time::Duration::from_secs(1)).await;
    drop((alice, server));
}

#[test]
fn serve_reports_server_code_that_throws_at_load() {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/server/index.ts"), "throw new Error('boom at load')\n").unwrap();
    serve_fails(app.path(), 0, &["boom at load"]);
}

#[test]
fn serve_names_a_missing_import_of_server_code() {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/server/index.ts"), "import './no-such-file'\n").unwrap();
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
    let data = ferrobase_testlog::private_tempdir();
    let output = exit_output(&mut serve_command(app, data.path()));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
    printed_once(&stderr, needles);

    let out = ferrobase_testlog::private_tempdir();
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
    common::manifest::write_manifest(app.path(), "bad", &[]);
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
        app.path().join("packages/notes/server/index.ts"),
        "import { hooks } from 'ferrobase:server'\nhooks.before('notes/tasks', 'create', () => {})\n",
    )
    .unwrap();
    serve_and_build_fail(app.path(), &["notes/tasks"]);
}

#[test]
fn a_schema_json_beside_schema_ts_is_ignored() {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/schema.json"), "this is not json").unwrap();
    let data = ferrobase_testlog::private_tempdir();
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
    let (server, data) = start();
    let (mut alice, _) = connect_as(server.port(), data.path(), "alice", None).await;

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
    assert_eq!(rejected["error"]["code"], "rejected");
    assert_eq!(rejected["error"]["reason"], "title_required");
    assert_eq!(rejected["error"]["field"], "title");
    assert_eq!(rejected["error"]["message"], "A note needs a title");
}

/// Two packages with a collection named `notes`: the example's, with its hook, and `journal`'s, with none.
#[tokio::test]
async fn a_hook_runs_only_for_the_collection_of_its_own_package() {
    let app = example_copy();
    let journal = app.path().join("packages/journal");
    copy_dir(&app.path().join("packages/notes"), &journal);
    // The copy has no server code of its own: its routes would conflict with those of `notes`. Nor has it the help of
    // `notes`: the help uses the token and the setting that only the client part of the notes manifest declares. Nor has
    // it the `package.json` of `notes` (an npm name is of one package, `package_npm_name_taken`), its emoji module, or the
    // route that imports that module by the npm name of `notes` (`package_not_a_peer`).
    std::fs::remove_dir_all(journal.join("server")).unwrap();
    std::fs::remove_dir_all(journal.join("help")).unwrap();
    std::fs::remove_file(journal.join("package.json")).unwrap();
    std::fs::remove_dir_all(journal.join("lib")).unwrap();
    std::fs::remove_file(journal.join("routes/about.tsx")).unwrap();
    common::manifest::write_manifest(app.path(), "journal", &[]);
    for table in ["notes", "authors"] {
        rename_tables(&journal, &format!("notes_{table}"), &format!("journal_{table}"));
    }
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app(app.path(), data.path());
    let (mut alice, _) = connect_as(server.port(), data.path(), "alice", None).await;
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

/// `serve` gives each commit to the sync hub and to the `after` listener of the pool (plan 2, Task 1): a client write
/// runs the `after` hook of the app, and the client's subscription gets the row that the hook wrote.
#[tokio::test]
async fn a_write_through_the_websocket_runs_the_after_hook_of_the_app() {
    let app = example_copy();
    std::fs::write(
        app.path().join("packages/notes/server/index.ts"),
        "import { db, hooks } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => {
    await db.create('notes/authors', { name: `after:${record.title}`, user: record.owner })
})
",
    )
    .unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app(app.path(), data.path());
    let (mut alice, _) = connect_as(server.port(), data.path(), "alice", None).await;
    alice.send(json!({"t": "sub", "id": "s1", "collection": "notes/authors", "where": null})).await;
    let snapshot = loop {
        let message = alice.next().await;
        if message["t"] == "snapshot" {
            break message;
        }
    };
    assert_eq!(snapshot["rows"], json!([]), "{snapshot}");
    let row = json!({"id": test_id("n1"), "title": "hello", "private": false, "owner": test_id("alice")});
    let ok = alice.write("w1", json!([{"op": "insert", "collection": "notes/notes", "row": row}])).await;
    assert_eq!(ok["ok"], true, "{ok}");
    loop {
        let message = alice.next().await;
        if message.to_string().contains("after:hello") {
            break;
        }
    }
}

/// Its servers take a write through the `before` hook of the example app, under the record limit (100 ms). Under the
/// load of the other tests that limit came by real time (Linux loops, races round); `serve_command` now gives each
/// server of the tests `--test-held-limits`.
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
    let (mut alice, _) = connect_as(first.port(), data.path(), "alice", None).await;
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
    let (mut bob, _) = connect_as(third.port(), data.path(), "bob", None).await;
    bob.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    assert_eq!(bob.next().await["rows"][0]["id"], test_id("n1"));
}

fn build_fails(app: &Path, needles: &[&str]) {
    let out = ferrobase_testlog::private_tempdir();
    let output = ferrobase(&["build", "--app", app.to_str().unwrap(), "--out", out.path().to_str().unwrap()]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    for needle in needles {
        assert!(stderr.lines().any(|l| l.starts_with("error: ") && l.contains(needle)), "missing {needle:?} in: {stderr}");
    }
}

#[test]
fn build_names_a_missing_import_of_server_code() {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/server/index.ts"), "import './no-such-file'\n").unwrap();
    build_fails(app.path(), &["no-such-file"]);
}

#[test]
fn build_reports_server_code_that_throws_at_load_or_has_a_bad_registration() {
    let app = example_copy();
    std::fs::write(app.path().join("packages/notes/server/index.ts"), "throw new Error('boom at load')\n").unwrap();
    build_fails(app.path(), &["boom at load"]);
    std::fs::write(
        app.path().join("packages/notes/server/index.ts"),
        "import { hooks } from 'ferrobase:server'\nhooks.before('notes/notes', 'frobnicate', () => {})\n",
    )
    .unwrap();
    build_fails(app.path(), &["frobnicate"]);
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
    let data = ferrobase_testlog::private_tempdir();
    let output = exit_output(
        ferrobase(&["serve", "--app", app.path().to_str().unwrap(), "--data", data.path().to_str().unwrap(), "--port", "0"])
            .args(["--public-url", PUBLIC_URL]),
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
fn serve_builds_into_the_build_directory_of_the_data_directory() {
    let data = ferrobase_testlog::private_tempdir();
    let mut child = serve_command(Path::new(EXAMPLE), data.path()).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).expect(&line);
    let _server = Server { child, url: ready["url"].as_str().unwrap().to_string() };
    let build = data.path().join("build");
    let manifest = ferrobase_build::read_manifest(&build).unwrap();
    assert_eq!(ready["buildId"], manifest.build_id, "the served build is the one in <data>/build");
    for name in ["index.html", "server/notes.js", "server/notes.js.map"] {
        assert!(build.join(name).is_file(), "{name}");
    }
    assert!(!data.path().join("web").exists(), "the old place of the web output");
}

#[test]
fn serve_publishes_no_source_maps_unless_asked() {
    let data = ferrobase_testlog::private_tempdir();
    let server = start_with(data.path(), &[]);
    assert_eq!(map_files(&data.path().join("build")), Vec::<String>::new());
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
    let data = ferrobase_testlog::private_tempdir();
    let server = start_with(data.path(), &["--source-maps"]);
    let maps = map_files(&data.path().join("build"));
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
    let app = ferrobase_testlog::private_tempdir();
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-build/tests/fixture-react-compiler"), app.path());
    std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.path().join("node_modules")).unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let log = log_of_a_start(app.path(), data.path());
    let cache = data.path().join("cache");
    assert_eq!(files_below(&cache.join("react-compiler")).len(), 4, "{log}");
    assert!(cache.join("CACHEDIR.TAG").is_file());
    let line = log.lines().find(|l| l.contains("react compiler")).unwrap_or_else(|| panic!("no log line of the compiler: {log}"));
    // The text log format quotes each text field (`log_format.rs`); a number stays bare.
    for field in ["state=\"on\"", "compiled_files=3", "skipped_functions=1", "cache_hits=0", "cache_misses=4"] {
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

/// The `WARN` lines of a log, except the warnings of each start that mail and push are captured (auth spec 15.1; plan
/// 1e-7, ruling 11), which the function checks are there one time each.
fn warnings_of(log: &str) -> Vec<&str> {
    let (mail, others): (Vec<&str>, Vec<&str>) =
        log.lines().filter(|l| l.contains(" WARN ")).partition(|l| l.contains("mail is captured, not sent"));
    assert_eq!(mail.len(), 1, "one warning that mail is captured: {log}");
    let (push, others): (Vec<&str>, Vec<&str>) = others.into_iter().partition(|l| l.contains("push is captured, not sent"));
    assert_eq!(push.len(), 1, "one warning that push is captured: {log}");
    others
}

/// Asserts that `log` has one warning, the refused cache with its code and its reason, and that the build ran with
/// no cache (the compiler on, no entry read or written).
fn assert_one_cache_warning(log: &str, reason: &str) {
    let warnings = warnings_of(log);
    assert_eq!(warnings.len(), 1, "{log}");
    assert!(warnings[0].contains("code=\"cache_dir_invalid\"") && warnings[0].contains(reason), "{log}");
    let line = log.lines().find(|l| l.contains("react compiler")).unwrap_or_else(|| panic!("no log line of the compiler: {log}"));
    for field in ["state=\"on\"", "compiled_files=3", "cache_hits=0", "cache_misses=0"] {
        assert!(line.contains(field), "{field} is not in: {line}");
    }
}

/// A file at `<data>/cache` does not stop `serve`: one warning, and the build runs with no cache.
#[test]
fn serve_starts_with_no_cache_when_a_file_is_at_the_cache_place() {
    let app = ferrobase_testlog::private_tempdir();
    compiler_app_in(app.path());
    let data = ferrobase_testlog::private_tempdir();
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
    let data = ferrobase_testlog::private_tempdir();
    let app = data.path().join("cache");
    compiler_app_in(&app);
    make_private(data.path());
    let log = log_of_a_start(&app, data.path());
    assert_one_cache_warning(&log, "it is the app directory or around it");
    assert!(!app.join("react-compiler").exists() && !app.join("CACHEDIR.TAG").exists(), "{log}");
}

/// The `ready` of a `hello` from alice, on the server of `data`.
async fn ready_of_alice(server: &Server, data: &Path) -> serde_json::Value {
    connect_as(server.port(), data, "alice", None).await.1
}

/// The schema version hashes the compiled schemas and the ledger, which do not change at a restart or between
/// two data directories; the session also holds the database id, which differs between data directories.
#[tokio::test]
async fn the_schema_version_and_the_session_of_ready_are_stable_across_a_restart() {
    let data = ferrobase_testlog::private_tempdir();
    let first = ready_of_alice(&start_on(data.path()), data.path()).await;
    let version = first["schemaVersion"].as_str().unwrap();
    assert!(version.len() == 32 && version.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{first}");
    let again = ready_of_alice(&start_on(data.path()), data.path()).await;
    assert_eq!((again["schemaVersion"].clone(), again["session"].clone()), (first["schemaVersion"].clone(), first["session"].clone()));
    let other = ferrobase_testlog::private_tempdir();
    let elsewhere = ready_of_alice(&start_on(other.path()), other.path()).await;
    assert_eq!(elsewhere["schemaVersion"], first["schemaVersion"]);
    assert_ne!(elsewhere["session"], first["session"]);
}

// ---- The limits of the sync server (spec section 10) ----

#[tokio::test]
async fn allow_origin_lets_that_origin_in_and_refuses_a_look_alike_and_the_local_origins_stay() {
    let data = ferrobase_testlog::private_tempdir();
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
    let data = ferrobase_testlog::private_tempdir();
    let server = start_command(&mut serve_command_public(Path::new(EXAMPLE), data.path(), REMOTE_PUBLIC_URL));
    assert_eq!(Client::try_connect_raw(server.port(), Some("https://app.example.test:8443")).await.map(|_| ()), Ok(()));
}

/// Only the exact origin of the public URL: another host, port or scheme, or a host that starts with it, is refused.
#[tokio::test]
async fn other_origin_is_refused() {
    let data = ferrobase_testlog::private_tempdir();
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

/// `serve` with the example, but no `--public-url`.
fn serve_without_public_url(data: &Path) -> std::process::Command {
    ferrobase(&["serve", "--app", EXAMPLE, "--data", data.to_str().unwrap(), "--port", "0"])
}

#[test]
fn serve_needs_public_url() {
    let data = ferrobase_testlog::private_tempdir();
    let output = serve_without_public_url(data.path()).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--public-url") && stderr.contains("FERROBASE_HTTP_PUBLIC_URL"), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
    // The positive control: the variable in the process env gives it.
    let _server = start_command(serve_without_public_url(data.path()).env("FERROBASE_HTTP_PUBLIC_URL", PUBLIC_URL));
}

/// I4: the start gives its layers to auth, so the file and the env are read one time. The file is made unreadable
/// after the layers were built: a second read would stop the start.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_reads_the_layers_one_time_and_auth_takes_them() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let path = data.path().join("ferrobase.toml");
    write_env_file(&path, "[auth]\npasswordMinLength = 20\n", 0o600);
    let flags = vec![("http.publicUrl".to_string(), PUBLIC_URL.to_string())];
    let auth = ferrobase::AuthStart { flags, ..Default::default() };
    let layers = ferrobase::serve_settings::layers(data.path(), Some(app.path()), None, &auth).unwrap();
    write_env_file(&path, "this is {{ not toml", 0o600);
    let settings = ferrobase::Settings { auth, layers: Some(layers), backup: backup_in(data.path()), ..ferrobase::Settings::default() };
    let (sent, ready) = tokio::sync::oneshot::channel::<()>();
    let (stop_sender, stop_receiver) = tokio::sync::oneshot::channel::<()>();
    let (app_dir, data_dir) = (app.path().to_path_buf(), data.path().to_path_buf());
    let server = ferrobase_log::spawn(async move {
        let serve = ferrobase::Serve {
            app_dir: &app_dir,
            data: &data_dir,
            port: 0,
            source_maps: false,
            prebuilt: None,
            settings,
            auth: ferrobase::AuthServe::product(),
            engine_counts: ferrobase_js::EngineCounts::new(),
        };
        let sent = std::sync::Mutex::new(Some(sent));
        let ends = ferrobase::Ends {
            stop: async move {
                let _ = stop_receiver.await;
                "SIGTERM"
            },
            ready: Box::new(move |_: &serde_json::Value| {
                if let Some(sent) = sent.lock().unwrap().take() {
                    let _ = sent.send(());
                }
                Ok(())
            }),
        };
        ferrobase::serve_until(serve, ends).await
    });
    let started = tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, ready).await;
    let reads = ferrobase::serve_settings::layer_reads(data.path());
    let _ = stop_sender.send(());
    let ended = tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, server).await.expect("serve ended").unwrap();
    assert!(started.is_ok_and(|ready| ready.is_ok()), "the start did not come to its ready line: {ended:?}");
    assert_eq!(reads, 1, "the sources were read one time");
}

/// `serve` with the example and a public URL, and no `--port`: the port comes from the layers.
fn serve_without_port(data: &Path) -> std::process::Command {
    let mut command = ferrobase(&["serve", "--app", EXAMPLE, "--data", data.to_str().unwrap(), "--public-url", PUBLIC_URL]);
    command.arg("--test-held-limits");
    command
}

/// Spec 5.3: `<data>/ferrobase.toml` sets the keys of `serve`, and a wrong value stops the start with the key and the
/// file. The twin: port 0 in the file gives a free port, so the ready line comes.
#[test]
fn s5_serve_reads_the_configuration_file() {
    let data = ferrobase_testlog::private_tempdir();
    let path = data.path().join("ferrobase.toml");
    write_env_file(&path, "[sync]\nmaxConnections = 0\n", 0o600);
    let output = exit_output(&mut serve_command(Path::new(EXAMPLE), data.path()));
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("sync.maxConnections") && stderr.contains(&*path.display().to_string()), "{stderr}");
    assert!(output.stdout.is_empty(), "no ready line: {}", String::from_utf8_lossy(&output.stdout));
    write_env_file(&path, "[http]\nport = 0\n", 0o600);
    let _server = start_command(&mut serve_without_port(data.path()));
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
    let data = ferrobase_testlog::private_tempdir();
    write_env_file(&data.path().join(".env"), &format!("FERROBASE_HTTP_PUBLIC_URL={PUBLIC_URL}\n"), 0o600);
    drop(start_command(&mut serve_without_public_url(data.path())));
    // `--env-file` wins over `<data>/.env`, which is then not read: its wrong value stops nothing.
    let data = ferrobase_testlog::private_tempdir();
    let other = ferrobase_testlog::private_tempdir();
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
    let data = ferrobase_testlog::private_tempdir();
    start_fails(
        serve_command(app.path(), data.path()).args(["--env-file", inside.to_str().unwrap()]),
        &[inside.to_str().unwrap(), "app directory"],
    );
    // A `.env` that another user can read stops the start.
    let data = ferrobase_testlog::private_tempdir();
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
    let data = ferrobase_testlog::private_tempdir();
    start_fails(
        serve_command(Path::new(EXAMPLE), data.path()).env("FERROBASE_AUTH_OTP_MINUTES", not_utf8),
        &["FERROBASE_AUTH_OTP_MINUTES", "UTF-8"],
    );
    // The positive control: a variable of another program with the same value.
    drop(start_command(serve_command(Path::new(EXAMPLE), data.path()).env("OTHER_PROGRAM_VALUE", not_utf8)));
}

/// A start that fails after the database opened stops its backend in order: no line tells of a dead Yjs writer. A taken
/// port fails the last step of the start.
#[test]
fn a_failed_start_writes_no_writer_error() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    let data = ferrobase_testlog::private_tempdir();
    let args = ["serve", "--app", EXAMPLE, "--data", data.path().to_str().unwrap(), "--port", &port, "--public-url", PUBLIC_URL];
    let output = exit_output(&mut ferrobase(&args));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("cannot listen on"), "{stderr}");
    assert!(!stderr.contains("the Yjs writer task ended"), "{stderr}");
}

/// Settings review 7: the start, under the lock of the data directory, removes the temporary key files that a crash
/// left, and no other file.
#[test]
fn stale_temporary_key_files_are_removed_at_start() {
    let data = ferrobase_testlog::private_tempdir();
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
    let data = ferrobase_testlog::private_tempdir();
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
        let mut args = vec!["serve", "--app", missing.to_str().unwrap(), "--data", data.path().to_str().unwrap(), "--port", "0"];
        args.extend_from_slice(more);
        let output = exit_output(&mut ferrobase(&args));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{more:?}: {stderr}");
        assert!(stderr.contains(needle), "{more:?}: {stderr}");
    }
}

#[tokio::test]
async fn the_connection_limits_of_the_flags_are_in_force_and_ready_tells_the_frame_limit() {
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app_with(
        Path::new(EXAMPLE),
        data.path(),
        &["--max-connections", "3", "--max-connections-per-user", "2", "--max-closing-sockets", "4"],
    );
    let port = server.port();
    let (_a1, ready) = connect_as(port, data.path(), "alice", None).await;
    assert_eq!(ready["limits"]["maxFrameBytes"], 1_048_576);
    assert_eq!(ready["limits"]["writeKeyRetentionSeconds"], 7 * 24 * 3600);
    let _a2 = connect_as(port, data.path(), "alice", None).await;
    let (mut a3, refused) = Client::hello_with_token(port, &common::token_for(data.path(), "alice")).await;
    assert_eq!(refused["code"], "too_many_connections");
    assert_eq!(a3.read_close().await.map(|(code, _)| code), Some(1013));
    // The event that a3's place is free: the server frees it before it closes the TCP stream.
    a3.wait_tcp_end().await;
    // alice holds 2 sockets; with bob's, the total limit of 3 is reached: the next upgrade gets 503.
    let _b1 = connect_as(port, data.path(), "bob", None).await;
    assert_eq!(Client::try_connect_raw(port, None).await.map(|_| ()), Err(503));
}

/// The author row of `user`: its id is the user's id (as the page makes it).
fn author_insert(user: &str, name: &str) -> serde_json::Value {
    json!([{ "op": "insert", "collection": "notes/authors", "row": { "id": test_id(user), "name": name, "user": test_id(user) } }])
}

/// Spec 16.3: the guard of the example refuses a note whose author is the author row of another user, with the field
/// `author`; the twin, a note with the caller's own author row, commits and counts on that author.
#[tokio::test]
async fn the_example_guard_refuses_another_users_author() {
    let (server, data) = start();
    let port = server.port();
    let (mut alice, _) = connect_as(port, data.path(), "alice", None).await;
    let (mut bob, _) = connect_as(port, data.path(), "bob", None).await;
    assert!(alice.write("a1", author_insert("alice", "Alice")).await["error"].is_null());
    assert!(bob.write("b1", author_insert("bob", "Bob")).await["error"].is_null());
    let note = |id: &str, owner: &str, author: &str| {
        json!([{ "op": "insert", "collection": "notes/notes", "row": {
            "id": test_id(id), "title": "a note", "private": false, "owner": test_id(owner), "author": test_id(author)
        } }])
    };
    let refused = bob.write("b2", note("guarded", "bob", "alice")).await;
    assert_eq!(refused["error"]["code"], "rejected", "{refused}");
    assert_eq!(refused["error"]["reason"], "not_your_author", "{refused}");
    assert_eq!(refused["error"]["field"], "author", "{refused}");
    let own = bob.write("b3", note("own", "bob", "bob")).await;
    assert!(own["error"].is_null(), "{own}");
}

/// Review 8 of 3a, item 2: the owner of a note cannot move it to the author row of another user with an update; the
/// guard of the example refuses it as for a create. The twin: an update of the title alone passes. Red before the fix:
/// the update committed (`left: Null right: "rejected"`).
#[tokio::test]
async fn the_example_guard_refuses_an_update_to_another_users_author() {
    let (server, data) = start();
    let port = server.port();
    let (mut alice, _) = connect_as(port, data.path(), "alice", None).await;
    let (mut bob, _) = connect_as(port, data.path(), "bob", None).await;
    assert!(alice.write("a1", author_insert("alice", "Alice")).await["error"].is_null());
    assert!(bob.write("b1", author_insert("bob", "Bob")).await["error"].is_null());
    let note = json!([{ "op": "insert", "collection": "notes/notes", "row": {
        "id": test_id("mine"), "title": "a note", "private": false, "owner": test_id("alice"), "author": test_id("alice")
    } }]);
    assert!(alice.write("a2", note).await["error"].is_null());
    let update = |set: serde_json::Value| json!([{ "op": "update", "collection": "notes/notes", "id": test_id("mine"), "set": set }]);
    let refused = alice.write("a3", update(json!({ "author": test_id("bob") }))).await;
    assert_eq!(refused["error"]["code"], "rejected", "{refused}");
    assert_eq!(refused["error"]["reason"], "not_your_author", "{refused}");
    assert_eq!(refused["error"]["field"], "author", "{refused}");
    let title = alice.write("a4", update(json!({ "title": "a new title" }))).await;
    assert!(title["error"].is_null(), "{title}");
}

/// Spec 16.3: the job of the example runs. A new author row enqueues `note-digest` with a delay of 1 s of real time;
/// the test waits for the log event of the job on stderr, not for a time. `HANG_GUARD` is a failure path only. The
/// stderr of the server is kept to its end, and a stop that fails prints it.
#[tokio::test]
async fn the_example_job_runs() {
    let data = ferrobase_testlog::private_tempdir();
    let (server, log) = start_logged(Path::new(EXAMPLE), data.path(), &[]);
    let (mut alice, _) = connect_as(server.port(), data.path(), "alice", None).await;
    assert!(alice.write("a1", author_insert("alice", "Alice")).await["error"].is_null());
    let found = log.wait_for("the digest of an author").await;
    assert!(found.contains(&test_id("alice")), "{found}");
    drop(alice);
    log.stop(server);
}

/// The stderr of a server, read to its end: each line is kept, and a test can wait for a line.
struct ServerLog {
    lines: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    wanted: std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<String>>>,
    reader: std::thread::JoinHandle<()>,
}

impl ServerLog {
    /// Waits for the first line that holds `needle` (from the lines not yet waited for).
    async fn wait_for(&self, needle: &str) -> String {
        let (needle, wanted, lines) = (needle.to_string(), self.wanted.clone(), self.lines.clone());
        ferrobase_log::spawn_blocking(move || {
            let wanted = wanted.lock().unwrap();
            loop {
                match wanted.recv_timeout(ferrobase_sync::test_support::HANG_GUARD) {
                    Ok(line) if line.contains(&needle) => return line,
                    Ok(_) => {}
                    Err(error) => {
                        // Read before the panic: a lock held through the panic would poison it for the reader.
                        let text = lines.lock().unwrap().join("\n");
                        panic!("no line with {needle:?} on stderr ({error}):\n{text}");
                    }
                }
            }
        })
        .await
        .unwrap()
    }

    fn text(&self) -> String {
        self.lines.lock().unwrap().join("\n")
    }

    /// Stops `server` with SIGTERM and waits for its end with the hang guard. A stop that fails, or ends with a failure
    /// status, panics with the whole stderr of the server.
    #[cfg(unix)]
    fn stop(self, server: Server) {
        let (status, text) = self.stop_with(server, |_| {});
        assert!(status.success(), "SIGTERM ends serve with success: {status:?}\nstderr of the server:\n{text}");
    }

    /// Sends SIGTERM to `server`, then runs `after_signal` on its child, then waits for its end with the hang guard: the
    /// status and the whole stderr. A stop that does not end panics with the whole stderr.
    #[cfg(unix)]
    fn stop_with(self, mut server: Server, after_signal: impl FnOnce(&mut std::process::Child)) -> (std::process::ExitStatus, String) {
        sigterm(&server.child);
        after_signal(&mut server.child);
        let waited = wait_guarded(&mut server.child);
        // The child has ended (or was killed): its stderr is closed, and the reader ends.
        let ServerLog { lines, reader, .. } = self;
        let _ = reader.join();
        let text = lines.lock().unwrap().join("\n");
        match waited {
            Ok(status) => (status, text),
            Err(message) => panic!("{message}\nstderr of the server:\n{text}"),
        }
    }
}

/// Starts `serve` of `app` on `data` with `more` arguments and `RUST_LOG=info`, and reads its stderr to its end.
fn start_logged(app: &Path, data: &Path, more: &[&str]) -> (Server, ServerLog) {
    let mut child = serve_command(app, data)
        .args(more)
        .env("RUST_LOG", "info")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (sent, wanted) = std::sync::mpsc::channel();
    let kept = lines.clone();
    let reader = ferrobase_log::spawn_thread(move || {
        for line in stderr.lines() {
            let Ok(line) = line else { break };
            kept.lock().unwrap().push(line.clone());
            // A test that waits for no more lines has dropped the receiver: the line is still kept.
            let _ = sent.send(line);
        }
    });
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let log = ServerLog { lines, wanted: std::sync::Arc::new(std::sync::Mutex::new(wanted)), reader };
    let ready: serde_json::Value =
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}\nstderr of the server:\n{}", log.text()));
    (Server { child, url: ready["url"].as_str().unwrap().to_string() }, log)
}
