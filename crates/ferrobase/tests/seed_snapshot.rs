//! The snapshot of a seed run and its start path (plan 4d, Task 7): `ferrobase-test seed-snapshot` runs `seed_at_start` on a
//! locked data directory. The fixture `tests/fixtures/seed` has the packages `demo` and `extra`. The key, the prune and the
//! check of an empty database are unit tests of `src/seed_snapshot.rs`. No test sleeps or bounds a time; each wait is on a
//! line or on the end of a process, and `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "the helpers of all the tests of the binary; this file uses some of them")]
mod common;

use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread::JoinHandle,
};

use common::{
    auth_json, ferrobase_test,
    seed::{db_of, dump, fixture_app, meta, report_of, run, seed_command, stderr_of, table},
    start_app,
};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::Value;

const EXTRA_SEED: &str = "packages/extra/seed.ts";

/// `ferrobase-test seed-snapshot --app <app> --data <data> --env <env> <more>`, with `info` lines on stderr.
fn snapshot_command(app: &Path, data: &Path, env: &str, more: &[&str]) -> Command {
    let mut command = ferrobase_test(&["seed-snapshot", "--app", app.to_str().unwrap(), "--data", data.to_str().unwrap(), "--env", env]);
    command.args(more).env("RUST_LOG", "info");
    command
}

/// The directory of the snapshots of the app copy.
fn cache_of(app: &Path) -> PathBuf {
    app.join(".ferrobase/cache/seed")
}

/// The names of the entries of `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// Q5 (fact B5): a data directory after one start and stop with no client write has `_meta('seq') = 0` and no user.
#[test]
fn a_fresh_start_leaves_seq_zero() {
    let app = fixture_app();
    let data = tempfile::tempdir().unwrap();
    drop(start_app(app.path(), data.path()));
    let db = db_of(data.path());
    assert_eq!(meta(&db, "seq"), Some(0));
    assert!(table(&db, "users").is_empty());
}

/// N9, the case of a real database: the database of a start that stopped with no write counts as empty, so it gets the
/// snapshot. Its twin, a database with a user, is N8.
#[test]
fn a_database_after_a_start_gets_the_snapshot() {
    let app = fixture_app();
    let data = tempfile::tempdir().unwrap();
    drop(start_app(app.path(), data.path()));
    let report = report_of(&run(&mut snapshot_command(app.path(), data.path(), "test", &[])));
    assert_eq!(report["inPlace"], false, "{report}");
    assert_eq!(report["made"], true, "{report}");
    assert_eq!(table(&db_of(data.path()), "users").len(), 1, "the seeded user is there");
}

/// N1: the first start makes the snapshot, the second reuses it; the data of both is the data of a fresh run; the database
/// ids differ; the cache holds one snapshot and no scratch directory; the modes are private.
#[test]
fn a_snapshot_is_made_then_reused() {
    let app = fixture_app();
    let (one, two, direct) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let first = report_of(&run(&mut snapshot_command(app.path(), one.path(), "test", &[])));
    assert_eq!(first["made"], true, "{first}");
    assert_eq!(first["inPlace"], false, "{first}");
    let key = first["key"].as_str().unwrap().to_string();
    assert_eq!(key.len(), 64, "{first}");
    let second = report_of(&run(&mut snapshot_command(app.path(), two.path(), "test", &[])));
    assert_eq!(second["made"], false, "{second}");
    assert_eq!(second["key"], key.as_str(), "{second}");

    report_of(&run(&mut seed_command(app.path(), direct.path(), "test", &[])));
    let (a, b, c) = (dump(&db_of(one.path())), dump(&db_of(two.path())), dump(&db_of(direct.path())));
    assert!(!a.is_empty());
    assert_eq!(a, b, "the two restores have the same data");
    assert_eq!(a, c, "a restore has the data of a fresh run");
    let (id_one, id_two) = (meta(&db_of(one.path()), "database_id"), meta(&db_of(two.path()), "database_id"));
    assert!(id_one.is_some() && id_two.is_some());
    assert_ne!(id_one, id_two, "a copy has a new database id");

    let cache = cache_of(app.path());
    let entries = names(&cache);
    let mut wanted = ["lock".to_string(), key.clone()];
    wanted.sort();
    assert_eq!(entries, wanted, "one snapshot, and no run or tmp directory");
    for entry in walk(&cache) {
        let mode = std::fs::metadata(&entry).unwrap().permissions().mode() & 0o777;
        let want = if entry.is_dir() { 0o700 } else { 0o600 };
        assert_eq!(mode, want, "{}", entry.display());
    }
    let restored = one.path().join("db");
    assert_eq!(std::fs::metadata(&restored).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(std::fs::metadata(db_of(one.path())).unwrap().permissions().mode() & 0o777, 0o600);
}

/// The cache directory and each path below it.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut found = vec![dir.to_path_buf()];
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(walk(&path));
        } else {
            found.push(path);
        }
    }
    found
}

