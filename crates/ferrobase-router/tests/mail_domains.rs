//! Mail domains (plan 9-3, Task 6: D1-D9; rulings 9, 11, 12 and 16; checklist 1, 4, 5, 8, 11, 12, 19, 33).
//!
//! The admin ops run in the test's process over the `World` of `tests/front.rs` (the `Lifecycle` of
//! `Privileged::Direct` and the fake shards). The DNS is the `FakeDns` of the router. `Hostnames` and `MailDomains`
//! share one `TestClock`, so that its waits are the time limits of their lookups (and the period of their checks) only;
//! the events of the orgs (`tests/org_events.rs`) have a clock of their own. `Mail` is the fixture of both files.
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. Each refusal has a twin that
//! passes.
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use ferrobase_router::{
    admin::{Admin, AdminError, AdminHooks, AdminOp, HookFuture, OpFuture},
    dns::{FakeDns, Lookup},
    hostnames::{CHECK_TICK, DEMOTE_AFTER, Hostnames, LOOKUP_TIME, PENDING_EVERY, VERIFIED_EVERY},
    mail_domains::{MailDomains, MxRoute},
    org_events::OrgEvents,
    settings::RouterSettings,
    store::{NameState, OrgChange, OrgRow, OrgStatus, PENDING_REPLACE_MS},
    tls::{RouterTls, TlsHooks},
    tls_store::RouterCertStore,
};
use ferrobase_sync::test_support::TestClock;
use ferrobase_tls::{acme_http::Roots, store::CertStore as _, test_acme::AcmeServer};
use serde_json::{Value, json};

use crate::front::{World, guarded};

/// The base domain of `World`.
pub(crate) const BASE: &str = "example.test";

/// `router.mail.mxHostname` of the tests.
pub(crate) const MX: &str = "mx.router.test";

/// The mail domain of most tests.
pub(crate) const DOMAIN: &str = "shop.example";

/// The time of the clock of the names at the start of a test.
const NOW_MS: i64 = 1_700_000_000_000;

/// The hooks of the admin ops of the tests: each does nothing, a create gives an empty owner.
struct TestHooks;

impl AdminHooks for TestHooks {
    fn on_suspend<'a>(&'a self, _org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn on_delete<'a>(&'a self, _org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn on_purge<'a>(&'a self, _org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn on_plan_now<'a>(&'a self, _org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn on_create<'a>(&'a self, _org: &'a OrgRow, _owner_email: &'a str) -> OpFuture<'a> {
        Box::pin(std::future::ready(Ok(json!({}))))
    }
}

/// A world with the host names, the mail domains and the events of the orgs.
pub(crate) struct Mail {
    pub(crate) world: World,
    pub(crate) dns: Arc<FakeDns>,
    pub(crate) clock: TestClock,
    pub(crate) events_clock: TestClock,
    pub(crate) hostnames: Hostnames,
    pub(crate) domains: MailDomains,
    pub(crate) events: Arc<OrgEvents>,
    pub(crate) admin: Admin,
    pub(crate) settings: Arc<RouterSettings>,
}

impl Mail {
    /// The fixture over a new `World`, with the more lines `router` of `[router]` and `mail` of `[router.mail]` (which
    /// always names [`MX`]).
    pub(crate) async fn start(router: &str, mail: &str) -> Mail {
        Mail::start_with(World::start().await, router, mail, None).await
    }

    /// The lines of `[router]` with the table `[router.mail]` of the fixture.
    pub(crate) fn lines(router: &str, mail: &str) -> String {
        format!("{router}\n[router.mail]\nmxHostname = \"{MX}\"\n{mail}\n")
    }

    pub(crate) async fn start_with(world: World, router: &str, mail: &str, tls: Option<Arc<RouterTls>>) -> Mail {
        let settings = Arc::new(world.settings_with(&Mail::lines(router, mail), "").unwrap());
        let dns = Arc::new(FakeDns::new());
        let clock = TestClock::at(NOW_MS);
        let events_clock = TestClock::at(NOW_MS);
        let lifecycle = world.lifecycle.clone();
        let hostnames = Hostnames::start(
            world.store.clone(),
            Arc::clone(&settings),
            dns.clone(),
            Arc::new(clock.clone()),
            lifecycle.clone(),
            tls.clone(),
        )
        .await
        .unwrap();
        let domains = MailDomains::start(
            world.store.clone(),
            Arc::clone(&settings),
            Arc::new(clock.clone()),
            lifecycle.clone(),
            tls.clone(),
            hostnames.clone(),
        )
        .await
        .unwrap();
        let events = OrgEvents::new(Arc::new(events_clock.clone()), hostnames.clone(), domains.clone());
        lifecycle.set_org_events(&events);
        let hooks: Arc<dyn AdminHooks> = match &tls {
            Some(tls) => Arc::new(TlsHooks::new(Arc::new(TestHooks), Arc::clone(tls))),
            None => Arc::new(TestHooks),
        };
        let admin = Admin::start(world.store.clone(), &settings, hooks, Arc::clone(&world.timer))
            .await
            .unwrap()
            .with_hostnames(hostnames.clone())
            .with_mail_domains(domains.clone());
        Mail { world, dns, clock, events_clock, hostnames, domains, events, admin, settings }
    }

