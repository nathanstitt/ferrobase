//! The call service of the hub and the bound of calls in flight (protocol 8, spec 8.2), with a `FakeCalls` for the
//! server code. Each refusal has a twin that passes. No test waits on time: a test waits on a frame or on a gate.
use std::sync::Arc;

use ferrobase_sync::{
    auth::SessionKind,
    calls::{CallAnswer, FunctionScope},
    protocol::ErrorBody,
    test_support::{Client, FakeCalls, TestAuthenticator, TestServer, start_with_calls, test_id},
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
    CallAnswer { outcome: Ok(value), seq }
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
    let failed = CallAnswer { outcome: Err(ErrorBody::new("rejected", "no".into())), seq: Some(8) };
    calls.answer("notes.fail", FunctionScope::Write, failed);
    let server = serve(&calls).await;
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
    assert_eq!(refusal(&client.next().await, "c1"), "not_allowed");
    assert!(calls.requests().is_empty(), "a refused write function reaches no request");
    client.send(call("c2", "notes.list")).await;
    passed(&client.next().await, "c2");
    assert_eq!(calls.requests().len(), 1);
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
