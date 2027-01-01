//! The offboard step of mail (plan offboard, Task 6; D6, F5 and rulings C2, C5, C6): a user delete hands the leaver's
//! `manual` and `rule` addresses to the new owner's personal mailbox or closes them (G226; the moved `rule` address
//! becomes `manual`, ruling 25 of the mail-gaps plan), deletes the identities, and makes the new owner an owner of each
//! shared mailbox that has the leaver as its only owner.
//!
//! Each test starts a `MailHarness` (its auth service runs the step of `mailproto`) with the fixture of this file,
//! written with `system()`:
//! - the users `lea` (the leaver), `hal` (the heir), `oth` (another member), `nob` (a member with no personal
//!   mailbox), `gus` (a guest who kept a personal mailbox) and `ded` (deleted);
//! - the domain `d.test`; the personal mailboxes of lea, hal and gus, each with its owner row;
//! - on lea's mailbox the `rule` address `lea@` and the `manual` addresses `sales@` and `old@`; on hal's the `rule`
//!   address `hal@`;
//! - the identities of lea on `sales@` and on `team@` (an address of the shared mailbox `other`), of oth on `old@`
//!   and of hal on `hal@`; the profile of hal (email name `hal`, default identity `hal-hal`);
//! - the shared mailboxes, each with an owner row of lea: `sole` (no other row), `member` (a direct `member` row of
//!   hal), `crew` (a `member` row of the group `crew`, which holds hal), `grouped` (an `owner` row of the group `grp`),
//!   `other` (an `owner` row of oth), `dead` (an `owner` row of ded) and `guested` (an `owner` row of gus).
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD` on each delete: a step that
//! called back to the writer would wait for itself. A refused delete changes no row.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase_auth::AuthError;
use ferrobase_auth::ops::{DeleteAnswer, DeleteRequest};
use ferrobase_data::{Expr, Row, Scalar, Value, test_id};
use ferrobase_packages::rust_package::RustPackage;
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::model::{Direction, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::reconcile::{ReconcileReason, reconcile};
use ferrobase_pkg_mailproto::route::{Recipient, RouteError, resolve};
use ferrobase_pkg_mailproto::store::blob::{RawSource, put_raw};
use ferrobase_pkg_mailproto::store::deliver::{CopyMeta, CopyOutcome, CopyTarget, QuotaMode, StateTarget, Store, store_copy};
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, parse_message};
use ferrobase_pkg_mailproto::test_support::MailHarness;
use ferrobase_pkg_mailproto::{Mail, MailInstance, MailSettings, TARGET_GUEST, TARGET_NO_MAILBOX};

const HANG_GUARD: Duration = Duration::from_secs(60);

const DOMAINS: &str = "mailproto/domains";
const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const ADDRESSES: &str = "mailproto/addresses";
const IDENTITIES: &str = "mailproto/identities";
const MESSAGES: &str = "mailproto/messages";
const STATES: &str = "mailproto/states";
const PROFILES: &str = "mailproto/profiles";

const T0: i64 = 1_800_000_000_000;

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn eq(name: &str, value: &str) -> Expr {
    Expr::Eq(Box::new(Expr::Field(name.into())), Box::new(Expr::Value(Scalar::Text(value.into()))))
}

fn every_row() -> Expr {
    Expr::Not(Box::new(Expr::IsNull(Box::new(Expr::Field("id".into())))))
}

fn text_of<'a>(row: &'a Row, name: &str) -> Option<&'a str> {
    match row.get(name) {
        Some(Value::Text(value)) => Some(value),
        _ => None,
    }
}

/// The ids of the fixture.
struct Fx {
    h: MailHarness,
    settings: MailSettings,
    lea: String,
    hal: String,
    oth: String,
    nob: String,
    gus: String,
    lea_box: String,
    hal_box: String,
    crew: String,
    grp: String,
}

/// The id of the shared mailbox `name`.
fn shared(name: &str) -> String {
    test_id(&format!("box-{name}"))
}

/// The id of the address `local`@d.test.
fn address(local: &str) -> String {
    test_id(&format!("adr-{local}"))
}

/// The id of the identity `name`.
fn identity(name: &str) -> String {
    test_id(&format!("i-{name}"))
}

/// The shared mailboxes of the fixture.
const SHARED: [&str; 7] = ["sole", "member", "crew", "grouped", "other", "dead", "guested"];

impl Fx {
    fn insert(&self, collection: &str, fields: &[(&str, Value)]) {
        self.h.system().insert(collection, row(fields)).unwrap_or_else(|error| panic!("the fixture row of {collection}: {error}"));
    }

    fn rows(&self, collection: &str, filter: Expr) -> Vec<Row> {
        self.h.system().find(collection, Some(&filter), &[], None).expect("the rows")
    }

    /// Each row of the mail collections that the step can change, by collection and id.
    fn snapshot(&self) -> BTreeMap<(String, String), Row> {
        let mut all = BTreeMap::new();
        for collection in [ADDRESSES, IDENTITIES, MEMBERS, MAILBOXES] {
            for found in self.rows(collection, every_row()) {
                let id = text_of(&found, "id").expect("an id").to_string();
                all.insert((collection.to_string(), id), found);
            }
        }
        all
    }

    /// The mailbox of each address, by address id.
    fn address_mailboxes(&self) -> BTreeMap<String, String> {
        self.rows(ADDRESSES, every_row())
            .iter()
            .map(|found| (text_of(found, "id").expect("an id").to_string(), text_of(found, "mailbox").unwrap_or("").to_string()))
            .collect()
    }

    /// Whether the address `local`@d.test is closed, and its source.
    fn closed_source(&self, local: &str) -> (bool, String) {
        let found = self.rows(ADDRESSES, eq("id", &address(local)));
        let found = found.first().unwrap_or_else(|| panic!("the address {local}@ stays"));
        (found.get("closed") == Some(&Value::Bool(true)), text_of(found, "source").unwrap_or("").to_string())
    }

    fn identity_ids(&self) -> BTreeSet<String> {
        self.rows(IDENTITIES, every_row()).iter().map(|found| text_of(found, "id").expect("an id").to_string()).collect()
    }

    /// The member rows of `mailbox` as (user or group, role): `u:<id>` or `g:<id>`.
    fn members_of(&self, mailbox: &str) -> BTreeSet<(String, String)> {
        self.rows(MEMBERS, eq("mailbox", mailbox))
            .iter()
            .map(|found| {
                let who = match (text_of(found, "user"), text_of(found, "group_id")) {
                    (Some(user), _) => format!("u:{user}"),
                    (None, Some(group)) => format!("g:{group}"),
                    (None, None) => panic!("a member row names a user or a group: {found:?}"),
                };
                (who, text_of(found, "role").expect("a role").to_string())
            })
            .collect()
    }

    fn is_deleted(&self, user: &str) -> bool {
        let found = self.h.system().get("users", user).expect("the read").expect("the users row");
        found.get("deleted") == Some(&Value::Bool(true))
    }

    /// The delete of lea with `to` as the new owner, under the hang guard.
    async fn delete_lea(&self, to: Option<&str>, dry_run: bool) -> Result<DeleteAnswer, AuthError> {
        self.delete(&self.lea, to, dry_run).await
    }

    /// The delete of `leaver` with `to` as the new owner, under the hang guard.
    async fn delete(&self, leaver: &str, to: Option<&str>, dry_run: bool) -> Result<DeleteAnswer, AuthError> {
        let request = DeleteRequest { transfer_to: to.map(str::to_string), dry_run, ..DeleteRequest::default() };
        tokio::time::timeout(HANG_GUARD, self.h.delete_user_to(leaver, request)).await.expect("the delete does not hang")
    }

    /// The user `rob` with a personal mailbox that has only the `rule` address `rob@`, and no shared mailbox.
    fn rob(&self) -> String {
        let rob = self.h.make_user_with("rob", "member", Some("rob@corp.test"), None);
        self.personal("rob", &rob);
        self.address_row("rob", &test_id("box-rob"), "rule");
        rob
    }

    /// Makes the personal mailbox `box-<name>` of `user` with its owner row.
    fn personal(&self, name: &str, user: &str) {
        let id = test_id(&format!("box-{name}"));
        self.insert(MAILBOXES, &[("id", text(&id)), ("kind", text("personal")), ("owner", text(user)), ("name", text(name))]);
        self.member_row(&format!("own-{name}"), &id, ("user", user), "owner");
    }

    fn member_row(&self, id: &str, mailbox: &str, who: (&str, &str), role: &str) {
        self.insert(MEMBERS, &[("id", text(&test_id(id))), ("mailbox", text(mailbox)), (who.0, text(who.1)), ("role", text(role))]);
    }

    fn address_row(&self, local: &str, mailbox: &str, source: &str) {
        let domain = test_id("dom-d");
        let fields = [
            ("id", text(&address(local))),
            ("local_part", text(local)),
            ("domain", text(&domain)),
            ("mailbox", text(mailbox)),
            ("source", text(source)),
        ];
        self.insert(ADDRESSES, &fields);
    }

    fn identity_row(&self, name: &str, user: &str, local: &str, mailbox: &str) {
        let fields = [("id", text(&identity(name))), ("user", text(user)), ("address", text(&address(local))), ("mailbox", text(mailbox))];
        self.insert(IDENTITIES, &fields);
    }
}

/// The fixture of the file on the harness `h`.
async fn fixture(h: MailHarness) -> Fx {
    h.clock().set(T0);
    let settings = MailSettings::from_context(h.cx()).expect("the settings");
    let user = |name: &str, role: &str| h.make_user_with(name, role, Some(&format!("{name}@corp.test")), None);
    let (lea, hal, oth, nob, gus, ded) = (
        user("lea", "member"),
        user("hal", "member"),
        user("oth", "member"),
        user("nob", "member"),
        user("gus", "guest"),
        user("ded", "member"),
    );
    let crew = h.make_group("crew", &[&hal]);
    let grp = h.make_group("grp", &[&oth]);
    let fx = Fx { settings, lea_box: test_id("box-lea"), hal_box: test_id("box-hal"), lea, hal, oth, nob, gus, crew, grp, h };
    fx.insert(DOMAINS, &[("id", text(&test_id("dom-d"))), ("name", text("d.test")), ("status", text("active"))]);
    fx.personal("lea", &fx.lea);
    fx.personal("hal", &fx.hal);
    fx.personal("gus", &fx.gus);
    for name in SHARED {
        fx.insert(MAILBOXES, &[("id", text(&shared(name))), ("kind", text("shared")), ("name", text(name))]);
        fx.member_row(&format!("lea-{name}"), &shared(name), ("user", &fx.lea), "owner");
    }
    fx.member_row("hal-member", &shared("member"), ("user", &fx.hal), "member");
    fx.member_row("crew-crew", &shared("crew"), ("group_id", &fx.crew), "member");
    fx.member_row("grp-grouped", &shared("grouped"), ("group_id", &fx.grp), "owner");
    fx.member_row("oth-other", &shared("other"), ("user", &fx.oth), "owner");
    fx.member_row("ded-dead", &shared("dead"), ("user", &ded), "owner");
    fx.member_row("gus-guested", &shared("guested"), ("user", &fx.gus), "owner");
    fx.address_row("lea", &fx.lea_box, "rule");
    fx.address_row("sales", &fx.lea_box, "manual");
    fx.address_row("old", &fx.lea_box, "manual");
    fx.address_row("hal", &fx.hal_box, "rule");
    fx.address_row("team", &shared("other"), "manual");
    fx.identity_row("lea-sales", &fx.lea, "sales", &fx.lea_box);
    fx.identity_row("lea-team", &fx.lea, "team", &shared("other"));
    fx.identity_row("oth-old", &fx.oth, "old", &fx.lea_box);
    fx.identity_row("hal-hal", &fx.hal, "hal", &fx.hal_box);
    fx.insert(
        PROFILES,
        &[
            ("id", text(&test_id("prof-hal"))),
            ("user", text(&fx.hal)),
            ("email_name", text("hal")),
            ("default_identity", text(&identity("hal-hal"))),
        ],
    );
    fx.h.delete_user(&ded).await;
    fx
}

fn counts(pairs: &[(&str, u64)]) -> BTreeMap<String, BTreeMap<String, u64>> {
    let counts = pairs.iter().map(|(key, count)| ((*key).to_string(), *count)).collect();
    BTreeMap::from([("mailproto".to_string(), counts)])
}

/// The counts of a delete of lea to hal: the `rule` address `lea@` moves with the two `manual` ones (ruling 25).
fn transfer_counts() -> BTreeMap<String, BTreeMap<String, u64>> {
    counts(&[("addressesMoved", 3), ("identitiesDeleted", 3), ("mailboxesHandedOver", 5)])
}

/// The profile row of `user`.
fn profile_of(fx: &Fx, user: &str) -> Row {
    let found = fx.rows(PROFILES, eq("user", user));
    assert_eq!(found.len(), 1, "one profile of {user}: {found:?}");
    found.into_iter().next().unwrap_or_default()
}

/// The counts of a delete of lea in Keep mode.
fn keep_counts() -> BTreeMap<String, BTreeMap<String, u64>> {
    counts(&[("addressesClosed", 3), ("identitiesDeleted", 3)])
}

/// D6.2: each `manual` address of lea's personal mailbox points at hal's personal mailbox; the other addresses do not
/// move. The answer carries the counts (C2).
#[tokio::test]
async fn transfer_moves_manual_addresses_to_the_heir() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let before = fx.address_mailboxes();
    assert_eq!(before.get(&address("sales")), Some(&fx.lea_box), "the twin: sales is lea's");
    let answer = fx.delete_lea(Some(&fx.hal), false).await.expect("the delete");
    assert_eq!(answer.packages, transfer_counts());
    assert!(fx.is_deleted(&fx.lea));
    let after = fx.address_mailboxes();
    assert_eq!(after.get(&address("sales")), Some(&fx.hal_box));
    assert_eq!(after.get(&address("old")), Some(&fx.hal_box));
    assert_eq!(after.get(&address("hal")), Some(&fx.hal_box), "hal's own address stays");
    assert_eq!(after.get(&address("team")), Some(&shared("other")), "an address of a shared mailbox does not move");
    let moved = fx.rows(ADDRESSES, eq("id", &address("sales")));
    assert_eq!((text_of(&moved[0], "source"), text_of(&moved[0], "group_id")), (Some("manual"), None), "the moved row stays valid");
}

/// D6.2 and G226 (ruling 20): in Keep mode each `manual` address of lea's personal mailbox is closed: the row stays on
/// lea's mailbox as `manual`. The other addresses do not change.
#[tokio::test]
async fn keep_closes_manual_addresses() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let answer = fx.delete_lea(None, false).await.expect("the delete");
    assert_eq!(answer.packages, keep_counts());
    let expected = BTreeMap::from([
        (address("hal"), fx.hal_box.clone()),
        (address("team"), shared("other")),
        (address("lea"), fx.lea_box.clone()),
        (address("sales"), fx.lea_box.clone()),
        (address("old"), fx.lea_box.clone()),
    ]);
    assert_eq!(fx.address_mailboxes(), expected);
    for local in ["sales", "old"] {
        assert_eq!(fx.closed_source(local), (true, "manual".to_string()), "{local}@");
    }
    for open in ["hal", "team"] {
        assert!(!fx.closed_source(open).0, "{open}@ stays open");
    }
}

/// G226-9 (ruling 25 of the mail-gaps plan): in Transfer mode the `rule` address `lea@` moves to hal's personal mailbox
/// as a `manual` row and stays open. hal's own `rule` address, hal's default identity and each message that names
/// `lea@` do not change; new mail to `lea@` reaches hal.
#[tokio::test]
async fn transfer_moves_the_rule_address_to_the_heir() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    for n in 0..3 {
        copy_to(&fx, &test_id(&format!("to-lea-{n}")), "lea", 8).await;
    }
    let before = message_versions(&fx);
    assert_eq!(before.len(), 3, "the copies");
    assert!(before.values().all(|(to, _)| to.as_deref() == Some(address("lea").as_str())), "the twin: each copy names lea@");
    let hal_before = fx.rows(ADDRESSES, eq("id", &address("hal")));
    let answer = fx.delete_lea(Some(&fx.hal), false).await.expect("the delete");
    assert_eq!(answer.packages, transfer_counts());
    assert_eq!(fx.address_mailboxes().get(&address("lea")), Some(&fx.hal_box), "lea@ moves to hal");
    assert_eq!(fx.closed_source("lea"), (false, "manual".to_string()), "lea@ is an open manual row");
    assert_eq!(fx.rows(ADDRESSES, eq("id", &address("hal"))), hal_before, "hal@ does not change");
    assert_eq!(fx.closed_source("hal"), (false, "rule".to_string()));
    assert_eq!(text_of(&profile_of(&fx, &fx.hal), "default_identity"), Some(identity("hal-hal").as_str()), "the default identity stays");
    let hal_lea = Recipient::Mailbox { mailbox: fx.hal_box.clone(), address: address("lea") };
    assert_eq!(resolve(&fx.h.system(), &fx.settings, "lea@d.test"), Ok(hal_lea));
    assert_eq!(message_versions(&fx), before, "no message row changes");
}

/// D6.1 and D6.2: the `rule` address of lea's personal mailbox moves to hal in Transfer mode (ruling 25) and is closed
/// in Keep mode (G226, ruling 20), and in both modes the identities of lea go, and so does the identity of oth on the
/// address `old@`. hal's identity stays.
#[tokio::test]
async fn identities_go_and_the_rule_address_moves_or_closes() {
    for to in [true, false] {
        let fx = fixture(MailHarness::start(&[]).await).await;
        let all = BTreeSet::from([identity("lea-sales"), identity("lea-team"), identity("oth-old"), identity("hal-hal")]);
        assert_eq!(fx.identity_ids(), all, "the twin: each identity");
        let heir = fx.hal.clone();
        fx.delete_lea(to.then_some(heir.as_str()), false).await.expect("the delete");
        if to {
            assert_eq!(fx.address_mailboxes().get(&address("lea")), Some(&fx.hal_box), "to {to}: the rule address moves");
            assert_eq!(fx.closed_source("lea"), (false, "manual".to_string()), "to {to}");
        } else {
            assert_eq!(fx.address_mailboxes().get(&address("lea")), Some(&fx.lea_box), "to {to}: the rule address stays");
            assert_eq!(fx.closed_source("lea"), (true, "manual".to_string()), "to {to}: the rule address is closed");
        }
        assert_eq!(fx.identity_ids(), BTreeSet::from([identity("hal-hal")]), "to {to}");
    }
}

/// G226-9 (ruling 24 and 25): after a transfer the reconciler never makes `lea@` again. The moved row is `manual`, so the
/// run does not change it, and it holds the name: a new user with the email `lea@corp.test` gets another email name and
/// no `lea@` row. hal keeps the open `rule` row `hal@`.
#[tokio::test]
async fn the_moved_rule_address_is_never_made_again() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let inst = MailInstance::of_context(fx.h.cx()).expect("an instance");
    fx.delete_lea(Some(&fx.hal), false).await.expect("the delete");
    let new = fx.h.make_user_with("new", "member", Some("lea@corp.test"), None);
    reconcile(&inst, ReconcileReason::Start).await.expect("the run");
    reconcile(&inst, ReconcileReason::Hourly).await.expect("the second run");
    let lea_rows = fx.rows(ADDRESSES, eq("local_part", "lea"));
    assert_eq!(lea_rows.len(), 1, "one lea row: {lea_rows:?}");
    assert_eq!(
        (text_of(&lea_rows[0], "mailbox"), text_of(&lea_rows[0], "source"), lea_rows[0].get("closed")),
        (Some(fx.hal_box.as_str()), Some("manual"), Some(&Value::Bool(false))),
        "the moved row does not change"
    );
    let name = profile_of(&fx, &new);
    assert_eq!(text_of(&name, "email_name"), Some("lea2"), "the new user gets another name");
    let hal_rows = fx.rows(ADDRESSES, eq("mailbox", &fx.hal_box));
    let hal_rule: Vec<_> = hal_rows.iter().filter(|found| text_of(found, "source") == Some("rule")).collect();
    assert_eq!(hal_rule.len(), 1, "hal keeps one rule row: {hal_rows:?}");
    assert_eq!((text_of(hal_rule[0], "local_part"), hal_rule[0].get("closed")), (Some("hal"), Some(&Value::Bool(false))));
}

/// D6.2: after a transfer, inbound mail to a moved address (also the rule address of lea, ruling 25) goes to hal's
/// mailbox; after a Keep delete each closed address is unknown.
#[tokio::test]
async fn inbound_mail_then_goes_to_the_heir_or_is_refused() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let lea_sales = Recipient::Mailbox { mailbox: fx.lea_box.clone(), address: address("sales") };
    assert_eq!(resolve(&fx.h.system(), &fx.settings, "sales@d.test"), Ok(lea_sales), "the twin");
    fx.delete_lea(Some(&fx.hal), false).await.expect("the delete");
    for local in ["sales", "lea"] {
        let to_hal = Recipient::Mailbox { mailbox: fx.hal_box.clone(), address: address(local) };
        assert_eq!(resolve(&fx.h.system(), &fx.settings, &format!("{local}@d.test")), Ok(to_hal), "{local}@");
    }

    let fx = fixture(MailHarness::start(&[]).await).await;
    fx.delete_lea(None, false).await.expect("the delete");
    for closed in ["sales@d.test", "old@d.test", "lea@d.test"] {
        assert_eq!(resolve(&fx.h.system(), &fx.settings, closed), Err(RouteError::Unknown), "{closed}");
    }
}

/// D6.3: hal becomes an owner of each shared mailbox whose only live owner was lea: a new direct `owner` row (`sole`,
/// `crew`, where the group row of hal's group stays `member`; `dead`, whose other owner is deleted; `guested`, whose
/// other owner is a guest), or hal's direct `member` row becomes `owner` (`member`). A mailbox with a group owner
/// (`grouped`) or another live owner (`other`) does not change. In Keep mode nothing changes.
#[tokio::test]
async fn a_sole_owned_shared_mailbox_gets_the_heir_as_owner() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let before: BTreeMap<&str, BTreeSet<(String, String)>> = SHARED.iter().map(|name| (*name, fx.members_of(&shared(name)))).collect();
    fx.delete_lea(Some(&fx.hal), false).await.expect("the delete");
    let (lea, hal) = (format!("u:{}", fx.lea), format!("u:{}", fx.hal));
    let pair = |who: &str, role: &str| (who.to_string(), role.to_string());
    let with_hal = |name: &str| {
        let mut rows = before[name].clone();
        rows.insert(pair(&hal, "owner"));
        rows
    };
    assert_eq!(fx.members_of(&shared("sole")), with_hal("sole"));
    assert_eq!(fx.members_of(&shared("member")), BTreeSet::from([pair(&lea, "owner"), pair(&hal, "owner")]));
    let crew = BTreeSet::from([pair(&lea, "owner"), pair(&format!("g:{}", fx.crew), "member"), pair(&hal, "owner")]);
    assert_eq!(fx.members_of(&shared("crew")), crew, "the group row stays member");
    assert_eq!(fx.members_of(&shared("dead")), with_hal("dead"));
    assert_eq!(fx.members_of(&shared("guested")), with_hal("guested"));
    assert_eq!(fx.members_of(&shared("grouped")), before["grouped"], "a group owner counts");
    assert!(before["grouped"].contains(&pair(&format!("g:{}", fx.grp), "owner")));
    assert_eq!(fx.members_of(&shared("other")), before["other"], "another live owner");
    assert!(fx.members_of(&fx.lea_box).iter().all(|(who, _)| *who == lea), "nobody gets lea's personal mailbox");

    let fx = fixture(MailHarness::start(&[]).await).await;
    let before: Vec<_> = SHARED.iter().map(|name| fx.members_of(&shared(name))).collect();
    fx.delete_lea(None, false).await.expect("the delete");
    let after: Vec<_> = SHARED.iter().map(|name| fx.members_of(&shared(name))).collect();
    assert_eq!(after, before, "Keep: no member row changes");
}

/// D6: a guest as the new owner is refused (`mail_target_guest`), although the guest has a personal mailbox; lea
/// stays live and no mail row changes.
#[tokio::test]
async fn a_guest_target_is_refused() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let before = fx.snapshot();
    let refused = fx.delete_lea(Some(&fx.gus), false).await.expect_err("refused");
    assert_eq!(refused.code, "offboard_refused");
    let detail = refused.detail.as_deref().expect("a detail");
    assert_eq!((detail["package"].as_str(), detail["reason"].as_str()), (Some("mailproto"), Some(TARGET_GUEST)), "{detail}");
    assert!(!fx.is_deleted(&fx.lea));
    assert_eq!(fx.snapshot(), before);
    fx.delete_lea(Some(&fx.hal), false).await.expect("the twin: a member as the new owner");
}

/// D6: a new owner with no personal mailbox is refused (`mail_target_no_mailbox`); nothing changes.
#[tokio::test]
async fn a_target_with_no_personal_mailbox_is_refused() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let before = fx.snapshot();
    let refused = fx.delete_lea(Some(&fx.nob), false).await.expect_err("refused");
    assert_eq!(refused.code, "offboard_refused");
    let detail = refused.detail.as_deref().expect("a detail");
    assert_eq!((detail["package"].as_str(), detail["reason"].as_str()), (Some("mailproto"), Some(TARGET_NO_MAILBOX)), "{detail}");
    assert!(!fx.is_deleted(&fx.lea));
    assert_eq!(fx.snapshot(), before);
}

/// D6 (ruling of the controller): a guest as the new owner is not refused when the step gives the guest nothing: rob has
/// no `manual` address and no sole-owned shared mailbox. The rule address is closed (ruling 25), and the guest gets no
/// row.
#[tokio::test]
async fn a_guest_target_with_nothing_to_receive_is_not_refused() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let rob = fx.rob();
    let guest_rows = |fx: &Fx| (fx.rows(MEMBERS, eq("user", &fx.gus)).len(), fx.rows(ADDRESSES, eq("mailbox", &test_id("box-gus"))).len());
    let before = guest_rows(&fx);
    let answer = fx.delete(&rob, Some(&fx.gus), false).await.expect("not refused");
    assert_eq!(answer.packages, counts(&[("addressesClosed", 1)]));
    assert!(fx.is_deleted(&rob));
    assert_eq!(guest_rows(&fx), before, "the guest gets no row");
}

/// D6 (ruling of the controller): a new owner with no personal mailbox is not refused when no `manual` address must
/// move. The new owner still becomes the owner of rob's sole-owned shared mailbox: that needs no personal mailbox.
#[tokio::test]
async fn a_target_with_no_mailbox_and_no_manual_address_is_not_refused() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let rob = fx.rob();
    let robs = shared("robs");
    fx.insert(MAILBOXES, &[("id", text(&robs)), ("kind", text("shared")), ("name", text("robs"))]);
    fx.member_row("rob-robs", &robs, ("user", &rob), "owner");
    let answer = fx.delete(&rob, Some(&fx.nob), false).await.expect("not refused");
    assert_eq!(answer.packages, counts(&[("addressesClosed", 1), ("mailboxesHandedOver", 1)]));
    let pair = |who: &str| (format!("u:{who}"), "owner".to_string());
    assert_eq!(fx.members_of(&robs), BTreeSet::from([pair(&rob), pair(&fx.nob)]));
}

/// G226-9 (ruling 25, controller override): a guest as the new owner is not refused for a `rule` address alone, and the
/// guest gets no address: `rob@` is closed on rob's mailbox as a `manual` row. The message that names it does not change.
#[tokio::test]
async fn a_guest_target_closes_the_rule_address() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let rob = fx.rob();
    copy_into(&fx, "rob", &test_id("box-rob"), &test_id("to-rob"), "rob", 8).await;
    let before = message_versions(&fx);
    let answer = fx.delete(&rob, Some(&fx.gus), false).await.expect("not refused");
    assert_eq!(answer.packages, counts(&[("addressesClosed", 1)]));
    assert_eq!(fx.address_mailboxes().get(&address("rob")), Some(&test_id("box-rob")), "rob@ keeps its mailbox");
    assert_eq!(fx.closed_source("rob"), (true, "manual".to_string()), "rob@ is closed");
    assert!(fx.rows(ADDRESSES, eq("mailbox", &test_id("box-gus"))).is_empty(), "the guest gets no address");
    assert_eq!(message_versions(&fx), before, "no message row changes");
}

/// Ruling 25: a `rule` row that is closed already moves to the new owner as a `manual` row and stays closed.
#[tokio::test]
async fn a_closed_rule_address_moves_and_stays_closed() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let rob = fx.rob();
    fx.h.system().update(ADDRESSES, &address("rob"), row(&[("closed", Value::Bool(true))]), None).expect("the close");
    assert_eq!(fx.closed_source("rob"), (true, "rule".to_string()), "the twin: a closed rule row");
    let answer = fx.delete(&rob, Some(&fx.hal), false).await.expect("the delete");
    assert_eq!(answer.packages, counts(&[("addressesMoved", 1)]));
    assert_eq!(fx.address_mailboxes().get(&address("rob")), Some(&fx.hal_box), "rob@ moves to hal");
    assert_eq!(fx.closed_source("rob"), (true, "manual".to_string()), "rob@ stays closed");
}

/// G226-9 (ruling 25, controller override): a new owner with no personal mailbox is not refused for a `rule` address
/// alone: `rob@` is closed on rob's mailbox.
#[tokio::test]
async fn a_target_with_no_mailbox_closes_the_rule_address() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let rob = fx.rob();
    let answer = fx.delete(&rob, Some(&fx.nob), false).await.expect("not refused");
    assert_eq!(answer.packages, counts(&[("addressesClosed", 1)]));
    assert_eq!(fx.address_mailboxes().get(&address("rob")), Some(&test_id("box-rob")), "rob@ keeps its mailbox");
    assert_eq!(fx.closed_source("rob"), (true, "manual".to_string()), "rob@ is closed");
}

/// The hold of the instance (fix round 1): after the stop of the package the `Mail` holds its instance only weakly, so
/// the instance and its context (which holds the auth service) can go when the package does not start again. While
/// the routes of the router still hold the instance, a new start gets the same instance. The twin: while the package
/// runs, the `Mail` holds it.
///
/// The test does not wait for the instance to go: a reconcile run that the stop does not wait for (the run reads the
/// stop before each step) can hold it for a short time after the stop.
#[tokio::test]
async fn a_stopped_package_holds_its_instance_weakly() {
    let h = MailHarness::with_convert(&[]).await;
    let mail = Mail::default();
    let _router = mail.router(h.cx());
    let handle = mail.start(Arc::clone(h.cx())).await.expect("the start");
    assert!(mail.holds_instance(), "the twin: the running package holds its instance");
    let instance = mail.made_instance().expect("the instance");
    handle.stop().await;
    assert!(!mail.holds_instance(), "the stopped package holds its instance weakly");
    let handle = mail.start(Arc::clone(h.cx())).await.expect("the second start");
    assert!(Arc::ptr_eq(&instance, &mail.made_instance().expect("the instance")), "a new start gets the same instance");
    assert!(mail.holds_instance());
    handle.stop().await;
}

/// Stores an inbound copy with the id `id` in lea's personal mailbox, delivered to the address `local`@d.test, with a
/// text body of `body_bytes` bytes (lines of at most 64 bytes). The first copy makes the inbox folder of lea. Each copy
/// is its own write.
async fn copy_to(fx: &Fx, id: &str, local: &str, body_bytes: usize) {
    copy_into(fx, "lea", &fx.lea_box, id, local, body_bytes).await;
}

/// [`copy_to`] into `mailbox`, whose inbox folder has the id `test_id("<name>-inbox")`.
async fn copy_into(fx: &Fx, name: &str, mailbox: &str, id: &str, local: &str, body_bytes: usize) {
    let inbox = test_id(&format!("{name}-inbox"));
    if fx.rows("mailproto/folders", eq("id", &inbox)).is_empty() {
        fx.insert(
            "mailproto/folders",
            &[("id", text(&inbox)), ("mailbox", text(mailbox)), ("name", text("INBOX")), ("special", text("inbox"))],
        );
    }
    let mut body = String::with_capacity(body_bytes);
    while body.len() + 64 <= body_bytes {
        body.push_str(&"x".repeat(62));
        body.push_str("\r\n");
    }
    body.push_str(&"x".repeat(body_bytes - body.len()));
    let raw = format!("Message-ID: <{id}@x>\r\nFrom: Kim <kim@x.test>\r\nTo: {local}@d.test\r\nSubject: hello\r\n\r\n{body}").into_bytes();
    let files = fx.h.cx().files().expect("the files service");
    let blob = put_raw(&files, None, RawSource::Bytes(Bytes::from(raw.clone())), 26_214_400).await.expect("the blob");
    let meta = CopyMeta {
        id: id.to_string(),
        direction: Direction::In,
        verdict: Verdict::Accept,
        score: 0.0,
        reasons: Vec::new(),
        auth: None,
        envelope_from: None,
        sent_by: None,
        received_at: T0,
        quota: QuotaMode::Grace,
    };
    let target = CopyTarget {
        mailbox: mailbox.to_string(),
        delivered_to: Some(address(local)),
        state: StateTarget { folder: SpecialFolder::Inbox, seen: false, flagged: false },
    };
    let (system, ids) = (fx.h.system(), ClockIds::new(fx.h.cx().clock()));
    let store = Store { data: &system, files: &files, settings: &fx.settings, ids: &ids };
    let limits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };
    let outcome = store_copy(store, &blob, &parse_message(&raw, &limits), &target, &meta, &[]).expect("the copy");
    assert!(matches!(&outcome, CopyOutcome::Stored { message: stored, .. } if stored == id), "{outcome:?}");
}

/// Each message of the database: id → (`delivered_to`, `_version`).
fn message_versions(fx: &Fx) -> BTreeMap<String, (Option<String>, Option<Value>)> {
    fx.rows(MESSAGES, every_row())
        .iter()
        .map(|found| {
            let id = text_of(found, "id").expect("an id").to_string();
            (id, (text_of(found, "delivered_to").map(str::to_string), found.get("_version").cloned()))
        })
        .collect()
}

/// G226 (TinyCld's case; rulings 20 and 24 of the mail-gaps plan): a Keep delete of a user whose address got much mail
/// closes the addresses and changes no message row. The harness caps the captured changes of one write at 256 KiB. A
/// delete of the address set `delivered_to` to null in each message, and that rewrite counts at least the old and the
/// new `body_text` of each row (2 × 2,048 bytes), so 100 messages are over the cap (as TinyCld's 23,000 rows are over
/// 256 MiB). The assertion is that no message row changes, which holds at each count.
#[tokio::test]
async fn keep_closes_a_busy_address_and_writes_no_message() {
    const MESSAGES_COUNT: usize = 100;
    let fx = fixture(MailHarness::with_change_cap(&[], 262_144).await).await;
    for n in 0..MESSAGES_COUNT {
        copy_to(&fx, &test_id(&format!("busy-{n}")), "lea", 2_048).await;
    }
    let before = message_versions(&fx);
    assert_eq!(before.len(), MESSAGES_COUNT, "the copies");
    let answer = fx.delete_lea(None, false).await.expect("the delete");
    assert_eq!(answer.packages, keep_counts());
    assert_eq!(message_versions(&fx), before, "no message row changes");
    for local in ["lea", "sales", "old"] {
        let found = fx.rows(ADDRESSES, eq("id", &address(local)));
        assert_eq!(found.len(), 1, "{local}@ stays");
        assert_eq!(found[0].get("closed"), Some(&Value::Bool(true)), "{local}@ is closed");
        assert_eq!(text_of(&found[0], "source"), Some("manual"), "{local}@");
        assert_eq!(text_of(&found[0], "mailbox"), Some(fx.lea_box.as_str()), "{local}@ keeps its mailbox");
    }
}

/// D6.2: the old mail of lea's personal mailbox stays, and hal reads none of it after the transfer. The twin: lea read
/// it before.
#[tokio::test]
async fn the_heir_gets_no_access_to_the_old_mail() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let message = test_id("m-lea");
    copy_to(&fx, &message, "sales", 8).await;
    assert!(fx.h.as_user(&fx.lea).get(MESSAGES, &message).expect("the read").is_some(), "the twin: lea reads it");

    fx.delete_lea(Some(&fx.hal), false).await.expect("the delete");
    assert!(fx.h.system().get(MESSAGES, &message).expect("the read").is_some(), "the old mail stays");
    let hal = fx.h.as_user(&fx.hal);
    assert!(hal.get(MESSAGES, &message).expect("the read").is_none(), "hal reads no old message");
    assert!(hal.find(MESSAGES, Some(&eq("mailbox", &fx.lea_box)), &[], None).expect("the read").is_empty());
    assert!(hal.find(STATES, Some(&eq("mailbox", &fx.lea_box)), &[], None).expect("the read").is_empty());
}

/// C5: a dry run gives the counts of the real delete and changes no mail row (nor the user); the real delete then gives
/// the same counts.
#[tokio::test]
async fn a_dry_run_changes_no_mail_row() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let before = fx.snapshot();
    let dry = fx.delete_lea(Some(&fx.hal), true).await.expect("the dry run");
    assert!(dry.dry_run);
    assert_eq!(dry.packages, transfer_counts());
    assert_eq!(fx.snapshot(), before);
    assert!(!fx.is_deleted(&fx.lea));
    let real = fx.delete_lea(Some(&fx.hal), false).await.expect("the delete");
    assert_eq!(real.packages, dry.packages);
    assert_ne!(fx.snapshot(), before, "the twin: the real delete changes rows");
}

/// C6: a self-delete is Keep mode: the manual address of the leaver's personal mailbox is closed (G226) and nobody gets
/// it.
#[tokio::test]
async fn a_self_delete_closes_the_addresses() {
    let fx = fixture(MailHarness::start(&[]).await).await;
    let (sam, caller) = fx.h.signed_caller("member").await;
    let sam_box = test_id("box-sam");
    fx.personal("sam", &sam);
    fx.address_row("sam", &sam_box, "manual");
    fx.member_row("sam-sole", &shared("sole"), ("user", &sam), "owner");
    fx.member_row("hal-sole", &shared("sole"), ("user", &fx.hal), "member");
    let before = fx.members_of(&shared("sole"));
    let request = DeleteRequest::default();
    let answer = tokio::time::timeout(HANG_GUARD, fx.h.delete_own_account(caller, request))
        .await
        .expect("the delete does not hang")
        .expect("the self-delete");
    assert_eq!(answer.packages, counts(&[("addressesClosed", 1)]));
    assert_eq!(fx.address_mailboxes().get(&address("sam")), Some(&sam_box), "sam@ stays on sam's mailbox");
    assert_eq!(fx.closed_source("sam"), (true, "manual".to_string()));
    assert_eq!(fx.members_of(&shared("sole")), before, "no member row changes");
}
