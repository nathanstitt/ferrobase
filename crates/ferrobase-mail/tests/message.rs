//! The message builder: header injection, one address, sizes, the envelope.

use std::collections::BTreeSet;

use bytes::Bytes;
use ferrobase_mail::message::{
    AppHeader, Attachment, AutoSubmitted, BUILT_HEADERS, MAX_ADDRESS_BYTES, MailOrigin, MessageError, OutgoingMail, Recipient, Sender,
    app_header_name_is_valid, build, parse_address, parse_mailbox,
};

const ID: [u8; 16] = [0xab; 16];
const MIB: usize = 1024 * 1024;

fn sender() -> Sender {
    Sender::new("Acme <noreply@a.example>", None).expect("sender")
}

fn long_address(last_label: usize) -> String {
    format!("{}@{}.{}.{}", "a".repeat(64), "b".repeat(63), "b".repeat(63), "c".repeat(last_label))
}

fn mail(subject: &str, text: &str, html: Option<&str>) -> OutgoingMail {
    OutgoingMail::single(parse_address("ann@b.example").expect("to"), None, subject.to_owned(), text.to_owned(), html.map(str::to_owned))
}

fn recipient(address: &str, name: Option<&str>) -> Recipient {
    Recipient { address: parse_address(address).expect("address"), name: name.map(str::to_owned) }
}

fn attachment(filename: &str, content_type: &str, bytes: &'static [u8]) -> Attachment {
    Attachment { filename: filename.to_owned(), content_type: content_type.to_owned(), bytes: Bytes::from_static(bytes) }
}

/// The lines of `text` that start with `name:` (any case).
fn header_lines<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    let prefix = format!("{}:", name.to_ascii_lowercase());
    text.lines().filter(|line| line.to_ascii_lowercase().starts_with(&prefix)).collect()
}

fn formatted(sender: &Sender, mail: &OutgoingMail) -> String {
    let message = build(sender, mail, ID).expect("builds");
    String::from_utf8(message.formatted()).expect("utf-8")
}

#[test]
fn m1_a_text_mail() {
    let text = formatted(&sender(), &mail("Hi", "Hello", None));
    assert!(text.contains("From: Acme <noreply@a.example>"), "{text}");
    assert!(text.contains("To: ann@b.example"), "{text}");
    assert!(text.contains("Subject: Hi"), "{text}");
    assert!(text.contains("Message-ID: <abababababababababababababababab@a.example>"), "{text}");
    assert!(text.contains("Hello"), "{text}");
    assert!(!text.contains("multipart"), "{text}");
}

#[test]
fn m2_a_mail_with_html() {
    let text = formatted(&sender(), &mail("Hi", "plain-body", Some("<p>html-body</p>")));
    for needle in ["multipart/alternative", "text/plain", "text/html", "plain-body", "<p>html-body</p>"] {
        assert!(text.contains(needle), "{needle} missing in {text}");
    }
}

#[test]
fn m3_header_injection_is_refused() {
    assert_eq!(parse_mailbox("Acme\r\nBcc: x@y.example <noreply@a.example>").unwrap_err(), MessageError::Name);
    for line_break in ["\n", "\r", "\u{2028}", "\u{2029}", "\u{85}"] {
        assert_eq!(parse_mailbox(&format!("Ac{line_break}me <noreply@a.example>")).unwrap_err(), MessageError::Name);
    }
    let sender = sender();
    for subject in ["a\r\nBcc: x@y.example", "a\nb", "a\rb", "a\0b", "a\x7fb", "a\u{2028}b", "a\u{2029}b", "a\u{85}b"] {
        let err = build(&sender, &mail(subject, "b", None), ID).unwrap_err();
        assert_eq!(err, MessageError::Subject, "{subject:?}");
    }
    assert_eq!(parse_address("ann@b.example\r\nBcc: x@y.example").unwrap_err(), MessageError::Address);
    // The twin: clean values build, with one To line and no Bcc line.
    let text = formatted(&sender, &mail("a Bcc: x@y.example", "b", None));
    let to_lines = text.lines().filter(|line| line.starts_with("To:")).count();
    assert_eq!(to_lines, 1, "{text}");
    assert!(!text.lines().any(|line| line.starts_with("Bcc:")), "{text}");
}

#[test]
fn m4_one_address_only() {
    for text in ["a@b.example, c@d.example", "a@b.example junk", "Ann <a@b.example>", "<a@b.example>", "", "a@b.example;c@d.example"] {
        assert_eq!(parse_address(text).unwrap_err(), MessageError::Address, "{text:?}");
    }
    assert_eq!(parse_mailbox("a@b.example, c@d.example").unwrap_err(), MessageError::Address);
    // The twin: one bare address parses, also as a mailbox.
    assert_eq!(parse_address("a@b.example").expect("address").to_string(), "a@b.example");
    assert_eq!(parse_mailbox("a@b.example").expect("mailbox").to_string(), "a@b.example");
}

