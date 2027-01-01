//! The permanent delete of a message and the empty of Trash and Junk (lane mail-gaps, G206; rulings 8, 9, 10 and 13).
//!
//! Each test starts a `MailHarness` with the signed users `bob` (the owner of his personal mailbox and of the shared
//! mailbox `box-shared`), `cat` (a `reader` of `box-shared`) and `dan` (no mailbox), and sends requests to the router of
//! the package with `oneshot` (no listener). The messages are stored with `store_copy`.
//!
//! Test rules: no sleep, no poll, no random input, no time bound. Each "refused" case has a twin that passes.
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode, header};
use bytes::Bytes;
use ferrobase_data::{Expr, Row, Scalar, Value, test_id};
use ferrobase_packages::package_data::PackageFiles;
use ferrobase_pkg_mailproto::folders::ensure_special;
use ferrobase_pkg_mailproto::http::{EMPTY_PAGE, routes};
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::model::{Direction, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::store::blob::{RawSource, put_raw};
use ferrobase_pkg_mailproto::store::deliver::{CopyMeta, CopyOutcome, CopyTarget, QuotaMode, StateTarget, Store, store_copy};
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, parse_message};
use ferrobase_pkg_mailproto::test_support::MailHarness;
use ferrobase_pkg_mailproto::{MailInstance, MailSettings};
use serde_json::json;
use tower::ServiceExt as _;

const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const MESSAGES: &str = "mailproto/messages";
const STATES: &str = "mailproto/states";

/// The most bytes of a raw blob in these tests.
const LIMIT: u64 = 26_214_400;

const T0: i64 = 1_800_000_000_000;

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn field_eq(name: &str, value: &str) -> Expr {
    Expr::Eq(Box::new(Expr::Field(name.to_string())), Box::new(Expr::Value(Scalar::Text(value.to_string()))))
}

fn int_of(row: &Row, name: &str) -> i64 {
    match row.get(name) {
        Some(Value::Int(value)) => *value,
        other => panic!("an integer {name}: {other:?}"),
    }
}

/// A raw message of number `n`: its own `Message-ID`, so no copy is a duplicate of another.
fn raw_of(n: usize) -> Vec<u8> {
    format!("Message-ID: <m{n}@example.test>\r\nFrom: ann@example.test\r\nTo: bob@example.test\r\nSubject: note {n}\r\n\r\nbody {n}\r\n")
        .into_bytes()
}

struct Fx {
    h: MailHarness,
    router: Router,
    settings: MailSettings,
    files: PackageFiles,
    ids: ClockIds,
    bob: String,
    bob_bearer: String,
    cat: String,
    cat_bearer: String,
    dan_bearer: String,
    bob_box: String,
    shared_box: String,
}

async fn fixture() -> Fx {
    let h = MailHarness::start(&[]).await;
    h.clock().set(T0);
    let (bob, bob_bearer) = h.signed_user("member").await;
    let (cat, cat_bearer) = h.signed_user("member").await;
    let (_dan, dan_bearer) = h.signed_user("member").await;
    let inst: Arc<MailInstance> = MailInstance::of_context(h.cx()).expect("an instance");
    let fx = Fx {
        router: routes(inst),
        settings: MailSettings::from_context(h.cx()).expect("the settings"),
        files: h.cx().files().expect("the files service"),
        ids: ClockIds::new(h.cx().clock()),
        bob_box: test_id("box-bob"),
        shared_box: test_id("box-shared"),
        bob,
        bob_bearer,
        cat,
        cat_bearer,
        dan_bearer,
        h,
    };
    let system = fx.h.system();
    let insert = |collection: &str, fields: &[(&str, Value)]| {
        system.insert(collection, row(fields)).unwrap_or_else(|error| panic!("the fixture row of {collection}: {error}"));
    };
    insert(MAILBOXES, &[("id", text(&fx.bob_box)), ("kind", text("personal")), ("name", text("bob")), ("owner", text(&fx.bob))]);
    insert(MEMBERS, &[("id", text(&test_id("own-bob"))), ("mailbox", text(&fx.bob_box)), ("user", text(&fx.bob)), ("role", text("owner"))]);
    insert(
        MAILBOXES,
        &[("id", text(&fx.shared_box)), ("kind", text("shared")), ("name", text("shared")), ("display_name", text("Shared"))],
    );
    insert(
        MEMBERS,
        &[("id", text(&test_id("sh-bob"))), ("mailbox", text(&fx.shared_box)), ("user", text(&fx.bob)), ("role", text("owner"))],
    );
    insert(
        MEMBERS,
        &[("id", text(&test_id("sh-cat"))), ("mailbox", text(&fx.shared_box)), ("user", text(&fx.cat)), ("role", text("reader"))],
    );
    fx
}

