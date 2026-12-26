//! The natives of the web script (`web/url.js`): the parse and the setters of a URL, and the form text of a query; and
//! the UTF-8 of a text for each text encode of the server (`utf8Encode` of `server_module.js`: `TextEncoder`, the
//! bodies of `Response` and `Request`, `Blob`, and `ctx.write`), its byte length (`utf8Over`: the size checks of
//! `kv.set`, tokens and job keys), and the UTF-8 decode of `TextDecoder` (`Blob.text()`, `body.text()`, `body.json()`).
//! The URL natives are the `url` crate. It rejects a few hosts that the WHATWG standard keeps (an invalid punycode
//! label after numeric labels, fact F51), so this is not full conformance with the standard for such hosts.

use rquickjs::{ArrayBuffer, Ctx, Function, Object, String as JsString, Value};

use crate::error::Text;
use crate::runtime::State;
use std::rc::Rc;
use url::Url;

/// The longest text that `urlParse` and `urlSet` take, in bytes: a longer one is not a URL of this server. It keeps one
/// call of server code from making the parser copy without a bound.
const MAX_URL_BYTES: usize = 1024 * 1024;

/// The parts of `url` as the object of `native.urlParse`.
fn parts<'js>(ctx: &Ctx<'js>, url: &Url) -> rquickjs::Result<Object<'js>> {
    let object = Object::new(ctx.clone())?;
    let hostname = url.host_str().unwrap_or("");
    let port = url.port().map_or_default(|port| port.to_string());
    let host = if port.is_empty() { hostname.to_string() } else { format!("{hostname}:{port}") };
    let search = url.query().filter(|query| !query.is_empty()).map_or_default(|query| format!("?{query}"));
    let hash = url.fragment().filter(|fragment| !fragment.is_empty()).map_or_default(|fragment| format!("#{fragment}"));
    object.set("href", url.as_str())?;
    object.set("protocol", format!("{}:", url.scheme()))?;
    object.set("username", url.username())?;
    object.set("password", url.password().unwrap_or(""))?;
    object.set("host", host)?;
    object.set("hostname", hostname)?;
    object.set("port", port)?;
    object.set("pathname", url.path())?;
    object.set("search", search)?;
    object.set("hash", hash)?;
    object.set("origin", url.origin().ascii_serialization())?;
    Ok(object)
}

/// The URL of `input` against `base` (a string, or `undefined` for none), or `None`.
///
/// # Errors
///
/// The copy of `base` into Rust does not fit in the memory of the call.
fn parse(input: &str, base: &Value<'_>) -> rquickjs::Result<Option<Url>> {
    if input.len() > MAX_URL_BYTES {
        return Ok(None);
    }
    match base.as_string() {
        None => Ok(Url::parse(input).ok()),
        Some(text) => {
            // A copy that does not fit is the memory end of the call, not a URL that does not parse.
            let base = text.to_string().map_err(|error| crate::error::with_cause(base.ctx(), error))?;
            if base.len() > MAX_URL_BYTES {
                return Ok(None);
            }
            Ok(Url::parse(&base).ok().and_then(|base| base.join(input).ok()))
        }
    }
}

/// The host and the port of the text that a `host` setter gets: `name`, `name:port`, `[::1]` or `[::1]:port`.
fn split_host(value: &str) -> (&str, Option<&str>) {
    let name_end =
        if value.starts_with('[') { value.find(']').map_or(value.len(), |end| end + 1) } else { value.find(':').unwrap_or(value.len()) };
    let (name, rest) = value.split_at(name_end);
    (name, rest.strip_prefix(':'))
}

