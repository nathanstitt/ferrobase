//! The message of part 1e-7 (ruling 10): its payloads, its limits and the rule that no value leaves in a text.
//!
//! Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input.
use std::collections::BTreeMap;

use ferrobase_push::message::{ApnsHeaders, MessageError, MessageParts, PushMessage};

fn data(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
}

fn alert_parts() -> MessageParts {
    MessageParts {
        title: Some("Hi".into()),
        body: Some("There".into()),
        data: data(&[("room", "r1")]),
        badge: Some(3),
        sound: Some("ping.caf".into()),
        collapse_key: Some("c1".into()),
        tag: None,
        ttl_seconds: Some(60),
    }
}

fn data_only(key: &str, value: &str) -> MessageParts {
    MessageParts { data: data(&[(key, value)]), ..MessageParts::default() }
}

#[test]
fn m1_an_alert_has_its_apns_body_and_headers() {
    let message = PushMessage::new(alert_parts()).expect("an alert passes");
    assert!(!message.is_background());
    assert_eq!(
        std::str::from_utf8(message.apns_body()).expect("JSON is UTF-8"),
        r#"{"aps":{"alert":{"title":"Hi","body":"There"},"badge":3,"sound":"ping.caf"},"room":"r1"}"#
    );
    assert_eq!(
        message.apns_headers(1_700_000_000_500),
        ApnsHeaders { push_type: "alert", priority: "10", expiration: Some("1700000060".into()), collapse_id: Some("c1".into()) }
    );
    let zero = PushMessage::new(MessageParts { ttl_seconds: Some(0), ..alert_parts() }).expect("ttl 0 passes");
    assert_eq!(zero.apns_headers(1_700_000_000_500).expiration, Some("0".into()));
    let none = PushMessage::new(MessageParts { ttl_seconds: None, ..alert_parts() }).expect("no ttl passes");
    assert_eq!(none.apns_headers(1_700_000_000_500).expiration, None);
}

