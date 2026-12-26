//! PUT, GET, DELETE, COPY, MOVE and LOCK of cards (plan dav-4, Task 3, V2, V7-V13; DAV spec sections 9.5, 15, 16.1-16.4;
//! plan rulings 3-7 and 11, O1, R-C5, R-C10; plan dav-3 rulings 9, FR-2, S22). Each `.vcf` input is a file in
//! `crates/ferrobase-pkg-dav/tests/fixtures/vcard/put/` or a seed card of `example/packages/contacts/seed-assets/`.
//!
//! Test rules: no sleep, no poll, no time bound. No password and no `Authorization` header goes into a failure message:
//! each assert names a status, a header of the answer or a body of the answer.
#![cfg(unix)]
use crate::dav_support;

use std::collections::BTreeSet;
use std::path::Path;

use dav_support::{DavAnswer, DavApp, DavClient};
use ferrobase_pkg_dav::object::etag::etag_of;
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";

/// The bytes of the fixture `name` of the card PUT tests.
fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-pkg-dav/tests/fixtures/vcard/put").join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The bytes of the seed card `name` as the seed stores them (CRLF).
fn seed_card(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/packages/contacts/seed-assets").join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.replace("\r\n", "\n").replace('\n', "\r\n").into_bytes()
}

/// The status and the body of an answer, for a failure message.
fn shown(answer: &DavAnswer) -> String {
    format!("{} {}", answer.status, answer.xml())
}

/// The path of the card `name` in the book `book` of the home of `user`.
fn card(user: &str, book: &str, name: &str) -> String {
    format!("/dav/card/{user}/contacts/{book}/{name}")
}

/// The path of the book `book` of the home of `user`.
fn book(user: &str, book: &str) -> String {
    format!("/dav/card/{user}/contacts/{book}/")
}

/// A `PUT` of `body` as `text/vcard` with the more headers `headers`.
fn put(client: &DavClient, path: &str, body: &[u8], headers: &[(&str, &str)]) -> DavAnswer {
    let mut all = vec![("Content-Type", "text/vcard; charset=utf-8")];
    all.extend_from_slice(headers);
    client.send("PUT", path, &all, body)
}

/// A `GET` of `path` with the more headers `headers`.
fn get(client: &DavClient, path: &str, headers: &[(&str, &str)]) -> DavAnswer {
    client.send("GET", path, headers, b"")
}

/// The unfolded content lines of a body.
fn lines(answer: &DavAnswer) -> Vec<String> {
    let text = String::from_utf8_lossy(&answer.body).into_owned();
    let mut out: Vec<String> = Vec::new();
    for line in text.split("\r\n").filter(|line| !line.is_empty()) {
        match (line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')), out.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => out.push(line.to_string()),
        }
    }
    out
}

/// The cards that a sync read of `user` gives (also the soft-deleted ones).
fn cards(dav: &DavApp, user: &str) -> Vec<Value> {
    dav.sync_rows(user, "contacts/cards")
}

/// The card of the book `book` whose `dav_name` is `name`, as `user` reads it.
fn card_named(dav: &DavApp, user: &str, book: &str, name: &str) -> Option<Value> {
    cards(dav, user).into_iter().find(|row| row["book"] == book && row["dav_name"] == name)
}

/// The card `id`, as `user` reads it.
fn card_row(dav: &DavApp, user: &str, id: &str) -> Option<Value> {
    cards(dav, user).into_iter().find(|row| row["id"] == id)
}

/// The cards of `user` whose UID is `uid`.
fn cards_of_uid(dav: &DavApp, user: &str, uid: &str) -> Vec<Value> {
    cards(dav, user).into_iter().filter(|row| row["uid"] == uid).collect()
}

/// A web write of `ops` by `user`, which must pass.
fn web_write(dav: &DavApp, user: &str, ops: Value) {
    let answer = dav.sync_write(user, ops);
    assert!(answer["error"].is_null(), "the web write failed: {answer}");
}

/// The text of the file `path` of `app` with `text` added to its end.
fn append_to(app: &Path, path: &str, text: &str) {
    let file = app.join(path);
    let old = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, old + text).unwrap();
}

/// A `LOCK` of `path` with an exclusive write lock.
fn lock(client: &DavClient, path: &str) -> DavAnswer {
    let body = "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:lockinfo xmlns:D=\"DAV:\"><D:lockscope><D:exclusive/></D:lockscope>\
                <D:locktype><D:write/></D:locktype><D:owner><D:href>mailto:x@example.test</D:href></D:owner></D:lockinfo>";
    client.send("LOCK", path, &[("Content-Type", "application/xml; charset=utf-8"), ("Depth", "0")], body.as_bytes())
}

/// The hrefs of the responses of a multistatus, as a set.
fn hrefs(xml: &str) -> BTreeSet<String> {
    xml.split("<D:response>")
        .skip(1)
        .filter_map(|part| part.strip_prefix("<D:href>")?.split("</D:href>").next())
        .map(str::to_string)
        .collect()
}

/// A new web card of `book` with the test id of `key` and the full name `name`.
fn web_card(book: &str, key: &str, name: &str) -> Value {
    json!({
        "id": test_id(key), "book": book, "uid": format!("{key}@example.test"), "full_name": name,
        "email": format!("{key}@example.test"), "kind": "individual",
    })
}

/// V2 (spec 15, 16.1; ruling 4; Review Focus 5): each precondition of a card PUT refuses with its status and its CardDAV
/// element, and no row is written. The twin: a good card at the same name is 201.
#[test]
fn each_precondition_refuses_and_writes_nothing() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = card(ann, &seeded.ann_book, "v2.vcf");
    let mut wrong = Vec::new();
    let mut judge = |case: &str, answer: DavAnswer, status: u16, element: &str| {
        if answer.status != status || !answer.xml().contains(&format!("CARD:{element}")) {
            wrong.push(format!("{case}: {}", shown(&answer)));
        }
    };
    for (name, status, element) in [
        ("p03-no-uid.vcf", 400, "valid-address-data"),
        ("p04-vcalendar.vcf", 400, "valid-address-data"),
        ("p08-two-cards.vcf", 400, "valid-address-data"),
        ("p07-3.0-no-fn.vcf", 400, "valid-address-data"),
        ("p06-version-2.1.vcf", 415, "supported-address-data"),
    ] {
        judge(name, put(&client, &path, &fixture(name), &[]), status, element);
    }
    for kind in ["text/x-vcard", "text/plain", "text/calendar"] {
        let answer = client.send("PUT", &path, &[("Content-Type", kind)], &fixture("p01-new.vcf"));
        judge(kind, answer, 415, "supported-address-data");
    }
    judge("not UTF-8", put(&client, &path, &[0xff, 0xfe, 0x00], &[]), 400, "valid-address-data");
    judge("over maxObjectBytes", put(&client, &path, &vec![b'x'; 10_485_761], &[]), 413, "max-resource-size");
    let conflict = put(&client, &path, &fixture("p05-conflict.vcf"), &[]);
    let href = format!("<D:href>{}</D:href>", card(ann, &seeded.ann_book, "card-pref.vcf"));
    let conflict_xml = conflict.xml();
    judge("p05-conflict.vcf", conflict, 409, "no-uid-conflict");
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(conflict_xml.contains(&href), "the conflict names the href: {conflict_xml}");
    assert!(card_named(&dav, ann, &seeded.ann_book, "v2.vcf").is_none(), "no row is made");
    assert_eq!(cards_of_uid(&dav, ann, "7d1c3a52-5b0e-4f7a-9a64-0c2f1e8b4a11").len(), 1, "no second row of the UID");

    let answer = put(&client, &path, &fixture("p01-new.vcf"), &[]);
    assert_eq!(answer.status, 201, "the twin: {}", shown(&answer));
    assert!(card_named(&dav, ann, &seeded.ann_book, "v2.vcf").is_some());
}

