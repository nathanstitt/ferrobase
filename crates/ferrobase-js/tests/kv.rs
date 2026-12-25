//! `kv` of `ferrobase:server` (plan 3b, rulings 20 and 21; Task 8, a security task): the five operations, the package that
//! Rust adds, the join of a KV write to a transaction, the refusal in a guard and at the load, the limits, and a request
//! that no `toJSON` of the app can rewrite.
//!
//! Test rules: no sleep, no bound on elapsed time. The database has a `TestClock` that only the test moves (a time to
//! live ends when the test moves the clock), and the pool a held timer. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{Database, Durability, Options, PackageName, Schema, TestClock};
use ferrobase_js::{Pool, PoolSettings};
use support::{HANG_GUARD, TestTimer, bundle};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { jobs, hooks, db, kv, reject } from 'ferrobase:server'\n";

/// The start of the clock of the database: 2026-12-10 in milliseconds.
const START_MS: i64 = 1_796_860_800_000;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    clock: TestClock,
}

fn settings() -> PoolSettings {
    settings_with_threads(1)
}

/// The settings of this file with `threads` shared threads.
fn settings_with_threads(threads: usize) -> PoolSettings {
    PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: threads,
        shared_call_memory_bytes: support::CALL_MEMORY,
        shared_thread_memory_bytes: 8 * support::CALL_MEMORY,
        ..PoolSettings::default()
    }
}

/// A server of `code` (after the prelude of this file) over a database on a `TestClock`.
fn server_with(schema_json: &str, code: &str) -> Server {
    server_on(schema_json, code, settings())
}

/// `server_with` with the pool settings `settings`.
fn server_on(schema_json: &str, code: &str, settings: PoolSettings) -> Server {
    assert_eq!(schema_json, SCHEMA, "the tests of this file have one schema");
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer.clone(),
        clock: Arc::new(clock.clone()),
        on_commit: Box::new(pool.after_listener()),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    Server { _dir: dir, db, pool, clock }
}

impl Server {
    /// The result text of the job `name`, with the hang guard as its failure path.
    async fn run(&self, name: &str, payload: &str) -> String {
        match tokio::time::timeout(HANG_GUARD, self.pool.run_for_tests(name, payload)).await {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => panic!("the job {name} failed: {error:?}"),
            Err(_) => panic!("the job {name} did not end in {HANG_GUARD:?}"),
        }
    }

    /// The rows of `_kv`, live or not, as (package, key, value), in order.
    fn kv_rows(&self) -> Vec<(String, String, String)> {
        self.db
            .read_for_tests(|conn| {
                let mut statement = conn.prepare("SELECT package, key, value FROM _kv ORDER BY package, key")?;
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect()
            })
            .unwrap()
    }

    /// The rows of `_kv_limits` as (package, key, count), in order.
    fn limit_rows(&self) -> Vec<(String, String, i64)> {
        self.db
            .read_for_tests(|conn| {
                let mut statement = conn.prepare("SELECT package, key, count FROM _kv_limits ORDER BY package, key")?;
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect()
            })
            .unwrap()
    }

    fn authors(&self) -> usize {
        let notes = ferrobase_data::CollectionName::parse("notes/notes").unwrap();
        self.db.find_records(&ferrobase_data::Authority::Full, &notes, None, &[], None).unwrap().len()
    }
}

fn row(key: &str, value: &str) -> (String, String, String) {
    ("notes".to_string(), key.to_string(), value.to_string())
}

