//! The snapshot of a seed run and its start path (plan 4d, Task 7): `ferrobase-test seed-snapshot` runs `seed_at_start` on a
//! locked data directory. The fixture `tests/fixtures/seed` has the packages `demo` and `extra`. The key, the prune and the
//! check of an empty database are unit tests of `src/seed_snapshot.rs`. No test sleeps or bounds a time; each wait is on a
//! line or on the end of a process, and `HANG_GUARD` is a failure path only.
use crate::common;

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

/// `ferrobase-test seed-snapshot --app <app> --data <data> --env <env> <more>`, with `info` lines on stderr. The limits
/// are the real ones, as for `common::seed::seed_command`.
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
    let data = ferrobase_testlog::private_tempdir();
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
    let data = ferrobase_testlog::private_tempdir();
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
    let (one, two, direct) =
        (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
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

/// Plan test-e2e, ruling 9: the package settings that the seed run gets are in the key. Two values of a setting give two keys
/// and two snapshots; the same value reuses its snapshot. A secret of a package is not in the key: a change of it reuses the
/// snapshot. The seed records the setting and the secret that it read in a note, so a wrong env name of either one shows:
/// the seed saw each value that the test gave.
#[test]
fn the_package_settings_are_in_the_key_and_a_secret_is_not() {
    let app = fixture_app();
    let manifest = app.path().join("packages/extra/manifest.ts");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let declared = "    seed: 'seed.ts',\n    config: { color: { type: 'string', default: 'blue', description: 'A color' } },\n    \
                    secrets: { apiKey: { description: 'The key of the package' } },\n";
    assert!(text.contains("    seed: 'seed.ts',\n"), "{text}");
    std::fs::write(&manifest, text.replace("    seed: 'seed.ts',\n", declared)).unwrap();
    let seed = app.path().join("packages/extra/seed.ts");
    let text = std::fs::read_to_string(&seed).unwrap();
    let put = "    await ctx.put('demo/notes', { id: ctx.id('e1'), title: 'extra', owner: ann.id })\n";
    let seen = "    const seen = `seen:${config.get('color')}/${await secrets.get('apiKey')}`\n    \
                await ctx.put('demo/notes', { id: ctx.id('e1'), title: seen, owner: ann.id })\n";
    assert!(text.contains(put), "{text}");
    std::fs::write(&seed, format!("import {{ config, secrets }} from 'ferrobase:server'\n{}", text.replace(put, seen))).unwrap();
    let start = |color: &str, secret: &str| {
        let data = ferrobase_testlog::private_tempdir();
        let report = report_of(&run(snapshot_command(app.path(), data.path(), "test", &[])
            .env("FERROBASE_PKG_EXTRA_COLOR", color)
            .env("FERROBASE_PKG_EXTRA_API_KEY", secret)));
        let notes = table(&db_of(data.path()), "demo_notes");
        let seen: Vec<String> =
            notes.iter().filter_map(|row| row.get("title")?.as_str()?.strip_prefix("seen:").map(String::from)).collect();
        (report["key"].as_str().unwrap().to_string(), report["made"].clone(), seen)
    };

    let (red, red_made, red_seen) = start("red", "secret-one");
    let (green, green_made, green_seen) = start("green", "secret-one");
    let (red_again, red_again_made, red_again_seen) = start("red", "secret-two");
    assert_eq!(red_seen, ["red/secret-one"], "the seed saw the setting and the secret");
    assert_eq!(green_seen, ["green/secret-one"], "the seed saw the setting and the secret");
    assert_ne!(red, green, "two values of a setting give two keys");
    assert_eq!((red_made, green_made), (Value::Bool(true), Value::Bool(true)), "each value makes its snapshot");
    assert_eq!(red_again, red, "the same setting and another secret give the same key");
    assert_eq!(red_again_made, Value::Bool(false), "the same setting reuses its snapshot");
    assert_eq!(red_again_seen, ["red/secret-one"], "the reused snapshot holds the data of the first run");
    let mut wanted = vec!["lock".to_string(), red, green];
    wanted.sort();
    assert_eq!(names(&cache_of(app.path())), wanted, "two snapshots");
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
        ferrobase_log::spawn_thread(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let mut out = child.stdout.take().unwrap();
        let stdout = ferrobase_log::spawn_thread(move || {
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
    let (one, two) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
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

/// Fix round 1, item 1: the lock holds from the reuse check to the end of the copy. The start that reuses the oldest of six
/// snapshots stops after the check; a start of a seventh environment must wait, or its prune would remove the snapshot that
/// the first one is about to copy.
#[test]
fn a_prune_cannot_remove_a_snapshot_that_a_start_reuses() {
    let app = fixture_app();
    let mut keys = Vec::new();
    for env in ["e1", "e2", "e3", "e4", "e5"] {
        let data = ferrobase_testlog::private_tempdir();
        keys.push(report_of(&run(&mut snapshot_command(app.path(), data.path(), env, &[])))["key"].as_str().unwrap().to_string());
    }
    let (one, two) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let mut reuser = Process::spawn(snapshot_command(app.path(), one.path(), "e1", &["--test-hold-restore"]));
    reuser.wait_for("seed_snapshot_restore_held");
    let mut maker = Process::spawn(snapshot_command(app.path(), two.path(), "e6", &[]));
    maker.wait_for("seed_snapshot_lock_wait");
    reuser.send_line();
    let (reused, reused_log) = reuser.finish();
    assert_eq!(reused["key"], keys[0].as_str(), "{reused}");
    assert!(!reused_log.contains("seed_snapshot_broken"), "{reused_log}");
    let (made, _) = maker.finish();
    assert_eq!(made["made"], true, "{made}");
    assert!(!names(&cache_of(app.path())).contains(&keys[0]), "the next make pruned the oldest snapshot");
    assert!(!table(&db_of(one.path()), "users").is_empty(), "the reused snapshot was copied");
}

/// Fix round 1, item 9: the lock of a restore is shared. While one start holds it, a second start of the same key restores
/// with no wait. The twin is the wait of a make in the test before.
#[test]
fn two_restores_share_the_lock() {
    let app = fixture_app();
    let (one, two, three) =
        (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    run(&mut snapshot_command(app.path(), one.path(), "test", &[]));
    let mut holder = Process::spawn(snapshot_command(app.path(), two.path(), "test", &["--test-hold-restore"]));
    holder.wait_for("seed_snapshot_restore_held");
    let other = run(&mut snapshot_command(app.path(), three.path(), "test", &[]));
    assert!(other.status.success(), "{}", stderr_of(&other));
    assert!(!stderr_of(&other).contains("seed_snapshot_lock_wait"), "{}", stderr_of(&other));
    holder.send_line();
    holder.finish();
}

/// Fix round 1, item 2: a restore that fails inside `files/` leaves the data directory with no database (no keyed database
/// without its master key), and no temporary directory.
#[test]
fn a_failed_restore_leaves_no_database() {
    let app = fixture_app();
    let (one, two) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let key = report_of(&run(&mut snapshot_command(app.path(), one.path(), "test", &[])))["key"].as_str().unwrap().to_string();
    std::os::unix::fs::symlink(one.path(), cache_of(app.path()).join(&key).join("files/link")).unwrap();
    let output = run(&mut snapshot_command(app.path(), two.path(), "test", &[]));
    assert!(!output.status.success());
    assert!(stderr_of(&output).contains("seed_snapshot_broken"), "{}", stderr_of(&output));
    assert!(!two.path().join("db").exists(), "no database without its key");
    let temp: Vec<String> = names(two.path()).into_iter().filter(|name| name.starts_with("restore-")).collect();
    assert!(temp.is_empty(), "{temp:?}");
}

/// Fix round 1, item 6: a prune that fails after a good make logs a warning, and the start goes on. A scratch directory that
/// cannot be emptied makes the prune fail.
#[test]
fn a_failed_prune_does_not_fail_the_start() {
    let app = fixture_app();
    let stuck = cache_of(app.path()).join("tmp-stuck");
    std::fs::create_dir_all(stuck.join("inner")).unwrap();
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o500)).unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let output = run(&mut snapshot_command(app.path(), data.path(), "test", &[]));
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(output.status.success(), "{}", stderr_of(&output));
    assert!(stderr_of(&output).contains("seed_snapshot_prune_failed"), "{}", stderr_of(&output));
    assert!(!table(&db_of(data.path()), "users").is_empty());
}

/// N5: a seed that throws leaves no snapshot, no run directory and no database in the data directory.
#[test]
fn a_failed_make_leaves_nothing() {
    let app = fixture_app();
    std::fs::write(app.path().join(EXTRA_SEED), "export default async () => { throw new Error('broken seed') }\n").unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let output = run(&mut snapshot_command(app.path(), data.path(), "test", &[]));
    assert!(!output.status.success());
    let stderr = stderr_of(&output);
    assert!(stderr.contains("seed_failed") && stderr.contains("broken seed"), "{stderr}");
    assert_eq!(names(&cache_of(app.path())), ["lock".to_string()], "no snapshot and no run directory");
    assert!(!data.path().join("db").exists(), "the data directory has no database");
}

/// The server-code settings of the operator reach the seed pool of a make (here a runtime memory of 1 MiB, which a hook
/// that makes 4 MiB on a write runtime does not fit); a failed make leaves no snapshot. The twin is N1.
#[test]
fn the_server_code_settings_reach_the_make() {
    let app = fixture_app();
    let path = app.path().join("packages/demo/server/index.ts");
    let code = std::fs::read_to_string(&path).unwrap();
    let large = code.replace("record.stamp = Date.now()", "record.stamp = Date.now() + 0 * 'x'.repeat(4 << 20).length");
    assert_ne!(large, code);
    std::fs::write(&path, large).unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let output = run(&mut snapshot_command(app.path(), data.path(), "test", &["--test-runtime-memory-mb", "1"]));
    let stderr = stderr_of(&output).to_lowercase();
    assert!(!output.status.success(), "{stderr}");
    assert!(!stderr.contains("unexpected argument"), "{stderr}");
    assert!(stderr.contains("out_of_memory"), "{stderr}");
    assert_eq!(names(&cache_of(app.path())), ["lock".to_string()]);
}

/// N6: a master key from the environment is refused: its snapshot would hold secrets that the key wraps. The twin is N1.
#[test]
fn a_key_from_the_env_is_refused() {
    let app = fixture_app();
    let data = ferrobase_testlog::private_tempdir();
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
    let data = ferrobase_testlog::private_tempdir();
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
