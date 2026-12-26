//! The retention of the audit log (design `docs/specs/2026-12-22-audit-core-design.md`, section 6): the keys
//! `audit.keepDays` and `audit.maxPerRecord`, and the hourly trim of the core (`ferrobase::audit_trim`). Each test serves
//! a database in the process on a `TestClock`, with `notes/memo` registered with its field `title`, so each write of a
//! memo writes one row of `audit` at the time of the clock.
//!
//! Test rules: no sleep, no time bound but `HANG_GUARD`. A test moves the clock one period and waits on the report of
//! the run. Each data directory is a private (0700) tempdir.
use std::{sync::Arc, time::Duration};

use ferrobase::{
    AuthStart,
    audit_settings::AuditSettings,
    audit_trim::{self, AuditTrim, AuditTrimReport, STEP_ROWS, TRIM_PERIOD, TrimReport, TrimState},
    serve_settings::{self, ServeGiven},
};
use ferrobase_data::{AuditInstall, AuditRegistration, PackageName};
use ferrobase_sync::test_support::{Client, HANG_GUARD, Held, TestClock, TestServer, start_with_clock, test_id};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "memo": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const MEMO: &str = "notes/memo";

/// The time of the clock at the start of each test.
const T0: i64 = 1_800_000_000_000;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// A server on a clock at `T0`, with `notes/memo` registered.
async fn serve() -> (TestServer, TestClock) {
    let clock = TestClock::at(T0);
    let server = start_with_clock(SCHEMA, clock.clone(), 7 * DAY).await;
    let memo = AuditRegistration {
        package: PackageName::parse("notes").unwrap(),
        collection: "memo".to_string(),
        fields: vec!["title".to_string()],
        redact: Vec::new(),
        parent: None,
        readers: ferrobase_data::AuditReaders::Rule,
    };
    assert_eq!(server.database.install_audit(vec![memo], 1).unwrap(), AuditInstall::Installed);
    (server, clock)
}

/// The timer of the trim on `clock`, and the receiver of its reports.
fn start_trim(server: &TestServer, clock: &TestClock, settings: AuditSettings) -> (AuditTrim, UnboundedReceiver<AuditTrimReport>) {
    let (send, receive) = unbounded_channel();
    let every = audit_trim::start(&server.database, Arc::new(clock.clone()), settings, Some(send)).unwrap();
    (every, receive)
}

/// Moves the clock one period and gives the report of the run that it starts.
async fn run(clock: &TestClock, reports: &mut UnboundedReceiver<AuditTrimReport>) -> TrimReport {
    clock.advance(TRIM_PERIOD);
    match tokio::time::timeout(HANG_GUARD, reports.recv()).await.expect("a report in time").expect("the timer runs") {
        AuditTrimReport::Trimmed(report) => report,
        other => panic!("the trim did not run: {other:?}"),
    }
}

fn settings(keep_days: u32, max_per_record: u32) -> AuditSettings {
    AuditSettings { keep_days, max_per_record }
}

fn insert(id: &str, title: &str) -> Value {
    json!({"op": "insert", "collection": MEMO, "row": {"id": test_id(id), "title": title}})
}

fn retitle(id: &str, title: &str) -> Value {
    json!({"op": "update", "collection": MEMO, "id": test_id(id), "set": {"title": title}})
}

fn full(server: &TestServer, ops: Value) -> u64 {
    server.write_full(ops).unwrap_or_else(|failure| panic!("the write failed: {failure}"))
}

/// The (record, at) of each row of `audit`, by `at` and then commit order (`_seq`, rowid): the random part of an id
/// puts two rows of one millisecond in either order.
fn audit_rows(server: &TestServer) -> Vec<(String, i64)> {
    server
        .database
        .with_writer(|conn| {
            let mut statement = conn.prepare("SELECT record, at FROM audit ORDER BY at, _seq, rowid").unwrap();
            statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<Vec<_>, _>>().unwrap()
        })
        .unwrap()
}

/// A row older than `audit.keepDays` goes at the hourly run; a newer one stays.
#[tokio::test]
async fn rows_older_than_keep_days_go_after_the_hourly_tick() {
    let (server, clock) = serve().await;
    full(&server, json!([insert("m1", "old")]));
    clock.advance(2 * DAY);
    full(&server, json!([insert("m2", "new")]));
    let new_at = T0 + 2 * 86_400_000;
    let (_trim, mut reports) = start_trim(&server, &clock, settings(1, 1000));
    assert_eq!(audit_rows(&server).len(), 2, "no run before the period");

    let report = run(&clock, &mut reports).await;
    assert_eq!((report.aged, report.capped), (vec![1], vec![0]));
    assert_eq!(audit_rows(&server), [(test_id("m2"), new_at)]);
}

