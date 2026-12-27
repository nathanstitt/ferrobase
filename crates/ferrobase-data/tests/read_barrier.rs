//! The barrier of a read whose text can raise an error: an expression of the caller never runs on a row that the read
//! rule hides, so an error never tells that such a row exists.
//!
//! Each attack is a statement with a term that raises only on the values of one row. With that row hidden, the answer is
//! the answer of the same read on a database with no such row. The control makes the row visible: then the statement
//! raises, so the term does reach the row when the rule lets it.
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use ferrobase_data::{Database, Expr, Options, PackageAccess, PackageName, Piece, Schema, SqlScope, SqlValue, User, Value, test_id};

use crate::{
    read_fragment::{Insert, insert_all, name},
    support,
};

/// The read rules of `lines`, one for each form of the fragment's rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// One row field: a list of values.
    OneField,
    /// Two row fields: a list of this many tuples (above 64, `json_each`).
    Tuples(usize),
    /// A `real` row field: the correlated form.
    Correlated,
    /// An `_exists` under `_not`.
    Negated,
}

const RULES: [Rule; 6] = [Rule::OneField, Rule::Tuples(1), Rule::Tuples(64), Rule::Tuples(65), Rule::Correlated, Rule::Negated];

/// The indexes of `lines`: the index of an app, only `(account, date)`, and one that holds the amount and not the
/// company (SQLite then codes the terms on the index before the rule term).
const INDEXES: [&str; 3] = [
    r#"CREATE INDEX "ix_full" ON "books_lines" ("company", "account", "date", "posted", "debit", "credit");"#,
    r#"CREATE INDEX "ix_date" ON "books_lines" ("account", "date");"#,
    r#"CREATE INDEX "ix_date" ON "books_lines" ("account", "date");
       CREATE INDEX "ix_amount" ON "books_lines" ("account", "date", "debit", "credit", "posted");"#,
];

/// The amount of the row that the attacks look for.
const AMOUNT: i64 = 424_242;

/// Raises `integer overflow` only on the row with `AMOUNT`.
const BAD: &str = "CASE WHEN t.debit = 424242 THEN abs(t.debit - 424242 - 9223372036854775807 - 1) ELSE 1 END";

/// Raises `malformed JSON` only on the row with `AMOUNT`.
const BAD_JSON: &str = "CASE WHEN t.debit = 424242 THEN json_extract('{bad', '$') ELSE 1 END";

