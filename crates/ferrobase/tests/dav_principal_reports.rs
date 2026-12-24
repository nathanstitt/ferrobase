//! The principal REPORTs `expand-property`, `principal-property-search` and `principal-search-property-set` (plan dav-3,
//! Task 9b, XP1-XP6; DAV spec 13.2; RFC 3253 3.8; RFC 3744 9.4, 9.5; plan rulings P2, P14; S1, S9, S17).
//!
//! The core read rule of `users` lets each signed-in user read each row's `id` and `name`, and an app cannot change it
//! (`client/src/schema.ts`, `ferrobaseTables`). So no fixture can hide a whole `users` row from Ann. The read through
//! `as_user` (S1, S9) is held by the field read rule of `email` instead: with the default settings Ann does not read
//! Bob's email, and the search gives his `calendar-user-address-set` as 404; with `auth.managerRoles=member` she reads it.
//!
//! Test rules: no sleep, no poll, no time bound. No password and no `Authorization` header goes into a failure message:
//! each assert names a status, a header of the answer or a body of the answer.
#![cfg(unix)]
use crate::dav_support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use dav_support::report::response_blocks;
use dav_support::{DavAnswer, DavApp, DavClient};

const ANN: &str = "ann@example.test";
const OK: &str = "HTTP/1.1 200 OK";
const INSUFFICIENT: &str = "HTTP/1.1 507 Insufficient Storage";

/// The setting that makes `member` a manager role: then Ann reads the `email` of each user.
const MEMBERS_MANAGE: &str = "auth.managerRoles=member";

fn shown(answer: &DavAnswer) -> String {
    format!("{} {}", answer.status, answer.xml())
}

/// A REPORT of `path` with `body` and `Depth: 0`.
fn report(client: &DavClient, path: &str, body: &str) -> DavAnswer {
    client.send("REPORT", path, &[("Content-Type", "application/xml"), ("Depth", "0")], body.as_bytes())
}

fn principal(user: &str) -> String {
    format!("/dav/principals/{user}/")
}

/// A `principal-property-search` with `test` and one `property-search` for each `(prop, match_attrs, text)` (`prop`:
/// the inner XML of `D:prop`; `match_attrs`: the attributes of `D:match`), and the requested properties `displayname`,
/// `calendar-user-address-set`, `CS:email-address-set` and `calendar-home-set`.
fn search(test: &str, clauses: &[(&str, &str, &str)]) -> String {
    let clauses: String = clauses
        .iter()
        .map(|(prop, attrs, text)| {
            format!("<D:property-search><D:prop>{prop}</D:prop><D:match{attrs}>{text}</D:match></D:property-search>")
        })
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:principal-property-search xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" xmlns:CS="http://calendarserver.org/ns/" test="{test}"><D:apply-to-principal-collection-set/>{clauses}<D:prop><D:displayname/><C:calendar-user-address-set/><CS:email-address-set/><C:calendar-home-set/></D:prop></D:principal-property-search>"#
    )
}

/// [`search`] with `anyof` and one "contains" `property-search` of `prop` for `text`.
fn search_body(prop: &str, text: &str) -> String {
    search("anyof", &[(prop, "", text)])
}

/// Asserts that `answer` is a 207 with no response.
fn assert_none_found(answer: &DavAnswer) {
    assert_eq!(answer.status, 207, "{}", shown(answer));
    assert!(!answer.xml().contains("<D:response>"), "{}", shown(answer));
}

/// The `principal-search-property-set` REPORT body.
const SET_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:principal-search-property-set xmlns:D="DAV:"/>"#;

/// The href of each response of a search answer (its first `href`: a property value is an `href` too), with its status
/// (the status of the response, or of its first propstat).
fn found(answer: &DavAnswer) -> BTreeMap<String, String> {
    assert_eq!(answer.status, 207, "{}", shown(answer));
    let between = |text: &str, open: &str, close: &str| {
        let start = text.find(open).map(|at| at + open.len())?;
        text[start..].find(close).map(|end| text[start..start + end].to_string())
    };
    response_blocks(answer)
        .into_iter()
        .map(|block| {
            let href = between(&block, "<D:href>", "</D:href>").unwrap_or_else(|| panic!("a response with no href: {block}"));
            (href, between(&block, "<D:status>", "</D:status>").unwrap_or_default())
        })
        .collect()
}

