//! The declaration of `mailproto`, its settings, its registries and its text values (plan mail-2, Task 2).
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Lists of keys are compared as sets.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::{Database, Options, PackageAccess, PackageName, Peers, Schema};
use ferrobase_js::{PackageSecretError, PackageSecrets, RegistryForm};
use ferrobase_packages::manifest::ConfigType;
use ferrobase_packages::rust::{ListenerTls, compile_rust};
use ferrobase_packages::rust_package::{PackageContext, PackageError, RustPackage, RustPackages};
use ferrobase_pkg_mailproto::model::{Direction, MemberRole, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::registries::{check_before_send_result, check_delivered_result, check_extract_result, check_filter_result};
use ferrobase_pkg_mailproto::settings::{DnsblAction, MAX_DNSBL_ZONES, MtaStsMode, Outbound, RelaySecurity};
use ferrobase_pkg_mailproto::{DECL, Mail, MailSettings, SettingError};
use serde_json::{Value, json};
use zeroize::Zeroizing;

/// The keys of spec 27 that the decl declares: each key but `extract.processes` and `extract.maxMemoryMb` (ruling 24).
const SPEC_KEYS: &[&str] = &[
    "hostname",
    "outbound",
    "inbound",
    "maxMessageBytes",
    "spoolBudget",
    "spoolFreeMargin",
    "maxRecipients",
    "maxReceivedHeaders",
    "maxIndexedParts",
    "maxIndexedTextBytes",
    "extractInlineBytes",
    "defaultQuotaMb",
    "plusSeparator",
    "threadSubjectDays",
    "smtpIdle",
    "imapIdle",
    "imapSessionsPerUser",
    "imapFetchBatch",
    "qresyncRetention",
    "listen.maxConnections",
    "listen.maxPerAddress",
    "dns.servers",
    "dnsbl.zones",
    "dnsbl.action",
    "dnsbl.score",
    "dmarcReject",
    "arcTrustedSealers",
    "junkScore",
    "rejectScore",
    "filterFailure",
    "clamav.address",
    "clamav.timeout",
    "clamav.onError",
    "rspamd.url",
    "rspamd.timeout",
    "rspamd.onError",
    "queue.concurrency",
    "queue.perDomain",
    "queue.warnAfter",
    "queue.lifetime",
    "outboundBind4",
    "outboundBind6",
    "outboundIps",
    "outboundDane",
    "relay.host",
    "relay.port",
    "relay.security",
    "relay.username",
    "relay.pool",
    "relay.timeoutSeconds",
    "relay.spfInclude",
    "postmark.messageStream",
    "postmark.webhookSources",
    "sendLimit.recipients",
    "sendLimit.userHour",
    "sendLimit.userDay",
    "sendLimit.deploymentDay",
    "containment.enabled",
    "containment.window",
    "containment.minFailures",
    "containment.share",
    "dkim.rotateDays",
    "mtaSts.mode",
    "notifyBatch",
    "extract.timeout",
    "extract.maxInputBytes",
];

const S: ConfigType = ConfigType::String;
const I: ConfigType = ConfigType::Int;
const B: ConfigType = ConfigType::Bool;
const D: ConfigType = ConfigType::Duration;

/// The type and the default (JSON text) of each key of spec 27 (types: ruling 3).
const SPEC_TYPES: &[(&str, ConfigType, Option<&str>)] = &[
    ("hostname", S, None),
    ("outbound", S, None),
    ("inbound", S, Some("\"smtp\"")),
    ("maxMessageBytes", I, Some("26214400")),
    ("spoolBudget", I, Some("419430400")),
    ("spoolFreeMargin", I, Some("1073741824")),
    ("maxRecipients", I, Some("100")),
    ("maxReceivedHeaders", I, Some("100")),
    ("maxIndexedParts", I, Some("256")),
    ("maxIndexedTextBytes", I, Some("1048576")),
    ("extractInlineBytes", I, Some("2097152")),
    ("defaultQuotaMb", I, Some("10240")),
    ("plusSeparator", S, Some("\"+\"")),
    ("threadSubjectDays", I, Some("60")),
    ("smtpIdle", D, Some("\"5m\"")),
    ("imapIdle", D, Some("\"30m\"")),
    ("imapSessionsPerUser", I, Some("20")),
    ("imapFetchBatch", I, Some("1000")),
    ("qresyncRetention", D, Some("\"30d\"")),
    ("listen.maxConnections", I, Some("1024")),
    ("listen.maxPerAddress", I, Some("32")),
    ("dns.servers", S, None),
    ("dnsbl.zones", S, Some("\"\"")),
    ("dnsbl.action", S, Some("\"reject\"")),
    ("dnsbl.score", S, Some("\"5\"")),
    ("dmarcReject", S, Some("\"reject\"")),
    ("arcTrustedSealers", S, Some("\"\"")),
    ("junkScore", S, Some("\"6\"")),
    ("rejectScore", S, Some("\"15\"")),
    ("filterFailure", S, Some("\"accept\"")),
    ("clamav.address", S, None),
    ("clamav.timeout", D, Some("\"30s\"")),
    ("clamav.onError", S, Some("\"tempfail\"")),
    ("rspamd.url", S, None),
    ("rspamd.timeout", D, Some("\"15s\"")),
    ("rspamd.onError", S, Some("\"accept\"")),
    ("queue.concurrency", I, Some("8")),
    ("queue.perDomain", I, Some("2")),
    ("queue.warnAfter", D, Some("\"4h\"")),
    ("queue.lifetime", D, Some("\"5d\"")),
    ("outboundBind4", S, None),
    ("outboundBind6", S, None),
    ("outboundIps", S, None),
    ("outboundDane", B, Some("false")),
    ("relay.host", S, None),
    ("relay.port", I, None),
    ("relay.security", S, Some("\"starttls\"")),
    ("relay.username", S, None),
    ("relay.pool", I, Some("2")),
    ("relay.timeoutSeconds", I, Some("30")),
    ("relay.spfInclude", S, None),
    ("postmark.messageStream", S, Some("\"outbound\"")),
    ("postmark.webhookSources", S, Some("\"\"")),
    ("sendLimit.recipients", I, Some("100")),
    ("sendLimit.userHour", I, Some("500")),
    ("sendLimit.userDay", I, Some("2000")),
    ("sendLimit.deploymentDay", I, Some("0")),
    ("containment.enabled", B, Some("true")),
    ("containment.window", D, Some("\"24h\"")),
    ("containment.minFailures", I, Some("5")),
    ("containment.share", S, Some("\"0.8\"")),
    ("dkim.rotateDays", I, Some("180")),
    ("mtaSts.mode", S, Some("\"testing\"")),
    ("notifyBatch", D, Some("\"2m\"")),
    ("extract.timeout", D, Some("\"20s\"")),
    ("extract.maxInputBytes", I, Some("16777216")),
];

fn set<'a>(items: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    items.into_iter().map(str::to_string).collect()
}

