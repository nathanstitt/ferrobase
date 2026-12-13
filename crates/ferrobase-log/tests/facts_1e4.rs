//! The facts B4 to B7 of `docs/plans/2026-12-14-services-1e-logs-facts.md`, probed with the real crates.

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tracing::Subscriber;
use tracing::subscriber::Interest;
use tracing_subscriber::layer::{Context, Filter, SubscriberExt};
use tracing_subscriber::{Layer, reload};

/// A per-layer filter that a flag turns on (the shape of `DeliveryFilter`, ruling 9).
struct Flag {
    on: Arc<AtomicBool>,
    /// True: the filter says "never" for a call site while it is off (a strict `callsite_enabled`).
    never_when_off: bool,
}

impl<S> Filter<S> for Flag {
    fn enabled(&self, _meta: &tracing::Metadata<'_>, _cx: &Context<'_, S>) -> bool {
        self.on.load(Ordering::SeqCst)
    }

    fn callsite_enabled(&self, _meta: &'static tracing::Metadata<'static>) -> Interest {
        if self.never_when_off && !self.on.load(Ordering::SeqCst) { Interest::never() } else { Interest::sometimes() }
    }
}

/// Counts the events that reach it.
struct Count(Arc<AtomicUsize>);

impl<S: Subscriber> Layer<S> for Count {
    fn on_event(&self, _event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// One call site, hit again and again.
fn hit() {
    tracing::info!("b4-marker");
}

/// Hits the call site while the filter is off, turns it on through the handle, hits it again; gives the count that
/// the layer saw after each step.
fn b4_run(never_when_off: bool) -> (usize, usize) {
    ferrobase_testlog::keep_call_sites_open();
    let on = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(AtomicUsize::new(0));
    let flag = Flag { on: Arc::clone(&on), never_when_off };
    let (layer, handle) = reload::Layer::new(Count(Arc::clone(&seen)).with_filter(flag));
    let subscriber = tracing_subscriber::registry().with(layer);
    tracing::subscriber::with_default(subscriber, || {
        hit();
        let while_off = seen.load(Ordering::SeqCst);
        handle.modify(|filtered| filtered.filter_mut().on.store(true, Ordering::SeqCst)).expect("the handle modifies");
        hit();
        let after_on = seen.load(Ordering::SeqCst);
        println!("B4 never_when_off={never_when_off}: while off {while_off}, after on {after_on}");
        (while_off, after_on)
    })
}

#[test]
fn b4_a_filter_turned_on_later_sees_an_old_call_site() {
    let (while_off, after_on) = b4_run(false);
    assert_eq!(while_off, 0, "an off filter lets nothing pass");
    assert_eq!(after_on, 1, "the call site that was hit while off reaches the layer after `modify`");
}

#[test]
fn b4_a_strict_never_interest_also_opens_after_modify() {
    let (while_off, after_on) = b4_run(true);
    assert_eq!(while_off, 0);
    assert_eq!(after_on, 1, "`modify` rebuilds the interest cache, also for a filter that said never");
}

/// Collects the real target and the field names of each event.
type Seen = Vec<(String, Option<String>, Vec<String>)>;

struct Normal(Arc<std::sync::Mutex<Seen>>);

struct Names(Vec<String>);

impl tracing::field::Visit for Names {
    fn record_debug(&mut self, field: &tracing::field::Field, _value: &dyn std::fmt::Debug) {
        self.0.push(field.name().to_owned());
    }
}

impl<S: Subscriber> Layer<S> for Normal {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        use tracing_log::NormalizeEvent;
        let mut names = Names(Vec::new());
        event.record(&mut names);
        let real = event.normalized_metadata().map(|meta| meta.target().to_owned());
        self.0.lock().expect("lock").push((event.metadata().target().to_owned(), real, names.0));
    }
}

#[test]
fn b5_a_log_record_has_its_real_target() {
    ferrobase_testlog::keep_call_sites_open();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Normal(Arc::clone(&seen)));
    tracing::subscriber::with_default(subscriber, || {
        let record = tracing_log::log::Record::builder()
            .args(format_args!("b5-marker"))
            .level(tracing_log::log::Level::Info)
            .target("rustls::client::hs")
            .module_path_static(Some("rustls::client::hs"))
            .file_static(Some("hs.rs"))
            .line(Some(7))
            .build();
        tracing_log::format_trace(&record).expect("the record is traced");
    });
    let seen = seen.lock().expect("lock");
    println!("B5 {seen:?}");
    assert_eq!(seen.len(), 1);
    let (target, real, names) = &seen[0];
    assert_eq!(target, "log", "the metadata target of a bridged event is `log`");
    assert_eq!(real.as_deref(), Some("rustls::client::hs"));
    for name in ["log.target", "log.module_path", "log.file", "log.line"] {
        assert!(names.iter().any(|n| n == name), "the field {name} is in the event: {names:?}");
    }
}

/// A copy of `open_for_listing` of `ferrobase-auth` (fact F32), for a database with a `-wal` file.
fn open_for_listing(file: &std::path::Path) -> rusqlite::Result<rusqlite::Connection> {
    use rusqlite::OpenFlags;
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = ferrobase_data::connection::open_with_flags(file, flags)?;
    conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    let mut shm = file.as_os_str().to_os_string();
    shm.push("-shm");
    if std::fs::symlink_metadata(&shm).is_err() {
        conn.execute_batch("PRAGMA locking_mode = EXCLUSIVE")?;
    }
    conn.execute_batch("PRAGMA query_only = ON")?;
    Ok(conn)
}

#[test]
fn b6_a_reader_sees_the_rows_of_a_live_writer() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("mode");
    let file = dir.path().join("logs.sqlite");
    let writer = ferrobase_data::connection::open(&file).expect("writer");
    let mode: String = writer.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0)).expect("wal");
    assert_eq!(mode, "wal");
    writer.execute_batch("CREATE TABLE logs (id INTEGER PRIMARY KEY, message TEXT NOT NULL) STRICT").expect("table");
    writer.execute("INSERT INTO logs (message) VALUES ('first')", []).expect("insert");

    let reader = open_for_listing(&file).expect("reader");
    let count = |conn: &rusqlite::Connection| -> i64 { conn.query_row("SELECT count(*) FROM logs", [], |row| row.get(0)).expect("count") };
    let first = count(&reader);
    writer.execute("INSERT INTO logs (message) VALUES ('second')", []).expect("insert");
    let second = count(&reader);
    println!("B6 reader saw {first} then {second} rows");
    assert_eq!(first, 1);
    assert_eq!(second, 2, "a later commit of the live writer is seen by the open reader");
}

#[test]
fn b7_unixepoch_reads_rfc3339() {
    let conn = ferrobase_data::connection::open_in_memory().expect("memory");
    let read = |text: &str| -> Option<f64> { conn.query_row("SELECT unixepoch(?1, 'subsec')", [text], |row| row.get(0)).expect("query") };
    let utc = read("2026-12-13T10:00:00Z");
    let offset = read("2026-12-13T10:00:00.250+01:00");
    let junk = read("junk");
    println!("B7 utc {utc:?}, offset {offset:?}, junk {junk:?}");
    assert_eq!(utc, Some(1_797_156_000.0));
    assert_eq!(offset, Some(1_797_152_400.25));
    assert_eq!(junk, None);
}
