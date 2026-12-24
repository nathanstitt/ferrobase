//! The address book entries, the address book homes, the address books and the extended MKCOL of the DAV package (plan
//! dav-4, Task 2, A1-A7; DAV spec sections 9.3, 9.6, 10.1, 12, 13.2 and 15; plan rulings 2 and 8, R-C3, R-C4 and R-C10;
//! plan dav-2 ruling 23; plan dav-3 ruling 10).
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on a ready line, an answer or the end of a process. No
//! password and no `Authorization` header goes into a failure message: each assert names a status, a header of the
//! answer or a body of the answer.
#![cfg(unix)]
use crate::dav_support;

use std::collections::BTreeSet;
use std::path::Path;

use dav_support::{DavAnswer, DavApp, DavClient};
use serde_json::{Value, json};

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";

/// The namespaces of each request body of this file.
const NAMESPACES: &str =
    r#"xmlns:D="DAV:" xmlns:CARD="urn:ietf:params:xml:ns:carddav" xmlns:CS="http://calendarserver.org/ns/" xmlns:X="urn:x""#;

/// The client segment of A3 (a UUID, as Apple makes it).
const SEGMENT: &str = "4C2D9E1B-0000-4000-8000-000000000002";

/// A row id that no row has.
const NO_ROW: &str = "01JZZZZZZZZZZZZZZZZZZZZZZZ";

/// The status and the body of an answer, for a failure message.
fn shown(answer: &DavAnswer) -> String {
    format!("{} {}", answer.status, answer.xml())
}

/// A `PROPFIND` of `path` with `depth` and the inner XML `props` of `D:prop`.
fn propfind(client: &DavClient, path: &str, depth: &str, props: &str) -> DavAnswer {
    let body = format!(r#"<?xml version="1.0" encoding="utf-8"?><D:propfind {NAMESPACES}><D:prop>{props}</D:prop></D:propfind>"#);
    client.send("PROPFIND", path, &[("Content-Type", "application/xml"), ("Depth", depth)], body.as_bytes())
}

/// A `PROPPATCH` of `path` that sets the inner XML `props`.
fn proppatch(client: &DavClient, path: &str, props: &str) -> DavAnswer {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:propertyupdate {NAMESPACES}><D:set><D:prop>{props}</D:prop></D:set></D:propertyupdate>"#
    );
    client.send("PROPPATCH", path, &[("Content-Type", "application/xml")], body.as_bytes())
}

/// An extended `MKCOL` of `path` with the resource types `types` and the other properties `props`.
fn mkcol(client: &DavClient, path: &str, types: &str, props: &str) -> DavAnswer {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:mkcol {NAMESPACES}><D:set><D:prop><D:resourcetype>{types}</D:resourcetype>{props}</D:prop></D:set></D:mkcol>"#
    );
    client.send("MKCOL", path, &[("Content-Type", "application/xml")], body.as_bytes())
}

/// The resource types of an address book in a MKCOL body.
const BOOK_TYPES: &str = "<D:collection/><CARD:addressbook/>";

/// An extended `MKCOL` of an address book at `path` with the other properties `props`.
fn mkcol_book(client: &DavClient, path: &str, props: &str) -> DavAnswer {
    mkcol(client, path, BOOK_TYPES, props)
}

/// A `LOCK` of `path` with an exclusive write lock.
fn lock(client: &DavClient, path: &str) -> DavAnswer {
    let body = "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:lockinfo xmlns:D=\"DAV:\"><D:lockscope><D:exclusive/></D:lockscope>\
         <D:locktype><D:write/></D:locktype><D:owner><D:href>mailto:ann@example.test</D:href></D:owner></D:lockinfo>";
    client.send("LOCK", path, &[("Content-Type", "application/xml"), ("Depth", "0")], body.as_bytes())
}

/// The hrefs of the responses of a multistatus, as a set.
fn hrefs(xml: &str) -> BTreeSet<String> {
    xml.split("<D:response>")
        .skip(1)
        .filter_map(|part| part.strip_prefix("<D:href>")?.split("</D:href>").next())
        .map(str::to_string)
        .collect()
}

/// The response of `href` in a multistatus.
fn response_of<'a>(xml: &'a str, href: &str) -> Option<&'a str> {
    xml.split("<D:response>").skip(1).find(|part| part.starts_with(&format!("<D:href>{href}</D:href>")))
}

