//! The cost of the parts of a read SQL statement of server code that acts as a user (plan user-sql-read, the
//! measurement before the design). Not a test: it measures, and no test asserts its numbers.
//!
//! It makes a ledger-shaped database (`books_lines` with 500,000 lines of one company and 2,500 lines of each of 19 more
//! companies, `books_accounts`, `books_entries`, and the grant table `books_members`), and it measures each part alone:
//!
//! - SQLite prepare and step of three workloads (a trial balance, a detail read of about 50,000 rows, and a statement of
//!   about 258,000 characters with joins and grouping), for five forms of the read rule of the collections;
//! - the query plan of each form, with and without `ANALYZE`: a `SCAN` of a large table and an `AUTOMATIC` index;
//! - the build of the statement text in QuickJS, and its crossing into Rust as JSON;
//! - the assembly of 50,000 rows into JS values: JSON objects, JSON columns, and objects made natively;
//! - a streamed read of the 50,000 rows in batches, with the peak memory of the JS heap.
//!
//! The rule of each collection is "the role of the user is admin, or a row of `books_members` has the company of the row
//! and the user". The forms: `none` (no rule, the floor), `naive` (the rule as the rule compiler writes it today, in each
//! fragment), `folded` (the part that reads no row is answered one time: the user is not an admin), `in-sub` (also the
//! column form: one `IN` subquery on the grant table), and `in-list` (the grant read one time, its values bound).
//!
//! Run it in a release build: `cargo run --release -p ferrobase-js --example user_sql_bench`.
use std::error::Error;
use std::fmt::Write as _;
use std::process::Command;
use std::time::Instant;

use rquickjs::{Array, Context, Function, Object, Runtime, Value as JsValue};
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, params_from_iter};

type Res<T> = Result<T, Box<dyn Error>>;

/// The lines of the big company.
const BIG_LINES: usize = 500_000;
/// The companies, the big one included.
const COMPANIES: usize = 20;
/// The lines of each other company.
const SMALL_LINES: usize = 2_500;
/// The accounts of each company.
const ACCOUNTS: usize = 300;
/// The users; each is a member of some companies.
const USERS: usize = 400;
/// The days that the dates of the lines cover (10 years from 2016-01-01).
const DAYS: usize = 3_650;
/// The length that the `naive` form of the big statement reaches.
const BIG_TEXT: usize = 258_000;
/// The rows of a batch of the streamed read.
const BATCH: usize = 1_000;
/// The runs of each timed part; the median is printed.
const RUNS: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Form {
    None,
    Naive,
    Folded,
    InSub,
    InList,
    InListPlus,
}

const FORMS: [Form; 6] = [Form::None, Form::Naive, Form::Folded, Form::InSub, Form::InList, Form::InListPlus];

impl Form {
    fn name(self) -> &'static str {
        match self {
            Form::None => "none",
            Form::Naive => "naive",
            Form::Folded => "folded",
            Form::InSub => "in-sub",
            Form::InList => "in-list",
            Form::InListPlus => "in-list+",
        }
    }
}

/// A small deterministic random source (xorshift64*).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n).unwrap_or(1)).unwrap_or(0)
    }
}

fn date_of(day: usize) -> String {
    // A plain calendar of 12 months of 30 days is enough: the text sorts as a date does.
    let year = 2016 + day / 360;
    let month = 1 + (day % 360) / 30;
    let dom = 1 + day % 30;
    format!("{year:04}-{month:02}-{dom:02}")
}