/// V7 (spec 16.3, 16.4; ruling 6; Review Focus 2): a web edit of the main email of the seed card with three emails and a
/// PHOTO. GET gives the card with the `pref` email changed, the other two emails and the PHOTO kept, and a new ETag; a
/// PUT with the old ETag is 412 and changes nothing; a PUT with the new ETag is 204.
#[test]
fn a_web_edit_of_the_email_and_an_old_etag() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = card(ann, &seeded.ann_book, "card-pref.vcf");
    let first = get(&client, &path, &[]);
    assert_eq!(first.status, 200, "{}", shown(&first));
    let stored = seed_card("card-pref.vcf");
    assert_eq!(first.body, stored, "the stored bytes");
    let old = first.header("etag").unwrap_or_default().to_string();
    assert_eq!(old, etag_of(&stored));

    let set = json!({ "email": "petra.new@example.test" });
    web_write(&dav, ann, json!([{ "op": "update", "collection": "contacts/cards", "id": seeded.card_pref, "set": set }]));
    let merged = get(&client, &path, &[]);
    assert_eq!(merged.status, 200, "{}", shown(&merged));
    let text = lines(&merged);
    for line in ["EMAIL;PREF=1;TYPE=home:petra.new@example.test", "EMAIL;TYPE=work:petra.work@example.test", "EMAIL:petra.old@example.test"]
    {
        assert!(text.iter().any(|have| have == line), "{line}: {text:?}");
    }
    assert!(text.iter().any(|line| line.starts_with("PHOTO:data:image/gif;base64,")), "{text:?}");
    assert!(!text.iter().any(|line| line.contains("Petra@Example.test")), "{text:?}");
    let new = merged.header("etag").unwrap_or_default().to_string();
    assert_eq!(new, etag_of(&merged.body), "the ETag of the merged text");
    assert_ne!(new, old);

    let changed = fixture("p05-conflict.vcf");
    let answer = put(&client, &path, &changed, &[("If-Match", &old)]);
    assert_eq!(answer.status, 412, "{}", shown(&answer));
    let row = card_row(&dav, ann, &seeded.card_pref).unwrap_or_else(|| panic!("no row"));
    assert_eq!((&row["email"], &row["full_name"]), (&json!("petra.new@example.test"), &json!("Petra Prefer")), "nothing changed");
    let answer = put(&client, &path, &changed, &[("If-Match", &new)]);
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    assert_eq!(get(&client, &path, &[]).body, changed, "the client's bytes");
}

/// V8 (spec 15, 16.1, 16.2; ruling 5, O1): a PUT stores the bytes and the index; GET gives the bytes with `text/vcard`;
/// `Accept: text/vcard; version=3.0` on the 4.0 card gives a 3.0 card with the same ETag, and `version=4.0` on the 3.0
/// Apple card a 4.0 card with the ETag of its plain GET.
#[test]
fn put_and_get_bytes() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = card(ann, &seeded.ann_book, "new.vcf");
    let bytes = fixture("p01-new.vcf");
    let answer = put(&client, &path, &bytes, &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let etag = etag_of(&bytes);
    assert_eq!(answer.header("etag"), Some(etag.as_str()));
    let row = card_named(&dav, ann, &seeded.ann_book, "new.vcf").unwrap_or_else(|| panic!("no row"));
    assert_eq!(row["vcf"], json!(String::from_utf8(bytes.clone()).unwrap_or_default()), "byte for byte");
    let index = json!({
        "uid": row["uid"], "full_name": row["full_name"], "given_name": row["given_name"], "family_name": row["family_name"],
        "email": row["email"], "phone": row["phone"], "org": row["org"], "kind": row["kind"],
    });
    assert_eq!(
        index,
        json!({
            "uid": "put-1@example.test", "full_name": "Pia Put", "given_name": "Pia", "family_name": "Put",
            "email": "pia@example.test", "phone": "+1 555 0101", "org": null, "kind": "individual",
        })
    );
    assert!(row["vcf_mark"].as_str().is_some_and(|mark| mark.len() == 32), "{row}");

    let plain = get(&client, &path, &[]);
    assert_eq!((plain.status, &plain.body), (200, &bytes), "{}", shown(&plain));
    assert_eq!(plain.header("etag"), Some(etag.as_str()));
    assert!(plain.header("content-type").is_some_and(|kind| kind.starts_with("text/vcard")), "{:?}", plain.header("content-type"));

    let three = get(&client, &path, &[("Accept", "text/vcard; version=3.0")]);
    assert_eq!(three.status, 200, "{}", shown(&three));
    let text = lines(&three);
    assert!(text.iter().any(|line| line == "VERSION:3.0"), "{text:?}");
    assert!(text.iter().any(|line| line == "FN:Pia Put"), "{text:?}");
    assert!(text.iter().any(|line| line == "X-FERROBASE-TEST:kept as sent"), "{text:?}");
    assert_eq!(three.header("etag"), Some(etag.as_str()), "O1: the ETag of the stored version");
    assert_eq!(three.header("content-length").and_then(|length| length.parse::<usize>().ok()), Some(three.body.len()));

    let apple = card(ann, &seeded.ann_book, "apple-card.vcf");
    let stored = get(&client, &apple, &[]);
    assert_eq!(stored.body, seed_card("apple-card.vcf"), "a GET with no version gives the stored 3.0 bytes");
    let four = get(&client, &apple, &[("Accept", "text/vcard; version=4.0")]);
    assert_eq!(four.status, 200, "{}", shown(&four));
    let text = lines(&four);
    assert!(text.iter().any(|line| line == "VERSION:4.0"), "{text:?}");
    assert_eq!(four.header("etag"), stored.header("etag"), "O1");
}

/// V9 (spec 12; Review Focus 3): Bob, a `reader` of Ann's book `Shared`, cannot PUT a card there (403
/// `need-privileges`), and no row is made. The twin: Bob's PUT to his own book is 201.
#[test]
fn a_reader_cannot_write() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (bob, client) = (&seeded.bob, dav.client(BOB));
    let answer = put(&client, &card(bob, &seeded.shared_book, "bob.vcf"), &fixture("p01-new.vcf"), &[]);
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("need-privileges"), "{}", shown(&answer));
    assert!(cards_of_uid(&dav, bob, "put-1@example.test").is_empty(), "no row");
    let answer = put(&client, &card(bob, &seeded.bob_book, "bob.vcf"), &fixture("p01-new.vcf"), &[]);
    assert_eq!(answer.status, 201, "the twin: {}", shown(&answer));

    // A MOVE out of `Shared` unbinds the card there: a reader cannot (fix round 1, minor 6). The twin: Bob moves his
    // own card in his own book.
    let destination = card(bob, &seeded.bob_book, "moved.vcf");
    let source = card(bob, &seeded.shared_book, "shared-card.vcf");
    let answer = client.send("MOVE", &source, &[("Destination", &destination)], b"");
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("need-privileges"), "{}", shown(&answer));
    let shared = card_row(&dav, bob, &seeded.shared_card).unwrap_or_else(|| panic!("no shared card"));
    assert_eq!(shared["book"], json!(seeded.shared_book), "the card did not move");
    let answer = client.send("MOVE", &card(bob, &seeded.bob_book, "bob.vcf"), &[("Destination", &destination)], b"");
    assert_eq!(answer.status, 201, "the twin: {}", shown(&answer));
}

