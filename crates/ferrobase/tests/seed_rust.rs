//! The seed of a Rust package (plan 4d, Task 11): `fbtest` puts one row and one private-table row at its place of the
//! order, a re-run sets them back, and a Rust seed never writes a row that a user made and never reaches the private table of
//! another package. The fixture of the seed tests has `fbtest` installed with no token, so `fbtest` is inactive: a Rust seed
//! runs for each state of a package. No test sleeps; a process that does not end fails at the hang guard of
//! `common::seed::run`. The one time bound is the 300 ms `seed.limitMs` of the timer test, whose seed never ends.
use crate::common;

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
    let (one, two) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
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
    let dir = ferrobase_testlog::private_tempdir();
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

/// Ruling 10 of the seed dates plan: a Rust seed reads the anchor of its run (`SeedContext::clock_day` and
/// `SeedContext::utc_offset_minutes`), the same that `ctx.clock` of a JS seed gets. The seed of `fbtest` logs them.
#[test]
fn a_rust_seed_reads_the_anchor_of_the_run() {
    let app = app_with(&["fbtest"]);
    let (fixed, today) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let output = fresh(app.path(), fixed.path());
    report_of(&output);
    let stderr = stderr_of(&output);
    assert!(stderr.contains("fbtest seed clock: day 2026-01-01, utcOffsetMinutes 0"), "{stderr}");

    let mut command = seed_command(app.path(), today.path(), "test", &["--test-system-now-ms", "1799000123456"]);
    command.env("FERROBASE_SEED_CLOCK", "today").env("FERROBASE_SEED_UTC_OFFSET_MINUTES", "-300");
    let output = run(&mut command);
    report_of(&output);
    let stderr = stderr_of(&output);
    assert!(stderr.contains("fbtest seed clock: day 2027-01-03, utcOffsetMinutes -300"), "{stderr}");
}

/// U5: a Rust seed never writes a row that a user made. The twin is U2.
#[test]
fn a_rust_put_never_writes_a_users_row() {
    let app = app_with(&["fbtest"]);
    let dir = ferrobase_testlog::private_tempdir();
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
    let dir = ferrobase_testlog::private_tempdir();
    let output = fresh(app.path(), dir.path());
    assert!(!output.status.success(), "{}", stderr_of(&output));
    let stderr = stderr_of(&output);
    assert!(stderr.contains("seed_failed") && stderr.contains("fbscopeprobe") && stderr.contains("package_scope"), "{stderr}");
    assert!(!stderr.contains("seed_done"), "{stderr}");
}

/// A JS package `watcher` with no seed: the `after` hook of each new user `serial-<n>` puts a row of `fbtest/items` with the
/// title `after:serial-<n>:<time>` and enqueues a job that puts one with `job:serial-<n>:<time>`. Each row has a new id, and
/// each time is of the seed clock. (A put
/// of a Rust seed is raw SQL, which starts no `after` hook; the user that it makes is a record write, which does.)
fn add_watcher(app: &Path) {
    let dir = app.join("packages/watcher");
    std::fs::create_dir_all(dir.join("server")).unwrap();
    std::fs::write(
        dir.join("manifest.ts"),
        "export default { name: 'watcher', version: '1.0.0', description: 'Follows the rows of fbtest', peerVersions: { ferrobase: '*', fbtest: '*' }, server: 'server/index.ts' }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("server/index.ts"),
        "import { hooks, jobs, newId } from 'ferrobase:server'\n\
         hooks.after('users', 'create', async ({ record, db }) => {\n\
         \x20   if (!record.name.startsWith('serial-')) return\n\
         \x20   await db.create('fbtest/items', { id: newId(), title: 'after:' + record.name + ':' + Date.now() })\n\
         \x20   await jobs.enqueue('mark', { source: record.name })\n\
         })\n\
         jobs.define('mark', async ({ payload, db }) => {\n\
         \x20   await db.create('fbtest/items', { id: newId(), title: 'job:' + payload.source + ':' + Date.now() })\n\
         })\n",
    )
    .unwrap();
}

/// The `_seq` of each row of `rows` (from `dump(.., "items")`) whose column `column` (0 the id, 1 the title) starts with
/// `prefix`.
fn seqs(rows: &[Vec<Value>], column: usize, prefix: &str) -> Vec<i64> {
    rows.iter()
        .filter(|row| row[column].as_str().is_some_and(|text| text.starts_with(prefix)))
        .map(|row| row[3].as_i64().unwrap())
        .collect()
}

