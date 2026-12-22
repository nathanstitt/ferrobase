//! The log database and the delivery layer (Task 2 of part 1e-4).

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use ferrobase_data::TestClock;
use ferrobase_log::database::{CHANNEL_LINES, DatabaseConfig, LogError, log_file};
use ferrobase_log::layer::Delivery;
use rusqlite::OpenFlags;
use serde_json::{Value, json};
use tracing::level_filters::LevelFilter;
use tracing_subscriber::layer::SubscriberExt;

/// The longest wait for a thread of a test; it ends a test that hangs, and a test that passes never reaches it.
const HANG_GUARD: Duration = Duration::from_secs(60);
const START_MS: i64 = 1_800_000_000_000;
const DAY: Duration = Duration::from_secs(86_400);

type Row = (i64, String, String, String, String, String, Option<String>);

fn config(level: LevelFilter) -> DatabaseConfig {
    DatabaseConfig { level, keep_days: 14 }
}

fn mode(path: impl AsRef<Path>) -> u32 {
    fs::metadata(path).expect("the path exists").permissions().mode() & 0o777
}

/// Runs `work` on a thread and fails the test when it does not end within `HANG_GUARD`.
fn guarded<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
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

/// The rows of the log database, read with a connection of its own.
fn rows(data: &Path) -> Vec<Row> {
    let conn = ferrobase_data::connection::open_with_flags(log_file(data), OpenFlags::SQLITE_OPEN_READ_ONLY).expect("a reader");
    let mut statement =
        conn.prepare("SELECT at, level, target, message, fields, spans, request_id FROM logs ORDER BY id").expect("a statement");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)))
        .expect("a query")
        .collect::<Result<_, _>>()
        .expect("the rows")
}

fn messages(rows: &[Row]) -> Vec<&str> {
    rows.iter().map(|row| row.3.as_str()).collect()
}

fn marked<'a>(rows: &'a [Row], marker: &str) -> Vec<&'a Row> {
    rows.iter().filter(|row| row.3 == marker).collect()
}

fn fields_of(row: &Row) -> Value {
    serde_json::from_str(&row.4).expect("fields are JSON")
}

/// A delivery with its own clock and subscriber; `work` runs with the subscriber as the default of this thread.
fn with_delivery<T>(clock: &TestClock, work: impl FnOnce(&Delivery) -> T) -> T {
    ferrobase_testlog::keep_call_sites_open();
    let (delivery, parts) = Delivery::new(Arc::new(clock.clone()));
    let subscriber = tracing_subscriber::registry().with(parts);
    tracing::subscriber::with_default(subscriber, || work(&delivery))
}

/// A new data directory, a database at `level`, `work`, a flush; gives the rows.
fn run(level: LevelFilter, work: impl FnOnce()) -> Vec<Row> {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    with_delivery(&clock, |delivery| {
        delivery.open_database(data.path(), config(level)).expect("the database opens");
        work();
        flush(delivery);
        let got = rows(data.path());
        delivery.stop();
        got
    })
}

fn all_levels(marker: &str) {
    tracing::error!("{marker}");
    tracing::warn!("{marker}");
    tracing::info!("{marker}");
    tracing::debug!("{marker}");
    tracing::trace!("{marker}");
}

#[test]
fn d1_a_line_at_each_level_reaches_the_file_or_not() {
    for (level, expected) in [
        (LevelFilter::WARN, vec!["error", "warn"]),
        (LevelFilter::INFO, vec!["error", "warn", "info"]),
        (LevelFilter::DEBUG, vec!["error", "warn", "info", "debug"]),
    ] {
        let got = run(level, || all_levels("d1-marker"));
        let levels: Vec<&str> = marked(&got, "d1-marker").iter().map(|row| row.1.as_str()).collect();
        assert_eq!(levels, expected, "setting {level}");
    }
}

#[test]
fn d1_a_delivery_that_is_never_opened_makes_no_directory() {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    with_delivery(&clock, |delivery| {
        all_levels("d1-off-marker");
        flush(delivery);
        assert_eq!(delivery.dropped(), 0);
    });
    assert!(!data.path().join("db").exists(), "an off delivery makes no db directory");
}