/// V10 (spec 10.1, 16.2; ruling 7): a card that a web write made is listed as `<id>.vcf`, and GET gives the 4.0 card
/// built from its index, with its `REV` from the `updated` column; a second GET gives the same bytes.
#[test]
fn a_web_made_card_is_built() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let row = web_card(&seeded.ann_book, "v10-web", "Web Card");
    web_write(&dav, ann, json!([{ "op": "insert", "collection": "contacts/cards", "row": row }]));
    let id = test_id("v10-web");
    let href = card(ann, &seeded.ann_book, &format!("{id}.vcf"));
    let body = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:getetag/></D:prop></D:propfind>"#;
    let listing = client.send("PROPFIND", &book(ann, &seeded.ann_book), &[("Depth", "1")], body.as_bytes());
    assert_eq!(listing.status, 207, "{}", shown(&listing));
    let listed = hrefs(&listing.xml());
    assert!(listed.contains(&href) && listed.contains(&card(ann, &seeded.ann_book, "card-pref.vcf")), "{listed:?}");

    let answer = get(&client, &href, &[]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let updated = card_row(&dav, ann, &id).and_then(|row| row["updated"].as_i64()).unwrap_or_else(|| panic!("no updated"));
    let stamp = time::OffsetDateTime::from_unix_timestamp(updated / 1000).unwrap_or_else(|e| panic!("{e}"));
    let rev = format!(
        "REV:{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        stamp.year(),
        u8::from(stamp.month()),
        stamp.day(),
        stamp.hour(),
        stamp.minute(),
        stamp.second()
    );
    let text = lines(&answer);
    let expected = [
        "BEGIN:VCARD",
        "VERSION:4.0",
        "PRODID:-//Ferrobase//DAV 1//EN",
        "UID:v10-web@example.test",
        "FN:Web Card",
        "N:;;;;",
        "EMAIL:v10-web@example.test",
        rev.as_str(),
        "END:VCARD",
    ];
    assert_eq!(text, expected, "the built card");
    assert_eq!(answer.header("etag"), Some(etag_of(&answer.body).as_str()));
    assert_eq!(get(&client, &href, &[]).body, answer.body, "the build is fixed");
}

/// V11 (spec 13.2, 16.1; Review Focus 3): a MOVE of a card from `Ann` to `Shared` changes its `book`; a COPY makes a
/// second row in the other book; a DELETE with an old `If-Match` is 412 and with the current one 204, and the name is
/// free then.
#[test]
fn move_between_books_and_delete() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let destination = card(ann, &seeded.shared_book, "zoe.vcf");
    let answer = client.send("MOVE", &card(ann, &seeded.ann_book, "zoe.vcf"), &[("Destination", &destination)], b"");
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let moved = card_row(&dav, ann, &seeded.zoe_card).unwrap_or_else(|| panic!("no row"));
    assert_eq!((&moved["book"], &moved["dav_name"]), (&json!(seeded.shared_book), &json!("zoe.vcf")));
    assert_eq!(get(&client, &card(ann, &seeded.ann_book, "zoe.vcf"), &[]).status, 404, "the source is gone");

    let copy_to = card(ann, &seeded.shared_book, "copy.vcf");
    let answer = client.send("COPY", &card(ann, &seeded.ann_book, "card-pref.vcf"), &[("Destination", &copy_to)], b"");
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let copied = card_named(&dav, ann, &seeded.shared_book, "copy.vcf").unwrap_or_else(|| panic!("no copy"));
    assert_eq!(copied["uid"], json!("7d1c3a52-5b0e-4f7a-9a64-0c2f1e8b4a11"));
    let answer =
        client.send("COPY", &card(ann, &seeded.ann_book, "card-pref.vcf"), &[("Destination", &card(ann, &seeded.ann_book, "c.vcf"))], b"");
    assert_eq!(answer.status, 409, "a copy into its own book has its UID: {}", shown(&answer));

    let etag = get(&client, &destination, &[]).header("etag").unwrap_or_default().to_string();
    let answer = client.send("DELETE", &destination, &[("If-Match", "\"00000000000000000000000000000000\"")], b"");
    assert_eq!(answer.status, 412, "{}", shown(&answer));
    let answer = client.send("DELETE", &destination, &[("If-Match", &etag)], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    assert_eq!(get(&client, &destination, &[]).status, 404);
    let deleted = card_row(&dav, ann, &seeded.zoe_card).unwrap_or_else(|| panic!("the soft-deleted row"));
    assert!(deleted["deleted_at"].is_i64() && deleted["dav_name"].is_null(), "{deleted}");
}

/// V12 (ruling 11, R-C5; S1): a group whose member is a card of another book that Ann reads, a card of Bob's book that
/// Ann cannot read, or a UID of no card: each 403 `need-privileges` `dav_group_member_invalid` with the same body, and
/// no row. The twin: a group of two cards of `Ann`, in the 4.0 form and in the 3.0 form, is 201 with its bytes stored.
#[test]
fn group_members_must_be_readable_cards_of_the_book() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = card(ann, &seeded.ann_book, "group.vcf");
    let mut bodies = BTreeSet::new();
    // The hidden card of Bob is first: with no book filter, only the read as Ann refuses it, and the card of `Shared`
    // after it then passes.
    for name in ["g02-member-bob.vcf", "g01-member-shared.vcf", "g03-member-none.vcf"] {
        let answer = put(&client, &path, &fixture(name), &[]);
        assert_eq!(answer.status, 403, "{name}: {}", shown(&answer));
        let xml = answer.xml();
        assert!(xml.contains("need-privileges") && xml.contains("dav_group_member_invalid"), "{name}: {xml}");
        bodies.insert(xml);
    }
    assert_eq!(bodies.len(), 1, "one body for each refusal: {bodies:#?}");
    assert!(cards_of_uid(&dav, ann, "group-1@example.test").is_empty(), "no row");

    for (name, file) in [("four.vcf", "g04-members-4.0.vcf"), ("three.vcf", "g05-members-3.0.vcf")] {
        let bytes = fixture(file);
        let answer = put(&client, &card(ann, &seeded.ann_book, name), &bytes, &[]);
        assert_eq!(answer.status, 201, "{file}: {}", shown(&answer));
        let row = card_named(&dav, ann, &seeded.ann_book, name).unwrap_or_else(|| panic!("no row of {file}"));
        assert_eq!(row["vcf"], json!(String::from_utf8(bytes).unwrap_or_default()), "{file}");
        assert_eq!(row["kind"], json!("group"), "{file}");
    }

    // A soft-deleted card is no member (fix round 1, minor 6): `zoe` was a member of the twins above.
    let zoe = card(ann, &seeded.ann_book, "zoe.vcf");
    let etag = get(&client, &zoe, &[]).header("etag").unwrap_or_default().to_string();
    assert_eq!(client.send("DELETE", &zoe, &[("If-Match", &etag)], b"").status, 204);
    let answer = put(&client, &card(ann, &seeded.ann_book, "deleted.vcf"), &fixture("g07-member-deleted.vcf"), &[]);
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(bodies.contains(&answer.xml()), "the same body: {}", shown(&answer));
    assert!(cards_of_uid(&dav, ann, "group-7@example.test").is_empty(), "no row");
}

