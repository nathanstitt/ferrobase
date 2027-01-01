//! Routing, members, quota and special folders (plan mail-2, Task 6; spec 9.1, 10.7, 11.1, 11.2; rulings 7, 30 and 44).
//!
//! Each test starts a `MailHarness` with the fixture of this file, written with `system()`:
//! - the users `ann` (admin, a manager), `bob`, `cat`, `dan`, `fay` (members) and `eve` (a guest);
//! - the core groups `team` (bob, cat, dan), `helpers` (bob, fay) and `lonely` (dan);
//! - a personal mailbox for ann, bob and cat (dan and eve have none), each with its owner's `owner` row;
//! - the shared mailbox `support`: ann `owner`, the group `helpers` `member`, bob and cat `reader` (direct rows), eve
//!   `member` (a direct row); the shared mailbox `sales`: fay `owner`;
//! - the domains `example.test` (inbound), `xn--bcher-kva.test` (inbound) and `out.test` (`inbound = false`);
//! - the addresses `ann@`, `ann.alias@` and `ken@` (ann's mailbox), `team@` (group `team`), `lonely@` (group `lonely`),
//!   `support@` and `*@` (support) of `example.test`, `ann@xn--bcher-kva.test` (ann's mailbox), `*@out.test` (support).
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Each "refused" case has a twin that passes.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Barrier};

