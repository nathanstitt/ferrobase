//! The part, raw and HTML reads (plan mail-2, Task 10; spec 10.3, 10.5; rulings 18, 20, 46, 48; B9; security T10).
//!
//! Each test starts a `MailHarness` with the users `bob` (a member, the owner of his personal mailbox) and `dan` (a member
//! with no mailbox), both signed in, and sends requests to the router of the package with `oneshot` (no listener). The
//! messages are fixture files, stored in bob's mailbox with `store_copy`.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD`, on a failure path only. Each
//! "refused" case has a twin that passes.
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, Response, StatusCode, header};
use bytes::Bytes;
use ferrobase_data::{Row, Value, test_id};
use ferrobase_packages::package_data::PackageFiles;
use ferrobase_pkg_mailproto::http::html::{SANITIZER_VERSION, sanitize};
use ferrobase_pkg_mailproto::http::{HtmlStep, routes};
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::model::{Direction, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::store::blob::{RawSource, put_raw};
use ferrobase_pkg_mailproto::store::deliver::{CopyMeta, CopyOutcome, CopyTarget, QuotaMode, StateTarget, Store, store_copy};
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, PartEntry, parse_message};
use ferrobase_pkg_mailproto::test_support::MailHarness;
use ferrobase_pkg_mailproto::{MailInstance, MailSettings};
use http_body::Body as _;
use tower::ServiceExt as _;

const HANG_GUARD: Duration = Duration::from_secs(60);

const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const MESSAGES: &str = "mailproto/messages";

/// The most bytes of a raw blob in these tests.
const LIMIT: u64 = 26_214_400;

const T0: i64 = 1_800_000_000_000;

const HTML_CSP: &str = "sandbox; default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'";
const SANDBOX_CSP: &str = "sandbox; default-src 'none'";

/// The PDF of `attachments.eml` (part 2), decoded.
const PDF: &[u8] = b"%PDF-1.4\n%fake pdf for a test\n%%EOF\n";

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
    settings: MailSettings,
    files: PackageFiles,
    ids: ClockIds,
    bob: String,
    bob_bearer: String,
    dan: String,
    dan_bearer: String,
    bob_box: String,
}

async fn fixture() -> Fx {
    let h = MailHarness::start(&[]).await;
    h.clock().set(T0);
    let (bob, bob_bearer) = h.signed_user("member").await;
    let (dan, dan_bearer) = h.signed_user("member").await;
    let inst = MailInstance::of_context(h.cx()).expect("an instance");
    let fx = Fx {
        router: routes(Arc::clone(&inst)),
        inst,
        settings: MailSettings::from_context(h.cx()).expect("the settings"),
        files: h.cx().files().expect("the files service"),
        ids: ClockIds::new(h.cx().clock()),
        bob_box: test_id("box-bob"),
        bob,
        bob_bearer,
        dan,
        dan_bearer,
        h,
    };
    let system = fx.h.system();
    let mailbox = row(&[("id", text(&fx.bob_box)), ("kind", text("personal")), ("name", text("bob")), ("owner", text(&fx.bob))]);
    system.insert(MAILBOXES, mailbox).expect("the mailbox");
    let member =
        row(&[("id", text(&test_id("own-bob"))), ("mailbox", text(&fx.bob_box)), ("user", text(&fx.bob)), ("role", text("owner"))]);
    system.insert(MEMBERS, member).expect("the member row");
    fx
}

impl Fx {
    /// The limits of a parse with the settings of the harness (the HTML read parses with the same).
    fn limits(&self) -> ParseLimits {
        ParseLimits {
            max_parts: usize::try_from(self.settings.max_indexed_parts).expect("a small count"),
            max_text_bytes: usize::try_from(self.settings.max_indexed_text_bytes).expect("a small count"),
            max_message_bytes: self.settings.max_message_bytes,
        }
    }

