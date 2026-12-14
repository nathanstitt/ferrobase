//! The reqwest transport against the test Sentry server (Task 5 of part 1e-4). The server is a plain HTTP server on a
//! loopback address; no test waits on real time.

use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use ferrobase_data::TestClock;
use ferrobase_log::layer::Delivery;
use ferrobase_log::sentry::{SentryClient, SentryConfig, default_transport};
use ferrobase_log::test_support::SentryServer;
use tracing_subscriber::layer::SubscriberExt;
use zeroize::Zeroizing;

/// The longest wait for a thread of a test; it ends a test that hangs, and a test that passes never reaches it.
const HANG_GUARD: Duration = Duration::from_secs(60);
const START_MS: i64 = 1_800_000_000_000;

/// A delivery with no database whose Sentry client sends to `server` through the real transport; `work` runs under its
/// layer. The client closes (and so sends what waits) before this returns.
fn deliver(server: &SentryServer, key: &str, work: impl FnOnce()) -> Delivery {
    ferrobase_testlog::keep_call_sites_open();
    let (delivery, parts) = Delivery::new(Arc::new(TestClock::at(START_MS)));
    let config = SentryConfig {
        dsn: Zeroizing::new(server.dsn(key)),
        environment: "test-env".to_owned(),
        sample_rate: 1.0,
        transport: default_transport(),
    };
    delivery.set_sentry(Some(SentryClient::new(config).expect("a client")));
    tracing::subscriber::with_default(tracing_subscriber::registry().with(parts), work);
    delivery
}

/// Waits for `n` bodies on a thread; a hang fails the test.
fn reach(server: &Arc<SentryServer>, n: usize) {
    let (done, wait) = mpsc::channel();
    let server = Arc::clone(server);
    let thread = std::thread::spawn(move || {
        server.reach(n);
        let _ = done.send(());
    });
    wait.recv_timeout(HANG_GUARD).expect("the bodies came within the hang guard");
    thread.join().expect("the thread ended");
}

#[test]
fn g1_the_reqwest_transport_reaches_the_server() {
    let server = Arc::new(SentryServer::start());
    let delivery = deliver(&server, "key-g1", || tracing::warn!(target: "ferrobase::g1", "text-g1"));
    // `close` waits for the transport, so the body is there without a wait on time.
    delivery.set_sentry(None);
    assert_eq!(server.bodies().len(), 1, "the envelope of the warn line reached the server");
    reach(&server, 1);
    let envelopes = server.envelopes();
    let event = envelopes[0].event().expect("an event envelope");
    let message = event.message.as_deref().expect("a message");
    assert!(message.starts_with("ferrobase::g1 "), "the message is the call site: {message}");
    assert!(server.each_had_auth(), "each request had X-Sentry-Auth");
}

#[test]
fn g2_close_sends_what_waits() {
    let server = SentryServer::start();
    let delivery = deliver(&server, "key-g2", || {
        for _ in 0..3 {
            tracing::warn!(target: "ferrobase::g2", "text-g2");
        }
    });
    delivery.set_sentry(None);
    assert_eq!(server.bodies().len(), 3, "close flushed the three envelopes");
}

#[test]
fn g3_no_key_in_the_log_of_the_transport() {
    let server = Arc::new(SentryServer::start());
    let (log, ()) = ferrobase_testlog::capture(|| {
        let delivery = deliver(&server, "key-g3", || tracing::warn!(target: "ferrobase::g3", "text-g3"));
        delivery.set_sentry(None);
    });
    assert_eq!(server.bodies().len(), 1);
    for body in server.bodies() {
        assert!(!String::from_utf8_lossy(&body).contains("key-g3"), "the key of the DSN is in an envelope");
    }
    for event in &log.events {
        let shown = format!("{event:?}");
        assert!(!shown.contains("key-g3"), "an event of the log holds the key: {shown}");
    }
}
