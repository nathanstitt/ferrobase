//! The example package `contacts` (plan dav-4, Task 1; DAV spec section 22): the install of `contacts` beside `dav`,
//! the seed of the address books, the memberships and the cards, and the rules and the guard that keep a user from the
//! rows of a book that the user cannot read or write.
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on a line, on a frame or on the end of a process.
#![cfg(unix)]
use crate::common;
use crate::dav_support;

use std::collections::BTreeSet;

use common::{ferrobase, guarded_output};
use dav_support::DavApp;
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

/// The ids of `rows` (sync rows).
fn ids(rows: &[Value]) -> BTreeSet<String> {
    rows.iter().map(|row| row["id"].as_str().unwrap_or_default().to_string()).collect()
}

/// The set of `items`, as owned strings.
fn set(items: &[&String]) -> BTreeSet<String> {
    items.iter().map(|item| (*item).clone()).collect()
}

/// The id of the seeded members row `key` of `contacts`.
fn membership(key: &str) -> String {
    ferrobase_data::seed::seed_row_id("contacts", dav_support::SEED_ENV, key).unwrap_or_else(|| panic!("no seed id for {key}"))
}

/// E6: the set of `package list` holds `contacts` (a JS package of the app) and `dav` (a Rust package, active).
#[test]
fn the_example_installs_contacts() {
    let dav = DavApp::start();
    let output = guarded_output(&mut ferrobase(&["package", "list", "--data", dav.data.path().to_str().unwrap(), "--json"]));
    assert!(output.status.success(), "package list failed: {}", String::from_utf8_lossy(&output.stderr));
    let list: Value = serde_json::from_slice(&output.stdout).unwrap();
    let packages = list["packages"].as_array().unwrap();
    assert!(!packages.is_empty(), "{list}");
    let names: BTreeSet<&str> = packages.iter().filter_map(|row| row["name"].as_str()).collect();
    assert!(names.is_superset(&BTreeSet::from(["contacts", "dav"])), "{list}");
    let find = |name: &str| packages.iter().find(|row| row["name"] == name).unwrap_or_else(|| panic!("no package {name} in {list}"));
    assert_eq!(find("contacts")["kind"], "js", "{list}");
    assert_eq!(find("dav")["kind"], "rust", "{list}");
    assert_eq!(find("dav")["state"], "active", "{list}");
}

/// The values of the index columns of one seeded card, as the seed states them (`example/packages/contacts/seed.ts`).
fn index_of(row: &Value) -> Value {
    let keys = ["uid", "full_name", "given_name", "family_name", "email", "phone", "org", "title", "note", "kind", "dav_name", "vcf_mark"];
    keys.iter().map(|key| (key.to_string(), row[*key].clone())).collect::<serde_json::Map<_, _>>().into()
}

