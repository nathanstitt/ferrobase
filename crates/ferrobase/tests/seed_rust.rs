//! The seed of a Rust package (plan 4d, Task 11): `fbtest` puts one row and one private-table row at its place of the
//! order, a re-run sets them back, and a Rust seed never writes a row that a user made and never reaches the private table of
//! another package. The fixture of the seed tests has `fbtest` installed with no token, so `fbtest` is inactive: a Rust seed
//! runs for each state of a package. No test sleeps or bounds a time; a process that does not end fails at the hang guard of
//! `exit_output`.
#[allow(dead_code, reason = "the helpers of all the tests of the binary; this file uses some of them")]
mod common;

use std::path::Path;

use common::{
    ferrobase,
    seed::{column, db_of, fixture_app, report_of, run, seed_command, stderr_of, table},
};
use ferrobase_data::seed::seed_row_id;
use serde_json::{Value, json};

/// The copy of the fixture with `names` installed as Rust packages.
fn app_with(names: &[&str]) -> tempfile::TempDir {
    let app = fixture_app();
    install(app.path(), names);
    app
}

/// A JS package `labeler` with no seed that gives an entry to the registry `fbtest.labels` when its server code loads. The
/// registries of the packages come to a pool through `App::pool_settings` (Task 6); a seed pool without them could not load
/// this package, and the run would fail.
fn add_labeler(app: &Path) {
    let dir = app.join("packages/labeler");
    std::fs::create_dir_all(dir.join("server")).unwrap();
    std::fs::write(
        dir.join("manifest.ts"),
        "export default { name: 'labeler', version: '1.0.0', description: 'Gives a label', peerVersions: { ferrobase: '*', fbtest: '*' }, server: 'server/index.ts' }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("server/index.ts"),
        "import { registries } from 'ferrobase:server'\nregistries.provide('fbtest.labels', 'seed-label')\n",
    )
    .unwrap();
}

fn install(app: &Path, names: &[&str]) {
    std::fs::write(app.join("package.json"), json!({"ferrobase": {"packages": names}}).to_string()).unwrap();
}

/// A fresh run of `app` into `dir` with the environment `test`.
fn fresh(app: &Path, dir: &Path) -> std::process::Output {
    run(&mut seed_command(app, dir, "test", &[]))
}

/// An in-place run of `app` on the database of `dir` with the environment `test`.
fn in_place(app: &Path, dir: &Path) -> std::process::Output {
    run(&mut seed_command(app, dir, "test", &["--in-place"]))
}