#[test]
fn m5_sizes() {
    let sender = sender();
    let big = "x".repeat(MIB + 1);
    assert_eq!(build(&sender, &mail("Hi", &big, None), ID).unwrap_err(), MessageError::TooLarge);
    assert_eq!(build(&sender, &mail("Hi", "b", Some(&big)), ID).unwrap_err(), MessageError::TooLarge);
    let subject = "s".repeat(513);
    assert_eq!(build(&sender, &mail(&subject, "b", None), ID).unwrap_err(), MessageError::Subject);
    assert_eq!(build(&sender, &mail("", "b", None), ID).unwrap_err(), MessageError::Subject);
    // Each part is inside the limits of `lettre` (64-byte local part, 63-byte labels): only our own length check refuses it.
    let long = long_address(62);
    assert_eq!(long.len(), MAX_ADDRESS_BYTES + 1);
    assert_eq!(parse_address(&long).unwrap_err(), MessageError::Address);
    let edge_address = long_address(61);
    assert_eq!(edge_address.len(), MAX_ADDRESS_BYTES);
    assert!(parse_address(&edge_address).is_ok());
    // The twin: the limits themselves are accepted.
    let edge = "x".repeat(MIB);
    assert!(build(&sender, &mail(&"s".repeat(512), &edge, None), ID).is_ok());
}

#[test]
fn m6_the_envelope_and_reply_to() {
    let message = build(&sender(), &mail("Hi", "b", None), ID).expect("builds");
    let to: Vec<String> = message.envelope().to().iter().map(ToString::to_string).collect();
    assert_eq!(to, ["ann@b.example"]);
    assert!(!String::from_utf8(message.formatted()).expect("utf-8").contains("Reply-To"));

    let with_default = Sender::new("Acme <noreply@a.example>", Some("help@a.example")).expect("sender");
    let text = formatted(&with_default, &mail("Hi", "b", None));
    assert!(text.contains("Reply-To: help@a.example"), "{text}");

    let mut own = mail("Hi", "b", None);
    own.reply_to = Some(recipient("r@b.example", None));
    let text = formatted(&with_default, &own);
    assert!(text.contains("Reply-To: r@b.example"), "{text}");
    assert!(!text.contains("help@a.example"), "{text}");
}

#[test]
fn m7_errors_hold_no_value() {
    for error in [
        MessageError::Address,
        MessageError::Name,
        MessageError::Subject,
        MessageError::TooLarge,
        MessageError::Build,
        MessageError::Attachment,
        MessageError::Origin,
        MessageError::NoRecipient,
        MessageError::Header,
    ] {
        assert!(!error.to_string().contains('@'), "{error}");
    }
    let mut outgoing = mail("marker-subj-91", "marker-body-91", Some("marker-html-91"));
    outgoing.to = vec![recipient("marker91@b.example", None)];
    outgoing.reply_to = Some(recipient("marker92@b.example", None));
    let debug = format!("{outgoing:?}");
    for marker in ["marker-subj-91", "marker91", "marker92", "marker-body-91", "marker-html-91"] {
        assert!(!debug.contains(marker), "{debug}");
    }
    let sender_debug = format!("{:?}", sender());
    assert!(sender_debug.contains("a.example"), "{sender_debug}");
    assert!(!sender_debug.contains("noreply") && !sender_debug.contains("Acme"), "{sender_debug}");
}

#[test]
fn m8_an_address_is_ascii_without_hidden_characters() {
    for text in [
        "ännä@b.example",
        "ann@bücher.example",
        "a\u{200b}nn@b.example",
        "a\u{200d}nn@b.example",
        "a\u{feff}nn@b.example",
        "ann@b\u{202e}.example",
        "a\u{2066}nn@b.example",
    ] {
        assert_eq!(parse_address(text).unwrap_err(), MessageError::Address, "{text:?}");
    }
    // The twin: an IDN domain in punycode is accepted.
    assert!(parse_address("ann@xn--bcher-kva.example").is_ok());
}

#[test]
fn m9_build_checks_an_address_that_did_not_come_from_parse_address() {
    use std::str::FromStr;
    let unchecked = lettre::Address::from_str(&long_address(63)).expect("lettre accepts it");
    let mut to_long = mail("Hi", "b", None);
    to_long.to = vec![Recipient { address: unchecked.clone(), name: None }];
    assert_eq!(build(&sender(), &to_long, ID).unwrap_err(), MessageError::Address);
    let mut reply_long = mail("Hi", "b", None);
    reply_long.reply_to = Some(Recipient { address: unchecked, name: None });
    assert_eq!(build(&sender(), &reply_long, ID).unwrap_err(), MessageError::Address);
    let mut non_ascii = mail("Hi", "b", None);
    non_ascii.to = vec![Recipient { address: lettre::Address::from_str("ännä@b.example").expect("lettre accepts it"), name: None }];
    assert_eq!(build(&sender(), &non_ascii, ID).unwrap_err(), MessageError::Address);
    let mut cc_long = mail("Hi", "b", None);
    cc_long.cc = to_long.to.clone();
    assert_eq!(build(&sender(), &cc_long, ID).unwrap_err(), MessageError::Address);
    let mut bcc_long = mail("Hi", "b", None);
    bcc_long.bcc = to_long.to;
    assert_eq!(build(&sender(), &bcc_long, ID).unwrap_err(), MessageError::Address);
}