/// The status of the propstat that holds `element` (the start of a property element), or `None` when no propstat has it.
fn status_of(xml: &str, element: &str) -> Option<u16> {
    xml.split("<D:propstat>").skip(1).find(|part| part.contains(element)).and_then(|part| {
        let status = part.split("<D:status>HTTP/1.1 ").nth(1)?;
        status.get(..3)?.parse().ok()
    })
}

/// The inner XML of the first element `tag` (a prefixed name) of `xml`.
fn inner<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    xml.split(&format!("<{tag}>")).nth(1)?.split(&format!("</{tag}>")).next()
}

/// The privilege names of a `current-user-privilege-set` in `xml`, in order.
fn privileges(xml: &str) -> Vec<String> {
    let Some(set) = inner(xml, "D:current-user-privilege-set") else { return Vec::new() };
    set.split("<D:privilege><D:").skip(1).filter_map(|part| part.split("/>").next()).map(str::to_string).collect()
}

/// The row `id` of `collection` that a sync read of `user` gives.
fn row(dav: &DavApp, user: &str, collection: &str, id: &str) -> Option<Value> {
    dav.sync_rows(user, collection).into_iter().find(|row| row["id"] == id)
}

/// The rows of `contacts/books` that Ann reads and whose name is `name`.
fn books_named(dav: &DavApp, name: &str) -> Vec<Value> {
    dav.sync_rows(&dav.seeded.ann, "contacts/books").into_iter().filter(|row| row["name"] == name).collect()
}

/// A web write of `ops` by `user`, which must pass.
fn web_write(dav: &DavApp, user: &str, ops: Value) {
    let answer = dav.sync_write(user, ops);
    assert!(answer["error"].is_null(), "the web write failed: {answer}");
}

/// The text of the file `path` of `app` with `from` replaced by `to`; the file must hold `from`.
fn replace_in(app: &Path, path: &str, from: &str, to: &str) {
    let file = app.join(path);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains(from), "{path} has no {from}");
    std::fs::write(&file, text.replace(from, to)).unwrap();
}

/// The path of the address book `id` of the entry `contacts` in the home of `user`.
fn book_path(user: &str, id: &str) -> String {
    format!("/dav/card/{user}/contacts/{id}/")
}

