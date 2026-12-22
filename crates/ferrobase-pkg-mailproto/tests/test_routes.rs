//! The test routes of the package (plan mail-2, Task 13; security T13): they answer only a loopback peer.
//!
//! Each test starts a `MailHarness` with the user `bob` (the owner of his personal mailbox) and sends requests to the
//! router of the package with `oneshot` (no listener), with the peer address that the core gives a request.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD`, on a failure path only. Each
//! "refused" case has a twin that passes.
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use ferrobase_data::{Row, Value, test_id};
use ferrobase_pkg_mailproto::MailInstance;
use ferrobase_pkg_mailproto::http::routes;
use ferrobase_pkg_mailproto::test_support::MailHarness;
use ferrobase_sync::test_support::HANG_GUARD;
use tower::ServiceExt as _;

const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const MESSAGES: &str = "mailproto/messages";

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

struct Fx {
    h: MailHarness,
    inst: Arc<MailInstance>,
    router: Router,
    bob: String,
    bob_box: String,
}

async fn fixture() -> Fx {
    let h = MailHarness::start(&[]).await;
    let (bob, _) = h.signed_user("member").await;
    let inst = MailInstance::of_context(h.cx()).expect("an instance");
    let fx = Fx { router: routes(Arc::clone(&inst)), inst, bob_box: test_id("box-bob"), bob, h };
    let system = fx.h.system();
    let mailbox = row(&[("id", text(&fx.bob_box)), ("kind", text("personal")), ("name", text("bob")), ("owner", text(&fx.bob))]);
    system.insert(MAILBOXES, mailbox).expect("the mailbox");
    let member =
        row(&[("id", text(&test_id("own-bob"))), ("mailbox", text(&fx.bob_box)), ("user", text(&fx.bob)), ("role", text("owner"))]);
    system.insert(MEMBERS, member).expect("the member row");
    fx
}

