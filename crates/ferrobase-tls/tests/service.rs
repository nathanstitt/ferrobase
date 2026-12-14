//! Tests of the ACME mode of the `Tls` service (part 1e-8, Task 6): the first orders, a restart over stored rows, the
//! renewal at a third of the life, a failed renewal, the back-off and the stop. The `TestClock` moves every time; a test
//! waits on a watch, a count or a log line, never on time.
mod common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use common::{guard, handshake_leaf, listen, serial_of, try_handshake};
use ferrobase_data::{Clock, TestClock};
use ferrobase_testlog::Capturing;
use ferrobase_tls::TlsError;
use ferrobase_tls::acme::{AcmeConfig, ChallengeKind};
use ferrobase_tls::acme_http::{OwnedClient, Roots};
use ferrobase_tls::listener::TlsListener;
use ferrobase_tls::resolver::ACME_TLS_ALPN;
use ferrobase_tls::service::{Mode, Tls, TlsConfig, TlsGuard};
use ferrobase_tls::store::{CertStore, MemoryStore};
use ferrobase_tls::test_acme::{AcmeServer, Step};
use rustls::sign::CertifiedKey;

const NOW_MS: i64 = 1_700_000_000_000;
const MINUTE: Duration = Duration::from_secs(60);
const DAY: Duration = Duration::from_secs(86_400);
const DAY_MS: i64 = 86_400_000;
const MINUTE_MS: i64 = 60_000;

/// The clock that the service gets: the test clock, with the times that each sleep waits for.
struct Counting {
    inner: Arc<TestClock>,
    targets: Mutex<Vec<i64>>,
}

impl Clock for Counting {
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }

    fn sleep_until(&self, at_ms: i64) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
        self.targets.lock().unwrap_or_else(PoisonError::into_inner).push(at_ms);
        self.inner.sleep_until(at_ms)
    }
}

/// One test ACME server, one store and one clock (shared by the server, so the times of an issued leaf follow the
/// clock that the test moves).
struct Fixture {
    clock: Arc<TestClock>,
    counting: Arc<Counting>,
    server: AcmeServer,
    client: Arc<OwnedClient>,
    store: Arc<MemoryStore>,
}

/// A started service with its listener.
struct Running {
    tls: Arc<Tls>,
    guard: TlsGuard,
    address: SocketAddr,
    _listener: TlsListener,
}

impl Fixture {
    async fn new() -> Fixture {
        let clock = Arc::new(TestClock::at(NOW_MS));
        let server = AcmeServer::start(clock.clone()).await;
        // The client has a clock of its own that no test moves.
        let client_clock = Arc::new(TestClock::at(NOW_MS));
        let client = Arc::new(OwnedClient::new(&Roots::Only(vec![server.directory_root()]), client_clock).expect("a client"));
        let counting = Arc::new(Counting { inner: clock.clone(), targets: Mutex::default() });
        Fixture { clock, counting, server, client, store: Arc::new(MemoryStore::default()) }
    }

    fn config(&self, domains: &[&str]) -> TlsConfig {
        let store: Arc<dyn CertStore> = self.store.clone();
        let acme = AcmeConfig { directory: self.server.directory_url(), email: None, challenge: ChallengeKind::TlsAlpn01 };
        TlsConfig {
            domains: domains.iter().map(|name| (*name).to_owned()).collect(),
            mode: Mode::Acme { config: acme, client: self.client.clone(), store },
            clock: self.counting.clone(),
        }
    }

    /// Starts the service, serves its resolver on a loopback port and routes each name to it.
    async fn run(&self, domains: &[&str]) -> Running {
        let (tls, guard) = Tls::start(self.config(domains)).await.expect("a service");
        let (address, listener) = listen(&tls.resolver()).await;
        for name in domains {
            self.server.route(name, Some(address), None);
        }
        Running { tls, guard, address, _listener: listener }
    }

    /// The times that a sleep of the service waited for, in order (the deadline of each order is among them).
    fn targets(&self) -> Vec<i64> {
        self.counting.targets.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn advance(&self, by: Duration) {
        self.clock.advance(by);
    }
}

impl Running {
    /// Waits until the renewal tasks have entered `count` sleeps in all (each sleep that a task enters adds one).
    async fn sleeps(&self, count: usize) {
        let mut waiting = self.tls.renewals_waiting();
        guard(waiting.wait_for(|entered| *entered >= count)).await.expect("the count");
    }

    /// Waits until `count` orders have failed.
    async fn failures(&self, count: u64) {
        let mut failures = self.tls.failures();
        guard(failures.wait_for(|failed| *failed >= count)).await.expect("the count");
    }

