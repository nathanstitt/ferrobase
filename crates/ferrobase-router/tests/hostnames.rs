//! Custom host names (plan 9-3, Task 5: H1-H14; rulings 9 to 14; checklist 1, 4, 5, 7, 11, 12, 19, 33).
//!
//! The front and the admin ops run in the test's process over the `World` of `tests/front.rs` (the `Lifecycle` of
//! `Privileged::Direct` and the fake shards). The DNS is the `FakeDns` of the router: a table that the test fills, and
//! a hold that keeps each lookup waiting until the test releases it. `Hostnames` runs on its own `TestClock`, so that
//! the waits of its clock are the time limits of its lookups (and the period of its checks, in H5) only. The ACME mode
//! of H10 orders from the test ACME server of `ferrobase-tls`; the test reads the names of the TLS store.
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. Each refusal has a twin that
//! passes.
use std::{collections::BTreeSet, net::SocketAddr, sync::Arc, time::Duration};

use ferrobase_router::{
    admin::{Admin, AdminError, AdminHooks, AdminOp, HookFuture, OpFuture},
    builds::build_stamp,
    dns::{FakeDns, Lookup},
    front::{Front, NOT_FOUND_PAGE},
    hostnames::{CHECK_TICK, DEMOTE_AFTER, Hostnames, LOOKUP_TIME, MAX_LOOKUPS, NameRefusal, PENDING_EVERY, VERIFIED_EVERY, check_name},
    org_files::{OrgFiles, SET_FILE},
    privileged::sha256_file,
    settings::RouterSettings,
    store::{NameState, OrgChange, OrgRow, OrgStatus, PENDING_REPLACE_MS, Store},
    tls::{RouterTls, TlsHooks, serve_http01},
    tls_store::RouterCertStore,
};
use ferrobase_sync::test_support::TestClock;
use ferrobase_tls::{acme::Challenges, acme_http::Roots, store::CertStore as _, test_acme::AcmeServer};
use serde_json::{Value, json};

use crate::front::{Answer, World, exchange_on, get, guarded};

/// The base domain of `World`.
const BASE: &str = "example.test";

/// The custom name of most tests.
const SHOP: &str = "shop.example";

/// The time of the clock of `Hostnames` at the start of a test.
const NOW_MS: i64 = 1_700_000_000_000;

/// The hooks of the admin ops of the tests: a create gives an empty owner, each other hook does nothing.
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

/// A world with the host names: the fake DNS, the clock of `Hostnames`, the admin ops and a plain front on loopback.
struct Names {
    world: World,
    dns: Arc<FakeDns>,
    clock: TestClock,
    hostnames: Hostnames,
    admin: Admin,
    settings: Arc<RouterSettings>,
    address: SocketAddr,
    front: Front,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Names {
    fn drop(&mut self) {
        self.front.stop();
        self.task.abort();
    }
}

impl Names {
    /// The names over `World` with the more lines `router` of `[router]` and `http` of `[router.http]`, and the TLS of
    /// `tls` (built over the same settings).
    async fn start(router: &str, http: &str) -> Names {
        Names::start_with(World::start().await, router, http, None).await
    }

    async fn start_with(world: World, router: &str, http: &str, tls: Option<Arc<RouterTls>>) -> Names {
        let settings = Arc::new(world.settings_with(router, http).unwrap());
        let dns = Arc::new(FakeDns::new());
        let clock = TestClock::at(NOW_MS);
        let hostnames = Hostnames::start(
            world.store.clone(),
            Arc::clone(&settings),
            dns.clone(),
            Arc::new(clock.clone()),
            world.lifecycle.clone(),
            tls.clone(),
        )
        .await
        .unwrap();
        let hooks: Arc<dyn AdminHooks> = match &tls {
            Some(tls) => Arc::new(TlsHooks::new(Arc::new(TestHooks), Arc::clone(tls))),
            None => Arc::new(TestHooks),
        };
        let admin =
            Admin::start(world.store.clone(), &settings, hooks, Arc::clone(&world.timer)).await.unwrap().with_hostnames(hostnames.clone());
        let front = Front::with_hosts(world.lifecycle.clone(), Arc::clone(&settings), Arc::clone(&world.timer), hostnames.table());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let serving = front.clone();
        let task = ferrobase_spawn::spawn(async move { serving.serve(listener).await });
        Names { world, dns, clock, hostnames, admin, settings, address, front, task }
    }

    /// Runs the admin op `op`.
    async fn run(&self, op: AdminOp) -> Result<Value, AdminError> {
        self.admin.run(op).await
    }

    async fn add(&self, slug: &str, name: &str) -> Result<Value, AdminError> {
        self.run(AdminOp::OrgHostnameAdd { slug: slug.into(), name: name.into() }).await
    }

    async fn verify(&self, slug: &str, name: &str) -> Result<Value, AdminError> {
        self.run(AdminOp::OrgHostnameVerify { slug: slug.into(), name: name.into() }).await
    }

    async fn remove(&self, slug: &str, name: &str) -> Result<Value, AdminError> {
        self.run(AdminOp::OrgHostnameRemove { slug: slug.into(), name: name.into() }).await
    }

    /// The DNS names `name` as a CNAME to `<slug>.<base>`.
    fn cname_to(&self, name: &str, slug: &str) {
        self.dns.set_cname(name, Lookup::Records(vec![format!("{slug}.{BASE}")]));
    }

    /// The state of the row `name` and the slug of its org; `None` with no row.
    async fn row(&self, name: &str) -> Option<(String, NameState, u32)> {
        let row = self.world.store.hostname(name).await.unwrap()?;
        let orgs = self.world.store.orgs().await.unwrap();
        let slug = orgs.into_iter().find(|org| org.id == row.org).unwrap().slug;
        Some((slug, row.state, row.fails))
    }

    /// The org row `slug`.
    async fn org(&self, slug: &str) -> OrgRow {
        self.world.store.org_by_slug(slug).await.unwrap().unwrap()
    }

    /// The kinds of the events of the org `slug`, with their names, from the first one of a host name.
    async fn name_events(&self, slug: &str) -> Vec<(String, String)> {
        let org = self.org(slug).await;
        self.world
            .store
            .events(&org.id)
            .await
            .unwrap()
            .into_iter()
            .filter(|event| event.kind.starts_with("hostname_"))
            .map(|event| {
                let detail: Value = serde_json::from_str(event.detail.as_deref().unwrap_or("{}")).unwrap();
                (event.kind, detail["name"].as_str().unwrap_or_default().to_owned())
            })
            .collect()
    }

    /// A GET of `/` on the host `host` through the front.
    async fn request(&self, host: &str) -> Answer {
        let stream = tokio::net::TcpStream::connect(self.address).await.unwrap();
        Answer::parse(exchange_on(stream, &get(host, "/", "")).await)
    }