const SCHEMA: &str = "
CREATE TABLE books_companies (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL, _seq INTEGER NOT NULL DEFAULT 0, _version INTEGER NOT NULL DEFAULT 1) STRICT;
CREATE TABLE books_members (id TEXT PRIMARY KEY NOT NULL, company TEXT NOT NULL, user TEXT NOT NULL, role TEXT NOT NULL, _seq INTEGER NOT NULL DEFAULT 0, _version INTEGER NOT NULL DEFAULT 1) STRICT;
CREATE INDEX books_members_user ON books_members (user, company);
CREATE INDEX books_members_company ON books_members (company, user);
CREATE TABLE books_accounts (id TEXT PRIMARY KEY NOT NULL, company TEXT NOT NULL, code TEXT NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL, _seq INTEGER NOT NULL DEFAULT 0, _version INTEGER NOT NULL DEFAULT 1) STRICT;
CREATE INDEX books_accounts_company ON books_accounts (company, code);
CREATE TABLE books_entries (id TEXT PRIMARY KEY NOT NULL, company TEXT NOT NULL, date TEXT NOT NULL, memo TEXT, _seq INTEGER NOT NULL DEFAULT 0, _version INTEGER NOT NULL DEFAULT 1) STRICT;
CREATE INDEX books_entries_company ON books_entries (company, date);
CREATE TABLE books_lines (id TEXT PRIMARY KEY NOT NULL, company TEXT NOT NULL, entry TEXT NOT NULL, account TEXT NOT NULL, date TEXT NOT NULL, amount INTEGER NOT NULL, memo TEXT, _seq INTEGER NOT NULL DEFAULT 0, _version INTEGER NOT NULL DEFAULT 1) STRICT;
CREATE INDEX books_lines_account ON books_lines (company, account, date);
CREATE INDEX books_lines_date ON books_lines (company, date);
CREATE INDEX books_lines_entry ON books_lines (entry);
";

