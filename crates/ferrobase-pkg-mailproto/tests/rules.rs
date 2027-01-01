//! The rules of the collections of `mailproto` (plan mail-2, Task 3 and task S2; spec 9.1, 9.2 and 11.3; rulings 7-11, 49,
//! 53 and 54; shared-state choices A1, A2 and A4). Each test starts a `MailHarness` with the fixture of this file: the
//! users `ann` (admin, a manager), `bob`, `cat`, `dan` (members) and `eve` (a guest); the core group `team` with `bob`; a
//! shared mailbox `support` with `ann` an owner (a direct row), `team` a member (a group row), `cat` a reader (a direct
//! row) and `eve` a member (a direct row, but a guest); a shared mailbox `sales` of which `ann` is an owner and `bob` a
//! member. `support` has the folders Inbox, Drafts and Archive, one received message with its thread, its delivery, its
//! one shared state row and its one `thread_states` row, and one draft of `bob` (no thread) with its state row, shared
//! by the members as each other row.
//! `sales` has an Inbox. The fixture rows are written with `system()`.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Each "refused" case has a twin that passes.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::departures::WatchError;
use ferrobase_data::{
    Authority, CollectionName, Field, Op, Operand, Row, RowRule, RuleTree, Scalar, ThroughOperand, User, UserId, UserValue, Value, test_id,
};
use ferrobase_packages::package_data::{DataError, PackageData};
use ferrobase_pkg_mailproto::test_support::MailHarness;

const DOMAINS: &str = "mailproto/domains";
const DOMAIN_GROUPS: &str = "mailproto/domain_groups";
const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const ADDRESSES: &str = "mailproto/addresses";
const PROFILES: &str = "mailproto/profiles";
const IDENTITIES: &str = "mailproto/identities";
const FOLDERS: &str = "mailproto/folders";
const THREADS: &str = "mailproto/threads";
const MESSAGES: &str = "mailproto/messages";
const STATES: &str = "mailproto/states";
const THREAD_STATES: &str = "mailproto/thread_states";
const DELIVERIES: &str = "mailproto/deliveries";

/// The time of the fixture rows, in milliseconds.
const AT: i64 = 1_700_000_000_000;

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

/// The ids of the fixture.
struct Fx {
    h: MailHarness,
    ann: String,
    bob: String,
    cat: String,
    dan: String,
    eve: String,
    team: String,
    /// The `group_members` row of `bob` in `team`.
    team_bob: String,
    domain: String,
    support: String,
    sales: String,
    /// The `members` rows of `support`: `ann` (owner), `team` (member), `cat` (reader), `eve` (member, a guest).
    member_ann: String,
    member_cat: String,
    address_support: String,
    address_sales: String,
    thread: String,
    message: String,
    delivery: String,
    /// The folders of `support`.
    inbox: String,
    drafts: String,
    archive: String,
    /// The inbox of `sales`.
    inbox_sales: String,
    /// The one state row of `message`.
    state: String,
    /// The one `thread_states` row of `thread`.
    thread_state: String,
    /// The draft of `bob` in `support` (no thread) and its state row (no thread).
    draft: String,
    draft_state: String,
}

impl Fx {
    fn user(&self, id: &str) -> PackageData {
        self.h.as_user(id)
    }

    fn system(&self) -> PackageData {
        self.h.system()
    }

    /// Writes a core row with full authority.
    fn core_insert(&self, collection: &str, fields: &[(&str, Value)]) {
        let collection = CollectionName::parse(collection).expect("a core collection");
        self.h.database().write_as(&Authority::Full, vec![Op::Insert { collection, row: row(fields) }]).expect("the core row");
    }

    /// A data handle of `id` with the identity that its stored `users` row gives: its role now. After a core delete, the
    /// role is the empty text (core spec 6a). Core also ends the sessions of a deleted user and refuses its tokens, so
    /// such a handle is what a server path that acts for the user from its row would hold.
    fn as_stored(&self, id: &str) -> PackageData {
        let stored = self.system().get("users", id).expect("a read").expect("the user row");
        let Some(Value::Text(role)) = stored.get("role") else { panic!("the role of {id}") };
        self.h.cx().as_user(User::server(UserId::from(id), role.clone())).expect("the data parts")
    }

    /// Stores `bytes` as a file of the package and gives its id.
    async fn put_file(&self, bytes: &'static [u8]) -> String {
        let files = self.h.cx().files().expect("the files service");
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        tx.send(Ok(bytes::Bytes::from_static(bytes))).await.expect("the body");
        drop(tx);
        files.put(None, "message.eml", Some("message/rfc822"), rx, None).await.expect("the file").id
    }

    /// The fields of a received message of `support` with the raw file `raw`.
    fn message_row(&self, id: &str, raw: &str) -> Row {
        row(&[
            ("id", text(id)),
            ("mailbox", text(&self.support)),
            ("thread", text(&self.thread)),
            ("raw", text(raw)),
            ("size", Value::Int(17)),
            ("direction", text("in")),
            ("subject", text("hello")),
            ("received_at", Value::Int(AT)),
        ])
    }

    /// The fields of the shared state row `id` of `message` in `folder` of `support`.
    fn state_row(&self, id: &str, message: &str, folder: &str) -> Row {
        row(&[
            ("id", text(id)),
            ("message", text(message)),
            ("mailbox", text(&self.support)),
            ("thread", text(&self.thread)),
            ("folder", text(folder)),
            ("received_at", Value::Int(AT)),
        ])
    }
}

async fn fixture() -> Fx {
    fixture_with(MailHarness::start(&[]).await).await
}

async fn fixture_with(h: MailHarness) -> Fx {
    let ann = h.make_user("ann", "admin");
    let bob = h.make_user("bob", "member");
    let cat = h.make_user("cat", "member");
    let dan = h.make_user("dan", "member");
    let eve = h.make_user("eve", "guest");
    let fx = Fx {
        h,
        ann,
        bob,
        cat,
        dan,
        eve,
        team: test_id("team"),
        team_bob: test_id("team-bob"),
        domain: test_id("dom"),
        support: test_id("support"),
        sales: test_id("sales"),
        member_ann: test_id("m-ann"),
        member_cat: test_id("m-cat"),
        address_support: test_id("a-support"),
        address_sales: test_id("a-sales"),
        thread: test_id("thread"),
        message: test_id("message"),
        delivery: test_id("delivery"),
        inbox: test_id("f-inbox"),
        drafts: test_id("f-drafts"),
        archive: test_id("f-archive"),
        inbox_sales: test_id("fs-inbox"),
        state: test_id("st-shared"),
        thread_state: test_id("ts"),
        draft: test_id("d-bob"),
        draft_state: test_id("st-draft"),
    };
    fx.core_insert("user_groups", &[("id", text(&fx.team)), ("name", text("team"))]);
    fx.core_insert("group_members", &[("id", text(&fx.team_bob)), ("group_id", text(&fx.team)), ("user", text(&fx.bob))]);
    let system = fx.system();
    let insert = |collection: &str, fields: &[(&str, Value)]| {
        system.insert(collection, row(fields)).unwrap_or_else(|error| panic!("the fixture row of {collection}: {error}"));
    };
    insert(DOMAINS, &[("id", text(&fx.domain)), ("name", text("example.test")), ("status", text("active"))]);
    for (id, name) in [(&fx.support, "support"), (&fx.sales, "sales")] {
        insert(MAILBOXES, &[("id", text(id)), ("kind", text("shared")), ("name", text(name)), ("display_name", text(name))]);
    }
    insert(MEMBERS, &[("id", text(&fx.member_ann)), ("mailbox", text(&fx.support)), ("user", text(&fx.ann)), ("role", text("owner"))]);
    insert(
        MEMBERS,
        &[("id", text(&test_id("m-team"))), ("mailbox", text(&fx.support)), ("group_id", text(&fx.team)), ("role", text("member"))],
    );
    insert(MEMBERS, &[("id", text(&fx.member_cat)), ("mailbox", text(&fx.support)), ("user", text(&fx.cat)), ("role", text("reader"))]);
    insert(MEMBERS, &[("id", text(&test_id("m-eve"))), ("mailbox", text(&fx.support)), ("user", text(&fx.eve)), ("role", text("member"))]);
    insert(MEMBERS, &[("id", text(&test_id("ms-ann"))), ("mailbox", text(&fx.sales)), ("user", text(&fx.ann)), ("role", text("owner"))]);
    insert(MEMBERS, &[("id", text(&test_id("ms-bob"))), ("mailbox", text(&fx.sales)), ("user", text(&fx.bob)), ("role", text("member"))]);
    for (id, local, mailbox) in [(&fx.address_support, "support", &fx.support), (&fx.address_sales, "sales", &fx.sales)] {
        insert(ADDRESSES, &[("id", text(id)), ("local_part", text(local)), ("domain", text(&fx.domain)), ("mailbox", text(mailbox))]);
    }
    for (id, mailbox, name, special) in [
        (&fx.inbox, &fx.support, "Inbox", "inbox"),
        (&fx.drafts, &fx.support, "Drafts", "drafts"),
        (&fx.archive, &fx.support, "Archive", "archive"),
        (&fx.inbox_sales, &fx.sales, "Inbox", "inbox"),
    ] {
        insert(FOLDERS, &[("id", text(id)), ("mailbox", text(mailbox)), ("name", text(name)), ("special", text(special))]);
    }
    insert(THREADS, &[("id", text(&fx.thread)), ("mailbox", text(&fx.support)), ("subject", text("hello")), ("latest_at", Value::Int(AT))]);
    let raw = fx.put_file(b"Subject: hello\r\n\r\n").await;
    system.insert(MESSAGES, fx.message_row(&fx.message, &raw)).expect("the message");
    insert(
        DELIVERIES,
        &[
            ("id", text(&fx.delivery)),
            ("message", text(&fx.message)),
            ("mailbox", text(&fx.support)),
            ("recipient", text("support@example.test")),
            ("status", text("delivered")),
        ],
    );
    system.insert(STATES, fx.state_row(&fx.state, &fx.message, &fx.inbox)).expect("the shared state");
    insert(
        THREAD_STATES,
        &[
            ("id", text(&fx.thread_state)),
            ("thread", text(&fx.thread)),
            ("mailbox", text(&fx.support)),
            ("latest_at", Value::Int(AT)),
            ("unread", Value::Int(1)),
            ("total", Value::Int(1)),
            ("folders", text("inbox")),
        ],
    );
    let draft_raw = fx.put_file(b"Subject: draft\r\n\r\n").await;
    insert(
        MESSAGES,
        &[
            ("id", text(&fx.draft)),
            ("mailbox", text(&fx.support)),
            ("raw", text(&draft_raw)),
            ("size", Value::Int(17)),
            ("direction", text("draft")),
            ("sent_by", text(&fx.bob)),
            ("subject", text("draft")),
            ("received_at", Value::Int(AT)),
        ],
    );
    insert(
        STATES,
        &[
            ("id", text(&fx.draft_state)),
            ("message", text(&fx.draft)),
            ("mailbox", text(&fx.support)),
            ("folder", text(&fx.drafts)),
            ("draft", Value::Bool(true)),
            ("received_at", Value::Int(AT)),
        ],
    );
    drop(system);
    fx
}

/// True when `data` reads each row of `support` that the test names: the mailbox, the thread, the message, the delivery.
fn reads_support(fx: &Fx, data: &PackageData) -> [bool; 4] {
    [(MAILBOXES, &fx.support), (THREADS, &fx.thread), (MESSAGES, &fx.message), (DELIVERIES, &fx.delivery)]
        .map(|(collection, id)| data.get(collection, id).expect("a read").is_some())
}

/// True when `data` reads the shared state row, the `thread_states` row, the inbox and the received message.
fn reads_shared(fx: &Fx, data: &PackageData) -> [bool; 4] {
    [(STATES, &fx.state), (THREAD_STATES, &fx.thread_state), (FOLDERS, &fx.inbox), (MESSAGES, &fx.message)]
        .map(|(collection, id)| data.get(collection, id).expect("a read").is_some())
}

/// The ids of the rows of `collection` that `data` finds with no filter.
fn found_ids(data: &PackageData, collection: &str) -> BTreeSet<String> {
    data.find(collection, None, &[], None)
        .expect("a find")
        .iter()
        .filter_map(|found| match found.get("id") {
            Some(Value::Text(id)) => Some(id.clone()),
            _ => None,
        })
        .collect()
}

fn refused<T: std::fmt::Debug>(result: Result<T, DataError>, what: &str) {
    assert_eq!(result.expect_err(what), DataError::Rule, "{what}");
}

fn not_found<T: std::fmt::Debug>(result: Result<T, DataError>, what: &str) {
    assert_eq!(result.expect_err(what), DataError::NotFound, "{what}");
}

