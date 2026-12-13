//! Sign-in names (spec 5.3): the normal form, and the rules of an email and of a username. The server compares and
//! stores only the normal form. A message never quotes the name.
use unicode_normalization::UnicodeNormalization;

use crate::{AuthError, AuthResult};

/// The most bytes of an email, in its normal form.
pub const MAX_EMAIL_BYTES: usize = 254;

/// The fewest and the most characters of a username.
pub const USERNAME_LENGTH: std::ops::RangeInclusive<usize> = 2..=32;

/// The normal form of a name: Unicode NFKC, then lower case, then no space at the start or the end.
#[must_use]
pub fn normal(text: &str) -> String {
    let lower = text.nfkc().collect::<String>().to_lowercase();
    lower.trim().to_string()
}

/// The normal form of `text` when it is an email: one `@`, text on each side of it, no space and no character that
/// does not print (a control or format character, a bidi control, a line or paragraph separator, a private-use
/// character, a noncharacter), and at most [`MAX_EMAIL_BYTES`] bytes. The local part keeps its normal form; the
/// domain is in its ASCII form (IDNA, UTS 46: `bücher.de` is `xn--bcher-kva.de`), in lower case, with no dot at the
/// end and no empty label (review 8, item 2); it follows the STD3 rules (no `_`, no hyphen at the start or the end of a
/// label) and is not an IP address (review 9, item 7).
///
/// # Errors
///
/// `invalid_email` (422), with the rule that failed.
pub fn email(text: &str) -> AuthResult<String> {
    let form = normal(text);
    let invalid = |rule: &str| AuthError::new("invalid_email", 422, format!("the email {rule}"));
    if form.chars().any(|c| c.is_whitespace() || !prints(c)) {
        return Err(invalid("has a space or a character that does not print"));
    }
    let (local, domain) = match form.split_once('@') {
        Some((local, domain)) if !local.is_empty() && !domain.is_empty() && !domain.contains('@') => (local, domain),
        _ => return Err(invalid("must have one @ with text on each side")),
    };
    // No quoted local part, and none of the special characters that only a quoted part can hold (review 22, item 7):
    // a mailer must never read such an address as two addresses or as a header.
    if local.chars().any(|c| matches!(c, '"' | '<' | '>' | '(' | ')' | ',' | ';' | ':' | '\\' | '[' | ']')) {
        return Err(invalid("has a quoted part or a special character before the @"));
    }
    let domain = domain.strip_suffix('.').unwrap_or(domain);
    // The STD3 rules of UTS 46: letters, digits and inner hyphens only, so no `_`, no `[`, and no hyphen at the start
    // or the end of a label (review 9, item 7).
    let ascii = idna::uts46::Uts46::new()
        .to_ascii(domain.as_bytes(), idna::uts46::AsciiDenyList::STD3, idna::uts46::Hyphens::CheckFirstLast, idna::uts46::DnsLength::Ignore)
        .map_err(|_| invalid("has a domain that is not a valid domain name"))?;
    if ascii.is_empty() || !ascii.is_ascii() || ascii.split('.').any(str::is_empty) {
        return Err(invalid("has a domain with an empty label"));
    }
    // An IP literal is not a mail domain: the last label of a domain name is never all digits.
    if ascii.rsplit('.').next().is_some_and(|last| last.bytes().all(|b| b.is_ascii_digit())) {
        return Err(invalid("has an IP address in place of a domain name"));
    }
    let email = format!("{local}@{}", ascii.to_ascii_lowercase());
    if email.len() > MAX_EMAIL_BYTES {
        return Err(invalid(&format!("has more than {MAX_EMAIL_BYTES} bytes")));
    }
    // One address rule for auth and for the mail sender: an address that the sender refuses (a non-ASCII local part, a
    // label over 63 bytes) is never a user's email, or each mail to that user would fail without a message.
    ferrobase_mail::message::parse_address(&email).map_err(|_| invalid("is not an address that mail can be sent to"))?;
    Ok(email)
}

/// False for a character that does not print: a control character (Cc), a format character (Cf, the bidi controls
/// among them), a line or paragraph separator, a private-use character, or a noncharacter.
fn prints(c: char) -> bool {
    let code = u32::from(c);
    let noncharacter = (0xFDD0..=0xFDEF).contains(&code) || code & 0xFFFE == 0xFFFE;
    let private_use = (0xE000..=0xF8FF).contains(&code) || code >= 0xF_0000;
    !(c.is_control() || is_format(code) || matches!(code, 0x2028 | 0x2029) || noncharacter || private_use)
}

/// The format characters (general category Cf) of Unicode 16.
fn is_format(code: u32) -> bool {
    matches!(
        code,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// The normal form of `text` when it is a username: it matches `[a-z0-9][a-z0-9._-]{1,31}`. So it has no `@`, and a
/// username is never equal to an email.
///
/// # Errors
///
/// `invalid_username` (422).
pub fn username(text: &str) -> AuthResult<String> {
    let name = normal(text);
    let first = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let rest = |c: char| first(c) || matches!(c, '.' | '_' | '-');
    let fits = USERNAME_LENGTH.contains(&name.len()) && name.chars().next().is_some_and(first) && name.chars().skip(1).all(rest);
    if fits {
        Ok(name)
    } else {
        Err(AuthError::new("invalid_username", 422, "a username has 2 to 32 characters: a-z and 0-9, then also '.', '_' and '-'"))
    }
}
