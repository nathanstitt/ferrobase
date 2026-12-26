//! Tests of the names that a package asks for at run time (mail-1a, Task 3; rulings 15 to 17): `Tls::request_name`,
//! `Tls::release_name` and the rows of `_tls_names`, over the test ACME server, a `MemoryStore` and the test clock. A test
//! waits on a watch, a count or a log line, never on time.
use crate::common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError, mpsc};

use common::{LEAF_KEY_PEM, OTHER_KEY_PEM, guard, handshake_leaf, listen, self_signed, serial_of, try_handshake};
use ferrobase_data::TestClock;
use ferrobase_testlog::Capturing;
use ferrobase_tls::TlsError;
use ferrobase_tls::acme::{AcmeConfig, ChallengeKind};
use ferrobase_tls::acme_http::{OwnedClient, Roots};
use ferrobase_tls::certified::{Certified, key_from_pem, parse_chain_and_key};
use ferrobase_tls::listener::TlsListener;
use ferrobase_tls::resolver::{ACME_TLS_ALPN, CertResolver};
use ferrobase_tls::service::{MAX_DYNAMIC_NAMES, Mode, Tls, TlsConfig, TlsGuard};
use ferrobase_tls::store::{CertRow, CertStore, MemoryStore, NameRow};
use ferrobase_tls::test_acme::{AcmeServer, Step};
use tokio::sync::{Notify, watch};
use zeroize::Zeroizing;

const NOW_MS: i64 = 1_700_000_000_000;
const DAY_SECONDS: i64 = 86_400;
/// The name that the package asks for.
const NAME: &str = "mta-sts.a.test";
const PACKAGE: &str = "fbtest";

/// One test ACME server, one store and one clock (shared by the server).
struct Fixture {
    clock: Arc<TestClock>,
    server: AcmeServer,
    client: Arc<OwnedClient>,
    store: Arc<MemoryStore>,
}

/// A started service with its HTTPS listener.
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
        let client_clock = Arc::new(TestClock::at(NOW_MS));
        let client = Arc::new(OwnedClient::new(&Roots::Only(vec![server.directory_root()]), client_clock).expect("a client"));
        Fixture { clock, server, client, store: Arc::new(MemoryStore::default()) }
    }

    async fn run(&self, domains: &[&str]) -> Running {
        self.run_with(self.store.clone(), domains).await
    }

    /// Starts the service in ACME mode over `store`, serves its resolver on a loopback port and routes each name of
    /// `domains` to it.
    async fn run_with(&self, store: Arc<dyn CertStore>, domains: &[&str]) -> Running {
        self.run_bounded(store, domains, MAX_DYNAMIC_NAMES).await
    }

    /// As `run_with`, with `max_names` as the bound of the names that packages ask for.
    async fn run_bounded(&self, store: Arc<dyn CertStore>, domains: &[&str], max_names: usize) -> Running {
        let acme = AcmeConfig { directory: self.server.directory_url(), email: None, challenge: ChallengeKind::TlsAlpn01 };
        let config = TlsConfig {
            domains: domains.iter().map(|name| (*name).to_owned()).collect(),
            mode: Mode::Acme { config: acme, client: self.client.clone(), store },
            clock: self.clock.clone(),
            packages: vec![PACKAGE.to_owned()],
            max_names,
        };
        let (tls, guard) = Tls::start(config).await.expect("a service");
        let (address, listener) = listen(&tls.resolver()).await;
        for name in domains {
            self.server.route(name, Some(address), None);
        }
        Running { tls, guard, address, _listener: listener }
    }

    fn rows(&self) -> Vec<NameRow> {
        self.store.names().expect("the rows")
    }
}

impl Running {
    /// Asks for `name` for `PACKAGE`, routes it to this listener, and waits for its first certificate. Gives its serial.
    async fn ordered(&self, fixture: &Fixture, name: &str) -> Vec<u8> {
        fixture.server.route(name, Some(self.address), None);
        let mut watch = guard(self.tls.request_name(name, PACKAGE)).await.expect("the name");
        first_serial(&mut watch).await
    }
}

/// The serial of the first certificate that `watch` gives.
async fn first_serial(watch: &mut watch::Receiver<Option<Certified>>) -> Vec<u8> {
    let certified = guard(watch.wait_for(Option::is_some)).await.expect("the watch is open").clone().expect("a certificate");
    serial_of(certified.key.cert.first().expect("a leaf").as_ref())
}