/// A1 (spec 10.1, 15): the set of Ann's `Depth: 1` of her home is `Ann` and `Shared`; Bob's is `Bob` and `Shared` (shared
/// to him). Each book has its resource types. A `Depth: 1` of `Ann` lists its four cards at their names.
#[test]
fn the_home_lists_own_and_shared_books() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let home = format!("/dav/card/{ann}/");
    let answer = propfind(&dav.client(ANN), &home, "1", "<D:resourcetype/>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    let want: BTreeSet<String> =
        [home.clone(), book_path(ann, &seeded.ann_book), book_path(ann, &seeded.shared_book)].into_iter().collect();
    assert_eq!(hrefs(&xml), want, "{xml}");
    let own = response_of(&xml, &book_path(ann, &seeded.ann_book)).unwrap_or_default();
    assert!(own.contains("<D:resourcetype><D:collection/><CARD:addressbook/></D:resourcetype>"), "{xml}");
    let home_part = response_of(&xml, &home).unwrap_or_default();
    assert!(home_part.contains("<D:resourcetype><D:collection/></D:resourcetype>"), "{xml}");

    let bob_home = format!("/dav/card/{bob}/");
    let answer = propfind(&dav.client(BOB), &bob_home, "1", "<D:resourcetype/>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let want: BTreeSet<String> =
        [bob_home.clone(), book_path(bob, &seeded.bob_book), book_path(bob, &seeded.shared_book)].into_iter().collect();
    assert_eq!(hrefs(&answer.xml()), want, "{}", shown(&answer));

    let book = book_path(ann, &seeded.ann_book);
    let answer = propfind(&dav.client(ANN), &book, "1", "<D:resourcetype/>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let want: BTreeSet<String> = std::iter::once(book.clone())
        .chain(["card-pref.vcf", "apple-card.vcf", "zoe.vcf", "team.vcf"].map(|name| format!("{book}{name}")))
        .collect();
    assert_eq!(hrefs(&answer.xml()), want, "{}", shown(&answer));
    let xml = answer.xml();
    let card = response_of(&xml, &format!("{book}zoe.vcf")).unwrap_or_default();
    assert!(card.contains("<D:resourcetype></D:resourcetype>"), "a card is no collection: {}", shown(&answer));
}

/// A2 (spec 15): each property of a book on `Shared`, with its value; `supported-address-data` lists 4.0 and 3.0. The
/// principal has its `addressbook-home-set`. `Ann` has no description: 404.
#[test]
fn a_book_has_the_spec_properties() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let ann = &seeded.ann;
    let client = dav.client(ANN);
    let shared = book_path(ann, &seeded.shared_book);
    let props = "<D:resourcetype/><D:displayname/><CARD:addressbook-description/><CARD:supported-address-data/>\
        <CARD:max-resource-size/><D:current-user-privilege-set/><D:supported-report-set/><D:owner/><D:supportedlock/>";
    let answer = propfind(&client, &shared, "0", props);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    let expected = [
        ("D:resourcetype", "<D:collection/><CARD:addressbook/>".to_string()),
        ("D:displayname", "Shared".to_string()),
        ("CARD:addressbook-description", "The cards that Ann shares with Bob".to_string()),
        (
            "CARD:supported-address-data",
            "<CARD:address-data-type content-type=\"text/vcard\" version=\"4.0\"/>\
             <CARD:address-data-type content-type=\"text/vcard\" version=\"3.0\"/>"
                .to_string(),
        ),
        ("CARD:max-resource-size", "10485760".to_string()),
        ("D:owner", format!("<D:href>/dav/principals/{ann}/</D:href>")),
    ];
    for (tag, value) in expected {
        assert_eq!(inner(&xml, tag), Some(value.as_str()), "{tag}: {xml}");
        assert_eq!(status_of(&xml, &format!("<{tag}")), Some(200), "{tag}: {xml}");
    }
    assert_eq!(
        privileges(&xml),
        ["read", "read-current-user-privilege-set", "write-content", "bind", "unbind", "write-properties"],
        "{xml}"
    );
    let reports = inner(&xml, "D:supported-report-set").unwrap_or_default();
    for report in ["<CARD:addressbook-query/>", "<CARD:addressbook-multiget/>", "<D:sync-collection/>"] {
        assert!(reports.contains(&format!("<D:supported-report><D:report>{report}</D:report></D:supported-report>")), "{report}: {xml}");
    }
    assert!(inner(&xml, "D:supportedlock").is_some_and(|value| value.contains("<D:exclusive/>")), "{xml}");

    let answer = propfind(&client, &book_path(ann, &seeded.ann_book), "0", "<CARD:addressbook-description/><D:displayname/>");
    assert_eq!(status_of(&answer.xml(), "<CARD:addressbook-description"), Some(404), "{}", shown(&answer));
    assert_eq!(inner(&answer.xml(), "D:displayname"), Some("Ann"), "{}", shown(&answer));

    let answer = propfind(&client, &format!("/dav/principals/{ann}/"), "0", "<CARD:addressbook-home-set/>");
    let home_set = inner(&answer.xml(), "CARD:addressbook-home-set").map(str::to_string);
    assert_eq!(home_set, Some(format!("<D:href>/dav/card/{ann}/</D:href>")), "{}", shown(&answer));
}

/// A3 (ruling 8, R-C3; dav-2 ruling 23): Ann's extended MKCOL at a client segment makes a row with a ULID id, the name and
/// the description of the body, and the segment path gives it; a second MKCOL there is 405. A plain MKCOL in the home and
/// at a book path, and an extended MKCOL of a plain collection there, are 403 `dav_mkcol_needs_addressbook` with
/// `valid-resourcetype`. Another entry name is 403; a path of Bob's home is 404.
#[test]
fn extended_mkcol_makes_a_book() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let ann = &seeded.ann;
    let client = dav.client(ANN);
    let path = format!("/dav/card/{ann}/contacts/{SEGMENT}/");
    let props = "<D:displayname>Client</D:displayname><CARD:addressbook-description>Made by a client</CARD:addressbook-description>";
    let answer = mkcol_book(&client, &path, props);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let made = books_named(&dav, "Client");
    assert_eq!(made.len(), 1, "{made:?}");
    let id = made[0]["id"].as_str().unwrap_or_default().to_string();
    assert!(id.len() == 26 && id.bytes().all(|byte| byte.is_ascii_digit() || byte.is_ascii_uppercase()), "a ULID id: {id}");
    assert_eq!((&made[0]["description"], &made[0]["owner"]), (&json!("Made by a client"), &json!(ann)), "{made:?}");

    let answer = propfind(&client, &path, "0", "<D:displayname/><D:resourcetype/>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert_eq!(inner(&answer.xml(), "D:displayname"), Some("Client"), "{}", shown(&answer));
    let answer = propfind(&client, &book_path(ann, &id), "0", "<D:displayname/>");
    assert_eq!(inner(&answer.xml(), "D:displayname"), Some("Client"), "the row id path too: {}", shown(&answer));
    let answer = mkcol_book(&client, &path, "<D:displayname>Again</D:displayname>");
    assert_eq!(answer.status, 405, "{}", shown(&answer));
    assert!(books_named(&dav, "Again").is_empty());
    // S7: the segment is a private property of Ann. Bob's path with that segment names no book.
    let answer = propfind(&dav.client(BOB), &format!("/dav/card/{}/contacts/{SEGMENT}/", seeded.bob), "0", "<D:displayname/>");
    assert_eq!(answer.status, 404, "the segment of Ann is not Bob's: {}", shown(&answer));

    let plain_home = client.send("MKCOL", &format!("/dav/card/{ann}/"), &[], b"");
    let plain_book = client.send("MKCOL", &format!("/dav/card/{ann}/contacts/seg-plain/"), &[], b"");
    let collection_only = mkcol(&client, &format!("/dav/card/{ann}/contacts/seg-collection/"), "<D:collection/>", "");
    for (what, answer) in [("plain in the home", plain_home), ("plain at a book path", plain_book), ("a plain collection", collection_only)]
    {
        assert_eq!(answer.status, 403, "{what}: {}", shown(&answer));
        assert!(answer.xml().contains("dav_mkcol_needs_addressbook"), "{what}: {}", shown(&answer));
        assert!(answer.xml().contains("valid-resourcetype"), "{what}: {}", shown(&answer));
    }

    let answer = mkcol_book(&client, &format!("/dav/card/{ann}/other/seg-other/"), "<D:displayname>Other</D:displayname>");
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    let answer = mkcol_book(&client, &format!("/dav/card/{}/contacts/seg-bob/", seeded.bob), "<D:displayname>Bobs</D:displayname>");
    assert_eq!(answer.status, 404, "{}", shown(&answer));
    assert!(books_named(&dav, "Other").is_empty() && books_named(&dav, "Bobs").is_empty());
    let bob_rows = dav.sync_rows(&seeded.bob, "contacts/books");
    assert!(!bob_rows.is_empty() && !bob_rows.iter().any(|row| row["name"] == "Bobs"), "{bob_rows:?}");
}

/// R-C4 (S20): a user with 1000 live books gets 403 `dav_book_limit`; the twin, at 999, makes the 1000th. At 999, of four
/// MKCOL at one time, one makes the 1000th and three get 403 (the gate `new_calendars` holds the count to the commit).
#[test]
fn the_book_limit_holds() {
    let dav = DavApp::start();
    let ann = dav.seeded.ann.clone();
    // Ann owns `Ann` and `Shared`: 997 more make 999.
    for batch in 0..10 {
        let count = if batch == 9 { 97 } else { 100 };
        let ops: Vec<Value> = (0..count)
            .map(|index| {
                let id = ferrobase_sync::test_support::test_id(&format!("books-{batch}-{index}"));
                json!({ "op": "insert", "collection": "contacts/books", "row": { "id": id, "owner": ann, "name": "Many" } })
            })
            .collect();
        web_write(&dav, &ann, Value::Array(ops));
    }
    let client = dav.client(ANN);
    let mut statuses: Vec<u16> = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..4)
            .map(|index| {
                let (client, path) = (dav.client(ANN), format!("/dav/card/{ann}/contacts/seg-last-{index}/"));
                ferrobase_log::spawn_scoped(scope, move || mkcol_book(&client, &path, "<D:displayname>Last</D:displayname>").status)
            })
            .collect();
        runs.into_iter().map(|run| run.join().unwrap()).collect()
    });
    statuses.sort_unstable();
    assert_eq!(statuses, [201, 403, 403, 403], "one 1000th");
    assert_eq!(books_named(&dav, "Last").len(), 1);
    let answer = mkcol_book(&client, &format!("/dav/card/{ann}/contacts/seg-1000/"), "<D:displayname>Over</D:displayname>");
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("dav_book_limit"), "{}", shown(&answer));
    assert!(books_named(&dav, "Over").is_empty());
}