#[test]
fn m10_the_message_id_hex_keeps_order_and_padding() {
    let id: [u8; 16] = std::array::from_fn(|i| u8::try_from(i).expect("small"));
    let message = build(&sender(), &mail("Hi", "b", None), id).expect("builds");
    let text = String::from_utf8(message.formatted()).expect("utf-8");
    assert!(text.contains("Message-ID: <000102030405060708090a0b0c0d0e0f@a.example>"), "{text}");
}

#[test]
fn m11_a_name_and_a_subject_refuse_hidden_characters() {
    // The last seven are the bidi marks and the invisible format characters of ruling C13.
    let hidden = [
        '\u{202a}', '\u{202e}', '\u{2066}', '\u{2069}', '\u{200b}', '\u{200d}', '\u{feff}', '\u{61c}', '\u{200e}', '\u{200f}', '\u{2060}',
        '\u{2064}', '\u{206a}', '\u{206f}',
    ];
    for c in hidden {
        assert_eq!(parse_mailbox(&format!("Ac{c}me <noreply@a.example>")).unwrap_err(), MessageError::Name, "{c:?}");
        let err = build(&sender(), &mail(&format!("a{c}b"), "b", None), ID).unwrap_err();
        assert_eq!(err, MessageError::Subject, "{c:?}");
    }
    // The twin: a name and a subject with accents build, and so do the characters just outside the ranges of C13.
    assert!(parse_mailbox("Café <noreply@a.example>").is_ok());
    assert!(build(&sender(), &mail("Réunion", "b", None), ID).is_ok());
    for c in ['\u{61b}', '\u{61d}', '\u{2070}', '\u{2065}'] {
        assert!(parse_mailbox(&format!("Ac{c}me <noreply@a.example>")).is_ok(), "{c:?}");
        assert!(build(&sender(), &mail(&format!("a{c}b"), "b", None), ID).is_ok(), "{c:?}");
    }
}

#[test]
fn m12_bcc_is_only_in_the_envelope() {
    let mut outgoing = mail("Hi", "b", None);
    outgoing.cc = vec![recipient("cat@b.example", None)];
    outgoing.bcc = vec![recipient("bob@b.example", None)];
    let message = build(&sender(), &outgoing, ID).expect("builds");
    let text = String::from_utf8(message.formatted()).expect("utf-8");
    assert!(!text.to_ascii_lowercase().contains("bcc"), "{text}");
    assert!(!text.contains("bob@b.example"), "{text}");
    let to: BTreeSet<String> = message.envelope().to().iter().map(ToString::to_string).collect();
    let expected: BTreeSet<String> = ["ann@b.example", "cat@b.example", "bob@b.example"].map(str::to_owned).into();
    assert_eq!(to, expected);
    assert_eq!(message.envelope().from().map(ToString::to_string).as_deref(), Some("noreply@a.example"));
    // The twin: the cc is a header.
    assert_eq!(header_lines(&text, "Cc"), ["Cc: cat@b.example"], "{text}");
}

#[test]
fn m13_the_origin_headers() {
    let mut outgoing = mail("Hi", "b", None);
    outgoing.origin = Some(MailOrigin::Package("demo".to_owned()));
    let text = formatted(&sender(), &outgoing);
    assert_eq!(header_lines(&text, "X-Ferrobase-Origin"), ["X-Ferrobase-Origin: package/demo"], "{text}");
    assert_eq!(header_lines(&text, "Auto-Submitted"), ["Auto-Submitted: auto-generated"], "{text}");

    // The value of `Auto-Submitted` comes from `auto_submitted`.
    outgoing.origin = Some(MailOrigin::App);
    outgoing.auto_submitted = AutoSubmitted::AutoForwarded;
    let text = formatted(&sender(), &outgoing);
    assert_eq!(header_lines(&text, "X-Ferrobase-Origin"), ["X-Ferrobase-Origin: app"], "{text}");
    assert_eq!(header_lines(&text, "Auto-Submitted"), ["Auto-Submitted: auto-forwarded"], "{text}");
    outgoing.auto_submitted = AutoSubmitted::default();

    // Ruling C4: a mail with no origin (the mail of auth) has neither header.
    outgoing.origin = None;
    let text = formatted(&sender(), &outgoing);
    assert!(header_lines(&text, "X-Ferrobase-Origin").is_empty(), "{text}");
    assert!(header_lines(&text, "Auto-Submitted").is_empty(), "{text}");

    for bad in ["Demo", "a/b", "", "1demo", "demo-x", &"a".repeat(33)] {
        outgoing.origin = Some(MailOrigin::Package(bad.to_owned()));
        assert_eq!(build(&sender(), &outgoing, ID).unwrap_err(), MessageError::Origin, "{bad:?}");
    }
    // The twin: the longest package name and one with digits build.
    for good in ["a".repeat(32), "demo2".to_owned()] {
        outgoing.origin = Some(MailOrigin::Package(good.clone()));
        let text = formatted(&sender(), &outgoing);
        assert_eq!(header_lines(&text, "X-Ferrobase-Origin"), [format!("X-Ferrobase-Origin: package/{good}")], "{text}");
    }
}

