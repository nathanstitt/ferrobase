//! The fragment keeps the plan of the same statement with no rule (design 4 and 9 of plan user-sql-read): with the
//! ledger of the bench (20,000 lines, most of them in one company), the plan of a trial balance, a detail read and a
//! statement of 20 blocks has no `SCAN` and no `AUTOMATIC` index that the no-rule form lacks, before and after
//! `ANALYZE`. The unary `+` of the column form is what keeps it: without it, statistics turn an index search into a scan.
use std::{collections::BTreeMap, sync::Arc};

use ferrobase_data::{Database, Expr, Options, PackageAccess, PackageName, Piece, Schema, SqlScope, SqlValue, User, Value};

use crate::{
    read_fragment::{Insert, insert_all, ledger_json, name, open_ledger},
    support,
};

const COMPANIES: usize = 20;
const BIG_LINES: usize = 18_024;
const SMALL_LINES: usize = 104;
const ACCOUNTS: usize = 30;
const USERS: usize = 40;
const DAYS: usize = 3_650;

/// A small deterministic random source (xorshift64*), as the bench's.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        usize::try_from(self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) % n as u64).unwrap()
    }
}

fn date_of(day: usize) -> String {
    format!("{:04}-{:02}-{:02}", 2016 + day / 360, 1 + (day % 360) / 30, 1 + day % 30)
}

fn text(value: impl Into<String>) -> Value {
    Value::Text(value.into())
}

fn company(c: usize) -> String {
    format!("c{c:02}")
}

fn account(c: usize, a: usize) -> String {
    format!("c{c:02}a{a:03}")
}

/// The ledger: the user `u000` is a member of the big company `c00` and of two more.
pub(crate) fn fill(db: &Database) {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut rows = Vec::new();
    let mut members = 0;
    for c in 0..COMPANIES {
        rows.push(Insert { collection: "companies", cells: vec![("id", text(company(c))), ("name", text(format!("Company {c}")))] });
        for a in 0..ACCOUNTS {
            rows.push(Insert {
                collection: "accounts",
                cells: vec![
                    ("id", text(account(c, a))),
                    ("company", text(company(c))),
                    ("code", text(format!("{:04}", 1000 + a * 10))),
                    ("name", text(format!("Account {a}"))),
                    ("kind", text(["asset", "liability", "equity", "income", "expense"][a % 5])),
                ],
            });
        }
        for u in 0..USERS {
            if (u + c) % 7 == 0 || (u == 0 && c < 3) {
                rows.push(Insert {
                    collection: "members",
                    cells: vec![
                        ("id", text(format!("m{members:06}"))),
                        ("company", text(company(c))),
                        ("user", text(format!("u{u:03}"))),
                        ("role", text("member")),
                    ],
                });
                members += 1;
            }
        }
        let count = if c == 0 { BIG_LINES } else { SMALL_LINES };
        for n in 0..count / 4 {
            let day = rng.below(DAYS);
            let entry = format!("c{c:02}e{n:07}");
            rows.push(Insert {
                collection: "entries",
                cells: vec![
                    ("id", text(&entry)),
                    ("company", text(company(c))),
                    ("date", text(date_of(day))),
                    ("memo", text(format!("Entry {n}"))),
                ],
            });
            for k in 0..4 {
                rows.push(Insert {
                    collection: "lines",
                    cells: vec![
                        ("id", text(format!("c{c:02}l{:08}", n * 4 + k))),
                        ("company", text(company(c))),
                        ("entry", text(&entry)),
                        ("account", text(account(c, rng.below(ACCOUNTS)))),
                        ("date", text(date_of(day))),
                        ("amount", Value::Int(i64::try_from(rng.below(1_000_000)).unwrap() - 500_000)),
                        ("memo", text(format!("Line memo {k}"))),
                    ],
                });
            }
        }
    }
    insert_all(db, rows);
}

/// A statement being built: its text, and its values numbered after those of its fragments.
struct Stmt {
    text: String,
    values: Vec<SqlValue>,
}

impl Stmt {
    fn new(values: Vec<SqlValue>) -> Stmt {
        Stmt { text: String::new(), values }
    }

    fn text(&mut self, text: &str) -> &mut Stmt {
        self.text.push_str(text);
        self
    }

    fn value(&mut self, value: impl Into<String>) -> &mut Stmt {
        self.values.push(SqlValue::Text(value.into()));
        let number = self.values.len();
        self.text.push_str(&format!("?{number}"));
        self
    }
}

/// The fragment texts of `lines`, `accounts` and `entries`, and their values.
struct Fragments {
    lines: String,
    accounts: String,
    entries: String,
    values: Vec<SqlValue>,
}