/// A map with the two required keys and `more`.
fn map_with(more: &[(&str, Value)]) -> BTreeMap<String, Option<Value>> {
    let mut map =
        BTreeMap::from([("hostname".to_string(), Some(json!("mx.example.test"))), ("outbound".to_string(), Some(json!("direct")))]);
    for (key, value) in more {
        map.insert((*key).to_string(), Some(value.clone()));
    }
    map
}

/// D1: the decl passes the check of `compile_rust` and has the keys, secrets, listeners, paths, tables and registries of
/// spec 6.1 and 27 with the names of ruling 60.
#[test]
fn the_decl_compiles() {
    let manifest = compile_rust(&DECL).expect("the decl compiles");
    assert_eq!(manifest.name, "mailproto");
    assert_eq!(DECL.crate_name, "ferrobase-pkg-mailproto");

    let keys: BTreeSet<String> = manifest.config.keys().cloned().collect();
    assert!(!keys.is_empty());
    assert_eq!(keys, set(SPEC_KEYS.iter().copied()));
    // Each key has the type and the default of the spec.
    let want: BTreeMap<&str, (ConfigType, Option<&str>)> =
        SPEC_TYPES.iter().map(|(key, key_type, default)| (*key, (*key_type, *default))).collect();
    let got: BTreeMap<&str, (ConfigType, Option<&str>)> =
        DECL.config.iter().map(|declared| (declared.key, (declared.key_type, declared.default))).collect();
    assert_eq!(want.len(), SPEC_TYPES.len(), "each key is in the table one time");
    assert_eq!(set(want.keys().copied()), set(SPEC_KEYS.iter().copied()));
    assert_eq!(got, want);
    assert!(!keys.contains("extract.processes") && !keys.contains("extract.maxMemoryMb"), "ruling 24");

    let secrets: BTreeSet<String> = manifest.secrets.keys().cloned().collect();
    assert_eq!(secrets, set(["relay.password", "postmark.serverToken", "postmark.webhookSecret", "rspamd.password"]));
    assert_eq!(DECL.required, ["hostname", "outbound"]);

    assert_eq!(set(manifest.capabilities.listen.iter().map(String::as_str)), set(["smtp", "submission", "submissions", "imaps"]));
    let listeners: BTreeSet<(&str, u16, &str)> = DECL
        .listeners
        .iter()
        .map(|listener| {
            let tls = match listener.tls {
                ListenerTls::StartTls => "starttls",
                ListenerTls::Implicit => "implicit",
                ListenerTls::None => "none",
            };
            (listener.name, listener.port, tls)
        })
        .collect();
    assert_eq!(
        listeners,
        BTreeSet::from([
            ("smtp", 25, "starttls"),
            ("submission", 587, "starttls"),
            ("submissions", 465, "implicit"),
            ("imaps", 993, "implicit")
        ])
    );
    assert_eq!(manifest.capabilities.fetch, ["*"]);
    assert!(!manifest.capabilities.sql);

    assert_eq!(
        set(DECL.top_level_paths.iter().copied()),
        set([
            "/.well-known/mta-sts.txt",
            "/.well-known/autoconfig",
            "/mail/config-v1.1.xml",
            "/autodiscover/autodiscover.xml",
            "/Autodiscover/Autodiscover.xml"
        ])
    );
    // Ruling 62: each path that names one file takes only itself; `/.well-known/autoconfig` takes the paths below it.
    assert_eq!(
        set(DECL.exact_paths.iter().copied()),
        set(["/.well-known/mta-sts.txt", "/mail/config-v1.1.xml", "/autodiscover/autodiscover.xml", "/Autodiscover/Autodiscover.xml"])
    );
    assert_eq!(
        set(DECL.private_tables.iter().copied()),
        set([
            "_mailproto_dkim_keys",
            "_mailproto_queue",
            "_mailproto_queue_rcpts",
            "_mailproto_imap_folders",
            "_mailproto_imap_uids",
            "_mailproto_imap_vanished",
            "_mailproto_send_log",
            "_mailproto_mta_sts",
            "_mailproto_webhook_events",
            "_mailproto_cursors",
            "_mailproto_after_commit"
        ])
    );
    let registries: BTreeSet<(&str, u16, Duration)> =
        DECL.registries.iter().map(|registry| (registry.name, registry.max_entries, registry.limit)).collect();
    assert_eq!(
        registries,
        BTreeSet::from([
            ("mailproto.filters", 16, Duration::from_secs(5)),
            ("mailproto.delivered", 16, Duration::from_secs(5)),
            ("mailproto.beforeSend", 16, Duration::from_secs(2)),
            ("mailproto.extract", 16, Duration::from_secs(10)),
        ])
    );
    assert!(DECL.registries.iter().all(|registry| registry.form == RegistryForm::Function));
    assert!(DECL.has_seed && DECL.client.is_none() && DECL.wrapped_tables.is_empty() && DECL.peer_versions.is_empty());

    // The types text passes the check of `RustPackages::new` and names each registry.
    RustPackages::new(vec![Arc::new(Mail::default())]).expect("the types text passes");
    let text = Mail::default().registry_types().expect("a types text");
    for registry in DECL.registries {
        assert!(text.contains(&format!("'{}':", registry.name)), "the text names {}", registry.name);
    }
    // M3 of the final review: the text names each fixed reserved reason code of the steps of the chain.
    for code in ["virus", "header_too_large", "dmarc_reject", "dmarc_quarantine", "dmarc_temperror"] {
        assert!(ferrobase_pkg_mailproto::filters::is_reserved_reason(code), "{code} is reserved");
        assert!(text.contains(&format!("`{code}`")), "the types text names the reserved code {code}");
    }
}

