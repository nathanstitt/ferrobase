//! The DNSBL lookups (plan mail-3, Task 5; spec 12.3; rulings 10, 11, 25, 26; pre-flight F2; security C25, C42, C51,
//! C52).
//!
//! The session tests use the fixture of tests/smtp_rcpt.rs (the domain `a.test`, ann the admin with a personal mailbox,
//! the address `ann@a.test`) with a `FakeDns` in place of the resolver of the settings. The client of each session is
//! `127.0.0.1`, so the query name of the zone `bl.test` is `1.0.0.127.bl.test`. The tests of `Dnsbl::check` and of the
//! log lines run the client with no session.
//!
//! Test rules: no sleep, no poll, no random input. A time limit is tested with zero and a twin with one hour (ruling 25).
//! The one time bound is `HANG_GUARD` (60 s, in `SmtpClient`), on a failure path only. Each "refused" case has a twin
//! that passes.
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use ferrobase_pkg_mailproto::dns::{Dns, FakeDns};
use ferrobase_pkg_mailproto::dnsbl::{Dnsbl, DnsblResult, REFUSED_LOG_INTERVAL};
use serde_json::{Value, json};

use crate::smtp_rcpt::{Fx, ask, codes, end_data, fixture_dns, rcpt};

const HOUR: Duration = Duration::from_secs(3600);

/// The limit of a wait that must end: it fires only on a failure of the test.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The query name of the session client `127.0.0.1` in `bl.test`.
const CLIENT_NAME: &str = "1.0.0.127.bl.test";

fn fake(table: &Value) -> Arc<FakeDns> {
    Arc::new(FakeDns::from_json(table).expect("the DNS table"))
}

/// The fixture with `settings` on `dns`.
async fn fixture(settings: &[(&str, &str)], dns: &Arc<FakeDns>) -> Fx {
    let dns: Arc<dyn Dns> = Arc::clone(dns) as Arc<dyn Dns>;
    fixture_dns(settings, dns).await
}

/// The reply that refuses a client of `bl.test`.
fn listed() -> (u16, String) {
    (550, "5.7.1 Client address listed by bl.test".to_string())
}

/// L1 (RFC 5782 2.1, 2.4): the octets of IPv4 and the 32 nibbles of IPv6 in reverse order; an IPv4 address in the IPv6
/// form is looked up as IPv4.
#[test]
fn query_names() {
    let name = |ip: &str, zone: &str| Dnsbl::query_name(ip.parse::<IpAddr>().expect("an address"), zone);
    assert_eq!(name("192.0.2.1", "bl.test"), "1.2.0.192.bl.test");
    assert_eq!(name("2001:db8::1", "bl.test"), format!("1.{}8.b.d.0.1.0.0.2.bl.test", "0.".repeat(23)));
    // The example of RFC 5782 section 2.4.
    assert_eq!(
        name("2001:db8:1:2:3:4:567:89ab", "ugly.example"),
        "b.a.9.8.7.6.5.0.4.0.0.0.3.0.0.0.2.0.0.0.1.0.0.0.8.b.d.0.1.0.0.2.ugly.example"
    );
    assert_eq!(name("::ffff:192.0.2.1", "bl.test"), "1.2.0.192.bl.test", "the IPv6 form of an IPv4 address");
    assert_eq!(name("192.0.2.1", "BL.test."), "1.2.0.192.bl.test", "the normal form of the zone");
}