fn rule_form(db: &Database, user: &User) -> Fragments {
    let (sqls, values, _) = db.fragments_for_tests(user, &[name("lines"), name("accounts"), name("entries")]).unwrap();
    let [lines, accounts, entries] = <[String; 3]>::try_from(sqls).unwrap();
    Fragments { lines, accounts, entries, values }
}

fn no_rule_form() -> Fragments {
    let plain = |table: &str| format!("(SELECT * FROM main.\"books_{table}\" AS r)");
    Fragments { lines: plain("lines"), accounts: plain("accounts"), entries: plain("entries"), values: Vec::new() }
}

fn trial_balance(f: &Fragments) -> Stmt {
    let mut s = Stmt::new(f.values.clone());
    s.text("SELECT l.account AS account, sum(l.amount) AS total, count(*) AS n FROM ")
        .text(&f.lines)
        .text(" AS l WHERE l.company = ")
        .value("c00")
        .text(" AND l.date <= ")
        .value("2025-06-30")
        .text(" GROUP BY l.account");
    s
}

fn detail(f: &Fragments) -> Stmt {
    let mut s = Stmt::new(f.values.clone());
    s.text(
        "SELECT a.code AS code, a.name AS name, l.date AS date, l.amount AS amount, l.memo AS memo, e.memo AS entry_memo, l.id AS id FROM ",
    )
    .text(&f.lines)
    .text(" AS l JOIN ")
    .text(&f.accounts)
    .text(" AS a ON a.id = l.account JOIN ")
    .text(&f.entries)
    .text(" AS e ON e.id = l.entry WHERE l.company = ")
    .value("c00")
    .text(" AND l.date >= ")
    .value("2020-01-01")
    .text(" AND l.date < ")
    .value("2021-01-01")
    .text(" ORDER BY a.code, l.date, l.id");
    s
}

fn statement(f: &Fragments, blocks: usize) -> Stmt {
    let mut s = Stmt::new(f.values.clone());
    for i in 0..blocks {
        if i > 0 {
            s.text("\nUNION ALL\n");
        }
        s.text("SELECT ")
            .value(format!("s{i}"))
            .text(" AS section, a.code AS code, a.name AS name, sum(l.amount) AS total, count(*) AS n FROM ")
            .text(&f.lines)
            .text(" AS l JOIN ")
            .text(&f.accounts)
            .text(" AS a ON a.id = l.account WHERE l.company = ")
            .value("c00")
            .text(" AND l.account = ")
            .value(account(0, i % ACCOUNTS))
            .text(" AND l.date >= ")
            .value("2016-01-01")
            .text(" AND l.date < ")
            .value("2026-01-01")
            .text(" GROUP BY a.code");
    }
    s
}

/// The `SCAN` and `AUTOMATIC` lines of the plan, with their counts.
fn plan_flags(db: &Database, s: &Stmt) -> BTreeMap<String, usize> {
    let details: Vec<String> = db
        .read_for_tests(|conn| {
            let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {}", s.text))?;
            let rows = statement.query_map(rusqlite::params_from_iter(s.values.iter()), |row| row.get::<_, String>(3))?;
            rows.collect()
        })
        .unwrap();
    let mut flags = BTreeMap::new();
    // A scan of `json_each` reads a list that the fragment binds (more than 64 grants), not a table.
    let table_scan = |detail: &String| detail.starts_with("SCAN") && !detail.starts_with("SCAN json_each ");
    for detail in details.into_iter().filter(|detail| table_scan(detail) || detail.contains("AUTOMATIC")) {
        *flags.entry(detail).or_insert(0) += 1;
    }
    flags
}

fn assert_same_plan(db: &Database, user: &User, when: &str) {
    let rule = rule_form(db, user);
    let none = no_rule_form();
    for (name, make) in
        [("trial balance", trial_balance as fn(&Fragments) -> Stmt), ("detail", detail), ("statement", |f| statement(f, 20))]
    {
        let (with_rule, without) = (plan_flags(db, &make(&rule)), plan_flags(db, &make(&none)));
        for (detail, count) in &with_rule {
            assert!(
                without.get(detail).is_some_and(|other| other >= count),
                "{when}, {name}: the rule adds \"{detail}\"; with the rule {with_rule:?}, without {without:?}"
            );
        }
    }
}