    /// Stores the fixture `name` in bob's mailbox as the message `key`, with `verdict`; gives the message id.
    async fn store(&self, name: &str, key: &str, verdict: Verdict) -> String {
        let meta = CopyMeta {
            id: test_id(key),
            direction: Direction::In,
            verdict,
            score: 0.5,
            reasons: Vec::new(),
            auth: None,
            envelope_from: Some("ann@example.test".into()),
            sent_by: None,
            received_at: T0,
            quota: QuotaMode::Grace,
        };
        self.copy(name, SpecialFolder::Inbox, &meta).await
    }

    /// Stores the fixture `name` in bob's Drafts as the draft `key` of bob; gives the message id.
    async fn store_draft(&self, name: &str, key: &str) -> String {
        let meta = CopyMeta {
            id: test_id(key),
            direction: Direction::Draft,
            verdict: Verdict::Accept,
            score: 0.0,
            reasons: Vec::new(),
            auth: None,
            envelope_from: None,
            sent_by: Some(self.bob.clone()),
            received_at: T0,
            quota: QuotaMode::Strict,
        };
        self.copy(name, SpecialFolder::Drafts, &meta).await
    }

    /// Stores the fixture `name` in the folder `folder` of bob's mailbox with `meta`; gives the message id.
    async fn copy(&self, name: &str, folder: SpecialFolder, meta: &CopyMeta) -> String {
        let raw = fixture_bytes(name);
        let blob = put_raw(&self.files, None, RawSource::Bytes(Bytes::copy_from_slice(&raw)), LIMIT).await.expect("the blob");
        let system = self.h.system();
        let store = Store { data: &system, files: &self.files, settings: &self.settings, ids: &self.ids };
        let target =
            CopyTarget { mailbox: self.bob_box.clone(), delivered_to: None, state: StateTarget { folder, seen: false, flagged: false } };
        match store_copy(store, &blob, &parse_message(&raw, &self.limits()), &target, meta, &[]).expect("the copy") {
            CopyOutcome::Stored { message, .. } => message,
            other => panic!("a stored copy: {other:?}"),
        }
    }

    async fn get(&self, path: &str, bearer: Option<&str>) -> Response<Body> {
        let mut request = Request::get(path);
        if let Some(bearer) = bearer {
            request = request.header(header::AUTHORIZATION, bearer);
        }
        self.router.clone().oneshot(request.body(Body::empty()).expect("a request")).await.expect("an answer")
    }

    fn message(&self, id: &str) -> Row {
        self.h.system().get(MESSAGES, id).expect("the read").expect("the message row")
    }

    /// The number of `_files` rows.
    fn file_rows(&self) -> i64 {
        self.count("SELECT count(*) FROM _files")
    }

    /// The number of attached cache files.
    fn attached_caches(&self) -> i64 {
        self.count("SELECT count(*) FROM _files WHERE name = 'message.html' AND attached_at IS NOT NULL")
    }

    fn count(&self, sql: &'static str) -> i64 {
        let count = self.h.database().with_writer(|conn| conn.query_row(sql, [], |row| row.get::<_, i64>(0)));
        count.expect("the writer").expect("the count")
    }
}

async fn bytes_of(answer: Response<Body>) -> Vec<u8> {
    axum::body::to_bytes(answer.into_body(), usize::MAX).await.expect("the body").to_vec()
}

async fn text_of(answer: Response<Body>) -> String {
    String::from_utf8(bytes_of(answer).await).expect("UTF-8")
}

fn header_of(answer: &Response<Body>, name: header::HeaderName) -> &str {
    answer.headers().get(&name).map_or("", |value| value.to_str().expect("a text header"))
}

/// The status and the error code of an answer (an empty code for a body that is not a JSON error).
async fn refusal(answer: Response<Body>) -> (StatusCode, String) {
    let status = answer.status();
    let body: serde_json::Value = serde_json::from_slice(&bytes_of(answer).await).unwrap_or_default();
    (status, body["error"]["code"].as_str().unwrap_or_default().to_string())
}

fn parts_of(fx: &Fx, name: &str) -> Vec<PartEntry> {
    parse_message(&fixture_bytes(name), &fx.limits()).parts
}

