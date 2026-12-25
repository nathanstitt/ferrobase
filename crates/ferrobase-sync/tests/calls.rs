//! The call service of the hub and the bound of calls in flight (protocol 8, spec 8.2), with a `FakeCalls` for the
//! server code. Each refusal has a twin that passes. No test waits on time: a test waits on a frame or on a gate.
use std::sync::Arc;

use ferrobase_data::UserId;
use ferrobase_sync::{
    auth::{CLOSE_SESSION_ENDED, SessionKind, Sockets},
    calls::{CallAnswer, CallFuture, CallRequest, Calls, FunctionScope},
    protocol::ErrorBody,
    test_support::{Client, FakeCalls, HANG_GUARD, TestAuthenticator, TestServer, start_with_calls, test_id},
};
use serde_json::{Value, json};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        }
    }
}"#;

fn ok(value: Value, seq: Option<u64>) -> CallAnswer {
    CallAnswer::of(Ok(value), seq)
}

async fn serve(calls: &Arc<FakeCalls>) -> TestServer {
    start_with_calls(SCHEMA, calls.clone()).await
}

fn call(id: &str, name: &str) -> Value {
    json!({"t": "call", "id": id, "name": name, "args": {"x": 1}})
}

/// The code of a refused call, after a check that the frame is a `callResult` of `id` that did not succeed.
fn refusal(answer: &Value, id: &str) -> String {
    assert_eq!(
        (answer["t"].as_str(), answer["id"].as_str(), answer["ok"].as_bool()),
        (Some("callResult"), Some(id), Some(false)),
        "{answer}"
    );
    answer["error"]["code"].as_str().unwrap_or_default().to_string()
}

fn passed(answer: &Value, id: &str) {
    assert_eq!(
        (answer["t"].as_str(), answer["id"].as_str(), answer["ok"].as_bool()),
        (Some("callResult"), Some(id), Some(true)),
        "{answer}"
    );
}

/// A call in flight when its user ends does not run on after the connection releases what it holds: the release aborts
/// it, before the close frame. Held step: the task waits after its close frame, so the end of the task (whose drop also
/// aborts the calls) has not come yet.
#[tokio::test]
async fn a_call_in_flight_is_aborted_when_a_revoke_ends_the_connection() {
    let calls = FakeCalls::new();
    calls.answer("notes.add", FunctionScope::Write, ok(json!(null), None));
    let gate = calls.gate("notes.add");
    let server = serve(&calls).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(call("c1", "notes.add")).await;
    gate.wait_reached(1).await;
    let closes = server.hub.hold_closes().await;
    Sockets::end_user(server.hub.as_ref(), &UserId::from(test_id("alice")));
    server.hub.until("the task sent its close frame", |hub| hub.held_closes() == 1).await;
    gate.wait_dropped(1).await;
    drop(closes);
    assert_eq!(client.close_code().await, Some(CLOSE_SESSION_ENDED));
}

#[tokio::test]
async fn a_call_gets_its_answer() {
    let calls = FakeCalls::new();
    calls.answer("notes.add", FunctionScope::Write, ok(json!({"n": 1}), None));
    let server = serve(&calls).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(call("c1", "notes.add")).await;
    let answer = client.next().await;
    assert_eq!(answer, json!({"t": "callResult", "id": "c1", "ok": true, "value": {"n": 1}}));
    assert_eq!(calls.requests(), vec![("notes.add".to_string(), "c1".to_string(), json!({"x": 1}))]);
    assert_eq!(calls.request_users(), vec![test_id("alice")]);
}