/// D2: with only the two required keys, each value is the default of spec 27.
#[test]
fn defaults_are_the_spec_values() {
    let got = MailSettings::from_map(&map_with(&[])).expect("the defaults parse");
    assert_eq!(got.hostname, "mx.example.test");
    assert_eq!(got.outbound, Outbound::Direct);
    assert_eq!(got.max_message_bytes, 26_214_400);
    assert_eq!(got.spool_budget, 16 * 26_214_400, "16 messages of the limit");
    assert_eq!(got.spool_free_margin, 1 << 30, "1 GiB");
    assert_eq!(got.max_recipients, 100);
    assert_eq!(got.plus_separator, "+");
    assert_eq!(got.thread_subject_days, 60);
    assert_eq!(got.smtp_idle, Duration::from_secs(5 * 60));
    assert_eq!(got.imap_idle, Duration::from_secs(30 * 60));
    assert_eq!(got.qresync_retention, Duration::from_secs(30 * 24 * 3600));
    assert_eq!(got.dnsbl_zones, Vec::<String>::new());
    assert!((got.junk_score - 6.0).abs() < f64::EPSILON);
    assert!((got.reject_score - 15.0).abs() < f64::EPSILON);
    assert_eq!(got.queue_concurrency, 8);
    assert!((got.containment_share - 0.8).abs() < f64::EPSILON);
    assert_eq!(got.mta_sts_mode, MtaStsMode::Testing);
    assert_eq!(got.extract_timeout, Duration::from_secs(20));
    assert_eq!(got.extract_max_input_bytes, 16_777_216);
    assert_eq!(got.default_quota_mb, 10_240);
    // The keys with no default.
    assert_eq!((got.dns_servers, got.outbound_ips, got.relay_host), (None, None, None));
    assert_eq!((got.relay_port, got.relay_security), (587, RelaySecurity::StartTls));

    // A context gives a duration in milliseconds, and a value of the context wins over the default.
    let got = MailSettings::from_map(&map_with(&[("smtpIdle", json!(1500)), ("maxRecipients", json!(7))])).expect("parses");
    assert_eq!((got.smtp_idle, got.max_recipients), (Duration::from_millis(1500), 7));
}

