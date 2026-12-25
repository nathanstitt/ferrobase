//! The events of an open org (plan 9-3, Task 6: E1-E8; ruling 14; checklist 1, 10, 19, 22).
//!
//! The org opens in a fake shard of the `World` of `tests/front.rs`; the open starts the long poll of `GET
//! /org/events` with the `OrgEvents` of the `Mail` fixture of `tests/mail_domains.rs`. The fake shard answers a poll
//! only when the test pushes events (the long poll of a shard). The events have a clock of their own (the rate limit
//! and the wait after a failed poll).
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. Each refusal has a twin that
//! passes.
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use ferrobase_data::Clock as _;
use ferrobase_router::{
    admin::AdminOp,
    dns::Lookup,
    org_events::{MAX_PER_WINDOW, POLL_GAP, POLL_RETRY, RATE_WINDOW},
    store::NameState,
    supervise::client::MAX_ANSWER,
    tls::RouterTls,
    tls_store::RouterCertStore,
};
use ferrobase_shard_protocol::OrgEvent;
use ferrobase_sync::test_support::{HANG_GUARD, TestClock};
use ferrobase_testlog::Capturing;
use ferrobase_tls::{acme_http::Roots, store::CertStore as _, test_acme::AcmeServer};

use crate::{
    front::{Attached, World},
    mail_domains::{BASE, DOMAIN, Mail},
};

/// The custom host name of most tests.
const SHOP: &str = "shop.example";

/// Waits for `future` with the hang guard; a wait that does not end fails the assertion `what`.
async fn came<T>(future: impl std::future::Future<Output = T>, what: &str) -> T {
    let waited = tokio::time::timeout(HANG_GUARD, future).await;
    assert!(waited.is_ok(), "{what}");
    waited.unwrap_or_else(|_| unreachable!())
}

/// A claim of `value` of the kind `kind`.
fn claim(kind: &str, value: &str) -> OrgEvent {
    OrgEvent::Claim { kind: kind.to_owned(), value: value.to_owned() }
}

/// A release of `value` of the kind `kind`.
fn release(kind: &str, value: &str) -> OrgEvent {
    OrgEvent::Release { kind: kind.to_owned(), value: value.to_owned() }
}

/// The `warn` lines of `capture`.
fn warns(capture: &Capturing) -> Vec<String> {
    capture.all().into_iter().filter(|event| event.level == tracing::Level::WARN).map(|event| event.message).collect()
}

/// The `warn` lines of `capture` that hold `part`.
fn warns_with(capture: &Capturing, part: &str) -> Vec<String> {
    warns(capture).into_iter().filter(|line| line.contains(part)).collect()
}

impl Mail {
    /// Opens the org `slug` (made ready with the build `n`) in the shard `shard` of the world (in the order of their
    /// starts), and waits for the first poll of its events.
    async fn open(&self, slug: &str, n: u8, shard: usize) -> Arc<Attached> {
        self.world.ready(slug, n).await;
        drop(self.world.lifecycle.get(slug).await.unwrap());
        let attached = self.world.shard(shard).await;
        came(attached.fake.event_polls_came(1), "the open starts the poll of the events").await;
        attached
    }

    /// Pushes `events` to the queue of `slug` in `shard`, and waits until the router handled the answer `n`. When the
    /// router then waits [`POLL_GAP`] before its next poll, the clock of the events moves by it. Then it waits for the
    /// next poll at the fake, so that a count of the polls that the test reads later is stable. Not for an answer that
    /// fails (its next poll waits [`POLL_RETRY`]).
    async fn push(&self, shard: &Attached, slug: &str, events: Vec<OrgEvent>, n: u64) {
        let (gaps, polls) = (self.events.gap_count(), shard.fake.event_polls());
        shard.fake.push_events(slug, events);
        came(self.events.answers(n), "the router handled the answer").await;
        if self.events.gap_count() > gaps {
            self.events_clock.advance(POLL_GAP);
        }
        came(shard.fake.event_polls_came(polls + 1), "the next poll").await;
    }

    /// The state of the host name row `name` and the slug of its org.
    async fn host_row(&self, name: &str) -> Option<(String, NameState)> {
        let row = self.world.store.hostname(name).await.unwrap()?;
        let orgs = self.world.store.orgs().await.unwrap();
        Some((orgs.into_iter().find(|org| org.id == row.org).unwrap().slug, row.state))
    }
}

// ---------------------------------------------------------------------------------------------------------------------

