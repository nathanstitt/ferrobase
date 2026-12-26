//! Tests of the ACME mode of the `Tls` service (part 1e-8, Task 6): the first orders, a restart over stored rows, the
//! renewal at a third of the life, a failed renewal, the back-off and the stop. The `TestClock` moves every time; a test
//! waits on a watch, a count or a log line, never on time.
use crate::common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use std::sync::atomic::{AtomicBool, Ordering};

use common::{LEAF_KEY_PEM, OTHER_KEY_PEM, guard, handshake_leaf, listen, self_signed, serial_of, try_handshake};
use ferrobase_data::{Clock, TestClock};
use ferrobase_testlog::Capturing;
use ferrobase_tls::TlsError;
use ferrobase_tls::acme::{AcmeConfig, ChallengeKind};
use ferrobase_tls::acme_http::{OwnedClient, Roots};
use ferrobase_tls::listener::TlsListener;
use ferrobase_tls::resolver::ACME_TLS_ALPN;
use ferrobase_tls::service::{Mode, Tls, TlsConfig, TlsGuard};
use ferrobase_tls::store::{CertRow, CertStore, MemoryStore, NameRow};
use ferrobase_tls::test_acme::{AcmeServer, Step};
use rustls::sign::CertifiedKey;
use zeroize::Zeroizing;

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

    fn config(&self, store: Arc<dyn CertStore>, domains: &[&str]) -> TlsConfig {
        let acme = AcmeConfig { directory: self.server.directory_url(), email: None, challenge: ChallengeKind::TlsAlpn01 };
        TlsConfig {
            domains: domains.iter().map(|name| (*name).to_owned()).collect(),
            mode: Mode::Acme { config: acme, client: self.client.clone(), store },
            clock: self.counting.clone(),
            packages: Vec::new(),
            max_names: ferrobase_tls::service::MAX_DYNAMIC_NAMES,
        }
    }

    /// Starts the service, serves its resolver on a loopback port and routes each name to it.
    async fn run(&self, domains: &[&str]) -> Running {
        self.run_with(self.store.clone(), domains).await
    }

    /// As `run`, over a store of the test.
    async fn run_with(&self, store: Arc<dyn CertStore>, domains: &[&str]) -> Running {
        let (tls, guard) = Tls::start(self.config(store, domains)).await.expect("a service");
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

    // The clock reaches day 59: a sleep ends only at its time (the targets above), so no task woke.
    fixture.advance(59 * DAY);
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

/// An operator reads the renewal time from the log: `tls_renewed` has it, as `renew_at_ms`, next to `not_after_ms`.
#[tokio::test]
async fn the_renewed_line_tells_the_renewal_time() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let fixture = Fixture::new().await;
    let run = fixture.run(&["a.example"]).await;
    run.certificate("a.example").await;

    let row = fixture.store.load().expect("rows").0.remove(0);
    let key = rustls_pki_types::PrivateKeyDer::Pkcs8(rustls_pki_types::PrivatePkcs8KeyDer::from(row.key_der.to_vec()));
    let certified = ferrobase_tls::certified::parse_chain_and_key(row.chain_pem.as_bytes(), key).expect("the stored chain parses");
    let lines = events(&log, "tls_renewed");
    assert_eq!(lines.len(), 1);
    let expected = ferrobase_tls::certified::renew_at(certified.not_before_ms, certified.not_after_ms);
    assert_eq!(lines[0].field("renew_at_ms"), Some(expected.to_string().as_str()));
    assert_eq!(lines[0].field("not_after_ms"), Some(certified.not_after_ms.to_string().as_str()));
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
    fail_in_rounds(&fixture, &run, &[5, 10, 20]).await;
    guard(a.changed()).await.expect("a new certificate after the last fault");
    assert_ne!(watched_serial(&a), old);
    assert_eq!(*run.tls.failures().borrow(), 3);
    assert_eq!(fixture.server.issued().len(), 2);
}

/// Each round: waits for a failed order and for the back-off sleep that follows it, checks that the sleep ends
/// `minutes` after the failure (the clock does not move before, so no try can come earlier), and moves the clock there.
async fn fail_in_rounds(fixture: &Fixture, run: &Running, waits: &[u32]) {
    for (round, minutes) in waits.iter().enumerate() {
        let failed = round as u64 + 1;
        run.failures(failed).await;
        // The task enters its back-off sleep after the failure; the clock moves only after that.
        run.sleeps(round + 2).await;
        let due = fixture.clock.now_ms() + i64::from(*minutes) * MINUTE_MS;
        assert_eq!(fixture.targets().last(), Some(&due), "the back-off of round {failed}");
        fixture.advance(MINUTE * *minutes);
    }
}