#[tokio::test]
async fn an_ok_answer_carries_its_seq_and_a_failed_one_carries_it_in_the_error() {
    let calls = FakeCalls::new();
    calls.answer("notes.add", FunctionScope::Write, ok(json!(null), Some(7)));
    let failed = CallAnswer::of(Err(ErrorBody::new("rejected", "no".into())), Some(8));
    calls.answer("notes.fail", FunctionScope::Write, failed);
    let server = serve(&calls).await;
    // Commits 1 to 8 are seen before the connection starts, so no answer waits for a later commit.
    for n in 0..8 {
        server.write_full(insert_note(&format!("n{n}"))).unwrap();
    }
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(call("c1", "notes.add")).await;
    let answer = client.next().await;
    passed(&answer, "c1");
    assert_eq!(answer["seq"], 7, "{answer}");
    client.send(call("c2", "notes.fail")).await;
    let answer = client.next().await;
    assert_eq!(refusal(&answer, "c2"), "rejected");
    assert_eq!((answer["error"]["seq"].as_u64(), answer.get("seq")), (Some(8), None), "{answer}");
}

#[tokio::test]
async fn seventeen_calls_at_once() {
    let calls = FakeCalls::new();
    calls.answer("notes.slow", FunctionScope::Read, ok(json!(1), None));
    let gate = calls.gate("notes.slow");
    let server = serve(&calls).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for n in 0..16 {
        client.send(call(&format!("c{n}"), "notes.slow")).await;
    }
    gate.wait_reached(16).await;
    assert_eq!(calls.requests().len(), 16);
    // A ping follows the call: with no bound the call would run and the next frame would be the pong, not a hang.
    client.send(call("c16", "notes.slow")).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(refusal(&client.next().await, "c16"), "too_many_calls");
    assert_eq!(client.next().await["t"], "pong");
    assert_eq!(calls.requests().len(), 16, "the refused call did not run");

    // The twin: one answer frees one place, and a new call runs.
    gate.release();
    let first = client.next().await;
    passed(&first, first["id"].as_str().unwrap_or_default());
    client.send(call("c17", "notes.slow")).await;
    gate.wait_reached(17).await;
    assert_eq!(calls.requests().len(), 17);
}

#[tokio::test]
async fn an_id_in_use_is_refused() {
    let calls = FakeCalls::new();
    calls.answer("notes.slow", FunctionScope::Read, ok(json!(1), None));
    let gate = calls.gate("notes.slow");
    let server = serve(&calls).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(call("c1", "notes.slow")).await;
    gate.wait_reached(1).await;
    client.send(call("c1", "notes.slow")).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(refusal(&client.next().await, "c1"), "id_in_use");
    assert_eq!(client.next().await["t"], "pong");
    assert_eq!(calls.requests().len(), 1, "the second call did not run");

    // The twin: after its answer the id passes again.
    gate.release();
    passed(&client.next().await, "c1");
    client.send(call("c1", "notes.slow")).await;
    gate.wait_reached(2).await;
    gate.release();
    passed(&client.next().await, "c1");
}

#[tokio::test]
async fn an_unknown_name_is_refused() {
    let calls = FakeCalls::new();
    calls.answer("notes.add", FunctionScope::Write, ok(json!(1), None));
    let server = serve(&calls).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(call("c1", "nope.none")).await;
    assert_eq!(refusal(&client.next().await, "c1"), "unknown_function");
    assert!(calls.requests().is_empty(), "an unknown name reaches no request");
    client.send(call("c2", "notes.add")).await;
    passed(&client.next().await, "c2");
    assert_eq!(calls.requests().len(), 1);
}

#[tokio::test]
async fn a_read_token_cannot_call_a_write_function() {
    let calls = FakeCalls::new();
    calls.answer("notes.add", FunctionScope::Write, ok(json!(1), None));
    calls.answer("notes.list", FunctionScope::Read, ok(json!([]), None));
    let server = serve(&calls).await;
    let token = TestAuthenticator::read_only_api_token(&test_id("alice"), "t1");
    let (mut client, _ready) = Client::connect_with_token(server.port, &token).await;
    client.send(call("c1", "notes.add")).await;
    assert_eq!(refusal(&client.next().await, "c1"), "insufficient_scope");
    assert!(calls.requests().is_empty(), "a refused write function reaches no request");
    client.send(call("c2", "notes.list")).await;
    passed(&client.next().await, "c2");
    assert_eq!(calls.requests().len(), 1);
}