    /// Moves the clock of `Hostnames` by `by`.
    fn advance(&self, by: Duration) {
        self.clock.advance(by);
    }
}

/// The code of the error of `result`, or `ok`: an `Ok` fails the assertion of the caller.
fn code(result: Result<Value, AdminError>) -> &'static str {
    result.map_or_else(|error| error.code, |_| "ok")
}

/// The code and the status of the error of `result`, or `("ok", 200)`.
fn refusal(result: Result<Value, AdminError>) -> (&'static str, u16) {
    result.map_or_else(|error| (error.code, error.status), |_| ("ok", 200))
}

/// The names of the rows of `tls_names`.
fn stored_names(names: &Names) -> BTreeSet<String> {
    RouterCertStore::new(names.world.store.clone()).names().unwrap().into_iter().map(|row| row.name).collect()
}

// ---------------------------------------------------------------------------------------------------------------------

/// H1 (checklist 7): a `pending` custom name is a foreign host: 421 `unknown_host`, and no request reaches the shard.
#[tokio::test]
async fn h1_pending_name_is_a_foreign_host() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    names.add("a", SHOP).await.unwrap();
    assert_eq!(names.row(SHOP).await, Some(("a".to_owned(), NameState::Pending, 0)));
    let answer = names.request(SHOP).await;
    assert_eq!((answer.status, answer.code()), (421, "unknown_host".to_owned()));
}

/// H1b, the twin of H1: after the proof the name routes to its org: the shard sees `Ferrobase-Org: a` and the host.
#[tokio::test]
async fn h1b_verified_name_routes() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    names.add("a", SHOP).await.unwrap();
    names.cname_to(SHOP, "a");
    let answer = names.verify("a", SHOP).await.unwrap();
    assert_eq!(answer["proved"], true);
    assert_eq!(answer["hostname"]["state"], "verified");
    let echo = names.request(SHOP).await.echo();
    assert_eq!(echo.values("ferrobase-org"), ["a"]);
    assert_eq!(echo.values("host"), [SHOP]);
}

/// H2 (ruling 9): each refusal of the name rules, with `invalid_hostname` or `under_base`, and the valid twins (lower
/// case and one last dot removed; a label of 63 bytes; a name of 253 bytes).
#[tokio::test]
async fn h2_name_rules() {
    let names = Names::start("[router.mail]\nmxHostname = \"mx.mail.test\"\n", "").await;
    names.world.ready("a", 1).await;
    let long_label = format!("{}.example", "a".repeat(64));
    let long_name = format!("{}.{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(62));
    assert_eq!(long_name.len(), 254);
    let invalid = [
        "",
        "shop",
        ".",
        "-shop.example",
        "shop-.example",
        "x-.example.test",
        "sh_op.example",
        "*.example",
        "*.shop.example",
        "1.2.3.4",
        "::1",
        "a..example",
        "shop.example:80",
        "http://shop.example",
        "shop.example/x",
        "sh op.example",
        "shöp.example",
        "shop.example..",
    ];
    for raw in invalid.iter().copied().chain([long_label.as_str(), long_name.as_str()]) {
        assert_eq!(code(names.add("a", raw).await), "invalid_hostname", "{raw:?}");
    }
    for raw in [BASE, "a.example.test", "x.y.example.test", "WWW.Example.Test.", "mx.mail.test"] {
        assert_eq!(code(names.add("a", raw).await), "under_base", "{raw}");
    }
    assert_eq!(check_name("mx.mail.test", BASE, Some("mx.mail.test")), Err(NameRefusal::UnderBase));
    assert_eq!(check_name("mx.mail.test", BASE, None), Ok("mx.mail.test".to_owned()), "the twin: with no MX host it is a name");
    assert_eq!(check_name("example.test.evil", BASE, None), Ok("example.test.evil".to_owned()), "not below the base");
    assert_eq!(check_name("xexample.test", BASE, None), Ok("xexample.test".to_owned()), "not below the base");
    assert_eq!(names.world.store.hostnames().await.unwrap(), Vec::new(), "no refused name is stored");

    // The twins.
    let label_63 = format!("{}.example", "a".repeat(63));
    let name_253 = format!("{}.{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(61));
    assert_eq!(name_253.len(), 253);
    for (raw, stored) in [("Shop.Example.", SHOP), ("a-b.c-d9.example", "a-b.c-d9.example"), (&label_63, &label_63), (&name_253, &name_253)]
    {
        let answer = names.add("a", raw).await.unwrap_or_else(|error| panic!("{raw}: {error}"));
        assert_eq!(answer["hostname"]["name"], *stored);
        assert_eq!(answer["hostname"]["state"], "pending");
    }
    let stored: BTreeSet<String> = names.world.store.hostnames().await.unwrap().into_iter().map(|row| row.name).collect();
    let want: BTreeSet<String> = [SHOP, "a-b.c-d9.example", &label_63, &name_253].iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(stored, want);
}

/// H3 (ruling 10): a CNAME proves the name only when its target is exactly `<slug>.<base>` (after lower case and the
/// last dot); a CNAME to `b.<base>` does not prove the name for `a`. Each "no" leaves the row `pending`.
#[tokio::test]
async fn h3_cname_proof() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    names.world.ready("b", 2).await;
    names.add("a", SHOP).await.unwrap();
    let answer = names.add("a", "other.example").await.unwrap();
    assert_eq!(answer["hostname"]["records"]["cname"], json!({ "name": "other.example", "target": "a.example.test" }));
    for target in ["b.example.test", "xa.example.test", "a.example.test.evil", "a.example", "example.test", "a.b.example.test"] {
        names.dns.set_cname(SHOP, Lookup::Records(vec![target.to_owned()]));
        let answer = names.verify("a", SHOP).await.unwrap();
        assert_eq!((answer["proved"].clone(), answer["hostname"]["state"].clone()), (json!(false), json!("pending")), "{target}");
    }
    names.dns.set_cname(SHOP, Lookup::NoRecords);
    assert_eq!(names.verify("a", SHOP).await.unwrap()["proved"], false, "no record");
    assert_eq!(names.row(SHOP).await, Some(("a".to_owned(), NameState::Pending, 0)));
    // A CNAME to the slug host of b does not prove the name for a.
    names.dns.set_cname("other.example", Lookup::Records(vec!["b.example.test".to_owned()]));
    assert_eq!(names.verify("a", "other.example").await.unwrap()["proved"], false);

    for target in ["a.example.test", "A.Example.Test."] {
        names.dns.set_cname(SHOP, Lookup::Records(vec!["b.example.test".to_owned(), target.to_owned()]));
        let answer = names.verify("a", SHOP).await.unwrap();
        assert_eq!((answer["proved"].clone(), answer["hostname"]["state"].clone()), (json!(true), json!("verified")), "{target}");
    }
}

/// H3b (ruling 10): a TXT record at `_ferrobase.<name>` proves the name only with the exact text
/// `ferrobase-verify=<slug>.<base>`; a TXT at the name itself, another slug, another case or more text does not.
#[tokio::test]
async fn h3b_txt_proof() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    let answer = names.add("a", SHOP).await.unwrap();
    let txt = "_ferrobase.shop.example";
    assert_eq!(answer["hostname"]["records"]["txt"], json!({ "name": txt, "value": "ferrobase-verify=a.example.test" }));
    names.dns.set_txt(SHOP, Lookup::Records(vec!["ferrobase-verify=a.example.test".to_owned()]));
    assert_eq!(names.verify("a", SHOP).await.unwrap()["proved"], false, "a TXT at the name itself");
    names.dns.set_txt(SHOP, Lookup::NoRecords);
    for text in [
        "ferrobase-verify=b.example.test",
        "FERROBASE-VERIFY=a.example.test",
        "ferrobase-verify=a.example.test ",
        " ferrobase-verify=a.example.test",
        "ferrobase-verify=a.example.test.",
        "ferrobase-verify=A.example.test",
        "a.example.test",
        "ferrobase-verify=",
    ] {
        names.dns.set_txt(txt, Lookup::Records(vec![text.to_owned()]));
        assert_eq!(names.verify("a", SHOP).await.unwrap()["proved"], false, "{text:?}");
    }
    assert_eq!(names.row(SHOP).await, Some(("a".to_owned(), NameState::Pending, 0)));
    names.dns.set_txt(txt, Lookup::Records(vec!["v=spf1 -all".to_owned(), "ferrobase-verify=a.example.test".to_owned()]));
    assert_eq!(names.verify("a", SHOP).await.unwrap()["proved"], true);
    assert_eq!(names.row(SHOP).await, Some(("a".to_owned(), NameState::Verified, 0)));
}