/// An edit for [`DavApp::start_edited`]: the read rule of `contacts/cards` hides each card whose full name is `Hidden`,
/// from each user, as `dav_support::hide_titled` does for events.
fn hide_named(app: &Path) {
    let schema = app.join("packages/contacts/schema.ts");
    let text = std::fs::read_to_string(&schema).unwrap_or_else(|e| panic!("{e}"));
    let edits = [
        ("import { and,", "import { and, isNull, ne,"),
        (
            "read: (card): RuleExpr =>\n            or(",
            "read: (card): RuleExpr =>\n            and(or(isNull(card.full_name), ne(card.full_name, 'Hidden')), or(",
        ),
        ("\n            ),\n        create: (card)", "\n            )),\n        create: (card)"),
    ];
    let mut text = text;
    for (from, to) in edits {
        assert!(text.contains(from), "the schema has no {from}");
        text = text.replacen(from, to, 1);
    }
    std::fs::write(&schema, text).unwrap_or_else(|e| panic!("{e}"));
}

/// The answers of V12b in an app: Ann puts the card `Hidden`, then a group whose member is its UID, a group whose member
/// names no card, and a card with the UID of `Hidden`.
fn hidden_member_answers(dav: &DavApp) -> [DavAnswer; 4] {
    let (ann, client) = (&dav.seeded.ann, dav.client(ANN));
    let book = &dav.seeded.ann_book;
    [
        put(&client, &card(ann, book, "hidden.vcf"), &fixture("h03-hidden.vcf"), &[]),
        put(&client, &card(ann, book, "group-hidden.vcf"), &fixture("g06-member-hidden.vcf"), &[]),
        put(&client, &card(ann, book, "group-none.vcf"), &fixture("g03-member-none.vcf"), &[]),
        put(&client, &card(ann, book, "seen.vcf"), &fixture("h04-hidden-uid.vcf"), &[]),
    ]
}

/// V12b (ruling 11; S1, S5; fix round 1): the member read and the UID read are made as the user. A read rule hides the
/// card `Hidden` of Ann's own book, so the book filter does not refuse it. A group whose member is its UID gets the
/// same 403 body as a member that names no card, and a card with its UID is no conflict: it does not name the hidden
/// href. The twin: with no rule edit, the same group is 201.
#[test]
fn a_hidden_card_of_the_same_book_is_no_member() {
    let dav = DavApp::start_edited(hide_named, &[]);
    let [hidden, group, none, seen] = hidden_member_answers(&dav);
    assert_eq!(hidden.status, 201, "{}", shown(&hidden));
    assert_eq!(group.status, 403, "{}", shown(&group));
    assert_eq!(none.status, 403, "{}", shown(&none));
    assert_eq!(group.xml(), none.xml(), "the same body as a member that names no card");
    assert!(group.xml().contains("dav_group_member_invalid"), "{}", shown(&group));
    assert_eq!(seen.status, 201, "a hidden card is no UID conflict: {}", shown(&seen));
    assert!(!seen.xml().contains("hidden.vcf"), "{}", shown(&seen));

    let twin = DavApp::start();
    let [hidden, group, _, _] = hidden_member_answers(&twin);
    assert_eq!(hidden.status, 201, "the twin: {}", shown(&hidden));
    assert_eq!(group.status, 201, "the twin: {}", shown(&group));
}

/// Fix round 2: a card is a group when its text has a kind line OR its `kind` column is `group`. A web write makes a
/// card with two MEMBER lines in `vcf`, no KIND line, and `kind: group`. A COPY and a MOVE of it to `Shared`, where its
/// members are not, are 403 `dav_group_member_invalid`, and nothing is written. The twins: after copies of the members
/// to `Shared`, the COPY is 201, and (with that copy deleted) the MOVE is 201.
#[test]
fn a_group_by_its_kind_column_has_its_members_checked() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let vcf = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:web-group@example.test\r\nFN:Web Group\r\n\
               MEMBER:urn:uuid:7d1c3a52-5b0e-4f7a-9a64-0c2f1e8b4a11\r\nMEMBER:urn:uuid:c4e8a1f3-6d2b-4e9c-8f70-1a3b5c7d9e33\r\n\
               END:VCARD\r\n";
    let mut row = web_card(&seeded.ann_book, "web-group", "Web Group");
    row["vcf"] = json!(vcf);
    row["kind"] = json!("group");
    web_write(&dav, ann, json!([{ "op": "insert", "collection": "contacts/cards", "row": row }]));
    let id = test_id("web-group");
    let source = card(ann, &seeded.ann_book, &format!("{id}.vcf"));
    let copy_to = card(ann, &seeded.shared_book, "copy-group.vcf");
    let move_to = card(ann, &seeded.shared_book, "moved-group.vcf");

    let answer = client.send("COPY", &source, &[("Destination", &copy_to)], b"");
    assert_eq!(answer.status, 403, "COPY: {}", shown(&answer));
    assert!(answer.xml().contains("dav_group_member_invalid"), "COPY: {}", shown(&answer));
    let answer = client.send("MOVE", &source, &[("Destination", &move_to)], b"");
    assert_eq!(answer.status, 403, "MOVE: {}", shown(&answer));
    assert!(answer.xml().contains("dav_group_member_invalid"), "MOVE: {}", shown(&answer));
    assert_eq!(cards_of_uid(&dav, ann, "web-group@example.test").len(), 1, "no copy and no move");
    let stays = card_row(&dav, ann, &id).unwrap_or_else(|| panic!("no row"));
    assert_eq!(stays["book"], json!(seeded.ann_book), "the group did not move");

    for name in ["card-pref.vcf", "zoe.vcf"] {
        let to = card(ann, &seeded.shared_book, name);
        let answer = client.send("COPY", &card(ann, &seeded.ann_book, name), &[("Destination", &to)], b"");
        assert_eq!(answer.status, 201, "{name}: {}", shown(&answer));
    }
    let answer = client.send("COPY", &source, &[("Destination", &copy_to)], b"");
    assert_eq!(answer.status, 201, "the COPY twin: {}", shown(&answer));
    let etag = get(&client, &copy_to, &[]).header("etag").unwrap_or_default().to_string();
    assert_eq!(client.send("DELETE", &copy_to, &[("If-Match", &etag)], b"").status, 204);
    let answer = client.send("MOVE", &source, &[("Destination", &move_to)], b"");
    assert_eq!(answer.status, 201, "the MOVE twin: {}", shown(&answer));
    let moved = card_row(&dav, ann, &id).unwrap_or_else(|| panic!("no row"));
    assert_eq!(moved["book"], json!(seeded.shared_book), "the group moved");
}

/// The `kind` column alone makes a COPY check the members when GET gives the stored text: a PUT stores a group, so the
/// mark is current, then a web write takes the KIND line out of the text and keeps `kind: group`. The COPY of those
/// bytes to `Shared`, where the members are not, is 403 `dav_group_member_invalid`: with no `kind` column the copy would
/// be a card of no group, and no other check would refuse it.
#[test]
fn a_copy_of_stored_bytes_reads_the_kind_column() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let bare = String::from_utf8(fixture("g09-nokind-members-ann.vcf")).unwrap_or_default();
    let group = bare.replace("FN:", "KIND:group\r\nFN:");
    let source = card(ann, &seeded.ann_book, "stored-group.vcf");
    let answer = put(&client, &source, group.as_bytes(), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let row = card_named(&dav, ann, &seeded.ann_book, "stored-group.vcf").unwrap_or_else(|| panic!("no row"));
    let id = row["id"].as_str().unwrap_or_default().to_string();
    let written = dav.sync_write(ann, json!([{ "op": "update", "collection": "contacts/cards", "id": id, "set": { "vcf": bare } }]));
    assert!(written["error"].is_null(), "{written}");
    assert_eq!(get(&client, &source, &[]).body, bare.as_bytes(), "GET gives the stored bytes, with no KIND line");

    let answer = client.send("COPY", &source, &[("Destination", &card(ann, &seeded.shared_book, "copy.vcf"))], b"");
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("dav_group_member_invalid"), "{}", shown(&answer));
    assert_eq!(cards_of_uid(&dav, ann, "group-9@example.test").len(), 1, "no copy");
}