/// Fix H: an answer that carries data needs `read`, so a token with only `write` cannot call a `read` function or a
/// `write` function, and no request reaches the call service. The twin: a session calls both.
#[tokio::test]
async fn a_write_token_cannot_call_any_function() {
    let calls = FakeCalls::new();
    calls.answer("notes.add", FunctionScope::Write, ok(json!(1), None));
    calls.answer("notes.list", FunctionScope::Read, ok(json!([]), None));
    let server = serve(&calls).await;
    let token = TestAuthenticator::write_only_api_token(&test_id("alice"), "t1");
    let (mut client, _ready) = Client::connect_with_token(server.port, &token).await;
    client.send(call("c1", "notes.list")).await;
    assert_eq!(refusal(&client.next().await, "c1"), "insufficient_scope");
    client.send(call("c2", "notes.add")).await;
    assert_eq!(refusal(&client.next().await, "c2"), "insufficient_scope");
    assert!(calls.requests().is_empty(), "a refused call reaches no request");

    let mut session = Client::connect(server.port, &test_id("alice")).await;
    session.send(call("s1", "notes.list")).await;
    passed(&session.next().await, "s1");
    session.send(call("s2", "notes.add")).await;
    passed(&session.next().await, "s2");
    assert_eq!(calls.requests().len(), 2);
}

/// Fix H: a token with no `read` is refused before the name is looked up, so it cannot probe which functions exist: an
/// unknown name gets `insufficient_scope` too, not `unknown_function`. A token with no scope and a token with `admin`
/// only are refused the same way. The twin: a `read` token gets `unknown_function` for the unknown name.
#[tokio::test]
async fn a_token_with_no_read_cannot_probe_or_call_a_function() {
    let calls = FakeCalls::new();
    calls.answer("notes.list", FunctionScope::Read, ok(json!([]), None));
    let server = serve(&calls).await;
    let alice = test_id("alice");
    for token in [
        TestAuthenticator::write_only_api_token(&alice, "w1"),
        TestAuthenticator::no_scope_api_token(&alice, "n1"),
        TestAuthenticator::admin_only_api_token(&alice, "a1"),
    ] {
        let (mut client, _ready) = Client::connect_with_token(server.port, &token).await;
        client.send(call("c1", "nope.none")).await;
        assert_eq!(refusal(&client.next().await, "c1"), "insufficient_scope", "{token}");
        client.send(call("c2", "notes.list")).await;
        assert_eq!(refusal(&client.next().await, "c2"), "insufficient_scope", "{token}");
    }
    assert!(calls.requests().is_empty(), "a refused call reaches no request");
    let reader = TestAuthenticator::read_only_api_token(&alice, "r1");
    let (mut client, _ready) = Client::connect_with_token(server.port, &reader).await;
    client.send(call("c1", "nope.none")).await;
    assert_eq!(refusal(&client.next().await, "c1"), "unknown_function");
}

#[tokio::test]
async fn an_answer_too_large_keeps_its_seq() {
    let calls = FakeCalls::new();
    calls.answer("notes.big", FunctionScope::Write, ok(json!("x".repeat(1 << 20)), Some(9)));
    calls.answer("notes.small", FunctionScope::Write, ok(json!("x"), Some(9)));
    let server = serve(&calls).await;
    for n in 0..9 {
        server
            .write_full(json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id(&format!("n{n}")), "title": "t"}}]))
            .unwrap();
    }
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(call("c1", "notes.big")).await;
    let answer = client.next().await;
    assert_eq!(refusal(&answer, "c1"), "result_too_large");
    assert_eq!(answer["error"]["seq"], 9, "{answer}");
    client.send(call("c2", "notes.small")).await;
    passed(&client.next().await, "c2");
}

