//! `convert` of server code (plan 2d-4, Task 6; rulings 12, 14 and 17): the side requests `convert.file`, `convert.read`,
//! `convert.write` and `convert.text`, which hand one conversion to the convert service of the pool.
//!
//! The JS half (`web/convert.js`) sends the options as primitive fields of an object with no prototype and the input as
//! the one buffer of the request. `convert.write` sends the model as JSON text in a field and the source file, when it
//! is given, as the buffer: no request carries two buffers (fact B6). This half reads each field again and trusts none:
//! the format names, the sizes and the model are checked here, on the bytes that arrived. No input byte goes into a log
//! line, an error message or a `Debug` text.
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use ::bytes::Bytes;
use serde_json::{Value, json};

use crate::side::{SideContext, SideKind, Taken, error_message, unavailable_here};

/// The most bytes of an input file, of a source file and of the JSON text of a model. It is the input limit of the
/// worker pipe (`ferrobase_convert::frame::MAX_INPUT_BYTES`); the binary checks that the two are equal.
pub const MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;

/// The longest format name, in bytes.
const MAX_FORMAT_BYTES: usize = 16;

/// The fixed message of `unsupported_format`: a format name that is not a name of a format is refused with it, as the
/// service refuses a format that it does not know.
pub const UNSUPPORTED_MESSAGE: &str = "the format, or the pair of formats, is not supported";

/// One conversion of server code. Each format name is 1 to 16 ASCII lower-case letters. `Debug` prints the kind, the
/// formats and the sizes only: no input byte and no part of the model.
#[derive(Clone, PartialEq)]
pub enum ConvertCall {
    /// `convert.file`: the file `bytes` of the format `from`, as a file of the format `to`.
    File {
        /// The format of the input.
        from: String,
        /// The format of the output.
        to: String,
        /// The input file: at most `MAX_INPUT_BYTES`.
        bytes: Vec<u8>,
    },
    /// `convert.read`: the model of the file `bytes` of the format `format`.
    Read {
        /// The format of the input (`docx` or `xlsx`; the service refuses another).
        format: String,
        /// The input file: at most `MAX_INPUT_BYTES`.
        bytes: Vec<u8>,
    },
    /// `convert.write`: the model `model` as a file of the format `format`, written into `source` when it is given.
    Write {
        /// The format of the output (`docx` or `xlsx`; the service refuses another).
        format: String,
        /// The model: a JSON value whose text is at most `MAX_INPUT_BYTES`.
        model: Value,
        /// The source file: at most `MAX_INPUT_BYTES`.
        source: Option<Vec<u8>>,
    },
    /// `convert.text`: the text of the file `bytes` of the format `format`.
    Text {
        /// The format of the input.
        format: String,
        /// The input file: at most `MAX_INPUT_BYTES`.
        bytes: Vec<u8>,
    },
}

impl fmt::Debug for ConvertCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConvertCall::File { from, to, bytes } => {
                f.debug_struct("ConvertCall::File").field("from", from).field("to", to).field("bytes", &bytes.len()).finish()
            }
            ConvertCall::Read { format, bytes } => {
                f.debug_struct("ConvertCall::Read").field("format", format).field("bytes", &bytes.len()).finish()
            }
            ConvertCall::Write { format, source, .. } => f
                .debug_struct("ConvertCall::Write")
                .field("format", format)
                .field("source", &source.as_ref().map(Vec::len))
                .finish_non_exhaustive(),
            ConvertCall::Text { format, bytes } => {
                f.debug_struct("ConvertCall::Text").field("format", format).field("bytes", &bytes.len()).finish()
            }
        }
    }
}

/// The answer of a conversion: the output file (`file`, `write`), the model (`read`) or the text (`text`), and the parts
/// of the document that the output does not keep, as (`target`, `message`). `Debug` prints the sizes only.
#[derive(Clone, PartialEq, Default)]
pub struct ConvertReply {
    /// The output file of `file` and `write`.
    pub bytes: Option<Vec<u8>>,
    /// The model of `read`.
    pub model: Option<Value>,
    /// The text of `text`.
    pub text: Option<String>,
    /// The degradations, as (`target`, `message`).
    pub warnings: Vec<(String, String)>,
}

