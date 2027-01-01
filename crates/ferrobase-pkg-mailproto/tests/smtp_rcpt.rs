//! The recipients at RCPT (plan mail-3, Task 4; spec 7.2, 10.7, 11.1, 11.2, 12.1; ruling 10; security C1, C9, C10, C11,
//! C21, C40).
//!
//! Each test starts a `MailHarness` (its `hostname` is `mx.example.test`) with this fixture, written with `system()`:
//! - the users `ann` (admin, a manager) and `bob` (member), each with a personal mailbox (no quota row value, so the
//!   default quota of the settings applies), and the core group `team` (ann, bob);
//! - the user `cat` (member) with no mailbox, and the core group `lonely` (cat);
//! - the domains `a.test` and `b2.test` (`inbound = true`) and `off.test` (`inbound = false`);
//! - the addresses `ann@a.test` and `bob@a.test` (their mailboxes), `team@a.test` and `lonely@a.test` (the groups),
//!   `support@a.test` (the shared mailbox `support`, quota 1000 bytes, 1000 bytes used) and `*@b2.test` (bob's
//!   mailbox).
//!
//! The harness serves one `127.0.0.1:0` socket with `TlsMode::Plain`, `ListenLimits::mail()` and `InboundHandler`. The
//! `DATA` of this part spools and checks the data and answers `250 2.0.0 Ok <id>` (Task 11 stores it), and the instance keeps the envelope of
//! each transaction whose data ended; a test reads the accepted recipients from it.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD` (60 s, in `SmtpClient`), on a
//! failure path only. Each "refused" case has a twin that passes.
use std::net::SocketAddr;
use std::sync::Arc;