    /// Runs the admin op `op`.
    pub(crate) async fn run(&self, op: AdminOp) -> Result<Value, AdminError> {
        self.admin.run(op).await
    }

    pub(crate) async fn add(&self, slug: &str, name: &str) -> Result<Value, AdminError> {
        self.run(AdminOp::OrgDomainAdd { slug: slug.into(), name: name.into() }).await
    }

    pub(crate) async fn verify(&self, slug: &str, name: &str) -> Result<Value, AdminError> {
        self.run(AdminOp::OrgDomainVerify { slug: slug.into(), name: name.into() }).await
    }

    pub(crate) async fn remove(&self, slug: &str, name: &str) -> Result<Value, AdminError> {
        self.run(AdminOp::OrgDomainRemove { slug: slug.into(), name: name.into() }).await
    }

    /// The MX record of `domain` names [`MX`].
    pub(crate) fn mx_to(&self, domain: &str) {
        self.dns.set_mx(domain, Lookup::Records(vec![MX.to_owned()]));
    }

    /// The TXT record of `_ferrobase.<domain>` names the org `slug`.
    pub(crate) fn txt_for(&self, domain: &str, slug: &str) {
        self.dns.set_txt(&format!("_ferrobase.{domain}"), Lookup::Records(vec![format!("ferrobase-verify={slug}.{BASE}")]));
    }

    /// Both records of the proof of `domain` for the org `slug`.
    pub(crate) fn prove(&self, domain: &str, slug: &str) {
        self.mx_to(domain);
        self.txt_for(domain, slug);
    }

    /// The slug of the org of the mail domain row `name`, its state and its fails; `None` with no row.
    pub(crate) async fn row(&self, name: &str) -> Option<(String, NameState, u32)> {
        let row = self.world.store.mail_domain(name).await.unwrap()?;
        let orgs = self.world.store.orgs().await.unwrap();
        let slug = orgs.into_iter().find(|org| org.id == row.org).unwrap().slug;
        Some((slug, row.state, row.fails))
    }

    /// The names of the mail domain rows of the org `slug`.
    pub(crate) async fn rows_of(&self, slug: &str) -> BTreeSet<String> {
        let org = self.org(slug).await;
        self.world.store.mail_domains_of(&org.id).await.unwrap().into_iter().map(|row| row.name).collect()
    }

    /// The org row `slug`.
    pub(crate) async fn org(&self, slug: &str) -> OrgRow {
        self.world.store.org_by_slug(slug).await.unwrap().unwrap()
    }

    /// The kinds and names of the events of the org `slug` of a mail domain.
    pub(crate) async fn domain_events(&self, slug: &str) -> Vec<(String, String)> {
        let org = self.org(slug).await;
        self.world
            .store
            .events(&org.id)
            .await
            .unwrap()
            .into_iter()
            .filter(|event| event.kind.starts_with("mail_domain_"))
            .map(|event| {
                let detail: Value = serde_json::from_str(event.detail.as_deref().unwrap_or("{}")).unwrap();
                (event.kind, detail["name"].as_str().unwrap_or_default().to_owned())
            })
            .collect()
    }

    /// Adds `name` to the org `slug` and verifies it with both records.
    pub(crate) async fn verified(&self, slug: &str, name: &str) {
        self.add(slug, name).await.unwrap();
        self.prove(name, slug);
        assert_eq!(self.verify(slug, name).await.unwrap()["proved"], true, "{name}");
    }

    /// Moves the clock of the names by `by`.
    pub(crate) fn advance(&self, by: Duration) {
        self.clock.advance(by);
    }
}

/// The code of the error of `result`, or `ok`.
pub(crate) fn code(result: Result<Value, AdminError>) -> &'static str {
    result.map_or_else(|error| error.code, |_| "ok")
}

/// The code and the status of the error of `result`, or `("ok", 200)`.
fn refusal(result: Result<Value, AdminError>) -> (&'static str, u16) {
    result.map_or_else(|error| (error.code, error.status), |_| ("ok", 200))
}

/// The time of `days` days.
fn days(days: u64) -> Duration {
    Duration::from_secs(days * 24 * 60 * 60)
}

// ---------------------------------------------------------------------------------------------------------------------