fn fill(conn: &mut Connection) -> Res<()> {
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = OFF;")?;
    conn.execute_batch(SCHEMA)?;
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let tx = conn.transaction()?;
    {
        let mut company = tx.prepare("INSERT INTO books_companies (id, name) VALUES (?1, ?2)")?;
        let mut member = tx.prepare("INSERT INTO books_members (id, company, user, role) VALUES (?1, ?2, ?3, ?4)")?;
        let mut account = tx.prepare("INSERT INTO books_accounts (id, company, code, name, kind) VALUES (?1, ?2, ?3, ?4, ?5)")?;
        let mut entry = tx.prepare("INSERT INTO books_entries (id, company, date, memo) VALUES (?1, ?2, ?3, ?4)")?;
        let mut line =
            tx.prepare("INSERT INTO books_lines (id, company, entry, account, date, amount, memo) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
        let mut members = 0usize;
        for c in 0..COMPANIES {
            let cid = format!("c{c:02}");
            company.execute((&cid, format!("Company {c}")))?;
            for a in 0..ACCOUNTS {
                let kind = ["asset", "liability", "equity", "income", "expense"][a % 5];
                account.execute((format!("{cid}a{a:03}"), &cid, format!("{:04}", 1000 + a * 10), format!("Account {a}"), kind))?;
            }
            // The user `u000` (the reader of the measurement) is a member of the big company and of 2 more.
            for u in 0..USERS {
                if (u + c) % 7 == 0 || (u == 0 && c < 3) {
                    member.execute((format!("m{members:06}"), &cid, format!("u{u:03}"), "member"))?;
                    members += 1;
                }
            }
            let count = if c == 0 { BIG_LINES } else { SMALL_LINES };
            // Four lines for each entry.
            for n in 0..count / 4 {
                let day = rng.below(DAYS);
                let eid = format!("{cid}e{n:07}");
                entry.execute((&eid, &cid, date_of(day), format!("Entry {n}")))?;
                for k in 0..4 {
                    let lid = format!("{cid}l{:08}", n * 4 + k);
                    let acc = format!("{cid}a{:03}", rng.below(ACCOUNTS));
                    let amount = i64::try_from(rng.below(1_000_000)).unwrap_or(0) - 500_000;
                    line.execute((&lid, &cid, &eid, &acc, date_of(day), amount, format!("Line memo {k}")))?;
                }
            }
        }
    }
    tx.commit()?;
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    Ok(())
}

/// The reader: not an admin, the member of 3 companies.
const USER: &str = "u000";
const ROLE: &str = "member";

/// The grant read one time for the `in-list` form.
fn grant_values(conn: &Connection) -> Res<Vec<String>> {
    let mut stmt = conn.prepare("SELECT DISTINCT company FROM books_members WHERE user IS ?1 ORDER BY company")?;
    let rows = stmt.query_map([USER], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// The fragment of one collection for one form: its text and values. `memo` is hidden by a field rule
/// "role is admin or accountant", which reads no row.
fn fragment(table: &str, columns: &[&str], form: Form, grants: &[String]) -> (String, Vec<SqlValue>) {
    let mut select = String::new();
    let mut params = Vec::new();
    for (i, column) in columns.iter().enumerate() {
        if i > 0 {
            select.push_str(", ");
        }
        if *column == "memo" && table == "books_lines" {
            match form {
                Form::None => select.push_str("r.\"memo\" AS \"memo\""),
                Form::Naive => {
                    select.push_str("CASE WHEN (? IN ('admin', 'accountant')) THEN r.\"memo\" END AS \"memo\"");
                    params.push(SqlValue::Text(ROLE.into()));
                }
                // Answered one time: the user is a member, so the field is null in each row.
                Form::Folded | Form::InSub | Form::InList | Form::InListPlus => select.push_str("NULL AS \"memo\""),
            }
        } else {
            let _ = write!(select, "r.\"{column}\" AS \"{column}\"");
        }
    }
    let rule = match form {
        Form::None => String::new(),
        Form::Naive => {
            params.push(SqlValue::Text(ROLE.into()));
            params.push(SqlValue::Text(USER.into()));
            " WHERE ((? = 'admin') OR (EXISTS (SELECT 1 FROM main.\"books_members\" AS o0 WHERE o0.\"company\" COLLATE BINARY IS r.\"company\" AND o0.\"user\" COLLATE BINARY IS ?)))".to_string()
        }
        Form::Folded => {
            params.push(SqlValue::Text(USER.into()));
            " WHERE (EXISTS (SELECT 1 FROM main.\"books_members\" AS o0 WHERE o0.\"company\" COLLATE BINARY IS r.\"company\" AND o0.\"user\" COLLATE BINARY IS ?))".to_string()
        }
        Form::InSub => {
            params.push(SqlValue::Text(USER.into()));
            " WHERE (r.\"company\" IN (SELECT o0.\"company\" FROM main.\"books_members\" AS o0 WHERE o0.\"user\" COLLATE BINARY IS ?))"
                .to_string()
        }
        Form::InList => {
            let marks = vec!["?"; grants.len()].join(", ");
            params.extend(grants.iter().map(|g| SqlValue::Text(g.clone())));
            format!(" WHERE (r.\"company\" IN ({marks}))")
        }
        Form::InListPlus => {
            let marks = vec!["?"; grants.len()].join(", ");
            params.extend(grants.iter().map(|g| SqlValue::Text(g.clone())));
            format!(" WHERE (+r.\"company\" IN ({marks}))")
        }
    };
    (format!("(SELECT {select} FROM main.\"{table}\" AS r{rule})"), params)
}

const LINE_COLUMNS: &[&str] = &["id", "company", "entry", "account", "date", "amount", "memo", "_version"];
const ACCOUNT_COLUMNS: &[&str] = &["id", "company", "code", "name", "kind", "_version"];
const ENTRY_COLUMNS: &[&str] = &["id", "company", "date", "memo", "_version"];

/// A statement being built: its text and its values in order.
#[derive(Default)]
struct Stmt {
    text: String,
    params: Vec<SqlValue>,
}

impl Stmt {
    fn text(&mut self, text: &str) -> &mut Self {
        self.text.push_str(text);
        self
    }

    fn value(&mut self, value: impl Into<String>) -> &mut Self {
        self.text.push('?');
        self.params.push(SqlValue::Text(value.into()));
        self
    }

    fn fragment(&mut self, (text, params): &(String, Vec<SqlValue>)) -> &mut Self {
        self.text.push_str(text);
        self.params.extend(params.iter().cloned());
        self
    }
}

struct Fragments {
    lines: (String, Vec<SqlValue>),
    accounts: (String, Vec<SqlValue>),
    entries: (String, Vec<SqlValue>),
}

fn fragments(form: Form, grants: &[String]) -> Fragments {
    Fragments {
        lines: fragment("books_lines", LINE_COLUMNS, form, grants),
        accounts: fragment("books_accounts", ACCOUNT_COLUMNS, form, grants),
        entries: fragment("books_entries", ENTRY_COLUMNS, form, grants),
    }
}

fn trial_balance(f: &Fragments) -> Stmt {
    let mut s = Stmt::default();
    s.text("SELECT l.account AS account, sum(l.amount) AS total, count(*) AS n FROM ")
        .fragment(&f.lines)
        .text(" AS l WHERE l.company = ")
        .value("c00")
        .text(" AND l.date <= ")
        .value("2025-06-30")
        .text(" GROUP BY l.account");
    s
}

fn detail(f: &Fragments) -> Stmt {
    let mut s = Stmt::default();
    s.text(
        "SELECT a.code AS code, a.name AS name, l.date AS date, l.amount AS amount, l.memo AS memo, e.memo AS entry_memo, l.id AS id FROM ",
    )
    .fragment(&f.lines)
    .text(" AS l JOIN ")
    .fragment(&f.accounts)
    .text(" AS a ON a.id = l.account JOIN ")
    .fragment(&f.entries)
    .text(" AS e ON e.id = l.entry WHERE l.company = ")
    .value("c00")
    .text(" AND l.date >= ")
    .value("2020-01-01")
    .text(" AND l.date < ")
    .value("2021-01-01")
    .text(" ORDER BY a.code, l.date, l.id");
    s
}

fn big_block(s: &mut Stmt, f: &Fragments, i: usize) {
    s.text("SELECT ")
        .value(format!("s{i}"))
        .text(" AS section, a.code AS code, a.name AS name, sum(l.amount) AS total, count(*) AS n FROM ")
        .fragment(&f.lines)
        .text(" AS l JOIN ")
        .fragment(&f.accounts)
        .text(" AS a ON a.id = l.account WHERE l.company = ")
        .value("c00")
        .text(" AND l.account = ")
        .value(format!("c00a{:03}", i % ACCOUNTS))
        .text(" AND l.date >= ")
        .value("2016-01-01")
        .text(" AND l.date < ")
        .value("2026-01-01")
        .text(" GROUP BY a.code");
}

fn big(f: &Fragments, blocks: usize) -> Stmt {
    let mut s = Stmt::default();
    for i in 0..blocks {
        if i > 0 {
            s.text("\nUNION ALL\n");
        }
        big_block(&mut s, f, i);
    }
    s
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied().unwrap_or(f64::NAN)
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

/// The median milliseconds of the prepare and of the step (all rows read, nothing kept), and the row count.
fn time_statement(conn: &Connection, s: &Stmt) -> Res<(f64, f64, usize)> {
    let mut prepares = Vec::new();
    let mut steps = Vec::new();
    let mut count = 0;
    for _ in 0..RUNS {
        let start = Instant::now();
        let mut stmt = conn.prepare(&s.text)?;
        prepares.push(ms(start));
        let start = Instant::now();
        let mut rows = stmt.query(params_from_iter(s.params.iter()))?;
        count = 0;
        while let Some(row) = rows.next()? {
            let _ = row.get_ref(0)?;
            count += 1;
        }
        steps.push(ms(start));
    }
    Ok((median(prepares), median(steps), count))
}

/// The `SCAN` and `AUTOMATIC` lines of the plan.
fn plan_flags(conn: &Connection, s: &Stmt) -> Res<Vec<String>> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {}", s.text))?;
    let mut rows = stmt.query(params_from_iter(s.params.iter()))?;
    let mut flags = std::collections::BTreeSet::new();
    while let Some(row) = rows.next()? {
        let detail: String = row.get(3)?;
        if detail.starts_with("SCAN") || detail.contains("AUTOMATIC") {
            flags.insert(detail);
        }
    }
    Ok(flags.into_iter().collect())
}

fn full_plan(conn: &Connection, s: &Stmt) -> Res<Vec<String>> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {}", s.text))?;
    let mut rows = stmt.query(params_from_iter(s.params.iter()))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row.get::<_, String>(3)?);
    }
    Ok(out)
}