/// E1 (ruling 14): a `Claim` of the kind `hostname` adds a `pending` row for the org of the poll and starts a check at
/// once (its CNAME and TXT lookups); with the DNS proof that check verifies the row (the proof, not the claim). A claim
/// of a row that the org holds already changes nothing and starts no check.
#[tokio::test]
async fn e1_claim_adds_pending() {
    let mail = Mail::start("", "").await;
    let shard = mail.open("a", 1, 0).await;
    mail.push(&shard, "a", vec![claim("hostname", SHOP)], 1).await;
    assert_eq!(mail.host_row(SHOP).await, Some(("a".to_owned(), NameState::Pending)));
    assert_eq!(mail.dns.asked(), 2, "a check at once: the CNAME and the TXT");

    mail.dns.set_cname("other.example", Lookup::Records(vec![format!("a.{BASE}")]));
    mail.push(&shard, "a", vec![claim("hostname", "Other.Example.")], 2).await;
    assert_eq!(mail.host_row("other.example").await, Some(("a".to_owned(), NameState::Verified)), "the proof verifies");
    assert_eq!(mail.hostnames.table().slug_of("other.example").as_deref(), Some("a"));

    let asked = mail.dns.asked();
    mail.push(&shard, "a", vec![claim("hostname", SHOP)], 3).await;
    assert_eq!(mail.dns.asked(), asked, "a claim of a held row is a no-op");
    assert_eq!(mail.host_row(SHOP).await, Some(("a".to_owned(), NameState::Pending)));
}

/// E2 (ruling 14): a `Claim` of the kind `mail-domain` adds a `pending` mail domain for the org of the poll and starts
/// its check at once (the MX and the TXT); with both proofs the check verifies it.
#[tokio::test]
async fn e2_claim_mail_domain() {
    let mail = Mail::start("", "").await;
    let shard = mail.open("a", 1, 0).await;
    mail.push(&shard, "a", vec![claim("mail-domain", DOMAIN)], 1).await;
    assert_eq!(mail.row(DOMAIN).await, Some(("a".to_owned(), NameState::Pending, 0)));
    assert_eq!(mail.dns.asked(), 2, "a check at once: the MX and the TXT");
    mail.prove("other.example", "a");
    mail.push(&shard, "a", vec![claim("mail-domain", "other.example")], 2).await;
    assert_eq!(mail.row("other.example").await, Some(("a".to_owned(), NameState::Verified, 0)));
    assert_eq!(mail.domains.org_of("other.example").as_deref(), Some("a"));
}

/// E3 (checklist 10): a claim cannot verify or take: a claim of a host name or of a mail domain that another org holds
/// (verified or pending) changes nothing and gives one `warn` each, also when the DNS proof names the org of the
/// claim (only a verify moves a name). A claim of a hidden org is refused with one `warn`. A claim past the limit of
/// the org is refused. The twin: a claim of a free name adds it.
#[tokio::test]
async fn e3_claim_cannot_verify_or_take() {
    let capture = Capturing::start();
    let mail = Mail::start("", "").await;
    mail.world.ready("b", 2).await;
    mail.run(AdminOp::OrgHostnameAdd { slug: "b".into(), name: SHOP.into() }).await.unwrap();
    mail.dns.set_cname(SHOP, Lookup::Records(vec![format!("b.{BASE}")]));
    mail.run(AdminOp::OrgHostnameVerify { slug: "b".into(), name: SHOP.into() }).await.unwrap();
    mail.run(AdminOp::OrgHostnameAdd { slug: "b".into(), name: "pending.example".into() }).await.unwrap();
    mail.verified("b", DOMAIN).await;
    let shard = mail.open("a", 1, 0).await;
    // The proofs name a now: still no move by a claim.
    mail.dns.set_cname(SHOP, Lookup::Records(vec![format!("a.{BASE}")]));
    mail.prove(DOMAIN, "a");
    let before = warns(&capture).len();
    let events = vec![claim("hostname", SHOP), claim("hostname", "pending.example"), claim("mail-domain", DOMAIN)];
    mail.push(&shard, "a", events, 1).await;
    assert_eq!(mail.host_row(SHOP).await, Some(("b".to_owned(), NameState::Verified)));
    assert_eq!(mail.host_row("pending.example").await, Some(("b".to_owned(), NameState::Pending)));
    assert_eq!(mail.row(DOMAIN).await, Some(("b".to_owned(), NameState::Verified, 0)));
    assert_eq!(warns(&capture).len() - before, 3, "one warn for each refused claim: {:?}", warns(&capture));

    // The limit of the org (5 host names): the 6th claim is refused.
    let names: Vec<OrgEvent> = (1..=6).map(|n| claim("hostname", &format!("n{n}.example"))).collect();
    mail.push(&shard, "a", names, 2).await;
    let held: BTreeSet<String> =
        mail.world.store.hostnames_of(&mail.org("a").await.id).await.unwrap().into_iter().map(|row| row.name).collect();
    let first_five: BTreeSet<String> = (1..=5).map(|n| format!("n{n}.example")).collect();
    assert_eq!(held, first_five);

    // A hidden org: its claims are refused.
    mail.run(AdminOp::OrgHide { slug: "a".into() }).await.unwrap();
    let before = warns(&capture).len();
    mail.push(&shard, "a", vec![claim("mail-domain", "hidden.example")], 3).await;
    assert_eq!(mail.row("hidden.example").await, None, "a hidden org claims nothing");
    assert_eq!(warns(&capture).len() - before, 1, "{:?}", warns(&capture));
    mail.run(AdminOp::OrgUnhide { slug: "a".into() }).await.unwrap();
    mail.push(&shard, "a", vec![claim("mail-domain", "hidden.example")], 4).await;
    assert_eq!(mail.row("hidden.example").await, Some(("a".to_owned(), NameState::Pending, 0)), "the twin");
}