use ferrobase_data::{Authority, CollectionName, Expr, Op, Row, Scalar, Value, test_id};
use ferrobase_packages::package_data::{DataError, PackageData};
use ferrobase_pkg_mailproto::MailSettings;
use ferrobase_pkg_mailproto::folders::{SpecialIds, ensure_special, ensure_special_after_stale_read};
use ferrobase_pkg_mailproto::ids::{ClockIds, RowIds};
use ferrobase_pkg_mailproto::members::{SendAs, mailbox_users, send_as, user_mailboxes};
use ferrobase_pkg_mailproto::model::{MemberRole, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::quota::{QuotaRoom, quota_of, room};
use ferrobase_pkg_mailproto::route::{Recipient, RouteError, resolve, targets};
use ferrobase_pkg_mailproto::store::deliver::{CopyTarget, StateTarget};
use ferrobase_pkg_mailproto::test_support::MailHarness;

const DOMAINS: &str = "mailproto/domains";
const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const ADDRESSES: &str = "mailproto/addresses";
const FOLDERS: &str = "mailproto/folders";

const MIB: u64 = 1024 * 1024;

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

/// The ids of the fixture.
struct Fx {
    h: MailHarness,
    settings: MailSettings,
    ann: String,
    bob: String,
    cat: String,
    dan: String,
    eve: String,
    fay: String,
    team: String,
    lonely: String,
    /// The `group_members` row of fay in `helpers`.
    helpers_fay: String,
    example: String,
    ann_box: String,
    bob_box: String,
    cat_box: String,
    support: String,
    sales: String,
    a_ann: String,
    a_alias: String,
    /// `ken@example.test`, of ann's mailbox: the target of the Kelvin sign test.
    a_ken: String,
    a_team: String,
    a_support: String,
    a_catch_all: String,
    a_bucher: String,
}

impl Fx {
    fn system(&self) -> PackageData {
        self.h.system()
    }

    fn insert(&self, collection: &str, fields: &[(&str, Value)]) {
        self.system().insert(collection, row(fields)).unwrap_or_else(|error| panic!("the fixture row of {collection}: {error}"));
    }

    /// Writes a core row with full authority.
    fn core_insert(&self, collection: &str, fields: &[(&str, Value)]) {
        let collection = CollectionName::parse(collection).expect("a core collection");
        self.h.database().write_as(&Authority::Full, vec![Op::Insert { collection, row: row(fields) }]).expect("the core row");
    }

    fn core_delete(&self, collection: &str, id: &str) {
        let collection = CollectionName::parse(collection).expect("a core collection");
        self.h.database().write_as(&Authority::Full, vec![Op::Delete { collection, id: id.into() }]).expect("the core delete");
    }

    fn member(&self, id: &str, mailbox: &str, user: Option<&str>, group: Option<&str>, role: &str) {
        let mut fields = vec![("id", text(id)), ("mailbox", text(mailbox)), ("role", text(role))];
        fields.extend(user.map(|user| ("user", text(user))));
        fields.extend(group.map(|group| ("group_id", text(group))));
        self.insert(MEMBERS, &fields);
    }

    fn address(&self, id: &str, local: &str, domain: &str, mailbox: Option<&str>, group: Option<&str>) {
        let mut fields = vec![("id", text(id)), ("local_part", text(local)), ("domain", text(domain))];
        fields.extend(mailbox.map(|mailbox| ("mailbox", text(mailbox))));
        fields.extend(group.map(|group| ("group_id", text(group))));
        self.insert(ADDRESSES, &fields);
    }

    fn resolve(&self, address: &str) -> Result<Recipient, RouteError> {
        resolve(&self.system(), &self.settings, address)
    }

    fn mailbox_of(&self, mailbox: &str, address: &str) -> Recipient {
        Recipient::Mailbox { mailbox: mailbox.to_string(), address: address.to_string() }
    }

    /// The recipients of `addresses`, each resolved.
    fn recipients(&self, addresses: &[&str]) -> Vec<(String, Recipient)> {
        addresses
            .iter()
            .map(|address| ((*address).to_string(), self.resolve(address).unwrap_or_else(|error| panic!("{address}: {error:?}"))))
            .collect()
    }

    /// The admins of `PackageUsers::admins`.
    async fn admins(&self) -> Vec<String> {
        self.h.cx().users().expect("the users handle").admins().await.expect("the admins")
    }
}

async fn fixture() -> Fx {
    let h = MailHarness::start(&[]).await;
    let settings = MailSettings::from_context(h.cx()).expect("the settings");
    let fx = Fx {
        ann: h.make_user("ann", "admin"),
        bob: h.make_user("bob", "member"),
        cat: h.make_user("cat", "member"),
        dan: h.make_user("dan", "member"),
        eve: h.make_user("eve", "guest"),
        fay: h.make_user("fay", "member"),
        h,
        settings,
        team: test_id("team"),
        lonely: test_id("lonely"),
        helpers_fay: test_id("helpers-fay"),
        example: test_id("example"),
        ann_box: test_id("box-ann"),
        bob_box: test_id("box-bob"),
        cat_box: test_id("box-cat"),
        support: test_id("support"),
        sales: test_id("sales"),
        a_ann: test_id("a-ann"),
        a_alias: test_id("a-alias"),
        a_ken: test_id("a-ken"),
        a_team: test_id("a-team"),
        a_support: test_id("a-support"),
        a_catch_all: test_id("a-catch"),
        a_bucher: test_id("a-bucher"),
    };
    let helpers = test_id("helpers");
    for (id, name) in [(&fx.team, "team"), (&helpers, "helpers"), (&fx.lonely, "lonely")] {
        fx.core_insert("user_groups", &[("id", text(id)), ("name", text(name))]);
    }
    let in_groups = [
        ("team-bob", &fx.team, &fx.bob),
        ("team-cat", &fx.team, &fx.cat),
        ("team-dan", &fx.team, &fx.dan),
        ("helpers-bob", &helpers, &fx.bob),
        ("helpers-fay", &helpers, &fx.fay),
        ("lonely-dan", &fx.lonely, &fx.dan),
    ];
    for (id, group, user) in in_groups {
        fx.core_insert("group_members", &[("id", text(&test_id(id))), ("group_id", text(group)), ("user", text(user))]);
    }
    let bucher = test_id("bucher");
    let out = test_id("out");
    fx.insert(DOMAINS, &[("id", text(&fx.example)), ("name", text("example.test")), ("status", text("active"))]);
    fx.insert(DOMAINS, &[("id", text(&bucher)), ("name", text("xn--bcher-kva.test")), ("status", text("active"))]);
    fx.insert(DOMAINS, &[("id", text(&out)), ("name", text("out.test")), ("status", text("active")), ("inbound", Value::Bool(false))]);
    for (id, user, name) in [(&fx.ann_box, &fx.ann, "ann"), (&fx.bob_box, &fx.bob, "bob"), (&fx.cat_box, &fx.cat, "cat")] {
        fx.insert(MAILBOXES, &[("id", text(id)), ("kind", text("personal")), ("name", text(name)), ("owner", text(user))]);
        fx.member(&test_id(&format!("own-{name}")), id, Some(user), None, "owner");
    }
    for (id, name) in [(&fx.support, "support"), (&fx.sales, "sales")] {
        fx.insert(MAILBOXES, &[("id", text(id)), ("kind", text("shared")), ("name", text(name))]);
    }
    fx.member(&test_id("s-ann"), &fx.support, Some(&fx.ann), None, "owner");
    fx.member(&test_id("s-helpers"), &fx.support, None, Some(&helpers), "member");
    fx.member(&test_id("s-bob"), &fx.support, Some(&fx.bob), None, "reader");
    fx.member(&test_id("s-cat"), &fx.support, Some(&fx.cat), None, "reader");
    fx.member(&test_id("s-eve"), &fx.support, Some(&fx.eve), None, "member");
    fx.member(&test_id("sales-fay"), &fx.sales, Some(&fx.fay), None, "owner");
    fx.address(&fx.a_ann, "ann", &fx.example, Some(&fx.ann_box), None);
    fx.address(&fx.a_alias, "ann.alias", &fx.example, Some(&fx.ann_box), None);
    fx.address(&fx.a_ken, "ken", &fx.example, Some(&fx.ann_box), None);
    fx.address(&fx.a_team, "team", &fx.example, None, Some(&fx.team));
    fx.address(&test_id("a-lonely"), "lonely", &fx.example, None, Some(&fx.lonely));
    fx.address(&fx.a_support, "support", &fx.example, Some(&fx.support), None);
    fx.address(&fx.a_catch_all, "*", &fx.example, Some(&fx.support), None);
    fx.address(&fx.a_bucher, "ann", &bucher, Some(&fx.ann_box), None);
    fx.address(&test_id("a-out"), "*", &out, Some(&fx.support), None);
    fx
}

/// The shared state target in `folder`, unread and not flagged.
fn state(folder: SpecialFolder) -> StateTarget {
    StateTarget { folder, seen: false, flagged: false }
}

/// T1: an exact row in any case, a sub-address at the first separator, the catch-all, an unknown address, and a domain
/// that is not ours (no row, or `inbound = false`).
#[tokio::test]
async fn exact_plus_catch_all_unknown() {
    let mut fx = fixture().await;
    let ann = fx.mailbox_of(&fx.ann_box, &fx.a_ann);
    assert_eq!(fx.resolve("ann@example.test"), Ok(ann.clone()), "the exact row");
    assert_eq!(fx.resolve("Ann@Example.TEST"), Ok(ann.clone()), "the whole address is made lower case");
    assert_eq!(fx.resolve("ANN@example.test."), Ok(ann.clone()), "a final dot of the domain");
    assert_eq!(fx.resolve("ann+news@example.test"), Ok(ann.clone()), "a sub-address gives the base row");
    assert_eq!(fx.resolve("ann+news+x@example.test"), Ok(ann.clone()), "the split is at the first separator");
    assert_eq!(fx.resolve("Ann@Bücher.TEST"), Ok(fx.mailbox_of(&fx.ann_box, &fx.a_bucher)), "the domain is made punycode");
    let catch_all = fx.mailbox_of(&fx.support, &fx.a_catch_all);
    assert_eq!(fx.resolve("zed@example.test"), Ok(catch_all.clone()), "the catch-all");
    assert_eq!(fx.resolve("ann.news@example.test"), Ok(catch_all.clone()), "another sign is not the separator");
    assert_eq!(fx.resolve("x@out.test"), Err(RouteError::NotOurs), "a domain with inbound = false");
    assert_eq!(fx.resolve("x@other.test"), Err(RouteError::NotOurs), "a domain with no row");
    assert_eq!(fx.resolve("no-at-sign"), Err(RouteError::NotOurs), "no domain");
    // The Kelvin sign (U+212A) is `k` in Unicode lower case; the lower case is ASCII only, so it never matches `ken`.
    assert_eq!(fx.resolve("\u{212A}en@example.test"), Ok(catch_all.clone()), "a non-ASCII letter is not folded");
    assert_eq!(fx.resolve("KEN@example.test"), Ok(fx.mailbox_of(&fx.ann_box, &fx.a_ken)), "twin: ASCII is folded");

    fx.settings.plus_separator = "-".to_string();
    assert_eq!(fx.resolve("ann-news@example.test"), Ok(ann.clone()), "the separator of the setting");
    assert_eq!(fx.resolve("ann+news@example.test"), Ok(catch_all.clone()), "+ is not the separator now");
    fx.settings.plus_separator = String::new();
    assert_eq!(fx.resolve("ann+news@example.test"), Ok(catch_all), "no separator: the catch-all");
    assert_eq!(fx.resolve("ann@example.test"), Ok(ann), "no separator: the exact row");

    fx.system().delete(ADDRESSES, &fx.a_catch_all, None).expect("the delete of the catch-all");
    assert_eq!(fx.resolve("zed@example.test"), Err(RouteError::Unknown), "no row and no catch-all");
}

/// T2: `postmaster@` and `abuse@` with no row go to the personal mailbox of each admin, also with a catch-all; with a
/// `postmaster@` row, that row wins.
#[tokio::test]
async fn postmaster_and_abuse() {
    let fx = fixture().await;
    assert_eq!(fx.resolve("postmaster@example.test"), Ok(Recipient::Admins));
    assert_eq!(fx.resolve("Abuse@Example.Test"), Ok(Recipient::Admins));
    let admins = fx.admins().await;
    assert_eq!(admins, vec![fx.ann.clone()], "ann is the one manager");
    let copies = targets(&fx.system(), &admins, &fx.recipients(&["postmaster@example.test"]), Verdict::Accept).expect("the targets");
    let expected = CopyTarget { mailbox: fx.ann_box.clone(), delivered_to: None, state: state(SpecialFolder::Inbox) };
    assert_eq!(copies, vec![expected]);

    let row = test_id("a-postmaster");
    fx.address(&row, "postmaster", &fx.example, Some(&fx.support), None);
    assert_eq!(fx.resolve("Postmaster@example.test"), Ok(fx.mailbox_of(&fx.support, &row)), "the row wins");
    assert_eq!(fx.resolve("abuse@example.test"), Ok(Recipient::Admins), "abuse has no row yet");
    assert_eq!(fx.resolve("postmaster+x@example.test"), Ok(fx.mailbox_of(&fx.support, &row)), "a sub-address: the role row");
}

/// A role name and its sub-addresses are decided before each other row: an owner who is not a manager writes a
/// `postmaster+x` and an `abuse+x` row (the rule refuses only the exact reserved names), and they never take the mail of
/// the role. Twin: a sub-address row of another name takes its mail.
#[tokio::test]
async fn a_sub_address_row_never_takes_a_role() {
    let fx = fixture().await;
    let fay = fx.h.as_user(&fx.fay);
    for (id, local) in [("a-pm-x", "postmaster+x"), ("a-abuse-x", "abuse+x"), ("a-sales-x", "sales+x")] {
        let fields = [("id", text(&test_id(id))), ("local_part", text(local)), ("domain", text(&fx.example)), ("mailbox", text(&fx.sales))];
        fay.insert(ADDRESSES, row(&fields)).unwrap_or_else(|error| panic!("a shared owner writes {local}: {error}"));
    }
    for address in ["postmaster+x@example.test", "Abuse+X@example.test", "postmaster@example.test"] {
        assert_eq!(fx.resolve(address), Ok(Recipient::Admins), "{address}");
    }
    assert_eq!(fx.resolve("sales+x@example.test"), Ok(fx.mailbox_of(&fx.sales, &test_id("a-sales-x"))), "twin: another name");
}

/// The security item of Task 6: a stored local part with an upper-case letter never matches. A shared owner who is not a
/// manager can write a `Postmaster` row (the rule compares the stored text); mail to `postmaster@` still goes to the
/// admins, and nobody may send as it. Twin: a lower-case row matches, for the resolve and for `send_as`.
#[tokio::test]
async fn an_upper_case_row_never_matches() {
    let fx = fixture().await;
    let fay = fx.h.as_user(&fx.fay);
    let upper = test_id("a-upper");
    let fields = [("id", text(&upper)), ("local_part", text("Postmaster")), ("domain", text(&fx.example)), ("mailbox", text(&fx.sales))];
    fay.insert(ADDRESSES, row(&fields)).expect("a shared owner writes a Postmaster row");
    for address in ["postmaster@example.test", "Postmaster@example.test", "POSTMASTER@EXAMPLE.TEST"] {
        assert_eq!(fx.resolve(address), Ok(Recipient::Admins), "{address}");
    }
    assert_eq!(send_as(&fx.system(), &fx.fay, "Postmaster@example.test"), Ok(SendAs::Denied));

    let sales = test_id("a-sales");
    let fields = [("id", text(&sales)), ("local_part", text("sales")), ("domain", text(&fx.example)), ("mailbox", text(&fx.sales))];
    fay.insert(ADDRESSES, row(&fields)).expect("a shared owner writes a lower-case row");
    let allowed = SendAs::Allowed { mailbox: fx.sales.clone(), address_id: sales.clone() };
    assert_eq!(send_as(&fx.system(), &fx.fay, "Sales@Example.TEST"), Ok(allowed), "twin: a lower-case row");
    assert_eq!(fx.resolve("SALES@example.test"), Ok(fx.mailbox_of(&fx.sales, &sales)), "twin: a lower-case row");

    let lower = test_id("a-postmast");
    fx.address(&lower, "postmaster", &fx.example, Some(&fx.support), None);
    assert_eq!(fx.resolve("Postmaster@example.test"), Ok(fx.mailbox_of(&fx.support, &lower)), "twin: the lower-case row");
    let allowed = SendAs::Allowed { mailbox: fx.support.clone(), address_id: lower };
    assert_eq!(send_as(&fx.system(), &fx.bob, "Postmaster@example.test"), Ok(allowed), "twin: the lower-case row");
}

/// G226 (ruling 22 of the mail-gaps plan): a closed address takes no mail and sends none. With the catch-all of
/// `example.test` in place, a closed `sales@` and its sub-address are unknown (no fall-through to the catch-all), and
/// fay may not send as it; a closed `postmaster@` row goes to the admins. The twins: the same rows open.
#[tokio::test]
async fn a_closed_address_takes_no_mail() {
    let fx = fixture().await;
    let (sales, postmaster) = (test_id("a-sales"), test_id("a-postmaster"));
    fx.address(&sales, "sales", &fx.example, Some(&fx.sales), None);
    fx.address(&postmaster, "postmaster", &fx.example, Some(&fx.support), None);
    let set_closed = |id: &str, closed: bool| {
        fx.system().update(ADDRESSES, id, row(&[("closed", Value::Bool(closed))]), None).expect("the close");
    };
    let open_sales = fx.mailbox_of(&fx.sales, &sales);
    assert_eq!(fx.resolve("sales@example.test"), Ok(open_sales.clone()), "twin: the open row");
    assert_eq!(fx.resolve("sales+x@example.test"), Ok(open_sales), "twin: a sub-address of the open row");
    assert_eq!(fx.resolve("postmaster@example.test"), Ok(fx.mailbox_of(&fx.support, &postmaster)), "twin: the open role row");
    let allowed = SendAs::Allowed { mailbox: fx.sales.clone(), address_id: sales.clone() };
    assert_eq!(send_as(&fx.system(), &fx.fay, "sales@example.test"), Ok(allowed), "twin: fay sends as the open row");

    set_closed(&sales, true);
    set_closed(&postmaster, true);
    assert_eq!(fx.resolve("sales@example.test"), Err(RouteError::Unknown), "a closed row");
    assert_eq!(fx.resolve("sales+x@example.test"), Err(RouteError::Unknown), "a sub-address of a closed row");
    assert_eq!(fx.resolve("zed@example.test"), Ok(fx.mailbox_of(&fx.support, &fx.a_catch_all)), "the catch-all still works");
    assert_eq!(fx.resolve("postmaster@example.test"), Ok(Recipient::Admins), "a closed role row goes to the admins");
    assert_eq!(send_as(&fx.system(), &fx.fay, "sales@example.test"), Ok(SendAs::Denied), "fay sends as no closed row");

    set_closed(&fx.a_catch_all, true);
    assert_eq!(fx.resolve("zed@example.test"), Err(RouteError::Unknown), "a closed catch-all");
}

/// T3: a group address gives the personal mailbox of each member that has one (dan has none); a group with no member that
/// can receive is unknown.
#[tokio::test]
async fn groups_fan_out() {
    let fx = fixture().await;
    let team = Recipient::Group { group: fx.team.clone(), address: fx.a_team.clone() };
    assert_eq!(fx.resolve("Team@example.test"), Ok(team.clone()));
    assert_eq!(fx.resolve("team+x@example.test"), Ok(team));
    let copies = targets(&fx.system(), &[], &fx.recipients(&["team@example.test"]), Verdict::Accept).expect("the targets");
    let expected = vec![
        CopyTarget { mailbox: fx.bob_box.clone(), delivered_to: Some(fx.a_team.clone()), state: state(SpecialFolder::Inbox) },
        CopyTarget { mailbox: fx.cat_box.clone(), delivered_to: Some(fx.a_team.clone()), state: state(SpecialFolder::Inbox) },
    ];
    let mut copies = copies;
    copies.sort_by(|a, b| a.mailbox.cmp(&b.mailbox));
    let mut expected = expected;
    expected.sort_by(|a, b| a.mailbox.cmp(&b.mailbox));
    assert_eq!(copies, expected, "bob and cat; dan has no personal mailbox");
    assert_eq!(fx.resolve("lonely@example.test"), Err(RouteError::Unknown), "a group with no member that can receive");
}

/// T4: one copy for each mailbox, with `delivered_to` the address of the first recipient in RCPT order; the state targets
/// of a junk verdict; one state target for a user with a direct and a group row.
#[tokio::test]
async fn one_copy_per_mailbox() {
    let fx = fixture().await;
    let system = fx.system();
    let copies = targets(&system, &[], &fx.recipients(&["ann@example.test", "team@example.test", "ann+x@example.test"]), Verdict::Accept)
        .expect("the targets");
    let mailboxes: Vec<&str> = copies.iter().map(|copy| copy.mailbox.as_str()).collect();
    assert_eq!(mailboxes.len(), 3, "{copies:?}");
    assert_eq!(
        mailboxes.iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([&fx.ann_box.as_str(), &fx.bob_box.as_str(), &fx.cat_box.as_str()])
    );
    let ann = copies.iter().find(|copy| copy.mailbox == fx.ann_box).expect("ann's copy");
    assert_eq!(ann.delivered_to.as_deref(), Some(fx.a_ann.as_str()));

    let copies =
        targets(&system, &[], &fx.recipients(&["ann.alias@example.test", "team@example.test", "ann@example.test"]), Verdict::Accept)
            .expect("the targets");
    assert_eq!(copies.len(), 3, "{copies:?}");
    let ann = copies.iter().find(|copy| copy.mailbox == fx.ann_box).expect("ann's copy");
    assert_eq!(ann.delivered_to.as_deref(), Some(fx.a_alias.as_str()), "the first recipient in RCPT order");

    let copies = targets(&system, &[], &fx.recipients(&["ann@example.test", "team@example.test"]), Verdict::Junk).expect("the targets");
    assert_eq!(copies.len(), 3, "{copies:?}");
    assert!(copies.iter().all(|copy| copy.state == state(SpecialFolder::Junk)), "{copies:?}");

    // A shared mailbox with four users and a guest member gets one copy with one shared state target.
    let copies = targets(&system, &[], &fx.recipients(&["zed@example.test"]), Verdict::Accept).expect("the targets");
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert_eq!(copies[0].mailbox, fx.support);
    assert_eq!(copies[0].state, state(SpecialFolder::Inbox));
}

/// T5: who may send as an address. An owner or a member may; a reader, a guest, an ex-member and a non-member may not; a
/// group address and the catch-all are no one's.
#[tokio::test]
async fn send_as_members_only() {
    let fx = fixture().await;
    let system = fx.system();
    let support = SendAs::Allowed { mailbox: fx.support.clone(), address_id: fx.a_support.clone() };
    assert_eq!(send_as(&system, &fx.bob, "support@example.test"), Ok(support.clone()), "bob: a reader row and a member group row");
    assert_eq!(send_as(&system, &fx.bob, "SUPPORT@Example.Test"), Ok(support.clone()), "any case");
    assert_eq!(send_as(&system, &fx.ann, "support@example.test"), Ok(support.clone()), "ann: an owner");
    assert_eq!(send_as(&system, &fx.cat, "support@example.test"), Ok(SendAs::Reader), "cat: a reader");
    assert_eq!(send_as(&system, &fx.dan, "support@example.test"), Ok(SendAs::Denied), "dan: not a member");
    assert_eq!(send_as(&system, &fx.eve, "support@example.test"), Ok(SendAs::Denied), "eve: a guest with a member row");
    assert_eq!(send_as(&system, &fx.fay, "support@example.test"), Ok(support), "fay: a member through helpers");
    fx.core_delete("group_members", &fx.helpers_fay);
    assert_eq!(send_as(&system, &fx.fay, "support@example.test"), Ok(SendAs::Denied), "fay: an ex-member of helpers");
    for user in [&fx.ann, &fx.bob, &fx.cat] {
        assert_eq!(send_as(&system, user, "team@example.test"), Ok(SendAs::Denied), "a group address");
    }
    assert_eq!(send_as(&system, &fx.ann, "*@example.test"), Ok(SendAs::Denied), "the catch-all");
    assert_eq!(send_as(&system, &fx.ann, "zed@example.test"), Ok(SendAs::Denied), "an address of the catch-all");
    assert_eq!(send_as(&system, &fx.ann, "ann+x@example.test"), Ok(SendAs::Denied), "a sub-address");
    let ann = SendAs::Allowed { mailbox: fx.ann_box.clone(), address_id: fx.a_ann.clone() };
    assert_eq!(send_as(&system, &fx.ann, "ann@example.test"), Ok(ann));
    assert_eq!(send_as(&system, &fx.bob, "ann@example.test"), Ok(SendAs::Denied), "another user's mailbox");
    let ken = SendAs::Allowed { mailbox: fx.ann_box.clone(), address_id: fx.a_ken.clone() };
    assert_eq!(send_as(&system, &fx.ann, "\u{212A}en@example.test"), Ok(SendAs::Denied), "a non-ASCII letter is not folded");
    assert_eq!(send_as(&system, &fx.ann, "KEN@example.test"), Ok(ken), "twin: ASCII is folded");
    assert_eq!(user_mailboxes(&system, &fx.eve), Ok(Vec::new()), "a guest has no mailbox");

    let bob: BTreeMap<String, MemberRole> = user_mailboxes(&system, &fx.bob).expect("bob's mailboxes").into_iter().collect();
    assert_eq!(bob, BTreeMap::from([(fx.bob_box.clone(), MemberRole::Owner), (fx.support.clone(), MemberRole::Member)]));
    let fay: BTreeMap<String, MemberRole> = user_mailboxes(&system, &fx.fay).expect("fay's mailboxes").into_iter().collect();
    assert_eq!(fay, BTreeMap::from([(fx.sales.clone(), MemberRole::Owner)]), "not support after the group row went");
}

/// T5b (core spec 6a): a deleted user is not a user of mail, as a guest is not, although the `members` rows that name the
/// user stay. After the delete of ann, she sends as no address of her mailbox, has no mailbox, and is no user of
/// `support` (so no writer). The twin: before the delete, she is each of these.
#[tokio::test]
async fn a_deleted_user_is_no_member() {
    let fx = fixture().await;
    let system = fx.system();
    let users_of_support = || -> BTreeSet<String> {
        mailbox_users(&system, &fx.support).expect("the users of support").into_iter().map(|(user, _)| user).collect()
    };
    let ann = SendAs::Allowed { mailbox: fx.ann_box.clone(), address_id: fx.a_ann.clone() };
    assert_eq!(send_as(&system, &fx.ann, "ann@example.test"), Ok(ann), "the twin: ann sends as her address");
    assert!(!user_mailboxes(&system, &fx.ann).expect("ann's mailboxes").is_empty(), "the twin: ann has mailboxes");
    assert!(users_of_support().contains(&fx.ann), "the twin: ann is a user of support");

    fx.h.delete_user(&fx.ann).await;
    assert_eq!(send_as(&system, &fx.ann, "ann@example.test"), Ok(SendAs::Denied), "a deleted user sends as no address");
    assert_eq!(user_mailboxes(&system, &fx.ann), Ok(Vec::new()), "a deleted user has no mailbox");
    assert!(!users_of_support().contains(&fx.ann), "a deleted user is no user of support");
    assert!(system.get(MEMBERS, &test_id("s-ann")).expect("a read").is_some(), "the member row of ann stays");
}

/// T6: the quota of a mailbox: NULL is the default, 0 is none; the room at and around the quota.
#[tokio::test]
async fn quota_room() {
    let mut fx = fixture().await;
    assert_eq!(quota_of(&fx.settings, None), Some(10_240 * MIB), "the default of defaultQuotaMb");
    assert_eq!(quota_of(&fx.settings, Some(0)), None, "0 is no quota");
    assert_eq!(quota_of(&fx.settings, Some(5000)), Some(5000));
    fx.settings.default_quota_mb = 0;
    assert_eq!(quota_of(&fx.settings, None), None, "a default of 0 is no quota");
    fx.settings.default_quota_mb = 1;
    let system = fx.system();
    let set = |quota: Value, used: i64| {
        system.update(MAILBOXES, &fx.support, row(&[("quota_bytes", quota), ("used_bytes", Value::Int(used))]), None).expect("the update");
    };
    set(Value::Int(1000), 1000);
    assert_eq!(room(&system, &fx.settings, &fx.support, 1), Ok(QuotaRoom::Full), "used = quota");
    assert_eq!(room(&system, &fx.settings, &fx.support, 0), Ok(QuotaRoom::Full), "used = quota, no bytes");
    set(Value::Int(1000), 900);
    assert_eq!(room(&system, &fx.settings, &fx.support, 101), Ok(QuotaRoom::OverAfter), "used + add > quota");
    assert_eq!(room(&system, &fx.settings, &fx.support, 100), Ok(QuotaRoom::Fits), "used + add = quota");
    set(Value::Null, i64::try_from(MIB).expect("a small number") - 10);
    assert_eq!(room(&system, &fx.settings, &fx.support, 11), Ok(QuotaRoom::OverAfter), "NULL: the default quota");
    assert_eq!(room(&system, &fx.settings, &fx.support, 10), Ok(QuotaRoom::Fits), "NULL: the default quota");
    set(Value::Int(0), 1_000_000_000);
    assert_eq!(room(&system, &fx.settings, &fx.support, u64::MAX), Ok(QuotaRoom::Fits), "0: no quota");
}

/// The special folders of `mailbox`, by `special`.
fn special_rows(fx: &Fx, mailbox: &str) -> Vec<Row> {
    let filter = Expr::And(vec![
        Expr::Eq(Box::new(Expr::Field("mailbox".into())), Box::new(Expr::Value(Scalar::Text(mailbox.into())))),
        Expr::Not(Box::new(Expr::IsNull(Box::new(Expr::Field("special".into()))))),
    ]);
    fx.system().find(FOLDERS, Some(&filter), &[], None).expect("the folders")
}

/// The id of each special of `ids`, by special name.
fn by_special(ids: &SpecialIds) -> BTreeMap<&'static str, String> {
    BTreeMap::from([
        ("inbox", ids.inbox.clone()),
        ("sent", ids.sent.clone()),
        ("drafts", ids.drafts.clone()),
        ("archive", ids.archive.clone()),
        ("junk", ids.junk.clone()),
        ("trash", ids.trash.clone()),
    ])
}

