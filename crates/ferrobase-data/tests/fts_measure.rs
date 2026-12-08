//! A measurement for fact N2 of the part 1d spec (section 4.2): the time of the snapshot of a search when the
//! word is in 10 % and in 50 % of 1 000 000 rows, and the costs of fact F11 (a fill of the index). The test
//! prints numbers and asserts no time. Run it by name in a release build:
//!
//! `cargo test --release -p ferrobase-data --test fts_measure -- --ignored --nocapture`
//!
//! The data: each row has a body of 100 words, drawn with a uniform distribution from 20 000 made-up words by
//! a linear congruential generator with a fixed seed, and a title of 5 such words. Each 10th row also has the
//! word `tenth`, each 2nd row the word `half` (so each `tenth` row is a `half` row). `owner` is `u1` for each
//! 3rd row, which the read rule of the snapshot asks for. `rank` (with an index) and `plain` (with no index)
//! are pseudo-random in 0 to 999 999. Real text has a Zipf distribution of words and rows of many lengths;
//! this data does not.
//!
//! A snapshot is the two statements of a window (`Database::query_ordered`, `database.rs`): the end value,
//! then the rows up to the end value. The match is the `IN` form of spec section 8.4. The window range is
//! measured in two forms: `product`, the text that `window_range(..).to_sql(..)` gives today (with the kind
//! guard of `expr.rs`), and `plain`, a bare comparison (`r."rank" <= ?`), which is the form of the plan's
//! brief.
use std::time::{Duration, Instant};

use ferrobase_data::{Direction, Nulls, OrderTerm, Scalar, User, window_range};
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
    CREATE TABLE "t" ("id" TEXT NOT NULL UNIQUE, "title" TEXT, "body" TEXT, "owner" TEXT NOT NULL, "rank" INTEGER NOT NULL,
        "plain" INTEGER NOT NULL, "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0,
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
        .prepare(r#"INSERT INTO "t"("id", "title", "body", "owner", "rank", "plain") VALUES (?1, ?2, ?3, ?4, ?5, ?6)"#)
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
            let owner = if row % 3 == 0 { "u1" } else { "u2" };
            let rank = i64::try_from(random.next(1_000_000)).expect("a rank");
            let plain = i64::try_from(random.next(1_000_000)).expect("a value");
            statement.execute(params![format!("{row:026}"), title, body.join(" "), owner, rank, plain]).expect("insert");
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
            let user = User { id: "u1".into(), role: "member".into() };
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

#[test]
#[ignore = "a measurement: run it by name in a release build"]
fn n2_a_snapshot_of_a_search_on_one_million_rows() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let path = dir.path().join("data.db");
    println!("database: {}", path.display());
    println!("SQLite {}", rusqlite::version());
    {
        let writer = Connection::open(&path).expect("open the writer");
        build(&writer);
    }
    // A reader as `open_reader` makes it: default page cache (2 MB), no mmap.
    let reader = Connection::open(&path).expect("open a reader");
    reader.execute_batch("PRAGMA query_only = ON; PRAGMA foreign_keys = ON").expect("pragmas");
    println!("file size: {} bytes", std::fs::metadata(&path).expect("metadata").len());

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
