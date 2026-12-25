//! The release measurement of `ctx.db.read` (plan user-sql-read, Task 13): SQL reads as a user through the real API. Not a
//! test: it measures, and no test asserts its numbers.
//!
//! It makes the ledger of `user_sql_bench` (500,000 lines of the big company and 2,500 lines of each of 19 more) in a real
//! `Database`, with the tables as collections of the package `books` and their read rules: a user reads the rows of the
//! companies of which it is a member, and `memo` of a line has a field rule "role is admin or accountant". A `Pool` runs
//! one route for each workload, and the caller is a member of the big company, so the rules apply:
//!
//! - the report run: a trial balance and a balance sheet in one `ctx.db.read` (bar 1 s);
//! - the four long runs: General Ledger, Trial Balance, Balance Sheet and Transaction Detail (bar 2 s each);
//! - an export of about 50,000 rows by `read.stream`, made into CSV text in JS (bar 5 s).
//!
//! For each workload it prints the time of the route (the call and the read of the whole body) beside its bar, the row
//! count, and the parts: the SQL step in Rust alone (`read_once_for_tests`: assembly, prepare, step and the rows, with
//! the rules), the JSON text of those rows in Rust, the step of the same SQL with no rule on a plain connection, and,
//! measured in JS, the wait for the answers of the read, the JS work and the `JSON.stringify` of the rows. The load
//! average of the machine is printed before and after each workload. The large results (General Ledger, Transaction
//! Detail, the export) stream from `read.stream` to the body of the answer.
//!
//! The Rust-alone read runs under the limit of `db.transaction` (`read_once_for_tests`), so the database gets 30 s for
//! it (the default budget of a read statement); the reads of the routes keep their default limits.
//!
//! Run it in a release build: `cargo run --release -p ferrobase-js --features test-support --example user_read_e2e`.
use std::collections::BTreeMap;
use std::error::Error;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrobase_data::{
    CollectionName, Database, Durability, HookLimits, Options, PackageAccess, PackageName, Peers, Piece, Schema, SqlScope, SqlValue,
    test_id,
};
use ferrobase_js::{
    Bundle, Pool, PoolSettings, RouteIdentity, RouteLimits, RouteLookup, RouteRequest, RouteResponse, RouteResponseBody,
    default_server_sessions,
};
use rusqlite::Connection;
use serde_json::Value as Json;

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
/// The timed runs of each route.
const RUNS: usize = 3;

/// The bars of the owner, in ms.
const REPORT_BAR: f64 = 1_000.0;
const LONG_BAR: f64 = 2_000.0;
const EXPORT_BAR: f64 = 5_000.0;

