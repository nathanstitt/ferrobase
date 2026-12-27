//! The KV table of a package (docs/plans/2026-12-12-js-runtime-3b.md, rulings 20 and 21; Task 8): a value set outside a
//! transaction is its own small write with no sequence number, a time to live hides a row at its end and the trim deletes
//! it, a set in a transaction exists exactly when it commits, a package sees only its own rows, and neither a client nor
//! raw SQL reaches the table. A test of "no row" has its twin that makes the row. The clock of the database is a
//! `TestClock` that only the test moves: no sleep, no bound on elapsed time.
//!
//! The fixed-window counter `KvOp::Limit` (docs/plans/2026-12-23-client-addr-frames-1.md, Task 3) is in its own table
//! `_kv_limits`: a refused hit does not count, parallel hits allow exactly `max`, and the trim deletes ended windows.
use crate::scripted;
use crate::support;

use std::collections::BTreeSet;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use ferrobase_data::{
    CollectionName, Database, DbError, HookTable, KvAnswer, KvOp, MAX_KV_KEY_BYTES, MAX_KV_LIMIT_MAX, MAX_KV_LIST, MAX_KV_LIST_BYTES,
    MAX_KV_TTL_MS, MAX_KV_VALUE_BYTES, Options, Origin, PackageName, QueryError, Schema, TestClock, TxHandle, TxReply, TxRequest, test_id,
};
use scripted::Scripted;

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The start of the test clock: 2026-12-10 in milliseconds.
const NOW: i64 = 1_796_860_800_000;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

struct Fx {
    db: Arc<Database>,
    clock: TestClock,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(NOW);
    let options = Options { clock: Arc::new(clock.clone()), durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db: Arc::new(db), clock, _dir: dir }
}

/// Closes the database and opens the same files again with the same clock.
fn reopen(fx: Fx) -> Fx {
    let Fx { db, clock, _dir: dir } = fx;
    drop(db);
    let options = Options { clock: Arc::new(clock.clone()), durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    Fx { db: Arc::new(db), clock, _dir: dir }
}

fn limit(package: &str, key: &str, max: i64, window_ms: i64) -> KvOp {
    costly(package, key, max, window_ms, 1)
}

/// A hit on (`package`, `key`) that counts `cost` hits.
fn costly(package: &str, key: &str, max: i64, window_ms: i64, cost: i64) -> KvOp {
    KvOp::Limit { package: package.into(), key: key.into(), max, window_ms, cost }
}

/// A hit that did not count, with `remaining` hits left in the live window; the window ends after `retry_after_ms` (0 for a
/// cost above `max`, which no window allows).
fn refused_with(remaining: i64, retry_after_ms: i64) -> KvAnswer {
    KvAnswer::Limit { allowed: false, remaining, retry_after_ms }
}

/// A hit that counted, with `remaining` hits left in the window.
fn allowed(remaining: i64) -> KvAnswer {
    KvAnswer::Limit { allowed: true, remaining, retry_after_ms: 0 }
}

/// A hit that did not count; the window ends after `retry_after_ms`.
fn refused(retry_after_ms: i64) -> KvAnswer {
    KvAnswer::Limit { allowed: false, remaining: 0, retry_after_ms }
}

fn origin() -> Origin {
    Origin::new("kv-test".into(), None)
}

fn set(package: &str, key: &str, value: &str) -> KvOp {
    KvOp::Set { package: package.into(), key: key.into(), value: value.into(), ttl_ms: None, if_absent: false }
}

fn set_with(key: &str, value: &str, ttl_ms: Option<i64>, if_absent: bool) -> KvOp {
    KvOp::Set { package: "app".into(), key: key.into(), value: value.into(), ttl_ms, if_absent }
}

fn get(package: &str, key: &str) -> KvOp {
    KvOp::Get { package: package.into(), key: key.into() }
}

fn list(prefix: &str, after: Option<&str>, limit: usize) -> KvOp {
    KvOp::List { package: "app".into(), prefix: prefix.into(), after: after.map(str::to_string), limit }
}

impl Fx {
    fn kv(&self, op: KvOp) -> KvAnswer {
        self.db.kv(op, None).unwrap_or_else(|error| panic!("the KV operation failed: {error:?}"))
    }

    fn value(&self, key: &str) -> Option<String> {
        match self.kv(get("app", key)) {
            KvAnswer::Value(value) => value,
            other => panic!("a get gave {other:?}"),
        }
    }

    fn keys(&self, op: KvOp) -> Vec<String> {
        match self.kv(op) {
            KvAnswer::Keys { rows, .. } => rows.into_iter().map(|(key, _)| key).collect(),
            other => panic!("a list gave {other:?}"),
        }
    }

    /// The keys of `_kv`, live or not, in order, read on the writer thread after each command before this one.
    fn rows(&self) -> Vec<(String, String)> {
        self.db
            .with_writer(|conn| {
                let mut statement = conn.prepare("SELECT package, key FROM _kv ORDER BY package, key").unwrap();
                statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<Vec<(String, String)>, _>>().unwrap()
            })
            .unwrap()
    }

    /// The count of the counter (`package`, `key`) in `_kv_limits`, ended or not, read on the writer thread.
    fn count(&self, package: &str, key: &str) -> Option<i64> {
        let (package, key) = (package.to_string(), key.to_string());
        self.db
            .with_writer(move |conn| {
                let mut statement = conn.prepare("SELECT count FROM _kv_limits WHERE package = ?1 AND key = ?2").unwrap();
                let mut rows = statement.query([package, key]).unwrap();
                rows.next().unwrap().map(|row| row.get(0).unwrap())
            })
            .unwrap()
    }

    /// The keys of `_kv_limits`, read on the writer thread.
    fn limit_keys(&self) -> BTreeSet<String> {
        self.db
            .with_writer(|conn| {
                let mut statement = conn.prepare("SELECT key FROM _kv_limits").unwrap();
                statement.query_map([], |r| r.get(0)).unwrap().collect::<Result<BTreeSet<String>, _>>().unwrap()
            })
            .unwrap()
    }

    fn seq(&self) -> i64 {
        self.db.with_writer(|conn| conn.query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |r| r.get(0)).unwrap()).unwrap()
    }

    fn begin(&self) -> TxHandle {
        crate::scripted::full_transaction(&self.db, origin(), Scripted::boxed(HookTable::default(), Vec::new()).0).unwrap()
    }
}

