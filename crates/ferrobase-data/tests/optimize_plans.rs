//! `PRAGMA optimize` (design 9 and ruling 15 of plan user-sql-read): `Database::optimize_now` writes `sqlite_stat1` on
//! the writer, outside change capture, and logs one `sql_optimize` event; the writer runs it again before a write batch
//! once [`OPTIMIZE_INTERVAL`] has passed. With statistics present, the read statements of sync and of the rule compiler
//! keep their index plans (the condition of the controller): a subscription snapshot and a delta, a window, an aggregate,
//! a find and a get, each on `lines`, whose read rule has an `exists` on `members`.
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    AggregateQuery, Authority, Database, Expr, Extent, OPTIMIZE_INTERVAL, Op, Options, OrderTerm, Row, TestClock, User, Value, test_id,
};
use rusqlite::trace::TraceEvent;

use crate::read_fragment::{ledger, name, open_ledger};
use crate::read_plans::fill;
use crate::support;

thread_local! {
    static TRACED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Keeps the expanded text (bound values in place) of each statement that starts on this thread.
fn record(event: TraceEvent<'_>) {
    if let TraceEvent::Stmt(statement, _) = event
        && let Some(sql) = statement.expanded_sql()
    {
        TRACED.with(|traced| traced.borrow_mut().push(sql));
    }
}

fn take_traced() -> Vec<String> {
    TRACED.with(|traced| std::mem::take(&mut *traced.borrow_mut()))
}

fn filter(json: &str) -> Expr {
    serde_json::from_str(json).unwrap()
}

fn order(json: &str) -> Vec<OrderTerm> {
    serde_json::from_str(json).unwrap()
}

const YEAR: &str = r#"{"_and":[{"company":{"_eq":"c00"}},{"date":{"_gte":"2020-01-01"}},{"date":{"_lt":"2021-01-01"}}]}"#;
const COMPANY: &str = r#"{"company":{"_eq":"c00"}}"#;
const ACCOUNT: &str = r#"{"_and":[{"company":{"_eq":"c00"}},{"account":{"_eq":"c00a005"}}]}"#;

type Shape = fn(&Database, &User);

/// The read shapes, each a public read path of the data core on `lines`.
fn shapes() -> Vec<(&'static str, Shape)> {
    vec![
        ("subscription snapshot", |db, user| {
            db.query(user, &name("lines"), Some(&filter(YEAR))).unwrap();
        }),
        ("subscription delta", |db, user| {
            let since = db.seq().unwrap();
            db.query_delta(user, &name("lines"), Some(&filter(YEAR)), since).unwrap();
        }),
        ("window", |db, user| {
            let terms = order(r#"[{"field":"date","direction":"desc","nulls":"last"}]"#);
            db.query_ordered(user, &name("lines"), Some(&filter(COMPANY)), &terms, &Extent::Limit(50)).unwrap();
        }),
        ("aggregate", |db, user| {
            let query = AggregateQuery {
                group_by: vec!["account".into()],
                measures: vec![serde_json::from_str(r#"{"fn":"sum","field":"amount","as":"total"}"#).unwrap()],
            };
            db.query_aggregate(user, &name("lines"), Some(&filter(COMPANY)), &query).unwrap();
        }),
        ("find", |db, user| {
            let terms = order(r#"[{"field":"date","direction":"asc","nulls":"first"}]"#);
            let authority = Authority::User(user.clone());
            db.find_records(&authority, &name("lines"), Some(&filter(ACCOUNT)), &terms, Some(20)).unwrap();
        }),
        ("get", |db, user| {
            let authority = Authority::User(user.clone());
            let row = db.get_record(&authority, &name("lines"), &"c00l00000007".to_string().into()).unwrap();
            assert!(row.is_some(), "the reader sees a line of its company");
        }),
    ]
}

/// The `SELECT` statements that `shape` runs on reader connections, with their values in place.
fn statements_of(db: &Database, user: &User, shape: Shape) -> Vec<String> {
    take_traced();
    db.trace_reads_for_tests(Some(record));
    shape(db, user);
    db.trace_reads_for_tests(None);
    take_traced()
        .into_iter()
        .filter(|sql| {
            let head = sql.trim_start().to_ascii_uppercase();
            head.starts_with("SELECT") || head.starts_with("WITH")
        })
        .collect()
}

fn plan(db: &Database, sql: &str) -> Vec<String> {
    db.read_for_tests(|conn| {
        let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let rows = statement.query_map([], |row| row.get::<_, String>(3))?;
        rows.collect()
    })
    .unwrap()
}

/// The table name (or alias) of a `SCAN` or `SEARCH` line of a plan.
fn table_of<'a>(line: &'a str, verb: &str) -> Option<&'a str> {
    line.strip_prefix(verb)?.strip_prefix(' ')?.split(' ').next()
}

/// The regressions of `after` against `before`: a `SCAN` of a table that `before` searched with an index and did not scan,
/// and more `AUTOMATIC` indexes. A table that `before` already scanned is not judged.
fn regressions(before: &[String], after: &[String]) -> Vec<String> {
    let searched: BTreeSet<&str> = before.iter().filter_map(|line| table_of(line, "SEARCH")).collect();
    let scanned: BTreeSet<&str> = before.iter().filter_map(|line| table_of(line, "SCAN")).collect();
    let mut found: Vec<String> = after
        .iter()
        .filter(|line| table_of(line, "SCAN").is_some_and(|table| searched.contains(table) && !scanned.contains(table)))
        .map(|line| format!("new scan: {line}"))
        .collect();
    let automatic = |plan: &[String]| plan.iter().filter(|line| line.contains("AUTOMATIC")).count();
    if automatic(after) > automatic(before) {
        found.push("a new AUTOMATIC index".into());
    }
    found
}

/// The tables that `sqlite_stat1` names; none when the table does not exist.
fn stat_tables(db: &Database) -> BTreeSet<String> {
    if !has_stat_table(db) {
        return BTreeSet::new();
    }
    db.read_for_tests(|conn| {
        let mut statement = conn.prepare("SELECT tbl FROM sqlite_stat1")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect()
    })
    .unwrap()
}

fn has_stat_table(db: &Database) -> bool {
    db.read_for_tests(|conn| {
        conn.query_row("SELECT count(*) FROM sqlite_schema WHERE name = 'sqlite_stat1'", [], |row| row.get::<_, i64>(0))
    })
    .unwrap()
        == 1
}

#[test]
fn sync_and_rule_shapes_keep_their_index_plans_with_statistics() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_ledger(dir.path(), true);
    fill(&db);
    // not an admin: the rule of `lines` is the `exists` on `members`
    let reader = ferrobase_data::test_user("u000".to_string(), "member");
    let mut before: BTreeMap<&str, Vec<(String, Vec<String>)>> = BTreeMap::new();
    for (shape, run) in shapes() {
        let statements = statements_of(&db, &reader, run);
        assert!(!statements.is_empty(), "{shape}: no statement was traced");
        let plans: Vec<(String, Vec<String>)> = statements
            .into_iter()
            .map(|sql| {
                let lines = plan(&db, &sql);
                (sql, lines)
            })
            .collect();
        assert!(
            plans.iter().any(|(_, plan)| plan.iter().any(|line| line.starts_with("SEARCH"))),
            "{shape}: no plan uses an index before the statistics: {plans:#?}"
        );
        before.insert(shape, plans);
    }
    assert!(!has_stat_table(&db), "a new database has no statistics");

    let seq = db.seq().unwrap();
    let wake = db.commit_wake();
    let (log, report) = ferrobase_testlog::capture(|| db.optimize_now());
    let report = report.unwrap();

    let tables = stat_tables(&db);
    assert!(tables.contains("books_lines") && tables.contains("books_members"), "the statistics of the ledger: {tables:?}");
    assert_eq!(report.stat_rows_before, 0);
    assert!(report.stat_rows_after > 0, "{report:?}");
    // outside change capture: no commit, no sync event
    assert_eq!(db.seq().unwrap(), seq, "the optimize moved the sequence number");
    assert!(!wake.has_changed().unwrap(), "the optimize woke the commit watch");
    let events = log.events_named("sql_optimize");
    assert_eq!(events.len(), 1, "{:#?}", log.events);
    let event = events[0];
    assert_eq!(event.level, tracing::Level::INFO);
    assert_eq!(event.field("event"), Some("sql_optimize"));
    assert!(event.field("duration_ms").is_some(), "{event:?}");
    assert_eq!(event.field("stat_rows_before"), Some("0"));
    assert_eq!(event.field("stat_rows_after"), Some(report.stat_rows_after.to_string().as_str()));

    let mut found = Vec::new();
    for (shape, plans) in &before {
        for (sql, plan_before) in plans {
            let plan_after = plan(&db, sql);
            for regression in regressions(plan_before, &plan_after) {
                found.push(format!("{shape}: {regression}\n  statement: {sql}\n  before: {plan_before:?}\n  after: {plan_after:?}"));
            }
        }
    }
    assert!(found.is_empty(), "plans that lost an index with statistics:\n{}", found.join("\n"));
}

fn level(short: &str) -> Op {
    let row: Row = [("id", Value::Text(test_id(short))), ("n", Value::Int(1)), ("user", Value::Null)]
        .into_iter()
        .map(|(field, value)| (field.to_string(), value))
        .collect();
    Op::Insert { collection: name("levels"), row }
}

thread_local! {
    static WRITER_TRACED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn record_writer(event: TraceEvent<'_>) {
    if let TraceEvent::Stmt(_, sql) = event {
        WRITER_TRACED.with(|traced| traced.borrow_mut().push(sql.to_string()));
    }
}

/// The statements that the writer ran since the last call (the trace runs on the writer thread).
fn writer_statements(db: &Database) -> Vec<String> {
    db.with_writer(|_| WRITER_TRACED.with(|traced| std::mem::take(&mut *traced.borrow_mut()))).unwrap()
}

/// The `sql_optimize` events of one write batch, and the statements of the writer for it.
fn write_once(db: &Database, short: &str) -> (usize, Vec<String>) {
    let (log, written) = ferrobase_testlog::capture(|| db.write_as(&Authority::Full, vec![level(short)]));
    written.unwrap();
    (log.events_named("sql_optimize").len(), writer_statements(db))
}

#[test]
fn optimize_when_due_runs_daily() {
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(1_700_000_000_000);
    let options = Options { clock: Arc::new(clock.clone()), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), ledger(true), options).unwrap();
    let ddl = support::ddl(&ledger(true));
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    fill(&db);
    db.with_writer(|conn| conn.trace_v2(rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT, Some(record_writer))).unwrap();
    writer_statements(&db);

    // the open is the time of the last run: no run within the interval
    assert_eq!(write_once(&db, "w1").0, 0, "a run at the first write");
    clock.advance(OPTIMIZE_INTERVAL - Duration::from_millis(1));
    assert_eq!(write_once(&db, "w2").0, 0, "a run inside the interval");
    assert!(!has_stat_table(&db), "no statistics inside the interval");

    clock.advance(Duration::from_millis(1));
    let (runs, statements) = write_once(&db, "w3");
    assert_eq!(runs, 1, "one run when the interval has passed");
    // the text of a statement of a batch is its own part of the batch text, with its `;`
    let optimize = statements
        .iter()
        .position(|sql| sql.trim().trim_end_matches(';') == "PRAGMA optimize")
        .unwrap_or_else(|| panic!("{statements:#?}"));
    let insert = statements
        .iter()
        .position(|sql| sql.starts_with("INSERT") && sql.contains("books_levels"))
        .unwrap_or_else(|| panic!("{statements:#?}"));
    assert!(optimize < insert, "the run comes before the write batch: {statements:#?}");
    assert!(stat_tables(&db).contains("books_lines"), "the run wrote statistics");

    // the run is the new start of the interval
    clock.advance(Duration::from_secs(3600));
    assert_eq!(write_once(&db, "w4").0, 0, "a second run inside the new interval");
}
