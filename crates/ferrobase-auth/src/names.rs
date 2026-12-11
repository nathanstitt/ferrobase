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

/// The normal form of `text` when it is an email: one `@`, text on each side of it, no space and no control
/// character, and at most [`MAX_EMAIL_BYTES`] bytes.
///
/// # Errors
///
/// `invalid_email` (422), with the rule that failed.
pub fn email(text: &str) -> AuthResult<String> {
    let email = normal(text);
    let invalid = |rule: &str| AuthError::new("invalid_email", 422, format!("the email {rule}"));
    if email.len() > MAX_EMAIL_BYTES {
        return Err(invalid(&format!("has more than {MAX_EMAIL_BYTES} bytes")));
    }
    if email.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid("has a space or a control character"));
    }
    match email.split_once('@') {
        Some((local, domain)) if !local.is_empty() && !domain.is_empty() && !domain.contains('@') => Ok(email),
        _ => Err(invalid("must have one @ with text on each side")),
    }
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
