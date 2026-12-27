//! The reads of one scope (plan dav-1b, Task 4, ruling 19): the live rows of a scope after a sequence number, the
//! departures from a scope, and the newest change of a scope.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Each statement is static with bound values.
use crate::support;

use std::{os::unix::fs::PermissionsExt as _, sync::Arc, time::Duration};

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, ExprError, Op, Options, PackageName, QueryError, Row, RowId, Schema, TestClock, Value,
    departures::{MAX_SCOPE_READ, ScopeChanges, Watch},
    test_id,
};

const ALL: &str = r#"{ "read": {}, "create": {}, "update": {}, "delete": {} }"#;

/// The time of the test clock, in milliseconds.
const NOW: i64 = 1_700_000_000_000;

const DAY: Duration = Duration::from_secs(24 * 3600);

fn schema() -> Schema {
    let json = format!(
        r#"{{
        "formatVersion": 7,
        "collections": {{
            "calendars": {{ "fields": {{ "title": {{ "type": "text", "required": false }} }}, "indexes": [], "rules": {ALL} }},
            "lists": {{ "fields": {{ "title": {{ "type": "text", "required": false }} }}, "indexes": [], "rules": {ALL} }},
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

fn anything(_: &CollectionName) -> bool {
    true
}

fn id(short: &str) -> RowId {
    RowId::from(test_id(short).as_str())
}

struct Fx {
    db: Database,
    _dir: tempfile::TempDir,
}

/// A database with the tables of the schema, and the calendars `A`, `B`, `C` and the lists `L`, `M`.
fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let options = Options { clock: Arc::new(TestClock::at(NOW)), durability: Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let fx = Fx { db, _dir: dir };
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

fn delete(short: &str) -> Op {
    Op::Delete { collection: name("events"), id: test_id(short).into() }
}

fn moved(short: &str, calendar: &str) -> Op {
    update(short, &[("calendar", text(&test_id(calendar)))])
}

impl Fx {
    fn write(&self, ops: Vec<Op>) -> u64 {
        self.db.write_as(&Authority::Full, ops).unwrap()
    }

    fn watch_calendar(&self) {
        let watch = Watch { collection: name("events"), scope_column: "calendar".into(), retention: 30 * DAY };
        self.db.watch(&cal(), vec![watch], &anything).unwrap();
    }

    fn changes(&self, scope: &str, after: u64, limit: usize) -> ScopeChanges {
        self.db.scope_changes(&name("events"), "calendar", &id(scope), Some(after), limit, None).unwrap()
    }

    fn departed(&self, column: &str, scope: &str, after: u64, limit: usize) -> Vec<(RowId, u64)> {
        self.db.departed(&name("events"), column, &id(scope), after, limit).unwrap()
    }

    fn newest(&self, scope: &str) -> u64 {
        self.db.newest_in_scope(&name("events"), "calendar", &id(scope)).unwrap()
    }
}

fn pairs(rows: &[(&str, u64)]) -> Vec<(RowId, u64)> {
    rows.iter().map(|(short, seq)| (id(short), *seq)).collect()
}

/// Q3 (B3): the statement of a scope read takes no step of a full table scan, and it gives rows.
#[test]
fn a_scope_read_uses_an_index() {
    let fx = open();
    let first = fx.write(vec![event("a1", "A", None), event("b1", "B", None)]);
    let (rows, scans) = fx.db.scope_changes_full_scans(&name("events"), "calendar", &id("A")).unwrap();
    assert_eq!(rows, pairs(&[("a1", first)]), "the read gives the row of the scope");
    assert_eq!(scans, 0, "the statement scans no table");
}

/// S1: the changes of a scope come in the order of their sequence numbers, a page at a time; no row of another scope is in
/// them.
#[test]
fn changes_are_in_seq_order_and_paged() {
    let fx = open();
    // The ids are not in the order of the commits, so that an order by id is not the order by seq.
    let ids = ["a5", "a2", "a4", "a1", "a3"];
    let mut seqs = Vec::new();
    for (index, short) in ids.iter().enumerate() {
        seqs.push(fx.write(vec![event(short, "A", None)]));
        if index < 3 {
            fx.write(vec![event(&format!("b{index}"), "B", None)]);
        }
    }
    let first = fx.changes("A", 0, 2);
    assert_eq!(first.rows, pairs(&[(ids[0], seqs[0]), (ids[1], seqs[1])]));
    let second = fx.changes("A", seqs[1], 2);
    assert_eq!(second.rows, pairs(&[(ids[2], seqs[2]), (ids[3], seqs[3])]));
    let third = fx.changes("A", seqs[3], 2);
    assert_eq!(third.rows, pairs(&[(ids[4], seqs[4])]));
    let all = fx.changes("A", 0, 100);
    assert_eq!(all.rows.len(), 5);
    let b = fx.changes("B", 0, 100);
    assert_eq!(b.rows.len(), 3, "the rows of B are in B");
    assert!(all.rows.iter().all(|(row, _)| !b.rows.iter().any(|(other, _)| other == row)));
}

/// S2: `newest` is the sequence number of the database at the read, and no row is above it.
#[test]
fn newest_is_read_first() {
    let fx = open();
    fx.write(vec![event("a1", "A", None)]);
    let last = fx.write(vec![event("a2", "A", None)]);
    fx.write(vec![event("b1", "B", None)]);
    let seq = fx.db.seq().unwrap();
    let changes = fx.changes("A", 0, 100);
    assert_eq!(changes.newest, seq);
    assert_eq!(changes.rows.len(), 2);
    assert!(changes.rows.iter().all(|(_, row_seq)| *row_seq <= changes.newest));
    assert!(changes.newest > last, "a commit of B is after the last row of A");
}

/// S3: the departures page by their sequence numbers.
#[test]
fn departed_pages_by_seq() {
    let fx = open();
    fx.watch_calendar();
    fx.write(vec![event("e1", "A", None), event("e2", "A", None), event("e3", "A", None), event("e4", "B", None)]);
    let first = fx.write(vec![delete("e3")]);
    fx.write(vec![delete("e4")]);
    let second = fx.write(vec![moved("e1", "B")]);
    let third = fx.write(vec![delete("e2")]);
    let page = fx.departed("calendar", "A", 0, 2);
    assert_eq!(page, pairs(&[("e3", first), ("e1", second)]));
    assert_eq!(fx.departed("calendar", "A", second, 2), pairs(&[("e2", third)]));
    assert!(fx.departed("calendar", "A", third, 2).is_empty());
    assert_eq!(fx.departed("calendar", "B", 0, 10).len(), 1, "B has the departure of e4");
}

/// S4: the newest change of a scope is the larger of its rows' and its departures' sequence numbers.
#[test]
fn newest_in_scope_takes_rows_and_departures() {
    let fx = open();
    fx.watch_calendar();
    assert_eq!(fx.newest("A"), 0, "no row and no departure");
    fx.write(vec![event("e1", "A", None)]);
    let second = fx.write(vec![event("e2", "A", None)]);
    assert_eq!(fx.newest("A"), second, "rows only");
    let leave = fx.write(vec![moved("e1", "B")]);
    assert_eq!(fx.newest("A"), leave, "the departure is the last change of A");
    assert_eq!(fx.newest("B"), leave, "the move is also the newest row of B");
    let later = fx.write(vec![update("e2", &[("title", text("changed"))])]);
    assert_eq!(fx.newest("A"), later, "a row newer than the departure");
    assert_eq!(fx.newest("C"), 0);
}

/// S5: a row that left a scope is not a change of that scope any more; it is a departure from it, and a change of its new
/// scope.
#[test]
fn a_row_that_left_is_not_a_change_of_its_old_scope() {
    let fx = open();
    fx.watch_calendar();
    fx.write(vec![event("e1", "A", None), event("e2", "A", None)]);
    let leave = fx.write(vec![moved("e1", "B")]);
    let in_a: Vec<RowId> = fx.changes("A", 0, 100).rows.into_iter().map(|(row, _)| row).collect();
    assert_eq!(in_a, [id("e2")]);
    assert_eq!(fx.departed("calendar", "A", 0, 100), pairs(&[("e1", leave)]));
    assert_eq!(fx.changes("B", 0, 100).rows, pairs(&[("e1", leave)]));
    assert!(fx.departed("calendar", "B", 0, 100).is_empty(), "e1 did not leave B");
}

/// S6 (ruling P1, the twin of W9): a departure of the column `list` is never in the departures of `calendar`, and the
/// reverse, also when both columns have a scope of the same id.
#[test]
fn departures_are_by_scope_column() {
    let fx = open();
    fx.db
        .watch(
            &cal(),
            vec![
                Watch { collection: name("events"), scope_column: "calendar".into(), retention: 30 * DAY },
                Watch { collection: name("events"), scope_column: "list".into(), retention: 30 * DAY },
            ],
            &anything,
        )
        .unwrap();
    fx.write(vec![insert("lists", &[("id", text(&test_id("A")))]), event("e1", "A", Some("L")), event("e2", "A", Some("A"))]);
    let calendar_move = fx.write(vec![moved("e1", "B")]);
    assert_eq!(fx.departed("calendar", "A", 0, 100), pairs(&[("e1", calendar_move)]));
    assert!(fx.departed("list", "A", 0, 100).is_empty(), "a calendar departure is not a list departure");
    let list_move = fx.write(vec![update("e1", &[("list", text(&test_id("M")))])]);
    assert_eq!(fx.departed("list", "L", 0, 100), pairs(&[("e1", list_move)]));
    assert!(fx.departed("calendar", "L", 0, 100).is_empty(), "a list departure is not a calendar departure");
    let deleted = fx.write(vec![delete("e2")]);
    assert_eq!(fx.departed("calendar", "A", 0, 100), pairs(&[("e1", calendar_move), ("e2", deleted)]));
    assert_eq!(fx.departed("list", "A", 0, 100), pairs(&[("e2", deleted)]));
}

/// S9 (ruling T4-page): a page never splits one commit. A limit that ends inside the rows of one commit gives all of them,
/// and the next page after that sequence number gives the later rows.
#[test]
fn a_page_never_splits_one_commit() {
    let fx = open();
    let first = fx.write(vec![event("e1", "A", None), event("e2", "A", None), event("e3", "A", None)]);
    let later = fx.write(vec![event("e4", "A", None)]);
    let page = fx.changes("A", 0, 2);
    assert_eq!(page.rows, pairs(&[("e1", first), ("e2", first), ("e3", first)]), "all rows of the commit, past the limit");
    assert_eq!(fx.changes("A", first, 2).rows, pairs(&[("e4", later)]));
    // The twin: the limit ends on the border of two commits, so the page holds exactly `limit` rows.
    let exact = open();
    let one = exact.write(vec![event("e1", "A", None), event("e2", "A", None)]);
    exact.write(vec![event("e3", "A", None)]);
    assert_eq!(exact.changes("A", 0, 2).rows, pairs(&[("e1", one), ("e2", one)]));
}

/// S10 (ruling T4-page): the same for the departures.
#[test]
fn a_departed_page_never_splits_one_commit() {
    let fx = open();
    fx.watch_calendar();
    fx.write(vec![event("e1", "A", None), event("e2", "A", None), event("e3", "A", None), event("e4", "A", None)]);
    let first = fx.write(vec![delete("e1"), delete("e2"), delete("e3")]);
    let later = fx.write(vec![delete("e4")]);
    assert_eq!(fx.departed("calendar", "A", 0, 2), pairs(&[("e1", first), ("e2", first), ("e3", first)]));
    assert_eq!(fx.departed("calendar", "A", first, 2), pairs(&[("e4", later)]));
    let exact = open();
    exact.watch_calendar();
    exact.write(vec![event("e1", "A", None), event("e2", "A", None), event("e3", "A", None)]);
    let one = exact.write(vec![delete("e1"), delete("e2")]);
    exact.write(vec![delete("e3")]);
    assert_eq!(exact.departed("calendar", "A", 0, 2), pairs(&[("e1", one), ("e2", one)]));
}

/// S7: a limit above `MAX_SCOPE_READ` is cut to it.
#[test]
fn a_big_limit_is_cut() {
    let fx = open();
    let ops: Vec<Op> = (0..MAX_SCOPE_READ).map(|n| event(&format!("e{n}"), "A", None)).collect();
    fx.write(ops);
    // Its own commit: a page ends at a sequence number, and the rows of one commit have the same one.
    fx.write(vec![event("last", "A", None)]);
    let changes = fx.changes("A", 0, usize::MAX);
    assert_eq!(changes.rows.len(), MAX_SCOPE_READ);
    assert_eq!(fx.changes("A", 0, MAX_SCOPE_READ + 1).rows.len(), MAX_SCOPE_READ);
    let rest = fx.changes("A", changes.rows[MAX_SCOPE_READ - 1].1, usize::MAX);
    assert_eq!(rest.rows.len(), 1, "the row after the cut is on the next page");
}

/// S8: a collection that is not in the schema is `UnknownCollection`, and a column that is not a field is
/// `InvalidExpression`, for each of the three reads; a field passes.
#[test]
fn a_bad_name_is_refused() {
    let fx = open();
    fx.write(vec![event("e1", "A", None)]);
    let nothing = name("nothing");
    let scope = id("A");
    let events = name("events");
    assert_eq!(fx.db.scope_changes(&events, "calendar", &scope, Some(0), 10, None).unwrap().rows.len(), 1);
    assert!(matches!(fx.db.scope_changes(&nothing, "calendar", &scope, Some(0), 10, None), Err(QueryError::UnknownCollection(_))));
    assert!(matches!(fx.db.departed(&nothing, "calendar", &scope, 0, 10), Err(QueryError::UnknownCollection(_))));
    assert!(matches!(fx.db.newest_in_scope(&nothing, "calendar", &scope), Err(QueryError::UnknownCollection(_))));
    let unknown = |error: Result<_, QueryError>| matches!(error, Err(QueryError::InvalidExpression(ExprError::UnknownField(_))));
    assert!(unknown(fx.db.scope_changes(&events, "colour", &scope, Some(0), 10, None).map(|_| ())));
    assert!(unknown(fx.db.departed(&events, "colour", &scope, 0, 10).map(|_| ())));
    assert!(unknown(fx.db.newest_in_scope(&events, "colour", &scope).map(|_| ())));
    assert!(fx.db.departed(&events, "calendar", &scope, 0, 10).is_ok());
    assert!(fx.db.newest_in_scope(&events, "calendar", &scope).is_ok());
}

/// Fix A: a row that raw SQL wrote has `_seq` 0. A read from the start (`after` = `None`, a DAV first sync) lists it with
/// the written row; a read after a number lists only rows above it.
#[test]
fn a_read_from_the_start_lists_a_row_with_seq_0() {
    let fx = open();
    let (raw, calendar) = (test_id("raw"), test_id("A"));
    fx.db
        .with_writer(move |conn| {
            conn.execute("INSERT INTO cal_events (id, title, calendar) VALUES (?1, 't', ?2)", [raw, calendar]).unwrap();
        })
        .unwrap();
    let seq = fx.write(vec![event("written", "A", None)]);
    let ids = |changes: ScopeChanges| changes.rows.into_iter().map(|(id, _)| id).collect::<std::collections::BTreeSet<_>>();
    let read = |after: Option<u64>| ids(fx.db.scope_changes(&name("events"), "calendar", &id("A"), after, 10, None).unwrap());
    assert_eq!(read(None), [id("raw"), id("written")].into_iter().collect());
    // The twin: `Some(0)` is a read after 0, which does not list a row with `_seq` 0.
    assert_eq!(read(Some(0)), [id("written")].into_iter().collect());
    assert_eq!(read(Some(seq - 1)), [id("written")].into_iter().collect());
}

/// Fix A: each row that raw SQL wrote has `_seq` 0, so a full page that ends at 0 is followed by the rest of that number,
/// which can be the whole scope. With `most`, the read stops at `most` + 1 rows; with no bound, it gives each row.
#[test]
fn the_rest_of_a_page_at_seq_0_stops_one_row_past_most() {
    let fx = open();
    let calendar = test_id("A");
    fx.db
        .with_writer(move |conn| {
            for index in 0..6 {
                let raw = test_id(&format!("raw{index}"));
                conn.execute("INSERT INTO cal_events (id, title, calendar) VALUES (?1, 't', ?2)", [raw, calendar.clone()]).unwrap();
            }
        })
        .unwrap();
    let read = |most: Option<usize>| fx.db.scope_changes(&name("events"), "calendar", &id("A"), None, 2, most).unwrap().rows.len();
    assert_eq!(read(Some(3)), 4, "a page with a bound of 3 stops at 4 rows");
    assert_eq!(read(Some(10)), 6, "a bound above the scope gives each row");
    assert_eq!(read(None), 6, "no bound gives the whole rest of the number");
    assert_eq!(read(Some(0)), 2, "a page is never cut below its limit");
}