#[test]
fn d2_the_columns() {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    with_delivery(&clock, |delivery| {
        delivery.open_database(data.path(), config(LevelFilter::INFO)).expect("the database opens");
        let span = tracing::info_span!(target: "ferrobase::d2", "ferrobase.job", job = "j");
        span.in_scope(|| tracing::warn!(target: "ferrobase::d2", request_id = "01REQ", n = 3, "d2-marker"));
        flush(delivery);
        delivery.stop();
    });
    let got = rows(data.path());
    let row = marked(&got, "d2-marker");
    assert_eq!(row.len(), 1);
    let row = row[0];
    assert_eq!(row.0, START_MS);
    assert_eq!(row.1, "warn");
    assert_eq!(row.2, "ferrobase::d2");
    assert_eq!(fields_of(row), json!({"request_id": "01REQ", "n": 3}));
    let spans: Value = serde_json::from_str(&row.5).expect("spans are JSON");
    assert_eq!(spans, json!([{"name": "ferrobase.job", "fields": {"job": "j"}}]));
    assert_eq!(row.6.as_deref(), Some("01REQ"));
    let conn = ferrobase_data::connection::open(log_file(data.path())).expect("a reader");
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0)).expect("a version");
    assert_eq!(version, 1);
}

fn count_of(row: &Row) -> u64 {
    fields_of(row)["count"].as_u64().expect("a count")
}

fn reports(rows: &[Row]) -> Vec<&Row> {
    rows.iter().filter(|row| row.3 == "log_lines_dropped").collect()
}

fn hold_and_reach(delivery: &Delivery) -> ferrobase_log::layer::WriterHold {
    let hold = delivery.hold_writer();
    tracing::info!("d3-marker");
    guarded(move || {
        hold.reached();
        hold
    })
}

#[test]
fn d3_a_full_queue_drops_and_counts() {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    with_delivery(&clock, |delivery| {
        delivery.open_database(data.path(), config(LevelFilter::INFO)).expect("the database opens");
        let hold = hold_and_reach(delivery);
        for _ in 0..CHANNEL_LINES + 5 {
            tracing::info!("d3-marker");
        }
        assert_eq!(delivery.dropped(), 5);
        hold.release();
        flush(delivery);
        let got = rows(data.path());
        assert_eq!(marked(&got, "d3-marker").len(), 1 + CHANNEL_LINES);
        let found = reports(&got);
        assert_eq!(found.len(), 1);
        assert_eq!(count_of(found[0]), 5);

        let hold = hold_and_reach(delivery);
        for _ in 0..CHANNEL_LINES + 3 {
            tracing::info!("d3-marker");
        }
        assert_eq!(delivery.dropped(), 8);
        hold.release();
        flush(delivery);
        assert_eq!(reports(&rows(data.path())).len(), 1, "a second report waits for the minute");

        clock.advance(Duration::from_secs(60));
        tracing::info!("d3-marker");
        flush(delivery);
        let got = rows(data.path());
        let found = reports(&got);
        assert_eq!(found.len(), 2);
        assert_eq!(count_of(found[1]), 3);
        delivery.stop();
    });
}

#[test]
fn d3_a_queue_that_keeps_up_drops_nothing() {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    with_delivery(&clock, |delivery| {
        delivery.open_database(data.path(), config(LevelFilter::INFO)).expect("the database opens");
        for block in 0..10 {
            for _ in 0..1_000 {
                tracing::info!("d3-twin-marker");
            }
            flush(delivery);
            assert_eq!(delivery.dropped(), 0, "block {block}");
        }
        let got = rows(data.path());
        assert_eq!(marked(&got, "d3-twin-marker").len(), CHANNEL_LINES);
        assert!(reports(&got).is_empty());
        delivery.stop();
    });
}