fn passed<T>(result: Result<T, DataError>, what: &str) {
    if let Err(error) = result {
        panic!("{what}: {error}");
    }
}

/// The stored value of `field` of the row `id` of `collection`.
fn stored(fx: &Fx, collection: &str, id: &str, field: &str) -> Option<Value> {
    fx.system().get(collection, id).expect("a read").expect("the row").get(field).cloned()
}

/// R1: a member through a group (`bob`) and a reader (`cat`) read the message, the thread, the mailbox and the delivery
/// of `support`; `dan` reads none of them. A guest (`eve`) reads no domain; a member reads the domain.
#[tokio::test]
async fn members_read_and_others_do_not() {
    let fx = fixture().await;
    assert_eq!(reads_support(&fx, &fx.user(&fx.bob)), [true; 4], "bob is a member through team");
    assert_eq!(reads_support(&fx, &fx.user(&fx.cat)), [true; 4], "cat is a reader");
    assert_eq!(reads_support(&fx, &fx.user(&fx.ann)), [true; 4], "ann is an owner");
    assert_eq!(reads_support(&fx, &fx.user(&fx.dan)), [false; 4], "dan is not a member");
    let members = fx.user(&fx.dan).find(MEMBERS, None, &[], None).expect("a find");
    assert!(members.is_empty(), "dan reads no member row: {members:?}");
    let members = fx.user(&fx.cat).find(MEMBERS, None, &[], None).expect("a find");
    assert_eq!(members.len(), 4, "cat reads the four member rows of support: {members:?}");

    let domains = fx.user(&fx.eve).find(DOMAINS, None, &[], None).expect("a find");
    assert!(domains.is_empty(), "a guest reads no domain: {domains:?}");
    let domains = fx.user(&fx.dan).find(DOMAINS, None, &[], None).expect("a find");
    assert_eq!(domains.len(), 1, "a member reads the domain");
    let addresses = fx.user(&fx.eve).find(ADDRESSES, None, &[], None).expect("a find");
    assert!(addresses.is_empty(), "a guest reads no address: {addresses:?}");
    assert!(fx.user(&fx.eve).get(ADDRESSES, &fx.address_support).expect("a read").is_none(), "a guest reads no address by id");
    let expected = BTreeSet::from([fx.address_support.clone(), fx.address_sales.clone()]);
    assert_eq!(found_ids(&fx.user(&fx.dan), ADDRESSES), expected, "a member reads each address");
    assert!(fx.user(&fx.dan).get(ADDRESSES, &fx.address_support).expect("a read").is_some(), "a member reads an address by id");
}

/// R-M1: a manager with no `members` row (`mia`) reads the shared mailbox `support` and the `members` rows of each
/// shared mailbox, and nothing of the mail: no thread, message, delivery, folder, state or `thread_states` row. The
/// twin: `dan`, who is not a manager, reads none of them.
#[tokio::test]
async fn a_manager_reads_shared_mailboxes_and_their_members() {
    let fx = fixture().await;
    let mia_id = fx.h.make_user("mia", "admin");
    let (mia, dan) = (fx.user(&mia_id), fx.user(&fx.dan));
    assert_eq!(reads_support(&fx, &mia), [true, false, false, false], "mia reads the mailbox only");
    assert_eq!(reads_shared(&fx, &mia), [false; 4], "mia reads no mail");
    assert_eq!(found_ids(&mia, MAILBOXES), BTreeSet::from([fx.support.clone(), fx.sales.clone()]), "mia finds both shared mailboxes");
    let expected: BTreeSet<String> = ["m-ann", "m-team", "m-cat", "m-eve", "ms-ann", "ms-bob"].into_iter().map(test_id).collect();
    assert_eq!(found_ids(&mia, MEMBERS), expected, "the member rows of support and sales");
    for collection in [FOLDERS, THREADS, MESSAGES, STATES, THREAD_STATES, DELIVERIES] {
        assert_eq!(found_ids(&mia, collection), BTreeSet::new(), "mia finds no row of {collection}");
    }

    assert_eq!(reads_support(&fx, &dan), [false; 4], "dan is not a member");
    assert_eq!(reads_shared(&fx, &dan), [false; 4], "dan reads no mail");
    for collection in [MAILBOXES, MEMBERS, FOLDERS, THREADS, MESSAGES, STATES, THREAD_STATES, DELIVERIES] {
        assert_eq!(found_ids(&dan, collection), BTreeSet::new(), "dan finds no row of {collection}");
    }
}

/// R-M2: a manager (`mia`) reads no personal mailbox of another user and no `members` row of it. The twin: its user
/// (`fay`) reads both.
#[tokio::test]
async fn a_manager_reads_no_personal_mailbox() {
    let fx = fixture().await;
    let mia_id = fx.h.make_user("mia", "admin");
    let fay_id = fx.h.make_user("fay", "member");
    let system = fx.system();
    let (personal, own) = (test_id("fay-box"), test_id("mp-fay"));
    let mailbox = row(&[("id", text(&personal)), ("kind", text("personal")), ("name", text("fay")), ("owner", text(&fay_id))]);
    system.insert(MAILBOXES, mailbox).expect("fay's personal mailbox");
    let member = row(&[("id", text(&own)), ("mailbox", text(&personal)), ("user", text(&fay_id)), ("role", text("owner"))]);
    system.insert(MEMBERS, member).expect("fay owns it");
    let (mia, fay) = (fx.user(&mia_id), fx.user(&fay_id));

    assert_eq!(mia.get(MAILBOXES, &personal).expect("a read"), None, "mia reads no personal mailbox");
    assert!(!found_ids(&mia, MEMBERS).contains(&own), "mia finds no member row of it");
    assert!(mia.get(MEMBERS, &own).expect("a read").is_none(), "mia reads no member row of it by id");

    assert!(fay.get(MAILBOXES, &personal).expect("a read").is_some(), "fay reads her mailbox");
    assert_eq!(found_ids(&fay, MEMBERS), BTreeSet::from([own.clone()]), "fay reads her member row");
}

/// R2: when the `group_members` row of `bob` is deleted, `bob` reads nothing of `support` (the join collection is a
/// dependency of the rule). Before the delete he reads it.
#[tokio::test]
async fn a_group_member_who_leaves_loses_the_mailbox() {
    let fx = fixture().await;
    let bob = fx.user(&fx.bob);
    assert_eq!(reads_support(&fx, &bob), [true; 4], "before the delete");
    let group_members = CollectionName::parse("group_members").expect("core");
    fx.h.database()
        .write_as(&Authority::Full, vec![Op::Delete { collection: group_members, id: fx.team_bob.as_str().into() }])
        .expect("the delete");
    assert_eq!(reads_support(&fx, &bob), [false; 4], "after the delete");
    let members = bob.find(MEMBERS, None, &[], None).expect("a find");
    assert!(members.iter().all(|member| member.get("mailbox") != Some(&text(&fx.support))), "{members:?}");
}

/// R4: a reader cannot change the mailbox data: `cat` cannot set the display name of `support` or add a member. The
/// twins: `ann` (a manager) sets the display name and adds a member.
#[tokio::test]
async fn a_reader_cannot_change_the_mailbox() {
    let fx = fixture().await;
    let cat = fx.user(&fx.cat);
    refused(cat.update(MAILBOXES, &fx.support, row(&[("display_name", text("Help"))]), None), "cat sets the display name");
    let new_member = |id: &str| row(&[("id", text(id)), ("mailbox", text(&fx.support)), ("user", text(&fx.dan)), ("role", text("member"))]);
    refused(cat.insert(MEMBERS, new_member(&test_id("m-dan-1"))), "cat adds a member");

    let ann = fx.user(&fx.ann);
    passed(ann.update(MAILBOXES, &fx.support, row(&[("display_name", text("Help"))]), None), "ann sets the display name");
    passed(ann.insert(MEMBERS, new_member(&test_id("m-dan-2"))), "ann adds a member");
    // A member row names exactly one of a user and a group.
    let mut neither = new_member(&test_id("m-none"));
    neither.insert("user".into(), Value::Null);
    refused(ann.insert(MEMBERS, neither), "a row with no user and no group");
    let mut both = new_member(&test_id("m-both"));
    both.insert("user".into(), text(&fx.eve));
    both.insert("group_id".into(), text(&fx.team));
    refused(ann.insert(MEMBERS, both), "a row with a user and a group");
}

/// R5 (fact B4): a manager creates a domain and sets its coverage; a member cannot. No user handle sets `status` or
/// `checks`; `system()` can. With `auth.managerRoles` empty, `ann` is not a manager. A checked domain keeps its name.
#[tokio::test]
async fn managers_write_domains() {
    let fx = fixture().await;
    let (ann, bob) = (fx.user(&fx.ann), fx.user(&fx.bob));
    let new = test_id("dom-new");
    let domain = |id: &str, name: &str| row(&[("id", text(id)), ("name", text(name))]);
    refused(bob.insert(DOMAINS, domain(&test_id("dom-bob"), "bob.test")), "bob creates a domain");
    passed(ann.insert(DOMAINS, domain(&new, "new.test")), "ann creates a domain");
    passed(ann.update(DOMAINS, &new, row(&[("coverage", text("groups"))]), None), "ann sets the coverage");
    refused(bob.update(DOMAINS, &new, row(&[("coverage", text("manual"))]), None), "bob sets the coverage");
    refused(ann.update(DOMAINS, &new, row(&[("status", text("active"))]), None), "ann sets the status");
    refused(ann.update(DOMAINS, &new, row(&[("checks", Value::Json(serde_json::json!({"mx": "ok"})))]), None), "ann sets the checks");
    refused(ann.update(DOMAINS, &new, row(&[("checked_at", Value::Int(AT))]), None), "ann sets the check time");
    let mut active = domain(&test_id("dom-act"), "active.test");
    active.insert("status".into(), text("active"));
    refused(ann.insert(DOMAINS, active), "ann creates an active domain");
    passed(ann.update(DOMAINS, &new, row(&[("name", text("renamed.test"))]), None), "ann renames a pending domain");
    passed(fx.system().update(DOMAINS, &new, row(&[("status", text("active")), ("checked_at", Value::Int(AT))]), None), "the server");
    refused(ann.update(DOMAINS, &new, row(&[("name", text("other.test"))]), None), "ann renames a checked domain");
    refused(bob.delete(DOMAINS, &new, None), "bob deletes a domain");
    passed(ann.delete(DOMAINS, &new, None), "ann deletes a domain");

    let none = fixture_with(MailHarness::start_with_managers(&[], &[]).await).await;
    refused(none.user(&none.ann).insert(DOMAINS, domain(&test_id("dom-none"), "none.test")), "no manager roles");
    refused(none.user(&none.ann).update(MAILBOXES, &none.support, row(&[("display_name", text("x"))]), None), "no manager roles");
}

/// R6 (ruling 10): the last owner of a mailbox is kept. `ann` cannot delete her owner row, or change its role, mailbox or
/// user, while she is the only owner. After she adds `dan` as a second owner, she changes her row to `member`, and then
/// deletes it.
#[tokio::test]
async fn the_last_owner_is_kept() {
    let fx = fixture().await;
    let ann = fx.user(&fx.ann);
    let own = &fx.member_ann;
    refused(ann.delete(MEMBERS, own, None), "the delete of the last owner row");
    refused(ann.update(MEMBERS, own, row(&[("role", text("member"))]), None), "the role of the last owner");
    refused(ann.update(MEMBERS, own, row(&[("mailbox", text(&fx.sales))]), None), "the mailbox of the last owner");
    refused(ann.update(MEMBERS, own, row(&[("user", text(&fx.dan))]), None), "the user of the last owner");
    let second = row(&[("id", text(&test_id("m-dan"))), ("mailbox", text(&fx.support)), ("user", text(&fx.dan)), ("role", text("owner"))]);
    passed(ann.insert(MEMBERS, second), "ann adds a second owner");
    refused(ann.delete(MEMBERS, own, None), "the delete of an owner row");
    passed(ann.update(MEMBERS, own, row(&[("role", text("member"))]), None), "ann is a member now");
    passed(ann.delete(MEMBERS, own, None), "ann leaves");
    assert!(fx.system().get(MEMBERS, own).expect("a read").is_none());
}