/// D3: each bad value is a `SettingError` with its key, and its text holds no value. The twins pass.
#[test]
fn bad_values_name_the_key() {
    let cases: &[(&str, Value)] = &[
        ("outbound", json!("smtp")),
        ("dnsbl.action", json!("drop")),
        ("junkScore", json!("six")),
        ("junkScore", json!("1e3")),
        ("rejectScore", json!("9".repeat(400))),
        ("containment.share", json!("NaN")),
        ("dnsbl.zones", json!("a,,b")),
        ("hostname", json!("mx example")),
        ("maxRecipients", json!(0)),
        ("smtpIdle", json!("soon")),
        ("outboundDane", json!("yes")),
        ("relay.pool", json!(65)),
        ("outboundBind4", json!("::1")),
        ("containment.share", json!("1.5")),
        ("hostname", json!("_mx.example.test")),
        ("dnsbl.zones", json!("_zen.test")),
        ("relay.spfInclude", json!("_spf example.test")),
        ("relay.host", json!("[::1]")),
        ("relay.host", json!("smtp_relay!.test")),
        ("arcTrustedSealers", json!("a b.test")),
    ];
    for (key, value) in cases {
        let error = MailSettings::from_map(&map_with(&[(key, value.clone())])).expect_err(&format!("{key} = {value}"));
        assert_eq!(error.key, *key, "{key} = {value}: {error}");
        let text = PackageError::from(error.clone()).to_string();
        assert!(text.starts_with(&format!("mail_setting_invalid: pkg.mailproto.{key}: ")), "{text}");
        if let Some(value) = value.as_str() {
            assert!(!error.why.contains(value), "the text holds no value: {error}");
        }
    }
    let error = MailSettings::from_map(&map_with(&[("dnsbl.zones", json!("a.test,,b.test"))])).expect_err("an empty item");
    assert!(error.why.contains("empty item"), "{error}");
    let error = MailSettings::from_map(&map_with(&[("outbound", json!("relay"))])).expect_err("relay with no host");
    assert_eq!(error, SettingError { key: "relay.host".to_string(), why: "is required when outbound is relay".to_string() });
    // The security `none` is only for a loopback relay host (as `mail.smtp.security` of the core).
    let error = MailSettings::from_map(&map_with(&[("relay.host", json!("smtp.example.test")), ("relay.security", json!("none"))]))
        .expect_err("none with a public host");
    assert_eq!(error.key, "relay.security", "{error}");
    // A spool budget below the message limit would refuse each message of the limit for ever (A-I1 of the final review).
    let error = MailSettings::from_map(&map_with(&[("maxMessageBytes", json!(100)), ("spoolBudget", json!(99))]))
        .expect_err("a budget below the limit");
    assert_eq!(error, SettingError { key: "spoolBudget".to_string(), why: "is less than maxMessageBytes".to_string() });
    let got =
        MailSettings::from_map(&map_with(&[("maxMessageBytes", json!(100)), ("spoolBudget", json!(100)), ("spoolFreeMargin", json!(0))]))
            .expect("twin: a budget of the limit");
    assert_eq!((got.spool_budget, got.spool_free_margin), (100, 0));
    for loopback in ["127.0.0.1", "localhost", "::1"] {
        let got = MailSettings::from_map(&map_with(&[("relay.host", json!(loopback)), ("relay.security", json!("none"))]))
            .unwrap_or_else(|error| panic!("{loopback}: {error}"));
        assert_eq!(got.relay_security, RelaySecurity::None);
    }

    // The twins.
    let got = MailSettings::from_map(&map_with(&[
        ("outbound", json!("relay")),
        ("relay.host", json!("smtp.example.test")),
        ("relay.security", json!("tls")),
        ("dnsbl.action", json!("score")),
        ("junkScore", json!("6.5")),
        ("containment.share", json!("1")),
        ("dnsbl.zones", json!("zen.test, b.test")),
        ("outboundBind4", json!("192.0.2.1")),
        ("dns.servers", json!("")),
        ("outboundIps", json!("")),
        ("relay.spfInclude", json!("_spf.example.test")),
        ("arcTrustedSealers", json!("_arc.example.test, sealer.test")),
    ]))
    .expect("the twins pass");
    assert_eq!(got.relay_spf_include.as_deref(), Some("_spf.example.test"));
    assert_eq!(got.arc_trusted_sealers, ["_arc.example.test", "sealer.test"]);
    assert_eq!(got.relay_host.as_deref(), Some("smtp.example.test"));
    assert_eq!(got.outbound, Outbound::Relay);
    assert_eq!(got.relay_port, 465, "tls with no port is 465");
    assert_eq!(got.dnsbl_action, DnsblAction::Score);
    assert!((got.junk_score - 6.5).abs() < f64::EPSILON);
    assert_eq!(got.dnsbl_zones, ["zen.test", "b.test"]);
    // An empty text of a list whose default is "no value" is that default: the system resolvers, the A and AAAA of hostname.
    assert_eq!(got.dns_servers, None, "an empty dns.servers is the system resolvers");
    assert_eq!(got.outbound_ips, None, "an empty outboundIps is the addresses of hostname");
    let got = MailSettings::from_map(&map_with(&[("dns.servers", json!("192.0.2.53, [2001:db8::1]:53"))])).expect("two servers");
    assert_eq!(got.dns_servers, Some(vec!["192.0.2.53".to_string(), "[2001:db8::1]:53".to_string()]));
}

