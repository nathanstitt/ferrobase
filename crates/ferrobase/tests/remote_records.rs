//! Spec test 1 (plan remote-cli-1, Task 13, Q1 and Q7): `record list` and `record get` read as the user of the
//! credential, with the rules of the socket; a body over 1 MiB and a limit over 1,000 are refused.

use std::collections::BTreeSet;

use ferrobase_sync::test_support::test_id;
use serde_json::Value;

use crate::remote_support::{RemoteApp, document, request_raw, run, write_request_with_id};

/// The ids of the records of a `record list --json` document.
fn ids_of(doc: &Value) -> BTreeSet<String> {
    let records = doc["records"].as_array().unwrap_or_else(|| panic!("the document has no records: {doc}"));
    records.iter().map(|record| record["id"].as_str().expect("each record has an id").to_owned()).collect()
}

/// Q1: two users each make items; `record list` of each gives only its own rows, and `record get` of a row of the
/// other user is `not_found` (exit 6). The owner gets its own row.
#[tokio::test(flavor = "multi_thread")]
async fn each_user_reads_only_its_own_rows() {
    let app = RemoteApp::start();
    let ann_items = app.touch("ann", 2).await;
    let bob_items = app.touch("bob", 3).await;
    let (ann_home, bob_home) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    for (home, user) in [(&ann_home, "ann"), (&bob_home, "bob")] {
        let login = app.login(home.path(), "main", user, &[]);
        assert_eq!(login.status.code(), Some(0), "login of {user}: {}", String::from_utf8_lossy(&login.stderr));
    }

    let ann_list = run(&mut app.remote(ann_home.path(), &["record", "list", "rmt/items", "--json"]));
    assert_eq!(ann_list.status.code(), Some(0), "list of ann: {}", String::from_utf8_lossy(&ann_list.stderr));
    assert_eq!(ids_of(&document(&ann_list)), ann_items);
    let bob_list = run(&mut app.remote(bob_home.path(), &["record", "list", "rmt/items", "--json"]));
    assert_eq!(bob_list.status.code(), Some(0), "list of bob: {}", String::from_utf8_lossy(&bob_list.stderr));
    assert_eq!(ids_of(&document(&bob_list)), bob_items);

    let theirs = ann_items.first().expect("an item of ann");
    let refused = run(&mut app.remote(bob_home.path(), &["record", "get", "rmt/items", theirs, "--json"]));
    assert_eq!(refused.status.code(), Some(6), "get of another user's row: {}", String::from_utf8_lossy(&refused.stderr));
    assert_eq!(document(&refused)["error"]["code"], "not_found", "{}", document(&refused));
    let own = run(&mut app.remote(ann_home.path(), &["record", "get", "rmt/items", theirs, "--json"]));
    assert_eq!(own.status.code(), Some(0), "get of an own row: {}", String::from_utf8_lossy(&own.stderr));
    assert_eq!(document(&own)["record"]["id"], theirs.as_str(), "{}", document(&own));
    assert!(document(&own)["record"].get("secret").is_none(), "a field that no user reads is not in the record");

    // `--fields` keeps `id` and the named fields; a field that the user cannot read stays out; an unknown name is refused.
    let some = run(&mut app.remote(ann_home.path(), &["record", "list", "rmt/items", "--fields", "title,secret", "--json"]));
    assert_eq!(some.status.code(), Some(0), "list --fields: {}", String::from_utf8_lossy(&some.stderr));
    let doc = document(&some);
    let records = doc["records"].as_array().unwrap_or_else(|| panic!("no records: {doc}"));
    assert_eq!(records.len(), ann_items.len(), "{doc}");
    for record in records {
        let keys: BTreeSet<&str> = record.as_object().expect("a record is an object").keys().map(String::as_str).collect();
        assert_eq!(keys, BTreeSet::from(["id", "title"]), "{record}");
    }
    // Item (d) of the final review: `_version` can be named, so a client keeps the version of each record.
    let versioned = run(&mut app.remote(ann_home.path(), &["record", "list", "rmt/items", "--fields", "title,_version", "--json"]));
    assert_eq!(versioned.status.code(), Some(0), "list --fields _version: {}", String::from_utf8_lossy(&versioned.stderr));
    let doc = document(&versioned);
    let records = doc["records"].as_array().unwrap_or_else(|| panic!("no records: {doc}"));
    assert_eq!(records.len(), ann_items.len(), "{doc}");
    for record in records {
        let keys: BTreeSet<&str> = record.as_object().expect("a record is an object").keys().map(String::as_str).collect();
        assert_eq!(keys, BTreeSet::from(["id", "title", "_version"]), "{record}");
    }
    let unknown = run(&mut app.remote(ann_home.path(), &["record", "list", "rmt/items", "--fields", "title,nope", "--json"]));
    assert_eq!(unknown.status.code(), Some(7), "an unknown field: {}", String::from_utf8_lossy(&unknown.stderr));
    assert_eq!(document(&unknown)["error"]["code"], "invalid_request", "{}", document(&unknown));
}