/// E4 (checklist 10): a `Release` removes a row only when the org of the event holds it: a release of another org's
/// host name or mail domain changes nothing; the twin: a release of its own removes it (and its route).
#[tokio::test]
async fn e4_release_only_own() {
    let mail = Mail::start("", "").await;
    mail.world.ready("b", 2).await;
    mail.run(AdminOp::OrgHostnameAdd { slug: "b".into(), name: SHOP.into() }).await.unwrap();
    mail.verified("b", DOMAIN).await;
    let shard = mail.open("a", 1, 0).await;
    mail.push(&shard, "a", vec![release("hostname", SHOP), release("mail-domain", DOMAIN)], 1).await;
    assert_eq!(mail.host_row(SHOP).await, Some(("b".to_owned(), NameState::Pending)));
    assert_eq!(mail.row(DOMAIN).await, Some(("b".to_owned(), NameState::Verified, 0)));
    assert_eq!(mail.domains.org_of(DOMAIN).as_deref(), Some("b"));

    mail.verified("a", "own.example").await;
    mail.run(AdminOp::OrgHostnameAdd { slug: "a".into(), name: "own.example".into() }).await.unwrap();
    mail.push(&shard, "a", vec![release("hostname", "own.example"), release("mail-domain", "Own.Example.")], 2).await;
    assert_eq!(mail.host_row("own.example").await, None, "the twin: its own host name");
    assert_eq!(mail.row("own.example").await, None, "the twin: its own mail domain");
    assert_eq!(mail.domains.org_of("own.example"), None);
}

/// E5 (ruling 14, checklist 19): at most 60 events of one org in a minute on the router's clock: the 61st is dropped
/// with one `warn`; 1 ms before the minute ends an event is still dropped (with no second `warn` in the minute of the
/// first), at its end one passes. After the minute a new excess has a `warn` again. An answer with `dropped` gives
/// one `warn`.
#[tokio::test]
async fn e5_rate() {
    let capture = Capturing::start();
    let mail = Mail::start("", "domainsPerOrg = 100\n").await;
    let shard = mail.open("a", 1, 0).await;
    assert_eq!(MAX_PER_WINDOW, 60);
    let start = mail.events_clock.now_ms();
    let events: Vec<OrgEvent> = (1..=61).map(|n| claim("mail-domain", &format!("n{n}.example"))).collect();
    mail.push(&shard, "a", events, 1).await;
    let first_sixty: BTreeSet<String> = (1..=60).map(|n| format!("n{n}.example")).collect();
    assert_eq!(mail.rows_of("a").await, first_sixty, "the 61st is dropped");
    assert_eq!(warns_with(&capture, "60 events").len(), 1, "{:?}", warns(&capture));

    let window = i64::try_from(RATE_WINDOW.as_millis()).unwrap();
    mail.events_clock.set(start + window - 1);
    mail.push(&shard, "a", vec![claim("mail-domain", "late.example")], 2).await;
    assert_eq!(mail.row("late.example").await, None, "1 ms before the minute ends");
    assert_eq!(warns_with(&capture, "60 events").len(), 1, "one warn in the minute: {:?}", warns(&capture));
    mail.events_clock.advance(Duration::from_millis(1));
    mail.push(&shard, "a", vec![claim("mail-domain", "late.example")], 3).await;
    assert_eq!(mail.row("late.example").await.map(|row| row.1), Some(NameState::Pending), "the minute ended");
    let releases: Vec<OrgEvent> = (1..=61).map(|n| release("mail-domain", &format!("x{n}.example"))).collect();
    mail.push(&shard, "a", releases, 4).await;
    assert_eq!(warns_with(&capture, "60 events").len(), 2, "the twin: a new minute has a warn: {:?}", warns(&capture));

    let before = warns(&capture).len();
    shard.fake.push_dropped("a");
    came(mail.events.answers(5), "the router handled the answer").await;
    assert_eq!(warns(&capture).len() - before, 1, "dropped: one warn: {:?}", warns(&capture));
}