/// H4 (ruling 10, checklist 33): an answer that is not definitive (SERVFAIL, or no answer in 10 s on the clock) gives
/// `dns_failed` and changes no state, of a `pending` row and of a `verified` row; a definitive proof of one lookup wins
/// over a failure of the other. The time limit is 10 s: 1 ms before it the two lookups still wait, at it both end.
#[tokio::test]
async fn h4_not_definitive_keeps_state() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    names.add("a", SHOP).await.unwrap();
    let before = names.world.store.hostname(SHOP).await.unwrap();
    names.dns.set_cname(SHOP, Lookup::Failed);
    assert_eq!(code(names.verify("a", SHOP).await), "dns_failed", "SERVFAIL of the CNAME, no TXT");
    names.dns.set_cname(SHOP, Lookup::NoRecords);
    names.dns.set_txt("_ferrobase.shop.example", Lookup::Failed);
    assert_eq!(code(names.verify("a", SHOP).await), "dns_failed", "no CNAME, SERVFAIL of the TXT");
    assert_eq!(names.world.store.hostname(SHOP).await.unwrap(), before, "nothing is written");

    // No answer: the two lookups wait on the clock of `Hostnames`.
    names.dns.hold();
    let hostnames = names.hostnames.clone();
    let org = names.org("a").await;
    let waiting = ferrobase_spawn::spawn(async move { hostnames.verify(&org, SHOP).await });
    guarded(names.dns.in_flight_at_least(2)).await;
    assert_eq!(names.clock.waits(), 2, "one time limit for each lookup");
    names.advance(LOOKUP_TIME - Duration::from_millis(1));
    assert_eq!(names.clock.waits(), 2, "1 ms before 10 s both lookups still wait");
    names.advance(Duration::from_millis(1));
    assert_eq!(names.clock.waits(), 0, "at 10 s both limits ended");
    assert_eq!(code(guarded(waiting).await.unwrap()), "dns_failed");
    names.dns.release();
    assert_eq!(names.world.store.hostname(SHOP).await.unwrap(), before, "nothing is written");

    // A definitive proof of the TXT wins over a SERVFAIL of the CNAME.
    names.dns.set_cname(SHOP, Lookup::Failed);
    names.dns.set_txt("_ferrobase.shop.example", Lookup::Records(vec!["ferrobase-verify=a.example.test".to_owned()]));
    assert_eq!(names.verify("a", SHOP).await.unwrap()["proved"], true);
    // A verified row keeps its state and its count of fails with a failure.
    names.dns.set_txt("_ferrobase.shop.example", Lookup::Failed);
    let verified = names.world.store.hostname(SHOP).await.unwrap();
    assert_eq!(code(names.verify("a", SHOP).await), "dns_failed");
    assert_eq!(names.world.store.hostname(SHOP).await.unwrap(), verified);
    assert_eq!(names.row(SHOP).await, Some(("a".to_owned(), NameState::Verified, 0)));
}

/// H5 (ruling 11): a `pending` row is checked each hour and a `verified` row each 24 h, on the clock; three definitive
/// "no" answers in a row make a verified row `pending` (the event `hostname_lost`, the name stops routing), two do not,
/// and a failure between them neither counts nor resets. The loop of the checks runs `check_due` each 5 minutes.
#[tokio::test]
async fn h5_checks_again() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    names.add("a", SHOP).await.unwrap();
    let asked = |names: &Names| names.dns.asked();
    names.advance(PENDING_EVERY - Duration::from_millis(1));
    assert_eq!(names.hostnames.check_due().await, 0, "a pending row before its hour");
    assert_eq!(asked(&names), 0);
    names.advance(Duration::from_millis(1));
    assert_eq!(names.hostnames.check_due().await, 1, "a pending row at its hour");
    assert_eq!(asked(&names), 2, "the CNAME and the TXT");
    assert_eq!(names.row(SHOP).await, Some(("a".to_owned(), NameState::Pending, 0)));
    names.cname_to(SHOP, "a");
    names.advance(PENDING_EVERY);
    assert_eq!(names.hostnames.check_due().await, 1);
    assert_eq!(names.row(SHOP).await, Some(("a".to_owned(), NameState::Verified, 0)), "a check verifies a pending row");
    assert_eq!(names.hostnames.table().slug_of(SHOP).as_deref(), Some("a"));

    names.advance(VERIFIED_EVERY - Duration::from_millis(1));
    assert_eq!(names.hostnames.check_due().await, 0, "a verified row before its 24 h");
    names.dns.set_cname(SHOP, Lookup::Records(vec!["elsewhere.example".to_owned()]));
    names.advance(Duration::from_millis(1));
    assert_eq!(names.hostnames.check_due().await, 1, "a verified row at its 24 h");
    assert_eq!(names.row(SHOP).await, Some(("a".to_owned(), NameState::Verified, 1)));
    // A failure neither counts nor resets the fails; the row is due again at once.
    names.dns.set_cname(SHOP, Lookup::Failed);
    names.advance(VERIFIED_EVERY);
    assert_eq!(names.hostnames.check_due().await, 1);
    assert_eq!(names.row(SHOP).await, Some(("a".to_owned(), NameState::Verified, 1)));
    names.dns.set_cname(SHOP, Lookup::NoRecords);
    assert_eq!(names.hostnames.check_due().await, 1, "a row whose check failed is due at once");
    assert_eq!(names.row(SHOP).await, Some(("a".to_owned(), NameState::Verified, 2)), "two do not demote");
    assert_eq!(names.request(SHOP).await.echo().values("ferrobase-org"), ["a"], "the name still routes");
    assert!(!names.name_events("a").await.iter().any(|(kind, _)| kind == "hostname_lost"));

    names.advance(VERIFIED_EVERY);
    assert_eq!(names.hostnames.check_due().await, 1);
    assert_eq!(DEMOTE_AFTER, 3);
    assert_eq!(names.row(SHOP).await, Some(("a".to_owned(), NameState::Pending, 0)), "the third demotes");
    assert_eq!(names.hostnames.table().slug_of(SHOP), None);
    assert_eq!(names.request(SHOP).await.status, 421, "a demoted name stops routing");
    let events = names.name_events("a").await;
    assert_eq!(events.iter().filter(|(kind, _)| kind == "hostname_lost").count(), 1, "{events:?}");
    assert!(events.contains(&("hostname_lost".to_owned(), SHOP.to_owned())));

    // The loop: one run each 5 minutes on the clock.
    let checks = names.hostnames.start_checks().unwrap();
    guarded(names.clock.sleeping(1)).await;
    let (before, rounds) = (asked(&names), names.hostnames.round_count());
    names.advance(CHECK_TICK.max(PENDING_EVERY));
    guarded(names.hostnames.rounds(rounds + 1)).await;
    assert_eq!(asked(&names), before + 2, "the run checked the pending row");
    drop(checks);
}