/// Asserts that the special rows of `mailbox` are exactly `ids`, one row for each special.
fn assert_one_set(fx: &Fx, mailbox: &str, ids: &SpecialIds) {
    let rows = special_rows(fx, mailbox);
    assert!(!rows.is_empty(), "the folders exist");
    let stored: BTreeMap<&'static str, String> = rows
        .iter()
        .map(|row| {
            let special = match row.get("special") {
                Some(Value::Text(special)) => SpecialFolder::parse(special).expect("a special").as_str(),
                other => panic!("a special value: {other:?}"),
            };
            let id = match row.get("id") {
                Some(Value::Text(id)) => id.clone(),
                other => panic!("an id: {other:?}"),
            };
            (special, id)
        })
        .collect();
    assert_eq!(rows.len(), 6, "one row for each special: {rows:?}");
    assert_eq!(stored, by_special(ids));
}

/// T7 and FS1: the special folders are made one time for each mailbox. Two calls give the same ids; two threads at one time give one set; a call
/// whose read is older than another call's write reads that call's rows; a user folder that holds a special's name does
/// not stop the special.
#[tokio::test]
async fn special_folders_once() {
    let fx = fixture().await;
    let system = fx.system();
    let ids = ClockIds::new(fx.h.cx().clock());
    let first = ensure_special(&system, &ids, &fx.ann_box).expect("the first call");
    let again = ensure_special(&system, &ids, &fx.ann_box).expect("the second call");
    assert_eq!(first, again);
    assert_eq!(by_special(&first).values().collect::<BTreeSet<_>>().len(), 6, "six ids");
    assert_one_set(&fx, &fx.ann_box, &first);

    let stale = ensure_special_after_stale_read(&system, &ids, &fx.ann_box);
    assert_eq!(stale, Ok(first.clone()), "the loser reads the winner's rows");
    assert_one_set(&fx, &fx.ann_box, &first);

    let barrier = Arc::new(Barrier::new(2));
    let race: Vec<_> = (0..2)
        .map(|_| {
            let (system, barrier, sales) = (fx.system(), Arc::clone(&barrier), fx.sales.clone());
            let ids = ids.clone();
            ferrobase_spawn::spawn_thread(move || {
                barrier.wait();
                ensure_special(&system, &ids, &sales)
            })
        })
        .collect();
    let answers: Vec<SpecialIds> = race.into_iter().map(|thread| thread.join().expect("the thread").expect("ensure_special")).collect();
    assert_eq!(answers[0], answers[1], "one set");
    assert_one_set(&fx, &fx.sales, &answers[0]);
    // FS1: the set is of the mailbox (unique on (mailbox, special)): sales has its own six rows, and ann's set stays.
    let ann_ids: BTreeSet<String> = by_special(&first).into_values().collect();
    let sales_ids: BTreeSet<String> = by_special(&answers[0]).into_values().collect();
    assert!(ann_ids.is_disjoint(&sales_ids), "each mailbox has its own special folders");
    assert_one_set(&fx, &fx.ann_box, &first);

    let junk = test_id("ann-junk");
    let fields = [("id", text(&junk)), ("mailbox", text(&fx.support)), ("name", text("Junk"))];
    fx.h.as_user(&fx.ann).insert(FOLDERS, row(&fields)).expect("ann (the owner) makes a folder named Junk");
    let answer = ensure_special(&system, &ids, &fx.support);
    assert!(answer.is_ok(), "a taken name does not stop the special: {answer:?}");
    let made = answer.expect("the specials of support");
    assert_ne!(made.junk, junk, "the special is another row");
    assert_one_set(&fx, &fx.support, &made);
}