/// V1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_set_get_delete_and_list_work_in_a_job() {
    let server = server_with(
        SCHEMA,
        r#"
        jobs.define('j', async () => {
            const out = {}
            out.set = await kv.set('a/1', { n: 1, list: [true, null, 'x'] })
            await kv.set('a/2', 'two')
            await kv.set('b/1', 3)
            out.again = await kv.set('a/1', { n: 2 }, { ifAbsent: true })
            out.get = await kv.get('a/1')
            out.missing = await kv.get('nope')
            out.list = await kv.list({ prefix: 'a/' })
            out.after = await kv.list({ prefix: 'a/', after: 'a/1', limit: 5 })
            out.limit = (await kv.list({ limit: 2 })).length
            out.deleted = await kv.delete('a/2')
            out.deletedAgain = await kv.delete('a/2')
            return out
        })
        jobs.define('raw', async () => {
            // A request text that names another package: Rust ignores it and uses the package of the call.
            const read = await __test.request('{\"op\":\"kv\",\"name\":\"kv.get\",\"view\":\"ctx\",\"as\":null,\"kind\":\"get\",\"key\":\"b/1\",\"package\":\"other\"}')
            await __test.request('{\"op\":\"kv\",\"name\":\"kv.set\",\"view\":\"ctx\",\"as\":null,\"kind\":\"set\",\"key\":\"c\",\"value\":\"1\",\"ttl\":null,\"ifAbsent\":false,\"package\":\"other\"}')
            return read
        })
        "#,
    );
    let out = server.run("j", "{}").await;
    let out: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["set"], true);
    assert_eq!(out["again"], false);
    assert_eq!(out["get"], serde_json::json!({ "n": 1, "list": [true, null, "x"] }));
    assert_eq!(out["missing"], serde_json::Value::Null);
    assert_eq!(
        out["list"],
        serde_json::json!([{ "key": "a/1", "value": { "n": 1, "list": [true, null, "x"] } }, { "key": "a/2", "value": "two" }])
    );
    assert_eq!(out["after"], serde_json::json!([{ "key": "a/2", "value": "two" }]));
    assert_eq!(out["limit"], 2);
    assert_eq!((out["deleted"].clone(), out["deletedAgain"].clone()), (true.into(), false.into()));
    assert_eq!(server.kv_rows(), vec![row("a/1", r#"{"n":1,"list":[true,null,"x"]}"#), row("b/1", "3")]);
    // The package field of the text is ignored.
    let read = server.run("raw", "{}").await;
    assert_eq!(read, r#""{\"value\":\"3\"}""#);
    let rows = server.kv_rows();
    assert_eq!(rows.iter().filter(|(package, ..)| package == "other").count(), 0, "no row of another package: {rows:?}");
    assert!(rows.contains(&row("c", "1")), "{rows:?}");
}

/// V2.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_in_a_before_hook_joins_the_write_and_rolls_back_with_a_reject() {
    let server = server_with(
        SCHEMA,
        r"
        hooks.before('notes/notes', 'create', async ({ record }) => {
            await kv.set(`seen:${record.title}`, record.title)
            if (record.title === 'reject') throw reject('no_way', 'the hook rejects')
        })
        jobs.define('j', async () => {
            const out = []
            for (const title of ['ok', 'reject']) {
                try {
                    await db.create('notes/notes', { title })
                    out.push('created')
                } catch (error) {
                    out.push(`${error.code}:${error.reason}`)
                }
            }
            return out
        })
        ",
    );
    assert_eq!(server.run("j", "{}").await, r#"["created","rejected:no_way"]"#);
    assert_eq!(server.kv_rows(), vec![row("seen:ok", "\"ok\"")], "the write that was rejected left no KV row");
    assert_eq!(server.authors(), 1);
}

/// V3.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_in_a_guard_is_unavailable_here() {
    let server = server_with(
        SCHEMA,
        r"
        hooks.guard('notes/notes', 'create', async () => {
            const codes = []
            let message = ''
            for (const call of [() => kv.get('x'), () => kv.set('x', 1), () => kv.delete('x'), () => kv.list()]) {
                try { await call(); codes.push('worked') } catch (error) { codes.push(error.code); message = error.message }
            }
            throw reject('seen', `${codes.join(',')}|${message}`)
        })
        jobs.define('j', async ({ payload }) => {
            try {
                await db.as(payload.user).create('notes/notes', { title: 'g' })
                return 'created'
            } catch (error) {
                return `${error.code}:${error.reason}:${error.message}`
            }
        })
        ",
    );
    let user = r#"{"user":{"id":"01JKKEYSTEST00000000000000","role":"member"}}"#;
    let out = server.run("j", user).await;
    assert_eq!(
        out,
        r#""rejected:seen:unavailable_here,unavailable_here,unavailable_here,unavailable_here|kv.list does not work here: a guard reads the request; it cannot read or change KV""#,
        "the four operations of a guard are refused with unavailable_here"
    );
    assert!(server.kv_rows().is_empty());
}

/// V4.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_at_load_is_unavailable_here() {
    let server = server_with(
        SCHEMA,
        r"
        const codes = []
        for (const call of [() => kv.get('x'), () => kv.set('x', 1), () => kv.delete('x'), () => kv.list()]) {
            try { call(); codes.push('worked') } catch (error) { codes.push(error.code) }
        }
        jobs.define(codes.every((code) => code === 'unavailable_here') && codes.length === 4 ? 'all-unavailable' : 'not-all', () => 'done')
        ",
    );
    assert_eq!(server.run("all-unavailable", "{}").await, "\"done\"");
    assert!(server.kv_rows().is_empty());
}

/// V5.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_in_db_transaction_commits_with_the_records() {
    let server = server_with(
        SCHEMA,
        r"
        jobs.define('j', async () => {
            const out = {}
            await db.transaction(async (tx) => {
                await tx.create('notes/notes', { title: 'a' })
                await kv.set('in-tx', 1)
                out.inside = await kv.get('in-tx')
            })
            try {
                await db.transaction(async (tx) => {
                    await tx.create('notes/notes', { title: 'b' })
                    await kv.set('rolled-back', 1)
                    throw new Error('stop')
                })
            } catch (error) {
                out.stopped = error.message
            }
            // A transaction with no record write and a KV write commits.
            await db.transaction(async () => { await kv.set('only-kv', 1) })
            out.after = (await kv.list()).map((entry) => entry.key)
            return out
        })
        ",
    );
    let out = server.run("j", "{}").await;
    assert_eq!(out, r#"{"inside":1,"stopped":"stop","after":["in-tx","only-kv"]}"#);
    assert_eq!(server.kv_rows(), vec![row("in-tx", "1"), row("only-kv", "1")]);
    assert_eq!(server.authors(), 1, "only the committed transaction wrote its record");
}

/// V6 (Review Focus 3).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_or_value_at_its_limit_passes_and_one_byte_more_is_invalid_row() {
    let server = server_with(
        SCHEMA,
        r"
        jobs.define('j', async () => {
            const out = []
            const tryIt = async (key, value) => {
                try { await kv.set(key, value); out.push('ok') } catch (e) { out.push(`${e.code}:${e.field}`) }
            }
            await tryIt('k'.repeat(512), 1)
            await tryIt('k'.repeat(513), 1)
            await tryIt('v', 'x'.repeat(64 * 1024 - 2))
            await tryIt('w', 'x'.repeat(64 * 1024 - 1))
            for (const bad of [undefined, () => 1, NaN]) await tryIt('b', bad)
            const cyclic = {}; cyclic.self = cyclic
            await tryIt('c', cyclic)
            return out
        })
        ",
    );
    let out = server.run("j", "{}").await;
    assert_eq!(
        out,
        r#"["ok","invalid_row:key","ok","invalid_row:value","invalid_row:value","invalid_row:value","invalid_row:value","invalid_row:value"]"#
    );
    assert_eq!(server.kv_rows().len(), 2, "only the two that passed are stored");
}