use ferrobase_data::{Row, Value, test_id};
use ferrobase_listen::{ConnThrottle, ListenLimits, Listener, TlsMode};
use ferrobase_pkg_mailproto::dns::Dns;
use ferrobase_pkg_mailproto::model::{SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::route::targets;
use ferrobase_pkg_mailproto::smtp::session::RcptRefusal;
use ferrobase_pkg_mailproto::smtp::{Envelope, InboundHandler};
use ferrobase_pkg_mailproto::store::deliver::{CopyTarget, StateTarget};
use ferrobase_pkg_mailproto::test_support::{MANAGER_ROLES, MailHarness, SmtpClient};
use ferrobase_pkg_mailproto::{MailInstance, MailSettings};
use tokio::sync::watch;

const DOMAINS: &str = "mailproto/domains";
const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const ADDRESSES: &str = "mailproto/addresses";

struct AdmitAll;

impl ConnThrottle for AdmitAll {
    fn admit(&self, _peer: SocketAddr) -> bool {
        true
    }
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

/// The harness, the instance, the listener and the ids of the fixture.
pub(crate) struct Fx {
    pub(crate) h: MailHarness,
    pub(crate) inst: Arc<MailInstance>,
    _listener: Listener,
    pub(crate) addr: SocketAddr,
    /// The stop watch of the owner: only tests/dnsbl.rs turns it true.
    pub(crate) stop: watch::Sender<bool>,
    ann: String,
    ann_box: String,
    bob_box: String,
    support: String,
}

/// The fixture of the module text with `settings` and the manager roles `managers`. With `ann_box` false, ann (the one
/// admin) has no personal mailbox and no address.
async fn fixture_with(settings: &[(&str, &str)], managers: &[&str], ann_box: bool) -> Fx {
    fixture_on(settings, managers, ann_box, None).await
}

/// The fixture of the module text with `settings`, the default manager roles and the resolver `dns` (tests/dnsbl.rs).
pub(crate) async fn fixture_dns(settings: &[(&str, &str)], dns: Arc<dyn Dns>) -> Fx {
    fixture_on(settings, MANAGER_ROLES, true, Some(dns)).await
}

/// The fixture of [`fixture_with`]; with `dns`, the instance uses that resolver in place of the one of the settings.
pub(crate) async fn fixture_on(settings: &[(&str, &str)], managers: &[&str], ann_box: bool, dns: Option<Arc<dyn Dns>>) -> Fx {
    let h = MailHarness::start_with_managers(settings, managers).await;
    let system = h.system();
    let insert = |collection: &str, fields: &[(&str, Value)]| {
        system.insert(collection, row(fields)).unwrap_or_else(|error| panic!("the fixture row of {collection}: {error}"));
    };
    let ann = h.make_user("ann", "admin");
    let bob = h.make_user("bob", "member");
    h.make_group("team", &[&ann, &bob]);
    let cat = h.make_user("cat", "member");
    h.make_group("lonely", &[&cat]);
    let (a, b2, off) = (test_id("a"), test_id("b2"), test_id("off"));
    insert(DOMAINS, &[("id", text(&a)), ("name", text("a.test")), ("status", text("active")), ("inbound", Value::Bool(true))]);
    insert(DOMAINS, &[("id", text(&b2)), ("name", text("b2.test")), ("status", text("active")), ("inbound", Value::Bool(true))]);
    insert(DOMAINS, &[("id", text(&off)), ("name", text("off.test")), ("status", text("active")), ("inbound", Value::Bool(false))]);
    let (ann_box_id, bob_box_id, support) = (test_id("box-ann"), test_id("box-bob"), test_id("support"));
    let mut personal = vec![(&bob_box_id, &bob, "bob")];
    if ann_box {
        personal.push((&ann_box_id, &ann, "ann"));
    }
    for (id, user, name) in personal {
        insert(MAILBOXES, &[("id", text(id)), ("kind", text("personal")), ("name", text(name)), ("owner", text(user))]);
        insert(
            MEMBERS,
            &[("id", text(&test_id(&format!("own-{name}")))), ("mailbox", text(id)), ("user", text(user)), ("role", text("owner"))],
        );
        insert(
            ADDRESSES,
            &[("id", text(&test_id(&format!("a-{name}")))), ("local_part", text(name)), ("domain", text(&a)), ("mailbox", text(id))],
        );
    }
    insert(
        MAILBOXES,
        &[
            ("id", text(&support)),
            ("kind", text("shared")),
            ("name", text("support")),
            ("quota_bytes", Value::Int(1000)),
            ("used_bytes", Value::Int(1000)),
        ],
    );
    insert(
        ADDRESSES,
        &[("id", text(&test_id("a-support"))), ("local_part", text("support")), ("domain", text(&a)), ("mailbox", text(&support))],
    );
    insert(
        ADDRESSES,
        &[("id", text(&test_id("a-team"))), ("local_part", text("team")), ("domain", text(&a)), ("group_id", text(&test_id("team")))],
    );
    insert(
        ADDRESSES,
        &[("id", text(&test_id("a-catch"))), ("local_part", text("*")), ("domain", text(&b2)), ("mailbox", text(&bob_box_id))],
    );
    insert(
        ADDRESSES,
        &[("id", text(&test_id("a-lonely"))), ("local_part", text("lonely")), ("domain", text(&a)), ("group_id", text(&test_id("lonely")))],
    );
    let inst = match dns {
        Some(dns) => MailInstance::new(Arc::clone(h.cx()), MailSettings::from_context(h.cx()).expect("the settings"), dns),
        None => h.offline_instance(),
    };
    let socket = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = socket.local_addr().expect("the address");
    let (stop, stopping) = watch::channel(false);
    let listener = Listener::serve_from(
        vec![Listener::tcp_accept(socket).expect("the TCP source")],
        TlsMode::Plain,
        None,
        ListenLimits::mail(),
        Arc::new(AdmitAll),
        Arc::new(InboundHandler::new(Arc::clone(&inst))),
        stopping,
    );
    Fx { h, inst, _listener: listener, addr, stop, ann, ann_box: ann_box_id, bob_box: bob_box_id, support }
}

/// The fixture of the module text with `settings` and the default manager roles.
async fn fixture(settings: &[(&str, &str)]) -> Fx {
    fixture_with(settings, MANAGER_ROLES, true).await
}

impl Fx {
    /// A client after `EHLO c.test` and `MAIL FROM:<x@b.test>` with `params` after the address.
    pub(crate) async fn in_transaction(&self, params: &str) -> SmtpClient {
        let mut client = SmtpClient::connect(self.addr).await;
        assert_eq!(client.reply().await.0, 220, "the greeting");
        assert_eq!(ask(&mut client, "EHLO c.test\r\n").await.0, 250, "EHLO");
        assert_eq!(codes(&ask(&mut client, &format!("MAIL FROM:<x@b.test>{params}\r\n")).await), (250, "2.1.0"), "MAIL");
        client
    }

    /// Sets the quota and the used bytes of `mailbox`.
    fn set_quota(&self, mailbox: &str, quota: i64, used: i64) {
        self.h
            .system()
            .update(MAILBOXES, mailbox, row(&[("quota_bytes", Value::Int(quota)), ("used_bytes", Value::Int(used))]), None)
            .expect("the quota update");
    }

    /// The envelopes of the transactions whose data ended.
    pub(crate) fn envelopes(&self) -> Vec<Envelope> {
        self.inst.smtp_envelopes().borrow().clone()
    }

    /// The admins of `PackageUsers::admins`.
    async fn admins(&self) -> Vec<String> {
        self.h.cx().users().expect("the users handle").admins().await.expect("the admins")
    }

    /// The copies of the recipients of `envelope` (`route::targets` with the admins, `Accept`).
    async fn targets_of(&self, envelope: &Envelope) -> Vec<CopyTarget> {
        let admins = self.admins().await;
        targets(&self.h.system(), &admins, &envelope.rcpts, Verdict::Accept).expect("the targets")
    }
}

/// Sends `line` and gives the reply.
pub(crate) async fn ask(client: &mut SmtpClient, line: &str) -> (u16, String) {
    client.send(line.as_bytes()).await;
    client.reply().await
}

/// The code and the enhanced status code of a reply (its text up to the first space).
pub(crate) fn codes(reply: &(u16, String)) -> (u16, &str) {
    (reply.0, reply.1.split(' ').next().unwrap_or_default())
}

/// The reply to `RCPT TO:<address>`.
pub(crate) async fn rcpt(client: &mut SmtpClient, address: &str) -> (u16, String) {
    ask(client, &format!("RCPT TO:<{address}>\r\n")).await
}

/// Ends the transaction of `client` with `DATA` and a short message (`250 2.0.0 Ok <id>`: Task 11 stores it).
pub(crate) async fn end_data(client: &mut SmtpClient) {
    assert_eq!(ask(client, "DATA\r\n").await.0, 354, "DATA");
    assert_eq!(codes(&ask(client, "Subject: x\r\n\r\nbody\r\n.\r\n").await), (250, "2.0.0"), "the end of the data");
}

/// The copy of `mailbox` with no `delivered_to` in the inbox: the copy of an admin (ruling 30 of mail-2).
fn admin_copy(mailbox: &str) -> CopyTarget {
    CopyTarget {
        mailbox: mailbox.to_string(),
        delivered_to: None,
        state: StateTarget { folder: SpecialFolder::Inbox, seen: false, flagged: false },
    }
}

/// The replies of ruling 10, as `RcptRefusal::reply` gives them.
#[test]
fn each_refusal_has_its_reply() {
    let cases = [
        (RcptRefusal::TooMany, (452, "4.5.3", "Too many recipients")),
        (RcptRefusal::Listed { zone: "zen.example.test".into() }, (550, "5.7.1", "Client address listed by zen.example.test")),
        (RcptRefusal::NotOurs, (550, "5.7.1", "Relay access denied")),
        (RcptRefusal::Unknown, (550, "5.1.1", "No such user")),
        (RcptRefusal::Full, (452, "4.2.2", "Mailbox full")),
        (RcptRefusal::Lookup, (451, "4.3.0", "Temporary lookup failure")),
    ];
    for (refusal, (code, status, reply_text)) in cases {
        assert_eq!(refusal.reply(), (code, status, reply_text.to_string()), "{refusal:?}");
    }
}

/// R1 (C9): a domain with no row and a domain with `inbound = false` are relay; twin: a domain of the app passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relay_is_denied() {
    let fx = fixture(&[]).await;
    let mut client = fx.in_transaction("").await;
    let relay = (550, "5.7.1 Relay access denied".to_string());
    assert_eq!(rcpt(&mut client, "x@other.test").await, relay, "a domain with no row");
    assert_eq!(rcpt(&mut client, "x@off.test").await, relay, "a domain with inbound = false");
    assert_eq!(codes(&rcpt(&mut client, "ann@a.test").await), (250, "2.1.5"), "twin: a domain of the app");
}

/// R2: an address of our domain with no row and no catch-all is `550 5.1.1`; twins: a sub-address and the catch-all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_is_550_5_1_1() {
    let fx = fixture(&[]).await;
    let mut client = fx.in_transaction("").await;
    assert_eq!(rcpt(&mut client, "nobody@a.test").await, (550, "5.1.1 No such user".to_string()), "no row");
    assert_eq!(codes(&rcpt(&mut client, "lonely@a.test").await), (550, "5.1.1"), "a group with no member mailbox");
    assert_eq!(codes(&rcpt(&mut client, "ann+tag@a.test").await), (250, "2.1.5"), "twin: a sub-address");
    assert_eq!(codes(&rcpt(&mut client, "x@b2.test").await), (250, "2.1.5"), "twin: the catch-all");
    end_data(&mut client).await;
    let envelopes = fx.envelopes();
    let stored: Vec<&str> = envelopes[0].rcpts.iter().map(|(address, _)| address.as_str()).collect();
    assert_eq!(stored, ["ann+tag@a.test", "x@b2.test"], "only the accepted recipients are in the envelope");
}

