//! A package operation with no server (plan 4c, Task 11): `ferrobase package install|upgrade|downgrade|uninstall|ops`
//! on a data directory that no server holds. The tests run the real binary on a copy of `tests/fixtures/ops`: the app with
//! `packages/demo` and `packages/applater`, and the operator directories beside it.
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port. Data and app directories are `tempdir`s
//! with mode 0700; the tests wait on the ready line and on the exit of the process.
use crate::common;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::Command,
};

use common::{connect_as, copy_dir, exit_output, ferrobase, ferrobase_test, start_app, start_command, token_for};
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ops");

/// A copy of the fixture (the app and the operator directories) and an empty data directory.
struct Fixture {
    root: tempfile::TempDir,
    data: tempfile::TempDir,
}

impl Fixture {
    /// The copy and a data directory where the app started once (so the database and its auth tables exist).
    fn started() -> Fixture {
        let root = ferrobase_testlog::private_tempdir();
        copy_dir(Path::new(FIXTURE), root.path());
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
        std::os::unix::fs::symlink(modules, root.path().join("app/node_modules")).unwrap();
        let fixture = Fixture { root, data: ferrobase_testlog::private_tempdir() };
        drop(start_app(&fixture.app(), fixture.data()));
        fixture
    }

    fn app(&self) -> PathBuf {
        self.root.path().join("app")
    }

    /// The canonical path of an operator directory of the copy.
    fn dir(&self, name: &str) -> PathBuf {
        self.root.path().join(name).canonicalize().unwrap()
    }

    fn data(&self) -> &Path {
        self.data.path()
    }

    /// `ferrobase package <args> --app <app> --data <data> --json`.
    fn op(&self, args: &[&str]) -> Run {
        self.op_with(args, &[])
    }

    /// As [`Fixture::op`], with `env` in the environment of the child.
    fn op_with(&self, args: &[&str], env: &[(&str, &str)]) -> Run {
        let mut command = ferrobase(&["package"]);
        command.args(args).arg("--app").arg(self.app()).arg("--data").arg(self.data()).arg("--json");
        for (key, value) in env {
            command.env(key, value);
        }
        Run::of(&mut command)
    }

    /// The text of the path of an operator directory.
    fn spec(&self, name: &str) -> String {
        self.dir(name).to_string_lossy().into_owned()
    }

    /// The bytes of the database file and of its WAL file, the rows of `_package_ops` and the files of `backups/`: what a
    /// refusal must leave as it was.
    fn state(&self) -> (String, Option<String>, Vec<Vec<String>>, Vec<PathBuf>) {
        let digest = |bytes: Vec<u8>| data_encoding::HEXLOWER.encode(&<sha2::Sha256 as sha2::Digest>::digest(bytes));
        let db = digest(std::fs::read(self.data().join("db/data.sqlite")).unwrap());
        // A read-only open (this check's own too) leaves an empty WAL file: empty and absent are the same state.
        let wal = std::fs::read(self.data().join("db/data.sqlite-wal")).ok().filter(|bytes| !bytes.is_empty()).map(digest);
        (db, wal, ops_rows(self.data()), files_below(&self.data().join("backups")))
    }
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    fn of(command: &mut Command) -> Run {
        let output = exit_output(command);
        Run {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}): {}\nstderr: {}", self.stdout, self.stderr))
    }

    /// The JSON of an operation that ended `done`.
    fn done(&self) -> Value {
        let value = self.json();
        assert_eq!((self.code, value["state"].as_str()), (Some(0), Some("done")), "{}\nstderr: {}", self.stdout, self.stderr);
        value
    }

    /// The code of a refusal.
    fn refused(&self) -> Value {
        let value = self.json();
        assert_eq!((self.code, value["status"].as_str()), (Some(1), Some("error")), "{}\nstderr: {}", self.stdout, self.stderr);
        value
    }
}