/// H1: each unsafe tag, attribute and URL goes; tables with their attributes and styles, and data images, stay.
#[tokio::test]
async fn scripts_and_handlers_go() {
    let html = concat!(
        "<script>alert(1)</script>",
        "<img src=\"data:image/png;base64,iVBORw0KGgo=\" onerror=\"alert(2)\">",
        "<a href=\"javascript:alert(3)\">j</a>",
        "<iframe src=\"https://x.test/f\"></iframe>",
        "<form action=\"https://x.test/f\"><input name=\"q\"></form>",
        "<object data=\"https://x.test/o\"></object>",
        "<meta http-equiv=\"refresh\" content=\"0;url=https://x.test/\">",
        "<a href=\"data:text/html,<script>alert(4)</script>\">d</a>",
        "<a href=\"/api/files/x\">relative</a>",
        "<table bgcolor=\"#ffffff\" style=\"width: 100%\" cellpadding=\"2\"><tr><td colspan=\"2\" style=\"color: red\">cell</td></tr></table>",
        "<a href=\"https://x.test/page\">link</a>",
    );
    let out = sanitize(html, "m1", &[]);
    for gone in
        ["<script", "alert", "onerror", "javascript:", "<iframe", "<form", "<input", "<object", "<meta", "data:text/html", "/api/files/x"]
    {
        assert!(!out.contains(gone), "{gone:?} in {out}");
    }
    for kept in [
        "<table bgcolor=\"#ffffff\" style=\"width: 100%\" cellpadding=\"2\">",
        "<td colspan=\"2\" style=\"color: red\">cell</td>",
        "<img src=\"data:image/png;base64,iVBORw0KGgo=\">",
        "<a href=\"https://x.test/page\" rel=\"noopener noreferrer\">link</a>",
    ] {
        assert!(out.contains(kept), "{kept:?} not in {out}");
    }
}

/// H2 (B9): the marker step of ruling 18 moves the URL of a remote image from `src` to `data-src`; the marker of the
/// call is not in the output; a text that holds ` src="` does not change.
#[tokio::test]
async fn remote_images_are_not_loaded() {
    let html =
        "<p>A text with src=\"https://x.test/t\" in it</p><img src=\"https://x.test/a.png\" alt=\"a\"><img src=\"HTTP://x.test/b.png\">";
    let out = sanitize(html, "m1", &[]);
    assert!(out.contains("<img data-src=\"https://x.test/a.png\" alt=\"a\">"), "{out}");
    assert!(out.contains("<img data-src=\"HTTP://x.test/b.png\">"), "{out}");
    let images: Vec<&str> = out.split("<img").skip(1).map(|tag| tag.split('>').next().unwrap_or_default()).collect();
    assert_eq!(images.len(), 2, "{out}");
    assert!(images.iter().all(|tag| !tag.contains(" src=")), "no image has a src: {out}");
    assert!(!out.contains("mailproto-"), "the marker is gone: {out}");
    assert!(out.contains("<p>A text with src=\"https://x.test/t\" in it</p>"), "the text is kept: {out}");
}

/// H3: a `cid:` URL names a part of the same message only.
#[tokio::test]
async fn cid_links() {
    let fx = fixture().await;
    let id = fx.store("related.eml", "related", Verdict::Accept).await;
    let answer = fx.get(&format!("/api/mailproto/messages/{id}/html"), Some(&fx.bob_bearer)).await;
    assert_eq!(answer.status(), StatusCode::OK);
    let html = text_of(answer).await;
    assert!(html.contains(&format!("<img src=\"/api/mailproto/messages/{id}/parts/2\">")), "{html}");
    assert!(!html.contains("cid:"), "{html}");
    assert!(!html.contains("var x"), "the script is gone: {html}");

    // The cid of another message, and a cid that no part has, go; the cid of this message stays (the twin).
    let parts = parts_of(&fx, "related.eml");
    let out = sanitize("<img src=\"cid:img1@x\"><img src=\"cid:logo@example.test\"><a href=\"cid:other@x\">a</a>", "m2", &parts);
    assert!(!out.contains("img1@x") && !out.contains("other@x") && !out.contains("cid:"), "{out}");
    assert!(out.contains("<img src=\"/api/mailproto/messages/m2/parts/2\">"), "{out}");
    assert!(out.contains("<img>"), "the image with a foreign cid has no src: {out}");
}