/// E7: Bob reads `Shared` (a `reader` membership) and its card, and his own `Bob` with its card and its group; he does
/// not read `Ann` or its cards. Ann reads `Ann` and `Shared`, not `Bob`. The rows have the index values that the seed
/// states, and each `vcf` has CRLF line ends. The group `Team` holds its two `MEMBER` lines, and Bob's Apple group its
/// `X-ADDRESSBOOKSERVER-MEMBER` line.
#[test]
fn the_seed_makes_books_cards_and_shares() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;

    let bob_books = dav.sync_rows(&seeded.bob, "contacts/books");
    assert_eq!(ids(&bob_books), set(&[&seeded.shared_book, &seeded.bob_book]), "{bob_books:?}");
    let bob_cards = dav.sync_rows(&seeded.bob, "contacts/cards");
    assert_eq!(ids(&bob_cards), set(&[&seeded.shared_card, &seeded.bob_card, &seeded.bob_group]), "{bob_cards:?}");
    for hidden in [&seeded.card_pref, &seeded.apple_card, &seeded.zoe_card, &seeded.ann_group] {
        assert!(!ids(&bob_cards).contains(hidden), "Bob reads the card {hidden} of Ann: {bob_cards:?}");
    }

    let ann_books = dav.sync_rows(&seeded.ann, "contacts/books");
    assert_eq!(ids(&ann_books), set(&[&seeded.ann_book, &seeded.shared_book]), "{ann_books:?}");
    let book = |id: &str| ann_books.iter().find(|row| row["id"] == id).unwrap_or_else(|| panic!("no book {id}: {ann_books:?}"));
    assert_eq!((&book(&seeded.ann_book)["name"], &book(&seeded.ann_book)["owner"]), (&json!("Ann"), &json!(seeded.ann)));
    assert_eq!((&book(&seeded.shared_book)["name"], &book(&seeded.shared_book)["owner"]), (&json!("Shared"), &json!(seeded.ann)));
    let bob_book = bob_books.iter().find(|row| row["id"] == seeded.bob_book.as_str()).unwrap();
    assert_eq!((&bob_book["name"], &bob_book["owner"]), (&json!("Bob"), &json!(seeded.bob)), "{bob_book}");

    let ann_cards = dav.sync_rows(&seeded.ann, "contacts/cards");
    assert_eq!(
        ids(&ann_cards),
        set(&[&seeded.card_pref, &seeded.apple_card, &seeded.zoe_card, &seeded.ann_group, &seeded.shared_card]),
        "{ann_cards:?}"
    );
    let card = |id: &str| ann_cards.iter().find(|row| row["id"] == id).unwrap_or_else(|| panic!("Ann does not read {id}: {ann_cards:?}"));
    let bob_card =
        |id: &str| bob_cards.iter().find(|row| row["id"] == id).unwrap_or_else(|| panic!("Bob does not read {id}: {bob_cards:?}"));

    assert_eq!(
        index_of(card(&seeded.card_pref)),
        json!({
            "uid": "7d1c3a52-5b0e-4f7a-9a64-0c2f1e8b4a11", "full_name": "Petra Prefer", "given_name": "Petra",
            "family_name": "Prefer", "email": "petra@example.test", "phone": "+49 30 1234567", "org": "Example Ltd",
            "title": "Engineer", "note": "Three emails. The second is the preferred one.", "kind": "individual",
            "dav_name": "card-pref.vcf", "vcf_mark": "",
        })
    );
    assert_eq!(
        index_of(card(&seeded.apple_card)),
        json!({
            "uid": "2f6b9e10-8c3d-4a57-b1e2-5d9f7a3c6e22", "full_name": "Johnny Appleseed", "given_name": "Johnny",
            "family_name": "Appleseed", "email": "johnny@example.test", "phone": "+1 555 0100", "org": "Orchard Inc.",
            "title": "Gardener", "note": null, "kind": "individual", "dav_name": "apple-card.vcf", "vcf_mark": "",
        })
    );
    assert_eq!(
        index_of(card(&seeded.zoe_card)),
        json!({
            "uid": "c4e8a1f3-6d2b-4e9c-8f70-1a3b5c7d9e33", "full_name": "Zoë Ångström", "given_name": "Zoë",
            "family_name": "Ångström", "email": "zoe@example.test", "phone": null, "org": null, "title": null,
            "note": null, "kind": "individual", "dav_name": "zoe.vcf", "vcf_mark": "",
        })
    );
    assert_eq!(
        index_of(card(&seeded.ann_group)),
        json!({
            "uid": "9a0b1c2d-3e4f-4a5b-8c6d-7e8f9a0b1c44", "full_name": "Team", "given_name": null, "family_name": null,
            "email": null, "phone": null, "org": null, "title": null, "note": null, "kind": "group",
            "dav_name": "team.vcf", "vcf_mark": "",
        })
    );
    assert_eq!(
        index_of(card(&seeded.shared_card)),
        json!({
            "uid": "5e6f7a8b-9c0d-4e1f-a2b3-c4d5e6f7a855", "full_name": "Sam Shared", "given_name": "Sam",
            "family_name": "Shared", "email": "sam@example.test", "phone": null, "org": null, "title": null,
            "note": null, "kind": "individual", "dav_name": "shared-card.vcf", "vcf_mark": "",
        })
    );
    assert_eq!(
        index_of(bob_card(&seeded.bob_card)),
        json!({
            "uid": "1b2c3d4e-5f6a-4b7c-8d9e-0f1a2b3c4d66", "full_name": "Dana Driver", "given_name": "Dana",
            "family_name": "Driver", "email": "dana@example.test", "phone": "+44 20 7946 0000", "org": null,
            "title": null, "note": null, "kind": "individual", "dav_name": "bob-card.vcf", "vcf_mark": "",
        })
    );
    assert_eq!(
        index_of(bob_card(&seeded.bob_group)),
        json!({
            "uid": "8e9f0a1b-2c3d-4e5f-9a6b-7c8d9e0f1a77", "full_name": "Friends", "given_name": null,
            "family_name": "Friends", "email": null, "phone": null, "org": null, "title": null, "note": null,
            "kind": "group", "dav_name": "bob-group.vcf", "vcf_mark": "",
        })
    );

    // The books of the cards: four in `Ann`, one in `Shared`, two in `Bob`.
    let in_book = |rows: &[Value], book: &str| -> BTreeSet<String> {
        rows.iter().filter(|row| row["book"] == book).filter_map(|row| row["id"].as_str().map(String::from)).collect()
    };
    assert_eq!(in_book(&ann_cards, &seeded.ann_book), set(&[&seeded.card_pref, &seeded.apple_card, &seeded.zoe_card, &seeded.ann_group]));
    assert_eq!(in_book(&ann_cards, &seeded.shared_book), set(&[&seeded.shared_card]));
    assert_eq!(in_book(&bob_cards, &seeded.bob_book), set(&[&seeded.bob_card, &seeded.bob_group]));

    let vcf = |row: &Value| row["vcf"].as_str().unwrap_or_else(|| panic!("no vcf: {row}")).to_string();
    let team = vcf(card(&seeded.ann_group));
    assert!(team.contains("\r\nKIND:group\r\n"), "{team:?}");
    assert!(team.contains("\r\nMEMBER:urn:uuid:7d1c3a52-5b0e-4f7a-9a64-0c2f1e8b4a11\r\n"), "{team:?}");
    assert!(team.contains("\r\nMEMBER:urn:uuid:c4e8a1f3-6d2b-4e9c-8f70-1a3b5c7d9e33\r\n"), "{team:?}");
    let friends = vcf(bob_card(&seeded.bob_group));
    assert!(friends.starts_with("BEGIN:VCARD\r\nVERSION:3.0\r\n"), "{friends:?}");
    assert!(friends.contains("\r\nX-ADDRESSBOOKSERVER-KIND:group\r\n"), "{friends:?}");
    assert!(friends.contains("\r\nX-ADDRESSBOOKSERVER-MEMBER:urn:uuid:1b2c3d4e-5f6a-4b7c-8d9e-0f1a2b3c4d66\r\n"), "{friends:?}");
    let pref = vcf(card(&seeded.card_pref));
    assert!(pref.starts_with("BEGIN:VCARD\r\nVERSION:4.0\r\n"), "{pref:?}");
    assert!(pref.contains("\r\nEMAIL;PREF=1;TYPE=home:Petra@Example.test\r\n"), "{pref:?}");
    assert!(pref.contains("\r\nPHOTO:"), "{pref:?}");
    let apple = vcf(card(&seeded.apple_card));
    assert!(apple.starts_with("BEGIN:VCARD\r\nVERSION:3.0\r\n"), "{apple:?}");
    assert!(apple.contains(";type=pref:Johnny@Example.test\r\n"), "{apple:?}");
    assert!(vcf(card(&seeded.zoe_card)).contains("\r\nFN:Zoë Ångström\r\n"));

    let all: Vec<&Value> = ann_cards.iter().chain(bob_cards.iter().filter(|row| row["book"] == seeded.bob_book.as_str())).collect();
    assert_eq!(all.len(), 7, "{all:?}");
    for row in all {
        let text = vcf(row);
        assert!(text.ends_with("END:VCARD\r\n"), "{text:?}");
        assert!(!text.replace("\r\n", "").contains('\n'), "each line ends with CRLF: {text:?}");
        assert!(row["updated"].is_i64(), "the before hook sets updated: {row}");
        assert_eq!(row["deleted_at"], Value::Null, "{row}");
    }
}

