//! Signed tokens and one-time codes of public routes (docs/plans/2026-12-12-js-runtime-3b.md, rulings 23, 35 and 37).
//!
//! A token is stateless: `fb1.<payload>.<mac>`, with the payload as base64url (no padding) of the JSON
//! `{"p":purpose,"s":subject,"d":data,"e":expires_at_ms}` and the MAC as base64url of `token_mac` over the name of the
//! form, the package and the text of the payload. A token needs no table, so it cannot be revoked before its end: a use
//! that must be revocable is a code.
//!
//! A code is stored by its keyed hash only (`_route_codes`, the data core), so a read of the database gives no code. Its
//! digits come from rejection sampling over random bytes, which has no modulo bias.
//!
//! The one compare of a MAC is `ferrobase_data::mac_eq` (ruling 37). Nothing here compares a MAC value with `==`.
//!
//! A key, a code and a MAC are never put into a span, an event or an error message. The key bytes and the plain code are
//! in `Zeroizing` memory while Rust holds them.
use std::io;

use data_encoding::BASE64URL_NOPAD;
use ferrobase_data::{DbError, mac_eq};
use serde_json::Value;
use zeroize::Zeroizing;

/// The keys of tokens and codes (ruling 23). Each MAC takes parts, each prefixed by its length. The server's key is
/// `MasterTokenKey` (the crate `ferrobase`): two sub-keys of the master key of 1c, read at each use.
pub trait TokenKey: Send + Sync {
    /// The MAC of a token.
    ///
    /// # Errors
    ///
    /// `server_busy` when the service that holds the key has stopped.
    fn token_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError>;
    /// The MAC of a code.
    ///
    /// # Errors
    ///
    /// As [`TokenKey::token_mac`].
    fn code_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError>;
}

/// A source of random bytes: `SystemBytes` in production, a fixed list in a test.
pub trait ByteSource {
    /// The next byte.
    ///
    /// # Errors
    ///
    /// The source has no byte (the system has no random source).
    fn next_byte(&mut self) -> io::Result<u8>;
}

/// The random bytes of the system (`getrandom`), read 32 at a time. The buffer is wiped when it drops.
pub(crate) struct SystemBytes {
    buffer: Zeroizing<[u8; 32]>,
    at: usize,
}

impl SystemBytes {
    pub(crate) fn new() -> SystemBytes {
        SystemBytes { buffer: Zeroizing::new([0; 32]), at: 32 }
    }
}

impl ByteSource for SystemBytes {
    fn next_byte(&mut self) -> io::Result<u8> {
        if self.at >= self.buffer.len() {
            getrandom::fill(&mut self.buffer[..]).map_err(io::Error::from)?;
            self.at = 0;
        }
        let byte = self.buffer[self.at];
        self.at += 1;
        Ok(byte)
    }
}

/// Scripted bytes (`Pool::script_code_bytes_for_tests`): each call takes the first byte.
#[cfg(feature = "test-support")]
impl ByteSource for std::collections::VecDeque<u8> {
    fn next_byte(&mut self) -> io::Result<u8> {
        self.pop_front().ok_or_else(|| io::Error::other("the scripted bytes ended"))
    }
}

/// The digit of one random byte, or `None` for a byte that is rejected. 256 is not a multiple of 10: a byte of 250 to 255
/// would make the digits 0 to 5 more likely than the digits 6 to 9, so those six bytes are rejected, and each digit comes
/// from exactly 25 of the 250 other bytes.
#[must_use]
pub fn digit_of(byte: u8) -> Option<u8> {
    if byte >= 250 { None } else { Some(byte % 10) }
}

/// A code of `digits` digits, each from the bytes of `source` by [`digit_of`]: a rejected byte is skipped and a new byte is
/// read.
///
/// # Errors
///
/// The source has no byte.
pub fn make_code(source: &mut dyn ByteSource, digits: usize) -> io::Result<Zeroizing<String>> {
    let mut code = Zeroizing::new(String::with_capacity(digits));
    while code.len() < digits {
        if let Some(digit) = digit_of(source.next_byte()?) {
            code.push(char::from(b'0' + digit));
        }
    }
    Ok(code)
}

/// The name of the form that a MAC covers, so that a MAC of one use is no MAC of another.
const TOKEN_FORM: &[u8] = b"ferrobase-route-token";
const CODE_FORM: &[u8] = b"ferrobase-route-code";
/// The marker of the first form of a token text.
const TOKEN_HEAD: &str = "fb1";