/// D3b (Task 5 review, folded into Task 6): `dnsbl.zones` has at most `MAX_DNSBL_ZONES` zones: 17 zones are refused, 16
/// pass.
#[test]
fn dnsbl_zones_have_a_limit() {
    let zones = |count: usize| (0..count).map(|n| format!("z{n}.test")).collect::<Vec<_>>().join(",");
    assert_eq!(MAX_DNSBL_ZONES, 16);
    let error = MailSettings::from_map(&map_with(&[("dnsbl.zones", json!(zones(17)))])).expect_err("17 zones");
    assert_eq!(error, SettingError { key: "dnsbl.zones".to_string(), why: "has more than 16 zones".to_string() });
    let got = MailSettings::from_map(&map_with(&[("dnsbl.zones", json!(zones(16)))])).expect("twin: 16 zones");
    assert_eq!(got.dnsbl_zones.len(), 16);
}

/// D3c (Task 5 review, folded into Task 6): a repeated zone of `dnsbl.zones` is removed (case does not count; the first
/// form stays), so it is looked up once. The limit counts the zones after the removal: 16 zones and two repeats pass,
/// and the list is the 16 zones in their order. A trailing dot is refused (the rule of `dns_name`), so it cannot make a
/// repeat.
#[test]
fn repeated_dnsbl_zones_are_removed() {
    let got = MailSettings::from_map(&map_with(&[("dnsbl.zones", json!("a.test, b.test, A.test, a.test"))])).expect("parses");
    assert_eq!(got.dnsbl_zones, ["a.test", "b.test"]);
    assert!(MailSettings::from_map(&map_with(&[("dnsbl.zones", json!("a.test, a.test."))])).is_err(), "a trailing dot");
    let mut zones: Vec<String> = (0..16).map(|n| format!("z{n}.test")).collect();
    zones.push("Z0.test".to_string());
    zones.push("z15.TEST".to_string());
    let got = MailSettings::from_map(&map_with(&[("dnsbl.zones", json!(zones.join(",")))])).expect("16 zones and two repeats");
    let want: Vec<String> = (0..16).map(|n| format!("z{n}.test")).collect();
    assert_eq!(got.dnsbl_zones, want);
}