/// A new card of `book` with the test id of `key`.
fn new_card(book: &str, key: &str) -> Value {
    json!({ "id": test_id(key), "book": book, "uid": format!("{key}@example.test"), "full_name": key, "kind": "individual" })
}

/// The `error` of the write of `ops` by `user_id`: null when the write passed.
fn write_error(dav: &DavApp, user_id: &str, ops: Value) -> Value {
    dav.sync_write(user_id, ops)["error"].clone()
}

/// The `error` of the write is `rejected` with the reason `contacts_member_owner_only`.
fn assert_owner_only(error: &Value) {
    assert_eq!((&error["code"], &error["reason"]), (&json!("rejected"), &json!("contacts_member_owner_only")), "{error}");
}

/// The rules of `contacts/cards`: Bob, a `reader` of `Shared`, cannot insert a card there or change its card
/// (`rule_denied`); after Ann makes him a `writer` of `Shared`, his insert passes. Ann inserts a card into her own `Ann`.
/// Ann cannot insert a card into Bob's `Bob`, of which she is no member.
#[test]
fn a_reader_cannot_write_cards_and_a_writer_can() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let insert = |book: &str, key: &str| json!([{ "op": "insert", "collection": "contacts/cards", "row": new_card(book, key) }]);
    assert_eq!(write_error(&dav, &seeded.bob, insert(&seeded.shared_book, "bob-in-shr"))["code"], "rule_denied");
    let update = json!([{ "op": "update", "collection": "contacts/cards", "id": seeded.shared_card, "set": { "full_name": "x" } }]);
    assert_eq!(write_error(&dav, &seeded.bob, update.clone())["code"], "rule_denied");
    assert_eq!(write_error(&dav, &seeded.ann, insert(&seeded.bob_book, "ann-in-bob"))["code"], "rule_denied");
    assert_eq!(write_error(&dav, &seeded.ann, insert(&seeded.ann_book, "ann-in-ann")), Value::Null);

    let role = json!([{ "op": "update", "collection": "contacts/members", "id": membership("shared-bob"), "set": { "role": "writer" } }]);
    assert_eq!(write_error(&dav, &seeded.ann, role), Value::Null);
    assert_eq!(write_error(&dav, &seeded.bob, insert(&seeded.shared_book, "writer-shr")), Value::Null);
    assert_eq!(write_error(&dav, &seeded.bob, update), Value::Null);
    let rows = dav.sync_rows(&seeded.ann, "contacts/cards");
    let added = rows.iter().find(|row| row["id"] == test_id("writer-shr").as_str()).unwrap_or_else(|| panic!("{rows:?}"));
    assert!(added["updated"].is_i64(), "the before hook sets updated: {added}");
    let shared = rows.iter().find(|row| row["id"] == seeded.shared_card.as_str()).unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!(shared["full_name"], "x", "{shared}");
}