/// H6 (rulings 9 and 12, checklist 11): an add of a name that another org holds `pending` is `hostname_taken` (409) for
/// 7 days, and replaces the row after them; a `verified` row is never replaced by an add.
#[tokio::test]
async fn h6_taken() {
    let names = Names::start("", "").await;
    for (slug, n) in [("a", 1), ("b", 2), ("c", 3)] {
        names.world.ready(slug, n).await;
    }
    names.add("a", SHOP).await.unwrap();
    names.advance(Duration::from_millis(u64::try_from(PENDING_REPLACE_MS).unwrap()) - Duration::from_secs(24 * 60 * 60));
    let refused = refusal(names.add("b", SHOP).await);
    assert_eq!(refused, ("hostname_taken", 409), "6 days");
    assert_eq!(names.row(SHOP).await.map(|row| row.0), Some("a".to_owned()));
    names.advance(Duration::from_secs(24 * 60 * 60) - Duration::from_millis(1));
    assert_eq!(code(names.add("b", SHOP).await), "hostname_taken", "1 ms before 7 days");
    names.advance(Duration::from_millis(1));
    names.add("b", SHOP).await.unwrap();
    assert_eq!(names.row(SHOP).await, Some(("b".to_owned(), NameState::Pending, 0)), "7 days: the row is b's");
    assert!(names.name_events("a").await.contains(&("hostname_replaced".to_owned(), SHOP.to_owned())));

    names.add("c", "other.example").await.unwrap();
    names.cname_to("other.example", "c");
    names.verify("c", "other.example").await.unwrap();
    names.advance(Duration::from_millis(u64::try_from(PENDING_REPLACE_MS).unwrap() * 2));
    assert_eq!(code(names.add("b", "other.example").await), "hostname_taken", "a verified row stays");
    assert_eq!(names.row("other.example").await, Some(("c".to_owned(), NameState::Verified, 0)));
}

/// H7 (ruling 12, checklist 11): a verified name moves to another org only by that org's verify while the DNS proof
/// names it, in one step, with an event for each org; a verify of a third org that the proof does not name is
/// `hostname_taken` and moves nothing.
#[tokio::test]
async fn h7_verify_moves_a_name() {
    let names = Names::start("", "").await;
    for (slug, n) in [("a", 1), ("b", 2), ("c", 3)] {
        names.world.ready(slug, n).await;
    }
    names.add("a", SHOP).await.unwrap();
    names.cname_to(SHOP, "a");
    names.verify("a", SHOP).await.unwrap();
    assert_eq!(code(names.add("b", SHOP).await), "hostname_taken");
    assert_eq!(code(names.verify("b", SHOP).await), "hostname_taken", "the proof names a, not b");
    assert_eq!(names.row(SHOP).await, Some(("a".to_owned(), NameState::Verified, 0)));

    names.cname_to(SHOP, "b");
    assert_eq!(code(names.verify("c", SHOP).await), "hostname_taken", "the proof names b, not c");
    let answer = names.verify("b", SHOP).await.unwrap();
    assert_eq!(answer["hostname"]["state"], "verified");
    assert_eq!(names.row(SHOP).await, Some(("b".to_owned(), NameState::Verified, 0)));
    assert_eq!(names.request(SHOP).await.echo().values("ferrobase-org"), ["b"]);
    assert!(names.name_events("a").await.contains(&("hostname_moved".to_owned(), SHOP.to_owned())), "the event of a");
    assert!(names.name_events("b").await.contains(&("hostname_verified".to_owned(), SHOP.to_owned())), "the event of b");
    assert_eq!(names.name_events("c").await, Vec::new());
    assert_eq!(names.world.store.hostnames_of(&names.org("a").await.id).await.unwrap(), Vec::new(), "a holds no row");
}

/// H8 (checklist 12): the verified name of a hidden org is not routed: it gets the one 404 of the front, the same as
/// its slug host; the twin: after `org unhide` it routes again.
#[tokio::test]
async fn h8_hidden_org_names_are_not_routed() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    names.add("a", SHOP).await.unwrap();
    names.cname_to(SHOP, "a");
    names.verify("a", SHOP).await.unwrap();
    names.run(AdminOp::OrgHide { slug: "a".into() }).await.unwrap();
    for host in [SHOP, "a.example.test"] {
        let answer = names.request(host).await;
        assert_eq!((answer.status, answer.body.as_slice()), (404, NOT_FOUND_PAGE), "{host}");
    }
    names.run(AdminOp::OrgUnhide { slug: "a".into() }).await.unwrap();
    assert_eq!(names.request(SHOP).await.echo().values("ferrobase-org"), ["a"]);
}