fn issued_serials(server: &AcmeServer, name: &str) -> Vec<Vec<u8>> {
    server.issued().into_iter().filter(|issued| issued.name == name).map(|issued| issued.serial).collect()
}

fn row(name: &str, package: &str, added_at_ms: i64) -> NameRow {
    NameRow { name: name.to_owned(), package: package.to_owned(), added_at_ms }
}

fn lines(log: &Capturing, event: &str) -> Vec<ferrobase_testlog::Event> {
    log.all().into_iter().filter(|line| line.field("event") == Some(event)).collect()
}

/// N1 (B4): a name asked for after the start gets a certificate from the test ACME server, the listener serves it, and
/// the store has its row.
#[tokio::test]
async fn a_requested_name_gets_a_certificate() {
    let fixture = Fixture::new().await;
    let run = fixture.run(&["a.example"]).await;

    let serial = run.ordered(&fixture, NAME).await;
    assert_eq!(issued_serials(&fixture.server, NAME), vec![serial.clone()]);
    assert_eq!(serial_of(&handshake_leaf(run.address, Some(NAME)).await), serial);
    assert_eq!(fixture.rows(), vec![row(NAME, PACKAGE, NOW_MS)]);
    assert!(run.tls.resolver().manages(NAME));
    run.guard.end().await;
    // After the end no name is added (the store is closed, and no task would order it).
    assert_eq!(run.tls.request_name("late.a.test", PACKAGE).await.unwrap_err(), TlsError::Stopped);
    assert_eq!(fixture.rows().len(), 1);
}

/// N2: a restart serves the stored name at once, with no order; with its certificate row gone, it orders it again.
#[tokio::test]
async fn a_restart_orders_the_stored_names() {
    let fixture = Fixture::new().await;
    let first = fixture.run(&["a.example"]).await;
    let old = first.ordered(&fixture, NAME).await;
    guard(first.tls.certificate("a.example")).await.expect("the fixed name");
    first.guard.end().await;
    let issued = fixture.server.issued().len();
    assert_eq!(issued, 2);

    let log = Capturing::start();
    let second = fixture.run(&["a.example"]).await;
    let served = second.tls.resolver().current(NAME).expect("the stored certificate is served at once");
    assert_eq!(serial_of(served.key.cert[0].as_ref()), old);
    assert_eq!(serial_of(&handshake_leaf(second.address, Some(NAME)).await), old);
    // Each task waits for its renewal time: no order.
    let mut waiting = second.tls.renewals_waiting();
    guard(waiting.wait_for(|entered| *entered >= 2)).await.expect("the count");
    assert_eq!(fixture.server.issued().len(), issued);
    assert!(lines(&log, "tls_name_not_served").is_empty(), "the ACME mode serves the stored name");
    second.guard.end().await;

    // A store with the rows of the names only: the name is ordered again.
    let names_only = Arc::new(MemoryStore::default());
    let rows = fixture.rows();
    assert_eq!(rows, vec![row(NAME, PACKAGE, NOW_MS)]);
    for stored in &rows {
        names_only.add_name(stored).expect("a row");
    }
    let third = fixture.run_with(names_only.clone(), &["a.example"]).await;
    assert!(third.tls.resolver().current(NAME).is_none(), "no certificate is stored");
    fixture.server.route(NAME, Some(third.address), None);
    let mut watch = third.tls.resolver().watch(NAME).expect("the stored name is managed");
    let new = first_serial(&mut watch).await;
    assert_ne!(new, old);
    assert_eq!(issued_serials(&fixture.server, NAME), vec![old, new]);
    third.guard.end().await;
}

