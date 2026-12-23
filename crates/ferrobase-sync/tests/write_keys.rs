//! Idempotent writes over the protocol (spec section 9): the key of a `write` makes a repeat apply once.
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use std::time::Duration;

use ferrobase_data::{
    Busy, CollectionName, Database, HookCall, HookDeadline, HookError, HookInput, HookOutcome, HookReply, HookSession, HookTable, Op,
    Operation, Row, ServerCode, TxServer, User, Value, WriteError, WriteKey,
};
use ferrobase_sync::test_support::{Client, TestServer, start_with_server_code, test_id};
use serde_json::{Value as Json, json};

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

const KEY: &str = "0123456789abcdef0123456789abcdef";

/// Scripted server code with no JS: one `before` hook on the creates of `notes/notes` that counts its calls and refuses
/// the title "reject".
struct Counting(Arc<AtomicUsize>);

/// The session of a batch of `Counting`.
struct CountingSession {
    calls: Arc<AtomicUsize>,
    table: HookTable,
}

impl ServerCode for Counting {
    fn session(&self, _ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        let mut table = HookTable::default();
        table.before.insert((CollectionName::parse("notes/notes").unwrap(), Operation::Create), vec![0]);
        Ok(Some(Box::new(CountingSession { calls: self.0.clone(), table })))
    }

    fn guard(
        &self,
        _session: &mut dyn HookSession,
        _user: &User,
        _origin: &ferrobase_data::Origin,
        _ops: &[Op],
        _old: &[Option<Row>],
    ) -> Result<(), WriteError> {
        Ok(())
    }
}

impl HookSession for CountingSession {
    fn table(&self) -> &HookTable {
        &self.table
    }

    fn call(&mut self, call: HookCall, _tx: &mut dyn TxServer, _deadline: HookDeadline) -> HookOutcome {
        HookOutcome { reply: self.answer(call), cpu: Duration::ZERO }
    }
}

impl CountingSession {
    fn answer(&self, call: HookCall) -> Result<HookReply, HookError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let HookInput::Before { record, .. } = call.input else { return Ok(HookReply::Done) };
        match record.get("title") {
            Some(Value::Text(title)) if title == "reject" => {
                Err(HookError::Rejected { reason: "no".into(), message: "not this one".into(), field: None })
            }
            _ => Ok(HookReply::Record(record)),
        }
    }
}

async fn serve() -> (TestServer, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    (start_with_server_code(SCHEMA, Arc::new(Counting(calls.clone()))).await, calls)
}

fn insert(id: &str, title: &str, owner: &str) -> Json {
    json!([{"op": "insert", "collection": "notes/notes", "row": {"id": id, "title": title, "owner": owner}}])
}

fn rows(server: &TestServer) -> usize {
    let user = ferrobase_data::test_user(test_id("alice"), "member");
    server.rows_of(&user, "notes/notes", &Json::Null).unwrap().len()
}

/// Reads until the `writeResult` of `id`.
async fn result_of(client: &mut Client, id: &str) -> Json {
    loop {
        let message = client.next().await;
        if message["t"] == "writeResult" && message["id"] == id {
            return message;
        }
    }
}

