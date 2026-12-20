//! LOCK, UNLOCK and the `If` header on each write (plan dav-2, Task 10, L5-L10; DAV spec section 13.4; RFC 4918 sections
//! 7, 9.10, 9.11 and 10.4; plan ruling 14: a binary test checks the `Timeout` header and the refusal of a write with a
//! live lock, never an expiry).
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on a ready line or an answer. No password and no
//! `Authorization` header goes into a failure message: each assert names a status, a header of the answer or a body of
//! the answer.
#![cfg(unix)]
#[allow(dead_code, reason = "the helpers of all the tests of the binary; this file uses some of them")]
mod common;
#[allow(dead_code, reason = "the harness of all the DAV tests; this file uses a part of it")]
mod dav_support;

use dav_support::{DavAnswer, DavApp, DavClient, Seeded};
use ferrobase_sync::test_support::test_id;
use serde_json::json;

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";
const CARL: &str = "carl@example.test";

/// The status and the body of an answer, for a failure message.
fn shown(answer: &DavAnswer) -> String {
    format!("{} {}", answer.status, answer.xml())
}

/// The path of Ann's `Documents` folder (no end slash).
fn docs(dav: &DavApp) -> String {
    format!("/dav/files/{}/drive/Documents", dav.seeded.ann)
}

/// The body of a LOCK of `scope` (`exclusive` or `shared`) with an owner.
fn lockinfo(scope: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:lockinfo xmlns:D=\"DAV:\"><D:lockscope><D:{scope}/></D:lockscope>\
         <D:locktype><D:write/></D:locktype><D:owner><D:href>mailto:ann@example.test</D:href></D:owner></D:lockinfo>"
    )
}

/// A `LOCK` of `path` with `scope` and the extra headers `headers`.
fn lock(client: &DavClient, path: &str, scope: &str, headers: &[(&str, &str)]) -> DavAnswer {
    let mut all = vec![("Content-Type", "application/xml; charset=utf-8")];
    all.extend_from_slice(headers);
    client.send("LOCK", path, &all, lockinfo(scope).as_bytes())
}

/// The token of the `Lock-Token` header of a LOCK answer, with no angle brackets.
fn token_of(answer: &DavAnswer) -> String {
    let header = answer.header("Lock-Token").unwrap_or_else(|| panic!("no Lock-Token: {}", shown(answer)));
    let token = header.trim().strip_prefix('<').and_then(|rest| rest.strip_suffix('>')).unwrap_or_else(|| panic!("{header}"));
    assert!(token.starts_with("urn:uuid:"), "{token}");
    token.to_string()
}

/// A `PUT` of `body` to `path` with the extra headers `headers`.
fn put(client: &DavClient, path: &str, headers: &[(&str, &str)], body: &[u8]) -> DavAnswer {
    client.send("PUT", path, headers, body)
}

/// The `If` header value of one untagged list with `token`.
fn if_token(token: &str) -> String {
    format!("(<{token}>)")
}

/// Asserts a 423 with `DAV:lock-token-submitted`.
fn assert_locked(answer: &DavAnswer, what: &str) {
    assert_eq!(answer.status, 423, "{what}: {}", shown(answer));
    assert!(answer.xml().contains("lock-token-submitted"), "{what}: {}", shown(answer));
}