impl Fx {
    /// The status and the JSON body of `method path` with `body`, from `peer` (`None`: no peer address).
    async fn call(&self, method: &str, path: &str, body: Vec<u8>, peer: Option<&str>) -> (StatusCode, serde_json::Value) {
        let mut request = Request::builder().method(method).uri(path).body(Body::from(body)).expect("a request");
        if let Some(peer) = peer {
            let peer: SocketAddr = peer.parse().expect("a socket address");
            request.extensions_mut().insert(ConnectInfo(peer));
        }
        let answer = tokio::time::timeout(HANG_GUARD, self.router.clone().oneshot(request))
            .await
            .expect("the answer comes within HANG_GUARD")
            .expect("an answer");
        let status = answer.status();
        let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX).await.expect("the body");
        (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    /// The ids of the messages of the store.
    fn messages(&self) -> Vec<String> {
        let rows = self.h.system().find(MESSAGES, None, &[], None).expect("the read");
        rows.iter()
            .map(|row| match row.get("id") {
                Some(Value::Text(id)) => id.clone(),
                other => panic!("an id: {other:?}"),
            })
            .collect()
    }
}

/// T1: `POST /api/mailproto/_test/deliver/{user}` from a peer that is not loopback, or with no peer, is 404 and stores
/// nothing. The twin: from loopback (IPv4 and IPv6) it stores one copy in bob's personal mailbox and sends its id to the
/// extraction queue.
#[tokio::test]
async fn deliver_is_for_loopback_only() {
    let fx = fixture().await;
    let mut jobs = fx.inst.take_extract_jobs().expect("the receiver of the extraction queue");
    let path = format!("/api/mailproto/_test/deliver/{}", fx.bob);
    for peer in [Some("192.0.2.7:4000"), Some("[2001:db8::7]:4000"), None] {
        let (status, body) = fx.call("POST", &path, fixture_bytes("plain.eml"), peer).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{peer:?}: {body}");
        assert_eq!(body["error"]["code"], "not_found", "{peer:?}");
    }
    // A bad verdict from a peer that is not loopback gets the same 404: the query is read after the peer check.
    let bogus = "/api/mailproto/_test/deliver/x?verdict=bogus";
    let (status, body) = fx.call("POST", bogus, fixture_bytes("plain.eml"), Some("192.0.2.7:4000")).await;
    assert_eq!((status, &body["error"]["code"]), (StatusCode::NOT_FOUND, &serde_json::json!("not_found")), "{bogus}: {body}");
    assert_eq!(fx.messages(), Vec::<String>::new(), "a refused request stores nothing");
    assert!(jobs.try_recv().is_err(), "a refused request sends no id");

    let (status, body) = fx.call("POST", &path, fixture_bytes("plain.eml"), Some("127.0.0.1:4000")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["messages"][0].as_str().expect("an id").to_string();
    assert_eq!(body["messages"].as_array().map(Vec::len), Some(1), "{body}");
    assert_eq!(fx.messages(), std::slice::from_ref(&id));
    let stored = fx.h.system().get(MESSAGES, &id).expect("the read").expect("the row");
    assert_eq!(stored.get("mailbox"), Some(&text(&fx.bob_box)));
    assert_eq!(stored.get("direction"), Some(&text("in")));
    assert_eq!(jobs.try_recv().ok(), Some(id), "the id goes to the extraction queue");

    let (status, body) = fx.call("POST", &path, fixture_bytes("text-parts.eml"), Some("[::1]:4000")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(fx.messages().len(), 2);
}

/// T2: `GET /api/mailproto/_test/extracted/{count}` from a peer that is not loopback is 404. The twin: from loopback,
/// with a count that the job reached (0), it answers at once with the count.
#[tokio::test]
async fn extracted_is_for_loopback_only() {
    let fx = fixture().await;
    let (status, body) = fx.call("GET", "/api/mailproto/_test/extracted/0", Vec::new(), Some("192.0.2.7:4000")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = fx.call("GET", "/api/mailproto/_test/extracted/0", Vec::new(), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = fx.call("GET", "/api/mailproto/_test/extracted/0", Vec::new(), Some("127.0.0.1:4000")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, serde_json::json!({ "done": 0 }));
}

/// T3: the query `verdict=virus` stores the copy with that verdict; a value that is no verdict is 400 and stores
/// nothing. From a peer that is not loopback, a bad verdict and a path that does not decode are the same 404 as each
/// other request: the route reads its path and its query only after the peer check. The twin is the virus copy.
#[tokio::test]
async fn deliver_takes_a_verdict() {
    let fx = fixture().await;
    let path = format!("/api/mailproto/_test/deliver/{}", fx.bob);
    for (target, peer) in [
        (format!("{path}?verdict=nope"), "192.0.2.7:4000"),
        ("/api/mailproto/_test/deliver/%FF".to_string(), "192.0.2.7:4000"),
        ("/api/mailproto/_test/deliver/%FF".to_string(), "127.0.0.1:4000"),
    ] {
        let (status, body) = fx.call("POST", &target, fixture_bytes("plain.eml"), Some(peer)).await;
        assert_eq!((status, &body["error"]["code"]), (StatusCode::NOT_FOUND, &serde_json::json!("not_found")), "{target}: {body}");
    }
    let bad = format!("{path}?verdict=nope");
    let (status, body) = fx.call("POST", &bad, fixture_bytes("plain.eml"), Some("127.0.0.1:4000")).await;
    assert_eq!((status, &body["error"]["code"]), (StatusCode::BAD_REQUEST, &serde_json::json!("mail_bad_verdict")), "{body}");
    assert_eq!(fx.messages(), Vec::<String>::new(), "a refused request stores nothing");

    let virus = format!("{path}?verdict=virus");
    let (status, body) = fx.call("POST", &virus, fixture_bytes("plain.eml"), Some("127.0.0.1:4000")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["messages"][0].as_str().expect("an id").to_string();
    let stored = fx.h.system().get(MESSAGES, &id).expect("the read").expect("the row");
    assert_eq!(stored.get("verdict"), Some(&text("virus")));
}