/// The time part of a ULID (its first 10 characters, Crockford base 32), in milliseconds.
fn ulid_time(id: &str) -> u64 {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    id.bytes().take(10).fold(0, |time, byte| {
        let digit = ALPHABET.iter().position(|letter| *letter == byte).expect("a ULID character");
        time * 32 + u64::try_from(digit).expect("a small number")
    })
}

/// The ids of a seed run, as a test makes them: a count, so that each run gives the same ids.
struct CountedIds(std::sync::atomic::AtomicUsize);

impl RowIds for CountedIds {
    fn new_id(&self) -> Result<String, DataError> {
        let count = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(test_id(&format!("seed-{count}")))
    }
}

/// The ids of new folders come from the id source of the caller: the package clock (ruling 13), or the seed source.
#[tokio::test]
async fn special_folder_ids_come_from_the_caller() {
    let fx = fixture().await;
    let system = fx.system();
    const AT: i64 = 1_234_567_890_123;
    fx.h.clock().set(AT);
    let made = ensure_special(&system, &ClockIds::new(fx.h.cx().clock()), &fx.ann_box).expect("the folders");
    for id in by_special(&made).values() {
        assert_eq!(ulid_time(id), AT.cast_unsigned(), "the time part of {id} is the package clock");
    }
    let made = ensure_special(&system, &CountedIds(0.into()), &fx.bob_box).expect("the folders");
    let expected: BTreeSet<String> = (0..6).map(|count| test_id(&format!("seed-{count}"))).collect();
    assert_eq!(by_special(&made).into_values().collect::<BTreeSet<_>>(), expected, "the ids of the seed source");
}