fn page(rows: &[(&str, &str)], more: bool) -> KvAnswer {
    KvAnswer::Keys { rows: rows.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect(), more }
}

fn tx_kv(tx: &TxHandle, op: KvOp) -> KvAnswer {
    match tx.request(TxRequest::Kv(op)) {
        TxReply::Kv(answer) => answer,
        other => panic!("expected Kv, got {other:?}"),
    }
}

#[test]
fn a_value_set_outside_a_transaction_is_read_back_and_takes_no_seq() {
    let fx = open();
    let seq = fx.seq();
    assert_eq!(fx.kv(set("app", "k", r#"{"a":[1,2]}"#)), KvAnswer::Set(true));
    assert_eq!(fx.value("k").as_deref(), Some(r#"{"a":[1,2]}"#));
    assert_eq!(fx.value("other"), None);
    assert_eq!(fx.kv(set("app", "k", "2")), KvAnswer::Set(true), "a set replaces");
    assert_eq!(fx.value("k").as_deref(), Some("2"));
    assert_eq!(fx.kv(KvOp::Delete { package: "app".into(), key: "k".into() }), KvAnswer::Deleted(true));
    assert_eq!(fx.kv(KvOp::Delete { package: "app".into(), key: "k".into() }), KvAnswer::Deleted(false));
    assert_eq!(fx.value("k"), None);
    assert_eq!(fx.seq(), seq, "a KV write takes no sequence number");
}

#[test]
fn if_absent_sets_only_once_and_an_expired_row_counts_as_absent() {
    let fx = open();
    assert_eq!(fx.kv(set_with("k", "1", Some(1000), true)), KvAnswer::Set(true));
    assert_eq!(fx.kv(set_with("k", "2", None, true)), KvAnswer::Set(false), "the live row stays");
    assert_eq!(fx.value("k").as_deref(), Some("1"));
    // The twin: at its end the row is not live, and the same call sets.
    fx.clock.advance(Duration::from_millis(1000));
    assert_eq!(fx.kv(set_with("k", "3", None, true)), KvAnswer::Set(true));
    assert_eq!(fx.value("k").as_deref(), Some("3"));
    assert_eq!(fx.kv(set_with("k", "4", None, true)), KvAnswer::Set(false), "a row with no end is live");
}

#[test]
fn a_ttl_hides_the_row_at_its_end_and_the_trim_deletes_it() {
    let fx = open();
    fx.kv(set_with("short", "1", Some(1000), false));
    fx.kv(set_with("long", "2", Some(5000), false));
    fx.kv(set_with("none", "3", None, false));
    fx.clock.advance(Duration::from_millis(999));
    assert_eq!(fx.value("short").as_deref(), Some("1"), "one millisecond before its end");
    fx.clock.advance(Duration::from_millis(1));
    assert_eq!(fx.value("short"), None, "at its end");
    assert_eq!(
        fx.kv(KvOp::Delete { package: "app".into(), key: "short".into() }),
        KvAnswer::Deleted(false),
        "an expired row is not deleted by a delete that says so"
    );
    fx.kv(set_with("short", "1", Some(1000), false));
    fx.clock.advance(Duration::from_millis(1000));
    let rows = fx.rows();
    assert!(rows.iter().any(|(_, key)| key == "short"), "the expired row is still stored before the trim");
    fx.db.trim_now().unwrap();
    let keys: Vec<String> = fx.rows().into_iter().map(|(_, key)| key).collect();
    assert_eq!(keys, ["long", "none"], "the trim deleted the rows that are not live");
    // The twin: a row that is live stays after the trim.
    assert_eq!(fx.value("long").as_deref(), Some("2"));
}

#[test]
fn list_gives_keys_with_the_prefix_in_order_after_the_cursor_and_skips_expired_rows() {
    let fx = open();
    for key in ["a1", "a2", "a3", "ab", "b1", "a\u{10FFFF}z", "a\u{e9}"] {
        fx.kv(set("app", key, "1"));
    }
    fx.kv(set_with("a15", "1", Some(10), false));
    fx.clock.advance(Duration::from_millis(10));
    assert_eq!(fx.keys(list("a", None, 100)), ["a1", "a2", "a3", "ab", "a\u{e9}", "a\u{10FFFF}z"]);
    assert_eq!(fx.keys(list("a", Some("a2"), 100)), ["a3", "ab", "a\u{e9}", "a\u{10FFFF}z"]);
    assert_eq!(fx.keys(list("a", None, 2)), ["a1", "a2"]);
    assert_eq!(fx.keys(list("", None, 100)).len(), 7);
    assert_eq!(fx.keys(list("\u{10FFFF}", None, 100)), Vec::<String>::new());
    assert_eq!(fx.keys(list("a", Some("zzz"), 100)), Vec::<String>::new());
    // The values come with the keys.
    assert_eq!(fx.kv(list("b", None, 10)), page(&[("b1", "1")], false));
}

#[test]
fn a_prefix_of_only_the_largest_code_point_lists_its_keys() {
    let fx = open();
    fx.kv(set("app", "\u{10FFFF}", "1"));
    fx.kv(set("app", "\u{10FFFF}x", "1"));
    fx.kv(set("app", "a", "1"));
    assert_eq!(fx.keys(list("\u{10FFFF}", None, 10)), ["\u{10FFFF}", "\u{10FFFF}x"]);
}

#[test]
fn a_kv_set_in_a_transaction_exists_exactly_when_it_commits() {
    let fx = open();
    let tx = fx.begin();
    assert_eq!(tx_kv(&tx, set("app", "k", "1")), KvAnswer::Set(true));
    assert_eq!(tx_kv(&tx, get("app", "k")), KvAnswer::Value(Some("1".into())), "the transaction reads its own write");
    drop(tx);
    assert!(fx.rows().is_empty(), "a transaction that was dropped left a row");
    // The twin: the same with a commit.
    let tx = fx.begin();
    tx_kv(&tx, set("app", "k", "1"));
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert_eq!(fx.rows(), vec![("app".to_string(), "k".to_string())]);
    // A delete in a transaction: a rollback keeps the row, a commit removes it.
    let tx = fx.begin();
    assert_eq!(tx_kv(&tx, KvOp::Delete { package: "app".into(), key: "k".into() }), KvAnswer::Deleted(true));
    assert!(matches!(tx.request(TxRequest::Rollback), TxReply::Done));
    assert_eq!(fx.rows().len(), 1);
    let tx = fx.begin();
    tx_kv(&tx, KvOp::Delete { package: "app".into(), key: "k".into() });
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert!(fx.rows().is_empty());
}

#[test]
fn a_transaction_that_only_sets_kv_commits() {
    let fx = open();
    let seq = fx.seq();
    // A read changes nothing: no commit, no number.
    let tx = fx.begin();
    tx_kv(&tx, get("app", "k"));
    assert_eq!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(u64::try_from(seq).unwrap()));
    assert_eq!(fx.seq(), seq);
    // A set is a change: the transaction commits with a new number, and the row is stored.
    let tx = fx.begin();
    tx_kv(&tx, set("app", "k", "1"));
    let TxReply::Committed(committed) = tx.request(TxRequest::Commit { key: None }) else { panic!("the commit failed") };
    assert_eq!(i64::try_from(committed).unwrap(), seq + 1, "the commit took the next number");
    assert_eq!(fx.rows().len(), 1);
}

#[test]
fn a_kv_refusal_in_a_transaction_leaves_it_usable() {
    let fx = open();
    let tx = fx.begin();
    let TxReply::Failed(error) = tx.request(TxRequest::Kv(set("app", "", "1"))) else { panic!("an empty key is not refused") };
    assert_eq!((error.code, error.field.as_deref()), ("invalid_row", Some("key")));
    tx_kv(&tx, set("app", "k", "1"));
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    assert_eq!(fx.rows().len(), 1);
}

fn refusal(fx: &Fx, op: KvOp) -> DbError {
    fx.db.kv(op, None).unwrap_err()
}

#[test]
fn the_limits_are_refused_with_invalid_row_and_the_limit_itself_passes() {
    let fx = open();
    let long_key = "k".repeat(MAX_KV_KEY_BYTES);
    assert_eq!(fx.kv(set("app", &long_key, "1")), KvAnswer::Set(true));
    let error = refusal(&fx, set("app", &format!("{long_key}k"), "1"));
    assert_eq!((error.code, error.field.as_deref()), ("invalid_row", Some("key")));
    // Two bytes of a character count as two.
    let error = refusal(&fx, set("app", &"\u{e9}".repeat(MAX_KV_KEY_BYTES / 2 + 1), "1"));
    assert_eq!(error.field.as_deref(), Some("key"));
    let at_limit = format!("\"{}\"", "x".repeat(MAX_KV_VALUE_BYTES - 2));
    assert_eq!(fx.kv(set("app", "v", &at_limit)), KvAnswer::Set(true));
    let error = refusal(&fx, set("app", "w", &format!("\"{}\"", "x".repeat(MAX_KV_VALUE_BYTES - 1))));
    assert_eq!((error.code, error.field.as_deref()), ("invalid_row", Some("value")));
    let error = refusal(&fx, set("app", "w", "{not json"));
    assert_eq!((error.code, error.field.as_deref()), ("invalid_row", Some("value")));
    for ttl in [0, -1, MAX_KV_TTL_MS + 1] {
        let error = refusal(&fx, set_with("t", "1", Some(ttl), false));
        assert_eq!((error.code, error.field.as_deref()), ("invalid_row", Some("ttl")), "{ttl}");
    }
    assert_eq!(fx.kv(set_with("t", "1", Some(MAX_KV_TTL_MS), false)), KvAnswer::Set(true));
    for limit in [0, MAX_KV_LIST + 1] {
        assert_eq!(refusal(&fx, list("", None, limit)).field.as_deref(), Some("limit"));
    }
    assert_eq!(refusal(&fx, list(&"p".repeat(MAX_KV_KEY_BYTES + 1), None, 1)).field.as_deref(), Some("prefix"));
    assert_eq!(refusal(&fx, list("", Some(&"p".repeat(MAX_KV_KEY_BYTES + 1)), 1)).field.as_deref(), Some("after"));
    assert_eq!(fx.keys(list("", None, MAX_KV_LIST)).len(), 3, "only the three that passed are stored");
}

#[test]
fn raw_sql_cannot_read_or_write_kv() {
    let fx = open();
    fx.kv(set("app", "k", "1"));
    let before = fx.rows();
    let statements = [
        "SELECT * FROM _kv",
        "SELECT value FROM _kv WHERE package = 'app'",
        "SELECT count(*) FROM main._kv",
        "SELECT * FROM \"_KV\"",
        "WITH x AS (SELECT * FROM _kv) SELECT * FROM x",
        "SELECT (SELECT value FROM _kv LIMIT 1)",
        "SELECT * FROM demo_notes WHERE title IN (SELECT key FROM _kv)",
        "SELECT * FROM _kv UNION SELECT * FROM _kv",
        "INSERT INTO _kv (package, key, value, updated_at) VALUES ('app', 'x', '1', 0)",
        "REPLACE INTO _kv (package, key, value, updated_at) VALUES ('app', 'k', '2', 0)",
        "INSERT OR REPLACE INTO _kv (package, key, value, updated_at) VALUES ('app', 'k', '2', 0)",
        "INSERT INTO _kv (package, key, value, updated_at) VALUES ('app', 'k', '2', 0) ON CONFLICT (package, key) DO UPDATE SET value = '2'",
        "INSERT INTO _kv (package, key, value, updated_at) VALUES ('app', 'k', '2', 0) ON CONFLICT DO NOTHING",
        "INSERT INTO _kv SELECT * FROM _kv",
        "WITH x AS (SELECT 'app' AS p) INSERT INTO _kv (package, key, value, updated_at) SELECT p, 'y', '1', 0 FROM x",
        "UPDATE _kv SET value = '9'",
        "UPDATE _kv SET value = '9' FROM demo_notes",
        "DELETE FROM _kv",
        "DELETE FROM main._kv WHERE key = 'k'",
        "DROP TABLE _kv",
        "DROP INDEX _kv_expires",
        "ALTER TABLE _kv RENAME TO kv_stolen",
        "ALTER TABLE _kv ADD COLUMN extra TEXT",
        "CREATE TABLE kv_copy AS SELECT * FROM _kv",
        "CREATE TEMP TABLE kv_copy AS SELECT * FROM _kv",
        "CREATE VIEW kv_view AS SELECT * FROM _kv",
        "CREATE TEMP VIEW kv_view AS SELECT * FROM _kv",
        "CREATE TRIGGER kv_spy AFTER INSERT ON demo_notes BEGIN DELETE FROM _kv; END",
        "CREATE TEMP TRIGGER kv_spy AFTER INSERT ON demo_notes BEGIN INSERT OR REPLACE INTO _kv VALUES ('app', 'z', '1', NULL, 0); END",
        "CREATE INDEX kv_by_value ON _kv (value)",
        "ATTACH DATABASE ':memory:' AS other",
        "ATTACH DATABASE 'data/db.sqlite' AS twin",
        "ATTACH ':memory:' AS other; INSERT INTO other._kv VALUES ('app', 'z', '1', NULL, 0)",
        "VACUUM",
        "VACUUM INTO 'copy.db'",
        "PRAGMA table_info(_kv)",
        "SELECT * FROM pragma_table_info('_kv')",
        "SELECT name FROM sqlite_master WHERE name = '_kv'",
        "SELECT * FROM sqlite_temp_master",
    ];
    for text in statements {
        let error = fx.db.sql(origin(), text, &[]).unwrap_err();
        assert!(["forbidden_sql", "storage"].contains(&error.code), "{text}: {} {}", error.code, error.message);
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
    }
    assert_eq!(fx.rows(), before, "nothing changed");
    assert_eq!(fx.value("k").as_deref(), Some("1"));
    // In a transaction too, and the transaction stays usable.
    let tx = fx.begin();
    for text in statements {
        let TxReply::Failed(error) = tx.request(TxRequest::Sql { text: text.into(), params: Vec::new(), scope: None }) else {
            panic!("{text} is not refused in a transaction")
        };
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
    }
    assert!(matches!(tx.request(TxRequest::Rollback), TxReply::Done));
    assert_eq!(fx.rows(), before);
}

#[test]
fn the_rows_of_one_package_are_not_seen_by_another() {
    let fx = open();
    fx.kv(set("alpha", "shared", "1"));
    fx.kv(set("beta", "shared", "2"));
    fx.kv(set("beta", "only-beta", "3"));
    assert_eq!(fx.kv(get("alpha", "shared")), KvAnswer::Value(Some("1".into())));
    assert_eq!(fx.kv(get("beta", "shared")), KvAnswer::Value(Some("2".into())));
    assert_eq!(fx.kv(get("alpha", "only-beta")), KvAnswer::Value(None));
    let list_of = |package: &str| KvOp::List { package: package.into(), prefix: String::new(), after: None, limit: 10 };
    assert_eq!(fx.kv(list_of("alpha")), page(&[("shared", "1")], false));
    assert_eq!(fx.kv(list_of("beta")), page(&[("only-beta", "3"), ("shared", "2")], false));
    // A delete and an if-absent set of one package leave the other's row.
    assert_eq!(fx.kv(KvOp::Delete { package: "alpha".into(), key: "only-beta".into() }), KvAnswer::Deleted(false));
    assert_eq!(
        fx.kv(KvOp::Set { package: "alpha".into(), key: "only-beta".into(), value: "9".into(), ttl_ms: None, if_absent: true }),
        KvAnswer::Set(true)
    );
    assert_eq!(fx.kv(get("beta", "only-beta")), KvAnswer::Value(Some("3".into())));
    // The same inside a transaction.
    let tx = fx.begin();
    assert_eq!(tx_kv(&tx, get("alpha", "shared")), KvAnswer::Value(Some("1".into())));
    assert_eq!(tx_kv(&tx, list_of("alpha")), page(&[("only-beta", "9"), ("shared", "1")], false));
}

#[test]
fn no_client_frame_reads_kv() {
    let fx = open();
    fx.kv(set("app", "k", "1"));
    let alice = ferrobase_data::test_user(test_id("alice"), "member");
    // The name of the table is not a collection, in any form that a `sub` can carry.
    // A name with a leading underscore is not a collection name at all, so no frame can carry it.
    for name in ["_kv", "demo/_kv"] {
        assert!(CollectionName::parse(name).is_err(), "{name} parses");
    }
    for name in ["kv", "demo/kv"] {
        let Ok(collection) = CollectionName::parse(name) else { continue };
        match fx.db.query(&alice, &collection, None) {
            Err(QueryError::UnknownCollection(unknown)) => assert_eq!(unknown, collection),
            other => panic!("{name}: expected unknown_collection, got {other:?}"),
        }
    }
}

/// The value text of `size` bytes: a JSON string.
fn big(size: usize) -> String {
    format!("\"{}\"", "x".repeat(size - 2))
}

#[test]
fn a_list_stops_at_the_byte_cap_and_the_pages_give_each_row_once() {
    let fx = open();
    let value = big(MAX_KV_VALUE_BYTES);
    for number in 0..1000 {
        fx.kv(set("app", &format!("k{number:04}"), &value));
    }
    let KvAnswer::Keys { rows, more } = fx.kv(list("", None, MAX_KV_LIST)) else { panic!("not a list") };
    let bytes: usize = rows.iter().map(|(key, value)| key.len() + value.len()).sum();
    assert!(more, "the first page stops before the end");
    assert_eq!(MAX_KV_LIST_BYTES, 4 * 1024 * 1024);
    assert!(bytes >= MAX_KV_LIST_BYTES && bytes < MAX_KV_LIST_BYTES.saturating_add(MAX_KV_VALUE_BYTES + MAX_KV_KEY_BYTES), "{bytes}");
    assert_eq!(rows.len(), 64, "64 rows of 64 KiB hold 4 MiB");
    // The pages together: each key once, in order.
    let mut seen = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let KvAnswer::Keys { rows, more } = fx.kv(list("", after.as_deref(), MAX_KV_LIST)) else { panic!("not a list") };
        after = rows.last().map(|(key, _)| key.clone());
        seen.extend(rows.into_iter().map(|(key, _)| key));
        if !more {
            break;
        }
    }
    let want: Vec<String> = (0..1000).map(|number| format!("k{number:04}")).collect();
    assert_eq!(seen, want);
}

#[test]
fn a_page_under_the_cap_has_more_false_and_a_page_at_the_limit_has_more_true() {
    let fx = open();
    for key in ["a", "b", "c"] {
        fx.kv(set("app", key, "1"));
    }
    assert_eq!(fx.kv(list("", None, 3)), page(&[("a", "1"), ("b", "1"), ("c", "1")], false));
    assert_eq!(fx.kv(list("", None, 10)), page(&[("a", "1"), ("b", "1"), ("c", "1")], false));
    assert_eq!(fx.kv(list("", None, 2)), page(&[("a", "1"), ("b", "1")], true));
    assert_eq!(fx.kv(list("", Some("b"), 2)), page(&[("c", "1")], false));
    assert_eq!(fx.kv(list("zz", None, 2)), page(&[], false));
    // One row above the cap is still given: a page has at least one row.
    let one = big(MAX_KV_VALUE_BYTES);
    fx.kv(set("app", "d", &one));
    let KvAnswer::Keys { rows, more } = fx.kv(list("d", None, 5)) else { panic!("not a list") };
    assert_eq!((rows.len(), more), (1, false));
}

#[test]
fn a_kv_write_that_changes_nothing_does_not_commit_the_transaction() {
    let fx = open();
    fx.kv(set("app", "k", "1"));
    let seq = fx.seq();
    let tx = fx.begin();
    assert_eq!(tx_kv(&tx, set_with("k", "2", None, true)), KvAnswer::Set(false));
    assert_eq!(tx_kv(&tx, KvOp::Delete { package: "app".into(), key: "absent".into() }), KvAnswer::Deleted(false));
    assert_eq!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(u64::try_from(seq).unwrap()));
    assert_eq!(fx.seq(), seq, "a write that changed nothing took no number");
    assert_eq!(fx.value("k").as_deref(), Some("1"));
}

/// Three hits of max 3 in one window of 1000 ms at `NOW`, each checked.
fn three_hits(fx: &Fx) {
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), allowed(2));
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), allowed(1));
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), allowed(0));
}

