//! The read-only mode at the writer (plan 9-1, Task 2, ruling 14): each write command is refused with `read_only` while the
//! mode is on, a read still passes, nothing moves the sequence number, and each write passes again after `leave`. The
//! writes of an `on_enter` hook pass and are in the number that the enter gives. The tests of the binary
//! (`crates/ferrobase/tests/read_only.rs`) cover the surfaces; this file covers each command of the writer, one by one, so
//! that a mutation of one refusal fails here on its assertion.
use crate::support;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::departures::Watch;
use ferrobase_data::read_only::PastLimit;
use ferrobase_data::{
    Authority, CollectionName, Database, KvOp, NewJob, NextGeneration, Op, Options, Origin, PackageName, Row, Schema, Value, WriteError,
    WriteKey, WriterError, test_id, test_user,
};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": { "fields": { "title": { "type": "text", "required": true } }, "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} } }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn open(dir: &Path) -> Database {
    let db = Database::open(&dir.join("data"), schema(), Options::default()).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn insert(id: &str) -> Vec<Op> {
    let row: Row = [("id".to_string(), Value::Text(test_id(id))), ("title".to_string(), Value::Text("t".into()))].into();
    vec![Op::Insert { collection: CollectionName::parse("demo/notes").unwrap(), row }]
}

fn kv_set(key: &str) -> KvOp {
    KvOp::Set { package: "demo".to_string(), key: key.to_string(), value: "1".to_string(), ttl_ms: None, if_absent: false }
}

fn origin() -> Origin {
    Origin::new("r1".to_string(), None)
}

fn enter(db: &Database) -> u64 {
    tokio::runtime::Runtime::new().unwrap().block_on(db.enter_read_only()).unwrap()
}

/// `ok`, or the code (the debug text for a writer error) of the refusal.
fn code<T, E>(result: Result<T, E>, of: impl Fn(&E) -> String) -> String {
    result.map_or_else(|error| of(&error), |_| "ok".to_string())
}

/// The `also` step of a write: a raw update of the notes.
fn also_write(tx: &rusqlite::Transaction<'_>) -> Result<(), WriteError> {
    tx.execute("UPDATE demo_notes SET title = 'also'", []).map(drop).map_err(|error| WriteError::Storage(error.to_string()))
}

fn debug<E: std::fmt::Debug>(error: &E) -> String {
    format!("{error:?}")
}

/// The outcome of each write command of the writer for the rows and keys of `tag`. A stored refusal answers with its own
/// code (`rejected`) when it is stored.
fn write_each(db: &Database, tag: &str) -> Vec<(&'static str, String)> {
    let write_code = |error: &WriteError| error.code().to_string();
    let job = NewJob { package: "demo".to_string(), name: "j".to_string(), payload: "{}".to_string(), key: None, delay_ms: 0 };
    let retention = Duration::from_secs(86_400);
    let watch = Watch { collection: CollectionName::parse("demo/notes").unwrap(), scope_column: "title".to_string(), retention };
    let key = WriteKey::parse(&format!("key-of-{tag}-0123456789")).unwrap();
    let rejected = WriteError::Rejected { reason: "no".to_string(), message: "no".to_string(), field: None };
    let user = test_user(test_id("alice"), "member");
    let demo = PackageName::parse("demo").unwrap();
    vec![
        ("write", code(db.write_as(&Authority::Full, insert(&format!("{tag}-w"))), write_code)),
        // A batch with no op whose `also` step writes (`Database::write_checked_also`) is a write too.
        (
            "write_also",
            code(
                db.write_checked_also(
                    &Authority::Full,
                    origin(),
                    (Vec::new(), Vec::new()),
                    (None, ferrobase_data::Decided::default()),
                    &ferrobase_data::WriteAlso::step(also_write),
                ),
                write_code,
            ),
        ),
        ("system", code(db.system_write(insert(&format!("{tag}-s")), |_| Ok(())), write_code)),
        ("kv", code(db.kv(kv_set(tag), None), |e| e.code.to_string())),
        ("enqueue", code(db.enqueue_job(&origin(), job, None), |e| e.code.to_string())),
        ("jobs", code(db.claim_job(ferrobase_data::JobKind::Job, "[]"), write_code)),
        ("code", code(db.code_issue("demo", &format!("{tag}-code"), "p", "s", [7; 32], i64::MAX, None, None), |e| e.code.to_string())),
        ("cron", code(db.cron_sync("demo", Vec::new()), |e| e.code.to_string())),
        ("sql", code(db.sql(origin(), "UPDATE demo_notes SET title = 'raw'", &[]), |e| e.code.to_string())),
        ("watch", code(db.watch(&demo, vec![watch], &|_| true), |e| e.code().to_string())),
        ("store_refusal", code(db.store_refusal_for(&user, &key, &insert(tag), &rejected), write_code)),
        ("run", code(db.with_writer(|_| ()), debug)),
        ("trim", code(db.trim_now(), debug)),
        ("operation", code(db.operation(|_| Ok(()), NextGeneration { schema: schema(), access: None }, || {}), debug)),
    ]
}

fn all_ok() -> Vec<(&'static str, String)> {
    let mut ok: Vec<(&'static str, String)> = ["write", "write_also", "system", "kv", "enqueue", "jobs", "code", "cron", "sql", "watch"]
        .into_iter()
        .map(|kind| (kind, "ok".to_string()))
        .collect();
    ok.push(("store_refusal", "rejected".to_string()));
    ok.extend(["run", "trim", "operation"].into_iter().map(|kind| (kind, "ok".to_string())));
    ok
}

fn all_refused() -> Vec<(&'static str, String)> {
    let mut refused: Vec<(&'static str, String)> =
        ["write", "write_also", "system", "kv", "enqueue", "jobs", "code", "cron", "sql", "watch", "store_refusal"]
            .into_iter()
            .map(|kind| (kind, "read_only".to_string()))
            .collect();
    refused.push(("run", "ReadOnly".to_string()));
    refused.push(("trim", "ReadOnly".to_string()));
    refused.push(("operation", "Writer(ReadOnly)".to_string()));
    refused
}

/// Mutation: remove the refusal of one command kind (`WriterCommand::writes` gives false for it) → its entry is `ok`.
#[test]
fn each_write_command_is_refused_while_the_mode_is_on() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    assert_eq!(write_each(&db, "before"), all_ok(), "each command passes before the mode");
    let seq = enter(&db);
    assert!(db.read_only().is_on());
    assert_eq!(db.seq().unwrap(), seq, "the enter gives the number of the last commit");
    assert_eq!(write_each(&db, "during"), all_refused(), "each command is refused in the mode");
    assert_eq!(db.seq().unwrap(), seq, "no refused command moved the number");
    // A read passes; an empty batch with no key only reads the number.
    assert_eq!(db.kv(KvOp::Get { package: "demo".to_string(), key: "before".to_string() }, None).map(drop).map_err(|e| e.code), Ok(()));
    assert_eq!(db.write_as(&Authority::Full, Vec::new()).unwrap(), seq);
    db.leave_read_only();
    assert!(!db.read_only().is_on());
    assert_eq!(write_each(&db, "after"), all_ok(), "each command passes after the mode");
    assert!(db.seq().unwrap() > seq);
}

/// F2 of the review: a hook writes a row while the enter runs. The row commits, the number that the enter gives includes
/// it, and a write after the enter is refused. Mutation: the hooks run after the mode is on → the hook's write is
/// refused.
#[test]
fn the_writes_of_a_hook_pass_and_are_in_the_number_of_the_enter() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = Arc::new(open(dir.path()));
    let before = db.seq().unwrap();
    let (seen, saw) = std::sync::mpsc::channel();
    let hook_db = db.clone();
    db.read_only().on_enter(Box::new(move || {
        let (seen, db) = (seen.clone(), hook_db.clone());
        Box::pin(async move {
            let on = db.read_only().is_on();
            let written = ferrobase_spawn::spawn_blocking(move || db.write_as(&Authority::Full, insert("from-hook"))).await.unwrap();
            let _ = seen.send((on, written.map_err(|error| error.code().to_string())));
        })
    }));
    let seq = enter(&db);
    let (on, written) = saw.try_recv().expect("the hook ran");
    assert!(!on, "the mode is not on while the hook runs");
    let hook_seq = written.expect("the write of the hook passes");
    assert!(hook_seq > before);
    assert_eq!(seq, hook_seq, "the number of the enter includes the write of the hook");
    assert!(db.read_only().is_on());
    assert_eq!(db.write_as(&Authority::Full, insert("after-enter")).map_err(|error| error.code()), Err("read_only"));
    assert_eq!(db.seq().unwrap(), seq);
}

/// Polls `future` one time.
async fn poll_once<F: std::future::Future>(future: &mut std::pin::Pin<&mut F>) -> std::task::Poll<F::Output> {
    std::future::poll_fn(|cx| std::task::Poll::Ready(future.as_mut().poll(cx))).await
}

/// Plan 9-1, Task 6 (a carried item of Task 2): an enter that is dropped while its hooks run undoes its hold, and an enter
/// whose hooks pass their limit fails with `HooksLimit` and undoes its hold: the runs start again and each write passes.
/// The twin: an enter whose hooks end before the limit holds the app and turns the mode on. Mutation: no undo → the app
/// stays held.
#[test]
fn an_enter_that_is_dropped_or_past_its_limit_undoes_its_hold() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    db.read_only().on_enter(Box::new(|| Box::pin(std::future::pending())));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let entering = db.enter_read_only();
        tokio::pin!(entering);
        assert!(poll_once(&mut entering).await.is_pending(), "the hook does not end");
        assert!(db.read_only().is_held(), "the hooks run with the hold");
    });
    assert!(!db.read_only().is_held(), "a dropped enter undoes its hold");
    let limited = runtime.block_on(db.enter_read_only_within(Box::pin(std::future::ready(())), PastLimit::Fail));
    assert!(matches!(limited, Err(WriterError::HooksLimit)), "{limited:?}");
    assert!(!db.read_only().is_held() && !db.read_only().is_on(), "an enter past its limit undoes its hold");
    assert_eq!(db.write_as(&Authority::Full, insert("after-limit")).map(drop).map_err(|error| error.code()), Ok(()));
    let twin = ferrobase_testlog::private_tempdir();
    let db = open(twin.path());
    db.read_only().on_enter(Box::new(|| Box::pin(std::future::ready(()))));
    let entered = runtime.block_on(db.enter_read_only_within(Box::pin(std::future::pending()), PastLimit::Fail));
    assert!(entered.is_ok(), "{entered:?}");
    assert!(db.read_only().is_held() && db.read_only().is_on());
}

