//! The helpers of the seed run tests (plan 4d, Task 6): a copy of the fixture, the hidden command `ferrobase-test seed-run`,
//! and the dump of a database.
use std::{
    path::Path,
    process::{Command, Output},
};

use rusqlite::types::ValueRef;
use serde_json::{Map, Value, json};

use super::{copy_dir, ferrobase_test, guarded_output};

pub const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/seed");

/// A copy of the fixture with a link to the example's `node_modules` (the schemas import `@ferrobase/client/schema`).
pub fn fixture_app() -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    copy_dir(Path::new(FIXTURE), app.path());
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
    std::os::unix::fs::symlink(modules, app.path().join("node_modules")).unwrap();
    app
}

/// `ferrobase-test seed-run --app <app> --dir <dir> --env <env> --test-held-limits <more>`, with `info` lines on stderr. The
/// limits are held, as for `common::serve`: a hook of a seed ends by its work, never by the speed of the machine (a seed
/// failed with `hook_timeout` on a loaded machine). The limit of a Rust seed (`--seed-limit-ms`) is not held.
pub fn seed_command(app: &Path, dir: &Path, env: &str, more: &[&str]) -> Command {
    let mut command =
        ferrobase_test(&["seed-run", "--app", app.to_str().unwrap(), "--dir", dir.to_str().unwrap(), "--env", env, "--test-held-limits"]);
    command.args(more).env("RUST_LOG", "info");
    command
}

/// Runs a seed command to its end. A command that does not end is killed at `HANG_GUARD` and fails the test.
pub fn run(command: &mut Command) -> Output {
    guarded_output(command)
}

/// The report that a run printed: the JSON of the last line of stdout. Fails with the stderr of a run that failed.
pub fn report_of(output: &Output) -> Value {
    assert!(output.status.success(), "the seed run failed: {}", String::from_utf8_lossy(&output.stderr));
    let text = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(text.lines().last().unwrap_or_default()).unwrap_or_else(|_| panic!("no report on stdout: {text}"))
}

pub fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The database file of a data directory.
pub fn db_of(dir: &Path) -> std::path::PathBuf {
    dir.join("db/data.sqlite")
}

/// `seed.clock = 2026-03-15`, the day of the tests of the seed clock, and its start: `2026-03-15T12:00:00.000Z`.
pub const CLOCK_DAY: &str = "2026-03-15";
pub const CLOCK_DAY_NOON_MS: i64 = 1_773_576_000_000;

/// Asserts that each seeded note of the data directory `data` has a stamp (`Date.now()` of the seed) in its first second
/// after `start_ms`: the seed clock started there.
pub fn assert_notes_start_at(data: &Path, start_ms: i64) {
    let notes = table(&db_of(data), "demo_notes");
    assert!(!notes.is_empty(), "the seed wrote no note");
    for note in &notes {
        let stamp = note["stamp"].as_i64().unwrap_or_else(|| panic!("no stamp: {note:?}"));
        assert!((start_ms..=start_ms + 1000).contains(&stamp), "the stamp {stamp} is not in the first second after {start_ms}: {note:?}");
    }
}

/// Writes `text` to `path` with mode 0600 (a `.env` file and a configuration file must not be open to others).
pub fn write_private(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// Sets `ferrobase.seed.clock` in the `package.json` of `app` to `clock` (the file is made when the app has none).
pub fn set_package_clock(app: &Path, clock: &str) {
    let path = app.join("package.json");
    let mut package: Value = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap(),
        Err(_) => json!({}),
    };
    package["ferrobase"]["seed"]["clock"] = json!(clock);
    std::fs::write(&path, package.to_string()).unwrap();
}

/// Sets `seed.clock = day` and `seed.utcOffsetMinutes = offset` in the environment of `command`.
pub fn with_seed_clock<'a>(command: &'a mut Command, day: &str, offset: &str) -> &'a mut Command {
    command.env("FERROBASE_SEED_CLOCK", day).env("FERROBASE_SEED_UTC_OFFSET_MINUTES", offset)
}