/// N3: only the owner releases a name. The release removes the row, ends the order task (a held order does not go on)
/// and the name: the next handshake aborts (the twin of N1).
#[tokio::test]
async fn only_the_owner_releases() {
    let fixture = Fixture::new().await;
    let run = fixture.run(&["a.example"]).await;
    // The fixed name is ordered first, so the hold below takes the order of the requested name.
    guard(run.tls.certificate("a.example")).await.expect("the fixed name");
    fixture.server.route(NAME, Some(run.address), None);
    let hold = fixture.server.hold(Step::Validation);
    let mut watch = run.tls.request_name(NAME, PACKAGE).await.expect("the name");
    guard(hold.reached()).await;
    // The challenge of the held order is live (the twin of the check after the release).
    assert!(try_handshake(run.address, Some(NAME), &[ACME_TLS_ALPN]).await.is_some());

    assert_eq!(run.tls.release_name(NAME, "other").await, Err(TlsError::NotOwned));
    assert_eq!(run.tls.release_name("a.example", PACKAGE).await, Err(TlsError::NotOwned));
    assert_eq!(run.tls.release_name("unknown.a.test", PACKAGE).await, Err(TlsError::NotOwned));
    assert_eq!(fixture.rows(), vec![row(NAME, PACKAGE, NOW_MS)]);
    assert!(run.tls.resolver().manages(NAME));
    assert!(run.tls.resolver().manages("a.example"));

    guard(run.tls.release_name(NAME, PACKAGE)).await.expect("the owner releases");
    assert!(fixture.rows().is_empty());
    assert!(!run.tls.resolver().manages(NAME));
    assert!(watch.changed().await.is_err(), "the watch of the name ends");
    assert!(try_handshake(run.address, Some(NAME), &[ACME_TLS_ALPN]).await.is_none(), "the challenge is withdrawn");
    assert!(try_handshake(run.address, Some(NAME), &[]).await.is_none(), "the handshake for the name aborts");

    // The held order goes on now. Its task ended, so it fails no order and stores nothing: the next order, which waits
    // for the order lock, sees no failure before it.
    drop(hold);
    let other = run.ordered(&fixture, "other.a.test").await;
    assert_eq!(*run.tls.failures().borrow(), 0, "the released order did not go on");
    assert!(issued_serials(&fixture.server, NAME).is_empty());
    assert_eq!(issued_serials(&fixture.server, "other.a.test"), vec![other]);
    assert_eq!(fixture.store.saves(), 2, "a.example and other.a.test only");

    // A release deletes the stored certificate of the name; the certificate of an operator name stays (the twin).
    assert_eq!(cert_names(&fixture.store), ["a.example", "other.a.test"]);
    guard(run.tls.release_name("other.a.test", PACKAGE)).await.expect("the owner releases");
    assert_eq!(cert_names(&fixture.store), ["a.example"]);
    run.guard.end().await;
}

/// The names of the stored certificates, in order.
fn cert_names(store: &MemoryStore) -> Vec<String> {
    store.load().expect("the rows").0.into_iter().map(|row| row.name).collect()
}

/// N3: a stored row of a name that `tls.domains` lists now gives the package no hold on the name.
#[tokio::test]
async fn a_name_of_tls_domains_is_never_owned() {
    let fixture = Fixture::new().await;
    fixture.store.add_name(&row("a.example", PACKAGE, 1)).expect("a row");
    fixture.store.add_name(&row(NAME, PACKAGE, 2)).expect("a row");
    let run = fixture.run(&["a.example"]).await;
    fixture.server.route(NAME, Some(run.address), None);
    assert_eq!(run.tls.release_name("a.example", PACKAGE).await, Err(TlsError::NotOwned));
    assert!(run.tls.resolver().manages("a.example"));
    // The twin: the stored row of a name that `tls.domains` does not list is owned.
    guard(run.tls.release_name(NAME, PACKAGE)).await.expect("the owner releases");
    assert_eq!(fixture.rows(), vec![row("a.example", PACKAGE, 1)]);
    run.guard.end().await;
}

/// A stored name of a package that is not active (removed or inactive) is not served and gets no order: its row stays,
/// and the start gives one warning `tls_name_not_served`. The twin: the stored name of an active package is ordered and
/// served. The row of the inactive package sorts first, so its order (if it had one) would take the order lock before
/// the twin on the test runtime.
#[tokio::test]
async fn a_stored_name_of_an_inactive_package_is_not_served() {
    const TWIN: &str = "twin.a.test";
    let fixture = Fixture::new().await;
    fixture.store.add_name(&row(NAME, "gone", 1)).expect("a row");
    fixture.store.add_name(&row(TWIN, PACKAGE, 2)).expect("a row");
    let log = Capturing::start();
    let run = fixture.run(&[]).await;
    fixture.server.route(NAME, Some(run.address), None);
    fixture.server.route(TWIN, Some(run.address), None);

    let mut watch = run.tls.resolver().watch(TWIN).expect("the name of the active package is managed");
    let twin = first_serial(&mut watch).await;
    assert_eq!(serial_of(&handshake_leaf(run.address, Some(TWIN)).await), twin);
    assert!(!run.tls.resolver().manages(NAME), "the name of the inactive package is not served");
    assert!(try_handshake(run.address, Some(NAME), &[]).await.is_none(), "the handshake for the name aborts");
    assert!(issued_serials(&fixture.server, NAME).is_empty(), "no order of the name");
    let warnings = lines(&log, "tls_name_not_served");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].level, tracing::Level::WARN);
    assert_eq!(warnings[0].field("name"), Some(NAME));
    assert_eq!(fixture.rows(), vec![row(NAME, "gone", 1), row(TWIN, PACKAGE, 2)], "the rows stay");
    run.guard.end().await;
}