/// A4 (spec 12, dav-3 ruling 10): Bob, a reader of `Shared`, has `read` only and his PROPPATCH of `displayname` is 403
/// `need-privileges`; Ann's PROPPATCH of `displayname` and `addressbook-description` passes and changes the row.
#[test]
fn a_reader_sees_read_only() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let bob_path = book_path(&seeded.bob, &seeded.shared_book);
    let bob = dav.client(BOB);
    let answer = propfind(&bob, &bob_path, "0", "<D:current-user-privilege-set/>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert_eq!(privileges(&answer.xml()), ["read", "read-current-user-privilege-set"], "{}", shown(&answer));
    let answer = proppatch(&bob, &bob_path, "<D:displayname>Mine</D:displayname>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    assert_eq!(status_of(&xml, "<D:displayname"), Some(403), "{xml}");
    assert!(xml.contains("<D:need-privileges/>"), "{xml}");
    assert_eq!(row(&dav, &seeded.ann, "contacts/books", &seeded.shared_book).map(|row| row["name"].clone()), Some(json!("Shared")));

    let ann_path = book_path(&seeded.ann, &seeded.shared_book);
    let answer = proppatch(
        &dav.client(ANN),
        &ann_path,
        "<D:displayname>Family</D:displayname><CARD:addressbook-description>For the family</CARD:addressbook-description>",
    );
    assert_eq!(status_of(&answer.xml(), "<D:displayname"), Some(200), "{}", shown(&answer));
    assert_eq!(status_of(&answer.xml(), "<CARD:addressbook-description"), Some(200), "{}", shown(&answer));
    let changed = row(&dav, &seeded.ann, "contacts/books", &seeded.shared_book).unwrap_or_default();
    assert_eq!((&changed["name"], &changed["description"]), (&json!("Family"), &json!("For the family")), "{changed}");
    let answer = proppatch(&dav.client(ANN), &ann_path, "<CARD:supported-address-data/>");
    assert_eq!(status_of(&answer.xml(), "<CARD:supported-address-data"), Some(403), "a live property is protected: {}", shown(&answer));
}

/// Spec 13.2: Bob, a reader of `Shared`, cannot DELETE it (403 `need-privileges`, the row stays); Ann's DELETE is 204 and
/// sets `deleted_at` on the row; the path is then 404. The card of the book stays as a row (a soft delete), but its path
/// is 404 too; the twin: before the DELETE it is 200.
#[test]
fn a_book_delete_marks_the_row() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let card = format!("{}shared-card.vcf", book_path(&seeded.ann, &seeded.shared_book));
    assert_eq!(dav.client(ANN).send("OPTIONS", &card, &[], b"").status, 200, "the twin: the card of the live book");
    let answer = dav.client(BOB).send("DELETE", &book_path(&seeded.bob, &seeded.shared_book), &[], b"");
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("need-privileges"), "{}", shown(&answer));
    assert_eq!(row(&dav, &seeded.ann, "contacts/books", &seeded.shared_book).map(|row| row["deleted_at"].clone()), Some(Value::Null));

    let (ann, path) = (dav.client(ANN), book_path(&seeded.ann, &seeded.shared_book));
    let answer = ann.send("DELETE", &path, &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let deleted = row(&dav, &seeded.ann, "contacts/books", &seeded.shared_book).unwrap_or_default();
    assert!(deleted["deleted_at"].is_i64(), "{deleted}");
    assert_eq!(propfind(&ann, &path, "0", "<D:displayname/>").status, 404);
    assert!(row(&dav, &seeded.ann, "contacts/cards", &seeded.shared_card).is_some(), "a soft delete keeps the card row");
    let answer = ann.send("OPTIONS", &card, &[], b"");
    assert_eq!(answer.status, 404, "the card of a deleted book: {}", shown(&answer));
    let answer = propfind(&ann, &card, "0", "<D:getetag/>");
    assert_eq!(answer.status, 404, "the card of a deleted book: {}", shown(&answer));
}