impl Fx {
    fn limits(&self) -> ParseLimits {
        ParseLimits {
            max_parts: usize::try_from(self.settings.max_indexed_parts).expect("a small count"),
            max_text_bytes: usize::try_from(self.settings.max_indexed_text_bytes).expect("a small count"),
            max_message_bytes: self.settings.max_message_bytes,
        }
    }

    /// Stores the message number `n` in `folder` of `mailbox`, received at `T0 + n`; gives the message id.
    async fn store(&self, mailbox: &str, folder: SpecialFolder, n: usize) -> String {
        let raw = raw_of(n);
        let blob = put_raw(&self.files, None, RawSource::Bytes(Bytes::copy_from_slice(&raw)), LIMIT).await.expect("the blob");
        let system = self.h.system();
        let store = Store { data: &system, files: &self.files, settings: &self.settings, ids: &self.ids };
        let target =
            CopyTarget { mailbox: mailbox.to_string(), delivered_to: None, state: StateTarget { folder, seen: false, flagged: false } };
        let meta = CopyMeta {
            id: test_id(&format!("msg-{n}")),
            direction: Direction::In,
            verdict: Verdict::Accept,
            score: 0.0,
            reasons: Vec::new(),
            auth: None,
            envelope_from: Some("ann@example.test".into()),
            sent_by: None,
            received_at: T0 + i64::try_from(n).expect("a small number"),
            quota: QuotaMode::Grace,
        };
        match store_copy(store, &blob, &parse_message(&raw, &self.limits()), &target, &meta, &[]).expect("the copy") {
            CopyOutcome::Stored { message, .. } => message,
            other => panic!("a stored copy: {other:?}"),
        }
    }

    /// The one state row of `message`.
    fn state_of(&self, message: &str) -> Option<Row> {
        let rows = self.h.system().find(STATES, Some(&field_eq("message", message)), &[], None).expect("the states");
        assert!(rows.len() <= 1, "at most one state row: {rows:?}");
        rows.into_iter().next()
    }

    fn state_id(&self, message: &str) -> String {
        let state = self.state_of(message).expect("the state row");
        let Some(Value::Text(id)) = state.get("id") else { panic!("a state id: {state:?}") };
        id.clone()
    }

    /// Moves `message` into `folder` of `mailbox`, as the server does.
    fn move_to(&self, mailbox: &str, message: &str, folder: SpecialFolder) {
        let system = self.h.system();
        let specials = ensure_special(&system, &self.ids, mailbox).expect("the special folders");
        let target = match folder {
            SpecialFolder::Trash => specials.trash,
            SpecialFolder::Junk => specials.junk,
            other => panic!("a move into {other:?}"),
        };
        system.update(STATES, &self.state_id(message), row(&[("folder", text(&target))]), None).expect("the move");
    }

    fn message(&self, id: &str) -> Option<Row> {
        self.h.system().get(MESSAGES, id).expect("the read")
    }

    fn size(&self, id: &str) -> i64 {
        int_of(&self.message(id).expect("the message row"), "size")
    }