/// Item (c) of the final review: the 404 `unknown_collection` of a valid name of 64 KiB shows at most 128 bytes of the
/// name, then `…`, for a query and a write (a get: a name of 2 KiB, as the URL is limited). Twin: a short unknown name is
/// shown in full.
#[test]
fn an_unknown_collection_name_is_cut() {
    let app = RemoteApp::start();
    let token = app.scoped_token("ann", &["read", "write"]);
    let long = format!("rmt/{}", "a".repeat(64 * 1024));
    let shown = format!("{}…", &long[..128]);
    let message = |body: &Value| body["error"]["message"].as_str().unwrap_or_default().to_owned();

    let query = format!(r#"{{"collection": "{long}"}}"#);
    let (status, _, body) = request_raw(app.url(), "POST", "/api/ferrobase/v1/records/query", Some(&token), query.as_bytes());
    assert_eq!((status, body["error"]["code"].as_str()), (404, Some("unknown_collection")), "query");
    assert!(message(&body).contains(&shown) && message(&body).len() < 256, "query: {}", message(&body).len());
    // A URL of 64 KiB is 414 at the listener, so the get uses a name of 2 KiB.
    let path = format!("/api/ferrobase/v1/records/{}/r1", &long[..2048]);
    let (status, _, body) = request_raw(app.url(), "GET", &path, Some(&token), b"");
    assert_eq!((status, body["error"]["code"].as_str()), (404, Some("unknown_collection")), "get");
    assert!(message(&body).contains(&shown) && message(&body).len() < 256, "get: {}", message(&body).len());
    let row = serde_json::json!({"ops": [{"op": "insert", "collection": long, "row": {"id": "01JF8Z1Q0Q4W7N2C1H9K3B6D5E"}}]});
    let (status, _, body) = write_request_with_id(app.url(), &token, Some("c-key-long-name-01"), &row);
    assert_eq!((status, body["error"]["code"].as_str()), (404, Some("unknown_collection")), "write");
    assert!(message(&body).contains(&shown) && message(&body).len() < 256, "write: {}", message(&body).len());

    let (status, _, body) =
        request_raw(app.url(), "POST", "/api/ferrobase/v1/records/query", Some(&token), br#"{"collection": "rmt/nope"}"#);
    assert_eq!((status, message(&body)), (404, r#"unknown collection "rmt/nope""#.to_owned()), "a short name in full");
    // The write of an unknown collection is the refusal `unknown_collection`, not a `storage` fault, also when the
    // server code reads the old rows before its guard.
    let short = serde_json::json!({"ops": [{"op": "insert", "collection": "rmt/nope", "row": {"id": "01JF8Z1Q0Q4W7N2C1H9K3B6D5F"}}]});
    let (status, _, body) = write_request_with_id(app.url(), &token, Some("c-key-short-name-1"), &short);
    assert_eq!((status, message(&body)), (404, r#"unknown collection "rmt/nope""#.to_owned()), "a short name in a write");
}

/// Q7: a query body over 1 MiB is 413 `too_large` (B12, the code of the body limit of the routes); `--limit 1001` is
/// `invalid_order` (exit 7), and its twin `--limit 1000` passes.
#[test]
fn the_limits_of_a_query() {
    let app = RemoteApp::start();
    let token = app.scoped_token("ann", &["read"]);
    let large = format!(r#"{{"collection": "rmt/items", "where": {{"title": {{"_eq": "{}"}}}}}}"#, "x".repeat(1024 * 1024));
    let (status, id, body) = request_raw(app.url(), "POST", "/api/ferrobase/v1/records/query", Some(&token), large.as_bytes());
    assert_eq!((status, body["error"]["code"].as_str()), (413, Some("too_large")), "{body}");
    assert!(id.is_some(), "the answer has X-Request-Id");
    let small = r#"{"collection": "rmt/items", "where": {"title": {"_eq": "x"}}}"#;
    let (status, _, body) = request_raw(app.url(), "POST", "/api/ferrobase/v1/records/query", Some(&token), small.as_bytes());
    assert_eq!(status, 200, "{body}");

    let home = ferrobase_testlog::private_tempdir();
    let login = app.login(home.path(), "main", "ann", &[]);
    assert_eq!(login.status.code(), Some(0), "login: {}", String::from_utf8_lossy(&login.stderr));
    let over = run(&mut app.remote(home.path(), &["record", "list", "rmt/items", "--limit", "1001", "--json"]));
    assert_eq!(over.status.code(), Some(7), "limit 1001: {}", String::from_utf8_lossy(&over.stderr));
    assert_eq!(document(&over)["error"]["code"], "invalid_order", "{}", document(&over));
    let most = run(&mut app.remote(home.path(), &["record", "list", "rmt/items", "--limit", "1000", "--json"]));
    assert_eq!(most.status.code(), Some(0), "limit 1000: {}", String::from_utf8_lossy(&most.stderr));
}

/// The HTTP data API gives 422 `invalid_row` for a text above the `maxBytes` of its field (`note` of `drops`: 10
/// bytes), with the bytes of UTF-8. Twin: a text of 10 bytes passes.
#[test]
fn a_text_above_max_bytes_is_422_invalid_row() {
    let app = RemoteApp::start();
    let token = app.scoped_token("ann", &["read", "write"]);
    let insert = |key: &str, row_name: &str, note: &str| {
        let row = serde_json::json!({"id": test_id(row_name), "title": "t", "owner": RemoteApp::user_id("ann"), "note": note});
        let ops = serde_json::json!({"ops": [{"op": "insert", "collection": "rmt/drops", "row": row}]});
        write_request_with_id(app.url(), &token, Some(key), &ops)
    };
    for (key, note) in [("c-key-long-text-01", "0123456789x"), ("c-key-long-text-02", "é€€€")] {
        let (status, _, body) = insert(key, "d1", note);
        assert_eq!((status, body["error"]["code"].as_str()), (422, Some("invalid_row")), "{body}");
        let message = body["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains("\"note\"") && message.contains("is 11 bytes of text; the most is 10"), "{body}");
    }
    let (status, _, body) = insert("c-key-long-text-03", "d2", "0123456789");
    assert_eq!(status, 200, "{body}");
}

/// The HTTP data API gives 422 `invalid_row` for a json value above the `maxBytes` of its field (`data` of `drops`:
/// 16 bytes of JSON text). Twin: a value of 16 bytes passes.
#[test]
fn a_json_value_above_max_bytes_is_422_invalid_row() {
    let app = RemoteApp::start();
    let token = app.scoped_token("ann", &["read", "write"]);
    let insert = |key: &str, row_name: &str, data: Value| {
        let row = serde_json::json!({"id": test_id(row_name), "title": "t", "owner": RemoteApp::user_id("ann"), "data": data});
        let ops = serde_json::json!({"ops": [{"op": "insert", "collection": "rmt/drops", "row": row}]});
        write_request_with_id(app.url(), &token, Some(key), &ops)
    };
    let (status, _, body) = insert("c-key-long-json-01", "d1", serde_json::json!({"a": "123456789"}));
    assert_eq!((status, body["error"]["code"].as_str()), (422, Some("invalid_row")), "{body}");
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("\"data\"") && message.contains("is 17 bytes of JSON text; the most is 16"), "{body}");
    let (status, _, body) = insert("c-key-long-json-02", "d2", serde_json::json!({"a": "12345678"}));
    assert_eq!(status, 200, "{body}");
}