#[tokio::test]
async fn the_backoff_stops_at_six_hours() {
    let fixture = Fixture::new().await;
    let run = fixture.run(&["a.example"]).await;
    let mut a = run.certificate("a.example").await;
    run.sleeps(1).await;
    let old = watched_serial(&a);

    fixture.server.fail_next(Step::Finalize, 9);
    fixture.advance(60 * DAY);
    // 5, 10, 20, 40, 80, 160, 320 minutes, then 360 (6 h) twice: the next doubling is cut.
    fail_in_rounds(&fixture, &run, &[5, 10, 20, 40, 80, 160, 320, 360, 360]).await;
    guard(a.changed()).await.expect("a new certificate after the last fault");
    assert_ne!(watched_serial(&a), old);
    assert_eq!(*run.tls.failures().borrow(), 9);
}

/// A stored row of a fixed key and serial that is valid from `from_secs` to `to_secs` (Unix seconds).
fn stored_row(name: &str, from_secs: i64, to_secs: i64, serial: u64) -> CertRow {
    let chain = self_signed(&[name], from_secs, to_secs, serial, LEAF_KEY_PEM);
    let key = rcgen::KeyPair::from_pem(LEAF_KEY_PEM).expect("a fixed key");
    // The directory is the one of the fixture's server: `Fixture::keep` sets it.
    CertRow {
        name: name.to_owned(),
        directory: String::new(),
        chain_pem: chain,
        key_der: Zeroizing::new(key.serialize_der()),
        not_after_ms: to_secs * 1000,
    }
}

impl Fixture {
    /// Stores `row` as a row that the ACME service of this fixture issued.
    fn keep(&self, row: &CertRow) {
        self.store.save(&CertRow { directory: self.server.directory_url(), ..row.clone() }).expect("a row");
    }
}

/// A stored row that another directory issued is not served: the service orders a new certificate at once and stores it
/// under its own directory. The twin (the same row under the directory of the service) is served and not ordered again.
#[tokio::test]
async fn a_stored_row_of_another_directory_is_not_served() {
    let now = NOW_MS / 1000;
    let row = stored_row("a.example", now - 86_400, now + 90 * 86_400, 7);

    let fixture = Fixture::new().await;
    fixture.store.save(&CertRow { directory: "https://acme-staging.example/directory".to_owned(), ..row.clone() }).expect("a row");
    let run = fixture.run(&["a.example"]).await;
    let a = run.certificate("a.example").await;
    assert_ne!(watched_serial(&a), vec![7], "the staging certificate is not served");
    assert_eq!(fixture.server.issued().len(), 1, "an order starts");
    let stored = fixture.store.load().expect("rows").0;
    assert_eq!(stored[0].directory, fixture.server.directory_url(), "the new row records its directory");

    let twin = Fixture::new().await;
    twin.keep(&row);
    let run = twin.run(&["a.example"]).await;
    let a = run.certificate("a.example").await;
    run.sleeps(1).await;
    assert_eq!(watched_serial(&a), vec![7]);
    assert_eq!(twin.server.issued().len(), 0);
}

#[tokio::test]
async fn a_stored_row_inside_its_validity_is_served_and_not_ordered_again() {
    let now = NOW_MS / 1000;
    // The second row starts 30 s ahead: inside the allowance of 60 s that a fresh order has too.
    for (from, serial) in [(now - 86_400, 7_u64), (now + 30, 8)] {
        let fixture = Fixture::new().await;
        fixture.keep(&stored_row("a.example", from, now + 90 * 86_400, serial));
        let run = fixture.run(&["a.example"]).await;
        let a = run.certificate("a.example").await;
        run.sleeps(1).await;
        assert_eq!(watched_serial(&a), vec![u8::try_from(serial).expect("a byte")]);
        assert_eq!(fixture.server.issued().len(), 0, "no order for a row that is in use");
    }
}

