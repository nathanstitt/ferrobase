//! The CardDAV reports: `addressbook-query`, `addressbook-multiget`, `sync-collection` of an address book and its
//! `getctag` (plan dav-4, Task 4, P1-P11; DAV spec 15, 17; RFC 6352 8.6, 8.7; RFC 6578; plan rulings 9, 10, R-C1; plan
//! dav-3 rulings T9-A, T9c-A, FR-1; S1, S3, S6, S16). Each `.vcf` input is a file in
//! `crates/ferrobase-pkg-dav/tests/fixtures/vcard/` or a seed card of `example/packages/contacts/seed-assets/`.
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on an answer or a frame of a sync socket. No password and
//! no `Authorization` header goes into a failure message: each assert names a status, a header of the answer or a body
//! of the answer.
#![cfg(unix)]
use crate::dav_support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use dav_support::report::{response_blocks, responses, responses_with_status};
use dav_support::{DavAnswer, DavApp, DavClient};
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";
const OK: &str = "HTTP/1.1 200 OK";
const NOT_FOUND: &str = "HTTP/1.1 404 Not Found";

/// The namespaces of each request body of this file.
const NAMESPACES: &str = r#"xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav" xmlns:CS="http://calendarserver.org/ns/""#;

/// The bytes of the fixture `dir/name` of the card tests.
fn fixture(dir: &str, name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-pkg-dav/tests/fixtures/vcard").join(dir).join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.replace("\r\n", "\n").replace('\n', "\r\n").into_bytes()
}

fn shown(answer: &DavAnswer) -> String {
    format!("{} {}", answer.status, answer.xml())
}

/// The path of the book `book` of the home of `user`.
fn book(user: &str, book: &str) -> String {
    format!("/dav/card/{user}/contacts/{book}/")
}

/// The path of the card `name` in the book `book` of the home of `user`.
fn card(user: &str, book: &str, name: &str) -> String {
    format!("/dav/card/{user}/contacts/{book}/{name}")
}

fn put(client: &DavClient, path: &str, body: &[u8]) {
    let answer = client.send("PUT", path, &[("Content-Type", "text/vcard; charset=utf-8")], body);
    assert_eq!(answer.status, 201, "PUT {path}: {}", shown(&answer));
}

/// An `addressbook-query` of `path` with `Depth: depth`, the inner XML `prop` of `D:prop` and the body part `rest` (the
/// filter and the limit).
fn query_at(client: &DavClient, path: &str, depth: &str, prop: &str, rest: &str) -> DavAnswer {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><C:addressbook-query {NAMESPACES}><D:prop>{prop}</D:prop>{rest}</C:addressbook-query>"#
    );
    client.send("REPORT", path, &[("Content-Type", "application/xml"), ("Depth", depth)], body.as_bytes())
}

/// A query of `path` (`Depth: 1`) for `getetag` and `address-data` with the inner XML `filter` of `C:filter`.
fn query(client: &DavClient, path: &str, filter: &str) -> DavAnswer {
    query_at(client, path, "1", "<D:getetag/><C:address-data/>", &format!("<C:filter>{filter}</C:filter>"))
}

/// A `prop-filter` of `name` with one `text-match` of `value` and the attributes `attrs`.
fn text_filter(name: &str, attrs: &str, value: &str) -> String {
    format!(r#"<C:prop-filter name="{name}"><C:text-match{attrs}>{value}</C:text-match></C:prop-filter>"#)
}

/// An `addressbook-multiget` of `path` with the inner XML `prop` of `D:prop` and the hrefs `hrefs`.
fn multiget(client: &DavClient, path: &str, prop: &str, hrefs: &[String]) -> DavAnswer {
    let hrefs: String = hrefs.iter().map(|href| format!("<D:href>{href}</D:href>")).collect();
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><C:addressbook-multiget {NAMESPACES}><D:prop>{prop}</D:prop>{hrefs}</C:addressbook-multiget>"#
    );
    client.send("REPORT", path, &[("Content-Type", "application/xml"), ("Depth", "1")], body.as_bytes())
}

/// A `sync-collection` REPORT of `path` with `token` (none: a first sync) for `getetag` and `address-data`.
fn report(client: &DavClient, path: &str, token: Option<&str>) -> DavAnswer {
    let token = token.map_or_else(|| "<D:sync-token/>".to_string(), |token| format!("<D:sync-token>{token}</D:sync-token>"));
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:sync-collection {NAMESPACES}>{token}<D:sync-level>1</D:sync-level><D:prop><D:getetag/><C:address-data/></D:prop></D:sync-collection>"#
    );
    client.send("REPORT", path, &[("Content-Type", "application/xml"), ("Depth", "0")], body.as_bytes())
}

/// One member of a sync answer: its status, its `getetag` and its `address-data`.
type Member = (String, Option<String>, Option<String>);

/// A sync of `path` that must answer 207: its members by href and its new token.
fn sync(client: &DavClient, path: &str, token: Option<&str>) -> (BTreeMap<String, Member>, String) {
    let answer = report(client, path, token);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    (responses_with_status(&answer), token_of(&answer.xml()))
}

/// The statuses of `members`.
fn statuses(members: &BTreeMap<String, Member>) -> BTreeMap<String, String> {
    members.iter().map(|(href, (status, _, _))| (href.clone(), status.clone())).collect()
}

/// The `sync-token` of a multistatus.
fn token_of(xml: &str) -> String {
    let token = xml.split("<D:sync-token>").nth(1).and_then(|rest| rest.split("</D:sync-token>").next());
    token.unwrap_or_else(|| panic!("no sync-token in {xml}")).to_string()
}

/// The `getctag` and the `sync-token` property of the book `path`, read by PROPFIND `Depth: 0`.
fn values(client: &DavClient, path: &str) -> (String, String) {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:propfind {NAMESPACES}><D:prop><CS:getctag/><D:sync-token/></D:prop></D:propfind>"#
    );
    let answer = client.send("PROPFIND", path, &[("Depth", "0"), ("Content-Type", "application/xml")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    let text = |open: &str, close: &str| xml.split(open).nth(1).and_then(|rest| rest.split(close).next()).map(str::to_string);
    let token = text("<D:sync-token>", "</D:sync-token>").unwrap_or_else(|| panic!("no sync-token: {xml}"));
    assert!(token.starts_with("urn:ferrobase:dav:sync:"), "not a sync-token: {xml}");
    (text("<CS:getctag>", "</CS:getctag>").unwrap_or_else(|| panic!("no getctag: {xml}")), token)
}

/// The `getctag` of the book `path`, read by PROPFIND `Depth: 0`; the `sync-token` property must be there too.
fn ctag(client: &DavClient, path: &str) -> String {
    values(client, path).0
}

/// One step of the as-user values (Task 4b): the `getctag` and the `sync-token` property of `path` for `client` before and
/// after `change`. Both move when `moves`, else both stay. Then a sync from the property token before the change gives
/// the statuses of its members, and its token is the property token after it (a client that compares them is done).
fn as_user_step(client: &DavClient, path: &str, what: &str, moves: bool, change: impl FnOnce()) -> BTreeMap<String, String> {
    let before = values(client, path);
    change();
    let after = values(client, path);
    if moves {
        assert!(after.0 != before.0 && after.1 != before.1, "{what}: the ctag and the token move: {before:?} {after:?}");
    } else {
        assert_eq!(after, before, "{what}: the ctag and the token stay");
        // A page counts only the changes that the user sees (Task 4b fix round 1, I1): no cut page names a hidden change.
        let token = &before.1;
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><D:sync-collection {NAMESPACES}><D:sync-token>{token}</D:sync-token><D:sync-level>1</D:sync-level><D:limit><D:nresults>1</D:nresults></D:limit><D:prop><D:getetag/></D:prop></D:sync-collection>"#
        );
        let answer = client.send("REPORT", path, &[("Content-Type", "application/xml"), ("Depth", "0")], body.as_bytes());
        assert_eq!(answer.status, 207, "{}", shown(&answer));
        assert_eq!(token_of(&answer.xml()), after.1, "{what}: the token of a sync with nresults 1");
    }
    let (members, token) = sync(client, path, Some(&before.1));
    assert_eq!(token, values(client, path).1, "{what}: the token of the sync is the sync-token property");
    statuses(&members)
}

