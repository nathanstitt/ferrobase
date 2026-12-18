//! The departures of watched scopes and the watch set of the writer (plan dav-1b, Task 2, rulings 14, 15, 16 and 18): the
//! stamping pass writes a departure for each row that leaves a scope of a live watch, in the transaction of its cause, on
//! each write path; `Database::watch` stores the watches of a package in `_horizons`, all or nothing, and the writer
//! loads them at open.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Each statement is static with bound values.
#[allow(dead_code, reason = "this binary uses only the session with no hooks")]
#[path = "support/scripted.rs"]
mod scripted;
#[allow(dead_code, reason = "this binary uses the DDL of the support module")]
mod support;

use std::{
    os::unix::fs::PermissionsExt as _,
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrobase_data::{
    Authority, CollectionName, Commit, Database, Durability, HookTable, Op, Options, Origin, PackageAccess, PackageName, Peers, Row,
    Schema, SqlValue, TestClock, TxReply, TxRequest, Value, WriteError,
    departures::{Watch, WatchError},
    package_scope::{PackageDb, PackageScope},
    test_id,
};
use scripted::Scripted;

const ALL: &str = r#"{ "read": {}, "create": {}, "update": {}, "delete": {} }"#;

/// The time of the test clock, in milliseconds.
const NOW: i64 = 1_700_000_000_000;

const DAY: Duration = Duration::from_secs(24 * 3600);

fn schema() -> Schema {
    let json = format!(
        r#"{{
        "formatVersion": 6,
        "collections": {{
            "calendars": {{ "fields": {{ "title": {{ "type": "text", "required": false }} }}, "indexes": [], "rules": {ALL} }},
            "lists": {{ "fields": {{ "title": {{ "type": "text", "required": false }} }}, "indexes": [], "rules": {ALL} }},
            "events": {{
                "fields": {{
                    "title": {{ "type": "text", "required": false }},
                    "priority": {{ "type": "int", "required": false }},
                    "calendar": {{ "type": "relation", "target": "calendars", "onDelete": "cascade", "required": true }},
                    "list": {{ "type": "relation", "target": "lists", "onDelete": "setNull", "required": false }}
                }},
                "indexes": [{{ "fields": ["calendar"], "unique": false }}, {{ "fields": ["list"], "unique": false }}],
                "rules": {ALL}
            }}
        }}
    }}"#
    );
    Schema::from_compiled(&cal(), &json).unwrap()
}

fn cal() -> PackageName {
    PackageName::parse("cal").unwrap()
}

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("cal/{collection}")).unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(field, value)| (field.to_string(), value.clone())).collect()
}

fn origin() -> Origin {
    Origin { request_id: "departures".into(), caller: None, depth: 0, chain: Vec::new(), mark: None }
}

fn watch(collection: &str, column: &str, retention: Duration) -> Watch {
    Watch { collection: name(collection), scope_column: column.into(), retention }
}

fn events_by_calendar() -> Watch {
    watch("events", "calendar", 30 * DAY)
}

fn anything(_: &CollectionName) -> bool {
    true
}

/// A departure row: (collection, scope column, scope, id, seq, at).
type Departure = (String, String, String, String, i64, i64);

/// A horizon row: (collection, scope column, seq, package, retention in ms, live).
type Horizon = (String, String, i64, String, i64, i64);

struct Fx {
    db: Arc<Database>,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    dir: tempfile::TempDir,
}

fn options(commits: &Arc<Mutex<Vec<Arc<Commit>>>>) -> Options {
    let sink = commits.clone();
    Options {
        clock: Arc::new(TestClock::at(NOW)),
        durability: Durability::Off,
        on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)),
        ..Options::default()
    }
}

/// A database with the tables of the schema, and the calendars `A`, `B`, `C` and the lists `L`, `M`.
fn open() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let db = Database::open(&dir.path().join("data"), schema(), options(&commits)).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let fx = Fx { db: Arc::new(db), commits, dir };
    let mut ops: Vec<Op> = ["A", "B", "C"].iter().map(|short| insert("calendars", &[("id", text(&test_id(short)))])).collect();
    ops.extend(["L", "M"].iter().map(|short| insert("lists", &[("id", text(&test_id(short)))])));
    fx.write(ops);
    fx
}

