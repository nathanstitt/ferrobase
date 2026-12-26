//! The installed set and its commands (plan 4a-1, Task 9): a start stops when the app lost an installed package, before
//! any migration; `package list` shows the rows of `_packages`; `package check` loads the base set with no database.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Data directories are `tempdir`s; the tests wait on the
//! ready line and on the exit of the process.
use crate::common;

use std::path::Path;

use common::{example_copy, exit_output, ferrobase, manifest::write_manifest, serve_command, start_app};
use serde_json::{Value, json};

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run(args: &[&str]) -> Run {
    let output = ferrobase(args).output().unwrap();
    Run { code: output.status.code(), stdout: String::from_utf8(output.stdout).unwrap(), stderr: String::from_utf8(output.stderr).unwrap() }
}

impl Run {
    fn assert_code(&self, code: i32) -> &Run {
        assert_eq!(self.code, Some(code), "stdout:\n{}\nstderr:\n{}", self.stdout, self.stderr);
        self
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}): {}\n{}", self.stdout, self.stderr))
    }
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn database(data: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

/// The ledger `_migrations` as (package, name, checksum), in order.
fn ledger(data: &Path) -> Vec<(String, String, String)> {
    let db = database(data);
    let mut statement = db.prepare("SELECT package, name, checksum FROM _migrations ORDER BY package, name").unwrap();
    statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap()
}

/// `updated_at` of each row of `_packages`, by name.
fn updated(data: &Path) -> Vec<(String, i64)> {
    let db = database(data);
    let mut statement = db.prepare("SELECT name, updated_at FROM _packages ORDER BY name").unwrap();
    statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
}

/// A migration of `notes` that the app has not applied yet.
const PROBE: &str = "-- ferrobase migration, format 1\n-- up\nUPDATE \"notes_notes\" SET \"title\" = \"title\";\n-- down\nSELECT 1;\n";

/// P2: an app that lost an installed package stops its start, and nothing of a pending migration ran.
#[test]
fn a_lost_package_stops_the_start() {
    let app = example_copy();
    write_manifest(app.path(), "crm", &[("notes", "*")]);
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let before = ledger(data.path());
    assert!(before.iter().any(|(package, _, _)| package == "notes"), "{before:?}");
    let names: std::collections::BTreeSet<String> = updated(data.path()).into_iter().map(|(name, _)| name).collect();
    let expected = ["calendar", "contacts", "crm", "dav", "drive", "driveref", "notes"].map(String::from);
    assert_eq!(names, std::collections::BTreeSet::from(expected));

    // A pending migration, so that the ledger can show a migration that ran before the check.
    std::fs::write(app.path().join("packages/notes/migrations/0006_probe.sql"), PROBE).unwrap();
    std::fs::remove_dir_all(app.path().join("packages/crm")).unwrap();
    let output = exit_output(&mut serve_command(app.path(), data.path()));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("package_removed") && stderr.contains("crm"), "{stderr}");
    assert_eq!(ledger(data.path()), before, "the pending migration did not run");

    // The twin: with the directory back, the same start runs the pending migration.
    write_manifest(app.path(), "crm", &[("notes", "*")]);
    drop(start_app(app.path(), data.path()));
    let after = ledger(data.path());
    assert!(after.iter().any(|(package, name, _)| package == "notes" && name == "0006_probe.sql"), "{after:?}");
}

/// P3: after a start, `package list` shows the package; a second start with no change writes no row.
#[test]
fn list_after_a_start() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let first = updated(data.path());
    // `calendar`, `contacts` and `drive` need the Rust package `dav`: the start installs it too.
    let first_names: std::collections::BTreeSet<&str> = first.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(first_names, std::collections::BTreeSet::from(["calendar", "contacts", "dav", "drive", "driveref", "notes"]), "{first:?}");

    let listed = run(&["package", "list", "--data", text(data.path()), "--json"]);
    listed.assert_code(0);
    let value = listed.json();
    let packages = value["packages"].as_array().unwrap();
    let names: std::collections::BTreeSet<&str> = packages.iter().filter_map(|package| package["name"].as_str()).collect();
    let expected: std::collections::BTreeSet<&str> = ["calendar", "contacts", "dav", "drive", "driveref", "notes"].into();
    assert_eq!(names, expected, "{value}");
    let notes = packages.iter().find(|package| package["name"] == "notes").unwrap_or_else(|| panic!("{value}"));
    assert_eq!(
        (notes["name"].clone(), notes["kind"].clone(), notes["origin"].clone(), notes["source"].clone(), notes["grants"].clone()),
        (
            json!("notes"),
            json!("js"),
            json!("app"),
            json!({"local": "packages/notes"}),
            json!({"fetch": [], "sql": false, "listen": ["hello"]})
        )
    );
    // The example asks for its listener `notes.hello` (plan 3c-2, Task 8); a package of the app gets what it asks for.
    assert_eq!(notes["capabilities"], json!({"fetch": [], "sql": false, "listen": ["hello"]}));
    assert_eq!(notes["version"], "1.0.0");

    let plain = run(&["package", "list", "--data", text(data.path())]);
    plain.assert_code(0);
    let line = plain.stdout.lines().find(|line| line.starts_with("notes ")).unwrap_or_else(|| panic!("no line of notes: {}", plain.stdout));
    assert_eq!(line.split_whitespace().collect::<Vec<_>>(), ["notes", "js", "app", "1.0.0", r#"{"local":"packages/notes"}"#]);

    drop(start_app(app.path(), data.path()));
    assert_eq!(updated(data.path()), first, "a start with no change writes no row");
}

#[test]
fn list_says_so_when_no_package_is_recorded() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap().execute("DELETE FROM _packages", []).unwrap();
    let plain = run(&["package", "list", "--data", text(data.path())]);
    plain.assert_code(0);
    assert_eq!(plain.stdout, "no packages recorded\n");
    let json = run(&["package", "list", "--data", text(data.path()), "--json"]);
    assert_eq!(json.json()["packages"].as_array().unwrap().len(), 0);
}

