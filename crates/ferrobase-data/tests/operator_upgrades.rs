//! The record of automatic upgrade sets and windows (lane D, rulings 22, 26 and 34): the state and run of a row, the
//! set key, the start marking and the trim.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use std::{collections::BTreeSet, path::Path, sync::Arc};

use ferrobase_data::operator_upgrades::{KEEP_DONE, KEEP_FAILED_DAYS, SetState, set_key, window_key};
use ferrobase_data::{Database, Durability, Options, PackageName, Schema, TestClock};

const NOW: i64 = 1_796_860_800_000;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

const SCHEMA: &str = r#"{ "formatVersion": 7, "collections": {} }"#;

struct Fx {
    db: Database,
    dir: tempfile::TempDir,
}

fn open_in(dir: &Path) -> Database {
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
    let options = Options { clock: Arc::new(TestClock::at(NOW)), durability: Durability::Off, ..Options::default() };
    Database::open(&dir.join("data"), schema, options).unwrap()
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_in(dir.path());
    Fx { db, dir }
}

fn keys(db: &Database) -> BTreeSet<String> {
    db.with_writer(|conn| {
        let mut statement = conn.prepare("SELECT set_key FROM _operator_upgrades").unwrap();
        statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    })
    .unwrap()
}

/// Rows written with a chosen age, in one transaction.
fn insert(db: &Database, rows: Vec<(String, SetState, i64)>) {
    db.with_writer(move |conn| {
        let tx = conn.transaction().unwrap();
        for (key, state, at) in rows {
            tx.execute(
                "INSERT INTO _operator_upgrades (set_key, state, at) VALUES (?1, ?2, ?3)",
                rusqlite::params![key, state.as_str(), at],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    })
    .unwrap();
}

#[test]
fn a_set_row_keeps_its_state_and_run() {
    let fx = open();
    assert_eq!(fx.db.upgrade_set("a@1.1.0").unwrap(), None);
    fx.db.upgrade_put("a@1.1.0", SetState::Attempting, Some("run1")).unwrap();
    assert_eq!(fx.db.upgrade_set("a@1.1.0").unwrap(), Some((SetState::Attempting, Some("run1".to_string()))));
    fx.db.upgrade_put("a@1.1.0", SetState::Failed, Some("run1")).unwrap();
    assert_eq!(fx.db.upgrade_set("a@1.1.0").unwrap(), Some((SetState::Failed, Some("run1".to_string()))));
    assert!(fx.db.upgrade_remove("a@1.1.0").unwrap());
    assert_eq!(fx.db.upgrade_set("a@1.1.0").unwrap(), None);
    assert!(!fx.db.upgrade_remove("a@1.1.0").unwrap());
}

#[test]
fn a_row_is_claimed_one_time() {
    let fx = open();
    let window = window_key(NOW);
    assert!(fx.db.upgrade_claim(&window).unwrap());
    assert_eq!(fx.db.upgrade_set(&window).unwrap(), Some((SetState::Attempting, None)));
    fx.db.upgrade_put(&window, SetState::Done, Some("run1")).unwrap();
    assert!(!fx.db.upgrade_claim(&window).unwrap());
    assert_eq!(fx.db.upgrade_set(&window).unwrap(), Some((SetState::Done, Some("run1".to_string()))), "the row is unchanged");
}

#[test]
fn the_set_key_is_sorted() {
    let packages = [("b".to_string(), "2.0.0".to_string()), ("a".to_string(), "1.1.0".to_string())];
    assert_eq!(set_key(&packages), "a@1.1.0,b@2.0.0");
    assert_eq!(window_key(NOW), "window:1796860800000");
}

#[test]
fn the_start_marks_attempting_sets_failed_and_windows_done() {
    let fx = open();
    let window = window_key(NOW);
    fx.db.upgrade_put("a@1.1.0", SetState::Attempting, Some("run1")).unwrap();
    fx.db.upgrade_put("b@1.1.0", SetState::Done, Some("run2")).unwrap();
    fx.db.upgrade_put("c@1.1.0", SetState::Refused, None).unwrap();
    fx.db.upgrade_put(&window, SetState::Attempting, None).unwrap();

    let marked: BTreeSet<(String, Option<String>)> = fx.db.upgrades_at_start().unwrap().into_iter().collect();

    assert_eq!(marked, BTreeSet::from([("a@1.1.0".to_string(), Some("run1".to_string()))]));
    let state = |key: &str| fx.db.upgrade_set(key).unwrap().map(|(state, _)| state);
    assert_eq!(state("a@1.1.0"), Some(SetState::Failed));
    assert_eq!(state("b@1.1.0"), Some(SetState::Done));
    assert_eq!(state("c@1.1.0"), Some(SetState::Refused));
    assert_eq!(state(&window), Some(SetState::Done));
    assert_eq!(fx.db.upgrades_at_start().unwrap(), Vec::new(), "a second start marks nothing");
}

#[test]
fn the_trim_keeps_1000_done_rows_and_failed_rows_for_365_days() {
    assert_eq!((KEEP_DONE, KEEP_FAILED_DAYS), (1_000, 365));
    let fx = open();
    // 1,001 `done` sets and one older window: with the write below, 1,003 rows of the counted group.
    let mut rows: Vec<(String, SetState, i64)> = (0..1_001).map(|n| (format!("p{n}@1.0.0"), SetState::Done, NOW - 10_000 + n)).collect();
    rows.push((window_key(1), SetState::Done, NOW - 20_000));
    for (name, state) in [("failed", SetState::Failed), ("refused", SetState::Refused), ("attempting", SetState::Attempting)] {
        rows.push((format!("{name}-old@1.0.0"), state, NOW - (KEEP_FAILED_DAYS + 1) * DAY_MS));
        rows.push((format!("{name}-young@1.0.0"), state, NOW - (KEEP_FAILED_DAYS - 1) * DAY_MS));
    }
    insert(&fx.db, rows);

    fx.db.upgrade_put("new@1.0.0", SetState::Done, None).unwrap();

    let mut expected: BTreeSet<String> = (2..1_001).map(|n| format!("p{n}@1.0.0")).collect();
    expected.extend(["new", "failed-young", "refused-young", "attempting-young"].map(|name| format!("{name}@1.0.0")));
    assert_eq!(keys(&fx.db), expected);
}

#[test]
fn the_table_survives_a_reopen() {
    let fx = open();
    fx.db.upgrade_put("a@1.1.0", SetState::Failed, Some("run1")).unwrap();
    let Fx { db, dir } = fx;
    drop(db);
    let db = open_in(dir.path());
    assert_eq!(db.upgrade_set("a@1.1.0").unwrap(), Some((SetState::Failed, Some("run1".to_string()))));
}