/// R1: the result checks of the four registries (spec 23). Each refused shape has a twin that passes.
#[test]
fn registry_results_have_the_spec_shapes() {
    for good in [
        json!(null),
        json!({}),
        json!({ "verdict": "reject", "score": 3.5, "reason": "my_rule_1", "smtpCode": "5.7.1" }),
        json!({ "verdict": "tempfail", "smtpCode": "4.7.1" }),
        json!({ "verdict": "junk", "score": 3.5, "reason": "my_rule_1" }),
        json!({ "reason": "a".repeat(64) }),
    ] {
        assert!(check_filter_result(&good).is_ok(), "{good}");
    }
    let bad_filters = [
        (json!({ "verdict": "virus" }), "$.verdict"),
        (json!({ "reason": "Has Space" }), "$.reason"),
        (json!({ "reason": "a".repeat(65) }), "$.reason"),
        // Plan mail-3, ruling 21: a reason has 1 to 64 characters, and a step's code is not a filter's reason (M-2).
        (json!({ "verdict": "reject", "reason": "" }), "$.reason"),
        (json!({ "reason": "rspamd_reject" }), "$.reason"),
        (json!({ "smtpCode": "2.0.0" }), "$.smtpCode"),
        // Ruling 21: an `smtpCode` needs the verdict `reject` (class 5) or `tempfail` (class 4).
        (json!({ "verdict": "junk", "smtpCode": "5.7.1" }), "$.smtpCode"),
        (json!({ "verdict": "reject", "smtpCode": "4.7.1" }), "$.smtpCode"),
        (json!({ "smtpCode": "5.7.1" }), "$.smtpCode"),
        (json!({ "score": "1" }), "$.score"),
        (json!({ "other": 1 }), "$.other"),
        (json!("accept"), "$"),
    ];
    for (value, path) in bad_filters {
        assert_eq!(check_filter_result(&value).map_err(|fault| fault.path), Err(path.to_string()), "{value}");
    }

    assert!(check_delivered_result(&json!({ "any": ["value"] })).is_ok());

    for good in [json!(null), json!({}), json!({ "refuse": { "reason": "over the limit" } })] {
        assert!(check_before_send_result(&good).is_ok(), "{good}");
    }
    for (value, path) in [
        (json!({ "refuse": {} }), "$.refuse.reason"),
        (json!({ "refuse": { "reason": "" } }), "$.refuse.reason"),
        (json!({ "refuse": true }), "$.refuse"),
        (json!({ "allow": true }), "$.allow"),
    ] {
        assert_eq!(check_before_send_result(&value).map_err(|fault| fault.path), Err(path.to_string()), "{value}");
    }

    for good in [json!(null), json!({ "text": "words" })] {
        assert!(check_extract_result(&good).is_ok(), "{good}");
    }
    for (value, path) in [(json!({}), "$.text"), (json!({ "text": 1 }), "$.text"), (json!([]), "$")] {
        assert_eq!(check_extract_result(&value).map_err(|fault| fault.path), Err(path.to_string()), "{value}");
    }
}