/// D1 (ruling 16, Q4): a mail domain needs both proofs: an MX record whose exchange is `router.mail.mxHostname`, and
/// the TXT record `ferrobase-verify=<slug>.<base>` at `_ferrobase.<domain>`. MX only, TXT only, an MX to another host
/// and a TXT of another org leave it `pending`; both make it `verified`. The answer of the add gives both records.
#[tokio::test]
async fn d1_mx_and_txt_needed() {
    let mail = Mail::start("", "").await;
    mail.world.ready("a", 1).await;
    let answer = mail.add("a", DOMAIN).await.unwrap();
    assert_eq!(answer["domain"]["records"]["mx"], json!({ "name": DOMAIN, "exchange": MX }));
    assert_eq!(
        answer["domain"]["records"]["txt"],
        json!({ "name": "_ferrobase.shop.example", "value": "ferrobase-verify=a.example.test" })
    );
    assert_eq!(mail.row(DOMAIN).await, Some(("a".to_owned(), NameState::Pending, 0)));

    mail.mx_to(DOMAIN);
    assert_eq!(mail.verify("a", DOMAIN).await.unwrap()["proved"], false, "MX only");
    assert_eq!(mail.row(DOMAIN).await, Some(("a".to_owned(), NameState::Pending, 0)), "MX only");
    mail.dns.set_mx(DOMAIN, Lookup::NoRecords);
    mail.txt_for(DOMAIN, "a");
    assert_eq!(mail.verify("a", DOMAIN).await.unwrap()["proved"], false, "TXT only");
    assert_eq!(mail.row(DOMAIN).await, Some(("a".to_owned(), NameState::Pending, 0)), "TXT only");
    mail.dns.set_mx(DOMAIN, Lookup::Records(vec!["mx.elsewhere.test".to_owned()]));
    assert_eq!(mail.verify("a", DOMAIN).await.unwrap()["proved"], false, "an MX to another host");
    mail.mx_to(DOMAIN);
    mail.dns.set_txt("_ferrobase.shop.example", Lookup::Records(vec!["ferrobase-verify=b.example.test".to_owned()]));
    assert_eq!(mail.verify("a", DOMAIN).await.unwrap()["proved"], false, "a TXT of another org");
    mail.dns.set_txt(DOMAIN, Lookup::Records(vec!["ferrobase-verify=a.example.test".to_owned()]));
    assert_eq!(mail.verify("a", DOMAIN).await.unwrap()["proved"], false, "a TXT at the domain itself");
    assert_eq!(mail.row(DOMAIN).await, Some(("a".to_owned(), NameState::Pending, 0)));
    assert_eq!(mail.domains.org_of(DOMAIN), None);

    // Both, with an exchange in another case and with a last dot among other exchanges.
    mail.dns.set_mx(DOMAIN, Lookup::Records(vec!["mx.other.test".to_owned(), "MX.Router.Test.".to_owned()]));
    mail.txt_for(DOMAIN, "a");
    let answer = mail.verify("a", DOMAIN).await.unwrap();
    assert_eq!((answer["proved"].clone(), answer["domain"]["state"].clone()), (json!(true), json!("verified")));
    assert_eq!(mail.row(DOMAIN).await, Some(("a".to_owned(), NameState::Verified, 0)));
    assert_eq!(mail.domains.org_of(DOMAIN).as_deref(), Some("a"));
    assert!(mail.domain_events("a").await.contains(&("mail_domain_verified".to_owned(), DOMAIN.to_owned())));
}

/// D2 (rulings 9 and 16, checklist 19): the name rules of ruling 9 (a domain of the base or below it, and the MX host,
/// are `under_base`), and at most `router.mail.domainsPerOrg` (50) domains for each org: the 51st add is `limit`; the
/// twin: after a remove it passes. An add on an archived org is `bad_status`.
#[tokio::test]
async fn d2_name_rules_and_limit() {
    let mail = Mail::start("", "").await;
    mail.world.ready("a", 1).await;
    for raw in ["", "shop", ".", "-shop.example", "sh_op.example", "*.example", "1.2.3.4", "a..example", "shop.example:25"] {
        assert_eq!(code(mail.add("a", raw).await), "invalid_domain", "{raw:?}");
    }
    for raw in [BASE, "a.example.test", "Mail.Example.Test.", MX] {
        assert_eq!(code(mail.add("a", raw).await), "under_base", "{raw}");
    }
    assert_eq!(mail.world.store.mail_domains().await.unwrap(), Vec::new(), "no refused name is stored");

    let answer = mail.add("a", "Shop.Example.").await.unwrap();
    assert_eq!(answer["domain"]["name"], DOMAIN, "the twin: lower case, no last dot");
    for n in 2..=50 {
        mail.add("a", &format!("n{n}.example")).await.unwrap_or_else(|error| panic!("n{n}: {error}"));
    }
    assert_eq!(refusal(mail.add("a", "n51.example").await), ("limit", 409));
    assert_eq!(mail.rows_of("a").await.len(), 50);
    mail.remove("a", "n2.example").await.unwrap();
    mail.add("a", "n51.example").await.unwrap();
    assert!(mail.rows_of("a").await.contains("n51.example"));

    mail.world.ready("r", 2).await;
    mail.run(AdminOp::OrgDelete { slug: "r".into() }).await.unwrap();
    assert_eq!(refusal(mail.add("r", "r.example").await), ("bad_status", 409));
}