/// G226 (ruling 22 of the mail-gaps plan): a closed address is `550 5.1.1`; twin: the same address open is `250`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rcpt_to_a_closed_address_is_550_5_1_1() {
    let fx = fixture(&[]).await;
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "bob@a.test").await), (250, "2.1.5"), "twin: the open address");
    let closed = row(&[("closed", Value::Bool(true))]);
    fx.h.system().update(ADDRESSES, &test_id("a-bob"), closed, None).expect("the close");
    assert_eq!(rcpt(&mut client, "bob@a.test").await, (550, "5.1.1 No such user".to_string()), "the closed address");
}

/// R3 (C21): with `maxRecipients = 2` the third `RCPT` is `452 4.5.3`, also for a recipient that is valid; the first two
/// pass. The envelope holds two recipients.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn too_many_is_452() {
    let fx = fixture(&[("maxRecipients", "2")]).await;
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "ann@a.test").await), (250, "2.1.5"), "the first");
    assert_eq!(codes(&rcpt(&mut client, "bob@a.test").await), (250, "2.1.5"), "the second");
    assert_eq!(rcpt(&mut client, "x@b2.test").await, (452, "4.5.3 Too many recipients".to_string()), "the third");
    assert_eq!(codes(&rcpt(&mut client, "x@other.test").await), (452, "4.5.3"), "the limit comes before the relay check");
    end_data(&mut client).await;
    assert_eq!(fx.envelopes()[0].rcpts.len(), 2, "the envelope holds the limit");
}