/// A PUT follows the new text, not the stored `kind` column: onto the group `Team`, a text of `KIND:individual` with a
/// MEMBER line of no card is stored, and the card is a group no more. The twin: the same line in a text of `KIND:group`
/// is 403 `dav_group_member_invalid`.
#[test]
fn a_put_over_a_group_follows_the_new_text() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = card(ann, &seeded.ann_book, "team.vcf");
    let text = |kind: &str| {
        format!(
            "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:9a0b1c2d-3e4f-4a5b-8c6d-7e8f9a0b1c44\r\nKIND:{kind}\r\nFN:Team\r\n\
             MEMBER:urn:uuid:ffffffff-0000-4000-8000-000000000000\r\nEND:VCARD\r\n"
        )
    };
    let answer = put(&client, &path, text("group").as_bytes(), &[]);
    assert_eq!(answer.status, 403, "the twin: {}", shown(&answer));
    assert!(answer.xml().contains("dav_group_member_invalid"), "{}", shown(&answer));

    let answer = put(&client, &path, text("individual").as_bytes(), &[]);
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let team = card_row(&dav, ann, &seeded.ann_group).unwrap_or_else(|| panic!("no team"));
    assert_eq!(team["kind"], json!("individual"), "{team}");
}

/// Ruling 11 for MOVE (fix round 1): a MOVE of a group to a book that does not hold its members is 403
/// `dav_group_member_invalid` and moves nothing. The twin: after copies of the two members to that book, the MOVE is
/// 201.
#[test]
fn a_moved_group_needs_its_members_in_the_target() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let source = card(ann, &seeded.ann_book, "team.vcf");
    let destination = card(ann, &seeded.shared_book, "team.vcf");
    let answer = client.send("MOVE", &source, &[("Destination", &destination)], b"");
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("dav_group_member_invalid"), "{}", shown(&answer));
    let team = card_row(&dav, ann, &seeded.ann_group).unwrap_or_else(|| panic!("no team"));
    assert_eq!(team["book"], json!(seeded.ann_book), "the group did not move");

    for name in ["card-pref.vcf", "zoe.vcf"] {
        let to = card(ann, &seeded.shared_book, name);
        let answer = client.send("COPY", &card(ann, &seeded.ann_book, name), &[("Destination", &to)], b"");
        assert_eq!(answer.status, 201, "{name}: {}", shown(&answer));
    }
    let answer = client.send("MOVE", &source, &[("Destination", &destination)], b"");
    assert_eq!(answer.status, 201, "the twin: {}", shown(&answer));
    let team = card_row(&dav, ann, &seeded.ann_group).unwrap_or_else(|| panic!("no team"));
    assert_eq!(team["book"], json!(seeded.shared_book), "the group moved");
}

/// The rule runs before the member check: Bob, a `reader` of `Shared`, who sends there a group with a member that is no
/// card of `Shared` (a MOVE and a COPY of his group, and a PUT) gets the refusal of the rule, so he learns nothing of
/// the members. The twin of the member check for a user who can write is `a_moved_group_needs_its_members_in_the_target`.
#[test]
fn a_reader_learns_nothing_of_the_members_of_a_group() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (bob, client) = (&seeded.bob, dav.client(BOB));
    let source = card(bob, &seeded.bob_book, "bob-group.vcf");
    let destination = card(bob, &seeded.shared_book, "group.vcf");
    let answers = [
        ("MOVE", client.send("MOVE", &source, &[("Destination", &destination)], b"")),
        ("COPY", client.send("COPY", &source, &[("Destination", &destination)], b"")),
        ("PUT", put(&client, &destination, &fixture("g03-member-none.vcf"), &[])),
    ];
    for (method, answer) in answers {
        assert_eq!(answer.status, 403, "{method}: {}", shown(&answer));
        let xml = answer.xml();
        assert!(xml.contains("need-privileges") && !xml.contains("dav_group_member_invalid"), "{method}: {xml}");
    }
    let group = card_row(&dav, bob, &seeded.bob_group).unwrap_or_else(|| panic!("no group"));
    assert_eq!(group["book"], json!(seeded.bob_book), "the group did not move");
}

/// A web card of the book `book` with the test id of `key`, the `.vcf` text of the fixture `file` and the `kind` column
/// `kind`.
fn web_vcf_card(book: &str, key: &str, file: &str, kind: &str) -> Value {
    let mut row = web_card(book, key, key);
    row["vcf"] = json!(String::from_utf8(fixture(file)).unwrap_or_default());
    row["kind"] = json!(kind);
    row
}

/// The `writeResult` of a web insert of `row` into `contacts/cards` by `user`.
fn web_insert(dav: &DavApp, user: &str, row: Value) -> Value {
    dav.sync_write(user, json!([{ "op": "insert", "collection": "contacts/cards", "row": row }]))
}

/// The refusal of a write guard of a group member (plan dav-4, Task 3c): `rejected` with the reason
/// `dav_group_member_invalid`.
fn member_refusal(answer: &Value) -> Value {
    assert_eq!(answer["error"]["code"], "rejected", "{answer}");
    assert_eq!(answer["error"]["reason"], "dav_group_member_invalid", "{answer}");
    answer["error"].clone()
}

/// V12c (plan dav-4, Task 3c, condition 2; ruling 11; S1): a web write (the record API) of a group card runs the member
/// check too. A group whose member is a card of Bob's book that Ann cannot read, a card of `Shared` (another book), or a
/// UID of no card is refused with one refusal, and no row is stored. A change of `kind` to `group` on a card whose text
/// has a MEMBER line of no card is refused too, and the card keeps its kind. The twins: a group of two cards of Ann's
/// book is stored, and the same change of `kind` on a card whose members are cards of Ann's book passes.
#[test]
fn a_web_write_of_a_group_checks_its_members() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, book) = (&seeded.ann, &seeded.ann_book);
    let mut refusals = BTreeSet::new();
    for (key, file) in [("v12c-bob", "g02-member-bob.vcf"), ("v12c-shared", "g01-member-shared.vcf"), ("v12c-none", "g03-member-none.vcf")]
    {
        let answer = web_insert(&dav, ann, web_vcf_card(book, key, file, "group"));
        refusals.insert(member_refusal(&answer).to_string());
        assert!(card_row(&dav, ann, &test_id(key)).is_none(), "{file}: no row");
    }
    assert_eq!(refusals.len(), 1, "one refusal for each case: {refusals:#?}");
    let twin = web_insert(&dav, ann, web_vcf_card(book, "v12c-ann", "g04-members-4.0.vcf", "group"));
    assert!(twin["error"].is_null(), "the twin: {twin}");
    assert!(card_row(&dav, ann, &test_id("v12c-ann")).is_some(), "the twin is stored");

    let to_group = |key: &str| {
        dav.sync_write(ann, json!([{ "op": "update", "collection": "contacts/cards", "id": test_id(key), "set": { "kind": "group" } }]))
    };
    let stored = web_insert(&dav, ann, web_vcf_card(book, "v12c-later", "g08-nokind-member-none.vcf", "individual"));
    assert!(stored["error"].is_null(), "a card that is no group has no member to check: {stored}");
    assert!(refusals.contains(&member_refusal(&to_group("v12c-later")).to_string()), "the same refusal");
    let later = card_row(&dav, ann, &test_id("v12c-later")).unwrap_or_else(|| panic!("no row"));
    assert_eq!(later["kind"], "individual", "the refused update changed nothing");
    let stored = web_insert(&dav, ann, web_vcf_card(book, "v12c-good", "g09-nokind-members-ann.vcf", "individual"));
    assert!(stored["error"].is_null(), "{stored}");
    let twin = to_group("v12c-good");
    assert!(twin["error"].is_null(), "the twin: {twin}");
    let later = card_row(&dav, ann, &test_id("v12c-good")).unwrap_or_else(|| panic!("no row"));
    assert_eq!(later["kind"], "group", "the twin changed the kind");
}

