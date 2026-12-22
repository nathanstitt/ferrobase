//! The DNS of `mailproto` (plan mail-2, Task 4; spec 12.6): the fake table of the tests and the resolver of production.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. No test sends a DNS query: the resolver is only built.
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use ferrobase_pkg_mailproto::MailSettings;
use ferrobase_pkg_mailproto::dns::{Dns, DnsError, FakeDns, HickoryDns, MAX_RECORDS, MxRecord, TlsaAnswer, TlsaRecord};
use serde_json::{Value, json};

/// The fake table of N1: each kind, a name with many records, and a name that fails.
fn table() -> Value {
    let many: Vec<String> = (0..70).map(|n| format!("192.0.2.{n}")).collect();
    json!({
        "mx": {
            "example.test": [[10, "mx.example.test"], [20, "MX2.Example.Test."]],
            "null.test": [[0, "."]],
            "empty.test": [],
        },
        "a": { "mx.example.test": ["192.0.2.1"], "many.test": many },
        "aaaa": { "mx.example.test": ["2001:db8::1"] },
        "txt": { "example.test": ["v=spf1 -all"] },
        "ptr": { "192.0.2.1": ["mx.example.test"] },
        "tlsa": {
            "_25._tcp.mx.example.test": { "secure": true, "records": [[3, 1, 1, "0aFF"]] },
        },
        "fail": { "timeout.test": "timeout" },
    })
}

/// N1: the fake answers each kind from its table. A name with no entry is `NxDomain`; a name of the table with no entry
/// of the kind, and an empty list, are `NoRecords`; a `fail` entry is `Timeout` for each kind. An answer holds at most
/// `MAX_RECORDS` records. `queries()` lists each query in order.
#[tokio::test]
async fn the_fake_answers_its_table() {
    let dns = FakeDns::from_json(&table()).expect("the table");
    let mx = |preference, exchange: &str| MxRecord { preference, exchange: exchange.to_string() };
    assert_eq!(dns.mx("example.test").await, Ok(vec![mx(10, "mx.example.test"), mx(20, "mx2.example.test")]));
    assert_eq!(dns.mx("null.test").await, Ok(vec![mx(0, ".")]), "a null MX");
    assert_eq!(dns.a("mx.example.test").await, Ok(vec![Ipv4Addr::new(192, 0, 2, 1)]));
    assert_eq!(dns.aaaa("mx.example.test").await, Ok(vec!["2001:db8::1".parse::<Ipv6Addr>().expect("an address")]));
    assert_eq!(dns.txt("example.test").await, Ok(vec!["v=spf1 -all".to_string()]));
    let ip: IpAddr = "192.0.2.1".parse().expect("an address");
    assert_eq!(dns.ptr(ip).await, Ok(vec!["mx.example.test".to_string()]));
    let tlsa = TlsaAnswer { records: vec![TlsaRecord { usage: 3, selector: 1, matching: 1, data: vec![0x0a, 0xff] }], secure: true };
    assert_eq!(dns.tlsa("_25._tcp.mx.example.test").await, Ok(tlsa));

    let many = dns.a("many.test").await.expect("many records");
    assert_eq!(many.len(), MAX_RECORDS, "the answer is cut to the limit");
    assert_eq!(many.first(), Some(&Ipv4Addr::new(192, 0, 2, 0)), "the first records are kept");

    assert_eq!(dns.mx("absent.test").await, Err(DnsError::NxDomain));
    assert_eq!(dns.ptr("192.0.2.9".parse().expect("an address")).await, Err(DnsError::NxDomain));
    assert_eq!(dns.txt("mx.example.test").await, Err(DnsError::NoRecords), "a known name with no TXT");
    assert_eq!(dns.mx("empty.test").await, Err(DnsError::NoRecords), "an empty list");
    assert_eq!(dns.a("timeout.test").await, Err(DnsError::Timeout));
    assert_eq!(dns.tlsa("timeout.test").await, Err(DnsError::Timeout));

    let queries = dns.queries();
    assert!(!queries.is_empty(), "the fake lists its queries");
    let expected: Vec<(String, String)> = [
        ("mx", "example.test"),
        ("mx", "null.test"),
        ("a", "mx.example.test"),
        ("aaaa", "mx.example.test"),
        ("txt", "example.test"),
        ("ptr", "192.0.2.1"),
        ("tlsa", "_25._tcp.mx.example.test"),
        ("a", "many.test"),
        ("mx", "absent.test"),
        ("ptr", "192.0.2.9"),
        ("txt", "mx.example.test"),
        ("mx", "empty.test"),
        ("a", "timeout.test"),
        ("tlsa", "timeout.test"),
    ]
    .into_iter()
    .map(|(kind, name)| (kind.to_string(), name.to_string()))
    .collect();
    assert_eq!(queries, expected);
}