    /// Waits until the certificate of `name` is served and gives its watch.
    async fn certificate(&self, name: &str) -> tokio::sync::watch::Receiver<Arc<CertifiedKey>> {
        guard(self.tls.certificate(name)).await.expect("a certificate")
    }
}

/// The serial of the leaf that a watch holds.
fn watched_serial(watch: &tokio::sync::watch::Receiver<Arc<CertifiedKey>>) -> Vec<u8> {
    let key = watch.borrow().clone();
    serial_of(key.cert.first().expect("a leaf").as_ref())
}

/// The serials of the issued leaves of `name`, in order.
fn issued_serials(server: &AcmeServer, name: &str) -> Vec<Vec<u8>> {
    server.issued().into_iter().filter(|issued| issued.name == name).map(|issued| issued.serial).collect()
}

/// The serial of the stored row of `name`.
fn stored_serial(store: &MemoryStore, name: &str) -> Vec<u8> {
    let (rows, _) = store.load().expect("rows");
    let row = rows.into_iter().find(|row| row.name == name).expect("a row");
    let pem = rustls_pki_types::pem::PemObject::pem_slice_iter(row.chain_pem.as_bytes());
    let leaf: rustls_pki_types::CertificateDer<'_> = pem.map(|leaf| leaf.expect("a PEM")).next().expect("a leaf");
    serial_of(leaf.as_ref())
}

fn events(log: &Capturing, event: &str) -> Vec<ferrobase_testlog::Event> {
    log.all().into_iter().filter(|line| line.field("event") == Some(event)).collect()
}

#[tokio::test]
async fn the_first_start_orders_each_name() {
    let fixture = Fixture::new().await;
    let run = fixture.run(&["a.example", "b.example"]).await;

    let a = run.certificate("a.example").await;
    let b = run.certificate("b.example").await;
    assert_eq!(fixture.server.issued().len(), 2);
    assert_eq!(fixture.store.saves(), 2);
    assert_eq!(issued_serials(&fixture.server, "a.example"), vec![watched_serial(&a)]);
    assert_eq!(issued_serials(&fixture.server, "b.example"), vec![watched_serial(&b)]);
    assert_eq!(stored_serial(&fixture.store, "a.example"), watched_serial(&a));
    assert_eq!(stored_serial(&fixture.store, "b.example"), watched_serial(&b));
    // The listener serves what the watch holds.
    assert_eq!(serial_of(&handshake_leaf(run.address, Some("a.example")).await), watched_serial(&a));
    assert_eq!(serial_of(&handshake_leaf(run.address, Some("b.example")).await), watched_serial(&b));

    // The twin: a name that the list does not have gets no certificate and no order.
    assert_eq!(run.tls.certificate("c.example").await.unwrap_err(), TlsError::NotManaged);
    assert_eq!(fixture.server.issued().len(), 2);
}

#[tokio::test]
async fn a_restart_serves_the_stored_rows() {
    let fixture = Fixture::new().await;
    let first = fixture.run(&["a.example", "b.example"]).await;
    let a = first.certificate("a.example").await;
    first.certificate("b.example").await;
    let old_serial = watched_serial(&a);
    first.sleeps(2).await;
    first.guard.end().await;
    assert_eq!(fixture.server.issued().len(), 2);

    let second = fixture.run(&["a.example", "b.example"]).await;
    let a = second.certificate("a.example").await;
    second.certificate("b.example").await;
    assert_eq!(watched_serial(&a), old_serial, "the stored leaf is served");
    assert_eq!(serial_of(&handshake_leaf(second.address, Some("a.example")).await), old_serial);
    // Each task of the second service waits for its renewal time; no order was made.
    second.sleeps(2).await;
    assert_eq!(fixture.server.issued().len(), 2);
    assert_eq!(fixture.store.saves(), 2);
}

#[tokio::test]
async fn renewal_at_a_third_of_the_life() {
    let fixture = Fixture::new().await;
    let run = fixture.run(&["a.example", "b.example"]).await;
    let mut a = run.certificate("a.example").await;
    let mut b = run.certificate("b.example").await;
    run.sleeps(2).await;
    let (old_a, old_b) = (watched_serial(&a), watched_serial(&b));

    // Both tasks wait for exactly one third of the life before the end: 30 days before `not_after`.
    let targets = fixture.targets();
    for issued in fixture.server.issued() {
        assert!(targets.contains(&(issued.not_after_ms - 30 * DAY_MS)), "a task waits for the renewal time");
    }

    // The clock reaches day 59: a sleep ends only at its time, so no task woke.
    fixture.advance(59 * DAY);
    assert_eq!(fixture.server.issued().len(), 2);
    assert_eq!(fixture.store.saves(), 2);

    fixture.advance(DAY);
    guard(a.changed()).await.expect("a new certificate of a");
    guard(b.changed()).await.expect("a new certificate of b");
    assert_ne!(watched_serial(&a), old_a);
    assert_ne!(watched_serial(&b), old_b);
    assert_eq!(fixture.server.issued().len(), 4);
    assert_eq!(fixture.store.saves(), 4);
    assert_eq!(stored_serial(&fixture.store, "a.example"), watched_serial(&a));
    assert_eq!(stored_serial(&fixture.store, "b.example"), watched_serial(&b));
    assert_eq!(serial_of(&handshake_leaf(run.address, Some("a.example")).await), watched_serial(&a));
}

#[tokio::test]
async fn a_failed_renewal_keeps_the_old_certificate() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let fixture = Fixture::new().await;
    let run = fixture.run(&["a.example"]).await;
    let mut a = run.certificate("a.example").await;
    run.sleeps(1).await;
    let old = watched_serial(&a);
    let old_key = a.borrow().clone();