#[tokio::test]
async fn a_stored_row_outside_its_validity_is_not_served_and_is_ordered_at_once() {
    let now = NOW_MS / 1000;
    // An ended row, a row that starts after the allowance, and a row whose key is not the key of its chain.
    let mismatch = CertRow {
        key_der: Zeroizing::new(rcgen::KeyPair::from_pem(OTHER_KEY_PEM).expect("a fixed key").serialize_der()),
        ..stored_row("a.example", now - 86_400, now + 90 * 86_400, 7)
    };
    let rows =
        [stored_row("a.example", now - 10 * 86_400, now - 86_400, 7), stored_row("a.example", now + 120, now + 90 * 86_400, 7), mismatch];
    for row in rows {
        let fixture = Fixture::new().await;
        fixture.keep(&row);
        let run = fixture.run(&["a.example"]).await;
        // The first certificate that the watch gives is the new one, not the stored one.
        let a = run.certificate("a.example").await;
        assert_ne!(watched_serial(&a), vec![7]);
        assert_eq!(fixture.server.issued().len(), 1);
        assert_eq!(watched_serial(&a), fixture.server.issued()[0].serial);
        assert_eq!(stored_serial(&fixture.store, "a.example"), watched_serial(&a), "the new row replaced the old one");
    }
}

/// A store whose account write waits until the test lets it go.
struct BlockingStore {
    inner: MemoryStore,
    entered: tokio::sync::Notify,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl CertStore for BlockingStore {
    fn load(&self) -> Result<(Vec<CertRow>, Vec<String>), TlsError> {
        self.inner.load()
    }

    fn save(&self, row: &CertRow) -> Result<(), TlsError> {
        self.inner.save(row)
    }

    fn account(&self, directory: &str) -> Result<Option<Zeroizing<String>>, TlsError> {
        self.inner.account(directory)
    }

    fn save_account(&self, directory: &str, credentials: &str) -> Result<(), TlsError> {
        self.entered.notify_one();
        // A thread of `spawn_blocking` waits here, never a thread of the runtime.
        let _ = self.release.lock().unwrap_or_else(PoisonError::into_inner).recv();
        self.inner.save_account(directory, credentials)
    }

    fn names(&self) -> Result<Vec<NameRow>, TlsError> {
        self.inner.names()
    }

    fn name_row(&self, name: &str) -> Result<Option<NameRow>, TlsError> {
        self.inner.name_row(name)
    }

    fn add_name(&self, row: &NameRow) -> Result<(), TlsError> {
        self.inner.add_name(row)
    }

    fn remove_name(&self, name: &str) -> Result<(), TlsError> {
        self.inner.remove_name(name)
    }

    fn remove_cert(&self, name: &str) -> Result<(), TlsError> {
        self.inner.remove_cert(name)
    }
}

#[tokio::test]
async fn no_write_of_the_store_lands_after_the_end() {
    let fixture = Fixture::new().await;
    let (release, receiver) = std::sync::mpsc::channel();
    let store =
        Arc::new(BlockingStore { inner: MemoryStore::default(), entered: tokio::sync::Notify::new(), release: Mutex::new(receiver) });
    let run = fixture.run_with(store.clone(), &["a.example"]).await;
    guard(store.entered.notified()).await;

    // The account write is in flight. `end` must wait for it: it does not return while the write runs.
    let ended = Arc::new(AtomicBool::new(false));
    let flag = ended.clone();
    let tasks = run.guard;
    let ending = ferrobase_spawn::spawn(async move {
        tasks.end().await;
        flag.store(true, Ordering::SeqCst);
    });
    // Yields, not time: `end` needs a few polls of the runtime to finish what it can finish without the write.
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert!(!ended.load(Ordering::SeqCst), "end returned while a write was in flight");

    release.send(()).expect("the write is waiting");
    guard(ending).await.expect("the task");
    assert!(ended.load(Ordering::SeqCst));
    assert_eq!(store.inner.accounts(), 1, "the write ended before `end` returned");
    assert_eq!(store.inner.saves(), 0);
    assert_eq!(fixture.server.issued().len(), 0, "the order was dropped");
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
    let waiting = ferrobase_spawn::spawn(async move { tls.certificate("b.example").await.map(|_| ()) });
    guard(run.guard.end()).await;
    assert_eq!(guard(waiting).await.expect("the task"), Err(TlsError::Stopped));
    assert_eq!(run.tls.certificate("a.example").await.unwrap_err(), TlsError::Stopped);
    assert!(try_handshake(run.address, Some("a.example"), &[ACME_TLS_ALPN]).await.is_none(), "the challenge is withdrawn");
    assert_eq!(fixture.store.saves(), 0);
    assert_eq!(fixture.server.issued().len(), 0);
    drop(hold);
}