/// The `response` block of `href` in `answer`.
fn block_of(answer: &DavAnswer, href: &str) -> String {
    let tag = format!("<D:href>{href}</D:href>");
    response_blocks(answer)
        .into_iter()
        .find(|block| block.starts_with(&format!("<D:response>{tag}")))
        .unwrap_or_else(|| panic!("no response of {href}: {}", shown(answer)))
}

/// The properties that a `principal-search-property-set` answer lists, as `prefix:local`.
fn listed(answer: &DavAnswer) -> BTreeSet<String> {
    assert_eq!(answer.status, 200, "{}", shown(answer));
    let xml = answer.xml();
    let names: BTreeSet<String> = xml
        .split("<D:principal-search-property><D:prop><")
        .skip(1)
        .filter_map(|rest| rest.split_once("/>").map(|(name, _)| name.to_string()))
        .collect();
    assert!(!names.is_empty(), "the set lists no property: {xml}");
    names
}

/// XP1 (RFC 3253 3.8): `current-user-principal` → `calendar-home-set` → `displayname` gives Ann's home href and its name.
#[test]
fn expand_property_gives_the_home_set() {
    let dav = DavApp::start();
    let ann = &dav.seeded.ann;
    let body = r#"<?xml version="1.0" encoding="utf-8"?><D:expand-property xmlns:D="DAV:"><D:property name="current-user-principal"><D:property name="calendar-home-set" namespace="urn:ietf:params:xml:ns:caldav"><D:property name="displayname"/></D:property></D:property></D:expand-property>"#;
    let answer = report(&dav.client(ANN), &principal(ann), body);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    let home = format!("<D:response><D:href>/dav/cal/{ann}/</D:href><D:propstat><D:prop><D:displayname>Calendars</D:displayname>");
    let inner = format!("<D:current-user-principal><D:response><D:href>{}</D:href>", principal(ann));
    assert!(xml.contains(&inner), "the principal is expanded: {xml}");
    assert!(xml.contains(&format!("<C:calendar-home-set>{home}")), "the home is expanded with its name: {xml}");
}

/// XP2 (N4): an `expand-property` on another user's principal is 404; on Ann's own it is 207 (XP1).
#[test]
fn expand_property_on_another_principal_is_404() {
    let dav = DavApp::start();
    let body =
        r#"<?xml version="1.0" encoding="utf-8"?><D:expand-property xmlns:D="DAV:"><D:property name="displayname"/></D:expand-property>"#;
    let client = dav.client(ANN);
    let answer = report(&client, &principal(&dav.seeded.bob), body);
    assert_eq!(answer.status, 404, "{}", shown(&answer));
    let own = report(&client, &principal(&dav.seeded.ann), body);
    assert_eq!(own.status, 207, "{}", shown(&own));
    assert!(own.xml().contains("<D:displayname>Ann</D:displayname>"), "{}", shown(&own));
}