/// R6b (ruling 10; core spec 6a): the owner row of a deleted user stays, but it is no other owner for the last-owner
/// guard: after the delete of `dan`, a second owner, `ann` cannot step down. The twin: a group owner row (`team`) is
/// another owner, and then she can.
#[tokio::test]
async fn a_deleted_owner_is_no_other_owner() {
    let fx = fixture().await;
    let ann = fx.user(&fx.ann);
    let own = &fx.member_ann;
    let second = row(&[("id", text(&test_id("m-dan"))), ("mailbox", text(&fx.support)), ("user", text(&fx.dan)), ("role", text("owner"))]);
    passed(ann.insert(MEMBERS, second), "ann adds dan as a second owner");
    fx.h.delete_user(&fx.dan).await;
    assert!(fx.system().get(MEMBERS, &test_id("m-dan")).expect("a read").is_some(), "the owner row of dan stays");
    refused(ann.update(MEMBERS, own, row(&[("role", text("member"))]), None), "a deleted owner is no other owner");
    passed(ann.update(MEMBERS, &test_id("m-team"), row(&[("role", text("owner"))]), None), "the group team is an owner");
    passed(ann.update(MEMBERS, own, row(&[("role", text("member"))]), None), "the twin: a group owner row is another owner");
}

/// R7 (fact B5): no client inserts a message, a thread, a thread state, a delivery or a state row (no create rule), and
/// no client deletes a state row. `system()` inserts a message with a `raw` file id, and the write attaches the file to
/// the row. A relation to the core `user_groups` is accepted.
#[tokio::test]
async fn server_fields_and_files() {
    let fx = fixture().await;
    let ann = fx.user(&fx.ann);
    let raw = fx.put_file(b"Subject: again\r\n\r\n").await;
    refused(ann.insert(MESSAGES, fx.message_row(&test_id("msg-ann"), &raw)), "a client message");
    refused(ann.insert(THREADS, row(&[("id", text(&test_id("th-ann"))), ("mailbox", text(&fx.support))])), "a client thread");
    refused(
        ann.insert(THREAD_STATES, row(&[("id", text(&test_id("ts-ann"))), ("thread", text(&fx.thread)), ("mailbox", text(&fx.support))])),
        "a client thread state",
    );
    refused(
        ann.insert(
            DELIVERIES,
            row(&[
                ("id", text(&test_id("dl-ann"))),
                ("message", text(&fx.message)),
                ("mailbox", text(&fx.support)),
                ("recipient", text("x@example.test")),
                ("status", text("queued")),
            ]),
        ),
        "a client delivery",
    );
    refused(ann.delete(STATES, &fx.state, None), "a client delete of a state row");
    fx.system().delete(STATES, &fx.state, None).expect("the server deletes the row");
    refused(ann.insert(STATES, fx.state_row(&test_id("st-ann"), &fx.message, &fx.inbox)), "a client state");

    let id = test_id("msg-sys");
    passed(fx.system().insert(MESSAGES, fx.message_row(&id, &raw)), "the server inserts a message");
    let record = fx.h.cx().files().expect("files").get(&raw).expect("the file row").expect("the file");
    let place = record.place.expect("the file is attached");
    assert_eq!((place.collection.to_string(), place.record.to_string(), place.field.as_str()), (MESSAGES.to_string(), id, "raw"));

    let link = row(&[("id", text(&test_id("dg-team"))), ("domain", text(&fx.domain)), ("group_id", text(&fx.team))]);
    refused(fx.user(&fx.bob).insert(DOMAIN_GROUPS, link.clone()), "bob links a group");
    passed(ann.insert(DOMAIN_GROUPS, link), "ann links a group of the core");
}

/// R8 (ruling 11): an address with `source = 'rule'` never comes from a client, and no client changes one. An identity's
/// mailbox is its address's mailbox, and its user is an owner or a member of that mailbox (a reader is not).
#[tokio::test]
async fn rule_addresses_are_server_only() {
    let fx = fixture().await;
    let ann = fx.user(&fx.ann);
    let address = |id: &str, local: &str, source: &str| {
        row(&[
            ("id", text(id)),
            ("local_part", text(local)),
            ("domain", text(&fx.domain)),
            ("mailbox", text(&fx.support)),
            ("source", text(source)),
        ])
    };
    refused(ann.insert(ADDRESSES, address(&test_id("a-rule"), "rule", "rule")), "a rule address from a client");
    passed(ann.insert(ADDRESSES, address(&test_id("a-manual"), "manual", "manual")), "a manual address");
    let made = test_id("a-made");
    passed(fx.system().insert(ADDRESSES, address(&made, "made", "rule")), "the reconciler writes a rule address");
    refused(ann.update(ADDRESSES, &made, row(&[("local_part", text("moved"))]), None), "a client changes a rule address");
    refused(ann.delete(ADDRESSES, &made, None), "a client deletes a rule address");
    passed(ann.update(ADDRESSES, &test_id("a-manual"), row(&[("local_part", text("moved"))]), None), "a manual address changes");

    let dan_box = test_id("dan-box");
    let system = fx.system();
    system.insert(MAILBOXES, row(&[("id", text(&dan_box)), ("kind", text("shared")), ("name", text("dan"))])).expect("dan's mailbox");
    system
        .insert(
            MEMBERS,
            row(&[("id", text(&test_id("md-dan"))), ("mailbox", text(&dan_box)), ("user", text(&fx.dan)), ("role", text("owner"))]),
        )
        .expect("dan's row");
    let address_dan = test_id("a-dan");
    system
        .insert(
            ADDRESSES,
            row(&[("id", text(&address_dan)), ("local_part", text("dan")), ("domain", text(&fx.domain)), ("mailbox", text(&dan_box))]),
        )
        .expect("dan's address");
    let identity = |id: &str, user: &str, address: &str, mailbox: &str| {
        row(&[("id", text(id)), ("user", text(user)), ("address", text(address)), ("mailbox", text(mailbox)), ("display_name", text("Me"))])
    };
    let bob = fx.user(&fx.bob);
    refused(bob.insert(IDENTITIES, identity(&test_id("id-b1"), &fx.bob, &fx.address_support, &fx.sales)), "another mailbox");
    refused(bob.insert(IDENTITIES, identity(&test_id("id-b2"), &fx.bob, &fx.address_sales, &fx.support)), "an address of sales");
    refused(bob.insert(IDENTITIES, identity(&test_id("id-b3"), &fx.bob, &address_dan, &dan_box)), "a mailbox of which bob is no member");
    refused(bob.insert(IDENTITIES, identity(&test_id("id-b4"), &fx.cat, &fx.address_support, &fx.support)), "an identity of cat");
    let cat = fx.user(&fx.cat);
    refused(cat.insert(IDENTITIES, identity(&test_id("id-c1"), &fx.cat, &fx.address_support, &fx.support)), "a reader");
    let own = test_id("id-bob");
    passed(bob.insert(IDENTITIES, identity(&own, &fx.bob, &fx.address_support, &fx.support)), "bob, a member through team");
    passed(bob.insert(IDENTITIES, identity(&test_id("id-bs"), &fx.bob, &fx.address_sales, &fx.sales)), "bob, a direct member");
    refused(bob.update(IDENTITIES, &own, row(&[("mailbox", text(&fx.sales))]), None), "bob moves the identity to another mailbox");
    passed(bob.update(IDENTITIES, &own, row(&[("display_name", text("Bob"))]), None), "bob renames his identity");
}

/// Task S5 (S2 report, concern 4): a guest with a `member` row of a mailbox makes no identity of it and changes no
/// identity of it. A guest is no user of mail, so it also reads no identity of its own (plan offboard, D6): a change
/// finds no row. The twins: bob, a member, makes one and changes it.
#[tokio::test]
async fn a_guest_member_makes_no_identity() {
    let fx = fixture().await;
    let identity = |id: &str, user: &str| {
        row(&[("id", text(id)), ("user", text(user)), ("address", text(&fx.address_support)), ("mailbox", text(&fx.support))])
    };
    let eve = fx.user(&fx.eve);
    refused(eve.insert(IDENTITIES, identity(&test_id("id-eve"), &fx.eve)), "eve, a guest with a member row, makes an identity");
    passed(fx.user(&fx.bob).insert(IDENTITIES, identity(&test_id("id-bob"), &fx.bob)), "bob, a member, makes an identity");

    let made = test_id("id-eve-made");
    fx.system().insert(IDENTITIES, identity(&made, &fx.eve)).expect("an identity of eve that the server wrote");
    assert!(eve.get(IDENTITIES, &made).expect("a read").is_none(), "eve, a guest, reads no identity of her own");
    not_found(eve.update(IDENTITIES, &made, row(&[("display_name", text("Eve"))]), None), "eve, a guest, changes the identity");
    passed(fx.user(&fx.bob).update(IDENTITIES, &test_id("id-bob"), row(&[("display_name", text("Bob"))]), None), "bob changes his");
}

/// R10: the folders are the mailbox's. A writer (`bob`, a member through `team`) makes, renames and deletes a folder with
/// no special name; another writer (`ann`) renames it too; a special folder is the server's; a user who is not a member
/// makes no folder there. A user sets `notify` and a default identity of their own; only a manager sets `email_name`;
/// another user reads no profile of the user.
#[tokio::test]
async fn folders_are_the_mailboxs_and_profiles_the_users() {
    let fx = fixture().await;
    let (bob, dan) = (fx.user(&fx.bob), fx.user(&fx.dan));
    let folder = |id: &str, special: Option<&str>| {
        row(&[("id", text(id)), ("mailbox", text(&fx.support)), ("name", text(id)), ("special", special.map_or(Value::Null, text))])
    };
    let own = test_id("f-bob");
    passed(bob.insert(FOLDERS, folder(&own, None)), "bob makes a folder");
    refused(bob.insert(FOLDERS, folder(&test_id("f-bob-t"), Some("trash"))), "bob makes a special folder");
    refused(dan.insert(FOLDERS, folder(&test_id("f-dan"), None)), "dan is no member of support");
    passed(bob.update(FOLDERS, &own, row(&[("name", text("Projects"))]), None), "bob renames it");
    passed(fx.user(&fx.ann).update(FOLDERS, &own, row(&[("name", text("Work"))]), None), "ann renames the folder of the mailbox");
    refused(bob.update(FOLDERS, &own, row(&[("special", text("junk"))]), None), "bob makes it special");
    refused(bob.update(FOLDERS, &fx.archive, row(&[("name", text("Old"))]), None), "bob renames the archive");
    refused(bob.delete(FOLDERS, &fx.archive, None), "bob deletes the archive");
    not_found(dan.delete(FOLDERS, &own, None), "dan cannot read it");
    passed(bob.delete(FOLDERS, &own, None), "bob deletes the folder");

    let system = fx.system();
    let (profile, identity_bob, identity_cat) = (test_id("p-bob"), test_id("id-bob"), test_id("id-cat"));
    system.insert(PROFILES, row(&[("id", text(&profile)), ("user", text(&fx.bob)), ("email_name", text("bob"))])).expect("the profile");
    for (id, user) in [(&identity_bob, &fx.bob), (&identity_cat, &fx.cat)] {
        let fields = [("id", text(id)), ("user", text(user)), ("address", text(&fx.address_support)), ("mailbox", text(&fx.support))];
        system.insert(IDENTITIES, row(&fields)).expect("an identity");
    }
    assert!(dan.get(PROFILES, &profile).expect("a read").is_none(), "dan reads no profile of bob");
    passed(bob.update(PROFILES, &profile, row(&[("notify", text("off"))]), None), "bob sets notify");
    refused(bob.update(PROFILES, &profile, row(&[("email_name", text("robert"))]), None), "bob sets his email name");
    passed(fx.user(&fx.ann).update(PROFILES, &profile, row(&[("email_name", text("robert"))]), None), "a manager sets it");
    refused(bob.update(PROFILES, &profile, row(&[("default_identity", text(&identity_cat))]), None), "an identity of cat");
    passed(bob.update(PROFILES, &profile, row(&[("default_identity", text(&identity_bob))]), None), "his own identity");
    refused(bob.update(PROFILES, &profile, row(&[("inbox", text(&fx.sales))]), None), "bob sets his inbox");
}

/// R11: a folder that holds states keeps its mailbox (each state row and its folder have one mailbox). `bob` cannot move
/// a folder that holds the shared state to `sales`, of which he is a member. The twins: he renames that folder, and he
/// moves an empty folder to `sales`.
#[tokio::test]
async fn a_folder_with_states_keeps_its_mailbox() {
    let fx = fixture().await;
    let bob = fx.user(&fx.bob);
    let folder = |id: &str| row(&[("id", text(id)), ("mailbox", text(&fx.support)), ("name", text(id))]);
    let (full, empty) = (test_id("f-full"), test_id("f-empty"));
    passed(bob.insert(FOLDERS, folder(&full)), "bob makes a folder");
    passed(bob.insert(FOLDERS, folder(&empty)), "bob makes a second folder");
    passed(bob.update(STATES, &fx.state, row(&[("folder", text(&full))]), None), "bob files the state in it");
    refused(bob.update(FOLDERS, &full, row(&[("mailbox", text(&fx.sales))]), None), "a folder with a state moves to sales");
    passed(bob.update(FOLDERS, &full, row(&[("name", text("Projects"))]), None), "bob renames the folder with a state");
    passed(bob.update(FOLDERS, &empty, row(&[("mailbox", text(&fx.sales))]), None), "an empty folder moves to sales");
    assert_eq!(stored(&fx, FOLDERS, &full, "mailbox"), Some(text(&fx.support)));
    assert_eq!(stored(&fx, FOLDERS, &full, "name"), Some(text("Projects")));
}