/// H4: the headers of each answer; the decode of base64, of quoted-printable and of a charset; the name of a part.
#[tokio::test]
async fn answers_have_the_headers() {
    let fx = fixture().await;
    let alternative = fx.store("alternative.eml", "alternative", Verdict::Accept).await;
    let attachments = fx.store("attachments.eml", "attachments", Verdict::Accept).await;
    let charsets = fx.store("charsets.eml", "charsets", Verdict::Accept).await;
    let served = fx.store("served.eml", "served", Verdict::Accept).await;
    let bearer = Some(fx.bob_bearer.as_str());

    let answer = fx.get(&format!("/api/mailproto/messages/{alternative}/html"), bearer).await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(header_of(&answer, header::CONTENT_SECURITY_POLICY), HTML_CSP);
    assert_eq!(header_of(&answer, header::X_CONTENT_TYPE_OPTIONS), "nosniff");
    assert_eq!(header_of(&answer, header::CONTENT_TYPE), "text/html; charset=utf-8");
    assert!(text_of(answer).await.contains("<p>The <b>HTML</b> text of the plan.</p>"));
    // An error answer has the headers too.
    let missing = fx.get("/api/mailproto/messages/nosuchmessage1/html", bearer).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(header_of(&missing, header::CONTENT_SECURITY_POLICY), HTML_CSP);
    assert_eq!(header_of(&missing, header::X_CONTENT_TYPE_OPTIONS), "nosniff");
    let missing = fx.get("/api/mailproto/messages/nosuchmessage1/parts/1", bearer).await;
    assert_eq!(header_of(&missing, header::CONTENT_SECURITY_POLICY), SANDBOX_CSP);
    assert_eq!(header_of(&missing, header::X_CONTENT_TYPE_OPTIONS), "nosniff");
    // A message with no HTML body.
    assert_eq!(
        refusal(fx.get(&format!("/api/mailproto/messages/{attachments}/html"), bearer).await).await,
        (StatusCode::NOT_FOUND, "mail_no_html".to_string())
    );

    // SVG and HTML parts are attachments, also when the mail says `inline`.
    for (part, kind) in [("2", "image/svg+xml"), ("3", "text/html; charset=utf-8")] {
        let answer = fx.get(&format!("/api/mailproto/messages/{served}/parts/{part}"), bearer).await;
        assert_eq!(answer.status(), StatusCode::OK);
        assert_eq!(header_of(&answer, header::CONTENT_TYPE), kind);
        assert!(header_of(&answer, header::CONTENT_DISPOSITION).starts_with("attachment"), "part {part}");
        assert_eq!(header_of(&answer, header::CONTENT_SECURITY_POLICY), SANDBOX_CSP);
        assert_eq!(header_of(&answer, header::X_CONTENT_TYPE_OPTIONS), "nosniff");
    }
    // The twin: a text part with no disposition is inline.
    let answer = fx.get(&format!("/api/mailproto/messages/{served}/parts/1"), bearer).await;
    assert_eq!(answer.headers().get(header::CONTENT_DISPOSITION), None);
    assert_eq!(text_of(answer).await.trim_end(), "The parts are below.");

    // The PDF: base64 decoded, with the name of the part.
    let answer = fx.get(&format!("/api/mailproto/messages/{attachments}/parts/2"), bearer).await;
    assert_eq!(header_of(&answer, header::CONTENT_TYPE), "application/pdf");
    assert_eq!(header_of(&answer, header::CONTENT_DISPOSITION), "attachment; filename*=UTF-8''report.pdf");
    assert_eq!(bytes_of(answer).await, PDF);

    // Quoted-printable: the soft line break goes.
    let answer = fx.get(&format!("/api/mailproto/messages/{alternative}/parts/1"), bearer).await;
    assert_eq!(header_of(&answer, header::CONTENT_TYPE), "text/plain; charset=utf-8");
    assert_eq!(text_of(answer).await.trim_end(), "The plain text of the plan. It has a soft line break.");

    // ISO-8859-1 to UTF-8.
    let answer = fx.get(&format!("/api/mailproto/messages/{charsets}/parts/2"), bearer).await;
    assert_eq!(header_of(&answer, header::CONTENT_TYPE), "text/plain; charset=utf-8");
    assert_eq!(text_of(answer).await, "Café crème");

    // A name with CR, LF and NUL: the parse keeps them, the header has none of them.
    let name = parts_of(&fx, "served.eml")[3].name.clone().expect("a name");
    assert!(name.contains('\r') && name.contains('\n'), "the fixture name has CR and LF: {name:?}");
    let answer = fx.get(&format!("/api/mailproto/messages/{served}/parts/4"), bearer).await;
    let disposition = header_of(&answer, header::CONTENT_DISPOSITION);
    assert!(disposition.starts_with("attachment; filename*=UTF-8''bad"), "{disposition}");
    for gone in ["\r", "\n", "\0", "%0D", "%0A", "%00"] {
        assert!(!disposition.contains(gone), "{gone:?} in {disposition:?}");
    }
    assert!(disposition.ends_with("name.txt"), "{disposition}");
}