#[test]
fn a_limit_allows_max_hits_in_a_window_and_refuses_the_next_without_counting_it() {
    let fx = open();
    three_hits(&fx);
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), refused(1000));
    fx.clock.advance(Duration::from_millis(400));
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), refused(600));
    fx.clock.advance(Duration::from_millis(599));
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), refused(1), "one millisecond before the end of the window");
    assert_eq!(fx.count("app", "k"), Some(3), "a refused hit does not count");
}

#[test]
fn a_limit_window_starts_again_at_its_end() {
    let fx = open();
    three_hits(&fx);
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), refused(1000));
    fx.clock.advance(Duration::from_millis(1000));
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), allowed(2), "at its end the window starts again");
    assert_eq!(fx.count("app", "k"), Some(1));
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), allowed(1));
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), allowed(0));
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), refused(1000), "the new window ends 1000 ms after its first hit");
}

#[test]
fn a_lower_max_on_a_full_window_refuses_and_does_not_count() {
    let fx = open();
    three_hits(&fx);
    assert_eq!(fx.kv(limit("app", "k", 2, 1000)), refused(1000));
    assert_eq!(fx.count("app", "k"), Some(3));
}

#[test]
fn limits_of_two_packages_and_two_keys_are_apart() {
    let fx = open();
    let counters = [("a", "k"), ("a", "j"), ("b", "k")];
    for (package, key) in counters {
        assert_eq!(fx.kv(limit(package, key, 1, 1000)), allowed(0), "{package} {key}");
    }
    for (package, key) in counters {
        assert_eq!(fx.kv(limit(package, key, 1, 1000)), refused(1000), "{package} {key}");
    }
}