/// H9 (checklist 4): a check whose DNS answer comes after the remove of the row writes nothing, also when another org
/// added the name in that time; the twin: the same check with no remove verifies the row.
#[tokio::test]
async fn h9_remove_during_verify() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    names.world.ready("b", 2).await;
    names.add("a", SHOP).await.unwrap();
    names.add("a", "other.example").await.unwrap();
    names.cname_to(SHOP, "a");
    names.cname_to("other.example", "a");
    names.advance(PENDING_EVERY);
    names.dns.hold();
    let hostnames = names.hostnames.clone();
    let checks = ferrobase_spawn::spawn(async move { hostnames.check_due().await });
    guarded(names.dns.in_flight_at_least(4)).await;
    names.remove("a", SHOP).await.unwrap();
    names.remove("a", "other.example").await.unwrap();
    names.add("b", "other.example").await.unwrap();
    names.dns.release();
    assert_eq!(guarded(checks).await.unwrap(), 2);
    assert_eq!(names.row(SHOP).await, None, "the removed row is not written again");
    assert_eq!(names.row("other.example").await, Some(("b".to_owned(), NameState::Pending, 0)), "b's row is not verified");
    assert_eq!(names.hostnames.table().entries(), Default::default());
    assert!(!names.name_events("a").await.iter().any(|(kind, _)| kind == "hostname_verified"));

    // The twin: a check with no remove verifies.
    names.add("a", SHOP).await.unwrap();
    names.advance(PENDING_EVERY);
    names.hostnames.check_due().await;
    assert_eq!(names.row(SHOP).await, Some(("a".to_owned(), NameState::Verified, 0)));
}

/// The settings lines of the ACME mode of `server`.
fn acme_lines(server: &AcmeServer) -> String {
    format!("[router.tls]\nmode = \"acme\"\ndirectory = \"{}\"\n", server.directory_url())
}

/// H10 (checklist 5): in ACME mode the certificate follows the row: asked for at `verified`, released at the remove,
/// at the demotion and at the hide of the org; a restart keeps the name of a verified row and releases the name of a
/// row that is no longer verified.
#[tokio::test]
async fn h10_cert_follows_the_row() {
    let world = World::start().await;
    let tls_clock = TestClock::at(NOW_MS);
    let server = AcmeServer::start(Arc::new(tls_clock.clone())).await;
    let roots = Roots::Only(vec![server.directory_root()]);
    let settings = world.settings_with(&acme_lines(&server), "").unwrap();
    let tls = Arc::new(RouterTls::start(&settings, &world.store, Arc::new(tls_clock.clone()), &roots).await.unwrap().unwrap());
    let names = Names::start_with(world, &acme_lines(&server), "", Some(Arc::clone(&tls))).await;
    names.world.ready("a", 1).await;
    let has = |names: &Names, name: &str| stored_names(names).contains(name);

    names.add("a", SHOP).await.unwrap();
    assert!(!has(&names, SHOP), "a pending name has no certificate");
    names.cname_to(SHOP, "a");
    names.verify("a", SHOP).await.unwrap();
    assert!(has(&names, SHOP), "the verify asks for the name");
    names.remove("a", SHOP).await.unwrap();
    assert!(!has(&names, SHOP), "the remove releases it");

    names.add("a", SHOP).await.unwrap();
    names.verify("a", SHOP).await.unwrap();
    assert!(has(&names, SHOP));
    names.dns.set_cname(SHOP, Lookup::NoRecords);
    for fails in 1..DEMOTE_AFTER {
        names.advance(VERIFIED_EVERY);
        names.hostnames.check_due().await;
        assert!(has(&names, SHOP), "after {fails} fails the name keeps its certificate");
    }
    names.advance(VERIFIED_EVERY);
    names.hostnames.check_due().await;
    assert_eq!(names.row(SHOP).await.map(|row| row.1), Some(NameState::Pending));
    assert!(!has(&names, SHOP), "the demotion releases it");

    names.cname_to(SHOP, "a");
    names.verify("a", SHOP).await.unwrap();
    assert!(has(&names, SHOP));
    names.run(AdminOp::OrgHide { slug: "a".into() }).await.unwrap();
    assert!(!has(&names, SHOP), "the hide releases it");
    names.run(AdminOp::OrgUnhide { slug: "a".into() }).await.unwrap();
    assert!(has(&names, SHOP), "the unhide asks for it again");

    // A restart: the verified name stays; a row that a write with no refresh made pending loses its name.
    names.add("a", "other.example").await.unwrap();
    names.cname_to("other.example", "a");
    names.verify("a", "other.example").await.unwrap();
    assert!(has(&names, "other.example"));
    let org = names.org("a").await;
    for _ in 0..DEMOTE_AFTER {
        names.world.store.record_hostname_check("other.example", &org.id, false, NOW_MS, DEMOTE_AFTER).await.unwrap();
    }
    assert!(has(&names, "other.example"), "no refresh ran");
    tls.end().await;
    let again = RouterTls::start(&names.settings, &names.world.store, Arc::new(tls_clock.clone()), &roots).await.unwrap().unwrap();
    assert!(has(&names, SHOP), "the restart keeps the name of a verified row");
    assert!(!has(&names, "other.example"), "the restart releases the name of a pending row");
    assert!(has(&names, "a.example.test"));
    again.end().await;
}

/// The counts of the reads of each whole list (orgs, host names, mail domains) from `before` to now.
fn reads_since(store: &Store, before: [usize; 3]) -> [usize; 3] {
    let now = store.list_reads();
    std::array::from_fn(|list| now[list] - before[list])
}

/// One change reads the orgs and each name table one time, and so does a change of an org with more than one name.
#[tokio::test]
async fn h10b_one_read_of_each_list_for_each_refresh() {
    let world = World::start().await;
    let tls_clock = TestClock::at(NOW_MS);
    let server = AcmeServer::start(Arc::new(tls_clock.clone())).await;
    let roots = Roots::Only(vec![server.directory_root()]);
    let settings = world.settings_with(&acme_lines(&server), "").unwrap();
    let tls = Arc::new(RouterTls::start(&settings, &world.store, Arc::new(tls_clock.clone()), &roots).await.unwrap().unwrap());
    let names = Names::start_with(world, &acme_lines(&server), "", Some(Arc::clone(&tls))).await;
    names.world.ready("a", 1).await;
    for name in ["n1.example", "n2.example", "n3.example"] {
        names.add("a", name).await.unwrap();
        names.cname_to(name, "a");
        names.verify("a", name).await.unwrap();
    }
    let before = names.world.store.list_reads();
    names.remove("a", "n1.example").await.unwrap();
    assert_eq!(reads_since(&names.world.store, before), [1, 1, 1], "a remove");
    let org = names.org("a").await;
    let before = names.world.store.list_reads();
    names.hostnames.org_changed(&org).await.unwrap();
    assert_eq!(reads_since(&names.world.store, before), [1, 1, 1], "a change of an org with two names");
    assert!(stored_names(&names).contains("n2.example") && stored_names(&names).contains("n3.example"));
    tls.end().await;
}