/// The guard of `contacts/members`: Bob, a `reader` of `Shared`, cannot make himself a `writer`, and cannot move his
/// membership to Ann's `Ann` (`contacts_member_owner_only`). A write that keeps the role passes. Ann, the owner of
/// `Shared`, changes the role.
#[test]
fn only_the_owner_changes_the_role() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let id = membership("shared-bob");
    let set = |values: Value| json!([{ "op": "update", "collection": "contacts/members", "id": id, "set": values }]);
    assert_owner_only(&write_error(&dav, &seeded.bob, set(json!({ "role": "writer" }))));
    assert_owner_only(&write_error(&dav, &seeded.bob, set(json!({ "book": seeded.ann_book }))));
    assert_eq!(write_error(&dav, &seeded.bob, set(json!({ "role": "reader" }))), Value::Null);
    let rows = dav.sync_rows(&seeded.bob, "contacts/members");
    let row = rows.iter().find(|row| row["id"] == id.as_str()).unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!((&row["role"], &row["book"]), (&json!("reader"), &json!(seeded.shared_book)), "{row}");
    let cards = dav.sync_rows(&seeded.bob, "contacts/cards");
    assert!(!ids(&cards).contains(&seeded.card_pref), "Bob reads a card of Ann: {cards:?}");

    assert_eq!(write_error(&dav, &seeded.ann, set(json!({ "role": "writer" }))), Value::Null);
    let rows = dav.sync_rows(&seeded.bob, "contacts/members");
    let row = rows.iter().find(|row| row["id"] == id.as_str()).unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!((&row["role"], &row["book"]), (&json!("writer"), &json!(seeded.shared_book)), "{row}");
}