/// The GET answer of each of `hrefs` as a REPORT gives it: its ETag and its body (an XML reader changes CRLF to LF).
fn gets(client: &DavClient, hrefs: &[String]) -> BTreeMap<String, (Option<String>, Option<String>)> {
    hrefs
        .iter()
        .map(|href| {
            let get = client.send("GET", href, &[], b"");
            assert_eq!(get.status, 200, "GET {href}: {}", shown(&get));
            let text = String::from_utf8(get.body.clone()).unwrap_or_default().replace("\r\n", "\n");
            (href.clone(), (get.header("etag").map(str::to_string), Some(text)))
        })
        .collect()
}

/// `responses` with each data in LF form.
fn lf_responses(answer: &DavAnswer) -> BTreeMap<String, (Option<String>, Option<String>)> {
    responses(answer).into_iter().map(|(href, (etag, data))| (href, (etag, data.map(|data| data.replace("\r\n", "\n"))))).collect()
}

/// A web write of `ops` by `user`, which must pass.
fn web_write(dav: &DavApp, user: &str, ops: Value) {
    let answer = dav.sync_write(user, ops);
    assert!(answer["error"].is_null(), "the web write failed: {answer}");
}

/// A web-made card (no raw text) of `book` with the id `test_id(key)` and the full name `name`.
fn web_card(book: &str, key: &str, name: &str) -> Value {
    json!({
        "id": test_id(key), "book": book, "uid": format!("{key}@example.test"), "full_name": name,
        "email": format!("{key}@example.test"), "kind": "individual",
    })
}

/// The 404 responses of `answer` with their hrefs replaced by `HREF`: the same bytes for each kind of missing card (S3).
fn not_found_blocks(answer: &DavAnswer, hrefs: &[String]) -> Vec<String> {
    let blocks = response_blocks(answer);
    hrefs
        .iter()
        .map(|href| {
            let tag = format!("<D:href>{href}</D:href>");
            let block =
                blocks.iter().find(|block| block.contains(&tag)).unwrap_or_else(|| panic!("no response of {href}: {}", shown(answer)));
            block.replace(&tag, "<D:href>HREF</D:href>")
        })
        .collect()
}

/// P1 (spec 15; RFC 6352 8.6; ruling 9, R-C1): a query on the name gives the matching cards of the book only, each with
/// the ETag and the bytes of its GET. A `contains` with no collation (`i;unicode-casemap`) matches without case; an
/// `equals` in `i;octet` matches the exact name only, also for a web-made card whose name is built from its given and
/// family names (no `fullName` value). `Depth: 0` queries the book itself: an empty 207.
#[test]
fn a_query_on_the_name() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = book(ann, &seeded.ann_book);
    let apple = card(ann, &seeded.ann_book, "apple-card.vcf");
    let answer = query(&client, &path, &text_filter("FN", "", "APPLESEED"));
    assert_eq!(lf_responses(&answer), gets(&client, std::slice::from_ref(&apple)), "{}", shown(&answer));

    let octet = r#" collation="i;octet" match-type="equals""#;
    let petra = card(ann, &seeded.ann_book, "card-pref.vcf");
    let answer = query(&client, &path, &text_filter("FN", octet, "Petra Prefer"));
    assert_eq!(lf_responses(&answer), gets(&client, std::slice::from_ref(&petra)), "{}", shown(&answer));
    let answer = query(&client, &path, &text_filter("FN", octet, "petra prefer"));
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert!(responses(&answer).is_empty(), "{}", shown(&answer));

    let row = json!({
        "id": test_id("p1-web"), "book": seeded.ann_book, "uid": "p1-web@example.test", "given_name": "Gina",
        "family_name": "Given", "kind": "individual",
    });
    web_write(&dav, ann, json!([{ "op": "insert", "collection": "contacts/cards", "row": row }]));
    let web = card(ann, &seeded.ann_book, &format!("{}.vcf", test_id("p1-web")));
    let answer = query(&client, &path, &text_filter("FN", octet, "Gina Given"));
    assert_eq!(lf_responses(&answer), gets(&client, std::slice::from_ref(&web)), "{}", shown(&answer));

    let zero = query_at(&client, &path, "0", "<D:getetag/>", &format!("<C:filter>{}</C:filter>", text_filter("FN", "", "a")));
    assert_eq!(zero.status, 207, "{}", shown(&zero));
    assert!(!zero.xml().contains("<D:response>"), "{}", shown(&zero));
    assert_eq!(responses(&query(&client, &path, &text_filter("FN", "", "a"))).len(), 4, "the twin: Depth 1");
}