fn insert(collection: &str, fields: &[(&str, Value)]) -> Op {
    Op::Insert { collection: name(collection), row: row(fields) }
}

/// The insert of the event `short` in the calendar `calendar` and the list `list`.
fn event(short: &str, calendar: &str, list: Option<&str>) -> Op {
    let mut fields = vec![("id", text(&test_id(short))), ("title", text("t")), ("calendar", text(&test_id(calendar)))];
    if let Some(list) = list {
        fields.push(("list", text(&test_id(list))));
    }
    insert("events", &fields)
}

fn update(short: &str, fields: &[(&str, Value)]) -> Op {
    Op::Update { collection: name("events"), id: test_id(short).into(), set: row(fields) }
}

fn delete(collection: &str, short: &str) -> Op {
    Op::Delete { collection: name(collection), id: test_id(short).into() }
}

fn moved(short: &str, calendar: &str) -> Op {
    update(short, &[("calendar", text(&test_id(calendar)))])
}

/// The departure of `id` from `scope` in `column` of `cal/events`, at the seq `seq`.
fn departure(column: &str, scope: &str, id: &str, seq: u64) -> Departure {
    ("cal/events".into(), column.into(), test_id(scope), test_id(id), i64::try_from(seq).unwrap(), NOW)
}

impl Fx {
    fn write(&self, ops: Vec<Op>) -> u64 {
        self.db.write_as(&Authority::Full, ops).unwrap()
    }

    fn watch(&self, watches: Vec<Watch>) -> Result<(), WatchError> {
        self.db.watch(&cal(), watches, &anything)
    }

    fn departures(&self) -> Vec<Departure> {
        self.db
            .with_writer(|conn| {
                conn.prepare(
                    "SELECT collection, scope_column, scope, id, seq, at FROM _departures ORDER BY collection, scope_column, scope, id",
                )
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
            })
            .unwrap()
    }