/// E9 (review I1): a shard that answers each poll at once (here with `dropped: true` each time) does not make the
/// router poll in a hot loop: at least 1 s on the router's clock between the starts of two polls of one org, and one
/// `dropped` warn in a minute. The twin: after the minute, one more warn.
#[tokio::test]
async fn e9_a_shard_that_answers_at_once() {
    let capture = Capturing::start();
    let mail = Mail::start("", "").await;
    let shard = mail.open("a", 1, 0).await;
    let dropped_warns = || warns_with(&capture, "dropped events").len();
    {
        let mut state = shard.fake.state();
        state.events_at_once = true;
        state.events_always_dropped = true;
    }
    // The first poll started at `start`; the router waits on its clock until exactly 1 s after the start of each poll
    // (review T1: a wait with this deadline, not a count of waits, as the time limit of a call is a wait too).
    let start = mail.events_clock.now_ms();
    let gap = i64::try_from(POLL_GAP.as_millis()).unwrap();
    // Wakes the poll that waits.
    shard.fake.push_dropped("a");
    came(mail.events.answers(1), "the router handled the answer").await;
    came(mail.events_clock.sleeping_until(start + gap), "the router waits until 1 s after the start of the poll").await;
    assert_eq!(mail.events.gap_count(), 1, "the router waits before its next poll");
    assert_eq!(shard.fake.event_polls(), 1, "no second poll before the clock moves");
    mail.events_clock.advance(POLL_GAP - Duration::from_millis(1));
    assert_eq!(shard.fake.event_polls(), 1, "1 ms before the gap ends");
    for n in 2..=5_i64 {
        mail.events_clock.advance(Duration::from_millis(if n == 2 { 1 } else { 1000 }));
        came(mail.events.answers(u64::try_from(n).unwrap()), "the next poll after the gap").await;
        came(mail.events_clock.sleeping_until(start + gap * n), "the next wait ends 1 s after the start of its poll").await;
        assert_eq!(shard.fake.event_polls(), usize::try_from(n).unwrap(), "one poll for each gap");
    }
    assert_eq!(dropped_warns(), 1, "one dropped warn in a minute: {:?}", warns(&capture));
    mail.events_clock.advance(RATE_WINDOW);
    came(mail.events.answers(6), "the poll after the minute").await;
    assert_eq!(dropped_warns(), 2, "the twin: a new minute has a warn: {:?}", warns(&capture));
}

/// E10 (review M5): at most one check that a claim started runs for each org: a second claim while the check of the
/// first waits for the DNS adds its `pending` row and starts no lookup; the check loop checks it later. The twins: the
/// first claim's check makes its two lookups, and after its end the place is free: a new claim starts its two lookups.
#[tokio::test]
async fn e10_one_claim_check_for_each_org() {
    let mail = Mail::start("", "").await;
    let shard = mail.open("a", 1, 0).await;
    mail.dns.hold();
    shard.fake.push_events("a", vec![claim("mail-domain", "one.example"), claim("mail-domain", "two.example")]);
    let skipped = came(
        async {
            tokio::select! {
                () = mail.events.skipped_checks(1) => true,
                () = mail.dns.in_flight_at_least(3) => false,
            }
        },
        "the second claim neither skipped its check nor started a lookup",
    )
    .await;
    assert!(skipped, "a second claim started a check while the check of the first ran");
    assert_eq!((mail.dns.in_flight(), mail.dns.asked()), (2, 2), "the twin: the first check makes its two lookups");
    mail.dns.release();
    came(mail.events.answers(1), "the router handled the answer").await;
    assert_eq!(mail.row("two.example").await, Some(("a".to_owned(), NameState::Pending, 0)));
    assert_eq!(mail.dns.asked(), 2, "no lookup for the second claim");

    // The first check ended with the answer: the place of the org is free again.
    mail.events_clock.advance(POLL_GAP);
    came(shard.fake.event_polls_came(2), "the next poll after the gap").await;
    mail.push(&shard, "a", vec![claim("mail-domain", "three.example")], 2).await;
    assert_eq!(mail.dns.asked(), 4, "the twin: a claim after the end of the check starts its two lookups");
    assert_eq!(mail.row("three.example").await, Some(("a".to_owned(), NameState::Pending, 0)));
}

