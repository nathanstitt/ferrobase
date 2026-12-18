//! Retention floors and horizons of watched collections (plan dav-1b, Task 3, rulings 16 and 17): the trim keeps a
//! tombstone and a departure of a live watch for the retention of the watch, each removal raises the horizon of its watch
//! in `_horizons`, and a closure that changes rows with no stamp raises each horizon.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Each statement is static with bound values.
#[allow(dead_code, reason = "this binary uses the DDL of the support module")]
mod support;

use std::{os::unix::fs::PermissionsExt as _, sync::Arc, time::Duration};

use rusqlite::OptionalExtension as _;

use ferrobase_data::{
    AuthGuard, Authority, CollectionName, Database, Durability, Op, Options, PackageName, Row, Schema, TestClock, Value, departures::Watch,
    test_id,
};

const ALL: &str = r#"{ "read": {}, "create": {}, "update": {}, "delete": {} }"#;

/// The time of the test clock at day 0, in milliseconds.
const NOW: i64 = 1_700_000_000_000;

const DAY: Duration = Duration::from_secs(24 * 3600);

/// The core retention of the tests: the default of `Options`, written here so that the days of the tests are clear.
const CORE_RETENTION: Duration = Duration::from_secs(7 * 24 * 3600);

fn schema() -> Schema {
    let json = format!(
        r#"{{
        "formatVersion": 6,
        "collections": {{
            "calendars": {{ "fields": {{ "title": {{ "type": "text", "required": false }} }}, "indexes": [], "rules": {ALL} }},
            "lists": {{ "fields": {{ "title": {{ "type": "text", "required": false }} }}, "indexes": [], "rules": {ALL} }},
            "notes": {{ "fields": {{ "title": {{ "type": "text", "required": false }} }}, "indexes": [], "rules": {ALL} }},
            "events": {{
                "fields": {{
                    "title": {{ "type": "text", "required": false }},
                    "calendar": {{ "type": "relation", "target": "calendars", "onDelete": "cascade", "required": true }},
                    "list": {{ "type": "relation", "target": "lists", "onDelete": "setNull", "required": false }}
                }},
                "indexes": [],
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

fn insert(collection: &str, fields: &[(&str, Value)]) -> Op {
    Op::Insert { collection: name(collection), row: row(fields) }
}

fn delete(collection: &str, short: &str) -> Op {
    Op::Delete { collection: name(collection), id: test_id(short).into() }
}

/// The insert of the event `short` in the calendar `calendar` and the list `list`.
fn event(short: &str, calendar: &str, list: Option<&str>) -> Op {
    let mut fields = vec![("id", text(&test_id(short))), ("title", text("t")), ("calendar", text(&test_id(calendar)))];
    if let Some(list) = list {
        fields.push(("list", text(&test_id(list))));
    }
    insert("events", &fields)
}

fn note(short: &str) -> Op {
    insert("notes", &[("id", text(&test_id(short))), ("title", text("n"))])
}

fn watch(collection: &str, column: &str, retention: Duration) -> Watch {
    Watch { collection: name(collection), scope_column: column.into(), retention }
}

fn anything(_: &CollectionName) -> bool {
    true
}

/// The private tables of the auth guard of Q2, in the form of the auth crate's tables.
const PRIVATE_DDL: &str = r#"
    CREATE TABLE "_secrets" ("key" TEXT PRIMARY KEY NOT NULL, "value" BLOB NOT NULL) STRICT;
    CREATE TABLE "_changes" ("n" INTEGER PRIMARY KEY AUTOINCREMENT, "user" TEXT NOT NULL, "kind" TEXT NOT NULL) STRICT;
    CREATE TABLE "_marks" ("seq" INTEGER PRIMARY KEY NOT NULL, "session" TEXT NOT NULL, "actor" TEXT NOT NULL,
        "user" TEXT NOT NULL, "at" INTEGER NOT NULL) STRICT;
"#;

const GUARD: AuthGuard = AuthGuard {
    private_tables: &["_secrets", "_changes", "_marks"],
    users_columns: &[],
    changes_table: "_changes",
    marks_table: "_marks",
    triggers: &[],
    trigger_tables: &[],
    trigger_columns: &[],
};

struct Fx {
    db: Database,
    clock: TestClock,
    /// The day of the clock, from day 0.
    day: std::cell::Cell<u32>,
    _dir: tempfile::TempDir,
}

/// A database at day 0 with the tables of the schema, and the calendars `A`, `B` and the lists `L`, `M`.
fn open() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let clock = TestClock::at(NOW);
    let options =
        Options { clock: Arc::new(clock.clone()), durability: Durability::Off, tombstone_retention: CORE_RETENTION, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let fx = Fx { db, clock, day: std::cell::Cell::new(0), _dir: dir };
    fx.write(vec![
        insert("calendars", &[("id", text(&test_id("A")))]),
        insert("calendars", &[("id", text(&test_id("B")))]),
        insert("lists", &[("id", text(&test_id("L")))]),
        insert("lists", &[("id", text(&test_id("M")))]),
    ]);
    fx
}

impl Fx {
    fn write(&self, ops: Vec<Op>) -> u64 {
        self.db.write_as(&Authority::Full, ops).unwrap()
    }

    fn watch(&self, watches: Vec<Watch>) {
        self.db.watch(&cal(), watches, &anything).unwrap();
    }

    /// The first watch of `watches`, and the horizon that each gets: the current seq (ruling 16).
    fn first_watch(&self, watches: Vec<Watch>) -> u64 {
        let seq = self.db.seq().unwrap();
        let keys: Vec<(String, String)> = watches.iter().map(|w| (w.collection.to_string(), w.scope_column.clone())).collect();
        self.watch(watches);
        for (collection, column) in keys {
            let horizon = self.db.horizon_of(&CollectionName::parse(&collection).unwrap(), &column).unwrap();
            assert_eq!(horizon, Some(seq), "the first watch of {collection} by {column}");
        }
        seq
    }

    fn horizon_of(&self, collection: &str, column: &str) -> Option<u64> {
        self.db.horizon_of(&name(collection), column).unwrap()
    }

    /// The stored `seq` of the `_horizons` row, live or ended.
    fn stored_horizon(&self, collection: &str, column: &str) -> Option<u64> {
        let (address, column) = (name(collection).to_string(), column.to_string());
        self.db
            .read_for_tests(move |conn| {
                conn.query_row(
                    "SELECT seq FROM _horizons WHERE collection = ?1 AND scope_column = ?2",
                    rusqlite::params![address, column],
                    |r| r.get::<_, i64>(0),
                )
                .optional()
            })
            .unwrap()
            .map(|seq| u64::try_from(seq).unwrap())
    }

    /// Moves the clock to `day` days after day 0 and trims.
    fn trim_at(&self, day: u32) {
        let today = self.day.replace(day);
        assert!(day >= today, "the clock of a test only moves forward");
        self.clock.advance(DAY * (day - today));
        self.db.trim_now().unwrap();
    }

    fn tombstones(&self, collection: &str) -> i64 {
        let address = name(collection).to_string();
        self.db
            .read_for_tests(move |conn| conn.query_row("SELECT count(*) FROM _tombstones WHERE collection = ?1", [address], |r| r.get(0)))
            .unwrap()
    }

    fn departures(&self, collection: &str, column: &str) -> i64 {
        let (address, column) = (name(collection).to_string(), column.to_string());
        self.db
            .read_for_tests(move |conn| {
                conn.query_row(
                    "SELECT count(*) FROM _departures WHERE collection = ?1 AND scope_column = ?2",
                    rusqlite::params![address, column],
                    |r| r.get(0),
                )
            })
            .unwrap()
    }

    fn horizon_rows(&self, collection: &str) -> i64 {
        let address = name(collection).to_string();
        self.db
            .read_for_tests(move |conn| conn.query_row("SELECT count(*) FROM _horizons WHERE collection = ?1", [address], |r| r.get(0)))
            .unwrap()
    }
}

/// Q2 (fact B2): `json_each` over a bound JSON array runs on the writer connection after `guard_auth` and with DEFENSIVE
/// on; `NOT IN (SELECT value FROM json_each(?1))` with an empty array keeps each row; the trim runs there.
#[test]
fn json_each_runs_on_the_writer() {
    let fx = open();
    fx.db.with_writer(|conn| conn.execute_batch(PRIVATE_DDL)).unwrap().unwrap();
    fx.db.guard_auth(GUARD).unwrap();
    fx.write(vec![note("n1"), note("n2")]);
    fx.write(vec![delete("notes", "n1"), delete("notes", "n2")]);
    let (listed, kept, all) = fx
        .db
        .with_writer(|conn| -> rusqlite::Result<(i64, i64, i64)> {
            let listed = conn.query_row("SELECT count(*) FROM json_each(?1)", [r#"["cal/events","cal/notes"]"#], |r| r.get(0))?;
            let kept = conn.query_row(
                "SELECT count(*) FROM _tombstones WHERE collection NOT IN (SELECT value FROM json_each(?1))",
                ["[]"],
                |r| r.get(0),
            )?;
            let all = conn.query_row("SELECT count(*) FROM _tombstones", [], |r| r.get(0))?;
            Ok((listed, kept, all))
        })
        .unwrap()
        .unwrap();
    assert_eq!(listed, 2);
    assert_eq!(all, 2, "the deletes made tombstones");
    assert_eq!(kept, all, "an empty array keeps each row");
    // The trim, with a live watch, runs its statements on the guarded writer.
    fx.watch(vec![watch("events", "calendar", 30 * DAY)]);
    fx.trim_at(8);
    assert_eq!(fx.tombstones("notes"), 0, "the core retention removed the tombstones of notes");
}

/// T1: a watched collection keeps its tombstone and its departure for the retention of its watch; an unwatched one keeps
/// its tombstone for the core retention and has no horizon.
#[test]
fn a_watched_collection_keeps_its_rows_for_its_retention() {
    let fx = open();
    let watched_at = fx.first_watch(vec![watch("events", "calendar", 30 * DAY)]);
    fx.write(vec![event("e1", "A", None), note("n1")]);
    fx.write(vec![delete("notes", "n1")]);
    let deleted = fx.write(vec![delete("events", "e1")]);
    assert_eq!((fx.tombstones("events"), fx.departures("events", "calendar")), (1, 1));
    assert_eq!(fx.tombstones("notes"), 1);

    fx.trim_at(8);
    assert_eq!(fx.tombstones("events"), 1, "the tombstone of a watched collection stays");
    assert_eq!(fx.departures("events", "calendar"), 1, "the departure of a live watch stays");
    assert_eq!(fx.horizon_of("events", "calendar"), Some(watched_at));
    assert_eq!(fx.tombstones("notes"), 0, "the twin: an unwatched collection follows the core retention");
    assert_eq!(fx.horizon_of("notes", "title"), None);
    assert_eq!(fx.horizon_rows("notes"), 0);

    fx.trim_at(31);
    assert_eq!((fx.tombstones("events"), fx.departures("events", "calendar")), (0, 0));
    assert_eq!(fx.horizon_of("events", "calendar"), Some(deleted));
}

/// T4: `_meta.horizon` is the largest seq of a removed tombstone, of each collection (the rule of 2a).
#[test]
fn the_global_horizon_is_as_before() {
    let fx = open();
    fx.watch(vec![watch("events", "calendar", 30 * DAY)]);
    fx.write(vec![event("e1", "A", None), note("n1")]);
    let note_deleted = fx.write(vec![delete("notes", "n1")]);
    let event_deleted = fx.write(vec![delete("events", "e1")]);
    let before = fx.db.horizon().unwrap();
    assert!(before < note_deleted);
    fx.trim_at(8);
    assert_eq!(fx.db.horizon().unwrap(), note_deleted, "the tombstone of notes went");
    fx.trim_at(31);
    assert_eq!(fx.db.horizon().unwrap(), event_deleted, "the tombstone of events went");
}

/// T2: a `with_writer` closure that changes a row (fact D18) raises the horizon of each watch to the current seq.
#[test]
fn a_closure_raises_each_horizon() {
    let fx = open();
    let watched_at = fx.first_watch(vec![watch("events", "calendar", 30 * DAY), watch("events", "list", 60 * DAY)]);
    let written = fx.write(vec![event("e1", "A", Some("L"))]);
    assert!(written > watched_at);
    assert_eq!(fx.horizon_of("events", "list"), Some(watched_at));
    let id = test_id("e1");
    let changed = fx.db.with_writer(move |conn| conn.execute("UPDATE cal_events SET title = 'x' WHERE id = ?1", [id])).unwrap().unwrap();
    assert_eq!(changed, 1);
    let seq = fx.db.seq().unwrap();
    assert_eq!(fx.horizon_of("events", "calendar"), Some(seq));
    assert_eq!(fx.horizon_of("events", "list"), Some(seq));
    assert_eq!(fx.db.horizon().unwrap(), seq);
}

/// T6: each scope column has its own horizon and its own retention; a tombstone stays for the largest retention of its
/// collection, and its removal raises each horizon of the collection.
#[test]
fn each_column_has_its_horizon() {
    let fx = open();
    let watched_at = fx.first_watch(vec![watch("events", "calendar", 30 * DAY), watch("events", "list", 60 * DAY)]);
    fx.write(vec![event("e1", "A", Some("L")), event("e2", "B", Some("L"))]);
    let moved = fx.write(vec![Op::Update {
        collection: name("events"),
        id: test_id("e1").into(),
        set: row(&[("calendar", text(&test_id("B"))), ("list", text(&test_id("M")))]),
    }]);
    let deleted = fx.write(vec![delete("events", "e2")]);
    assert!(deleted > moved);
    assert_eq!((fx.departures("events", "calendar"), fx.departures("events", "list"), fx.tombstones("events")), (2, 2, 1));

    fx.trim_at(31);
    assert_eq!(fx.departures("events", "calendar"), 0, "the calendar departures went");
    assert_eq!(fx.horizon_of("events", "calendar"), Some(deleted), "the largest seq of the removed calendar departures");
    assert_eq!(fx.departures("events", "list"), 2, "the list departures stay");
    assert_eq!(fx.tombstones("events"), 1, "the tombstone stays for the largest retention of the collection");
    assert_eq!(fx.horizon_of("events", "list"), Some(watched_at), "the list horizon does not move");

    fx.trim_at(61);
    assert_eq!((fx.departures("events", "list"), fx.tombstones("events")), (0, 0));
    assert_eq!(fx.horizon_of("events", "calendar"), Some(deleted));
    assert_eq!(fx.horizon_of("events", "list"), Some(deleted));
}

/// Ruling F-horizon: an ended watch writes no departure, so it answers no horizon; a live watch answers one, and a watch
/// again starts at the current seq (ruling 16).
#[test]
fn an_ended_watch_has_no_horizon() {
    let fx = open();
    let watched_at = fx.first_watch(vec![watch("events", "calendar", 30 * DAY)]);
    assert_eq!(fx.horizon_of("events", "calendar"), Some(watched_at), "the twin: a live watch has a horizon");
    fx.write(vec![event("e1", "A", None)]);
    fx.watch(vec![]);
    assert_eq!(fx.horizon_of("events", "calendar"), None, "an ended watch has no horizon");
    assert_eq!(fx.stored_horizon("events", "calendar"), Some(watched_at), "the row of the ended watch stays");
    fx.write(vec![event("e2", "A", None)]);
    let again = fx.first_watch(vec![watch("events", "calendar", 30 * DAY)]);
    assert!(again > watched_at, "a watch again starts at the current seq");
}

/// T3: a watch that ends keeps its stored horizon; its tombstones and departures then follow the core retention, and their
/// removal raises its stored horizon.
#[test]
fn an_ended_watch_keeps_its_horizon_and_follows_the_core() {
    let fx = open();
    let watched_at = fx.first_watch(vec![watch("events", "calendar", 30 * DAY)]);
    fx.write(vec![event("e1", "A", None)]);
    let deleted = fx.write(vec![delete("events", "e1")]);
    fx.trim_at(1);
    fx.watch(vec![]);
    assert_eq!(fx.stored_horizon("events", "calendar"), Some(watched_at), "an ended watch keeps its horizon");
    assert_eq!((fx.tombstones("events"), fx.departures("events", "calendar")), (1, 1));

    fx.trim_at(8);
    assert_eq!((fx.tombstones("events"), fx.departures("events", "calendar")), (0, 0));
    assert_eq!(fx.stored_horizon("events", "calendar"), Some(deleted));
}

/// T3, the twin in a collection that keeps a live watch: the departures of a column whose watch ended follow the core
/// retention and raise the horizon of that column; the departures and the tombstone of the live column stay.
#[test]
fn an_ended_column_of_a_watched_collection_follows_the_core() {
    let fx = open();
    let watched_at = fx.first_watch(vec![watch("events", "calendar", 30 * DAY), watch("events", "list", 30 * DAY)]);
    fx.write(vec![event("e1", "A", Some("L"))]);
    let deleted = fx.write(vec![delete("events", "e1")]);
    fx.trim_at(1);
    fx.watch(vec![watch("events", "calendar", 30 * DAY)]);
    assert_eq!((fx.departures("events", "calendar"), fx.departures("events", "list")), (1, 1));

    fx.trim_at(8);
    assert_eq!(fx.departures("events", "list"), 0, "the ended column follows the core retention");
    assert_eq!(fx.stored_horizon("events", "list"), Some(deleted));
    assert_eq!((fx.departures("events", "calendar"), fx.tombstones("events")), (1, 1), "the live column keeps its rows");
    assert_eq!(fx.horizon_of("events", "calendar"), Some(watched_at));
}