#[test]
fn d4_the_trim() {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    with_delivery(&clock, |delivery| {
        delivery.open_database(data.path(), config(LevelFilter::INFO)).expect("the database opens");
        tracing::info!("d4-first");
        flush(delivery);
        clock.advance(13 * DAY);
        tracing::info!("d4-second");
        flush(delivery);
        assert_eq!(messages(&rows(data.path())), ["d4-first", "d4-second"]);
        clock.advance(2 * DAY);
        tracing::info!("d4-third");
        flush(delivery);
        assert_eq!(messages(&rows(data.path())), ["d4-second", "d4-third"]);
        delivery.stop();

        let conn = ferrobase_data::connection::open(log_file(data.path())).expect("a writer");
        let old = clock_ms(&clock) - 15 * 86_400_000;
        conn.execute("INSERT INTO logs (at, level, target, message, fields, spans) VALUES (?1, 'info', 't', 'd4-old', '{}', '[]')", [old])
            .expect("an old row");
        drop(conn);
        assert_eq!(messages(&rows(data.path())), ["d4-second", "d4-third", "d4-old"]);
        delivery.open_database(data.path(), config(LevelFilter::INFO)).expect("the database opens again");
        assert_eq!(messages(&rows(data.path())), ["d4-second", "d4-third"], "the open trims");
        delivery.stop();
    });
}

fn clock_ms(clock: &TestClock) -> i64 {
    ferrobase_data::Clock::now_ms(clock)
}

#[test]
fn d5_the_file_modes() {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    let db = data.path().join("db");
    let file = log_file(data.path());
    let wal = db.join("logs.sqlite-wal");
    let shm = db.join("logs.sqlite-shm");
    with_delivery(&clock, |delivery| {
        delivery.open_database(data.path(), config(LevelFilter::INFO)).expect("the database opens");
        tracing::info!("d5-marker");
        flush(delivery);
        assert_eq!(mode(&db), 0o700);
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(&wal), 0o600);
        assert_eq!(mode(&shm), 0o600);
        delivery.stop();
    });
    let left = fs::metadata(&wal).map_or(0, |meta| meta.len());
    assert_eq!(left, 0, "the WAL file is empty or absent after the stop");
}

fn open_result(delivery: &Delivery, data: &Path) -> Result<(), LogError> {
    delivery.open_database(data, config(LevelFilter::INFO))
}

#[test]
fn d6_a_link_or_another_kind_of_file_is_refused() {
    let clock = TestClock::at(START_MS);

    let data = ferrobase_testlog::private_tempdir();
    let elsewhere = ferrobase_testlog::private_tempdir();
    let target = elsewhere.path().join("target.sqlite");
    fs::write(&target, b"target bytes").expect("a target");
    fs::create_dir(data.path().join("db")).expect("db");
    fs::set_permissions(data.path().join("db"), fs::Permissions::from_mode(0o700)).expect("db mode");
    symlink(&target, log_file(data.path())).expect("a link");
    with_delivery(&clock, |delivery| match open_result(delivery, data.path()) {
        Err(error @ LogError::File { .. }) => {
            let text = error.to_string();
            assert!(text.contains("logs.sqlite"), "{text}");
            assert!(text.contains("link"), "{text}");
        }
        other => panic!("a link is refused: {other:?}"),
    });
    assert_eq!(fs::read(&target).expect("the target"), b"target bytes");

    let data = ferrobase_testlog::private_tempdir();
    fs::create_dir_all(log_file(data.path())).expect("a directory in place of the file");
    with_delivery(&clock, |delivery| {
        assert!(matches!(open_result(delivery, data.path()), Err(LogError::File { .. })), "a directory is refused");
    });

    let data = ferrobase_testlog::private_tempdir();
    symlink(elsewhere.path(), data.path().join("db")).expect("a link in place of db");
    with_delivery(&clock, |delivery| {
        assert!(matches!(open_result(delivery, data.path()), Err(LogError::File { .. })), "a link to a directory is refused");
    });
}

#[test]
fn d6_a_file_that_others_can_read_gets_mode_0600() {
    let data = ferrobase_testlog::private_tempdir();
    fs::create_dir(data.path().join("db")).expect("db");
    fs::set_permissions(data.path().join("db"), fs::Permissions::from_mode(0o700)).expect("db mode");
    let file = log_file(data.path());
    fs::write(&file, b"").expect("an empty file");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).expect("a loose mode");
    let clock = TestClock::at(START_MS);
    ferrobase_testlog::keep_call_sites_open();
    let (delivery, _parts) = Delivery::new(Arc::new(clock));
    let (captured, result) = ferrobase_testlog::capture(|| open_result(&delivery, data.path()));
    result.expect("the open works");
    assert_eq!(mode(&file), 0o600);
    let fixed = captured.events_named("log_file_mode_fixed");
    assert_eq!(fixed.len(), 1);
    assert_eq!(fixed[0].level, tracing::Level::WARN);
    delivery.stop();
}