/// R4 (spec 10.7): a full mailbox is `452 4.2.2`; a `SIZE` that fits passes, one byte more is `452 4.2.2`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_mailbox_is_452() {
    let fx = fixture(&[]).await;
    let mut client = fx.in_transaction("").await;
    assert_eq!(rcpt(&mut client, "support@a.test").await, (452, "4.2.2 Mailbox full".to_string()), "used = quota");
    fx.set_quota(&fx.ann_box, 100, 90);
    assert_eq!(codes(&ask(&mut client, "RSET\r\n").await), (250, "2.0.0"));
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test> SIZE=10\r\n").await), (250, "2.1.0"));
    assert_eq!(codes(&rcpt(&mut client, "ann@a.test").await), (250, "2.1.5"), "twin: 10 bytes fit in 10 bytes");
    assert_eq!(codes(&ask(&mut client, "RSET\r\n").await), (250, "2.0.0"));
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test> SIZE=11\r\n").await), (250, "2.1.0"));
    assert_eq!(codes(&rcpt(&mut client, "ann@a.test").await), (452, "4.2.2"), "11 bytes do not fit");
}

/// R5 (C40): a failed read of the routing is `451 4.3.0`, never `550`; twin: the same recipient before the fault.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lookup_failure_is_451() {
    let fx = fixture(&[]).await;
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "ann@a.test").await), (250, "2.1.5"), "twin: before the fault");
    fx.h.break_reads();
    assert_eq!(rcpt(&mut client, "ann@a.test").await, (451, "4.3.0 Temporary lookup failure".to_string()));
    assert_eq!(codes(&rcpt(&mut client, "nobody@a.test").await), (451, "4.3.0"), "an unknown address is not 550 in a fault");
    // The bare form skips the routing: the first read is the read of the admins.
    assert_eq!(codes(&rcpt(&mut client, "Postmaster").await), (451, "4.3.0"), "a failed read of the admins");
}