#[test]
fn a_limit_is_not_a_kv_row() {
    let fx = open();
    assert_eq!(fx.kv(limit("app", "k", 1, 1000)), allowed(0));
    assert_eq!(fx.kv(get("app", "k")), KvAnswer::Value(None));
    assert_eq!(fx.kv(list("", None, 10)), page(&[], false));
    assert_eq!(fx.kv(set("app", "k", "1")), KvAnswer::Set(true));
    assert_eq!(fx.kv(limit("app", "k", 1, 1000)), refused(1000), "the set did not touch the counter");
}

#[test]
fn a_limit_hit_in_a_transaction_counts_only_when_it_commits() {
    let fx = open();
    let seq = fx.seq();
    let tx = fx.begin();
    assert_eq!(tx_kv(&tx, limit("app", "k", 1, 1000)), allowed(0));
    assert!(matches!(tx.request(TxRequest::Rollback), TxReply::Done));
    assert_eq!(fx.count("app", "k"), None, "a rollback takes the hit back");
    // The twin: the same with a commit. The hit is the only change, so the transaction commits for it.
    let tx = fx.begin();
    assert_eq!(tx_kv(&tx, limit("app", "k", 1, 1000)), allowed(0));
    let committed = u64::try_from(seq + 1).unwrap();
    assert_eq!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(committed));
    assert_eq!(fx.count("app", "k"), Some(1));
    // A refused hit changes nothing: no new number.
    let tx = fx.begin();
    assert_eq!(tx_kv(&tx, limit("app", "k", 1, 1000)), refused(1000));
    assert_eq!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(committed), "the number of the commit before");
    assert_eq!(fx.count("app", "k"), Some(1));
}