#[test]
fn d7_another_version_or_no_database_is_replaced() {
    let clock = TestClock::at(START_MS);
    for bytes in [None, Some(b"not a database, a long text to fill one page of SQLite".as_slice())] {
        let data = ferrobase_testlog::private_tempdir();
        fs::create_dir(data.path().join("db")).expect("db");
        fs::set_permissions(data.path().join("db"), fs::Permissions::from_mode(0o700)).expect("db mode");
        let file = log_file(data.path());
        match bytes {
            Some(bytes) => fs::write(&file, bytes).expect("a text file"),
            None => {
                let conn = ferrobase_data::connection::open(&file).expect("another database");
                conn.execute_batch("PRAGMA user_version = 7; CREATE TABLE x (a);").expect("version 7");
            }
        }
        ferrobase_testlog::keep_call_sites_open();
        let (delivery, _parts) = Delivery::new(Arc::new(clock.clone()));
        let (captured, result) = ferrobase_testlog::capture(|| open_result(&delivery, data.path()));
        result.expect("the open replaces the file");
        assert_eq!(captured.events_named("log_database_replaced").len(), 1);
        delivery.stop();
        let conn = ferrobase_data::connection::open(&file).expect("a reader");
        let tables: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .expect("a statement")
            .query_map([], |row| row.get(0))
            .expect("a query")
            .collect::<Result<_, _>>()
            .expect("names");
        assert!(tables.contains(&"logs".to_owned()), "{tables:?}");
        assert!(!tables.contains(&"x".to_owned()), "{tables:?}");
    }
}

#[test]
fn d7_a_file_of_version_1_keeps_its_row() {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    with_delivery(&clock, |delivery| {
        delivery.open_database(data.path(), config(LevelFilter::INFO)).expect("the database opens");
        tracing::info!("d7-kept");
        flush(delivery);
        delivery.stop();
    });
    ferrobase_testlog::keep_call_sites_open();
    let (delivery, _parts) = Delivery::new(Arc::new(clock));
    let (captured, result) = ferrobase_testlog::capture(|| open_result(&delivery, data.path()));
    result.expect("the open keeps the file");
    assert!(captured.events_named("log_database_replaced").is_empty());
    assert_eq!(marked(&rows(data.path()), "d7-kept").len(), 1);
    delivery.stop();
}

#[test]
fn d8_stop_writes_what_waits() {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    with_delivery(&clock, |delivery| {
        delivery.open_database(data.path(), config(LevelFilter::INFO)).expect("the database opens");
        let hold = delivery.hold_writer();
        for _ in 0..50 {
            tracing::info!("d8-marker");
        }
        let releaser = ferrobase_log::spawn_thread(move || {
            hold.reached();
            hold.release();
        });
        let stopping = delivery.clone();
        guarded(move || stopping.stop());
        guarded(move || releaser.join().expect("the releaser ended"));
        assert_eq!(marked(&rows(data.path()), "d8-marker").len(), 50);
        assert_eq!(delivery.dropped(), 0);
        tracing::info!("d8-late");
        assert_eq!(delivery.dropped(), 1, "a line after the stop is counted");
        assert!(marked(&rows(data.path()), "d8-late").is_empty());
    });
}

#[test]
fn d9_request_id_from_a_debug_span() {
    let got = run(LevelFilter::INFO, || {
        let span = tracing::debug_span!(target: "ferrobase_sync::server", "write", request_id = tracing::field::Empty);
        span.record("request_id", "01W");
        span.in_scope(|| tracing::info!("d9-marker"));
    });
    assert_eq!(marked(&got, "d9-marker")[0].6.as_deref(), Some("01W"));

    let got = run(LevelFilter::INFO, || {
        let span = tracing::debug_span!(target: "other", "write", request_id = tracing::field::Empty);
        span.record("request_id", "01W");
        span.in_scope(|| tracing::info!("d9-twin-marker"));
    });
    assert_eq!(marked(&got, "d9-twin-marker")[0].6, None);
}