/// E6 (checklist 22): the poll is owned by the open: after the close of the org its task ends and the fake shard sees
/// no more polls; the twin: the next open polls again. An answer over 1 MiB is refused (one `warn`, no change), and the
/// poll goes on after its wait.
#[tokio::test]
async fn e6_poll_ends_at_close() {
    let capture = Capturing::start();
    let mail = Mail::start("", "").await;
    let shard = mail.open("a", 1, 0).await;
    assert_eq!(mail.events.running(), 1);

    // An answer over 1 MiB.
    shard.fake.state().answer_bytes = Some(MAX_ANSWER + 1);
    shard.fake.push_events("a", vec![claim("hostname", SHOP)]);
    came(mail.events.answers(1), "the router handled the answer").await;
    assert_eq!(mail.host_row(SHOP).await, None, "the answer is refused");
    assert_eq!(warns_with(&capture, "1 MiB").len(), 1, "{:?}", warns(&capture));
    shard.fake.state().answer_bytes = None;
    came(mail.events_clock.sleeping(1), "the poll waits after the refused answer").await;
    mail.events_clock.advance(POLL_RETRY);
    came(shard.fake.event_polls_came(2), "the poll goes on").await;
    mail.push(&shard, "a", vec![claim("hostname", SHOP)], 2).await;
    assert_eq!(mail.host_row(SHOP).await, Some(("a".to_owned(), NameState::Pending)), "the twin: an answer of 1 MiB or less");

    let polls = shard.fake.event_polls();
    came(mail.world.lifecycle.close("a"), "the close ends").await.unwrap();
    came(mail.events.running_at_most(0), "the poll ends at the close").await;
    shard.fake.push_events("a", vec![claim("hostname", "late.example")]);
    mail.events_clock.advance(POLL_RETRY);
    assert_eq!(shard.fake.event_polls(), polls, "no poll after the close");

    drop(mail.world.lifecycle.get("a").await.unwrap());
    came(shard.fake.event_polls_came(polls + 1), "the next open polls again").await;
    came(mail.events.answers(3), "the router handled the answer").await;
    assert_eq!(mail.host_row("late.example").await.map(|row| row.1), Some(NameState::Pending), "the queue of the shard stays");
}

/// E11 (final review M3): a close of the org while a release waits for its refresh does not cut it: the table of the
/// front and the TLS name follow the release.
#[tokio::test]
async fn e11_a_close_does_not_cut_a_release_before_its_refresh() {
    let world = World::start().await;
    let tls_clock = TestClock::at(1_700_000_000_000);
    let server = AcmeServer::start(Arc::new(tls_clock.clone())).await;
    let roots = Roots::Only(vec![server.directory_root()]);
    let router = format!("[router.tls]\nmode = \"acme\"\ndirectory = \"{}\"\n", server.directory_url());
    let settings = world.settings_with(&Mail::lines(&router, ""), "").unwrap();
    let tls = Arc::new(RouterTls::start(&settings, &world.store, Arc::new(tls_clock.clone()), &roots).await.unwrap().unwrap());
    let mail = Mail::start_with(world, &router, "", Some(Arc::clone(&tls))).await;
    let shard = mail.open("a", 1, 0).await;
    mail.run(AdminOp::OrgHostnameAdd { slug: "a".into(), name: SHOP.into() }).await.unwrap();
    mail.dns.set_cname(SHOP, Lookup::Records(vec![format!("a.{BASE}")]));
    mail.run(AdminOp::OrgHostnameVerify { slug: "a".into(), name: SHOP.into() }).await.unwrap();
    let stored = || RouterCertStore::new(mail.world.store.clone()).names().unwrap().into_iter().any(|row| row.name == SHOP);
    assert!(stored() && mail.hostnames.table().slug_of(SHOP).is_some(), "the twin: the verified name routes");

    let held = came(mail.hostnames.hold_refresh(), "the test holds the refresh").await;
    let entered = mail.hostnames.refresh_count();
    shard.fake.push_events("a", vec![release("hostname", SHOP)]);
    came(mail.hostnames.refreshes_entered(entered + 1), "the release waits for its refresh").await;
    came(mail.world.lifecycle.close("a"), "the close ends").await.unwrap();
    came(mail.events.running_at_most(0), "the poll ends at the close").await;
    drop(held);
    // The refresh that waits goes first: the lock of the refresh is fair.
    drop(came(mail.hostnames.hold_refresh(), "the refresh ends").await);
    assert_eq!(mail.hostnames.table().slug_of(SHOP), None, "the table follows the release");
    assert!(!stored(), "the TLS name follows the release");
    tls.end().await;
}