/// Plan 9-1, Task 6 (ruling of fix round 1): with `PastLimit::TurnOn` (the close of an org), an enter whose hooks pass
/// their limit still turns the mode on, and a write is refused. The twin is `PastLimit::Fail` above, where the same enter
/// fails. Mutation: `TurnOn` fails as `Fail` does → the enter is an error.
#[test]
fn an_enter_of_a_close_past_its_limit_turns_the_mode_on() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    db.read_only().on_enter(Box::new(|| Box::pin(std::future::pending())));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let entered = runtime.block_on(db.enter_read_only_within(Box::pin(std::future::ready(())), PastLimit::TurnOn));
    assert!(entered.is_ok(), "{entered:?}");
    assert!(db.read_only().is_held() && db.read_only().is_on(), "the mode is on after the limit");
    assert_eq!(db.write_as(&Authority::Full, insert("after-limit")).map(drop).map_err(|error| error.code()), Err("read_only"));
}

/// Plan 9-1, Task 6: an enter whose hooks pass their limit while the mode is on from an earlier enter leaves the mode on:
/// the undo restores the state before the enter, not "off".
#[test]
fn an_enter_past_its_limit_keeps_a_mode_that_was_on() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    enter(&db);
    db.read_only().on_enter(Box::new(|| Box::pin(std::future::pending())));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let limited = runtime.block_on(db.enter_read_only_within(Box::pin(std::future::ready(())), PastLimit::Fail));
    assert!(matches!(limited, Err(WriterError::HooksLimit)), "{limited:?}");
    assert!(db.read_only().is_held() && db.read_only().is_on(), "the mode of the earlier enter stays on");
}