/// R12 (ruling of fix round 1): an owner of a shared mailbox who is not a manager (`fay`) makes and changes an address of
/// it, but not the catch-all `*`, `postmaster`, `abuse`, or a local part that is a profile's `email_name`. A manager
/// (`ann`) makes each of them. An owner of a personal mailbox makes no address of it.
#[tokio::test]
async fn an_owner_makes_no_reserved_address() {
    let fx = fixture().await;
    let fay_id = fx.h.make_user("fay", "member");
    let system = fx.system();
    let owner = row(&[("id", text(&test_id("m-fay"))), ("mailbox", text(&fx.support)), ("user", text(&fay_id)), ("role", text("owner"))]);
    system.insert(MEMBERS, owner).expect("fay is an owner of support");
    system
        .insert(PROFILES, row(&[("id", text(&test_id("p-bob"))), ("user", text(&fx.bob)), ("email_name", text("bob"))]))
        .expect("a profile");
    let address = |id: &str, local: &str, mailbox: &str| {
        row(&[("id", text(id)), ("local_part", text(local)), ("domain", text(&fx.domain)), ("mailbox", text(mailbox))])
    };
    let (fay, ann) = (fx.user(&fay_id), fx.user(&fx.ann));
    let own = test_id("a-fay");
    passed(fay.insert(ADDRESSES, address(&own, "help", &fx.support)), "fay makes an address of support");
    passed(fay.update(ADDRESSES, &own, row(&[("local_part", text("helpdesk"))]), None), "fay changes it");
    for (n, local) in ["*", "postmaster", "abuse", "bob"].into_iter().enumerate() {
        refused(fay.insert(ADDRESSES, address(&test_id(&format!("a-fay-{n}")), local, &fx.support)), &format!("fay makes {local}"));
        refused(fay.update(ADDRESSES, &own, row(&[("local_part", text(local))]), None), &format!("fay changes it to {local}"));
        passed(ann.insert(ADDRESSES, address(&test_id(&format!("a-ann-{n}")), local, &fx.sales)), &format!("ann makes {local}"));
    }
    assert_eq!(stored(&fx, ADDRESSES, &own, "local_part"), Some(text("helpdesk")));

    let personal = test_id("fay-box");
    let mailbox = row(&[("id", text(&personal)), ("kind", text("personal")), ("name", text("fay")), ("owner", text(&fay_id))]);
    system.insert(MAILBOXES, mailbox).expect("fay's personal mailbox");
    let member = row(&[("id", text(&test_id("mp-fay"))), ("mailbox", text(&personal)), ("user", text(&fay_id)), ("role", text("owner"))]);
    system.insert(MEMBERS, member).expect("fay owns it");
    refused(fay.insert(ADDRESSES, address(&test_id("a-fay-p"), "fay2", &personal)), "fay makes an address of her personal mailbox");
    passed(fay.insert(ADDRESSES, address(&test_id("a-fay-s"), "fay2", &fx.support)), "the same local part in support");
}

/// R12b: an owner of `support` who is not a manager (`fay`) cannot move an address of `support` to `sales`, which she does
/// not own, or to her own personal mailbox (the rule checks the stored row and the new row). The twin: she changes the
/// local part of the address in `support`. The address keeps its mailbox.
#[tokio::test]
async fn an_owner_cannot_move_an_address() {
    let fx = fixture().await;
    let fay_id = fx.h.make_user("fay", "member");
    let system = fx.system();
    let owner = row(&[("id", text(&test_id("m-fay"))), ("mailbox", text(&fx.support)), ("user", text(&fay_id)), ("role", text("owner"))]);
    system.insert(MEMBERS, owner).expect("fay is an owner of support");
    let personal = test_id("fay-box");
    let mailbox = row(&[("id", text(&personal)), ("kind", text("personal")), ("name", text("fay")), ("owner", text(&fay_id))]);
    system.insert(MAILBOXES, mailbox).expect("fay's personal mailbox");
    let member = row(&[("id", text(&test_id("mp-fay"))), ("mailbox", text(&personal)), ("user", text(&fay_id)), ("role", text("owner"))]);
    system.insert(MEMBERS, member).expect("fay owns it");
    let fay = fx.user(&fay_id);
    let to_mailbox = |mailbox: &str| row(&[("mailbox", text(mailbox))]);
    refused(fay.update(ADDRESSES, &fx.address_support, to_mailbox(&fx.sales), None), "a move to sales");
    refused(fay.update(ADDRESSES, &fx.address_support, to_mailbox(&personal), None), "a move to her personal mailbox");
    passed(fay.update(ADDRESSES, &fx.address_support, row(&[("local_part", text("helpdesk"))]), None), "a change in support");
    assert_eq!(stored(&fx, ADDRESSES, &fx.address_support, "mailbox"), Some(text(&fx.support)));
    assert_eq!(stored(&fx, ADDRESSES, &fx.address_support, "local_part"), Some(text("helpdesk")));
}

/// R13: a client makes only a shared mailbox, and no client changes `kind` or `owner` or deletes a personal mailbox. With
/// no `kind`, a new mailbox is `shared`. The twins: `ann` makes a mailbox and deletes a shared one.
#[tokio::test]
async fn a_client_makes_only_shared_mailboxes() {
    let fx = fixture().await;
    let ann = fx.user(&fx.ann);
    let personal = row(&[("id", text(&test_id("mb-p"))), ("kind", text("personal")), ("name", text("p"))]);
    refused(ann.insert(MAILBOXES, personal), "ann makes a personal mailbox");
    let made = test_id("mb-s");
    passed(ann.insert(MAILBOXES, row(&[("id", text(&made)), ("name", text("s"))])), "ann makes a mailbox with no kind");
    assert_eq!(stored(&fx, MAILBOXES, &made, "kind"), Some(text("shared")));
    refused(ann.update(MAILBOXES, &fx.support, row(&[("kind", text("personal"))]), None), "ann sets the kind");
    refused(ann.update(MAILBOXES, &fx.support, row(&[("owner", text(&fx.ann))]), None), "ann sets the owner");

    let own = test_id("ann-box");
    let mailbox = row(&[("id", text(&own)), ("kind", text("personal")), ("name", text("ann")), ("owner", text(&fx.ann))]);
    fx.system().insert(MAILBOXES, mailbox).expect("ann's personal mailbox");
    let member = row(&[("id", text(&test_id("mp-ann"))), ("mailbox", text(&own)), ("user", text(&fx.ann)), ("role", text("owner"))]);
    fx.system().insert(MEMBERS, member).expect("ann owns it");
    refused(ann.delete(MAILBOXES, &own, None), "ann deletes a personal mailbox");
    assert!(fx.system().get(MAILBOXES, &own).expect("a read").is_some(), "the personal mailbox is kept");
    let member = row(&[("id", text(&test_id("ms2-ann"))), ("mailbox", text(&made)), ("user", text(&fx.ann)), ("role", text("owner"))]);
    fx.system().insert(MEMBERS, member).expect("ann owns the new mailbox");
    passed(ann.delete(MAILBOXES, &made, None), "ann deletes a shared mailbox");
}

/// R9: an owner of `support` who is not a manager cannot move a member row to a mailbox that he does not own (the check of
/// the new row). The twin: he changes the role of the row in `support`.
#[tokio::test]
async fn a_member_owner_cannot_move_a_row() {
    let fx = fixture().await;
    let fay = fx.h.make_user("fay", "member");
    let row_of_fay = row(&[("id", text(&test_id("m-fay"))), ("mailbox", text(&fx.support)), ("user", text(&fay)), ("role", text("owner"))]);
    fx.system().insert(MEMBERS, row_of_fay).expect("fay is an owner of support");
    let fay = fx.user(&fay);
    refused(fay.update(MEMBERS, &fx.member_cat, row(&[("mailbox", text(&fx.sales))]), None), "a move to sales");
    passed(fay.update(MEMBERS, &fx.member_cat, row(&[("role", text("member"))]), None), "a role change in support");
    assert_eq!(stored(&fx, MEMBERS, &fx.member_cat, "mailbox"), Some(text(&fx.support)));
    assert_eq!(stored(&fx, MEMBERS, &fx.member_cat, "role"), Some(text("member")));
}

/// SS1 (A1): one state row for each message, one `thread_states` row for each thread, and one set of folders for each
/// mailbox: a second row is refused by the unique index, also for `system()`. The twins: a state row of another message,
/// and a folder name of `support` in `sales`.
#[tokio::test]
async fn one_row_for_each_message_thread_and_folder_name() {
    let fx = fixture().await;
    let system = fx.system();
    let conflict = |result: Result<Vec<Row>, DataError>, what: &str| assert_eq!(result.expect_err(what), DataError::Conflict, "{what}");
    conflict(system.insert(STATES, fx.state_row(&test_id("st-2"), &fx.message, &fx.archive)).map(|row| vec![row]), "a second state");
    let ts = row(&[("id", text(&test_id("ts-2"))), ("thread", text(&fx.thread)), ("mailbox", text(&fx.support))]);
    conflict(system.insert(THREAD_STATES, ts).map(|row| vec![row]), "a second thread state");
    let folder = |id: &str, mailbox: &str, name: &str, special: Option<&str>| {
        row(&[("id", text(id)), ("mailbox", text(mailbox)), ("name", text(name)), ("special", special.map_or(Value::Null, text))])
    };
    conflict(system.insert(FOLDERS, folder(&test_id("f-2"), &fx.support, "Inbox", None)).map(|row| vec![row]), "a second Inbox name");
    conflict(system.insert(FOLDERS, folder(&test_id("f-3"), &fx.support, "In 2", Some("inbox"))).map(|row| vec![row]), "a second inbox");

    let raw = fx.put_file(b"Subject: two\r\n\r\n").await;
    let other = test_id("message-2");
    passed(system.insert(MESSAGES, fx.message_row(&other, &raw)), "a second message");
    passed(system.insert(STATES, fx.state_row(&test_id("st-3"), &other, &fx.inbox)), "the state of the second message");
    passed(system.insert(FOLDERS, folder(&test_id("fs-arch"), &fx.sales, "Archive", Some("archive"))), "an archive of sales");
    passed(system.insert(FOLDERS, folder(&test_id("fs-p"), &fx.sales, "Projects", None)), "a folder of sales");
    passed(system.insert(FOLDERS, folder(&test_id("f-p"), &fx.support, "Projects", None)), "the same name in support");
}

/// SS2 (A2): the members of a mailbox share its state. `bob` (a member through `team`) sets `seen` on the one state row;
/// `ann` (an owner) and `cat` (a reader) read the change; `ann` moves the row to Archive, and `bob` reads the new folder.
/// The owner, the member and the reader read the one `thread_states` row.
#[tokio::test]
async fn the_members_share_one_state() {
    let fx = fixture().await;
    let (ann, bob, cat) = (fx.user(&fx.ann), fx.user(&fx.bob), fx.user(&fx.cat));
    passed(bob.update(STATES, &fx.state, row(&[("seen", Value::Bool(true))]), None), "bob sets seen");
    for (name, data) in [("ann", &ann), ("cat", &cat)] {
        let read = data.get(STATES, &fx.state).expect("a read").expect("the shared row");
        assert_eq!(read.get("seen"), Some(&Value::Bool(true)), "{name} reads seen");
    }
    passed(ann.update(STATES, &fx.state, row(&[("folder", text(&fx.archive))]), None), "ann moves the row to Archive");
    let read = bob.get(STATES, &fx.state).expect("a read").expect("the shared row");
    assert_eq!(read.get("folder"), Some(&text(&fx.archive)));
    for (name, data) in [("ann", &ann), ("bob", &bob), ("cat", &cat)] {
        assert_eq!(found_ids(data, THREAD_STATES), BTreeSet::from([fx.thread_state.clone()]), "{name} reads the thread state");
    }
}

