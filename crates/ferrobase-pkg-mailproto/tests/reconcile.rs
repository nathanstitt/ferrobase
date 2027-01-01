//! Profiles, coverage and the reconciler (plan mail-2, Task 9; spec 11.3, 20.4; rulings 10, 11, 28 and 29; security T9).
//!
//! Each test starts a `MailHarness` with the fixture of this file, written with `system()`:
//! - the users `ann` (admin, a manager; `ann.lee@corp.test`), `bob` (`bob@corp.test`), `bob2` (`Bob@x.test`, whose local
//!   part is bob's) and `eve` (a guest);
//! - the core group `team` with bob;
//! - the domains `a.test` (coverage `everyone`), `b.test` (`groups`, with `team`) and `c.test` (`manual`).
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD`, on a failure path only. Each
//! "refused" case has a twin that passes.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::{Authority, CollectionName, Expr, Op, Row, Scalar, Value, test_id};
use ferrobase_packages::package_data::PackageData;
use ferrobase_pkg_mailproto::MailInstance;
use ferrobase_pkg_mailproto::MailSettings;
use ferrobase_pkg_mailproto::follower::FollowTask;
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::model::{Direction, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::reconcile::{MAX_NAME_SUFFIX, NoFreeName, ReconcileCount, ReconcileReason, email_name, reconcile};
use ferrobase_pkg_mailproto::route::{Recipient, RouteError, resolve};
use ferrobase_pkg_mailproto::store::blob::{RawSource, put_raw};
use ferrobase_pkg_mailproto::store::deliver::{CopyMeta, CopyOutcome, CopyTarget, QuotaMode, StateTarget, Store, store_copy};
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, parse_message};
use ferrobase_pkg_mailproto::test_support::MailHarness;

const HANG_GUARD: Duration = Duration::from_secs(60);

const DOMAINS: &str = "mailproto/domains";
const DOMAIN_GROUPS: &str = "mailproto/domain_groups";
const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const ADDRESSES: &str = "mailproto/addresses";
const PROFILES: &str = "mailproto/profiles";
const FOLDERS: &str = "mailproto/folders";
const THREADS: &str = "mailproto/threads";
const MESSAGES: &str = "mailproto/messages";
const STATES: &str = "mailproto/states";

const T0: i64 = 1_800_000_000_000;
const LIMIT: u64 = 26_214_400;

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

fn text_of<'a>(row: &'a Row, name: &str) -> &'a str {
    match row.get(name) {
        Some(Value::Text(value)) => value,
        other => panic!("{name} is a text: {other:?}"),
    }
}

fn int_of(row: &Row, name: &str) -> i64 {
    match row.get(name) {
        Some(Value::Int(value)) => *value,
        other => panic!("{name} is an integer: {other:?}"),
    }
}

/// The ids of the fixture.
struct Fx {
    h: MailHarness,
    inst: Arc<MailInstance>,
    settings: MailSettings,
    ann: String,
    bob: String,
    bob2: String,
    eve: String,
    a: String,
    b: String,
    c: String,
    team: String,
    /// The `group_members` row of bob in `team`.
    team_bob: String,
}

impl Fx {
    fn system(&self) -> PackageData {
        self.h.system()
    }

    fn insert(&self, collection: &str, fields: &[(&str, Value)]) {
        self.system().insert(collection, row(fields)).unwrap_or_else(|error| panic!("the fixture row of {collection}: {error}"));
    }

    fn core_write(&self, op: Op) {
        self.h.database().write_as(&Authority::Full, vec![op]).expect("the core write");
    }

    fn rows(&self, collection: &str, filter: Expr) -> Vec<Row> {
        self.system().find(collection, Some(&filter), &[], None).expect("the rows")
    }

    async fn run(&self, reason: ReconcileReason) -> ReconcileCount {
        reconcile(&self.inst, reason).await.expect("the run")
    }

    /// The email name of each profile, by user.
    fn email_names(&self) -> BTreeMap<String, String> {
        self.rows(PROFILES, every_row())
            .iter()
            .map(|row| (text_of(row, "user").to_string(), text_of(row, "email_name").to_string()))
            .collect()
    }

    /// The personal mailbox of `user`.
    fn personal(&self, user: &str) -> String {
        let rows = self.rows(MAILBOXES, Expr::And(vec![eq("kind", "personal"), eq("owner", user)]));
        assert_eq!(rows.len(), 1, "one personal mailbox of {user}: {rows:?}");
        text_of(&rows[0], "id").to_string()
    }

    /// Each address as (local part, domain id, mailbox id, source).
    fn addresses(&self) -> BTreeSet<(String, String, String, String)> {
        self.rows(ADDRESSES, every_row())
            .iter()
            .map(|row| {
                let mailbox = text_of(row, "mailbox").to_string();
                (text_of(row, "local_part").to_string(), text_of(row, "domain").to_string(), mailbox, text_of(row, "source").to_string())
            })
            .collect()
    }

    /// The open `rule` addresses as (local part, domain id, mailbox id).
    fn rule_addresses(&self) -> BTreeSet<(String, String, String)> {
        self.rows(ADDRESSES, eq("source", "rule"))
            .iter()
            .filter(|row| row.get("closed") != Some(&Value::Bool(true)))
            .map(|row| (text_of(row, "local_part").to_string(), text_of(row, "domain").to_string(), text_of(row, "mailbox").to_string()))
            .collect()
    }

    /// The closed addresses (G226) as (local part, domain id, mailbox id).
    fn closed_addresses(&self) -> BTreeSet<(String, String, String)> {
        self.rows(ADDRESSES, every_row())
            .iter()
            .filter(|row| row.get("closed") == Some(&Value::Bool(true)))
            .map(|row| (text_of(row, "local_part").to_string(), text_of(row, "domain").to_string(), text_of(row, "mailbox").to_string()))
            .collect()
    }

    /// The address row (local part `local`, domain `domain`).
    fn address_row(&self, local: &str, domain: &str) -> Row {
        let rows = self.rows(ADDRESSES, Expr::And(vec![eq("local_part", local), eq("domain", domain)]));
        assert_eq!(rows.len(), 1, "one row of {local}: {rows:?}");
        rows.into_iter().next().unwrap_or_default()
    }

    /// The special of each special folder of `mailbox`.
    fn specials(&self, mailbox: &str) -> BTreeSet<String> {
        let filter = Expr::And(vec![eq("mailbox", mailbox), Expr::Not(Box::new(Expr::IsNull(Box::new(Expr::Field("special".into())))))]);
        self.rows(FOLDERS, filter).iter().map(|row| text_of(row, "special").to_string()).collect()
    }

    fn remove_bob_from_team(&self) {
        let collection = CollectionName::parse("group_members").expect("a core collection");
        self.core_write(Op::Delete { collection, id: self.team_bob.clone().into() });
    }
}

async fn fixture() -> Fx {
    let h = MailHarness::start(&[]).await;
    h.clock().set(T0);
    let inst = MailInstance::of_context(h.cx()).expect("an instance");
    let settings = MailSettings::from_context(h.cx()).expect("the settings");
    let fx = Fx {
        ann: h.make_user_with("ann", "admin", Some("ann.lee@corp.test"), None),
        bob: h.make_user_with("bob", "member", Some("bob@corp.test"), None),
        bob2: h.make_user_with("bob2", "member", Some("Bob@x.test"), None),
        eve: h.make_user_with("eve", "guest", Some("eve@corp.test"), None),
        h,
        inst,
        settings,
        a: test_id("dom-a"),
        b: test_id("dom-b"),
        c: test_id("dom-c"),
        team: test_id("team"),
        team_bob: test_id("team-bob"),
    };
    for (id, name, coverage) in [(&fx.a, "a.test", "everyone"), (&fx.b, "b.test", "groups"), (&fx.c, "c.test", "manual")] {
        fx.insert(DOMAINS, &[("id", text(id)), ("name", text(name)), ("status", text("active")), ("coverage", text(coverage))]);
    }
    let groups = CollectionName::parse("user_groups").expect("a core collection");
    fx.core_write(Op::Insert { collection: groups, row: row(&[("id", text(&fx.team)), ("name", text("team"))]) });
    let members = CollectionName::parse("group_members").expect("a core collection");
    let member = row(&[("id", text(&fx.team_bob)), ("group_id", text(&fx.team)), ("user", text(&fx.bob))]);
    fx.core_write(Op::Insert { collection: members, row: member });
    fx.insert(DOMAIN_GROUPS, &[("id", text(&test_id("b-team"))), ("domain", text(&fx.b)), ("group_id", text(&fx.team))]);
    fx
}

/// C1: after `reconcile(Start)` ann, bob and bob2 have profiles (`ann.lee`, `bob`, `bob2`: bob2's local part is bob's,
/// so it gets the next suffix), personal mailboxes with an `owner` member row and the six special folders; the guest eve
/// has none. A second run makes nothing.
#[tokio::test]
async fn profiles_and_mailboxes() {
    let fx = fixture().await;
    let count = fx.run(ReconcileReason::Start).await;
    assert_eq!((count.profiles, count.mailboxes), (3, 3), "{count:?}");
    let expected: BTreeMap<String, String> = [(&fx.ann, "ann.lee"), (&fx.bob, "bob"), (&fx.bob2, "bob2")]
        .into_iter()
        .map(|(user, name)| (user.clone(), name.to_string()))
        .collect();
    assert_eq!(fx.email_names(), expected);
    for user in [&fx.ann, &fx.bob, &fx.bob2] {
        let mailbox = fx.personal(user);
        let profile = fx.rows(PROFILES, eq("user", user));
        assert_eq!(text_of(&profile[0], "inbox"), mailbox, "the inbox of the profile is the personal mailbox");
        let owners = fx.rows(MEMBERS, Expr::And(vec![eq("mailbox", &mailbox), eq("user", user), eq("role", "owner")]));
        assert_eq!(owners.len(), 1, "the owner row of {user}");
        assert_eq!(fx.specials(&mailbox), all_specials(), "the six special folders of {user}");
    }
    assert!(fx.rows(PROFILES, eq("user", &fx.eve)).is_empty(), "a guest gets no profile");
    assert!(fx.rows(MAILBOXES, eq("owner", &fx.eve)).is_empty(), "a guest gets no mailbox");

    let again = fx.run(ReconcileReason::Hourly).await;
    assert_eq!((again.profiles, again.mailboxes, again.added, again.removed, again.moved), (0, 0, 0, 0, 0), "{again:?}");
}

/// Each special of a folder row, one time.
fn all_specials() -> BTreeSet<String> {
    let all: BTreeSet<String> = SpecialFolder::ALL.iter().map(|special| special.as_str().to_string()).collect();
    assert!(!all.is_empty());
    all
}

/// FS2 (task S5): a new shared mailbox gets its six special folders at the next run, one row for each special, and a
/// second run makes no more. The twin: before the run, it has none.
#[tokio::test]
async fn a_new_shared_mailbox_gets_its_folders() {
    let fx = fixture().await;
    fx.run(ReconcileReason::Start).await;
    let support = test_id("box-support");
    fx.insert(MAILBOXES, &[("id", text(&support)), ("kind", text("shared")), ("name", text("support"))]);
    assert!(fx.rows(FOLDERS, eq("mailbox", &support)).is_empty(), "the twin: no folder before the run");
    fx.run(ReconcileReason::Changes).await;
    assert_eq!(fx.specials(&support), all_specials(), "the six special folders of support");
    fx.run(ReconcileReason::Hourly).await;
    assert_eq!(fx.rows(FOLDERS, eq("mailbox", &support)).len(), 6, "a second run makes no more folders");
}

/// C2: the coverage gives `ann.lee@a.test`, `bob@a.test`, `bob2@a.test` and `bob@b.test` (`rule`), nothing on `c.test`
/// and nothing for the guest. A stale `rule` row is closed (G226: the row stays); a `manual` row is never closed (the
/// twin of the close). Bob out of `team` loses `bob@b.test` at the next run: the row is closed.
#[tokio::test]
async fn coverage() {
    let fx = fixture().await;
    fx.run(ReconcileReason::Start).await;
    let (ann_box, bob_box, bob2_box) = (fx.personal(&fx.ann), fx.personal(&fx.bob), fx.personal(&fx.bob2));
    let expected: BTreeSet<(String, String, String)> =
        [("ann.lee", &fx.a, &ann_box), ("bob", &fx.a, &bob_box), ("bob2", &fx.a, &bob2_box), ("bob", &fx.b, &bob_box)]
            .into_iter()
            .map(|(local, domain, mailbox)| (local.to_string(), domain.clone(), mailbox.clone()))
            .collect();
    assert_eq!(fx.rule_addresses(), expected);

    // A manual row on the manual domain, a manual row on a covered domain, and a stale rule row on the manual domain.
    fx.insert(
        ADDRESSES,
        &[("id", text(&test_id("info-c"))), ("local_part", text("info")), ("domain", text(&fx.c)), ("mailbox", text(&ann_box))],
    );
    fx.insert(
        ADDRESSES,
        &[("id", text(&test_id("sales-a"))), ("local_part", text("sales")), ("domain", text(&fx.a)), ("mailbox", text(&bob_box))],
    );
    let stale = [
        ("id", text(&test_id("old-c"))),
        ("local_part", text("old")),
        ("domain", text(&fx.c)),
        ("mailbox", text(&ann_box)),
        ("source", text("rule")),
    ];
    fx.insert(ADDRESSES, &stale);
    fx.remove_bob_from_team();
    let count = fx.run(ReconcileReason::Changes).await;
    assert_eq!((count.added, count.removed, count.moved), (0, 2, 0), "{count:?}");
    let mut after = expected.clone();
    after.remove(&("bob".to_string(), fx.b.clone(), bob_box.clone()));
    assert_eq!(fx.rule_addresses(), after, "bob@b.test and the stale row are no longer open");
    let closed = BTreeSet::from([("bob".to_string(), fx.b.clone(), bob_box.clone()), ("old".to_string(), fx.c.clone(), ann_box.clone())]);
    assert_eq!(fx.closed_addresses(), closed, "bob@b.test and the stale row are closed, not deleted");
    let manual: BTreeSet<String> =
        fx.addresses().into_iter().filter(|(_, _, _, source)| source == "manual").map(|(local, _, _, _)| local).collect();
    assert_eq!(manual, BTreeSet::from(["info".to_string(), "sales".to_string()]), "a manual row is never removed");
}

/// C3: a manager sets bob's `email_name` to `robert`: `robert@a.test` and `robert@b.test` are `rule` rows of bob's
/// mailbox, and `bob@a.test` and `bob@b.test` stay as `manual` rows of the same mailbox; mail to both names reaches bob.
#[tokio::test]
async fn an_email_name_change_keeps_the_old_address() {
    let fx = fixture().await;
    fx.run(ReconcileReason::Start).await;
    let bob_box = fx.personal(&fx.bob);
    let profile = fx.rows(PROFILES, eq("user", &fx.bob)).remove(0);
    fx.h.as_user(&fx.ann)
        .update(PROFILES, text_of(&profile, "id"), row(&[("email_name", text("robert"))]), Some(int_of(&profile, "_version")))
        .expect("a manager sets the email name");
    let count = fx.run(ReconcileReason::Changes).await;
    assert_eq!((count.added, count.moved, count.removed), (2, 2, 0), "{count:?}");
    let addresses = fx.addresses();
    for domain in [&fx.a, &fx.b] {
        assert!(addresses.contains(&("robert".to_string(), domain.clone(), bob_box.clone(), "rule".to_string())), "{addresses:?}");
        assert!(addresses.contains(&("bob".to_string(), domain.clone(), bob_box.clone(), "manual".to_string())), "{addresses:?}");
    }
    for address in ["robert@a.test", "bob@a.test", "Robert@B.test", "bob@b.test"] {
        match resolve(&fx.system(), &fx.settings, address) {
            Ok(Recipient::Mailbox { mailbox, .. }) => assert_eq!(mailbox, bob_box, "{address}"),
            other => panic!("{address}: {other:?}"),
        }
    }
    let again = fx.run(ReconcileReason::Hourly).await;
    assert_eq!((again.added, again.moved, again.removed), (0, 0, 0), "a second run changes nothing: {again:?}");
}

/// C3b: a generated name that another row already holds (here a manual address of a shared mailbox) gets the next free
/// suffix; the twin is a name that no row holds.
#[tokio::test]
async fn a_taken_name_gets_the_next_suffix() {
    let fx = fixture().await;
    let help = test_id("box-help");
    fx.insert(MAILBOXES, &[("id", text(&help)), ("kind", text("shared")), ("name", text("help"))]);
    fx.insert(
        ADDRESSES,
        &[("id", text(&test_id("carl-a"))), ("local_part", text("carl")), ("domain", text(&fx.a)), ("mailbox", text(&help))],
    );
    let carl = fx.h.make_user_with("carl", "member", Some("carl@corp.test"), None);
    let dora = fx.h.make_user_with("dora", "member", None, Some("Dora_P"));
    let post = fx.h.make_user_with("post", "member", Some("postmaster@corp.test"), None);
    fx.run(ReconcileReason::Start).await;
    let names = fx.email_names();
    assert_eq!(names.get(&carl).map(String::as_str), Some("carl2"), "carl is taken by an address");
    assert_eq!(names.get(&dora).map(String::as_str), Some("dora_p"), "the twin: a free name, from the username");
    assert_eq!(names.get(&post).map(String::as_str), Some("postmaster2"), "a role name is never an email name");
    let carl_a = fx.rows(ADDRESSES, Expr::And(vec![eq("local_part", "carl"), eq("domain", &fx.a)]));
    assert_eq!(text_of(&carl_a[0], "mailbox"), help, "the manual row keeps its mailbox");
}

/// C3c (security T9, the bound of the suffix search): when each name up to the last suffix is taken, `email_name` gives
/// `NoFreeName`; the twin: the last suffix free gives it.
#[test]
fn the_suffix_search_has_an_end() {
    assert_eq!(email_name(Some("x@corp.test"), None, &|_| true), Err(NoFreeName));
    let last = format!("x{MAX_NAME_SUFFIX}");
    assert_eq!(email_name(Some("x@corp.test"), None, &|name| name != last), Ok(last.clone()));
    assert_eq!(email_name(Some("A.B+c@x.test"), None, &|_| false), Ok("a.bc".to_string()));
    assert_eq!(email_name(Some("ñ@x.test"), Some("zed"), &|_| false), Ok("zed".to_string()), "an all non-ASCII local part");
    assert_eq!(email_name(None, None, &|_| false), Ok("user".to_string()));
}

/// C4: `used_bytes` and `message_count` set wrong with `system()` are computed again by `reconcile(Route)` as the sum
/// of the sizes and the count of the messages; another reason does not change them (the twin).
#[tokio::test]
async fn counters_are_repaired() {
    let fx = fixture().await;
    fx.run(ReconcileReason::Start).await;
    let bob_box = fx.personal(&fx.bob);
    let thread = test_id("t-bob");
    fx.insert(THREADS, &[("id", text(&thread)), ("mailbox", text(&bob_box))]);
    let files = fx.h.cx().files().expect("the files service");
    let blob = put_raw(&files, None, RawSource::Bytes(Bytes::from_static(b"Subject: x\r\n\r\nbody\r\n")), LIMIT).await.expect("the blob");
    for (number, size) in [(1, 100), (2, 50)] {
        let copy = if number == 1 { blob.clone() } else { files.duplicate(&blob).expect("a copy of the blob") };
        let fields = [
            ("id", text(&test_id(&format!("m{number}")))),
            ("mailbox", text(&bob_box)),
            ("thread", text(&thread)),
            ("raw", text(&copy.id)),
            ("direction", text("in")),
            ("received_at", Value::Int(T0)),
            ("size", Value::Int(size)),
        ];
        fx.insert(MESSAGES, &fields);
    }
    let mailbox = fx.system().get(MAILBOXES, &bob_box).expect("the read").expect("the mailbox");
    fx.system()
        .update(
            MAILBOXES,
            &bob_box,
            row(&[("used_bytes", Value::Int(7)), ("message_count", Value::Int(9))]),
            Some(int_of(&mailbox, "_version")),
        )
        .expect("a wrong counter");
    let count = fx.run(ReconcileReason::Changes).await;
    assert_eq!(count.counters, 0, "{count:?}");
    let mailbox = fx.system().get(MAILBOXES, &bob_box).expect("the read").expect("the mailbox");
    assert_eq!((int_of(&mailbox, "used_bytes"), int_of(&mailbox, "message_count")), (7, 9), "the twin: no repair");

    let count = fx.run(ReconcileReason::Route).await;
    assert_eq!(count.counters, 1, "{count:?}");
    let mailbox = fx.system().get(MAILBOXES, &bob_box).expect("the read").expect("the mailbox");
    assert_eq!((int_of(&mailbox, "used_bytes"), int_of(&mailbox, "message_count")), (150, 2));
}

/// C5 (ruling 10; core spec 6a): the delete of the only owner user of a shared mailbox keeps the owner row (the user row
/// stays in the state "deleted"), but a deleted owner is no owner: the run writes one `warn` line `mail_shared_no_owner`
/// with the id of the mailbox and no address. The twin: before the delete there is no such line.
#[tokio::test]
async fn a_shared_mailbox_with_no_owner_is_logged() {
    let fx = fixture().await;
    let dan = fx.h.make_user_with("dan", "member", Some("dan@corp.test"), None);
    let support = test_id("box-support");
    fx.insert(MAILBOXES, &[("id", text(&support)), ("kind", text("shared")), ("name", text("support"))]);
    fx.insert(
        MEMBERS,
        &[("id", text(&test_id("own-support"))), ("mailbox", text(&support)), ("user", text(&dan)), ("role", text("owner"))],
    );
    fx.insert(
        ADDRESSES,
        &[("id", text(&test_id("sup-a"))), ("local_part", text("support")), ("domain", text(&fx.a)), ("mailbox", text(&support))],
    );

    let (log, count) = ferrobase_testlog::capture_async(fx.run(ReconcileReason::Start)).await;
    assert_eq!(count.profiles, 4, "{count:?}");
    assert!(log.events.iter().all(|event| event.field("event") != Some("mail_shared_no_owner")), "the twin: an owner");

    fx.h.delete_user(&dan).await;
    assert_eq!(fx.rows(MEMBERS, eq("mailbox", &support)).len(), 1, "the owner row of the deleted user stays");
    let (log, _) = ferrobase_testlog::capture_async(fx.run(ReconcileReason::Hourly)).await;
    assert!(!log.events.is_empty(), "the capture holds the events of the run");
    let lines: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_shared_no_owner")).collect();
    assert_eq!(lines.len(), 1, "{:?}", log.events);
    assert_eq!(lines[0].level, tracing::Level::WARN);
    assert_eq!(lines[0].field("id"), Some(support.as_str()));
    for event in &log.events {
        let all = format!("{} {:?}", event.message, event.fields);
        assert!(!all.contains('@') && !all.contains("support@") && !all.contains("corp.test"), "no address in a line: {all}");
    }
}

/// The email name of the profile of `user`: `None` when it is null.
fn email_name_of(fx: &Fx, user: &str) -> Option<String> {
    let profiles = fx.rows(PROFILES, eq("user", user));
    assert_eq!(profiles.len(), 1, "one profile of {user}: {profiles:?}");
    match profiles[0].get("email_name") {
        Some(Value::Text(name)) => Some(name.clone()),
        Some(Value::Null) | None => None,
        other => panic!("email_name is a text or null: {other:?}"),
    }
}

/// C5c (core spec 6a, "a package that lists members reads `deleted`"): a deleted user is not a user of mail. After the
/// delete of bob, his addresses are closed (G226, ruling 24: the offboard step or the run closes them, none is deleted)
/// and one run clears the email name of his profile. The closed rows still hold the name `bob`, so a new user `rob` with
/// bob's old address, made before that run, gets a numbered email name, and `bob@a.test` takes no mail. The profile, the
/// personal mailbox and its owner row of bob stay (package rows that name the user stay), and no run makes them again. A
/// user deleted before the first run (`zed`) gets no profile and no mailbox, and no run logs `mail_profile_failed`. The
/// twin: before the delete, bob has his name and addresses.
#[tokio::test]
async fn a_deleted_user_gets_no_mail_and_keeps_the_name_taken() {
    let fx = fixture().await;
    let zed = fx.h.make_user_with("zed", "member", Some("zed@corp.test"), None);
    fx.h.delete_user(&zed).await;
    let (log, _) = ferrobase_testlog::capture_async(fx.run(ReconcileReason::Start)).await;
    assert!(log.events.iter().all(|event| event.field("event") != Some("mail_profile_failed")), "{:?}", log.events);
    assert!(fx.rows(PROFILES, eq("user", &zed)).is_empty(), "a deleted user gets no profile");
    assert!(fx.rows(MAILBOXES, eq("owner", &zed)).is_empty(), "a deleted user gets no mailbox");
    let bob_box = fx.personal(&fx.bob);
    let of_bob = |fx: &Fx| -> BTreeSet<(String, String)> {
        fx.rule_addresses().into_iter().filter(|(_, _, mailbox)| *mailbox == bob_box).map(|(local, domain, _)| (local, domain)).collect()
    };
    let twin = BTreeSet::from([("bob".to_string(), fx.a.clone()), ("bob".to_string(), fx.b.clone())]);
    assert_eq!(of_bob(&fx), twin, "the twin: bob is a user of mail");
    assert_eq!(email_name_of(&fx, &fx.bob).as_deref(), Some("bob"), "the twin");

    // The new user comes before the next run: the closed addresses of bob hold the name in that run too.
    fx.h.delete_user(&fx.bob).await;
    let rob = fx.h.make_user_with("rob", "member", Some("bob@corp.test"), None);
    let (log, count) = ferrobase_testlog::capture_async(fx.run(ReconcileReason::Hourly)).await;
    assert!(log.events.iter().all(|event| event.field("event") != Some("mail_profile_failed")), "{:?}", log.events);
    assert_eq!((count.profiles, count.mailboxes), (1, 1), "only rob gets a profile: {count:?}");
    assert_eq!(of_bob(&fx), BTreeSet::new(), "no open rule address of the deleted user");
    let closed: BTreeSet<(String, String)> =
        fx.closed_addresses().into_iter().filter(|(_, _, mailbox)| *mailbox == bob_box).map(|(local, domain, _)| (local, domain)).collect();
    assert_eq!(closed, twin, "the addresses of the deleted user are closed, not deleted");
    assert_eq!(email_name_of(&fx, &fx.bob), None, "the email name of the deleted user is cleared");
    assert_eq!(fx.personal(&fx.bob), bob_box, "the personal mailbox of the deleted user stays");
    let owners = fx.rows(MEMBERS, Expr::And(vec![eq("mailbox", &bob_box), eq("user", &fx.bob), eq("role", "owner")]));
    assert_eq!(owners.len(), 1, "the owner row stays");
    // `bob2` is the name of the user bob2 of the fixture.
    assert_eq!(email_name_of(&fx, &rob).as_deref(), Some("bob3"), "the closed rows hold the name: the new user gets bob3");
    let rob_box = fx.personal(&rob);
    assert_eq!(resolve(&fx.system(), &fx.settings, "bob@a.test"), Err(RouteError::Unknown), "bob@a.test takes no mail");
    match resolve(&fx.system(), &fx.settings, "bob3@a.test") {
        Ok(Recipient::Mailbox { mailbox, .. }) => assert_eq!(mailbox, rob_box, "bob3@a.test reaches rob"),
        other => panic!("bob3@a.test: {other:?}"),
    }
    let again = fx.run(ReconcileReason::Hourly).await;
    assert_eq!((again.profiles, again.mailboxes, again.added, again.removed, again.moved), (0, 0, 0, 0, 0), "{again:?}");
    assert_eq!(email_name_of(&fx, &fx.bob), None, "no run gives the deleted user a name again");
}

/// C5b (ruling 10, option b): a guest's owner row still counts for the last-owner guard of the rules, so a shared
/// mailbox can have only guest owners. The run then writes `mail_shared_no_owner` for it. Three shared mailboxes, each
/// with the guest eve as an owner: `only-guest` has no other owner row and gets the line; `with-bob` also has the owner
/// bob (not a guest) and `with-team` also has an owner row of the group `team`. Those two twins get no line. A group
/// row counts as an owner, also when the run does not read the users of the group.
#[tokio::test]
async fn a_shared_mailbox_with_only_guest_owners_is_logged() {
    let fx = fixture().await;
    let boxes = [test_id("only-guest"), test_id("with-bob"), test_id("with-team")];
    for (number, mailbox) in boxes.iter().enumerate() {
        fx.insert(MAILBOXES, &[("id", text(mailbox)), ("kind", text("shared")), ("name", text(&format!("shared{number}")))]);
        fx.insert(
            MEMBERS,
            &[
                ("id", text(&test_id(&format!("eve-{number}")))),
                ("mailbox", text(mailbox)),
                ("user", text(&fx.eve)),
                ("role", text("owner")),
            ],
        );
    }
    fx.insert(
        MEMBERS,
        &[("id", text(&test_id("bob-own"))), ("mailbox", text(&boxes[1])), ("user", text(&fx.bob)), ("role", text("owner"))],
    );
    fx.insert(
        MEMBERS,
        &[("id", text(&test_id("team-own"))), ("mailbox", text(&boxes[2])), ("group_id", text(&fx.team)), ("role", text("owner"))],
    );

    let (log, _) = ferrobase_testlog::capture_async(fx.run(ReconcileReason::Start)).await;
    assert!(!log.events.is_empty(), "the capture holds the events of the run");
    let warned: BTreeSet<&str> = log
        .events
        .iter()
        .filter(|event| event.field("event") == Some("mail_shared_no_owner"))
        .filter_map(|event| event.field("id"))
        .collect();
    assert_eq!(warned, BTreeSet::from([boxes[0].as_str()]), "{:?}", log.events);
}

/// C7 (security T9): one run at a time. The first run is held by the test hook; two more calls come during it. Each
/// call returns after one more run, and the runs are 2, not 3. The twin: a call after the runs gets a run of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_run_at_a_time() {
    let fx = fixture().await;
    let runs = Arc::new(AtomicUsize::new(0));
    let (started, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let hook_runs = Arc::clone(&runs);
    fx.inst.reconcile_gate().set_hook(Arc::new(move || {
        if hook_runs.fetch_add(1, Ordering::SeqCst) == 0 {
            let _ = started.send(());
            // A failure path only: the test sends the release.
            let held = release_rx.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(HANG_GUARD);
            assert!(held.is_ok(), "the release of the first run");
        }
        Ok(())
    }));
    let mut requests = fx.inst.reconcile_gate().requests();
    let first = ferrobase_spawn::spawn({
        let inst = Arc::clone(&fx.inst);
        async move { reconcile(&inst, ReconcileReason::Start).await }
    });
    tokio::time::timeout(HANG_GUARD, started_rx.recv()).await.expect("the first run starts").expect("the hook");
    let more: Vec<_> = (0..2)
        .map(|_| {
            let inst = Arc::clone(&fx.inst);
            ferrobase_spawn::spawn(async move { reconcile(&inst, ReconcileReason::Changes).await })
        })
        .collect();
    tokio::time::timeout(HANG_GUARD, requests.wait_for(|count| *count >= 3)).await.expect("the two calls are made").expect("the watch");
    release.send(()).expect("the release");
    let first = tokio::time::timeout(HANG_GUARD, first).await.expect("the first call ends").expect("no panic").expect("the run");
    assert_eq!(first.profiles, 3, "{first:?}");
    for call in more {
        let count = tokio::time::timeout(HANG_GUARD, call).await.expect("the call ends").expect("no panic").expect("the run");
        assert_eq!(count.profiles, 0, "a run after the first one: {count:?}");
    }
    assert_eq!(runs.load(Ordering::SeqCst), 2, "the two calls during the first run share one more run");

    fx.run(ReconcileReason::Hourly).await;
    assert_eq!(runs.load(Ordering::SeqCst), 3, "the twin: a call after the runs gets its own run");
}

/// The test hook of a run that holds the first run until the release, and counts the runs.
struct Held {
    runs: Arc<AtomicUsize>,
    started: tokio::sync::mpsc::UnboundedReceiver<()>,
    release: std::sync::mpsc::Sender<()>,
}

impl Held {
    fn set(inst: &MailInstance) -> Held {
        let runs = Arc::new(AtomicUsize::new(0));
        let (started_tx, started) = tokio::sync::mpsc::unbounded_channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let hook_runs = Arc::clone(&runs);
        inst.reconcile_gate().set_hook(Arc::new(move || {
            if hook_runs.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = started_tx.send(());
                // A failure path only: the test sends the release.
                let held = release_rx.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(HANG_GUARD);
                assert!(held.is_ok(), "the release of the first run");
            }
            Ok(())
        }));
        Held { runs, started, release }
    }

    async fn wait_started(&mut self) {
        tokio::time::timeout(HANG_GUARD, self.started.recv()).await.expect("the first run starts").expect("the hook");
    }
}

/// Waits until the gate of `inst` has `count` requests.
async fn wait_requests(inst: &MailInstance, count: u64) {
    let mut requests = inst.reconcile_gate().requests();
    tokio::time::timeout(HANG_GUARD, requests.wait_for(|made| *made >= count)).await.expect("the requests are made").expect("the watch");
}

/// Fix 1 (security T9): a `Route` request that waits behind a run, with a `Changes` request before it in the queue, still
/// gets the counter repair: the one more run repairs the counters because a `Route` request is in it. That run is the
/// run of the `Changes` caller, which covers both requests: it repairs although its own caller asked for no repair, and
/// the `Route` caller gets its answer. The twins: the first run (no `Route` request) repairs nothing, and so does C4.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_route_request_behind_a_run_repairs_the_counters() {
    let fx = fixture().await;
    let help = test_id("box-help");
    let fields = [
        ("id", text(&help)),
        ("kind", text("shared")),
        ("name", text("help")),
        ("used_bytes", Value::Int(7)),
        ("message_count", Value::Int(9)),
    ];
    fx.insert(MAILBOXES, &fields);
    let mut held = Held::set(&fx.inst);
    let spawn = |reason: ReconcileReason| {
        let inst = Arc::clone(&fx.inst);
        ferrobase_spawn::spawn(async move { reconcile(&inst, reason).await })
    };
    let first = spawn(ReconcileReason::Start);
    held.wait_started().await;
    let changes = spawn(ReconcileReason::Changes);
    wait_requests(&fx.inst, 2).await;
    let route = spawn(ReconcileReason::Route);
    wait_requests(&fx.inst, 3).await;
    held.release.send(()).expect("the release");
    let first = tokio::time::timeout(HANG_GUARD, first).await.expect("the first call ends").expect("no panic").expect("the run");
    assert_eq!(first.counters, 0, "the twin: the first run had no Route request: {first:?}");
    let changes = tokio::time::timeout(HANG_GUARD, changes).await.expect("the call ends").expect("no panic").expect("the run");
    assert_eq!(changes.counters, 1, "the run of the Changes caller repairs the counters for the Route request: {changes:?}");
    let count = tokio::time::timeout(HANG_GUARD, route).await.expect("the call ends").expect("no panic").expect("the run");
    assert_eq!(count.counters, 1, "the Route caller gets the answer of that run: {count:?}");
    let mailbox = fx.system().get(MAILBOXES, &help).expect("the read").expect("the mailbox");
    assert_eq!((int_of(&mailbox, "used_bytes"), int_of(&mailbox, "message_count")), (0, 0));
    assert_eq!(held.runs.load(Ordering::SeqCst), 2, "one more run for the two requests");
}

/// Drafts are shared by the members of a mailbox, so no run deletes a draft, also a draft of an author who left. The
/// draft of bob, who left the shared mailbox, stays with its state row after a `Start` run and an `Hourly` run, its bytes
/// stay in the counters, and ann, a writer of the mailbox, reads the message and its state row. The twin: before bob
/// leaves, the same reads give the same rows.
#[tokio::test]
async fn the_draft_of_an_author_who_left_stays() {
    let fx = fixture().await;
    let support = test_id("box-drafts");
    fx.insert(MAILBOXES, &[("id", text(&support)), ("kind", text("shared")), ("name", text("drafts"))]);
    for (name, user, role) in [("ann", &fx.ann, "owner"), ("bob", &fx.bob, "member")] {
        let id = test_id(&format!("dm-{name}"));
        fx.insert(MEMBERS, &[("id", text(&id)), ("mailbox", text(&support)), ("user", text(user)), ("role", text(role))]);
    }
    fx.run(ReconcileReason::Start).await;

    let raw = b"Message-ID: <d-bob@x>\r\nFrom: Bob <bob@corp.test>\r\nSubject: draft\r\n\r\nthe text\r\n";
    let files = fx.h.cx().files().expect("the files service");
    let blob = put_raw(&files, None, RawSource::Bytes(Bytes::from_static(raw)), LIMIT).await.expect("the blob");
    let draft = test_id("d-bob");
    let meta = CopyMeta {
        id: draft.clone(),
        direction: Direction::Draft,
        verdict: Verdict::Accept,
        score: 0.0,
        reasons: Vec::new(),
        auth: None,
        envelope_from: None,
        sent_by: Some(fx.bob.clone()),
        received_at: T0,
        quota: QuotaMode::Grace,
    };
    let target = CopyTarget {
        mailbox: support.clone(),
        delivered_to: None,
        state: StateTarget { folder: SpecialFolder::Drafts, seen: true, flagged: false },
    };
    let (system, ids) = (fx.system(), ClockIds::new(fx.h.cx().clock()));
    let store = Store { data: &system, files: &files, settings: &fx.settings, ids: &ids };
    let limits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };
    let outcome = store_copy(store, &blob, &parse_message(raw, &limits), &target, &meta, &[]).expect("the draft");
    assert!(matches!(&outcome, CopyOutcome::Stored { message, .. } if *message == draft), "{outcome:?}");
    let size = i64::try_from(blob.size).expect("a small blob");

    let writer_reads = |label: &str| {
        let ann = fx.h.as_user(&fx.ann);
        assert!(ann.get(MESSAGES, &draft).expect("the read").is_some(), "{label}: ann reads the draft");
        let states = ann.find(STATES, Some(&eq("message", &draft)), &[], None).expect("the states");
        assert_eq!(states.len(), 1, "{label}: ann reads the state row of the draft");
        let mailbox = fx.system().get(MAILBOXES, &support).expect("the read").expect("the mailbox");
        assert_eq!((int_of(&mailbox, "used_bytes"), int_of(&mailbox, "message_count")), (size, 1), "{label}: the counters");
    };
    writer_reads("the twin, before bob leaves");

    let member = fx.system().get(MEMBERS, &test_id("dm-bob")).expect("the read").expect("the member row of bob");
    fx.system().delete(MEMBERS, &test_id("dm-bob"), Some(int_of(&member, "_version"))).expect("bob leaves");
    fx.run(ReconcileReason::Start).await;
    fx.run(ReconcileReason::Hourly).await;
    assert!(fx.system().get(MESSAGES, &draft).expect("the read").is_some(), "the draft of bob stays");
    writer_reads("after bob left and a Start and an Hourly run");
}

/// Fix 2: an `email_name` that a manager set to a reserved name or to a form that the generator never gives (`*`,
/// `Postmaster`) gets no `rule` address, and the old addresses of the user stay; a line `mail_email_name_invalid` has the
/// profile id. The twin: a good name (`annie`) gets its addresses.
#[tokio::test]
async fn a_bad_email_name_gets_no_address() {
    let fx = fixture().await;
    fx.run(ReconcileReason::Start).await;
    let set_name = |user: &str, name: &str| {
        let profile = fx.rows(PROFILES, eq("user", user)).remove(0);
        fx.h.as_user(&fx.ann)
            .update(PROFILES, text_of(&profile, "id"), row(&[("email_name", text(name))]), Some(int_of(&profile, "_version")))
            .expect("a manager sets the email name");
        text_of(&profile, "id").to_string()
    };
    let bob_profile = set_name(&fx.bob, "*");
    set_name(&fx.bob2, "Postmaster");
    set_name(&fx.ann, "annie");
    let before = fx.rule_addresses();
    let (log, count) = ferrobase_testlog::capture_async(fx.run(ReconcileReason::Changes)).await;
    assert_eq!((count.added, count.moved, count.removed), (1, 1, 0), "{count:?}");
    let locals: BTreeSet<String> = fx.addresses().into_iter().map(|(local, _, _, _)| local).collect();
    assert!(!locals.contains("*") && !locals.contains("Postmaster") && !locals.contains("postmaster"), "{locals:?}");
    let ann_box = fx.personal(&fx.ann);
    let rules = fx.rule_addresses();
    assert!(rules.contains(&("annie".to_string(), fx.a.clone(), ann_box)), "the twin: {rules:?}");
    let kept: BTreeSet<_> = before.iter().filter(|(local, _, _)| local != "ann.lee").cloned().collect();
    assert!(!kept.is_empty() && kept.is_subset(&rules), "the old addresses stay: {rules:?}");
    let lines: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_email_name_invalid")).collect();
    assert_eq!(lines.len(), 2, "{:?}", log.events);
    assert!(lines.iter().any(|line| line.field("id") == Some(bob_profile.as_str())), "{lines:?}");
}

/// Sets the `email_name` of the profile of `user`, as the manager `ann`.
fn set_email_name(fx: &Fx, user: &str, name: &str) {
    let profile = fx.rows(PROFILES, eq("user", user)).remove(0);
    fx.h.as_user(&fx.ann)
        .update(PROFILES, text_of(&profile, "id"), row(&[("email_name", text(name))]), Some(int_of(&profile, "_version")))
        .expect("a manager sets the email name");
}

/// Fix round 3, item 1: a held `rule` row stays only on a domain whose coverage still has the user, else it is a stale
/// grant. Bob is held (`*`) with `bob@a` (everyone) and `bob@b` (the group `team`); he leaves the team, so `bob@b`
/// is closed (G226). The twin: `bob@a`, which the coverage still gives him, stays open.
#[tokio::test]
async fn a_held_row_goes_with_its_coverage() {
    let fx = fixture().await;
    fx.run(ReconcileReason::Start).await;
    let bob_box = fx.personal(&fx.bob);
    set_email_name(&fx, &fx.bob, "*");
    fx.remove_bob_from_team();
    let count = fx.run(ReconcileReason::Changes).await;
    assert_eq!((count.added, count.moved, count.removed), (0, 0, 1), "{count:?}");
    let rules = fx.rule_addresses();
    assert!(!rules.contains(&("bob".to_string(), fx.b.clone(), bob_box.clone())), "the stale grant goes: {rules:?}");
    assert!(fx.closed_addresses().contains(&("bob".to_string(), fx.b.clone(), bob_box.clone())), "the stale grant is closed");
    assert!(rules.contains(&("bob".to_string(), fx.a.clone(), bob_box)), "the twin: {rules:?}");
}

/// Fix round 3, item 2: a wanted address wins over a held row. Bob is held (`*`) with `bob@a`; the manager sets the
/// name of Ann to `bob`, so the row `bob@a` moves to the mailbox of Ann, with no `mail_address_taken` line. The twin:
/// `bob@b`, which no one else wants, stays Bob's.
#[tokio::test]
async fn a_wanted_address_wins_over_a_held_row() {
    let fx = fixture().await;
    fx.run(ReconcileReason::Start).await;
    let (ann_box, bob_box) = (fx.personal(&fx.ann), fx.personal(&fx.bob));
    set_email_name(&fx, &fx.bob, "*");
    set_email_name(&fx, &fx.ann, "bob");
    let (log, count) = ferrobase_testlog::capture_async(fx.run(ReconcileReason::Changes)).await;
    let rules = fx.rule_addresses();
    assert!(rules.contains(&("bob".to_string(), fx.a.clone(), ann_box)), "Ann gets bob@a: {rules:?} {count:?}");
    assert!(rules.contains(&("bob".to_string(), fx.b.clone(), bob_box)), "the twin: {rules:?}");
    let taken = log.events.iter().filter(|event| event.field("event") == Some("mail_address_taken")).count();
    assert_eq!(taken, 0, "{:?}", log.events);
    let again = fx.run(ReconcileReason::Changes).await;
    assert_eq!(again, ReconcileCount::default(), "the next run changes nothing");
}

/// Fix 3: a profile whose `email_name` is null gets the generated name again (its own addresses do not count as taken),
/// and its addresses stay. The twin is C1: a new profile gets a name.
#[tokio::test]
async fn a_profile_with_no_email_name_gets_one() {
    let fx = fixture().await;
    fx.run(ReconcileReason::Start).await;
    let rules = fx.rule_addresses();
    let profile = fx.rows(PROFILES, eq("user", &fx.bob)).remove(0);
    fx.system()
        .update(PROFILES, text_of(&profile, "id"), row(&[("email_name", Value::Null)]), Some(int_of(&profile, "_version")))
        .expect("no email name");
    let count = fx.run(ReconcileReason::Changes).await;
    assert_eq!((count.added, count.moved, count.removed), (0, 0, 0), "{count:?}");
    let named = fx.system().get(PROFILES, text_of(&profile, "id")).expect("the read").expect("the profile");
    assert_eq!(named.get("email_name"), Some(&Value::Text("bob".to_string())), "the profile gets its name again");
    assert_eq!(fx.rule_addresses(), rules);
}

/// Writes a received message `test_id(name)` of `mailbox` delivered to the address `address`, and gives its id and its
/// (`delivered_to`, `_version`).
async fn message_to(fx: &Fx, name: &str, mailbox: &str, address: &str) -> (String, (String, i64)) {
    let (id, thread) = (test_id(name), test_id(&format!("t-{name}")));
    fx.insert(THREADS, &[("id", text(&thread)), ("mailbox", text(mailbox))]);
    let files = fx.h.cx().files().expect("the files service");
    let blob = put_raw(&files, None, RawSource::Bytes(Bytes::from_static(b"Subject: x\r\n\r\nbody\r\n")), LIMIT).await.expect("the blob");
    let fields = [
        ("id", text(&id)),
        ("mailbox", text(mailbox)),
        ("thread", text(&thread)),
        ("raw", text(&blob.id)),
        ("direction", text("in")),
        ("received_at", Value::Int(T0)),
        ("size", Value::Int(20)),
        ("delivered_to", text(address)),
    ];
    fx.insert(MESSAGES, &fields);
    let state = message_state(fx, &id);
    (id, state)
}

/// The (`delivered_to`, `_version`) of the message `id`.
fn message_state(fx: &Fx, id: &str) -> (String, i64) {
    let message = fx.system().get(MESSAGES, id).expect("the read").expect("the message");
    (text_of(&message, "delivered_to").to_string(), int_of(&message, "_version"))
}

/// Sets the coverage of the domain `domain`.
fn set_coverage(fx: &Fx, domain: &str, coverage: &str) {
    fx.system().update(DOMAINS, domain, row(&[("coverage", text(coverage))]), None).expect("the coverage");
}

/// G226 (rulings 20 and 24 of the mail-gaps plan): a coverage change from `everyone` to `manual` closes the `rule` rows
/// of `a.test` in place: bob's row keeps its id, and a message that names it keeps its `delivered_to` and its
/// `_version`. Back to `everyone`, the same row opens again, with no second row.
#[tokio::test]
async fn a_coverage_change_closes_the_rule_address() {
    let fx = fixture().await;
    fx.run(ReconcileReason::Start).await;
    let bob_box = fx.personal(&fx.bob);
    let before = fx.address_row("bob", &fx.a);
    let id = text_of(&before, "id").to_string();
    assert_eq!(before.get("closed"), Some(&Value::Bool(false)), "the twin: the row is open");
    let (message, named) = message_to(&fx, "m-bob", &bob_box, &id).await;

    set_coverage(&fx, &fx.a, "manual");
    let count = fx.run(ReconcileReason::Changes).await;
    assert_eq!((count.added, count.removed, count.moved), (0, 3, 0), "the three rows of a.test close: {count:?}");
    let closed = fx.address_row("bob", &fx.a);
    assert_eq!((text_of(&closed, "id"), closed.get("closed")), (id.as_str(), Some(&Value::Bool(true))), "the same row, closed");
    assert_eq!(text_of(&closed, "source"), "rule", "the row stays a rule row");
    assert_eq!(message_state(&fx, &message), named, "the message does not change");

    set_coverage(&fx, &fx.a, "everyone");
    let count = fx.run(ReconcileReason::Changes).await;
    assert_eq!((count.added, count.removed, count.moved), (3, 0, 0), "the three rows open again: {count:?}");
    let open = fx.address_row("bob", &fx.a);
    assert_eq!((text_of(&open, "id"), open.get("closed")), (id.as_str(), Some(&Value::Bool(false))), "the same row, open");
    assert_eq!(message_state(&fx, &message), named, "the message does not change");
}

/// G226 (ruling 24): a member who becomes a guest loses the `rule` addresses (closed), and gets the same rows back (same
/// ids, open) as a member again.
#[tokio::test]
async fn a_guest_gets_the_same_address_back() {
    let fx = fixture().await;
    fx.run(ReconcileReason::Start).await;
    let ids = |fx: &Fx| -> Vec<(String, Option<Value>)> {
        [&fx.a, &fx.b]
            .iter()
            .map(|domain| {
                let found = fx.address_row("bob", domain);
                (text_of(&found, "id").to_string(), found.get("closed").cloned())
            })
            .collect()
    };
    let open = ids(&fx);
    assert!(open.iter().all(|(_, closed)| *closed == Some(Value::Bool(false))), "the twin: open rows {open:?}");

    fx.h.set_role(&fx.bob, "guest");
    fx.run(ReconcileReason::Changes).await;
    let as_guest = ids(&fx);
    let closed: Vec<_> = open.iter().map(|(id, _)| (id.clone(), Some(Value::Bool(true)))).collect();
    assert_eq!(as_guest, closed, "a guest's rows are closed, with the same ids");

    fx.h.set_role(&fx.bob, "member");
    let count = fx.run(ReconcileReason::Changes).await;
    assert_eq!(ids(&fx), open, "a member again: the same rows, open");
    assert_eq!((count.added, count.removed), (2, 0), "{count:?}");
}

/// G226 (ruling 24): a closed row is given to nobody else. The closed address `lea@a.test` of a deleted user holds its
/// name: a new user with the email `lea@corp.test` gets another email name and no `lea` address, and the closed row does
/// not change. The twin: a manager sets the email name of ann to `lea`; ann gets no `lea` address, and the closed row
/// does not change.
#[tokio::test]
async fn a_closed_address_is_given_to_nobody_else() {
    let fx = fixture().await;
    let lea = fx.h.make_user_with("lea", "member", Some("lea@corp.test"), None);
    fx.run(ReconcileReason::Start).await;
    let lea_box = fx.personal(&lea);
    fx.h.delete_user(&lea).await;
    fx.run(ReconcileReason::Hourly).await;
    let closed = fx.address_row("lea", &fx.a);
    assert_eq!((text_of(&closed, "mailbox"), closed.get("closed")), (lea_box.as_str(), Some(&Value::Bool(true))), "lea@ is closed");
    assert_eq!(text_of(&closed, "source"), "manual", "the offboard step closes it as manual, so no run reopens it");
    let version = int_of(&closed, "_version");

    let leo = fx.h.make_user_with("leo", "member", Some("lea@corp.test"), None);
    fx.run(ReconcileReason::Changes).await;
    let name = email_name_of(&fx, &leo);
    assert!(name.is_some() && name.as_deref() != Some("lea"), "the new user gets another name: {name:?}");
    let lea_rows = fx.rows(ADDRESSES, eq("local_part", "lea"));
    assert_eq!(lea_rows.len(), 1, "no second lea row: {lea_rows:?}");
    assert_eq!(int_of(&fx.address_row("lea", &fx.a), "_version"), version, "the closed row does not change");

    set_email_name(&fx, &fx.ann, "lea");
    let (log, _) = ferrobase_testlog::capture_async(fx.run(ReconcileReason::Changes)).await;
    let after = fx.address_row("lea", &fx.a);
    assert_eq!((int_of(&after, "_version"), after.get("closed")), (version, Some(&Value::Bool(true))), "the closed row does not change");
    assert_eq!(fx.rows(ADDRESSES, eq("local_part", "lea")).len(), 1, "ann gets no lea row");
    let taken = log.events.iter().filter(|event| event.field("event") == Some("mail_address_taken")).count();
    assert!(taken >= 1, "the run logs mail_address_taken: {:?}", log.events);
}

/// Fix 4: a stop during a run ends the run before its next step: the held run makes no profile, the tasks of the
/// instance end while the run is held, and a call after the stop makes no row either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_ends_a_run() {
    let fx = fixture().await;
    let mut held = Held::set(&fx.inst);
    let tasks = fx.inst.start_tasks();
    held.wait_started().await;
    fx.inst.stop();
    for task in tasks {
        tokio::time::timeout(HANG_GUARD, task).await.expect("the task ends at the stop").expect("no panic");
    }
    held.release.send(()).expect("the release");
    let after = reconcile(&fx.inst, ReconcileReason::Changes).await;
    assert_eq!(after.map_err(|error| error.code), Err("mail_reconcile_stopped"));
    assert!(fx.rows(PROFILES, every_row()).is_empty(), "the stopped run made no profile");
}

/// Fix 5 (fix round 2, item 4): the start task runs the reconciler: users made before the start get their profiles. The
/// hourly task runs the reconciler when the database clock passes one hour (the test wakes the task, which reads the
/// clock). A new user is a change of `users`, which the follow reconciles at once (G203, follow FW2). So the test holds
/// the reconcile task of the follow at the batch of the new user, and only the hourly run can make its profile. The twin:
/// before the hour, with the follow held, the new user has no profile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_start_and_the_hour_run_the_reconciler() {
    let fx = fixture().await;
    let mut passes = fx.inst.passes();
    let tasks = fx.inst.start_tasks();
    tokio::time::timeout(HANG_GUARD, passes.wait_for(|count| *count >= 1)).await.expect("the pass ends").expect("the watch");
    assert_eq!(fx.email_names().len(), 3, "the start run made the profiles");
    // The follow runs the reconciler for the address rows of the start run. A domain row after them is a change that
    // the reconcile task gets after them: at its cursor, no run of the follow is due.
    let marker = test_id("dom-marker");
    fx.insert(DOMAINS, &[("id", text(&marker)), ("name", text("marker.test")), ("status", text("active")), ("coverage", text("manual"))]);
    let id = marker.clone();
    let seq =
        fx.h.database()
            .with_writer(move |conn| conn.query_row("SELECT _seq FROM mailproto_domains WHERE id = ?1", [id], |row| row.get::<_, i64>(0)));
    let seq = u64::try_from(seq.expect("the writer").expect("the row")).expect("a sequence number");
    let mut follow = fx.inst.follow_counts();
    tokio::time::timeout(HANG_GUARD, follow.wait_for(|counts| counts.reconcile.cursor >= seq))
        .await
        .expect("the follow")
        .expect("the watch");

    // The reconcile task of the follow waits at the batch of fay until the hourly run ended.
    let (held_tx, mut held) = tokio::sync::mpsc::unbounded_channel();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let fay_id = test_id("fay");
    fx.inst.set_batch_hook(Arc::new(move |task, batch| {
        if task == FollowTask::Reconcile && batch.changes.iter().any(|change| change.id == fay_id) {
            let _ = held_tx.send(());
            // A failure path only: the test sends the release.
            let released = release_rx.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(HANG_GUARD);
            assert!(released.is_ok(), "the release of the reconcile task");
        }
    }));

    let fay = fx.h.make_user_with("fay", "member", Some("fay@corp.test"), None);
    tokio::time::timeout(HANG_GUARD, held.recv()).await.expect("the reconcile task is held at fay").expect("the hook");
    let mut hourly = fx.inst.hourly_runs();
    assert_eq!(*hourly.borrow(), 0, "no hourly run before the hour");
    assert!(fx.rows(PROFILES, eq("user", &fay)).is_empty(), "the twin: before the hour, with the follow held, fay has no profile");
    fx.h.clock().set(T0 + 3_600_000);
    fx.inst.wake_hourly();
    tokio::time::timeout(HANG_GUARD, hourly.wait_for(|runs| *runs >= 1)).await.expect("the hourly run").expect("the watch");
    assert_eq!(fx.rows(PROFILES, eq("user", &fay)).len(), 1, "the hourly run made the profile of fay");
    release.send(()).expect("the release");
    fx.inst.stop();
    for task in tasks {
        tokio::time::timeout(HANG_GUARD, task).await.expect("the task ends at the stop").expect("no panic");
    }
}