/// XP3 (S1, S9): `displayname` contains `bo` (and `BO`: `i;unicode-casemap`) finds Bob only, with the values that Ann
/// reads through `as_user`: his `email` is hidden from her, so his `calendar-user-address-set` is 404. The found href
/// stays 404 for PROPFIND. Twin: when the rules let Ann read the `email`, his address is in the answer.
#[test]
fn search_finds_readable_users_only() {
    let dav = DavApp::start();
    let (ann, bob) = (&dav.seeded.ann, &dav.seeded.bob);
    let client = dav.client(ANN);
    for text in ["bo", "BO"] {
        let answer = report(&client, &principal(ann), &search_body("<D:displayname/>", text));
        let expected: BTreeMap<String, String> = [(principal(bob), OK.to_string())].into();
        assert_eq!(found(&answer), expected, "{text}: {}", shown(&answer));
        let block = block_of(&answer, &principal(bob));
        assert!(block.contains("<D:displayname>Bob</D:displayname>"), "{block}");
        assert!(block.contains(&format!("<C:calendar-home-set><D:href>/dav/cal/{bob}/</D:href></C:calendar-home-set>")), "{block}");
        assert!(!block.contains("mailto:"), "Ann does not read Bob's email: {block}");
        let hidden = "<C:calendar-user-address-set/><CS:email-address-set/></D:prop><D:status>HTTP/1.1 404 Not Found";
        assert!(block.contains(hidden), "{block}");
    }
    let propfind = client.send("PROPFIND", &principal(bob), &[("Depth", "0")], b"");
    assert_eq!(propfind.status, 404, "a found principal stays 404 for PROPFIND: {}", shown(&propfind));

    let twin = DavApp::start_with(&[MEMBERS_MANAGE]);
    let answer = report(&twin.client(ANN), &principal(ann), &search_body("<D:displayname/>", "bo"));
    let block = block_of(&answer, &principal(&twin.seeded.bob));
    assert!(block.contains("<C:calendar-user-address-set><D:href>mailto:bob@example.test</D:href>"), "{block}");
}

/// XP4 (P14, S9; ruling T9b-B): the field read rule of `email` hides it from Ann: the two address properties are not in
/// the set, a search on one under `allof` is 403, and under `anyof` that clause matches no row. Twin: when the rule lets
/// Ann read it, they are listed and a search on each finds Bob.
#[test]
fn search_on_a_hidden_column_is_refused() {
    let dav = DavApp::start();
    let ann = &dav.seeded.ann;
    let client = dav.client(ANN);
    let set = report(&client, &principal(ann), SET_BODY);
    let names = BTreeSet::from(["D:displayname", "CS:first-name", "CS:last-name"].map(str::to_string));
    assert_eq!(listed(&set), names, "{}", shown(&set));
    for address in ["<C:calendar-user-address-set/>", "<CS:email-address-set/>"] {
        let refused = report(&client, &principal(ann), &search("allof", &[(address, "", "bob@")]));
        assert_eq!(refused.status, 403, "{address}: {}", shown(&refused));
        assert!(!refused.xml().contains("bob@"), "{}", shown(&refused));
        assert_none_found(&report(&client, &principal(ann), &search("anyof", &[(address, "", "bob@")])));
    }

    let twin = DavApp::start_with(&[MEMBERS_MANAGE]);
    let client = twin.client(ANN);
    let set = report(&client, &principal(&twin.seeded.ann), SET_BODY);
    assert!(listed(&set).is_superset(&BTreeSet::from(["C:calendar-user-address-set", "CS:email-address-set"].map(str::to_string))));
    let expected: BTreeMap<String, String> = [(principal(&twin.seeded.bob), OK.to_string())].into();
    for (address, text) in [("<C:calendar-user-address-set/>", "mailto:BOB@example"), ("<CS:email-address-set/>", "bob@")] {
        let answer = report(&client, &principal(&twin.seeded.ann), &search("allof", &[(address, "", text)]));
        assert_eq!(found(&answer), expected, "{address}: {}", shown(&answer));
    }
}