#[test]
fn the_trim_deletes_ended_windows_and_keeps_live_ones() {
    let fx = open();
    fx.kv(limit("app", "short", 5, 1000));
    fx.kv(limit("app", "long", 5, 5000));
    fx.clock.advance(Duration::from_millis(1000));
    assert_eq!(fx.limit_keys(), BTreeSet::from(["long".to_string(), "short".to_string()]), "both before the trim");
    fx.db.trim_now().unwrap();
    assert_eq!(fx.limit_keys(), BTreeSet::from(["long".to_string()]));
}

#[test]
fn limit_values_out_of_range_are_invalid_row_and_the_bounds_pass() {
    let fx = open();
    let long_key = "k".repeat(MAX_KV_KEY_BYTES);
    let bad = [
        (limit("app", "", 1, 1000), "key"),
        (limit("app", &format!("{long_key}k"), 1, 1000), "key"),
        (limit("app", "k", 0, 1000), "max"),
        (limit("app", "k", MAX_KV_LIMIT_MAX + 1, 1000), "max"),
        (limit("app", "k", 1, 0), "window"),
        (limit("app", "k", 1, MAX_KV_TTL_MS + 1), "window"),
        (costly("app", "k", 1, 1000, -1), "cost"),
        (costly("app", "k", 1, 1000, MAX_KV_LIMIT_MAX + 1), "cost"),
    ];
    for (op, field) in bad {
        let error = refusal(&fx, op.clone());
        assert_eq!((error.code, error.field.as_deref()), ("invalid_row", Some(field)), "{op:?}");
    }
    assert_eq!(fx.limit_keys(), BTreeSet::new(), "a refused value makes no counter");
    assert_eq!(fx.kv(limit("app", &long_key, MAX_KV_LIMIT_MAX, MAX_KV_TTL_MS)), allowed(MAX_KV_LIMIT_MAX - 1));
    assert_eq!(fx.kv(costly("app", "c", MAX_KV_LIMIT_MAX, 1000, MAX_KV_LIMIT_MAX)), allowed(0), "the most cost passes");
    assert_eq!(fx.kv(costly("app", "z", 1, 1000, 0)), allowed(1), "the least cost passes");
}

