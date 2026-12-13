//! Facts B3, B4 and B5 of part 1e-3 (docs/plans/2026-12-13-services-1e-email-facts.md): what `lettre` and `minijinja`
//! do. The tests print what they find and assert it.

use lettre::message::Mailbox;
use lettre::{Address, Message};
use minijinja::{Environment, ErrorKind, UndefinedBehavior};

fn formatted(message: &Message) -> String {
    String::from_utf8_lossy(&message.formatted()).into_owned()
}

fn has_bcc_line(text: &str) -> bool {
    text.lines().any(|line| line.starts_with("Bcc:"))
}

/// B3: a subject or a name with a line break.
#[test]
fn b3_lettre_and_a_line_break_in_a_header_value() {
    let to: Address = "a@b.example".parse().unwrap();
    let from: Address = "f@b.example".parse().unwrap();
    let subject_mail = Message::builder()
        .from(Mailbox::new(None, from.clone()))
        .to(Mailbox::new(None, to.clone()))
        .subject("a\r\nBcc: x@y.example")
        .body(String::from("b"))
        .unwrap();
    let text = formatted(&subject_mail);
    println!("B3 subject:\n{text}");
    let name_mail = Message::builder()
        .from(Mailbox::new(None, from))
        .to(Mailbox::new(Some("N\r\nBcc: x@y.example".into()), to))
        .subject("s")
        .body(String::from("b"))
        .unwrap();
    let named = formatted(&name_mail);
    println!("B3 name:\n{named}");
    assert!(!text.is_empty() && !named.is_empty());
    assert!(!has_bcc_line(&text), "the subject gives a Bcc line");
    assert!(!has_bcc_line(&named), "the name gives a Bcc line");
}

/// B4: how `lettre` parses an address with more text.
#[test]
fn b4_lettre_address_parsing() {
    let junk = "a@b.example junk".parse::<Mailbox>();
    let two = "a@b.example, c@d.example".parse::<Address>();
    let angle = "<a@b.example>".parse::<Address>();
    println!("B4 mailbox with junk: {:?}", junk.as_ref().map(|m| m.email.to_string()));
    println!("B4 two addresses: {:?}", two.as_ref().map(ToString::to_string));
    println!("B4 angle address: {:?}", angle.as_ref().map(ToString::to_string));
    // The plan expected `Ok(a@b.example)` (fact F10); 0.11.26 refuses the text. Task 2 still checks each value itself.
    assert!(junk.is_err());
    assert!(two.is_err());
    assert!(angle.is_err());
}

fn render(source: &str, fuel: Option<u64>) -> Result<String, minijinja::Error> {
    let mut env = Environment::new();
    env.set_fuel(fuel);
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.add_template_owned("t.txt", source.to_owned())?;
    env.get_template("t.txt")?.render(())
}

/// B5: the kinds of the errors of the sandbox.
#[test]
fn b5_minijinja_error_kinds() {
    let include = render("{% include 'x' %}", Some(50_000)).unwrap_err();
    let looped = render("{% for i in range(100000) %}{% for j in range(100000) %}x{% endfor %}{% endfor %}", Some(50_000)).unwrap_err();
    let undefined = render("{{ nothere }}", Some(50_000)).unwrap_err();
    println!("B5 include: {:?}", include.kind());
    println!("B5 loop: {:?}", looped.kind());
    println!("B5 undefined: {:?}", undefined.kind());
    assert_eq!(include.kind(), ErrorKind::SyntaxError);
    assert_eq!(looped.kind(), ErrorKind::OutOfFuel);
    assert_eq!(undefined.kind(), ErrorKind::UndefinedError);
}