/// A read crosses one `In` chunk (more than 100 groups) and one page (more than 1000 rows): the mailbox `big` has 101
/// group rows; the first group has 1001 users, each other group one user.
#[tokio::test]
async fn reads_cross_a_chunk_and_a_page() {
    let fx = fixture().await;
    let big = test_id("big");
    fx.insert(MAILBOXES, &[("id", text(&big)), ("kind", text("shared")), ("name", text("big"))]);
    let groups: Vec<String> = (0..101).map(|n| test_id(&format!("g{n}"))).collect();
    let mut users: Vec<String> = (0..1001).map(|n| test_id(&format!("u{n}"))).collect();
    let mut core = Vec::new();
    let mut in_groups = Vec::new();
    for (n, group) in groups.iter().enumerate() {
        core.push(op("user_groups", &[("id", text(group)), ("name", text(&format!("g{n}")))]));
        if n > 0 {
            users.push(test_id(&format!("v{n}")));
        }
    }
    for (n, user) in users.iter().enumerate() {
        core.push(op("users", &[("id", text(user)), ("name", text(&format!("user {n}"))), ("role", text("member"))]));
        let group = if n < 1001 { &groups[0] } else { &groups[n - 1000] };
        in_groups.push(op("group_members", &[("id", text(&test_id(&format!("gm{n}")))), ("group_id", text(group)), ("user", text(user))]));
    }
    core.extend(in_groups);
    for ops in core.chunks(500) {
        fx.h.database().write_as(&Authority::Full, ops.to_vec()).expect("the core rows");
    }
    for (n, group) in groups.iter().enumerate() {
        fx.member(&test_id(&format!("bm{n}")), &big, None, Some(group), "member");
    }
    let found = mailbox_users(&fx.system(), &big).expect("the users of big");
    assert!(!found.is_empty(), "the users of big");
    let found: BTreeSet<String> = found.into_iter().map(|(user, _)| user).collect();
    assert_eq!(found, users.into_iter().collect::<BTreeSet<_>>(), "1001 users of one group and 100 of other groups");
}