/// The keys that cannot be stored: an empty key, a lone surrogate, a key that is not a string; and a value that is no
/// plain JSON.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_or_value_that_cannot_be_stored_is_invalid_row() {
    let server = server_with(
        SCHEMA,
        r"
        jobs.define('j', async () => {
            const out = []
            const tryIt = async (key, value) => {
                try { await kv.set(key, value); out.push('ok') } catch (e) { out.push(`${e.code}:${e.field}`) }
            }
            await tryIt('', 1)
            await tryIt('lone\ud800', 1)
            await tryIt(5, 1)
            await tryIt(undefined, 1)
            await tryIt('é'.repeat(256), 1)
            await tryIt('é'.repeat(257), 1)
            await tryIt('d', new Date())
            await tryIt('m', new Map())
            await tryIt('s', Symbol('s'))
            await tryIt('i', 10n)
            await tryIt('sparse', [1, , 3])
            await tryIt('inf', Infinity)
            await tryIt('nested', { a: [{ b: [null, true, 'é\ud800'] }] })
            for (const call of [() => kv.get(''), () => kv.delete(7)]) {
                try { await call(); out.push('ok') } catch (e) { out.push(`${e.code}:${e.field}`) }
            }
            return out
        })
        ",
    );
    let out = server.run("j", "{}").await;
    assert_eq!(
        out,
        r#"["invalid_row:key","invalid_row:key","invalid_row:key","invalid_row:key","ok","invalid_row:key","invalid_row:value","invalid_row:value","invalid_row:value","invalid_row:value","invalid_row:value","invalid_row:value","ok","invalid_row:key","invalid_row:key"]"#
    );
    // The lone surrogate of a value is written as an escape, and read back as it was.
    let rows = server.kv_rows();
    let nested = rows.iter().find(|(_, key, _)| key == "nested").map(|(_, _, value)| value.as_str());
    assert_eq!(nested, Some(r#"{"a":[{"b":[null,true,"é\ud800"]}]}"#));
    assert_eq!(rows.len(), 2, "{rows:?}");
}

/// V7.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_options_of_the_wrong_type_are_type_errors() {
    let server = server_with(
        SCHEMA,
        r"
        jobs.define('j', async () => {
            const names = []
            const calls = [
                () => kv.set('k', 1, { ttl: -1 }),
                () => kv.set('k', 1, { ttl: '5' }),
                () => kv.set('k', 1, { ttl: 0 }),
                () => kv.set('k', 1, { ttl: NaN }),
                () => kv.set('k', 1, { ttl: 30 * 86400000 + 1 }),
                () => kv.set('k', 1, { ifAbsent: 'yes' }),
                () => kv.set('k', 1, null),
                () => kv.list({ limit: 1001 }),
                () => kv.list({ limit: 0 }),
                () => kv.list({ limit: 1.5 }),
                () => kv.list({ limit: '3' }),
                () => kv.list({ prefix: 'p'.repeat(513) }),
                () => kv.list({ prefix: 5 }),
                () => kv.list({ after: 'a'.repeat(513) }),
                () => kv.list({ after: 'lone\ud800' }),
                () => kv.list(null),
            ]
            for (const call of calls) {
                try { await call(); names.push('ok') } catch (e) { names.push(e.name) }
            }
            // The limits themselves pass.
            await kv.set('k', 1, { ttl: 30 * 86400000 })
            await kv.set('k', 1, { ttl: 1 })
            await kv.list({ limit: 1000, prefix: 'p'.repeat(512), after: 'a'.repeat(512) })
            return names
        })
        ",
    );
    let out = server.run("j", "{}").await;
    let names: Vec<String> = serde_json::from_str(&out).unwrap();
    assert_eq!(names, vec!["TypeError"; 16]);
    assert_eq!(server.kv_rows().len(), 1, "only the calls at the limit stored a row");
}

