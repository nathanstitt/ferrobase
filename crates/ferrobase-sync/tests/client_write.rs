//! The dry run of `client_write::write_batch` (plan remote-cli-1, Task 3, ruling 4): a dry run has no key, so a
//! refusal of its guard is not stored and a stored answer is never its answer.
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use ferrobase_data::{
    Busy, CollectionName, HookCall, HookDeadline, HookInput, HookOutcome, HookReply, HookSession, HookTable, Op, Operation, Origin, Row,
    ServerCode, TxServer, User, Value, WriteError, WriteKey, WriteSource,
};
use ferrobase_sync::{
    client_write::{ClientWritten, WriteMode, write_batch},
    test_support::{TestServer, start, test_id},
};
use serde_json::json;

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": {},
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        }
    }
}"#;

/// The key texts of the tests. The request id of each dry run is the text of a key of a real write of the same ops, so
/// that a dry run that kept a refusal, or read an answer, under a key made from its request would show it.
const FIRST_KEY: &str = "dryrun0123456789first";
const SECOND_KEY: &str = "dryrun0123456789second";

/// Server code with no hook: one guard that counts its calls and refuses each batch while `refuse` is set.
#[derive(Default)]
struct Gate {
    refuse: AtomicBool,
    calls: AtomicUsize,
}

/// The session of a batch of `Gate`: no hook.
struct EmptySession(HookTable);

impl HookSession for EmptySession {
    fn table(&self) -> &HookTable {
        &self.0
    }

    fn call(&mut self, _call: HookCall, _tx: &mut dyn TxServer, _deadline: HookDeadline) -> HookOutcome {
        HookOutcome { reply: Ok(HookReply::Done), cpu: Duration::ZERO }
    }
}

impl ServerCode for Gate {
    fn session(&self, _ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        Ok(Some(Box::new(EmptySession(HookTable::default()))))
    }

    fn guard(
        &self,
        _session: &mut dyn HookSession,
        _user: &User,
        _origin: &Origin,
        _ops: &[Op],
        _old: &[Option<Row>],
    ) -> Result<(), WriteError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.refuse.load(Ordering::SeqCst) {
            return Err(WriteError::Rejected { reason: "gate_closed".into(), message: "the gate is closed".into(), field: None });
        }
        Ok(())
    }
}