fn json_of(column: &str, value: ValueRef<'_>) -> serde_json::Value {
    let _ = column;
    match value {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(i) => serde_json::Value::from(i),
        ValueRef::Real(r) => serde_json::Value::from(r),
        ValueRef::Text(t) => serde_json::Value::from(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(_) => serde_json::Value::Null,
    }
}

/// The rows of the detail read as owned values, for the assembly parts.
fn detail_rows(conn: &Connection, s: &Stmt) -> Res<(Vec<String>, Vec<Vec<SqlValue>>)> {
    let mut stmt = conn.prepare(&s.text)?;
    let names: Vec<String> = stmt.column_names().iter().map(|n| (*n).to_string()).collect();
    let mut rows = stmt.query(params_from_iter(s.params.iter()))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut values = Vec::with_capacity(names.len());
        for i in 0..names.len() {
            values.push(SqlValue::from(row.get_ref(i)?));
        }
        out.push(values);
    }
    Ok((names, out))
}

fn json_objects(names: &[String], rows: &[Vec<SqlValue>]) -> Res<String> {
    let mut list = Vec::with_capacity(rows.len());
    for row in rows {
        let mut map = serde_json::Map::new();
        for (name, value) in names.iter().zip(row) {
            map.insert(name.clone(), json_of(name, ValueRef::from(value)));
        }
        list.push(serde_json::Value::Object(map));
    }
    Ok(serde_json::to_string(&serde_json::json!({ "rows": list }))?)
}

