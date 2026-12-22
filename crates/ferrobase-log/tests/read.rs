//! The reader of the log database (Task 3 of part 1e-4).

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use ferrobase_data::TestClock;
use ferrobase_log::database::{DatabaseConfig, LogError};
use ferrobase_log::layer::Delivery;
use ferrobase_log::read::{Query, ReadLine, Since, check_file_as, read, read_bounded};
use tempfile::TempDir;
use tracing::Level;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::layer::SubscriberExt;

/// The longest wait for a thread of a test; a test that passes never reaches it.
const HANG_GUARD: Duration = Duration::from_secs(60);
const T: i64 = 1_765_000_000_000;

/// The log file below the resolved data directory: the reader opens a path with no link in it.
fn log_file(data: &Path) -> std::path::PathBuf {
    fs::canonicalize(data).expect("the data directory").join("db").join("logs.sqlite")
}

fn guarded<R: Send + 'static>(work: impl FnOnce() -> R + Send + 'static) -> R {
    let (done, wait) = mpsc::channel();
    let thread = ferrobase_log::spawn_thread(move || {
        let _ = done.send(work());
    });
    let result = wait.recv_timeout(HANG_GUARD).expect("the work ended within the hang guard");
    thread.join().expect("the thread ended");
    result
}

fn flush(delivery: &Delivery) {
    let delivery = delivery.clone();
    guarded(move || delivery.flush());
}

fn stop(delivery: &Delivery) {
    let delivery = delivery.clone();
    guarded(move || delivery.stop());
}

fn with_delivery<R>(clock: &TestClock, work: impl FnOnce(&Delivery) -> R) -> R {
    ferrobase_testlog::keep_call_sites_open();
    let (delivery, parts) = Delivery::new(Arc::new(clock.clone()));
    let subscriber = tracing_subscriber::registry().with(parts);
    tracing::subscriber::with_default(subscriber, || work(&delivery))
}

fn open(delivery: &Delivery, data: &Path) {
    delivery.open_database(data, DatabaseConfig { level: LevelFilter::TRACE, keep_days: 14 }).expect("the database opens");
}

fn emit_four(clock: &TestClock) {
    tracing::info!("a1");
    clock.advance(Duration::from_secs(60));
    tracing::warn!(title = "grep-me", "a2");
    clock.advance(Duration::from_secs(60));
    tracing::error!("a3");
    clock.advance(Duration::from_secs(60));
    tracing::debug!("a4");
}

/// A data directory with `a1` to `a4`, and its delivery stopped.
fn filled() -> TempDir {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(T);
    with_delivery(&clock, |delivery| {
        open(delivery, data.path());
        emit_four(&clock);
        flush(delivery);
        stop(delivery);
    });
    data
}

fn query(min_level: Level) -> Query {
    Query { min_level, since: None, grep: None, limit: 100 }
}

fn messages(lines: &[ReadLine]) -> Vec<&str> {
    lines.iter().map(|line| line.message.as_str()).collect()
}

fn names(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir).expect("a directory").map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned()).collect()
}

/// The effective user: the owner of a directory that this process made.
fn own_euid(dir: &Path) -> u32 {
    MetadataExt::uid(&fs::metadata(dir).expect("metadata"))
}

#[test]
fn r1_filters_and_order() {
    let data = filled();
    let file = log_file(data.path());
    let now = T + 180_000;

    let (lines, more) = read(&file, &query(Level::WARN), now).expect("read");
    assert_eq!(messages(&lines), ["a2", "a3"]);
    assert!(!more);
    assert_eq!(lines[0].at, "2025-12-06T05:47:40.000Z");
    assert_eq!(lines[0].level, "warn");

    let grep = |text: &str| Query { grep: Some(text.to_owned()), ..query(Level::TRACE) };
    let (lines, _) = read(&file, &grep("grep-me"), now).expect("read");
    assert_eq!(messages(&lines), ["a2"]);
    let (lines, _) = read(&file, &grep("a3"), now).expect("read");
    assert_eq!(messages(&lines), ["a3"]);

    let since = Query { since: Some(Since::Ago(90_000)), ..query(Level::TRACE) };
    let (lines, _) = read(&file, &since, now).expect("read");
    assert_eq!(messages(&lines), ["a3", "a4"]);

    let since = Query { since: Some(Since::Time("2025-12-06T05:47:40Z".to_owned())), ..query(Level::TRACE) };
    let (lines, _) = read(&file, &since, now).expect("read");
    assert_eq!(messages(&lines), ["a2", "a3", "a4"]);

    let limited = Query { limit: 2, ..query(Level::TRACE) };
    let (lines, more) = read(&file, &limited, now).expect("read");
    assert_eq!(messages(&lines), ["a3", "a4"]);
    assert!(more);
    let limited = Query { limit: 4, ..query(Level::TRACE) };
    let (lines, more) = read(&file, &limited, now).expect("read");
    assert_eq!(messages(&lines), ["a1", "a2", "a3", "a4"]);
    assert!(!more);
}