#[tokio::test]
async fn two_connections_of_one_user_that_send_one_key_at_once_apply_it_once() {
    let (server, calls) = serve().await;
    // The users of the start are raw SQL: they moved the number with no commit.
    let base = server.database.seq().unwrap();
    let mut first = Client::connect(server.port, &test_id("alice")).await;
    let mut second = Client::connect(server.port, &test_id("alice")).await;
    let frame = |id: &str| json!({"t": "write", "id": id, "key": KEY, "ops": insert(&test_id("n1"), "a", &test_id("alice"))});
    first.send(frame("a1")).await;
    second.send(frame("b1")).await;
    let (one, two) = (result_of(&mut first, "a1").await, result_of(&mut second, "b1").await);
    assert_eq!((one["ok"].as_bool(), two["ok"].as_bool()), (Some(true), Some(true)), "{one} {two}");
    assert_eq!(one["seq"], two["seq"]);
    assert_eq!(one["seq"], base + 1);
    assert_eq!(rows(&server), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the batch ran once");
    assert_eq!(server.database.seq().unwrap(), base + 1);
}

#[tokio::test]
async fn a_repeat_on_a_new_connection_gets_the_original_seq_and_makes_no_commit() {
    let (server, calls) = serve().await;
    let base = server.database.seq().unwrap();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let first = alice.write_keyed("w1", KEY, insert(&test_id("n1"), "a", &test_id("alice"))).await;
    assert_eq!(first["seq"], base + 1);
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    assert_eq!(bob.write("w2", insert(&test_id("n2"), "b", &test_id("bob"))).await["seq"], base + 2);
    // Alice's socket is gone; she sends the write again on a new one, and the ready has seq base + 2.
    drop(alice);
    let mut again = Client::connect(server.port, &test_id("alice")).await;
    let repeat = again.write_keyed("w1", KEY, insert(&test_id("n1"), "a", &test_id("alice"))).await;
    assert_eq!((repeat["ok"].as_bool(), repeat["seq"].as_u64()), (Some(true), Some(base + 1)), "{repeat}");
    assert_eq!(server.database.seq().unwrap(), base + 2);
    assert_eq!(calls.load(Ordering::SeqCst), 2, "no hook ran for the repeat");
    // A marker commit after the repeat: its commit frame is the first frame that the new connection gets.
    assert_eq!(bob.write("w3", insert(&test_id("n3"), "c", &test_id("bob"))).await["seq"], base + 3);
    assert_eq!(again.next().await, json!({"t": "commit", "seq": base + 3}));
}

#[tokio::test]
async fn the_key_of_another_user_is_a_separate_key() {
    let (server, _calls) = serve().await;
    let base = server.database.seq().unwrap();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    assert_eq!(alice.write_keyed("w1", KEY, insert(&test_id("n1"), "a", &test_id("alice"))).await["seq"], base + 1);
    // Bob's write with the same key and the same ops runs as his own: the create rule denies it for him.
    let same = bob.write_keyed("w1", KEY, insert(&test_id("n1"), "a", &test_id("alice"))).await;
    assert_eq!((same["ok"].as_bool(), same["error"]["code"].as_str()), (Some(false), Some("rule_denied")), "{same}");
}

#[tokio::test]
async fn another_user_with_the_same_key_and_other_ops_is_no_key_reused() {
    let (server, _calls) = serve().await;
    let base = server.database.seq().unwrap();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    assert_eq!(alice.write_keyed("w1", KEY, insert(&test_id("n1"), "a", &test_id("alice"))).await["seq"], base + 1);
    let other = bob.write_keyed("w2", KEY, insert(&test_id("n2"), "b", &test_id("bob"))).await;
    assert_eq!((other["ok"].as_bool(), other["seq"].as_u64()), (Some(true), Some(base + 2)), "{other}");
}

#[tokio::test]
async fn the_same_key_with_other_ops_is_key_reused() {
    let (server, _calls) = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(alice.write_keyed("w1", KEY, insert(&test_id("n1"), "a", &test_id("alice"))).await["ok"], true);
    let reused = alice.write_keyed("w2", KEY, insert(&test_id("n1"), "SECRET-OTHER", &test_id("alice"))).await;
    assert_eq!((reused["ok"].as_bool(), reused["error"]["code"].as_str()), (Some(false), Some("key_reused")), "{reused}");
    assert!(!reused.to_string().contains("SECRET-OTHER"));
    assert_eq!(rows(&server), 1);
}

#[tokio::test]
async fn a_refused_write_sent_again_gets_the_same_refusal_and_no_hook_runs() {
    let (server, calls) = serve().await;
    let base = server.database.seq().unwrap();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let first = alice.write_keyed("w1", KEY, insert(&test_id("n1"), "reject", &test_id("alice"))).await;
    assert_eq!(first["error"]["code"], "rejected", "{first}");
    assert_eq!((first["error"]["reason"].as_str(), first["error"]["message"].as_str()), (Some("no"), Some("not this one")), "{first}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let again = alice.write_keyed("w1", KEY, insert(&test_id("n1"), "reject", &test_id("alice"))).await;
    assert_eq!(again["error"], first["error"]);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the hook did not run for the repeat");
    assert_eq!(server.database.seq().unwrap(), base, "a refusal makes no commit");
}

/// A batch whose changes cancel out (an insert, then a delete of the row) has no change: its `writeResult` has the
/// current number, and no `commit` frame comes for it. The next write gets the next number, and its `commit` is the
/// next frame after the `commit` of the first write.
#[tokio::test]
async fn a_batch_whose_changes_cancel_out_answers_the_current_seq_and_sends_no_commit() {
    let (server, _calls) = serve().await;
    let base = server.database.seq().unwrap();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(alice.write("w1", insert(&test_id("n1"), "a", &test_id("alice"))).await["seq"], base + 1);
    let mut gone = insert(&test_id("n2"), "b", &test_id("alice"));
    gone.as_array_mut().unwrap().push(json!({"op": "delete", "collection": "notes/notes", "id": test_id("n2")}));
    let result = alice.write_keyed("w2", KEY, gone.clone()).await;
    assert_eq!((result["ok"].as_bool(), result["seq"].as_u64()), (Some(true), Some(base + 1)), "{result}");
    assert_eq!(server.database.seq().unwrap(), base + 1);
    assert_eq!(alice.next().await, json!({"t": "commit", "seq": base + 1}));
    // A marker commit: its frame is the next one, so no frame came for the batch with no change.
    assert_eq!(alice.write("w3", insert(&test_id("n3"), "c", &test_id("alice"))).await["seq"], base + 2);
    assert_eq!(alice.next().await, json!({"t": "commit", "seq": base + 2}));
    // The key holds the first answer: a resend gets it, and the key with another payload is `key_reused`.
    let again = alice.write_keyed("w4", KEY, gone).await;
    assert_eq!((again["ok"].as_bool(), again["seq"].as_u64()), (Some(true), Some(base + 1)), "{again}");
    let other = alice.write_keyed("w5", KEY, insert(&test_id("n4"), "d", &test_id("alice"))).await;
    assert_eq!(other["error"]["code"], "key_reused", "{other}");
    assert_eq!(rows(&server), 2);
}

#[tokio::test]
async fn a_key_that_does_not_fit_or_is_missing_is_invalid_message() {
    let (server, calls) = serve().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    for (n, key) in ["short", "0123456789abcdef 0123", &"a".repeat(65), ""].into_iter().enumerate() {
        let id = format!("w{n}");
        let result = alice.write_keyed(&id, key, insert(&test_id("n1"), "a", &test_id("alice"))).await;
        assert_eq!((result["ok"].as_bool(), result["error"]["code"].as_str()), (Some(false), Some("invalid_message")), "{key:?}: {result}");
        assert!(!result["error"]["message"].as_str().unwrap().contains("0123456789abcdef 0123"));
    }
    alice.send(json!({"t": "write", "id": "nokey", "ops": insert(&test_id("n1"), "a", &test_id("alice"))})).await;
    let missing = result_of(&mut alice, "nokey").await;
    assert_eq!(missing["error"]["code"], "invalid_message", "{missing}");
    assert_eq!((rows(&server), calls.load(Ordering::SeqCst)), (0, 0));
}

/// Scripted server code whose pool can be full (`busy`: each session is `Busy`), and whose guard can lose a race: with
/// `racer` set, the guard first commits the same key itself (another connection of the user that was faster), then
/// fails with an error that is not a decision (`server_error`).
#[derive(Default)]
struct Racing {
    busy: AtomicBool,
    racer: Mutex<Option<Arc<Database>>>,
}

/// A session of `Racing`: no hook.
struct EmptySession(HookTable);

impl HookSession for EmptySession {
    fn table(&self) -> &HookTable {
        &self.0
    }

    fn call(&mut self, _call: HookCall, _tx: &mut dyn TxServer, _deadline: HookDeadline) -> HookOutcome {
        HookOutcome { reply: Ok(HookReply::Done), cpu: Duration::ZERO }
    }
}

impl ServerCode for Racing {
    fn session(&self, _ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        if self.busy.load(Ordering::SeqCst) {
            return Err(Busy);
        }
        Ok(Some(Box::new(EmptySession(HookTable::default()))))
    }

    fn guard(
        &self,
        _session: &mut dyn HookSession,
        user: &User,
        _origin: &ferrobase_data::Origin,
        ops: &[Op],
        _old: &[Option<Row>],
    ) -> Result<(), WriteError> {
        let racer = self.racer.lock().unwrap().take();
        if let Some(database) = racer {
            database.write_keyed(user, &WriteKey::parse(KEY).unwrap(), ops.to_vec()).unwrap();
            return Err(WriteError::ServerError("the guard failed after the twin committed".into()));
        }
        Ok(())
    }
}

/// Final review of 3a, item 1: the resend of a committed write gets its stored answer also when no write runtime is
/// free. The stored answer is read before the session; a full pool used to answer `server_busy` first.
#[tokio::test]
async fn the_resend_of_a_committed_write_gets_its_answer_when_the_pool_is_full() {
    let code = Arc::new(Racing::default());
    let server = start_with_server_code(SCHEMA, code.clone()).await;
    let base = server.database.seq().unwrap();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let first = alice.write_keyed("w1", KEY, insert(&test_id("n1"), "a", &test_id("alice"))).await;
    assert_eq!(first["seq"], base + 1, "{first}");
    code.busy.store(true, Ordering::SeqCst);
    let repeat = alice.write_keyed("w2", KEY, insert(&test_id("n1"), "a", &test_id("alice"))).await;
    assert_eq!((repeat["ok"].as_bool(), repeat["seq"].as_u64()), (Some(true), Some(base + 1)), "{repeat}");
    assert_eq!(rows(&server), 1);
}

/// Final review of 3a, item 6: a guard error that is not a decision, after a twin of the write committed the same key,
/// is not the answer: the key is read again, and the committed write gets its stored answer. A committed write is
/// never refused.
#[tokio::test]
async fn a_guard_error_after_the_twin_committed_gives_the_stored_answer() {
    let code = Arc::new(Racing::default());
    let server = start_with_server_code(SCHEMA, code.clone()).await;
    *code.racer.lock().unwrap() = Some(server.database.clone());
    let base = server.database.seq().unwrap();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let result = alice.write_keyed("w1", KEY, insert(&test_id("n1"), "a", &test_id("alice"))).await;
    assert_eq!((result["ok"].as_bool(), result["seq"].as_u64()), (Some(true), Some(base + 1)), "{result}");
    assert_eq!(rows(&server), 1);
}