/// The owner of one book cannot move a membership of his own book to another book. Bob owns `Bob`, adds himself as a
/// `writer` of it, and then sets the `book` of that row to Ann's `Ann`: the update is refused, and Bob reads no card of
/// `Ann`. A change of `user` is refused too, also for the owner. The twin: Bob's insert of the row passes.
#[test]
fn a_membership_cannot_move_to_another_book() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let own = json!({ "id": test_id("bob-self"), "book": seeded.bob_book, "user": seeded.bob, "role": "writer" });
    let insert = json!([{ "op": "insert", "collection": "contacts/members", "row": own }]);
    assert_eq!(write_error(&dav, &seeded.bob, insert), Value::Null);
    let set = |values: Value| json!([{ "op": "update", "collection": "contacts/members", "id": test_id("bob-self"), "set": values }]);
    assert_owner_only(&write_error(&dav, &seeded.bob, set(json!({ "book": seeded.ann_book }))));
    assert_owner_only(&write_error(&dav, &seeded.bob, set(json!({ "user": seeded.carl }))));
    let cards = dav.sync_rows(&seeded.bob, "contacts/cards");
    assert!(!ids(&cards).is_empty(), "Bob reads his own cards: {cards:?}");
    assert!(!ids(&cards).contains(&seeded.card_pref), "Bob reads a card of Ann: {cards:?}");
    let moved =
        json!([{ "op": "update", "collection": "contacts/members", "id": membership("shared-bob"), "set": { "user": seeded.carl } }]);
    assert_owner_only(&write_error(&dav, &seeded.ann, moved));
}

/// An insert and an update of one membership in one write: the guard of the update gets the row of the insert as `old`
/// (plan dav-4, Task 3c, fix round 1, item 8). A change of `book` is refused, also for the owner. The owner of the book
/// may change the `role`, and the value that the insert wrote passes, as in two writes. Bob, who does not own `Shared`,
/// cannot set a role with the same batch.
#[test]
fn an_update_of_a_new_membership_in_the_same_write_sees_the_insert() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let write = |key: &str, book: &str, set: Value| {
        let row = json!({ "id": test_id(key), "book": book, "user": seeded.carl, "role": "reader" });
        json!([
            { "op": "insert", "collection": "contacts/members", "row": row },
            { "op": "update", "collection": "contacts/members", "id": test_id(key), "set": set },
        ])
    };
    let (shared, own) = (&seeded.shared_book, &seeded.ann_book);
    assert_owner_only(&write_error(&dav, &seeded.ann, write("carl-book", shared, json!({ "book": own }))));
    assert_owner_only(&write_error(&dav, &seeded.bob, write("carl-bob", shared, json!({ "role": "writer" }))));
    let role = write_error(&dav, &seeded.ann, write("carl-role", shared, json!({ "role": "writer" })));
    assert_eq!(role, Value::Null, "the owner sets the role");
    let same = write_error(&dav, &seeded.ann, write("carl-same", own, json!({ "role": "reader" })));
    assert_eq!(same, Value::Null, "the role of the insert");
    let rows = dav.sync_rows(&seeded.ann, "contacts/members");
    for key in ["carl-book", "carl-bob"] {
        assert!(!ids(&rows).contains(&test_id(key)), "{key}: the refused write left a row: {rows:?}");
    }
    let role = rows.iter().find(|row| row["id"] == test_id("carl-role")).unwrap_or_else(|| panic!("no row: {rows:?}"));
    assert_eq!(role["role"], "writer", "{role}");
    assert!(ids(&rows).contains(&test_id("carl-same")), "{rows:?}");
}