    fixture.server.fail_next(Step::Finalize, 1);
    fixture.advance(60 * DAY);
    run.failures(1).await;
    // The back-off sleep is the second sleep that the task enters; the clock moves only after it.
    run.sleeps(2).await;
    let lines = events(&log, "tls_renewal_failed");
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].level, tracing::Level::ERROR);
    assert_eq!(lines[0].fields.keys().map(String::as_str).collect::<Vec<_>>(), vec!["code", "event"]);
    assert_eq!(lines[0].field("code"), Some("acme_problem"));
    assert!(Arc::ptr_eq(&old_key, &*a.borrow()), "the old certificate stays");
    assert_eq!(serial_of(&handshake_leaf(run.address, Some("a.example")).await), old);
    assert_eq!(fixture.store.saves(), 1);

    // The twin: after the back-off, the same renewal passes.
    fixture.advance(5 * MINUTE);
    guard(a.changed()).await.expect("a new certificate");
    assert_ne!(watched_serial(&a), old);
    assert_eq!(serial_of(&handshake_leaf(run.address, Some("a.example")).await), watched_serial(&a));
    assert_eq!(events(&log, "tls_renewal_failed").len(), 1);
    // One line for the first order and one for the renewal.
    assert_eq!(events(&log, "tls_renewed").len(), 2);
}

#[tokio::test]
async fn the_backoff_doubles() {
    let fixture = Fixture::new().await;
    let run = fixture.run(&["a.example"]).await;
    let mut a = run.certificate("a.example").await;
    run.sleeps(1).await;
    let old = watched_serial(&a);

    fixture.server.fail_next(Step::Finalize, 3);
    fixture.advance(60 * DAY);
    // Each back-off is twice the one before: 5, 10 and 20 minutes after the try that failed.
    for (round, wait_minutes) in [5_u32, 10, 20].into_iter().enumerate() {
        let failed = round as u64 + 1;
        run.failures(failed).await;
        // The task enters its back-off sleep after the failure; the clock moves only after that.
        run.sleeps(round + 2).await;
        let due = fixture.clock.now_ms() + i64::from(wait_minutes) * MINUTE_MS;
        assert_eq!(fixture.targets().last(), Some(&due), "the back-off of round {failed}");
        fixture.advance(MINUTE * (wait_minutes - 1));
        assert_eq!(*run.tls.failures().borrow(), failed, "no try before the back-off ends");
        fixture.advance(MINUTE);
    }
    guard(a.changed()).await.expect("a new certificate after the last fault");
    assert_ne!(watched_serial(&a), old);
    assert_eq!(*run.tls.failures().borrow(), 3);
    assert_eq!(fixture.server.issued().len(), 2);
}

#[tokio::test]
async fn the_stop_ends_the_tasks() {
    let fixture = Fixture::new().await;
    let hold = fixture.server.hold(Step::Validation);
    let run = fixture.run(&["a.example", "b.example"]).await;
    guard(hold.reached()).await;
    // The challenge is live while the order is held (the twin of the check after the stop).
    assert!(try_handshake(run.address, Some("a.example"), &[ACME_TLS_ALPN]).await.is_some());

    let tls = run.tls.clone();
    let waiting = tokio::spawn(async move { tls.certificate("b.example").await.map(|_| ()) });
    guard(run.guard.end()).await;
    assert_eq!(guard(waiting).await.expect("the task"), Err(TlsError::Stopped));
    assert_eq!(run.tls.certificate("a.example").await.unwrap_err(), TlsError::Stopped);
    assert!(try_handshake(run.address, Some("a.example"), &[ACME_TLS_ALPN]).await.is_none(), "the challenge is withdrawn");
    assert_eq!(fixture.store.saves(), 0);
    assert_eq!(fixture.server.issued().len(), 0);
    drop(hold);
}