/// The rows of a static statement as JSON arrays (the two tables of `fbtest` are the only ones that this file reads).
fn dump(db: &Path, which: &str) -> Vec<Vec<Value>> {
    let conn = ferrobase_data::connection::open(db).unwrap();
    let text = match which {
        "items" => "SELECT * FROM fbtest_items ORDER BY id",
        "titles" => "SELECT id, title FROM fbtest_items ORDER BY id",
        "tokens" => "SELECT * FROM _fbtest_tokens ORDER BY id",
        other => panic!("no static statement for {other}"),
    };
    let mut statement = conn.prepare(text).unwrap();
    let width = statement.column_count();
    statement
        .query_map([], |row| (0..width).map(|index| Ok(value_json(row.get_ref(index)?))).collect::<Result<Vec<_>, _>>())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn value_json(value: rusqlite::types::ValueRef<'_>) -> Value {
    match value {
        rusqlite::types::ValueRef::Null => Value::Null,
        rusqlite::types::ValueRef::Integer(number) => json!(number),
        rusqlite::types::ValueRef::Real(number) => json!(number),
        rusqlite::types::ValueRef::Text(text) => json!(String::from_utf8_lossy(text)),
        rusqlite::types::ValueRef::Blob(bytes) => json!(bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>()),
    }
}

/// The order that `ferrobase package check --json` gives the app.
fn order_of(app: &Path) -> Vec<String> {
    let output = ferrobase(&["package", "check", "--app", app.to_str().unwrap(), "--json"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
    answer["order"].as_array().unwrap().iter().map(|name| name.as_str().unwrap().to_string()).collect()
}

/// U1: a fresh run runs the seed of `fbtest` at its place of the order, whether the package is active or not.
#[test]
fn a_rust_seed_runs_at_its_place() {
    let app = app_with(&["fbtest"]);
    add_labeler(app.path());
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let report = report_of(&fresh(app.path(), one.path()));
    let order = order_of(app.path());
    let seeded: Vec<&str> = report["seeded"].as_array().unwrap().iter().map(|name| name.as_str().unwrap()).collect();
    let wanted: Vec<&str> = order.iter().map(String::as_str).filter(|name| ["demo", "extra", "fbtest"].contains(name)).collect();
    assert!(seeded.contains(&"fbtest"), "{report}");
    assert_eq!(seeded, wanted, "the seeds run in the order of `package check`: {order:?}");

    let db = db_of(one.path());
    let id = seed_row_id("fbtest", "test", "item-1").unwrap();
    assert_eq!(dump(&db, "titles"), vec![vec![json!(id), json!("seeded:test")]]);
    let tokens = dump(&db, "tokens");
    assert_eq!(tokens.len(), 1, "{tokens:?}");
    assert_eq!(tokens[0], vec![json!(seed_row_id("fbtest", "test", "token-1").unwrap()), json!("seed-token")]);
    let owned: Vec<_> = table(&db, "_seeded").into_iter().filter(|row| row["package"] == "fbtest").collect();
    assert_eq!(column(&owned, "collection"), ["fbtest/items"], "the row of the collection is marked and the private row is not");
    assert_eq!(column(&owned, "id"), [id]);

    let again = report_of(&fresh(app.path(), two.path()));
    assert_eq!(report, again);
    for which in ["items", "tokens"] {
        assert_eq!(dump(&db, which), dump(&db_of(two.path()), which), "{which}: two runs give equal rows");
    }
}

/// U2: an in-place run sets the row back after a normal write changed it; the twin of U5.
#[test]
fn a_rust_seed_is_reentrant() {
    let app = app_with(&["fbtest"]);
    let dir = tempfile::tempdir().unwrap();
    report_of(&fresh(app.path(), dir.path()));
    let db = db_of(dir.path());
    let id = seed_row_id("fbtest", "test", "item-1").unwrap();
    {
        let conn = ferrobase_data::connection::open(&db).unwrap();
        let changed = conn.execute("UPDATE fbtest_items SET title = 'visitor' WHERE id = ?1", [&id]).unwrap();
        assert_eq!(changed, 1);
        conn.execute("DELETE FROM _fbtest_tokens", []).unwrap();
    }
    assert_eq!(dump(&db, "titles"), vec![vec![json!(id), json!("visitor")]]);
    let report = report_of(&in_place(app.path(), dir.path()));
    assert_eq!(report["state"], "done", "{report}");
    assert_eq!(dump(&db, "titles"), vec![vec![json!(id), json!("seeded:test")]]);
    assert_eq!(dump(&db, "tokens").len(), 1, "the private row is written again");
}

/// U5: a Rust seed never writes a row that a user made. The twin is U2.
#[test]
fn a_rust_put_never_writes_a_users_row() {
    let app = app_with(&["fbtest"]);
    let dir = tempfile::tempdir().unwrap();
    report_of(&fresh(app.path(), dir.path()));
    let db = db_of(dir.path());
    let users = "user-row-1";
    {
        let conn = ferrobase_data::connection::open(&db).unwrap();
        conn.execute("INSERT INTO fbtest_items (id, title) VALUES (?1, 'mine')", [users]).unwrap();
    }
    install(app.path(), &["fbtest", "fbputprobe"]);
    let output = in_place(app.path(), dir.path());
    assert!(!output.status.success(), "{}", stderr_of(&output));
    let stderr = stderr_of(&output);
    assert!(stderr.contains("seed_failed") && stderr.contains("fbputprobe") && stderr.contains("seed_row_not_seeded"), "{stderr}");
    let titles = dump(&db, "titles");
    let mine = titles.iter().find(|row| row[0] == json!(users)).unwrap_or_else(|| panic!("{titles:?}"));
    assert_eq!(mine[1], json!("mine"), "the row of the user is unchanged");
    let marked: Vec<_> = table(&db, "_seeded").into_iter().filter(|row| row["id"] == users).collect();
    assert!(marked.is_empty(), "the row of the user has no mark: {marked:?}");
    // The twin inside the run: the put of the probe's own row came first and stayed.
    assert!(titles.iter().any(|row| row[0] == json!("probe-row") && row[1] == json!("probe")), "{titles:?}");
}

/// U4: a Rust seed cannot reach the private table of another package. The twin is U1.
#[test]
fn a_rust_seed_cannot_reach_another_private_table() {
    let app = app_with(&["fbtest", "fbscopeprobe"]);
    let dir = tempfile::tempdir().unwrap();
    let output = fresh(app.path(), dir.path());
    assert!(!output.status.success(), "{}", stderr_of(&output));
    let stderr = stderr_of(&output);
    assert!(stderr.contains("seed_failed") && stderr.contains("fbscopeprobe") && stderr.contains("package_scope"), "{stderr}");
    assert!(!stderr.contains("seed_done"), "{stderr}");
}