fn database(data: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn strings(conn: &rusqlite::Connection, sql: &str, bound: impl rusqlite::Params) -> Vec<Vec<String>> {
    let mut statement = conn.prepare(sql).unwrap();
    let width = statement.column_count();
    statement
        .query_map(bound, |row| (0..width).map(|index| row.get::<_, Option<String>>(index).map(Option::unwrap_or_default)).collect())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The (id, kind, state, actor) of each row of `_package_ops`, newest first.
fn ops_rows(data: &Path) -> Vec<Vec<String>> {
    strings(&database(data), "SELECT id, kind, state, actor FROM _package_ops ORDER BY rowid DESC", [])
}

/// The names of `sqlite_schema` that start with `prefix` (a bound range, no SQL text from a value).
fn objects(data: &Path, prefix: &str) -> Vec<String> {
    let end = format!("{prefix}\u{10FFFF}");
    strings(&database(data), "SELECT name FROM sqlite_schema WHERE name >= ?1 AND name < ?2 ORDER BY name", [prefix, end.as_str()])
        .into_iter()
        .map(|row| row[0].clone())
        .collect()
}

/// The (name, kind, origin, version, source) of the row of `name` in `_packages`.
fn package_row(data: &Path, name: &str) -> Vec<Vec<String>> {
    strings(&database(data), "SELECT name, kind, origin, version, source FROM _packages WHERE name = ?1", [name])
}

/// Each file below `dir`, by path; none when `dir` is not there.
fn files_below(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut found = Vec::new();
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_below(&path));
        } else {
            found.push(path);
        }
    }
    found.sort();
    found
}

/// L1: a dry run prints the plan and writes nothing.
#[test]
fn a_dry_run_prints_the_plan_and_writes_nothing() {
    let fixture = Fixture::started();
    let before = fixture.state();
    let run = fixture.op(&["install", &fixture.spec("extra-1.0.0"), "--dry-run"]);
    let value = run.json();
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(value["operation"], Value::Null);
    assert_eq!(value["plan"]["changes"][0]["package"], "extra", "{value}");
    assert_eq!(value["plan"]["up"], json!([["extra", "0001_init"]]), "{value}");
    assert_eq!(fixture.state(), before, "a dry run writes nothing");
    assert!(ops_rows(fixture.data()).is_empty());
}

/// L2: an install records the operation and the package, and the next start serves it.
#[tokio::test]
async fn an_install_records_the_operation_and_the_package() {
    let fixture = Fixture::started();
    let value = fixture.op(&["install", &fixture.spec("extra-1.0.0")]).done();
    let id = value["operation"].as_str().unwrap().to_string();

    let source = json!({ "local": fixture.spec("extra-1.0.0") }).to_string();
    assert_eq!(package_row(fixture.data(), "extra"), [vec!["extra".into(), "js".into(), "operator".into(), "1.0.0".into(), source]]);
    let ledger = strings(&database(fixture.data()), "SELECT name, down FROM _migrations WHERE package = 'extra'", []);
    assert_eq!(ledger.len(), 1, "{ledger:?}");
    assert_eq!(ledger[0][0], "0001_init.sql");
    assert!(ledger[0][1].contains("DROP TABLE \"extra_items\""), "the ledger keeps the down text: {ledger:?}");
    assert_eq!(ops_rows(fixture.data()), [vec![id.clone(), "install".into(), "done".into(), "cli".into()]]);
    let backup: Value =
        serde_json::from_str(&strings(&database(fixture.data()), "SELECT backup FROM _package_ops WHERE id = ?1", [&id])[0][0]).unwrap();
    let set = backup["set"].as_str().unwrap();
    assert!(fixture.data().join("backups/pre-migration/sets").join(set).join("seal").is_file(), "{backup}");
    assert!(!fixture.data().join("packages/ops").join(&id).exists(), "the build output of the operation is removed");

    let server = start_app(&fixture.app(), fixture.data());
    let (mut alice, _) = connect_as(server.port(), fixture.data(), "alice", None).await;
    let row = json!({"id": test_id("item"), "title": "served"});
    let ok = alice.write("w1", json!([{"op": "insert", "collection": "extra/items", "row": row}])).await;
    assert_eq!(ok["ok"], true, "{ok}");
}