/// D3 (ruling 11): a `pending` domain is checked each hour and a `verified` domain each 24 h; three definitive "no"
/// answers in a row (an MX that is gone, or an MX to another host) make it `pending` (the event `mail_domain_lost`,
/// `org_of` gives `None`), two do not, and a failure neither counts nor resets. The loop runs each 5 minutes.
#[tokio::test]
async fn d3_checks_again() {
    let mail = Mail::start("", "").await;
    mail.world.ready("a", 1).await;
    mail.add("a", DOMAIN).await.unwrap();
    mail.advance(PENDING_EVERY - Duration::from_millis(1));
    assert_eq!(mail.domains.check_due().await, 0, "a pending row before its hour");
    assert_eq!(mail.dns.asked(), 0);
    mail.advance(Duration::from_millis(1));
    assert_eq!(mail.domains.check_due().await, 1, "a pending row at its hour");
    assert_eq!(mail.dns.asked(), 2, "the MX and the TXT");
    assert_eq!(mail.row(DOMAIN).await, Some(("a".to_owned(), NameState::Pending, 0)));
    mail.prove(DOMAIN, "a");
    mail.advance(PENDING_EVERY);
    assert_eq!(mail.domains.check_due().await, 1);
    assert_eq!(mail.row(DOMAIN).await, Some(("a".to_owned(), NameState::Verified, 0)), "a check verifies a pending row");
    assert_eq!(mail.domains.org_of(DOMAIN).as_deref(), Some("a"));

    mail.advance(VERIFIED_EVERY - Duration::from_millis(1));
    assert_eq!(mail.domains.check_due().await, 0, "a verified row before its 24 h");
    mail.dns.set_mx(DOMAIN, Lookup::NoRecords);
    mail.advance(Duration::from_millis(1));
    assert_eq!(mail.domains.check_due().await, 1, "a verified row at its 24 h");
    assert_eq!(mail.row(DOMAIN).await, Some(("a".to_owned(), NameState::Verified, 1)), "the MX is gone: one fail");
    mail.dns.set_mx(DOMAIN, Lookup::Failed);
    mail.advance(VERIFIED_EVERY);
    assert_eq!(mail.domains.check_due().await, 1);
    assert_eq!(mail.row(DOMAIN).await, Some(("a".to_owned(), NameState::Verified, 1)), "a failure does not count");
    mail.dns.set_mx(DOMAIN, Lookup::Records(vec!["mx.elsewhere.test".to_owned()]));
    assert_eq!(mail.domains.check_due().await, 1, "a row whose check failed is due at once");
    assert_eq!(mail.row(DOMAIN).await, Some(("a".to_owned(), NameState::Verified, 2)), "two do not demote");
    assert_eq!(mail.domains.org_of(DOMAIN).as_deref(), Some("a"), "the domain still routes");
    assert!(!mail.domain_events("a").await.iter().any(|(kind, _)| kind == "mail_domain_lost"));

    mail.advance(VERIFIED_EVERY);
    assert_eq!(mail.domains.check_due().await, 1);
    assert_eq!(DEMOTE_AFTER, 3);
    assert_eq!(mail.row(DOMAIN).await, Some(("a".to_owned(), NameState::Pending, 0)), "the third demotes");
    assert_eq!(mail.domains.org_of(DOMAIN), None);
    let events = mail.domain_events("a").await;
    assert_eq!(events.iter().filter(|(kind, _)| kind == "mail_domain_lost").count(), 1, "{events:?}");

    // The loop: one run each 5 minutes on the clock.
    let checks = mail.domains.start_checks().unwrap();
    guarded(mail.clock.sleeping(1)).await;
    let (before, rounds) = (mail.dns.asked(), mail.domains.round_count());
    mail.advance(CHECK_TICK.max(PENDING_EVERY));
    guarded(mail.domains.rounds(rounds + 1)).await;
    assert_eq!(mail.dns.asked(), before + 2, "the run checked the pending row");
    drop(checks);
}