/// The op of a sync batch that inserts `row` into `contacts/cards`.
fn card_insert(row: Value) -> Value {
    json!({ "op": "insert", "collection": "contacts/cards", "row": row })
}

/// The op of a sync batch that updates the card `key` of `contacts/cards` with `set`.
fn card_update(key: &str, set: Value) -> Value {
    json!({ "op": "update", "collection": "contacts/cards", "id": test_id(key), "set": set })
}

/// The text of the fixture `file`, as the value of the `vcf` column.
fn vcf_of(file: &str) -> Value {
    json!(String::from_utf8(fixture(file)).unwrap_or_default())
}

/// V12e (plan dav-4, Task 3c, fix round 1, item 1): the guard of each op of one batch sees the row after the earlier ops
/// of the batch on the same card, so two ops cannot each pass with half of a bad group. On a card that is no group:
/// a new text with no KIND line and a MEMBER of no card, then `kind` = `group`, is refused; so is the other order, and
/// a bad group text with a soft delete, then the undelete. A batch that makes the card and then changes its kind is
/// refused for its member too. No op of a refused batch is stored. The twins: the same batches with members of Ann's book
/// pass.
#[test]
fn a_batch_gives_each_guard_the_row_after_the_earlier_ops() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, book) = (&seeded.ann, &seeded.ann_book);
    let stored = web_insert(&dav, ann, web_vcf_card(book, "v12e-card", "g09-nokind-members-ann.vcf", "individual"));
    assert!(stored["error"].is_null(), "{stored}");
    let deleted = json!(1_700_000_000_000_i64);
    let set = |set: Value| card_update("v12e-card", set);
    let (to_group, undelete) = (json!({ "kind": "group" }), json!({ "deleted_at": null }));
    let bad_text = json!({ "vcf": vcf_of("g08-nokind-member-none.vcf") });
    let bad_new = card_insert(web_vcf_card(book, "v12e-new", "g08-nokind-member-none.vcf", "individual"));
    let refused = [
        ("text, then kind", json!([set(bad_text.clone()), set(to_group.clone())])),
        ("kind, then text", json!([set(to_group.clone()), set(bad_text)])),
        (
            "delete, then undelete",
            json!([set(json!({ "vcf": vcf_of("g03-member-none.vcf"), "deleted_at": deleted })), set(undelete.clone())]),
        ),
        ("insert, then kind", json!([bad_new, card_update("v12e-new", to_group.clone())])),
    ];
    for (case, batch) in refused {
        member_refusal(&dav.sync_write(ann, batch));
        let card = card_row(&dav, ann, &test_id("v12e-card")).unwrap_or_else(|| panic!("{case}: no row"));
        assert_eq!((&card["kind"], &card["deleted_at"]), (&json!("individual"), &Value::Null), "{case}: nothing was stored");
        assert_eq!(card["vcf"], vcf_of("g09-nokind-members-ann.vcf"), "{case}: the text did not change");
        assert!(card_row(&dav, ann, &test_id("v12e-new")).is_none(), "{case}: no new row");
    }

    let good_new = card_insert(web_vcf_card(book, "v12e-new", "g09-nokind-members-ann.vcf", "individual"));
    let twins = [
        ("text, then kind", json!([set(json!({ "vcf": vcf_of("g04-members-4.0.vcf") })), set(to_group.clone())])),
        ("insert, then kind", json!([good_new, card_update("v12e-new", to_group)])),
        ("delete, then undelete", json!([set(json!({ "deleted_at": deleted })), set(undelete)])),
    ];
    for (case, batch) in twins {
        let answer = dav.sync_write(ann, batch);
        assert!(answer["error"].is_null(), "the twin {case}: {answer}");
    }
    let card = card_row(&dav, ann, &test_id("v12e-card")).unwrap_or_else(|| panic!("no row"));
    assert_eq!((&card["kind"], &card["deleted_at"]), (&json!("group"), &Value::Null), "the twins were stored");
    let new = card_row(&dav, ann, &test_id("v12e-new")).unwrap_or_else(|| panic!("no new row"));
    assert_eq!(new["kind"], "group", "the twin made the group");
}

/// The answers of two sync writes of the card `key` of Ann that come at the same time: W1 sets `first` and is held after
/// its guards; W2 sets `second` and commits; then W1 goes on. The server holds the first write after its guards that
/// comes after the arm (`--test-hold-after-guards`).
fn race(dav: &DavApp, log: &dav_support::ServerLog, stdin: &mut std::process::ChildStdin, key: &str, sets: [Value; 2]) -> [Value; 2] {
    use std::io::Write as _;
    let ann = &dav.seeded.ann;
    let [first, second] = sets;
    writeln!(stdin, "arm").unwrap();
    log.first_of(&["guards_armed"]);
    std::thread::scope(|scope| {
        let w1 = ferrobase_log::spawn_scoped(scope, || dav.sync_write(ann, json!([card_update(key, first)])));
        log.first_of(&["guards_held"]);
        let w2 = dav.sync_write(ann, json!([card_update(key, second)]));
        writeln!(stdin, "release").unwrap();
        [w1.join().unwrap(), w2]
    })
}

/// The answer of a PUT of `p02-changed.vcf` over Ann's card `new.vcf` (made by a PUT of `p01-new.vcf`) whose row changes
/// after the guards of each of the first `conflicts` attempts of the write: a web update of the card (`note`) between the
/// hold after the guards and the writer. Before the release of attempt `n`, the test arms the hold of attempt `n + 1`.
fn put_with_conflicts(conflicts: usize) -> (DavApp, DavAnswer) {
    use std::io::Write as _;
    let (dav, log, mut stdin) = DavApp::start_held_guards();
    let (ann, client) = (dav.seeded.ann.clone(), dav.client(ANN));
    let path = card(&ann, &dav.seeded.ann_book, "new.vcf");
    let made = put(&client, &path, &fixture("p01-new.vcf"), &[]);
    assert_eq!(made.status, 201, "{}", shown(&made));
    let id = card_named(&dav, &ann, &dav.seeded.ann_book, "new.vcf").unwrap_or_else(|| panic!("no row"))["id"].clone();
    if conflicts > 0 {
        writeln!(stdin, "arm").unwrap();
        log.first_of(&["guards_armed"]);
    }
    let answer = std::thread::scope(|scope| {
        let changed = ferrobase_log::spawn_scoped(scope, || put(&client, &path, &fixture("p02-changed.vcf"), &[]));
        for number in 0..conflicts {
            log.first_of(&["guards_held"]);
            let op = json!({ "op": "update", "collection": "contacts/cards", "id": id, "set": { "note": format!("between {number}") } });
            web_write(&dav, &ann, json!([op]));
            if number + 1 < conflicts {
                writeln!(stdin, "arm").unwrap();
                log.first_of(&["guards_armed"]);
            }
            writeln!(stdin, "release").unwrap();
        }
        changed.join().unwrap()
    });
    (dav, answer)
}