/// The terms that raise with no function name in the text, only on the row with `AMOUNT`: a function named by
/// `read.alias`, the `LIMIT` of a subquery, the offset of a
/// window frame, a table-valued function after `IN`, and a record of a subquery and of an `IN` list above the length
/// limit (`§3§` is a bound value of 6 MiB, `§4§` one of the whole limit).
const NO_CALL: [(&str, &str); 6] = [
    ("function named by an alias", "CASE WHEN t.debit = 424242 THEN §abs§(t.debit - 424242 - 9223372036854775807 - 1) ELSE 1 END = 1"),
    // In a subquery of a subquery: SQLite replaces the `LIMIT` of the scalar subquery itself.
    ("limit of a subquery", "CASE WHEN t.debit = 424242 THEN (SELECT count(*) FROM (SELECT 1 LIMIT 'x')) ELSE 1 END = 1"),
    ("window frame", "CASE WHEN t.debit = 424242 THEN (SELECT count(*) OVER (ROWS 'x' PRECEDING)) ELSE 1 END = 1"),
    // `json_each` has 8 columns, so the left side of `IN` is a row of 8.
    ("json_each after IN", "CASE WHEN t.debit = 424242 THEN (1, 2, 3, 4, 5, 6, 7, 8) IN json_each('{bad') ELSE 1 END"),
    (
        "record of a subquery",
        "CASE WHEN t.debit = 424242 THEN (SELECT count(*) FROM (SELECT DISTINCT * FROM (SELECT §3§ AS a, §3§ AS b, §3§ AS c))) ELSE 1 END = 1",
    ),
    ("record of an IN list", "CASE WHEN t.debit = 424242 THEN 1 IN (§4§, 2, 3) ELSE 1 END = 0"),
];

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn schema(rule: Rule) -> Schema {
    let exists = |on: &str| format!(r#"{{"_exists":{{"_collection":"grants","_on":{{{on}"user":{{"_user":"id"}}}}}}}}"#);
    let company = r#""company":{"_field":"company"},"#;
    let read = match rule {
        Rule::OneField => exists(company),
        Rule::Tuples(_) => exists(&format!(r#"{company}"branch":{{"_field":"branch"}},"#)),
        Rule::Correlated => exists(&format!(r#"{company}"score":{{"_field":"score"}},"#)),
        Rule::Negated => r#"{"_not":{"_exists":{"_collection":"blocks","_on":{"company":{"_field":"company"}}}}}"#.to_string(),
    };
    let t = r#"{ "type": "text", "required": false }"#;
    let n = r#"{ "type": "int", "required": false }"#;
    let r = r#"{ "type": "real", "required": false }"#;
    let json = format!(
        r#"{{ "formatVersion": 6, "collections": {{
            "lines": {{ "fields": {{ "account": {t}, "date": {t}, "debit": {n}, "credit": {n}, "posted": {n}, "entry": {t},
                "company": {t}, "branch": {t}, "score": {r} }}, "indexes": [], "rules": {{ "read": {read} }} }},
            "entries": {{ "fields": {{ "memo": {t} }}, "indexes": [], "rules": {{ "read": {{}} }} }},
            "grants": {{ "fields": {{ "company": {t}, "branch": {t}, "score": {r}, "user": {t} }}, "indexes": [], "rules": {{}} }},
            "blocks": {{ "fields": {{ "company": {t} }}, "indexes": [], "rules": {{}} }}
        }} }}"#
    );
    Schema::from_compiled(&PackageName::parse("books").unwrap(), &json).unwrap()
}

fn line(id: &str, company: &str, branch: &str, day: usize, debit: i64) -> Insert {
    Insert {
        collection: "lines",
        cells: vec![
            ("id", Value::Text(test_id(id))),
            ("account", text("a1")),
            ("date", Value::Text(format!("2025-03-{day:02}"))),
            ("debit", Value::Int(debit)),
            ("credit", Value::Int(0)),
            ("posted", Value::Int(1)),
            ("entry", text("e1")),
            ("company", text(company)),
            ("branch", text(branch)),
            ("score", Value::Real(1.0)),
        ],
    }
}

fn reader() -> User {
    ferrobase_data::test_user(test_id("u1"), "member")
}

fn grant(n: usize, company: &str, branch: &str) -> Insert {
    Insert {
        collection: "grants",
        cells: vec![
            ("id", Value::Text(test_id(&format!("g{n}")))),
            ("company", text(company)),
            ("branch", text(branch)),
            ("score", Value::Real(1.0)),
            ("user", Value::Text(test_id("u1"))),
        ],
    }
}

/// The row with `AMOUNT`: none, one that the rule hides (company `c2`), or one that the user reads (company `c1`).
#[derive(Debug, Clone, Copy)]
enum Row {
    Absent,
    Hidden,
    Visible,
}

fn open(dir: &Path, rule: Rule, indexes: &'static str, row: Row) -> Database {
    let schema = schema(rule);
    let db = Database::open(&dir.join("data"), schema.clone(), Options::default()).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(indexes))).unwrap().unwrap();
    let mut rows = vec![
        Insert { collection: "entries", cells: vec![("id", text("e1")), ("memo", text("m"))] },
        Insert { collection: "blocks", cells: vec![("id", Value::Text(test_id("b0"))), ("company", text("c2"))] },
        grant(0, "c1", "b1"),
    ];
    let tuples = match rule {
        Rule::Tuples(count) => count,
        Rule::OneField | Rule::Correlated | Rule::Negated => 1,
    };
    rows.extend((1..tuples).map(|n| grant(n, &format!("w{n}"), &format!("w{n}"))));
    rows.extend((1..=8).map(|day| line(&format!("l{day}"), "c1", "b1", day, i64::try_from(day).unwrap())));
    match row {
        Row::Absent => {}
        Row::Hidden => rows.push(line("x", "c2", "b2", 5, AMOUNT)),
        Row::Visible => rows.push(line("x", "c1", "b1", 5, AMOUNT)),
    }
    insert_all(&db, rows);
    db
}

/// The pieces of `template`: `§R§` is the fragment `lines`, `§E§` the fragment of `entries`, `§N§` the value `N`.
fn pieces(template: &str, lines: &Piece) -> Vec<Piece> {
    let mut out = Vec::new();
    for (at, part) in template.split('§').enumerate() {
        out.push(match (at % 2, part) {
            (0, part) => Piece::Text(part.to_string()),
            (_, "R") => lines.clone(),
            (_, "E") => Piece::Table(name("entries")),
            (_, other) => other.parse().map_or_else(|_| Piece::Alias(other.to_string()), Piece::Value),
        });
    }
    out
}