/// Ruling 32: in a fresh run, a Rust seed holds the serial place for its whole run. The `after` runs and the jobs that its
/// writes start wait until it ends: in commit order they come after its last row, and two runs give equal rows (the same ids,
/// times and `_seq`).
#[test]
fn a_rust_seed_holds_the_serial_place_of_a_fresh_run() {
    let app = app_with(&["fbtest", "fbserialprobe"]);
    add_watcher(app.path());
    let (one, two) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let report = report_of(&fresh(app.path(), one.path()));
    assert_eq!(report["state"], "done", "{report}");
    report_of(&fresh(app.path(), two.path()));
    let (first, second) = (dump(&db_of(one.path()), "items"), dump(&db_of(two.path()), "items"));

    // `SERIAL_ROWS` of the probe.
    let rows = 40;
    let (seeded, after, jobs) = (seqs(&first, 0, "serial-"), seqs(&first, 1, "after:serial-"), seqs(&first, 1, "job:serial-"));
    assert_eq!((seeded.len(), after.len(), jobs.len()), (rows, rows, rows), "{first:?}");
    let last_seeded = seeded.iter().max().unwrap();
    let first_follower = after.iter().chain(&jobs).min().unwrap();
    assert!(last_seeded < first_follower, "an after run or a job ran beside the seed: {first:?}");
    assert_eq!(first, second, "two fresh runs give equal rows");
}

/// The first line of `text` that holds `part`, with its index.
fn line_with<'a>(text: &'a str, part: &str) -> Option<(usize, &'a str)> {
    text.lines().enumerate().find(|(_, line)| line.contains(part))
}

/// Removes the JS seeds of the fixture (`demo` and `extra`), so that the Rust packages of the app give its only seeds.
fn without_js_seeds(app: &Path) {
    for name in ["demo", "extra"] {
        let dir = app.join("packages").join(name);
        std::fs::remove_file(dir.join("seed.ts")).unwrap();
        let manifest = std::fs::read_to_string(dir.join("manifest.ts")).unwrap();
        let kept = manifest.replace("    seed: 'seed.ts',\n", "");
        assert_ne!(kept, manifest, "the manifest of {name} names its seed");
        std::fs::write(dir.join("manifest.ts"), kept).unwrap();
    }
}

/// The timer of `seed.limitMs` ends a Rust seed that never returns: `--seed-limit-ms` reaches the limit of a Rust seed. The
/// probe is the only seed of the app, so no other seed meets the limit before it.
#[test]
fn the_timer_of_seed_limit_ms_ends_a_rust_seed() {
    let app = app_with(&["fbhangprobe"]);
    without_js_seeds(app.path());
    let dir = ferrobase_testlog::private_tempdir();
    let output = run(&mut seed_command(app.path(), dir.path(), "test", &["--seed-limit-ms", "300"]));
    let stderr = stderr_of(&output);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("the seed of the Rust package fbhangprobe did not end within 300 ms (seed.limitMs)"), "{stderr}");
}

/// `seed.limitMs` ends a Rust seed whose blocking work goes on: the run stops that work (each later put fails with
/// `seed_ended`) and waits for it before it records the run `failed`. No row comes after the stop.
///
/// The limit is the test seam `--test-seed-limit-on-signal`: the probe meets it after its first put, and no seed has a
/// timer of its own (the default limit is longer than the hang guard). A timer of 300 ms raced the other seeds of the run
/// and the puts of the probe on a loaded host.
#[test]
fn a_rust_seed_at_its_limit_stops_its_blocking_work_first() {
    let app = app_with(&["fbtest"]);
    let dir = ferrobase_testlog::private_tempdir();
    report_of(&fresh(app.path(), dir.path()));
    install(app.path(), &["fbtest", "fbstopprobe"]);
    let output = run(&mut seed_command(app.path(), dir.path(), "test", &["--in-place", "--test-seed-limit-on-signal"]));
    let stderr = stderr_of(&output);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("the seed of the Rust package fbstopprobe did not end within") && stderr.contains("seed.limitMs"), "{stderr}");

    let stopped = line_with(&stderr, "fbstopprobe_stopped:");
    assert!(stopped.is_some_and(|(_, line)| line.contains("seed_ended")), "the work stops at a put that fails with seed_ended: {stderr}");
    let failed = line_with(&stderr, "seed_partly_done");
    assert!(
        stopped.zip(failed).is_some_and(|((stop, _), (fail, _))| stop < fail),
        "the work stops before the run records its failure: {stderr}"
    );
    let line = stopped.map_or_default(|(_, line)| line);
    let puts: usize = line.split("fbstopprobe_stopped: ").nth(1).and_then(|rest| rest.split(' ').next()).unwrap().parse().unwrap();
    assert!(puts >= 1, "the probe meets its limit after its first put: {stderr}");
    let db = db_of(dir.path());
    let rows = dump(&db, "items").iter().filter(|row| row[0].as_str().is_some_and(|id| id.starts_with("stop-"))).count();
    assert_eq!(rows, puts, "no row is written after the stop");
    let runs = table(&db, "_seed_runs");
    assert_eq!(runs.last().and_then(|run| run["state"].as_str()), Some("failed"), "{runs:?}");
}