/// Server code with one guard and one `before` hook of `notes/notes` create: each records the source of the origin that
/// it gets, the guard as `guard` and the hook as `before`.
#[derive(Default)]
struct Sources(Arc<Mutex<Vec<(&'static str, WriteSource)>>>);

/// The session of a batch of `Sources`: the `before` hook records the source of its call and gives the record back.
struct SourceSession(HookTable, Arc<Mutex<Vec<(&'static str, WriteSource)>>>);

impl HookSession for SourceSession {
    fn table(&self) -> &HookTable {
        &self.0
    }

    fn call(&mut self, call: HookCall, _tx: &mut dyn TxServer, _deadline: HookDeadline) -> HookOutcome {
        self.1.lock().unwrap().push(("before", call.origin.source));
        let reply = match call.input {
            HookInput::Before { record, .. } => HookReply::Record(record),
            _ => HookReply::Done,
        };
        HookOutcome { reply: Ok(reply), cpu: Duration::ZERO }
    }
}

impl ServerCode for Sources {
    fn session(&self, _ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        let mut table = HookTable::default();
        table.before.insert((notes(), Operation::Create), vec![0]);
        Ok(Some(Box::new(SourceSession(table, self.0.clone()))))
    }

    fn guard(
        &self,
        _session: &mut dyn HookSession,
        _user: &User,
        origin: &Origin,
        _ops: &[Op],
        _old: &[Option<Row>],
    ) -> Result<(), WriteError> {
        self.0.lock().unwrap().push(("guard", origin.source));
        Ok(())
    }
}

/// A client batch is the one write whose hooks see the origin `client`: its guard and its `before` hook get the source
/// `Client`, for a real write and for a dry run.
#[tokio::test]
async fn the_guard_and_the_hooks_of_a_client_batch_see_the_source_client() {
    let server = start(SCHEMA).await;
    let code = Sources::default();
    let user = alice();
    let first = key(FIRST_KEY);
    let real = write_batch(&server.database, &code, (&user, None), WriteMode::Keyed(&first), insert("n1", "a"), "r1".into());
    assert!(matches!(real, Ok(ClientWritten::Committed(_))), "{real:?}");
    let dry = write_batch(&server.database, &code, (&user, None), WriteMode::DryRun, insert("n2", "b"), "r2".into());
    assert!(matches!(dry, Ok(ClientWritten::DryRun(_))), "{dry:?}");
    let client = [("guard", WriteSource::Client), ("before", WriteSource::Client)];
    assert_eq!(*code.0.lock().unwrap(), [client, client].concat());
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn insert(short: &str, title: &str) -> Vec<Op> {
    let row = [("id", text(&test_id(short))), ("title", text(title)), ("owner", text(&test_id("alice")))];
    vec![Op::Insert { collection: notes(), row: row.into_iter().map(|(field, value)| (field.to_string(), value)).collect() }]
}

fn retitle(short: &str, title: &str) -> Vec<Op> {
    vec![Op::Update { collection: notes(), id: test_id(short).into(), set: [("title".to_string(), text(title))].into_iter().collect() }]
}

fn rows(server: &TestServer) -> usize {
    server.rows_of(&alice(), "notes/notes", &serde_json::Value::Null).unwrap().len()
}

fn key(text: &str) -> WriteKey {
    WriteKey::parse(text).unwrap()
}

/// D5: a guard refuses a dry run; the real write of the same ops with a fresh key runs the guard again and gets the
/// refusal; when the guard passes, a real write commits.
#[tokio::test]
async fn a_dry_run_does_not_store_a_refusal() {
    let server = start(SCHEMA).await;
    let gate = Gate::default();
    gate.refuse.store(true, Ordering::SeqCst);
    let user = alice();

    let dry = write_batch(&server.database, &gate, (&user, None), WriteMode::DryRun, insert("n1", "a"), FIRST_KEY.into());
    let refusal = dry.expect_err("the guard refuses the dry run");
    assert_eq!((refusal.code(), refusal.reason()), ("rejected", Some("gate_closed")), "{refusal:?}");
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);

    let first = key(FIRST_KEY);
    let real = write_batch(&server.database, &gate, (&user, None), WriteMode::Keyed(&first), insert("n1", "a"), "r1".into());
    let refusal = real.expect_err("the guard refuses the real write");
    assert_eq!((refusal.code(), refusal.reason()), ("rejected", Some("gate_closed")), "{refusal:?}");
    assert_eq!(gate.calls.load(Ordering::SeqCst), 2, "the real write runs the guard again");

    gate.refuse.store(false, Ordering::SeqCst);
    let second = key(SECOND_KEY);
    let real = write_batch(&server.database, &gate, (&user, None), WriteMode::Keyed(&second), insert("n1", "a"), "r2".into());
    assert!(matches!(real, Ok(ClientWritten::Committed(_))), "{real:?}");
    assert_eq!(gate.calls.load(Ordering::SeqCst), 3);
    assert_eq!(rows(&server), 1);
}

/// D6: with a key that has a stored answer, a dry run of the same ops gives the records, not the stored number, and
/// commits nothing.
#[tokio::test]
async fn a_dry_run_never_reads_the_key_store() {
    let server = start(SCHEMA).await;
    let seed =
        json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n0"), "title": "zero", "owner": test_id("alice")}}]);
    server.write_full(seed).unwrap();
    let gate = Gate::default();
    let user = alice();
    let first = key(FIRST_KEY);
    let real = write_batch(&server.database, &gate, (&user, None), WriteMode::Keyed(&first), retitle("n0", "stored"), "r1".into());
    let Ok(ClientWritten::Committed(written)) = real else { panic!("the real write: {real:?}") };
    let seq = server.database.seq().unwrap();
    assert_eq!(written.seq, seq);

    let dry = write_batch(&server.database, &gate, (&user, None), WriteMode::DryRun, retitle("n0", "stored"), FIRST_KEY.into());

    let Ok(ClientWritten::DryRun(records)) = dry else { panic!("a dry run gives records: {dry:?}") };
    assert_eq!(records.len(), 1);
    let record = records[0].as_ref().expect("the record of the update");
    assert_eq!(record.get("title"), Some(&text("stored")));
    assert_eq!(server.database.seq().unwrap(), seq, "a dry run commits nothing");
}