#[test]
fn r2_beside_a_live_writer() {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(T);
    let db = data.path().join("db");
    with_delivery(&clock, |delivery| {
        open(delivery, data.path());
        tracing::info!("b1");
        tracing::info!("b2");
        flush(delivery);
        let before = names(&db);
        let (lines, _) = read(&log_file(data.path()), &query(Level::TRACE), T).expect("read");
        assert_eq!(messages(&lines), ["b1", "b2"]);
        assert_eq!(names(&db), before);

        tracing::info!("b3");
        flush(delivery);
        let (lines, _) = read(&log_file(data.path()), &query(Level::TRACE), T).expect("read");
        assert_eq!(messages(&lines), ["b1", "b2", "b3"]);
        assert_eq!(names(&db), before);
        stop(delivery);
    });
}

#[test]
fn r3_a_read_changes_nothing() {
    let data = filled();
    let db = data.path().join("db");
    let file = log_file(data.path());
    let bytes = fs::read(&file).expect("the file");
    let before = names(&db);
    assert!(!before.contains("logs.sqlite-wal"), "a stopped delivery leaves no -wal file");
    let (lines, _) = read(&file, &query(Level::TRACE), T).expect("read");
    assert_eq!(lines.len(), 4);
    assert_eq!(fs::read(&file).expect("the file"), bytes);
    assert_eq!(names(&db), before);
}

#[test]
fn r4_the_checks_of_the_file() {
    let data = filled();
    let file = log_file(data.path());
    let euid = own_euid(data.path());
    // The path is the resolved one (a data directory behind a link is followed, the file below it is not).
    assert_eq!(check_file_as(data.path(), euid).expect("a good file"), file);

    match check_file_as(data.path(), euid + 1) {
        Err(LogError::File { rule, .. }) => assert!(rule.contains("another user"), "{rule}"),
        other => panic!("another owner is refused: {other:?}"),
    }

    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).expect("mode");
    match check_file_as(data.path(), euid) {
        Err(LogError::File { rule, .. }) => assert!(rule.contains("the group or others can read or write it"), "{rule}"),
        other => panic!("mode 0640 is refused: {other:?}"),
    }
    assert_eq!(fs::metadata(&file).expect("metadata").permissions().mode() & 0o777, 0o640, "the reader fixes nothing");

    let linked = ferrobase_testlog::private_tempdir();
    private_db(linked.path());
    let good = filled();
    symlink(log_file(good.path()), log_file(linked.path())).expect("a link");
    match check_file_as(linked.path(), euid) {
        Err(LogError::File { rule, .. }) => assert!(rule.contains("link"), "{rule}"),
        other => panic!("a link is refused: {other:?}"),
    }

    let empty = ferrobase_testlog::private_tempdir();
    private_db(empty.path());
    assert!(matches!(check_file_as(empty.path(), euid), Err(LogError::Missing(_))));
    let none = ferrobase_testlog::private_tempdir();
    assert!(matches!(check_file_as(none.path(), euid), Err(LogError::Missing(_))));
}

fn private_db(data: &Path) {
    let db = data.join("db");
    fs::create_dir(&db).expect("db");
    fs::set_permissions(&db, fs::Permissions::from_mode(0o700)).expect("mode");
}

#[test]
fn r4b_a_loose_db_directory_a_second_name_and_a_link_to_the_data() {
    let data = filled();
    let euid = own_euid(data.path());
    let db = data.path().join("db");
    for mode in [0o770, 0o707, 0o777] {
        fs::set_permissions(&db, fs::Permissions::from_mode(mode)).expect("mode");
        match check_file_as(data.path(), euid) {
            Err(LogError::File { rule, .. }) => assert!(rule.contains("the group or others can write it"), "{mode:o}: {rule}"),
            other => panic!("db/ with mode {mode:o} is refused: {other:?}"),
        }
        assert_eq!(fs::metadata(&db).expect("metadata").permissions().mode() & 0o777, mode, "the reader fixes nothing");
    }
    fs::set_permissions(&db, fs::Permissions::from_mode(0o750)).expect("mode");
    assert!(check_file_as(data.path(), euid).is_ok(), "a db/ that others cannot write is read");
    fs::set_permissions(&db, fs::Permissions::from_mode(0o700)).expect("mode");

    let second = db.join("second-name");
    fs::hard_link(log_file(data.path()), &second).expect("a hard link");
    match check_file_as(data.path(), euid) {
        Err(LogError::File { rule, .. }) => assert!(rule.contains("more than one name"), "{rule}"),
        other => panic!("a hard link is refused: {other:?}"),
    }
    fs::remove_file(&second).expect("remove");

    // A data directory behind a link is the normal case (macOS temporary directories are).
    let outer = ferrobase_testlog::private_tempdir();
    let door = outer.path().join("door");
    symlink(data.path(), &door).expect("a link");
    let file = check_file_as(&door, euid).expect("a data directory behind a link");
    let (lines, _) = read(&file, &query(Level::TRACE), T).expect("read");
    assert_eq!(lines.len(), 4);
}