/// A running command with its stderr read line by line on a thread.
struct Process {
    child: Child,
    lines: mpsc::Receiver<String>,
    seen: Vec<String>,
    stdout: Option<JoinHandle<String>>,
}

impl Process {
    fn spawn(mut command: Command) -> Process {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let (send, lines) = mpsc::channel();
        let pipe = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let mut out = child.stdout.take().unwrap();
        let stdout = std::thread::spawn(move || {
            let mut text = String::new();
            out.read_to_string(&mut text).unwrap();
            text
        });
        Process { child, lines, seen: Vec::new(), stdout: Some(stdout) }
    }

    /// Reads lines of stderr until one holds `needle`.
    fn wait_for(&mut self, needle: &str) {
        loop {
            match self.lines.recv_timeout(HANG_GUARD) {
                Ok(line) => {
                    let found = line.contains(needle);
                    self.seen.push(line);
                    if found {
                        return;
                    }
                }
                Err(error) => {
                    let _ = self.child.kill();
                    panic!("no line with {needle:?} ({error}); stderr:\n{}", self.seen.join("\n"));
                }
            }
        }
    }

    /// Sends one line on stdin and closes it.
    fn send_line(&mut self) {
        let mut stdin = self.child.stdin.take().unwrap();
        stdin.write_all(b"go\n").unwrap();
    }

    /// Waits for the end: the report of stdout and the whole of stderr. The command must have succeeded.
    fn finish(mut self) -> (Value, String) {
        while let Ok(line) = self.lines.recv_timeout(HANG_GUARD) {
            self.seen.push(line);
        }
        let status = self.child.wait().unwrap();
        let stderr = self.seen.join("\n");
        assert!(status.success(), "the command failed: {stderr}");
        let text = self.stdout.take().unwrap().join().unwrap();
        let report = serde_json::from_str(text.lines().last().unwrap_or_default()).unwrap_or_else(|_| panic!("no report: {text}"));
        (report, stderr)
    }
}

/// N4: two starts at one time make one snapshot. The first holds the lock inside its make; the second is seen to wait on the
/// lock; then the first goes on. The twin of the wait is the second start after the first ended (N1).
#[test]
fn two_makes_at_one_time_run_one_seed() {
    let app = fixture_app();
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut maker = Process::spawn(snapshot_command(app.path(), one.path(), "test", &["--test-hold-make"]));
    maker.wait_for("seed_snapshot_lock_held");
    let mut waiter = Process::spawn(snapshot_command(app.path(), two.path(), "test", &[]));
    waiter.wait_for("seed_snapshot_lock_wait");
    maker.send_line();
    let (made, made_log) = maker.finish();
    let (reused, reused_log) = waiter.finish();
    assert_eq!(made["made"], true, "{made}");
    assert_eq!(reused["made"], false, "{reused}");
    assert_eq!(made["key"], reused["key"]);
    assert!(made_log.contains("seed_snapshot_made"), "{made_log}");
    assert!(reused_log.contains("seed_snapshot_reused"), "{reused_log}");
    assert!(!reused_log.contains("seed_ran"), "the second start ran no seed: {reused_log}");
    let (a, b) = (dump(&db_of(one.path())), dump(&db_of(two.path())));
    assert!(!a.is_empty());
    assert_eq!(a, b);
}