/// SS3 (spec 11.3): a guest with a `member` row writes nothing of the mailbox: `eve` changes no state row (she cannot read
/// it), and makes no folder. The twin: `bob` does both.
#[tokio::test]
async fn a_guest_member_writes_nothing() {
    let fx = fixture().await;
    let (eve, bob) = (fx.user(&fx.eve), fx.user(&fx.bob));
    not_found(eve.update(STATES, &fx.state, row(&[("seen", Value::Bool(true))]), None), "eve sets seen");
    let folder = |id: &str| row(&[("id", text(id)), ("mailbox", text(&fx.support)), ("name", text(id))]);
    refused(eve.insert(FOLDERS, folder(&test_id("f-eve"))), "eve makes a folder");
    passed(bob.update(STATES, &fx.state, row(&[("seen", Value::Bool(true))]), None), "bob sets seen");
    passed(bob.insert(FOLDERS, folder(&test_id("f-bob"))), "bob makes a folder");
    assert_eq!(stored(&fx, STATES, &fx.state, "seen"), Some(Value::Bool(true)));
}

/// SS3b (spec 9.1 and 11.3; whole-branch review I1): a guest who keeps an `owner` row of a shared mailbox (the reconciler
/// keeps it, ruling T9) writes no `members` row and no `addresses` row of it. `eve` (a guest) is an owner of `sales`: she
/// adds, changes and deletes no member row, and makes, changes and deletes no manual address. The twin: `fay` (an owner of
/// `sales`, not a guest) does each write.
#[tokio::test]
async fn a_guest_owner_writes_no_member_or_address() {
    let fx = fixture().await;
    let fay_id = fx.h.make_user("fay", "member");
    let system = fx.system();
    for (id, user, role) in [("ms-eve", &fx.eve, "owner"), ("ms-fay", &fay_id, "owner"), ("ms-dan", &fx.dan, "reader")] {
        let member = row(&[("id", text(&test_id(id))), ("mailbox", text(&fx.sales)), ("user", text(user)), ("role", text(role))]);
        system.insert(MEMBERS, member).expect("a member row of sales");
    }
    let dan_row = test_id("ms-dan");
    let member_of =
        |id: &str, user: &str| row(&[("id", text(id)), ("mailbox", text(&fx.sales)), ("user", text(user)), ("role", text("reader"))]);
    let address = |id: &str, local: &str| {
        row(&[("id", text(id)), ("local_part", text(local)), ("domain", text(&fx.domain)), ("mailbox", text(&fx.sales))])
    };
    // A guest reads no row of the mailbox, so an update or a delete finds no row (the read rule holds it first); the
    // write rule refuses it too. Both keep the row.
    let blocked = |result: Result<Row, DataError>, what: &str| {
        let error = result.expect_err(what);
        assert!(matches!(error, DataError::Rule | DataError::NotFound), "{what}: {error}");
    };
    let (eve, fay) = (fx.user(&fx.eve), fx.user(&fay_id));

    refused(eve.insert(MEMBERS, member_of(&test_id("ms-eve-cat"), &fx.cat)), "eve adds a member");
    blocked(eve.update(MEMBERS, &dan_row, row(&[("role", text("member"))]), None), "eve changes a member row");
    blocked(eve.delete(MEMBERS, &dan_row, None).map(|()| Row::new()), "eve deletes a member row");
    refused(eve.insert(ADDRESSES, address(&test_id("a-eve"), "eve-help")), "eve makes an address");
    blocked(eve.update(ADDRESSES, &fx.address_sales, row(&[("local_part", text("eve-sales"))]), None), "eve changes an address");
    blocked(eve.delete(ADDRESSES, &fx.address_sales, None).map(|()| Row::new()), "eve deletes an address");
    assert!(fx.system().get(MEMBERS, &test_id("ms-eve-cat")).expect("a read").is_none(), "eve added no member");
    assert_eq!(stored(&fx, MEMBERS, &dan_row, "role"), Some(text("reader")));
    assert!(fx.system().get(ADDRESSES, &test_id("a-eve")).expect("a read").is_none(), "eve made no address");
    assert_eq!(stored(&fx, ADDRESSES, &fx.address_sales, "local_part"), Some(text("sales")));

    passed(fay.insert(MEMBERS, member_of(&test_id("ms-fay-cat"), &fx.cat)), "fay adds a member");
    passed(fay.update(MEMBERS, &dan_row, row(&[("role", text("member"))]), None), "fay changes a member row");
    passed(fay.delete(MEMBERS, &dan_row, None), "fay deletes a member row");
    let made = test_id("a-fay");
    passed(fay.insert(ADDRESSES, address(&made, "fay-help")), "fay makes an address");
    passed(fay.update(ADDRESSES, &made, row(&[("local_part", text("fay-desk"))]), None), "fay changes it");
    passed(fay.delete(ADDRESSES, &made, None), "fay deletes it");
    assert!(fx.system().get(MEMBERS, &dan_row).expect("a read").is_none(), "fay deleted the member row");
}

/// SS4 (spec 9.1, A2): a reader reads the state of the mailbox and writes none of it. `cat` reads the state row, the
/// message and the folders; she sets no flag, moves no row, and makes, renames and deletes no folder. The twins: `bob` (a
/// member) does each write.
#[tokio::test]
async fn a_reader_reads_and_does_not_write() {
    let fx = fixture().await;
    let (cat, bob) = (fx.user(&fx.cat), fx.user(&fx.bob));
    assert_eq!(reads_shared(&fx, &cat), [true; 4], "cat reads the shared rows");
    refused(cat.update(STATES, &fx.state, row(&[("flagged", Value::Bool(true))]), None), "cat flags the row");
    refused(cat.update(STATES, &fx.state, row(&[("folder", text(&fx.archive))]), None), "cat moves the row");
    let folder = |id: &str| row(&[("id", text(id)), ("mailbox", text(&fx.support)), ("name", text(id))]);
    refused(cat.insert(FOLDERS, folder(&test_id("f-cat"))), "cat makes a folder");
    let made = test_id("f-bob");
    passed(bob.insert(FOLDERS, folder(&made)), "bob makes a folder");
    refused(cat.update(FOLDERS, &made, row(&[("name", text("Mine"))]), None), "cat renames it");
    refused(cat.delete(FOLDERS, &made, None), "cat deletes it");
    passed(
        bob.update(STATES, &fx.state, row(&[("flagged", Value::Bool(true)), ("folder", text(&fx.archive))]), None),
        "bob flags and moves",
    );
    passed(bob.update(FOLDERS, &made, row(&[("name", text("Mine"))]), None), "bob renames it");
    passed(bob.delete(FOLDERS, &made, None), "bob deletes it");
    assert_eq!(stored(&fx, STATES, &fx.state, "flagged"), Some(Value::Bool(true)));
}

/// D1 (owner decision: a draft is shared by the members of its mailbox): `ann`, a writer who is not the author of bob's
/// draft, reads the draft message and its state row, by id and by a find, and changes its flags and keywords.
#[tokio::test]
async fn a_writer_who_is_not_the_author_reads_and_changes_the_draft() {
    let fx = fixture().await;
    let ann = fx.user(&fx.ann);
    assert!(ann.get(MESSAGES, &fx.draft).expect("a read").is_some(), "ann reads the draft of bob");
    assert!(ann.get(STATES, &fx.draft_state).expect("a read").is_some(), "ann reads its state row");
    assert_eq!(found_ids(&ann, STATES), BTreeSet::from([fx.state.clone(), fx.draft_state.clone()]), "ann finds both state rows");
    assert_eq!(found_ids(&ann, MESSAGES), BTreeSet::from([fx.message.clone(), fx.draft.clone()]), "ann finds both messages");
    let set = row(&[("seen", Value::Bool(true)), ("flagged", Value::Bool(true)), ("keywords", text("work"))]);
    passed(ann.update(STATES, &fx.draft_state, set, None), "ann changes the flags and keywords of the draft");
    assert_eq!(stored(&fx, STATES, &fx.draft_state, "keywords"), Some(text("work")));
    assert_eq!(stored(&fx, STATES, &fx.draft_state, "flagged"), Some(Value::Bool(true)));
}

/// D1, the `member` role: `dan`, a direct `member` of `support` who is not the author, reads the draft's state row and
/// changes its flags. The twin of D2: the role `member` writes, the role `reader` does not.
#[tokio::test]
async fn a_member_who_is_not_the_author_changes_the_draft() {
    let fx = fixture().await;
    let member = row(&[("id", text(&test_id("m-dan"))), ("mailbox", text(&fx.support)), ("user", text(&fx.dan)), ("role", text("member"))]);
    fx.system().insert(MEMBERS, member).expect("dan is a member");
    let dan = fx.user(&fx.dan);
    assert!(dan.get(STATES, &fx.draft_state).expect("a read").is_some(), "dan reads the draft state");
    passed(dan.update(STATES, &fx.draft_state, row(&[("flagged", Value::Bool(true))]), None), "dan flags the draft");
    assert_eq!(stored(&fx, STATES, &fx.draft_state, "flagged"), Some(Value::Bool(true)));
}

/// D2: `cat`, a `reader` member, reads the draft message and its state row, and cannot change the state row. The twin:
/// `bob` (a writer) changes it.
#[tokio::test]
async fn a_reader_reads_the_draft_and_changes_nothing() {
    let fx = fixture().await;
    let cat = fx.user(&fx.cat);
    assert!(cat.get(MESSAGES, &fx.draft).expect("a read").is_some(), "cat reads the draft");
    assert!(cat.get(STATES, &fx.draft_state).expect("a read").is_some(), "cat reads its state row");
    refused(cat.update(STATES, &fx.draft_state, row(&[("seen", Value::Bool(true))]), None), "cat changes the draft state");
    assert_eq!(stored(&fx, STATES, &fx.draft_state, "seen"), Some(Value::Bool(false)));
    passed(fx.user(&fx.bob).update(STATES, &fx.draft_state, row(&[("seen", Value::Bool(true))]), None), "bob changes it");
}

/// D3: `eve`, a guest with a `member` row, and `dan`, who is not a member, read neither the draft nor its state row, by
/// id or by a find, and cannot change the state row. The twin is D1.
#[tokio::test]
async fn a_guest_member_and_a_stranger_read_no_draft() {
    let fx = fixture().await;
    for (name, id) in [("eve", &fx.eve), ("dan", &fx.dan)] {
        let data = fx.user(id);
        assert!(data.get(MESSAGES, &fx.draft).expect("a read").is_none(), "{name} reads no draft");
        assert!(data.get(STATES, &fx.draft_state).expect("a read").is_none(), "{name} reads no draft state");
        assert!(found_ids(&data, STATES).is_empty(), "{name} finds no state row");
        assert!(found_ids(&data, MESSAGES).is_empty(), "{name} finds no message");
        not_found(data.update(STATES, &fx.draft_state, row(&[("seen", Value::Bool(true))]), None), &format!("{name} changes it"));
    }
    assert_eq!(stored(&fx, STATES, &fx.draft_state, "seen"), Some(Value::Bool(false)));
}

/// D4 (SS6): a draft stays in Drafts until it is sent: no writer, the author or another, moves its state row (the field
/// rule of `folder`), also not to a folder of another mailbox. The twin: each sets a flag on it, and moves the shared row.
#[tokio::test]
async fn a_draft_keeps_its_folder() {
    let fx = fixture().await;
    for (name, id) in [("bob", &fx.bob), ("ann", &fx.ann)] {
        let data = fx.user(id);
        for (folder, to) in [(&fx.inbox, "Inbox"), (&fx.archive, "Archive"), (&fx.inbox_sales, "the Inbox of sales")] {
            refused(
                data.update(STATES, &fx.draft_state, row(&[("folder", text(folder))]), None),
                &format!("{name} moves the draft to {to}"),
            );
        }
        passed(data.update(STATES, &fx.draft_state, row(&[("flagged", Value::Bool(true))]), None), &format!("{name} flags the draft"));
        passed(data.update(STATES, &fx.state, row(&[("folder", text(&fx.archive))]), None), &format!("{name} moves the shared row"));
        passed(data.update(STATES, &fx.state, row(&[("folder", text(&fx.inbox))]), None), &format!("{name} moves it back"));
    }
    assert_eq!(stored(&fx, STATES, &fx.draft_state, "folder"), Some(text(&fx.drafts)));
}

/// D6: when the author's user row is purged (as a seed does), the draft and its state row stay (`sent_by` goes null),
/// and a writer still reads both and changes the state row.
#[tokio::test]
async fn a_draft_stays_when_its_author_is_purged() {
    let fx = fixture().await;
    fx.h.purge_user(&fx.bob).await;
    let message = fx.system().get(MESSAGES, &fx.draft).expect("a read").expect("the draft stays");
    assert_eq!(message.get("sent_by"), Some(&Value::Null), "the purge of the user cleared sent_by");
    assert!(fx.system().get(STATES, &fx.draft_state).expect("a read").is_some(), "the state row stays");
    let ann = fx.user(&fx.ann);
    assert!(ann.get(MESSAGES, &fx.draft).expect("a read").is_some(), "ann reads the draft");
    assert!(ann.get(STATES, &fx.draft_state).expect("a read").is_some(), "ann reads its state row");
    passed(ann.update(STATES, &fx.draft_state, row(&[("flagged", Value::Bool(true))]), None), "ann flags the draft");
}