/// L3: an uninstall drops the package and keeps a backup that restores its rows and its file; the set holds no master key.
#[tokio::test]
async fn an_uninstall_drops_the_package_and_keeps_a_backup() {
    let fixture = Fixture::started();
    fixture.op(&["install", &fixture.spec("extra-1.0.0")]).done();
    let bytes = b"l3 bytes of a file of extra";
    {
        let server = start_app(&fixture.app(), fixture.data());
        let token = token_for(fixture.data(), "alice");
        let answer = ureq::post(&format!("{}/api/files", server.url))
            .set("authorization", &format!("Bearer {token}"))
            .set("x-file-name", "l3.txt")
            .set("content-type", "text/plain")
            .send_bytes(bytes)
            .unwrap()
            .into_string()
            .unwrap();
        let answer: Value = serde_json::from_str(&answer).unwrap();
        let file = answer["id"].as_str().unwrap().to_string();
        let (mut alice, _) = connect_as(server.port(), fixture.data(), "alice", None).await;
        let row = json!({"id": test_id("item"), "title": "with a file", "attachment": file});
        let ok = alice.write("w1", json!([{"op": "insert", "collection": "extra/items", "row": row}])).await;
        assert_eq!(ok["ok"], true, "{ok}");
    }
    ferrobase_data::connection::open(fixture.data().join("db/data.sqlite"))
        .unwrap()
        .execute("INSERT INTO _secrets (key, value, updated_at, updated_by) VALUES ('pkg.extra.token', x'00', 0, 'test')", [])
        .unwrap();

    let value = fixture.op(&["uninstall", "extra"]).done();
    assert_eq!(value["plan"]["removes"][0]["tables"][0], json!({"name": "extra_items", "rows": 1}), "{value}");
    assert_eq!(objects(fixture.data(), "extra_"), Vec::<String>::new());
    assert_eq!(objects(fixture.data(), "_extra_"), Vec::<String>::new());
    assert!(strings(&database(fixture.data()), "SELECT * FROM pragma_foreign_key_check", []).is_empty());
    assert!(strings(&database(fixture.data()), "SELECT key FROM _secrets WHERE key = 'pkg.extra.token'", []).is_empty());
    assert!(package_row(fixture.data(), "extra").is_empty());

    let id = value["operation"].as_str().unwrap();
    let backup: Value =
        serde_json::from_str(&strings(&database(fixture.data()), "SELECT backup FROM _package_ops WHERE id = ?1", [id])[0][0]).unwrap();
    let set = backup["set"].as_str().unwrap().to_string();
    let set_dir = fixture.data().join("backups/pre-migration/sets").join(&set);
    let key = std::fs::read(fixture.data().join("secret.key")).unwrap();
    let key = key.trim_ascii();
    assert!(!key.is_empty(), "the data directory has a master key file");
    let held = files_below(&set_dir);
    assert!(!held.is_empty());
    for file in held {
        assert_ne!(file.file_name().unwrap(), "secret.key");
        let content = std::fs::read(&file).unwrap();
        assert!(!content.windows(key.len()).any(|window| window == key), "{} holds the master key", file.display());
    }

    // The restore into a copy of the data directory brings the rows and the blob back.
    let copy = ferrobase_testlog::private_tempdir();
    copy_dir(fixture.data(), copy.path());
    let hash = data_encoding::HEXLOWER.encode(&<sha2::Sha256 as sha2::Digest>::digest(bytes));
    let blob = copy.path().join("files/sha256").join(&hash[0..2]).join(&hash[2..4]).join(&hash);
    if blob.exists() {
        std::fs::remove_file(&blob).unwrap();
    }
    let restored =
        Run::of(ferrobase(&["backup", "restore", &set, "--from", "pre-migration", "--replace", "--json", "--data"]).arg(copy.path()));
    assert_eq!(restored.code, Some(0), "{}\n{}", restored.stdout, restored.stderr);
    assert_eq!(objects(copy.path(), "extra_items"), ["extra_items"], "the set was made before the drop");
    let rows = strings(&database(copy.path()), "SELECT title FROM extra_items ORDER BY id", []);
    assert_eq!(rows, [vec!["with a file".to_string()]]);
    assert_eq!(std::fs::read(&blob).unwrap(), bytes, "the restore brought the blob back");
}

/// L10: an uninstall needs a down for each file; the refusal writes nothing. (The twin is L3.)
#[test]
fn an_uninstall_needs_a_down_for_each_file() {
    let fixture = Fixture::started();
    fixture.op(&["install", &fixture.spec("nodown")]).done();
    let before = fixture.state();
    let refused = fixture.op(&["uninstall", "nodown"]).refused();
    assert_eq!(refused["code"], "uninstall_needs_down", "{refused}");
    assert_eq!(refused["details"], json!(["0001_init.sql"]), "{refused}");
    assert_eq!(fixture.state(), before);
    assert_eq!(objects(fixture.data(), "nodown_"), ["nodown_marks"]);
}