/// D4 (checklist 33, 19): an answer that is not definitive (SERVFAIL of either lookup, or no answer in 10 s on the
/// clock) gives `dns_failed` and writes nothing, also when the other answer is a definitive "no". The lookups of the
/// mail domains take the 8 places of the host names: with 5 verifies that wait, 8 lookups reach the DNS and the host
/// names have no free place.
#[tokio::test]
async fn d4_not_definitive_keeps_state() {
    let mail = Mail::start("", "").await;
    mail.world.ready("a", 1).await;
    mail.add("a", DOMAIN).await.unwrap();
    let before = mail.world.store.mail_domain(DOMAIN).await.unwrap();
    mail.dns.set_mx(DOMAIN, Lookup::Failed);
    mail.txt_for(DOMAIN, "a");
    assert_eq!(code(mail.verify("a", DOMAIN).await), "dns_failed", "SERVFAIL of the MX");
    mail.mx_to(DOMAIN);
    mail.dns.set_txt("_ferrobase.shop.example", Lookup::Failed);
    assert_eq!(code(mail.verify("a", DOMAIN).await), "dns_failed", "SERVFAIL of the TXT");
    mail.dns.set_mx(DOMAIN, Lookup::NoRecords);
    assert_eq!(code(mail.verify("a", DOMAIN).await), "dns_failed", "no MX, SERVFAIL of the TXT");
    assert_eq!(mail.world.store.mail_domain(DOMAIN).await.unwrap(), before, "nothing is written");

    // No answer: the two lookups wait on the clock.
    mail.dns.hold();
    let domains = mail.domains.clone();
    let org = mail.org("a").await;
    let waiting = ferrobase_spawn::spawn(async move { domains.verify(&org, DOMAIN).await });
    guarded(mail.dns.in_flight_at_least(2)).await;
    assert_eq!(mail.clock.waits(), 2, "one time limit for each lookup");
    mail.advance(LOOKUP_TIME - Duration::from_millis(1));
    assert_eq!(mail.clock.waits(), 2, "1 ms before 10 s both lookups still wait");
    mail.advance(Duration::from_millis(1));
    assert_eq!(code(guarded(waiting).await.unwrap()), "dns_failed");
    mail.dns.release();
    assert_eq!(mail.world.store.mail_domain(DOMAIN).await.unwrap(), before, "nothing is written");

    // The shared places.
    for n in 1..=5 {
        mail.add("a", &format!("n{n}.example")).await.unwrap();
    }
    mail.dns.hold();
    let org = mail.org("a").await;
    let tasks: Vec<_> = (1..=5)
        .map(|n| {
            let (domains, org) = (mail.domains.clone(), org.clone());
            ferrobase_spawn::spawn(async move { domains.verify(&org, &format!("n{n}.example")).await })
        })
        .collect();
    guarded(mail.dns.in_flight_at_least(8)).await;
    assert_eq!((mail.dns.in_flight(), mail.hostnames.free_lookups()), (8, 0));
    mail.dns.release();
    for task in tasks {
        assert_eq!(guarded(task).await.unwrap().unwrap()["proved"], false);
    }
    assert_eq!(mail.hostnames.free_lookups(), 8);
}

/// D5 (rulings 12 and 16, checklist 11): an add of a domain that another org holds `pending` is `domain_taken` (409)
/// for 7 days and replaces the row after them; a `verified` row is never replaced by an add. A verified domain moves
/// only by the verify of the org that its proof names, with an event for each org.
#[tokio::test]
async fn d5_taken() {
    let mail = Mail::start("", "").await;
    for (slug, n) in [("a", 1), ("b", 2), ("c", 3)] {
        mail.world.ready(slug, n).await;
    }
    mail.add("a", DOMAIN).await.unwrap();
    mail.advance(Duration::from_millis(u64::try_from(PENDING_REPLACE_MS).unwrap()) - days(1));
    assert_eq!(refusal(mail.add("b", DOMAIN).await), ("domain_taken", 409), "6 days");
    mail.advance(days(1) - Duration::from_millis(1));
    assert_eq!(code(mail.add("b", DOMAIN).await), "domain_taken", "1 ms before 7 days");
    assert_eq!(mail.row(DOMAIN).await.map(|row| row.0), Some("a".to_owned()));
    mail.advance(Duration::from_millis(1));
    mail.add("b", DOMAIN).await.unwrap();
    assert_eq!(mail.row(DOMAIN).await, Some(("b".to_owned(), NameState::Pending, 0)), "7 days: the row is b's");
    assert!(mail.domain_events("a").await.contains(&("mail_domain_replaced".to_owned(), DOMAIN.to_owned())));

    mail.verified("c", "other.example").await;
    mail.advance(days(14));
    assert_eq!(code(mail.add("b", "other.example").await), "domain_taken", "a verified row stays");
    assert_eq!(code(mail.verify("b", "other.example").await), "domain_taken", "the proof names c, not b");
    assert_eq!(mail.row("other.example").await, Some(("c".to_owned(), NameState::Verified, 0)));

    mail.txt_for("other.example", "b");
    assert_eq!(code(mail.verify("a", "other.example").await), "domain_taken", "the proof names b, not a");
    let answer = mail.verify("b", "other.example").await.unwrap();
    assert_eq!(answer["domain"]["state"], "verified");
    assert_eq!(mail.row("other.example").await, Some(("b".to_owned(), NameState::Verified, 0)));
    assert_eq!(mail.domains.org_of("other.example").as_deref(), Some("b"));
    assert!(mail.domain_events("c").await.contains(&("mail_domain_moved".to_owned(), "other.example".to_owned())));
    assert!(mail.domain_events("b").await.contains(&("mail_domain_verified".to_owned(), "other.example".to_owned())));
}