/// The most bytes of a token text: a longer text is `invalid_token` before any work.
pub(crate) const MAX_TOKEN_BYTES: usize = 4096;
/// The start of the purposes that only the server mints (plan 2d-3 ruling 53): `tokens.sign` of package JS refuses
/// them with `not_allowed`.
pub const SERVER_PURPOSE_PREFIX: &str = "yjs.";
/// The most bytes of the purpose of a token or a code.
pub(crate) const MAX_PURPOSE_BYTES: usize = 64;
/// The most bytes of the subject of a token or a code.
pub(crate) const MAX_SUBJECT_BYTES: usize = 256;
/// The most bytes of the JSON text of the data of a token.
pub(crate) const MAX_DATA_BYTES: usize = 2048;
/// The shortest time to live of a token or a code: 1 s.
pub(crate) const MIN_TTL_MS: i64 = 1000;
/// The longest time to live of a token: 30 days.
pub(crate) const MAX_TOKEN_TTL_MS: i64 = 30 * 86_400_000;
/// The longest time to live of a code: 1 h.
pub(crate) const MAX_CODE_TTL_MS: i64 = 3_600_000;
/// The fewest and the most digits of a code.
pub(crate) const MIN_DIGITS: usize = 6;
pub(crate) const MAX_DIGITS: usize = 10;

/// The one message of each refusal of a token that is not the expiry: it says nothing of which check failed. The JS half
/// throws the same text for a text that is too long.
const INVALID_TOKEN: &str = "the token is not valid";

fn refusal(code: &'static str, message: &str) -> DbError {
    DbError { code, message: message.to_string(), field: None, reason: None }
}

fn invalid_token() -> DbError {
    refusal("invalid_token", INVALID_TOKEN)
}

/// The one refusal of a code that is not right, for each cause: no row, a used or expired or ended code, another purpose,
/// a wrong text, a text of a wrong shape. The JS half throws the same text for a text of a wrong shape.
pub(crate) fn invalid_code() -> DbError {
    refusal("invalid_code", "the code is not valid")
}

/// A request that the JS half should have refused (it checks first): `server_error`.
fn malformed(why: &str) -> DbError {
    refusal("server_error", &format!("the request of a token or a code is not valid: {why}"))
}

/// True for a purpose: 1 to 64 bytes of `[a-z0-9_.:-]`.
pub(crate) fn purpose_ok(purpose: &str) -> bool {
    (1..=MAX_PURPOSE_BYTES).contains(&purpose.len())
        && purpose.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.:-".contains(&byte))
}

/// True for a subject: 1 to 256 bytes.
pub(crate) fn subject_ok(subject: &str) -> bool {
    (1..=MAX_SUBJECT_BYTES).contains(&subject.len())
}

/// What `tokens.sign` asks for.
pub(crate) struct SignRequest<'a> {
    pub(crate) purpose: &'a str,
    pub(crate) subject: &'a str,
    /// The JSON text of the data.
    pub(crate) data: &'a str,
    pub(crate) ttl_ms: i64,
}

/// What a verified token holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Verified {
    /// The subject that the token was made for.
    pub subject: String,
    /// The data of the token.
    pub data: Value,
    /// The end of the token, in milliseconds since the Unix epoch.
    pub expires_at: i64,
}