/// A stored name that the start did not serve (its package was not active) goes back to its own package only: a request
/// of the same package serves and orders it, records the owner and writes no second row; a request of another package
/// is `NotOwned` and writes nothing. The twin: a free name passes.
#[tokio::test]
async fn a_stored_name_that_is_not_served_goes_back_to_its_package_only() {
    const OLD: &str = "old.a.test";
    const LATER: &str = "later";
    let fixture = Fixture::new().await;
    fixture.store.add_name(&row(NAME, "gone", 1)).expect("a row");
    fixture.store.add_name(&row(OLD, LATER, 2)).expect("a row");
    let run = fixture.run(&[]).await;
    let writes = fixture.store.name_writes();
    assert_eq!(writes, 2);

    // Another package: `NotOwned`, and no write.
    assert_eq!(run.tls.request_name(NAME, PACKAGE).await.err(), Some(TlsError::NotOwned));
    assert_eq!(fixture.store.name_writes(), writes, "no INSERT is tried");
    assert!(!run.tls.resolver().manages(NAME));

    // The same package, active at run time: the name is served and ordered, with no second row.
    fixture.server.route(OLD, Some(run.address), None);
    let request = guard(run.tls.request_name(OLD, LATER)).await;
    assert_eq!(request.as_ref().err(), None, "the owner gets its name back");
    let mut watch = request.expect("checked above");
    let serial = first_serial(&mut watch).await;
    assert_eq!(issued_serials(&fixture.server, OLD), vec![serial.clone()]);
    assert_eq!(serial_of(&handshake_leaf(run.address, Some(OLD)).await), serial);
    assert_eq!(fixture.store.name_writes(), writes, "no second row");
    assert_eq!(fixture.rows(), vec![row(NAME, "gone", 1), row(OLD, LATER, 2)]);
    // The owner is recorded: only it releases the name.
    assert_eq!(run.tls.release_name(OLD, PACKAGE).await, Err(TlsError::NotOwned));
    guard(run.tls.release_name(OLD, LATER)).await.expect("the owner releases");
    assert_eq!(fixture.rows(), vec![row(NAME, "gone", 1)]);

    // The twin: a free name passes.
    run.ordered(&fixture, "free.a.test").await;
    assert!(run.tls.resolver().manages("free.a.test"));
    run.guard.end().await;
}

/// N4: the files mode has the names of `tls.domains` only: a request is `NamesFixed` and writes no row; a stored row
/// gives one warning at the start.
#[tokio::test]
async fn files_mode_has_fixed_names() {
    let log = Capturing::start();
    let store = Arc::new(MemoryStore::default());
    store.add_name(&row(NAME, PACKAGE, 1)).expect("a row");
    let chain = self_signed(&["a.example"], NOW_MS / 1000 - DAY_SECONDS, NOW_MS / 1000 + 89 * DAY_SECONDS, 1, LEAF_KEY_PEM);
    let source = Box::new(move || Ok((Zeroizing::new(chain.clone().into_bytes()), Zeroizing::new(LEAF_KEY_PEM.as_bytes().to_vec()))));
    let config = TlsConfig {
        domains: vec!["a.example".to_owned()],
        mode: Mode::Files { source, store: store.clone() },
        clock: Arc::new(TestClock::at(NOW_MS)),
        packages: vec![PACKAGE.to_owned()],
        max_names: MAX_DYNAMIC_NAMES,
    };
    let (tls, tls_guard) = Tls::start(config).await.expect("a service");

    let warnings = lines(&log, "tls_name_not_served");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].level, tracing::Level::WARN);
    assert!(!tls.resolver().manages(NAME), "a stored name is not served");

    assert_eq!(tls.request_name("other.a.test", PACKAGE).await.unwrap_err(), TlsError::NamesFixed);
    assert_eq!(store.name_writes(), 1, "the row of the test only");
    assert_eq!(store.names().expect("rows"), vec![row(NAME, PACKAGE, 1)]);
    assert!(!tls.resolver().manages("other.a.test"));
    // The twin: a name that is served gives its watch, with the certificate of the files.
    let watch = tls.request_name("a.example", PACKAGE).await.expect("a served name");
    assert!(watch.borrow().is_some());
    assert_eq!(store.name_writes(), 1);
    tls_guard.end().await;
}