#[test]
fn a_hit_with_a_cost_counts_its_cost() {
    let fx = open();
    assert_eq!(fx.kv(costly("app", "k", 10, 1000, 4)), allowed(6));
    assert_eq!(fx.kv(costly("app", "k", 10, 1000, 4)), allowed(2));
    assert_eq!(fx.kv(costly("app", "k", 10, 1000, 4)), refused_with(2, 1000), "4 more is over the max of 10");
    assert_eq!(fx.count("app", "k"), Some(8), "the refused hit counted nothing");
    assert_eq!(fx.kv(costly("app", "k", 10, 1000, 2)), allowed(0), "2 more fill the window exactly");
    assert_eq!(fx.kv(limit("app", "k", 10, 1000)), refused(1000));
}

#[test]
fn a_refused_costly_hit_counts_nothing() {
    let fx = open();
    assert_eq!(fx.kv(costly("app", "k", 5, 1000, 3)), allowed(2));
    fx.clock.advance(Duration::from_millis(400));
    assert_eq!(fx.kv(costly("app", "k", 5, 1000, 3)), refused_with(2, 600));
    assert_eq!(fx.kv(costly("app", "k", 5, 1000, 3)), refused_with(2, 600), "the refusal before counted nothing");
    assert_eq!(fx.count("app", "k"), Some(3));
    // The twin: at the end of the window, the same hit starts a new window with its cost.
    fx.clock.advance(Duration::from_millis(600));
    assert_eq!(fx.kv(costly("app", "k", 5, 1000, 3)), allowed(2));
    assert_eq!(fx.count("app", "k"), Some(3));
    assert_eq!(fx.kv(costly("app", "k", 5, 1000, 2)), allowed(0));
}