/// Plan dav-4, Task 3e (choice 3, condition c): a card PUT whose row changes after the guards of each of its 3 attempts
/// is 503 with `Retry-After: 1`, because a DAV client sends a 503 again and takes a 409 of a PUT as final. Nothing of
/// the PUT is stored. The twin: with 2 conflicts, attempt 3 stores the PUT (204).
#[test]
fn a_card_put_whose_row_changes_in_each_attempt_is_503_with_retry_after() {
    let (dav, answer) = put_with_conflicts(3);
    assert_eq!(answer.status, 503, "{}", shown(&answer));
    assert_eq!(answer.header("retry-after"), Some("1"));
    let ann = &dav.seeded.ann;
    let row = card_named(&dav, ann, &dav.seeded.ann_book, "new.vcf").unwrap_or_else(|| panic!("no row"));
    assert_eq!((&row["full_name"], &row["note"]), (&json!("Pia Put"), &json!("between 2")), "the PUT stored nothing");

    let (dav, answer) = put_with_conflicts(2);
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let ann = &dav.seeded.ann;
    let row = card_named(&dav, ann, &dav.seeded.ann_book, "new.vcf").unwrap_or_else(|| panic!("no row"));
    assert_eq!(row["full_name"], "Pia Changed", "the twin is stored after its retries");
}

/// A JS guard of the updates of `contacts/books` that passes each: the update of a book PROPPATCH then records the
/// version of the book row, and the writer checks it.
const BOOK_GUARD: &str = "\nhooks.guard('contacts/books', 'update', () => {})\n";

/// The answer of a PROPPATCH of the display name of Ann's book whose row changes after the guards of each of the first
/// `conflicts` attempts of its update: a web update of the book (`description`) between the hold and the writer.
fn book_proppatch_with_conflicts(conflicts: usize) -> (DavApp, DavAnswer) {
    use std::io::Write as _;
    let (dav, log, mut stdin) = DavApp::start_held_guards_edited(|app| append_to(app, "packages/contacts/server/index.ts", BOOK_GUARD));
    let (ann, client) = (dav.seeded.ann.clone(), dav.client(ANN));
    let id = dav.seeded.ann_book.clone();
    let path = book(&ann, &id);
    let body = r#"<?xml version="1.0" encoding="utf-8"?><D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><D:displayname>Renamed</D:displayname></D:prop></D:set></D:propertyupdate>"#;
    if conflicts > 0 {
        writeln!(stdin, "arm").unwrap();
        log.first_of(&["guards_armed"]);
    }
    let answer = std::thread::scope(|scope| {
        let patched =
            ferrobase_log::spawn_scoped(scope, || client.send("PROPPATCH", &path, &[("Content-Type", "application/xml")], body.as_bytes()));
        for number in 0..conflicts {
            log.first_of(&["guards_held"]);
            let op =
                json!({ "op": "update", "collection": "contacts/books", "id": id, "set": { "description": format!("between {number}") } });
            web_write(&dav, &ann, json!([op]));
            if number + 1 < conflicts {
                writeln!(stdin, "arm").unwrap();
                log.first_of(&["guards_armed"]);
            }
            writeln!(stdin, "release").unwrap();
        }
        patched.join().unwrap()
    });
    (dav, answer)
}

/// Plan dav-4, Task 3e, fix round 1: a book PROPPATCH whose book row changes after the guards of each of its 3 attempts
/// is 503 with `Retry-After: 1`, not 500, and the name is not stored. The twin: with 2 conflicts, attempt 3 stores the
/// name (207).
#[test]
fn a_book_proppatch_whose_row_changes_in_each_attempt_is_503_with_retry_after() {
    let name_of = |dav: &DavApp| {
        let books = dav.sync_rows(&dav.seeded.ann, "contacts/books");
        let book = books.into_iter().find(|row| row["id"] == dav.seeded.ann_book.as_str()).unwrap_or_else(|| panic!("no book"));
        book["name"].clone()
    };
    let (dav, answer) = book_proppatch_with_conflicts(3);
    assert_eq!(answer.status, 503, "{}", shown(&answer));
    assert_eq!(answer.header("retry-after"), Some("1"));
    assert_ne!(name_of(&dav), "Renamed", "the PROPPATCH stored nothing");

    let (dav, answer) = book_proppatch_with_conflicts(2);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert_eq!(name_of(&dav), "Renamed", "the twin is stored after its retries");
}

/// V12g (plan dav-4, Task 3d; S2): two writes of one card that come at the same time cannot make a bad group. W1 sets
/// `kind` to `group` on a card whose text has no MEMBER line (it passes its guard) and waits after its guard. W2 sets the
/// text to one with a MEMBER of no card and no KIND line (no group: it passes) and commits. Before Task 3d, W1 then
/// committed too, and the card was a group with a bad member. Now the writer refuses W1 with `write_conflict`, its guard
/// runs again on the new text, and it is refused with `dav_group_member_invalid`. The twin: W2 sets a text whose members
/// are cards of Ann's book, and W1 is stored after its retry.
#[test]
fn two_writes_at_the_same_time_cannot_make_a_bad_group() {
    let cases = [("bad", "g08-nokind-member-none.vcf"), ("twin", "g09-nokind-members-ann.vcf")];
    for (case, text) in cases {
        let (dav, log, mut stdin) = DavApp::start_held_guards();
        let (ann, book) = (&dav.seeded.ann, &dav.seeded.ann_book);
        let stored = web_insert(&dav, ann, web_card(book, "v12g-card", "Race Card"));
        assert!(stored["error"].is_null(), "{case}: {stored}");
        let [w1, w2] = race(&dav, &log, &mut stdin, "v12g-card", [json!({ "kind": "group" }), json!({ "vcf": vcf_of(text) })]);
        assert!(w2["error"].is_null(), "{case}: W2 passes its guard: {w2}");
        let card = card_row(&dav, ann, &test_id("v12g-card")).unwrap_or_else(|| panic!("{case}: no row"));
        assert_eq!(card["vcf"], vcf_of(text), "{case}: W2 is stored");
        if case == "bad" {
            member_refusal(&w1);
            assert_eq!(card["kind"], "individual", "the bad group is not stored");
        } else {
            assert!(w1["error"].is_null(), "the twin is stored after its retry: {w1}");
            assert_eq!(card["kind"], "group", "the twin changed the kind");
        }
    }
}