// The dates of the note `n1` of the fixture seed (plan seed dates, Task 4): `due: ctx.clock.at('+1d10m')`,
// `start: ctx.clock.dayAt({ months: -3, day: 1 })` and `anchor: ctx.clock.day`. '+1d10m' is 86_400_000 + 600_000 =
// 87_000_000 ms after the local midnight, and the local midnight is UTC midnight minus the offset × 60_000.
//
// 2026-01-01T00:00Z is SEED_EPOCH_MS = 1_767_225_600_000. 2026-03-15 is 31 + 28 + 14 = 73 days later:
// 1_767_225_600_000 + 73 × 86_400_000 = 1_773_532_800_000. Offset 60: 1_773_532_800_000 − 3_600_000 + 87_000_000.
pub const DUE_MARCH_15_PLUS_60: i64 = 1_773_616_200_000;
// 2026-04-02 is 31 + 28 + 31 + 1 = 91 days after 2026-01-01: 1_767_225_600_000 + 91 × 86_400_000 = 1_775_088_000_000.
// Offset 60: 1_775_088_000_000 − 3_600_000 + 87_000_000.
pub const DUE_APRIL_2_PLUS_60: i64 = 1_775_171_400_000;
// Offset −300: 1_775_088_000_000 + 18_000_000 + 87_000_000, 6 h (21_600_000) after offset 60.
pub const DUE_APRIL_2_MINUS_300: i64 = 1_775_193_000_000;

/// `(due, start, anchor, _version)` of the note `n1` of the environment `test` of the database `db`.
pub fn dates_of(db: &Path) -> (i64, String, String, i64) {
    let n1 = ferrobase_data::seed::seed_row_id("demo", "test", "n1").unwrap();
    let notes = table(db, "demo_notes");
    let note = notes.iter().find(|note| note["id"] == n1.as_str()).unwrap_or_else(|| panic!("no n1: {notes:?}"));
    let text = |field: &str| note[field].as_str().unwrap_or_else(|| panic!("no text in {field}: {note:?}")).to_string();
    let due = note["due"].as_i64().unwrap_or_else(|| panic!("no due: {note:?}"));
    (due, text("start"), text("anchor"), note["_version"].as_i64().unwrap_or_else(|| panic!("no _version: {note:?}")))
}

fn value_json(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(number) => json!(number),
        ValueRef::Real(number) => json!(number),
        ValueRef::Text(text) => json!(String::from_utf8_lossy(text)),
        ValueRef::Blob(bytes) => json!(bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>()),
    }
}

/// The rows of one table as JSON objects.
fn rows(conn: &rusqlite::Connection, text: &str) -> Vec<Map<String, Value>> {
    let mut statement = conn.prepare(text).unwrap();
    let names: Vec<String> = statement.column_names().iter().map(ToString::to_string).collect();
    statement
        .query_map([], |row| {
            let mut object = Map::new();
            for (index, name) in names.iter().enumerate() {
                object.insert(name.clone(), value_json(row.get_ref(index)?));
            }
            Ok(object)
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The rows of `table` of the database `db`, in id order, as JSON objects. Each table is a static statement.
pub fn table(db: &Path, table: &str) -> Vec<Map<String, Value>> {
    let conn = ferrobase_data::connection::open(db).unwrap();
    let text = match table {
        "users" => "SELECT * FROM users ORDER BY id",
        "_totp" => "SELECT * FROM _totp ORDER BY user",
        "_tombstones" => "SELECT * FROM _tombstones ORDER BY seq",
        "_credentials" => "SELECT * FROM _credentials ORDER BY user",
        "demo_notes" => "SELECT * FROM demo_notes ORDER BY id",
        "demo_logs" => "SELECT * FROM demo_logs ORDER BY id",
        "notes_notes" => "SELECT * FROM notes_notes ORDER BY id",
        "zone_dates" => "SELECT * FROM zone_dates ORDER BY id",
        "_cron" => "SELECT * FROM _cron ORDER BY package, name",
        "_files" => "SELECT * FROM _files ORDER BY id",
        "_jobs" => "SELECT * FROM _jobs ORDER BY id",
        "_seeded" => "SELECT * FROM _seeded ORDER BY id, package, env",
        "_seed_runs" => "SELECT * FROM _seed_runs ORDER BY env, run",
        other => panic!("no static statement for the table {other}"),
    };
    rows(&conn, text)
}

/// The tables of a dump, in order.
const DUMPED: [&str; 6] = ["users", "demo_notes", "demo_logs", "_files", "_jobs", "_seeded"];

/// One JSON line for each row of `users`, `demo_notes`, `demo_logs`, `_files`, `_jobs` and `_seeded`.
pub fn dump(db: &Path) -> String {
    let mut lines = Vec::new();
    for name in DUMPED {
        for row in table(db, name) {
            lines.push(json!({ "table": name, "row": row }).to_string());
        }
    }
    lines.join("\n")
}

/// The string field `field` of each row, in order.
pub fn column(rows: &[Map<String, Value>], field: &str) -> Vec<String> {
    rows.iter().map(|row| row[field].as_str().unwrap_or_default().to_string()).collect()
}

/// The value of `key` of `_meta`.
pub fn meta(db: &Path, key: &str) -> Option<i64> {
    let conn = ferrobase_data::connection::open(db).unwrap();
    conn.query_row("SELECT value FROM _meta WHERE key = ?1", [key], |row| row.get(0)).ok()
}