/// A name of `labels` labels of the lengths given, joined by dots.
fn long_name(lengths: &[usize]) -> String {
    let letters = ['a', 'b', 'c', 'd'];
    lengths.iter().zip(letters.iter().cycle()).map(|(length, letter)| letter.to_string().repeat(*length)).collect::<Vec<_>>().join(".")
}

/// N5: a name is checked, normalised, stored once, and at most `MAX_DYNAMIC_NAMES` names are stored.
#[tokio::test]
async fn a_name_is_checked() {
    let fixture = Fixture::new().await;
    let run = fixture.run(&[]).await;
    let too_long = long_name(&[63, 63, 63, 62]);
    assert_eq!(too_long.len(), 254);
    let mut passed = Vec::new();
    for bad in ["", too_long.as_str(), "1.2.3.4", "[::1]", "::1", "a..test", "*.a.test", "a.test.."] {
        if run.tls.request_name(bad, PACKAGE).await.err() != Some(TlsError::BadName) {
            passed.push(bad.to_owned());
        }
    }
    assert!(passed.is_empty(), "names that were not refused: {passed:?}");
    assert_eq!(run.tls.release_name("*.a.test", PACKAGE).await, Err(TlsError::BadName));
    assert_eq!(fixture.store.name_writes(), 0);

    // The twins: 253 bytes, and a name in upper case with a trailing dot, which is stored normalised.
    let longest = long_name(&[63, 63, 63, 61]);
    assert_eq!(longest.len(), 253);
    run.tls.request_name(&longest, PACKAGE).await.expect("253 bytes");
    run.tls.request_name("A.Test.", PACKAGE).await.expect("a name");
    assert!(fixture.rows().contains(&row("a.test", PACKAGE, NOW_MS)), "{:?}", fixture.rows());
    assert!(run.tls.resolver().manages("a.test"));
    // A second request of the same name writes no second row.
    let writes = fixture.store.name_writes();
    assert_eq!(writes, 2);
    run.tls.request_name("a.test", "other").await.expect("a served name");
    assert_eq!(fixture.store.name_writes(), writes);
    assert!(fixture.rows().contains(&row("a.test", PACKAGE, NOW_MS)), "the owner does not change");

    for index in 2..MAX_DYNAMIC_NAMES {
        run.tls.request_name(&format!("n{index}.a.test"), PACKAGE).await.expect("a name below the bound");
    }
    assert_eq!(fixture.rows().len(), MAX_DYNAMIC_NAMES);
    assert_eq!(run.tls.request_name("over.a.test", PACKAGE).await.unwrap_err(), TlsError::TooManyNames);
    assert_eq!(fixture.rows().len(), MAX_DYNAMIC_NAMES);
    assert!(!run.tls.resolver().manages("over.a.test"));
    // The twin of the bound: a release makes a place.
    guard(run.tls.release_name("a.test", PACKAGE)).await.expect("released");
    run.tls.request_name("over.a.test", PACKAGE).await.expect("a place is free");
    assert_eq!(fixture.rows().len(), MAX_DYNAMIC_NAMES);
}

/// S40 (plan 9-3, ruling 5): the bound of the names is the value of `TlsConfig::max_names`, not `MAX_DYNAMIC_NAMES`: with
/// 1001, the 1001st request passes and the 1002nd is refused.
#[tokio::test]
async fn s40_max_names_is_the_config_value() {
    const MAX: usize = MAX_DYNAMIC_NAMES + 1;
    let fixture = Fixture::new().await;
    let run = fixture.run_bounded(fixture.store.clone(), &[], MAX).await;
    for index in 0..MAX {
        run.tls.request_name(&format!("n{index}.a.test"), PACKAGE).await.expect("a name up to the bound");
    }
    assert_eq!(fixture.rows().len(), MAX);
    assert!(run.tls.resolver().manages(&format!("n{}.a.test", MAX - 1)), "the 1001st name is served");
    assert_eq!(run.tls.request_name("over.a.test", PACKAGE).await.unwrap_err(), TlsError::TooManyNames);
    assert_eq!(fixture.rows().len(), MAX);
    assert!(!run.tls.resolver().manages("over.a.test"));
}

