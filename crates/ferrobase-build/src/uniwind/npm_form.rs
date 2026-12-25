//! The Lightning CSS AST in the form of uniwind's `lightningcss` npm package.
//!
//! uniwind's native style compiler (`compileNativeCSS`) reads the AST that its own `lightningcss` npm package
//! (1.30.1, the Rust crate 1.0.0-alpha.67) gives a JS visitor. The build parses with the crate 1.0.0-alpha.72, and
//! the serde form of that crate, written as JSON, differs from the npm form in four ways. This module writes the
//! crate's AST as JSON with four corrections:
//!
//! 1. **White space in token lists.** alpha.67's `TokenList::parse_into` drops white space after a delimiter,
//!    lets a `,` or a delimiter token take the place of a white space before it, and writes every other white space
//!    or comment as one `" "`. alpha.72 keeps white space as written. The rule is applied to each list of
//!    `TokenOrValue` that is not under a key that starts with `selector`.
//! 2. **`f32` numbers.** The npm package gives an `f32` to JS as a double (`-0.025` is `-0.02500000037252903`); the
//!    number is widened to `f64` before it is written.
//! 3. **Infinity.** `calc(infinity * 1px)` is an infinite number, which the npm package gives as `Infinity` and
//!    plain JSON cannot hold; it is written `1e+999`, which `JSON.parse` reads as `Infinity`.
//! 4. **NaN.** A colour component `none` (`oklch(55.6% 0 none)` of Tailwind's neutral colours) is a NaN, which the
//!    npm package gives as `NaN` and JSON writes as `null`. It is written as the string `"\u0000NaN"`, which the
//!    `lightningcss` shim turns back into NaN.
//!
//! 5. **Shapes of 1.0.0-alpha.72 that 1.30.1 does not have** (the differences of the two npm packages'
//!    `node/ast.d.ts`; npm 1.33.0 is the crate 1.0.0-alpha.72): `shapes` converts each to the form that 1.30.1 gives,
//!    or refuses it with an error that names it.
//!
//! The corpus test (`tests/css_ast.rs`) compares the result with the npm package on all of Tailwind's utilities and
//! on one rule for each shape of correction 5. A node that the conversion does not know (a token kind, a number type,
//! bytes) is an error that names it, never a silent copy of the crate's form: a silent difference gives wrong styles
//! on a device.
use std::borrow::Cow;

use lightningcss::stylesheet::{ParserOptions, StyleSheet};
use serde_content::{Data, Number, Struct, Value};

mod shapes;

/// Why a stylesheet has no npm form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NpmFormError {
    /// Lightning CSS cannot parse the stylesheet (the npm package throws for it too): its message.
    Parse(String),
    /// The AST has a node that the conversion does not know.
    Unknown(String),
    /// The AST has a shape of 1.0.0-alpha.72 that 1.30.1 rejects or gives in a form that the AST no longer holds.
    Unsupported(String),
}

impl std::fmt::Display for NpmFormError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse(message) => f.write_str(message),
            Self::Unknown(node) => write!(f, "the CSS AST has {node}, which the npm form of Lightning CSS's AST does not cover"),
            Self::Unsupported(node) => write!(
                f,
                "the CSS has {node}, which uniwind's Lightning CSS (npm 1.30.1) does not read, so uniwind's native styles \
                 cannot be made from it (uniwind with Metro fails on it too); move the rule into a CSS file that only the \
                 web build loads"
            ),
        }
    }
}

/// The JSON text that stands for NaN: a string that no CSS text can hold (the CSS parser replaces U+0000), which the
/// `lightningcss` shim (`uniwind/lightningcss.js`) reads back as NaN.
const NAN_JSON: &str = "\"\\u0000NaN\"";

/// The token kinds (`Token`'s `type`) of Lightning CSS, all of which the npm package's version has too.
const TOKEN_KINDS: &[&str] = &[
    "ident",
    "at-keyword",
    "hash",
    "id-hash",
    "string",
    "unquoted-url",
    "delim",
    "number",
    "percentage",
    "dimension",
    "white-space",
    "comment",
    "colon",
    "semicolon",
    "comma",
    "include-match",
    "dash-match",
    "prefix-match",
    "suffix-match",
    "substring-match",
    "cdo",
    "cdc",
    "function",
    "parenthesis-block",
    "square-bracket-block",
    "curly-bracket-block",
    "bad-url",
    "bad-string",
    "close-parenthesis",
    "close-square-bracket",
    "close-curly-bracket",
];