/// The `dav_mapping_invalid` lines of `lines`.
fn invalid_lines(lines: &[Value]) -> Vec<&Value> {
    lines.iter().filter(|line| line["fields"]["event"] == "dav_mapping_invalid").collect()
}

/// An edit of the files of the test app before it starts.
type AppEdit = fn(&Path);

/// The server code of `contacts`.
const SERVER: &str = "packages/contacts/server/index.ts";

/// The edit of A5: an int column `rank` in `contacts/cards`, which the entry maps as `kind`.
fn kind_to_int(app: &Path) {
    replace_in(app, "packages/contacts/schema.ts", "import { and, collection,", "import { and, int, collection,");
    replace_in(
        app,
        "packages/contacts/schema.ts",
        "kind: enumOf(['individual', 'group'], { required: true }),",
        "kind: enumOf(['individual', 'group'], { required: true }),\n        rank: int(),",
    );
    replace_in(
        app,
        "packages/contacts/migrations/0001_init.sql",
        "    \"title\" TEXT,\n    \"uid\" TEXT NOT NULL,",
        "    \"rank\" INTEGER CONSTRAINT \"ck_contacts_cards_rank\" CHECK (\"rank\" BETWEEN -9007199254740991 AND 9007199254740991),\n    \"title\" TEXT,\n    \"uid\" TEXT NOT NULL,",
    );
    replace_in(app, SERVER, "kind: 'kind',", "kind: 'rank',");
}