#[tokio::test]
async fn calls_answer_in_the_order_they_end() {
    let calls = FakeCalls::new();
    calls.answer("a", FunctionScope::Read, ok(json!("a"), None));
    calls.answer("b", FunctionScope::Read, ok(json!("b"), None));
    let gate = calls.gate("a");
    let server = serve(&calls).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(call("ca", "a")).await;
    gate.wait_reached(1).await;
    client.send(call("cb", "b")).await;
    let answer = client.next().await;
    passed(&answer, "cb");
    assert_eq!(answer["value"], "b");
    gate.release();
    let answer = client.next().await;
    passed(&answer, "ca");
    assert_eq!(answer["value"], "a");
}

#[tokio::test]
async fn a_call_before_hello_and_a_bad_id() {
    let calls = FakeCalls::new();
    calls.answer("notes.add", FunctionScope::Write, ok(json!(1), None));
    let server = serve(&calls).await;
    let mut raw = Client::connect_raw(server.port).await;
    raw.send(call("c1", "notes.add")).await;
    let answer = raw.next().await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str(), answer["id"].as_str()), (Some("error"), Some("not_ready"), Some("c1")));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(call(&"x".repeat(129), "notes.add")).await;
    assert_eq!(client.next().await["code"], "invalid_message");
    client.send(call("a\nb", "notes.add")).await;
    assert_eq!(client.next().await["code"], "invalid_message");
    assert!(calls.requests().is_empty(), "no refused call reaches a request");
    client.send(call("c2", "notes.add")).await;
    passed(&client.next().await, "c2");
}

/// The actor check of an impersonation connection runs before a `call` as before a `write`: an actor that may no longer
/// act gets a refusal, the call does not run, and the connection closes with 4003. The twin has a marked session whose
/// actor is still valid.
#[tokio::test]
async fn an_impersonation_call_whose_actor_ended_is_refused() {
    let calls = FakeCalls::new();
    calls.answer("notes.add", FunctionScope::Write, ok(json!(1), None));
    let server = serve(&calls).await;
    let alice = test_id("alice");
    let (good, gone) = (
        TestAuthenticator::token_with(&alice, SessionKind::Impersonation, false, "good"),
        TestAuthenticator::token_with(&alice, SessionKind::Impersonation, false, "gone"),
    );
    server.authenticator.mark_session(&good);
    server.authenticator.mark_session(&gone);
    let (mut twin, _) = Client::connect_with_token(server.port, &good).await;
    let (mut client, _) = Client::connect_with_token(server.port, &gone).await;
    server.authenticator.end_actor(&gone);

    client.send(call("c1", "notes.add")).await;
    let answer = client.next().await;
    assert_eq!(refusal(&answer, "c1"), "session_ended");
    assert_eq!(client.next_or_close().await.err(), Some(Some(4003)), "the connection closes");
    assert!(calls.requests().is_empty(), "a refused call does not run");

    twin.send(call("c2", "notes.add")).await;
    passed(&twin.next().await, "c2");
    assert_eq!(calls.requests().len(), 1);
}