/// The kinds of a token list's item (`TokenOrValue`'s `type`) other than `token`.
const VALUE_KINDS: &[&str] = &[
    "color",
    "unresolved-color",
    "url",
    "var",
    "env",
    "function",
    "length",
    "angle",
    "time",
    "resolution",
    "dashed-ident",
    "animation-name",
];

/// The AST of `code` as JSON in the npm form, or a message: Lightning CSS's error, or the node that the conversion
/// does not know.
///
/// # Errors
///
/// As [`npm_form`].
pub(crate) fn parse_css_npm_form(code: &str) -> Result<String, String> {
    npm_form(code).map_err(|error| error.to_string())
}

/// The AST of `code` as JSON in the npm form, parsed as uniwind's native compiler parses (`tailwind.css`, the
/// default options).
///
/// # Errors
///
/// `NpmFormError::Parse` when Lightning CSS cannot parse `code`, `NpmFormError::Unknown` for a node that the
/// conversion does not know, `NpmFormError::Unsupported` for a shape that 1.30.1 cannot give.
pub(crate) fn npm_form(code: &str) -> Result<String, NpmFormError> {
    let options = ParserOptions { filename: "tailwind.css".into(), ..ParserOptions::default() };
    let sheet = StyleSheet::parse(code, options).map_err(|error| NpmFormError::Parse(error.to_string()))?;
    let mut value = serde::Serialize::serialize(&sheet, serde_content::Serializer::new())
        .map_err(|error| NpmFormError::Unknown(format!("a value that serde cannot serialize ({error})")))?
        .into_owned();
    normalize_token_lists(&mut value, false)?;
    let mut out = String::with_capacity(code.len() * 8);
    write_json(&value, &mut out)?;
    // The workspace's serde_json keeps each number's digits (`arbitrary_precision`) and writes an exponent with its
    // sign: `1e999` becomes `1e+999`, which `JSON.parse` also reads as Infinity.
    let mut json: serde_json::Value =
        ferrobase_json::from_str(&out).map_err(|error| NpmFormError::Unknown(format!("JSON that does not read back ({error})")))?;
    shapes::to_1_30(&mut json)?;
    serde_json::to_string(&json).map_err(|error| NpmFormError::Unknown(format!("JSON that does not write ({error})")))
}

/// The selectors of the first style rule in `rule` (a rule of the AST as JSON, the rule itself or one nested in it), as
/// CSS text: the name of a rule in an error.
pub(crate) fn rule_label(rule: &serde_json::Value) -> Option<String> {
    match rule {
        serde_json::Value::Object(object) => shapes::style_rule_label(object).or_else(|| object.values().find_map(rule_label)),
        serde_json::Value::Array(items) => items.iter().find_map(rule_label),
        _ => None,
    }
}

/// `value` (the crate's AST) as JSON in the crate's form, with the numbers of the npm form: an `f32` widened to the
/// double that JavaScript gets, infinity `1e999`, NaN the shim's mark. The web visitor's input
/// (`uniwind/entry.js` reads the mark).
///
/// # Errors
///
/// `NpmFormError::Unknown` for a value that the JSON writer does not know.
pub(crate) fn marked_json(value: &impl serde::Serialize) -> Result<String, NpmFormError> {
    let value = serde::Serialize::serialize(value, serde_content::Serializer::new())
        .map_err(|error| NpmFormError::Unknown(format!("a value that serde cannot serialize ({error})")))?;
    let mut out = String::new();
    write_json(&value, &mut out)?;
    Ok(out)
}