/// D6b (core spec 6a; the reconciler deletes no draft): when the author is deleted, the user row stays in the state
/// "deleted", `sent_by` keeps its id, and the draft and its state row stay, shared: `ann`, a live writer, reads both and
/// changes the state row.
#[tokio::test]
async fn a_draft_stays_when_its_author_is_deleted() {
    let fx = fixture().await;
    fx.h.delete_user(&fx.bob).await;
    let message = fx.system().get(MESSAGES, &fx.draft).expect("a read").expect("the draft stays");
    assert_eq!(message.get("sent_by"), Some(&text(&fx.bob)), "the delete keeps sent_by");
    assert!(fx.system().get(STATES, &fx.draft_state).expect("a read").is_some(), "the state row stays");
    let ann = fx.user(&fx.ann);
    assert!(ann.get(MESSAGES, &fx.draft).expect("a read").is_some(), "ann reads the draft");
    assert!(ann.get(STATES, &fx.draft_state).expect("a read").is_some(), "ann reads its state row");
    passed(ann.update(STATES, &fx.draft_state, row(&[("flagged", Value::Bool(true))]), None), "ann flags the draft");
    assert_eq!(stored(&fx, STATES, &fx.draft_state, "flagged"), Some(Value::Bool(true)));
}

/// D8 (core spec 6a): the rule term of a user of mail (`aMailUser` in `schema.ts`) reads the empty role that the core
/// delete gives a deleted user. If core stops writing it, this test fails first.
#[tokio::test]
async fn a_deleted_user_has_the_empty_role() {
    let fx = fixture().await;
    let role = |id: &str| fx.system().get("users", id).expect("a read").expect("the user row").get("role").cloned();
    assert_eq!(role(&fx.dan), Some(text("member")), "the twin: a live user has its role");
    fx.h.delete_user(&fx.dan).await;
    let stored = fx.system().get("users", &fx.dan).expect("a read").expect("the row stays");
    assert_eq!(stored.get("deleted"), Some(&Value::Bool(true)), "the row is in the state deleted");
    assert_eq!(role(&fx.dan), Some(text("")), "the delete gives the empty role");
}

/// D9 (core spec 6a): a deleted user who keeps a direct `owner` row writes no `members` row of the mailbox. `dan` owns
/// `sales` by a direct row. The twin: before the delete, dan adds `cat` to `sales`. After the delete, the same insert
/// is refused: it needs no read, so only the `owner` test refuses it.
#[tokio::test]
async fn a_deleted_owner_writes_no_member_row() {
    let fx = fixture().await;
    let dan_row =
        row(&[("id", text(&test_id("m-dan-sales"))), ("mailbox", text(&fx.sales)), ("user", text(&fx.dan)), ("role", text("owner"))]);
    fx.system().insert(MEMBERS, dan_row).expect("dan owns sales");
    let cat_row =
        || row(&[("id", text(&test_id("m-cat-sales"))), ("mailbox", text(&fx.sales)), ("user", text(&fx.cat)), ("role", text("member"))]);
    passed(fx.as_stored(&fx.dan).insert(MEMBERS, cat_row()), "the twin: dan adds cat");
    fx.system().delete(MEMBERS, &test_id("m-cat-sales"), None).expect("the twin row goes");
    fx.h.delete_user(&fx.dan).await;
    refused(fx.as_stored(&fx.dan).insert(MEMBERS, cat_row()), "deleted dan adds cat");
    assert!(fx.system().get(MEMBERS, &test_id("m-cat-sales")).expect("a read").is_none(), "no row of cat");
}

/// D7 (core spec 6a): a deleted user keeps its direct `members` rows, but reads no draft and changes no state row of one.
/// `dan` has a direct `member` row of `support`, and `bob` is a member through `team`. The core delete takes bob's
/// `group_members` row; the test puts it back, so that the rules alone refuse a deleted user in a group too. Each handle
/// has the identity of the stored user row ([`Fx::as_stored`]). The twin: before the delete, each reads the draft's
/// message row and state row, and changes the state row.
#[tokio::test]
async fn a_deleted_member_reads_and_writes_no_draft() {
    let fx = fixture().await;
    let dan_row = test_id("m-dan");
    let member = row(&[("id", text(&dan_row)), ("mailbox", text(&fx.support)), ("user", text(&fx.dan)), ("role", text("member"))]);
    fx.system().insert(MEMBERS, member).expect("dan is a member of support");
    for (name, id) in [("dan", &fx.dan), ("bob", &fx.bob)] {
        let data = fx.as_stored(id);
        assert!(data.get(MESSAGES, &fx.draft).expect("a read").is_some(), "the twin: {name} reads the draft");
        assert!(data.get(STATES, &fx.draft_state).expect("a read").is_some(), "the twin: {name} reads its state row");
        passed(data.update(STATES, &fx.draft_state, row(&[("seen", Value::Bool(true))]), None), &format!("the twin: {name} changes it"));
        passed(data.update(STATES, &fx.draft_state, row(&[("seen", Value::Bool(false))]), None), &format!("the twin: {name} sets it back"));
    }
    fx.h.delete_user(&fx.dan).await;
    fx.h.delete_user(&fx.bob).await;
    assert!(fx.system().get(MEMBERS, &dan_row).expect("a read").is_some(), "the member row of dan stays");
    assert!(fx.system().get("group_members", &fx.team_bob).expect("a read").is_none(), "the core delete takes bob's group row");
    // Put the group row back with full authority: the rules alone must refuse a deleted user who is still in a group.
    fx.core_insert("group_members", &[("id", text(&fx.team_bob)), ("group_id", text(&fx.team)), ("user", text(&fx.bob))]);
    for (name, id) in [("dan", &fx.dan), ("bob", &fx.bob)] {
        let data = fx.as_stored(id);
        assert!(data.get(MESSAGES, &fx.draft).expect("a read").is_none(), "deleted {name} reads no draft");
        assert!(data.get(STATES, &fx.draft_state).expect("a read").is_none(), "deleted {name} reads no draft state");
        assert!(found_ids(&data, STATES).is_empty(), "deleted {name} finds no state row");
        assert!(found_ids(&data, MESSAGES).is_empty(), "deleted {name} finds no message");
        not_found(data.update(STATES, &fx.draft_state, row(&[("seen", Value::Bool(true))]), None), &format!("deleted {name} changes it"));
    }
    assert_eq!(stored(&fx, STATES, &fx.draft_state, "seen"), Some(Value::Bool(false)));
}

/// Writes, with `system()`, a `domain_groups` row of the domain and `team`, and gives its id.
fn insert_domain_group(fx: &Fx) -> String {
    let id = test_id("dg-team");
    let fields = row(&[("id", text(&id)), ("domain", text(&fx.domain)), ("group_id", text(&fx.team))]);
    fx.system().insert(DOMAIN_GROUPS, fields).expect("the domain group");
    id
}

/// Writes, with `system()`, an identity of `user` that sends as `address` of `mailbox`, and gives its id.
fn insert_identity(fx: &Fx, name: &str, user: &str, address: &str, mailbox: &str) -> String {
    let id = test_id(name);
    let fields = row(&[("id", text(&id)), ("user", text(user)), ("address", text(address)), ("mailbox", text(mailbox))]);
    fx.system().insert(IDENTITIES, fields).expect("the identity");
    id
}

/// The ids of all the rows of `collection`, as `system()` finds them.
fn all_ids(fx: &Fx, collection: &str) -> BTreeSet<String> {
    found_ids(&fx.system(), collection)
}

/// O7 (plan offboard, D6): a deleted user reads no identity, domain, domain group or address, and deletes no identity.
/// Core ends the sessions of a deleted user; the rules must hold also for a handle that survives, so the test uses the
/// identity of the stored user row ([`Fx::as_stored`]). The offboard step of the delete takes dan's identity; the test
/// puts it back with `system()`, so that the rules alone refuse it. The twin: before the delete, dan reads each.
#[tokio::test]
async fn a_deleted_user_reads_no_identity_domain_group_or_address() {
    let fx = fixture().await;
    let group = insert_domain_group(&fx);
    let identity = insert_identity(&fx, "i-dan", &fx.dan, &fx.address_support, &fx.support);
    let before = fx.as_stored(&fx.dan);
    assert_eq!(found_ids(&before, IDENTITIES), BTreeSet::from([identity.clone()]), "the twin: dan reads its identity");
    assert_eq!(found_ids(&before, DOMAINS), BTreeSet::from([fx.domain.clone()]), "the twin: dan reads the domain");
    assert_eq!(found_ids(&before, DOMAIN_GROUPS), BTreeSet::from([group.clone()]), "the twin: dan reads the domain group");
    assert_eq!(found_ids(&before, ADDRESSES), all_ids(&fx, ADDRESSES), "the twin: dan reads each address");
    drop(before);
    fx.h.delete_user(&fx.dan).await;
    assert!(fx.system().get(IDENTITIES, &identity).expect("a read").is_none(), "the offboard step takes the identity");
    insert_identity(&fx, "i-dan", &fx.dan, &fx.address_support, &fx.support);
    let data = fx.as_stored(&fx.dan);
    for collection in [IDENTITIES, DOMAINS, DOMAIN_GROUPS, ADDRESSES] {
        assert!(found_ids(&data, collection).is_empty(), "deleted dan finds no row of {collection}");
    }
    for (collection, id) in [(IDENTITIES, &identity), (DOMAINS, &fx.domain), (DOMAIN_GROUPS, &group), (ADDRESSES, &fx.address_support)] {
        assert!(data.get(collection, id).expect("a read").is_none(), "deleted dan reads no row of {collection} by id");
    }
    not_found(data.delete(IDENTITIES, &identity, None), "deleted dan deletes no identity");
    assert!(fx.system().get(IDENTITIES, &identity).expect("a read").is_some(), "the identity stays");
}

/// O7 (plan offboard, D6; no access change for live users): a member (`bob`) and a manager (`ann`) read the same sets
/// of identities, domains, domain groups and addresses as before the rule terms: each identity of their own, and all
/// rows of the shared lists. Each deletes its own identity.
#[tokio::test]
async fn a_live_user_reads_as_before() {
    let fx = fixture().await;
    insert_domain_group(&fx);
    let ann_identity = insert_identity(&fx, "i-ann", &fx.ann, &fx.address_sales, &fx.sales);
    let bob_identity = insert_identity(&fx, "i-bob", &fx.bob, &fx.address_sales, &fx.sales);
    for (name, id, identity) in [("ann", &fx.ann, &ann_identity), ("bob", &fx.bob, &bob_identity)] {
        let data = fx.user(id);
        assert_eq!(found_ids(&data, IDENTITIES), BTreeSet::from([identity.clone()]), "{name} reads its own identity only");
        for collection in [DOMAINS, DOMAIN_GROUPS, ADDRESSES] {
            assert_eq!(found_ids(&data, collection), all_ids(&fx, collection), "{name} reads each row of {collection}");
        }
        passed(data.delete(IDENTITIES, identity, None), &format!("{name} deletes its identity"));
        assert!(fx.system().get(IDENTITIES, identity).expect("a read").is_none(), "the identity of {name} goes");
    }
}

/// O7 (spec 11.3): a guest still reads no domain, domain group or address. The twin: `dan` reads each.
#[tokio::test]
async fn a_guest_reads_no_domain_group_or_address() {
    let fx = fixture().await;
    insert_domain_group(&fx);
    for collection in [DOMAINS, DOMAIN_GROUPS, ADDRESSES] {
        assert!(found_ids(&fx.user(&fx.eve), collection).is_empty(), "eve finds no row of {collection}");
        assert!(!found_ids(&fx.user(&fx.dan), collection).is_empty(), "the twin: dan finds rows of {collection}");
    }
}