/// A stored part list with a token key of serde_json, which only raw SQL can have written, is not read: the part route
/// answers an error and no byte of the part. The twin before the write: the part is served.
#[tokio::test]
async fn a_part_list_with_a_token_key_is_not_served() {
    // One fixture for each token: the next store reads the changed row too, and it refuses it.
    for marker in ["$serde_json::private::Number", "$serde_json::private::RawValue"] {
        let fx = fixture().await;
        let bearer = Some(fx.bob_bearer.as_str());
        let id = fx.store("served.eml", "token", Verdict::Accept).await;
        let path = format!("/api/mailproto/messages/{id}/parts/1");
        assert_eq!(fx.get(&path, bearer).await.status(), StatusCode::OK, "{marker}: the twin");
        let (end, message) = (format!(r#","x":{{"{marker}":"1"}}}}]"#), id.clone());
        let changed = fx.h.database().with_writer(move |conn| {
            conn.execute("UPDATE mailproto_messages SET parts = replace(parts, '}]', ?1) WHERE id = ?2", [end, message])
        });
        assert_eq!(changed.expect("the writer").expect("the update"), 1);
        let status = fx.get(&path, bearer).await.status();
        assert!(status.is_server_error(), "{marker}: {status}");
    }
}

/// H5: the read rule of the row decides: no access and no row give the same 404, before any open of a blob.
#[tokio::test]
async fn access_is_the_row_rule() {
    let fx = fixture().await;
    let id = fx.store("related.eml", "related", Verdict::Accept).await;
    let paths = [
        format!("/api/mailproto/messages/{id}/parts/1"),
        format!("/api/mailproto/messages/{id}/raw"),
        format!("/api/mailproto/messages/{id}/html"),
    ];
    let missing = refusal(fx.get("/api/mailproto/messages/nosuchmessage1/raw", Some(&fx.bob_bearer)).await).await;
    assert_eq!(missing.0, StatusCode::NOT_FOUND);
    for path in &paths {
        assert_eq!(refusal(fx.get(path, Some(&fx.dan_bearer)).await).await, missing, "dan: {path}");
        let answer = fx.get(path, None).await;
        assert_eq!(answer.status(), StatusCode::UNAUTHORIZED, "no bearer: {path}");
        assert_eq!(header_of(&answer, header::X_CONTENT_TYPE_OPTIONS), "nosniff");
    }
    assert!(fx.inst.http_probe().opens().is_empty(), "no blob was opened for dan or for no bearer");
    for path in &paths {
        assert_eq!(fx.get(path, Some(&fx.bob_bearer)).await.status(), StatusCode::OK, "bob: {path}");
    }
    let raw = bytes_of(fx.get(&paths[1], Some(&fx.bob_bearer)).await).await;
    assert_eq!(raw, fixture_bytes("related.eml"));
    assert_eq!(refusal(fx.get(&format!("/api/mailproto/messages/{id}/parts/9"), Some(&fx.bob_bearer)).await).await, missing);
}

/// HS1 and HS3 (shared-state plan S8; spec 11.3; owner decision: a draft is shared): `eve`, a guest with a `member` row,
/// gets the 404 of a message that does not exist for each read of each message of the mailbox, the draft too, before
/// any open of a blob. The twins: `dan`, a `member` of bob's mailbox, and bob, the author, read the draft and the
/// received message.
#[tokio::test]
async fn a_member_reads_the_draft_and_a_guest_reads_nothing() {
    let fx = fixture().await;
    let (eve, eve_bearer) = fx.h.signed_user("guest").await;
    let system = fx.h.system();
    for (key, user) in [("member-dan", &fx.dan), ("member-eve", &eve)] {
        let member = row(&[("id", text(&test_id(key))), ("mailbox", text(&fx.bob_box)), ("user", text(user)), ("role", text("member"))]);
        system.insert(MEMBERS, member).expect("the member row");
    }
    let received = fx.store("alternative.eml", "received", Verdict::Accept).await;
    let draft = fx.store_draft("related.eml", "draft").await;
    let paths = |id: &str| {
        [
            format!("/api/mailproto/messages/{id}/parts/1"),
            format!("/api/mailproto/messages/{id}/raw"),
            format!("/api/mailproto/messages/{id}/html"),
        ]
    };
    let missing = refusal(fx.get("/api/mailproto/messages/nosuchmessage1/raw", Some(&fx.bob_bearer)).await).await;
    assert_eq!(missing.0, StatusCode::NOT_FOUND);

    for path in paths(&draft).iter().chain(paths(&received).iter()) {
        assert_eq!(refusal(fx.get(path, Some(&eve_bearer)).await).await, missing, "eve, a guest: {path}");
    }
    assert!(fx.inst.http_probe().opens().is_empty(), "no blob was opened for eve");
    for path in paths(&draft).iter().chain(paths(&received).iter()) {
        assert_eq!(fx.get(path, Some(&fx.dan_bearer)).await.status(), StatusCode::OK, "dan, a member: {path}");
        assert_eq!(fx.get(path, Some(&fx.bob_bearer)).await.status(), StatusCode::OK, "bob, the author: {path}");
    }
}

/// H6: the first read makes the cache file and the second serves it; a cache of another version is made again; two first
/// reads at the same time make one file.
#[tokio::test]
async fn the_cache_is_made_once() {
    let fx = fixture().await;
    let id = fx.store("related.eml", "related", Verdict::Accept).await;
    let path = format!("/api/mailproto/messages/{id}/html");
    let before = fx.file_rows();
    let first = text_of(fx.get(&path, Some(&fx.bob_bearer)).await).await;
    assert_eq!(fx.file_rows(), before + 1, "one file put");
    let row = fx.message(&id);
    assert_eq!(row.get("html_version"), Some(&Value::Int(SANITIZER_VERSION)));
    let Some(Value::Text(file)) = row.get("html").cloned() else { panic!("the cache file: {row:?}") };
    assert_eq!(fx.attached_caches(), 1);
    let opens = fx.inst.http_probe().opens().len();
    let second = text_of(fx.get(&path, Some(&fx.bob_bearer)).await).await;
    assert_eq!(second, first);
    assert_eq!(fx.file_rows(), before + 1, "no second file");
    assert_eq!(fx.inst.http_probe().opens().len(), opens + 1, "the second read opens only the cache file");

    // Another version: the cache is made again.
    let set: Row = [("html_version".to_string(), Value::Int(0))].into_iter().collect();
    fx.h.system().update(MESSAGES, &id, set, None).expect("the update");
    let third = text_of(fx.get(&path, Some(&fx.bob_bearer)).await).await;
    assert_eq!(third, first);
    let row = fx.message(&id);
    assert_eq!(row.get("html_version"), Some(&Value::Int(SANITIZER_VERSION)));
    assert_ne!(row.get("html"), Some(&Value::Text(file)), "a new cache file");
    assert_eq!(fx.attached_caches(), 1);
}

/// H6 (security T10): two first reads at the same time: the second waits for the first and serves its cache, so one file
/// is put and one cache file is attached.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_first_reads_make_one_file() {
    let fx = fixture().await;
    let id = fx.store("related.eml", "related", Verdict::Accept).await;
    let path = format!("/api/mailproto/messages/{id}/html");
    let before = fx.file_rows();
    let (misses, mut missed) = tokio::sync::watch::channel(0_usize);
    let (builds, mut built) = tokio::sync::watch::channel(0_usize);
    let build_count = AtomicUsize::new(0);
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    fx.inst.http_probe().set_html_hook(Arc::new(move |step| match step {
        HtmlStep::Miss => misses.send_modify(|count| *count += 1),
        HtmlStep::Build => {
            let count = build_count.fetch_add(1, Ordering::SeqCst) + 1;
            builds.send_replace(count);
            // The first build waits (on its blocking thread) until the second read has missed the cache.
            if count == 1 {
                let wait = released.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(HANG_GUARD);
                assert!(wait.is_ok(), "the test released the first build");
            }
        }
    }));
    let first = fx.get(&path, Some(&fx.bob_bearer));
    let second = async {
        built.wait_for(|count| *count >= 1).await.expect("the hook is alive");
        let read = fx.get(&path, Some(&fx.bob_bearer));
        let control = async {
            missed.wait_for(|count| *count >= 2).await.expect("the hook is alive");
            release.send(()).expect("the first build waits");
        };
        let (answer, ()) = tokio::join!(read, control);
        answer
    };
    let (first, second) = tokio::time::timeout(HANG_GUARD, async { tokio::join!(first, second) }).await.expect("both reads end");
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(text_of(first).await, text_of(second).await);
    assert_eq!(*built.borrow(), 1, "one build");
    assert_eq!(fx.file_rows(), before + 1, "one file put");
    assert_eq!(fx.attached_caches(), 1, "one attached cache file");
}

/// H7: a row with the verdict `virus`: each read is 403 `mail_part_blocked`; the twin with `accept` is 200.
#[tokio::test]
async fn a_virus_part_is_blocked() {
    let fx = fixture().await;
    let virus = fx.store("related.eml", "virus", Verdict::Virus).await;
    // Another message: a copy of the same message in the same mailbox would be a duplicate.
    let clean = fx.store("alternative.eml", "clean", Verdict::Accept).await;
    for tail in ["parts/2", "raw", "html"] {
        let answer = fx.get(&format!("/api/mailproto/messages/{virus}/{tail}"), Some(&fx.bob_bearer)).await;
        assert_eq!(refusal(answer).await, (StatusCode::FORBIDDEN, "mail_part_blocked".to_string()), "{tail}");
        let answer = fx.get(&format!("/api/mailproto/messages/{clean}/{tail}"), Some(&fx.bob_bearer)).await;
        assert_eq!(answer.status(), StatusCode::OK, "{tail}");
    }
    assert_eq!(fx.message(&virus).get("html"), Some(&Value::Null), "no cache for a virus");
}

/// H8: a part read opens only the `body` range of the part.
#[tokio::test]
async fn range_reads_only_the_part() {
    let fx = fixture().await;
    let id = fx.store("attachments.eml", "attachments", Verdict::Accept).await;
    let part = parts_of(&fx, "attachments.eml")[1].clone();
    assert_eq!(part.id, "2");
    let answer = fx.get(&format!("/api/mailproto/messages/{id}/parts/2"), Some(&fx.bob_bearer)).await;
    assert_eq!(bytes_of(answer).await, PDF);
    assert_eq!(fx.inst.http_probe().opens(), [Some(part.body)]);
}

/// H9: when the client goes away, the blob stream is dropped.
#[tokio::test]
async fn a_client_that_goes_away_drops_the_stream() {
    let fx = fixture().await;
    let id = fx.store("attachments.eml", "attachments", Verdict::Accept).await;
    let drops = fx.inst.http_probe().drops();
    let answer = fx.get(&format!("/api/mailproto/messages/{id}/parts/2"), Some(&fx.bob_bearer)).await;
    let mut body = answer.into_body();
    let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
    let first = frame.expect("a first frame").expect("no error").into_data().expect("a data frame");
    assert!(PDF.starts_with(&first), "the first chunk is the start of the PDF");
    assert_eq!(*drops.borrow(), 0, "the stream is open while the body is");
    drop(body);
    assert_eq!(*drops.borrow(), 1, "the drop of the body drops the stream");
}

/// Fix round 1: a `style` value that can load a URL, or that hides a word with a CSS escape, goes whole (the CSP of the
/// answer is not there when a client renders the HTML in another page); a plain style stays (the twin).
#[tokio::test]
async fn styles_that_can_load_go() {
    for style in [
        "background:url(/api/files/x)",
        "background:URL(https://x.test/a.png)",
        "background:u\\72l(/x)",
        "background-image:image-set('/x' 1x)",
        "width:expression(alert(1))",
        "@import 'https://x.test/a.css'",
        "list-style:src(/x)",
    ] {
        let out = sanitize(&format!("<p style=\"{style}\">t</p>"), "m1", &[]);
        assert_eq!(out, "<p>t</p>", "{style}");
    }
    let out = sanitize("<p style=\"color:red;text-align:center\">t</p>", "m1", &[]);
    assert_eq!(out, "<p style=\"color:red;text-align:center\">t</p>");
}

/// Fix round 1: a read of `/html` that is dropped in the build (a client that goes away) gives back the gate of the
/// message: the map of the gates is empty.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_that_goes_away_gives_back_its_gate() {
    let fx = fixture().await;
    let id = fx.store("related.eml", "related", Verdict::Accept).await;
    let path = format!("/api/mailproto/messages/{id}/html");
    let (builds, mut built) = tokio::sync::watch::channel(0_usize);
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    fx.inst.http_probe().set_html_hook(Arc::new(move |step| {
        if step == HtmlStep::Build {
            builds.send_modify(|count| *count += 1);
            // The build waits on its blocking thread until the test has dropped the read.
            let wait = released.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(HANG_GUARD);
            assert!(wait.is_ok(), "the test released the build");
        }
    }));
    let read = fx.get(&path, Some(&fx.bob_bearer));
    tokio::select! {
        answer = read => panic!("the read ended in the build: {}", answer.status()),
        seen = built.wait_for(|count| *count >= 1) => {
            seen.expect("the hook is alive");
        }
    }
    assert_eq!(fx.inst.html_gate_count(), 0, "the dropped read gave back its gate");
    release.send(()).expect("the build waits");
}

