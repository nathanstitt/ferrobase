//! The own transport against the test Sentry server and against servers that misbehave (Task 5 of part 1e-4). The
//! servers are on loopback addresses. The one wait on real time is a request timeout that the test sets short; no test
//! asserts how long anything took.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use ferrobase_data::TestClock;
use ferrobase_log::layer::Delivery;
use ferrobase_log::sentry::{SentryClient, SentryConfig, default_transport, transport_with_timeouts};
use ferrobase_log::test_support::SentryServer;
use sentry::TransportFactory;
use tracing_subscriber::layer::SubscriberExt;
use zeroize::Zeroizing;

/// The longest wait for a thread of a test; it ends a test that hangs, and a test that passes never reaches it.
const HANG_GUARD: Duration = Duration::from_secs(60);
const START_MS: i64 = 1_800_000_000_000;
/// The timeouts of the transport in the tests with a server that never answers.
const SHORT: Duration = Duration::from_millis(200);

/// A delivery with no database whose Sentry client sends to `dsn` through `transport`; `work` runs under its layer.
fn deliver(dsn: String, transport: Arc<dyn TransportFactory>, work: impl FnOnce()) -> Delivery {
    ferrobase_testlog::keep_call_sites_open();
    let (delivery, parts) = Delivery::new(Arc::new(TestClock::at(START_MS)));
    let config = SentryConfig { dsn: Zeroizing::new(dsn), environment: "test-env".to_owned(), sample_rate: 1.0, transport };
    delivery.set_sentry(Some(SentryClient::new(config).expect("a client")));
    tracing::subscriber::with_default(tracing_subscriber::registry().with(parts), work);
    delivery
}

fn warn_other() {
    tracing::warn!(target: "ferrobase::other", "text-other");
}

fn transport() -> Arc<dyn TransportFactory> {
    default_transport().expect("a transport")
}

/// Closes the client of `delivery` on a thread; a hang fails the test.
fn close_guarded(delivery: Delivery) {
    let (done, wait) = mpsc::channel();
    let thread = ferrobase_log::spawn_thread(move || {
        delivery.set_sentry(None);
        let _ = done.send(());
    });
    wait.recv_timeout(HANG_GUARD).expect("close returned within the hang guard");
    thread.join().expect("the thread ended");
}

#[test]
fn g1_the_reqwest_transport_reaches_the_server() {
    let server = SentryServer::start();
    let delivery = deliver(server.dsn("key-g1"), transport(), || tracing::warn!(target: "ferrobase::g1", "text-g1"));
    // `close` waits for the transport, so the body is there without a wait on time.
    delivery.set_sentry(None);
    assert_eq!(server.bodies().len(), 1, "the envelope of the warn line reached the server");
    let events = server.events();
    assert_eq!(events.len(), 1);
    let message = events[0]["message"].as_str().expect("a message");
    assert!(message.starts_with("ferrobase::g1 "), "the message is the call site: {message}");
    assert!(server.each_had_auth(), "each request had X-Sentry-Auth");
}

/// A wait for an envelope that never comes fails, and does not hang. The limit is zero: the test waits for nothing.
#[test]
#[should_panic(expected = "1 envelopes did not reach")]
fn g1b_reach_fails_when_nothing_comes() {
    SentryServer::start().reach_within(1, Duration::ZERO);
}

/// The twin: the wait returns at once when the bodies are there.
#[test]
fn g1c_reach_returns_when_the_body_is_there() {
    let server = SentryServer::start();
    let delivery = deliver(server.dsn("key-g1c"), transport(), || tracing::warn!(target: "ferrobase::g1c", "text-g1c"));
    delivery.set_sentry(None);
    server.reach_within(1, Duration::ZERO);
}