/// L11: two starts keep the operator source and origin (ruling 42).
#[test]
fn two_starts_keep_the_operator_source() {
    let fixture = Fixture::started();
    fixture.op(&["install", &fixture.spec("extra-1.0.0")]).done();
    let installed = package_row(fixture.data(), "extra");
    let source = json!({ "local": fixture.spec("extra-1.0.0") }).to_string();
    assert_eq!(installed[0][2..], ["operator".to_string(), "1.0.0".to_string(), source]);
    drop(start_app(&fixture.app(), fixture.data()));
    drop(start_app(&fixture.app(), fixture.data()));
    assert_eq!(package_row(fixture.data(), "extra"), installed);
}

/// L12: a Rust package whose feature is off uninstalls with `--files-gone` (row 61).
#[test]
fn a_rust_package_with_its_feature_off_uninstalls_with_files_gone() {
    let fixture = Fixture::started();
    fixture.op(&["install", "fbtest"]).done();
    assert_eq!(package_row(fixture.data(), "fbtest")[0][1..3], ["rust".to_string(), "operator".to_string()]);
    assert_eq!(objects(fixture.data(), "_fbtest_"), ["_fbtest_runs", "_fbtest_sealed", "_fbtest_tokens"]);

    // A binary without the package: the start stops, and the plain uninstall needs the flag.
    let app = fixture.app();
    let mut serve = ferrobase_test(&["serve", "--port", "0", "--public-url", common::PUBLIC_URL, "--test-without-rust-package", "fbtest"]);
    serve.arg("--app").arg(&app).arg("--data").arg(fixture.data());
    let stopped = exit_output(&mut serve);
    let stderr = String::from_utf8_lossy(&stopped.stderr);
    assert_eq!(stopped.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("package_unavailable") && stderr.contains("fbtest"), "{stderr}");
    let without = [("FERROBASE_TEST_WITHOUT_RUST_PACKAGE", "fbtest")];
    let refused = fixture.op_with(&["uninstall", "fbtest"], &without).refused();
    assert_eq!(refused["code"], "package_source_gone", "{refused}");

    let value = fixture.op_with(&["uninstall", "fbtest", "--files-gone"], &without).done();
    assert_eq!(
        value["plan"]["down"],
        json!([
            ["fbtest", "0006_runs"],
            // The documents of `fbtest/docs.body` go with the table.
            ["fbtest", "0005_docs"],
            ["fbtest", "0004_sealed"],
            ["fbtest", "0003_shared"],
            ["fbtest", "0002_tokens"],
            ["fbtest", "0001_items"]
        ]),
        "{value}"
    );
    assert_eq!(objects(fixture.data(), "fbtest_"), Vec::<String>::new());
    assert_eq!(objects(fixture.data(), "_fbtest_"), Vec::<String>::new());
    assert!(package_row(fixture.data(), "fbtest").is_empty());
}

/// L4: an upgrade runs the new files.
#[test]
fn an_upgrade_runs_the_new_files() {
    let fixture = Fixture::started();
    fixture.op(&["install", &fixture.spec("extra-1.0.0")]).done();
    let value = fixture.op(&["upgrade", &fixture.spec("extra-1.1.0")]).done();
    assert_eq!(value["plan"]["up"], json!([["extra", "0002_pinned"]]), "{value}");
    let columns = strings(&database(fixture.data()), "SELECT name FROM pragma_table_info('extra_items') WHERE name = 'pinned'", []);
    assert_eq!(columns.len(), 1);
    assert_eq!(package_row(fixture.data(), "extra")[0][3], "1.1.0");
    let step = strings(
        &database(fixture.data()),
        "SELECT CASE WHEN down_step IS NOT NULL THEN '1' END FROM _migrations WHERE package = 'extra' AND name = '0002_pinned.sql'",
        [],
    );
    assert_eq!(step, [vec!["1".to_string()]], "the ledger keeps the stored down step");
}

/// The fixture with `extra` 1.1.0 installed and one row whose `pinned` is 1.
fn upgraded_with_a_pinned_row() -> Fixture {
    let fixture = Fixture::started();
    fixture.op(&["install", &fixture.spec("extra-1.0.0")]).done();
    fixture.op(&["upgrade", &fixture.spec("extra-1.1.0")]).done();
    ferrobase_data::connection::open(fixture.data().join("db/data.sqlite"))
        .unwrap()
        .execute("INSERT INTO extra_items (id, title, pinned) VALUES ('0000000000000000000000000P', 'pinned', 1)", [])
        .unwrap();
    fixture
}