/// H11 (ruling 9, checklist 19): an org holds at most `router.hostnames.perOrg` (5) names: the sixth add is `limit`;
/// the twin: after a remove, the sixth add passes.
#[tokio::test]
async fn h11_per_org_limit() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    for n in 1..=5 {
        names.add("a", &format!("n{n}.example")).await.unwrap();
    }
    let refused = refusal(names.add("a", "n6.example").await);
    assert_eq!(refused, ("limit", 409));
    assert_eq!(names.world.store.hostnames_of(&names.org("a").await.id).await.unwrap().len(), 5);
    names.remove("a", "n1.example").await.unwrap();
    names.add("a", "n6.example").await.unwrap();
}

/// H12 (ruling 13): after `primary`, the next open's `set.json` has `http.publicUrl` of the primary name (and
/// `supervisor.verifyName` of the slug host), and the reset link of `operator.env` has that origin; an open before the
/// change keeps the old value; a primary that is not verified is refused, and a demoted primary gives the slug host again.
#[tokio::test]
async fn h12_primary_sets_the_public_url() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    let set_json = |names: &Names| -> Value {
        let path = names.world.root.join("orgs/a/runtime").join(SET_FILE);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    assert_eq!(names.request("a.example.test").await.status, 200, "the first open");
    let first = set_json(&names);
    assert_eq!(first["http.publicUrl"], "http://a.example.test:8080");
    assert_eq!(first["supervisor.verifyName"], "a.example.test");

    names.add("a", SHOP).await.unwrap();
    let primary = |name: &str| AdminOp::OrgHostnamePrimary { slug: "a".into(), name: Some(name.into()) };
    assert_eq!(code(names.run(primary(SHOP)).await), "not_verified", "a pending name");
    names.cname_to(SHOP, "a");
    names.verify("a", SHOP).await.unwrap();
    let answer = names.run(primary(SHOP)).await.unwrap();
    assert!(answer["note"].as_str().unwrap().contains("next open"), "{answer}");
    assert_eq!(names.request("a.example.test").await.status, 200);
    assert_eq!(set_json(&names), first, "the open before the change keeps the old value");

    // The next open builds again (the org files changed), so the test gives the org a build of the new files.
    guarded(names.world.lifecycle.close("a")).await.unwrap();
    let row = names.org("a").await;
    assert_eq!(row.primary_host.as_deref(), Some(SHOP));
    let plan = &names.world.settings.plans["shared"];
    let stamp = build_stamp(
        &OrgFiles::hash(&row, plan, &names.world.settings).unwrap(),
        &sha256_file(&names.world.settings.ferrobase_bin).unwrap(),
    );
    names.world.store.set_build("a", &format!("{:064x}-{:016x}", 1, 1), &stamp).await.unwrap();
    assert_eq!(names.request(SHOP).await.status, 200, "the next open");
    let next = set_json(&names);
    assert_eq!(next["http.publicUrl"], "http://shop.example:8080");
    assert_eq!(next["supervisor.verifyName"], "a.example.test", "the proof still names the slug host");

    // The reset link of an app with a reset path has the origin of the primary name, on the first line.
    let text = format!(
        "[router]\nbaseDomain = \"example.test\"\npublicScheme = \"https\"\nferrobaseBin = \"{}\"\n\n[router.http]\nbind = \"127.0.0.1:0\"\n\n\
         [apps]\none = {{ dir = \"{}\", resetPath = \"/reset#{{token}}\" }}\n\n[plans.shared]\nshared = true\n",
        names.world.settings.ferrobase_bin.display(),
        names.world.settings.app_dirs["one"].display(),
    );
    let reset = RouterSettings::parse(names.world.root.clone(), &text).unwrap();
    let contents = OrgFiles::contents(&row, &reset.plans["shared"], &reset).unwrap();
    assert_eq!(contents.env.lines().next(), Some("FERROBASE_AUTH_URLS_RESET=https://shop.example/reset#{token}"));
    assert_eq!(contents.set["http.publicUrl"], "https://shop.example");

    // A demoted primary keeps its flag, and the public URL is the slug host again until it is verified again.
    let org = names.org("a").await;
    for _ in 0..DEMOTE_AFTER {
        names.world.store.record_hostname_check(SHOP, &org.id, false, NOW_MS, DEMOTE_AFTER).await.unwrap();
    }
    let demoted = names.org("a").await;
    assert_eq!(demoted.primary_host, None);
    assert!(names.world.store.hostname(SHOP).await.unwrap().unwrap().primary, "the row keeps its flag");
    assert_eq!(OrgFiles::public_url(&demoted, &reset), "https://a.example.test");
    let contents = OrgFiles::contents(&demoted, &reset.plans["shared"], &reset).unwrap();
    assert_eq!(contents.env.lines().next(), Some("FERROBASE_AUTH_URLS_RESET=https://a.example.test/reset#{token}"));
}

/// H13 (ruling 3): with `router.tls.mode = files` and TLS in the front the pair covers only the base domain, so an add
/// is `not_configured`; the twins: files mode behind a proxy (`router.http.tls = false`) and no TLS take a name.
#[tokio::test]
async fn h13_files_mode_refuses_names() {
    let files = "[router.tls]\nmode = \"files\"\ncertFile = \"/srv/none/chain.pem\"\nkeyFile = \"/srv/none/key.pem\"\n";
    let names = Names::start(files, "").await;
    names.world.ready("a", 1).await;
    let refused = refusal(names.add("a", SHOP).await);
    assert_eq!(refused, ("not_configured", 409));
    assert_eq!(code(names.verify("a", SHOP).await), "not_configured");
    drop(names);
    for (router, http) in [(files, "tls = false"), ("", "")] {
        let names = Names::start(router, http).await;
        names.world.ready("a", 1).await;
        names.add("a", SHOP).await.unwrap_or_else(|error| panic!("{router} {http}: {error}"));
    }
}

/// H14 (ruling 11, checklist 19): at most 8 DNS lookups run at once: with 5 verifies (10 lookups) that wait, 8 reach
/// the DNS and no place is free; after the release each verify ends.
#[tokio::test]
async fn h14_eight_lookups_at_once() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    let org = names.org("a").await;
    for n in 1..=5 {
        names.add("a", &format!("n{n}.example")).await.unwrap();
    }
    names.dns.hold();
    let tasks: Vec<_> = (1..=5)
        .map(|n| {
            let (hostnames, org) = (names.hostnames.clone(), org.clone());
            ferrobase_spawn::spawn(async move { hostnames.verify(&org, &format!("n{n}.example")).await })
        })
        .collect();
    guarded(names.dns.in_flight_at_least(MAX_LOOKUPS)).await;
    assert_eq!((names.dns.in_flight(), names.hostnames.free_lookups()), (8, 0));
    names.dns.release();
    for task in tasks {
        assert_eq!(guarded(task).await.unwrap().unwrap()["proved"], false);
    }
    assert_eq!(names.hostnames.free_lookups(), 8);
}

/// The names in ACME mode, with the test ACME server (kept alive), the TLS service and its roots.
struct AcmeNames {
    names: Names,
    tls: Arc<RouterTls>,
    tls_clock: TestClock,
    roots: Roots,
    _server: AcmeServer,
}

