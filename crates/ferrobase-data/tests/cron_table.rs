//! The schedule table of the cron (docs/plans/2026-12-12-js-runtime-3b.md, ruling 22; Task 9): a fire enqueues the job once
//! for one due time, a sync keeps the next run of a schedule that did not change and drops one that is gone, a package
//! sees only its own rows, and raw SQL cannot reach the table. The clock is a `TestClock` that only the test moves.
use crate::support;

use std::sync::Arc;

use ferrobase_data::{CronRow, Database, Options, Origin, PackageName, Schema, TestClock};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The start of the test clock: 2026-12-10 in milliseconds.
const NOW: i64 = 1_796_860_800_000;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

struct Fx {
    db: Arc<Database>,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { clock: Arc::new(TestClock::at(NOW)), durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db: Arc::new(db), _dir: dir }
}

fn origin() -> Origin {
    Origin { request_id: "cron-test".into(), caller: None, depth: 0, chain: Vec::new(), mark: None }
}

fn row(package: &str, name: &str, spec: &str, job: &str, payload: &str) -> CronRow {
    CronRow { package: package.into(), name: name.into(), spec: spec.into(), job: job.into(), payload: payload.into(), next_at: 0 }
}

/// The jobs: name, key, payload, in order of key (the clock does not move, so no order of creation).
fn jobs(fx: &Fx) -> Vec<(String, Option<String>, String)> {
    fx.db
        .with_writer(|conn| {
            let mut statement = conn.prepare("SELECT name, key, payload FROM _jobs ORDER BY key").unwrap();
            statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<Result<Vec<_>, _>>().unwrap()
        })
        .unwrap()
}