#[test]
fn list_needs_a_database() {
    let data = ferrobase_testlog::private_tempdir();
    let refused = run(&["package", "list", "--data", text(data.path())]);
    refused.assert_code(1);
    assert!(refused.stderr.contains("no database"), "{}", refused.stderr);
    assert!(!data.path().join("db").exists(), "the command made no database");
}

/// P5: `package check` gives the order, and each failure with its code.
#[test]
fn check_prints_the_order() {
    let app = example_copy();
    write_manifest(app.path(), "crm", &[("notes", "*")]);
    let ok = run(&["package", "check", "--app", text(app.path()), "--json"]);
    ok.assert_code(0);
    assert_eq!(
        ok.json(),
        // The packages `calendar`, `contacts` and `drive` of the example need the Rust package `dav`, and `drive` needs the
        // package `notes`, so the order has `dav` first and `drive` after `notes`.
        json!({"status": "ok", "order": ["dav", "calendar", "contacts", "driveref", "notes", "crm", "drive"], "packages": [
            {"name": "dav", "kind": "rust", "source": {"builtin": "ferrobase-pkg-dav"}},
            {"name": "calendar", "kind": "js", "source": {"local": "packages/calendar"}},
            {"name": "contacts", "kind": "js", "source": {"local": "packages/contacts"}},
            {"name": "driveref", "kind": "js", "source": {"local": "packages/driveref"}},
            {"name": "notes", "kind": "js", "source": {"local": "packages/notes"}},
            {"name": "crm", "kind": "js", "source": {"local": "packages/crm"}},
            {"name": "drive", "kind": "js", "source": {"local": "packages/drive"}},
        ]})
    );
    // A Rust package of the binary has the kind `rust` and its crate as the source.
    std::fs::write(app.path().join("package.json"), r#"{"ferrobase": {"packages": ["fbtest"]}}"#).unwrap();
    let rust = run(&["package", "check", "--app", text(app.path()), "--json"]);
    rust.assert_code(0);
    let value = rust.json();
    let fbtest =
        value["packages"].as_array().unwrap().iter().find(|package| package["name"] == "fbtest").unwrap_or_else(|| panic!("{value}"));
    assert_eq!((fbtest["kind"].clone(), fbtest["source"].clone()), (json!("rust"), json!({"builtin": "ferrobase-pkg-fbtest"})));
    // The plain text has the kind and the source of each package too.
    let plain_rust = run(&["package", "check", "--app", text(app.path())]);
    plain_rust.assert_code(0);
    assert!(plain_rust.stdout.contains(r#"fbtest  rust  {"builtin":"ferrobase-pkg-fbtest"}"#), "{}", plain_rust.stdout);
    std::fs::write(app.path().join("package.json"), "{}").unwrap();
    let plain = run(&["package", "check", "--app", text(app.path())]);
    plain.assert_code(0);
    assert_eq!(
        plain.stdout,
        "order: dav, calendar, contacts, driveref, notes, crm, drive\ndav  rust  {\"builtin\":\"ferrobase-pkg-dav\"}\ncalendar  js  {\"local\":\"packages/calendar\"}\ncontacts  js  {\"local\":\"packages/contacts\"}\ndriveref  js  {\"local\":\"packages/driveref\"}\nnotes  js  {\"local\":\"packages/notes\"}\ncrm  js  {\"local\":\"packages/crm\"}\ndrive  js  {\"local\":\"packages/drive\"}\n"
    );

    write_manifest(app.path(), "crm", &[("mail", "^1")]);
    let failed = run(&["package", "check", "--app", text(app.path()), "--json"]);
    failed.assert_code(1);
    let value = failed.json();
    assert_eq!(value["status"], "error", "{value}");
    let failures = value["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1, "{value}");
    assert_eq!((failures[0]["code"].clone(), failures[0]["package"].clone()), (json!("peer_missing"), json!("crm")));
    assert!(failures[0]["message"].as_str().unwrap().contains("mail"), "{value}");
    let plain = run(&["package", "check", "--app", text(app.path())]);
    plain.assert_code(1);
    assert!(plain.stderr.contains("peer_missing") && plain.stderr.contains("crm"), "{}", plain.stderr);
}

/// A failure of a directory or of a manifest has its code too, so a script reads it with no parse of text.
#[test]
fn check_gives_the_load_failures_and_the_later_source_with_their_codes() {
    let app = example_copy();
    std::fs::create_dir_all(app.path().join("packages/my_b")).unwrap();
    std::fs::create_dir_all(app.path().join("packages/crm")).unwrap();
    let failed = run(&["package", "check", "--app", text(app.path()), "--json"]);
    failed.assert_code(1);
    let value = failed.json();
    let codes: Vec<(&str, &str)> =
        value["failures"].as_array().unwrap().iter().map(|f| (f["code"].as_str().unwrap(), f["package"].as_str().unwrap())).collect();
    assert_eq!(codes, [("manifest_missing", "crm"), ("manifest_name", "my_b")]);

    let later = example_copy();
    for (name, code) in [("@acme/mail", "npm_package_missing"), ("mail", "package_unavailable")] {
        std::fs::write(later.path().join("package.json"), format!(r#"{{"ferrobase": {{"packages": ["{name}"]}}}}"#)).unwrap();
        let failed = run(&["package", "check", "--app", text(later.path()), "--json"]);
        failed.assert_code(1);
        assert_eq!(failed.json()["failures"][0]["code"], code, "{name}");
    }
}