/// A5 (spec 9.6, ruling 19; S1): an entry that maps `kind` to an int column, and an entry whose `href` has no unique index
/// on (parent, href), are each left out with one `dav_mapping_invalid` line that names the key, and the home holds none of
/// its books. The twin: A1, where the entry serves.
#[test]
fn a_bad_book_entry_is_left_out() {
    let cases: [(&str, AppEdit); 2] =
        [("index.kind", kind_to_int), ("objects.href", |app| replace_in(app, SERVER, "href: 'dav_name',", "href: 'note',"))];
    for (field, edit) in cases {
        let (dav, log) = DavApp::start_logged(edit);
        let ann = dav.seeded.ann.clone();
        let home = format!("/dav/card/{ann}/");
        let answer = propfind(&dav.client(ANN), &home, "1", "<D:resourcetype/>");
        assert_eq!(answer.status, 207, "{field}: {}", shown(&answer));
        let want: BTreeSet<String> = [home.clone()].into_iter().collect();
        assert_eq!(hrefs(&answer.xml()), want, "{field}: the home holds no book of the entry");
        let answer = propfind(&dav.client(ANN), &book_path(&ann, &dav.seeded.ann_book), "0", "<D:displayname/>");
        assert_eq!(answer.status, 404, "{field}: {}", shown(&answer));
        let lines = log.stop(dav);
        let invalid = invalid_lines(&lines);
        assert_eq!(invalid.len(), 1, "{field}: {invalid:?}");
        let fields = &invalid[0]["fields"];
        assert_eq!((fields["entry"].as_str(), fields["field"].as_str()), (Some("contacts"), Some(field)), "{}", invalid[0]);
        assert_eq!(fields["registry"].as_str(), Some("dav.addressbooks"), "{}", invalid[0]);
    }
}

/// A6 (spec 12; S1, S3): after a web write of `deleted_at` on `Shared`, it leaves Bob's home, and its path is 404 with the
/// same bytes as a path of no row. Ann's path of Bob's book (which she cannot read) is 404 with the same bytes too; the
/// twin: Bob's own path of it is 207.
#[test]
fn a_soft_deleted_book_is_missing() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let bob = dav.client(BOB);
    let path = book_path(&seeded.bob, &seeded.shared_book);
    assert_eq!(propfind(&bob, &path, "0", "<D:displayname/>").status, 207, "the twin: the live book");
    let ops = json!([{ "op": "update", "collection": "contacts/books", "id": seeded.shared_book, "set": { "deleted_at": 1_700_000_000_000_i64 } }]);
    web_write(&dav, &seeded.ann, ops);
    let answer = propfind(&bob, &format!("/dav/card/{}/", seeded.bob), "1", "<D:resourcetype/>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert!(!hrefs(&answer.xml()).contains(&path), "{}", shown(&answer));
    assert!(hrefs(&answer.xml()).contains(&book_path(&seeded.bob, &seeded.bob_book)), "{}", shown(&answer));
    let deleted = propfind(&bob, &path, "0", "<D:displayname/>");
    let missing = propfind(&bob, &book_path(&seeded.bob, NO_ROW), "0", "<D:displayname/>");
    assert_eq!(deleted.status, 404, "{}", shown(&deleted));
    assert_eq!((deleted.status, &deleted.body), (missing.status, &missing.body));

    let ann = dav.client(ANN);
    let hidden = propfind(&ann, &book_path(&seeded.ann, &seeded.bob_book), "0", "<D:displayname/>");
    let none = propfind(&ann, &book_path(&seeded.ann, NO_ROW), "0", "<D:displayname/>");
    assert_eq!(hidden.status, 404, "{}", shown(&hidden));
    assert_eq!((hidden.status, &hidden.body), (none.status, &none.body));
    assert_eq!(propfind(&bob, &book_path(&seeded.bob, &seeded.bob_book), "0", "<D:displayname/>").status, 207);
}