/// `members` (a user in a company), `accounts`, `entries` and `lines`, with the indexes of the bench. A user reads the
/// rows of its companies; `memo` of a line is for an admin or an accountant.
const BOOKS: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "members": {
            "fields": { "company": { "type": "text", "required": true }, "member": { "type": "text", "required": true } },
            "indexes": [{ "fields": ["member", "company"], "unique": false }, { "fields": ["company", "member"], "unique": false }],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "accounts": {
            "fields": {
                "company": { "type": "text", "required": true },
                "code": { "type": "text", "required": true },
                "name": { "type": "text", "required": true },
                "kind": { "type": "text", "required": true }
            },
            "indexes": [{ "fields": ["company", "code"], "unique": false }],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "member": { "_user": "id" }, "company": { "_field": "company" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "entries": {
            "fields": {
                "company": { "type": "text", "required": true },
                "date": { "type": "text", "required": true },
                "memo": { "type": "text", "required": false }
            },
            "indexes": [{ "fields": ["company", "date"], "unique": false }],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "member": { "_user": "id" }, "company": { "_field": "company" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "lines": {
            "fields": {
                "company": { "type": "text", "required": true },
                "entry": { "type": "text", "required": true },
                "account": { "type": "text", "required": true },
                "date": { "type": "text", "required": true },
                "amount": { "type": "int", "required": true },
                "memo": { "type": "text", "required": false, "read": { "_user": { "role": { "_in": ["admin", "accountant"] } } } }
            },
            "indexes": [
                { "fields": ["company", "account", "date"], "unique": false },
                { "fields": ["company", "date"], "unique": false },
                { "fields": ["entry"], "unique": false }
            ],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "member": { "_user": "id" }, "company": { "_field": "company" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

/// A small deterministic random source (xorshift64*), the one of the bench.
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

fn package() -> Res<PackageName> {
    Ok(PackageName::parse("books")?)
}

fn schema() -> Res<Schema> {
    let core = include_str!("../../ferrobase/core/schema.compiled.json").replace("\"$managerRoles\"", "\"manager\"");
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &core)?;
    schema.merge(Schema::from_compiled(&package()?, BOOKS)?)?;
    schema.validate()?;
    Ok(schema)
}

fn ddl(schema: &Schema) -> Res<String> {
    let mut all = Vec::new();
    for name in schema.collections.keys() {
        all.extend(ferrobase_migrate::create_statements(schema, &name.table())?);
    }
    Ok(all.join("\n"))
}

/// The rows of the bench, with ids of `test_id` (users `u000`.., companies `c00`..). The reader `u000` is a member of the
/// big company `c00` and of 2 more.
fn fill(conn: &mut Connection) -> rusqlite::Result<usize> {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let tx = conn.transaction()?;
    let mut lines = 0;
    {
        let mut member = tx.prepare(r#"INSERT INTO "books_members" ("id", "company", "member") VALUES (?1, ?2, ?3)"#)?;
        let mut account =
            tx.prepare(r#"INSERT INTO "books_accounts" ("id", "company", "code", "name", "kind") VALUES (?1, ?2, ?3, ?4, ?5)"#)?;
        let mut entry = tx.prepare(r#"INSERT INTO "books_entries" ("id", "company", "date", "memo") VALUES (?1, ?2, ?3, ?4)"#)?;
        let mut line = tx.prepare(
            r#"INSERT INTO "books_lines" ("id", "company", "entry", "account", "date", "amount", "memo") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"#,
        )?;
        let mut members = 0usize;
        for c in 0..COMPANIES {
            let cid = test_id(&format!("c{c:02}"));
            for a in 0..ACCOUNTS {
                let kind = ["asset", "liability", "equity", "income", "expense"][a % 5];
                let code = format!("{:04}", 1000 + a * 10);
                account.execute((test_id(&format!("c{c:02}a{a:03}")), &cid, code, format!("Account {a}"), kind))?;
            }
            for u in 0..USERS {
                if (u + c) % 7 == 0 || (u == 0 && c < 3) {
                    member.execute((test_id(&format!("m{members:06}")), &cid, test_id(&format!("u{u:03}"))))?;
                    members += 1;
                }
            }
            let count = if c == 0 { BIG_LINES } else { SMALL_LINES };
            // Four lines for each entry.
            for n in 0..count / 4 {
                let day = rng.below(DAYS);
                let eid = test_id(&format!("c{c:02}e{n:07}"));
                entry.execute((&eid, &cid, date_of(day), format!("Entry {n}")))?;
                for k in 0..4 {
                    let lid = test_id(&format!("c{c:02}l{:08}", n * 4 + k));
                    let acc = test_id(&format!("c{c:02}a{:03}", rng.below(ACCOUNTS)));
                    let amount = i64::try_from(rng.below(1_000_000)).unwrap_or(0) - 500_000;
                    line.execute((&lid, &cid, &eid, &acc, date_of(day), amount, format!("Line memo {k}")))?;
                    lines += 1;
                }
            }
        }
    }
    tx.commit()?;
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    Ok(lines)
}

/// A part of a statement: SQL text, a bound value, or the table of a collection (`read.table`). One list makes both the
/// `read.sql` template of the route and the pieces of the Rust read, so the two run the same statement.
enum Part {
    Text(&'static str),
    Value(&'static str),
    Table(&'static str),
}

use Part::{Table, Text, Value};

/// The trial balance: the debit, the credit and the balance of each account as of a date, with its code and name.
const TRIAL_BALANCE: &[Part] = &[
    Text(
        "SELECT a.code AS code, a.name AS name, t.debit AS debit, t.credit AS credit, t.balance AS balance, t.n AS n FROM \
         (SELECT l.account AS account, sum(CASE WHEN l.amount > 0 THEN l.amount ELSE 0 END) AS debit, \
         sum(CASE WHEN l.amount < 0 THEN -l.amount ELSE 0 END) AS credit, sum(l.amount) AS balance, count(*) AS n FROM ",
    ),
    Table("books/lines"),
    Text(" AS l WHERE l.company = "),
    Value("c00"),
    Text(" AND l.date <= "),
    Value("2025-06-30"),
    Text(" GROUP BY l.account) AS t JOIN "),
    Table("books/accounts"),
    Text(" AS a ON a.id = t.account ORDER BY a.code"),
];

/// The balance sheet: the balance of each account type as of a date.
const BALANCE_SHEET: &[Part] = &[
    Text(
        "SELECT a.kind AS kind, sum(t.balance) AS balance, sum(t.n) AS n FROM (SELECT l.account AS account, sum(l.amount) AS balance, count(*) AS n FROM ",
    ),
    Table("books/lines"),
    Text(" AS l WHERE l.company = "),
    Value("c00"),
    Text(" AND l.date <= "),
    Value("2025-06-30"),
    Text(" GROUP BY l.account) AS t JOIN "),
    Table("books/accounts"),
    Text(" AS a ON a.id = t.account GROUP BY a.kind ORDER BY a.kind"),
];

/// The general ledger of 2020: the lines of each account by date, with the running balance of the account from its first
/// line (a window over every line up to the end of the period, so the balance holds the opening balance).
const GENERAL_LEDGER: &[Part] = &[
    Text(
        "SELECT a.code AS code, a.name AS name, g.date AS date, g.amount AS amount, g.balance AS balance, g.id AS id FROM (SELECT l.id AS id, l.account AS account, l.date AS date, l.amount AS amount, sum(l.amount) OVER (PARTITION BY l.account ORDER BY l.date, l.id) AS balance FROM ",
    ),
    Table("books/lines"),
    Text(" AS l WHERE l.company = "),
    Value("c00"),
    Text(" AND l.date < "),
    Value("2021-01-01"),
    Text(") AS g JOIN "),
    Table("books/accounts"),
    Text(" AS a ON a.id = g.account WHERE g.date >= "),
    Value("2020-01-01"),
    Text(" ORDER BY a.code, g.date, g.id"),
];

/// The transaction detail of 2020: each line with its account and its entry (the detail read of the bench).
const TRANSACTION_DETAIL: &[Part] = &[
    Text(
        "SELECT a.code AS code, a.name AS name, l.date AS date, l.amount AS amount, l.memo AS memo, e.memo AS entry_memo, l.id AS id FROM ",
    ),
    Table("books/lines"),
    Text(" AS l JOIN "),
    Table("books/accounts"),
    Text(" AS a ON a.id = l.account JOIN "),
    Table("books/entries"),
    Text(" AS e ON e.id = l.entry WHERE l.company = "),
    Value("c00"),
    Text(" AND l.date >= "),
    Value("2020-01-01"),
    Text(" AND l.date < "),
    Value("2021-01-01"),
    Text(" ORDER BY a.code, l.date, l.id"),
];

/// The value of a part: a company short name is its `test_id`.
fn value_of(text: &str) -> String {
    if text.starts_with('c') { test_id(text) } else { text.to_string() }
}

/// The `read.sql` template of `parts`, as JS text of a function of `read`.
fn js_statement(parts: &[Part]) -> Res<String> {
    let mut out = String::from("(read) => read.sql`");
    for part in parts {
        match part {
            Text(text) => {
                if text.contains('`') || text.contains("${") || text.contains('\\') {
                    return Err(format!("a text that a template cannot hold: {text}").into());
                }
                out.push_str(text);
            }
            Value(value) => out.push_str(&format!("${{{}}}", Json::from(value_of(value)))),
            Table(collection) => out.push_str(&format!("${{read.table('{collection}')}}")),
        }
    }
    out.push('`');
    Ok(out)
}

/// The pieces and the values of `parts`, for `Database::read_once_for_tests`.
fn rust_statement(parts: &[Part]) -> Res<(Vec<Piece>, Vec<SqlValue>)> {
    let mut pieces = Vec::new();
    let mut values = Vec::new();
    for part in parts {
        match part {
            Text(text) => pieces.push(Piece::Text((*text).to_string())),
            Value(value) => {
                pieces.push(Piece::Value(values.len()));
                values.push(SqlValue::Text(value_of(value)));
            }
            Table(collection) => pieces.push(Piece::Table(CollectionName::parse(collection)?)),
        }
    }
    Ok((pieces, values))
}

/// The plain SQL of `parts` with no rule (each table read whole, as the `none` form of the bench), and its values.
fn raw_statement(parts: &[Part]) -> (String, Vec<SqlValue>) {
    let mut text = String::new();
    let mut values = Vec::new();
    for part in parts {
        match part {
            Text(part) => text.push_str(part),
            Value(value) => {
                values.push(SqlValue::Text(value_of(value)));
                text.push_str(&format!("?{}", values.len()));
            }
            Table(collection) => text.push_str(&format!("main.\"{}\"", collection.replace('/', "_"))),
        }
    }
    (text, values)
}

/// The routes. The last line of each body is `#timing ` and the JSON of the parts of the call in ms, measured in JS:
/// `wait` (the answers of the read: the request, the SQL step, the JSON of Rust and its `JSON.parse`), `js` (the work
/// of the route on the rows, the encode of the body included), `json` (the `JSON.stringify` of the rows), and `rows`.
/// A large result streams to the body: the read stays open while the body is pulled, one batch for each pull, so the
/// call never holds all the rows (the JS heap of 48,788 rows is 23 MiB, and a call has 16 MiB).
fn bundle_code() -> Res<String> {
    Ok(format!(
        r#"import {{ routes }} from 'ferrobase:server'
const TB = {tb}
const BS = {bs}
const GL = {gl}
const TD = {td}
const now = () => Date.now()
const encoder = new TextEncoder()
const trailer = (timing) => '\n#timing ' + JSON.stringify(timing)
const newTiming = () => ({{ wait: 0, js: 0, json: 0, rows: 0 }})
// A failure answers 500 with its text, so that the measurement shows it.
const shown = (handler) => async (request, ctx) => {{
    try {{
        return await handler(request, ctx)
    }} catch (error) {{
        return new Response(`${{error && error.code}}: ${{error && error.message}}\n${{error && error.stack}}`, {{ status: 500 }})
    }}
}}

// The report run: the trial balance and the balance sheet in one read.
routes.get('/report', shown(async (request, ctx) => {{
    const timing = newTiming()
    const out = await ctx.db.read(async (read) => {{
        const start = now()
        const tb = await read.all(TB(read))
        const bs = await read.all(BS(read))
        timing.wait = now() - start
        return {{ tb, bs }}
    }})
    timing.rows = out.tb.length + out.bs.length
    const start = now()
    const body = JSON.stringify(out)
    timing.json = now() - start
    return new Response(body + trailer(timing), {{ headers: {{ 'content-type': 'application/json' }} }})
}}))

// A long run with read.all: the rows as the JSON body.
const all = (make) => shown(async (request, ctx) => {{
    const timing = newTiming()
    const rows = await ctx.db.read(async (read) => {{
        const start = now()
        const rows = await read.all(make(read))
        timing.wait = now() - start
        return rows
    }})
    timing.rows = rows.length
    const start = now()
    const body = JSON.stringify(rows)
    timing.json = now() - start
    return new Response(body + trailer(timing), {{ headers: {{ 'content-type': 'application/json' }} }})
}})
routes.get('/tb', all(TB))
routes.get('/bs', all(BS))

// A body that streams the rows of `make`: `encode(batch, timing)` gives the text of a batch, `last()` the text after
// the last batch.
const streamed = (ctx, make, encode, last, type) => {{
    const timing = newTiming()
    let iterator = null
    let failure = null
    let opened
    const isOpen = new Promise((resolve) => {{ opened = resolve }})
    let finish
    const finished = new Promise((resolve) => {{ finish = resolve }})
    const reading = ctx.db.read(async (read) => {{
        iterator = read.stream(make(read), {{ batch: 1000 }})[Symbol.asyncIterator]()
        opened()
        await finished
    }}).catch((error) => {{
        failure = error
        opened()
    }})
    const body = new ReadableStream({{
        async pull(controller) {{
            await isOpen
            if (failure !== null) throw failure
            try {{
                const mark = now()
                const step = await iterator.next()
                const got = now()
                timing.wait += got - mark
                if (step.done) {{
                    finish()
                    await reading
                    if (failure !== null) throw failure
                    controller.enqueue(encoder.encode(last() + trailer(timing)))
                    controller.close()
                    return
                }}
                timing.rows += step.value.length
                const text = encode(step.value, timing)
                const start = now()
                controller.enqueue(encoder.encode(text))
                timing.js += now() - start
            }} catch (error) {{
                finish()
                throw error
            }}
        }},
        cancel() {{
            finish()
        }},
    }})
    return new Response(body, {{ headers: {{ 'content-type': type }} }})
}}

// A long run with read.stream: the rows as one JSON array, batch by batch.
const json = (make) => shown(async (request, ctx) => {{
    let first = true
    const encode = (batch, timing) => {{
        const start = now()
        let text = ''
        if (batch.length > 0) {{
            text = (first ? '[' : ',') + JSON.stringify(batch).slice(1, -1)
            first = false
        }}
        timing.json += now() - start
        return text
    }}
    return streamed(ctx, make, encode, () => (first ? '[]' : ']'), 'application/json')
}})
routes.get('/gl', json(GL))
routes.get('/td', json(TD))

// The export: the rows of the transaction detail as CSV text, made in JS batch by batch.
const QUOTE = /[",\r\n]/
const cell = (value) => {{
    if (value === null || value === undefined) return ''
    const text = String(value)
    return QUOTE.test(text) ? '"' + text.replaceAll('"', '""') + '"' : text
}}
routes.get('/export', shown(async (request, ctx) => {{
    let columns = null
    const encode = (batch, timing) => {{
        const start = now()
        const lines = []
        if (columns === null && batch.length > 0) {{
            columns = Object.keys(batch[0])
            lines.push(columns.map(cell).join(','))
        }}
        for (const row of batch) {{
            const cells = []
            for (const column of columns) cells.push(cell(row[column]))
            lines.push(cells.join(','))
        }}
        const text = lines.length > 0 ? lines.join('\r\n') + '\r\n' : ''
        timing.js += now() - start
        return text
    }}
    return streamed(ctx, TD, encode, () => '', 'text/csv')
}}))
"#,
        tb = js_statement(TRIAL_BALANCE)?,
        bs = js_statement(BALANCE_SHEET)?,
        gl = js_statement(GENERAL_LEDGER)?,
        td = js_statement(TRANSACTION_DETAIL)?,
    ))
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

fn load_average() -> String {
    Command::new("sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map_or_else(|| "unknown".to_string(), |text| text.trim().to_string())
}

async fn read_body(body: RouteResponseBody) -> Res<Vec<u8>> {
    Ok(match body {
        RouteResponseBody::Empty => Vec::new(),
        RouteResponseBody::Bytes(bytes) => bytes.to_vec(),
        RouteResponseBody::Stream(mut chunks) => {
            let mut all = Vec::new();
            while let Some(chunk) = chunks.recv().await {
                all.extend_from_slice(&chunk?);
            }
            all
        }
    })
}

/// One timed route call: the ms of the call and of the read of the whole body, the bytes of the data, and the parts.
struct Call {
    total: f64,
    bytes: usize,
    timing: Json,
}

struct Server {
    /// A plain connection to the file of `db`, for the SQL step with no rule.
    raw: Connection,
    db: Arc<Database>,
    pool: Arc<Pool>,
    runtime: tokio::runtime::Runtime,
    caller: RouteIdentity,
}

impl Server {
    fn call(&self, path: &str) -> Res<Call> {
        let matched = match self.pool.find_route("books", "GET", path) {
            RouteLookup::Found(found) => found,
            other => return Err(format!("GET {path} finds no route: {other:?}").into()),
        };
        let request = RouteRequest {
            matched,
            method: "GET".to_string(),
            url: format!("https://app.test{path}"),
            headers: Vec::new(),
            caller: Some(self.caller.clone()),
            client: None,
            body: None,
            request_id: "request-1".to_string(),
            session_slot: None,
        };
        // The call limit of a route by default (`PoolSettings::call_limit`), and its wall backstop.
        let limits = RouteLimits {
            call: Duration::from_secs(10),
            call_wall: Duration::from_secs(30),
            stream_call: Duration::from_secs(10),
            wait: Duration::ZERO,
        };
        let pool = self.pool.clone();
        let start = Instant::now();
        let body = self.runtime.block_on(async move {
            let answer: Res<Vec<u8>> = match pool.route(request, limits).await {
                RouteResponse::Head { status: 200, body, .. } => Ok(read_body(body).await?),
                RouteResponse::Head { status, body, .. } => {
                    Err(format!("the status {status}: {}", String::from_utf8_lossy(&read_body(body).await?)).into())
                }
                RouteResponse::Error { status, code, message, .. } => Err(format!("an error answer: {status} {code}: {message}").into()),
            };
            answer
        })?;
        let total = ms(start);
        let text = std::str::from_utf8(&body)?;
        let (data, timing) = text.rsplit_once("\n#timing ").ok_or("no #timing line")?;
        Ok(Call { total, bytes: data.len(), timing: serde_json::from_str(timing)? })
    }

    /// The SQL step of the plain SQL of `parts` with no rule (prepare and step, nothing kept): its ms and the row count.
    fn raw_step(&self, parts: &[Part]) -> Res<(f64, usize)> {
        let (text, values) = raw_statement(parts);
        let start = Instant::now();
        let mut statement = self.raw.prepare(&text)?;
        let mut rows = statement.query(rusqlite::params_from_iter(values.iter()))?;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            let _ = row.get_ref(0)?;
            count += 1;
        }
        Ok((ms(start), count))
    }

    /// The query plan of the statement of `parts` as the caller (`read_once_for_tests` with `EXPLAIN QUERY PLAN`): the
    /// `detail` of each line.
    fn plan(&self, parts: &[Part]) -> Res<Vec<String>> {
        let (pieces, values) = rust_statement(parts)?;
        let scope = SqlScope { package: package()?, access: Arc::new(access()?) };
        let rows =
            self.db.explain_once_for_tests(&self.caller.user, &scope, &pieces, &values).map_err(|error| format!("the plan: {error:?}"))?;
        Ok(rows.iter().filter_map(|row| row.get("detail").and_then(Json::as_str).map(str::to_string)).collect())
    }

    /// The SQL step of `parts` in Rust alone, and the JSON text of its rows: their ms and the row count.
    fn rust_parts(&self, parts: &[Part]) -> Res<(f64, f64, usize)> {
        let (pieces, values) = rust_statement(parts)?;
        let scope = SqlScope { package: package()?, access: Arc::new(access()?) };
        let start = Instant::now();
        let rows =
            self.db.read_once_for_tests(&self.caller.user, &scope, &pieces, &values).map_err(|error| format!("the read: {error:?}"))?;
        let sql = ms(start);
        let start = Instant::now();
        let text = serde_json::to_string(&rows)?;
        let json = ms(start);
        if text.is_empty() {
            return Err("no JSON".into());
        }
        Ok((sql, json, rows.len()))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.db.shutdown();
    }
}

fn access() -> Res<PackageAccess> {
    Ok(PackageAccess::new(BTreeMap::from([(package()?, Peers::default())])))
}

fn number(timing: &Json, key: &str) -> f64 {
    timing.get(key).and_then(Json::as_f64).unwrap_or(f64::NAN)
}

/// Runs the route `path` `RUNS` times and prints each time beside `bar`, with the parts of each run.
fn measure(server: &Server, label: &str, path: &str, bar: f64, sql: &[&[Part]]) -> Res<()> {
    println!("\n== {label} (GET {path}), bar {bar:.0} ms; load before: {}", load_average());
    for parts in sql {
        match server.rust_parts(parts) {
            Ok((sql_ms, json_ms, rows)) => println!("  Rust alone: SQL step {sql_ms:.1} ms, JSON of the rows {json_ms:.1} ms, {rows} rows"),
            Err(error) => println!("  Rust alone: FAILED: {error}"),
        }
        match server.plan(parts) {
            Ok(plan) => println!("  plan as the caller: {}", plan.join(" | ")),
            Err(error) => println!("  plan: FAILED: {error}"),
        }
        match server.raw_step(parts) {
            Ok((sql_ms, rows)) => println!("  SQLite with no rule (plain connection): step {sql_ms:.1} ms, {rows} rows"),
            Err(error) => println!("  SQLite with no rule: FAILED: {error}"),
        }
    }
    for run in 1..=RUNS {
        let start = Instant::now();
        let call = match server.call(path) {
            Ok(call) => call,
            Err(error) => {
                println!("  run {run}: FAILED after {:.1} ms: {error}", ms(start));
                continue;
            }
        };
        let t = &call.timing;
        let verdict = if call.total <= bar { "within" } else { "MISSED" };
        println!(
            "  run {run}: {:.1} ms / bar {bar:.0} ms: {verdict}; rows {}; body {} bytes; JS parts: wait {:.0}, js {:.0}, json {:.0} ms",
            call.total,
            number(t, "rows"),
            call.bytes,
            number(t, "wait"),
            number(t, "js"),
            number(t, "json"),
        );
    }
    println!("  load after: {}", load_average());
    Ok(())
}

fn main() -> Res<()> {
    println!("load at the start: {}", load_average());
    let schema = Arc::new(schema()?);
    let mut bundle = Bundle::single(package()?, bundle_code()?, None, "user-read-e2e");
    bundle.access = access()?;
    let settings =
        PoolSettings { write_runtimes: 2, shared_threads: 1, server_sessions: default_server_sessions(2), ..PoolSettings::default() };
    let pool = Pool::start(bundle, schema.clone(), settings)?;
    let dir = ferrobase_testlog::private_tempdir();
    let path = dir.path().join("data");
    // The Rust-alone parts run under the limit of `db.transaction` (`read_once_for_tests`), 1 s by default: on a loaded
    // machine the SQL step alone can pass it, so it gets the default budget of a read statement (30 s). The reads of the
    // routes keep their own limits.
    let hook_limits = HookLimits { db_transaction: Duration::from_secs(30), ..HookLimits::default() };
    let options = Options { durability: Durability::Off, hook_limits, ..Options::default() };
    let db = Database::open(&path, (*schema).clone(), options)?;
    let ddl = ddl(&schema)?;
    let start = Instant::now();
    let lines = db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| fill(conn)))??;
    println!("fill: {lines} lines in {:.0} ms", ms(start));
    // The daily `PRAGMA optimize` of a database in use (ruling 15): the statistics that a real book has.
    let report = db.optimize_now()?;
    println!(
        "optimize: {} tables analyzed, sqlite_stat1 rows {} -> {}, {:.0} ms",
        report.tables_analyzed,
        report.stat_rows_before,
        report.stat_rows_after,
        report.duration.as_secs_f64() * 1000.0
    );
    let db = Arc::new(db);
    pool.attach(db.clone());
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let user = ferrobase_data::test_user(test_id("u000"), "member");
    let caller = RouteIdentity { user, scopes: None, mark: None, session: None, recheck: None };
    let raw = ferrobase_data::connection::open(path.join("data.sqlite"))?;
    raw.execute_batch("PRAGMA query_only = ON;")?;
    let server = Server { raw, db, pool, runtime, caller };

    measure(&server, "report run: trial balance + balance sheet in one read", "/report", REPORT_BAR, &[TRIAL_BALANCE, BALANCE_SHEET])?;
    measure(&server, "long run: General Ledger (read.stream)", "/gl", LONG_BAR, &[GENERAL_LEDGER])?;
    measure(&server, "long run: Trial Balance (read.all)", "/tb", LONG_BAR, &[TRIAL_BALANCE])?;
    measure(&server, "long run: Balance Sheet (read.all)", "/bs", LONG_BAR, &[BALANCE_SHEET])?;
    measure(&server, "long run: Transaction Detail (read.stream)", "/td", LONG_BAR, &[TRANSACTION_DETAIL])?;
    measure(&server, "export: Transaction Detail as CSV (read.stream)", "/export", EXPORT_BAR, &[TRANSACTION_DETAIL])?;

    // The package index variant: the same ledger with a covering index on lines, (company, account, date, amount), which
    // the trial balance and the balance sheet can read with no read of the table. A package declares it in its schema;
    // here the writer adds the same b-tree to the data that exists, with the name of the canonical DDL, and the
    // statistics are made again.
    let start = Instant::now();
    server.db.with_writer(|conn| {
        conn.execute_batch(
            r#"CREATE INDEX "ix_books_lines:company,account,date,amount" ON "books_lines" ("company", "account", "date", "amount");"#,
        )
    })??;
    println!("\npackage index variant: covering index (company, account, date, amount) made in {:.0} ms", ms(start));
    let report = server.db.optimize_now()?;
    println!("package index variant: optimize: {} tables analyzed, sqlite_stat1 rows {}", report.tables_analyzed, report.stat_rows_after);
    measure(
        &server,
        "package index variant: report run: trial balance + balance sheet in one read",
        "/report",
        REPORT_BAR,
        &[TRIAL_BALANCE, BALANCE_SHEET],
    )?;
    measure(&server, "package index variant: long run: Trial Balance (read.all)", "/tb", LONG_BAR, &[TRIAL_BALANCE])?;
    measure(&server, "package index variant: long run: Balance Sheet (read.all)", "/bs", LONG_BAR, &[BALANCE_SHEET])?;
    Ok(())
}
