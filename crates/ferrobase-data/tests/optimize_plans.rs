//! `PRAGMA optimize` (design 9 and ruling 15 of plan user-sql-read): `Database::optimize_now` writes `sqlite_stat1` on
//! the writer, outside change capture, and logs one `sql_optimize` event; the writer runs it again before a write batch
//! once [`OPTIMIZE_INTERVAL`] has passed, and then re-analyzes a table that grew. It also checks them after the write
//! that brings the changed rows to `OPTIMIZE_GROWTH_ROWS`. A reader of the pool that holds older
//! statistics is closed, so the next read plans with the new ones. With statistics present, the read statements of sync
//! and of the rule compiler keep their index plans (the condition of the controller): a subscription snapshot and a delta,
//! a window and its delta, an aggregate, the rows of ids, a key read and its delta, the expanded forms of the two
//! deltas, a find and a get, each on `lines`, whose read rule has an `exists` on `members` (the deltas on `members`).
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    AggregateQuery, Authority, Database, ExpandLimits, Expr, Extent, OPTIMIZE_INTERVAL, Op, Options, OrderTerm, PackageName, Row, Schema,
    SqlValue, TestClock, User, Value, Window, WindowEnd, test_id,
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
const DATE_DESC: &str = r#"[{"field":"date","direction":"desc","nulls":"last"}]"#;

/// The ids of the lines that the test writes after the fill, so that a delta has rows to read (the write path takes
/// ULIDs only).
fn written() -> Vec<String> {
    ["line1", "line2", "line3"].into_iter().map(test_id).collect()
}

/// What a shape reads with: the database, the reader, and the sequence number before the written lines.
struct Ctx<'a> {
    db: &'a Database,
    user: &'a User,
    since: u64,
}