#[test]
fn m14_names_are_encoded_and_cc_is_a_header() {
    let mut outgoing = mail("Hi", "b", None);
    outgoing.to = vec![recipient("ann@b.example", Some("Ann Lee"))];
    outgoing.cc = vec![recipient("cat@b.example", Some("Zoë Müller"))];
    outgoing.reply_to = Some(recipient("r@b.example", Some("Help Desk")));
    outgoing.from_name = Some("Support".to_owned());
    let text = formatted(&sender(), &outgoing);
    let to = header_lines(&text, "To");
    assert_eq!(to.len(), 1, "{text}");
    assert!(to[0].contains("Ann Lee") && to[0].contains("<ann@b.example>"), "{text}");
    let cc = header_lines(&text, "Cc");
    assert_eq!(cc.len(), 1, "{text}");
    assert!(cc[0].contains("=?utf-8?") && cc[0].contains("cat@b.example"), "{text}");
    assert!(!text.contains("Zoë"), "{text}");
    assert_eq!(header_lines(&text, "From"), ["From: Support <noreply@a.example>"], "{text}");
    let reply_to = header_lines(&text, "Reply-To");
    assert_eq!(reply_to.len(), 1, "{text}");
    assert!(reply_to[0].contains("Help Desk") && reply_to[0].contains("<r@b.example>"), "{text}");
    // The twin: with no fromName the name of the sender stays.
    let text = formatted(&sender(), &mail("Hi", "b", None));
    assert_eq!(header_lines(&text, "From"), ["From: Acme <noreply@a.example>"], "{text}");
}

#[test]
fn m15_attachments_are_mixed_with_an_rfc2231_filename() {
    let mut outgoing = mail("Hi", "plain-body", Some("<p>html-body</p>"));
    outgoing.attachments = vec![attachment("résumé.pdf", "application/pdf", &[0xff, 0xfe, 0xfd])];
    let text = formatted(&sender(), &outgoing);
    for needle in [
        "multipart/mixed",
        "multipart/alternative",
        "text/plain",
        "text/html",
        "plain-body",
        "<p>html-body</p>",
        "Content-Type: application/pdf",
        "Content-Disposition: attachment;",
        "filename*0*=utf-8''r%C3%A9sum%C3%A9.pdf",
        "//79",
    ] {
        assert!(text.contains(needle), "{needle} missing in {text}");
    }
    let mixed = text.find("multipart/mixed").expect("mixed");
    let alternative = text.find("multipart/alternative").expect("alternative");
    assert!(mixed < alternative, "{text}");

    let mut plain = mail("Hi", "plain-body", None);
    plain.attachments = vec![attachment("a.bin", "application/octet-stream", &[0xff, 0xfe, 0xfd])];
    let text = formatted(&sender(), &plain);
    for needle in ["multipart/mixed", "text/plain", "plain-body", "Content-Type: application/octet-stream", "//79"] {
        assert!(text.contains(needle), "{needle} missing in {text}");
    }
    assert!(!text.contains("multipart/alternative"), "{text}");
    // The twin: no attachment, no mixed body.
    assert!(!formatted(&sender(), &mail("Hi", "plain-body", None)).contains("multipart/mixed"));
}