/// D6 (ruling 16, checklist 12): `org_of` gives the org only for a `verified` domain of an org with a name (in any
/// case, with a last dot); `None` for a pending domain, an unknown domain, and the domain of a hidden, an archived or a
/// purging org. The twin: after `org unhide` it gives the org again.
#[tokio::test]
async fn d6_org_of() {
    let mail = Mail::start("", "").await;
    mail.world.ready("a", 1).await;
    mail.world.ready("p", 2).await;
    mail.add("a", DOMAIN).await.unwrap();
    assert_eq!(mail.domains.org_of(DOMAIN), None, "pending");
    mail.prove(DOMAIN, "a");
    mail.verify("a", DOMAIN).await.unwrap();
    assert_eq!(mail.domains.org_of(DOMAIN).as_deref(), Some("a"));
    assert_eq!(mail.domains.org_of("Shop.Example.").as_deref(), Some("a"), "any case, a last dot");
    assert_eq!(mail.domains.org_of("other.example"), None, "unknown");
    assert_eq!(mail.domains.org_of("x.shop.example"), None, "a name below a domain is not the domain");

    mail.run(AdminOp::OrgHide { slug: "a".into() }).await.unwrap();
    assert_eq!(mail.domains.org_of(DOMAIN), None, "hidden");
    mail.run(AdminOp::OrgUnhide { slug: "a".into() }).await.unwrap();
    assert_eq!(mail.domains.org_of(DOMAIN).as_deref(), Some("a"), "the twin: shown again");
    mail.run(AdminOp::OrgDelete { slug: "a".into() }).await.unwrap();
    assert_eq!(mail.domains.org_of(DOMAIN), None, "archived");

    // A purge that a stop cut before the rows went; the run of the checks reads the table again.
    mail.verified("p", "p.example").await;
    assert_eq!(mail.domains.org_of("p.example").as_deref(), Some("p"));
    mail.world.store.change_org("p", OrgChange::Status(OrgStatus::Purging), "purging", NOW_MS, None).await.unwrap();
    mail.domains.check_due().await;
    assert_eq!(mail.domains.org_of("p.example"), None, "purging");
}

/// D7 (checklist 4): a check whose DNS answer comes after the remove of the row writes nothing, also when another org
/// added the domain in that time; the twin: the same check with no remove verifies the row.
#[tokio::test]
async fn d7_remove_during_check() {
    let mail = Mail::start("", "").await;
    mail.world.ready("a", 1).await;
    mail.world.ready("b", 2).await;
    mail.add("a", DOMAIN).await.unwrap();
    mail.add("a", "other.example").await.unwrap();
    mail.prove(DOMAIN, "a");
    mail.prove("other.example", "a");
    mail.advance(PENDING_EVERY);
    mail.dns.hold();
    let domains = mail.domains.clone();
    let mut checks = ferrobase_spawn::spawn(async move { domains.check_due().await });
    let in_flight = guarded(async {
        tokio::select! {
            () = mail.dns.in_flight_at_least(4) => true,
            _ = &mut checks => false,
        }
    })
    .await;
    assert!(in_flight, "the checks ended before their 4 lookups were in flight");
    mail.remove("a", DOMAIN).await.unwrap();
    mail.remove("a", "other.example").await.unwrap();
    mail.add("b", "other.example").await.unwrap();
    mail.dns.release();
    assert_eq!(guarded(checks).await.unwrap(), 2);
    assert_eq!(mail.row(DOMAIN).await, None, "the removed row is not written again");
    assert_eq!(mail.row("other.example").await, Some(("b".to_owned(), NameState::Pending, 0)), "b's row is not verified");
    assert_eq!(mail.domains.table().entries(), Default::default());
    assert!(!mail.domain_events("a").await.iter().any(|(kind, _)| kind == "mail_domain_verified"));

    mail.add("a", DOMAIN).await.unwrap();
    mail.advance(PENDING_EVERY);
    mail.domains.check_due().await;
    assert_eq!(mail.row(DOMAIN).await, Some(("a".to_owned(), NameState::Verified, 0)), "the twin");
}

/// D8 (the Task 5 lessons): the purge removes the domains of the org before `on_purge`; when they cannot be removed,
/// the purge fails and the org stays `purging`, and a second purge removes them. After the purge another org adds the
/// domain.
#[tokio::test]
async fn d8_purge_removes_the_domains() {
    let mail = Mail::start("", "").await;
    mail.world.ready("a", 1).await;
    mail.world.ready("b", 2).await;
    mail.verified("a", DOMAIN).await;
    mail.add("a", "other.example").await.unwrap();
    assert_eq!(code(mail.add("b", DOMAIN).await), "domain_taken", "the twin: before the purge the domain is a's");
    mail.run(AdminOp::OrgDelete { slug: "a".into() }).await.unwrap();
    mail.world.store.fail_mail_domain_deletes(true).await.unwrap();
    let purge = || AdminOp::OrgPurge { slug: "a".into(), confirm: "a".into() };
    assert_eq!(code(mail.run(purge()).await), "store_failed", "the purge fails");
    assert_eq!(mail.org("a").await.status, OrgStatus::Purging);
    assert_eq!(mail.row(DOMAIN).await.map(|row| row.0), Some("a".to_owned()), "the row stays");
    mail.world.store.fail_mail_domain_deletes(false).await.unwrap();
    mail.run(purge()).await.unwrap();
    assert_eq!(mail.rows_of("a").await, BTreeSet::new());
    assert_eq!(mail.domains.org_of(DOMAIN), None);
    mail.add("b", DOMAIN).await.unwrap();
    mail.add("b", "other.example").await.unwrap();
}