#[test]
fn d10_rustls_is_capped() {
    let got = run(LevelFilter::TRACE, || {
        tracing::debug!(target: "rustls::client::hs", "host-marker-d10");
        tracing::info!(target: "rustls::client::hs", "info-marker-d10");
        // A `warn` record of a failed server handshake can hold bytes of the client (plan mail-1a, Task 5).
        tracing::warn!(target: "rustls::msgs::handshake", "warn-marker-d10");
        tracing::error!(target: "rustls::common_state", "error-marker-d10");
        tracing::debug!(target: "other", "other-marker-d10");
    });
    assert!(marked(&got, "host-marker-d10").is_empty());
    assert!(marked(&got, "info-marker-d10").is_empty());
    assert!(marked(&got, "warn-marker-d10").is_empty());
    assert_eq!(marked(&got, "error-marker-d10").len(), 1);
    assert_eq!(marked(&got, "other-marker-d10").len(), 1);
}

/// A record of the `log` crate through the bridge, the form in which `tungstenite` logs its frames.
fn bridged(level: tracing_log::log::Level, target: &str, marker: &str) {
    tracing_log::format_trace(&tracing_log::log::Record::builder().args(format_args!("{marker}")).level(level).target(target).build())
        .expect("traced");
}

/// The hold (`ferrobase_log::held`) at the log database: a target of another crate is held above `DEBUG` (a `TRACE`
/// record of `tungstenite` holds the payload of a frame), `lettre` above `INFO`; our own targets keep `TRACE`. The
/// database level `TRACE` does not lift it.
#[test]
fn d11_payload_targets_are_held() {
    use tracing_log::log::Level;
    let got = run(LevelFilter::TRACE, || {
        bridged(Level::Trace, "tungstenite::protocol", "tungstenite-trace-d11");
        bridged(Level::Trace, "reqwest::connect::verbose", "reqwest-trace-d11");
        bridged(Level::Trace, "some_foreign_crate::module", "foreign-trace-d11");
        bridged(Level::Debug, "lettre::transport::smtp", "lettre-debug-d11");
        bridged(Level::Debug, "tungstenite::protocol", "tungstenite-debug-d11");
        bridged(Level::Debug, "reqwest::connect", "reqwest-debug-d11");
        bridged(Level::Debug, "some_foreign_crate::module", "foreign-debug-d11");
        bridged(Level::Info, "lettre::transport::smtp", "lettre-info-d11");
        bridged(Level::Trace, "ferrobase_sync::server", "own-trace-d11");
        tracing::trace!(target: "some_foreign_crate::native", "native-foreign-trace-d11");
        tracing::trace!(target: "ferrobase::d11", "native-own-trace-d11");
    });
    for held in ["tungstenite-trace-d11", "reqwest-trace-d11", "foreign-trace-d11", "lettre-debug-d11", "native-foreign-trace-d11"] {
        assert!(marked(&got, held).is_empty(), "{held} is held: {:?}", messages(&got));
    }
    for kept in
        ["tungstenite-debug-d11", "reqwest-debug-d11", "foreign-debug-d11", "lettre-info-d11", "own-trace-d11", "native-own-trace-d11"]
    {
        assert_eq!(marked(&got, kept).len(), 1, "{kept} is kept: {:?}", messages(&got));
    }
}

#[test]
fn d4_the_trim_takes_one_step_for_each_batch() {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    with_delivery(&clock, |delivery| {
        delivery.open_database(data.path(), config(LevelFilter::INFO)).expect("the database opens");
        delivery.stop();
        let conn = ferrobase_data::connection::open(log_file(data.path())).expect("a writer");
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 25000) \
             INSERT INTO logs (at, level, target, message, fields, spans) SELECT ?1, 'info', 't', 'd4-old', '{}', '[]' FROM n",
            [START_MS],
        )
        .expect("old rows");
        drop(conn);
        delivery.open_database(data.path(), config(LevelFilter::INFO)).expect("the database opens again");
        clock.advance(15 * DAY);
        let old_rows = || marked(&rows(data.path()), "d4-old").len();
        assert_eq!(old_rows(), 25_000);
        tracing::info!("d4-step");
        flush(delivery);
        // One line and one flush are at most two batches: two steps of 10 000 rows at most.
        assert!(old_rows() >= 5_000, "the trim deleted more than one step for each batch");
        let mut sent = 1;
        for _ in 0..5 {
            if old_rows() == 0 {
                break;
            }
            tracing::info!("d4-step");
            sent += 1;
            flush(delivery);
        }
        assert_eq!(old_rows(), 0, "the trim ends in steps");
        assert_eq!(marked(&rows(data.path()), "d4-step").len(), sent, "the lines between the steps are written");
        assert_eq!(delivery.dropped(), 0);
        delivery.stop();
    });
}