/// V12f (plan dav-4, Task 3c, fix round 1, item 2; fail closed): a web write of a card text that does not parse is refused
/// with the reason of the DAV answer 400 `valid-address-data` (`dav_vcard_invalid`), and nothing is stored: a group text
/// with a MEMBER of no card and a line after its END (a lenient client reads the first card), a text of two cards, and
/// an update of a stored group with the text with the line after its END. The twins: a good group text, and an update of
/// the group with a good text.
#[test]
fn a_web_card_text_that_does_not_parse_is_refused() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, book) = (&seeded.ann, &seeded.ann_book);
    let invalid = |answer: &Value| {
        assert_eq!(answer["error"]["code"], "rejected", "{answer}");
        assert_eq!(answer["error"]["reason"], "dav_vcard_invalid", "{answer}");
    };
    invalid(&web_insert(&dav, ann, web_vcf_card(book, "v12f-tail", "g10-group-junk-after-end.vcf", "group")));
    assert!(card_row(&dav, ann, &test_id("v12f-tail")).is_none(), "no row of a text with a line after its END");
    invalid(&web_insert(&dav, ann, web_vcf_card(book, "v12f-two", "p08-two-cards.vcf", "individual")));
    assert!(card_row(&dav, ann, &test_id("v12f-two")).is_none(), "no row of a text of two cards");

    let twin = web_insert(&dav, ann, web_vcf_card(book, "v12f-group", "g04-members-4.0.vcf", "group"));
    assert!(twin["error"].is_null(), "the twin: {twin}");
    invalid(&dav.sync_write(ann, json!([card_update("v12f-group", json!({ "vcf": vcf_of("g10-group-junk-after-end.vcf") }))])));
    let group = card_row(&dav, ann, &test_id("v12f-group")).unwrap_or_else(|| panic!("no row"));
    assert_eq!(group["vcf"], vcf_of("g04-members-4.0.vcf"), "the refused update changed nothing");
    let twin = dav.sync_write(ann, json!([card_update("v12f-group", json!({ "vcf": vcf_of("g09-nokind-members-ann.vcf") }))]));
    assert!(twin["error"].is_null(), "the twin of the update: {twin}");
}

/// V12d (plan dav-4, Task 3c; ruling 11; S1): the member read of the guard of a web write is made as the user. A read
/// rule hides the card `Hidden` of Ann's own book, so the book filter does not refuse it: a web group whose member is
/// its UID is refused. The twin: with no rule edit, the same group is stored.
#[test]
fn a_web_group_of_a_hidden_card_of_the_same_book_is_refused() {
    let group_answer = |dav: &DavApp| {
        let (ann, client) = (&dav.seeded.ann, dav.client(ANN));
        let book = &dav.seeded.ann_book;
        let hidden = put(&client, &card(ann, book, "hidden.vcf"), &fixture("h03-hidden.vcf"), &[]);
        assert_eq!(hidden.status, 201, "{}", shown(&hidden));
        web_insert(dav, ann, web_vcf_card(book, "v12d-group", "g06-member-hidden.vcf", "group"))
    };
    let dav = DavApp::start_edited(hide_named, &[]);
    member_refusal(&group_answer(&dav));
    assert!(card_row(&dav, &dav.seeded.ann, &test_id("v12d-group")).is_none(), "no row");

    let twin = DavApp::start();
    let answer = group_answer(&twin);
    assert!(answer["error"].is_null(), "the twin: {answer}");
}

/// The `dav.hooks` entry of the copy of V13: it refuses a `beforeWrite` of an address book card with the full name
/// `Refuse me`; its `read` hook gives the full name `Busy` for the card `Busy me`, a `kind` of a wrong value for the card
/// `Wrong type` and a calendar key for the card `Wrong key`.
const CARD_HOOK: &str = "\nregistries.provide('dav.hooks', async (input) => {\n\
    if (input.kind !== 'addressbooks') return { ok: true }\n\
    if (input.event === 'beforeWrite' && input.index?.fullName === 'Refuse me') return { refuse: { status: 409, reason: 'no' } }\n\
    if (input.event !== 'read') return { ok: true }\n\
    if (input.row?.full_name === 'Busy me') return { ok: true, index: { fullName: 'Busy' } }\n\
    if (input.row?.full_name === 'Wrong type') return { ok: true, index: { kind: 'robot' } }\n\
    if (input.row?.full_name === 'Wrong key') return { ok: true, index: { summary: 'x' } }\n\
    return { ok: true }\n\
})\n";

/// V13 (R-C10, FR-2; spec 9.5; S8): LOCK of a card needs the card write privilege: Ann locks her card, Bob (a reader)
/// cannot lock a card of `Shared`, and Bob locks his own card; a LOCK of a missing card is 409 `dav_lock_no_object`. The
/// `beforeWrite` and `read` hooks of a card get `kind: addressbooks`: the hook refuses the card `Refuse me` (the twin
/// passes), and its `read` index with a card key is taken, while a wrong value or a key of a calendar is 500.
#[test]
fn a_card_lock_and_the_hook_kind() {
    let dav = DavApp::start_edited(|app| append_to(app, "packages/contacts/server/index.ts", CARD_HOOK), &[]);
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let (ann_client, bob_client) = (dav.client(ANN), dav.client(BOB));
    let answer = lock(&ann_client, &card(ann, &seeded.ann_book, "card-pref.vcf"));
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let answer = lock(&bob_client, &card(bob, &seeded.shared_book, "shared-card.vcf"));
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    let answer = lock(&bob_client, &card(bob, &seeded.bob_book, "bob-card.vcf"));
    assert_eq!(answer.status, 200, "the twin: {}", shown(&answer));
    let answer = lock(&ann_client, &card(ann, &seeded.ann_book, "none.vcf"));
    assert_eq!(answer.status, 409, "{}", shown(&answer));
    assert!(answer.xml().contains("dav_lock_no_object"), "{}", shown(&answer));

    let answer = put(&ann_client, &card(ann, &seeded.ann_book, "refused.vcf"), &fixture("h01-refuse.vcf"), &[]);
    assert_eq!(answer.status, 409, "{}", shown(&answer));
    assert!(cards_of_uid(&dav, ann, "hook-1@example.test").is_empty(), "no row");
    let answer = put(&ann_client, &card(ann, &seeded.ann_book, "passed.vcf"), &fixture("p01-new.vcf"), &[]);
    assert_eq!(answer.status, 201, "the twin: {}", shown(&answer));
    // Each guard before the hook refuses alone (fix round 1): the rule check refuses a reader before the hook runs,
    // and the first UID read refuses a conflict before the hook runs.
    let answer = put(&bob_client, &card(bob, &seeded.shared_book, "refused.vcf"), &fixture("h01-refuse.vcf"), &[]);
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("need-privileges"), "{}", shown(&answer));
    let answer = put(&ann_client, &card(ann, &seeded.ann_book, "conflict.vcf"), &fixture("h02-refuse-conflict.vcf"), &[]);
    assert_eq!(answer.status, 409, "{}", shown(&answer));
    assert!(answer.xml().contains("no-uid-conflict"), "{}", shown(&answer));

    let rows: Vec<Value> = [("v13-busy", "Busy me"), ("v13-type", "Wrong type"), ("v13-key", "Wrong key")]
        .iter()
        .map(|(key, name)| json!({ "op": "insert", "collection": "contacts/cards", "row": web_card(&seeded.ann_book, key, name) }))
        .collect();
    web_write(&dav, ann, Value::Array(rows));
    let busy = get(&ann_client, &card(ann, &seeded.ann_book, &format!("{}.vcf", test_id("v13-busy"))), &[]);
    assert_eq!(busy.status, 200, "{}", shown(&busy));
    let text = lines(&busy);
    assert!(text.iter().any(|line| line == "FN:Busy") && !text.iter().any(|line| line == "FN:Busy me"), "{text:?}");
    for key in ["v13-type", "v13-key"] {
        let failed = get(&ann_client, &card(ann, &seeded.ann_book, &format!("{}.vcf", test_id(key))), &[]);
        assert_eq!(failed.status, 500, "{key}: {}", shown(&failed));
        assert!(failed.xml().contains("dav_hook_failed") && !failed.xml().contains("VCARD"), "{key}: {}", shown(&failed));
    }
}