#[test]
fn a_cost_above_max_is_refused_with_no_row() {
    let fx = open();
    assert_eq!(fx.kv(costly("app", "k", 5, 1000, 6)), refused_with(5, 0), "no window allows a cost above the max");
    assert_eq!(fx.count("app", "k"), None, "the refusal made no counter");
    assert_eq!(fx.kv(costly("app", "k", 5, 1000, 5)), allowed(0), "the window starts at this hit");
    assert_eq!(fx.kv(costly("app", "j", 5, 1000, 1)), allowed(4));
    assert_eq!(fx.kv(costly("app", "j", 5, 1000, 6)), refused_with(4, 0), "in a live window too");
    assert_eq!(fx.count("app", "j"), Some(1));
}

#[test]
fn a_zero_cost_hit_counts_nothing() {
    let fx = open();
    assert_eq!(fx.kv(costly("app", "k", 2, 1000, 0)), allowed(2));
    assert_eq!(fx.count("app", "k"), None, "a probe with no live window makes no counter");
    fx.clock.advance(Duration::from_millis(300));
    assert_eq!(fx.kv(costly("app", "k", 2, 1000, 1)), allowed(1));
    assert_eq!(fx.kv(costly("app", "k", 2, 1000, 0)), allowed(1));
    assert_eq!(fx.kv(costly("app", "k", 2, 1000, 1)), allowed(0));
    assert_eq!(fx.kv(costly("app", "k", 2, 1000, 1)), refused(1000), "the window starts at the first real hit, not at the probe");
    assert_eq!(fx.kv(costly("app", "k", 2, 1000, 0)), allowed(0), "a probe of a full window passes with remaining 0");
    assert_eq!(fx.count("app", "k"), Some(2));
    assert_eq!(fx.kv(costly("app", "k", 1, 1000, 0)), refused(1000), "a probe of a window above a lowered max is refused");
    fx.clock.advance(Duration::from_millis(1000));
    assert_eq!(fx.kv(costly("app", "k", 2, 1000, 0)), allowed(2), "a probe after the end of the window");
    assert_eq!(fx.count("app", "k"), Some(2), "the probe did not start a new window");
    assert_eq!(fx.kv(costly("app", "k", 2, 1000, 1)), allowed(1), "the next real hit starts the new window");
}

