//! Tests of the files mode of the `Tls` service (part 1e-8, Task 6): the checks at the start, the reload on the clock and
//! at `reload()`, and the warning near the end of a certificate. The source of the files is a closure over two buffers of
//! the test; the `TestClock` moves the check, and a test waits on the count of checks (never on time).
mod common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use common::{guard, handshake_leaf, listen, serial_of};
use ferrobase_data::TestClock;
use ferrobase_testlog::{Capturing, Event};
use ferrobase_tls::TlsError;
use ferrobase_tls::listener::TlsListener;
use ferrobase_tls::service::{FileSource, Mode, Tls, TlsConfig, TlsGuard};
use rcgen::{CertificateParams, KeyPair};
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;
use time::OffsetDateTime;
use zeroize::Zeroizing;

const NOW_MS: i64 = 1_700_000_000_000;
const DAY_SECONDS: i64 = 86_400;
const CHECK: Duration = Duration::from_secs(5 * 60);

/// A chain and its key, as PEM.
#[derive(Clone)]
struct Pair {
    chain: Vec<u8>,
    key: Vec<u8>,
}

impl Pair {
    /// A self-signed leaf for `names` that is valid from `from_days` to `to_days` after the start of the test clock.
    fn new(names: &[&str], from_days: i64, to_days: i64) -> Pair {
        let key = KeyPair::generate().expect("a key");
        let mut params = CertificateParams::new(names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>()).expect("params");
        let at = |days: i64| OffsetDateTime::from_unix_timestamp(NOW_MS / 1000 + days * DAY_SECONDS).expect("a time");
        params.not_before = at(from_days);
        params.not_after = at(to_days);
        let certificate = params.self_signed(&key).expect("a certificate");
        Pair { chain: certificate.pem().into_bytes(), key: key.serialize_pem().into_bytes() }
    }

    /// A certificate of a normal life that covers both names of the tests.
    fn good() -> Pair {
        Pair::new(&["a.example", "*.b.example"], -1, 89)
    }

    fn leaf(&self) -> Vec<u8> {
        CertificateDer::pem_slice_iter(&self.chain).next().expect("a leaf").expect("a PEM").as_ref().to_vec()
    }
}

/// The files of a test: the bytes that the source gives.
struct Files {
    bytes: Mutex<Result<Pair, TlsError>>,
}

impl Files {
    fn new(pair: &Pair) -> Arc<Files> {
        Arc::new(Files { bytes: Mutex::new(Ok(pair.clone())) })
    }

    fn set(&self, pair: &Pair) {
        *self.bytes.lock().unwrap_or_else(PoisonError::into_inner) = Ok(pair.clone());
    }

    fn source(self: &Arc<Files>) -> FileSource {
        let files = Arc::clone(self);
        Box::new(move || {
            let bytes = files.bytes.lock().unwrap_or_else(PoisonError::into_inner).clone()?;
            Ok((Zeroizing::new(bytes.chain), Zeroizing::new(bytes.key)))
        })
    }
}

struct Running {
    tls: Arc<Tls>,
    guard: TlsGuard,
    clock: Arc<TestClock>,
    address: SocketAddr,
    _listener: TlsListener,
}

async fn try_start(files: &Arc<Files>, clock: &Arc<TestClock>, domains: &[&str]) -> Result<(Arc<Tls>, TlsGuard), TlsError> {
    let config = TlsConfig {
        domains: domains.iter().map(|name| (*name).to_owned()).collect(),
        mode: Mode::Files { source: files.source() },
        clock: clock.clone(),
    };
    Tls::start(config).await
}

async fn run(files: &Arc<Files>, domains: &[&str]) -> Running {
    let clock = Arc::new(TestClock::at(NOW_MS));
    let (tls, guard) = try_start(files, &clock, domains).await.expect("a service");
    let (address, listener) = listen(&tls.resolver()).await;
    Running { tls, guard, clock, address, _listener: listener }
}

impl Running {
    /// Waits until the task has done `count` checks.
    async fn checks(&self, count: u64) {
        let mut checks = self.tls.files_checks();
        guard(checks.wait_for(|done| *done >= count)).await.expect("the count");
    }

    async fn leaf(&self) -> Vec<u8> {
        handshake_leaf(self.address, Some("a.example")).await
    }
}

fn lines(log: &Capturing, event: &str) -> Vec<Event> {
    log.all().into_iter().filter(|line| line.field("event") == Some(event)).collect()
}

#[tokio::test]
async fn files_serve_one_certificate() {
    let pair = Pair::good();
    let running = run(&Files::new(&pair), &["a.example", "x.b.example"]).await;

    assert_eq!(running.leaf().await, pair.leaf());
    assert_eq!(serial_of(&running.leaf().await), serial_of(&pair.leaf()));
    assert_eq!(handshake_leaf(running.address, Some("x.b.example")).await, pair.leaf());
    assert_eq!(handshake_leaf(running.address, None).await, pair.leaf());
    let watch = guard(running.tls.certificate("x.b.example")).await.expect("a certificate");
    assert_eq!(watch.borrow().cert[0].as_ref(), pair.leaf().as_slice());
    assert_eq!(running.tls.certificate("c.example").await.unwrap_err(), TlsError::NotManaged);
    running.guard.end().await;
}