/// A session that ends while a call runs, with no revoke message to the hub: the call service marks the answer
/// (`session_ended`: its recheck failed), and the hub closes the connection with 4003 after the answer (spec 8.2 step 6).
/// The mark decides, not the answer: a marked answer with a value (a function that caught the refusal) and a marked answer
/// too large for a frame close too. The twins: another failure of a function, and the code `session_ended` with no mark
/// (a function threw it itself), do not close the connection.
#[tokio::test]
async fn a_call_whose_caller_is_gone_closes_the_connection() {
    let calls = FakeCalls::new();
    let marked = |outcome| CallAnswer { session_ended: true, ..CallAnswer::of(outcome, None) };
    calls.answer("notes.gone", FunctionScope::Write, marked(Err(ErrorBody::new("session_ended", "the session has ended".into()))));
    calls.answer("notes.swallowed", FunctionScope::Write, marked(Ok(json!("a value"))));
    calls.answer("notes.large", FunctionScope::Write, marked(Ok(json!("x".repeat(2 * 1024 * 1024)))));
    calls.answer("notes.fail", FunctionScope::Write, CallAnswer::of(Err(ErrorBody::new("rejected", "no".into())), None));
    let thrown = CallAnswer::of(Err(ErrorBody::new("session_ended", "thrown by the function".into())), None);
    calls.answer("notes.thrown", FunctionScope::Write, thrown);
    let server = serve(&calls).await;
    let mut twin = Client::connect(server.port, &test_id("alice")).await;
    twin.send(call("c1", "notes.fail")).await;
    assert_eq!(refusal(&twin.next().await, "c1"), "rejected");
    twin.send(call("c2", "notes.thrown")).await;
    assert_eq!(refusal(&twin.next().await, "c2"), "session_ended");
    twin.send(call("c3", "notes.fail")).await;
    assert_eq!(refusal(&twin.next().await, "c3"), "rejected", "the connection stays open after a failed call");

    for (name, answered) in [("notes.gone", "session_ended"), ("notes.swallowed", "ok"), ("notes.large", "result_too_large")] {
        let mut client = Client::connect(server.port, &test_id("alice")).await;
        client.send(call("c1", name)).await;
        let answer = client.next().await;
        if answered == "ok" {
            passed(&answer, "c1");
        } else {
            assert_eq!(refusal(&answer, "c1"), answered, "{name}");
        }
        // A ping that gets a pong shows an open connection: the assertion fails at once, with no wait for a close.
        assert_eq!(client.close_before_pong().await, Some(4003), "{name}: the connection closes");
    }
}

const ONE_NOTE: &str = "n0";

fn insert_note(name: &str) -> Value {
    json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id(name), "title": name}}])
}

/// A write of one `notes` row with full authority, as the action of a function: the answer carries its commit sequence.
fn writes(server: &TestServer, name: &str) -> impl Fn() -> CallAnswer + Send + Sync + 'static {
    let write = server.full_writer(insert_note(name));
    move || ok(json!(null), Some(write()))
}

async fn subscribe(client: &mut Client, id: &str) {
    client.send(json!({"t": "sub", "id": id, "collection": "notes/notes", "where": null})).await;
    loop {
        let frame = client.next().await;
        if frame["id"] == id || frame["sub"] == id {
            return;
        }
        assert!(frame["t"] == "change" || frame["t"] == "commit", "{frame}");
    }
}

/// The frame kinds and the `seq` of the next frames, in order.
async fn next_kinds(client: &mut Client, count: usize) -> Vec<(String, Option<u64>)> {
    let mut kinds = Vec::new();
    for _ in 0..count {
        let frame = client.next().await;
        kinds.push((frame["t"].as_str().unwrap_or_default().to_string(), frame["seq"].as_u64()));
    }
    kinds
}

fn kind(name: &str, seq: u64) -> (String, Option<u64>) {
    (name.to_string(), Some(seq))
}

/// A function whose future records the commit of its field and then panics.
struct PanicsAfterCommit(u64);

impl Calls for PanicsAfterCommit {
    fn function(&self, _name: &str) -> Option<FunctionScope> {
        Some(FunctionScope::Write)
    }

    fn call(&self, request: CallRequest) -> CallFuture {
        let seq = self.0;
        Box::pin(async move {
            request.commits.record(seq);
            std::panic::resume_unwind(Box::new("a call that panics"))
        })
    }
}

/// A call whose future panicked after a commit answers `server_error` with the `seq` of that commit.
#[tokio::test]
async fn a_panicked_call_keeps_the_seq_of_its_commit() {
    // The server writes first, so that the function has a committed `seq` to record.
    let server = serve(&FakeCalls::new()).await;
    let committed = server.write_full(insert_note(ONE_NOTE)).unwrap();
    server.hub.attach_calls(Arc::new(PanicsAfterCommit(committed)));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(call("c1", "notes.add")).await;
    let answer = client.next().await;
    assert_eq!(refusal(&answer, "c1"), "server_error", "{answer}");
    assert_eq!(answer["error"]["seq"].as_u64(), Some(committed), "{answer}");
}