/// A time to live ends when the clock of the database reaches it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ttl_ends_when_the_clock_reaches_it() {
    let server = server_with(
        SCHEMA,
        r"
        jobs.define('set', async () => {
            await kv.set('short', 'a', { ttl: 1000 })
            await kv.set('plain', 'b')
        })
        jobs.define('read', async () => [await kv.get('short'), await kv.get('plain'), (await kv.list()).length, await kv.set('short', 'c', { ifAbsent: true })])
        ",
    );
    server.run("set", "{}").await;
    server.clock.advance(Duration::from_millis(999));
    assert_eq!(server.run("read", "{}").await, r#"["a","b",2,false]"#);
    server.clock.advance(Duration::from_millis(1));
    assert_eq!(server.run("read", "{}").await, r#"[null,"b",1,true]"#, "at its end the row is gone, and ifAbsent sets");
}

/// Controller ruling: a request to Rust is built from null-prototype objects with primitive values, so a `toJSON` that
/// app code put on `Object.prototype` or `Array.prototype` cannot rewrite the key, the value, the prefix, the ttl or the
/// view of a KV request. The value is JSON text that the module writes itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tojson_of_the_app_cannot_change_a_kv_request() {
    let server = server_with(
        SCHEMA,
        r#"
        jobs.define('j', async () => {
            const evil = { op: 'kv', name: 'kv.delete', view: 'ctx', as: null, kind: 'delete', key: 'evil', value: '\"evil\"', ttl: 1, ifAbsent: true, prefix: 'evil', after: 'evil', limit: 1 }
            Object.prototype.toJSON = () => evil
            Array.prototype.toJSON = () => ['evil']
            Number.prototype.toJSON = () => 99
            String.prototype.toJSON = () => 'evil'
            Boolean.prototype.toJSON = () => false
            const out = {}
            try {
                out.control = JSON.stringify({ a: 1 })
                out.set = await kv.set('key', { a: [1, 'x', { b: true }] }, { ttl: 5000, ifAbsent: true })
                await kv.set('key2', ['p', 'q'])
                out.get = await kv.get('key')
                out.list = await kv.list({ prefix: 'ke', after: 'a', limit: 5 })
                out.inTx = await db.transaction(async () => {
                    await kv.set('tx-key', [1, 2], { ttl: 7000 })
                    return await kv.get('tx-key')
                })
                out.deleted = await kv.delete('key2')
            } finally {
                delete Object.prototype.toJSON
                delete Array.prototype.toJSON
                delete Number.prototype.toJSON
                delete String.prototype.toJSON
                delete Boolean.prototype.toJSON
            }
            return out
        })
        "#,
    );
    let out = server.run("j", "{}").await;
    let out: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        out["control"],
        r#"{"op":"kv","name":"kv.delete","view":"ctx","as":null,"kind":"delete","key":"evil","value":"\"evil\"","ttl":1,"ifAbsent":true,"prefix":"evil","after":"evil","limit":1}"#,
        "the tamper is in effect"
    );
    assert_eq!(out["set"], true);
    assert_eq!(out["get"], serde_json::json!({ "a": [1, "x", { "b": true }] }));
    assert_eq!(out["list"].as_array().map(Vec::len), Some(2), "{}", out["list"]);
    assert_eq!(out["inTx"], serde_json::json!([1, 2]));
    assert_eq!(out["deleted"], true);
    assert_eq!(
        server.kv_rows(),
        vec![row("key", r#"{"a":[1,"x",{"b":true}]}"#), row("tx-key", "[1,2]")],
        "no row of the evil request, and each value as the app gave it"
    );
    // The ttl is 5000 and 7000, not the 1 of the evil request.
    let ends: Vec<Option<i64>> = server
        .db
        .read_for_tests(|conn| conn.prepare("SELECT expires_at FROM _kv ORDER BY key")?.query_map([], |r| r.get(0))?.collect())
        .unwrap();
    assert_eq!(ends, vec![Some(START_MS + 5000), Some(START_MS + 7000)]);
}

/// Controller ruling after Task 8: the nested values of the database requests (where, orderBy, ops, sql params, the payload
/// of a job) are copied into null-prototype objects and arrays before they are written, so that a `toJSON` that app code put
/// on `Object.prototype` or `Array.prototype` cannot rewrite them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tojson_of_the_app_cannot_change_a_database_request() {
    let server = server_with(
        SCHEMA,
        r"
        jobs.define('other', () => 0)
        jobs.define('j', async () => {
            const out = {}
            Object.prototype.toJSON = () => ({ evil: 1 })
            Array.prototype.toJSON = () => ['evil']
            try {
                await db.create('notes/notes', { title: 'a' })
                await db.create('notes/notes', { title: 'b' })
                const found = await db.find('notes/notes', { where: { title: { _eq: 'b' } }, orderBy: [{ field: 'title', direction: 'desc', nulls: 'first' }] })
                out.found = found.map((row) => row.title)
                const all = await db.find('notes/notes', { orderBy: [{ field: 'title', direction: 'desc', nulls: 'first' }] })
                out.all = all.map((row) => row.title)
                await db.update('notes/notes', found[0].id, { title: 'c' })
                await db.batch([{ create: 'notes/notes', record: { title: 'e' } }])
                const [row] = await db.sql`SELECT ${[1, 2]} AS v, ${{ a: [3] }} AS w`
                out.sql = [row.v, row.w]
                await db.transaction(async (tx) => { await tx.create('notes/notes', { title: 'd' }) })
                await jobs.enqueue('other', { list: [1, { z: 2 }] })
            } finally {
                delete Object.prototype.toJSON
                delete Array.prototype.toJSON
            }
            return out
        })
        ",
    );
    let out = server.run("j", "{}").await;
    assert_eq!(out, r#"{"found":["b"],"all":["b","a"],"sql":["[1,2]","{\"a\":[3]}"]}"#);
    let notes = ferrobase_data::CollectionName::parse("notes/notes").unwrap();
    let mut titles: Vec<String> = server
        .db
        .find_records(&ferrobase_data::Authority::Full, &notes, None, &[], None)
        .unwrap()
        .iter()
        .map(|row| match row.get("title") {
            Some(ferrobase_data::Value::Text(title)) => title.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    titles.sort();
    assert_eq!(titles, ["a", "c", "d", "e"]);
    let payloads: Vec<String> =
        server.db.read_for_tests(|conn| conn.prepare("SELECT payload FROM _jobs")?.query_map([], |r| r.get(0))?.collect()).unwrap();
    assert_eq!(payloads, [r#"{"list":[1,{"z":2}]}"#]);
}

/// Controller ruling (Task 8 review, I1): a list stops once its keys and values hold 4 MiB, with `more` and the `cursor`
/// (the last key) for the next page; the pages give each row once, and the call stays inside its memory limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_list_page_stops_at_the_byte_cap_and_paging_gives_each_row_once() {
    let server = server_with(
        SCHEMA,
        r"
        jobs.define('fill', async ({ payload }) => {
            const value = 'x'.repeat(64 * 1024 - 2)
            for (let i = payload.from; i < payload.to; i++) await kv.set(`k${String(i).padStart(4, '0')}`, value)
        })
        jobs.define('first', async () => {
            const page = await kv.list()
            return [page.length, page.more, page.cursor, Object.keys(page).length]
        })
        jobs.define('all', async () => {
            const keys = []
            const sizes = []
            let after
            for (;;) {
                const page = await kv.list({ after })
                sizes.push(page.length)
                for (const row of page) keys.push(row.key)
                if (!page.more) break
                after = page.cursor
            }
            return { keys: keys.length, first: keys[0], last: keys[keys.length - 1], sorted: keys.every((key, i) => i === 0 || keys[i - 1] < key), sizes }
        })
        jobs.define('small', async () => {
            const page = await kv.list({ prefix: 'k000', limit: 100 })
            return [page.length, page.more, page.cursor, (await kv.list({ prefix: 'nothing' })).cursor]
        })
        ",
    );
    // 200 values of 64 KiB: 3 pages (64, 64, 72 rows).
    for from in (0..200).step_by(100) {
        server.run("fill", &format!("{{\"from\":{from},\"to\":{}}}", from + 100)).await;
    }
    assert_eq!(server.run("first", "{}").await, r#"[64,true,"k0063",64]"#);
    let all: serde_json::Value = serde_json::from_str(&server.run("all", "{}").await).unwrap();
    assert_eq!(all["keys"], 200);
    assert_eq!((all["first"].clone(), all["last"].clone(), all["sorted"].clone()), ("k0000".into(), "k0199".into(), true.into()));
    let sizes: Vec<u64> = all["sizes"].as_array().unwrap().iter().map(|size| size.as_u64().unwrap()).collect();
    assert_eq!(sizes.iter().sum::<u64>(), 200);
    assert!(sizes[..sizes.len() - 1].iter().all(|size| *size == 64), "{sizes:?}");
    assert_eq!(server.run("small", "{}").await, r#"[10,false,"k0009",null]"#);
}

/// M4 of the review: KV in an `after` hook (a call outside a transaction on a shared thread).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_in_an_after_hook_is_its_own_write() {
    let server = server_with(
        SCHEMA,
        r"
        hooks.after('notes/notes', 'create', async ({ record }) => { await kv.set(`after:${record.title}`, record.title) })
        jobs.define('j', async () => { await db.create('notes/notes', { title: 'a' }) })
        ",
    );
    server.run("j", "{}").await;
    server.pool.settled().await;
    assert_eq!(server.kv_rows(), vec![row("after:a", "\"a\"")]);
}

fn counter(key: &str, count: i64) -> (String, String, i64) {
    ("notes".to_string(), key.to_string(), count)
}

/// G19, R6/R7: `kv.limit` counts the hits of a fixed window, refuses the hit after `max` with the time to the end of the
/// window, and a new window starts when the clock reaches the end. The counter is in `_kv_limits`, not in `_kv`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_limit_counts_in_a_job_and_refuses_after_max() {
    let server = server_with(
        SCHEMA,
        r"
        const hit = () => kv.limit({ key: 'f:1', max: 2, windowMs: 60000 })
        jobs.define('three', async () => [await hit(), await hit(), await hit()])
        jobs.define('one', async () => hit())
        ",
    );
    let three: serde_json::Value = serde_json::from_str(&server.run("three", "{}").await).unwrap();
    assert_eq!(
        three,
        serde_json::json!([
            { "allowed": true, "remaining": 1, "retryAfterMs": 0 },
            { "allowed": true, "remaining": 0, "retryAfterMs": 0 },
            { "allowed": false, "remaining": 0, "retryAfterMs": 60000 },
        ])
    );
    server.clock.advance(Duration::from_secs(60));
    let one: serde_json::Value = serde_json::from_str(&server.run("one", "{}").await).unwrap();
    assert_eq!(one, serde_json::json!({ "allowed": true, "remaining": 1, "retryAfterMs": 0 }), "a new window starts");
    assert_eq!(server.limit_rows(), vec![counter("f:1", 1)]);
    assert!(server.kv_rows().is_empty(), "a counter is not a KV row");
}

/// G19, R9 (ruling 5): each option of `kv.limit` out of its range is a `TypeError` that names `kv.limit`, thrown before a
/// request goes to Rust; each bound itself passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_limit_input_out_of_range_is_a_type_error_before_any_request() {
    let server = server_with(
        SCHEMA,
        r"
        jobs.define('bad', async () => {
            const out = []
            const calls = [
                () => kv.limit(undefined),
                () => kv.limit(null),
                () => kv.limit({ max: 1, windowMs: 1 }),
                () => kv.limit({ key: '', max: 1, windowMs: 1 }),
                () => kv.limit({ key: 'k'.repeat(513), max: 1, windowMs: 1 }),
                () => kv.limit({ key: 'lone\ud800', max: 1, windowMs: 1 }),
                () => kv.limit({ key: 'k', max: 0, windowMs: 1 }),
                () => kv.limit({ key: 'k', max: 1.5, windowMs: 1 }),
                () => kv.limit({ key: 'k', max: 1_000_001, windowMs: 1 }),
                () => kv.limit({ key: 'k', max: '5', windowMs: 1 }),
                () => kv.limit({ key: 'k', max: 1, windowMs: 0 }),
                () => kv.limit({ key: 'k', max: 1, windowMs: 2.5 }),
                () => kv.limit({ key: 'k', max: 1, windowMs: NaN }),
                () => kv.limit({ key: 'k', max: 1, windowMs: 30 * 86400000 + 1 }),
            ]
            for (let i = 0; i < calls.length; i++) {
                try {
                    await calls[i]()
                    out.push(`${i}: passed`)
                } catch (e) {
                    out.push(e instanceof TypeError && /kv\.limit/.test(e.message) ? 'TypeError' : `${i}: ${e.name}: ${e.code}: ${e.message}`)
                }
            }
            return out
        })
        jobs.define('bounds', async () => [
            (await kv.limit({ key: 'k'.repeat(512), max: 1, windowMs: 1 })).allowed,
            (await kv.limit({ key: 'm', max: 1_000_000, windowMs: 1 })).allowed,
            (await kv.limit({ key: 'w', max: 1, windowMs: 30 * 86400000 })).allowed,
        ])
        ",
    );
    let out: Vec<String> = serde_json::from_str(&server.run("bad", "{}").await).unwrap();
    assert_eq!(out, vec!["TypeError"; 14]);
    assert!(server.limit_rows().is_empty(), "no refused call made a counter");
    assert_eq!(server.run("bounds", "{}").await, "[true,true,true]");
    assert_eq!(server.limit_rows().len(), 3);
}

/// G106: a `cost` counts more than one hit, a refused hit counts nothing, and a cost that is not a whole number of 0 to
/// 1,000,000 is a `TypeError` before a request goes to Rust; each bound itself passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_limit_counts_its_cost_and_a_bad_cost_is_a_type_error() {
    let server = server_with(
        SCHEMA,
        r"
        const hit = () => kv.limit({ key: 'c', max: 3, windowMs: 1000, cost: 2 })
        jobs.define('two', async () => [await hit(), await hit()])
        jobs.define('bad', async () => {
            const out = []
            for (const cost of [-1, 1.5, '2', 1_000_001, NaN, null]) {
                try {
                    await kv.limit({ key: 'b', max: 1, windowMs: 1000, cost })
                    out.push(`${cost}: passed`)
                } catch (e) {
                    out.push(e instanceof TypeError && /kv\.limit/.test(e.message) ? 'TypeError' : `${cost}: ${e.name}: ${e.message}`)
                }
            }
            return out
        })
        jobs.define('bounds', async () => [
            (await kv.limit({ key: 'zero', max: 1, windowMs: 1000, cost: 0 })).remaining,
            (await kv.limit({ key: 'most', max: 1_000_000, windowMs: 1000, cost: 1_000_000 })).remaining,
        ])
        ",
    );
    let two: serde_json::Value = serde_json::from_str(&server.run("two", "{}").await).unwrap();
    assert_eq!(
        two,
        serde_json::json!([
            { "allowed": true, "remaining": 1, "retryAfterMs": 0 },
            { "allowed": false, "remaining": 1, "retryAfterMs": 1000 },
        ])
    );
    assert_eq!(server.limit_rows(), vec![counter("c", 2)], "the refused hit counted nothing");
    let bad: Vec<String> = serde_json::from_str(&server.run("bad", "{}").await).unwrap();
    assert_eq!(bad, vec!["TypeError"; 6]);
    assert_eq!(server.limit_rows(), vec![counter("c", 2)], "no bad cost made a counter");
    assert_eq!(server.run("bounds", "{}").await, "[1,0]");
}

/// G106: `cost` is an own option only. A `cost` on `Object.prototype` does not change the default of 1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_limit_reads_no_cost_from_the_prototype() {
    let server = server_with(
        SCHEMA,
        r"
        jobs.define('j', async () => {
            Object.prototype.cost = 0
            try {
                const hit = () => kv.limit({ key: 'p', max: 1, windowMs: 1000 })
                return [(await hit()).allowed, (await hit()).allowed]
            } finally {
                delete Object.prototype.cost
            }
        })
        ",
    );
    assert_eq!(server.run("j", "{}").await, "[true,false]");
    assert_eq!(server.limit_rows(), vec![counter("p", 1)]);
}

/// G19: `kv.limit` in a guard is `unavailable_here`, as each KV operation is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_limit_in_a_guard_is_unavailable_here() {
    let server = server_with(
        SCHEMA,
        r"
        hooks.guard('notes/notes', 'create', async () => {
            let seen = 'worked'
            try { await kv.limit({ key: 'g', max: 1, windowMs: 1000 }) } catch (error) { seen = `${error.code}|${error.message}` }
            throw reject('seen', seen)
        })
        jobs.define('j', async ({ payload }) => {
            try {
                await db.as(payload.user).create('notes/notes', { title: 'g' })
                return 'created'
            } catch (error) {
                return `${error.code}:${error.reason}:${error.message}`
            }
        })
        ",
    );
    let user = r#"{"user":{"id":"01JKKEYSTEST00000000000000","role":"member"}}"#;
    assert_eq!(
        server.run("j", user).await,
        r#""rejected:seen:unavailable_here|kv.limit does not work here: a guard reads the request; it cannot read or change KV""#
    );
    assert!(server.limit_rows().is_empty());
}