#[test]
fn m16_hidden_text_in_every_header_is_refused() {
    let hidden = ["\r", "\n", "\u{2028}", "\u{200b}", "\u{202e}", "\u{7}", "\u{85}", "\u{200e}", "\u{2060}", "\u{61c}"];
    let base = || mail("Hi", "b", None);
    type Set = fn(&mut OutgoingMail, String);
    let name_fields: [(&str, Set); 5] = [
        ("to", |m, name| m.to = vec![recipient("ann@b.example", Some(&name))]),
        ("cc", |m, name| m.cc = vec![recipient("cat@b.example", Some(&name))]),
        ("bcc", |m, name| m.bcc = vec![recipient("bob@b.example", Some(&name))]),
        ("from_name", |m, name| m.from_name = Some(name)),
        ("reply_to", |m, name| m.reply_to = Some(recipient("r@b.example", Some(&name)))),
    ];
    let attachment_fields: [(&str, Set); 2] = [
        ("filename", |m, name| m.attachments = vec![Attachment { filename: name, ..attachment("a.txt", "text/plain", b"x") }]),
        ("content_type", |m, name| m.attachments = vec![Attachment { content_type: name, ..attachment("a.txt", "text/plain", b"x") }]),
    ];
    let build_with = |set: Set, value: String| {
        let mut outgoing = base();
        set(&mut outgoing, value);
        build(&sender(), &outgoing, ID)
    };
    for c in hidden {
        for (field, set) in name_fields {
            assert_eq!(build_with(set, format!("Ann{c}Lee")).unwrap_err(), MessageError::Name, "{field} {c:?}");
        }
        assert_eq!(build_with(attachment_fields[0].1, format!("a{c}b.txt")).unwrap_err(), MessageError::Attachment, "{c:?}");
        assert_eq!(build_with(attachment_fields[1].1, format!("text/pl{c}ain")).unwrap_err(), MessageError::Attachment, "{c:?}");
    }
    let long_name = "n".repeat(129);
    for (field, set) in name_fields {
        for bad in [long_name.as_str(), "", "A\"B", "A<B", "A>B"] {
            assert_eq!(build_with(set, bad.to_owned()).unwrap_err(), MessageError::Name, "{field} {bad:?}");
        }
    }
    let long_filename = format!("{}.txt", "f".repeat(252));
    assert_eq!(long_filename.len(), 256);
    for bad in ["a/b", "a\\b", "", "a\"b", long_filename.as_str()] {
        assert_eq!(build_with(attachment_fields[0].1, bad.to_owned()).unwrap_err(), MessageError::Attachment, "{bad:?}");
    }
    let long_type = format!("a/{}", "b".repeat(126));
    assert_eq!(long_type.len(), 128);
    for bad in ["text/plain; charset=x", "text", "/x", "x/", "text/plain/x", "text /plain", "tëxt/plain", long_type.as_str()] {
        assert_eq!(build_with(attachment_fields[1].1, bad.to_owned()).unwrap_err(), MessageError::Attachment, "{bad:?}");
    }
    // The twins: a name of 128 bytes, a filename of 255 bytes, a content type of 127 bytes and a vendor type build.
    let edge_name = "n".repeat(128);
    for (field, set) in name_fields {
        assert!(build_with(set, edge_name.clone()).is_ok(), "{field}");
        assert!(build_with(set, "Zoë Müller".to_owned()).is_ok(), "{field}");
    }
    let edge_filename = format!("{}.txt", "f".repeat(251));
    assert_eq!(edge_filename.len(), 255);
    assert!(build_with(attachment_fields[0].1, edge_filename).is_ok());
    assert!(build_with(attachment_fields[0].1, "résumé.pdf".to_owned()).is_ok());
    let edge_type = format!("a/{}", "b".repeat(125));
    assert_eq!(edge_type.len(), 127);
    assert!(build_with(attachment_fields[1].1, edge_type).is_ok());
    assert!(build_with(attachment_fields[1].1, "application/vnd.ms-excel".to_owned()).is_ok());
}

#[test]
fn m17_no_to_is_refused() {
    let mut outgoing = mail("Hi", "b", None);
    outgoing.to = Vec::new();
    outgoing.cc = vec![recipient("cat@b.example", None)];
    assert_eq!(build(&sender(), &outgoing, ID).unwrap_err(), MessageError::NoRecipient);
    // The twin: the same mail with one to builds.
    outgoing.to = vec![recipient("ann@b.example", None)];
    assert!(build(&sender(), &outgoing, ID).is_ok());
}

#[test]
fn m18_debug_prints_no_value() {
    let markers = ["marker-to-81", "marker-name-82", "marker-cc-83", "marker-bcc-84", "marker-from-85", "marker-file-86", "marker-type-87"];
    let to = recipient("marker-to-81@b.example", Some("marker-name-82"));
    let file = Attachment {
        filename: "marker-file-86.txt".to_owned(),
        content_type: "text/marker-type-87".to_owned(),
        bytes: Bytes::from_static(b"marker-bytes-88"),
    };
    let origin = MailOrigin::Package("markerpkg89".to_owned());
    let mut outgoing = mail("marker-subj-90", "b", None);
    outgoing.to = vec![to.clone()];
    outgoing.cc = vec![recipient("marker-cc-83@b.example", Some("marker-name-82"))];
    outgoing.bcc = vec![recipient("marker-bcc-84@b.example", Some("marker-name-82"))];
    outgoing.from_name = Some("marker-from-85".to_owned());
    outgoing.attachments = vec![file.clone()];
    outgoing.origin = Some(origin.clone());
    let header = AppHeader { name: "X-Marker-Hdr-91".to_owned(), value: "marker-value-92".to_owned() };
    outgoing.header = Some(header.clone());
    for debug in [format!("{to:?}"), format!("{file:?}"), format!("{origin:?}"), format!("{header:?}"), format!("{outgoing:?}")] {
        for marker in markers.iter().chain(&["marker-bytes-88", "markerpkg89", "marker-subj-90", "Marker-Hdr-91", "marker-value-92"]) {
            assert!(!debug.contains(marker), "{marker} in {debug}");
        }
    }
    // The twin: the counts are there.
    assert!(format!("{file:?}").contains("15"), "{file:?}");
    assert!(format!("{outgoing:?}").contains("attachments: 1"), "{outgoing:?}");
    assert!(format!("{outgoing:?}").contains("header: true"), "{outgoing:?}");
}

