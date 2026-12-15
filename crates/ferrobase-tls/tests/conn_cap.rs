//! The log of the refusals of a cap (round 2 of the final fix pass): one `warn` line `public_conn_refused` with the
//! listener, the kind of the cap and the count since the last line, at most once a minute for each listener, spaced by the
//! clock of the database. The peer address is in a `debug` line only. No test sleeps.
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::TestClock;
use ferrobase_testlog::{Capturing, Event};
use ferrobase_tls::conn_cap::ConnCap;

const MINUTE: Duration = Duration::from_secs(60);

fn peer(text: &str) -> SocketAddr {
    text.parse().unwrap()
}

fn lines(log: &Capturing, level: tracing::Level) -> Vec<Event> {
    log.all().into_iter().filter(|line| line.level == level && line.field("event") == Some("public_conn_refused")).collect()
}

#[test]
fn refusals_are_one_warn_line_a_minute_with_the_count_and_no_address() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let clock = TestClock::at(1_000_000);
    let cap = ConnCap::logged("tls", Arc::new(clock.clone()), 1, 1);
    let _held = cap.admit(peer("192.0.2.1:1000")).expect("the first");

    // The first refusal writes its line at once; the next two in the same minute add to the count only.
    assert!(cap.admit(peer("192.0.2.1:1001")).is_none());
    let warns = lines(&log, tracing::Level::WARN);
    assert_eq!(warns.len(), 1);
    assert_eq!(warns[0].field("listener"), Some("tls"));
    assert_eq!(warns[0].field("count"), Some("1"));
    assert!(cap.admit(peer("192.0.2.2:1001")).is_none());
    assert!(cap.admit(peer("192.0.2.3:1001")).is_none());
    assert_eq!(lines(&log, tracing::Level::WARN).len(), 1, "no second line in the same minute");

    // A minute later, the next refusal writes the line with the count since the last one: the two and itself.
    clock.advance(MINUTE);
    assert!(cap.admit(peer("192.0.2.4:1001")).is_none());
    let warns = lines(&log, tracing::Level::WARN);
    assert_eq!(warns.len(), 2);
    assert_eq!(warns[1].field("count"), Some("3"));
    assert_eq!(cap.refused(), 4);

    // The kind is on each line, and no warn line holds a peer address (the debug line has it).
    assert!(warns.iter().all(|line| line.field("kind").is_some()));
    for line in &warns {
        let text = format!("{line:?}");
        assert!(!text.contains("192.0.2"), "an address at warn: {text}");
    }
    let debugs = lines(&log, tracing::Level::DEBUG);
    assert_eq!(debugs.len(), 4, "one debug line for each refusal");
    assert!(debugs[0].field("peer").is_some_and(|peer| peer.contains("192.0.2.1")));
}

#[test]
fn each_listener_has_its_own_minute_and_the_kind_tells_the_cap() {
    ferrobase_testlog::keep_call_sites_open();
    let log = Capturing::start();
    let clock: Arc<TestClock> = Arc::new(TestClock::at(5_000_000));
    // The per-peer cap of 1 and an open cap of 10: the second connection of one address is a refusal of kind `peer`.
    let tls = ConnCap::logged("tls", clock.clone(), 10, 1);
    let port80 = ConnCap::logged("port80", clock, 1, 10);
    let _a = tls.admit(peer("192.0.2.1:1")).expect("a");
    let _b = port80.admit(peer("192.0.2.1:1")).expect("b");
    assert!(tls.admit(peer("192.0.2.1:2")).is_none());
    assert!(port80.admit(peer("192.0.2.2:2")).is_none());
    let warns = lines(&log, tracing::Level::WARN);
    assert_eq!(warns.len(), 2, "one line for each listener");
    let kinds: Vec<_> = warns.iter().map(|line| (line.field("listener"), line.field("kind"))).collect();
    assert!(kinds.contains(&(Some("tls"), Some("peer"))), "{kinds:?}");
    assert!(kinds.contains(&(Some("port80"), Some("open"))), "{kinds:?}");
}