/// E12: a poll that fails again and again has one `warn` line in a minute, with the count of the failures.
#[tokio::test]
async fn e12_one_warn_a_minute_for_failed_polls() {
    let capture = Capturing::start();
    let mail = Mail::start("", "").await;
    let shard = mail.open("a", 1, 0).await;
    {
        let mut state = shard.fake.state();
        state.answer_bytes = Some(10);
        state.events_at_once = true;
    }
    let start = mail.events_clock.now_ms();
    let retry = i64::try_from(POLL_RETRY.as_millis()).unwrap();
    shard.fake.push_events("a", Vec::new());
    for n in 1..=13_u32 {
        came(mail.events.answers(u64::from(n)), "the failed poll is handled").await;
        came(mail.events_clock.sleeping_until(start + i64::from(n) * retry), "the poll waits after the failure").await;
        if n < 13 {
            mail.events_clock.advance(POLL_RETRY);
        }
    }
    let lines: Vec<_> =
        capture.all().into_iter().filter(|event| event.message.contains("the poll of the events of the org failed")).collect();
    let counts: Vec<_> = lines.iter().map(|line| line.field("failures")).collect();
    assert_eq!(counts, [Some("1"), Some("12")], "{lines:?}");
}

/// E8 (checklist 19): a claim of a mail domain past `router.mail.domainsPerOrg` is refused with one `warn`; the twin:
/// after a release of one domain the claim passes.
#[tokio::test]
async fn e8_claim_past_the_domain_limit() {
    let capture = Capturing::start();
    let mail = Mail::start("", "domainsPerOrg = 2\n").await;
    let shard = mail.open("a", 1, 0).await;
    let before = warns(&capture).len();
    let claims = vec![claim("mail-domain", "n1.example"), claim("mail-domain", "n2.example"), claim("mail-domain", "n3.example")];
    mail.push(&shard, "a", claims, 1).await;
    let held: BTreeSet<String> = ["n1.example", "n2.example"].map(str::to_owned).into();
    assert_eq!(mail.rows_of("a").await, held);
    assert_eq!(warns(&capture).len() - before, 1, "{:?}", warns(&capture));
    mail.push(&shard, "a", vec![release("mail-domain", "n1.example"), claim("mail-domain", "n3.example")], 2).await;
    let held: BTreeSet<String> = ["n2.example", "n3.example"].map(str::to_owned).into();
    assert_eq!(mail.rows_of("a").await, held, "the twin");
}

/// E7 (ruling 14): an event of an unknown kind is ignored with one `warn`; the other events of the answer apply.
#[tokio::test]
async fn e7_unknown_kind_is_ignored() {
    let capture = Capturing::start();
    let mail = Mail::start("", "").await;
    let shard = mail.open("a", 1, 0).await;
    let before = warns(&capture).len();
    let events = vec![claim("certificate", SHOP), release("x".repeat(10_000).as_str(), SHOP), claim("hostname", SHOP)];
    mail.push(&shard, "a", events, 1).await;
    assert_eq!(warns(&capture).len() - before, 2, "one warn for each unknown kind: {:?}", warns(&capture));
    assert_eq!(mail.row(SHOP).await, None, "no mail domain");
    assert_eq!(mail.host_row(SHOP).await, Some(("a".to_owned(), NameState::Pending)), "the twin: the known kind applies");
}
