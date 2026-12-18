//! A measurement for fact N2 of the part 1d spec (section 4.2): the time of the snapshot of a search when the
//! word is in 10 % and in 50 % of 1 000 000 rows, and the costs of fact F11 (a fill of the index). The test
//! prints numbers and asserts no time. Run it by name in a release build:
//!
//! `cargo test --release -p ferrobase-data --test fts_measure -- --ignored --nocapture`
//!
//! The data: each row has a body of 100 words, drawn with a uniform distribution from 20 000 made-up words by
//! a linear congruential generator with a fixed seed, and a title of 5 such words. Each 10th row also has the
//! word `tenth`, each 2nd row the word `half` (so each `tenth` row is a `half` row), and each 10 000th row the
//! word `rare`. `owner` is `u1` for each 3rd row, which the read rule of the snapshot asks for; `team` is `t1`
//! for each 100th row (all of them `tenth` rows). `rank` (with an index) and `plain` (with no index) are
//! pseudo-random in 0 to 999 999. Real text has a Zipf distribution of words and rows of many lengths; this
//! data does not.
//!
//! The second test, `n2_query_forms_that_can_stop_early`, measures other forms of the match (a walk of the
//! order's index, a join, an order by the index's own rowid) and two estimates of a word's row count. Its cost
//! measure is the count of the progress handler, which a step budget in the product would use.
//!
//! A snapshot is the two statements of a window (`Database::query_ordered`, `database.rs`): the end value,
//! then the rows up to the end value. The match is the `IN` form of spec section 8.4. The window range is
//! measured in two forms: `product`, the text that `window_range(..).to_sql(..)` gives today (with the kind
//! guard of `expr.rs`), and `plain`, a bare comparison (`r."rank" <= ?`), which is the form of the plan's
//! brief.
use std::time::{Duration, Instant};

use ferrobase_data::search::{Analyzer, SearchIndex, engine};
use ferrobase_data::{Direction, Nulls, OrderTerm, Scalar, window_range};
use rusqlite::{Connection, StatementStatus, ToSql, params, types::Value};

#[path = "support/fts_fixture.rs"]
mod fts_fixture;

use fts_fixture::{TOKENIZE_WORDS, index_sql};

const ROWS: u64 = 1_000_000;
const BATCH: u64 = 10_000;
const VOCABULARY: u64 = 20_000;
const BODY_WORDS: usize = 100;
const TITLE_WORDS: usize = 5;
const LIMIT: i64 = 50;
/// `MAX_SNAPSHOT_ROWS` + 1, as `limited_rows` reads.
const ROW_LIMIT: i64 = 10_001;
const RUNS: usize = 5;

const TABLE: &str = r#"
    CREATE TABLE "t" ("id" TEXT NOT NULL UNIQUE, "title" TEXT, "body" TEXT, "owner" TEXT NOT NULL, "team" TEXT NOT NULL,
        "rank" INTEGER NOT NULL, "plain" INTEGER NOT NULL, "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0,
        "_doc" INTEGER PRIMARY KEY) STRICT;
    CREATE INDEX "ix_t:rank" ON "t" ("rank");
"#;

const RULE: &str = r#"(r."owner" = ?)"#;
const MATCH: &str = r#"r."_doc" IN (SELECT rowid FROM "_t:fts" WHERE "_t:fts" MATCH ?)"#;
const EXISTS: &str = r#"EXISTS (SELECT 1 FROM "_t:fts" WHERE "_t:fts" MATCH ? AND rowid = r."_doc")"#;

/// A linear congruential generator (the constants of Knuth's MMIX), so that each run makes the same rows.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % below
    }
}

/// The made-up word of `index`: `x` and letters, so no word is `tenth` or `half`.
fn word(mut index: u64) -> String {
    let mut text = String::from("x");
    loop {
        text.push(char::from(b'a' + u8::try_from(index % 26).expect("a letter")));
        index /= 26;
        if index == 0 {
            return text;
        }
    }
}

fn int(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).expect("query")
}