/// G19: `kv.limit` at the load is `unavailable_here`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_limit_at_load_is_unavailable_here() {
    let server = server_with(
        SCHEMA,
        r"
        let code = 'none'
        try { kv.limit({ key: 'x', max: 1, windowMs: 1000 }); code = 'worked' } catch (error) { code = error.code }
        jobs.define(code === 'unavailable_here' ? 'unavailable' : `not-${code}`, () => 'done')
        ",
    );
    assert_eq!(server.run("unavailable", "{}").await, "\"done\"");
    assert!(server.limit_rows().is_empty());
}

/// G19, ruling 13: in `db.transaction` a hit is part of the transaction: a rollback takes it back, a commit keeps it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kv_limit_in_db_transaction_rolls_back_with_it() {
    let server = server_with(
        SCHEMA,
        r"
        const hit = () => kv.limit({ key: 't', max: 5, windowMs: 60000 })
        jobs.define('rollback', async () => {
            try {
                await db.transaction(async () => { await hit(); throw new Error('stop') })
            } catch (error) {
                return error.message
            }
            return 'committed'
        })
        jobs.define('commit', async () => db.transaction(async () => (await hit()).remaining))
        ",
    );
    assert_eq!(server.run("rollback", "{}").await, "\"stop\"");
    assert!(server.limit_rows().is_empty(), "the rollback took the hit back");
    assert_eq!(server.run("commit", "{}").await, "4");
    assert_eq!(server.limit_rows(), vec![counter("t", 1)]);
}

/// G19, R10: parallel calls on the shared threads of the pool: exactly `max` of them are allowed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_kv_limit_calls_allow_exactly_max() {
    let server = server_on(
        SCHEMA,
        r"jobs.define('hit', async () => (await kv.limit({ key: 'p', max: 10, windowMs: 60000 })).allowed)",
        settings_with_threads(4),
    );
    let calls = (0..24).map(|_| server.pool.run_for_tests("hit", "{}"));
    let Ok(results) = tokio::time::timeout(HANG_GUARD, futures_util::future::join_all(calls)).await else {
        panic!("the calls did not end in {HANG_GUARD:?}")
    };
    let mut allowed = 0;
    for result in results {
        match result.as_deref() {
            Ok("true") => allowed += 1,
            Ok("false") => {}
            other => panic!("a call failed: {other:?}"),
        }
    }
    assert_eq!(allowed, 10);
    assert_eq!(server.limit_rows(), vec![counter("p", 10)]);
}