/// L5: a downgrade with data loss needs the flag; with it the column goes and the stored down step runs.
#[test]
fn a_downgrade_with_data_loss_needs_the_flag() {
    let fixture = upgraded_with_a_pinned_row();
    let before = fixture.state();
    let refused = fixture.op(&["downgrade", &fixture.spec("extra-1.0.0")]).refused();
    assert_eq!(refused["code"], "data_loss_needs_permission", "{refused}");
    assert!(
        refused["details"].as_array().unwrap().iter().any(|detail| detail.as_str().unwrap().starts_with("extra_items.pinned")),
        "{refused}"
    );
    assert_eq!(fixture.state(), before, "a refusal writes nothing and makes no backup");

    let value = fixture.op(&["downgrade", &fixture.spec("extra-1.0.0"), "--allow-data-loss"]).done();
    let columns = strings(&database(fixture.data()), "SELECT name FROM pragma_table_info('extra_items') WHERE name = 'pinned'", []);
    assert!(columns.is_empty(), "{columns:?}");
    let marker = strings(&database(fixture.data()), "SELECT title FROM extra_items WHERE id = '0000000000000000000000000D'", []);
    assert_eq!(marker, [vec!["downgraded".to_string()]], "the stored down step ran");
    assert_eq!(package_row(fixture.data(), "extra")[0][3], "1.0.0");
    let ledger = strings(&database(fixture.data()), "SELECT name FROM _migrations WHERE package = 'extra' ORDER BY name", []);
    assert_eq!(ledger, [vec!["0001_init.sql".to_string()]], "the ledger row of 0002 is gone");

    // The backup set of the downgrade holds the column and its value.
    let id = value["operation"].as_str().unwrap();
    let backup: Value =
        serde_json::from_str(&strings(&database(fixture.data()), "SELECT backup FROM _package_ops WHERE id = ?1", [id])[0][0]).unwrap();
    let set_db = fixture.data().join("backups/pre-migration/sets").join(backup["set"].as_str().unwrap()).join("db.sqlite");
    let set = ferrobase_data::connection::open_with_flags(&set_db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let pinned = strings(&set, "SELECT CAST(pinned AS TEXT) FROM extra_items WHERE id = '0000000000000000000000000P'", []);
    assert_eq!(pinned, [vec!["1".to_string()]], "the backup keeps the lost column");
}

/// L5b: a downgrade to files that differ from the applied ones is `downgrade_diverged`.
#[test]
fn a_downgrade_to_other_files_is_diverged() {
    let fixture = Fixture::started();
    let newer = fixture.root.path().join("extra-1.2.0");
    copy_dir(&fixture.dir("extra-1.1.0"), &newer);
    let manifest = std::fs::read_to_string(newer.join("manifest.ts")).unwrap().replace("version: '1.1.0'", "version: '1.2.0'");
    std::fs::write(newer.join("manifest.ts"), manifest).unwrap();
    std::fs::write(
        newer.join("migrations/0003_touch.sql"),
        "-- ferrobase migration, format 1\n-- up\nUPDATE \"extra_items\" SET \"title\" = \"title\";\n-- down\nUPDATE \"extra_items\" SET \"title\" = \"title\";\n",
    )
    .unwrap();
    fixture.op(&["install", &fixture.spec("extra-1.2.0")]).done();
    let before = fixture.state();
    let refused = fixture.op(&["downgrade", &fixture.spec("extra-1.1.0-diverged")]).refused();
    assert_eq!(refused["code"], "downgrade_diverged", "{refused}");
    assert_eq!(fixture.state(), before);
}

/// L6: each refusal of the plan comes before any change: no row, no backup, no byte.
#[test]
fn refusals_come_before_any_change() {
    let fixture = Fixture::started();
    let before = fixture.state();
    let needs = fixture.op(&["install", &fixture.spec("needsdemo")]).refused();
    assert_eq!(needs["code"], "peer_conflict", "{needs}");
    assert_eq!(fixture.state(), before);
    let origin = fixture.op(&["uninstall", "demo"]).refused();
    assert_eq!(origin["code"], "package_origin_app", "{origin}");
    assert_eq!(fixture.state(), before);
    let memory = fixture.op_with(&["install", &fixture.spec("extra-1.0.0")], &[("FERROBASE_TEST_OP_FAULT", "memory")]).refused();
    assert_eq!(memory["code"], "not_enough_memory", "{memory}");
    assert_eq!(fixture.state(), before);

    // The twin: the same install passes; a second one is refused.
    fixture.op(&["install", &fixture.spec("extra-1.0.0")]).done();
    let after = fixture.state();
    let twice = fixture.op(&["install", &fixture.spec("extra-1.0.0")]).refused();
    assert_eq!(twice["code"], "package_installed", "{twice}");
    assert_eq!(fixture.state(), after);
}

/// L7: an operator package whose directory is gone stops the start, and uninstalls with `--files-gone`.
#[test]
fn files_gone_uninstalls_a_package_whose_source_is_gone() {
    let fixture = Fixture::started();
    fixture.op(&["install", &fixture.spec("extra-1.0.0")]).done();
    std::fs::remove_dir_all(fixture.dir("extra-1.0.0")).unwrap();
    let stopped = exit_output(&mut common::serve_command(&fixture.app(), fixture.data()));
    let stderr = String::from_utf8_lossy(&stopped.stderr);
    assert_eq!(stopped.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("package_source_gone"), "{stderr}");
    let refused = fixture.op(&["uninstall", "extra"]).refused();
    assert_eq!(refused["code"], "package_source_gone", "{refused}");
    fixture.op(&["uninstall", "extra", "--files-gone"]).done();
    assert_eq!(objects(fixture.data(), "extra_"), Vec::<String>::new());
    drop(start_command(&mut common::serve_command(&fixture.app(), fixture.data())));
}

/// L8: `package ops` lists the record, newest first, and gives one row with its plan.
#[test]
fn the_ops_command_lists_the_record() {
    let fixture = Fixture::started();
    let install = fixture.op(&["install", &fixture.spec("extra-1.0.0")]).done();
    fixture.op(&["uninstall", "extra"]).done();
    let mut command = ferrobase(&["package", "ops", "--json", "--data"]);
    command.arg(fixture.data());
    let listed = Run::of(&mut command).json();
    let rows = listed["ops"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{listed}");
    let kinds: Vec<(&str, &str, &str)> =
        rows.iter().map(|row| (row["kind"].as_str().unwrap(), row["state"].as_str().unwrap(), row["actor"].as_str().unwrap())).collect();
    assert_eq!(kinds, [("uninstall", "done", "cli"), ("install", "done", "cli")]);
    let id = install["operation"].as_str().unwrap();
    let mut command = ferrobase(&["package", "ops", id, "--json", "--data"]);
    command.arg(fixture.data());
    let one = Run::of(&mut command).json();
    assert_eq!(one["id"], id);
    assert_eq!(one["plan"]["changes"][0]["package"], "extra", "{one}");
}

/// L9: a ledger that changed between the plan and the hold is `plan_stale`, and nothing of the package is made.
#[test]
fn a_changed_record_in_the_hold_is_plan_stale() {
    let fixture = Fixture::started();
    let run = fixture.op_with(&["install", &fixture.spec("extra-1.0.0")], &[("FERROBASE_TEST_OP_FAULT", "stale")]);
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(1), Some("failed")), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(value["error"]["code"], "plan_stale", "{value}");
    assert_eq!(value["error"]["step"], "migrate", "{value}");
    assert_eq!(objects(fixture.data(), "extra_"), Vec::<String>::new());
    assert!(package_row(fixture.data(), "extra").is_empty());
}

/// L9b: a `_packages` row that changed between the plan and the hold is `plan_stale` too (the check-then-act of the rows).
#[test]
fn a_changed_package_row_in_the_hold_is_plan_stale() {
    let fixture = Fixture::started();
    let run = fixture.op_with(&["install", &fixture.spec("extra-1.0.0")], &[("FERROBASE_TEST_OP_FAULT", "stale_packages")]);
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(1), Some("failed")), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(value["error"]["code"], "plan_stale", "{value}");
    assert_eq!(objects(fixture.data(), "extra_"), Vec::<String>::new());
    assert!(package_row(fixture.data(), "extra").is_empty());
}