/// N1 (the table): a table with an unknown key or a bad value is refused with the place of the fault. The twin: the
/// table of N1 loads.
#[test]
fn a_bad_table_is_refused() {
    let bad = [
        json!({ "srv": {} }),
        json!({ "mx": { "x.test": [[10]] } }),
        json!({ "a": { "x.test": ["2001:db8::1"] } }),
        json!({ "ptr": { "not-an-ip": ["x.test"] } }),
        json!({ "tlsa": { "x.test": { "secure": true, "records": [[3, 1, 1, "0g"]] } } }),
        json!({ "fail": { "x.test": "slow" } }),
        json!(["not an object"]),
    ];
    for table in bad {
        assert!(FakeDns::from_json(&table).is_err(), "{table} is refused");
    }
    assert!(FakeDns::from_json(&table()).is_ok(), "the table of N1 loads");
}

/// N1b: a TXT answer with more than `MAX_RECORDS` records is refused (`too_many`): a cut could drop the `v=spf1` record.
/// The twin: `MAX_RECORDS` TXT records pass. A name that is not ASCII is `bad_name` (names are punycode); the twin is
/// its punycode form, which the table answers.
#[tokio::test]
async fn too_many_txt_records_and_names_that_are_not_ascii_are_refused() {
    let texts = |count: usize| (0..count).map(|n| format!("t{n}")).collect::<Vec<_>>();
    let dns = FakeDns::from_json(&json!({
        "txt": { "many.test": texts(MAX_RECORDS + 1), "full.test": texts(MAX_RECORDS) },
        "a": { "xn--exmple-cua.test": ["192.0.2.1"] },
    }))
    .expect("the table");
    assert_eq!(dns.txt("many.test").await, Err(DnsError::Failed("too_many".to_string())));
    assert_eq!(dns.txt("full.test").await.map(|found| found.len()), Ok(MAX_RECORDS), "the limit passes");
    assert_eq!(dns.a("exämple.test").await, Err(DnsError::Failed("bad_name".to_string())));
    assert_eq!(dns.a("xn--exmple-cua.test").await, Ok(vec![Ipv4Addr::new(192, 0, 2, 1)]), "the punycode form");
}

/// N2: a query name is the same in each case and with or without the last dot; a name of the table is too.
#[tokio::test]
async fn names_are_case_insensitive_and_absolute() {
    let dns = FakeDns::from_json(&json!({
        "mx": { "Example.Test.": [[10, "mx.example.test"]] },
        "txt": { "example.test": ["v=spf1 -all"] },
    }))
    .expect("the table");
    let answer = Ok(vec![MxRecord { preference: 10, exchange: "mx.example.test".to_string() }]);
    for name in ["example.test", "Example.Test.", "EXAMPLE.TEST", "example.test."] {
        assert_eq!(dns.mx(name).await, answer, "mx {name}");
        assert_eq!(dns.txt(name).await, Ok(vec!["v=spf1 -all".to_string()]), "txt {name}");
    }
    let names: Vec<String> = dns.queries().into_iter().map(|(_, name)| name).collect();
    assert!(!names.is_empty(), "the fake lists its queries");
    assert!(names.iter().all(|name| name == "example.test"), "each query has the normal form: {names:?}");
}

/// N3: the resolver builds from a list of servers and from the system configuration, with and without DANE; a bad
/// `dns.servers` is a `SettingError` of the parse. No query is sent.
#[tokio::test]
async fn hickory_builds_from_settings() {
    let server: SocketAddr = "127.0.0.1:0".parse().expect("an address");
    assert!(HickoryDns::new(&[server], false).is_ok(), "a server list");
    assert!(HickoryDns::new(&[server], true).is_ok(), "a server list with DANE");
    assert!(HickoryDns::new(&[], false).is_ok(), "the system configuration");

    let map = |servers: &str| {
        BTreeMap::from([
            ("hostname".to_string(), Some(json!("mx.example.test"))),
            ("outbound".to_string(), Some(json!("direct"))),
            ("dns.servers".to_string(), Some(json!(servers))),
        ])
    };
    let error = MailSettings::from_map(&map("not-an-address")).expect_err("a bad server");
    assert_eq!(error.key, "dns.servers");
    let settings = MailSettings::from_map(&map("192.0.2.53, [2001:db8::1]:5353")).expect("two servers");
    assert_eq!(settings.dns_servers, Some(vec!["192.0.2.53".to_string(), "[2001:db8::1]:5353".to_string()]));
}