/// With `audit.maxPerRecord` 10, a record with 15 rows keeps its newest 10; another record with fewer rows keeps all.
#[tokio::test]
async fn the_cap_keeps_the_newest_rows_of_each_record() {
    let (server, clock) = serve().await;
    full(&server, json!([insert("m1", "0"), insert("m2", "only")]));
    for n in 1..15 {
        clock.advance(Duration::from_millis(1));
        full(&server, json!([retitle("m1", &n.to_string())]));
    }
    assert_eq!(audit_rows(&server).len(), 16);
    let (_trim, mut reports) = start_trim(&server, &clock, settings(180, 10));

    let report = run(&clock, &mut reports).await;
    assert_eq!((report.aged, report.capped), (vec![0], vec![5]));
    let m1: Vec<i64> = audit_rows(&server).into_iter().filter(|(record, _)| *record == test_id("m1")).map(|(_, at)| at).collect();
    assert_eq!(m1, (T0 + 5..T0 + 15).collect::<Vec<_>>(), "the 5 oldest rows of m1 went");
    assert!(audit_rows(&server).contains(&(test_id("m2"), T0)), "m2 keeps its one row");
}

/// A trim of 2500 rows takes three steps of at most 1000 rows each.
#[tokio::test]
async fn a_trim_of_2500_rows_takes_three_steps() {
    let (server, clock) = serve().await;
    for batch in 0..5 {
        let ops: Vec<Value> = (0..500).map(|n| insert(&format!("b{batch}-{n}"), "x")).collect();
        full(&server, Value::Array(ops));
    }
    assert_eq!(audit_rows(&server).len(), 2500);
    clock.advance(2 * DAY);
    let (_trim, mut reports) = start_trim(&server, &clock, settings(1, 1000));

    let report = run(&clock, &mut reports).await;
    let step = usize::try_from(STEP_ROWS).unwrap();
    assert_eq!(report.aged, [step, step, 500], "three steps, each at most {step} rows");
    assert_eq!(report.capped, [0]);
    assert_eq!(audit_rows(&server), []);
}

/// A superuser who holds a `sub` on `audit` gets the deletes of the trim: the commit of the trim drops the old row from
/// the rows that the client holds, and the newer row stays.
#[tokio::test]
async fn a_subscriber_gets_the_deletes() {
    let (server, clock) = serve().await;
    server.add_users(&[test_id("dave")]);
    full(&server, json!([{"op": "update", "collection": "users", "id": test_id("dave"), "set": {"superuser": true}}]));
    full(&server, json!([insert("m1", "old")]));
    clock.advance(2 * DAY);
    full(&server, json!([insert("m2", "new")]));
    let mut held = Held::default();
    let mut dave = Client::connect(server.port, &test_id("dave")).await;
    dave.send(json!({"t": "sub", "id": "a", "collection": "audit", "where": {"collection": {"_eq": MEMO}}})).await;
    loop {
        let message = dave.next().await;
        held.apply(&message);
        assert_ne!(message["t"], "error", "{message}");
        if message["t"] == "snapshot" && message["sub"] == "a" {
            break;
        }
    }
    let records = |held: &Held| {
        let mut out: Vec<String> = held.subs.get("a").map_or_default(|rows| rows.values().map(|row| row["record"].to_string()).collect());
        out.sort();
        out
    };
    assert_eq!(records(&held), [json!(test_id("m1")).to_string(), json!(test_id("m2")).to_string()]);
    let (_trim, mut reports) = start_trim(&server, &clock, settings(1, 1000));

    let report = run(&clock, &mut reports).await;
    assert_eq!(report.aged, [1]);
    dave.apply_until_commit(&mut held, report.seq).await;
    assert_eq!(records(&held), [json!(test_id("m2")).to_string()], "the client dropped the trimmed row");
}

/// The cap counts only the records that got a row since the run before: a second run with no write counts none, and a
/// write of one record makes the next run count that record only.
#[tokio::test]
async fn a_record_behind_the_watermark_is_not_counted_again() {
    let (server, clock) = serve().await;
    full(&server, json!([insert("m1", "a"), insert("m2", "b"), insert("m3", "c")]));
    let (_trim, mut reports) = start_trim(&server, &clock, settings(180, 10));
    assert_eq!(run(&clock, &mut reports).await.examined, 3, "the first run counts each record");
    assert_eq!(run(&clock, &mut reports).await.examined, 0, "no row since the run before");
    full(&server, json!([retitle("m2", "b2")]));
    assert_eq!(run(&clock, &mut reports).await.examined, 1, "only m2 got a row");
}

/// The watermark is in memory: the first run after a restart counts each record again.
#[tokio::test]
async fn the_first_run_after_a_restart_counts_each_record() {
    let (mut server, clock) = serve().await;
    full(&server, json!([insert("m1", "a"), insert("m2", "b"), insert("m3", "c")]));
    let (trim, mut reports) = start_trim(&server, &clock, settings(180, 10));
    assert_eq!(run(&clock, &mut reports).await.examined, 3);
    assert_eq!(run(&clock, &mut reports).await.examined, 0);
    drop(trim);
    server.restart_in_process().await;
    let (_trim, mut reports) = start_trim(&server, &clock, settings(180, 10));
    assert_eq!(run(&clock, &mut reports).await.examined, 3, "a full pass after the restart");
}