/// R5b (C40, review I1): a failed read of the mailboxes of the admins (the read after the read of the admins) is
/// `451 4.3.0`, never `550 5.1.1`. Twin: the same recipient with no fault.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_read_of_the_admin_mailboxes_is_451() {
    let fx = fixture(&[]).await;
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "Postmaster").await), (250, "2.1.5"), "twin: no fault");
    // The admins read passes; the next read, the personal mailboxes of `route::targets`, fails.
    fx.h.database().script_reads_for_tests(&[false, true]);
    assert_eq!(codes(&rcpt(&mut client, "Postmaster").await), (451, "4.3.0"));
}

/// R11 (review M1): the quota answer of a group does not depend on the order of its members. A failed quota read of one
/// member with room in the other is `250`; with no room in the other it is `451 4.3.0`, not `452`. Each member takes the
/// failed read in turn. Twin: R10, where each read works and no member has room (`452 4.2.2`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_quota_does_not_depend_on_the_member_order() {
    for failing in ["ann", "bob"] {
        let fx = fixture(&[]).await;
        let (broken, other) =
            if failing == "ann" { (fx.ann_box.clone(), fx.bob_box.clone()) } else { (fx.bob_box.clone(), fx.ann_box.clone()) };
        let fault = broken.clone();
        fx.inst.set_quota_fault(Arc::new(move |mailbox: &str| mailbox == fault));
        let mut client = fx.in_transaction("").await;
        assert_eq!(codes(&rcpt(&mut client, "team@a.test").await), (250, "2.1.5"), "the read of {failing} fails, the other has room");
        fx.set_quota(&other, 100, 100);
        assert_eq!(codes(&rcpt(&mut client, "team@a.test").await), (451, "4.3.0"), "the read of {failing} fails, the other is full");
    }
}

/// R6 (C1, Review Focus 1): one write of `MAIL`, three `RCPT` and `DATA` gets five replies in order; `DATA` is accepted
/// because one recipient passed, and the envelope holds that recipient only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pipelined_mixed_recipients() {
    let fx = fixture(&[]).await;
    let mut client = SmtpClient::connect(fx.addr).await;
    assert_eq!(client.reply().await.0, 220, "the greeting");
    assert_eq!(ask(&mut client, "EHLO c.test\r\n").await.0, 250, "EHLO");
    client.send(b"MAIL FROM:<x@b.test>\r\nRCPT TO:<ann@a.test>\r\nRCPT TO:<nobody@a.test>\r\nRCPT TO:<support@a.test>\r\nDATA\r\n").await;
    let mut replies = Vec::new();
    for _ in 0..5 {
        replies.push(client.reply().await);
    }
    let replies: Vec<(u16, &str)> = replies.iter().map(codes).collect();
    assert_eq!(replies, [(250, "2.1.0"), (250, "2.1.5"), (550, "5.1.1"), (452, "4.2.2"), (354, "End")]);
    assert_eq!(codes(&ask(&mut client, "Subject: x\r\n\r\nbody\r\n.\r\n").await), (250, "2.0.0"), "the end of the data");
    let envelopes = fx.envelopes();
    let stored: Vec<&str> = envelopes[0].rcpts.iter().map(|(address, _)| address.as_str()).collect();
    assert_eq!(stored, ["ann@a.test"]);
}

/// R7 (C11): `postmaster@a.test` has no row; it passes, and its copies are the personal mailboxes of the admins.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postmaster_resolves_with_no_row() {
    let fx = fixture(&[]).await;
    assert_eq!(fx.admins().await, vec![fx.ann.clone()], "ann is the one admin");
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "postmaster@a.test").await), (250, "2.1.5"));
    end_data(&mut client).await;
    let envelopes = fx.envelopes();
    assert_eq!(fx.targets_of(&envelopes[0]).await, vec![admin_copy(&fx.ann_box)]);
}