impl fmt::Debug for ConvertReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConvertReply")
            .field("bytes", &self.bytes.as_ref().map(Vec::len))
            .field("model", &self.model.is_some())
            .field("text", &self.text.as_ref().map(String::len))
            .field("warnings", &self.warnings.len())
            .finish()
    }
}

/// The work of one conversion: the reply, or the (code, message) of the failure that server code sees
/// (`convert_failed`, `unsupported_format` or `server_busy`). The message holds no input byte and no worker text.
pub type ConvertFuture = Pin<Box<dyn Future<Output = Result<ConvertReply, (&'static str, String)>> + Send + 'static>>;

/// The convert service of server code; the binary gives it (`AppConvertService`).
pub trait AppConvert: Send + Sync {
    /// Runs one conversion.
    fn convert(&self, call: ConvertCall) -> ConvertFuture;
}

/// A request that passed the checks that need no service: the work that answers it, with the text and the buffer of the
/// answer.
pub(crate) type Work = Pin<Box<dyn Future<Output = (String, Option<Bytes>)> + Send>>;

fn invalid(message: &str) -> String {
    error_message("invalid_request", message)
}

fn unsupported() -> String {
    error_message("unsupported_format", UNSUPPORTED_MESSAGE)
}

/// The refusal of `what` (the input, the source or the model) over `limit` bytes: `convert_failed`, as the service
/// refuses it.
fn too_large(what: &str, limit: u64) -> String {
    error_message("convert_failed", &format!("{what} is over the limit of {limit} bytes"))
}

/// A format name: 1 to 16 ASCII lower-case letters.
fn is_format_name(name: &str) -> bool {
    (1..=MAX_FORMAT_BYTES).contains(&name.len()) && name.bytes().all(|byte| byte.is_ascii_lowercase())
}

/// The deepest nesting of arrays and objects in the JSON text of a model: the limit of a convert model, not of other
/// values (the general limit of the runtime is lower). A docx with 64 nested tables, the most that omnidoc reads, has a
/// model of 457 levels. It is `ferrobase_convert::model_depth::MAX_MODEL_DEPTH` and `MAX_MODEL_DEPTH` of
/// `web/convert.js`; the binary checks that the Rust two are equal.
pub const MAX_MODEL_DEPTH: usize = 512;

/// True when the arrays and objects of the JSON text `text` nest at most `limit` deep: the scan of
/// `ferrobase_convert::model_depth::depth_within` (this crate does not link the converter). It counts `[` and `{` against
/// `]` and `}` outside strings, and skips the character after each `\` in a string. It allocates nothing and cannot
/// panic; the parse after it checks the rest of the text.
fn depth_within(text: &[u8], limit: usize) -> bool {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for &byte in text {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'[' | b'{' => {
                depth += 1;
                if depth > limit {
                    return false;
                }
            }
            // A closer with no opener is not JSON; the parse refuses it. It never makes room for more openers.
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    true
}

/// The model of the JSON text `text`, nested at most `MAX_MODEL_DEPTH` levels. The scan bounds the depth before the
/// parse, so the parse runs with no recursion limit (a docx model nests deeper than the 128 levels of serde_json).
fn parse_model(text: &str) -> Result<Value, String> {
    if !depth_within(text.as_bytes(), MAX_MODEL_DEPTH) {
        return Err(invalid(&format!("the model is nested deeper than {MAX_MODEL_DEPTH} levels")));
    }
    let not_json = |_| invalid("model is the well-formed JSON text of one value");
    let mut deserializer = serde_json::Deserializer::from_str(text);
    deserializer.disable_recursion_limit();
    let model = serde::Deserialize::deserialize(&mut deserializer).map_err(not_json)?;
    deserializer.end().map_err(not_json)?;
    Ok(model)
}

/// True when `len` bytes are within `limit` bytes.
fn within_limit(len: usize, limit: u64) -> bool {
    u64::try_from(len).is_ok_and(|len| len <= limit)
}

/// The format name `field` of the request. A text that is not a format name is `unsupported_format` with the fixed
/// message; a missing field or a value that is not a text is `invalid_request`.
fn format_field(json: &serde_json::Map<String, Value>, field: &str) -> Result<String, String> {
    match json.get(field) {
        Some(Value::String(name)) if is_format_name(name) => Ok(name.clone()),
        Some(Value::String(_)) => Err(unsupported()),
        None | Some(Value::Null) => Err(invalid(&format!("{field} is required"))),
        Some(_) => Err(invalid(&format!("{field} is a text"))),
    }
}

/// The bytes of the buffer of the request, at most `limit`: no buffer is a file of no bytes.
fn input(bytes: Option<Bytes>, what: &str, limit: u64) -> Result<Vec<u8>, String> {
    let bytes = bytes.unwrap_or_default();
    if !within_limit(bytes.len(), limit) {
        return Err(too_large(what, limit));
    }
    Ok(Vec::from(bytes))
}

/// The model and the source of `convert.write`, each at most `limit`: the model is the JSON text of the field `model`, and
/// the source, when `source` is true, is the buffer of the request.
fn write_parts(json: &serde_json::Map<String, Value>, bytes: Option<Bytes>, limit: u64) -> Result<(Value, Option<Vec<u8>>), String> {
    let model = match json.get("model") {
        Some(Value::String(text)) => text,
        None | Some(Value::Null) => return Err(invalid("model is required")),
        Some(_) => return Err(invalid("model is the JSON text of the model")),
    };
    if !within_limit(model.len(), limit) {
        return Err(too_large("the model", limit));
    }
    let model = parse_model(model)?;
    let source = match json.get("source") {
        Some(Value::Bool(true)) => Some(input(bytes, "the source", limit)?),
        Some(Value::Bool(false)) if bytes.as_ref().is_none_or(Bytes::is_empty) => None,
        Some(Value::Bool(false)) => return Err(invalid("a buffer goes with a request whose source is true")),
        _ => return Err(invalid("source is a boolean")),
    };
    Ok((model, source))
}

/// Reads the request `text` of the kind `kind` and its buffer `bytes` again, and trusts none of it. Each input, source and
/// model text is at most `limit` bytes (`MAX_INPUT_BYTES`; a unit test gives a small one).
fn read_call(kind: SideKind, text: &str, bytes: Option<Bytes>, limit: u64) -> Result<ConvertCall, String> {
    let Some(Value::Object(json)) = serde_json::from_str::<Value>(text).ok() else {
        return Err(invalid("a convert request is a JSON object"));
    };
    match kind {
        SideKind::ConvertFile => {
            let from = format_field(&json, "from")?;
            let to = format_field(&json, "to")?;
            Ok(ConvertCall::File { from, to, bytes: input(bytes, "the input", limit)? })
        }
        SideKind::ConvertRead => Ok(ConvertCall::Read { format: format_field(&json, "format")?, bytes: input(bytes, "the input", limit)? }),
        SideKind::ConvertWrite => {
            let format = format_field(&json, "format")?;
            let (model, source) = write_parts(&json, bytes, limit)?;
            Ok(ConvertCall::Write { format, model, source })
        }
        SideKind::ConvertText => Ok(ConvertCall::Text { format: format_field(&json, "format")?, bytes: input(bytes, "the input", limit)? }),
        other => Err(unavailable_here(format!("{} is not a convert request", other.name()))),
    }
}

/// The answer of a conversion: `file` and `write` give the output as the buffer of the answer; `read` gives the model
/// and `text` the text in the JSON text.
fn reply_answer(kind: SideKind, reply: ConvertReply) -> (String, Option<Bytes>) {
    let warnings: Vec<Value> =
        reply.warnings.into_iter().map(|(target, message)| json!({ "target": target, "message": message })).collect();
    match kind {
        SideKind::ConvertRead => (json!({ "model": reply.model.unwrap_or(Value::Null), "warnings": warnings }).to_string(), None),
        SideKind::ConvertText => (json!({ "text": reply.text.unwrap_or_default(), "warnings": warnings }).to_string(), None),
        _ => (json!({ "warnings": warnings }).to_string(), Some(Bytes::from(reply.bytes.unwrap_or_default()))),
    }
}

/// Checks the request `text` of the kind `kind` and its buffer `bytes`, and gives the work that answers it, or the
/// answer of a refusal.
pub(crate) fn prepare(kind: SideKind, text: &str, bytes: Option<Bytes>, context: &SideContext, taken: Taken) -> Result<Work, String> {
    let Some(convert) = context.convert.clone() else { return Err(unavailable_here("convert needs a server".to_string())) };
    let call = read_call(kind, text, bytes, MAX_INPUT_BYTES)?;
    // A call has as many conversions in flight as it has fetches (the same permits, taken when the JS made the request): a
    // conversion can wait for a place of the service, so one past the cap is refused at once, and its input is not parked
    // in Rust outside the memory limit of the call.
    let permit = taken.ok_or_else(|| {
        error_message(
            "limit_exceeded",
            "a call has too many conversions, mails or fetches in flight: wait for one to end before the next conversion",
        )
    })?;
    Ok(Box::pin(async move {
        let _held = permit;
        match convert.convert(call).await {
            Ok(reply) => reply_answer(kind, reply),
            Err((code, message)) => (error_message(code, &message), None),
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_format_name_is_1_to_16_lower_case_letters() {
        for good in ["a", "pdf", "docx", "abcdefghijklmnop"] {
            assert!(is_format_name(good), "{good}");
        }
        for bad in ["", "abcdefghijklmnopq", "PDF", "pdf1", "p-df", "p df", "d\u{f6}cx", "\u{0}"] {
            assert!(!is_format_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_input_limit_is_max_input_bytes() {
        let limit = usize::try_from(MAX_INPUT_BYTES).unwrap();
        assert!(within_limit(0, MAX_INPUT_BYTES) && within_limit(limit, MAX_INPUT_BYTES));
        assert!(!within_limit(limit + 1, MAX_INPUT_BYTES));
    }

    /// `levels` nested arrays around one number, as JSON text.
    fn nested(levels: usize) -> String {
        format!("{}1{}", "[".repeat(levels), "]".repeat(levels))
    }

    #[test]
    fn the_depth_scan_counts_brackets_outside_strings() {
        assert!(depth_within(nested(MAX_MODEL_DEPTH).as_bytes(), MAX_MODEL_DEPTH));
        assert!(!depth_within(nested(MAX_MODEL_DEPTH + 1).as_bytes(), MAX_MODEL_DEPTH));
        assert!(depth_within(br#"{"a":[1,{"b":[]}],"c":{}}"#, 4));
        assert!(!depth_within(br#"{"a":[1,{"b":[]}],"c":{}}"#, 3));
        assert!(depth_within(br#"["[[[[{{{{"]"#, 1));
        assert!(depth_within(br#"["\"[[[[\"]"#, 1));
        assert!(!depth_within(br#"["\\",[[1]]]"#, 2));
        assert!(depth_within(br#"["\\",[[1]]]"#, 3));
        assert!(depth_within(br#"["\\\"[[[["]"#, 1));
        assert!(!depth_within(b"]]][[[", 2));
        for text in [&b"\""[..], b"\"\\", b"", b"\xff["] {
            let _ = depth_within(text, 2);
        }
    }

    // The scan of the Rust half: a model over the convert limit is refused before the parse, and a model at the limit
    // passes the recursion limit of serde_json (128).
    #[test]
    fn a_model_over_the_depth_limit_is_invalid_request() {
        let model = |text: String| json!({ "op": "convert.write", "h": 1, "format": "docx", "model": text, "source": false }).to_string();
        let over = refused(read_call(SideKind::ConvertWrite, &model(nested(MAX_MODEL_DEPTH + 1)), None, MAX_INPUT_BYTES));
        assert_eq!(over, ("invalid_request".to_string(), format!("the model is nested deeper than {MAX_MODEL_DEPTH} levels")));
        let at = read_call(SideKind::ConvertWrite, &model(nested(MAX_MODEL_DEPTH)), None, MAX_INPUT_BYTES);
        assert!(at.is_ok(), "the twin: a model at the limit passes: {:?}", at.err());
    }

    /// The `error.code` and `error.message` of a refused request.
    fn refused(result: Result<ConvertCall, String>) -> (String, String) {
        assert!(result.is_err(), "the request was accepted: {result:?}");
        let answer: Value = serde_json::from_str(&result.unwrap_err()).unwrap();
        (answer["error"]["code"].as_str().unwrap().to_string(), answer["error"]["message"].as_str().unwrap().to_string())
    }

    /// Each of the three size checks of `read_call`, with a limit of 4 bytes: 5 bytes of input, of source and of model text
    /// are `convert_failed`, and 4 bytes of each pass.
    #[test]
    fn the_input_the_source_and_the_model_are_each_within_the_limit() {
        const LIMIT: u64 = 4;
        let bytes = |count: usize| Some(Bytes::from(vec![7_u8; count]));
        let file = r#"{"op":"convert.file","h":1,"from":"docx","to":"pdf"}"#;
        for kind in [SideKind::ConvertFile, SideKind::ConvertRead, SideKind::ConvertText] {
            let text = if kind == SideKind::ConvertFile { file } else { r#"{"op":"convert.text","h":1,"format":"docx"}"# };
            let over = refused(read_call(kind, text, bytes(5), LIMIT));
            assert_eq!(over, ("convert_failed".to_string(), "the input is over the limit of 4 bytes".to_string()), "{kind:?}");
            assert!(read_call(kind, text, bytes(4), LIMIT).is_ok(), "{kind:?}: the twin at the limit passes");
        }
        let source = r#"{"op":"convert.write","h":1,"format":"docx","model":"[1]","source":true}"#;
        let over = refused(read_call(SideKind::ConvertWrite, source, bytes(5), LIMIT));
        assert_eq!(over, ("convert_failed".to_string(), "the source is over the limit of 4 bytes".to_string()));
        assert!(read_call(SideKind::ConvertWrite, source, bytes(4), LIMIT).is_ok(), "the twin: a source at the limit passes");
        let model = |text: &str| json!({ "op": "convert.write", "h": 1, "format": "docx", "model": text, "source": false }).to_string();
        let over = refused(read_call(SideKind::ConvertWrite, &model("[1,2]"), None, LIMIT));
        assert_eq!(over, ("convert_failed".to_string(), "the model is over the limit of 4 bytes".to_string()));
        assert!(read_call(SideKind::ConvertWrite, &model("[12]"), None, LIMIT).is_ok(), "the twin: a model at the limit passes");
    }

    #[test]
    fn debug_prints_no_input_and_no_model() {
        let call = ConvertCall::Write { format: "docx".into(), model: json!({ "secret": "words" }), source: Some(b"hidden".to_vec()) };
        let text = format!("{call:?}");
        assert!(!text.contains("secret") && !text.contains("words") && !text.contains("hidden"), "{text}");
        assert!(text.contains("docx") && text.contains('6'), "{text}");
        let file = ConvertCall::File { from: "docx".into(), to: "pdf".into(), bytes: b"hidden".to_vec() };
        assert!(!format!("{file:?}").contains("hidden"));
        let reply = ConvertReply { bytes: Some(b"hidden".to_vec()), text: Some("words".into()), ..ConvertReply::default() };
        let text = format!("{reply:?}");
        assert!(!text.contains("hidden") && !text.contains("words"), "{text}");
    }
}
