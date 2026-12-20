//! The set before a migration (plan 1e-6, Task 9, ruling 11): `serve` makes a database-only set in
//! `<data>/backups/pre-migration/` before a start runs a pending migration, and keeps the last 10; `dev` makes none.
//! Each test runs the real binary on its own copy of the example app and its own private data directory. The order of
//! events comes from the stderr lines of the child, read through a channel, never from time.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;
#[path = "common/dev.rs"]
#[expect(dead_code, reason = "the harness is shared with tests/dev_session.rs, which uses the rest of it")]
mod dev;

use std::{
    io::{BufRead, BufReader, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Stdio},
    sync::{
        atomic::AtomicBool,
        mpsc::{Receiver, RecvTimeoutError},
    },
};

use common::{Server, example_copy, exit_output, ferrobase, serve_command};
use dev::{Harness, repo};
use ferrobase::dev::events::{BackendState, Event};
use ferrobase_backup::{copy::SystemPacer, manifest::Kind, target::LocalTarget};
use ferrobase_sync::test_support::HANG_GUARD;

const MIGRATIONS: &str = "packages/notes/migrations";

/// A data directory with mode 0700 (the umask of the build machine is 002).
fn private_data() -> tempfile::TempDir {
    let data = tempfile::tempdir().unwrap();
    std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    data
}

/// Adds a migration file to the copy of the app. Its one statement writes the marker row `marker` into `notes_notes`:
/// a table that the schema does not declare would fail the shape check of the start, and a package migration writes no `_`
/// table. The row needs a user, which the call makes first (the database exists: the app started once).
fn add_migration(app: &Path, data: &Path, file: &str, marker: &str) {
    common::seed_owner(data);
    std::fs::write(app.join(MIGRATIONS).join(file), common::marker_migration(marker)).unwrap();
}

/// A running `serve`: its stdout, its stdin, and its stderr lines (read by a thread, given through a channel).
struct Start {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    lines: Receiver<String>,
    log: Vec<String>,
}