#[test]
fn g2_close_sends_what_waits() {
    let server = SentryServer::start();
    let delivery = deliver(server.dsn("key-g2"), transport(), || {
        for _ in 0..3 {
            tracing::warn!(target: "ferrobase::g2", "text-g2");
        }
    });
    delivery.set_sentry(None);
    assert_eq!(server.bodies().len(), 3, "close flushed the three envelopes");
}

#[test]
fn g3_no_key_in_the_log_of_the_transport() {
    let server = SentryServer::start();
    // The capture sees the events of this thread only: the thread of the transport has no dispatcher, and the layer
    // keeps its events out of Sentry (ruling 18). The envelopes are searched for the key too.
    let (log, ()) = ferrobase_testlog::capture(|| {
        let delivery = deliver(server.dsn("key-g3"), transport(), || tracing::warn!(target: "ferrobase::g3", "text-g3"));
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

/// A server that takes connections and never answers.
fn hung_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a listener");
    let port = listener.local_addr().expect("an address").port();
    ferrobase_log::spawn_thread(move || {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept() {
            held.push(stream);
        }
    });
    port
}

#[test]
fn g5_close_returns_when_the_server_never_answers() {
    let port = hung_server();
    let transport = transport_with_timeouts(SHORT, SHORT).expect("a transport");
    let delivery = deliver(format!("http://key-g5@127.0.0.1:{port}/1"), transport, warn_other);
    close_guarded(delivery);
}

#[test]
fn g9_close_gives_up_at_its_deadline_and_says_so() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a listener");
    let port = listener.local_addr().expect("an address").port();
    let (accepted, wait_accepted) = mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept() {
            held.push(stream);
            let _ = accepted.send(());
        }
    });
    // The default timeouts: the request stays in flight far longer than the test; only the cut ends the close.
    let delivery = deliver(format!("http://key-g9@127.0.0.1:{port}/1"), transport(), warn_other);
    wait_accepted.recv_timeout(HANG_GUARD).expect("the request is in flight");
    let (log, ()) = ferrobase_testlog::capture(|| {
        delivery.close_sentry_until(|cut| {
            let _ = cut.send(false);
        });
    });
    assert_eq!(log.events_named("sentry_close_deadline").len(), 1, "one warn line says that the close gave up: {:?}", log.events);
}

/// The flush of the panic hook gives up at its deadline and says so (the final review, item 2); no time is measured: the
/// deadline is a message that the test sends.
#[test]
fn g10_the_flush_of_the_panic_hook_gives_up_at_its_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a listener");
    let port = listener.local_addr().expect("an address").port();
    let (accepted, wait_accepted) = mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept() {
            held.push(stream);
            let _ = accepted.send(());
        }
    });
    let delivery = deliver(format!("http://key-g10@127.0.0.1:{port}/1"), transport(), warn_other);
    wait_accepted.recv_timeout(HANG_GUARD).expect("the request is in flight");
    let (log, done) = ferrobase_testlog::capture(|| {
        delivery.flush_sentry_until(|cut| {
            let _ = cut.send(false);
        })
    });
    assert!(!done, "the flush did not end: the server never answers");
    assert_eq!(log.events_named("sentry_flush_deadline").len(), 1, "one warn line says that the flush gave up: {:?}", log.events);
}

/// The twin: a server that answers lets the flush end, with no warn line.
#[test]
fn g10b_the_flush_ends_when_the_server_answers() {
    let server = SentryServer::start();
    let delivery = deliver(server.dsn("key-g10b"), transport(), warn_other);
    let (log, done) = ferrobase_testlog::capture(|| delivery.flush_sentry_until(|_| {}));
    assert!(done);
    assert!(log.events_named("sentry_flush_deadline").is_empty());
    assert_eq!(server.bodies().len(), 1);
}

/// Reads a request head from `stream`.
fn read_head(stream: &mut impl Read) {
    let mut seen = Vec::new();
    let mut byte = [0_u8; 1];
    while !seen.ends_with(b"\r\n\r\n") {
        if !matches!(stream.read(&mut byte), Ok(1)) {
            return;
        }
        seen.push(byte[0]);
    }
}