#[test]
fn m2_a_data_only_message_is_a_background_push() {
    let message = PushMessage::new(data_only("k", "v")).expect("data only passes");
    assert!(message.is_background());
    assert_eq!(std::str::from_utf8(message.apns_body()).expect("JSON is UTF-8"), r#"{"aps":{"content-available":1},"k":"v"}"#);
    let headers = message.apns_headers(0);
    assert_eq!((headers.push_type, headers.priority), ("background", "5"));
    assert_eq!(headers.expiration, None);
    assert_eq!(headers.collapse_id, None);
    assert_eq!(message.fcm_body("tok").to_string(), r#"{"message":{"token":"tok","data":{"k":"v"},"android":{"priority":"NORMAL"}}}"#);
}

#[test]
fn m3_the_fcm_message_of_an_alert() {
    let message = PushMessage::new(alert_parts()).expect("an alert passes");
    assert_eq!(
        message.fcm_body("tok").to_string(),
        r#"{"message":{"token":"tok","notification":{"title":"Hi","body":"There"},"data":{"room":"r1"},"android":{"priority":"HIGH","ttl":"60s","collapse_key":"c1","notification":{"sound":"ping.caf","notification_count":3}}}}"#
    );
    assert_eq!(
        message.fcm_message_without_token().to_string(),
        r#"{"notification":{"title":"Hi","body":"There"},"data":{"room":"r1"},"android":{"priority":"HIGH","ttl":"60s","collapse_key":"c1","notification":{"sound":"ping.caf","notification_count":3}}}"#
    );
}

/// The length of the FCM message of a data-only message with `value`.
fn fcm_len(value: &str) -> usize {
    PushMessage::new(data_only("k", value)).expect("a small message passes").fcm_body("").to_string().len()
}

#[test]
fn m4_the_size_limits_count_the_escaped_bytes() {
    // A body of quotes, new lines and back slashes: each is two bytes in JSON.
    for text in ['"', '\n', '\\'] {
        let body = text.to_string().repeat(2048);
        let error = PushMessage::new(MessageParts { body: Some(body), ..MessageParts::default() }).expect_err("too large");
        let MessageError::ApnsTooLarge(size) = error else { panic!("the APNs payload is checked first, got {error:?}") };
        assert!(size > 4096);
        let shown = error.to_string();
        assert!(shown.contains(&size.to_string()));
        assert!(!shown.contains(text), "the text names no value of the body: {shown}");
    }

    // The FCM message is the larger one for the same data, so the FCM limit is the one that binds first.
    let probe = data_only("k", &"a".repeat(1000));
    let probe = PushMessage::new(probe).expect("a small message passes");
    assert!(probe.fcm_body("").to_string().len() > probe.apns_body().len());

    // FCM at exactly 4 096 bytes passes (with a 2 byte `é` in the value); one byte more is refused.
    let overhead = fcm_len(&"a".repeat(1000)) - 1000;
    let fill = 4096 - overhead - "é".len();
    let at_limit = format!("é{}", "a".repeat(fill));
    let message = PushMessage::new(data_only("k", &at_limit)).expect("4096 bytes of FCM pass");
    assert_eq!(message.fcm_body("").to_string().len(), 4096);
    assert!(message.apns_body().len() < 4096);
    let over = format!("é{}", "a".repeat(fill + 1));
    let error = PushMessage::new(data_only("k", &over)).expect_err("4097 bytes of FCM are refused");
    assert_eq!(error, MessageError::FcmTooLarge(4097));
    assert!(error.to_string().contains("FCM") && error.to_string().contains("4097"));
    assert!(!error.to_string().contains('é'));

    // APNs at 4 097 bytes is refused and named; at 4 096 bytes the APNs check passes (the FCM message is then larger).
    let apns_overhead = {
        let small = PushMessage::new(data_only("k", &"a".repeat(1000))).expect("a small message passes");
        small.apns_body().len() - 1000
    };
    let apns_fill = 4096 - apns_overhead - "é".len();
    let apns_over = format!("é{}", "a".repeat(apns_fill + 1));
    assert_eq!(PushMessage::new(data_only("k", &apns_over)).expect_err("4097 bytes of APNs"), MessageError::ApnsTooLarge(4097));
    let apns_at = format!("é{}", "a".repeat(apns_fill));
    let error = PushMessage::new(data_only("k", &apns_at)).expect_err("the FCM message of the same data is larger");
    assert!(matches!(error, MessageError::FcmTooLarge(size) if size > 4096), "{error:?}");
}

fn title(text: &str) -> MessageParts {
    MessageParts { title: Some(text.into()), ..MessageParts::default() }
}

fn with_body(parts: MessageParts) -> MessageParts {
    MessageParts { body: Some("x".into()), ..parts }
}

#[test]
fn m5_each_field_rule() {
    let pairs = |count: usize| MessageParts {
        data: (0..count).map(|index| (format!("k{index:02}"), "v".to_string())).collect(),
        ..MessageParts::default()
    };
    let refused: Vec<(MessageParts, MessageError)> = vec![
        (MessageParts::default(), MessageError::Empty),
        (MessageParts { sound: Some("ok.caf".into()), ..MessageParts::default() }, MessageError::Empty),
        (title(&"t".repeat(257)), MessageError::Title),
        (title("a\nb"), MessageError::Title),
        (MessageParts { body: Some("b".repeat(2049)), ..MessageParts::default() }, MessageError::Body),
        (pairs(65), MessageError::TooManyPairs),
        (data_only("aps", "v"), MessageError::DataKey),
        (data_only("from", "v"), MessageError::DataKey),
        (data_only("notification", "v"), MessageError::DataKey),
        (data_only("message_type", "v"), MessageError::DataKey),
        (data_only("collapse_key", "v"), MessageError::DataKey),
        (data_only("Google.x", "v"), MessageError::DataKey),
        (data_only("gcm_x", "v"), MessageError::DataKey),
        (data_only("1a", "v"), MessageError::DataKey),
        (data_only("", "v"), MessageError::DataKey),
        (data_only("a b", "v"), MessageError::DataKey),
        (data_only(&"k".repeat(65), "v"), MessageError::DataKey),
        (MessageParts { badge: Some(100_000), ..MessageParts::default() }, MessageError::Badge),
        (with_body(MessageParts { sound: Some("a/b".into()), ..MessageParts::default() }), MessageError::Sound),
        (with_body(MessageParts { sound: Some(String::new()), ..MessageParts::default() }), MessageError::Sound),
        (with_body(MessageParts { collapse_key: Some(String::new()), ..MessageParts::default() }), MessageError::CollapseKey),
        (with_body(MessageParts { collapse_key: Some("é".into()), ..MessageParts::default() }), MessageError::CollapseKey),
        (with_body(MessageParts { ttl_seconds: Some(2_419_201), ..MessageParts::default() }), MessageError::Ttl),
    ];
    assert!(!refused.is_empty());
    for (parts, expected) in refused {
        assert_eq!(PushMessage::new(parts).expect_err("the rule refuses it"), expected);
    }

    // The twins: each limit value itself passes.
    let passes: Vec<MessageParts> = vec![
        title(&"t".repeat(256)),
        MessageParts { body: Some("b".repeat(2048)), ..MessageParts::default() },
        pairs(64),
        data_only(&"k".repeat(64), "v"),
        data_only("_ok.name-1", "v"),
        data_only("googl", "v"),
        MessageParts { badge: Some(99_999), ..MessageParts::default() },
        MessageParts { badge: Some(0), ..MessageParts::default() },
        with_body(MessageParts { ttl_seconds: Some(2_419_200), ..MessageParts::default() }),
        with_body(MessageParts { sound: Some("s".repeat(64)), ..MessageParts::default() }),
        with_body(MessageParts { collapse_key: Some("c".repeat(64)), ..MessageParts::default() }),
        with_body(MessageParts { collapse_key: Some(" ~".into()), ..MessageParts::default() }),
    ];
    for parts in passes {
        PushMessage::new(parts).expect("the limit value passes");
    }
}

/// Characters that can reorder or hide text on a screen: the embedding, override and isolate controls of the Unicode
/// bidirectional algorithm, and the line and paragraph separators.
const SPOOFING: [char; 11] =
    ['\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', '\u{2028}', '\u{2029}'];

#[test]
fn m7_title_and_body_refuse_display_spoofing_characters() {
    for character in SPOOFING {
        let text = format!("a{character}b");
        assert_eq!(PushMessage::new(title(&text)).expect_err("a title"), MessageError::Title, "U+{:04X}", u32::from(character));
        let body = MessageParts { body: Some(text), ..MessageParts::default() };
        assert_eq!(PushMessage::new(body).expect_err("a body"), MessageError::Body, "U+{:04X}", u32::from(character));
    }
    // The twins: text in other scripts, an emoji, a mark next to the refused range and a new line in a body pass.
    for text in ["caf\u{e9}", "\u{645}\u{631}\u{62d}\u{628}\u{627}", "\u{1f600}", "a\u{202F}b", "a\u{2065}b", "a\u{200E}b"] {
        PushMessage::new(title(text)).expect("a title with this text passes");
        PushMessage::new(MessageParts { body: Some(text.into()), ..MessageParts::default() }).expect("a body with this text passes");
    }
    PushMessage::new(MessageParts { body: Some("line 1\nline 2".into()), ..MessageParts::default() }).expect("a body can have a new line");
}

#[test]
fn m8_the_debug_of_the_parts_shows_counts_and_presence_only() {
    let parts = MessageParts {
        title: Some("mk-m8-title".into()),
        body: Some("mk-m8-body".into()),
        data: data(&[("k1", "mk-m8-a"), ("k2", "mk-m8-b")]),
        badge: Some(7),
        ..MessageParts::default()
    };
    let shown = format!("{parts:?}");
    for expected in [
        "title: true",
        "body: true",
        "data_pairs: 2",
        "badge: true",
        "sound: false",
        "collapse_key: false",
        "tag: false",
        "ttl_seconds: false",
    ] {
        assert!(shown.contains(expected), "{expected} in {shown}");
    }
    assert!(!shown.contains("mk-m8") && !shown.contains("k1") && !shown.contains('7'), "{shown}");
}

#[test]
fn m9_a_serialization_fault_is_not_an_empty_message() {
    assert_ne!(MessageError::Json, MessageError::Empty);
    assert!(MessageError::Json.to_string().contains("JSON"));
}

#[test]
fn m6_no_value_in_a_debug_or_an_error() {
    let parts = MessageParts {
        title: Some("mk-m6-title".into()),
        body: Some("mk-m6-body".into()),
        data: data(&[("k", "mk-m6-data")]),
        sound: Some("mk-m6-sound".into()),
        collapse_key: Some("mk-m6-collapse".into()),
        tag: Some("mk-m6-tag".into()),
        ..MessageParts::default()
    };
    assert!(!format!("{parts:?}").contains("mk-m6"));
    assert!(!format!("{parts:#?}").contains("mk-m6"));
    let message = PushMessage::new(MessageParts { sound: Some("mk-m6.caf".into()), ..parts.clone() }).expect("it passes");
    assert!(!format!("{message:?}").contains("mk-m6"));
    assert!(!format!("{message:#?}").contains("mk-m6"));

    let pad = "x".repeat(300);
    let refused = vec![
        title(&format!("mk-m6-title\n{pad}")),
        title(&format!("mk-m6-title{pad}")),
        MessageParts { body: Some(format!("mk-m6-body{}", "b".repeat(2049))), ..MessageParts::default() },
        data_only("mk-m6 key", "mk-m6-data"),
        data_only("aps", "mk-m6-data"),
        MessageParts { data: data(&[("k", &format!("mk-m6-data{}", "d".repeat(5000)))]), ..MessageParts::default() },
        MessageParts { body: Some(format!("mk-m6\"{}", "\"".repeat(2040))), ..MessageParts::default() },
        MessageParts { sound: Some("mk-m6/x".into()), body: Some("mk-m6-body".into()), ..MessageParts::default() },
        MessageParts { collapse_key: Some("mk-m6\u{e9}".into()), body: Some("mk-m6-body".into()), ..MessageParts::default() },
        MessageParts { tag: Some("mk-m6\u{e9}".into()), body: Some("mk-m6-body".into()), ..MessageParts::default() },
        MessageParts { tag: Some("mk-m6-tag".into()), data: data(&[("k", "mk-m6-data")]), ..MessageParts::default() },
    ];
    for parts in refused {
        let error = PushMessage::new(parts).expect_err("each is refused");
        assert!(!error.to_string().contains("mk-m6"), "{error}");
        assert!(!format!("{error:?}").contains("mk-m6"), "{error:?}");
    }
}

#[test]
fn a_tag_goes_to_the_fcm_notification_and_the_apns_collapse_id() {
    let parts = MessageParts { title: Some("Hi".into()), tag: Some("chat-1".into()), ..MessageParts::default() };
    let message = PushMessage::new(parts).expect("a tag with a title passes");
    assert_eq!(message.fcm_body("tok")["message"]["android"]["notification"]["tag"], "chat-1");
    assert_eq!(message.apns_headers(0).collapse_id, Some("chat-1".into()));
    let alert = PushMessage::new(MessageParts { tag: Some("chat-1".into()), ..alert_parts() }).expect("an alert with a tag passes");
    assert_eq!(
        alert.fcm_message_without_token().to_string(),
        r#"{"notification":{"title":"Hi","body":"There"},"data":{"room":"r1"},"android":{"priority":"HIGH","ttl":"60s","collapse_key":"c1","notification":{"sound":"ping.caf","notification_count":3,"tag":"chat-1"}}}"#
    );
}

#[test]
fn the_tag_wins_the_apns_header_over_the_collapse_key() {
    let message = PushMessage::new(MessageParts { tag: Some("chat-1".into()), ..alert_parts() }).expect("both pass");
    assert_eq!(message.apns_headers(0).collapse_id, Some("chat-1".into()));
    let android = &message.fcm_body("tok")["message"]["android"];
    assert_eq!((&android["collapse_key"], &android["notification"]["tag"]), (&"c1".into(), &"chat-1".into()));
}

#[test]
fn a_bad_tag_is_refused() {
    for tag in [String::new(), "t".repeat(65), "a\u{7}b".into(), "a\nb".into(), "\u{7f}".into(), "é".into()] {
        let parts = with_body(MessageParts { tag: Some(tag), ..MessageParts::default() });
        assert_eq!(PushMessage::new(parts).expect_err("the tag rule refuses it"), MessageError::Tag);
    }
    for tag in ["t".repeat(64), " ~".into(), "a".into()] {
        PushMessage::new(with_body(MessageParts { tag: Some(tag), ..MessageParts::default() })).expect("the limit value passes");
    }
}

#[test]
fn a_tag_with_no_title_and_no_body_is_refused() {
    let refused = [
        MessageParts { tag: Some("chat-1".into()), ..data_only("k", "v") },
        MessageParts { tag: Some("chat-1".into()), badge: Some(1), sound: Some("ping.caf".into()), ..MessageParts::default() },
    ];
    for parts in refused {
        let error = PushMessage::new(parts).expect_err("a tag with no title and no body is refused");
        assert_eq!(error, MessageError::TagNeedsAlert);
        assert_eq!(error.to_string(), "tag needs a title or a body");
    }
    PushMessage::new(MessageParts { body: Some("b".into()), tag: Some("chat-1".into()), ..MessageParts::default() })
        .expect("a body is enough");
}
