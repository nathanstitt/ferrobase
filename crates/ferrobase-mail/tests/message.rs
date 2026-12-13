//! The message builder: header injection, one address, sizes, the envelope.

use ferrobase_mail::message::{MAX_ADDRESS_BYTES, MessageError, OutgoingMail, Sender, build, parse_address, parse_mailbox};

const ID: [u8; 16] = [0xab; 16];
const MIB: usize = 1024 * 1024;

fn sender() -> Sender {
    Sender::new("Acme <noreply@a.example>", None).expect("sender")
}

fn mail(subject: &str, text: &str, html: Option<&str>) -> OutgoingMail {
    OutgoingMail {
        to: parse_address("ann@b.example").expect("to"),
        reply_to: None,
        subject: subject.to_owned(),
        text: text.to_owned(),
        html: html.map(str::to_owned),
    }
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
    let local = "a".repeat(MAX_ADDRESS_BYTES + 1 - "@b.example".len());
    let address = format!("{local}@b.example");
    assert_eq!(address.len(), MAX_ADDRESS_BYTES + 1);
    assert_eq!(parse_address(&address).unwrap_err(), MessageError::Address);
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
    own.reply_to = Some(parse_address("r@b.example").expect("reply-to"));
    let text = formatted(&with_default, &own);
    assert!(text.contains("Reply-To: r@b.example"), "{text}");
    assert!(!text.contains("help@a.example"), "{text}");
}

#[test]
fn m7_errors_hold_no_value() {
    for error in [MessageError::Address, MessageError::Name, MessageError::Subject, MessageError::TooLarge, MessageError::Build] {
        assert!(!error.to_string().contains('@'), "{error}");
    }
    let mut outgoing = mail("marker-subj-91", "marker-body-91", Some("marker-html-91"));
    outgoing.to = parse_address("marker91@b.example").expect("to");
    outgoing.reply_to = Some(parse_address("marker92@b.example").expect("reply-to"));
    let debug = format!("{outgoing:?}");
    for marker in ["marker-subj-91", "marker91", "marker92", "marker-body-91", "marker-html-91"] {
        assert!(!debug.contains(marker), "{debug}");
    }
    let sender_debug = format!("{:?}", sender());
    assert!(sender_debug.contains("a.example"), "{sender_debug}");
    assert!(!sender_debug.contains("noreply") && !sender_debug.contains("Acme"), "{sender_debug}");
}