/// P2 (Review Focus 4; ruling 9): the index holds only the preferred email, so a query on an email reads the text: a
/// `contains` of the third (not preferred) email of the seed card `card-pref` finds it, and so does an `equals` of its
/// first email; Apple's work email finds the Apple card.
#[test]
fn a_query_on_a_second_email() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = book(ann, &seeded.ann_book);
    let petra = card(ann, &seeded.ann_book, "card-pref.vcf");
    let apple = card(ann, &seeded.ann_book, "apple-card.vcf");
    let found = |filter: &str| -> BTreeSet<String> {
        let answer = query(&client, &path, filter);
        responses(&answer).into_keys().collect()
    };
    assert_eq!(found(&text_filter("EMAIL", "", "petra.old")), BTreeSet::from([petra.clone()]));
    assert_eq!(found(&text_filter("EMAIL", r#" match-type="equals""#, "petra.work@example.test")), BTreeSet::from([petra.clone()]));
    assert_eq!(found(&text_filter("EMAIL", "", "johnny.work")), BTreeSet::from([apple]));
    assert_eq!(found(&text_filter("EMAIL", "", "PETRA@")), BTreeSet::from([petra]), "the twin: the preferred email");
}

/// P3 (Review Focus 4; ruling 10; RFC 6352 8.6.1): a query with `limit` 2 over five matches gives two cards and the 507
/// `number-of-matches-within-limits` response of the book; a `limit` of 5 gives the five cards and no 507.
#[test]
fn the_limit_is_507() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    put(&client, &card(ann, &seeded.ann_book, "new.vcf"), &fixture("put", "p01-new.vcf"));
    let path = book(ann, &seeded.ann_book);
    let limited = |count: usize| {
        let rest = format!(r#"<C:filter><C:prop-filter name="UID"/></C:filter><C:limit><C:nresults>{count}</C:nresults></C:limit>"#);
        query_at(&client, &path, "1", "<D:getetag/>", &rest)
    };
    let two = limited(2);
    let found = responses_with_status(&two);
    assert_eq!(found.len(), 3, "{}", shown(&two));
    assert_eq!(found.get(&path).map(|(status, ..)| status.as_str()), Some("HTTP/1.1 507 Insufficient Storage"), "{}", shown(&two));
    assert!(two.xml().contains("number-of-matches-within-limits"), "{}", shown(&two));
    let blocks = response_blocks(&two);
    assert!(blocks.last().is_some_and(|last| last.contains(&format!("<D:href>{path}</D:href>"))), "the 507 is last: {}", shown(&two));
    let five = limited(5);
    let found = responses_with_status(&five);
    assert_eq!(found.len(), 5, "{}", shown(&five));
    assert!(found.values().all(|(status, etag, _)| status == OK && etag.is_some()), "{}", shown(&five));
    assert!(!five.xml().contains("HTTP/1.1 507 "), "{}", shown(&five));
}

/// An edit for [`DavApp::start_edited`]: the read rule of `contacts/cards` hides each card whose full name is `Hidden`,
/// from each user.
fn hide_named(app: &Path) {
    hide_named_with(app, "");
}

/// An edit for [`DavApp::start_edited`]: as [`hide_named`], but the owner of the book reads the card, so the owner can
/// change it while it stays hidden from each member.
fn hide_named_from_members(app: &Path) {
    hide_named_with(app, ", exists(books, (book) => and(eq(book.id, card.book), eq(book.owner, user.id)))");
}

/// The edit of [`hide_named`], with `shown` (a rule text that starts with a comma, or empty): a further term that lets a
/// user read a `Hidden` card.
fn hide_named_with(app: &Path, shown: &str) {
    dav_support::hide_hidden(app, "contacts", "card", "full_name", "create: (card)", shown);
}

/// P4 (Review Focus 3; S1, S3, S6): Bob, a reader of Ann's `Shared`, sends a multiget on `Shared` that names its card,
/// a card of Ann's private book (at his path and at Ann's path), a name that `Shared` does not have, a card that the read
/// rule hides from him and a soft-deleted card: 200 with the data of the first, and 404 with no data and the same bytes
/// for each other.
#[test]
fn multiget_hides_what_the_user_cannot_read() {
    let dav = DavApp::start_edited(hide_named, &[]);
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let ann_client = dav.client(ANN);
    put(&ann_client, &card(ann, &seeded.shared_book, "hidden.vcf"), &fixture("put", "h03-hidden.vcf"));
    put(&ann_client, &card(ann, &seeded.shared_book, "gone.vcf"), &fixture("put", "p01-new.vcf"));
    let rows = dav.sync_rows(ann, "contacts/cards");
    let gone = rows.iter().find(|row| row["dav_name"] == "gone.vcf").and_then(|row| row["id"].as_str()).unwrap_or_default().to_string();
    web_write(
        &dav,
        ann,
        json!([{ "op": "update", "collection": "contacts/cards", "id": gone, "set": { "deleted_at": 1_700_000_000_000_i64 } }]),
    );

    let client = dav.client(BOB);
    let shown_href = card(bob, &seeded.shared_book, "shared-card.vcf");
    let hidden = [
        card(bob, &seeded.ann_book, "card-pref.vcf"),
        card(ann, &seeded.ann_book, "card-pref.vcf"),
        card(bob, &seeded.shared_book, "card-pref.vcf"),
        card(bob, &seeded.shared_book, "hidden.vcf"),
        card(bob, &seeded.shared_book, "gone.vcf"),
    ];
    let mut hrefs = vec![shown_href.clone()];
    hrefs.extend(hidden.iter().cloned());
    let answer = multiget(&client, &book(bob, &seeded.shared_book), "<D:getetag/><C:address-data/>", &hrefs);
    let found = responses_with_status(&answer);
    assert_eq!(found.len(), hrefs.len(), "{}", shown(&answer));
    let (status, etag, data) = found.get(&shown_href).cloned().unwrap_or_else(|| panic!("{}", shown(&answer)));
    assert_eq!(status, OK, "{}", shown(&answer));
    assert!(etag.is_some() && data.is_some_and(|data| data.contains("FN:Sam Shared")), "{}", shown(&answer));
    for href in &hidden {
        assert_eq!(found.get(href).cloned(), Some((NOT_FOUND.to_string(), None, None)), "{href}: {}", shown(&answer));
    }
    let blocks = not_found_blocks(&answer, &hidden);
    assert!(blocks.iter().all(|block| *block == blocks[0]), "{blocks:?}");
    let xml = answer.xml();
    assert!(!xml.contains("Petra") && !xml.contains("Hidden") && !xml.contains("Pia"), "{}", shown(&answer));
}

/// P5 (B2, R-C1): the data core has no text operator, so `%` and `_` of a `text-match` are literal text: a `contains` of
/// `50%_off` finds only the card whose FN holds that text, not the card `50xxoff`; so does an `equals` in `i;octet`.
#[test]
fn percent_and_underscore_are_literal() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let percent = card(ann, &seeded.ann_book, "percent.vcf");
    put(&client, &percent, &fixture("report", "r01-percent.vcf"));
    put(&client, &card(ann, &seeded.ann_book, "wild.vcf"), &fixture("report", "r02-wild.vcf"));
    let path = book(ann, &seeded.ann_book);
    let answer = query(&client, &path, &text_filter("FN", "", "50%_off"));
    assert_eq!(lf_responses(&answer), gets(&client, std::slice::from_ref(&percent)), "{}", shown(&answer));
    let answer = query(&client, &path, &text_filter("FN", r#" collation="i;octet" match-type="equals""#, "Sale 50%_off now"));
    assert_eq!(responses(&answer).into_keys().collect::<Vec<_>>(), [percent], "{}", shown(&answer));
    let answer = query(&client, &path, &text_filter("FN", "", "50xxoff"));
    assert_eq!(responses(&answer).len(), 1, "the twin: {}", shown(&answer));
}

/// P9 (fix round 1, I1): a query never misses a matching card. A card with two FN lines is found by an `equals` in
/// `i;octet` on its second FN, which the `fullName` column does not hold. The twin: the first FN finds it too.
#[test]
fn a_query_finds_the_second_name_of_a_card() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let two = card(ann, &seeded.ann_book, "two-names.vcf");
    put(&client, &two, &fixture("report", "r03-two-names.vcf"));
    let path = book(ann, &seeded.ann_book);
    let octet = r#" collation="i;octet" match-type="equals""#;
    let answer = query(&client, &path, &text_filter("FN", octet, "Annie Two"));
    assert_eq!(lf_responses(&answer), gets(&client, std::slice::from_ref(&two)), "{}", shown(&answer));
    let answer = query(&client, &path, &text_filter("FN", octet, "Ann A"));
    assert_eq!(lf_responses(&answer), gets(&client, std::slice::from_ref(&two)), "the twin: {}", shown(&answer));
}

/// The query of `path` for each card with a UID, with `limit` `count`.
fn uid_query_limited(client: &DavClient, path: &str, count: usize) -> DavAnswer {
    let rest = format!(r#"<C:filter><C:prop-filter name="UID"/></C:filter><C:limit><C:nresults>{count}</C:nresults></C:limit>"#);
    query_at(client, path, "1", "<D:getetag/>", &rest)
}

/// P10 (fix round 1, M1; S1): a card that the user cannot read is no match for the `limit`. Bob's query of `Shared`
/// with `limit` 1 matches its card and a hidden card: one response and no 507. The twin: a second card that Bob reads
/// gives the 507.
#[test]
fn a_hidden_card_is_no_match_for_the_limit() {
    let dav = DavApp::start_edited(hide_named, &[]);
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let ann_client = dav.client(ANN);
    put(&ann_client, &card(ann, &seeded.shared_book, "hidden.vcf"), &fixture("put", "h03-hidden.vcf"));
    let client = dav.client(BOB);
    let path = book(bob, &seeded.shared_book);
    let one = uid_query_limited(&client, &path, 1);
    let found: BTreeMap<String, String> = responses_with_status(&one).into_iter().map(|(href, (status, ..))| (href, status)).collect();
    let want = BTreeMap::from([(card(bob, &seeded.shared_book, "shared-card.vcf"), OK.to_string())]);
    assert_eq!(found, want, "{}", shown(&one));
    assert!(!one.xml().contains("HTTP/1.1 507 ") && !one.xml().contains("Hidden"), "{}", shown(&one));

    put(&ann_client, &card(ann, &seeded.shared_book, "added.vcf"), &fixture("put", "p01-new.vcf"));
    let twin = uid_query_limited(&client, &path, 1);
    let found = responses_with_status(&twin);
    assert_eq!(found.get(&path).map(|(status, ..)| status.as_str()), Some("HTTP/1.1 507 Insufficient Storage"), "{}", shown(&twin));
}

/// P11 (fix round 1, M1; S1): a change of a card that the user cannot read gives Bob's sync of `Shared` an empty diff.
/// Ann, the owner, reads the hidden card and changes it ([`hide_named_from_members`]; with [`hide_named`] no user could
/// change it). The twin: a change of the card that Bob reads is in the next diff.
#[test]
fn a_change_of_a_hidden_card_is_no_change_for_the_sync() {
    let dav = DavApp::start_edited(hide_named_from_members, &[]);
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let ann_client = dav.client(ANN);
    put(&ann_client, &card(ann, &seeded.shared_book, "hidden.vcf"), &fixture("put", "h03-hidden.vcf"));
    let client = dav.client(BOB);
    let path = book(bob, &seeded.shared_book);
    let (members, token) = sync(&client, &path, None);
    assert_eq!(statuses(&members), BTreeMap::from([(card(bob, &seeded.shared_book, "shared-card.vcf"), OK.to_string())]));

    let rows = dav.sync_rows(ann, "contacts/cards");
    let id_of = |name: &str| {
        let row = rows.iter().find(|row| row["dav_name"] == name);
        row.and_then(|row| row["id"].as_str()).unwrap_or_default().to_string()
    };
    let note = |id: String, text: &str| json!([{ "op": "update", "collection": "contacts/cards", "id": id, "set": { "note": text } }]);
    web_write(&dav, ann, note(id_of("hidden.vcf"), "changed"));
    let (members, token) = sync(&client, &path, Some(&token));
    assert!(members.is_empty(), "{members:?}");

    web_write(&dav, ann, note(id_of("shared-card.vcf"), "changed"));
    let (members, _) = sync(&client, &path, Some(&token));
    let want = BTreeMap::from([(card(bob, &seeded.shared_book, "shared-card.vcf"), OK.to_string())]);
    assert_eq!(statuses(&members), want, "the twin");
}

/// P12 (Task 4b; spec 17.3; S1): Bob's `getctag` and `sync-token` of Ann's `Shared` are computed as Bob. They stay after
/// an add, a change, a delete and a move out of a card that he cannot read (Ann, the owner, reads it), and a sync from
/// the token gives no member (the red of a sync that reads with full authority is the change step). They move after a
/// change of a card that he reads, after a card that he saw becomes hidden and readable again, and after a delete and a
/// move out of a card that he saw; a sync from the token of the property before each change gives that change.
#[test]
fn the_ctag_and_the_token_of_a_book_are_the_users() {
    let dav = DavApp::start_edited(hide_named_from_members, &[]);
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let (ann_client, client) = (dav.client(ANN), dav.client(BOB));
    let path = book(bob, &seeded.shared_book);
    let want = |entries: &[(&str, &str)]| -> BTreeMap<String, String> {
        entries.iter().map(|(name, status)| (card(bob, &seeded.shared_book, name), (*status).to_string())).collect()
    };
    let (members, _) = sync(&client, &path, None);
    assert_eq!(statuses(&members), want(&[("shared-card.vcf", OK)]));
    let seen = || put(&ann_client, &card(ann, &seeded.shared_book, "seen.vcf"), &fixture("put", "p01-new.vcf"));
    assert_eq!(as_user_step(&client, &path, "a new card", true, seen), want(&[("seen.vcf", OK)]));

    let insert = |key: &str| json!({ "op": "insert", "collection": "contacts/cards", "row": web_card(&seeded.shared_book, key, "Hidden") });
    // Two commits: a sync with `nresults` 1 would cut after the first one if it counted the hidden changes.
    let hidden = || {
        web_write(&dav, ann, json!([insert("p12-a")]));
        web_write(&dav, ann, json!([insert("p12-b")]));
    };
    assert_eq!(as_user_step(&client, &path, "an add of hidden cards", false, hidden), BTreeMap::new());
    let set = |key: &str, set: Value| json!([{ "op": "update", "collection": "contacts/cards", "id": key, "set": set }]);
    let change = || web_write(&dav, ann, set(&test_id("p12-a"), json!({ "note": "changed" })));
    assert_eq!(as_user_step(&client, &path, "a change of a hidden card", false, change), BTreeMap::new());
    let delete = || web_write(&dav, ann, json!([{ "op": "delete", "collection": "contacts/cards", "id": test_id("p12-a") }]));
    assert_eq!(as_user_step(&client, &path, "a delete of a hidden card", false, delete), BTreeMap::new());
    let move_out = || web_write(&dav, ann, set(&test_id("p12-b"), json!({ "book": seeded.ann_book })));
    assert_eq!(as_user_step(&client, &path, "a move out of a hidden card", false, move_out), BTreeMap::new());

    // The card that changes, becomes hidden or leaves is never the newest change that Bob sees before the step (the
    // newest one would move the values also with no name for it).
    let shared = &seeded.shared_card;
    let change = || web_write(&dav, ann, set(shared, json!({ "note": "changed" })));
    assert_eq!(as_user_step(&client, &path, "a change", true, change), want(&[("shared-card.vcf", OK)]));
    let seen_id = dav.sync_rows(ann, "contacts/cards").into_iter().find(|row| row["dav_name"] == "seen.vcf");
    let seen_id = seen_id.and_then(|row| row["id"].as_str().map(str::to_string)).unwrap_or_else(|| panic!("no card seen.vcf"));
    let hide = || web_write(&dav, ann, set(&seen_id, json!({ "full_name": "Hidden" })));
    assert_eq!(as_user_step(&client, &path, "a seen card becomes hidden", true, hide), want(&[("seen.vcf", NOT_FOUND)]));
    let show = || web_write(&dav, ann, set(&seen_id, json!({ "full_name": "Pia Shown" })));
    assert_eq!(as_user_step(&client, &path, "the card becomes readable", true, show), want(&[("seen.vcf", OK)]));
    let delete = || {
        let answer = ann_client.send("DELETE", &card(ann, &seeded.shared_book, "shared-card.vcf"), &[], b"");
        assert_eq!(answer.status, 204, "{}", shown(&answer));
    };
    assert_eq!(as_user_step(&client, &path, "a delete of a seen card", true, delete), want(&[("shared-card.vcf", NOT_FOUND)]));
    let newest = || put(&ann_client, &card(ann, &seeded.shared_book, "newest.vcf"), &fixture("report", "r01-percent.vcf"));
    assert_eq!(as_user_step(&client, &path, "a newer card", true, newest), want(&[("newest.vcf", OK)]));
    let move_out = || {
        let destination = card(ann, &seeded.ann_book, "seen.vcf");
        let answer = ann_client.send("MOVE", &card(ann, &seeded.shared_book, "seen.vcf"), &[("Destination", &destination)], b"");
        assert_eq!(answer.status, 201, "{}", shown(&answer));
    };
    assert_eq!(as_user_step(&client, &path, "a move out of a seen card", true, move_out), want(&[("seen.vcf", NOT_FOUND)]));
}

/// P6 (spec 17.2, 17.3; S1): Bob's sync of Ann's `Shared` sees an add (a PUT of Ann), a web change, a delete and a move
/// of a card from Ann's book to `Shared`, each with the token of the sync before; the `getctag` of `Shared` moves after
/// each, and not after a change in Ann's other book.
#[test]
fn sync_and_ctag_of_a_book() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let (ann_client, client) = (dav.client(ANN), dav.client(BOB));
    let path = book(bob, &seeded.shared_book);
    let at = |name: &str| card(bob, &seeded.shared_book, name);
    let (members, mut token) = sync(&client, &path, None);
    assert_eq!(statuses(&members), BTreeMap::from([(at("shared-card.vcf"), OK.to_string())]));
    let mut tags = vec![ctag(&client, &path)];
    let mut step = |name: &str, want: &[(&str, &str)], data: Option<&str>| {
        let (members, next) = sync(&client, &path, Some(&token));
        let want: BTreeMap<String, String> = want.iter().map(|(name, status)| (at(name), (*status).to_string())).collect();
        assert_eq!(statuses(&members), want, "{name}");
        if let Some(data) = data {
            assert!(members.values().any(|(_, _, text)| text.as_deref().is_some_and(|text| text.contains(data))), "{name}: {members:?}");
        }
        token = next;
        let tag = ctag(&client, &path);
        assert!(!tags.contains(&tag), "{name}: the ctag moves: {tag} {tags:?}");
        tags.push(tag);
    };

    put(&ann_client, &card(ann, &seeded.shared_book, "added.vcf"), &fixture("put", "p01-new.vcf"));
    step("add", &[("added.vcf", OK)], Some("FN:Pia Put"));

    let rows = dav.sync_rows(ann, "contacts/cards");
    let shared = rows.iter().find(|row| row["dav_name"] == "shared-card.vcf").and_then(|row| row["id"].as_str()).unwrap_or_default();
    web_write(&dav, ann, json!([{ "op": "update", "collection": "contacts/cards", "id": shared, "set": { "full_name": "Sam Changed" } }]));
    step("web change", &[("shared-card.vcf", OK)], Some("FN:Sam Changed"));

    let deleted = ann_client.send("DELETE", &card(ann, &seeded.shared_book, "added.vcf"), &[], b"");
    assert_eq!(deleted.status, 204, "{}", shown(&deleted));
    step("delete", &[("added.vcf", NOT_FOUND)], None);

    let destination = card(ann, &seeded.shared_book, "zoe.vcf");
    let moved = ann_client.send("MOVE", &card(ann, &seeded.ann_book, "zoe.vcf"), &[("Destination", &destination)], b"");
    assert_eq!(moved.status, 201, "{}", shown(&moved));
    step("move", &[("zoe.vcf", OK)], Some("Zoë"));

    let ann_book = book(ann, &seeded.ann_book);
    let before = ctag(&ann_client, &ann_book);
    put(&ann_client, &card(ann, &seeded.ann_book, "other.vcf"), &fixture("report", "r01-percent.vcf"));
    assert_ne!(ctag(&ann_client, &ann_book), before, "the twin: the ctag of the changed book moves");
    assert_eq!(ctag(&client, &path), tags[tags.len() - 1], "a change in another book");
    let (members, _) = sync(&client, &path, Some(&token));
    assert!(members.is_empty(), "{members:?}");
}

/// An edit for [`DavApp::start_logged`]: the `read` hook of the contacts entry throws for each card whose full name is
/// `Throws` (a failed hook, S33), and gives no change for each other card.
fn card_hook_throws(app: &Path) {
    let file = app.join("packages/contacts/server/index.ts");
    let old = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{e}"));
    let hook = "\nregistries.provide('dav.hooks', async (input) => {\n\
        if (input.event === 'read' && input.row?.full_name === 'Throws') throw new Error('the hook fails')\n\
        return { ok: true }\n\
    })\n";
    std::fs::write(&file, old + hook).unwrap_or_else(|e| panic!("{e}"));
}

/// An edit for [`DavApp::start_edited`]: the `read` hook of the contacts entry refuses each card whose full name is
/// `Refused` (S33: the card has no text for the user), and gives no change for each other card.
fn card_hook_refuses(app: &Path) {
    let file = app.join("packages/contacts/server/index.ts");
    let old = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{e}"));
    let hook = "\nregistries.provide('dav.hooks', async (input) => {\n\
        if (input.event === 'read' && input.row?.full_name === 'Refused') return { refuse: { status: 403, reason: 'refused' } }\n\
        return { ok: true }\n\
    })\n";
    std::fs::write(&file, old + hook).unwrap_or_else(|e| panic!("{e}"));
}

/// P16 (Task 4b fix round 5, B1): a `PROPFIND` with `Depth: 1` of Ann's book lists a web-made card that the `read` hook
/// refuses (its href, with no text), but its name is not kept: a later web change of the card leaves the `getctag` and
/// the `sync-token` as they are. The twin: the listed card that the hook passes moves them.
#[test]
fn a_listing_keeps_no_name_of_a_refused_card() {
    let (dav, log) = DavApp::start_names_logged(card_hook_refuses);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = book(ann, &seeded.ann_book);
    let insert =
        |key: &str, name: &str| json!({ "op": "insert", "collection": "contacts/cards", "row": web_card(&seeded.ann_book, key, name) });
    web_write(&dav, ann, json!([insert("p16-refused", "Refused"), insert("p16-passed", "Lunch")]));
    let body = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:getetag/></D:prop></D:propfind>"#;
    let answer = client.send("PROPFIND", &path, &[("Depth", "1"), ("Content-Type", "application/xml")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert!(answer.xml().contains(&test_id("p16-refused")), "the listing shows the href: {}", shown(&answer));
    let done = log.names_done();
    assert!(done["fields"]["written"].as_u64().is_some_and(|written| written > 0), "{done}");

    let note =
        |key: &str, text: &str| json!([{ "op": "update", "collection": "contacts/cards", "id": test_id(key), "set": { "note": text } }]);
    let refused = || web_write(&dav, ann, note("p16-refused", "changed"));
    assert_eq!(as_user_step(&client, &path, "a change of a listed refused card", false, refused), BTreeMap::new());
    let passed = || web_write(&dav, ann, note("p16-passed", "changed"));
    let want = BTreeMap::from([(card(ann, &seeded.ann_book, &format!("{}.vcf", test_id("p16-passed"))), OK.to_string())]);
    assert_eq!(as_user_step(&client, &path, "the twin: a change of a listed card that the hook passes", true, passed), want);
}

/// P17 (Task 4b fix round 5, B2): the horizon of the cards is set at the first DAV request, so each card made before it
/// is at or below the horizon. A first sync gives those rows in one page, so it checks each of them, past the bound of
/// the hook refusals. A new book with a passed web card and 60 refused ones in two commits, all made before the first
/// DAV request: the first sync is a whole 207 with the passed card only.
#[test]
fn a_first_sync_checks_each_row_below_the_horizon() {
    let dav = DavApp::start_edited(card_hook_refuses, &[]);
    let ann = &dav.seeded.ann;
    let client = dav.client(ANN);
    let new_book = test_id("p17-book");
    let row = json!({ "id": new_book, "owner": ann, "name": "P17" });
    web_write(&dav, ann, json!([{ "op": "insert", "collection": "contacts/books", "row": row }]));
    let insert = |key: &str, name: &str| json!({ "op": "insert", "collection": "contacts/cards", "row": web_card(&new_book, key, name) });
    web_write(&dav, ann, json!([insert("p17-passed", "Lunch")]));
    let refused = |from: usize, to: usize| Value::Array((from..to).map(|n| insert(&format!("p17-r{n}"), "Refused")).collect());
    web_write(&dav, ann, refused(0, 30));
    web_write(&dav, ann, refused(30, 60));

    let path = book(ann, &new_book);
    let answer = report(&client, &path, None);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    assert!(!xml.contains("HTTP/1.1 507 ") && !xml.contains("p17-r") && !xml.contains("Refused"), "{}", shown(&answer));
    let want = BTreeMap::from([(card(ann, &new_book, &format!("{}.vcf", test_id("p17-passed"))), OK.to_string())]);
    assert_eq!(statuses(&responses_with_status(&answer)), want);
}

/// P13 (Task 4b; S33): a web-made card that the `read` hook refuses is a card that the user cannot read: Ann's `getctag`
/// and `sync-token` of her book stay after its add, and a sync from the token gives no member. The twin, a web-made card
/// whose hook passes, moves them and is in the sync.
#[test]
fn a_card_that_the_read_hook_refuses_does_not_move_the_ctag() {
    let dav = DavApp::start_edited(card_hook_refuses, &[]);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = book(ann, &seeded.ann_book);
    let insert =
        |key: &str, name: &str| json!([{ "op": "insert", "collection": "contacts/cards", "row": web_card(&seeded.ann_book, key, name) }]);
    let refused = || web_write(&dav, ann, insert("p13-refused", "Refused"));
    assert_eq!(as_user_step(&client, &path, "an add of a refused card", false, refused), BTreeMap::new());
    let passed = || web_write(&dav, ann, insert("p13-passed", "Lunch"));
    let want = BTreeMap::from([(card(ann, &seeded.ann_book, &format!("{}.vcf", test_id("p13-passed"))), OK.to_string())]);
    assert_eq!(as_user_step(&client, &path, "the twin: an add of a card that the hook passes", true, passed), want);
}

/// P14 (Task 4b fix rounds 2 to 4, M2): one request checks at most 50 rows that the `read` hook refuses; a refused row
/// is hidden, and a row past the bound is not checked and never counted. In a new book with a passed web card, the ctag
/// stays that of the passed card over one commit of 10 refused cards. Over 120 refused cards in 12 commits, a sync from
/// the token of the passed card ends in 3 requests with no 503: two cut pages (207 with the 507 of the request URI) at
/// the last commit checked whole, then a whole answer. The `sync-token` property is then past the bound, and the whole
/// token gets past the last commit of the page. No answer names a refused card. Then a commit of 51 refused cards is
/// the first commit of the next page: it is checked whole, and the answer is a whole 207.
#[test]
fn the_read_hook_refusals_are_bounded() {
    let dav = DavApp::start_edited(card_hook_refuses, &[]);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let new_book = test_id("p14-book");
    let row = json!({ "id": new_book, "owner": ann, "name": "P14" });
    web_write(&dav, ann, json!([{ "op": "insert", "collection": "contacts/books", "row": row }]));
    let path = book(ann, &new_book);
    let empty = values(&client, &path);
    let insert = |key: &str, name: &str| json!({ "op": "insert", "collection": "contacts/cards", "row": web_card(&new_book, key, name) });
    web_write(&dav, ann, json!([insert("p14-passed", "Lunch")]));
    let passed = values(&client, &path);
    assert_ne!(passed, empty, "the passed card");
    let refused = |from: usize, to: usize| Value::Array((from..to).map(|n| insert(&format!("p14-r{n}"), "Refused")).collect());

    web_write(&dav, ann, refused(0, 10));
    assert_eq!(values(&client, &path), passed, "10 refused cards: the passed card is checked");
    for commit in 1..12 {
        web_write(&dav, ann, refused(commit * 10, commit * 10 + 10));
    }
    // Each request: 207, no 503, no member but the 507 of a cut page, and no refused card.
    let step = |token: &str, cut: bool| {
        let answer = report(&client, &path, Some(token));
        assert_eq!(answer.status, 207, "{}", shown(&answer));
        let xml = answer.xml();
        assert_eq!(xml.contains("HTTP/1.1 507 "), cut, "{}", shown(&answer));
        assert!(!xml.contains("p14-r") && !xml.contains("Refused"), "{}", shown(&answer));
        let members = responses_with_status(&answer);
        assert!(members.keys().all(|href| *href == path), "{members:?}");
        token_of(&xml)
    };
    let first = step(&passed.1, true);
    let second = step(&first, true);
    assert_ne!(second, first, "the second request gets further");
    // The whole answer: the property is past the bound (the book row), and the token gets past each commit of the page.
    let third = step(&second, false);
    assert_eq!(values(&client, &path), empty, "the passed card is past the bound");
    assert_ne!(third, second, "the third request gets further");
    assert_eq!(step(&third, false), third, "the sync is done");

    // A commit of 51 refused cards: the first commit of a page is checked whole, past the bound.
    web_write(&dav, ann, refused(120, 171));
    let fourth = step(&third, false);
    assert_ne!(fourth, third, "the request gets past the commit of 51 refused cards");
    assert_eq!(step(&fourth, false), fourth, "the sync is done");
}

/// P15 (Task 4b fix round 4): with `maxTreeItems=60`, the first commit of a sync page is checked whole past the bound
/// of the hook refusals only when it has at most 60 events. A commit of 60 refused cards gives a whole 207 with no
/// member (the twin). Then a commit of 61 refused cards: a cut 207 past the commit of 60, and then 503 with
/// `Retry-After`, which names no card.
#[test]
fn a_first_commit_above_max_tree_items_is_503() {
    let dav = DavApp::start_edited(card_hook_refuses, &["pkg.dav.maxTreeItems=60"]);
    let ann = &dav.seeded.ann;
    let client = dav.client(ANN);
    let new_book = test_id("p15-book");
    let row = json!({ "id": new_book, "owner": ann, "name": "P15" });
    web_write(&dav, ann, json!([{ "op": "insert", "collection": "contacts/books", "row": row }]));
    let path = book(ann, &new_book);
    let insert = |key: &str, name: &str| json!({ "op": "insert", "collection": "contacts/cards", "row": web_card(&new_book, key, name) });
    web_write(&dav, ann, json!([insert("p15-passed", "Lunch")]));
    // The first DAV request: it sets the horizon H of the cards, at the number of the passed card. So the property is
    // H here, and it stays H after the bound is passed below.
    let passed = values(&client, &path);
    let refused = |from: usize, to: usize| Value::Array((from..to).map(|n| insert(&format!("p15-r{n}"), "Refused")).collect());

    // Each 207: no member, and no refused card; `cut` is the 507 of the request URI.
    let step = |token: &str, cut: bool| {
        let answer = report(&client, &path, Some(token));
        assert_eq!(answer.status, 207, "{}", shown(&answer));
        let xml = answer.xml();
        assert_eq!(xml.contains("HTTP/1.1 507 "), cut, "{}", shown(&answer));
        assert!(!xml.contains("p15-r") && !xml.contains("Refused"), "{}", shown(&answer));
        let members = responses_with_status(&answer);
        assert!(members.keys().all(|href| *href == path), "{members:?}");
        token_of(&xml)
    };

    web_write(&dav, ann, refused(0, 60));
    let token = step(&passed.1, false);
    // Past the bound the search gives 0, and the property is the horizon H, the number of `passed`.
    assert_eq!(values(&client, &path), passed, "the property is the horizon");
    assert_eq!(token, passed.1, "the twin: a whole answer has the token of the property");

    // The page from `token` holds the commit of 60 (checked whole) and the commit of 61: it is cut after the first. The
    // page after it starts with the commit of 61, which is above `maxTreeItems`.
    web_write(&dav, ann, refused(60, 121));
    let cut = step(&token, true);
    assert_ne!(cut, token, "the cut page gets past the commit of 60");
    let answer = report(&client, &path, Some(&cut));
    assert_eq!(answer.status, 503, "61 refused cards in one commit: {}", shown(&answer));
    assert_eq!(answer.header("Retry-After"), Some("30"), "{}", shown(&answer));
    assert!(!answer.xml().contains("p15-r"), "{}", shown(&answer));
}

/// P18 (S18; spec 17.2): with `maxTreeItems=10`, a first sync of a book with 11 cards is a whole 507
/// `number-of-matches-within-limits` with no token and no member, and it calls no `read` hook: the hook of each of these
/// web-made cards throws, so a call gives 500. The twin: a first sync of a book with one such card calls the hook (500).
#[test]
fn a_first_sync_above_max_tree_items_is_507() {
    let dav = DavApp::start_edited(card_hook_throws, &["pkg.dav.maxTreeItems=10"]);
    let ann = &dav.seeded.ann;
    let client = dav.client(ANN);
    let (large, small) = (test_id("p18-large"), test_id("p18-small"));
    let new_book = |id: &str| json!({ "op": "insert", "collection": "contacts/books", "row": { "id": id, "owner": ann, "name": id } });
    let insert = |book: &str, key: &str| json!({ "op": "insert", "collection": "contacts/cards", "row": web_card(book, key, "Throws") });
    web_write(&dav, ann, json!([new_book(&large), new_book(&small)]));
    web_write(&dav, ann, Value::Array((0..11).map(|n| insert(&large, &format!("p18-l{n}"))).collect()));
    web_write(&dav, ann, json!([insert(&small, "p18-s")]));

    let answer = report(&client, &book(ann, &large), None);
    assert_eq!(answer.status, 507, "{}", shown(&answer));
    let xml = answer.xml();
    assert!(xml.contains("<D:number-of-matches-within-limits/>"), "{}", shown(&answer));
    assert!(!xml.contains("sync-token") && !xml.contains("<D:response>"), "{}", shown(&answer));

    let answer = report(&client, &book(ann, &small), None);
    assert_eq!(answer.status, 500, "the hook is live: {}", shown(&answer));
}

/// The hrefs of the responses of `answer` whose `address-data` is a 404 propstat (the short form of ruling T9c-A).
fn short_forms(answer: &DavAnswer) -> BTreeSet<String> {
    response_blocks(answer)
        .into_iter()
        .filter(|block| block.contains("<CARD:address-data/></D:prop><D:status>HTTP/1.1 404 Not Found</D:status>"))
        .filter_map(|block| block.split("<D:href>").nth(1)?.split("</D:href>").next().map(str::to_string))
        .collect()
}

/// P7 (FR-1; T9-A, T9c-A; S16, S33): a failed `read` hook is a fault, not a refusal. A multiget that names a web-made
/// card whose hook throws gives it a 500 propstat for `getetag` and `address-data` (never 404); a query leaves it out
/// with one `warn` line `dav_read_hook_failed`; a sync is 500 with no token. The twin card, whose hook passes, is 200.
/// With a small `maxAnswerBytes`, a multiget past the bound is 507 `number-of-matches-within-limits` (the twin, one
/// href, is 207), and a token sync of one commit past the bound gives each card, the ones past the bound in the short
/// form (`getetag` 200 and a 404 `address-data`), with no 507 and a token that covers the commit.
#[test]
fn a_failed_read_hook_and_the_answer_bound() {
    let (dav, log) = DavApp::start_logged(card_hook_throws);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let rows: Vec<Value> = [("p7-ok", "Lunch"), ("p7-throws", "Throws")]
        .iter()
        .map(|(key, name)| json!({ "op": "insert", "collection": "contacts/cards", "row": web_card(&seeded.ann_book, key, name) }))
        .collect();
    web_write(&dav, ann, Value::Array(rows));
    let ok = card(ann, &seeded.ann_book, &format!("{}.vcf", test_id("p7-ok")));
    let throws = card(ann, &seeded.ann_book, &format!("{}.vcf", test_id("p7-throws")));
    let path = book(ann, &seeded.ann_book);

    let answer = multiget(&client, &path, "<D:getetag/><C:address-data/>", &[ok.clone(), throws.clone()]);
    let found = responses_with_status(&answer);
    let ok_answer = found.get(&ok).cloned().unwrap_or_else(|| panic!("{}", shown(&answer)));
    assert!(ok_answer.0 == OK && ok_answer.1.is_some() && ok_answer.2.is_some_and(|data| data.contains("FN:Lunch")), "{}", shown(&answer));
    let failed = response_blocks(&answer)
        .into_iter()
        .find(|block| block.contains(&format!("<D:href>{throws}</D:href>")))
        .unwrap_or_else(|| panic!("no response of the failed row: {}", shown(&answer)));
    assert!(!failed.contains(NOT_FOUND) && !failed.contains("VCARD"), "{failed}");
    assert!(
        failed.contains("<D:getetag/><CARD:address-data/></D:prop><D:status>HTTP/1.1 500 Internal Server Error</D:status>"),
        "{failed}"
    );

    let query = query(&client, &path, r#"<C:prop-filter name="UID"/>"#);
    let listed = responses(&query);
    assert!(listed.contains_key(&ok) && !listed.contains_key(&throws), "{}", shown(&query));
    let failed_sync = report(&client, &path, None);
    assert_eq!(failed_sync.status, 500, "{}", shown(&failed_sync));
    assert!(failed_sync.xml().contains("dav_hook_failed") && !failed_sync.xml().contains("sync-token"), "{}", shown(&failed_sync));
    let lines = log.stop(dav);
    let warned: Vec<&Value> = lines.iter().filter(|line| line["fields"]["event"] == "dav_read_hook_failed").collect();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert_eq!(warned[0]["fields"]["row"], json!(test_id("p7-throws")), "{}", warned[0]);

    let dav = DavApp::start_with(&["pkg.dav.maxAnswerBytes=3072"]);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = book(ann, &seeded.ann_book);
    let five = vec![card(ann, &seeded.ann_book, "card-pref.vcf"); 5];
    let over = multiget(&client, &path, "<D:getetag/><C:address-data/>", &five);
    assert_eq!(over.status, 507, "{}", shown(&over));
    assert!(over.xml().contains("number-of-matches-within-limits"), "{}", shown(&over));
    let one = multiget(&client, &path, "<D:getetag/>", &five[..1]);
    assert_eq!(responses(&one).len(), 1, "the twin: {}", shown(&one));

    let new_book = test_id("p7-book");
    web_write(
        &dav,
        ann,
        json!([{ "op": "insert", "collection": "contacts/books", "row": { "id": new_book, "owner": ann, "name": "P7" } }]),
    );
    let path = book(ann, &new_book);
    let (members, token) = sync(&client, &path, None);
    assert!(members.is_empty(), "{members:?}");
    let keys: Vec<String> = (0..20).map(|index| format!("p7-card-{index}")).collect();
    let inserts: Vec<Value> = keys
        .iter()
        .map(|key| json!({ "op": "insert", "collection": "contacts/cards", "row": web_card(&new_book, key, &format!("Card {key}")) }))
        .collect();
    web_write(&dav, ann, Value::Array(inserts));
    let answer = report(&client, &path, Some(&token));
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    // The status line, not the digits: an ETag in hex can hold "507".
    assert!(!answer.xml().contains("HTTP/1.1 507 "), "{}", shown(&answer));
    let members = responses_with_status(&answer);
    let want: BTreeMap<String, String> =
        keys.iter().map(|key| (card(ann, &new_book, &format!("{}.vcf", test_id(key))), OK.to_string())).collect();
    assert_eq!(statuses(&members), want);
    assert!(members.values().all(|(_, etag, _)| etag.is_some()), "{}", shown(&answer));
    let short = short_forms(&answer);
    assert!(!short.is_empty() && short.len() < keys.len(), "{}", shown(&answer));
    assert!(members.iter().all(|(href, (_, _, data))| short.contains(href) != data.is_some()), "{}", shown(&answer));
    let (members, _) = sync(&client, &path, Some(&token_of(&answer.xml())));
    assert!(members.is_empty(), "the token covers the commit: {members:?}");
}

/// P8 (S6; T9-A): Ann's multiget on `Shared` that names a card of her own book `Ann`, which she reads, gives 404 for it;
/// so does the href in `Ann` of a name that `Shared` has too. The twin: the same name in `Shared` gives 200.
#[test]
fn a_multiget_href_of_another_book_is_404() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    put(&client, &card(ann, &seeded.ann_book, "same.vcf"), &fixture("report", "r01-percent.vcf"));
    put(&client, &card(ann, &seeded.shared_book, "same.vcf"), &fixture("report", "r01-percent.vcf"));
    let others = [card(ann, &seeded.ann_book, "card-pref.vcf"), card(ann, &seeded.ann_book, "same.vcf")];
    gets(&client, &others);
    let own = card(ann, &seeded.shared_book, "same.vcf");
    let mut hrefs = vec![own.clone()];
    hrefs.extend(others.iter().cloned());
    let answer = multiget(&client, &book(ann, &seeded.shared_book), "<D:getetag/><C:address-data/>", &hrefs);
    let found = responses_with_status(&answer);
    let (status, _, data) = found.get(&own).cloned().unwrap_or_else(|| panic!("{}", shown(&answer)));
    assert_eq!(status, OK, "{}", shown(&answer));
    assert!(data.is_some_and(|data| data.contains("Sale 50%_off now")), "{}", shown(&answer));
    for other in &others {
        assert_eq!(found.get(other).cloned(), Some((NOT_FOUND.to_string(), None, None)), "{other}: {}", shown(&answer));
    }
    assert!(!answer.xml().contains("Petra"), "{}", shown(&answer));
}
