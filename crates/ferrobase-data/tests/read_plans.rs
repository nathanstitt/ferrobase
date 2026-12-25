//! The fragment keeps the plan of the same statement with no rule (design 4 and 9 of plan user-sql-read): with the
//! ledger of the bench (20,000 lines, most of them in one company), the plan of a trial balance, a detail read and a
//! statement of 20 blocks has no `SCAN` and no `AUTOMATIC` index that the no-rule form lacks, before and after
//! `ANALYZE`. The unary `+` of the column form is what keeps it: without it, statistics turn an index search into a scan.
use std::collections::BTreeMap;

use ferrobase_data::{Database, SqlValue, User, Value};

use crate::read_fragment::{Insert, insert_all, name, open_ledger};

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
    for detail in details.into_iter().filter(|detail| detail.starts_with("SCAN") || detail.contains("AUTOMATIC")) {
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