/// L5 (spec 13.4; RFC 4918 section 7.3): a LOCK of the new name `Documents/new.doc` is 201 with a `Lock-Token` and
/// makes an empty file row. A PUT with no `If` is 423 `lock-token-submitted`; with `If: (<token>)` it is 204. An UNLOCK
/// is 204, and a PUT with no `If` is then 204.
#[test]
fn lock_null_makes_an_empty_file() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let path = format!("{}/new.doc", docs(&dav));
    let answer = lock(&client, &path, "exclusive", &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let token = token_of(&answer);
    assert!(answer.xml().contains(&token), "{}", shown(&answer));
    let file = client.send("GET", &path, &[], b"");
    assert_eq!(file.status, 200, "{}", shown(&file));
    assert!(file.body.is_empty(), "the row is an empty file");
    let rows = dav.sync_rows(&dav.seeded.ann, "drive/items");
    let row = rows.iter().find(|row| row["name"] == "new.doc").unwrap_or_else(|| panic!("no row new.doc: {rows:?}"));
    assert_eq!(row["parent"], dav.seeded.ann_root.as_str(), "{row}");
    assert_eq!(row["is_folder"], false, "{row}");

    assert_locked(&put(&client, &path, &[], b"no token"), "a PUT with no If");
    let answer = put(&client, &path, &[("If", &if_token(&token))], b"with the token");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let wrong = put(&client, &path, &[("If", "(<urn:uuid:00000000-0000-4000-8000-000000000000>)")], b"x");
    assert_eq!(wrong.status, 412, "a token of no lock: {}", shown(&wrong));

    let bad = client.send("UNLOCK", &path, &[], b"");
    assert_eq!(bad.status, 400, "an UNLOCK with no Lock-Token: {}", shown(&bad));
    let answer = client.send("UNLOCK", &path, &[("Lock-Token", &format!("<{token}>"))], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let answer = put(&client, &path, &[], b"after the unlock");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    assert_eq!(client.send("GET", &path, &[], b"").body, b"after the unlock");
}

/// L6 (RFC 4918 sections 15.8 and 15.10): a PROPFIND of a locked file gives `lockdiscovery` with the scope, the depth,
/// the owner, the timeout, the token and the lock root, and `supportedlock` with both scopes. An unlocked file has an
/// empty `lockdiscovery`.
#[test]
fn lockdiscovery_shows_the_lock() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let path = format!("{}/Shared/a.txt", docs(&dav));
    let answer = lock(&client, &path, "shared", &[("Depth", "0"), ("Timeout", "Second-120")]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let token = token_of(&answer);
    let body = "<?xml version=\"1.0\"?><D:propfind xmlns:D=\"DAV:\"><D:prop><D:lockdiscovery/><D:supportedlock/></D:prop></D:propfind>";
    let found = client.send("PROPFIND", &path, &[("Depth", "0")], body.as_bytes());
    assert_eq!(found.status, 207, "{}", shown(&found));
    let xml = found.xml();
    for part in [
        "<D:activelock>".to_string(),
        "<D:locktype><D:write/></D:locktype>".to_string(),
        "<D:lockscope><D:shared/></D:lockscope>".to_string(),
        "<D:depth>0</D:depth>".to_string(),
        "mailto:ann@example.test".to_string(),
        "<D:timeout>Second-120</D:timeout>".to_string(),
        format!("<D:locktoken><D:href>{token}</D:href></D:locktoken>"),
        format!("<D:lockroot><D:href>{path}</D:href></D:lockroot>"),
        "<D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype>".to_string(),
        "<D:lockscope><D:shared/></D:lockscope><D:locktype><D:write/></D:locktype>".to_string(),
    ] {
        assert!(xml.contains(&part), "{part} in {xml}");
    }
    let other = client.send("PROPFIND", &format!("{}/Shared/b.txt", docs(&dav)), &[("Depth", "0")], body.as_bytes());
    assert!(other.xml().contains("<D:lockdiscovery/>"), "{}", shown(&other));

    // The table holds the owner text of each lock: an owner over 4 KiB is 400.
    let long = format!(
        "<?xml version=\"1.0\"?><D:lockinfo xmlns:D=\"DAV:\"><D:lockscope><D:shared/></D:lockscope><D:locktype><D:write/></D:locktype>\
         <D:owner>{}</D:owner></D:lockinfo>",
        "x".repeat(4097)
    );
    let answer = client.send("LOCK", &format!("{}/Shared/b.txt", docs(&dav)), &[], long.as_bytes());
    assert_eq!(answer.status, 400, "{}", shown(&answer));
    assert!(answer.xml().contains("dav_lock_owner_too_large"), "{}", shown(&answer));
}

/// L7 (RFC 4918 section 7.4): a lock of depth infinity on `Documents/` makes a PUT of a new child, a MKCOL below it and a
/// DELETE of a file below it 423 without the token; with the token each passes. A LOCK of a child of another scope is
/// 423 `no-conflicting-lock`.
#[test]
fn a_folder_lock_binds_its_children() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let answer = lock(&client, &format!("{}/", docs(&dav)), "exclusive", &[("Depth", "infinity")]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let token = token_of(&answer);
    let with = if_token(&token);
    let new = format!("{}/new.txt", docs(&dav));
    assert_locked(&put(&client, &new, &[], b"x"), "a PUT of a new child");
    assert_locked(&client.send("MKCOL", &format!("{}/Shared/New/", docs(&dav)), &[], b""), "a MKCOL below");
    assert_locked(&client.send("DELETE", &format!("{}/Shared/c.pdf", docs(&dav)), &[], b""), "a DELETE below");
    let child = lock(&client, &format!("{}/Shared/b.txt", docs(&dav)), "shared", &[]);
    assert_eq!(child.status, 423, "{}", shown(&child));
    assert!(child.xml().contains("no-conflicting-lock"), "{}", shown(&child));

    assert_eq!(put(&client, &new, &[("If", &with)], b"x").status, 201);
    assert_eq!(client.send("MKCOL", &format!("{}/Shared/New/", docs(&dav)), &[("If", &with)], b"").status, 201);
    assert_eq!(client.send("DELETE", &format!("{}/Shared/c.pdf", docs(&dav)), &[("If", &with)], b"").status, 204);
}

/// L8 (spec 13.4): `Timeout: Infinite` gives `Timeout: Second-600` (`lockMaxDuration`) in the answer and in the body; a
/// shorter time keeps its value. A LOCK with no body and the token in `If` refreshes the lock: 200 with the maximum. A
/// refresh with a token of no lock is 412.
#[test]
fn the_timeout_header() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let path = format!("{}/Shared/a.txt", docs(&dav));
    let answer = lock(&client, &path, "exclusive", &[("Timeout", "Infinite, Second-4100000000")]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    assert_eq!(answer.header("Timeout"), Some("Second-600"), "{}", shown(&answer));
    assert!(answer.xml().contains("<D:timeout>Second-600</D:timeout>"), "{}", shown(&answer));
    let token = token_of(&answer);

    let short = lock(&client, &format!("{}/Shared/b.txt", docs(&dav)), "exclusive", &[("Timeout", "Second-30")]);
    assert_eq!(short.header("Timeout"), Some("Second-30"), "{}", shown(&short));

    let refresh = client.send("LOCK", &path, &[("If", &if_token(&token)), ("Timeout", "Infinite")], b"");
    assert_eq!(refresh.status, 200, "{}", shown(&refresh));
    assert_eq!(refresh.header("Timeout"), Some("Second-600"), "{}", shown(&refresh));
    assert!(refresh.xml().contains(&token), "{}", shown(&refresh));
    let wrong = client.send("LOCK", &path, &[("If", "(<urn:uuid:00000000-0000-4000-8000-000000000000>)")], b"");
    assert_eq!(wrong.status, 412, "{}", shown(&wrong));
}

/// L9 (RFC 4918 section 6.4: a lock token is bound to its user): Ann locks `Shared/a.txt`. Carl, a writer of `Shared`,
/// reaches the same row at his own path: his PUT is 423, also with Ann's token in `If`, and his LOCK is 423. Bob, a
/// reader, cannot LOCK (403). Ann's PUT with her token is 204.
#[test]
fn a_lock_binds_the_row_for_each_user() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let share = json!({ "id": test_id("carl-writes"), "item": seeded.shared_folder, "user": seeded.carl, "role": "writer" });
    let answer = dav.sync_write(&seeded.ann, json!([{ "op": "insert", "collection": "drive/shares", "row": share }]));
    assert!(answer["error"].is_null(), "{answer}");
    let ann = dav.client(ANN);
    let answer = lock(&ann, &format!("{}/Shared/a.txt", docs(&dav)), "exclusive", &[]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let token = token_of(&answer);

    let carl = dav.client(CARL);
    let carl_file = format!("/dav/files/{}/drive/Shared/a.txt", seeded.carl);
    assert_locked(&put(&carl, &carl_file, &[], b"carl"), "Carl's PUT");
    let answer = put(&carl, &carl_file, &[("If", &if_token(&token))], b"carl");
    assert_locked(&answer, "Carl's PUT with Ann's token");
    assert!(!answer.xml().contains(&seeded.ann), "the refusal names no path of Ann: {}", shown(&answer));
    let answer = lock(&carl, &carl_file, "exclusive", &[]);
    assert_eq!(answer.status, 423, "{}", shown(&answer));
    let answer = carl.send("UNLOCK", &carl_file, &[("Lock-Token", &format!("<{token}>"))], b"");
    assert_eq!(answer.status, 403, "Carl cannot unlock Ann's lock: {}", shown(&answer));

    let bob = dav.client(BOB);
    let answer = lock(&bob, &format!("/dav/files/{}/drive/Shared/b.txt", seeded.bob), "exclusive", &[]);
    assert_eq!(answer.status, 403, "a reader cannot lock: {}", shown(&answer));

    let answer = put(&ann, &format!("{}/Shared/a.txt", docs(&dav)), &[("If", &if_token(&token))], b"ann");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
}

/// L10 (RFC 4918 sections 7.5, 9.8.4 and 9.9.4): a lock on `Shared/b.txt` makes a PROPPATCH, a DELETE, a MOVE of it, and
/// a COPY onto it 423 without the token; a COPY of it to a new name passes (the source is not written). A MOVE with the
/// token passes and drops the lock: a PUT at the old name with no `If` is then 201. A DELETE with the token drops the
/// lock of `a.txt` in the same way.
#[test]
fn each_write_method_checks_the_lock() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let b = format!("{}/Shared/b.txt", docs(&dav));
    let token = token_of(&lock(&client, &b, "exclusive", &[]));
    let destination = |name: &str| format!("{}/Shared/{name}", docs(&dav));
    let patch = "<?xml version=\"1.0\"?><D:propertyupdate xmlns:D=\"DAV:\"><D:set><D:prop><x:color xmlns:x=\"urn:x\">red</x:color>\
                 </D:prop></D:set></D:propertyupdate>";
    assert_locked(&client.send("PROPPATCH", &b, &[], patch.as_bytes()), "a PROPPATCH");
    assert_locked(&client.send("DELETE", &b, &[], b""), "a DELETE");
    assert_locked(&client.send("MOVE", &b, &[("Destination", &destination("moved.txt"))], b""), "a MOVE");
    let a = format!("{}/Shared/a.txt", docs(&dav));
    assert_locked(&client.send("COPY", &a, &[("Destination", &b)], b""), "a COPY onto the locked file");
    let answer = client.send("COPY", &b, &[("Destination", &destination("copy.txt"))], b"");
    assert_eq!(answer.status, 201, "a COPY of the locked file: {}", shown(&answer));

    let answer = client.send("PROPPATCH", &b, &[("If", &if_token(&token))], patch.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let answer = client.send("MOVE", &b, &[("Destination", &destination("moved.txt")), ("If", &if_token(&token))], b"");
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let answer = put(&client, &b, &[], b"new b");
    assert_eq!(answer.status, 201, "the lock did not move with the file: {}", shown(&answer));
    let answer = put(&client, &destination("moved.txt"), &[], b"moved");
    assert_eq!(answer.status, 204, "the moved file has no lock: {}", shown(&answer));

    let a_token = token_of(&lock(&client, &a, "exclusive", &[]));
    let answer = client.send("DELETE", &a, &[("If", &if_token(&a_token))], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let answer = put(&client, &a, &[], b"new a");
    assert_eq!(answer.status, 201, "a DELETE drops the lock: {}", shown(&answer));
}

/// Gives Carl a `writer` share of `Documents/Shared`: his share root `/dav/files/<carl>/drive/Shared/`.
fn carl_writes(dav: &DavApp) {
    let seeded = &dav.seeded;
    let share = json!({ "id": test_id("carl-writes"), "item": seeded.shared_folder, "user": seeded.carl, "role": "writer" });
    let answer = dav.sync_write(&seeded.ann, json!([{ "op": "insert", "collection": "drive/shares", "row": share }]));
    assert!(answer["error"].is_null(), "{answer}");
}

/// L11 (fix round 1, I1; RFC 4918 sections 6 and 7: a lock is on the resource at each of its URLs): Ann's lock of depth
/// infinity on `Documents/` binds `Shared/a.txt` at Carl's share-root path: his PUT is 423 and his exclusive LOCK is 423,
/// and his PROPFIND shows the lock with no token. When Carl holds a lock on `a.txt` at his path, Ann's DELETE of
/// `Documents/` is 423, and so is her LOCK of depth infinity there.
#[test]
fn a_folder_lock_binds_a_share_root_of_another_user() {
    let dav = DavApp::start();
    carl_writes(&dav);
    let (ann, carl) = (dav.client(ANN), dav.client(CARL));
    let answer = lock(&ann, &format!("{}/", docs(&dav)), "exclusive", &[("Depth", "infinity")]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let ann_token = token_of(&answer);
    let carl_file = format!("/dav/files/{}/drive/Shared/a.txt", dav.seeded.carl);
    let answer = put(&carl, &carl_file, &[], b"carl");
    assert_locked(&answer, "Carl's PUT below Ann's folder lock");
    assert!(!answer.xml().contains(&dav.seeded.ann), "the refusal names no path of Ann: {}", shown(&answer));
    let answer = lock(&carl, &carl_file, "exclusive", &[]);
    assert_eq!(answer.status, 423, "{}", shown(&answer));
    let body = "<?xml version=\"1.0\"?><D:propfind xmlns:D=\"DAV:\"><D:prop><D:lockdiscovery/></D:prop></D:propfind>";
    let found = carl.send("PROPFIND", &carl_file, &[("Depth", "0")], body.as_bytes());
    assert!(found.xml().contains("<D:activelock>"), "{}", shown(&found));
    assert!(!found.xml().contains(&ann_token) && !found.xml().contains(&dav.seeded.ann), "{}", shown(&found));
    let answer = ann.send("UNLOCK", &format!("{}/", docs(&dav)), &[("Lock-Token", &format!("<{ann_token}>"))], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));

    let answer = lock(&carl, &carl_file, "exclusive", &[]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let answer = ann.send("DELETE", &format!("{}/", docs(&dav)), &[], b"");
    assert_locked(&answer, "Ann's DELETE above Carl's lock");
    let answer = lock(&ann, &format!("{}/", docs(&dav)), "shared", &[("Depth", "infinity")]);
    assert_eq!(answer.status, 423, "{}", shown(&answer));
    assert!(answer.xml().contains("no-conflicting-lock"), "{}", shown(&answer));
}

/// L12 (fix round 1, I2): two shared locks of Ann on `b.txt`: a PUT with one of the two tokens is 204.
#[test]
fn one_token_of_two_shared_locks() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let b = format!("{}/Shared/b.txt", docs(&dav));
    let first = token_of(&lock(&client, &b, "shared", &[]));
    let second = lock(&client, &b, "shared", &[]);
    assert_eq!(second.status, 200, "{}", shown(&second));
    assert_locked(&put(&client, &b, &[], b"x"), "a PUT with no token");
    let answer = put(&client, &b, &[("If", &if_token(&first))], b"x");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
}

/// L13 (fix round 1, I4): with `pkg.dav.maxLocksPerUser=2`, Ann's third lock is 503 `dav_user_locks_full`, also for a
/// new name (which then gets no row); Bob's first lock passes.
#[test]
fn each_user_has_a_lock_bound() {
    let dav = DavApp::start_with(&["pkg.dav.maxLocksPerUser=2"]);
    let client = dav.client(ANN);
    for name in ["a.txt", "b.txt"] {
        let answer = lock(&client, &format!("{}/Shared/{name}", docs(&dav)), "exclusive", &[]);
        assert_eq!(answer.status, 200, "{}", shown(&answer));
    }
    for path in [format!("{}/Shared/c.pdf", docs(&dav)), format!("{}/new.doc", docs(&dav))] {
        let answer = lock(&client, &path, "exclusive", &[]);
        assert_eq!(answer.status, 503, "{path}: {}", shown(&answer));
        assert!(answer.xml().contains("dav_user_locks_full"), "{}", shown(&answer));
    }
    assert_eq!(client.send("GET", &format!("{}/new.doc", docs(&dav)), &[], b"").status, 404, "no row for a refused lock");
    let answer = lock(&dav.client(BOB), &format!("/dav/files/{}/drive/Bob%20files/", dav.seeded.bob), "exclusive", &[]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
}

/// L14 (fix round 1, M3 and M7; RFC 4918 section 7.4): a lock of depth 0 on `Documents/Shared/` guards its members:
/// a MOVE and a COPY into it, a MOVE out of it (an unbind) and a LOCK of a new name in it are 423 with no token; with
/// the token each passes. A COPY with an entity tag of the target in a tagged list passes.
#[test]
fn a_folder_lock_guards_its_members() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let shared = format!("{}/Shared", docs(&dav));
    let answer = lock(&client, &format!("{shared}/"), "exclusive", &[("Depth", "0")]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let with = if_token(&token_of(&answer));
    assert_eq!(put(&client, &format!("{}/outside.txt", docs(&dav)), &[], b"o").status, 201);
    let outside = format!("{}/outside.txt", docs(&dav));
    let to = |name: &str| format!("{shared}/{name}");
    assert_locked(&client.send("MOVE", &outside, &[("Destination", &to("in.txt"))], b""), "a MOVE into the folder");
    assert_locked(&client.send("COPY", &outside, &[("Destination", &to("in.txt"))], b""), "a COPY into the folder");
    let out = format!("{}/out.txt", docs(&dav));
    assert_locked(&client.send("MOVE", &to("a.txt"), &[("Destination", &out)], b""), "a MOVE out of the folder");
    assert_locked(&lock(&client, &to("new.doc"), "exclusive", &[]), "a LOCK of a new name in the folder");

    // The token of the folder goes in a list tagged with the folder: an untagged list is about the request URI (RFC 4918
    // section 10.4), which is not the folder here.
    let untagged = client.send("COPY", &outside, &[("Destination", &to("in.txt")), ("If", &with)], b"");
    assert_eq!(untagged.status, 412, "an untagged token of the folder: {}", shown(&untagged));
    let with = format!("<{shared}/> {with}");
    assert_eq!(client.send("COPY", &outside, &[("Destination", &to("in.txt")), ("If", &with)], b"").status, 201);
    assert_eq!(client.send("MOVE", &to("a.txt"), &[("Destination", &out), ("If", &with)], b"").status, 201);
    assert_eq!(lock(&client, &to("new.doc"), "exclusive", &[("If", &with)]).status, 201);
    let etag = client.send("GET", &to("in.txt"), &[], b"").header("ETag").unwrap_or_default().to_string();
    let tagged = format!("<{}> ([{etag}]) {with}", to("in.txt"));
    let answer = client.send("COPY", &outside, &[("Destination", &to("in.txt")), ("If", &tagged)], b"");
    assert_eq!(answer.status, 204, "a tagged ETag of the target: {}", shown(&answer));
}

/// L20 (final review M2; RFC 4918 section 7.4): a `displayname` PROPPATCH renames, an unbind and a bind in the folder.
/// So a depth-0 lock on `Documents/Shared/` makes the rename of `Shared/a.txt` 423 with no token; with the token of the
/// folder in a list tagged with the folder it passes, and the file has the new name.
#[test]
fn a_folder_lock_guards_a_rename() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let shared = format!("{}/Shared", docs(&dav));
    let answer = lock(&client, &format!("{shared}/"), "exclusive", &[("Depth", "0")]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let with = format!("<{shared}/> {}", if_token(&token_of(&answer)));
    let rename = "<?xml version=\"1.0\"?><D:propertyupdate xmlns:D=\"DAV:\"><D:set><D:prop><D:displayname>renamed.txt\
                  </D:displayname></D:prop></D:set></D:propertyupdate>";
    let a = format!("{shared}/a.txt");
    assert_locked(&client.send("PROPPATCH", &a, &[], rename.as_bytes()), "a rename in the locked folder");
    let answer = client.send("PROPPATCH", &a, &[("If", &with)], rename.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert!(answer.xml().contains("200"), "{}", shown(&answer));
    let answer = client.send("GET", &format!("{shared}/renamed.txt"), &[], b"");
    assert_eq!(answer.status, 200, "the rename with the token: {}", shown(&answer));
}

/// The `reads` of each `dav_lock_walk` line of `method` in `lines`: the rows that the lock check of one request read
/// for the folder chains (a line of the test seams).
fn walk_reads(lines: &[serde_json::Value], method: &str) -> Vec<u64> {
    lines
        .iter()
        .filter(|line| line["fields"]["event"] == "dav_lock_walk" && line["fields"]["method"] == method)
        .map(|line| line["fields"]["reads"].as_u64().unwrap_or(u64::MAX))
        .collect()
}

/// L15 (fix round 2, N1): with Ann's lock of depth infinity on `Documents/`, a `Depth: 1` PROPFIND of `Shared/` with
/// `lockdiscovery` reads the chain of the folder one time (2 rows: `Shared` and `Documents`), not one chain for each
/// member; each member shows the lock. A PROPFIND with no `lockdiscovery` reads no row for locks.
#[test]
fn a_listing_reads_one_chain() {
    let (dav, log) = DavApp::start_logged(|_| {});
    let client = dav.client(ANN);
    let answer = lock(&client, &format!("{}/", docs(&dav)), "exclusive", &[("Depth", "infinity")]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let shared = format!("{}/Shared/", docs(&dav));
    let body = "<?xml version=\"1.0\"?><D:propfind xmlns:D=\"DAV:\"><D:prop><D:lockdiscovery/></D:prop></D:propfind>";
    let found = client.send("PROPFIND", &shared, &[("Depth", "1")], body.as_bytes());
    assert_eq!(found.status, 207, "{}", shown(&found));
    assert_eq!(found.xml().matches("<D:activelock>").count(), 4, "the folder and its 3 files: {}", shown(&found));
    let etags = "<?xml version=\"1.0\"?><D:propfind xmlns:D=\"DAV:\"><D:prop><D:getetag/></D:prop></D:propfind>";
    assert_eq!(client.send("PROPFIND", &shared, &[("Depth", "1")], etags.as_bytes()).status, 207);
    let lines = log.stop(dav);
    assert_eq!(walk_reads(&lines, "PROPFIND"), vec![2, 0], "one chain for the listing, none with no lockdiscovery");
}

/// L16 (fix round 2, N2): a lock of depth infinity on the root folder of Ann's entry binds Ann's rows at Carl's
/// share-root path: his PUT of `Shared/a.txt` is 423 and his exclusive LOCK there is 423. A new file at Carl's own root
/// is not below Ann's root: 201.
#[test]
fn an_entry_root_lock_binds_a_share_root() {
    let dav = DavApp::start();
    carl_writes(&dav);
    let (ann, carl) = (dav.client(ANN), dav.client(CARL));
    let answer = lock(&ann, &format!("/dav/files/{}/drive/", dav.seeded.ann), "exclusive", &[("Depth", "infinity")]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let carl_file = format!("/dav/files/{}/drive/Shared/a.txt", dav.seeded.carl);
    assert_locked(&put(&carl, &carl_file, &[], b"carl"), "Carl's PUT below Ann's root lock");
    let answer = lock(&carl, &carl_file, "exclusive", &[]);
    assert_eq!(answer.status, 423, "{}", shown(&answer));
    let answer = put(&carl, &format!("/dav/files/{}/drive/own.txt", dav.seeded.carl), &[], b"carl");
    assert_eq!(answer.status, 201, "Carl's own root: {}", shown(&answer));
}

/// Carl's path to the folder `Documents/Shared/<name>` (his share root), with a `/` at the end for a folder.
fn carl_shared(dav: &DavApp, name: &str) -> String {
    format!("/dav/files/{}/drive/Shared/{name}", dav.seeded.carl)
}

/// Carl makes `Shared/<folder>/` with `f.txt` in it, and locks `f.txt`: the token.
fn carl_locks_a_file(dav: &DavApp, folder: &str) -> String {
    let carl = dav.client(CARL);
    assert_eq!(carl.send("MKCOL", &carl_shared(dav, &format!("{folder}/")), &[], b"").status, 201);
    let file = carl_shared(dav, &format!("{folder}/f.txt"));
    assert_eq!(put(&carl, &file, &[], b"carl").status, 201);
    let answer = lock(&carl, &file, "exclusive", &[]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    token_of(&answer)
}

/// L17 (fix round 3, N4): with `maxTreeItems=5`, Carl holds locks on `f.txt` in three folders below `Shared`. Each lock
/// stores its chain at LOCK time (3 rows, below the bound). Ann's DELETE of an unrelated folder `Documents/Other/` reads
/// no row for Carl's locks and is 204, not 503. Her DELETE of `Documents/` sees Carl's locks through their chains: 423.
#[test]
fn the_locks_of_another_user_cost_a_deep_write_no_read() {
    let dav = DavApp::start_with(&["pkg.dav.maxTreeItems=5"]);
    carl_writes(&dav);
    for folder in ["x1", "x2", "x3"] {
        carl_locks_a_file(&dav, folder);
    }
    let ann = dav.client(ANN);
    let other = format!("{}/Other/", docs(&dav));
    assert_eq!(ann.send("MKCOL", &other, &[], b"").status, 201);
    let answer = ann.send("DELETE", &other, &[], b"");
    assert_eq!(answer.status, 204, "an unrelated folder: {}", shown(&answer));
    assert_locked(&ann.send("DELETE", &format!("{}/", docs(&dav)), &[], b""), "Ann's DELETE above Carl's locks");
}

/// L18 (fix round 3, N4): with Carl's lock of depth infinity on `Shared/x1/`, the lock check of Ann's MKCOL and DELETE of
/// `Documents/Other/` reads one row each (the chain above `Other`: `Documents`), and no row for Carl's lock.
#[test]
fn a_deep_write_reads_only_its_own_chain() {
    let (dav, log) = DavApp::start_logged(|_| {});
    carl_writes(&dav);
    let carl = dav.client(CARL);
    assert_eq!(carl.send("MKCOL", &carl_shared(&dav, "x1/"), &[], b"").status, 201);
    let answer = lock(&carl, &carl_shared(&dav, "x1/"), "exclusive", &[("Depth", "infinity")]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let ann = dav.client(ANN);
    let other = format!("{}/Other/", docs(&dav));
    assert_eq!(ann.send("MKCOL", &other, &[], b"").status, 201);
    assert_eq!(ann.send("DELETE", &other, &[], b"").status, 204);
    let lines = log.stop(dav);
    let target = format!("/files/{}/drive/Documents/Other", Seeded::ids().ann);
    let reads: Vec<u64> = lines
        .iter()
        .filter(|line| line["fields"]["event"] == "dav_lock_walk" && line["fields"]["target"] == target.as_str())
        .map(|line| line["fields"]["reads"].as_u64().unwrap_or(u64::MAX))
        .collect();
    assert_eq!(reads, vec![1, 1], "the MKCOL and the DELETE read only the chain above Other");
}

/// L19 (fix round 4, I6; RFC 4918 section 7.5: a MOVE does not move a write lock with its resource): Ann and Carl hold
/// shared locks on `Shared/a.txt`, Ann at her path and Carl at his share-root path. Ann moves `Documents/Shared/` into
/// `Documents/Dest/` (also shared with Carl) with her token. Both locks are dropped: Ann's by its path, and Carl's (at a
/// path that is not below the source) by its stored chain. So a PUT with no token is 204 for each of them (Carl's at
/// `Dest/Shared/a.txt`: `Shared` is no longer a root of his, because its folder is shared with him). A new lock of
/// Ann at the new path gets the chain of the new place: Carl's DELETE of `Dest/` at his share-root path is then 423.
#[test]
fn a_move_drops_the_locks_below_it() {
    let dav = DavApp::start();
    carl_writes(&dav);
    let (ann, carl) = (dav.client(ANN), dav.client(CARL));
    let dest = format!("{}/Dest", docs(&dav));
    assert_eq!(ann.send("MKCOL", &format!("{dest}/"), &[], b"").status, 201);
    let rows = dav.sync_rows(&dav.seeded.ann, "drive/items");
    let dest_id = rows.iter().find(|row| row["name"] == "Dest").and_then(|row| row["id"].as_str()).unwrap_or_else(|| panic!("{rows:?}"));
    let share = json!({ "id": test_id("carl-dest"), "item": dest_id, "user": dav.seeded.carl, "role": "writer" });
    let answer = dav.sync_write(&dav.seeded.ann, json!([{ "op": "insert", "collection": "drive/shares", "row": share }]));
    assert!(answer["error"].is_null(), "{answer}");
    let ann_file = format!("{}/Shared/a.txt", docs(&dav));
    let token = token_of(&lock(&ann, &ann_file, "shared", &[]));
    let carl_file = carl_shared(&dav, "a.txt");
    let answer = lock(&carl, &carl_file, "shared", &[]);
    assert_eq!(answer.status, 200, "Carl's shared lock: {}", shown(&answer));
    // The token of the lock below the moved folder goes in a list tagged with the file (RFC 4918 section 10.4).
    let tagged = format!("<{ann_file}> {}", if_token(&token));
    let source = format!("{}/Shared/", docs(&dav));
    let answer = ann.send("MOVE", &source, &[("Destination", &format!("{dest}/Shared/")), ("If", &tagged)], b"");
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let moved = format!("{dest}/Shared/a.txt");
    let answer = put(&ann, &moved, &[], b"x");
    assert_eq!(answer.status, 204, "Ann's PUT with no token: {}", shown(&answer));
    let carl_dest = format!("/dav/files/{}/drive/Dest", dav.seeded.carl);
    let answer = put(&carl, &format!("{carl_dest}/Shared/a.txt"), &[], b"y");
    assert_eq!(answer.status, 204, "Carl's PUT with no token: {}", shown(&answer));
    let answer = lock(&ann, &moved, "exclusive", &[]);
    assert_eq!(answer.status, 200, "a new lock at the new path: {}", shown(&answer));
    assert_locked(&carl.send("DELETE", &format!("{carl_dest}/"), &[], b""), "Carl's DELETE of the new parent");
}