impl Start {
    fn spawn(app: &Path, data: &Path, more: &[&str]) -> Start {
        let mut command = serve_command(app, data);
        let mut child = command.args(more).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (send, lines) = std::sync::mpsc::channel();
        ferrobase_log::spawn_thread(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Start { child, stdin, stdout, lines, log: Vec::new() }
    }

    /// Reads the stderr lines up to the first one that holds `needle`.
    fn wait_for(&mut self, needle: &str) {
        loop {
            match self.lines.recv_timeout(HANG_GUARD) {
                Ok(line) => {
                    let found = line.contains(needle);
                    self.log.push(line);
                    if found {
                        return;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => panic!("serve ended before {needle:?}:\n{}", self.log.join("\n")),
                Err(RecvTimeoutError::Timeout) => panic!("no {needle:?} within the guard:\n{}", self.log.join("\n")),
            }
        }
    }

    /// Waits for the ready line of stdout.
    fn ready(&mut self) {
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        assert!(line.contains("\"ready\""), "no ready line: {line:?}\n{}", self.log.join("\n"));
    }

    /// Ends the hold of `--test-hold-start`.
    fn release(&mut self) {
        self.stdin.write_all(b"\n").unwrap();
        self.stdin.flush().unwrap();
    }

    /// Stops the server in order (SIGTERM) and returns all its stderr lines.
    fn stop(self) -> Vec<String> {
        let Start { child, stdin, stdout, lines, mut log } = self;
        drop(Server { child, url: String::new() });
        drop((stdin, stdout));
        log.extend(lines);
        log
    }
}

/// One start of `serve` to its ready line, then an orderly stop. Returns the stderr lines.
fn start_and_stop(app: &Path, data: &Path) -> Vec<String> {
    let mut start = Start::spawn(app, data, &[]);
    start.ready();
    start.stop()
}

fn sets_dir(data: &Path) -> PathBuf {
    data.join("backups/pre-migration/sets")
}

/// The sets that have a seal, by id.
fn sealed_sets(data: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(sets_dir(data)) else { return Vec::new() };
    let mut sets: Vec<PathBuf> = entries.map(|entry| entry.unwrap().path()).filter(|path| path.join("seal").is_file()).collect();
    sets.sort();
    sets
}

fn open_read_only(path: &Path) -> rusqlite::Connection {
    ferrobase_data::connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

/// Whether the database at `db` has the marker row `name` of a test migration.
fn has_table(db: &Path, name: &str) -> bool {
    common::has_marker_row(db, name)
}

/// Whether the ledger of the database at `db` holds the migration file `file`.
fn ledger_has(db: &Path, file: &str) -> bool {
    let conn = open_read_only(db);
    let count: i64 = conn.query_row("SELECT count(*) FROM _migrations WHERE name = ?1", [file], |row| row.get(0)).unwrap();
    count == 1
}

fn live_db(data: &Path) -> PathBuf {
    data.join("db/data.sqlite")
}

fn manifest_kind(set: &Path) -> String {
    let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(set.join("manifest.json")).unwrap()).unwrap();
    manifest["kind"].as_str().unwrap().to_string()
}

fn index_of(log: &[String], needles: &[&str]) -> usize {
    log.iter()
        .position(|line| needles.iter().all(|needle| line.contains(needle)))
        .unwrap_or_else(|| panic!("no line with {needles:?}:\n{}", log.join("\n")))
}

/// P1: a new database has no migration applied, so there is nothing to keep and no set.
#[test]
fn a_new_database_makes_no_set() {
    let app = example_copy();
    let data = private_data();
    let log = start_and_stop(app.path(), data.path());
    index_of(&log, &["migrations applied"]);
    assert!(live_db(data.path()).is_file());
    assert!(!sets_dir(data.path()).exists(), "no set for a new database");
}

/// P2: a pending migration on a database that has one applied makes a set first. The set is the database as it was
/// (the ledger without the new file, no table of the migration); its log line comes before `migrations applied`. The
/// twin: a start with no new file makes no new set.
#[test]
fn a_pending_migration_makes_a_set_first() {
    let app = example_copy();
    let data = private_data();
    start_and_stop(app.path(), data.path());
    add_migration(app.path(), data.path(), "0006_p.sql", "mk_p");
    let log = start_and_stop(app.path(), data.path());

    let sets = sealed_sets(data.path());
    assert_eq!(sets.len(), 1, "{log:#?}");
    assert_eq!(manifest_kind(&sets[0]), "pre-migration");
    let copy = sets[0].join("db.sqlite");
    assert!(ledger_has(&copy, "0005_author_note_count.sql"), "the set holds the earlier ledger");
    assert!(!ledger_has(&copy, "0006_p.sql"), "the set has no ledger row of the new file");
    assert!(!has_table(&copy, "mk_p"), "the set has no table of the migration");
    assert!(has_table(&live_db(data.path()), "mk_p"), "the live database has the table");
    assert!(ledger_has(&live_db(data.path()), "0006_p.sql"));
    let done = index_of(&log, &["backup_set_done", "pre-migration"]);
    let applied = index_of(&log, &["migrations applied"]);
    assert!(done < applied, "the set is done before the migration ran:\n{}", log.join("\n"));

    start_and_stop(app.path(), data.path());
    assert_eq!(sealed_sets(data.path()), sets, "a start with no pending migration makes no set");
}

/// Puts a sealed pre-migration set of the time `at_ms` of the stopped database in `data` into the root of the sets. The
/// starts of one test can fall into one second, and a set id sorts by its second: three planted sets of the years 2020
/// to 2022 give the prune an order that does not depend on the clock.
fn plant_set(data: &Path, at_ms: i64) {
    // The backup owner id of the deployment, as its first set makes it (the server is stopped).
    let owner = ferrobase_data::ensure_backup_owner_id(&ferrobase_data::connection::open(live_db(data)).unwrap()).unwrap();
    let source = open_read_only(&live_db(data));
    let target = LocalTarget::open(&data.join("backups/pre-migration")).unwrap();
    target
        .write_db_only_set_blocking(&source, &owner, at_ms, Kind::PreMigration, "planted", &AtomicBool::new(false), &SystemPacer)
        .unwrap();
}

/// P3: the last ten sets stay (ruling 15). Ten older sets, one for each day from 2020-01-01, are planted; each of two starts
/// with a pending migration makes one more, and the prune after it keeps the newest ten: the planted sets go oldest first.
#[test]
fn the_last_ten_stay() {
    let app = example_copy();
    let data = private_data();
    start_and_stop(app.path(), data.path());
    for day in 0..10_i64 {
        plant_set(data.path(), 1_577_836_800_000 + day * 86_400_000);
    }
    let stamps = |data: &Path| -> Vec<String> {
        sealed_sets(data).iter().map(|set| set.file_name().unwrap().to_str().unwrap()[..8].to_string()).collect()
    };
    let planted: Vec<String> = (1..=10).map(|day| format!("202001{day:02}")).collect();
    assert_eq!(stamps(data.path()), planted, "the planted sets");

    add_migration(app.path(), data.path(), "0006_a.sql", "mk_a");
    start_and_stop(app.path(), data.path());
    let after_one = stamps(data.path());
    assert_eq!(after_one.len(), 10, "{after_one:?}");
    assert_eq!(&after_one[..9], &planted[1..], "{after_one:?}");
    assert!(after_one[9].as_str() > "20200110", "the set of the start is the newest: {after_one:?}");

    add_migration(app.path(), data.path(), "0007_b.sql", "mk_b");
    start_and_stop(app.path(), data.path());
    let after_two = stamps(data.path());
    assert_eq!((after_two.len(), after_two[0].as_str()), (10, "20200103"), "{after_two:?}");
    assert!(after_two[8..].iter().all(|stamp| stamp.as_str() > "20200110"), "{after_two:?}");
    // Each set of a start is the database as that start found it: one of them has `mk_a` and not `mk_b`, one has neither.
    let held: Vec<(bool, bool)> = sealed_sets(data.path())[8..]
        .iter()
        .map(|set| (has_table(&set.join("db.sqlite"), "mk_a"), has_table(&set.join("db.sqlite"), "mk_b")))
        .collect();
    assert!(held.contains(&(false, false)) && held.contains(&(true, false)), "{held:?}");
    assert!(held.iter().all(|(_, b)| !b), "no set holds the marker of the last migration: {held:?}");
}

/// P4: a set that cannot be made stops the start before the migration. The twin: with the fault removed the start
/// migrates.
#[test]
fn a_failed_set_stops_the_start_before_the_migration() {
    let app = example_copy();
    let data = private_data();
    start_and_stop(app.path(), data.path());
    add_migration(app.path(), data.path(), "0006_p.sql", "mk_p");
    let backups = data.path().join("backups");
    // The first start made `backups/` for the scheduled target (`backups/local`).
    std::fs::create_dir_all(&backups).unwrap();
    std::fs::set_permissions(&backups, std::fs::Permissions::from_mode(0o700)).unwrap();
    let blocker = backups.join("pre-migration");
    std::fs::write(&blocker, b"not a directory").unwrap();

    let output = exit_output(&mut serve_command(app.path(), data.path()));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("backup_failed"), "{stderr}");
    assert!(stderr.contains("the set before the migrations failed; no migration ran"), "{stderr}");
    assert!(!stderr.contains("the migrations of the database"), "no clause says that migrations failed: {stderr}");
    assert!(!has_table(&live_db(data.path()), "mk_p"), "no migration statement ran");
    assert!(!ledger_has(&live_db(data.path()), "0006_p.sql"));
    assert!(sealed_sets(data.path()).is_empty());

    std::fs::remove_file(&blocker).unwrap();
    start_and_stop(app.path(), data.path());
    assert!(has_table(&live_db(data.path()), "mk_p"), "with the fault removed the start migrates");
    assert_eq!(sealed_sets(data.path()).len(), 1);
}

/// P5: the set is made under the lock of the data directory. The start waits at `--test-hold-start`, after it opened
/// the backend and before `finish_backend` (which makes the set and runs the migration); a command that needs the lock
/// is refused then, and the set is made after the hold.
#[test]
fn the_lock_is_held() {
    let app = example_copy();
    let data = private_data();
    start_and_stop(app.path(), data.path());
    add_migration(app.path(), data.path(), "0006_p.sql", "mk_p");
    let mut start = Start::spawn(app.path(), data.path(), &["--test-hold-start"]);
    start.wait_for("the start waits for a line on stdin");
    assert!(sealed_sets(data.path()).is_empty(), "no set before the hold ends");
    let refused = exit_output(&mut ferrobase(&["data", "new-id", "--data", data.path().to_str().unwrap()]));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("another ferrobase server"), "{stderr}");
    start.release();
    start.ready();
    start.stop();
    assert_eq!(sealed_sets(data.path()).len(), 1);
}

/// P6: `dev` makes no set for a pending migration.
#[tokio::test]
async fn dev_makes_no_set() {
    let mut h = Harness::start(&repo().join("example"), &[], |_| {}).await;
    let migration = "-- ferrobase migration, format 1\n-- up\nUPDATE \"notes_notes\" SET \"title\" = \"title\";\n-- down\nSELECT 1;\n";
    h.send_one(h.write("packages/notes/migrations/0006_probe.sql", migration));
    loop {
        if let Event::Backend { state, message, .. } = h.event().await {
            assert_eq!(state, BackendState::Restarted, "{message:?}");
            break;
        }
    }
    let db = open_read_only(&live_db(&h.data));
    let applied: i64 = db.query_row("SELECT count(*) FROM _migrations WHERE name = '0006_probe.sql'", [], |row| row.get(0)).unwrap();
    assert_eq!(applied, 1, "the migration ran");
    assert!(!h.data.join("backups").exists(), "dev makes no set");
}

/// The blobs of a data directory, read from `files/sha256/` by the hash.
struct DiskBlobs(PathBuf);

impl ferrobase_backup::target::BlobSource for DiskBlobs {
    fn read_blob(&self, hash: &str, sink: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<bool, String> {
        use std::io::Read as _;
        let path = self.0.join("files/sha256").join(&hash[0..2]).join(&hash[2..4]).join(hash);
        let mut file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.to_string()),
        };
        let mut chunk = [0_u8; 8];
        loop {
            match file.read(&mut chunk).map_err(|error| error.to_string())? {
                0 => return Ok(true),
                read => sink(&chunk[..read])?,
            }
        }
    }
}