/// A row of `_package_ops` that a killed direct operation left `running` at `step`, with its build directory.
fn crashed_row(fixture: &Fixture, step: &str) -> PathBuf {
    ferrobase_data::connection::open(fixture.data().join("db/data.sqlite"))
        .unwrap()
        .execute(
            "INSERT INTO _package_ops (id, kind, plan, state, started_at, actor, step) VALUES ('01MA2F0000000000000000CRSH', 'uninstall', '{}', 'running', 0, 'cli', ?1)",
            [step],
        )
        .unwrap();
    let build = fixture.data().join("packages/ops/01MA2F0000000000000000CRSH");
    std::fs::create_dir_all(&build).unwrap();
    build
}

/// The state and the error code of the crashed row of [`crashed_row`].
fn crashed_state(data: &Path) -> Vec<Vec<String>> {
    strings(&database(data), "SELECT state, json_extract(error, '$.code') FROM _package_ops WHERE id = '01MA2F0000000000000000CRSH'", [])
}

/// A direct operation that a kill left `running` does not block the next one: the next one, under the lock of the data
/// directory, marks it `interrupted` and removes its build directory.
#[test]
fn a_crashed_direct_operation_is_marked_by_the_next_one() {
    let fixture = Fixture::started();
    let build = crashed_row(&fixture, "migrate");
    fixture.op(&["install", &fixture.spec("extra-1.0.0")]).done();
    assert_eq!(crashed_state(fixture.data()), [vec!["interrupted".to_string(), "interrupted".to_string()]]);
    assert!(!build.exists(), "the build directory of the crashed operation is removed");
}