/// A JSON string of `text`.
fn write_string(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A double as JSON, as the npm package gives it to JS: infinity is `1e999` (read as `Infinity`).
fn write_float(x: f64, out: &mut String) -> Result<(), NpmFormError> {
    if x.is_nan() {
        // JSON has no NaN, and `null` is another value in uniwind's code (`h * 1` is 0, not NaN).
        out.push_str(NAN_JSON);
    } else if x.is_infinite() {
        out.push_str(if x > 0.0 { "1e999" } else { "-1e999" });
    } else {
        // Debug prints the shortest text that reads back as the same double.
        out.push_str(&format!("{x:?}"));
    }
    Ok(())
}

fn write_number(number: &Number, out: &mut String) -> Result<(), NpmFormError> {
    match number {
        Number::F32(x) => return write_float(f64::from(*x), out),
        Number::F64(x) => return write_float(*x, out),
        Number::I8(x) => out.push_str(&x.to_string()),
        Number::U8(x) => out.push_str(&x.to_string()),
        Number::I16(x) => out.push_str(&x.to_string()),
        Number::U16(x) => out.push_str(&x.to_string()),
        Number::I32(x) => out.push_str(&x.to_string()),
        Number::U32(x) => out.push_str(&x.to_string()),
        Number::I64(x) => out.push_str(&x.to_string()),
        Number::U64(x) => out.push_str(&x.to_string()),
        other => return Err(NpmFormError::Unknown(format!("a number of the type {other:?}"))),
    }
    Ok(())
}

fn write_fields(fields: &[(Cow<'static, str>, Value<'_>)], out: &mut String) -> Result<(), NpmFormError> {
    out.push('{');
    for (i, (key, value)) in fields.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_string(key, out);
        out.push(':');
        write_json(value, out)?;
    }
    out.push('}');
    Ok(())
}

fn write_seq(items: &[Value<'_>], out: &mut String) -> Result<(), NpmFormError> {
    out.push('[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_json(item, out)?;
    }
    out.push(']');
    Ok(())
}

/// A map key as a JSON key: a string, a character or an integer (as serde_json writes them).
fn write_key(key: &Value<'_>, out: &mut String) -> Result<(), NpmFormError> {
    match key {
        Value::String(s) => write_string(s, out),
        Value::Char(c) => write_string(&c.to_string(), out),
        Value::Number(n) if !matches!(n, Number::F32(_) | Number::F64(_)) => {
            let mut text = String::new();
            write_number(n, &mut text)?;
            write_string(&text, out);
        }
        other => return Err(NpmFormError::Unknown(format!("a map key that is no string ({other:?})"))),
    }
    Ok(())
}

/// The JSON of a serde value, as serde_json writes it, with the number corrections of the module.
fn write_json(value: &Value<'_>, out: &mut String) -> Result<(), NpmFormError> {
    match value {
        Value::Unit | Value::Option(None) => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => write_number(n, out)?,
        Value::Char(c) => write_string(&c.to_string(), out),
        Value::String(s) => write_string(s, out),
        Value::Bytes(_) => return Err(NpmFormError::Unknown("a byte string".into())),
        Value::Seq(items) | Value::Tuple(items) => write_seq(items, out)?,
        Value::Map(entries) => {
            out.push('{');
            for (i, (key, value)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_key(key, out)?;
                out.push(':');
                write_json(value, out)?;
            }
            out.push('}');
        }
        Value::Option(Some(inner)) => write_json(inner, out)?,
        Value::Struct(s) => match &s.data {
            Data::Unit => out.push_str("null"),
            Data::NewType { value } => write_json(value, out)?,
            Data::Tuple { values } => write_seq(values, out)?,
            Data::Struct { fields } => write_fields(fields, out)?,
        },
        Value::Enum(e) => {
            if matches!(e.data, Data::Unit) {
                write_string(&e.variant, out);
                return Ok(());
            }
            // serde's external tagging: `{"<variant>": <data>}`.
            out.push('{');
            write_string(&e.variant, out);
            out.push(':');
            match &e.data {
                Data::Unit => {}
                Data::NewType { value } => write_json(value, out)?,
                Data::Tuple { values } => write_seq(values, out)?,
                Data::Struct { fields } => write_fields(fields, out)?,
            }
            out.push('}');
        }
    }
    Ok(())
}

/// A field of a tagged struct (`type`, `value`, ...) of the serde form.
fn field<'v, 'a>(value: &'v Value<'a>, name: &str) -> Option<&'v Value<'a>> {
    match value {
        Value::Struct(s) => match &s.data {
            Data::Struct { fields } => fields.iter().find(|(k, _)| k == name).map(|(_, v)| v),
            // serde's adjacently tagged form wraps a newtype variant's value in a newtype struct.
            Data::NewType { value } => field(value, name),
            Data::Unit | Data::Tuple { .. } => None,
        },
        Value::Map(entries) => entries.iter().find(|(k, _)| matches!(k, Value::String(s) if s == name)).map(|(_, v)| v),
        _ => None,
    }
}

/// The `type` of a tagged node.
fn tag(value: &Value<'_>) -> Option<String> {
    match field(value, "type") {
        Some(Value::String(s)) => Some(s.to_string()),
        // The tag of serde's adjacently tagged form is a unit variant.
        Some(Value::Enum(e)) => Some(e.variant.to_string()),
        _ => None,
    }
}

/// The kind of a `TokenOrValue` item for the white-space rule of Lightning CSS 1.0.0-alpha.67.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Space,
    Open,
    Close,
    /// After it, white space is dropped (`var()`, `env()`, a function, an unresolved colour).
    DelimValue,
    /// A `,` or a delimiter token: it also takes the place of a white space before it.
    DelimToken,
    Other,
}