/// H1: the commit frame of the write of a call goes before the answer of the call, which names the same `seq`.
#[tokio::test]
async fn the_answer_follows_the_commit_frame() {
    let calls = FakeCalls::new();
    let server = serve(&calls).await;
    calls.act("notes.add", FunctionScope::Write, writes(&server, "n1"));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    subscribe(&mut client, "s1").await;
    client.send(call("c1", "notes.add")).await;
    let change = client.next().await;
    assert_eq!(change["t"], "change", "{change}");
    let commit = client.next().await;
    assert_eq!(commit["t"], "commit", "{commit}");
    assert!(commit["seq"].as_u64().is_some(), "{commit}");
    let answer = client.next().await;
    passed(&answer, "c1");
    assert_eq!(answer["seq"], commit["seq"], "the answer names the commit that went before it: {answer}");
}

/// H2: a call with no write does not wait for the held answer of another call.
#[tokio::test]
async fn a_call_with_no_write_does_not_wait() {
    let calls = FakeCalls::new();
    let server = serve(&calls).await;
    calls.act("notes.add", FunctionScope::Write, writes(&server, "n1"));
    calls.answer("notes.list", FunctionScope::Read, ok(json!([]), None));
    let gate = calls.gate("notes.add");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    subscribe(&mut client, "s1").await;
    client.send(call("c1", "notes.add")).await;
    gate.wait_reached(1).await;
    client.send(call("c2", "notes.list")).await;
    passed(&client.next().await, "c2");
    // The twin: after the gate the write commits, and its answer follows its commit frame.
    gate.release();
    let kinds = next_kinds(&mut client, 3).await;
    assert_eq!(kinds[0].0, "change");
    assert_eq!(kinds[1].0, "commit");
    assert_eq!((kinds[2].0.as_str(), kinds[2].1), ("callResult", kinds[1].1));
}

/// H3 (B1): alice has no subscription, so the commit has no `change` frame, but `last_commit` still passes the `seq` of
/// the answer. The answer has a `seq` above `last_commit`, so it waits for the commit, which the test makes after
/// the answer ended. The call with no `seq` that follows ends after the first call, so its answer shows that the first
/// answer is held, not lost: the `callResult` comes after the `commit`.
#[tokio::test]
async fn a_held_answer_goes_after_a_commit_of_no_subscription() {
    let calls = FakeCalls::new();
    let server = serve(&calls).await;
    let first = server.write_full(insert_note(ONE_NOTE)).unwrap();
    let next = first + 1;
    calls.answer("notes.later", FunctionScope::Write, ok(json!("later"), Some(next)));
    calls.answer("notes.list", FunctionScope::Read, ok(json!([]), None));
    let gate = calls.gate("notes.later");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(call("c1", "notes.later")).await;
    gate.wait_reached(1).await;
    gate.release();
    client.send(call("c2", "notes.list")).await;
    passed(&client.next().await, "c2");

    assert_eq!(server.write_full(insert_note("n1")).unwrap(), next);
    assert_eq!(next_kinds(&mut client, 2).await, vec![kind("commit", next), kind("callResult", next)]);
}

/// H4: an answer whose `seq` the connection has seen already goes at once, also when it is the last commit.
#[tokio::test]
async fn the_answer_of_an_already_seen_seq_goes_at_once() {
    let calls = FakeCalls::new();
    let server = serve(&calls).await;
    let first = server.write_full(insert_note(ONE_NOTE)).unwrap();
    let last = server.write_full(insert_note("n1")).unwrap();
    calls.answer("notes.below", FunctionScope::Write, ok(json!("below"), Some(first)));
    calls.answer("notes.equal", FunctionScope::Write, ok(json!("equal"), Some(last)));
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(call("c1", "notes.below")).await;
    passed(&client.next().await, "c1");
    client.send(call("c2", "notes.equal")).await;
    passed(&client.next().await, "c2");
    // The next commit comes after the answers, and nothing was held for it.
    let written = server.write_full(insert_note("n2")).unwrap();
    assert_eq!(next_kinds(&mut client, 1).await, vec![kind("commit", written)]);
}