#[test]
fn g6_a_proxy_in_the_env_does_not_divert_the_envelope() {
    const CHILD: &str = "FERROBASE_T5_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let server = SentryServer::start();
        let delivery = deliver(server.dsn("key-g6"), transport(), warn_other);
        delivery.set_sentry(None);
        println!("DIRECT={}", server.bodies().len());
        return;
    }
    // The proxy is a test Sentry server: it also takes a request in absolute form, so a diverted envelope shows there.
    let proxy = SentryServer::start();
    let proxy_url = format!("http://127.0.0.1:{}", proxy.port());
    let output = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", "sentry_server::g6_a_proxy_in_the_env_does_not_divert_the_envelope", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .env("HTTP_PROXY", &proxy_url)
        .env("http_proxy", &proxy_url)
        .env("ALL_PROXY", &proxy_url)
        .output()
        .expect("the child ran");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "the child failed: {stdout}");
    assert!(stdout.contains("DIRECT=1"), "the envelope went to the DSN host: {stdout}");
    assert_eq!(proxy.bodies().len(), 0, "the proxy of the env got nothing");
}

#[test]
fn g7_a_redirect_is_not_followed() {
    let target = SentryServer::start();
    let location = format!("http://127.0.0.1:{}/api/1/envelope/", target.port());
    let listener = TcpListener::bind("127.0.0.1:0").expect("a listener");
    let port = listener.local_addr().expect("an address").port();
    let (hit, hits) = mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            read_head(&mut stream);
            let reply =
                format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(reply.as_bytes());
            let _ = hit.send(());
        }
    });
    let delivery = deliver(format!("http://key-g7@127.0.0.1:{port}/1"), transport(), warn_other);
    delivery.set_sentry(None);
    hits.recv_timeout(HANG_GUARD).expect("the first server got the request");
    assert_eq!(target.bodies().len(), 0, "the redirect was not followed");
}

#[test]
#[expect(
    deprecated,
    reason = "rustls 0.23.48 marks the ring provider deprecated (no post-quantum key exchange); a test server on loopback needs none"
)]
fn g8_a_self_signed_server_is_refused() {
    let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).expect("a certificate");
    let key = rustls::pki_types::PrivateKeyDer::try_from(certified.signing_key.serialize_der()).expect("a key");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(vec![certified.cert.der().clone()], key)
        .expect("a server config");
    let listener = TcpListener::bind("127.0.0.1:0").expect("a listener");
    let port = listener.local_addr().expect("an address").port();
    let (done, answer) = mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        let Ok((stream, _)) = listener.accept() else { return };
        let Ok(connection) = rustls::ServerConnection::new(Arc::new(config)) else { return };
        let mut tls = rustls::StreamOwned::new(connection, stream);
        let mut byte = [0_u8; 1];
        // A client that refuses the certificate sends an alert, so the read fails before a request byte.
        let _ = done.send(matches!(tls.read(&mut byte), Ok(1)));
    });
    let delivery = deliver(format!("https://key-g8@127.0.0.1:{port}/1"), transport(), warn_other);
    close_guarded(delivery);
    let got_request = answer.recv_timeout(HANG_GUARD).expect("the server saw the connection");
    assert!(!got_request, "a request came over a connection with a certificate that no root signs");
}

/// Part 1e-7, ruling 2: the workspace turns on `reqwest/http2` for push, and the transport of Sentry offers HTTP/1.1 only
/// (no `h2` in the ALPN of its ClientHello).
#[test]
fn g11_the_transport_offers_http1_only() {
    let hello = ferrobase_testlog::hello::HelloListener::start();
    let delivery = deliver(format!("https://key-g11@127.0.0.1:{}/1", hello.port()), transport(), warn_other);
    close_guarded(delivery);
    assert_eq!(hello.alpn(), ["http/1.1"]);
}
