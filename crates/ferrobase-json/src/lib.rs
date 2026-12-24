//! The one JSON parse boundary of the workspace.
//!
//! The workspace builds serde_json with `arbitrary_precision`, and a dependency turns on `raw_value`. With them,
//! serde_json reads an object whose key is one of [`TOKEN_KEYS`] as its own marker: a `RawValue` key makes it parse the
//! string value again as JSON (with a fresh depth limit, on the same stack), and a `Number` key makes a string into a
//! number. JSON from outside the process must not reach those paths, so each function here refuses a token key before
//! the parse. The functions take the same generics and give the same error type as the serde_json functions of the
//! same name, so a call site changes only its path.

use serde::de::{DeserializeOwned, Error as _};
use serde_json::Value;

/// The keys that serde_json reads as its own markers when `raw_value` / `arbitrary_precision` are on.
pub const TOKEN_KEYS: [&str; 2] = ["$serde_json::private::RawValue", "$serde_json::private::Number"];

/// The longest key text (quotes included) that can decode to a token: each of at most 32 characters written as a
/// `\uXXXX` escape. A longer escaped key cannot be a token, so it is not decoded.
const MAX_ESCAPED_KEY: usize = 6 * 32 + 2;

/// `check_text`, then `serde_json::from_str`.
///
/// # Errors
/// The refusal of [`check_text`], or the error of `serde_json::from_str`.
pub fn from_str<'a, T: serde::Deserialize<'a>>(text: &'a str) -> Result<T, serde_json::Error> {
    check_text(text.as_bytes())?;
    serde_json::from_str(text)
}

/// `check_text`, then `serde_json::from_slice`.
///
/// # Errors
/// The refusal of [`check_text`], or the error of `serde_json::from_slice`.
pub fn from_slice<'a, T: serde::Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, serde_json::Error> {
    check_text(bytes)?;
    serde_json::from_slice(bytes)
}

/// Reads all of `reader`, then `from_slice` (owned result).
///
/// It reads the whole input into memory before the parse, so a caller keeps its size cap upstream of this call.
///
/// # Errors
/// A read error of `reader` (as `serde_json::Error::io`), the refusal of [`check_text`], or the error of
/// `serde_json::from_slice`.
pub fn from_reader<R: std::io::Read, T: DeserializeOwned>(mut reader: R) -> Result<T, serde_json::Error> {
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).map_err(serde_json::Error::io)?;
    from_slice(&bytes)
}

/// `check_value`, then `serde_json::from_value`.
///
/// # Errors
/// The refusal of [`check_value`], or the error of `serde_json::from_value`.
pub fn from_value<T: DeserializeOwned>(value: Value) -> Result<T, serde_json::Error> {
    check_value(&value)?;
    serde_json::from_value(value)
}

/// Refuses JSON text with a token key anywhere (an object key, after JSON string decoding). For a site that drives its
/// own `serde_json::Deserializer`.
///
/// One pass over the bytes, with no recursion and no memory that grows with the depth. The scan tracks whether it is
/// inside a string: outside one, a `"` starts a string; inside one, a `\` takes the next byte with it, and the next
/// bare `"` ends it. A string whose next byte after JSON whitespace is `:` is an object key (in valid JSON only a key
/// is followed by `:`). A key is compared after JSON string decoding. Text that is not valid JSON can give either
/// answer: the parse after this check refuses it.
///
/// # Errors
/// A custom error that names the token (never other input text) when an object key decodes to one of [`TOKEN_KEYS`].
pub fn check_text(bytes: &[u8]) -> Result<(), serde_json::Error> {
    let mut at = 0;
    while let Some(offset) = bytes.get(at..).and_then(|rest| rest.iter().position(|&byte| byte == b'"')) {
        let open = at + offset;
        let Some((close, escaped)) = string_end(bytes, open + 1) else {
            return Ok(());
        };
        if next_is_colon(bytes, close + 1)
            && let Some(token) = bytes.get(open..=close).and_then(|key| token_of_text_key(key, escaped))
        {
            return Err(refusal(token));
        }
        at = close + 1;
    }
    Ok(())
}

/// Refuses a `Value` with a token key in any object, at any depth (a loop with a heap stack, no recursion).
///
/// # Errors
/// A custom error that names the token when a key of any object of `value` is one of [`TOKEN_KEYS`].
pub fn check_value(value: &Value) -> Result<(), serde_json::Error> {
    let mut stack = vec![value];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(map) => {
                for (key, inner) in map {
                    if let Some(token) = TOKEN_KEYS.into_iter().find(|token| *token == key.as_str()) {
                        return Err(refusal(token));
                    }
                    if is_container(inner) {
                        stack.push(inner);
                    }
                }
            }
            Value::Array(items) => stack.extend(items.iter().filter(|inner| is_container(inner))),
            _ => {}
        }
    }
    Ok(())
}

fn is_container(value: &Value) -> bool {
    value.is_object() || value.is_array()
}

/// The index of the `"` that ends the string whose content starts at `start`, and whether the string has a `\`.
/// `None` when the text ends first.
fn string_end(bytes: &[u8], start: usize) -> Option<(usize, bool)> {
    let mut at = start;
    let mut escaped = false;
    loop {
        match bytes.get(at)? {
            b'"' => return Some((at, escaped)),
            b'\\' => {
                escaped = true;
                at += 2;
            }
            _ => at += 1,
        }
    }
}

/// Whether the first byte at or after `at` that is not JSON whitespace is `:`.
fn next_is_colon(bytes: &[u8], at: usize) -> bool {
    let next = bytes.get(at..).and_then(|rest| rest.iter().find(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r')));
    next == Some(&b':')
}

/// The token that the key text `quoted` (quotes included) decodes to, if any.
fn token_of_text_key(quoted: &[u8], escaped: bool) -> Option<&'static str> {
    if !escaped {
        let content = quoted.get(1..quoted.len().saturating_sub(1))?;
        return TOKEN_KEYS.into_iter().find(|token| token.as_bytes() == content);
    }
    if quoted.len() > MAX_ESCAPED_KEY {
        return None;
    }
    // A key that does not decode is not valid JSON; the parse after the check refuses it.
    let decoded = serde_json::from_slice::<String>(quoted).ok()?;
    TOKEN_KEYS.into_iter().find(|token| *token == decoded)
}

/// The refusal names the fixed token only, never input text.
fn refusal(token: &str) -> serde_json::Error {
    let quoted = Value::String(token.to_owned());
    serde_json::Error::custom(format!("the JSON has a key that is reserved: {quoted}"))
}