/// The cap reads `audit` in pages of at most `STEP_ROWS` rows: 2500 records take three steps.
#[tokio::test]
async fn the_cap_reads_the_table_in_pages() {
    let (server, clock) = serve().await;
    for batch in 0..5 {
        let ops: Vec<Value> = (0..500).map(|n| insert(&format!("p{batch}-{n}"), "x")).collect();
        full(&server, Value::Array(ops));
    }
    let (_trim, mut reports) = start_trim(&server, &clock, settings(180, 10));
    let report = run(&clock, &mut reports).await;
    assert_eq!((report.capped, report.examined), (vec![0, 0, 0], 2500));
}

/// A record with more rows past the cap than one step deletes: the next step reads the same page again and goes on.
/// The first run (cap 100000) moves the watermark past 1015 rows of m1; one more row makes a page of one row, whose
/// record has 1006 rows past the cap of 10.
#[tokio::test]
async fn a_record_past_the_budget_of_a_step_takes_two_steps() {
    let (server, clock) = serve().await;
    full(&server, json!([insert("m1", "0")]));
    for n in 1..1015 {
        clock.advance(Duration::from_millis(1));
        full(&server, json!([retitle("m1", &n.to_string())]));
    }
    let state = Arc::new(TrimState::new());
    let trim = |keep: u32| {
        let (state, database) = (state.clone(), server.database.clone());
        ferrobase_log::spawn_blocking(move || state.trim(&database, settings(180, keep)))
    };
    let first = trim(100_000).await.unwrap().unwrap();
    assert_eq!(first.capped, [0, 0], "two pages, nothing past the cap");
    clock.advance(Duration::from_millis(1));
    full(&server, json!([retitle("m1", "1015")]));
    let second = trim(10).await.unwrap().unwrap();
    assert_eq!((second.capped, second.examined), (vec![1000, 6], 2), "one record, counted in each of two steps");
    let left: Vec<i64> = audit_rows(&server).into_iter().map(|(_, at)| at).collect();
    assert_eq!(left, (T0 + 1006..T0 + 1016).collect::<Vec<_>>(), "the newest 10 stay");
}

/// After a stop (the drop of the timer), a run starts no further step: the rows stay.
#[tokio::test]
async fn after_a_stop_no_further_step_runs() {
    let (server, clock) = serve().await;
    full(&server, json!([insert("m1", "old")]));
    clock.advance(2 * DAY);
    let (trim, _reports) = start_trim(&server, &clock, settings(1, 1000));
    let state = trim.state();
    let database = server.database.clone();
    let before = database.seq().unwrap();
    drop(trim);
    let report = ferrobase_log::spawn_blocking(move || state.trim(&database, settings(1, 1000))).await.unwrap().unwrap();
    assert!(report.stopped && report.aged.is_empty() && report.capped.is_empty(), "{report:?}");
    assert_eq!(server.database.seq().unwrap(), before, "no step committed");
    assert_eq!(audit_rows(&server).len(), 1);
}

/// A start whose `--set` gives each key in `set`.
fn set_start(set: &[(&str, &str)]) -> AuthStart {
    AuthStart {
        flags: vec![("http.publicUrl".into(), "https://a.example".into())],
        set: set.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect(),
        no_config: true,
        ..Default::default()
    }
}

/// A value of `audit.keepDays` or `audit.maxPerRecord` out of its range refuses the start, with a message that names the
/// key. The twins: the edges of each range start, and no value gives the defaults (180 days, 1000 rows).
#[test]
fn settings_out_of_bounds_refuse_the_start() {
    let (data, app) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let read = |set: &[(&str, &str)]| {
        let paths = (data.path(), app.path(), None);
        let registry = serve_settings::registry().unwrap();
        serve_settings::read(
            &ServeGiven::default(),
            ferrobase::ServerCodeFlags::default(),
            set_start(set),
            paths,
            registry,
            Default::default(),
        )
        .map(|read| read.settings.audit)
    };
    let refused = [
        ("audit.keepDays", "0"),
        ("audit.keepDays", "3651"),
        ("audit.keepDays", "x"),
        ("audit.maxPerRecord", "9"),
        ("audit.maxPerRecord", "100001"),
        ("audit.maxPerRecord", "-1"),
    ];
    for (key, value) in refused {
        let error = format!("{:#}", read(&[(key, value)]).err().unwrap_or_else(|| panic!("{key} = {value} starts")));
        assert!(error.contains(&format!("the setting {key}")), "{key} = {value}: {error}");
    }
    let edges =
        |keep: &str, max: &str| read(&[("audit.keepDays", keep), ("audit.maxPerRecord", max)]).map_err(|error| format!("{error:#}"));
    assert_eq!(edges("1", "10"), Ok(settings(1, 10)));
    assert_eq!(edges("3650", "100000"), Ok(settings(3650, 100_000)));
    assert_eq!(read(&[]).map_err(|error| format!("{error:#}")), Ok(settings(180, 1000)));
}