/// The port that a `port` setter takes from `value`: the digits at its start, and none when it has none or too many.
fn port_of(value: &str) -> Option<u16> {
    let digits: String = value.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Applies the setter of `part` to `url`. A value that the standard ignores changes nothing.
fn apply(url: &mut Url, part: &str, value: &str) {
    match part {
        "protocol" => {
            let scheme = value.split(':').next().unwrap_or("");
            let _ = url.set_scheme(scheme);
        }
        "username" => {
            let _ = url.set_username(value);
        }
        "password" => {
            let _ = url.set_password(if value.is_empty() { None } else { Some(value) });
        }
        "host" => {
            if url.cannot_be_a_base() {
                return;
            }
            let (name, port) = split_host(value);
            if url.set_host(if name.is_empty() { None } else { Some(name) }).is_err() {
                return;
            }
            if let Some(port) = port.and_then(port_of) {
                let _ = url.set_port(Some(port));
            }
        }
        "hostname" => {
            if !url.cannot_be_a_base() {
                let _ = url.set_host(if value.is_empty() { None } else { Some(value) });
            }
        }
        "port" => {
            if value.is_empty() {
                let _ = url.set_port(None);
            } else if let Some(port) = port_of(value) {
                let _ = url.set_port(Some(port));
            }
        }
        "pathname" => {
            if !url.cannot_be_a_base() {
                url.set_path(value);
            }
        }
        "search" => {
            let query = value.strip_prefix('?').unwrap_or(value);
            url.set_query(if query.is_empty() { None } else { Some(query) });
        }
        "hash" => {
            let fragment = value.strip_prefix('#').unwrap_or(value);
            url.set_fragment(if fragment.is_empty() { None } else { Some(fragment) });
        }
        _ => {}
    }
}

/// The bytes of U+FFFD in UTF-8.
const REPLACEMENT: &[u8] = "\u{fffd}".as_bytes();

/// The start of the first lone surrogate in `wtf8`, the WTF-8 of a JS text. The engine gives a pair as one four-byte
/// character, so a three-byte sequence `ED A0..BF xx` is a lone surrogate. `ED` is never a continuation byte.
fn lone_surrogate(wtf8: &[u8]) -> Option<usize> {
    wtf8.windows(2).position(|pair| pair[0] == 0xed && pair[1] >= 0xa0)
}

/// The UTF-8 of `wtf8` as WHATWG `TextEncoder.encode` gives it: each lone surrogate becomes U+FFFD. `first` is the
/// start of the first one.
fn well_formed(mut wtf8: &[u8], first: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(wtf8.len());
    let mut next = Some(first);
    while let Some(at) = next {
        bytes.extend_from_slice(wtf8.get(..at).unwrap_or_default());
        bytes.extend_from_slice(REPLACEMENT);
        wtf8 = wtf8.get(at + 3..).unwrap_or_default();
        next = lone_surrogate(wtf8);
    }
    bytes.extend_from_slice(wtf8);
    bytes
}

/// `native.utf8Encode(text)`: a new `ArrayBuffer` of the UTF-8 of `text`, as WHATWG `TextEncoder.encode` gives it. The
/// engine makes the WTF-8 of the text in C, and Rust replaces each lone surrogate, so no JS loop runs over the text and
/// a long text takes almost no JS time of the turn.
///
/// The memory limit of the runtime sees each large copy. The WTF-8 copy and the buffer are engine memory. For a text
/// with a lone surrogate, Rust builds the fixed bytes in a `Vec` first. A U+FFFD has the same 3 bytes as the surrogate
/// that it replaces, so the `Vec` has the size of the WTF-8. Before the `Vec` is made, a placeholder buffer of that size
/// takes engine memory, and it is freed only after the `Vec` was copied, so the limit counts the `Vec` too.
///
/// The out-of-memory error of the WTF-8 copy stays the engine's error (see [`wtf8_of`]).
fn utf8_encode<'js>(ctx: Ctx<'js>, text: JsString<'js>) -> rquickjs::Result<ArrayBuffer<'js>> {
    let wtf8 = wtf8_of(text)?;
    let Some(first) = lone_surrogate(wtf8.as_bytes()) else {
        return ArrayBuffer::new_copy(ctx, wtf8.as_bytes());
    };
    let placeholder = ArrayBuffer::new_copy(ctx.clone(), wtf8.as_bytes())?;
    let bytes = well_formed(wtf8.as_bytes(), first);
    let buffer = ArrayBuffer::new_copy(ctx, &bytes);
    drop(placeholder);
    buffer
}

/// The WTF-8 of `text`, made by the engine in C (`JS_ToCStringLen`) in engine memory, so the memory limit counts it.
///
/// When the engine has no memory for the copy, `to_cstring` gives `Error::Unknown`, but the engine's own out-of-memory
/// error is pending. `Error::Exception` keeps that error, so the call ends `OutOfMemory`; else rquickjs would throw a
/// new error that a script can catch.
fn wtf8_of(text: JsString<'_>) -> rquickjs::Result<rquickjs::CString<'_>> {
    let ctx = text.ctx().clone();
    text.to_cstring().map_err(|error| crate::error::with_cause(&ctx, error))
}

/// `native.utf8Length(text)`: the length of the WHATWG UTF-8 of `text`, the `byteLength` of `utf8Encode(text)`. It is
/// the length of the WTF-8 of the text, with no scan in Rust: a pair is one 4-byte sequence in both, and a lone surrogate is 3
/// bytes in WTF-8 and the 3 bytes of U+FFFD in UTF-8.
///
/// rquickjs 0.15 has no safe read of the code units of a string, so a count with no copy needs `unsafe`. The copy is
/// engine memory, so the memory limit counts it, and it is freed when this function returns. The copy can be 3 times
/// the text, so a size check does not call this for a text with more code units than its limit: `utf8Over` of
/// `server_module.js` refuses such a text first, with no copy.
fn utf8_length(text: JsString<'_>) -> rquickjs::Result<usize> {
    Ok(wtf8_of(text)?.len())
}

/// The bytes of the UTF-8 BOM (U+FEFF).
const BOM: &[u8] = "\u{feff}".as_bytes();

/// `native.utf8Decode(view, fatal, ignoreBOM)` of `TextDecoder.decode`, for `bytes`, the copy of the view that the
/// caller made: the UTF-8 decode of the Encoding Standard, as a JS string.
///
/// - Each maximal subpart of a bad sequence becomes one U+FFFD, and the byte after it starts the next sequence (the
///   rule of the standard). `String::from_utf8_lossy` follows this rule; the tests check it against a decoder that
///   follows the steps of the standard.
/// - With `fatal`, bytes that are not valid UTF-8 give `null`, and the JS half throws the `TypeError`.
/// - With no `ignoreBOM`, one BOM at the start is removed.
///
/// The JS string is the engine's own string (`JS_NewStringLen`), so the memory limit counts it. The copy of the view
/// and the fixed text of bytes that are not valid are Rust memory. Each one is made first, and then a placeholder
/// buffer of its size takes engine memory until the string is made. So for a short time, from when a Rust copy is made
/// to when its placeholder is made, the limit does not count that copy. When the placeholder does not fit, the call
/// ends out of memory, and the copy is freed.
pub(crate) fn utf8_decode<'js>(ctx: Ctx<'js>, bytes: &[u8], fatal: bool, ignore_bom: bool) -> rquickjs::Result<Value<'js>> {
    let input = ArrayBuffer::new_copy(ctx.clone(), bytes)?;
    let body = if ignore_bom { bytes } else { bytes.strip_prefix(BOM).unwrap_or(bytes) };
    let text = match std::str::from_utf8(body) {
        Ok(text) => JsString::from_str(ctx.clone(), text)?.into_value(),
        Err(_) if fatal => Value::new_null(ctx.clone()),
        Err(_) => {
            let fixed = String::from_utf8_lossy(body).into_owned();
            let placeholder = ArrayBuffer::new_copy(ctx.clone(), fixed.as_bytes())?;
            let text = JsString::from_str(ctx.clone(), &fixed)?.into_value();
            drop(placeholder);
            text
        }
    };
    drop(input);
    Ok(text)
}