/// D8b (the Task 5 lessons): a start of `MailDomains` removes the domains of an org whose purge a stop cut
/// (`purging`); the domains of another org stay.
#[tokio::test]
async fn d8b_start_removes_the_domains_of_a_cut_purge() {
    let mail = Mail::start("", "").await;
    mail.world.ready("a", 1).await;
    mail.world.ready("b", 2).await;
    mail.verified("a", DOMAIN).await;
    mail.verified("b", "other.example").await;
    mail.world.store.change_org("a", OrgChange::Status(OrgStatus::Purging), "purging", NOW_MS, None).await.unwrap();
    let again = MailDomains::start(
        mail.world.store.clone(),
        Arc::clone(&mail.settings),
        Arc::new(mail.clock.clone()),
        mail.world.lifecycle.clone(),
        None,
        mail.hostnames.clone(),
    )
    .await
    .unwrap();
    assert_eq!(mail.rows_of("a").await, BTreeSet::new());
    assert_eq!(mail.row("other.example").await, Some(("b".to_owned(), NameState::Verified, 0)), "the twin: b keeps its row");
    let table: Vec<(String, String)> = again.table().entries().into_iter().collect();
    assert_eq!(table, [("other.example".to_owned(), "b".to_owned())]);
}

/// The settings lines of the ACME mode of `server`.
fn acme_lines(server: &AcmeServer) -> String {
    format!("[router.tls]\nmode = \"acme\"\ndirectory = \"{}\"\n", server.directory_url())
}

/// D9 (rulings 4 and 18, checklist 5): in ACME mode a verified domain has the TLS name `mail.<domain>`: asked for at
/// the verify, released at the hide and asked for again at the unhide, released at the remove; a pending domain has
/// none; a restart keeps the name of a verified domain.
#[tokio::test]
async fn d9_tls_name_of_the_mail_host() {
    let world = World::start().await;
    let tls_clock = TestClock::at(NOW_MS);
    let server = AcmeServer::start(Arc::new(tls_clock.clone())).await;
    let roots = Roots::Only(vec![server.directory_root()]);
    let settings = world.settings_with(&Mail::lines(&acme_lines(&server), ""), "").unwrap();
    let tls = Arc::new(RouterTls::start(&settings, &world.store, Arc::new(tls_clock.clone()), &roots).await.unwrap().unwrap());
    let mail = Mail::start_with(world, &acme_lines(&server), "", Some(Arc::clone(&tls))).await;
    mail.world.ready("a", 1).await;
    let stored = |mail: &Mail| -> BTreeSet<String> {
        RouterCertStore::new(mail.world.store.clone()).names().unwrap().into_iter().map(|row| row.name).collect()
    };
    let host = "mail.shop.example";

    mail.add("a", DOMAIN).await.unwrap();
    assert!(!stored(&mail).contains(host), "a pending domain has no name");
    mail.prove(DOMAIN, "a");
    mail.verify("a", DOMAIN).await.unwrap();
    assert!(stored(&mail).contains(host), "the verify asks for the name");
    mail.run(AdminOp::OrgHide { slug: "a".into() }).await.unwrap();
    assert!(!stored(&mail).contains(host), "the hide releases it");
    mail.run(AdminOp::OrgUnhide { slug: "a".into() }).await.unwrap();
    assert!(stored(&mail).contains(host), "the unhide asks for it again");
    mail.remove("a", DOMAIN).await.unwrap();
    assert!(!stored(&mail).contains(host), "the remove releases it");

    // A demotion by the checks again (review M3): the third "no" releases the name, the second does not.
    mail.verified("a", DOMAIN).await;
    mail.dns.set_mx(DOMAIN, Lookup::NoRecords);
    for n in 1..=DEMOTE_AFTER {
        assert!(stored(&mail).contains(host), "before the check {n} the name is held");
        mail.advance(VERIFIED_EVERY);
        assert_eq!(mail.domains.check_due().await, 1);
    }
    assert_eq!(mail.row(DOMAIN).await.map(|row| row.1), Some(NameState::Pending));
    assert!(!stored(&mail).contains(host), "the demotion releases the name");

    mail.prove(DOMAIN, "a");
    assert_eq!(mail.verify("a", DOMAIN).await.unwrap()["proved"], true);
    assert!(stored(&mail).contains(host), "the twin: a new proof asks for it again");
    tls.end().await;
    let again = RouterTls::start(&mail.settings, &mail.world.store, Arc::new(tls_clock.clone()), &roots).await.unwrap().unwrap();
    assert!(stored(&mail).contains(host), "the restart keeps the name of a verified domain");
    again.end().await;
}