/// L2 (ruling 10 (2), spec 12.3): a client that `bl.test` lists is refused at RCPT with the zone in the reply, except
/// for `postmaster@` and `abuse@` of our domain and the bare `<Postmaster>`. The exemption does not open the relay: a
/// role address of another domain is still refused. Twin: the same recipient from a client that no zone lists passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listed_reject() {
    let dns = fake(&json!({ "a": { CLIENT_NAME: ["127.0.0.2"] } }));
    let fx = fixture(&[("dnsbl.zones", "bl.test")], &dns).await;
    let mut client = fx.in_transaction("").await;
    assert_eq!(rcpt(&mut client, "ann@a.test").await, listed(), "a listed client");
    assert_eq!(codes(&rcpt(&mut client, "postmaster@a.test").await), (250, "2.1.5"), "postmaster@ is exempt");
    assert_eq!(codes(&rcpt(&mut client, "Abuse@a.test").await), (250, "2.1.5"), "abuse@ is exempt, in any case");
    assert_eq!(codes(&rcpt(&mut client, "Postmaster").await), (250, "2.1.5"), "the bare <Postmaster> is exempt");
    assert_eq!(rcpt(&mut client, "postmaster@other.test").await, (550, "5.7.1 Relay access denied".to_string()), "no relay");
    assert_eq!(rcpt(&mut client, "ann@a.test").await, listed(), "each RCPT of the session is checked");
    assert_eq!(codes(&ask(&mut client, "RSET\r\n").await), (250, "2.0.0"));
    assert_eq!(codes(&ask(&mut client, "MAIL FROM:<x@b.test>\r\n").await), (250, "2.1.0"));
    assert_eq!(rcpt(&mut client, "ann@a.test").await, listed(), "a second transaction keeps the answer");
    assert_eq!(dns.queries(), [("a".to_string(), CLIENT_NAME.to_string())], "one lookup for the connection");

    let clean = fake(&json!({ "a": { "1.0.0.127.other.test": ["127.0.0.2"] } }));
    let fx = fixture(&[("dnsbl.zones", "bl.test")], &clean).await;
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "ann@a.test").await), (250, "2.1.5"), "twin: a client that no zone lists");
}

/// L2b (ruling 10 (2), Task 5 review): a sub-address of `postmaster@` (`postmaster+x@`) from a listed client passes the
/// DNSBL step, as `route::resolve` reads it. Twin: a sub-address of another user is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sub_address_of_postmaster_is_exempt() {
    let dns = fake(&json!({ "a": { CLIENT_NAME: ["127.0.0.2"] } }));
    let fx = fixture(&[("dnsbl.zones", "bl.test")], &dns).await;
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "postmaster+x@a.test").await), (250, "2.1.5"), "postmaster+x@ is exempt");
    assert_eq!(rcpt(&mut client, "ann+x@a.test").await, listed(), "twin: another sub-address is refused");
}

/// L3 (ruling 14): with `dnsbl.action = score`, RCPT passes and the transaction holds the zones that list the client,
/// for the filter. Twin: with `reject`, the same client is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listed_score() {
    let dns = fake(&json!({ "a": { CLIENT_NAME: ["127.0.0.2"], "1.0.0.127.two.test": ["127.0.0.10"] } }));
    let fx = fixture(&[("dnsbl.zones", "bl.test, clean.test, two.test"), ("dnsbl.action", "score")], &dns).await;
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "ann@a.test").await), (250, "2.1.5"), "score: RCPT passes");
    end_data(&mut client).await;
    let envelopes = fx.envelopes();
    assert_eq!(envelopes[0].dnsbl, DnsblResult { listed: vec!["bl.test".to_string(), "two.test".to_string()] });

    let fx = fixture(&[("dnsbl.zones", "bl.test")], &dns).await;
    let mut client = fx.in_transaction("").await;
    assert_eq!(rcpt(&mut client, "ann@a.test").await, listed(), "twin: reject");
}

/// L4 (C42, C52): a time-out, a failure and an answer outside `127.0.0.0/8` are "not listed". The time-out and the failure
/// each give one `debug` line `mail_dnsbl_failed` with the zone and no address; an answer outside `127.0.0.0/8` and an
/// NXDOMAIN give no line. Twin: an answer in `127.0.0.0/8` is listed.
#[tokio::test]
async fn failure_is_not_listed() {
    let client: IpAddr = "192.0.2.1".parse().expect("an address");
    let dns = fake(&json!({
        "fail": { "1.2.0.192.slow.test": "timeout", "1.2.0.192.broken.test": "failed" },
        "a": { "1.2.0.192.outside.test": ["198.51.100.1"], "1.2.0.192.bl.test": ["127.0.0.2"] },
    }));
    let zones = ["slow.test", "broken.test", "outside.test", "nx.test", "bl.test"].map(str::to_string).to_vec();
    let dnsbl = Dnsbl::new(Arc::clone(&dns) as Arc<dyn Dns>, zones);
    let (log, result) = ferrobase_testlog::capture_async(dnsbl.check(client)).await;
    assert_eq!(result.listed, ["bl.test"], "only the answer in 127.0.0.0/8 lists");
    let failed: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_dnsbl_failed")).collect();
    let mut lines: Vec<(Option<&str>, Option<&str>, tracing::Level)> =
        failed.iter().map(|event| (event.field("zone"), event.field("code"), event.level)).collect();
    lines.sort();
    assert_eq!(
        lines,
        [(Some("broken.test"), Some("dns_failed"), tracing::Level::DEBUG), (Some("slow.test"), Some("timeout"), tracing::Level::DEBUG)]
    );
    for event in &log.events {
        let text = format!("{} {:?}", event.message, event.fields);
        assert!(!text.contains("192.0.2.1") && !text.contains("198.51.100.1") && !text.contains("127.0.0.2"), "an address: {text}");
    }

    let only = Dnsbl::new(Arc::clone(&dns) as Arc<dyn Dns>, vec!["outside.test".to_string()]);
    assert_eq!(only.check(client).await, DnsblResult::default(), "198.51.100.1 is not a listing");
}