/// Plan offboard, D6: a guest is no user of mail, so the term `aMailUser` of `identities.read` hides an identity of the
/// guest that the server wrote, by id and in a find. The twin: `bob`, a member, reads his own that the server wrote.
#[tokio::test]
async fn a_guest_reads_no_identity_that_the_server_wrote() {
    let fx = fixture().await;
    let identity = |id: &str, user: &str| {
        row(&[("id", text(id)), ("user", text(user)), ("address", text(&fx.address_support)), ("mailbox", text(&fx.support))])
    };
    let (of_eve, of_bob) = (test_id("id-eve-srv"), test_id("id-bob-srv"));
    fx.system().insert(IDENTITIES, identity(&of_eve, &fx.eve)).expect("an identity of eve that the server wrote");
    fx.system().insert(IDENTITIES, identity(&of_bob, &fx.bob)).expect("an identity of bob that the server wrote");
    let eve = fx.user(&fx.eve);
    assert!(eve.get(IDENTITIES, &of_eve).expect("a read").is_none(), "eve, a guest, reads her identity by id");
    assert!(found_ids(&eve, IDENTITIES).is_empty(), "eve, a guest, finds an identity");
    let bob = fx.user(&fx.bob);
    assert!(bob.get(IDENTITIES, &of_bob).expect("a read").is_some(), "the twin: bob reads his identity by id");
    assert!(found_ids(&bob, IDENTITIES).contains(&of_bob), "the twin: bob finds his identity");
}

/// SS7 (A2): a shared row stays out of Drafts and in its mailbox: `bob` cannot move it to Drafts or to the Inbox of
/// `sales` (of which he is a member). The twin: he moves it to Archive.
#[tokio::test]
async fn a_shared_row_stays_out_of_drafts_and_in_its_mailbox() {
    let fx = fixture().await;
    let bob = fx.user(&fx.bob);
    refused(bob.update(STATES, &fx.state, row(&[("folder", text(&fx.drafts))]), None), "a move to Drafts");
    refused(bob.update(STATES, &fx.state, row(&[("folder", text(&fx.inbox_sales))]), None), "a move to a folder of sales");
    passed(bob.update(STATES, &fx.state, row(&[("folder", text(&fx.archive))]), None), "a move to Archive");
    assert_eq!(stored(&fx, STATES, &fx.state, "folder"), Some(text(&fx.archive)));
}

/// SS8 (A2): only an empty folder is deleted, so a delete never takes a message from the other members. Neither `bob` nor
/// `ann` deletes a folder that holds the shared row. The twin: after `bob` moves the row out, he deletes it.
#[tokio::test]
async fn only_an_empty_folder_is_deleted() {
    let fx = fixture().await;
    let (bob, ann) = (fx.user(&fx.bob), fx.user(&fx.ann));
    let projects = test_id("f-projects");
    passed(bob.insert(FOLDERS, row(&[("id", text(&projects)), ("mailbox", text(&fx.support)), ("name", text("Projects"))])), "a folder");
    passed(bob.update(STATES, &fx.state, row(&[("folder", text(&projects))]), None), "bob files the row in it");
    refused(bob.delete(FOLDERS, &projects, None), "bob deletes a folder with a row");
    refused(ann.delete(FOLDERS, &projects, None), "ann deletes a folder with a row");
    assert!(fx.system().get(STATES, &fx.state).expect("a read").is_some(), "the row is kept");
    passed(bob.update(STATES, &fx.state, row(&[("folder", text(&fx.inbox))]), None), "bob moves the row out");
    passed(bob.delete(FOLDERS, &projects, None), "bob deletes the empty folder");
}

/// SS9 (A2): the server writes `message`, `mailbox`, `thread` and `received_at` of a state row. `bob` changes none of
/// them on the shared row, and does not give the draft a thread (a null `thread` marks a draft). The twin: he sets the
/// keywords.
#[tokio::test]
async fn the_server_fields_of_a_state_stay() {
    let fx = fixture().await;
    let bob = fx.user(&fx.bob);
    let other_thread = test_id("thread-2");
    fx.system().insert(THREADS, row(&[("id", text(&other_thread)), ("mailbox", text(&fx.support))])).expect("a second thread");
    for (field, value) in
        [("message", text(&fx.draft)), ("mailbox", text(&fx.sales)), ("thread", text(&other_thread)), ("received_at", Value::Int(AT + 1))]
    {
        refused(bob.update(STATES, &fx.state, row(&[(field, value)]), None), &format!("bob sets {field}"));
    }
    refused(bob.update(STATES, &fx.draft_state, row(&[("thread", text(&fx.thread))]), None), "bob gives the draft a thread");
    passed(bob.update(STATES, &fx.state, row(&[("keywords", text("work"))]), None), "bob sets the keywords");
    assert_eq!(stored(&fx, STATES, &fx.draft_state, "thread"), Some(Value::Null));
}

/// SS10 (A4): the watched scope columns of IMAP are `folder` (the real folders and Drafts) and `mailbox` (All Mail and
/// Starred) of `states`. A watch of both is stored; the old column `user_mailbox` is gone, so its watch is refused.
#[tokio::test]
async fn the_scope_columns_of_states_are_folder_and_mailbox() {
    let fx = fixture().await;
    let changes = fx.h.cx().changes().expect("the changes handle");
    let day = Duration::from_secs(24 * 3600);
    let refused = changes.watch(vec![(STATES.to_string(), "user_mailbox".to_string(), day)]).expect_err("user_mailbox");
    assert!(matches!(refused, WatchError::BadColumn { .. }), "{refused:?}");
    changes
        .watch(vec![(STATES.to_string(), "folder".to_string(), day), (STATES.to_string(), "mailbox".to_string(), day)])
        .expect("the watch of folder and mailbox");
    assert!(changes.horizon(STATES, "folder").expect("a read").is_some(), "the watch of folder is live");
    assert!(changes.horizon(STATES, "mailbox").expect("a read").is_some(), "the watch of mailbox is live");
}

/// SS11 (spec 11.3): a guest reads nothing of a mailbox, also with a `member` row: `eve` reads no mailbox, member, thread
/// or delivery row of `support`. The twin: `bob` reads each.
#[tokio::test]
async fn a_guest_reads_nothing_of_a_mailbox() {
    let fx = fixture().await;
    let (eve, bob) = (fx.user(&fx.eve), fx.user(&fx.bob));
    assert_eq!(reads_support(&fx, &eve), [false; 4], "eve reads none of support");
    for collection in [MAILBOXES, MEMBERS, THREADS, DELIVERIES] {
        assert!(found_ids(&eve, collection).is_empty(), "eve finds no row of {collection}");
        assert!(!found_ids(&bob, collection).is_empty(), "bob finds rows of {collection}");
    }
    assert_eq!(reads_support(&fx, &bob), [true; 4], "bob reads support");
}

/// SG1 (spec 11.3): a guest member reads no message, state, folder or `thread_states` row of the mailbox, by id or by a
/// find. The twin: `bob` reads each.
#[tokio::test]
async fn a_guest_member_reads_no_message_state_folder_or_thread_state() {
    let fx = fixture().await;
    let (eve, bob) = (fx.user(&fx.eve), fx.user(&fx.bob));
    assert_eq!(reads_shared(&fx, &eve), [false; 4], "eve reads no shared row");
    assert_eq!(reads_shared(&fx, &bob), [true; 4], "bob reads the shared rows");
    for collection in [MESSAGES, STATES, FOLDERS, THREAD_STATES] {
        assert!(found_ids(&eve, collection).is_empty(), "eve finds no row of {collection}");
        assert!(!found_ids(&bob, collection).is_empty(), "bob finds rows of {collection}");
    }
}

/// SR-leave: a member who leaves reads no state of the mailbox. `bob` (through `team`) and `cat` (a direct row) read the
/// shared state row and the `thread_states` row; after `bob` leaves `team` and the row of `cat` is deleted, neither reads
/// either row, by id or by a find.
#[tokio::test]
async fn a_member_who_leaves_reads_no_state() {
    let fx = fixture().await;
    let (bob, cat) = (fx.user(&fx.bob), fx.user(&fx.cat));
    for (name, data) in [("bob", &bob), ("cat", &cat)] {
        assert!(data.get(STATES, &fx.state).expect("a read").is_some(), "{name} reads the state before");
        assert!(data.get(THREAD_STATES, &fx.thread_state).expect("a read").is_some(), "{name} reads the thread state before");
    }
    let group_members = CollectionName::parse("group_members").expect("core");
    fx.h.database()
        .write_as(&Authority::Full, vec![Op::Delete { collection: group_members, id: fx.team_bob.as_str().into() }])
        .expect("bob leaves team");
    fx.system().delete(MEMBERS, &fx.member_cat, None).expect("the row of cat goes");
    for (name, data) in [("bob", &bob), ("cat", &cat)] {
        assert!(data.get(STATES, &fx.state).expect("a read").is_none(), "{name} reads no state after");
        assert!(data.get(THREAD_STATES, &fx.thread_state).expect("a read").is_none(), "{name} reads no thread state after");
        assert!(found_ids(data, STATES).is_empty(), "{name} finds no state after");
        assert!(found_ids(data, THREAD_STATES).is_empty(), "{name} finds no thread state after");
    }
}