/// A member cannot change the membership of another member. Bob, a `reader` of `Shared`, updates the row of Carl, a
/// member of `Shared` too. He cannot read it, so the guard gets no stored row and refuses: the answer is the same as for
/// an id that no row has (no existence oracle), and the row keeps its role. The twin: Carl's same write passes.
#[test]
fn a_member_cannot_change_the_row_of_another_member() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let carl = json!({ "id": test_id("carl-shared"), "book": seeded.shared_book, "user": seeded.carl, "role": "reader" });
    assert_eq!(write_error(&dav, &seeded.ann, json!([{ "op": "insert", "collection": "contacts/members", "row": carl }])), Value::Null);
    let set = json!([{ "op": "update", "collection": "contacts/members", "id": test_id("carl-shared"), "set": { "role": "reader" } }]);
    let hidden = write_error(&dav, &seeded.bob, set.clone());
    assert_owner_only(&hidden);
    let missing = json!([{ "op": "update", "collection": "contacts/members", "id": test_id("no-row"), "set": { "role": "reader" } }]);
    assert_eq!(hidden, write_error(&dav, &seeded.bob, missing), "a hidden row and a missing row get the same answer");
    let bob_rows = dav.sync_rows(&seeded.bob, "contacts/members");
    assert!(!ids(&bob_rows).contains(&test_id("carl-shared")), "Bob reads the row of Carl: {bob_rows:?}");
    assert_eq!(write_error(&dav, &seeded.carl, set), Value::Null);
    let rows = dav.sync_rows(&seeded.carl, "contacts/members");
    let row = rows.iter().find(|row| row["id"] == test_id("carl-shared").as_str()).unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!(row["role"], "reader", "{row}");
}

/// The delete rule of `contacts/cards`, for four roles on cards of `Shared`: the owner Ann and a `writer` member delete
/// a card; Bob as a `reader` member and Carl, who is no member, cannot, and the card stays. Bob reads the card, so his
/// refusal is `rule_denied`. Carl cannot read it: his refusal is the same answer as the delete of an id that no row has
/// (no existence oracle).
#[test]
fn only_the_owner_and_a_writer_delete_a_card() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let insert = |key: &str| json!([{ "op": "insert", "collection": "contacts/cards", "row": new_card(&seeded.shared_book, key) }]);
    for key in ["del-owner", "del-writer", "del-reader", "del-outside"] {
        assert_eq!(write_error(&dav, &seeded.ann, insert(key)), Value::Null, "{key}");
    }
    let delete = |key: &str| json!([{ "op": "delete", "collection": "contacts/cards", "id": test_id(key) }]);
    let cards = || ids(&dav.sync_rows(&seeded.ann, "contacts/cards"));

    assert_eq!(write_error(&dav, &seeded.bob, delete("del-reader"))["code"], "rule_denied", "a reader deletes a card");
    assert!(cards().contains(&test_id("del-reader")), "a reader: the card stays");
    let hidden = write_error(&dav, &seeded.carl, delete("del-outside"));
    assert_ne!(hidden, Value::Null, "no member deletes a card");
    // The answer names the id of the write: with the ids swapped, the two answers are the same.
    let missing = write_error(&dav, &seeded.carl, delete("no-card")).to_string().replace(&test_id("no-card"), &test_id("del-outside"));
    assert_eq!(hidden.to_string(), missing, "a hidden row and a missing row get the same answer");
    assert!(cards().contains(&test_id("del-outside")), "no member: the card stays");

    assert_eq!(write_error(&dav, &seeded.ann, delete("del-owner")), Value::Null, "the owner deletes a card");
    let role = json!([{ "op": "update", "collection": "contacts/members", "id": membership("shared-bob"), "set": { "role": "writer" } }]);
    assert_eq!(write_error(&dav, &seeded.ann, role), Value::Null);
    assert_eq!(write_error(&dav, &seeded.bob, delete("del-writer")), Value::Null, "a writer deletes a card");
    let left = cards();
    assert!(!left.is_empty(), "{left:?}");
    assert!(!left.contains(&test_id("del-owner")) && !left.contains(&test_id("del-writer")), "{left:?}");
    assert!(left.contains(&test_id("del-reader")) && left.contains(&test_id("del-outside")), "{left:?}");
}