/// L5 (spec ruling 36): with no zone (the default) the session asks nothing. Twin: with one zone it asks one A lookup of
/// the query name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_zones_ask_nothing() {
    let dns = fake(&json!({ "a": { CLIENT_NAME: ["127.0.0.2"] } }));
    let fx = fixture(&[], &dns).await;
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "ann@a.test").await), (250, "2.1.5"), "no zone: not listed");
    assert_eq!(dns.queries(), Vec::<(String, String)>::new(), "no zone: no query");

    let dns = fake(&json!({}));
    let fx = fixture(&[("dnsbl.zones", "bl.test")], &dns).await;
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "ann@a.test").await), (250, "2.1.5"), "twin: an NXDOMAIN is not listed");
    assert_eq!(dns.queries(), [("a".to_string(), CLIENT_NAME.to_string())], "twin: one query");
}

/// L6 (C25, pre-flight F2, ruling 25): the session waits for a zone that never answers only up to the bound. With the
/// bound zero, RCPT gets its reply and the zone is "not listed" (and a direct check writes its `debug` line). Twin: with
/// one hour, the same held zone that answers `127.0.0.2` after the RCPT is sent is listed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_wait_has_a_bound() {
    let mut table = FakeDns::from_json(&json!({})).expect("the DNS table");
    let _never = table.hold_a(CLIENT_NAME);
    let dns = Arc::new(table);
    let fx = fixture(&[("dnsbl.zones", "bl.test")], &dns).await;
    fx.inst.set_dnsbl_wait(Duration::ZERO);
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "ann@a.test").await), (250, "2.1.5"), "bound zero: not listed");
    assert_eq!(dns.queries(), [("a".to_string(), CLIENT_NAME.to_string())], "the lookup started");

    let (log, result) = ferrobase_testlog::capture_async(fx.inst.dnsbl.start(Ipv4Addr::LOCALHOST.into(), Duration::ZERO).finish()).await;
    assert_eq!(result, DnsblResult::default());
    let lines: Vec<_> = log
        .events
        .iter()
        .filter(|event| event.field("event") == Some("mail_dnsbl_failed"))
        .map(|event| (event.field("zone"), event.field("code"), event.level))
        .collect();
    assert_eq!(lines, [(Some("bl.test"), Some("no_answer"), tracing::Level::DEBUG)]);

    let mut table = FakeDns::from_json(&json!({})).expect("the DNS table");
    let answer = table.hold_a(CLIENT_NAME);
    let dns = Arc::new(table);
    let fx = fixture(&[("dnsbl.zones", "bl.test")], &dns).await;
    fx.inst.set_dnsbl_wait(HOUR);
    let mut client = fx.in_transaction("").await;
    client.send(b"RCPT TO:<ann@a.test>\r\n").await;
    answer.send_replace(Some(vec![Ipv4Addr::new(127, 0, 0, 2)]));
    assert_eq!(client.reply().await, listed(), "twin: one hour and an answer: listed");
}