/// The attacks, each as a name and a statement over `§R§ AS t`, with the filter `filter` of the statement (empty when the
/// filter is the seek of the fragment).
fn attacks(filter: &str) -> Vec<(&'static str, String)> {
    let wheres = |extra: &str| {
        let terms: Vec<&str> = [filter, extra].into_iter().filter(|term| !term.is_empty()).collect();
        if terms.is_empty() { String::new() } else { format!(" WHERE {}", terms.join(" AND ")) }
    };
    let all = wheres("");
    let raising = wheres(&format!("{BAD} = 1"));
    let first = if filter.is_empty() { format!(" WHERE {BAD} = 1") } else { format!(" WHERE {BAD} = 1 AND {filter}") };
    let subquery = wheres(&format!("EXISTS (SELECT 1 WHERE {BAD} = 1)"));
    let json = wheres(&format!("{BAD_JSON} = 1"));
    let mut found = vec![
        ("select", format!("SELECT {BAD} AS x FROM §R§ AS t{all}")),
        ("where", format!("SELECT count(*) AS n FROM §R§ AS t{raising}")),
        ("where, formula first", format!("SELECT count(*) AS n FROM §R§ AS t{first}")),
        ("sum", format!("SELECT sum({BAD}) AS n FROM §R§ AS t{all}")),
        ("order", format!("SELECT t.date FROM §R§ AS t{all} ORDER BY {BAD}")),
        ("group", format!("SELECT count(*) AS n FROM §R§ AS t{all} GROUP BY {BAD}")),
        ("where in a join", format!("SELECT count(*) AS n FROM §R§ AS t JOIN §E§ AS e ON e.id = t.entry{raising}")),
        ("on of a left join", format!("SELECT count(*) AS n FROM §E§ AS e LEFT JOIN §R§ AS t ON e.id = t.entry AND {BAD} = 1{all}")),
        ("having", format!("SELECT t.debit FROM §R§ AS t{all} GROUP BY t.debit HAVING {BAD} = 1")),
        ("window", format!("SELECT sum({BAD}) OVER (ORDER BY t.date) AS n FROM §R§ AS t{all}")),
        ("subquery in where", format!("SELECT count(*) AS n FROM §R§ AS t{subquery}")),
        ("json in where", format!("SELECT count(*) AS n FROM §R§ AS t{json}")),
        ("limit and offset", format!("SELECT t.date FROM §R§ AS t{raising} LIMIT 5 OFFSET 1")),
        ("distinct", format!("SELECT DISTINCT {BAD} AS x FROM §R§ AS t{all}")),
    ];
    found.extend(NO_CALL.iter().map(|(attack, term)| (*attack, format!("SELECT count(*) AS n FROM §R§ AS t{}", wheres(term)))));
    found
}

fn values() -> Vec<SqlValue> {
    let long = |length: usize| SqlValue::Text("x".repeat(length));
    vec![
        SqlValue::Text("a1".into()),
        SqlValue::Text("2025-03-01".into()),
        SqlValue::Text("2025-03-31".into()),
        long(6 * 1_048_576),
        long(ferrobase_data::MAX_SQL_RESULT_BYTES),
    ]
}

/// The rows of a read as JSON texts, or its error.
type Answer = Result<BTreeSet<String>, String>;

fn read(db: &Database, pieces: &[Piece], values: &[SqlValue]) -> Answer {
    let books = PackageName::parse("books").unwrap();
    let scope = SqlScope { package: books.clone(), access: Arc::new(PackageAccess::single(books)) };
    db.read_once_for_tests(&reader(), &scope, pieces, values)
        .map(|rows| rows.iter().map(|row| serde_json::to_string(row).unwrap()).collect())
        .map_err(|error| error.message)
}