fn kind(item: &Value<'_>) -> Result<Kind, NpmFormError> {
    let Some(item_kind) = tag(item) else { return Err(NpmFormError::Unknown("a token list item without a type".into())) };
    if item_kind != "token" {
        return match item_kind.as_str() {
            "var" | "env" | "function" | "unresolved-color" => Ok(Kind::DelimValue),
            known if VALUE_KINDS.contains(&known) => Ok(Kind::Other),
            unknown => Err(NpmFormError::Unknown(format!("a token list item of the kind {unknown:?}"))),
        };
    }
    let token = field(item, "value").and_then(tag);
    Ok(match token.as_deref() {
        Some("white-space" | "comment") => Kind::Space,
        Some("parenthesis-block" | "square-bracket-block" | "curly-bracket-block") => Kind::Open,
        Some("close-parenthesis" | "close-square-bracket" | "close-curly-bracket") => Kind::Close,
        Some("delim" | "comma") => Kind::DelimToken,
        Some(known) if TOKEN_KINDS.contains(&known) => Kind::Other,
        Some(unknown) => return Err(NpmFormError::Unknown(format!("a token of the kind {unknown:?}"))),
        None => return Err(NpmFormError::Unknown("a token without a type".into())),
    })
}

/// The white-space token that alpha.67 writes: `{"type": "token", "value": {"type": "white-space", "value": " "}}`.
fn space() -> Value<'static> {
    let token = Value::Struct(Box::new(Struct {
        name: "Token".into(),
        data: Data::Struct {
            fields: vec![("type".into(), Value::String("white-space".into())), ("value".into(), Value::String(" ".into()))],
        },
    }));
    Value::Struct(Box::new(Struct {
        name: "TokenOrValue".into(),
        data: Data::Struct { fields: vec![("type".into(), Value::String("token".into())), ("value".into(), token)] },
    }))
}