/// L7 (controller ruling of 2026-12-23): an answer in `127.255.255.0/24` is a refusal of the zone (Spamhaus
/// `127.255.255.252/254/255`), not a listing: "not listed", with one `warn` line `mail_dnsbl_refused` that names the
/// zone and no address. Twin: `127.0.0.2` of another zone lists, and an answer of both lists.
#[tokio::test]
async fn a_refusal_of_the_zone_is_not_listed() {
    let client: IpAddr = "192.0.2.1".parse().expect("an address");
    let dns = fake(&json!({ "a": {
        "1.2.0.192.refuses.test": ["127.255.255.254"],
        "1.2.0.192.bl.test": ["127.0.0.2"],
        "1.2.0.192.both.test": ["127.255.255.254", "127.0.0.3"],
    } }));
    let zones = ["refuses.test", "bl.test", "both.test"].map(str::to_string).to_vec();
    let dnsbl = Dnsbl::new(Arc::clone(&dns) as Arc<dyn Dns>, zones);
    let (log, result) = ferrobase_testlog::capture_async(dnsbl.check(client)).await;
    assert_eq!(result.listed, ["bl.test", "both.test"], "127.255.255.254 alone is not a listing");
    let lines: Vec<_> = log
        .events
        .iter()
        .filter(|event| event.field("event") == Some("mail_dnsbl_refused"))
        .map(|event| (event.field("zone"), event.level))
        .collect();
    assert_eq!(lines, [(Some("refuses.test"), tracing::Level::WARN)]);
    for event in &log.events {
        let text = format!("{} {:?}", event.message, event.fields);
        assert!(!text.contains("192.0.2.1") && !text.contains("127.255.255.254"), "an address: {text}");
    }
}

/// L7b (coordinator ruling, fix round 1 of Task 6): a zone that refuses each query writes at most one
/// `mail_dnsbl_refused` line in `REFUSED_LOG_INTERVAL` (10 min) of the package clock for each instance. Two refusals in
/// the interval give one line; one more refusal 1 ms before the end of the interval gives none. Twin: at the end of the
/// interval, one more line. Another zone has its own interval.
#[tokio::test]
async fn a_refusing_zone_writes_one_line_in_the_interval() {
    assert_eq!(REFUSED_LOG_INTERVAL, Duration::from_secs(600));
    let dns = fake(&json!({ "a": {
        "1.2.0.192.refuses.test": ["127.255.255.254"],
        "1.2.0.192.other.test": ["127.255.255.255"],
    } }));
    let fx = fixture(&[("dnsbl.zones", "refuses.test")], &dns).await;
    let client: IpAddr = "192.0.2.1".parse().expect("an address");
    let refused = async |zone: &str| {
        let lookup = Dnsbl::new(Arc::clone(&dns) as Arc<dyn Dns>, vec![zone.to_string()]).start(client, HOUR);
        let (log, result) = ferrobase_testlog::capture_async(fx.inst.dnsbl_finish(lookup)).await;
        assert_eq!(result, DnsblResult::default(), "a refusal is not a listing");
        log.events.iter().filter(|event| event.field("event") == Some("mail_dnsbl_refused")).count()
    };
    let lines = [refused("refuses.test").await, refused("refuses.test").await, refused("other.test").await];
    assert_eq!(lines, [1, 0, 1], "one line in the interval for each zone");
    fx.h.clock().advance(REFUSED_LOG_INTERVAL - Duration::from_millis(1));
    assert_eq!(refused("refuses.test").await, 0, "1 ms before the end of the interval");
    fx.h.clock().advance(Duration::from_millis(1));
    assert_eq!(refused("refuses.test").await, 1, "twin: at the end of the interval, one more line");
}

/// L8 (ruling 26): a stop of the listener while the first RCPT waits for a held DNSBL lookup ends the wait: the client
/// reads `421 4.3.2` and the end of the stream. The session waits with a bound of one hour, so only the stop can end it.
/// Twin: L6, where the same held lookup with its answer gives the RCPT reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stop_ends_the_dnsbl_wait() {
    let mut table = FakeDns::from_json(&json!({})).expect("the DNS table");
    let _never = table.hold_a(CLIENT_NAME);
    let dns = Arc::new(table);
    let fx = fixture(&[("dnsbl.zones", "bl.test")], &dns).await;
    fx.inst.set_dnsbl_wait(HOUR);
    let mut waits = fx.inst.dnsbl_waits();
    let mut client = fx.in_transaction("").await;
    client.send(b"RCPT TO:<ann@a.test>\r\n").await;
    tokio::time::timeout(HANG_GUARD, waits.wait_for(|count| *count >= 1))
        .await
        .expect("the RCPT waits before the hang guard")
        .expect("the probe");
    fx.stop.send_replace(true);
    assert_eq!(client.reply().await, (421, "4.3.2 Service shutting down".to_string()));
    assert_eq!(client.rest().await, b"", "the connection closes after the reply");
}