    /// The departures of one scope column, as `departed` of Task 4 reads them (ruling P1 of the controller).
    fn departed(&self, column: &str) -> Vec<Departure> {
        let column = column.to_string();
        self.db
            .with_writer(move |conn| {
                conn.prepare(
                    "SELECT collection, scope_column, scope, id, seq, at FROM _departures WHERE collection = 'cal/events' AND scope_column = ?1
                     ORDER BY seq, id",
                )
                .unwrap()
                .query_map([column], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
            })
            .unwrap()
    }

    fn horizons(&self) -> Vec<Horizon> {
        self.db
            .with_writer(|conn| {
                conn.prepare(
                    "SELECT collection, scope_column, seq, package, retention_ms, live FROM _horizons ORDER BY collection, scope_column",
                )
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
            })
            .unwrap()
    }

    /// Closes the database and opens it again on the same directory, with no new `watch`.
    fn restart(self) -> Fx {
        let Fx { db, commits, dir } = self;
        db.shutdown().unwrap();
        drop(db);
        let db = Database::open(&dir.path().join("data"), schema(), options(&commits)).unwrap();
        Fx { db: Arc::new(db), commits, dir }
    }

    fn package_db(&self) -> PackageDb {
        let access = Arc::new(PackageAccess::new([(cal(), Peers::default())].into()));
        PackageDb::new(self.db.clone(), PackageScope { package: cal(), private_tables: std::collections::BTreeSet::new(), access })
    }
}

/// The horizon row of a watch of `cal/events` by the package `cal`, with 30 days of retention.
fn horizon(column: &str, seq: u64, live: i64) -> Horizon {
    ("cal/events".into(), column.into(), i64::try_from(seq).unwrap(), "cal".into(), 30 * 24 * 3600 * 1000, live)
}

/// The value of `field` of the old row of the change of `id` in `cal/events` in `commit`.
fn old_value(commit: &Commit, id: &str, field: &str) -> Option<Value> {
    let change = commit
        .changes
        .iter()
        .find(|change| change.collection == name("events") && change.old.row().and_then(|row| row.get("id")) == Some(&text(&test_id(id))))
        .unwrap_or_else(|| panic!("no change of {id} in {commit:?}"));
    change.old.row().and_then(|row| row.get(field)).cloned()
}

/// B1: the capture gives the old values of a row, with its scope column, for a raw `UPDATE` that moves it and for a
/// cascade delete (of a record write and of raw SQL).
#[test]
fn the_capture_has_the_old_scope_of_raw_and_cascade_changes() {
    let fx = open();
    fx.write(vec![event("e1", "A", None), event("e2", "B", None), event("e3", "C", None)]);
    fx.db
        .sql(origin(), "UPDATE cal_events SET calendar = ? WHERE id = ?", &[SqlValue::Text(test_id("B")), SqlValue::Text(test_id("e1"))])
        .unwrap();
    let raw = fx.commits.lock().unwrap().last().cloned().unwrap();
    assert_eq!(old_value(&raw, "e1", "calendar"), Some(text(&test_id("A"))));
    fx.write(vec![delete("calendars", "C")]);
    let cascade = fx.commits.lock().unwrap().last().cloned().unwrap();
    assert_eq!(old_value(&cascade, "e3", "calendar"), Some(text(&test_id("C"))));
    let gone = cascade.changes.iter().find(|change| change.collection == name("events")).unwrap();
    assert_eq!(gone.new, None, "the cascade is a delete of the event");
    fx.db.sql(origin(), "DELETE FROM cal_calendars WHERE id = ?", &[SqlValue::Text(test_id("B"))]).unwrap();
    let raw_cascade = fx.commits.lock().unwrap().last().cloned().unwrap();
    assert_eq!(old_value(&raw_cascade, "e1", "calendar"), Some(text(&test_id("B"))));
    assert_eq!(old_value(&raw_cascade, "e2", "calendar"), Some(text(&test_id("B"))));
}

/// W1: a delete and a move leave a departure of the old scope; the new scope and a change of another field leave none.
#[test]
fn a_delete_and_a_move_leave_a_departure() {
    let fx = open();
    fx.watch(vec![events_by_calendar()]).unwrap();
    fx.write(vec![event("e1", "A", None), event("e2", "A", None), event("e3", "A", None)]);
    assert!(fx.departures().is_empty(), "an insert leaves no departure");
    let deleted = fx.write(vec![delete("events", "e1")]);
    assert_eq!(fx.departures(), [departure("calendar", "A", "e1", deleted)]);
    let moved_at = fx.write(vec![moved("e2", "B")]);
    assert_eq!(fx.departures(), [departure("calendar", "A", "e1", deleted), departure("calendar", "A", "e2", moved_at)]);
    fx.write(vec![update("e3", &[("title", text("other"))])]);
    assert_eq!(fx.departures(), [departure("calendar", "A", "e1", deleted), departure("calendar", "A", "e2", moved_at)]);
}

/// W2: a newer departure of a row from a scope replaces the older one.
#[test]
fn a_newer_departure_replaces_the_older() {
    let fx = open();
    fx.watch(vec![events_by_calendar()]).unwrap();
    fx.write(vec![event("e1", "A", None)]);
    let _first = fx.write(vec![moved("e1", "B")]);
    let second = fx.write(vec![moved("e1", "A")]);
    let third = fx.write(vec![moved("e1", "B")]);
    assert_eq!(fx.departures(), [departure("calendar", "A", "e1", third), departure("calendar", "B", "e1", second)]);
}

/// In one batch: a row that leaves a scope and comes back makes no departure; A → B → C makes one departure of A.
#[test]
fn one_batch_counts_its_first_and_its_last_scope() {
    let fx = open();
    fx.watch(vec![events_by_calendar()]).unwrap();
    fx.write(vec![event("e1", "A", None), event("e2", "A", None)]);
    fx.write(vec![moved("e1", "B"), moved("e1", "A")]);
    assert!(fx.departures().is_empty(), "a row that comes back makes no departure");
    let seq = fx.write(vec![moved("e2", "B"), moved("e2", "C")]);
    assert_eq!(fx.departures(), [departure("calendar", "A", "e2", seq)]);
}

/// W3: each write path makes the departures of its rows.
#[test]
fn each_write_path_makes_departures() {
    let fx = open();
    fx.watch(vec![events_by_calendar()]).unwrap();
    let ops = ["e1", "e2", "e3", "e4", "e5"].iter().map(|short| event(short, "A", None)).collect();
    fx.write(ops);
    fx.write(vec![event("e6", "C", None), event("e7", "C", None)]);

    let record = fx.write(vec![delete("events", "e1")]);

    let tx = fx.db.transaction(origin(), Scripted::boxed(HookTable::default(), Vec::new()).0).unwrap();
    assert!(matches!(tx.request(TxRequest::Write { authority: Authority::Full, ops: vec![delete("events", "e2")] }), TxReply::Written(_)));
    let TxReply::Committed(transaction) = tx.request(TxRequest::Commit { key: None }) else { panic!("the transaction does not commit") };

    fx.db
        .sql(origin(), "UPDATE cal_events SET calendar = ? WHERE id = ?", &[SqlValue::Text(test_id("B")), SqlValue::Text(test_id("e3"))])
        .unwrap();
    let raw_move = fx.db.seq().unwrap();

    // A changed id is a delete of the old id. Raw SQL of server code cannot change an `id`; the raw SQL of a package can.
    let (old_id, new_id) = (test_id("e4"), test_id("e4new"));
    fx.package_db()
        .write(move |tx| {
            tx.execute("UPDATE cal_events SET id = ?1 WHERE id = ?2", [&new_id, &old_id])
                .map(|_| ())
                .map_err(|e| WriteError::Storage(e.to_string()))
        })
        .unwrap();
    let raw_id = fx.db.seq().unwrap();

    let target = test_id("e5");
    fx.package_db()
        .write(move |tx| {
            tx.execute("DELETE FROM cal_events WHERE id = ?1", [&target]).map(|_| ()).map_err(|e| WriteError::Storage(e.to_string()))
        })
        .unwrap();
    let package = fx.db.seq().unwrap();

    let cascade = fx.write(vec![delete("calendars", "C")]);

    assert_eq!(
        fx.departures(),
        [
            departure("calendar", "A", "e1", record),
            departure("calendar", "A", "e2", transaction),
            departure("calendar", "A", "e3", raw_move),
            departure("calendar", "A", "e4", raw_id),
            departure("calendar", "A", "e5", package),
            departure("calendar", "C", "e6", cascade),
            departure("calendar", "C", "e7", cascade),
        ]
    );
}

/// W4: with no watch of the collection, no departure.
#[test]
fn no_watch_no_departure() {
    let fx = open();
    fx.write(vec![event("e1", "A", None), event("e2", "A", None), insert("lists", &[("id", text(&test_id("N"))), ("title", text("x"))])]);
    fx.write(vec![delete("events", "e1")]);
    assert!(fx.departures().is_empty(), "no watch: no departure");
    fx.watch(vec![watch("lists", "title", 30 * DAY)]).unwrap();
    fx.write(vec![delete("events", "e2")]);
    assert!(fx.departures().is_empty(), "a watch of another collection: no departure of this one");
    // The twin: the watch of `cal/lists` is live.
    let seq = fx.write(vec![delete("lists", "N")]);
    assert_eq!(fx.departures(), [("cal/lists".into(), "title".into(), "x".into(), test_id("N"), i64::try_from(seq).unwrap(), NOW)]);
}

/// W5: a refused watch changes nothing, and the valid watch of the same call is not applied.
#[test]
fn a_refused_watch_changes_nothing() {
    let fx = open();
    fx.watch(vec![watch("lists", "title", 30 * DAY)]).unwrap();
    let before = fx.horizons();
    assert_eq!(before.len(), 1);
    let refuse = |bad: Watch, can_address: &dyn Fn(&CollectionName) -> bool, code: &str| {
        let answer = fx.db.watch(&cal(), vec![events_by_calendar(), bad.clone()], can_address);
        assert!(answer.is_err(), "{bad:?} passed");
        let error = answer.unwrap_err();
        assert_eq!(error.code(), code, "{bad:?}: {error}");
        assert_eq!(fx.horizons(), before, "{bad:?} changed _horizons");
        error
    };
    let nothing = CollectionName::parse("cal/nothing").unwrap();
    let error = refuse(
        Watch { collection: nothing.clone(), scope_column: "calendar".into(), retention: 30 * DAY },
        &anything,
        "unknown_collection",
    );
    assert_eq!(error, WatchError::UnknownCollection(nothing.clone()));
    // A name that the package may not address is refused as such whether it exists or not: no existence oracle.
    let not_nothing = |collection: &CollectionName| collection.to_string() != "cal/nothing";
    let error = refuse(
        Watch { collection: nothing.clone(), scope_column: "calendar".into(), retention: 30 * DAY },
        &not_nothing,
        "collection_not_addressable",
    );
    assert_eq!(error, WatchError::NotAddressable(nothing));
    let error = refuse(watch("events", "priority", 30 * DAY), &anything, "watch_column");
    assert_eq!(error, WatchError::BadColumn { collection: name("events"), column: "priority".into() });
    refuse(watch("events", "id", 30 * DAY), &anything, "watch_column");
    refuse(watch("events", "nofield", 30 * DAY), &anything, "watch_column");
    let error = refuse(watch("events", "title", Duration::ZERO), &anything, "watch_retention");
    assert_eq!(error, WatchError::BadRetention { collection: name("events") });
    refuse(watch("events", "title", 366 * DAY), &anything, "watch_retention");
    refuse(watch("events", "title", 365 * DAY + Duration::from_millis(1)), &anything, "watch_retention");
    refuse(watch("events", "title", DAY - Duration::from_millis(1)), &anything, "watch_retention");
    let no_lists = |collection: &CollectionName| *collection != name("lists");
    let error = refuse(watch("lists", "title", 30 * DAY), &no_lists, "collection_not_addressable");
    assert_eq!(error, WatchError::NotAddressable(name("lists")));
    // The refused watches left the writer's set as it was: a delete of an event makes no departure.
    fx.write(vec![event("e1", "A", None)]);
    fx.write(vec![delete("events", "e1")]);
    assert!(fx.departures().is_empty());

    // The twins: each value at its edge passes.
    fx.watch(vec![watch("events", "title", DAY), watch("lists", "title", 365 * DAY)]).unwrap();
    let after = fx.horizons();
    assert_eq!(after.len(), 2);
    assert_eq!((after[0].1.as_str(), after[0].4, after[0].5), ("title", 24 * 3600 * 1000, 1));
    assert_eq!((after[1].0.as_str(), after[1].4, after[1].5), ("cal/lists", 365 * 24 * 3600 * 1000, 1));
    fx.watch(vec![events_by_calendar()]).unwrap();
    assert!(fx.horizons().iter().any(|horizon| horizon.1 == "calendar" && horizon.5 == 1));
}

/// W6: the watch set is loaded at open: a delete after a restart, with no new `watch`, leaves a departure.
#[test]
fn the_watch_set_survives_a_restart() {
    let fx = open();
    fx.watch(vec![events_by_calendar()]).unwrap();
    fx.write(vec![event("e1", "A", None)]);
    let fx = fx.restart();
    assert_eq!(fx.db.watches().unwrap(), [(cal(), events_by_calendar())]);
    let seq = fx.write(vec![delete("events", "e1")]);
    assert_eq!(fx.departures(), [departure("calendar", "A", "e1", seq)]);
}

/// W7: the first watch of a (collection, column) sets its horizon to the current number; an end keeps it; a return sets it
/// again.
#[test]
fn the_first_watch_sets_the_horizon() {
    let fx = open();
    let ops: Vec<Vec<Op>> = (0..6).map(|i| vec![event(&format!("x{i}"), "A", None)]).collect();
    for batch in ops {
        fx.write(batch);
    }
    assert_eq!(fx.db.seq().unwrap(), 7);
    fx.watch(vec![events_by_calendar()]).unwrap();
    assert_eq!(fx.horizons(), [horizon("calendar", 7, 1)]);
    fx.write(vec![event("y1", "A", None)]);
    fx.watch(vec![events_by_calendar()]).unwrap();
    assert_eq!(fx.horizons(), [horizon("calendar", 7, 1)], "a second identical watch keeps the seq");
    fx.watch(vec![watch("events", "list", 30 * DAY)]).unwrap();
    assert_eq!(fx.horizons(), [horizon("calendar", 7, 0), horizon("list", 8, 1)]);
    assert_eq!(fx.db.watches().unwrap(), [(cal(), watch("events", "list", 30 * DAY))]);
    fx.write(vec![event("y2", "A", None)]);
    fx.watch(Vec::new()).unwrap();
    assert_eq!(fx.horizons(), [horizon("calendar", 7, 0), horizon("list", 8, 0)]);
    assert!(fx.db.watches().unwrap().is_empty());
    fx.write(vec![event("y3", "A", None)]);
    fx.watch(vec![events_by_calendar()]).unwrap();
    assert_eq!(fx.horizons(), [horizon("calendar", 10, 1), horizon("list", 8, 0)]);
}

/// W9: two scope columns of one collection: each has its own live watch and its own departures.
#[test]
fn two_scope_columns_of_one_collection() {
    let fx = open();
    fx.watch(vec![events_by_calendar(), watch("events", "list", 30 * DAY)]).unwrap();
    assert_eq!(fx.horizons().iter().filter(|horizon| horizon.5 == 1).count(), 2);
    fx.write(vec![event("e1", "A", Some("L")), event("e2", "A", Some("L"))]);
    let calendar_move = fx.write(vec![moved("e1", "B")]);
    assert_eq!(fx.departed("calendar"), [departure("calendar", "A", "e1", calendar_move)]);
    assert!(fx.departed("list").is_empty());
    let list_move = fx.write(vec![update("e1", &[("list", text(&test_id("M")))])]);
    assert_eq!(fx.departed("list"), [departure("list", "L", "e1", list_move)]);
    assert_eq!(fx.departed("calendar"), [departure("calendar", "A", "e1", calendar_move)]);
    let deleted = fx.write(vec![delete("events", "e2")]);
    assert_eq!(fx.departed("calendar"), [departure("calendar", "A", "e1", calendar_move), departure("calendar", "A", "e2", deleted)]);
    assert_eq!(fx.departed("list"), [departure("list", "L", "e1", list_move), departure("list", "L", "e2", deleted)]);
    // The same scope value in both columns: the column is a part of the key of a departure.
    fx.write(vec![insert("lists", &[("id", text(&test_id("A")))]), event("e3", "A", Some("A"))]);
    let same = fx.write(vec![delete("events", "e3")]);
    assert_eq!(fx.departed("calendar").last(), Some(&departure("calendar", "A", "e3", same)));
    assert_eq!(fx.departed("list").last(), Some(&departure("list", "A", "e3", same)));
    // The twin of the static SELECT above: `Database::departed` reads the same rows, by column (ruling P1).
    let read = |column: &str, scope: &str| fx.db.departed(&name("events"), column, &test_id(scope).as_str().into(), 0, 100).unwrap();
    let e3: ferrobase_data::RowId = test_id("e3").as_str().into();
    assert!(read("calendar", "A").contains(&(e3.clone(), same)));
    assert!(read("list", "A").contains(&(e3.clone(), same)));
    assert!(read("list", "L").iter().all(|(id, _)| *id != e3), "a calendar departure is not in the list scope");
    assert!(read("calendar", "L").is_empty(), "no calendar departure has the scope L");

    let before = fx.horizons();
    let error = fx.watch(vec![events_by_calendar(), events_by_calendar()]).unwrap_err();
    assert_eq!(error, WatchError::Duplicate { collection: name("events"), column: "calendar".into() });
    assert_eq!(error.code(), "watch_duplicate");
    assert_eq!(fx.horizons(), before);

    let fx = fx.restart();
    assert_eq!(fx.db.watches().unwrap(), [(cal(), events_by_calendar()), (cal(), watch("events", "list", 30 * DAY))]);
    let deleted = fx.write(vec![delete("events", "e1")]);
    assert_eq!(fx.departed("calendar").last(), Some(&departure("calendar", "B", "e1", deleted)));
    assert_eq!(fx.departed("list").last(), Some(&departure("list", "M", "e1", deleted)));
}

/// W8: a batch that fails after its delete leaves no departure.
#[test]
fn a_departure_needs_its_commit() {
    let fx = open();
    fx.watch(vec![events_by_calendar()]).unwrap();
    fx.write(vec![event("e1", "A", None)]);
    let error = fx.db.write_as(&Authority::Full, vec![delete("events", "e1"), delete("events", "none")]).unwrap_err();
    assert_eq!(error.code(), "not_found");
    assert!(fx.departures().is_empty());
    // The twin: the same delete alone leaves its departure.
    let seq = fx.write(vec![delete("events", "e1")]);
    assert_eq!(fx.departures(), [departure("calendar", "A", "e1", seq)]);
}

fn other() -> PackageName {
    PackageName::parse("other").unwrap()
}

/// Ruling C1: a live watch of another package cannot be taken; a watch that ended can, with a new horizon.
#[test]
fn a_live_watch_of_another_package_is_not_taken() {
    let fx = open();
    fx.watch(vec![events_by_calendar()]).unwrap();
    fx.write(vec![event("e1", "A", None)]);
    let before = fx.horizons();
    assert_eq!(before, [horizon("calendar", 1, 1)]);
    // Two watches in the call: the free one is not applied either.
    let answer = fx.db.watch(&other(), vec![watch("lists", "title", 60 * DAY), watch("events", "calendar", 60 * DAY)], &anything);
    assert!(answer.is_err(), "another package took a live watch: {:?}", fx.horizons());
    let error = answer.unwrap_err();
    assert_eq!(error.code(), "watch_taken", "{error}");
    assert_eq!(error.to_string(), "the watch of \"cal/events\" by \"calendar\" is live for another package");
    assert_eq!(fx.horizons(), before, "a refused call changes no row");
    assert_eq!(fx.db.watches().unwrap(), [(cal(), events_by_calendar())]);
    // The watch of `cal` still makes its departures.
    let seq = fx.write(vec![delete("events", "e1")]);
    assert_eq!(fx.departures(), [departure("calendar", "A", "e1", seq)]);

    // The twin: after `cal` ends its watch, `other` takes it, with the current number as its horizon.
    fx.watch(Vec::new()).unwrap();
    fx.write(vec![event("e2", "A", None)]);
    let current = fx.db.seq().unwrap();
    assert_eq!(current, 4);
    fx.db.watch(&other(), vec![watch("events", "calendar", 60 * DAY)], &anything).unwrap();
    assert_eq!(fx.horizons(), [("cal/events".into(), "calendar".into(), 4, "other".into(), 60 * 24 * 3600 * 1000, 1)]);
    assert_eq!(fx.db.watches().unwrap(), [(other(), watch("events", "calendar", 60 * DAY))]);
}

/// Ruling C4: a stopped writer refuses a watch as busy.
#[test]
fn a_watch_on_a_stopped_writer_is_busy() {
    let fx = open();
    // The twin: the writer serves the watch.
    fx.watch(vec![events_by_calendar()]).unwrap();
    fx.db.shutdown().unwrap();
    let error = fx.watch(vec![events_by_calendar()]).unwrap_err();
    assert_eq!(error.code(), "server_busy", "{error}");
}