/// The subject that the payload of `text` names, read with no check of the MAC: only to choose the key of a later
/// [`verify`] (the package of a share token of plan 2d-3 ruling 17, whose subject is its package). Never trust it: the
/// MAC of `verify` covers the package, so a false subject fails there. `None` for a text of a wrong shape.
#[must_use]
pub fn claimed_subject(text: &str) -> Option<String> {
    if text.len() > MAX_TOKEN_BYTES {
        return None;
    }
    let mut parts = text.split('.');
    let (Some(TOKEN_HEAD), Some(payload), Some(_), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    let bytes = BASE64URL_NOPAD.decode(payload.as_bytes()).ok()?;
    let Ok(Value::Object(mut fields)) = ferrobase_json::from_slice::<Value>(&bytes) else { return None };
    match fields.remove("s") {
        Some(Value::String(subject)) if subject_ok(&subject) => Some(subject),
        _ => None,
    }
}

/// The token of `request`, made at `now_ms`.
///
/// # Errors
///
/// `server_error` for a value out of its limit (the JS half checks first).
pub(crate) fn sign(key: &dyn TokenKey, package: &str, request: &SignRequest<'_>, now_ms: i64) -> Result<String, DbError> {
    if !purpose_ok(request.purpose) || !subject_ok(request.subject) || request.data.len() > MAX_DATA_BYTES {
        return Err(malformed("a purpose, a subject or the data is out of its limit"));
    }
    if !(MIN_TTL_MS..=MAX_TOKEN_TTL_MS).contains(&request.ttl_ms) {
        return Err(malformed("a ttl is 1 second to 30 days"));
    }
    let data: Value = ferrobase_json::from_str(request.data).map_err(|_| malformed("the data is not JSON"))?;
    let expires_at = now_ms.checked_add(request.ttl_ms).ok_or_else(|| malformed("the clock is at its end"))?;
    let text = |value: &str| serde_json::to_string(value).map_err(|_| malformed("a text cannot be written"));
    let payload = format!(
        "{{\"p\":{},\"s\":{},\"d\":{},\"e\":{expires_at}}}",
        text(request.purpose)?,
        text(request.subject)?,
        serde_json::to_string(&data).map_err(|_| malformed("the data cannot be written"))?
    );
    let payload = BASE64URL_NOPAD.encode(payload.as_bytes());
    let mac = key.token_mac(&[TOKEN_FORM, package.as_bytes(), payload.as_bytes()])?;
    let token = format!("{TOKEN_HEAD}.{payload}.{}", BASE64URL_NOPAD.encode(&mac));
    // `verify` refuses a longer text, so a longer token could never work. The escapes of a subject or of the data can
    // make a token longer than its inputs say.
    if token.len() > MAX_TOKEN_BYTES {
        return Err(malformed(&format!("the token would be {} bytes; the most is {MAX_TOKEN_BYTES}", token.len())));
    }
    Ok(token)
}

/// Checks `text` as a token of `purpose` at `now_ms`: the shape, the MAC, the payload, the purpose and then the expiry.
///
/// # Errors
///
/// `invalid_token` (one fixed message) for each failure but the expiry; `token_expired` after the end of the token.
pub fn verify(key: &dyn TokenKey, package: &str, text: &str, purpose: &str, now_ms: i64) -> Result<Verified, DbError> {
    if text.len() > MAX_TOKEN_BYTES {
        return Err(invalid_token());
    }
    let mut parts = text.split('.');
    let (Some(TOKEN_HEAD), Some(payload), Some(mac), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(invalid_token());
    };
    let given = BASE64URL_NOPAD.decode(mac.as_bytes()).map_err(|_| invalid_token())?;
    let expected = key.token_mac(&[TOKEN_FORM, package.as_bytes(), payload.as_bytes()])?;
    if !mac_eq(&expected, &given) {
        return Err(invalid_token());
    }
    let bytes = BASE64URL_NOPAD.decode(payload.as_bytes()).map_err(|_| invalid_token())?;
    let Ok(Value::Object(mut fields)) = ferrobase_json::from_slice::<Value>(&bytes) else { return Err(invalid_token()) };
    let (Some(Value::String(made_for)), Some(Value::String(subject)), Some(data), Some(expires_at)) =
        (fields.remove("p"), fields.remove("s"), fields.remove("d"), fields.remove("e").and_then(|value| Value::as_i64(&value)))
    else {
        return Err(invalid_token());
    };
    if made_for != purpose {
        return Err(invalid_token());
    }
    if now_ms >= expires_at {
        return Err(refusal("token_expired", "the token has expired"));
    }
    Ok(Verified { subject, data, expires_at })
}

/// True for the text of a code: 6 to 10 digits `0` to `9` (ASCII only).
pub(crate) fn code_shape_ok(code: &str) -> bool {
    (MIN_DIGITS..=MAX_DIGITS).contains(&code.len()) && code.bytes().all(|byte| byte.is_ascii_digit())
}

/// The keyed hash of a code, which is what the row stores.
///
/// # Errors
///
/// As [`TokenKey::code_mac`].
pub(crate) fn code_hash(key: &dyn TokenKey, package: &str, id: &str, code: &str) -> Result<Zeroizing<[u8; 32]>, DbError> {
    key.code_mac(&[CODE_FORM, package.as_bytes(), id.as_bytes(), code.as_bytes()]).map(Zeroizing::new)
}