/// A crash after the commit, then a gone source: `uninstall --files-gone` still runs, and marks the row
/// `done_with_errors`.
#[test]
fn a_crash_after_the_commit_with_a_gone_source_is_cleaned_with_files_gone() {
    let fixture = Fixture::started();
    fixture.op(&["install", &fixture.spec("extra-1.0.0")]).done();
    crashed_row(&fixture, "committed");
    std::fs::remove_dir_all(fixture.dir("extra-1.0.0")).unwrap();
    fixture.op(&["uninstall", "extra", "--files-gone"]).done();
    assert_eq!(crashed_state(fixture.data()), [vec!["done_with_errors".to_string(), "interrupted_after_commit".to_string()]]);
    assert_eq!(objects(fixture.data(), "extra_"), Vec::<String>::new());
}

/// What the route of `planner` answers on a server that starts on the data directory: the count of `calendar`, or -1.
fn planner_count(fixture: &Fixture) -> Value {
    let server = start_app(&fixture.app(), fixture.data());
    let body = ureq::get(&format!("{}/api/planner/count", server.url)).call().unwrap().into_string().unwrap();
    serde_json::from_str(&body).unwrap_or_else(|error| panic!("{error}: {body}"))
}

/// The builds that the log of a run names, of the server bundle, the web files and a native bundle (their spans).
fn builds_of(run: &Run) -> BTreeSet<&'static str> {
    ["server_module", "web_build", "native_build"].into_iter().filter(|span| run.stderr.contains(&format!("{span}{{"))).collect()
}

/// As [`Fixture::op`], with the `info` log on stderr, where each build writes its span.
fn logged(fixture: &Fixture, args: &[&str]) -> Run {
    fixture.op_with(args, &[("RUST_LOG", "info")])
}

/// An operation that ended `done` and, with no running server, built only the server bundle (spec 14.4.8).
fn done_server_only(run: &Run) {
    run.done();
    assert_eq!(builds_of(run), BTreeSet::from(["server_module"]), "{}", run.stderr);
}

/// The schema, the package rows and the ledger: the parts of the database apart from `_package_ops` that the test
/// compares. Data rows of other tables are not compared.
fn schema_and_rows(data: &Path) -> Vec<Vec<String>> {
    let conn = database(data);
    let mut rows = strings(&conn, "SELECT type, name, sql FROM sqlite_schema ORDER BY name", []);
    rows.extend(strings(
        &conn,
        "SELECT name, kind, origin, version, source, manifest, CAST(updated_at AS TEXT) FROM _packages ORDER BY name",
        [],
    ));
    rows.extend(strings(&conn, "SELECT package, name FROM _migrations ORDER BY package, name", []));
    rows
}