fn json_columns(names: &[String], rows: &[Vec<SqlValue>]) -> Res<String> {
    let list: Vec<serde_json::Value> = rows
        .iter()
        .map(|row| serde_json::Value::Array(names.iter().zip(row).map(|(n, v)| json_of(n, ValueRef::from(v))).collect()))
        .collect();
    Ok(serde_json::to_string(&serde_json::json!({ "columns": names, "rows": list }))?)
}

fn rss_kib() -> u64 {
    let pid = std::process::id().to_string();
    Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

/// The builder of `read.sql` in JS, as the design has it: a fragment holds its text parts and its values; a table is a
/// reference that Rust expands; the send flattens to pieces (text, value markers, table references) and JSON.
const BUILDER: &str = r#"
const REF = Symbol('ref')
class Frag { constructor(s, v) { this.s = s; this.v = v } }
globalThis.sql = (s, ...v) => new Frag(s, v)
globalThis.table = (name) => Object.freeze({ [REF]: 1, t: name })
globalThis.join = (list, sep) => {
    const parts = ['']
    for (let i = 1; i < list.length; i++) parts.push(sep)
    parts.push('')
    return list.length === 0 ? new Frag([''], []) : new Frag(parts, list)
}
function flatten(f, pieces, params) {
    for (let i = 0; i < f.s.length; i++) {
        if (f.s[i] !== '') pieces.push(f.s[i])
        if (i < f.v.length) {
            const x = f.v[i]
            if (x instanceof Frag) flatten(x, pieces, params)
            else if (x !== null && typeof x === 'object' && x[REF] === 1) pieces.push({ t: x.t })
            else { pieces.push({ p: params.length }); params.push(x) }
        }
    }
}
globalThis.buildBig = (blocks) => {
    const L = table('books/lines')
    const A = table('books/accounts')
    const list = []
    for (let i = 0; i < blocks; i++) {
        const acc = 'c00a' + String(i % 300).padStart(3, '0')
        list.push(sql`SELECT ${'s' + i} AS section, a.code AS code, a.name AS name, sum(l.amount) AS total, count(*) AS n FROM ${L} AS l JOIN ${A} AS a ON a.id = l.account WHERE l.company = ${'c00'} AND l.account = ${acc} AND l.date >= ${'2016-01-01'} AND l.date < ${'2026-01-01'} GROUP BY a.code`)
    }
    const pieces = []
    const params = []
    flatten(join(list, '\nUNION ALL\n'), pieces, params)
    return JSON.stringify({ pieces, params })
}
globalThis.consume = (text) => {
    const rows = JSON.parse(text).rows
    let total = 0
    for (let i = 0; i < rows.length; i++) total += rows[i].amount
    return total
}
globalThis.consumeColumns = (text) => {
    const answer = JSON.parse(text)
    const names = answer.columns
    const out = []
    for (let i = 0; i < answer.rows.length; i++) {
        const row = answer.rows[i]
        const o = {}
        for (let k = 0; k < names.length; k++) o[names[k]] = row[k]
        out.push(o)
    }
    let total = 0
    for (let i = 0; i < out.length; i++) total += out[i].amount
    return total
}
globalThis.sum = (rows) => {
    let total = 0
    for (let i = 0; i < rows.length; i++) total += rows[i].amount
    return total
}
"#;

/// The pieces that JS sends, made into the text and the values with the fragments of Rust.
fn assemble(json: &str, f: &Fragments) -> Res<Stmt> {
    let message: serde_json::Value = serde_json::from_str(json)?;
    let pieces = message.get("pieces").and_then(serde_json::Value::as_array).ok_or("no pieces")?;
    let params = message.get("params").and_then(serde_json::Value::as_array).ok_or("no params")?;
    let mut s = Stmt::default();
    for piece in pieces {
        match piece {
            serde_json::Value::String(text) => {
                s.text(text);
            }
            serde_json::Value::Object(map) => {
                if let Some(serde_json::Value::String(name)) = map.get("t") {
                    let fragment = if name == "books/lines" { &f.lines } else { &f.accounts };
                    s.fragment(fragment);
                } else if let Some(index) = map.get("p").and_then(serde_json::Value::as_u64) {
                    let value = params.get(usize::try_from(index)?).ok_or("bad index")?;
                    let value = match value {
                        serde_json::Value::String(t) => SqlValue::Text(t.clone()),
                        serde_json::Value::Number(n) => n.as_i64().map_or(SqlValue::Real(n.as_f64().unwrap_or(0.0)), SqlValue::Integer),
                        _ => SqlValue::Null,
                    };
                    s.text.push('?');
                    s.params.push(value);
                }
            }
            _ => return Err("a bad piece".into()),
        }
    }
    Ok(s)
}

#[expect(clippy::too_many_lines, reason = "one measurement, in the order of its report")]
fn main() -> Res<()> {
    let dir = ferrobase_testlog::private_tempdir();
    let path = dir.path().join("bench.db");
    let start = Instant::now();
    let mut conn = ferrobase_data::connection::open(&path)?;
    fill(&mut conn)?;
    println!("fill: {:.0} ms, file {} MiB", ms(start), std::fs::metadata(&path)?.len() / 1_048_576);
    drop(conn);
    let conn = ferrobase_data::connection::open(&path)?;
    conn.execute_batch("PRAGMA query_only = ON;")?;
    let grants = grant_values(&conn)?;
    println!("grants of {USER}: {grants:?}");

    // The block count: the naive form reaches BIG_TEXT.
    let naive = fragments(Form::Naive, &grants);
    let mut blocks = 1;
    while big(&naive, blocks).text.len() < BIG_TEXT {
        blocks += 1;
    }
    println!("big statement: {blocks} blocks");

    println!("\n== SQLite: prepare and step (median of {RUNS}, ms)");
    println!("{:<8} {:>22} {:>22} {:>30}", "form", "trial balance p/s", "detail p/s (rows)", "big p/s (chars, values)");
    for analyzed in [false, true] {
        if analyzed {
            let w = ferrobase_data::connection::open(&path)?;
            let start = Instant::now();
            w.execute_batch("ANALYZE")?;
            println!("-- after ANALYZE ({:.0} ms)", ms(start));
            drop(w);
        }
        let conn = ferrobase_data::connection::open(&path)?;
        for form in FORMS {
            let f = fragments(form, &grants);
            let (tp, ts, _) = time_statement(&conn, &trial_balance(&f))?;
            let (dp, ds, dn) = time_statement(&conn, &detail(&f))?;
            let b = big(&f, blocks);
            let (bp, bs, _) = time_statement(&conn, &b)?;
            println!(
                "{:<8} {:>10.2} / {:>8.1} {:>8.2} / {:>6.1} ({dn}) {:>8.1} / {:>7.1} ({}, {})",
                form.name(),
                tp,
                ts,
                dp,
                ds,
                bp,
                bs,
                b.text.len(),
                b.params.len()
            );
        }
        println!("plans (SCAN or AUTOMATIC lines):");
        for form in FORMS {
            let f = fragments(form, &grants);
            let mut all = std::collections::BTreeSet::new();
            for s in [trial_balance(&f), detail(&f), big(&f, 3)] {
                all.extend(plan_flags(&conn, &s)?);
            }
            println!("  {:<8} {:?}", form.name(), all);
            println!("           trial balance plan: {:?}", full_plan(&conn, &trial_balance(&f))?);
        }
    }

    // The cost of the rule answered one time: one read of the grant, as `in-list` needs it.
    let mut times = Vec::new();
    for _ in 0..RUNS {
        let start = Instant::now();
        let _ = grant_values(&conn)?;
        times.push(ms(start));
    }
    println!("\ngrant read one time (in-list): {:.3} ms", median(times));

    println!("\n== QuickJS: text build and crossing");
    let rt = Runtime::new()?;
    let ctx = Context::full(&rt)?;
    let folded = fragments(Form::InSub, &grants);
    ctx.with(|ctx| -> Res<()> {
        ctx.eval::<(), _>(BUILDER)?;
        let build: Function = ctx.globals().get("buildBig")?;
        let mut builds = Vec::new();
        let mut assembles = Vec::new();
        let mut text = String::new();
        for _ in 0..RUNS {
            let start = Instant::now();
            text = build.call((blocks,))?;
            builds.push(ms(start));
            let start = Instant::now();
            let s = assemble(&text, &folded)?;
            assembles.push(ms(start));
            if s.text.is_empty() {
                return Err("empty".into());
            }
        }
        let s = assemble(&text, &folded)?;
        println!("JS build of {blocks} blocks + JSON.stringify: {:.1} ms; message {} bytes", median(builds), text.len());
        println!(
            "Rust parse + assemble with in-sub fragments: {:.1} ms; text {} chars, {} values",
            median(assembles),
            s.text.len(),
            s.params.len()
        );
        Ok(())
    })?;

    println!("\n== Row assembly: the detail read");
    let (names, rows) = detail_rows(&conn, &detail(&folded))?;
    println!("rows: {} x {} columns", rows.len(), names.len());
    let mut objects_rust = Vec::new();
    let mut objects_js = Vec::new();
    let mut columns_rust = Vec::new();
    let mut columns_js = Vec::new();
    let mut native = Vec::new();
    let mut heap_objects = 0;
    let mut heap_native = 0;
    let mut bytes_objects = 0;
    let mut bytes_columns = 0;
    for _ in 0..RUNS {
        let start = Instant::now();
        let text = json_objects(&names, &rows)?;
        objects_rust.push(ms(start));
        bytes_objects = text.len();
        let rt = Runtime::new()?;
        let ctx = Context::full(&rt)?;
        ctx.with(|ctx| ctx.eval::<(), _>(BUILDER))?;
        let base = rt.memory_usage().memory_used_size;
        ctx.with(|ctx| -> Res<()> {
            let start = Instant::now();
            let parsed = ctx.json_parse(text.clone())?;
            objects_js.push(ms(start));
            ctx.globals().set("keep", parsed)?;
            Ok(())
        })?;
        heap_objects = rt.memory_usage().memory_used_size - base;
        let start = Instant::now();
        let text = json_columns(&names, &rows)?;
        columns_rust.push(ms(start));
        bytes_columns = text.len();
        ctx.with(|ctx| -> Res<()> {
            let consume: Function = ctx.globals().get("consumeColumns")?;
            let start = Instant::now();
            let _: f64 = consume.call((text,))?;
            columns_js.push(ms(start));
            Ok(())
        })?;
        let rt = Runtime::new()?;
        let ctx = Context::full(&rt)?;
        let base = rt.memory_usage().memory_used_size;
        ctx.with(|ctx| -> Res<()> {
            let start = Instant::now();
            let atoms = names.iter().map(|n| rquickjs::Atom::from_str(ctx.clone(), n)).collect::<Result<Vec<_>, _>>()?;
            let list = Array::new(ctx.clone())?;
            for (i, row) in rows.iter().enumerate() {
                let object = Object::new(ctx.clone())?;
                for (atom, value) in atoms.iter().zip(row) {
                    let value = match value {
                        SqlValue::Null | SqlValue::Blob(_) => JsValue::new_null(ctx.clone()),
                        SqlValue::Integer(n) => match i32::try_from(*n) {
                            Ok(small) => JsValue::new_int(ctx.clone(), small),
                            #[expect(clippy::cast_precision_loss, reason = "the measurement only")]
                            Err(_) => JsValue::new_float(ctx.clone(), *n as f64),
                        },
                        SqlValue::Real(r) => JsValue::new_float(ctx.clone(), *r),
                        SqlValue::Text(t) => rquickjs::String::from_str(ctx.clone(), t)?.into_value(),
                    };
                    object.set(atom.clone(), value)?;
                }
                list.set(i, object)?;
            }
            native.push(ms(start));
            ctx.globals().set("keep", list)?;
            Ok(())
        })?;
        heap_native = rt.memory_usage().memory_used_size - base;
    }
    println!(
        "JSON objects: Rust {:.1} ms ({} bytes) + JS JSON.parse {:.1} ms; JS heap of the rows {} KiB",
        median(objects_rust),
        bytes_objects,
        median(objects_js),
        heap_objects / 1024
    );
    println!(
        "JSON columns: Rust {:.1} ms ({} bytes) + JS parse and make objects {:.1} ms",
        median(columns_rust),
        bytes_columns,
        median(columns_js)
    );
    println!("native objects (rquickjs, no JSON): {:.1} ms; JS heap {} KiB", median(native), heap_native / 1024);

    println!("\n== Streamed read of the detail statement, batches of {BATCH}");
    let rt = Runtime::new()?;
    let ctx = Context::full(&rt)?;
    let rss_before = rss_kib();
    let mut stream_times = Vec::new();
    let mut peak_heap = 0;
    ctx.with(|ctx| ctx.eval::<(), _>(BUILDER))?;
    let d = detail(&folded);
    let send = |text: String| -> Res<f64> {
        ctx.with(|ctx| -> Res<f64> {
            let consume: Function = ctx.globals().get("consume")?;
            Ok(consume.call((text,))?)
        })
    };
    for _ in 0..RUNS {
        let start = Instant::now();
        let mut stmt = conn.prepare(&d.text)?;
        let names: Vec<String> = stmt.column_names().iter().map(|n| (*n).to_string()).collect();
        let mut cursor = stmt.query(params_from_iter(d.params.iter()))?;
        let mut batch: Vec<serde_json::Value> = Vec::with_capacity(BATCH);
        let mut total = 0.0;
        while let Some(row) = cursor.next()? {
            let mut map = serde_json::Map::new();
            for (i, name) in names.iter().enumerate() {
                map.insert(name.clone(), json_of(name, row.get_ref(i)?));
            }
            batch.push(serde_json::Value::Object(map));
            if batch.len() == BATCH {
                let text = serde_json::to_string(&serde_json::json!({ "rows": batch }))?;
                batch.clear();
                total += send(text)?;
                peak_heap = peak_heap.max(rt.memory_usage().memory_used_size);
            }
        }
        if !batch.is_empty() {
            let text = serde_json::to_string(&serde_json::json!({ "rows": batch }))?;
            total += send(text)?;
        }
        stream_times.push(ms(start));
        if total.is_nan() {
            return Err("nan".into());
        }
    }
    println!(
        "stream: {:.1} ms for {} rows (prepare + step + JSON + JS); peak JS heap {} KiB; RSS {} -> {} KiB",
        median(stream_times),
        rows.len(),
        peak_heap / 1024,
        rss_before,
        rss_kib()
    );
    println!("process RSS at the end: {} KiB", rss_kib());
    Ok(())
}