/// XP8 (ruling T9b-B): a search shaped like Apple Calendar's attendee search (`anyof`, `starts-with`, `displayname`,
/// `CS:first-name`, `CS:last-name`, `CS:email-address-set`) finds Bob for `bo`, with no 403 for the hidden email. The
/// match type holds: `ob` starts no name. Under `allof`, an unknown property gives no result.
#[test]
fn an_apple_search_is_served() {
    let dav = DavApp::start();
    let (ann, bob) = (&dav.seeded.ann, &dav.seeded.bob);
    let client = dav.client(ANN);
    let starts = r#" match-type="starts-with""#;
    let apple = |text: &'static str| {
        search(
            "anyof",
            &[
                ("<D:displayname/>", starts, text),
                ("<CS:email-address-set/>", starts, text),
                ("<CS:first-name/>", starts, text),
                ("<CS:last-name/>", starts, text),
            ],
        )
    };
    let answer = report(&client, &principal(ann), &apple("bo"));
    let expected: BTreeMap<String, String> = [(principal(bob), OK.to_string())].into();
    assert_eq!(found(&answer), expected, "{}", shown(&answer));
    assert_none_found(&report(&client, &principal(ann), &apple("ob")));
    let contains = report(&client, &principal(ann), &search("anyof", &[("<CS:last-name/>", "", "ob")]));
    assert_eq!(found(&contains), expected, "{}", shown(&contains));
    let unknown = search("allof", &[("<D:displayname/><D:getetag/>", "", "bo")]);
    assert_none_found(&report(&client, &principal(ann), &unknown));
    let refused = report(&client, &principal(ann), &search("anyof", &[("<D:displayname/>", r#" match-type="sounds-like""#, "bo")]));
    assert_eq!(refused.status, 403, "{}", shown(&refused));
}

/// XP9 (ruling T9b-A): the principal collection `/dav/principals/` lists only Ann's own principal, the principal and the
/// context name it in `principal-collection-set`, and the reports run on it.
#[test]
fn the_principal_collection_serves_the_reports() {
    let dav = DavApp::start();
    let (ann, bob) = (&dav.seeded.ann, &dav.seeded.bob);
    let client = dav.client(ANN);
    let collection = "/dav/principals/";
    let zero = client.send("PROPFIND", collection, &[("Depth", "0")], b"");
    assert_eq!(found(&zero).keys().cloned().collect::<Vec<_>>(), vec![collection.to_string()], "{}", shown(&zero));
    assert!(zero.xml().contains("<D:resourcetype><D:collection/></D:resourcetype>"), "{}", shown(&zero));
    let one = client.send("PROPFIND", collection, &[("Depth", "1")], b"");
    let hrefs: BTreeSet<String> = found(&one).into_keys().collect();
    assert_eq!(hrefs, BTreeSet::from([collection.to_string(), principal(ann)]), "{}", shown(&one));
    let body =
        r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:principal-collection-set/></D:prop></D:propfind>"#;
    for path in ["/dav/".to_string(), principal(ann)] {
        let answer = client.send("PROPFIND", &path, &[("Depth", "0")], body.as_bytes());
        let value = format!("<D:principal-collection-set><D:href>{collection}</D:href></D:principal-collection-set>");
        assert!(answer.xml().contains(&value), "{path}: {}", shown(&answer));
    }
    let answer = report(&client, collection, &search_body("<D:displayname/>", "bo"));
    let expected: BTreeMap<String, String> = [(principal(bob), OK.to_string())].into();
    assert_eq!(found(&answer), expected, "{}", shown(&answer));
    assert!(listed(&report(&client, collection, SET_BODY)).contains("D:displayname"));
}

/// An edit for [`DavApp::start_edited`]: the seed of `drive` also makes 101 users named `Member 001` to `Member 101`.
fn many_members(app: &Path) {
    let members = "    for (let n = 1; n <= 101; n++) {\n        const name = `Member ${String(n).padStart(3, '0')}`\n        await ctx.users.create({ email: `member${n}@example.test`, name, role: 'member', password: 'seed-password' })\n    }\n";
    add_to_drive_seed(app, members);
}

/// Puts `code` in the seed of `drive` of the copy `app`, after the three seeded users.
fn add_to_drive_seed(app: &Path, code: &str) {
    let file = app.join("packages/drive/seed.ts");
    let text = std::fs::read_to_string(&file).unwrap();
    let from = "    const documents = ctx.id('documents')";
    assert!(text.contains(from), "the drive seed changed");
    std::fs::write(&file, text.replace(from, &format!("{code}{from}"))).unwrap();
}

/// An edit for [`DavApp::start_edited`]: the seed of `drive` also makes the user `John Smith`.
fn john_smith(app: &Path) {
    add_to_drive_seed(
        app,
        "    await ctx.users.create({ email: 'john@example.test', name: 'John Smith', role: 'member', password: 'seed-password' })\n",
    );
}

/// XP10 (fix round 2): `CS:first-name` and `CS:last-name` with `starts-with` or `equals` match each word of the name,
/// so `Smi` finds `John Smith`; `displayname` matches the whole name, so `Smi` does not start it.
#[test]
fn name_parts_match_each_word() {
    let dav = DavApp::start_edited(john_smith, &[]);
    let ann = &dav.seeded.ann;
    let client = dav.client(ANN);
    let starts = r#" match-type="starts-with""#;
    let equals = r#" match-type="equals""#;
    let answer = report(&client, &principal(ann), &search("anyof", &[("<CS:last-name/>", starts, "smi")]));
    let hrefs: Vec<String> = found(&answer).into_keys().collect();
    assert_eq!(hrefs.len(), 1, "{}", shown(&answer));
    let john = &hrefs[0];
    assert!(block_of(&answer, john).contains("<D:displayname>John Smith</D:displayname>"), "{}", shown(&answer));
    let first = report(&client, &principal(ann), &search("anyof", &[("<CS:first-name/>", equals, "JOHN")]));
    assert_eq!(found(&first).into_keys().collect::<Vec<_>>(), vec![john.clone()], "{}", shown(&first));
    assert_none_found(&report(&client, &principal(ann), &search("anyof", &[("<D:displayname/>", starts, "smi")])));
    assert_none_found(&report(&client, &principal(ann), &search("anyof", &[("<CS:last-name/>", equals, "smit")])));
}

/// XP11 (`MAX_EXPAND_HREFS`): 101 hrefs to expand is 507; 100 is served.
#[test]
fn expand_property_has_an_href_limit() {
    let dav = DavApp::start();
    let ann = &dav.seeded.ann;
    let client = dav.client(ANN);
    let body = |count: usize| {
        let one = r#"<D:property name="current-user-principal"><D:property name="displayname"/></D:property>"#;
        format!(r#"<?xml version="1.0" encoding="utf-8"?><D:expand-property xmlns:D="DAV:">{}</D:expand-property>"#, one.repeat(count))
    };
    let most = report(&client, &principal(ann), &body(100));
    assert_eq!(most.status, 207, "{}", shown(&most));
    assert_eq!(most.xml().matches("<D:displayname>Ann</D:displayname>").count(), 100, "{}", shown(&most));
    let over = report(&client, &principal(ann), &body(101));
    assert_eq!(over.status, 507, "{}", shown(&over));
}

/// XP5 (RFC 3744 9.4, S9): 101 users match: the answer has 100 of them and one 507 for the request URI.
#[test]
fn search_has_a_result_limit() {
    let dav = DavApp::start_edited(many_members, &[]);
    let ann = &dav.seeded.ann;
    let answer = report(&dav.client(ANN), &principal(ann), &search_body("<D:displayname/>", "member"));
    let all = found(&answer);
    assert_eq!(all.get(&principal(ann)).map(String::as_str), Some(INSUFFICIENT), "{}", shown(&answer));
    assert!(block_of(&answer, &principal(ann)).contains("<D:number-of-matches-within-limits/>"), "{}", shown(&answer));
    let users = all.iter().filter(|(href, status)| **href != principal(ann) && status.as_str() == OK).count();
    assert_eq!(users, 100, "{}", shown(&answer));
    assert_eq!(all.len(), 101, "{}", shown(&answer));
}

/// XP7 (S17): a `match` of 1025 bytes is 403, of 1024 bytes it is served. The depth limit of `expand-property` is 2
/// expansions: three nested `current-user-principal` properties ask for three expansions and are 507; two expansions are
/// served (XP1).
#[test]
fn the_reports_have_size_limits() {
    let dav = DavApp::start();
    let ann = &dav.seeded.ann;
    let client = dav.client(ANN);
    let large = report(&client, &principal(ann), &search_body("<D:displayname/>", &"b".repeat(1025)));
    assert_eq!(large.status, 403, "{}", shown(&large));
    let most = report(&client, &principal(ann), &search_body("<D:displayname/>", &"b".repeat(1024)));
    assert_eq!(most.status, 207, "{}", shown(&most));
    let level = |inner: &str| format!(r#"<D:property name="current-user-principal">{inner}</D:property>"#);
    let deep = level(&level(&level(r#"<D:property name="displayname"/>"#)));
    let body = format!(r#"<?xml version="1.0" encoding="utf-8"?><D:expand-property xmlns:D="DAV:">{deep}</D:expand-property>"#);
    let answer = report(&client, &principal(ann), &body);
    assert_eq!(answer.status, 507, "{}", shown(&answer));
}

/// Final review A (deferred minor; P6, S16): with `maxAnswerBytes` 1024, the principal reports are 507
/// `number-of-matches-within-limits` past the bound. `expand-property` of `current-user-principal` four times (each
/// expanded part fits, the answer does not) and eight times (the expanded parts alone do not fit) is 507; once, it is
/// 207 within the bound. A search that finds the 101 members is 507; a search that finds one user is 207 within the
/// bound.
#[test]
fn the_answer_bound_is_a_setting() {
    let dav = DavApp::start_edited(many_members, &["pkg.dav.maxAnswerBytes=1024"]);
    let ann = &dav.seeded.ann;
    let client = dav.client(ANN);
    let expand = |count: usize| {
        let one = r#"<D:property name="current-user-principal"><D:property name="displayname"/></D:property>"#;
        let body =
            format!(r#"<?xml version="1.0" encoding="utf-8"?><D:expand-property xmlns:D="DAV:">{}</D:expand-property>"#, one.repeat(count));
        report(&client, &principal(ann), &body)
    };
    let one = expand(1);
    assert_eq!(one.status, 207, "{}", shown(&one));
    assert!(one.body.len() <= 1024, "{} bytes", one.body.len());
    for count in [4, 8] {
        let over = expand(count);
        assert_eq!(over.status, 507, "{count}: {}", shown(&over));
        assert!(over.xml().contains("number-of-matches-within-limits"), "{count}: {}", shown(&over));
    }
    let many = report(&client, &principal(ann), &search_body("<D:displayname/>", "member"));
    assert_eq!(many.status, 507, "{}", shown(&many));
    assert!(many.xml().contains("number-of-matches-within-limits"), "{}", shown(&many));
    let single = report(&client, &principal(ann), &search_body("<D:displayname/>", "member 007"));
    assert_eq!(found(&single).len(), 1, "{}", shown(&single));
    assert!(single.body.len() <= 1024, "{} bytes", single.body.len());
}

/// XP6 (RFC 3744 9.5): `principal-search-property-set` lists the five searchable properties (the email readable), and the
/// principal's `supported-report-set` names the three reports.
#[test]
fn search_set_lists_the_properties() {
    let dav = DavApp::start_with(&[MEMBERS_MANAGE]);
    let ann = &dav.seeded.ann;
    let client = dav.client(ANN);
    let set = report(&client, &principal(ann), SET_BODY);
    let expected = BTreeSet::from(
        ["D:displayname", "C:calendar-user-address-set", "CS:email-address-set", "CS:first-name", "CS:last-name"].map(str::to_string),
    );
    assert_eq!(listed(&set), expected, "{}", shown(&set));
    let body =
        r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:supported-report-set/></D:prop></D:propfind>"#;
    let answer = client.send("PROPFIND", &principal(ann), &[("Depth", "0")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    for report in ["expand-property", "principal-property-search", "principal-search-property-set"] {
        assert!(xml.contains(&format!("<D:report><D:{report}/></D:report>")), "{report}: {xml}");
    }
}