impl AcmeNames {
    async fn start() -> AcmeNames {
        AcmeNames::start_with(World::start().await, "").await
    }

    /// The same over `world`, with the more lines `more` of `[router]` after the TLS table (for example `[router.mail]`).
    async fn start_with(world: World, more: &str) -> AcmeNames {
        let tls_clock = TestClock::at(NOW_MS);
        let server = AcmeServer::start(Arc::new(tls_clock.clone())).await;
        let roots = Roots::Only(vec![server.directory_root()]);
        let lines = format!("{}{more}", acme_lines(&server));
        let settings = world.settings_with(&lines, "").unwrap();
        let tls = Arc::new(RouterTls::start(&settings, &world.store, Arc::new(tls_clock.clone()), &roots).await.unwrap().unwrap());
        let names = Names::start_with(world, &lines, "", Some(Arc::clone(&tls))).await;
        AcmeNames { names, tls, tls_clock, roots, _server: server }
    }

    /// A restart of the TLS service over the same store (the old one ends first).
    async fn restart_tls(&self) -> RouterTls {
        self.tls.end().await;
        let store = &self.names.world.store;
        RouterTls::start(&self.names.settings, store, Arc::new(self.tls_clock.clone()), &self.roots).await.unwrap().unwrap()
    }
}

/// Adds `name` to the org `slug` and verifies it with a CNAME.
async fn verified(names: &Names, slug: &str, name: &str) {
    names.add(slug, name).await.unwrap();
    names.cname_to(name, slug);
    assert_eq!(names.verify(slug, name).await.unwrap()["proved"], true, "{name}");
}

/// The answer of a GET of `path` on the host `host` from the port-80 router at `address`.
async fn plain(address: SocketAddr, host: &str, path: &str) -> Answer {
    let stream = tokio::net::TcpStream::connect(address).await.unwrap();
    Answer::parse(exchange_on(stream, &get(host, path, "")).await)
}

/// H15 (ruling 3, fix round 1 C1): on the port-80 router a verified custom host name gets the 308 to `https`; a pending
/// or unknown name keeps the 421; the challenge path answers for any host.
#[tokio::test]
async fn h15_http01_redirects_verified_names() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    verified(&names, "a", SHOP).await;
    names.add("a", "pending.example").await.unwrap();
    // A verified name of a hidden, an archived and a purging org (fix round 2 F1): hidden means no name.
    for (slug, n, name) in [("h", 2, "hidden.example"), ("r", 3, "archived.example"), ("p", 4, "purging.example")] {
        names.world.ready(slug, n).await;
        verified(&names, slug, name).await;
    }
    names.run(AdminOp::OrgHide { slug: "h".into() }).await.unwrap();
    names.run(AdminOp::OrgDelete { slug: "r".into() }).await.unwrap();
    names.run(AdminOp::OrgDelete { slug: "p".into() }).await.unwrap();
    // A purge that a stop cut before the rows went; the run of the checks reads the table again.
    names.world.store.change_org("p", OrgChange::Status(OrgStatus::Purging), "purging", NOW_MS, None).await.unwrap();
    names.hostnames.check_due().await;
    let challenges = Challenges::default();
    challenges.put("tok-1", "tok-1.thumb");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let serving = ferrobase_spawn::spawn(serve_http01(listener, challenges, Arc::clone(&names.settings), names.hostnames.table()));

    let answer = plain(address, "Shop.Example.", "/x?y=1").await;
    assert_eq!(answer.status, 308, "a verified name");
    assert_eq!(answer.header("location"), ["https://shop.example:8080/x?y=1"]);
    for host in ["pending.example", "evil.example", "hidden.example", "archived.example", "purging.example"] {
        let answer = plain(address, host, "/").await;
        assert_eq!((answer.status, answer.code()), (421, "unknown_host".to_owned()), "{host}");
    }
    for host in [SHOP, "pending.example", "evil.example", "hidden.example"] {
        let answer = plain(address, host, "/.well-known/acme-challenge/tok-1").await;
        assert_eq!((answer.status, answer.body.as_slice()), (200, &b"tok-1.thumb"[..]), "{host}");
    }
    serving.abort();
}

/// H16 (fix round 1 I3): the purge of an org frees its names: no row stays, and another org can add a name of it.
#[tokio::test]
async fn h16_purge_frees_the_names() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    names.world.ready("b", 2).await;
    verified(&names, "a", SHOP).await;
    names.add("a", "other.example").await.unwrap();
    assert_eq!(code(names.add("b", SHOP).await), "hostname_taken", "the twin: before the purge the name is a's");
    names.run(AdminOp::OrgDelete { slug: "a".into() }).await.unwrap();
    names.run(AdminOp::OrgPurge { slug: "a".into(), confirm: "a".into() }).await.unwrap();
    assert_eq!(names.world.store.hostnames_of(&names.org("a").await.id).await.unwrap(), Vec::new());
    assert_eq!(names.hostnames.table().slug_of(SHOP), None);
    names.add("b", SHOP).await.unwrap();
    names.add("b", "other.example").await.unwrap();
}

/// H17 (fix round 1 I3): `org delete` (archived) releases the certificate of each custom name of the org.
#[tokio::test]
async fn h17_delete_releases_the_certificate() {
    let acme = AcmeNames::start().await;
    let names = &acme.names;
    names.world.ready("a", 1).await;
    verified(names, "a", SHOP).await;
    assert!(stored_names(names).contains(SHOP), "the twin: a verified name of an active org has its certificate");
    names.run(AdminOp::OrgDelete { slug: "a".into() }).await.unwrap();
    assert!(!stored_names(names).contains(SHOP), "the delete releases it");
    acme.tls.end().await;
}

/// H18 (fix round 1 I3): a start of `Hostnames` removes the rows of an org whose purge a stop cut (`purging`); the rows
/// of another org stay.
#[tokio::test]
async fn h18_start_removes_the_names_of_a_cut_purge() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    names.world.ready("b", 2).await;
    verified(&names, "a", SHOP).await;
    verified(&names, "b", "other.example").await;
    names.world.store.change_org("a", OrgChange::Status(OrgStatus::Purging), "purging", NOW_MS, None).await.unwrap();
    let again = Hostnames::start(
        names.world.store.clone(),
        Arc::clone(&names.settings),
        names.dns.clone(),
        Arc::new(names.clock.clone()),
        names.world.lifecycle.clone(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(names.world.store.hostnames_of(&names.org("a").await.id).await.unwrap(), Vec::new());
    assert_eq!(names.row("other.example").await, Some(("b".to_owned(), NameState::Verified, 0)), "the twin: b keeps its row");
    let table: Vec<(String, String)> = again.table().entries().into_iter().collect();
    assert_eq!(table, [("other.example".to_owned(), "b".to_owned())]);
}

/// H19 (fix round 1 M2): when the rows of a purged org cannot be removed, the purge fails and the org stays `purging`;
/// the twin: a second purge removes them.
#[tokio::test]
async fn h19_purge_fails_when_the_names_stay() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    verified(&names, "a", SHOP).await;
    names.run(AdminOp::OrgDelete { slug: "a".into() }).await.unwrap();
    names.world.store.fail_hostname_deletes(true).await.unwrap();
    let purge = || AdminOp::OrgPurge { slug: "a".into(), confirm: "a".into() };
    assert_eq!(code(names.run(purge()).await), "store_failed", "the purge fails");
    assert_eq!(names.org("a").await.status, OrgStatus::Purging);
    assert_eq!(names.row(SHOP).await.map(|row| row.0), Some("a".to_owned()), "the row stays");
    names.world.store.fail_hostname_deletes(false).await.unwrap();
    names.run(purge()).await.unwrap();
    assert_eq!(names.row(SHOP).await, None);
}