#[tokio::test]
async fn files_refuse_at_start() {
    let clock = Arc::new(TestClock::at(NOW_MS));
    let good = Pair::good();
    let other = Pair::good();
    let domains = ["a.example", "x.b.example"];

    // The twin: the good pair starts.
    let (_, started) = try_start(&Files::new(&good), &clock, &domains).await.expect("a pair that passes");
    started.end().await;

    let refused = |files: Arc<Files>, domains: &'static [&'static str]| {
        let clock = clock.clone();
        async move { try_start(&files, &clock, domains).await.err() }
    };
    assert_eq!(refused(Files::new(&good), &["a.example", "c.example"]).await, Some(TlsError::NotNamed("c.example".to_owned())));
    let mismatch = Pair { chain: good.chain.clone(), key: other.key.clone() };
    assert_eq!(refused(Files::new(&mismatch), &["a.example"]).await, Some(TlsError::KeyMismatch));
    let ended = Pair::new(&["a.example"], -3, -1);
    assert_eq!(refused(Files::new(&ended), &["a.example"]).await, Some(TlsError::Ended));
    let early = Pair::new(&["a.example"], 1, 91);
    assert_eq!(refused(Files::new(&early), &["a.example"]).await, Some(TlsError::NotYetValid));
    let no_chain = Pair { chain: b"not a PEM".to_vec(), key: good.key.clone() };
    assert_eq!(refused(Files::new(&no_chain), &["a.example"]).await, Some(TlsError::Chain));
    let no_key = Pair { chain: good.chain.clone(), key: b"not a PEM".to_vec() };
    assert_eq!(refused(Files::new(&no_key), &["a.example"]).await, Some(TlsError::Key));

    let failing = Arc::new(Files { bytes: Mutex::new(Err(TlsError::File("the key file must have no access for others".to_owned()))) });
    assert_eq!(
        refused(failing, &["a.example"]).await,
        Some(TlsError::File("the key file must have no access for others".to_owned())),
        "the error of the source is the error of the start"
    );
}

#[tokio::test]
async fn files_reload() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let first = Pair::good();
    let files = Files::new(&first);
    let running = run(&files, &["a.example", "x.b.example"]).await;
    assert_eq!(running.leaf().await, first.leaf());

    // New bytes that pass: the next check on the clock serves them.
    let second = Pair::good();
    files.set(&second);
    running.clock.advance(CHECK);
    running.checks(1).await;
    assert_eq!(running.leaf().await, second.leaf());
    let reloaded = lines(&log, "tls_files_reloaded");
    assert_eq!(reloaded.len(), 1);
    assert_eq!(reloaded[0].level, tracing::Level::INFO);

    // The same bytes at the next check: the check ran (the count) and wrote no line.
    running.clock.advance(CHECK);
    running.checks(2).await;
    assert_eq!(lines(&log, "tls_files_reloaded").len(), 1);
    assert!(lines(&log, "tls_files_reload_failed").is_empty());

    // Bad bytes and `reload()`: the old certificate stays and one error line goes out.
    let third = Pair::good();
    files.set(&Pair { chain: third.chain.clone(), key: first.key.clone() });
    running.tls.reload();
    running.checks(3).await;
    assert_eq!(running.leaf().await, second.leaf());
    let failed = lines(&log, "tls_files_reload_failed");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].level, tracing::Level::ERROR);
    assert_eq!(failed[0].fields.keys().map(String::as_str).collect::<Vec<_>>(), vec!["code", "event"]);
    assert_eq!(failed[0].field("code"), Some("key_mismatch"));

    // The same bad bytes at the next check: no second line for the same fault.
    running.clock.advance(CHECK);
    running.checks(4).await;
    assert_eq!(lines(&log, "tls_files_reload_failed").len(), 1);
    assert_eq!(running.leaf().await, second.leaf());

    // The twin: good bytes after the fault are served, and a later fault is told again.
    files.set(&third);
    running.tls.reload();
    running.checks(5).await;
    assert_eq!(running.leaf().await, third.leaf());
    assert_eq!(lines(&log, "tls_files_reloaded").len(), 2);
    files.set(&Pair { chain: third.chain.clone(), key: first.key.clone() });
    running.tls.reload();
    running.checks(6).await;
    assert_eq!(lines(&log, "tls_files_reload_failed").len(), 2);
    running.guard.end().await;
}

#[tokio::test]
async fn files_warn_near_the_end() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    // 90 days of life, 70 days gone: the third of the life before the end began 10 days ago.
    let soon = Pair::new(&["a.example"], -70, 20);
    let files = Files::new(&soon);
    let running = run(&files, &["a.example"]).await;
    let warnings =
        |log: &Capturing| lines(log, "tls_files_cert_ends_soon").into_iter().filter(|line| line.level == tracing::Level::WARN).count();
    assert_eq!(warnings(&log), 1, "one warning when the certificate comes into use");

    // Later checks of the same certificate: no new warning (Sentry gets one event for a certificate), an info line.
    running.clock.advance(CHECK);
    running.checks(1).await;
    running.clock.advance(CHECK);
    running.checks(2).await;
    assert_eq!(warnings(&log), 1);
    assert_eq!(lines(&log, "tls_files_cert_ends_soon").len(), 3);

    // A certificate with a long life left: no line. Another one near its end: its own warning.
    files.set(&Pair::new(&["a.example"], -1, 89));
    running.tls.reload();
    running.checks(3).await;
    assert_eq!(lines(&log, "tls_files_cert_ends_soon").len(), 3);
    files.set(&Pair::new(&["a.example"], -80, 10));
    running.tls.reload();
    running.checks(4).await;
    assert_eq!(warnings(&log), 2);
    running.guard.end().await;
}