/// H5: a held answer counts as in flight: its id stays in use and its place stays taken until the answer goes out.
#[tokio::test]
async fn a_held_call_counts_in_flight() {
    let calls = FakeCalls::new();
    let server = serve(&calls).await;
    let first = server.write_full(insert_note(ONE_NOTE)).unwrap();
    let next = first + 1;
    calls.answer("notes.later", FunctionScope::Write, ok(json!("later"), Some(next)));
    calls.answer("notes.list", FunctionScope::Read, ok(json!([]), None));
    let gate = calls.gate("notes.later");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for n in 0..15 {
        client.send(call(&format!("h{n}"), "notes.later")).await;
    }
    gate.wait_reached(15).await;
    gate.open();
    // The call with no `seq` ends after the 15 calls that the gate let pass, so their answers are held by now.
    client.send(call("c1", "notes.list")).await;
    passed(&client.next().await, "c1");
    client.send(call("h0", "notes.later")).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(refusal(&client.next().await, "h0"), "id_in_use");
    assert_eq!(client.next().await["t"], "pong");
    // The bound: 15 held calls and one more fill the 16 places.
    client.send(call("h15", "notes.later")).await;
    client.send(call("c2", "notes.list")).await;
    assert_eq!(refusal(&client.next().await, "c2"), "too_many_calls");

    // The twin: the commit frees the places, and the 16 answers follow it.
    assert_eq!(server.write_full(insert_note("n1")).unwrap(), next);
    let kinds = next_kinds(&mut client, 17).await;
    assert_eq!(kinds[0], kind("commit", next));
    assert!(kinds[1..].iter().all(|answer| *answer == kind("callResult", next)), "{kinds:?}");
    client.send(call("c3", "notes.list")).await;
    passed(&client.next().await, "c3");
}

/// H6 (busy path): while a `sub` waits for its query permit the connection is busy, so the commit of the call's write goes
/// to the queue of the connection and its frame is not sent yet. The answer of the call is ready by then and must wait
/// for that commit frame. The call is sent before the `sub` (a call frame that comes while busy waits in the frame queue).
/// The test frees the sub permit only after two events: the write of the call is done (its commit is in the feed), and
/// the connection decided the answer (`Hub::wait_calls_decided`), so the answer is decided while the `sub` is pending.
/// A ping and its pong show only that the `sub` is read. No sleep and no deadline but `HANG_GUARD`.
#[tokio::test]
async fn a_held_answer_waits_for_a_commit_that_the_busy_connection_queued() {
    let calls = FakeCalls::new();
    let server = serve(&calls).await;
    let write = writes(&server, "n1");
    let written = Arc::new(tokio::sync::Notify::new());
    let signal = written.clone();
    calls.act("notes.add", FunctionScope::Write, move || {
        let answer = write();
        signal.notify_one();
        answer
    });
    let gate = calls.gate("notes.add");
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(call("c1", "notes.add")).await;
    gate.wait_reached(1).await;

    let permits = server.hub.hold_sub_permits().await;
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await["t"], "pong", "the sub is read: the connection waits for its permit");

    // The write is done and its commit is in the feed while the permits are held, so the connection is busy for it.
    gate.release();
    let waited = tokio::time::timeout(HANG_GUARD, written.notified()).await;
    assert!(waited.is_ok(), "the call did not write");
    let decided = tokio::time::timeout(HANG_GUARD, server.hub.wait_calls_decided(1)).await;
    assert!(decided.is_ok(), "the connection did not decide the answer");
    drop(permits);

    let mut frames = Vec::new();
    loop {
        let frame = client.next().await;
        let done = frame["t"] == "callResult";
        frames.push(frame);
        if done {
            break;
        }
    }
    let answer = frames.pop().unwrap_or_default();
    passed(&answer, "c1");
    let committed = frames.iter().any(|frame| frame["t"] == "commit" && frame["seq"] == answer["seq"]);
    assert!(committed, "the commit frame of seq {} went before the answer: {frames:?}", answer["seq"]);
}