#[test]
fn m19_auto_submitted_takes_each_value() {
    let mut outgoing = mail("Hi", "b", None);
    outgoing.origin = Some(MailOrigin::Package("demo".to_owned()));
    let values = [
        (AutoSubmitted::AutoGenerated, "auto-generated"),
        (AutoSubmitted::AutoReplied, "auto-replied"),
        (AutoSubmitted::AutoForwarded, "auto-forwarded"),
        (AutoSubmitted::No, "no"),
    ];
    for (value, text) in values {
        assert_eq!(value.value(), text);
        outgoing.auto_submitted = value;
        let formatted = formatted(&sender(), &outgoing);
        assert_eq!(header_lines(&formatted, "Auto-Submitted"), [format!("Auto-Submitted: {text}")], "{formatted}");
    }
    assert_eq!(AutoSubmitted::default(), AutoSubmitted::AutoGenerated);
    // Ruling C4: with no origin there is no `Auto-Submitted`, whatever the value.
    outgoing.origin = None;
    outgoing.auto_submitted = AutoSubmitted::No;
    let formatted = formatted(&sender(), &outgoing);
    assert!(header_lines(&formatted, "Auto-Submitted").is_empty(), "{formatted}");
}

fn with_header(name: &str, value: &str) -> OutgoingMail {
    let mut outgoing = mail("Hi", "b", None);
    outgoing.origin = Some(MailOrigin::Package("demo".to_owned()));
    outgoing.header = Some(AppHeader { name: name.to_owned(), value: value.to_owned() });
    outgoing
}

#[test]
fn m20_the_app_header() {
    let text = formatted(&sender(), &with_header("X-App-Loop", "h.example"));
    assert_eq!(header_lines(&text, "X-App-Loop"), ["X-App-Loop: h.example"], "{text}");
    let text = formatted(&sender(), &with_header("X-App-Loop", "Zoë"));
    let lines = header_lines(&text, "X-App-Loop");
    assert_eq!(lines.len(), 1, "{text}");
    assert!(lines[0].contains("=?utf-8?"), "{text}");

    let long_name = format!("X-{}", "a".repeat(63));
    assert_eq!(long_name.len(), 65);
    for name in ["Loop", "X-", "X-a_b", "X-a b", "X-a:b", "X-Ferrobase-Origin", "x-ferrobase-anything", long_name.as_str(), "Y-Loop"] {
        assert_eq!(build(&sender(), &with_header(name, "v"), ID).unwrap_err(), MessageError::Header, "{name:?}");
    }
    let long_value = "v".repeat(257);
    for value in ["", "a\rb", "a\nb", "a\u{2028}b", "a\u{200b}b", "a\u{202e}b", long_value.as_str()] {
        assert_eq!(build(&sender(), &with_header("X-App-Loop", value), ID).unwrap_err(), MessageError::Header, "{value:?}");
    }
    // Ruling C26: an app header on a mail with no origin is refused.
    let mut no_origin = with_header("X-App-Loop", "h.example");
    no_origin.origin = None;
    assert_eq!(build(&sender(), &no_origin, ID).unwrap_err(), MessageError::Header);

    // The twins: a name of 64 bytes, a lower-case prefix and a value of 256 bytes build.
    let edge_name = format!("X-{}", "a".repeat(62));
    assert_eq!(edge_name.len(), 64);
    let text = formatted(&sender(), &with_header(&edge_name, "v"));
    assert_eq!(header_lines(&text, &edge_name).len(), 1, "{text}");
    let text = formatted(&sender(), &with_header("x-app-loop", "h.example"));
    assert_eq!(header_lines(&text, "x-app-loop").len(), 1, "{text}");
    assert!(build(&sender(), &with_header("X-App-Loop", &"v".repeat(256)), ID).is_ok());
}

#[test]
fn m21_no_built_header_is_a_valid_app_header_name() {
    assert_eq!(BUILT_HEADERS.len(), 14);
    for name in BUILT_HEADERS {
        assert!(!app_header_name_is_valid(name), "{name}");
        assert!(!app_header_name_is_valid(&name.to_ascii_lowercase()), "{name}");
    }
    // The twin: an X- name that is not built is valid.
    assert!(app_header_name_is_valid("X-App-Loop"));
}