/// A validation certificate stand-in of `key_pem` for `name`; the serial tells them apart.
fn certified(name: &str, serial: u64, key_pem: &str) -> Certified {
    let pem = self_signed(&[name], NOW_MS / 1000 - DAY_SECONDS, NOW_MS / 1000 + 89 * DAY_SECONDS, serial, key_pem);
    let key = key_from_pem(key_pem.as_bytes()).expect("a key");
    parse_chain_and_key(pem.as_bytes(), key).expect("a chain")
}

/// The resolver refuses the validation certificate of a name that it does not manage: an order that still runs for a
/// released name cannot put one back.
#[tokio::test]
async fn a_challenge_of_a_name_that_is_not_managed_is_refused() {
    let resolver = CertResolver::new(vec!["a.test".to_owned()]);
    let (address, _listener) = listen(&resolver).await;

    assert!(!resolver.put_challenge("b.test", certified("b.test", 9, OTHER_KEY_PEM).key));
    assert!(try_handshake(address, Some("b.test"), &[ACME_TLS_ALPN]).await.is_none());
    // The twin: a managed name gets its validation certificate.
    assert!(resolver.put_challenge("a.test", certified("a.test", 8, LEAF_KEY_PEM).key));
    let leaf = try_handshake(address, Some("a.test"), &[ACME_TLS_ALPN]).await.expect("the validation certificate");
    assert_eq!(serial_of(&leaf), vec![8]);
    // A name that is removed while its challenge is live loses it, and a later put is refused.
    assert!(resolver.remove("a.test"));
    assert!(!resolver.put_challenge("a.test", certified("a.test", 7, OTHER_KEY_PEM).key));
    assert!(try_handshake(address, Some("a.test"), &[ACME_TLS_ALPN]).await.is_none());
}

/// A store whose first `add_name` waits until the test lets it go, and tells when it has ended.
struct HeldNames {
    inner: MemoryStore,
    entered: Notify,
    done: Notify,
    release: Mutex<Option<mpsc::Receiver<()>>>,
}

impl CertStore for HeldNames {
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
        self.inner.save_account(directory, credentials)
    }

    fn names(&self) -> Result<Vec<NameRow>, TlsError> {
        self.inner.names()
    }

    fn name_row(&self, name: &str) -> Result<Option<NameRow>, TlsError> {
        self.inner.name_row(name)
    }

    fn add_name(&self, row: &NameRow) -> Result<(), TlsError> {
        let held = self.release.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some(release) = held else { return self.inner.add_name(row) };
        self.entered.notify_one();
        // A thread of `spawn_blocking` waits here, never a thread of the runtime.
        let _ = release.recv();
        let result = self.inner.add_name(row);
        self.done.notify_one();
        result
    }

    fn remove_name(&self, name: &str) -> Result<(), TlsError> {
        self.inner.remove_name(name)
    }

    fn remove_cert(&self, name: &str) -> Result<(), TlsError> {
        self.inner.remove_cert(name)
    }
}

/// A caller that drops `request_name` while its row is written does not split the write from the change in memory: the
/// row lands, the name is served, and a retry gives the name with no second row. A release works after it.
#[tokio::test]
async fn a_dropped_request_keeps_the_name_whole() {
    let fixture = Fixture::new().await;
    let (release, receiver) = mpsc::channel();
    let store = Arc::new(HeldNames {
        inner: MemoryStore::default(),
        entered: Notify::new(),
        done: Notify::new(),
        release: Mutex::new(Some(receiver)),
    });
    let run = fixture.run_with(store.clone(), &[]).await;
    let tls = run.tls.clone();
    let request = ferrobase_spawn::spawn(async move { tls.request_name(NAME, PACKAGE).await.map(|_| ()) });
    guard(store.entered.notified()).await;
    request.abort();
    assert!(guard(request).await.is_err_and(|error| error.is_cancelled()), "the caller is gone");
    release.send(()).expect("the write waits");
    guard(store.done.notified()).await;
    assert_eq!(store.inner.names().expect("rows"), vec![row(NAME, PACKAGE, NOW_MS)]);

    guard(run.tls.request_name(NAME, PACKAGE)).await.expect("a retry gives the name");
    assert_eq!(store.inner.name_writes(), 1, "the retry writes no second row");
    assert!(run.tls.resolver().manages(NAME));
    guard(run.tls.release_name(NAME, PACKAGE)).await.expect("the owner releases");
    assert!(store.inner.names().expect("rows").is_empty());
    assert!(!run.tls.resolver().manages(NAME));
}