/// R8 (C11, carry of mail-2): with no manager role, `postmaster@` and `abuse@` are `550 5.1.1`; an admin with no personal
/// mailbox is `550 5.1.1` too. Twins: a mailbox address in the same harness, and R7.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postmaster_with_no_admin_is_550() {
    let fx = fixture_with(&[], &[], true).await;
    assert!(fx.admins().await.is_empty(), "no manager role, no admin");
    let mut client = fx.in_transaction("").await;
    assert_eq!(rcpt(&mut client, "postmaster@a.test").await, (550, "5.1.1 No such user".to_string()), "postmaster");
    assert_eq!(codes(&rcpt(&mut client, "abuse@a.test").await), (550, "5.1.1"), "abuse");
    assert_eq!(codes(&ask(&mut client, "RCPT TO:<Postmaster>\r\n").await), (550, "5.1.1"), "the bare form");
    assert_eq!(codes(&rcpt(&mut client, "ann@a.test").await), (250, "2.1.5"), "twin: a mailbox address");

    let fx = fixture_with(&[], MANAGER_ROLES, false).await;
    assert_eq!(fx.admins().await, vec![fx.ann.clone()], "ann is the admin");
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "postmaster@a.test").await), (550, "5.1.1"), "the admin has no personal mailbox");
    assert_eq!(codes(&rcpt(&mut client, "bob@a.test").await), (250, "2.1.5"), "twin: a mailbox address");
}

/// R9 (C10, RFC 5321 4.5.1): the bare `<Postmaster>`, in any case, passes and reaches the admins; another bare local part
/// is relay, and the null path `<>` is relay too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bare_postmaster() {
    let fx = fixture(&[]).await;
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "Postmaster").await), (250, "2.1.5"), "<Postmaster>");
    assert_eq!(codes(&ask(&mut client, "rcpt to: <POSTMASTER>\r\n").await), (250, "2.1.5"), "<POSTMASTER>");
    assert_eq!(rcpt(&mut client, "ann").await, (550, "5.7.1 Relay access denied".to_string()), "another local part");
    assert_eq!(codes(&rcpt(&mut client, "").await), (550, "5.7.1"), "the null path");
    assert_eq!(codes(&ask(&mut client, "RCPT TO:<Postmaster> NOTIFY=NEVER\r\n").await), (555, "5.5.4"), "a parameter is checked");
    // Review M5: the quoted form is the same name (RFC 5321 4.1.2), and a non-ASCII bare local part is relay too.
    assert_eq!(codes(&rcpt(&mut client, "\"Postmaster\"").await), (250, "2.1.5"), "<\"Postmaster\">");
    assert_eq!(codes(&rcpt(&mut client, "\"ann\"").await), (550, "5.7.1"), "a quoted other local part");
    assert_eq!(codes(&rcpt(&mut client, "jöe").await), (550, "5.7.1"), "a non-ASCII local part");
    end_data(&mut client).await;
    let envelopes = fx.envelopes();
    let stored: Vec<&str> = envelopes[0].rcpts.iter().map(|(address, _)| address.as_str()).collect();
    assert_eq!(stored, ["Postmaster", "POSTMASTER", "Postmaster"]);
    assert_eq!(fx.targets_of(&envelopes[0]).await, vec![admin_copy(&fx.ann_box)], "the targets of R7");
}

/// R10 (ruling 10): a group is full only when each member mailbox is full.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_is_full_only_when_each_member_is_full() {
    let fx = fixture(&[]).await;
    fx.set_quota(&fx.ann_box, 100, 100);
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "team@a.test").await), (250, "2.1.5"), "bob's mailbox has room");
    fx.set_quota(&fx.bob_box, 100, 100);
    assert_eq!(codes(&rcpt(&mut client, "team@a.test").await), (452, "4.2.2"), "both are full");
    assert_eq!(codes(&rcpt(&mut client, "support@a.test").await), (452, "4.2.2"), "support is full");
    fx.set_quota(&fx.support, 0, 1000);
    assert_eq!(codes(&rcpt(&mut client, "support@a.test").await), (250, "2.1.5"), "twin: quota 0 is no quota");
}