/// M1: each text value parses back to its value, and a text of another case or of another type is not a value.
#[test]
fn text_values_round_trip() {
    assert!(!Direction::ALL.is_empty() && !Verdict::ALL.is_empty() && !SpecialFolder::ALL.is_empty() && !MemberRole::ALL.is_empty());
    for value in Direction::ALL {
        assert_eq!(Direction::parse(value.as_str()), Some(*value));
    }
    for value in Verdict::ALL {
        assert_eq!(Verdict::parse(value.as_str()), Some(*value));
    }
    for value in SpecialFolder::ALL {
        assert_eq!(SpecialFolder::parse(value.as_str()), Some(*value));
    }
    for value in MemberRole::ALL {
        assert_eq!(MemberRole::parse(value.as_str()), Some(*value));
    }
    assert_eq!(set(Direction::ALL.iter().map(|value| value.as_str())), set(["in", "out", "draft"]));
    assert_eq!(set(MemberRole::ALL.iter().map(|value| value.as_str())), set(["owner", "member", "reader"]));
    assert_eq!(set(SpecialFolder::ALL.iter().map(|value| value.as_str())), set(["inbox", "sent", "drafts", "archive", "junk", "trash"]));
    assert_eq!(Verdict::parse("Junk"), None);
    assert_eq!(MemberRole::parse("admin"), None);
}

struct NoSecrets;

impl PackageSecrets for NoSecrets {
    fn get(&self, _package: &PackageName, _key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        Ok(None)
    }
}

/// A context of `mailproto` on a real database.
fn context() -> (Arc<PackageContext>, tempfile::TempDir) {
    let dir = ferrobase_testlog::private_tempdir();
    let database = Database::open(&dir.path().join("data"), Schema::default(), Options::default()).expect("open");
    let package = PackageName::parse("mailproto").expect("name");
    let access = Arc::new(PackageAccess::new(BTreeMap::from([(package.clone(), Peers::default())])));
    let scope = PackageScope {
        package: package.clone(),
        private_tables: DECL.private_tables.iter().map(|table| (*table).to_string()).collect(),
        access,
    };
    let settings = map_with(&[]);
    let cx = PackageContext::new(
        package,
        PackageDb::new(Arc::new(database), scope),
        Arc::new(|| None),
        settings,
        Arc::new(NoSecrets),
        BTreeMap::new(),
    );
    (Arc::new(cx), dir)
}

/// I0 (security T2): the instance of a start belongs to one context. A start with the context of `router` gets the
/// instance of `router`; a start with another context (another org of a shard, a reload) gets a new instance and an
/// `error` line, never the instance of the other context.
#[test]
fn an_instance_belongs_to_one_context() {
    let (first, _first_dir) = context();
    let (second, _second_dir) = context();
    let mail = Mail::default();
    let (log, (made, same, made_again, other)) = ferrobase_testlog::capture(|| {
        let _router = mail.router(&first);
        let made = mail.made_instance().expect("the router made an instance");
        let same = mail.state_for(&first).expect("an instance");
        let _router = mail.router(&first);
        let made_again = mail.made_instance().expect("the router made an instance");
        let other = mail.state_for(&second).expect("an instance");
        (made, same, made_again, other)
    });
    assert!(Arc::ptr_eq(&made, &same), "the start gets the instance that its router made");
    assert!(Arc::ptr_eq(same.context(), &first));
    assert!(!Arc::ptr_eq(&made_again, &other), "another context never gets the router's instance");
    assert!(Arc::ptr_eq(other.context(), &second), "another context gets a new instance");
    let kept = mail.made_instance().expect("the instance of the last context is kept");
    assert!(Arc::ptr_eq(&kept, &other), "a later start of the second context gets its own instance");
    let mismatches = log
        .events
        .iter()
        .filter(|event| event.field("event") == Some("mail_state_mismatch") && event.level == tracing::Level::ERROR)
        .count();
    assert_eq!(mismatches, 1, "one line for the start with another context");
}

/// T1: the TLS name of the package is the host name when it has a value; none with no value.
#[test]
fn the_tls_name_is_the_hostname() {
    let mail = Mail::default();
    assert_eq!(mail.tls_names(&map_with(&[("hostname", json!("MX.Example.test"))])), ["mx.example.test"]);
    assert!(mail.tls_names(&BTreeMap::from([("hostname".to_string(), None)])).is_empty());
    // A host name that is not a DNS name gives no TLS name (the start refuses it).
    for bad in ["mx example.test", "_mx.example.test", ""] {
        assert!(mail.tls_names(&map_with(&[("hostname", json!(bad))])).is_empty(), "{bad:?}");
    }
}