    /// `(used_bytes, message_count)` of `mailbox`.
    fn counters(&self, mailbox: &str) -> (i64, i64) {
        let row = self.h.system().get(MAILBOXES, mailbox).expect("the read").expect("the mailbox");
        (int_of(&row, "used_bytes"), int_of(&row, "message_count"))
    }

    async fn send(&self, method: Method, path: &str, bearer: Option<&str>, body: Option<serde_json::Value>) -> Response<Body> {
        let mut request = Request::builder().method(method).uri(path);
        if let Some(bearer) = bearer {
            request = request.header(header::AUTHORIZATION, bearer);
        }
        let body = match body {
            Some(value) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        self.router.clone().oneshot(request.body(body).expect("a request")).await.expect("an answer")
    }

    async fn delete(&self, message: &str, bearer: Option<&str>) -> (StatusCode, serde_json::Value) {
        answer_of(self.send(Method::DELETE, &format!("/api/mailproto/messages/{message}"), bearer, None).await).await
    }

    async fn empty(&self, mailbox: &str, bearer: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        answer_of(self.send(Method::POST, &format!("/api/mailproto/mailboxes/{mailbox}/empty"), Some(bearer), Some(body)).await).await
    }
}

async fn answer_of(answer: Response<Body>) -> (StatusCode, serde_json::Value) {
    let status = answer.status();
    let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX).await.expect("the body");
    let body = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(json!({"text": String::from_utf8_lossy(&bytes)}))
    };
    (status, body)
}

fn code_of(body: &serde_json::Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("")
}

/// Bob deletes a message of his mailbox: 200 with its size; the message and its state are gone, the counters of the
/// mailbox went down, and the raw read is 404.
#[tokio::test]
async fn a_writer_deletes_a_message_for_good() {
    let fx = fixture().await;
    let kept = fx.store(&fx.bob_box, SpecialFolder::Inbox, 1).await;
    let message = fx.store(&fx.bob_box, SpecialFolder::Inbox, 2).await;
    let size = fx.size(&message);
    let (used, count) = fx.counters(&fx.bob_box);

    let (status, body) = fx.delete(&message, Some(&fx.bob_bearer)).await;
    assert_eq!((status, body), (StatusCode::OK, json!({"deleted": true, "freedBytes": size})));
    assert!(fx.message(&message).is_none(), "the message row is gone");
    assert!(fx.state_of(&message).is_none(), "the state row is gone");
    assert_eq!(fx.counters(&fx.bob_box), (used - size, count - 1));
    assert!(fx.message(&kept).is_some(), "the other message stays");

    let raw = fx.send(Method::GET, &format!("/api/mailproto/messages/{message}/raw"), Some(&fx.bob_bearer), None).await;
    assert_eq!(raw.status(), StatusCode::NOT_FOUND);
}