/// D10 (review M6): the checks again skip the domains of a hidden, an archived and a purging org: no DNS place is
/// spent on a domain that cannot route. The twin: after `org unhide` the domain of the org is checked again.
#[tokio::test]
async fn d10_checks_skip_orgs_with_no_name() {
    let mail = Mail::start("", "").await;
    for (slug, n) in [("h", 1), ("r", 2), ("p", 3)] {
        mail.world.ready(slug, n).await;
        mail.add(slug, &format!("{slug}.example")).await.unwrap();
    }
    mail.run(AdminOp::OrgHide { slug: "h".into() }).await.unwrap();
    mail.run(AdminOp::OrgDelete { slug: "r".into() }).await.unwrap();
    mail.world.store.change_org("p", OrgChange::Status(OrgStatus::Purging), "purging", NOW_MS, None).await.unwrap();
    mail.advance(PENDING_EVERY);
    assert_eq!(mail.domains.check_due().await, 0, "no check for a hidden, an archived or a purging org");
    assert_eq!(mail.dns.asked(), 0);

    mail.run(AdminOp::OrgUnhide { slug: "h".into() }).await.unwrap();
    assert_eq!(mail.domains.check_due().await, 1, "the twin: a shown org is checked");
    assert_eq!(mail.dns.asked(), 2);
}

/// D11 (fix round 1, M4): a change of an org whose domain rows cannot be read still reads the table of the MX route
/// again, so a suspend gives the temporary route. The twin: the read passes and gives the same route.
#[tokio::test]
async fn d11_org_changed_reads_the_table_after_a_failed_read() {
    let mail = Mail::start("", "").await;
    mail.world.ready("a", 1).await;
    mail.world.ready("b", 2).await;
    mail.verified("a", DOMAIN).await;
    mail.verified("b", "b.example").await;
    assert_eq!(mail.domains.table().mx_route(DOMAIN), Some(MxRoute::Active("a".into())));

    for (slug, domain, fail) in [("a", DOMAIN, true), ("b", "b.example", false)] {
        mail.world.store.change_org(slug, OrgChange::Status(OrgStatus::Suspended), "suspended", NOW_MS, None).await.unwrap();
        let org = mail.org(slug).await;
        mail.world.store.fail_mail_domain_reads_of_org(usize::from(fail));
        assert!(mail.domains.org_changed(&org).await.is_ok(), "{slug}");
        assert_eq!(mail.domains.table().mx_route(domain), Some(MxRoute::Suspended(slug.into())), "{slug}: the table follows");
    }
    mail.world.store.fail_mail_domain_reads_of_org(0);
}

/// One change of a mail domain reads the orgs and each name table one time, and so does a change of an org with more
/// than one domain.
#[tokio::test]
async fn d12_one_read_of_each_list_for_each_refresh() {
    let world = World::start().await;
    let tls_clock = TestClock::at(NOW_MS);
    let server = AcmeServer::start(Arc::new(tls_clock.clone())).await;
    let roots = Roots::Only(vec![server.directory_root()]);
    let router = format!("[router.tls]\nmode = \"acme\"\ndirectory = \"{}\"\n", server.directory_url());
    let settings = world.settings_with(&Mail::lines(&router, ""), "").unwrap();
    let tls = Arc::new(RouterTls::start(&settings, &world.store, Arc::new(tls_clock.clone()), &roots).await.unwrap().unwrap());
    let mail = Mail::start_with(world, &router, "", Some(Arc::clone(&tls))).await;
    mail.world.ready("a", 1).await;
    for domain in [DOMAIN, "b.example", "c.example"] {
        mail.verified("a", domain).await;
    }
    let since = |before: [usize; 3]| -> [usize; 3] {
        let now = mail.world.store.list_reads();
        std::array::from_fn(|list| now[list] - before[list])
    };
    let before = mail.world.store.list_reads();
    mail.remove("a", DOMAIN).await.unwrap();
    assert_eq!(since(before), [1, 1, 1], "a remove");
    let org = mail.org("a").await;
    let before = mail.world.store.list_reads();
    mail.domains.org_changed(&org).await.unwrap();
    assert_eq!(since(before), [1, 1, 1], "a change of an org with two domains");
    let stored: BTreeSet<String> =
        RouterCertStore::new(mail.world.store.clone()).names().unwrap().into_iter().map(|row| row.name).collect();
    assert!(stored.contains("mail.b.example") && stored.contains("mail.c.example"), "{stored:?}");
    tls.end().await;
}
