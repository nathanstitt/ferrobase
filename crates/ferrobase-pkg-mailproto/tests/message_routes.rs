//! The permanent delete of a message and the empty of Trash and Junk (lane mail-gaps, G206; rulings 8, 9, 10 and 13), and
//! the import of a raw message (G205; rulings 11 to 14).
//!
//! Each test starts a `MailHarness` with the signed users `bob` (the owner of his personal mailbox and of the shared
//! mailbox `box-shared`), `cat` (a `reader` of `box-shared`) and `dan` (no mailbox), and sends requests to the router of
//! the package with `oneshot` (no listener). The messages are stored with `store_copy` or with the import route.
//!
//! Test rules: no sleep, no poll, no random input, no time bound. Each "refused" case has a twin that passes.
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode, header};
use bytes::Bytes;
use ferrobase_data::{Expr, Row, Scalar, Value, test_id};
use ferrobase_packages::package_data::PackageFiles;
use ferrobase_pkg_mailproto::folders::{SpecialIds, ensure_special};
use ferrobase_pkg_mailproto::http::import::{IMPORT_BODY_GRACE, IMPORT_CONCURRENCY, ImportOptions, ImportRefusal, import_message};
use ferrobase_pkg_mailproto::http::{EMPTY_BODY_BYTES, EMPTY_PAGE, routes};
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
    inst: Arc<MailInstance>,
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
    fixture_with(&[]).await
}

async fn fixture_with(settings: &[(&str, &str)]) -> Fx {
    let h = MailHarness::start(settings).await;
    h.clock().set(T0);
    let (bob, bob_bearer) = h.signed_user("member").await;
    let (cat, cat_bearer) = h.signed_user("member").await;
    let (_dan, dan_bearer) = h.signed_user("member").await;
    let inst: Arc<MailInstance> = MailInstance::of_context(h.cx()).expect("an instance");
    let fx = Fx {
        router: routes(Arc::clone(&inst)),
        inst,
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

    /// The answer of an import of `raw` into `mailbox` with the query `query` (with no `?`) and the type `kind`.
    async fn import_as(&self, mailbox: &str, query: &str, bearer: Option<&str>, kind: &str, raw: &[u8]) -> Response<Body> {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/mailproto/mailboxes/{mailbox}/import?{query}"))
            .header(header::CONTENT_TYPE, kind);
        if let Some(bearer) = bearer {
            request = request.header(header::AUTHORIZATION, bearer);
        }
        let request = request.body(Body::from(raw.to_vec())).expect("a request");
        self.router.clone().oneshot(request).await.expect("an answer")
    }

    /// An import of `raw` into `mailbox` by bob, as `message/rfc822`.
    async fn import(&self, mailbox: &str, query: &str, raw: &[u8]) -> (StatusCode, serde_json::Value) {
        answer_of(self.import_as(mailbox, query, Some(&self.bob_bearer), "message/rfc822", raw).await).await
    }

    /// The id of the message of a 200 answer of an import.
    async fn imported(&self, mailbox: &str, query: &str, raw: &[u8]) -> String {
        let (status, body) = self.import(mailbox, query, raw).await;
        assert_eq!((status, &body["duplicate"]), (StatusCode::OK, &json!(false)), "{body}");
        body["message"].as_str().expect("a message id").to_string()
    }

    /// The raw bytes of `message`, read by bob.
    async fn raw(&self, message: &str) -> Vec<u8> {
        let answer = self.send(Method::GET, &format!("/api/mailproto/messages/{message}/raw"), Some(&self.bob_bearer), None).await;
        assert_eq!(answer.status(), StatusCode::OK);
        axum::body::to_bytes(answer.into_body(), usize::MAX).await.expect("the body").to_vec()
    }

    /// The count of the static query `sql`.
    fn private_rows(&self, sql: &'static str) -> i64 {
        let count = self.h.database().with_writer(|conn| conn.query_row(sql, [], |row| row.get::<_, i64>(0)));
        count.expect("the writer").expect("the count")
    }

    /// The messages of `mailbox`.
    fn messages_of(&self, mailbox: &str) -> Vec<Row> {
        self.h.system().find(MESSAGES, Some(&field_eq("mailbox", mailbox)), &[], None).expect("the messages")
    }

    fn specials(&self, mailbox: &str) -> SpecialIds {
        ensure_special(&self.h.system(), &self.ids, mailbox).expect("the special folders")
    }
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn text_of<'a>(row: &'a Row, name: &str) -> &'a str {
    match row.get(name) {
        Some(Value::Text(value)) => value,
        other => panic!("a text {name}: {other:?}"),
    }
}