/// The rules of the `mailproto` collections in the schema of a harness, by (collection, rule name).
fn package_rules(h: &MailHarness) -> (Arc<ferrobase_data::Schema>, Vec<(CollectionName, &'static str, RowRule)>) {
    let schema = h.database().schema();
    let mut rules = Vec::new();
    for (name, collection) in &schema.collections {
        if !name.to_string().starts_with("mailproto/") {
            continue;
        }
        let set = &collection.rules;
        for (rule, value) in [("read", &set.read), ("create", &set.create), ("update", &set.update), ("delete", &set.delete)] {
            if let Some(value) = value {
                rules.push((name.clone(), rule, value.clone()));
            }
        }
    }
    (schema, rules)
}

/// Each `exists` node of a tree.
fn exists_nodes(tree: &RuleTree) -> Vec<&ferrobase_data::Exists> {
    match tree {
        RuleTree::Condition(_) | RuleTree::AuditTarget => Vec::new(),
        RuleTree::Exists(exists) => vec![exists],
        RuleTree::And(items) | RuleTree::Or(items) => items.iter().flat_map(exists_nodes).collect(),
        RuleTree::Not(inner) => exists_nodes(inner),
    }
}

/// The `exists` nodes of a rule; none for a pure rule.
fn nodes_of(rule: &RowRule) -> Vec<&ferrobase_data::Exists> {
    match rule {
        RowRule::Pure(_) => Vec::new(),
        RowRule::WithExists(tree) => exists_nodes(tree),
    }
}

/// True when the field `name` of `fields` can hold null (`id` never does).
fn can_be_null(fields: &BTreeMap<String, Field>, name: &str) -> bool {
    name != "id" && fields.get(name).is_none_or(Field::nullable)
}

/// T-S2a (A2; the header of `schema.ts`): in each pair of each `exists` of each rule, one side cannot be null, so that
/// null never matches null (a pair is null-safe). The list of pairs is not empty.
#[tokio::test]
async fn each_exists_pair_has_a_side_that_is_not_null() {
    let h = MailHarness::start(&[]).await;
    let (schema, rules) = package_rules(&h);
    let fields_of = |name: &CollectionName| &schema.collections.get(name).unwrap_or_else(|| panic!("the collection {name}")).fields;
    let users = CollectionName::parse("users").expect("users");
    let operand_can_be_null = |own: &CollectionName, operand: &Operand| match operand {
        Operand::Field(name) => can_be_null(fields_of(own), name),
        Operand::User(UserValue::Id) => false,
        Operand::User(UserValue::Role) => can_be_null(fields_of(&users), "role"),
        Operand::Value(value) => matches!(value, Scalar::Null),
    };
    let mut pairs = 0;
    for (own, rule, value) in &rules {
        for exists in nodes_of(value) {
            let other = fields_of(&exists.collection);
            for (field, operand) in &exists.pairs {
                pairs += 1;
                let what = format!("{own}.{rule}: {}.{field} = {operand:?}", exists.collection);
                assert!(!(can_be_null(other, field) && operand_can_be_null(own, operand)), "both sides can be null: {what}");
            }
            let Some(through) = &exists.through else { continue };
            let join = &through.collection;
            for (field, operand) in &through.pairs {
                pairs += 1;
                let what = format!("{own}.{rule}: through {join}.{field} = {operand:?}");
                let side = match operand {
                    ThroughOperand::Other(name) => can_be_null(other, name),
                    ThroughOperand::Operand(operand) => operand_can_be_null(own, operand),
                };
                assert!(!(can_be_null(fields_of(join), field) && side), "both sides can be null: {what}");
            }
        }
    }
    assert!(pairs > 0, "the rules have pairs");
}

/// T-S2b (A2, ruling 49): the cost of each rule in `exists` (a join step counts 2) is at most 8, and is the cost of the
/// table of task S2: `member` 3, `writer` 6, `states.update` and `folders.update` at 8 of 8.
#[tokio::test]
async fn each_rule_is_at_most_8_exists() {
    let h = MailHarness::start(&[]).await;
    let (_, rules) = package_rules(&h);
    let costs: BTreeMap<String, usize> = rules
        .iter()
        .map(|(name, rule, value)| {
            let cost = nodes_of(value).iter().map(|exists| if exists.through.is_some() { 2 } else { 1 }).sum();
            (format!("{name}.{rule}"), cost)
        })
        .collect();
    assert!(!costs.is_empty(), "the package has rules");
    let over: Vec<_> = costs.iter().filter(|(_, cost)| **cost > ferrobase_data::MAX_EXISTS).collect();
    assert!(over.is_empty(), "rules over {}: {over:?}", ferrobase_data::MAX_EXISTS);
    let expected: BTreeMap<String, usize> = [
        ("addresses.create", 5),
        // G226 (ruling 21): one `exists` over the messages that name the address.
        ("addresses.delete", 5),
        ("addresses.read", 0),
        ("addresses.update", 5),
        ("deliveries.read", 3),
        ("domain_groups.create", 0),
        ("domain_groups.delete", 0),
        ("domain_groups.read", 0),
        ("domain_groups.update", 0),
        ("domains.create", 0),
        // G226 (ruling 23): an `exists` over the addresses with a join step on the messages.
        ("domains.delete", 2),
        ("domains.read", 0),
        ("domains.update", 0),
        ("folders.create", 6),
        ("folders.delete", 7),
        ("folders.read", 3),
        ("folders.update", 8),
        ("identities.create", 7),
        ("identities.delete", 0),
        ("identities.read", 0),
        ("identities.update", 7),
        ("mailboxes.create", 0),
        ("mailboxes.delete", 0),
        ("mailboxes.read", 3),
        ("mailboxes.update", 0),
        ("members.create", 3),
        ("members.delete", 3),
        ("members.read", 4),
        ("members.update", 7),
        ("messages.read", 3),
        ("profiles.read", 0),
        ("profiles.update", 1),
        ("states.delete", 6),
        ("states.read", 3),
        ("states.update", 8),
        ("thread_states.read", 3),
        ("threads.read", 3),
    ]
    .into_iter()
    .map(|(name, cost)| (format!("mailproto/{name}"), cost))
    .collect();
    assert_eq!(costs, expected, "the cost table of task S2");
}

/// S2 review F5 (b): a client never changes or deletes a `thread_states` row and never deletes a message (only the
/// server does). The owner `ann` reads each row (the twin of each refusal), and the server write passes.
#[tokio::test]
async fn a_client_writes_no_summary_and_deletes_no_message() {
    let fx = fixture().await;
    let ann = fx.user(&fx.ann);
    assert!(ann.get(THREAD_STATES, &fx.thread_state).expect("a read").is_some(), "ann reads the summary");
    assert!(ann.get(MESSAGES, &fx.message).expect("a read").is_some(), "ann reads the message");
    refused(ann.update(THREAD_STATES, &fx.thread_state, row(&[("unread", Value::Int(0))]), None), "ann changes the summary");
    refused(ann.delete(THREAD_STATES, &fx.thread_state, None), "ann deletes the summary");
    refused(ann.delete(MESSAGES, &fx.message, None), "ann deletes the message");
    assert_eq!(stored(&fx, THREAD_STATES, &fx.thread_state, "unread"), Some(Value::Int(1)));
    passed(fx.system().update(THREAD_STATES, &fx.thread_state, row(&[("unread", Value::Int(0))]), None), "the server changes it");
    passed(fx.system().delete(MESSAGES, &fx.message, None), "the server deletes the message");
}

/// D2, the author's case: an author who becomes a `reader` reads the draft as each reader does, and changes it no more.
/// The twin: before the change of role he flags it.
#[tokio::test]
async fn a_reader_author_reads_the_draft_and_changes_nothing() {
    let fx = fixture().await;
    let bob = fx.user(&fx.bob);
    passed(bob.update(STATES, &fx.draft_state, row(&[("flagged", Value::Bool(true))]), None), "bob flags his draft");
    fx.system().update(MEMBERS, &test_id("m-team"), row(&[("role", text("reader"))]), None).expect("team is a reader now");
    assert!(bob.get(MESSAGES, &fx.draft).expect("a read").is_some(), "bob reads his draft");
    assert!(bob.get(STATES, &fx.draft_state).expect("a read").is_some(), "bob reads the state of his draft");
    refused(bob.update(STATES, &fx.draft_state, row(&[("flagged", Value::Bool(false))]), None), "a reader unflags the draft");
    refused(bob.update(STATES, &fx.state, row(&[("flagged", Value::Bool(true))]), None), "a reader flags the shared row");
    assert_eq!(stored(&fx, STATES, &fx.draft_state, "flagged"), Some(Value::Bool(true)));
}

/// G221-7 (ruling 16, a guard): the subject and the senders of a thread have the read rule of the thread row. A manager
/// with no `members` row (`mia`), a guest with a `members` row (`eve`) and a user with no `members` row (`dan`) read
/// neither field, by id or by a filter on the field. The twin: `cat`, a reader of `support`, reads both.
#[tokio::test]
async fn a_manager_reads_no_thread_subject_or_sender() {
    let fx = fixture().await;
    let senders = serde_json::json!([{"address": "ann@example.test", "name": "Ann"}]);
    let set = row(&[("latest_subject", text("Secret plan")), ("senders", Value::Json(senders.clone()))]);
    fx.system().update(THREADS, &fx.thread, set, None).expect("the server writes the list fields");
    let by_subject = ferrobase_data::Expr::Eq(
        Box::new(ferrobase_data::Expr::Field("latest_subject".into())),
        Box::new(ferrobase_data::Expr::Value(Scalar::Text("Secret plan".into()))),
    );
    let mia_id = fx.h.make_user("mia", "admin");
    // The positive control: mia is a manager (she reads the shared mailbox `support` with no `members` row), so the
    // refusals below test the thread rule and not a harness that gave her no manager role.
    let mia = fx.user(&mia_id);
    assert!(mia.get(MAILBOXES, &fx.support).expect("a read").is_some(), "mia, a manager, reads the shared mailbox");
    for (name, id) in [("mia", &mia_id), ("eve", &fx.eve), ("dan", &fx.dan)] {
        let data = fx.user(id);
        assert!(data.get(THREADS, &fx.thread).expect("a read").is_none(), "{name} reads no thread row");
        let found = data.find(THREADS, Some(&by_subject), &[], None).expect("a find");
        assert!(found.is_empty(), "{name} finds no thread by its subject: {found:?}");
    }

    let cat = fx.user(&fx.cat);
    let thread = cat.get(THREADS, &fx.thread).expect("a read").expect("cat reads the thread");
    assert_eq!(thread.get("latest_subject"), Some(&text("Secret plan")));
    assert_eq!(serde_json::to_value(thread.get("senders")).expect("the JSON of the senders"), senders);
    let found = cat.find(THREADS, Some(&by_subject), &[], None).expect("a find");
    assert_eq!(found.len(), 1, "cat finds the thread by its subject");
}

/// Writes, with `system()`, the address `local`@ of the domain `domain` on `mailbox` with `source` and `closed`, and gives
/// its id.
fn insert_address(fx: &Fx, local: &str, domain: &str, mailbox: &str, source: &str, closed: bool) -> String {
    let id = test_id(&format!("a-{local}"));
    let fields = row(&[
        ("id", text(&id)),
        ("local_part", text(local)),
        ("domain", text(domain)),
        ("mailbox", text(mailbox)),
        ("source", text(source)),
        ("closed", Value::Bool(closed)),
    ]);
    fx.system().insert(ADDRESSES, fields).expect("the address");
    id
}

/// Makes `fay` (a member, not a manager) an owner of `support`, and gives her id.
fn fay_owns_support(fx: &Fx) -> String {
    let fay = fx.h.make_user("fay", "member");
    let owner = row(&[("id", text(&test_id("m-fay"))), ("mailbox", text(&fx.support)), ("user", text(&fay)), ("role", text("owner"))]);
    fx.system().insert(MEMBERS, owner).expect("fay is an owner of support");
    fay
}

/// G226 (rulings 21 and 22 of the mail-gaps plan): "remove address" of a client is the update `{closed: true}`, which
/// changes no message; a delete of an address that a message names is refused, and a delete of an address that no
/// message names passes. A manager (`ann`) and a shared owner (`fay`) close and reopen a `manual` address; a reader
/// (`cat`) does not, and nobody closes a `rule` address.
#[tokio::test]
async fn a_client_closes_an_address_and_deletes_only_an_unnamed_one() {
    let fx = fixture().await;
    let named = insert_address(&fx, "named", &fx.domain, &fx.support, "manual", false);
    let unnamed = insert_address(&fx, "unnamed", &fx.domain, &fx.support, "manual", false);
    let by_rule = insert_address(&fx, "byrule", &fx.domain, &fx.support, "rule", false);
    fx.system().update(MESSAGES, &fx.message, row(&[("delivered_to", text(&named))]), None).expect("the message names the address");
    let version = stored(&fx, MESSAGES, &fx.message, "_version");
    let fay_id = fay_owns_support(&fx);
    let (ann, fay, cat) = (fx.user(&fx.ann), fx.user(&fay_id), fx.user(&fx.cat));
    let close = |closed: bool| row(&[("closed", Value::Bool(closed))]);
    passed(ann.update(ADDRESSES, &named, close(true), None), "ann closes the named address");
    assert_eq!(stored(&fx, ADDRESSES, &named, "closed"), Some(Value::Bool(true)));
    assert_eq!(stored(&fx, MESSAGES, &fx.message, "_version"), version, "the close changes no message");
    assert_eq!(stored(&fx, MESSAGES, &fx.message, "delivered_to"), Some(text(&named)));
    refused(ann.delete(ADDRESSES, &named, None), "ann deletes an address that a message names");
    passed(ann.delete(ADDRESSES, &unnamed, None), "ann deletes an address that no message names");
    passed(ann.update(ADDRESSES, &named, close(false), None), "ann reopens the address");
    assert_eq!(stored(&fx, ADDRESSES, &named, "closed"), Some(Value::Bool(false)));
    passed(fay.update(ADDRESSES, &fx.address_support, close(true), None), "fay, a shared owner, closes an address of support");
    refused(cat.update(ADDRESSES, &named, close(true), None), "cat, a reader, closes an address");
    refused(ann.update(ADDRESSES, &by_rule, close(true), None), "ann closes a rule address");
    assert_eq!(stored(&fx, MESSAGES, &fx.message, "_version"), version, "no message changed");
}

/// G226 (ruling 23): a domain delete is refused while a message names an address of the domain; a domain whose
/// addresses no message names deletes, with its addresses.
#[tokio::test]
async fn a_domain_that_mail_names_is_not_deleted() {
    let fx = fixture().await;
    let system = fx.system();
    let (d2, d3) = (test_id("dom-2"), test_id("dom-3"));
    for (id, name) in [(&d2, "two.test"), (&d3, "three.test")] {
        system.insert(DOMAINS, row(&[("id", text(id)), ("name", text(name)), ("status", text("active"))])).expect("a domain");
    }
    let a2 = insert_address(&fx, "two", &d2, &fx.support, "manual", false);
    insert_address(&fx, "three", &d3, &fx.support, "manual", false);
    system.update(MESSAGES, &fx.message, row(&[("delivered_to", text(&a2))]), None).expect("the message names a2");
    let ann = fx.user(&fx.ann);
    refused(ann.delete(DOMAINS, &d2, None), "ann deletes a domain that mail names");
    assert!(system.get(ADDRESSES, &a2).expect("a read").is_some(), "a2 stays");
    passed(ann.delete(DOMAINS, &d3, None), "ann deletes a domain that no mail names");
    let by_domain = ferrobase_data::Expr::Eq(
        Box::new(ferrobase_data::Expr::Field("domain".into())),
        Box::new(ferrobase_data::Expr::Value(Scalar::Text(d3.clone()))),
    );
    assert!(system.find(ADDRESSES, Some(&by_domain), &[], None).expect("a find").is_empty(), "the addresses of d3 go");
}

/// G226 (ruling 22): no user makes an identity on a closed address. The twin: bob makes one on an open address.
#[tokio::test]
async fn no_new_identity_on_a_closed_address() {
    let fx = fixture().await;
    let closed = insert_address(&fx, "gone", &fx.domain, &fx.support, "manual", true);
    let identity = |id: &str, address: &str| {
        row(&[("id", text(id)), ("user", text(&fx.bob)), ("address", text(address)), ("mailbox", text(&fx.support))])
    };
    let bob = fx.user(&fx.bob);
    refused(bob.insert(IDENTITIES, identity(&test_id("id-gone"), &closed)), "bob makes an identity on a closed address");
    passed(bob.insert(IDENTITIES, identity(&test_id("id-open"), &fx.address_support)), "bob makes one on an open address");
}