/// Cat, a reader, gets 403; dan, who cannot read the message, gets the same 404 as for no message; no bearer is 401. Each
/// row stays. The twin: bob, the owner, deletes it.
#[tokio::test]
async fn a_reader_and_a_stranger_delete_nothing() {
    let fx = fixture().await;
    let message = fx.store(&fx.shared_box, SpecialFolder::Inbox, 1).await;
    let before = fx.counters(&fx.shared_box);

    let (status, body) = fx.delete(&message, Some(&fx.cat_bearer)).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "forbidden"), "{body}");
    let stranger = fx.delete(&message, Some(&fx.dan_bearer)).await;
    let missing = fx.delete("nosuchmessage1", Some(&fx.dan_bearer)).await;
    assert_eq!(stranger.0, StatusCode::NOT_FOUND, "{}", stranger.1);
    assert_eq!(stranger, missing, "no access is the same answer as no row");
    // A manager reads a shared mailbox (G209), not its messages.
    let (_, manager_bearer) = fx.h.signed_user("admin").await;
    assert_eq!(fx.delete(&message, Some(&manager_bearer)).await, missing, "a manager who is no member");
    let (status, _) = fx.delete(&message, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(fx.message(&message).is_some() && fx.state_of(&message).is_some(), "each row stays");
    assert_eq!(fx.counters(&fx.shared_box), before);

    let (status, body) = fx.delete(&message, Some(&fx.bob_bearer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(fx.message(&message).is_none());
}

/// A caller of an impersonation session on bob gets 403 `mail_impersonation_refused` from both routes, and no row
/// changes (ruling 13). The twin: bob's own session deletes.
#[tokio::test]
async fn an_impersonation_caller_is_refused() {
    let fx = fixture().await;
    let message = fx.store(&fx.bob_box, SpecialFolder::Inbox, 1).await;
    let trashed = fx.store(&fx.bob_box, SpecialFolder::Trash, 2).await;
    let acting = fx.h.impersonation_bearer(&fx.bob).await;
    let before = fx.counters(&fx.bob_box);

    let (status, body) = fx.delete(&message, Some(&acting)).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "mail_impersonation_refused"), "{body}");
    let (status, body) = fx.empty(&fx.bob_box, &acting, json!({"folder": "trash"})).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "mail_impersonation_refused"), "{body}");
    assert!(fx.message(&message).is_some() && fx.message(&trashed).is_some(), "no row changed");
    assert_eq!(fx.counters(&fx.bob_box), before);

    let (status, body) = fx.delete(&message, Some(&fx.bob_bearer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Two of three messages are in Trash: the empty deletes those two only, and the quota keeps the size of the third.
#[tokio::test]
async fn empty_trash_deletes_only_the_trash() {
    let fx = fixture().await;
    let inbox = fx.store(&fx.bob_box, SpecialFolder::Inbox, 1).await;
    let first = fx.store(&fx.bob_box, SpecialFolder::Inbox, 2).await;
    let second = fx.store(&fx.bob_box, SpecialFolder::Inbox, 3).await;
    fx.move_to(&fx.bob_box, &first, SpecialFolder::Trash);
    fx.move_to(&fx.bob_box, &second, SpecialFolder::Trash);
    let freed = fx.size(&first) + fx.size(&second);

    let (status, body) = fx.empty(&fx.bob_box, &fx.bob_bearer, json!({"folder": "trash"})).await;
    assert_eq!((status, body), (StatusCode::OK, json!({"deleted": 2, "freedBytes": freed, "more": false})));
    assert!(fx.message(&first).is_none() && fx.message(&second).is_none(), "the trash is empty");
    assert!(fx.message(&inbox).is_some(), "the inbox message stays");
    assert_eq!(fx.counters(&fx.bob_box), (fx.size(&inbox), 1));
}

/// 101 messages in Junk: the first call deletes 100 (the oldest) and says `more`; the second deletes the last one.
#[tokio::test]
async fn empty_goes_in_pages() {
    let fx = fixture().await;
    let mut junk = Vec::new();
    for n in 0..=EMPTY_PAGE {
        junk.push(fx.store(&fx.bob_box, SpecialFolder::Junk, n).await);
    }

    let (status, body) = fx.empty(&fx.bob_box, &fx.bob_bearer, json!({"folder": "junk"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((&body["deleted"], &body["more"]), (&json!(EMPTY_PAGE), &json!(true)), "{body}");
    let left: Vec<&String> = junk.iter().filter(|id| fx.message(id).is_some()).collect();
    assert_eq!(left, vec![&junk[EMPTY_PAGE]], "the newest message stays after the first page");

    let last = fx.size(&junk[EMPTY_PAGE]);
    let (status, body) = fx.empty(&fx.bob_box, &fx.bob_bearer, json!({"folder": "junk"})).await;
    assert_eq!((status, body), (StatusCode::OK, json!({"deleted": 1, "freedBytes": last, "more": false})));
    assert_eq!(fx.counters(&fx.bob_box), (0, 0));
}

/// A folder other than Trash and Junk, and no folder, are 400 `mail_bad_folder`; cat (a reader) gets 403; dan gets 404
/// for the shared mailbox, the same as for no mailbox. Nothing is deleted. The twin: bob empties the shared trash.
#[tokio::test]
async fn empty_refuses_another_folder() {
    let fx = fixture().await;
    let inbox = fx.store(&fx.bob_box, SpecialFolder::Inbox, 1).await;
    let trashed = fx.store(&fx.shared_box, SpecialFolder::Trash, 2).await;

    for body in [json!({"folder": "inbox"}), json!({"folder": "drafts"}), json!({})] {
        let (status, answer) = fx.empty(&fx.bob_box, &fx.bob_bearer, body.clone()).await;
        assert_eq!((status, code_of(&answer)), (StatusCode::BAD_REQUEST, "mail_bad_folder"), "{body}: {answer}");
    }
    let (status, answer) = fx.empty(&fx.shared_box, &fx.cat_bearer, json!({"folder": "trash"})).await;
    assert_eq!((status, code_of(&answer)), (StatusCode::FORBIDDEN, "forbidden"), "{answer}");
    // A manager reads a shared mailbox (G209) but is no writer of it.
    let (_, manager_bearer) = fx.h.signed_user("admin").await;
    let (status, answer) = fx.empty(&fx.shared_box, &manager_bearer, json!({"folder": "trash"})).await;
    assert_eq!((status, code_of(&answer)), (StatusCode::FORBIDDEN, "forbidden"), "a manager who is no member: {answer}");
    let stranger = fx.empty(&fx.shared_box, &fx.dan_bearer, json!({"folder": "trash"})).await;
    let missing = fx.empty("nosuchmailbox1", &fx.dan_bearer, json!({"folder": "trash"})).await;
    assert_eq!(stranger.0, StatusCode::NOT_FOUND, "{}", stranger.1);
    assert_eq!(stranger, missing, "no access is the same answer as no row");
    assert!(fx.message(&inbox).is_some() && fx.message(&trashed).is_some(), "nothing is deleted");

    let (status, answer) = fx.empty(&fx.shared_box, &fx.bob_bearer, json!({"folder": "trash"})).await;
    assert_eq!((status, &answer["deleted"]), (StatusCode::OK, &json!(1)), "{answer}");
}

/// A client cannot delete a state row through sync, also with `deleted` true (the session kind is `user`). Server code
/// as bob (session kind `server`) is refused while `deleted` is false and passes after; cat, a reader, is refused.
#[tokio::test]
async fn a_client_cannot_delete_a_state_row() {
    let fx = fixture().await;
    let message = fx.store(&fx.bob_box, SpecialFolder::Inbox, 1).await;
    let shared = fx.store(&fx.shared_box, SpecialFolder::Inbox, 2).await;
    let (state, shared_state) = (fx.state_id(&message), fx.state_id(&shared));
    for id in [&state, &shared_state] {
        fx.h.system().update(STATES, id, row(&[("deleted", Value::Bool(true))]), None).expect("the flag");
    }

    let (mut client, ready) = fx.h.socket(&fx.bob_bearer).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let answer = client.write("w1", json!([{"op": "delete", "collection": STATES, "id": state}])).await;
    assert_ne!(answer["ok"], true, "a client sync delete is refused: {answer}");
    assert!(fx.state_of(&message).is_some(), "the row stays");

    fx.h.system().update(STATES, &state, row(&[("deleted", Value::Bool(false))]), None).expect("the flag off");
    let bob = fx.h.as_user(&fx.bob);
    assert!(bob.delete(STATES, &state, None).is_err(), "server code deletes no row with deleted false");
    assert!(fx.state_of(&message).is_some(), "the row stays");
    let cat = fx.h.as_user(&fx.cat);
    assert!(cat.delete(STATES, &shared_state, None).is_err(), "a reader deletes no row");
    assert!(fx.state_of(&shared).is_some(), "the shared row stays");

    fx.h.system().update(STATES, &state, row(&[("deleted", Value::Bool(true))]), None).expect("the flag on");
    bob.delete(STATES, &state, None).expect("server code of a writer deletes a row with deleted true");
    assert!(fx.state_of(&message).is_none(), "the row is gone");
}
