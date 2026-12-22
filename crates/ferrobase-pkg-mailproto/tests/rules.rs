//! The rules of the collections of `mailproto` (plan mail-2, Task 3; spec 9.1 and 9.2; rulings 7-11, 49, 53 and 54). Each
//! test starts a `MailHarness` with the fixture of this file: the users `ann` (admin, a manager), `bob`, `cat`, `dan`
//! (members) and `eve` (a guest); the core group `team` with `bob`; a shared mailbox `support` with `ann` an owner (a
//! direct row), `team` a member (a group row) and `cat` a reader (a direct row); a shared mailbox `sales` of which `ann`
//! is an owner and `bob` a member; one message of `support` with its thread, its delivery, and a state row and an inbox
//! for each member of `support`. The fixture rows are written with `system()`.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Each "refused" case has a twin that passes.
use std::collections::BTreeMap;

use ferrobase_data::{Authority, CollectionName, Op, Row, Value, test_id};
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
    /// The `members` rows of `support`: `ann` (owner), `team` (member), `cat` (reader).
    member_ann: String,
    member_cat: String,
    address_support: String,
    address_sales: String,
    thread: String,
    message: String,
    delivery: String,
    /// The inbox of each user of `support`, by user id.
    inbox: BTreeMap<String, String>,
    /// The archive of `bob` in `support`.
    archive_bob: String,
    /// The state row of each user of `support`, by user id.
    state: BTreeMap<String, String>,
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

    /// Stores `bytes` as a file of the package and gives its id.
    async fn put_file(&self, bytes: &'static [u8]) -> String {
        let files = self.h.cx().files().expect("the files service");
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        tx.send(Ok(bytes::Bytes::from_static(bytes))).await.expect("the body");
        drop(tx);
        files.put(None, "message.eml", Some("message/rfc822"), rx, None).await.expect("the file").id
    }

    /// The fields of a message of `support` with the raw file `raw`.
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
    let mut fx = Fx {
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
        inbox: BTreeMap::new(),
        archive_bob: test_id("arch-bob"),
        state: BTreeMap::new(),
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
    insert(MEMBERS, &[("id", text(&test_id("ms-ann"))), ("mailbox", text(&fx.sales)), ("user", text(&fx.ann)), ("role", text("owner"))]);
    insert(MEMBERS, &[("id", text(&test_id("ms-bob"))), ("mailbox", text(&fx.sales)), ("user", text(&fx.bob)), ("role", text("member"))]);
    for (id, local, mailbox) in [(&fx.address_support, "support", &fx.support), (&fx.address_sales, "sales", &fx.sales)] {
        insert(ADDRESSES, &[("id", text(id)), ("local_part", text(local)), ("domain", text(&fx.domain)), ("mailbox", text(mailbox))]);
    }
    insert(THREADS, &[("id", text(&fx.thread)), ("mailbox", text(&fx.support)), ("subject", text("hello")), ("latest_at", Value::Int(AT))]);
    let raw = fx.put_file(b"Subject: hello\r\n\r\n").await;
    let message = fx.message_row(&fx.message, &raw);
    system.insert(MESSAGES, message).expect("the message");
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
    for (name, user) in [("ann", fx.ann.clone()), ("bob", fx.bob.clone()), ("cat", fx.cat.clone())] {
        let (inbox, state) = (test_id(&format!("in-{name}")), test_id(&format!("st-{name}")));
        insert(
            FOLDERS,
            &[
                ("id", text(&inbox)),
                ("user", text(&user)),
                ("mailbox", text(&fx.support)),
                ("name", text("Inbox")),
                ("special", text("inbox")),
            ],
        );
        insert(
            STATES,
            &[
                ("id", text(&state)),
                ("message", text(&fx.message)),
                ("user", text(&user)),
                ("mailbox", text(&fx.support)),
                ("thread", text(&fx.thread)),
                ("folder", text(&inbox)),
                ("user_mailbox", text(&format!("{user}:{}", fx.support))),
                ("received_at", Value::Int(AT)),
            ],
        );
        fx.inbox.insert(user.clone(), inbox);
        fx.state.insert(user, state);
    }
    insert(
        FOLDERS,
        &[
            ("id", text(&fx.archive_bob)),
            ("user", text(&fx.bob)),
            ("mailbox", text(&fx.support)),
            ("name", text("Archive")),
            ("special", text("archive")),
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

fn refused<T: std::fmt::Debug>(result: Result<T, DataError>, what: &str) {
    assert_eq!(result.expect_err(what), DataError::Rule, "{what}");
}

fn passed<T>(result: Result<T, DataError>, what: &str) {
    if let Err(error) = result {
        panic!("{what}: {error}");
    }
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
    assert_eq!(members.len(), 3, "cat reads the three member rows of support: {members:?}");

    let domains = fx.user(&fx.eve).find(DOMAINS, None, &[], None).expect("a find");
    assert!(domains.is_empty(), "a guest reads no domain: {domains:?}");
    let domains = fx.user(&fx.dan).find(DOMAINS, None, &[], None).expect("a find");
    assert_eq!(domains.len(), 1, "a member reads the domain");
    let addresses = fx.user(&fx.eve).find(ADDRESSES, None, &[], None).expect("a find");
    assert!(addresses.is_empty(), "a guest reads no address: {addresses:?}");
    assert!(fx.user(&fx.eve).get(ADDRESSES, &fx.address_support).expect("a read").is_none(), "a guest reads no address by id");
    let addresses = fx.user(&fx.dan).find(ADDRESSES, None, &[], None).expect("a find");
    let ids: std::collections::BTreeSet<_> = addresses
        .iter()
        .filter_map(|address| match address.get("id") {
            Some(Value::Text(id)) => Some(id.clone()),
            _ => None,
        })
        .collect();
    let expected = std::collections::BTreeSet::from([fx.address_support.clone(), fx.address_sales.clone()]);
    assert_eq!(ids, expected, "a member reads each address");
    assert!(fx.user(&fx.dan).get(ADDRESSES, &fx.address_support).expect("a read").is_some(), "a member reads an address by id");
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

/// R3: a state row is its user's own. `bob` sets `seen` on his row, and not on `cat`'s (which he cannot read). He moves his
/// row to his own archive, and not to a folder of `cat`. He cannot change the `message` of his row.
#[tokio::test]
async fn states_are_the_users_own() {
    let fx = fixture().await;
    let bob = fx.user(&fx.bob);
    let (own, cats) = (&fx.state[&fx.bob], &fx.state[&fx.cat]);
    passed(bob.update(STATES, own, row(&[("seen", Value::Bool(true))]), None), "bob sets seen on his row");
    assert_eq!(bob.update(STATES, cats, row(&[("seen", Value::Bool(true))]), None).expect_err("cat's row"), DataError::NotFound);
    refused(bob.update(STATES, own, row(&[("folder", text(&fx.inbox[&fx.cat]))]), None), "a folder of cat");
    passed(bob.update(STATES, own, row(&[("folder", text(&fx.archive_bob))]), None), "his own archive");
    refused(bob.update(STATES, own, row(&[("message", text(&test_id("other")))]), None), "the message of his row");
    let stored = fx.system().get(STATES, own).expect("a read").expect("the row");
    assert_eq!(stored.get("folder"), Some(&text(&fx.archive_bob)));
    assert_eq!(stored.get("message"), Some(&text(&fx.message)));
}

/// R4: a reader cannot change the mailbox data: `cat` cannot set the display name of `support` or add a member; she can
/// change the flags of her own state row. The twins: `ann` (a manager) sets the display name and adds a member.
#[tokio::test]
async fn a_reader_cannot_change_the_mailbox() {
    let fx = fixture().await;
    let cat = fx.user(&fx.cat);
    refused(cat.update(MAILBOXES, &fx.support, row(&[("display_name", text("Help"))]), None), "cat sets the display name");
    let new_member = |id: &str| row(&[("id", text(id)), ("mailbox", text(&fx.support)), ("user", text(&fx.dan)), ("role", text("member"))]);
    refused(cat.insert(MEMBERS, new_member(&test_id("m-dan-1"))), "cat adds a member");
    passed(cat.update(STATES, &fx.state[&fx.cat], row(&[("flagged", Value::Bool(true))]), None), "cat flags her row");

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

/// R7 (fact B5): no client inserts a message, a thread, a thread state, a delivery or a state row (no create rule).
/// `system()` inserts a message with a `raw` file id, and the write attaches the file to the row. A relation to the core
/// `user_groups` is accepted.
#[tokio::test]
async fn server_fields_and_files() {
    let fx = fixture().await;
    let ann = fx.user(&fx.ann);
    let raw = fx.put_file(b"Subject: again\r\n\r\n").await;
    refused(ann.insert(MESSAGES, fx.message_row(&test_id("msg-ann"), &raw)), "a client message");
    refused(ann.insert(THREADS, row(&[("id", text(&test_id("th-ann"))), ("mailbox", text(&fx.support))])), "a client thread");
    refused(
        ann.insert(
            THREAD_STATES,
            row(&[("id", text(&test_id("ts-ann"))), ("thread", text(&fx.thread)), ("user", text(&fx.ann)), ("mailbox", text(&fx.support))]),
        ),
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
    let own_state = fx.system().get(STATES, &fx.state[&fx.ann]).expect("a read").expect("the row");
    let mut state = own_state.clone();
    state.insert("id".into(), text(&test_id("st-ann-2")));
    state.retain(|key, _| !key.starts_with('_'));
    refused(ann.delete(STATES, &fx.state[&fx.ann], None), "a client delete of a state row");
    fx.system().delete(STATES, &fx.state[&fx.ann], None).expect("the server deletes the row");
    refused(ann.insert(STATES, state), "a client state");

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

/// R10: a folder and a profile are their user's own. A member makes, renames and deletes a folder with no special name in
/// a mailbox of which it is a member; a special folder is the server's; a user who is not a member makes no folder there.
/// A user sets `notify` and a default identity of their own; only a manager sets `email_name`; another user reads no
/// profile of the user.
#[tokio::test]
async fn folders_and_profiles_are_the_users_own() {
    let fx = fixture().await;
    let (bob, cat, dan) = (fx.user(&fx.bob), fx.user(&fx.cat), fx.user(&fx.dan));
    let folder = |id: &str, user: &str, special: Option<&str>| {
        row(&[
            ("id", text(id)),
            ("user", text(user)),
            ("mailbox", text(&fx.support)),
            ("name", text(id)),
            ("special", special.map_or(Value::Null, text)),
        ])
    };
    let own = test_id("f-bob");
    passed(bob.insert(FOLDERS, folder(&own, &fx.bob, None)), "bob makes a folder");
    refused(bob.insert(FOLDERS, folder(&test_id("f-bob-t"), &fx.bob, Some("trash"))), "bob makes a special folder");
    refused(bob.insert(FOLDERS, folder(&test_id("f-bob-c"), &fx.cat, None)), "bob makes a folder of cat");
    refused(dan.insert(FOLDERS, folder(&test_id("f-dan"), &fx.dan, None)), "dan is no member of support");
    passed(bob.update(FOLDERS, &own, row(&[("name", text("Projects")), ("subscribed", Value::Bool(false))]), None), "bob renames it");
    refused(bob.update(FOLDERS, &own, row(&[("special", text("junk"))]), None), "bob makes it special");
    refused(bob.update(FOLDERS, &fx.archive_bob, row(&[("name", text("Old"))]), None), "bob renames his archive");
    refused(bob.delete(FOLDERS, &fx.archive_bob, None), "bob deletes his archive");
    assert_eq!(cat.delete(FOLDERS, &own, None).expect_err("cat cannot read it"), DataError::NotFound);
    passed(bob.delete(FOLDERS, &own, None), "bob deletes his folder");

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
/// a folder that holds his state to `sales`, of which he is a member. The twins: he renames that folder, and he moves an
/// empty folder to `sales`.
#[tokio::test]
async fn a_folder_with_states_keeps_its_mailbox() {
    let fx = fixture().await;
    let bob = fx.user(&fx.bob);
    let folder = |id: &str| row(&[("id", text(id)), ("user", text(&fx.bob)), ("mailbox", text(&fx.support)), ("name", text(id))]);
    let (full, empty) = (test_id("f-full"), test_id("f-empty"));
    passed(bob.insert(FOLDERS, folder(&full)), "bob makes a folder");
    passed(bob.insert(FOLDERS, folder(&empty)), "bob makes a second folder");
    passed(bob.update(STATES, &fx.state[&fx.bob], row(&[("folder", text(&full))]), None), "bob files his state in it");
    refused(bob.update(FOLDERS, &full, row(&[("mailbox", text(&fx.sales))]), None), "a folder with a state moves to sales");
    passed(bob.update(FOLDERS, &full, row(&[("name", text("Projects"))]), None), "bob renames the folder with a state");
    passed(bob.update(FOLDERS, &empty, row(&[("mailbox", text(&fx.sales))]), None), "an empty folder moves to sales");
    let stored = fx.system().get(FOLDERS, &full).expect("a read").expect("the row");
    assert_eq!(stored.get("mailbox"), Some(&text(&fx.support)));
    assert_eq!(stored.get("name"), Some(&text("Projects")));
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
    let stored = system.get(ADDRESSES, &own).expect("a read").expect("the row");
    assert_eq!(stored.get("local_part"), Some(&text("helpdesk")));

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
    let stored = system.get(ADDRESSES, &fx.address_support).expect("a read").expect("the row");
    assert_eq!(stored.get("mailbox"), Some(&text(&fx.support)));
    assert_eq!(stored.get("local_part"), Some(&text("helpdesk")));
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
    let stored = fx.system().get(MAILBOXES, &made).expect("a read").expect("the row");
    assert_eq!(stored.get("kind"), Some(&text("shared")));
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
    let stored = fx.system().get(MEMBERS, &fx.member_cat).expect("a read").expect("the row");
    assert_eq!(stored.get("mailbox"), Some(&text(&fx.support)));
    assert_eq!(stored.get("role"), Some(&text("member")));
}