/// The ranges of the hidden set of the final fix M1, written out again here: every format character (Cf), U+2028,
/// U+2029, U+034F, U+115F, U+1160, U+2800, U+3164, the variation selectors and the tag block.
const EXPECTED_HIDDEN: [(u32, u32); 30] = [
    (0x00ad, 0x00ad),
    (0x034f, 0x034f),
    (0x0600, 0x0605),
    (0x061c, 0x061c),
    (0x06dd, 0x06dd),
    (0x070f, 0x070f),
    (0x0890, 0x0891),
    (0x08e2, 0x08e2),
    (0x115f, 0x1160),
    (0x180e, 0x180e),
    (0x200b, 0x200f),
    (0x2028, 0x2029),
    (0x202a, 0x202e),
    (0x2060, 0x2064),
    (0x2066, 0x206f),
    (0x2800, 0x2800),
    (0x3164, 0x3164),
    (0xfe00, 0xfe0f),
    (0xfeff, 0xfeff),
    (0xfff9, 0xfffb),
    (0x110bd, 0x110bd),
    (0x110cd, 0x110cd),
    (0x13430, 0x1343f),
    (0x1bca0, 0x1bca3),
    (0x1d173, 0x1d17a),
    (0xe0000, 0xe0000),
    (0xe0001, 0xe0001),
    (0xe0002, 0xe001f),
    (0xe0020, 0xe007f),
    (0xe0100, 0xe01ef),
];

/// Final fix M1: the hidden set is the control characters and the ranges above, on every `char`, and a name and a
/// subject with the first or the last character of a range are refused.
#[test]
fn m22_the_hidden_set_on_every_char() {
    use ferrobase_mail::message::hidden_in_header;
    let expected = |c: char| c.is_control() || EXPECTED_HIDDEN.iter().any(|&(first, last)| (first..=last).contains(&u32::from(c)));
    let differ: Vec<u32> = ('\0'..=char::MAX).filter(|&c| hidden_in_header(c) != expected(c)).map(u32::from).take(8).collect();
    assert!(differ.is_empty(), "the set differs at {differ:x?}");
    for &(first, last) in &EXPECTED_HIDDEN {
        for code in [first, last] {
            let c = char::from_u32(code).expect("a char");
            assert_eq!(parse_mailbox(&format!("Ac{c}me <noreply@a.example>")).unwrap_err(), MessageError::Name, "{code:x}");
            assert_eq!(build(&sender(), &mail(&format!("a{c}b"), "b", None), ID).unwrap_err(), MessageError::Subject, "{code:x}");
        }
    }
    // The twins: the characters just outside some ranges build.
    for code in [0xac_u32, 0xae, 0x034e, 0x0350, 0x2027, 0x27ff, 0x2801, 0xfdff, 0xfe10, 0xfff8, 0xfffc, 0xe0080, 0xe00ff, 0xe01f0] {
        let c = char::from_u32(code).expect("a char");
        assert!(build(&sender(), &mail(&format!("a{c}b"), "b", None), ID).is_ok(), "{code:x}");
    }
}

/// Final fix M4: a name or a filename with whitespace at its start or end, or two whitespace characters in a row, is
/// refused; one space between words is the twin.
#[test]
fn m23_a_name_has_one_space_between_words() {
    let base = || mail("Hi", "b", None);
    let named = |name: &str| {
        let mut outgoing = base();
        outgoing.to = vec![recipient("ann@b.example", Some(name))];
        build(&sender(), &outgoing, ID)
    };
    let from_named = |name: &str| {
        let mut outgoing = base();
        outgoing.from_name = Some(name.to_owned());
        build(&sender(), &outgoing, ID)
    };
    let filed = |name: &str| {
        let mut outgoing = base();
        outgoing.attachments = vec![Attachment { filename: name.to_owned(), ..attachment("a.txt", "text/plain", b"x") }];
        build(&sender(), &outgoing, ID)
    };
    for bad in [" Ann", "Ann ", "Ann  Lee", "Ann \u{a0}Lee", "\u{3000}Ann", "Ann\u{2003}", " "] {
        assert_eq!(named(bad).unwrap_err(), MessageError::Name, "{bad:?}");
        assert_eq!(from_named(bad).unwrap_err(), MessageError::Name, "{bad:?}");
        assert_eq!(parse_mailbox(&format!("{bad} <noreply@a.example>")).unwrap_err(), MessageError::Name, "{bad:?}");
    }
    for bad in [" a.txt", "a.txt ", "a  b.txt", "a\u{a0}\u{a0}b.txt"] {
        assert_eq!(filed(bad).unwrap_err(), MessageError::Attachment, "{bad:?}");
    }
    // The twins.
    for good in ["Ann Lee", "A B C", "Ann\u{a0}Lee", "Zoë Müller"] {
        assert!(named(good).is_ok() && from_named(good).is_ok(), "{good:?}");
    }
    for good in ["a b.txt", "résumé final.pdf"] {
        assert!(filed(good).is_ok(), "{good:?}");
    }
}

/// The value of the header `name` of `text` (the first one), with its folded lines joined.
fn unfolded(text: &str, name: &str) -> String {
    let prefix = format!("{}:", name.to_ascii_lowercase());
    let mut lines = text.split("\r\n").skip_while(|line| !line.to_ascii_lowercase().starts_with(&prefix));
    let mut value = lines.next().map(|line| line[prefix.len()..].trim().to_owned()).expect("the header");
    for line in lines.take_while(|line| line.starts_with([' ', '\t'])) {
        value.push(' ');
        value.push_str(line.trim());
    }
    value
}