#[test]
fn r4c_the_open_does_not_follow_a_link() {
    let data = filled();
    let outer = ferrobase_testlog::private_tempdir();
    let door = fs::canonicalize(outer.path()).expect("canonical").join("logs-link.sqlite");
    symlink(log_file(data.path()), &door).expect("a link");
    assert!(matches!(read(&door, &query(Level::TRACE), T), Err(LogError::Sqlite { .. })), "a swap for a link is not followed");
}

#[test]
fn r6_a_wal_file_with_no_shm_file() {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(T);
    let copy = ferrobase_testlog::private_tempdir();
    private_db(copy.path());
    with_delivery(&clock, |delivery| {
        open(delivery, data.path());
        emit_four(&clock);
        flush(delivery);
        // A crash leaves the database and its -wal file, and no -shm file.
        let from = data.path().join("db");
        let to = copy.path().join("db");
        for name in ["logs.sqlite", "logs.sqlite-wal"] {
            fs::copy(from.join(name), to.join(name)).expect("copy");
        }
        stop(delivery);
    });
    let db = copy.path().join("db");
    let before = names(&db);
    assert!(before.contains("logs.sqlite-wal") && !before.contains("logs.sqlite-shm"), "{before:?}");
    let sizes = |dir: &Path| -> Vec<(String, Vec<u8>)> {
        names(dir).into_iter().map(|name| (name.clone(), fs::read(dir.join(&name)).expect("a file"))).collect()
    };
    let bytes = sizes(&db);
    let (lines, _) = read(&log_file(copy.path()), &query(Level::TRACE), T).expect("read");
    assert_eq!(messages(&lines), ["a1", "a2", "a3", "a4"]);
    assert_eq!(names(&db), before, "no -shm file was made");
    assert_eq!(sizes(&db), bytes, "no file changed");
}

#[test]
fn r7_the_bytes_of_a_read_are_bounded() {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(T);
    with_delivery(&clock, |delivery| {
        open(delivery, data.path());
        for tag in ["w1", "w2", "w3", "w4"] {
            tracing::info!("{tag}{}", "x".repeat(100));
        }
        flush(delivery);
        stop(delivery);
    });
    let file = log_file(data.path());
    let (lines, more) = read_bounded(&file, &query(Level::TRACE), T, 250).expect("read");
    assert!(!lines.is_empty() && lines.len() < 4, "the bound cut the rows: {}", lines.len());
    assert!(more);
    assert!(lines.last().expect("a row").message.starts_with("w4"), "the newest rows are kept");
    let (lines, more) = read_bounded(&file, &query(Level::TRACE), T, 0).expect("read");
    assert_eq!(lines.len(), 1, "one row is always given");
    assert!(more);
    let (lines, more) = read(&file, &query(Level::TRACE), T).expect("read");
    assert_eq!((lines.len(), more), (4, false));
}

#[test]
fn r8_stop_does_not_wait_for_a_reader() {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(T);
    with_delivery(&clock, |delivery| {
        // A busy wait of an hour: a stop that waits for the reader hangs, and `stop` fails at the hang guard.
        delivery.set_busy_timeout_for_tests(Duration::from_secs(3_600));
        open(delivery, data.path());
        emit_four(&clock);
        flush(delivery);
        let reader = ferrobase_data::connection::open_unchanged(&log_file(data.path()), true).expect("a reader");
        reader.execute_batch("BEGIN").expect("begin");
        let count: i64 = reader.query_row("SELECT count(*) FROM logs", [], |row| row.get(0)).expect("count");
        assert_eq!(count, 4);
        stop(delivery);
        drop(reader);
    });
}

#[test]
fn r5_since_forms() {
    assert_eq!(Since::parse("30s").expect("s"), Since::Ago(30_000));
    assert_eq!(Since::parse("15m").expect("m"), Since::Ago(900_000));
    assert_eq!(Since::parse("2h").expect("h"), Since::Ago(7_200_000));
    assert_eq!(Since::parse("7d").expect("d"), Since::Ago(604_800_000));
    assert_eq!(Since::parse("2026-12-13T10:00:00Z").expect("time"), Since::Time("2026-12-13T10:00:00Z".to_owned()));
    assert!(Since::parse("").is_err());
    assert_eq!(Since::parse("2026-12-13T10:00:00.250+01:00").expect("offset"), Since::Time("2026-12-13T10:00:00.250+01:00".to_owned()));
    // The forms that SQLite reads and that are no RFC 3339 time are refused before SQL.
    let others =
        ["10x", "now", "2026-12-13", "2460000", "2026-12-13 10:00:00", "2026-12-13T10:00:00", "2026-13-13T10:00:00Z", "1234567890d"];
    for text in others {
        assert!(matches!(Since::parse(text), Err(LogError::Query(_))), "{text}");
    }

    let data = filled();
    let file = log_file(data.path());
    for text in ["junk", "10x", "now", "2460000", "2026-12-13"] {
        let bad = Query { since: Some(Since::Time(text.to_owned())), ..query(Level::TRACE) };
        assert!(matches!(read(&file, &bad, T), Err(LogError::Query(_))), "{text}");
    }
}