type Shape = fn(&Ctx<'_>);

fn ids() -> Vec<ferrobase_data::RowId> {
    ["c00l00000007".to_string(), "c00l00000100".to_string(), test_id("line1")].into_iter().map(Into::into).collect()
}

/// The members that the test writes after the fill (the reader's own rows).
fn member_ids() -> Vec<ferrobase_data::RowId> {
    ["member1", "member2"].into_iter().map(|short| test_id(short).into()).collect()
}

fn window() -> Window {
    Window { order: order(r#"[{"field":"role","direction":"asc","nulls":"last"}]"#), end: WindowEnd::Open }
}

/// The expand plan of `members` with its relation `notice` (to `notices`, whose rule is pure).
fn notice_plan(db: &Database) -> ferrobase_data::ExpandPlan {
    db.schema().expand_plan(&name("members"), &["notice".to_string()]).unwrap()
}

/// A delta that the read served (not a refusal), so that its statements ran.
fn assert_delta(resume: ferrobase_data::Resume) {
    assert!(matches!(resume, ferrobase_data::Resume::Delta(_)), "the delta was refused: {resume:?}");
}

/// The read shapes, each a public read path of the data core on `lines`.
fn shapes() -> Vec<(&'static str, Shape)> {
    vec![
        ("subscription snapshot", |c| {
            c.db.query(c.user, &name("lines"), Some(&filter(YEAR))).unwrap();
        }),
        // A dependent collection (a rule with `exists`, as `lines`) has no delta: the sync takes a snapshot. The deltas
        // read `members`, whose rule is pure.
        ("subscription delta", |c| {
            assert_delta(c.db.query_delta(c.user, &name("members"), Some(&filter(COMPANY)), c.since).unwrap());
        }),
        ("window", |c| {
            c.db.query_ordered(c.user, &name("lines"), Some(&filter(COMPANY)), &order(DATE_DESC), &Extent::Limit(50)).unwrap();
        }),
        ("window delta", |c| {
            assert_delta(c.db.query_window_delta(c.user, &name("members"), Some(&filter(COMPANY)), &window(), c.since).unwrap());
        }),
        ("ids", |c| {
            c.db.query_ids(c.user, &name("lines"), Some(&filter(COMPANY)), &ids()).unwrap();
        }),
        ("keys", |c| {
            let key = c.db.schema().key_field(&name("lines"), "id").unwrap();
            c.db.query_keys(c.user, &key, &ids()).unwrap();
        }),
        ("keys delta", |c| {
            let key = c.db.schema().key_field(&name("members"), "id").unwrap();
            assert_delta(c.db.query_keys_delta(c.user, &key, &member_ids(), c.since).unwrap());
        }),
        // The expanded forms of the two deltas (a subscription with `expand`): the written members have a `notice`, so
        // the node read of `notices` runs too.
        ("subscription delta expanded", |c| {
            let plan = notice_plan(c.db);
            let read = (&plan, ExpandLimits::default());
            assert_delta(c.db.query_delta_expanded(c.user, &name("members"), Some(&filter(COMPANY)), None, c.since, read).unwrap());
        }),
        ("keys delta expanded", |c| {
            let key = c.db.schema().key_field(&name("members"), "id").unwrap();
            let plan = notice_plan(c.db);
            let resume = c.db.query_keys_delta_expanded(c.user, &key, &member_ids(), c.since, &plan, ExpandLimits::default()).unwrap();
            assert_delta(resume);
        }),
        ("aggregate", |c| {
            let query = AggregateQuery {
                group_by: vec!["account".into()],
                measures: vec![serde_json::from_str(r#"{"fn":"sum","field":"amount","as":"total"}"#).unwrap()],
            };
            c.db.query_aggregate(c.user, &name("lines"), Some(&filter(COMPANY)), &query).unwrap();
        }),
        ("find", |c| {
            let terms = order(r#"[{"field":"date","direction":"asc","nulls":"first"}]"#);
            let authority = Authority::User(c.user.clone());
            c.db.find_records(&authority, &name("lines"), Some(&filter(ACCOUNT)), &terms, Some(20)).unwrap();
        }),
        ("get", |c| {
            let authority = Authority::User(c.user.clone());
            let row = c.db.get_record(&authority, &name("lines"), &"c00l00000007".to_string().into()).unwrap();
            assert!(row.is_some(), "the reader sees a line of its company");
        }),
    ]
}

/// The `SELECT` statements that `shape` runs on reader connections, with their values in place.
fn statements_of(ctx: &Ctx<'_>, shape: Shape) -> Vec<String> {
    take_traced();
    ctx.db.trace_reads_for_tests(Some(record));
    shape(ctx);
    ctx.db.trace_reads_for_tests(None);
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

/// The aliases of `table` in `sql` (`"table" AS a`), or the table name when the statement reads it with no alias.
fn aliases(sql: &str, table: &str) -> BTreeSet<String> {
    let quoted = format!("\"{table}\"");
    let mut found = BTreeSet::new();
    for (at, _) in sql.match_indices(&quoted) {
        let rest = &sql[at + quoted.len()..];
        let alias = rest.strip_prefix(" AS ").map(|rest| rest.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').next().unwrap_or(""));
        match alias {
            Some(alias) if !alias.is_empty() => found.insert(alias.to_string()),
            _ => found.insert(table.to_string()),
        };
    }
    found
}

/// The faults of the index use of `plan`: each alias of `books_lines` and of `books_members` in `sql` must have a
/// `SEARCH` line and no `SCAN` line.
fn index_faults(sql: &str, plan: &[String]) -> Vec<String> {
    let mut faults = Vec::new();
    for table in ["books_lines", "books_members"] {
        for alias in aliases(sql, table) {
            if !plan.iter().any(|line| table_of(line, "SEARCH") == Some(alias.as_str())) {
                faults.push(format!("no SEARCH of {table} ({alias})"));
            }
            if plan.iter().any(|line| table_of(line, "SCAN") == Some(alias.as_str())) {
                faults.push(format!("a SCAN of {table} ({alias})"));
            }
        }
    }
    faults
}

/// The regressions of `after` against `before`: a `SCAN` of a table that `before` searched with an index and did not scan,
/// more `AUTOMATIC` indexes, and more temp b-trees for an `ORDER BY` or a `GROUP BY`. A table that `before` already scanned
/// is not judged.
fn regressions(before: &[String], after: &[String]) -> Vec<String> {
    let searched: BTreeSet<&str> = before.iter().filter_map(|line| table_of(line, "SEARCH")).collect();
    let scanned: BTreeSet<&str> = before.iter().filter_map(|line| table_of(line, "SCAN")).collect();
    let mut found: Vec<String> = after
        .iter()
        .filter(|line| table_of(line, "SCAN").is_some_and(|table| searched.contains(table) && !scanned.contains(table)))
        .map(|line| format!("new scan: {line}"))
        .collect();
    let count = |plan: &[String], needle: &str| plan.iter().filter(|line| line.contains(needle)).count();
    for needle in ["AUTOMATIC", "USE TEMP B-TREE"] {
        if count(after, needle) > count(before, needle) {
            found.push(format!("a new {needle}"));
        }
    }
    found
}

/// The rows of `sqlite_stat1` (table, index, stat); none when the table does not exist.
fn stat_rows(db: &Database) -> BTreeSet<(String, Option<String>, String)> {
    if !has_stat_table(db) {
        return BTreeSet::new();
    }
    db.read_for_tests(|conn| {
        let mut statement = conn.prepare("SELECT tbl, idx, stat FROM sqlite_stat1")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        rows.collect()
    })
    .unwrap()
}

fn stat_tables(db: &Database) -> BTreeSet<String> {
    stat_rows(db).into_iter().map(|(table, _, _)| table).collect()
}

fn has_stat_table(db: &Database) -> bool {
    db.read_for_tests(|conn| {
        conn.query_row("SELECT count(*) FROM sqlite_schema WHERE name = 'sqlite_stat1'", [], |row| row.get::<_, i64>(0))
    })
    .unwrap()
        == 1
}

fn row_of(cells: &[(&str, Value)]) -> Row {
    cells.iter().map(|(field, value)| ((*field).to_string(), value.clone())).collect()
}

/// A line of `c00`, written through the write path, so that it has a sequence number for the deltas.
fn line(id: &str) -> Op {
    let text = |value: &str| Value::Text(value.into());
    let row = row_of(&[
        ("id", text(id)),
        ("company", text("c00")),
        ("entry", text("c00e0000000")),
        ("account", text("c00a001")),
        ("date", text("2023-05-01")),
        ("amount", Value::Int(10)),
        ("memo", Value::Null),
        ("note", Value::Null),
    ]);
    Op::Insert { collection: name("lines"), row }
}

/// The notice of the written members: its audience is the role of the reader.
fn notice_id() -> String {
    test_id("notice1")
}

/// The notice that the written members point to, written through the write path.
fn notice() -> Op {
    let row = row_of(&[("id", Value::Text(notice_id())), ("audience", Value::Text("member".into())), ("body", Value::Null)]);
    Op::Insert { collection: name("notices"), row }
}

/// A member row of the reader `u000` in `c00`, written through the write path.
fn member(id: &str) -> Op {
    let text = |value: &str| Value::Text(value.into());
    let row = row_of(&[
        ("id", text(id)),
        ("company", text("c00")),
        ("user", text("u000")),
        ("role", text("member")),
        ("notice", Value::Text(notice_id())),
    ]);
    Op::Insert { collection: name("members"), row }
}

#[test]
fn sync_and_rule_shapes_keep_their_index_plans_with_statistics() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_ledger(dir.path(), true);
    fill(&db);
    let since = db.seq().unwrap();
    let mut ops: Vec<Op> = written().iter().map(|id| line(id)).collect();
    ops.push(notice());
    ops.extend(member_ids().into_iter().map(|id| member(id.as_str())));
    db.write_as(&Authority::Full, ops).unwrap();
    // not an admin: the rule of `lines` is the `exists` on `members`
    let reader = ferrobase_data::test_user("u000".to_string(), "member");
    let ctx = Ctx { db: &db, user: &reader, since };
    let mut before: BTreeMap<&str, Vec<(String, Vec<String>)>> = BTreeMap::new();
    let mut faults = Vec::new();
    for (shape, run) in shapes() {
        let plans: Vec<(String, Vec<String>)> = statements_of(&ctx, run)
            .into_iter()
            .map(|sql| {
                let lines = plan(&db, &sql);
                (sql, lines)
            })
            .collect();
        assert!(
            plans.iter().any(|(sql, _)| sql.contains("\"books_lines\"") || sql.contains("\"books_members\"")),
            "{shape}: no statement reads lines or members: {plans:#?}"
        );
        assert!(
            !shape.ends_with("expanded") || plans.iter().any(|(sql, _)| sql.contains("\"books_notices\"")),
            "{shape}: the node read of `notice` did not run: {plans:#?}"
        );
        for (sql, lines) in &plans {
            for fault in index_faults(sql, lines) {
                faults.push(format!("no statistics, {shape}: {fault}\n  statement: {sql}\n  plan: {lines:?}"));
            }
        }
        before.insert(shape, plans);
    }
    assert!(faults.is_empty(), "plans without an index search:\n{}", faults.join("\n"));
    assert!(!has_stat_table(&db), "a new database has no statistics");

    let seq = db.seq().unwrap();
    let wake = db.commit_wake();
    let (log, report) = ferrobase_testlog::capture(|| db.optimize_now());
    let report = report.unwrap();

    let tables = stat_tables(&db);
    assert!(tables.contains("books_lines") && tables.contains("books_members"), "the statistics of the ledger: {tables:?}");
    assert_eq!(report.stat_rows_before, 0);
    assert!(report.stat_rows_after > 0, "{report:?}");
    assert!(report.tables_analyzed >= 2, "{report:?}");
    // outside change capture: no commit, no sync event
    assert_eq!(db.seq().unwrap(), seq, "the optimize moved the sequence number");
    assert!(!wake.has_changed().unwrap(), "the optimize woke the commit watch");
    let events = log.events_named("sql_optimize");
    assert_eq!(events.len(), 1, "{:#?}", log.events);
    let event = events[0];
    assert_eq!(event.level, tracing::Level::INFO);
    assert_eq!(event.field("event"), Some("sql_optimize"));
    assert_eq!(event.field("reason"), Some("now"), "a call of `optimize_now` can come at any time, not only at the start");
    assert!(event.field("duration_ms").is_some(), "{event:?}");
    assert_eq!(event.field("tables_analyzed"), Some(report.tables_analyzed.to_string().as_str()));
    assert_eq!(event.field("stat_rows_before"), Some("0"));
    assert_eq!(event.field("stat_rows_after"), Some(report.stat_rows_after.to_string().as_str()));

    let mut found = Vec::new();
    for (shape, plans) in &before {
        for (sql, plan_before) in plans {
            let plan_after = plan(&db, sql);
            let faults = index_faults(sql, &plan_after).into_iter().chain(regressions(plan_before, &plan_after));
            for fault in faults {
                found.push(format!("{shape}: {fault}\n  statement: {sql}\n  before: {plan_before:?}\n  after: {plan_after:?}"));
            }
        }
    }
    assert!(found.is_empty(), "plans that lost an index with statistics:\n{}", found.join("\n"));
}

fn level(short: &str) -> Op {
    let row = row_of(&[("id", Value::Text(test_id(short))), ("n", Value::Int(1)), ("user", Value::Null)]);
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

/// The ledger, empty, with a test clock.
fn open_clocked(dir: &std::path::Path, clock: &TestClock) -> Database {
    let options = Options { clock: Arc::new(clock.clone()), ..Options::default() };
    let db = Database::open(&dir.join("data"), ledger(true), options).unwrap();
    let ddl = support::ddl(&ledger(true));
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

#[test]
fn optimize_when_due_runs_daily() {
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(1_700_000_000_000);
    let db = open_clocked(dir.path(), &clock);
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
        .position(|sql| sql.trim().trim_end_matches(';').starts_with("PRAGMA optimize = 0x10002"))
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

/// Inserts `count` rows of `members` from `first` on the writer, with no sequence number (a fill of a test).
fn add_members(db: &Database, first: usize, count: usize) {
    db.with_writer(move |conn| {
        let tx = conn.transaction().unwrap();
        for n in first..first + count {
            tx.prepare_cached(r#"INSERT INTO "books_members" ("id", "company", "user", "role") VALUES (?1, ?2, ?3, 'member')"#)
                .unwrap()
                .execute([format!("m{n:07}"), format!("c{:02}", n % 20), format!("u{n:06}")])
                .unwrap();
        }
        tx.commit().unwrap();
    })
    .unwrap();
}

fn members_stat(db: &Database) -> BTreeSet<(String, Option<String>, String)> {
    stat_rows(db).into_iter().filter(|(table, _, _)| table == "books_members").collect()
}

/// The daily run re-analyzes a table that grew, also one that the writer never planned a read of: the default mask of
/// `PRAGMA optimize` re-analyzes only a table that this connection's planner marked.
#[test]
fn the_daily_run_analyzes_a_table_that_grew() {
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(1_700_000_000_000);
    let db = open_clocked(dir.path(), &clock);
    add_members(&db, 0, 100);
    db.optimize_now().unwrap();
    let first = members_stat(&db);
    assert!(!first.is_empty(), "the first run analyzed members: {:?}", stat_rows(&db));

    add_members(&db, 100, 3_000);
    clock.advance(OPTIMIZE_INTERVAL);
    assert_eq!(write_once(&db, "g1").0, 1, "one run when the interval has passed");
    let second = members_stat(&db);
    assert_ne!(first, second, "the run after the growth analyzed members again");
}

/// A collection with two indexes, one for each field: the planner chooses by the statistics.
fn pairs_schema() -> Schema {
    let json = r#"{
        "formatVersion": 7,
        "collections": {
            "pairs": {
                "fields": { "a": { "type": "text", "required": false }, "b": { "type": "text", "required": false } },
                "indexes": [{ "fields": ["a"], "unique": false }, { "fields": ["b"], "unique": false }],
                "rules": {}
            }
        }
    }"#;
    Schema::from_compiled(&PackageName::parse("t").unwrap(), json).unwrap()
}

fn add_pairs(db: &Database, rows: Vec<(String, String, String)>) {
    db.with_writer(move |conn| {
        let tx = conn.transaction().unwrap();
        for (id, a, b) in &rows {
            tx.prepare_cached(r#"INSERT INTO "t_pairs" ("id", "a", "b") VALUES (?1, ?2, ?3)"#).unwrap().execute([id, a, b]).unwrap();
        }
        tx.commit().unwrap();
    })
    .unwrap();
}

/// The index of the plan of a read with one value for each field.
fn chosen_index(db: &Database) -> String {
    let sql = r#"SELECT "id" FROM "t_pairs" WHERE "a" = ?1 AND "b" = ?2"#;
    let lines: Vec<String> = db
        .read_for_tests(|conn| {
            let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
            let values = [SqlValue::Text("k".into()), SqlValue::Text("b5".into())];
            let rows = statement.query_map(rusqlite::params_from_iter(values.iter()), |row| row.get::<_, String>(3))?;
            rows.collect()
        })
        .unwrap();
    lines.into_iter().find(|line| line.starts_with("SEARCH")).unwrap_or_default()
}

/// A reader of the pool loads the statistics when it reads the schema, and a later `ANALYZE` does not change the schema:
/// after a run that analyzed a table, a pooled reader is closed and the next read takes a new one, which plans with the
/// new statistics.
#[test]
fn a_reader_with_older_statistics_is_not_reused() {
    let dir = ferrobase_testlog::private_tempdir();
    let schema = pairs_schema();
    // one reader at the open, one kept: the pool holds the one reader that read the first statistics
    let options = Options { readers: ferrobase_data::Readers { open: 1, max_idle: 1 }, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema.clone(), options).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    // `a` is unique, `b` is one value
    add_pairs(&db, (0..200).map(|n| (format!("p{n:06}"), format!("a{n}"), "x".to_string())).collect());
    db.optimize_now().unwrap();
    // two reads: the reader of the open is of the generation before the first statistics, so at most the second read
    // uses a reader that loaded them and stays in the pool
    for _ in 0..2 {
        let index = chosen_index(&db);
        assert!(index.contains("(a=?)"), "{index}");
    }
    let opened = db.readers_opened_for_tests();

    // now `b` is the selective field
    add_pairs(&db, (0..10_000).map(|n| (format!("q{n:06}"), "k".to_string(), format!("b{n}"))).collect());
    let report = db.optimize_now().unwrap();
    let index = chosen_index(&db);
    assert!(index.contains("(b=?)"), "the read planned with older statistics: {index}");
    assert!(db.readers_opened_for_tests() > opened, "the read used a reader of the pool");
    assert!(report.tables_analyzed >= 1, "{report:?}");

    // a reader in use keeps its snapshot through an optimize, and is closed when it comes back
    assert_eq!(db.idle_readers_for_tests(), 1);
    db.read_for_tests(|_| {
        // 10,200 rows grow about 30 times: SQLite's 10x rule reads a rough size estimate, and a growth just past 10
        // times did not analyze `t_pairs` again
        add_pairs(&db, (0..300_000).map(|n| (format!("r{n:06}"), format!("c{n}"), format!("d{n}"))).collect());
        let report = db.optimize_now().unwrap();
        assert!(report.tables_analyzed >= 1, "{report:?}");
        Ok(())
    })
    .unwrap();
    assert_eq!(db.idle_readers_for_tests(), 0, "a reader of the generation before the optimize went back to the pool");
}

/// One collection with one index on `parent`: after a large import, a read by `parent` must use it.
fn children_schema() -> Schema {
    let json = r#"{
        "formatVersion": 7,
        "collections": {
            "items": {
                "fields": { "parent": { "type": "text", "required": false } },
                "indexes": [{ "fields": ["parent"], "unique": false }],
                "rules": {}
            }
        }
    }"#;
    Schema::from_compiled(&PackageName::parse("t").unwrap(), json).unwrap()
}

fn open_children(dir: &std::path::Path, clock: &TestClock) -> Database {
    let options = Options { clock: Arc::new(clock.clone()), ..Options::default() };
    let db = Database::open(&dir.join("data"), children_schema(), options).unwrap();
    let ddl = support::ddl(&children_schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn child(n: usize, parent: &str) -> Op {
    let row = row_of(&[("id", Value::Text(test_id(&format!("c{n:06}")))), ("parent", Value::Text(parent.into()))]);
    Op::Insert { collection: ferrobase_data::CollectionName::parse("t/items").unwrap(), row }
}

/// Writes `ops` through the write path, in batches of 500.
fn write_children(db: &Database, ops: Vec<Op>) {
    for chunk in ops.chunks(500) {
        db.write_as(&Authority::Full, chunk.to_vec()).unwrap();
    }
}

/// The plan of a read of one `parent`, on a reader of the pool.
fn parent_plan(db: &Database) -> Vec<String> {
    db.read_for_tests(|conn| {
        let mut statement = conn.prepare(r#"EXPLAIN QUERY PLAN SELECT "id" FROM "t_items" WHERE "parent" = ?1"#)?;
        let rows = statement.query_map(["p0007"], |row| row.get::<_, String>(3))?;
        rows.collect()
    })
    .unwrap()
}

/// The same run through system writes, the path of mail delivery and of the imports and seeds of Rust packages.
#[test]
fn a_large_system_import_into_a_young_table_gets_new_statistics() {
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(1_700_000_000_000);
    let db = open_children(dir.path(), &clock);
    write_children(&db, (0..2).map(|n| child(n, "p0000")).collect());
    db.optimize_now().unwrap();
    let rows: Vec<Op> = (2..10_002).map(|n| child(n, &format!("p{:04}", n % 1000))).collect();
    for chunk in rows.chunks(500) {
        db.system_write(chunk.to_vec(), |_| Ok(())).unwrap();
    }

    let plan = parent_plan(&db);
    assert!(
        plan.iter().any(|line| line.starts_with("SEARCH t_items USING") && line.contains("INDEX") && line.contains("(parent=?)"))
            && !plan.iter().any(|line| line.starts_with("SCAN t_items")),
        "the read by parent planned with the statistics of the young table: {plan:?}"
    );
}

/// TinyCld's run: the statistics come from a table of two rows, then an import of many rows follows on the same day.
#[test]
fn a_large_import_into_a_young_table_gets_new_statistics() {
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(1_700_000_000_000);
    let db = open_children(dir.path(), &clock);
    write_children(&db, (0..2).map(|n| child(n, "p0000")).collect());
    db.optimize_now().unwrap();
    write_children(&db, vec![child(2, "p0000")]);
    write_children(&db, (3..10_003).map(|n| child(n, &format!("p{:04}", n % 1000))).collect());

    let plan = parent_plan(&db);
    assert!(
        plan.iter().any(|line| line.starts_with("SEARCH t_items USING") && line.contains("INDEX") && line.contains("(parent=?)"))
            && !plan.iter().any(|line| line.starts_with("SCAN t_items")),
        "the read by parent planned with the statistics of the young table: {plan:?}"
    );
}

/// The check of the statistics costs reads, so it runs only after 1,000 changed rows.
#[test]
fn a_small_write_runs_no_optimize() {
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(1_700_000_000_000);
    let db = open_children(dir.path(), &clock);
    db.optimize_now().unwrap();
    db.with_writer(|conn| conn.trace_v2(rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT, Some(record_writer))).unwrap();
    writer_statements(&db);

    let rows: Vec<Op> = (0..999).map(|n| child(n, "p0000")).collect();
    for chunk in rows.chunks(333) {
        db.write_as(&Authority::Full, chunk.to_vec()).unwrap();
    }
    let statements = writer_statements(&db);
    assert!(!statements.iter().any(|sql| sql.trim_start().starts_with("PRAGMA optimize")), "a check before 1,000 rows: {statements:#?}");

    write_children(&db, vec![child(999, "p0000")]);
    let statements = writer_statements(&db);
    let insert = statements.iter().position(|sql| sql.starts_with("INSERT") && sql.contains("\"t_items\""));
    let check = statements.iter().position(|sql| sql.trim_start().starts_with("PRAGMA optimize = 0x10003"));
    assert!(
        matches!((insert, check), (Some(insert), Some(check)) if insert < check),
        "no check after the commit of the 1,000th row: {statements:#?}"
    );
}

/// SQLite writes no statistics for an empty table, so each debug pass lists it again. A growth check that changed no
/// statistics must not flush the pooled readers, logs at `debug` only, and counts no analyzed table.
#[test]
fn a_growth_check_with_no_new_statistics_is_quiet() {
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(1_700_000_000_000);
    let db = open_children(dir.path(), &clock);
    db.optimize_now().unwrap();
    let growth = |from: usize| {
        let (log, ()) = ferrobase_testlog::capture(|| write_children(&db, (from..from + 1_000).map(|n| child(n, "p0000")).collect()));
        let events = log.events_named("sql_optimize");
        assert_eq!(events.len(), 1, "{:#?}", log.events);
        assert_eq!(events[0].field("reason"), Some("growth"));
        (events[0].level, events[0].field("tables_analyzed").map(str::to_string))
    };
    let (level, analyzed) = growth(0);
    assert_eq!(level, tracing::Level::INFO, "the table got its first statistics");
    assert_eq!(analyzed.as_deref(), Some("1"), "only `t_items` got statistics");
    // the reader of the pool after this read is of the newest statistics
    parent_plan(&db);
    let opened = db.readers_opened_for_tests();

    let (level, analyzed) = growth(1_000);
    assert_eq!(level, tracing::Level::DEBUG, "the table did not grow 10 times");
    assert_eq!(analyzed.as_deref(), Some("0"), "the empty table that each pass lists is not counted");
    parent_plan(&db);
    assert_eq!(db.readers_opened_for_tests(), opened, "the check closed the pooled reader");
}