/// One core insert with full authority.
fn op(collection: &str, fields: &[(&str, Value)]) -> Op {
    Op::Insert { collection: CollectionName::parse(collection).expect("a core collection"), row: row(fields) }
}

/// T8: a read that fails is `Lookup`, never `Unknown`: when each read fails, and when the read of the addresses fails
/// after the read of the domain worked. Twin: before the fault the address resolves.
#[tokio::test]
async fn a_lookup_failure_is_lookup() {
    let fx = fixture().await;
    assert_eq!(fx.resolve("zed@example.test"), Ok(fx.mailbox_of(&fx.support, &fx.a_catch_all)), "before the fault");
    let recipients = fx.recipients(&["team@example.test"]);
    fx.h.database()
        .with_writer(|conn| conn.execute_batch(r#"ALTER TABLE "mailproto_addresses" RENAME TO "mailproto_addresses_gone""#))
        .expect("the writer")
        .expect("the rename");
    for address in ["zed@example.test", "ann@example.test", "postmaster@example.test"] {
        assert!(matches!(fx.resolve(address), Err(RouteError::Lookup(_))), "{address}: {:?}", fx.resolve(address));
    }
    assert!(targets(&fx.system(), &[], &recipients, Verdict::Accept).is_ok(), "the targets do not read the addresses");
    fx.h.break_reads();
    for address in ["zed@example.test", "x@other.test"] {
        assert!(matches!(fx.resolve(address), Err(RouteError::Lookup(_))), "{address}");
    }
    let answer = targets(&fx.system(), std::slice::from_ref(&fx.ann), &recipients, Verdict::Accept);
    assert!(matches!(answer, Err(RouteError::Lookup(_))), "{answer:?}");
}

/// T9: two direct rows of one user in one mailbox give the user one time, with the highest role (ruling 44), in each order
/// of the rows.
#[tokio::test]
async fn duplicate_member_rows() {
    let fx = fixture().await;
    let system = fx.system();
    for (name, roles) in [("dup-a", ["owner", "reader", "member"]), ("dup-b", ["reader", "member", "owner"])] {
        let mailbox = test_id(name);
        fx.insert(MAILBOXES, &[("id", text(&mailbox)), ("kind", text("shared")), ("name", text(name))]);
        for (place, role) in roles.iter().enumerate() {
            fx.member(&test_id(&format!("{name}-{place}")), &mailbox, Some(&fx.bob), None, role);
        }
        assert_eq!(mailbox_users(&system, &mailbox), Ok(vec![(fx.bob.clone(), MemberRole::Owner)]), "{name}");
    }
    let support = mailbox_users(&system, &fx.support).expect("the users of support");
    let mut expected = vec![
        (fx.ann.clone(), MemberRole::Owner),
        (fx.bob.clone(), MemberRole::Member),
        (fx.cat.clone(), MemberRole::Reader),
        (fx.fay.clone(), MemberRole::Member),
    ];
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(support, expected, "in user id order; a direct reader row and a member group row give member; no guest");
}