#[test]
fn d3_a_queue_over_its_byte_budget_drops() {
    let data = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    let big = "x".repeat(8_000);
    let sent = CHANNEL_LINES - 1_000;
    with_delivery(&clock, |delivery| {
        delivery.open_database(data.path(), config(LevelFilter::INFO)).expect("the database opens");
        let hold = hold_and_reach(delivery);
        for _ in 0..sent {
            tracing::info!(target: "ferrobase::d3big", "{big}");
        }
        // The queue has room for 1 000 more lines: the byte budget is what drops.
        let dropped = delivery.dropped();
        assert!(dropped > 0, "{sent} lines of 8 KB are over {} bytes", ferrobase_log::database::QUEUE_BYTES);
        hold.release();
        flush(delivery);
        let got = rows(data.path());
        let written = got.iter().filter(|row| row.2 == "ferrobase::d3big").count() as u64;
        assert_eq!(written + dropped, sent as u64);
        assert_eq!(delivery.dropped(), dropped, "nothing more is dropped after the writer runs");
        delivery.stop();
    });
}

#[test]
fn d6_a_file_with_two_names_is_refused() {
    let clock = TestClock::at(START_MS);
    let data = ferrobase_testlog::private_tempdir();
    let elsewhere = ferrobase_testlog::private_tempdir();
    let other = elsewhere.path().join("other.sqlite");
    fs::write(&other, b"other bytes").expect("another file");
    fs::set_permissions(&other, fs::Permissions::from_mode(0o600)).expect("mode");
    fs::create_dir(data.path().join("db")).expect("db");
    fs::set_permissions(data.path().join("db"), fs::Permissions::from_mode(0o700)).expect("db mode");
    fs::hard_link(&other, log_file(data.path())).expect("a hard link");
    with_delivery(&clock, |delivery| {
        assert!(matches!(open_result(delivery, data.path()), Err(LogError::File { .. })), "a hard link is refused");
    });
    assert_eq!(fs::read(&other).expect("the other file"), b"other bytes");
}

#[test]
fn d6_a_directory_that_others_can_read_gets_mode_0700() {
    let data = ferrobase_testlog::private_tempdir();
    let db = data.path().join("db");
    fs::create_dir(&db).expect("db");
    fs::set_permissions(&db, fs::Permissions::from_mode(0o755)).expect("a loose mode");
    let clock = TestClock::at(START_MS);
    ferrobase_testlog::keep_call_sites_open();
    let (delivery, _parts) = Delivery::new(Arc::new(clock));
    let (captured, result) = ferrobase_testlog::capture(|| open_result(&delivery, data.path()));
    result.expect("the open works");
    assert_eq!(mode(&db), 0o700);
    assert_eq!(captured.events_named("log_file_mode_fixed").len(), 1);
    delivery.stop();
}

#[test]
fn d7_a_file_of_version_0_with_a_table_is_replaced() {
    let data = ferrobase_testlog::private_tempdir();
    fs::create_dir(data.path().join("db")).expect("db");
    fs::set_permissions(data.path().join("db"), fs::Permissions::from_mode(0o700)).expect("db mode");
    let file = log_file(data.path());
    let conn = ferrobase_data::connection::open(&file).expect("another database");
    conn.execute_batch("CREATE TABLE logs (a);").expect("a foreign table");
    drop(conn);
    let clock = TestClock::at(START_MS);
    ferrobase_testlog::keep_call_sites_open();
    let (delivery, _parts) = Delivery::new(Arc::new(clock));
    let (captured, result) = ferrobase_testlog::capture(|| open_result(&delivery, data.path()));
    result.expect("the open replaces the file");
    assert_eq!(captured.events_named("log_database_replaced").len(), 1);
    delivery.stop();
    let conn = ferrobase_data::connection::open(&file).expect("a reader");
    let columns: i64 =
        conn.query_row("SELECT count(*) FROM pragma_table_info('logs') WHERE name = 'at'", [], |row| row.get(0)).expect("columns");
    assert_eq!(columns, 1);
}