#[test]
fn parallel_hits_on_one_key_allow_exactly_max() {
    let fx = open();
    let threads = 16;
    let start = Barrier::new(threads);
    let answers: Vec<KvAnswer> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                ferrobase_spawn::spawn_scoped(scope, || {
                    start.wait();
                    (0..8).map(|_| fx.kv(limit("app", "k", 50, 60_000))).collect::<Vec<_>>()
                })
            })
            .collect();
        workers.into_iter().flat_map(|worker| worker.join().unwrap()).collect()
    });
    let remaining: BTreeSet<i64> = answers
        .iter()
        .filter_map(|answer| match answer {
            KvAnswer::Limit { allowed: true, remaining, .. } => Some(*remaining),
            _ => None,
        })
        .collect();
    let allowed_count = answers.iter().filter(|answer| matches!(answer, KvAnswer::Limit { allowed: true, .. })).count();
    let refused_count = answers.iter().filter(|answer| matches!(answer, KvAnswer::Limit { allowed: false, .. })).count();
    assert_eq!((allowed_count, refused_count), (50, 78));
    assert_eq!(remaining, (0..=49).collect::<BTreeSet<i64>>(), "each allowed hit has its own count");
    assert_eq!(fx.count("app", "k"), Some(50));
}

#[test]
fn a_limit_survives_a_reopen() {
    let fx = open();
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), allowed(2));
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), allowed(1));
    let fx = reopen(fx);
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), allowed(0));
    assert_eq!(fx.kv(limit("app", "k", 3, 1000)), refused(1000));
}

#[test]
fn raw_sql_cannot_read_or_write_kv_limits() {
    let fx = open();
    fx.kv(limit("app", "k", 1, 1000));
    let statements = [
        "SELECT * FROM _kv_limits",
        "SELECT count FROM _kv_limits WHERE package = 'app'",
        "SELECT count(*) FROM main._kv_limits",
        "SELECT * FROM \"_KV_LIMITS\"",
        "WITH x AS (SELECT * FROM _kv_limits) SELECT * FROM x",
        "SELECT (SELECT count FROM _kv_limits LIMIT 1)",
        "SELECT * FROM demo_notes WHERE title IN (SELECT key FROM _kv_limits)",
        "INSERT INTO _kv_limits (package, key, count, window_end) VALUES ('app', 'x', 1, 0)",
        "REPLACE INTO _kv_limits (package, key, count, window_end) VALUES ('app', 'k', 0, 0)",
        "INSERT INTO _kv_limits (package, key, count, window_end) VALUES ('app', 'k', 0, 0) ON CONFLICT (package, key) DO UPDATE SET count = 0",
        "UPDATE _kv_limits SET count = 0",
        "DELETE FROM _kv_limits",
        "DELETE FROM main._kv_limits WHERE key = 'k'",
        "DROP TABLE _kv_limits",
        "DROP INDEX _kv_limits_end",
        "ALTER TABLE _kv_limits RENAME TO limits_stolen",
        "CREATE TABLE limits_copy AS SELECT * FROM _kv_limits",
        "CREATE TEMP VIEW limits_view AS SELECT * FROM _kv_limits",
        "CREATE TEMP TRIGGER limits_spy AFTER INSERT ON demo_notes BEGIN DELETE FROM _kv_limits; END",
        "CREATE INDEX limits_by_count ON _kv_limits (count)",
        "PRAGMA table_info(_kv_limits)",
        "SELECT * FROM pragma_table_info('_kv_limits')",
        "SELECT name FROM sqlite_master WHERE name = '_kv_limits'",
    ];
    for text in statements {
        let error = fx.db.sql(origin(), text, &[]).unwrap_err();
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
    }
    assert_eq!(fx.count("app", "k"), Some(1), "nothing changed");
    // In a transaction too, and the transaction stays usable.
    let tx = fx.begin();
    for text in statements {
        let TxReply::Failed(error) = tx.request(TxRequest::Sql { text: text.into(), params: Vec::new(), scope: None }) else {
            panic!("{text} is not refused in a transaction")
        };
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
    }
    assert!(matches!(tx.request(TxRequest::Rollback), TxReply::Done));
    assert_eq!(fx.count("app", "k"), Some(1));
    assert_eq!(fx.kv(limit("app", "k", 1, 1000)), refused(1000), "the counter is as it was");
}