/// alpha.67's form of a token list of alpha.72 (which both trim at the ends). A block's contents restart the rule;
/// a block counts as a delimiter after its end.
fn normalize_list(items: Vec<Value<'static>>) -> Result<Vec<Value<'static>>, NpmFormError> {
    let mut out: Vec<Value<'static>> = Vec::with_capacity(items.len());
    let (mut last_delim, mut last_space) = (false, false);
    let mut iter = items.into_iter();
    while let Some(item) = iter.next() {
        match kind(&item)? {
            Kind::Space => {
                if !last_delim {
                    out.push(space());
                    last_space = true;
                }
            }
            Kind::Open => {
                out.push(item);
                let mut depth = 0_usize;
                let mut inner = Vec::new();
                let mut close = None;
                for next in iter.by_ref() {
                    match kind(&next)? {
                        Kind::Open => depth += 1,
                        Kind::Close if depth == 0 => {
                            close = Some(next);
                            break;
                        }
                        Kind::Close => depth -= 1,
                        Kind::Space | Kind::DelimValue | Kind::DelimToken | Kind::Other => {}
                    }
                    inner.push(next);
                }
                if close.is_none() {
                    return Err(NpmFormError::Unknown("a block token without its closing token".into()));
                }
                out.extend(normalize_list(inner)?);
                out.extend(close);
                (last_delim, last_space) = (true, false);
            }
            Kind::DelimValue => {
                out.push(item);
                (last_delim, last_space) = (true, false);
            }
            Kind::DelimToken => {
                match out.last_mut() {
                    Some(last) if last_space => *last = item,
                    _ => out.push(item),
                }
                (last_delim, last_space) = (true, false);
            }
            Kind::Close | Kind::Other => {
                out.push(item);
                (last_delim, last_space) = (false, false);
            }
        }
    }
    Ok(out)
}

fn is_token_or_value(value: &Value<'_>) -> bool {
    matches!(value, Value::Struct(s) if s.name == "TokenOrValue")
}

/// Applies `normalize_list` to each token list (a list of `TokenOrValue`) of the AST, except in selectors (their
/// raw arguments keep their white space in both versions).
fn normalize_token_lists(value: &mut Value<'static>, in_selector: bool) -> Result<(), NpmFormError> {
    match value {
        Value::Seq(items) => {
            for item in items.iter_mut() {
                normalize_token_lists(item, in_selector)?;
            }
            let tokens = items.iter().filter(|item| is_token_or_value(item)).count();
            if tokens > 0 && tokens < items.len() {
                return Err(NpmFormError::Unknown("a list that mixes tokens and other nodes".into()));
            }
            if tokens > 0 && !in_selector {
                *items = normalize_list(std::mem::take(items))?;
            }
        }
        Value::Tuple(items) => {
            for item in items {
                normalize_token_lists(item, in_selector)?;
            }
        }
        Value::Map(entries) => {
            for (key, item) in entries.iter_mut() {
                let selector = in_selector || matches!(key, Value::String(s) if s.starts_with("selector"));
                normalize_token_lists(item, selector)?;
            }
        }
        Value::Option(Some(inner)) => normalize_token_lists(inner, in_selector)?,
        Value::Struct(s) => normalize_data(&mut s.data, in_selector, true)?,
        Value::Enum(e) => normalize_data(&mut e.data, in_selector, false)?,
        Value::Unit | Value::Bool(_) | Value::Number(_) | Value::Char(_) | Value::String(_) | Value::Bytes(_) | Value::Option(None) => {}
    }
    Ok(())
}

/// `normalize_token_lists` in the data of a struct or an enum variant; a struct's field whose name starts with
/// `selector` holds a selector.
fn normalize_data(data: &mut Data<'static>, in_selector: bool, fields_name_selectors: bool) -> Result<(), NpmFormError> {
    match data {
        Data::Unit => {}
        Data::NewType { value } => normalize_token_lists(value, in_selector)?,
        Data::Tuple { values } => {
            for value in values {
                normalize_token_lists(value, in_selector)?;
            }
        }
        Data::Struct { fields } => {
            for (key, item) in fields.iter_mut() {
                normalize_token_lists(item, in_selector || (fields_name_selectors && key.starts_with("selector")))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(kind: &'static str) -> Value<'static> {
        let token = Value::Struct(Box::new(Struct {
            name: "Token".into(),
            data: Data::Struct { fields: vec![("type".into(), Value::String(kind.into()))] },
        }));
        Value::Struct(Box::new(Struct {
            name: "TokenOrValue".into(),
            data: Data::Struct { fields: vec![("type".into(), Value::String("token".into())), ("value".into(), token)] },
        }))
    }

    fn item(kind: &'static str) -> Value<'static> {
        Value::Struct(Box::new(Struct {
            name: "TokenOrValue".into(),
            data: Data::Struct { fields: vec![("type".into(), Value::String(kind.into()))] },
        }))
    }

    #[test]
    fn an_unknown_token_or_item_kind_is_an_error_that_names_it() {
        let error = normalize_list(vec![token("ident"), token("brand-new-token")]).unwrap_err();
        assert_eq!(error, NpmFormError::Unknown("a token of the kind \"brand-new-token\"".into()));
        assert!(error.to_string().contains("brand-new-token"), "{error}");
        let error = normalize_list(vec![item("brand-new-value")]).unwrap_err();
        assert!(error.to_string().contains("\"brand-new-value\""), "{error}");
        // Every known kind passes.
        let known: Vec<_> = TOKEN_KINDS.iter().filter(|k| !k.ends_with("-block") && !k.starts_with("close-")).map(|k| token(k)).collect();
        assert!(normalize_list(known).is_ok());
        assert!(normalize_list(VALUE_KINDS.iter().map(|k| item(k)).collect()).is_ok());
    }

    #[test]
    fn a_list_that_mixes_tokens_and_other_nodes_is_an_error() {
        let mut value = Value::Seq(vec![token("ident"), Value::String("x".into())]);
        assert!(normalize_token_lists(&mut value, false).unwrap_err().to_string().contains("mixes"));
    }

    #[test]
    fn bytes_are_an_error_infinity_is_1e999_and_nan_is_the_shims_mark() {
        let mut out = String::new();
        assert!(write_json(&Value::Bytes(Cow::Borrowed(b"x")), &mut out).unwrap_err().to_string().contains("byte"));
        let mut out = String::new();
        let numbers = [Number::F32(f32::INFINITY), Number::F64(f64::NEG_INFINITY), Number::F32(f32::NAN), Number::F32(-0.025)];
        write_json(&Value::Seq(numbers.into_iter().map(Value::Number).collect()), &mut out).unwrap();
        assert_eq!(out, r#"[1e999,-1e999,"\u0000NaN",-0.02500000037252903]"#);
        // The shim's mark is what JSON.stringify writes for the string "\0NaN".
        assert_eq!(serde_json::from_str::<Vec<serde_json::Value>>(&out.replace("1e999", "0")).unwrap()[2], "\0NaN");
    }

    /// The text of `x` in the npm form: `write_float`, then the read and write of the shapes pass.
    fn final_text(x: f64) -> String {
        let mut out = String::new();
        write_float(x, &mut out).unwrap();
        serde_json::to_string(&serde_json::from_str::<serde_json::Value>(&out).unwrap()).unwrap()
    }

    #[test]
    fn number_texts_read_as_the_doubles_that_the_npm_package_gives() {
        // (double, the npm form's text, the text of JavaScript's JSON.stringify for the npm package's double).
        for (x, ours, js) in [
            (1e-7, "1e-7", "1e-7"),
            (1e21, "1e+21", "1e+21"),
            (f64::from(f32::MAX), "3.4028234663852886e+38", "3.4028234663852886e+38"),
            (f64::from(-0.025_f32), "-0.02500000037252903", "-0.02500000037252903"),
            (2.0, "2.0", "2"),
            (f64::INFINITY, "1e+999", "null"),
        ] {
            assert_eq!(final_text(x), ours, "{x:?}");
            // Both texts read back as the same double (JSON.stringify writes Infinity as null: no comparison).
            if js != "null" {
                assert_eq!(ours.parse::<f64>().unwrap().to_bits(), js.parse::<f64>().unwrap().to_bits(), "{x:?}");
            }
        }
        // Negative zero: the npm package gives the visitor -0, and JSON.stringify writes it as `0`, which loses the
        // sign. The npm form writes `-0.0`, which JSON.parse reads as -0: the visitor gets the npm package's value.
        let text = final_text(-0.0);
        assert_eq!(text, "-0.0");
        assert!(text.parse::<f64>().unwrap().is_sign_negative());
    }

    #[test]
    fn strings_are_escaped_as_json() {
        let mut out = String::new();
        write_string("a\"b\\c\nd\u{1}é", &mut out);
        assert_eq!(serde_json::from_str::<String>(&out).unwrap(), "a\"b\\c\nd\u{1}é");
    }
}