/// Fix round 1: an answer that the router makes before the handler (a 405, a path that is not UTF-8) has the CSP and
/// `nosniff` too.
#[tokio::test]
async fn answers_before_the_handler_have_the_headers() {
    let fx = fixture().await;
    let cases = [
        ("POST", "/api/mailproto/messages/m1/html", HTML_CSP, StatusCode::METHOD_NOT_ALLOWED),
        ("POST", "/api/mailproto/messages/m1/raw", SANDBOX_CSP, StatusCode::METHOD_NOT_ALLOWED),
        ("DELETE", "/api/mailproto/messages/m1/parts/1", SANDBOX_CSP, StatusCode::METHOD_NOT_ALLOWED),
        ("GET", "/api/mailproto/messages/%FF/html", HTML_CSP, StatusCode::BAD_REQUEST),
        ("GET", "/api/mailproto/messages/%FF/raw", SANDBOX_CSP, StatusCode::BAD_REQUEST),
        ("GET", "/api/mailproto/messages/m1/parts/%FF", SANDBOX_CSP, StatusCode::BAD_REQUEST),
    ];
    for (method, path, csp, status) in cases {
        let request = Request::builder().method(method).uri(path).body(Body::empty()).expect("a request");
        let answer = fx.router.clone().oneshot(request).await.expect("an answer");
        assert_eq!(answer.status(), status, "{method} {path}");
        assert_eq!(header_of(&answer, header::CONTENT_SECURITY_POLICY), csp, "{method} {path}");
        assert_eq!(header_of(&answer, header::X_CONTENT_TYPE_OPTIONS), "nosniff", "{method} {path}");
    }
}