/// The load of the machine (`/proc/loadavg`: the load of 1, 5 and 15 minutes, running/all tasks), or
/// `n/a` where there is no such file.
fn load() -> String {
    std::fs::read_to_string("/proc/loadavg").map_or_else(|_| "n/a".to_string(), |text| text.trim().to_string())
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Makes the table and fills it, then makes the index objects and fills the index. Prints the costs of F11.
fn build(conn: &Connection) {
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA recursive_triggers = ON").expect("pragmas");
    conn.execute_batch(TABLE).expect("table");
    let words: Vec<String> = (0..VOCABULARY).map(word).collect();
    let mut random = Lcg(20_261_207);
    let started = Instant::now();
    let mut statement = conn
        .prepare(r#"INSERT INTO "t"("id", "title", "body", "owner", "team", "rank", "plain") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"#)
        .expect("prepare");
    for first in (0..ROWS).step_by(usize::try_from(BATCH).expect("a batch size")) {
        conn.execute_batch("BEGIN").expect("begin");
        for row in first..first + BATCH {
            let pick = |random: &mut Lcg, count: usize| {
                (0..count).map(|_| words[usize::try_from(random.next(VOCABULARY)).expect("an index")].as_str()).collect::<Vec<_>>()
            };
            let title = pick(&mut random, TITLE_WORDS).join(" ");
            let mut body = pick(&mut random, BODY_WORDS);
            if row % 10 == 0 {
                body.push("tenth");
            }
            if row % 2 == 0 {
                body.push("half");
            }
            if row % 10_000 == 10 {
                body.push("rare");
            }
            let owner = if row % 3 == 0 { "u1" } else { "u2" };
            let team = if row % 100 == 10 { "t1" } else { "t2" };
            let rank = i64::try_from(random.next(1_000_000)).expect("a rank");
            let plain = i64::try_from(random.next(1_000_000)).expect("a value");
            statement.execute(params![format!("{row:026}"), title, body.join(" "), owner, team, rank, plain]).expect("insert");
        }
        conn.execute_batch("COMMIT").expect("commit");
    }
    let inserts = started.elapsed();
    let pages_before = int(conn, "PRAGMA page_count");

    let started = Instant::now();
    conn.execute_batch("BEGIN").expect("begin");
    conn.execute_batch(&index_sql(TOKENIZE_WORDS, Some("2 3"))).expect("index");
    conn.execute(r#"INSERT INTO "_t:fts"("_t:fts") VALUES ('rebuild')"#, []).expect("fill");
    conn.execute_batch("COMMIT").expect("commit");
    let fill = started.elapsed();
    let pages_after = int(conn, "PRAGMA page_count");

    let started = Instant::now();
    conn.execute(r#"INSERT INTO "_t:fts"("_t:fts", rank) VALUES ('integrity-check', 1)"#, []).expect("integrity-check");
    let check = started.elapsed();
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).expect("checkpoint");
    let page_size = int(conn, "PRAGMA page_size");
    println!(
        "F11: {ROWS} rows: inserts {:.0} ms; fill (make the objects and 'rebuild', one transaction) {:.0} ms; integrity-check {:.0} ms",
        ms(inserts),
        ms(fill),
        ms(check)
    );
    println!("F11: page_count before the fill {pages_before}, after {pages_after} (page size {page_size} bytes)");
}

/// The order of a case: a label, the field and direction of the first term, and the term's SQL as
/// `Collection::order_terms` writes it.
struct Order {
    name: &'static str,
    field: &'static str,
    direction: Direction,
    term: &'static str,
}

const ORDERS: [Order; 3] = [
    Order { name: "rank asc (index)", field: "rank", direction: Direction::Asc, term: r#"r."rank" ASC NULLS LAST"# },
    Order { name: "plain asc (no index)", field: "plain", direction: Direction::Asc, term: r#"r."plain" ASC NULLS LAST"# },
    Order { name: "id desc", field: "id", direction: Direction::Desc, term: r#"r."id" COLLATE BINARY DESC NULLS LAST"# },
];

#[derive(Clone, Copy, PartialEq)]
enum Range {
    Product,
    Plain,
}

/// The SQL of the window range and its values, for the end value `end`.
fn range(order: &Order, form: Range, end: &Value) -> (String, Vec<Value>) {
    let scalar = match end {
        Value::Integer(int) => Scalar::Int(*int),
        Value::Text(text) => Scalar::Text(text.clone()),
        other => panic!("an end value of another type: {other:?}"),
    };
    match form {
        Range::Product => {
            let term = OrderTerm { field: order.field.to_string(), direction: order.direction, nulls: Nulls::Last };
            let user = ferrobase_data::test_user("u1", "member");
            let (text, values) = window_range(&term, &scalar).to_sql(&user);
            let values = values
                .into_iter()
                .map(|value| match value {
                    Scalar::Int(int) => Value::Integer(int),
                    Scalar::Real(real) => Value::Real(real),
                    Scalar::Text(text) => Value::Text(text),
                    other => panic!("a range value of another type: {other:?}"),
                })
                .collect();
            (text, values)
        }
        Range::Plain => {
            let (collate, operator) = match order.direction {
                Direction::Asc => ("", "<="),
                Direction::Desc => (" COLLATE BINARY", ">="),
            };
            (format!(r#"r."{}"{collate} {operator} ?"#, order.field), vec![end.clone()])
        }
    }
}

fn plan(conn: &Connection, sql: &str, values: &[&dyn ToSql]) -> Vec<String> {
    let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).expect("prepare");
    statement.query_map(values, |r| r.get::<_, String>(3)).expect("query").collect::<Result<_, _>>().expect("rows")
}

/// The counters of a statement after it ran: virtual-machine steps, steps of a full scan, sorts.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Counters {
    vm: i32,
    fullscan: i32,
    sort: i32,
}

fn counters(statement: &rusqlite::Statement<'_>) -> Counters {
    Counters {
        vm: statement.get_status(StatementStatus::VmStep),
        fullscan: statement.get_status(StatementStatus::FullscanStep),
        sort: statement.get_status(StatementStatus::Sort),
    }
}

/// One run of the two statements of a snapshot: the end value, the rows, and the counters of each statement.
struct Run {
    end: Value,
    rows: usize,
    first: Counters,
    second: Counters,
    elapsed: Duration,
}

// Allowed text built from a variable in this file: the statements join the generated search conditions and the
// orders that the planner measurement compares; the statement shape is what the test measures.
fn end_value_sql(order: &Order) -> String {
    format!(r#"SELECT r."{}" FROM "t" AS r WHERE ({RULE} AND (1)) AND {MATCH} ORDER BY {} LIMIT 1 OFFSET ?"#, order.field, order.term)
}

fn rows_sql(order: &Order, range: &str) -> String {
    format!(
        r#"SELECT r."id", r."title", r."body", r."_version" FROM "t" AS r WHERE ({RULE} AND ({range})) AND {MATCH} ORDER BY {}, r."id" COLLATE BINARY ASC LIMIT ?"#,
        order.term
    )
}

fn snapshot(conn: &Connection, text: &str, order: &Order, form: Range) -> Run {
    let started = Instant::now();
    let sql = end_value_sql(order);
    let mut statement = conn.prepare(&sql).expect("prepare");
    let end: Value = statement
        .query_row(params!["u1", text, LIMIT - 1], |r| r.get(0))
        .expect("an end value: a statement that reads nothing is not a measurement");
    let first = counters(&statement);
    let (range_sql, range_values) = range(order, form, &end);
    let sql = rows_sql(order, &range_sql);
    let mut values: Vec<Value> = vec![Value::Text("u1".into())];
    values.extend(range_values);
    values.push(Value::Text(text.into()));
    values.push(Value::Integer(ROW_LIMIT));
    let mut statement = conn.prepare(&sql).expect("prepare");
    let rows = statement
        .query_map(rusqlite::params_from_iter(values.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, i64>(3)?))
        })
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows");
    let second = counters(&statement);
    Run { end, rows: rows.len(), first, second, elapsed: started.elapsed() }
}

fn plans(conn: &Connection, text: &str, order: &Order, form: Range, end: &Value) -> (Vec<String>, Vec<String>) {
    let first = plan(conn, &end_value_sql(order), &[&"u1", &text, &(LIMIT - 1)]);
    let (range_sql, range_values) = range(order, form, end);
    let mut values: Vec<&dyn ToSql> = vec![&"u1"];
    values.extend(range_values.iter().map(|value| value as &dyn ToSql));
    values.push(&text);
    values.push(&ROW_LIMIT);
    (first, plan(conn, &rows_sql(order, &range_sql), &values))
}

fn median(times: &mut [Duration]) -> (f64, f64, f64) {
    times.sort();
    (ms(times[times.len() / 2]), ms(times[0]), ms(times[times.len() - 1]))
}

/// The database of `build` in a temporary directory, with the extra objects that `writer_extra` makes, and a
/// reader as `open_reader` makes it: default page cache (2 MB), no mmap.
fn measured_database(writer_extra: &str) -> (tempfile::TempDir, Connection) {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let path = dir.path().join("data.db");
    println!("database: {}", path.display());
    println!("SQLite {}", rusqlite::version());
    {
        let writer = ferrobase_data::connection::open(&path).expect("open the writer");
        build(&writer);
        writer.execute_batch(writer_extra).expect("extra objects");
    }
    let reader = ferrobase_data::connection::open(&path).expect("open a reader");
    reader.execute_batch("PRAGMA query_only = ON; PRAGMA foreign_keys = ON").expect("pragmas");
    println!("file size: {} bytes", std::fs::metadata(&path).expect("metadata").len());
    (dir, reader)
}

#[test]
#[ignore = "a measurement: run it by name in a release build"]
fn n2_a_snapshot_of_a_search_on_one_million_rows() {
    let (_dir, reader) = measured_database("");

    for (text, share) in [(r#"("tenth")"#, "10 %"), (r#"("half")"#, "50 %")] {
        for order in &ORDERS {
            for form in [Range::Product, Range::Plain] {
                let form_name = if form == Range::Product { "product" } else { "plain" };
                println!("--- {share} ({text}), order {}, range {form_name}; load before: {}", order.name, load());
                let runs: Vec<Run> = (0..RUNS).map(|_| snapshot(&reader, text, order, form)).collect();
                let mut times: Vec<Duration> = runs.iter().map(|run| run.elapsed).collect();
                let all: Vec<String> = times.iter().map(|time| format!("{:.1}", ms(*time))).collect();
                let (middle, low, high) = median(&mut times);
                let run = &runs[0];
                assert!(run.rows > 0, "a statement that reads nothing is not a measurement");
                assert!(runs.iter().all(|other| other.rows == run.rows && other.first == run.first && other.second == run.second));
                println!("time of the pair: median {middle:.1} ms, low {low:.1} ms, high {high:.1} ms (runs: {})", all.join(", "));
                println!("end value {:?}; rows {}", run.end, run.rows);
                println!("end-value statement: {:?}", run.first);
                println!("rows statement: {:?}", run.second);
                let (first_plan, second_plan) = plans(&reader, text, order, form, &run.end);
                println!("plan of the end-value statement: {}", first_plan.join(" | "));
                println!("plan of the rows statement: {}", second_plan.join(" | "));
                println!("load after: {}", load());
            }
        }
    }

    // The id query of a commit: the `EXISTS` form for 3 ids. Rows 0, 30 and 60 are `u1` rows with both words.
    let ids: Vec<String> = [0_u64, 30, 60].iter().map(|row| format!("{row:026}")).collect();
    let sql = format!(
        r#"SELECT r."id", r."title", r."body", r."_version" FROM "t" AS r WHERE ({RULE} AND (1)) AND {EXISTS} AND r."id" IN (?, ?, ?)"#
    );
    for text in [r#"("tenth")"#, r#"("half")"#] {
        let mut times = Vec::new();
        let mut result = (0, Counters { vm: 0, fullscan: 0, sort: 0 });
        for _ in 0..RUNS {
            let started = Instant::now();
            let mut statement = reader.prepare(&sql).expect("prepare");
            let count = statement.query_map(params!["u1", text, ids[0], ids[1], ids[2]], |r| r.get::<_, String>(0)).expect("query").count();
            times.push(started.elapsed());
            result = (count, counters(&statement));
        }
        assert!(result.0 > 0, "a statement that reads nothing is not a measurement");
        let (middle, low, high) = median(&mut times);
        println!(
            "--- id query, {text}, 3 ids: median {middle:.3} ms, low {low:.3} ms, high {high:.3} ms; rows {}; {:?}",
            result.0, result.1
        );
        println!("plan: {}", plan(&reader, &sql, &[&"u1", &text, &ids[0], &ids[1], &ids[2]]).join(" | "));
    }
}

// ---- The forms that can stop early (the follow-up of N2) ----

/// How the match joins the base table.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Form {
    /// `r."_doc" IN (SELECT rowid ... MATCH ?)`: the form of spec section 8.4.
    In,
    /// `+r."_doc" IN (...)`: the `+` stops the list from driving the loop.
    PlusIn,
    /// `EXISTS (SELECT 1 ... MATCH ? AND rowid = r."_doc")` for each row.
    Exists,
    /// `"t" AS r INDEXED BY <the order's index> CROSS JOIN "_t:fts" AS f`: the base table drives.
    JoinIndexedBy,
    /// `"_t:fts" AS f CROSS JOIN "t" AS r`, ordered by `f.rowid`: the index drives, in its own order.
    FtsDriven,
}

/// The order of a case of the follow-up.
struct WalkOrder {
    name: &'static str,
    /// The first term's column, as the end value and the range read it.
    column: &'static str,
    /// The `ORDER BY` list of the rows statement.
    order_by: &'static str,
    /// The `ORDER BY` of the end-value statement: the first term alone.
    first_term: &'static str,
    /// The comparison of the window range.
    operator: &'static str,
    /// The condition of a window that starts in the middle (a cursor), a constant.
    cursor: &'static str,
    /// The index that `INDEXED BY` names, when the order has one.
    index: Option<&'static str>,
    forms: &'static [Form],
}

const WALK_ORDERS: [WalkOrder; 4] = [
    WalkOrder {
        name: "rank asc (index)",
        column: r#"r."rank""#,
        order_by: r#"r."rank" ASC NULLS LAST, r."id" COLLATE BINARY ASC"#,
        first_term: r#"r."rank" ASC NULLS LAST"#,
        operator: "<=",
        cursor: r#"r."rank" > 500000"#,
        index: Some("ix_t:rank"),
        forms: &[Form::In, Form::PlusIn, Form::Exists, Form::JoinIndexedBy],
    },
    WalkOrder {
        name: "id desc (unique index)",
        column: r#"r."id""#,
        order_by: r#"r."id" COLLATE BINARY DESC NULLS LAST, r."id" COLLATE BINARY ASC"#,
        first_term: r#"r."id" COLLATE BINARY DESC NULLS LAST"#,
        operator: ">=",
        cursor: r#"r."id" < '00000000000000000000500000'"#,
        index: Some("sqlite_autoindex_t_1"),
        forms: &[Form::In, Form::PlusIn, Form::Exists, Form::JoinIndexedBy],
    },
    WalkOrder {
        name: "plain asc (no index)",
        column: r#"r."plain""#,
        order_by: r#"r."plain" ASC NULLS LAST, r."id" COLLATE BINARY ASC"#,
        first_term: r#"r."plain" ASC NULLS LAST"#,
        operator: "<=",
        cursor: r#"r."plain" > 500000"#,
        index: None,
        forms: &[Form::In, Form::Exists],
    },
    WalkOrder {
        name: "_doc desc (the index's order)",
        column: r#"r."_doc""#,
        order_by: r#"r."_doc" DESC"#,
        first_term: r#"r."_doc" DESC"#,
        operator: ">=",
        cursor: r#"r."_doc" < 500000"#,
        index: None,
        forms: &[Form::In, Form::PlusIn, Form::FtsDriven],
    },
];

/// The read rules (and filter) of the follow-up: a text with the named values `:owner` and `:team`.
const WALK_RULES: [(&str, &str); 2] = [
    ("rule owner (33 %)", r#"(r."owner" = :owner)"#),
    ("rule team (1 %) and filter plain < 500000", r#"(r."team" = :team) AND (r."plain" < 500000)"#),
];

const WALK_WORDS: [(&str, &str); 3] = [(r#"("rare")"#, "0.01 %"), (r#"("tenth")"#, "10 %"), (r#"("half")"#, "50 %")];

/// The cap of one pair, in virtual-machine operations that the progress handler counts (also those of FTS5's own
/// statements). A pair that reaches it is stopped and reported as capped.
const CAP_OPS: u64 = 50_000_000;
/// The progress handler runs each this many operations.
const OPS_PER_CALL: u64 = 1_000;

/// One statement of a case: the text, for the end value (`end` true) or for the rows.
fn walk_sql(form: Form, order: &WalkOrder, rule: &str, middle: bool, end: bool, range: Option<&str>) -> String {
    let fts_driven = form == Form::FtsDriven;
    let rewrite = |text: &str| if fts_driven { text.replace(r#"r."_doc""#, "f.rowid") } else { text.to_string() };
    let mut conditions = vec![rule.to_string()];
    if middle {
        conditions.push(rewrite(order.cursor));
    }
    if let Some(range) = range {
        conditions.push(range.to_string());
    }
    let (select, order_by, limit) = if end {
        (rewrite(order.column), rewrite(order.first_term), "LIMIT 1 OFFSET :offset")
    } else {
        (r#"r."id", r."title", r."body", r."_version""#.to_string(), rewrite(order.order_by), "LIMIT :limit")
    };
    let conditions = conditions.join(" AND ");
    match form {
        Form::In | Form::PlusIn | Form::Exists => {
            let matched = match form {
                Form::In => r#"r."_doc" IN (SELECT rowid FROM "_t:fts" WHERE "_t:fts" MATCH :match)"#,
                Form::PlusIn => r#"+r."_doc" IN (SELECT rowid FROM "_t:fts" WHERE "_t:fts" MATCH :match)"#,
                _ => r#"EXISTS (SELECT 1 FROM "_t:fts" WHERE "_t:fts" MATCH :match AND rowid = r."_doc")"#,
            };
            format!(r#"SELECT {select} FROM "t" AS r WHERE {conditions} AND {matched} ORDER BY {order_by} {limit}"#)
        }
        Form::JoinIndexedBy => {
            let index = order.index.expect("an order with an index");
            format!(
                r#"SELECT {select} FROM "t" AS r INDEXED BY "{index}" CROSS JOIN "_t:fts" AS f
                   WHERE f."_t:fts" MATCH :match AND f.rowid = r."_doc" AND {conditions} ORDER BY {order_by} {limit}"#
            )
        }
        Form::FtsDriven => format!(
            r#"SELECT {select} FROM "_t:fts" AS f CROSS JOIN "t" AS r
               WHERE f."_t:fts" MATCH :match AND r."_doc" = f.rowid AND {conditions} ORDER BY {order_by} {limit}"#
        ),
    }
}

/// Binds each named value that the statement has.
fn bind_named(statement: &mut rusqlite::Statement<'_>, values: &[(&str, Value)]) {
    for (name, value) in values {
        if let Some(index) = statement.parameter_index(name).expect("a parameter name") {
            statement.raw_bind_parameter(index, value).expect("bind");
        }
    }
}

fn interrupted(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(failure, _) if failure.code == rusqlite::ErrorCode::OperationInterrupted)
}

/// One run of a case: the time, the rows, the end value, the steps of each statement, the operations that the
/// progress handler counted, and if the cap stopped it.
#[derive(Debug)]
struct Walk {
    elapsed: Duration,
    rows: usize,
    end: Option<Value>,
    vm: (i32, i32),
    ops: u64,
    capped: bool,
}

/// The rows statement for an end value (`Value::Null` for an open window), and its range values by name.
type RowsSql<'a> = &'a dyn Fn(&Value) -> (String, Vec<(String, Value)>);

/// The two statements of a window: the end-value statement, then the rows statement that `statements.1` gives
/// for the end value.
fn walk(
    conn: &Connection,
    ops: &std::sync::Arc<std::sync::atomic::AtomicU64>,
    statements: (&str, RowsSql<'_>),
    values: &[(&str, Value)],
) -> Walk {
    use std::sync::atomic::Ordering;
    ops.store(0, Ordering::SeqCst);
    let started = Instant::now();
    let mut statement = conn.prepare(statements.0).expect("prepare");
    bind_named(&mut statement, values);
    let mut rows = statement.raw_query();
    let end = match rows.next() {
        Ok(Some(row)) => Some(row.get::<_, Value>(0).expect("an end value")),
        Ok(None) => None,
        Err(error) if interrupted(&error) => {
            drop(rows);
            let vm = statement.get_status(StatementStatus::VmStep);
            return Walk { elapsed: started.elapsed(), rows: 0, end: None, vm: (vm, 0), ops: ops.load(Ordering::SeqCst), capped: true };
        }
        Err(error) => panic!("end value: {error}"),
    };
    drop(rows);
    let first = statement.get_status(StatementStatus::VmStep);
    let (sql, range_values) = match &end {
        Some(value) => statements.1(value),
        None => statements.1(&Value::Null),
    };
    let mut statement = conn.prepare(&sql).expect("prepare");
    bind_named(&mut statement, values);
    let named: Vec<(&str, Value)> = range_values.iter().map(|(name, value)| (name.as_str(), value.clone())).collect();
    bind_named(&mut statement, &named);
    let mut rows = statement.raw_query();
    let mut count = 0;
    let mut capped = false;
    loop {
        match rows.next() {
            Ok(Some(row)) => {
                let _: (String, Option<String>, Option<String>, i64) =
                    (row.get(0).expect("id"), row.get(1).expect("title"), row.get(2).expect("body"), row.get(3).expect("version"));
                count += 1;
            }
            Ok(None) => break,
            Err(error) if interrupted(&error) => {
                capped = true;
                break;
            }
            Err(error) => panic!("rows: {error}"),
        }
    }
    drop(rows);
    let second = statement.get_status(StatementStatus::VmStep);
    Walk { elapsed: started.elapsed(), rows: count, end, vm: (first, second), ops: ops.load(Ordering::SeqCst), capped }
}

/// The plan of a statement with named values.
fn named_plan(conn: &Connection, sql: &str, values: &[(&str, Value)]) -> String {
    let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).expect("prepare");
    bind_named(&mut statement, values);
    let details: Vec<String> = statement.raw_query().mapped(|r| r.get::<_, String>(3)).collect::<Result<_, _>>().expect("rows");
    details.join(" | ")
}

/// The product's window range (`window_range(..).to_sql(..)`, as in `range`) with its `?` marks named `:g1`, `:g2`, ...
fn guarded_rank_range(end: &Value) -> (String, Vec<(String, Value)>) {
    let (text, values) = range(&ORDERS[0], Range::Product, end);
    let mut named = String::new();
    let mut count = 0;
    for character in text.chars() {
        if character == '?' {
            count += 1;
            named.push_str(&format!(":g{count}"));
        } else {
            named.push(character);
        }
    }
    let values = values.into_iter().enumerate().map(|(i, value)| (format!(":g{}", i + 1), value)).collect();
    (named, values)
}

fn report(label: &str, runs: &[Walk]) {
    let mut times: Vec<Duration> = runs.iter().map(|run| run.elapsed).collect();
    let (middle, low, high) = median(&mut times);
    let run = &runs[0];
    println!(
        "B| {label} | median {middle:.1} | low {low:.1} | high {high:.1} | runs {} | rows {} | end {:?} | vm {} + {} | ops {} | capped {} | load {}",
        runs.len(),
        run.rows,
        run.end,
        run.vm.0,
        run.vm.1,
        run.ops,
        run.capped,
        load()
    );
}

#[test]
#[ignore = "a measurement: run it by name in a release build"]
fn n2_query_forms_that_can_stop_early() {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };
    let (_dir, reader) = measured_database(r#"CREATE VIRTUAL TABLE "vocab_t" USING fts5vocab('_t:fts', 'row');"#);
    let ops = Arc::new(AtomicU64::new(0));
    let counter = ops.clone();
    reader.progress_handler(
        i32::try_from(OPS_PER_CALL).expect("a count"),
        Some(move || counter.fetch_add(OPS_PER_CALL, Ordering::SeqCst) + OPS_PER_CALL >= CAP_OPS),
    );

    // The estimates: the row count of a term in `fts5vocab`, and a bounded first probe.
    for (text, share) in WALK_WORDS {
        let term = text.trim_matches(|c| c == '(' || c == ')' || c == '"');
        for (name, sql, value) in [
            ("fts5vocab doc count", r#"SELECT "doc" FROM "vocab_t" WHERE "term" = :term"#, Value::Text(term.into())),
            (
                "probe of at most 1000 rows",
                r#"SELECT count(*) FROM (SELECT 1 FROM "_t:fts" WHERE "_t:fts" MATCH :match LIMIT 1000)"#,
                Value::Text(text.into()),
            ),
        ] {
            let mut times = Vec::new();
            let mut answer = 0_i64;
            let mut vm = 0;
            for _ in 0..RUNS {
                ops.store(0, Ordering::SeqCst);
                let started = Instant::now();
                let mut statement = reader.prepare(sql).expect("prepare");
                bind_named(&mut statement, &[(":term", value.clone()), (":match", value.clone())]);
                answer = statement.raw_query().next().expect("a row").expect("a row").get(0).expect("a count");
                times.push(started.elapsed());
                vm = statement.get_status(StatementStatus::VmStep);
            }
            let (middle, low, high) = median(&mut times);
            println!(
                "E| {share} | {name} | answer {answer} | median {middle:.3} ms | low {low:.3} | high {high:.3} | vm {vm} | ops {} | plan {}",
                ops.load(Ordering::SeqCst),
                named_plan(&reader, sql, &[(":term", value.clone()), (":match", value.clone())])
            );
        }
    }

    for (rule_name, rule) in WALK_RULES {
        for (text, share) in WALK_WORDS {
            for order in &WALK_ORDERS {
                for middle in [false, true] {
                    for &form in order.forms {
                        let values = [
                            (":owner", Value::Text("u1".into())),
                            (":team", Value::Text("t1".into())),
                            (":match", Value::Text(text.into())),
                            (":offset", Value::Integer(LIMIT - 1)),
                            (":limit", Value::Integer(ROW_LIMIT)),
                        ];
                        let end_sql = walk_sql(form, order, rule, middle, true, None);
                        let rows_sql = |end: &Value| {
                            if matches!(end, Value::Null) {
                                return (walk_sql(form, order, rule, middle, false, None), Vec::new());
                            }
                            let column = if form == Form::FtsDriven { "f.rowid" } else { order.column };
                            let range = format!("{column} {} :end", order.operator);
                            (walk_sql(form, order, rule, middle, false, Some(&range)), vec![(":end".to_string(), end.clone())])
                        };
                        let mut runs = vec![walk(&reader, &ops, (&end_sql, &rows_sql), &values)];
                        if !runs[0].capped {
                            for _ in 1..RUNS {
                                runs.push(walk(&reader, &ops, (&end_sql, &rows_sql), &values));
                            }
                            assert!(runs.iter().all(|run| run.rows == runs[0].rows && run.vm == runs[0].vm), "{runs:?}");
                        }
                        let window = if middle { "middle" } else { "start" };
                        let label = format!("{rule_name} | {share} | {} | {window} | {form:?}", order.name);
                        report(&label, &runs);
                        if share == "50 %" {
                            let (rows_text, range_values) = rows_sql(&Value::Integer(0));
                            let mut all: Vec<(&str, Value)> = values.to_vec();
                            all.extend(range_values.iter().map(|(name, value)| (name.as_str(), value.clone())));
                            println!("P| {label} | end: {}", named_plan(&reader, &end_sql, &values));
                            println!("P| {label} | rows: {}", named_plan(&reader, &rows_text, &all));
                        }
                    }
                }
            }
        }
    }

    // The product's range (with the kind guard) in the rows statement of a form that walks the index.
    let order = &WALK_ORDERS[0];
    let (rule_name, rule) = WALK_RULES[0];
    for (text, share) in WALK_WORDS {
        let values = [
            (":owner", Value::Text("u1".into())),
            (":match", Value::Text(text.into())),
            (":offset", Value::Integer(LIMIT - 1)),
            (":limit", Value::Integer(ROW_LIMIT)),
        ];
        let end_sql = walk_sql(Form::PlusIn, order, rule, false, true, None);
        let rows_sql = |end: &Value| {
            if matches!(end, Value::Null) {
                return (walk_sql(Form::PlusIn, order, rule, false, false, None), Vec::new());
            }
            let (range, range_values) = guarded_rank_range(end);
            (walk_sql(Form::PlusIn, order, rule, false, false, Some(&format!("({range})"))), range_values)
        };
        let mut runs = vec![walk(&reader, &ops, (&end_sql, &rows_sql), &values)];
        if !runs[0].capped {
            for _ in 1..RUNS {
                runs.push(walk(&reader, &ops, (&end_sql, &rows_sql), &values));
            }
        }
        let label = format!("{rule_name} | {share} | {} | start | PlusIn with the product's range", order.name);
        report(&label, &runs);
        let (rows_text, range_values) = rows_sql(&Value::Integer(0));
        let mut all: Vec<(&str, Value)> = values.to_vec();
        all.extend(range_values.iter().map(|(name, value)| (name.as_str(), value.clone())));
        println!("P| {label} | rows: {}", named_plan(&reader, &rows_text, &all));
    }
}

const ZIPF_ROWS: u64 = 200_000;

/// The ranks 1 to `VOCABULARY` with the weight 1/k: the running sums, so that a uniform draw in 0..total finds the
/// word of rank k with a binary search.
fn zipf_sums() -> Vec<f64> {
    let mut total = 0.0;
    (1..=VOCABULARY)
        .map(|rank| {
            total += 1.0 / f64::from(u32::try_from(rank).expect("a rank"));
            total
        })
        .collect()
}

fn zipf_word<'w>(random: &mut Lcg, sums: &[f64], words: &'w [String]) -> &'w str {
    let total = sums.last().copied().unwrap_or(1.0);
    // 2^31 steps of the generator in 0..total.
    let draw = f64::from(u32::try_from(random.next(1 << 31)).expect("31 bits")) / f64::from(1u32 << 31) * total;
    let index = sums.partition_point(|sum| *sum <= draw).min(words.len() - 1);
    &words[index]
}

/// The bytes of the database file after a checkpoint: `page_count * page_size`.
fn bytes(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).expect("checkpoint");
    int(conn, "PRAGMA page_count") * int(conn, "PRAGMA page_size")
}

/// The size of an index on text whose words have a Zipf distribution (the word of rank k has the weight 1/k), as
/// real text has, for the README and spec section 7.3: 200 000 rows of a title of 5 words and a body of 100 words,
/// from 20 000 made-up words, the same rows for each analyzer. It prints the file size before the index objects exist
/// and after the fill, and the time of the fill, for `words` with and without the prefix index and for `trigram`.
#[test]
#[ignore = "a measurement: run it by name in a release build"]
fn the_size_of_an_index_on_text_with_common_words() {
    let words: Vec<String> = (0..VOCABULARY).map(word).collect();
    let sums = zipf_sums();
    println!("SQLite {}; load {}", rusqlite::version(), load());
    // The objects and the fill of the product (`engine().objects`), as a migration that adds `search` makes them.
    let cases = [
        ("words, prefix index", Analyzer::Words, true),
        ("words, no prefix index", Analyzer::Words, false),
        ("trigram", Analyzer::Trigram, false),
    ];
    for (name, analyzer, prefix_index) in cases {
        let objects = engine().objects("t", &SearchIndex { fields: vec!["title".to_owned(), "body".to_owned()], analyzer, prefix_index });
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let conn = ferrobase_data::connection::open(dir.path().join("zipf.db")).expect("open");
        conn.execute_batch(
            r#"PRAGMA journal_mode = WAL; PRAGMA recursive_triggers = ON;
            CREATE TABLE "t" ("id" TEXT NOT NULL UNIQUE, "title" TEXT, "body" TEXT, "_doc" INTEGER PRIMARY KEY) STRICT;"#,
        )
        .expect("table");
        let mut random = Lcg(20_261_210);
        let mut statement = conn.prepare(r#"INSERT INTO "t"("id", "title", "body") VALUES (?1, ?2, ?3)"#).expect("prepare");
        for first in (0..ZIPF_ROWS).step_by(usize::try_from(BATCH).expect("a batch size")) {
            conn.execute_batch("BEGIN").expect("begin");
            for row in first..first + BATCH {
                let title: Vec<&str> = (0..TITLE_WORDS).map(|_| zipf_word(&mut random, &sums, &words)).collect();
                let body: Vec<&str> = (0..BODY_WORDS).map(|_| zipf_word(&mut random, &sums, &words)).collect();
                statement.execute(params![format!("{row:026}"), title.join(" "), body.join(" ")]).expect("insert");
            }
            conn.execute_batch("COMMIT").expect("commit");
        }
        drop(statement);
        let before = bytes(&conn);
        let started = Instant::now();
        conn.execute_batch("BEGIN").expect("begin");
        for statement in &objects.create {
            conn.execute_batch(statement).expect("index");
        }
        conn.execute_batch(&objects.fill).expect("fill");
        conn.execute_batch("COMMIT").expect("commit");
        let fill = started.elapsed();
        let after = bytes(&conn);
        println!(
            "Z| {name} | {ZIPF_ROWS} rows | before {before} bytes | after {after} bytes | index {} bytes ({:.0} % of the table) | fill {:.0} ms",
            after - before,
            100.0 * f64::from(u32::try_from(after - before).expect("a size")) / f64::from(u32::try_from(before).expect("a size")),
            ms(fill)
        );
    }
}