/// A7 (R-C10, spec 13.4): Ann's LOCK of her book is 200 with a token, the book shows the lock, and her UNLOCK is 204;
/// Bob's LOCK of `Shared` (a reader) is 403 and Ann's LOCK of it passes. OPTIONS of a book and of a card give their
/// `Allow`; OPTIONS of a card of a book that the user cannot read, and of a card name that no row has, is 404.
#[test]
fn a_book_lock_and_options() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let ann = dav.client(ANN);
    let own = book_path(&seeded.ann, &seeded.ann_book);
    let answer = lock(&ann, &own);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let token = answer.header("lock-token").unwrap_or_default().to_string();
    assert!(token.starts_with('<') && token.ends_with('>'), "{token}");
    let answer = propfind(&ann, &own, "0", "<D:lockdiscovery/>");
    assert!(answer.xml().contains("<D:activelock>"), "{}", shown(&answer));
    let answer = ann.send("UNLOCK", &own, &[("Lock-Token", &token)], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));

    let answer = lock(&dav.client(BOB), &book_path(&seeded.bob, &seeded.shared_book));
    assert_eq!(answer.status, 403, "a reader cannot lock: {}", shown(&answer));
    assert!(answer.xml().contains("need-privileges"), "{}", shown(&answer));
    let answer = lock(&ann, &book_path(&seeded.ann, &seeded.shared_book));
    assert_eq!(answer.status, 200, "the owner locks it: {}", shown(&answer));

    let allow = |answer: &DavAnswer| answer.header("allow").map(str::to_string);
    let answer = ann.send("OPTIONS", &own, &[], b"");
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    assert_eq!(allow(&answer).as_deref(), Some("OPTIONS, PROPFIND, PROPPATCH, DELETE, REPORT, LOCK, UNLOCK"));
    let answer = ann.send("OPTIONS", &format!("{own}card-pref.vcf"), &[], b"");
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    assert_eq!(allow(&answer).as_deref(), Some("OPTIONS, GET, HEAD, PUT, DELETE, COPY, MOVE, PROPFIND, LOCK, UNLOCK"));
    let hidden = ann.send("OPTIONS", &format!("{}bob-card.vcf", book_path(&seeded.ann, &seeded.bob_book)), &[], b"");
    assert_eq!(hidden.status, 404, "{}", shown(&hidden));
    let elsewhere = ann.send("OPTIONS", &format!("{own}bob-card.vcf"), &[], b"");
    assert_eq!(elsewhere.status, 404, "a card of another book: {}", shown(&elsewhere));
    assert_eq!((hidden.status, &hidden.body), (elsewhere.status, &elsewhere.body));
}

/// D6 (S4): after the mapping step, the live watches of `dav` hold the watch of the book entry (objects collection,
/// objects parent) beside the folder watch of `drive` and the calendar watch of `calendar`.
#[test]
fn the_book_watch_is_live() {
    let dav = DavApp::start();
    let answer = propfind(&dav.client(ANN), &format!("/dav/card/{}/", dav.seeded.ann), "0", "<D:resourcetype/>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let DavApp { data, server, .. } = dav;
    drop(server);
    let conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
    let watches: BTreeSet<(String, String)> = conn
        .prepare("SELECT collection, scope_column FROM _horizons WHERE live = 1 AND package = 'dav'")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let want: BTreeSet<(String, String)> = [("calendar/events", "calendar"), ("contacts/cards", "book"), ("drive/items", "parent")]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    assert_eq!(watches, want);
}