/// The statements of one rule form with the two places of the filter: in the text of the statement, and as the seek of
/// the fragment.
fn statements() -> Vec<(String, Vec<Piece>)> {
    let seek: Expr =
        serde_json::from_str(r#"{"_and":[{"account":{"_eq":"a1"}},{"date":{"_gte":"2025-03-01"}},{"date":{"_lte":"2025-03-31"}}]}"#)
            .unwrap();
    let mut found = Vec::new();
    for (place, filter, lines) in [
        ("filter outside", "t.account = §0§ AND t.date >= §1§ AND t.date <= §2§", Piece::Table(name("lines"))),
        ("seek inside", "", Piece::TableWhere(name("lines"), seek)),
    ] {
        for (attack, template) in attacks(filter) {
            found.push((format!("{attack}, {place}"), pieces(&template, &lines)));
        }
    }
    found
}

/// No term of a statement runs on a hidden row: each answer is the answer of the same read with no such row, for each
/// rule form, each index set and both places of the filter. With the row visible, each statement raises its error.
#[test]
fn a_raising_outer_term_never_tells_a_hidden_row() {
    let values = values();
    let statements = statements();
    let mut leaks = Vec::new();
    let mut silent = Vec::new();
    for rule in RULES {
        for (set, indexes) in INDEXES.into_iter().enumerate() {
            let dirs = [(); 3].map(|()| ferrobase_testlog::private_tempdir());
            let absent = open(dirs[0].path(), rule, indexes, Row::Absent);
            let hidden = open(dirs[1].path(), rule, indexes, Row::Hidden);
            let visible = open(dirs[2].path(), rule, indexes, Row::Visible);
            for (attack, pieces) in &statements {
                let expected = read(&absent, pieces, &values);
                assert!(expected.is_ok(), "{rule:?}, {set}, {attack} with no such row: {expected:?}");
                if read(&hidden, pieces, &values) != expected {
                    leaks.push(format!("{rule:?}, indexes {set}: {attack}"));
                }
                // The offset stops before the row with the amount.
                if !attack.starts_with("limit and offset") && read(&visible, pieces, &values).is_ok() {
                    silent.push(format!("{rule:?}, indexes {set}: {attack}"));
                }
            }
        }
    }
    assert!(leaks.is_empty(), "a hidden row changed {} answers: {leaks:#?}", leaks.len());
    assert!(silent.is_empty(), "these attacks raise nothing on a visible row, so they test nothing: {silent:#?}");
}

/// The memory of a small call, in the two tests below.
const SMALL_CAP: usize = 64 * 1024;

fn read_small(db: &Database, pieces: &[Piece], values: &[SqlValue]) -> Answer {
    let books = PackageName::parse("books").unwrap();
    let scope = SqlScope { package: books.clone(), access: Arc::new(PackageAccess::single(books)) };
    db.read_capped_for_tests(&reader(), &scope, pieces, values, SMALL_CAP)
        .map(|rows| rows.iter().map(|row| serde_json::to_string(row).unwrap()).collect())
        .map_err(|error| error.message)
}

/// A sorter or a group record holds only rows that passed the filter of the statement, so a hidden row near the store
/// limit is in none, also where SQLite has to load its value to sort.
#[test]
fn an_order_or_a_group_never_tells_a_hidden_long_value() {
    let values = &values()[..3];
    let range = "WHERE t.account = §0§ AND t.date >= §1§ AND t.date <= §2§";
    let statements: Vec<(String, Vec<Piece>)> = [
        format!("SELECT t.debit FROM §R§ AS t {range} ORDER BY t.date"),
        format!("SELECT t.debit FROM §R§ AS t {range} ORDER BY t.date DESC, t.debit"),
        format!("SELECT count(*) AS n, min(t.debit) AS d FROM §R§ AS t {range} GROUP BY t.date"),
        format!("SELECT t.account, sum(t.debit) AS d FROM §R§ AS t {range} GROUP BY t.account ORDER BY max(t.date)"),
        "SELECT t.debit FROM §R§ AS t ORDER BY t.date".to_string(),
        "SELECT t.debit FROM §R§ AS t GROUP BY t.date, t.debit".to_string(),
        // With a term that the index can test before the rule term.
        format!("SELECT t.debit FROM §R§ AS t {range} AND t.date <> 'x' ORDER BY t.date"),
        format!("SELECT t.debit FROM §R§ AS t {range} AND t.date <> 'x' GROUP BY t.date, t.debit"),
    ]
    .into_iter()
    .map(|text| {
        let made = pieces(&text, &Piece::Table(name("lines")));
        (text, made)
    })
    .collect();
    let long = |dir: &Path, rule, indexes, company: &str| {
        let db = open(dir, rule, indexes, Row::Absent);
        let mut row = line("x", company, "b2", 5, AMOUNT);
        for (column, value) in &mut row.cells {
            if *column == "date" {
                *value = Value::Text(format!("2025-03-05{}", "x".repeat(ferrobase_data::MAX_STORED_VALUE_BYTES - 1024)));
            }
            if *column == "branch" && company == "c1" {
                *value = text("b1");
            }
        }
        insert_all(&db, vec![row]);
        db
    };
    let mut leaks = Vec::new();
    for rule in RULES {
        for (set, indexes) in INDEXES.into_iter().enumerate() {
            let dirs = [(); 3].map(|()| ferrobase_testlog::private_tempdir());
            let absent = open(dirs[0].path(), rule, indexes, Row::Absent);
            let hidden = long(dirs[1].path(), rule, indexes, "c2");
            let visible = long(dirs[2].path(), rule, indexes, "c1");
            for (attack, pieces) in &statements {
                let expected = read_small(&absent, pieces, values);
                assert!(expected.is_ok(), "{rule:?}, {set}, {attack} with no such row: {expected:?}");
                if read_small(&hidden, pieces, values) != expected {
                    leaks.push(format!("{rule:?}, indexes {set}: {attack}"));
                }
                assert_ne!(read_small(&visible, pieces, values), expected, "{rule:?}, {set}, {attack} does not reach the row");
            }
        }
    }
    assert!(leaks.is_empty(), "a hidden row changed {} answers: {leaks:#?}", leaks.len());
}

/// A value above the memory of the call raises no error: not on a row that a comparison loads, in the filter of the
/// statement or behind the seek of the fragment, where it would tell that a hidden row exists. The row has a `date`
/// inside the range of the seek, so each index loads the value.
#[test]
fn a_hidden_long_value_never_changes_an_answer() {
    let values = &values()[..3];
    let range = "t.account = §0§ AND t.date >= §1§ AND t.date <= §2§";
    let seek: Expr =
        serde_json::from_str(r#"{"_and":[{"account":{"_eq":"a1"}},{"date":{"_gte":"2025-03-01"}},{"date":{"_lte":"2025-03-31"}}]}"#)
            .unwrap();
    let mut statements = Vec::new();
    for term in ["t.date = 'x'", "t.date <> 'x'", "t.date > '2025-03-02'"] {
        let outside = format!("SELECT count(*) AS n FROM §R§ AS t WHERE {range} AND {term}");
        let inside = format!("SELECT count(*) AS n FROM §R§ AS t WHERE {term}");
        statements.push((format!("{term}, filter outside"), pieces(&outside, &Piece::Table(name("lines")))));
        statements.push((format!("{term}, seek inside"), pieces(&inside, &Piece::TableWhere(name("lines"), seek.clone()))));
    }
    let long_row = |dir: &Path, rule, indexes, company: &str, length: usize| {
        let db = open(dir, rule, indexes, Row::Absent);
        let mut row = line("x", company, "b2", 5, AMOUNT);
        for (column, value) in &mut row.cells {
            if *column == "date" {
                *value = Value::Text(format!("2025-03-05{}", "x".repeat(length - 10)));
            }
        }
        if company == "c1" {
            row.cells.iter_mut().filter(|(column, _)| *column == "branch").for_each(|(_, value)| *value = text("b1"));
        }
        insert_all(&db, vec![row]);
        db
    };
    let mut leaks = Vec::new();
    for rule in RULES {
        for (set, indexes) in INDEXES.into_iter().enumerate() {
            for length in [SMALL_CAP + 1, ferrobase_data::MAX_STORED_VALUE_BYTES - 1024] {
                let dirs = [(); 3].map(|()| ferrobase_testlog::private_tempdir());
                let absent = open(dirs[0].path(), rule, indexes, Row::Absent);
                let hidden = long_row(dirs[1].path(), rule, indexes, "c2", length);
                let visible = long_row(dirs[2].path(), rule, indexes, "c1", length);
                let mut counted = false;
                for (attack, pieces) in &statements {
                    let expected = read_small(&absent, pieces, values);
                    assert!(expected.is_ok(), "{rule:?}, {set}, {attack} with no such row: {expected:?}");
                    if read_small(&hidden, pieces, values) != expected {
                        leaks.push(format!("{rule:?}, indexes {set}, {length} bytes: {attack}"));
                    }
                    counted |= read_small(&visible, pieces, values) != expected;
                }
                assert!(counted, "{rule:?}, {set}: the long row is in no answer, so the statements test nothing");
            }
        }
    }
    assert!(leaks.is_empty(), "a hidden row changed {} answers: {leaks:#?}", leaks.len());
}

/// The functions that make a value build none above the store limit, also in a call with little memory.
#[test]
fn a_read_builds_no_value_above_the_store_limit() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path(), Rule::OneField, INDEXES[0], Row::Absent);
    let limit = ferrobase_data::MAX_STORED_VALUE_BYTES;
    let none = Piece::Table(name("lines"));
    let length = |term: &str| read_small(&db, &pieces(&format!("SELECT length({term}) AS n"), &none), &[]);
    let built = |bytes: usize| Ok([format!(r#"{{"n":{bytes}}}"#)].into());
    let half = limit / 2;
    assert_eq!(length(&format!("zeroblob({limit})")), built(limit));
    assert_eq!(length(&format!("replace(printf('%.*c', {half}, 'x'), 'x', 'xx')")), built(limit));
    for over in [format!("zeroblob({})", limit + 1), format!("replace(printf('%.*c', {}, 'x'), 'x', 'xx')", half + 1)] {
        let answer = length(&over);
        assert_eq!(answer, Err(format!("a value of the statement is larger than {limit} bytes")), "{over}");
    }
    // `printf` asks for no block above the limit (one byte of a block is the end mark) and gives NULL when it must ask
    // for more. But it fills the whole block that the allocator gives, and that block can be larger than asked for
    // (the macOS allocator does so). Then a text of the limit fits, and a longer text is built and the result is
    // refused as too large. So a text of N bytes is N when N < limit, N or NULL when N = limit, and NULL or the
    // refusal when N > limit: never a value above the limit.
    let null: Answer = Ok([r#"{"n":null}"#.to_string()].into());
    let too_large: Answer = Err(format!("a value of the statement is larger than {limit} bytes"));
    let printf = |bytes: usize| length(&format!("printf('%.*c', {bytes}, 'x')"));
    assert_eq!(printf(limit - 1), built(limit - 1));
    let at_limit = printf(limit);
    assert!(at_limit == null || at_limit == built(limit), "{at_limit:?}");
    for bytes in [limit + 1, 2 * limit] {
        let answer = printf(bytes);
        assert!(answer == null || answer == too_large, "{bytes}: {answer:?}");
    }
}

/// The bundled SQLite pushes no outer term into a subquery with a `LIMIT` and does not flatten it: the whole barrier
/// rests on that. When this test fails after a new SQLite, the barrier of `read_fragment` holds no more.
#[test]
fn the_barrier_is_still_a_barrier_on_the_bundled_sqlite() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path(), Rule::OneField, INDEXES[2], Row::Hidden);
    let version: String = db.with_writer(|conn| conn.query_row("SELECT sqlite_version()", [], |row| row.get(0))).unwrap().unwrap();
    // The fragment as the read layer makes it for a text that can raise.
    let made = |seek: Option<&Expr>| db.barred_fragment_for_tests(&reader(), &name("lines"), seek).unwrap();
    let barrier = " LIMIT -1)";
    let count = |fragment: &str, values: &[SqlValue]| {
        let sql = format!("SELECT count(*) FROM {fragment} AS t WHERE t.account = 'a1' AND t.date >= '2025-03-01' AND {BAD} = 1");
        let values = values.to_vec();
        db.with_writer(move |conn| conn.query_row(&sql, rusqlite::params_from_iter(values), |row| row.get::<_, i64>(0))).unwrap()
    };
    let (barred, values) = made(None);
    let open = barred.strip_suffix(barrier).map(|text| format!("{text})"));
    let open = open.unwrap_or_else(|| panic!("the fragment has no barrier: {barred}"));
    let answer = count(&open, &values);
    assert!(answer.is_err(), "SQLite {version} no longer runs an outer term before the rule: {answer:?}");
    let answer = count(&barred, &values);
    assert!(matches!(answer, Ok(8)), "SQLite {version} pushes an outer term into a LIMIT subquery: {answer:?}");
    let plan = |fragment: &str, values: Vec<SqlValue>| -> Vec<String> {
        let sql = format!("EXPLAIN QUERY PLAN SELECT count(*) FROM {fragment} AS t WHERE abs(t.debit) > 0");
        db.with_writer(move |conn| {
            let mut statement = conn.prepare(&sql).unwrap();
            statement.query_map(rusqlite::params_from_iter(values), |row| row.get(3)).unwrap().map(Result::unwrap).collect()
        })
        .unwrap()
    };
    let lines = plan(&barred, values);
    assert!(lines.iter().any(|line| line == "CO-ROUTINE t"), "SQLite {version} flattens a LIMIT subquery: {lines:?}");
    let seek: Expr = serde_json::from_str(r#"{"account":{"_eq":"a1"}}"#).unwrap();
    let (sought, values) = made(Some(&seek));
    assert!(sought.ends_with(barrier), "the fragment with a seek has no barrier: {sought}");
    let lines = plan(&sought, values);
    assert!(lines.iter().any(|line| line.starts_with("SEARCH r USING")), "SQLite {version}: no index for a seek: {lines:?}");
}

/// The filter of `read.table` runs inside the barrier: a text of it that is longer than a quiet bound value is refused.
#[test]
fn a_long_literal_of_a_seek_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path(), Rule::OneField, INDEXES[0], Row::Absent);
    let bound = 64 * 1024;
    let read_with = |filter: serde_json::Value| {
        let seek: Expr = serde_json::from_value(filter).unwrap();
        read(&db, &pieces("SELECT count(*) AS n FROM §R§ AS t", &Piece::TableWhere(name("lines"), seek)), &[])
    };
    for length in [bound, bound + 1] {
        let long = "x".repeat(length);
        for filter in [
            serde_json::json!({"account": {"_eq": long}}),
            serde_json::json!({"account": {"_in": ["a1", long]}}),
            serde_json::json!({"_or": [{"_not": {"date": {"_gte": long}}}, {"account": {"_eq": "a1"}}]}),
        ] {
            let answer = read_with(filter);
            if length == bound {
                assert!(answer.is_ok(), "{answer:?}");
            } else {
                assert!(answer.as_ref().is_err_and(|error| error.contains("longer than 65536 bytes")), "{answer:?}");
            }
        }
    }
}

/// The read paths with no SQL text of the caller: the filter language, the sort, the expansion, the aggregate and a
/// filter on a `json` field. None of them needs the barrier: each answer is the answer with no hidden row.
mod structured {
    use ferrobase_data::{
        AggregateFn, AggregateQuery, Database, Direction, ExpandLimits, Expr, Extent, MAX_INT, Measure, Nulls, Options, OrderTerm,
        PackageName, QueryError, Schema, Value, test_id,
    };

    use super::{grant, reader, text};
    use crate::{
        read_fragment::{Insert, insert_all, name},
        support,
    };

    fn schema() -> Schema {
        let exists = r#"{"_exists":{"_collection":"grants","_on":{"company":{"_field":"company"},"user":{"_user":"id"}}}}"#;
        let t = r#"{ "type": "text", "required": false }"#;
        let json = format!(
            r#"{{ "formatVersion": 6, "collections": {{
                "accounts": {{ "fields": {{ "code": {t}, "company": {t} }}, "indexes": [], "rules": {{ "read": {exists} }} }},
                "lines": {{ "fields": {{ "account": {{ "type": "relation", "target": "accounts", "onDelete": "setNull", "required": false }},
                    "debit": {{ "type": "int", "required": false }}, "memo": {t}, "company": {t},
                    "data": {{ "type": "json", "required": false }} }},
                    "indexes": [{{ "fields": ["account"], "unique": false }}], "rules": {{ "read": {exists} }} }},
                "grants": {{ "fields": {{ "company": {t}, "branch": {t}, "score": {{ "type": "real", "required": false }}, "user": {t} }},
                    "indexes": [], "rules": {{}} }}
            }} }}"#
        );
        Schema::from_compiled(&PackageName::parse("books").unwrap(), &json).unwrap()
    }

    fn account(id: &str, company: &str) -> Insert {
        Insert { collection: "accounts", cells: vec![("id", Value::Text(test_id(id))), ("code", text(id)), ("company", text(company))] }
    }

    fn line(id: &str, account: &str, company: &str, debit: i64, memo: &str) -> Insert {
        Insert {
            collection: "lines",
            cells: vec![
                ("id", Value::Text(test_id(id))),
                ("account", Value::Text(test_id(account))),
                ("debit", Value::Int(debit)),
                ("memo", text(memo)),
                ("company", text(company)),
            ],
        }
    }

    /// Four lines of the company of the reader, and with `other` four more rows of that company with extreme values: the
    /// rows that the rule hides when `other` is not `c1`.
    fn open(dir: &std::path::Path, other: Option<&str>) -> Database {
        let schema = schema();
        let db = Database::open(&dir.join("data"), schema.clone(), Options::default()).unwrap();
        let ddl = support::ddl(&schema);
        db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
        let mut rows = vec![grant(0, "c1", "b1"), account("a1", "c1")];
        rows.extend((1..=4).map(|n| line(&format!("l{n}"), "a1", "c1", n, &format!("m{n}"))));
        if let Some(company) = other {
            let long = "z".repeat(100_000);
            rows.push(account("a2", company));
            rows.push(line("h1", "a1", company, MAX_INT, "m1"));
            rows.push(line("h2", "a1", company, MAX_INT, &long));
            rows.push(line("h3", "a2", company, -MAX_INT, "%_[\u{e9}"));
            rows.push(line("h4", "a1", company, 0, ""));
        }
        insert_all(&db, rows);
        db
    }

    fn expr(json: &str) -> Expr {
        serde_json::from_str(json).unwrap()
    }

    /// Each operator of the filter language, with a value that a hidden row has, and no filter.
    fn filters() -> Vec<Option<Expr>> {
        let max = MAX_INT;
        let a2 = test_id("a2");
        let mut filters = vec![None];
        filters.extend(
            [
                format!(r#"{{"debit":{{"_eq":{max}}}}}"#),
                format!(r#"{{"debit":{{"_neq":{max}}}}}"#),
                r#"{"debit":{"_gt":2}}"#.to_string(),
                r#"{"debit":{"_gte":2}}"#.to_string(),
                r#"{"debit":{"_lt":2}}"#.to_string(),
                r#"{"memo":{"_lte":"m2"}}"#.to_string(),
                format!(r#"{{"account":{{"_in":["{a2}"]}}}}"#),
                format!(r#"{{"debit":{{"_nin":[1,{max}]}}}}"#),
                r#"{"memo":{"_is_null":false}}"#.to_string(),
                r#"{"_and":[{"debit":{"_gt":0}},{"memo":{"_eq":"m1"}}]}"#.to_string(),
                format!(r#"{{"_or":[{{"debit":{{"_eq":{max}}}}},{{"memo":{{"_eq":""}}}}]}}"#),
                format!(r#"{{"_not":{{"debit":{{"_eq":{max}}}}}}}"#),
            ]
            .iter()
            .map(|json| Some(expr(json))),
        );
        filters
    }

    fn order(field: &str, direction: Direction) -> Vec<OrderTerm> {
        vec![OrderTerm { field: field.into(), direction, nulls: Nulls::First }]
    }

    fn aggregate(group_by: &[&str]) -> AggregateQuery {
        let measures = [
            (AggregateFn::Count, "n"),
            (AggregateFn::Sum, "total"),
            (AggregateFn::Avg, "mean"),
            (AggregateFn::Min, "least"),
            (AggregateFn::Max, "most"),
        ];
        AggregateQuery {
            group_by: group_by.iter().map(|field| (*field).to_string()).collect(),
            measures: measures
                .into_iter()
                .map(|(function, measure)| Measure { function, field: Some("debit".into()), name: measure.into() })
                .collect(),
        }
    }

    /// The answer of each structured read of `db` as the reader, each as its name and its text, without the sequence number.
    fn answers(db: &Database) -> Vec<(String, String)> {
        let user = reader();
        let (lines, accounts) = (name("lines"), name("accounts"));
        let shown = |error: QueryError| error.to_string();
        let mut found = Vec::new();
        for (at, filter) in filters().iter().enumerate() {
            let filter = filter.as_ref();
            let rows = db.query(&user, &lines, filter).map(|snapshot| snapshot.rows).map_err(shown);
            found.push((format!("filter {at}"), format!("{rows:?}")));
            for (field, direction) in [("debit", Direction::Asc), ("debit", Direction::Desc), ("memo", Direction::Desc)] {
                for extent in [Extent::All, Extent::Limit(2)] {
                    let rows = db
                        .query_ordered(&user, &lines, filter, &order(field, direction), &extent)
                        .map(|snapshot| (snapshot.rows, snapshot.end))
                        .map_err(shown);
                    found.push((format!("order {field} {direction:?} {extent:?}, filter {at}"), format!("{rows:?}")));
                }
            }
            for group_by in [&[][..], &["company"], &["memo"], &["account"]] {
                let groups = db.query_aggregate(&user, &lines, filter, &aggregate(group_by)).map(|snapshot| snapshot.groups).map_err(shown);
                found.push((format!("aggregate by {group_by:?}, filter {at}"), format!("{groups:?}")));
            }
        }
        for (root, path) in [(&lines, "account"), (&accounts, "lines_via_account")] {
            let plan = schema().expand_plan(root, &[path.to_string()]).unwrap();
            let rows = db
                .query_expanded(&user, root, None, None, &plan, ExpandLimits::default())
                .map(|snapshot| (snapshot.rows, snapshot.nodes))
                .map_err(shown);
            found.push((format!("expand {path}"), format!("{rows:?}")));
        }
        found
    }

    #[test]
    fn no_structured_read_tells_a_hidden_row() {
        let dirs = [(); 3].map(|()| ferrobase_testlog::private_tempdir());
        let absent = answers(&open(dirs[0].path(), None));
        let hidden = answers(&open(dirs[1].path(), Some("c2")));
        let visible = answers(&open(dirs[2].path(), Some("c1")));
        let differs: Vec<&String> = absent.iter().zip(&hidden).filter(|(a, b)| a != b).map(|((read, _), _)| read).collect();
        assert!(differs.is_empty(), "a hidden row changed {differs:#?}");
        // The control: the same rows, when the rule passes them, change the answers, and their sum is out of range.
        let changed = absent.iter().zip(&visible).filter(|(a, b)| a != b).count();
        assert!(changed > absent.len() / 2, "{changed} of {} answers changed", absent.len());
        let total = visible.iter().find(|(read, _)| read == "aggregate by [], filter 0").unwrap();
        assert!(total.1.starts_with("Err("), "the sum of the visible rows is out of range: {}", total.1);
    }

    /// A filter cannot reach into a `json` field, so no json operation of a caller runs on any row.
    #[test]
    fn a_filter_on_a_json_field_is_refused() {
        let dir = ferrobase_testlog::private_tempdir();
        let db = open(dir.path(), Some("c2"));
        let refused = db.query(&reader(), &name("lines"), Some(&expr(r#"{"data":{"_eq":"x"}}"#)));
        assert!(matches!(refused, Err(QueryError::InvalidExpression(_))), "{refused:?}");
    }
}