/// The plan of the statement of `pieces` as `db.read` makes it, with its scan and its barrier.
fn read_plan(db: &Database, user: &User, pieces: &[Piece]) -> (String, Vec<String>) {
    let books = PackageName::parse("books").unwrap();
    let scope = SqlScope { package: books.clone(), access: Arc::new(PackageAccess::single(books)) };
    let rows = db.explain_once_for_tests(user, &scope, pieces, &[]).unwrap_or_else(|error| panic!("{pieces:?}: {}", error.message));
    let lines: Vec<String> = rows.iter().map(|row| serde_json::to_string(row).unwrap()).collect();
    let details = rows
        .iter()
        .map(|row| serde_json::to_value(row).unwrap()["detail"].as_str().unwrap_or_else(|| panic!("no detail: {lines:?}")).to_string())
        .collect();
    (lines.join("\n"), details)
}

fn filter(json: serde_json::Value) -> Expr {
    serde_json::from_value(json).unwrap()
}

/// A statement that can raise has a barrier, and a filter given to `read.table` still uses the index of the table: no
/// scan of `lines`. A joined table with no filter of its own is read whole, one time.
#[test]
fn a_statement_with_a_barrier_keeps_the_index_of_a_seek() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_ledger(dir.path(), true);
    fill(&db);
    let reader = ferrobase_data::test_user("u000".to_string(), "member");
    // One month: with statistics a range of almost all rows of the big company is a scan, rightly.
    let seek = serde_json::json!({ "_and": [
        { "company": { "_eq": "c00" } }, { "date": { "_gte": "2025-06-01" } }, { "date": { "_lte": "2025-06-30" } }
    ] });
    let balance = [
        Piece::Text("SELECT l.account AS account, sum(l.amount) AS total, count(*) AS n FROM ".into()),
        Piece::TableWhere(name("lines"), filter(seek)),
        Piece::Text("AS l GROUP BY l.account".into()),
    ];
    let mut statement = Vec::new();
    for i in 0..3 {
        let union = if i > 0 { "UNION ALL " } else { "" };
        let seek = serde_json::json!({ "_and": [
            { "company": { "_eq": "c00" } }, { "account": { "_eq": account(0, i) } },
            { "date": { "_gte": "2016-01-01" } }, { "date": { "_lt": "2026-01-01" } }
        ] });
        statement.extend([
            Piece::Text(format!("{union}SELECT a.code AS code, sum(l.amount) AS total FROM")),
            Piece::TableWhere(name("lines"), filter(seek)),
            Piece::Text("AS l JOIN".into()),
            Piece::Table(name("accounts")),
            Piece::Text("AS a ON a.id = l.account GROUP BY a.code".into()),
        ]);
    }
    for analyzed in [false, true] {
        if analyzed {
            db.with_writer(|conn| conn.execute_batch("ANALYZE")).unwrap().unwrap();
        }
        for (read, pieces) in [("trial balance", &balance[..]), ("statement", &statement[..])] {
            let (plan, details) = read_plan(&db, &reader, pieces);
            let lines: Vec<&String> = details.iter().filter(|line| line.starts_with("SEARCH r ") || line.starts_with("SCAN r")).collect();
            assert!(lines.iter().any(|line| line.starts_with("SEARCH r USING INDEX")), "{read}, analyzed {analyzed}: {plan}");
            // The statement also reads `accounts`, with no filter of its own; the trial balance reads only `lines`.
            if read == "trial balance" {
                assert!(lines.iter().all(|line| line.starts_with("SEARCH r USING INDEX")), "analyzed {analyzed}: {plan}");
            }
            assert!(details.iter().any(|line| line.starts_with("CO-ROUTINE") || line.starts_with("MATERIALIZE")), "{plan}");
            if read == "statement" {
                assert!(details.iter().any(|line| line == "MATERIALIZE a"), "analyzed {analyzed}: {plan}");
                assert!(details.iter().any(|line| line.contains("AUTOMATIC COVERING INDEX")), "analyzed {analyzed}: {plan}");
            }
        }
    }
}

/// A statement that cannot raise has no barrier: each fragment is read as the table itself.
#[test]
fn a_statement_that_cannot_raise_has_no_barrier() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_ledger(dir.path(), true);
    fill(&db);
    let reader = ferrobase_data::test_user("u000".to_string(), "member");
    let pieces = [
        Piece::Text("SELECT a.code AS code, l.date AS date, l.amount AS amount FROM".into()),
        Piece::Table(name("lines")),
        Piece::Text("AS l JOIN".into()),
        Piece::Table(name("accounts")),
        Piece::Text("AS a ON a.id = l.account WHERE l.company = 'c00' ORDER BY a.code, l.date".into()),
    ];
    let (plan, details) = read_plan(&db, &reader, &pieces);
    assert!(!details.iter().any(|line| line.starts_with("CO-ROUTINE") || line.starts_with("MATERIALIZE")), "{plan}");
}