/// N5: a seed that throws leaves no snapshot, no run directory and no database in the data directory.
#[test]
fn a_failed_make_leaves_nothing() {
    let app = fixture_app();
    std::fs::write(app.path().join(EXTRA_SEED), "export default async () => { throw new Error('broken seed') }\n").unwrap();
    let data = tempfile::tempdir().unwrap();
    let output = run(&mut snapshot_command(app.path(), data.path(), "test", &[]));
    assert!(!output.status.success());
    let stderr = stderr_of(&output);
    assert!(stderr.contains("seed_failed") && stderr.contains("broken seed"), "{stderr}");
    assert_eq!(names(&cache_of(app.path())), ["lock".to_string()], "no snapshot and no run directory");
    assert!(!data.path().join("db").exists(), "the data directory has no database");
}

/// The server-code settings of the operator reach the seed pool of a make (here a runtime memory of 1 MiB, which no seed
/// call fits); a failed make leaves no snapshot. The twin is N1.
#[test]
fn the_server_code_settings_reach_the_make() {
    let app = fixture_app();
    let data = tempfile::tempdir().unwrap();
    let output = run(&mut snapshot_command(app.path(), data.path(), "test", &["--test-runtime-memory-mb", "1"]));
    let stderr = stderr_of(&output).to_lowercase();
    assert!(!output.status.success(), "{stderr}");
    assert!(!stderr.contains("unexpected argument"), "{stderr}");
    assert!(stderr.contains("failed to load"), "{stderr}");
    assert_eq!(names(&cache_of(app.path())), ["lock".to_string()]);
}

/// N6: a master key from the environment is refused: its snapshot would hold secrets that the key wraps. The twin is N1.
#[test]
fn a_key_from_the_env_is_refused() {
    let app = fixture_app();
    let data = tempfile::tempdir().unwrap();
    let key = "A".repeat(43);
    let output = run(snapshot_command(app.path(), data.path(), "test", &[]).env("FERROBASE_SECRET_KEY", key));
    assert!(!output.status.success());
    assert!(stderr_of(&output).contains("seed_key_from_env"), "{}", stderr_of(&output));
    assert!(!cache_of(app.path()).exists(), "nothing was made");
}

/// N8: a database with data is not restored: the start asks for an in-place run, makes no snapshot and keeps each user.
#[test]
fn a_database_with_data_is_not_restored() {
    let app = fixture_app();
    let data = tempfile::tempdir().unwrap();
    report_of(&run(&mut seed_command(app.path(), data.path(), "test", &[])));
    let made = auth_json(
        data.path(),
        &["create-user", "--email", "zed@example.test", "--role", "member", "--password-stdin"],
        "a long password of zed\n",
    );
    assert_eq!(made["ok"], true, "{made}");
    let db = db_of(data.path());
    let before = dump(&db);
    let report = report_of(&run(&mut snapshot_command(app.path(), data.path(), "test", &[])));
    assert_eq!(report["inPlace"], true, "{report}");
    assert_eq!(report["made"], false, "{report}");
    assert!(report["key"].is_null(), "{report}");
    assert!(!cache_of(app.path()).exists(), "no snapshot directory was made");
    assert_eq!(dump(&db), before, "the data is as it was");
    let emails: Vec<String> = table(&db, "users").iter().map(|row| row["email"].as_str().unwrap().to_string()).collect();
    assert!(emails.contains(&"zed@example.test".to_string()), "{emails:?}");
}