/// Sets `native.urlParse`, `native.urlSet`, `native.formDecode`, `native.formEncode`, `native.utf8Encode` and
/// `native.utf8Length` on the object `natives` (`native.utf8Decode` needs the state of the runtime: `runtime.rs`).
///
/// - `urlParse(input, base)`: the parts `{ href, protocol, username, password, host, hostname, port, pathname, search,
///   hash, origin }`, or `null` when `input` is not a URL (`base` is a string, or `undefined`).
/// - `urlSet(href, part, value)`: the href after the setter of `part` (the href does not change when the standard ignores
///   the value).
/// - `formDecode(text)`: the flat list `[name, value, name, value, ...]` of `application/x-www-form-urlencoded` text.
/// - `formEncode(list)`: the text of such a flat list.
/// - `utf8Encode(text)`: an `ArrayBuffer` of the WHATWG UTF-8 of `text` (see [`utf8_encode`]).
/// - `utf8Length(text)`: the byte length of that UTF-8 (see [`utf8_length`]).
///
/// The four text natives grow with their input, so each one checks the budget of the call before and after
/// (`State::budgeted`, G137).
pub(crate) fn set_web_natives<'js>(ctx: &Ctx<'js>, natives: &Object<'js>, state: &Rc<State>) -> rquickjs::Result<()> {
    natives.set(
        "urlParse",
        Function::new(ctx.clone(), |ctx: Ctx<'js>, Text(input): Text, base: Value<'js>| -> rquickjs::Result<Value<'js>> {
            match parse(&input, &base)? {
                Some(url) => Ok(parts(&ctx, &url)?.into_value()),
                None => Ok(Value::new_null(ctx)),
            }
        })?,
    )?;
    natives.set(
        "urlSet",
        Function::new(ctx.clone(), |Text(href): Text, Text(part): Text, Text(value): Text| -> String {
            match Url::parse(&href) {
                Ok(mut url) if value.len() <= MAX_URL_BYTES => {
                    apply(&mut url, &part, &value);
                    url.into()
                }
                _ => href,
            }
        })?,
    )?;
    let decode = state.clone();
    natives.set(
        "formDecode",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, Text(text): Text| -> rquickjs::Result<Vec<String>> {
            decode.budgeted(&ctx, || {
                Ok(url::form_urlencoded::parse(text.as_bytes()).flat_map(|(name, value)| [name.into_owned(), value.into_owned()]).collect())
            })
        })?,
    )?;
    let encode = state.clone();
    natives.set(
        "formEncode",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, list: Vec<Text>| -> rquickjs::Result<String> {
            encode.budgeted(&ctx, || {
                let mut serializer = url::form_urlencoded::Serializer::new(String::new());
                let (pairs, _) = list.as_chunks::<2>();
                for [Text(name), Text(value)] in pairs {
                    serializer.append_pair(name, value);
                }
                Ok(serializer.finish())
            })
        })?,
    )?;
    let bytes = state.clone();
    natives.set(
        "utf8Encode",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, text: JsString<'js>| -> rquickjs::Result<ArrayBuffer<'js>> {
            bytes.budgeted(&ctx, || utf8_encode(ctx.clone(), text))
        })?,
    )?;
    let length = state.clone();
    natives.set(
        "utf8Length",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, text: JsString<'js>| -> rquickjs::Result<usize> {
            length.budgeted(&ctx, || utf8_length(text))
        })?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{port_of, split_host};

    #[test]
    fn a_host_setter_text_splits_into_name_and_port() {
        assert_eq!(split_host("a.example:81"), ("a.example", Some("81")));
        assert_eq!(split_host("a.example"), ("a.example", None));
        assert_eq!(split_host("[::1]:8080"), ("[::1]", Some("8080")));
        assert_eq!(split_host("[::1]"), ("[::1]", None));
    }

    #[test]
    fn a_port_setter_text_keeps_its_leading_digits() {
        assert_eq!(port_of("8080abc"), Some(8080));
        assert_eq!(port_of("abc"), None);
        assert_eq!(port_of("70000"), None);
    }
}