/// `ledger_json` with a `branch` on `members`, `lines`, `accounts` and `entries`, and `lines` read by a member of its
/// company and its branch.
fn two_field_ledger() -> Schema {
    let mut json: serde_json::Value = serde_json::from_str(&ledger_json(true)).unwrap();
    let collections = &mut json["collections"];
    for short in ["members", "lines", "accounts", "entries"] {
        collections[short]["fields"]["branch"] = serde_json::json!({ "type": "text", "required": false });
    }
    collections["lines"]["rules"]["read"] = serde_json::json!({ "_exists": {
        "_collection": "members",
        "_on": { "company": { "_field": "company" }, "branch": { "_field": "branch" }, "user": { "_user": "id" } }
    } });
    Schema::from_compiled(&PackageName::parse("books").unwrap(), &json.to_string()).unwrap()
}

/// The plan lines of `s` that read the table of a fragment (alias `r`), and each line that has a correlated subquery.
fn fragment_lines(db: &Database, s: &Stmt) -> (Vec<String>, Vec<String>) {
    let details: Vec<String> = db
        .read_for_tests(|conn| {
            let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {}", s.text))?;
            let rows = statement.query_map(rusqlite::params_from_iter(s.values.iter()), |row| row.get::<_, String>(3))?;
            rows.collect()
        })
        .unwrap();
    let correlated = details.iter().filter(|line| line.contains("CORRELATED")).cloned().collect();
    let table = details.into_iter().filter(|line| line.starts_with("SEARCH r ") || line.starts_with("SCAN r")).collect();
    (table, correlated)
}

/// The tuple form keeps the plan of the statement with no rule, for no grant tuple, for a list of parameters and for
/// `json_each`: the fragment of `lines` is read by an index search and no subquery is correlated.
#[test]
fn the_rule_keeps_the_plan_of_no_rule_with_two_row_fields() {
    let dir = ferrobase_testlog::private_tempdir();
    let schema = two_field_ledger();
    let db = Database::open(&dir.path().join("data"), schema.clone(), Options::default()).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    fill(&db);
    let reader = ferrobase_data::test_user("u000".to_string(), "member");
    for count in [0, 1, 64, 65] {
        db.with_writer(|conn| conn.execute(r#"DELETE FROM "books_members" WHERE "user" = 'u000'"#, [])).unwrap().unwrap();
        let grants = (0..count)
            .map(|n| Insert {
                collection: "members",
                cells: vec![
                    ("id", text(format!("t{n:06}"))),
                    ("company", text(company(n % COMPANIES))),
                    ("branch", text(format!("b{n}"))),
                    ("user", text("u000")),
                ],
            })
            .collect();
        insert_all(&db, grants);
        for analyzed in [false, true] {
            if analyzed {
                db.with_writer(|conn| conn.execute_batch("ANALYZE")).unwrap().unwrap();
            }
            let when = format!("{count} tuples, analyzed {analyzed}");
            assert_same_plan(&db, &reader, &when);
            let rule = rule_form(&db, &reader);
            for s in [trial_balance(&rule), statement(&rule, 20)] {
                let (table, correlated) = fragment_lines(&db, &s);
                assert!(correlated.is_empty(), "{when}: {correlated:?}");
                assert!(!table.is_empty() && table.iter().all(|line| line.starts_with("SEARCH r USING INDEX")), "{when}: {table:?}");
            }
        }
        db.with_writer(|conn| conn.execute_batch("DELETE FROM sqlite_stat1; ANALYZE sqlite_schema")).unwrap().unwrap();
        let lines = rule_form(&db, &reader).lines;
        match count {
            0 => assert!(lines.ends_with(" WHERE (0))"), "{lines}"),
            65 => assert!(
                lines.contains(
                    r#"(+r."branch" COLLATE BINARY, +r."company" COLLATE BINARY) IN (SELECT value ->> 0, value ->> 1 FROM json_each(?"#
                ),
                "{lines}"
            ),
            _ => assert!(lines.contains(r#"+r."branch" COLLATE BINARY IS ?"#) && !lines.contains("json_each"), "{lines}"),
        }
    }
}

#[test]
fn the_rule_keeps_the_plan_of_no_rule() {
    let dir = ferrobase_testlog::private_tempdir();
    // the company of each row is required, as in the bench
    let db = open_ledger(dir.path(), true);
    fill(&db);
    // the reader of the bench: not an admin, a member of 3 companies
    let reader = ferrobase_data::test_user("u000".to_string(), "member");
    assert_same_plan(&db, &reader, "no ANALYZE");
    db.with_writer(|conn| conn.execute_batch("ANALYZE")).unwrap().unwrap();
    assert_same_plan(&db, &reader, "after ANALYZE");
    let lines = rule_form(&db, &reader).lines;
    assert!(lines.contains("(+r.\"company\" COLLATE BINARY IN (?"), "the column form: {lines}");
}