/// Each file below `dir`, by path.
fn files_below(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_below(&path));
        } else {
            found.push(path);
        }
    }
    found
}

/// BS3: a set with the hash of a file holds the blob; after the blob is removed from `files/`, `backup restore --from
/// pre-migration` brings it back with equal bytes. The set has no `secret.key`, and no file of it holds the master key
/// (ruling 49).
#[test]
fn the_restore_brings_the_blobs_back() {
    let app = example_copy();
    let data = private_data();
    let bytes = b"bs3-bytes of a file";
    let server = common::start_command(&mut serve_command(app.path(), data.path()));
    let token = common::token_for(data.path(), "bs3");
    let answer = ureq::post(&format!("{}/api/files", server.url))
        .set("authorization", &format!("Bearer {token}"))
        .set("x-file-name", "b.txt")
        .set("content-type", "text/plain")
        .send_bytes(bytes)
        .unwrap();
    assert_eq!(answer.status(), 200);
    drop(server);

    let hash = data_encoding::HEXLOWER.encode(&<sha2::Sha256 as sha2::Digest>::digest(bytes));
    let blob = data.path().join("files/sha256").join(&hash[0..2]).join(&hash[2..4]).join(&hash);
    assert_eq!(std::fs::read(&blob).unwrap(), bytes, "the upload made the blob");

    let owner = ferrobase_data::ensure_backup_owner_id(&ferrobase_data::connection::open(live_db(data.path())).unwrap()).unwrap();
    let source = open_read_only(&live_db(data.path()));
    let target = LocalTarget::open(&data.path().join("backups/pre-migration")).unwrap();
    // The second hash has no blob: the set lists it as lost.
    let lost = "ab".repeat(32);
    let blobs = [hash.clone(), lost.clone()];
    let report = target
        .write_db_set_with_blobs_blocking(
            &source,
            &owner,
            1_577_836_800_000,
            Kind::PreMigration,
            "bs3",
            &blobs,
            &DiskBlobs(data.path().to_path_buf()),
            &AtomicBool::new(false),
            &SystemPacer,
        )
        .unwrap();
    assert_eq!((report.blobs, report.blobs_copied), (1, 1));
    drop((source, target));

    let set_dir = sets_dir(data.path()).join(report.set.as_str());
    let key = std::fs::read(data.path().join("secret.key")).unwrap();
    let key = key.trim_ascii();
    assert!(!key.is_empty(), "the data directory has a master key file");
    let held = files_below(&set_dir);
    assert!(!held.is_empty());
    for file in held {
        assert_ne!(file.file_name().unwrap(), "secret.key");
        let content = std::fs::read(&file).unwrap();
        assert!(!content.windows(key.len()).any(|window| window == key), "{} holds the master key", file.display());
    }

    assert_eq!(std::fs::read_to_string(set_dir.join("missing.txt")).unwrap(), format!("{lost}\n"));
    let listed = exit_output(ferrobase(&["backup", "list", "--from", "pre-migration", "--json", "--data"]).arg(data.path()));
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(listed["sets"][0]["blobsMissing"], 1, "the list shows the lost blob: {listed}");

    std::fs::remove_file(&blob).unwrap();
    let id = report.set.as_str().to_string();
    let output =
        exit_output(ferrobase(&["backup", "restore", &id, "--from", "pre-migration", "--replace", "--json", "--data"]).arg(data.path()));
    assert_eq!(output.status.code(), Some(0), "{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    let restored: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(restored["blobsMissing"], 1, "the restore reports the lost blob: {restored}");
    assert_eq!(std::fs::read(&blob).unwrap(), bytes, "the restore brought the blob back");
}