fn base64_decoded(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut bits, mut count) = (0_u32, 0);
    for byte in text.trim_end_matches('=').bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("not base64: {text}"),
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push(u8::try_from((bits >> count) & 0xff).expect("a byte"));
        }
    }
    out
}

fn hex_decoded(text: &str, escape: u8) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == escape {
            out.push(u8::from_str_radix(&text[at + 1..at + 3], 16).expect("hex"));
            at += 3;
        } else {
            out.push(if bytes[at] == b'_' && escape == b'=' { b' ' } else { bytes[at] });
            at += 1;
        }
    }
    out
}

/// The text of one RFC 2047 encoded word (`=?utf-8?b?…?=` or `=?utf-8?q?…?=`), or `None` when `word` is not one.
fn encoded_word(word: &str) -> Option<String> {
    let inner = word.strip_prefix("=?")?.strip_suffix("?=")?;
    let mut parts = inner.splitn(3, '?');
    let (charset, kind, data) = (parts.next()?, parts.next()?, parts.next()?);
    assert!(charset.eq_ignore_ascii_case("utf-8"), "{word}");
    let bytes = match kind {
        "b" | "B" => base64_decoded(data),
        "q" | "Q" => hex_decoded(data, b'='),
        _ => return None,
    };
    Some(String::from_utf8(bytes).expect("utf-8"))
}

/// The header value `value` as a mail client shows it: each encoded word decoded, the white space between two encoded
/// words dropped (RFC 2047).
fn decoded(value: &str) -> String {
    let mut out = String::new();
    let mut last_encoded = false;
    for (index, word) in value.split(' ').enumerate() {
        match encoded_word(word) {
            Some(text) => {
                if index > 0 && !last_encoded {
                    out.push(' ');
                }
                out.push_str(&text);
                last_encoded = true;
            }
            None => {
                if index > 0 {
                    out.push(' ');
                }
                out.push_str(word);
                last_encoded = false;
            }
        }
    }
    out
}

/// Final fix S1 (owner ruling): a header text that holds `=?` reaches the raw message only inside an encoded word (a
/// filename: in the RFC 2231 form), so no mail client decodes the literal text of the app into other text. Text with
/// no `=?` keeps its form.
#[test]
fn m24_a_literal_encoded_word_is_encoded() {
    let literal = "=?utf-8?b?4oCuZmRwLmV4ZQ==?=";
    let with = |set: fn(&mut OutgoingMail, String)| {
        let mut outgoing = mail("Hi", "b", None);
        outgoing.origin = Some(MailOrigin::Package("demo".to_owned()));
        set(&mut outgoing, format!("Bill {literal}"));
        formatted(&sender(), &outgoing)
    };
    type Set = fn(&mut OutgoingMail, String);
    let fields: [(&str, Set); 6] = [
        ("To", |m, text| m.to = vec![recipient("ann@b.example", Some(&text))]),
        ("Cc", |m, text| m.cc = vec![recipient("cat@b.example", Some(&text))]),
        ("Reply-To", |m, text| m.reply_to = Some(recipient("r@b.example", Some(&text)))),
        ("From", |m, text| m.from_name = Some(text)),
        ("Subject", |m, text| m.subject = text),
        ("X-App-Loop", |m, text| m.header = Some(AppHeader { name: "X-App-Loop".to_owned(), value: text })),
    ];
    for (header, set) in fields {
        let text = with(set);
        let value = unfolded(&text, header);
        assert!(!value.contains(literal), "{header}: the literal is in the raw header: {value}");
        assert!(decoded(&value).contains(&format!("Bill {literal}")), "{header}: {value} decodes to {}", decoded(&value));
    }

    let mut outgoing = mail("Hi", "b", None);
    outgoing.attachments = vec![attachment(&format!("{literal}.pdf"), "application/pdf", b"x")];
    let text = formatted(&sender(), &outgoing);
    let disposition = unfolded(&text, "Content-Disposition");
    assert!(!disposition.contains(literal) && !disposition.contains("=?"), "{disposition}");
    let encoded = disposition.split("filename*0*=utf-8''").nth(1).expect("the RFC 2231 form");
    let name = String::from_utf8(hex_decoded(encoded.trim_end_matches(';'), b'%')).expect("utf-8");
    assert_eq!(name, format!("{literal}.pdf"), "{disposition}");

    // The twins: text with no `=?` keeps the form of today.
    let mut plain = mail("a = b? c", "b", None);
    plain.to = vec![recipient("ann@b.example", Some("Ann Lee"))];
    plain.attachments = vec![attachment("a=b?.pdf", "application/pdf", b"x")];
    let text = formatted(&sender(), &plain);
    assert_eq!(unfolded(&text, "Subject"), "a = b? c", "{text}");
    // `lettre` quotes a name with a space, as before this fix.
    assert_eq!(unfolded(&text, "To"), "\"Ann Lee\" <ann@b.example>", "{text}");
    assert!(unfolded(&text, "Content-Disposition").contains("filename=\"a=b?.pdf\""), "{text}");
}