/// H20 (fix round 1 M3): each run of the checks reads the table of the front again, also with no row due: a change that
/// no refresh followed does not leave a stale table.
#[tokio::test]
async fn h20_check_reloads_the_table() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    verified(&names, "a", SHOP).await;
    let org = names.org("a").await;
    for _ in 0..DEMOTE_AFTER {
        names.world.store.record_hostname_check(SHOP, &org.id, false, NOW_MS, DEMOTE_AFTER).await.unwrap();
    }
    assert_eq!(names.hostnames.table().slug_of(SHOP).as_deref(), Some("a"), "no refresh ran");
    assert_eq!(names.hostnames.check_due().await, 0, "no row is due");
    assert_eq!(names.hostnames.table().slug_of(SHOP), None, "the run read the table again");
}

/// H21 (fix round 1 M4): a move to an org that holds `router.hostnames.perOrg` names is `limit`, and the row stays.
#[tokio::test]
async fn h21_move_refused_by_limit() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    names.world.ready("b", 2).await;
    verified(&names, "a", SHOP).await;
    for n in 1..=5 {
        names.add("b", &format!("n{n}.example")).await.unwrap();
    }
    names.cname_to(SHOP, "b");
    assert_eq!(refusal(names.verify("b", SHOP).await), ("limit", 409));
    assert_eq!(names.row(SHOP).await, Some(("a".to_owned(), NameState::Verified, 0)));
    assert!(!names.name_events("a").await.iter().any(|(kind, _)| kind == "hostname_moved"));
    names.remove("b", "n1.example").await.unwrap();
    names.verify("b", SHOP).await.unwrap();
    assert_eq!(names.row(SHOP).await, Some(("b".to_owned(), NameState::Verified, 0)), "the twin: with a free place it moves");
}

/// H22 (fix round 1 M4): the front finds a verified name in any case, with a last dot and a port; an `xn--` name (an
/// IDNA name) is a valid name.
#[tokio::test]
async fn h22_host_forms_and_idna() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    verified(&names, "a", SHOP).await;
    verified(&names, "a", "xn--bcher-kva.example").await;
    for host in ["Shop.Example.:8080", "SHOP.EXAMPLE", "XN--Bcher-KVA.Example.:8080"] {
        assert_eq!(names.request(host).await.echo().values("ferrobase-org"), ["a"], "{host}");
    }
}

/// H23 (fix round 1 M4, R-T4a): a restart with a hidden org that has a verified name: the name is not routed (the one
/// 404) and has no certificate, also after a hide that a stop cut (its certificate was still stored).
#[tokio::test]
async fn h23_restart_with_a_hidden_org() {
    let acme = AcmeNames::start().await;
    let names = &acme.names;
    names.world.ready("a", 1).await;
    verified(names, "a", SHOP).await;
    // A cut hide: the flag is written, and the certificate is still stored.
    names.world.store.change_org("a", OrgChange::Hidden(true), "hidden", NOW_MS, None).await.unwrap();
    assert!(stored_names(names).contains(SHOP));
    let again = acme.restart_tls().await;
    assert!(!stored_names(names).contains(SHOP), "the restart releases the name of a hidden org");
    let answer = names.request(SHOP).await;
    assert_eq!((answer.status, answer.body.as_slice()), (404, NOT_FOUND_PAGE));
    again.end().await;
}

/// H24 (fix round 1 M4): an add or a verify on an archived org is `bad_status`; the twin: an active org adds.
#[tokio::test]
async fn h24_add_on_an_archived_org() {
    let names = Names::start("", "").await;
    names.world.ready("a", 1).await;
    names.world.ready("b", 2).await;
    names.run(AdminOp::OrgDelete { slug: "a".into() }).await.unwrap();
    assert_eq!(refusal(names.add("a", SHOP).await), ("bad_status", 409));
    assert_eq!(refusal(names.verify("a", SHOP).await), ("bad_status", 409));
    assert_eq!(names.row(SHOP).await, None);
    names.add("b", SHOP).await.unwrap();
}

/// H25 (fix round 2 F4): a change of a custom name keeps a name that the router still wants for another reason: the
/// MX host of the router, which an org also holds as a verified custom name (it was added before the MX host was
/// set). A hide of the org, a demote and a remove of the row keep the MX certificate; the twin: another name of the
/// org is released at the hide.
#[tokio::test]
async fn h25_refresh_keeps_the_mx_name() {
    const MX: &str = "mail.example";
    let world = World::start().await;
    world.ready("a", 1).await;
    let org = world.store.org_by_slug("a").await.unwrap().unwrap();
    world.store.add_hostname(&org.id, MX, NOW_MS, 5).await.unwrap();
    world.store.record_hostname_check(MX, &org.id, true, NOW_MS, DEMOTE_AFTER).await.unwrap();
    let acme = AcmeNames::start_with(world, &format!("[router.mail]\nmxHostname = \"{MX}\"\n")).await;
    let names = &acme.names;
    verified(names, "a", SHOP).await;
    assert!(stored_names(names).contains(MX) && stored_names(names).contains(SHOP));

    names.run(AdminOp::OrgHide { slug: "a".into() }).await.unwrap();
    assert!(!stored_names(names).contains(SHOP), "the twin: the hide releases another name of the org");
    assert!(stored_names(names).contains(MX), "the hide keeps the MX name");
    names.run(AdminOp::OrgUnhide { slug: "a".into() }).await.unwrap();

    names.dns.set_cname(MX, Lookup::NoRecords);
    for _ in 0..DEMOTE_AFTER {
        names.advance(VERIFIED_EVERY);
        names.hostnames.check_due().await;
    }
    assert_eq!(names.row(MX).await.map(|row| row.1), Some(NameState::Pending), "the row is demoted");
    assert!(stored_names(names).contains(MX), "the demote keeps the MX name");
    names.remove("a", MX).await.unwrap();
    assert!(stored_names(names).contains(MX), "the remove keeps the MX name");
    acme.tls.end().await;
}