fn bool_of(row: &Row, name: &str) -> bool {
    match row.get(name) {
        Some(Value::Bool(value)) => *value,
        other => panic!("a bool {name}: {other:?}"),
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

/// Three callers with an `owner` row of the shared mailbox still write nothing through either route: an API token with
/// the scope `read` only (403 `insufficient_scope`), a guest (a guest reads no mailbox: the same 404 as for no row) and
/// a user disabled after the sign-in (401). Each row stays. The twin: bob empties the trash.
#[tokio::test]
async fn a_read_only_token_a_guest_and_a_disabled_user_delete_nothing() {
    let fx = fixture().await;
    let message = fx.store(&fx.shared_box, SpecialFolder::Trash, 1).await;
    let before = fx.counters(&fx.shared_box);
    let (token_user, token) = fx.h.token_user("member", &["read"]).await;
    let (guest, guest_bearer) = fx.h.signed_user("guest").await;
    let (gone, gone_bearer) = fx.h.signed_user("member").await;
    for (id, user) in [("sh-token", &token_user), ("sh-guest", &guest), ("sh-gone", &gone)] {
        let member = row(&[("id", text(&test_id(id))), ("mailbox", text(&fx.shared_box)), ("user", text(user)), ("role", text("owner"))]);
        fx.h.system().insert(MEMBERS, member).expect("the owner row");
    }
    fx.h.disable_user(&gone).await;

    let refusals = [
        ("read-only token", &token, StatusCode::FORBIDDEN, "insufficient_scope"),
        ("guest", &guest_bearer, StatusCode::NOT_FOUND, "not_found"),
        ("disabled user", &gone_bearer, StatusCode::UNAUTHORIZED, "session_ended"),
    ];
    for (name, bearer, status, code) in refusals {
        let (got, body) = fx.delete(&message, Some(bearer)).await;
        assert_eq!((got, code_of(&body)), (status, code), "the delete of the {name}: {body}");
        let (got, body) = fx.empty(&fx.shared_box, bearer, json!({"folder": "trash"})).await;
        assert_eq!((got, code_of(&body)), (status, code), "the empty of the {name}: {body}");
    }
    assert!(fx.message(&message).is_some() && fx.state_of(&message).is_some(), "each row stays");
    assert_eq!(fx.counters(&fx.shared_box), before);

    let (status, body) = fx.empty(&fx.shared_box, &fx.bob_bearer, json!({"folder": "trash"})).await;
    assert_eq!((status, &body["deleted"]), (StatusCode::OK, &json!(1)), "{body}");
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

/// The empty route checks the caller before it reads the body: a request with no bearer and a body of 3 MiB gets 401
/// `unauthenticated` (not the 413 of a body read first). A writer's body over [`EMPTY_BODY_BYTES`] gets 400
/// `mail_bad_folder` and nothing is deleted. The twin: the same writer with a short body empties the trash.
#[tokio::test]
async fn the_empty_route_checks_the_caller_before_the_body() {
    let fx = fixture().await;
    let trashed = fx.store(&fx.bob_box, SpecialFolder::Trash, 1).await;
    let path = format!("/api/mailproto/mailboxes/{}/empty", fx.bob_box);

    let large = json!({"folder": "trash", "pad": "x".repeat(3 << 20)});
    let (status, body) = answer_of(fx.send(Method::POST, &path, None, Some(large)).await).await;
    assert_eq!((status, code_of(&body)), (StatusCode::UNAUTHORIZED, "unauthenticated"), "{body}");

    let long = json!({"folder": "trash", "pad": "x".repeat(EMPTY_BODY_BYTES)});
    let (status, body) = fx.empty(&fx.bob_box, &fx.bob_bearer, long).await;
    assert_eq!((status, code_of(&body)), (StatusCode::BAD_REQUEST, "mail_bad_folder"), "{body}");
    assert!(fx.message(&trashed).is_some(), "nothing is deleted");

    let (status, body) = fx.empty(&fx.bob_box, &fx.bob_bearer, json!({"folder": "trash"})).await;
    assert_eq!((status, &body["deleted"]), (StatusCode::OK, &json!(1)), "{body}");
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
    assert_eq!(answer["error"]["code"], "rule_denied", "the refusal of the delete rule: {answer}");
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

/// The number of `_mailproto_after_commit` rows.
const AFTER_COMMIT_ROWS: &str = "SELECT count(*) FROM _mailproto_after_commit";

/// The number of `_files` rows.
const FILE_ROWS: &str = "SELECT count(*) FROM _files";

const DELIVERIES: &str = "mailproto/deliveries";

/// Bob imports a fixture: 200 with a new id; the index row has the parse of the same bytes, as the delivery path stores
/// them; one state row in the inbox, not seen; the quota counts the size; the raw read gives the same bytes.
#[tokio::test]
async fn an_import_stores_the_message_as_delivery_does() {
    let fx = fixture().await;
    let raw = fixture_bytes("related.eml");
    let before = fx.counters(&fx.bob_box);

    let message = fx.imported(&fx.bob_box, "", &raw).await;
    let row = fx.message(&message).expect("the message row");
    let parsed = parse_message(&raw, &fx.limits());
    assert_eq!(text_of(&row, "subject"), parsed.subject);
    assert_eq!(text_of(&row, "from_address"), parsed.from_address);
    assert_eq!(row.get("parts"), Some(&Value::Json(serde_json::to_value(&parsed.parts).expect("the parts"))));
    assert_eq!((text_of(&row, "direction"), text_of(&row, "verdict")), ("in", "accept"));
    assert_eq!(row.get("auth"), Some(&Value::Null));
    let state = fx.state_of(&message).expect("the state row");
    assert_eq!(text_of(&state, "folder"), fx.specials(&fx.bob_box).inbox);
    assert!(!bool_of(&state, "seen") && !bool_of(&state, "flagged"));
    let size = fx.size(&message);
    assert_eq!(size, i64::try_from(raw.len()).expect("a small size"));
    assert_eq!(fx.counters(&fx.bob_box), (before.0 + size, before.1 + 1));
    assert_eq!(fx.raw(&message).await, raw);
}

/// Our own `Authentication-Results` header goes before the store; the twin: the header of another host stays.
#[tokio::test]
async fn an_import_strips_our_authentication_results() {
    let fx = fixture().await;
    let own = [format!("Authentication-Results: {}; dkim=pass\r\n", fx.settings.hostname).into_bytes(), raw_of(1)].concat();
    let other = [b"Authentication-Results: other.example; dkim=pass\r\n".to_vec(), raw_of(2)].concat();

    let message = fx.imported(&fx.bob_box, "", &own).await;
    assert_eq!(fx.raw(&message).await, raw_of(1), "our header is gone");
    let message = fx.imported(&fx.bob_box, "", &other).await;
    assert_eq!(fx.raw(&message).await, other, "the header of another host stays");
}

/// The same bytes again: 200 with `duplicate` and the same id; one row; the quota counts the size one time.
#[tokio::test]
async fn an_import_again_is_a_duplicate() {
    let fx = fixture().await;
    let raw = raw_of(1);
    let message = fx.imported(&fx.bob_box, "", &raw).await;
    let after = fx.counters(&fx.bob_box);

    let (status, body) = fx.import(&fx.bob_box, "", &raw).await;
    assert_eq!((status, body), (StatusCode::OK, json!({"message": message, "duplicate": true})));
    assert_eq!(fx.messages_of(&fx.bob_box).len(), 1);
    assert_eq!(fx.counters(&fx.bob_box), after);
}

/// A body of one byte above `maxMessageBytes`: 413 `mail_too_large`, no row and no file. The twin: the limit itself
/// passes.
#[tokio::test]
async fn an_import_above_the_limit_is_refused() {
    let fx = fixture_with(&[("maxMessageBytes", "8192")]).await;
    let sized = |n: usize, size: usize| {
        let mut raw = raw_of(n);
        raw.resize(size, b'x');
        raw
    };
    let files = fx.private_rows(FILE_ROWS);

    let (status, body) = fx.import(&fx.bob_box, "", &sized(1, 8193)).await;
    assert_eq!((status, code_of(&body)), (StatusCode::PAYLOAD_TOO_LARGE, "mail_too_large"), "{body}");
    assert!(fx.messages_of(&fx.bob_box).is_empty(), "no row");
    assert_eq!(fx.private_rows(FILE_ROWS), files, "no file row");
    // A declared length above the limit is refused before the body is read (here the body itself is small).
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/mailproto/mailboxes/{}/import", fx.bob_box))
        .header(header::CONTENT_TYPE, "message/rfc822")
        .header(header::CONTENT_LENGTH, "8193")
        .header(header::AUTHORIZATION, &fx.bob_bearer)
        .body(Body::from(raw_of(3)))
        .expect("a request");
    let (status, body) = answer_of(fx.router.clone().oneshot(request).await.expect("an answer")).await;
    assert_eq!((status, code_of(&body)), (StatusCode::PAYLOAD_TOO_LARGE, "mail_too_large"), "{body}");
    assert!(fx.messages_of(&fx.bob_box).is_empty(), "no row");

    let message = fx.imported(&fx.bob_box, "", &sized(2, 8192)).await;
    assert_eq!(fx.size(&message), 8192);
}

/// A mailbox with a quota of 100 bytes: 507 `mail_over_quota`, no row. The twin: with no quota the same bytes pass.
#[tokio::test]
async fn an_import_over_the_quota_is_refused() {
    let fx = fixture().await;
    let system = fx.h.system();
    system.update(MAILBOXES, &fx.bob_box, row(&[("quota_bytes", Value::Int(100))]), None).expect("the quota");

    let (status, body) = fx.import(&fx.bob_box, "", &raw_of(1)).await;
    assert_eq!((status, code_of(&body)), (StatusCode::INSUFFICIENT_STORAGE, "mail_over_quota"), "{body}");
    assert!(fx.messages_of(&fx.bob_box).is_empty(), "no row");

    system.update(MAILBOXES, &fx.bob_box, row(&[("quota_bytes", Value::Null)]), None).expect("no quota");
    fx.imported(&fx.bob_box, "", &raw_of(1)).await;
}

/// Cat, a reader, gets 403; dan gets the same 404 as for no mailbox; no bearer is 401; an impersonation session is 403
/// `mail_impersonation_refused`; another type is 415 `mail_bad_type`. No row. The twin: bob imports into the shared mailbox.
#[tokio::test]
async fn a_reader_and_a_stranger_import_nothing() {
    let fx = fixture().await;
    let raw = raw_of(1);
    let rfc = "message/rfc822";

    let (status, body) = answer_of(fx.import_as(&fx.shared_box, "", Some(&fx.cat_bearer), rfc, &raw).await).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "forbidden"), "{body}");
    let stranger = answer_of(fx.import_as(&fx.shared_box, "", Some(&fx.dan_bearer), rfc, &raw).await).await;
    let missing = answer_of(fx.import_as("nosuchmailbox1", "", Some(&fx.dan_bearer), rfc, &raw).await).await;
    assert_eq!(stranger.0, StatusCode::NOT_FOUND, "{}", stranger.1);
    assert_eq!(stranger, missing, "no access is the same answer as no row");
    let (status, _) = answer_of(fx.import_as(&fx.shared_box, "", None, rfc, &raw).await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let acting = fx.h.impersonation_bearer(&fx.bob).await;
    let (status, body) = answer_of(fx.import_as(&fx.shared_box, "", Some(&acting), rfc, &raw).await).await;
    assert_eq!((status, code_of(&body)), (StatusCode::FORBIDDEN, "mail_impersonation_refused"), "{body}");
    let (status, body) = answer_of(fx.import_as(&fx.shared_box, "", Some(&fx.bob_bearer), "text/plain", &raw).await).await;
    assert_eq!((status, code_of(&body)), (StatusCode::UNSUPPORTED_MEDIA_TYPE, "mail_bad_type"), "{body}");
    assert!(fx.messages_of(&fx.shared_box).is_empty(), "no row");

    let kind = "Message/RFC822; charset=utf-8";
    let (status, body) = answer_of(fx.import_as(&fx.shared_box, "", Some(&fx.bob_bearer), kind, &raw).await).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// An import writes no after-commit row, pushes nothing and writes no delivery row.
#[tokio::test]
async fn an_import_sends_nothing() {
    let fx = fixture().await;
    let before = fx.private_rows(AFTER_COMMIT_ROWS);
    fx.imported(&fx.bob_box, "", &raw_of(1)).await;
    fx.imported(&fx.bob_box, "folder=sent", &raw_of(2)).await;

    assert_eq!(fx.private_rows(AFTER_COMMIT_ROWS), before, "no after-commit row");
    assert!(fx.h.push().requests().is_empty(), "no push");
    assert!(fx.h.system().find(DELIVERIES, None, &[], None).expect("the deliveries").is_empty(), "no delivery row");
}

/// The query: the folder, the two flags and the time of the receipt; `sent` is an outbound copy of bob. Each bad value
/// is refused with no row.
#[tokio::test]
async fn the_folder_flags_and_time() {
    let fx = fixture().await;
    let specials = fx.specials(&fx.bob_box);

    let archived = fx.imported(&fx.bob_box, "folder=archive&seen=true&flagged=true", &raw_of(1)).await;
    let state = fx.state_of(&archived).expect("the state row");
    assert_eq!(text_of(&state, "folder"), specials.archive);
    assert!(bool_of(&state, "seen") && bool_of(&state, "flagged"));

    let sent = fx.imported(&fx.bob_box, "folder=sent", &raw_of(2)).await;
    let row = fx.message(&sent).expect("the sent row");
    assert_eq!((text_of(&row, "direction"), text_of(&row, "sent_by")), ("out", fx.bob.as_str()));
    assert_eq!(text_of(&fx.state_of(&sent).expect("the state row"), "folder"), specials.sent);
    let inbound = fx.message(&archived).expect("the archived row");
    assert_eq!((text_of(&inbound, "direction"), inbound.get("sent_by")), ("in", Some(&Value::Null)));

    let count = fx.messages_of(&fx.bob_box).len();
    for (query, code) in [
        ("folder=drafts", "mail_bad_folder"),
        ("folder=x", "mail_bad_folder"),
        ("folder=Inbox", "mail_bad_folder"),
        ("seen=yes", "mail_bad_flag"),
        ("flagged=1", "mail_bad_flag"),
        ("receivedAt=0", "mail_bad_time"),
        ("receivedAt=soon", "mail_bad_time"),
        ("receivedAt=1800086400001", "mail_bad_time"),
    ] {
        let (status, body) = fx.import(&fx.bob_box, query, &raw_of(3)).await;
        assert_eq!((status, code_of(&body)), (StatusCode::BAD_REQUEST, code), "{query}: {body}");
    }
    assert_eq!(fx.messages_of(&fx.bob_box).len(), count, "no row");

    let raw = fixture_bytes("related.eml");
    let dated = fx.imported(&fx.bob_box, "", &raw).await;
    let date = parse_message(&raw, &fx.limits()).date.expect("the fixture has a Date");
    assert!(date < T0, "the Date is before now");
    assert_eq!(int_of(&fx.message(&dated).expect("the row"), "received_at"), date);
    let undated = fx.message(&archived).expect("the row");
    assert_eq!(int_of(&undated, "received_at"), T0, "no Date: now");
    let given = fx.imported(&fx.bob_box, "receivedAt=1800086400000", &raw_of(4)).await;
    assert_eq!(int_of(&fx.message(&given).expect("the row"), "received_at"), T0 + 86_400_000, "a day ahead is the last time");
}

/// While each place of an import is held, an import gets 503 `server_busy` with `Retry-After: 1`; after the drop it
/// passes.
#[tokio::test]
async fn a_fifth_import_at_once_is_busy() {
    let fx = fixture().await;
    let held = fx.inst.hold_imports_for_tests();
    assert_eq!(held.len(), IMPORT_CONCURRENCY);

    let answer = fx.import_as(&fx.bob_box, "", Some(&fx.bob_bearer), "message/rfc822", &raw_of(1)).await;
    assert_eq!(answer.headers().get(header::RETRY_AFTER).and_then(|value| value.to_str().ok()), Some("1"));
    let (status, body) = answer_of(answer).await;
    assert_eq!((status, code_of(&body)), (StatusCode::SERVICE_UNAVAILABLE, "server_busy"), "{body}");
    assert!(fx.messages_of(&fx.bob_box).is_empty(), "no row");

    drop(held);
    fx.imported(&fx.bob_box, "", &raw_of(1)).await;
}

/// The bound of the tests that wait on the paused clock of Tokio: far past each wait of the route.
const HANG_GUARD: Duration = Duration::from_secs(3600);

/// A body that gives no frame and does not end: a client that stops in the middle of its body.
struct StalledBody;

impl http_body::Body for StalledBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        Poll::Pending
    }
}

/// A body that sends no byte after its headers: 408 `mail_body_slow` once the grace ends, no row, and the place of the
/// import is free again (each of the 4 places can be taken). The clock of Tokio is paused for the request, so the wait
/// takes no real time. The twin: an import after it passes.
#[tokio::test]
async fn a_stalled_body_frees_its_place() {
    let fx = fixture().await;
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/mailproto/mailboxes/{}/import", fx.bob_box))
        .header(header::CONTENT_TYPE, "message/rfc822")
        .header(header::AUTHORIZATION, &fx.bob_bearer)
        .body(Body::new(StalledBody))
        .expect("a request");

    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let answer = tokio::time::timeout(HANG_GUARD, fx.router.clone().oneshot(request)).await;
    let waited = started.elapsed();
    tokio::time::resume();
    let answer = answer.ok().map(|answer| answer.expect("an answer"));
    assert_eq!(answer.as_ref().map(Response::status), Some(StatusCode::REQUEST_TIMEOUT), "the route ends the stalled body");
    let (_, body) = answer_of(answer.expect("an answer")).await;
    assert_eq!(code_of(&body), "mail_body_slow", "{body}");
    assert!(waited >= IMPORT_BODY_GRACE, "the grace was given: {waited:?}");
    assert!(fx.messages_of(&fx.bob_box).is_empty(), "no row");
    drop(fx.inst.hold_imports_for_tests());

    fx.imported(&fx.bob_box, "", &raw_of(1)).await;
}

/// A body that sends its first frame at once, then no frame and does not end: a client that sends fast, then stalls.
struct FastThenStalled(Option<Bytes>);

impl http_body::Body for FastThenStalled {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        match self.0.take() {
            Some(data) => Poll::Ready(Some(Ok(http_body::Frame::data(data)))),
            None => Poll::Pending,
        }
    }
}

/// A body that sends 20 MiB at once and then stalls: its mean rate alone would keep its place for about 21 minutes. The
/// bytes of the last window (the grace, as a JS route) must be at least `IMPORT_MIN_RATE` for each second of it, so it
/// gets 408 `mail_body_slow` within one window and one step of the last bytes. The clock of Tokio is paused.
#[tokio::test]
async fn a_fast_body_that_stalls_ends_within_one_window() {
    let fx = fixture().await;
    let first = Bytes::from(vec![b'a'; 20 * 1024 * 1024]);
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/mailproto/mailboxes/{}/import", fx.bob_box))
        .header(header::CONTENT_TYPE, "message/rfc822")
        .header(header::AUTHORIZATION, &fx.bob_bearer)
        .body(Body::new(FastThenStalled(Some(first))))
        .expect("a request");

    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let answer = tokio::time::timeout(HANG_GUARD, fx.router.clone().oneshot(request)).await;
    let waited = started.elapsed();
    tokio::time::resume();
    let answer = answer.ok().map(|answer| answer.expect("an answer"));
    assert_eq!(answer.as_ref().map(Response::status), Some(StatusCode::REQUEST_TIMEOUT), "the route ends the stalled body");
    let (_, body) = answer_of(answer.expect("an answer")).await;
    assert_eq!(code_of(&body), "mail_body_slow", "{body}");
    assert!(waited >= IMPORT_BODY_GRACE, "the grace was given: {waited:?}");
    // The time of the test also has the checks before the body (the paused clock moves on while they wait).
    assert!(waited < IMPORT_BODY_GRACE * 2, "about one window after the last bytes, not the minutes of the mean rate: {waited:?}");
    assert!(fx.messages_of(&fx.bob_box).is_empty(), "no row");
}

/// The peer API checks the writer itself (ruling 14): cat, a reader of the shared mailbox, gets `NotWriter` and no row.
/// The twin: bob imports the same bytes.
#[tokio::test]
async fn the_peer_api_checks_the_writer() {
    let fx = fixture().await;
    let raw = raw_of(1);

    let refused = import_message(&fx.inst, &fx.cat, &fx.shared_box, &raw, ImportOptions::default()).await;
    assert_eq!(refused, Err(ImportRefusal::NotWriter));
    assert!(fx.messages_of(&fx.shared_box).is_empty(), "no row");

    let outcome = import_message(&fx.inst, &fx.bob, &fx.shared_box, &raw, ImportOptions::default()).await.expect("bob imports");
    assert!(!outcome.duplicate);
    assert!(fx.message(&outcome.message).is_some(), "the row of bob's import");
}

const THREADS: &str = "mailproto/threads";

/// G221-6 (ruling 18): an import goes through the copy path, so the thread of the new message has the subject of the
/// message and its sender with the name; the empty-trash route goes through the delete path, so it deletes the thread.
#[tokio::test]
async fn an_import_sets_the_thread_subject_and_senders() {
    let fx = fixture().await;
    let message = fx.imported(&fx.bob_box, "", &fixture_bytes("related.eml")).await;
    let row = fx.message(&message).expect("the message row");
    let thread = text_of(&row, "thread").to_string();
    let thread_row = fx.h.system().get(THREADS, &thread).expect("the read").expect("the thread row");
    assert_eq!(text_of(&thread_row, "latest_subject"), text_of(&row, "subject"));
    let senders = serde_json::to_value(thread_row.get("senders")).expect("the JSON of the senders");
    assert_eq!(senders, json!([{"address": text_of(&row, "from_address"), "name": text_of(&row, "from_name")}]));

    fx.move_to(&fx.bob_box, &message, SpecialFolder::Trash);
    let (status, body) = fx.empty(&fx.bob_box, &fx.bob_bearer, json!({"folder": "trash"})).await;
    assert_eq!((status, &body["deleted"]), (StatusCode::OK, &json!(1)), "{body}");
    assert!(fx.h.system().get(THREADS, &thread).expect("the read").is_none(), "the empty deletes the thread");
}