/// Spec 14.4.4 and 14.4.8: an optional peer comes and goes with operations on a data directory that no server holds (each
/// builds the server bundle only), and the importer's route follows it. An upgrade of the peer that removes an export
/// that the importer uses stops at the build, before the migration, and changes nothing but its own failed record.
#[test]
fn an_optional_peer_comes_and_goes_and_a_removed_export_stops_the_build() {
    let fixture = Fixture::started();
    done_server_only(&logged(&fixture, &["install", &fixture.spec("planner-1.0.0")]));
    assert_eq!(planner_count(&fixture), json!(-1), "no calendar");
    done_server_only(&logged(&fixture, &["install", &fixture.spec("calendar-1.0.0")]));
    assert_eq!(planner_count(&fixture), json!(3), "the count of calendar 1.0.0");
    done_server_only(&logged(&fixture, &["uninstall", "calendar"]));
    assert_eq!(planner_count(&fixture), json!(-1), "calendar is gone again");
    done_server_only(&logged(&fixture, &["install", &fixture.spec("calendar-1.0.0")]));

    let before = fixture.state();
    let rows_before = schema_and_rows(fixture.data());
    let run = logged(&fixture, &["upgrade", &fixture.spec("calendar-1.1.0")]);
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(1), Some("failed")), "{}\n{}", run.stdout, run.stderr);
    assert_eq!(value["plan"]["up"], json!([["calendar", "0001_weeks"]]), "the upgrade has a migration to run: {value}");
    assert_eq!((value["error"]["code"].as_str(), value["error"]["step"].as_str()), (Some("build_failed"), Some("build")), "{value}");
    let message = value["error"]["message"].as_str().unwrap_or_else(|| panic!("the error has no message: {value}"));
    assert!(message.contains("package_export_missing") && message.contains("count"), "{value}");
    assert_eq!(builds_of(&run), BTreeSet::from(["server_module"]), "{}", run.stderr);

    let (_, _, ops, backups) = fixture.state();
    assert_eq!(backups, before.3, "the failed upgrade keeps no backup");
    assert_eq!(&ops[1..], before.2.as_slice(), "the earlier records stay");
    assert_eq!(ops[0][1..], ["upgrade".to_string(), "failed".into(), "cli".into()], "{ops:?}");
    assert_eq!(objects(fixture.data(), "calendar_"), Vec::<String>::new(), "the migration of 1.1.0 did not run");
    let ledger = strings(&database(fixture.data()), "SELECT name FROM _migrations WHERE package = 'calendar'", []);
    assert_eq!(ledger, Vec::<Vec<String>>::new(), "no ledger row of calendar");
    assert_eq!(schema_and_rows(fixture.data()), rows_before, "the schema, the package rows and the ledger stay");
    assert_eq!(package_row(fixture.data(), "calendar")[0][3], "1.0.0");
    assert_eq!(planner_count(&fixture), json!(3), "the server still serves calendar 1.0.0");
}

/// Declares the setting `size` of the type `kind` in the manifest at `manifest`.
fn declare_size(manifest: &Path, kind: &str, default: &str) {
    let text = std::fs::read_to_string(manifest).unwrap();
    let line = format!("    config: {{ size: {{ type: '{kind}', default: {default}, description: 'A size' }} }},\n    server: ");
    std::fs::write(manifest, text.replace("    server: ", &line)).unwrap();
}

/// The lines of stderr that drop the stored values of a package.
fn dropped(run: &Run) -> Vec<&str> {
    run.stderr.lines().filter(|line| line.contains("stored_settings_ignored")).collect()
}

/// A stored value that a start drops does not stop an operation with no server (lane D, Task 3).
#[test]
fn a_bad_stored_package_value_does_not_stop_an_operation() {
    let fixture = Fixture::started();
    declare_size(&fixture.app().join("packages/demo/manifest.ts"), "string", "'x'");
    crate::stored_settings::row(fixture.data(), "pkg.demo.size", r#"{"a":1}"#);
    let run = fixture.op(&["install", &fixture.spec("extra-1.0.0")]);
    run.done();
    let lines = dropped(&run);
    assert_eq!(lines.len(), 1, "{}", run.stderr);
    assert!(lines[0].contains("pkg.demo.size"), "{lines:?}");
}

/// A stored value of the old version that the new version refuses is dropped by the plan, as the next start drops it.
#[test]
fn an_upgrade_drops_a_stored_value_that_the_new_version_refuses() {
    let fixture = Fixture::started();
    declare_size(&fixture.dir("extra-1.0.0").join("manifest.ts"), "string", "'x'");
    declare_size(&fixture.dir("extra-1.1.0").join("manifest.ts"), "int", "3");
    fixture.op(&["install", &fixture.spec("extra-1.0.0")]).done();
    crate::stored_settings::row(fixture.data(), "pkg.extra.size", r#""red""#);
    let run = fixture.op(&["upgrade", &fixture.spec("extra-1.1.0")]);
    run.done();
    let lines = dropped(&run);
    assert_eq!(lines.len(), 1, "{}", run.stderr);
    assert!(lines[0].contains("pkg.extra.size"), "{lines:?}");
}