#[test]
fn cron_fire_enqueues_once_for_a_due_time() {
    let fx = open();
    let rows = fx.db.cron_sync("app", vec![(row("app", "nightly", "0 3 * * *", "report", r#"{"n":1}"#), 1000)]).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].next_at, 1000);
    let mut wake = fx.db.job_wake();
    wake.borrow_and_update();
    assert!(fx.db.cron_fire("app", "nightly", 1000, 2000, &origin()).unwrap(), "the first fire of a due time enqueues");
    assert_eq!(jobs(&fx), vec![("report".to_string(), Some("cron:nightly:1000".to_string()), r#"{"n":1}"#.to_string())]);
    assert!(wake.has_changed().unwrap(), "the enqueue wakes the job runner");
    assert_eq!(fx.db.cron_rows("app").unwrap()[0].next_at, 2000, "next_at moved");
    assert!(!fx.db.cron_fire("app", "nightly", 1000, 3000, &origin()).unwrap(), "the second fire of the same due time does not");
    assert_eq!(jobs(&fx).len(), 1, "one job");
    assert_eq!(fx.db.cron_rows("app").unwrap()[0].next_at, 2000, "the refused fire did not move next_at");
    // The twin: the next due time enqueues again.
    assert!(fx.db.cron_fire("app", "nightly", 2000, 3000, &origin()).unwrap());
    assert_eq!(jobs(&fx).len(), 2);
    assert_eq!(jobs(&fx)[1].1.as_deref(), Some("cron:nightly:2000"));
}

#[test]
fn cron_fire_of_a_name_that_is_not_there_does_nothing() {
    let fx = open();
    assert!(!fx.db.cron_fire("app", "ghost", 1, 2, &origin()).unwrap());
    assert!(jobs(&fx).is_empty());
}

#[test]
fn cron_sync_plans_a_schedule_held_as_never_again() {
    let fx = open();
    let never = row("app", "leap", "0 0 29 2 *", "j", "null");
    fx.db.cron_sync("app", vec![(never.clone(), i64::MAX)]).unwrap();
    assert_eq!(fx.db.cron_rows("app").unwrap()[0].next_at, i64::MAX);
    let rows = fx.db.cron_sync("app", vec![(never.clone(), 4000)]).unwrap();
    assert_eq!(rows[0].next_at, 4000, "a row held as never is planned from `first`");
    // The twin: a row with a real time is still kept.
    let rows = fx.db.cron_sync("app", vec![(never, 9000)]).unwrap();
    assert_eq!(rows[0].next_at, 4000);
}

#[test]
fn cron_sync_keeps_next_at_of_an_unchanged_schedule() {
    let fx = open();
    let first = vec![
        (row("app", "a", "* * * * *", "j", "null"), 100),
        (row("app", "b", "0 * * * *", "j", "null"), 200),
        (row("app", "c", "5 * * * *", "j", "null"), 300),
    ];
    fx.db.cron_sync("app", first).unwrap();
    fx.db.cron_sync("other", vec![(row("other", "a", "* * * * *", "j", "null"), 7)]).unwrap();
    // a is unchanged; b has a new spec; c is gone; d is new. The `next_at` of the row itself is not read.
    let mut kept = row("app", "a", "* * * * *", "j", "null");
    kept.next_at = 99_999;
    let second =
        vec![(kept, 5000), (row("app", "b", "1 * * * *", "j", "null"), 6000), (row("app", "d", "* * * * *", "j", r#"{"x":1}"#), 7000)];
    let rows = fx.db.cron_sync("app", second).unwrap();
    let seen: Vec<(String, String, i64)> = rows.iter().map(|r| (r.name.clone(), r.spec.clone(), r.next_at)).collect();
    assert_eq!(
        seen,
        vec![
            ("a".to_string(), "* * * * *".to_string(), 100),
            ("b".to_string(), "1 * * * *".to_string(), 6000),
            ("d".to_string(), "* * * * *".to_string(), 7000),
        ]
    );
    assert_eq!(fx.db.cron_rows("app").unwrap(), rows);
    // A changed job or payload counts as a change too.
    let third = vec![(row("app", "a", "* * * * *", "j", r#"{"changed":true}"#), 8000)];
    assert_eq!(fx.db.cron_sync("app", third).unwrap().iter().map(|r| (r.name.as_str(), r.next_at)).collect::<Vec<_>>(), vec![("a", 8000)]);
    let fourth = vec![(row("app", "a", "* * * * *", "other-job", r#"{"changed":true}"#), 9000)];
    assert_eq!(fx.db.cron_sync("app", fourth).unwrap()[0].next_at, 9000);
    // The other package did not change.
    let others = fx.db.cron_rows("other").unwrap();
    assert_eq!(others.len(), 1);
    assert_eq!(others[0].next_at, 7);
}

#[test]
fn raw_sql_cannot_read_or_write_cron() {
    let fx = open();
    fx.db.cron_sync("app", vec![(row("app", "a", "* * * * *", "j", "null"), 100)]).unwrap();
    let statements = [
        "SELECT * FROM _cron",
        "SELECT count(*) FROM main._cron",
        "SELECT * FROM \"_CRON\"",
        "WITH x AS (SELECT * FROM _cron) SELECT * FROM x",
        "SELECT (SELECT spec FROM _cron LIMIT 1)",
        "INSERT INTO _cron (package, name, spec, job, payload, next_at, updated_at) VALUES ('app', 'x', '* * * * *', 'j', 'null', 0, 0)",
        "REPLACE INTO _cron (package, name, spec, job, payload, next_at, updated_at) VALUES ('app', 'a', '* * * * *', 'j', 'null', 0, 0)",
        "UPDATE _cron SET next_at = 0",
        "DELETE FROM _cron",
        "DROP TABLE _cron",
        "ALTER TABLE _cron RENAME TO cron_stolen",
        "CREATE TABLE cron_copy AS SELECT * FROM _cron",
        "CREATE TEMP TRIGGER cron_spy AFTER INSERT ON demo_notes BEGIN DELETE FROM _cron; END",
        "PRAGMA table_info(_cron)",
        "SELECT * FROM pragma_table_info('_cron')",
    ];
    for text in statements {
        let error = fx.db.sql(origin(), text, &[]).unwrap_err();
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
    }
    assert_eq!(fx.db.cron_rows("app").unwrap().len(), 1, "nothing changed");
}
