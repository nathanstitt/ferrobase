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
use std::time::Duration;

use ::bytes::Bytes;
use serde_json::{Value, json};

use crate::side::{SideContext, SideKind, Taken, error_message, unavailable_here};

/// The most bytes of an input file, of a source file and of the JSON text of a model. It is the input limit of the
/// worker pipe (`ferrobase_convert::frame::MAX_INPUT_BYTES`); the binary checks that the two are equal.
pub const MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;

/// The most bytes of the JSON text of a model that goes to server code (`read`) or comes from it (`write`): 8 MiB, half
/// of the 16 MiB memory limit of a call on a shared thread (`PoolSettings::shared_call_memory_bytes`). A call cannot
/// hold a larger model, so a larger one is `convert_failed` before any copy into JS. A Rust package is not under this
/// limit.
pub const MAX_JS_MODEL_BYTES: u64 = 8 * 1024 * 1024;

/// The time that a conversion of server code keeps free before the wall end of its call (ruling 27 of lane mail-gaps,
/// G222): the conversion waits for a place of the service at most the rest of the call less this margin (and at most
/// `convert.waitMs`), so its `server_busy` comes before the wall limit ends the call, and the call can still catch it.
/// A rest at or below the margin gives a wait of zero: one try, then `server_busy`.
pub const CONVERT_BUSY_MARGIN: Duration = Duration::from_secs(1);

/// The fixed message of a `read` answer whose model is over `MAX_JS_MODEL_BYTES`.
const MODEL_TOO_LARGE: &str = "the model is over the limit of 8388608 bytes for server code";

/// The longest format name, in bytes.
const MAX_FORMAT_BYTES: usize = 16;

/// The fixed message of `unsupported_format`: a format name that is not a name of a format is refused with it, as the
/// service refuses a format that it does not know.
pub const UNSUPPORTED_MESSAGE: &str = "the format, or the pair of formats, is not supported";

/// The `store` option of `convert.file`.
#[derive(Clone, PartialEq, Debug)]
pub struct FileStore {
    /// The name of the stored file; `None` gives the name of `files.put` with no name.
    pub name: Option<String>,
}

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
        /// With `store`, the output goes to the files service and not to the call. The runtime takes it before the call
        /// reaches the convert service, which gets `None`.
        store: Option<FileStore>,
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
        /// The model: the JSON text of one value, at most `MAX_JS_MODEL_BYTES` and nested at most `MAX_MODEL_DEPTH`
        /// levels. It is checked with no tree in memory, and goes to the service as text.
        model: String,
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
            // The name of a stored file goes into no log line.
            ConvertCall::File { from, to, bytes, store } => f
                .debug_struct("ConvertCall::File")
                .field("from", from)
                .field("to", to)
                .field("bytes", &bytes.len())
                .field("store", &store.is_some())
                .finish(),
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
    /// The model of `read`, as the JSON text of the service. It goes to server code as it is, when it is at most
    /// `MAX_JS_MODEL_BYTES` and is the JSON text of one value nested at most `MAX_MODEL_DEPTH` levels.
    pub model: Option<String>,
    /// The text of `text`.
    pub text: Option<String>,
    /// The degradations, as (`target`, `message`).
    pub warnings: Vec<(String, String)>,
}

impl fmt::Debug for ConvertReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConvertReply")
            .field("bytes", &self.bytes.as_ref().map(Vec::len))
            .field("model", &self.model.as_ref().map(String::len))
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
    /// Runs one conversion. It waits for a place of the service at most `wait` (and at most `convert.waitMs`), then it
    /// is `server_busy`.
    fn convert(&self, call: ConvertCall, wait: Duration) -> ConvertFuture;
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
/// panic; the parse after it checks the rest of the text. It is public so that the binary can test that the two scans
/// agree.
pub fn depth_within(text: &[u8], limit: usize) -> bool {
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

/// True when `text` is the JSON text of one value. The check makes no tree (`IgnoredAny`) and runs with no recursion
/// limit (a docx model nests deeper than the 128 levels of serde_json), so the caller bounds the depth first.
fn is_one_json_value(text: &str) -> bool {
    let mut deserializer = serde_json::Deserializer::from_str(text);
    deserializer.disable_recursion_limit();
    <serde::de::IgnoredAny as serde::Deserialize>::deserialize(&mut deserializer).is_ok() && deserializer.end().is_ok()
}

/// The check of the model text `text` of `write`: nested at most `MAX_MODEL_DEPTH` levels, then one JSON value. The scan
/// bounds the depth before the check.
fn check_model(text: &str) -> Result<(), String> {
    if !depth_within(text.as_bytes(), MAX_MODEL_DEPTH) {
        return Err(invalid(&format!("the model is nested deeper than {MAX_MODEL_DEPTH} levels")));
    }
    if !is_one_json_value(text) {
        return Err(invalid("model is the well-formed JSON text of one value"));
    }
    Ok(())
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

/// The `store` and `name` fields of `convert.file`.
fn store_field(json: &serde_json::Map<String, Value>) -> Result<Option<FileStore>, String> {
    match json.get("store") {
        None | Some(Value::Null | Value::Bool(false)) => Ok(None),
        Some(Value::Bool(true)) => match json.get("name") {
            None | Some(Value::Null) => Ok(Some(FileStore { name: None })),
            Some(Value::String(name)) => Ok(Some(FileStore { name: Some(name.clone()) })),
            Some(_) => Err(invalid("name is a text")),
        },
        Some(_) => Err(invalid("store is a boolean")),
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

/// The limits of the bytes of one request.
#[derive(Clone, Copy)]
struct Limits {
    /// The input file and the source file: `MAX_INPUT_BYTES`.
    input: u64,
    /// The JSON text of a model: `MAX_JS_MODEL_BYTES`.
    model: u64,
}

/// The limits of server code; a unit test gives small ones.
const LIMITS: Limits = Limits { input: MAX_INPUT_BYTES, model: MAX_JS_MODEL_BYTES };

/// The model and the source of `convert.write`: the model is the JSON text of the field `model`, at most `limits.model`,
/// and the source, when `source` is true, is the buffer of the request, at most `limits.input`.
fn write_parts(
    json: &mut serde_json::Map<String, Value>,
    bytes: Option<Bytes>,
    limits: Limits,
) -> Result<(String, Option<Vec<u8>>), String> {
    let model = match json.remove("model") {
        Some(Value::String(text)) => text,
        None | Some(Value::Null) => return Err(invalid("model is required")),
        Some(_) => return Err(invalid("model is the JSON text of the model")),
    };
    if !within_limit(model.len(), limits.model) {
        // The sizes only: no part of the model goes into the log.
        tracing::warn!(model_bytes = model.len(), limit = limits.model, "the model of a write is over the limit of server code");
        return Err(too_large("the model", limits.model));
    }
    check_model(&model)?;
    let source = match json.get("source") {
        Some(Value::Bool(true)) => Some(input(bytes, "the source", limits.input)?),
        Some(Value::Bool(false)) if bytes.as_ref().is_none_or(Bytes::is_empty) => None,
        Some(Value::Bool(false)) => return Err(invalid("a buffer goes with a request whose source is true")),
        _ => return Err(invalid("source is a boolean")),
    };
    Ok((model, source))
}

/// Reads the request `text` of the kind `kind` and its buffer `bytes` again, and trusts none of it. Each input and source
/// is at most `limits.input` bytes and each model text at most `limits.model` bytes (`LIMITS`; a unit test gives small
/// ones).
fn read_call(kind: SideKind, text: &str, bytes: Option<Bytes>, limits: Limits) -> Result<ConvertCall, String> {
    let Some(Value::Object(mut json)) = ferrobase_json::from_str::<Value>(text).ok() else {
        return Err(invalid("a convert request is a JSON object"));
    };
    match kind {
        SideKind::ConvertFile => {
            let from = format_field(&json, "from")?;
            let to = format_field(&json, "to")?;
            let store = store_field(&json)?;
            Ok(ConvertCall::File { from, to, bytes: input(bytes, "the input", limits.input)?, store })
        }
        SideKind::ConvertRead => {
            Ok(ConvertCall::Read { format: format_field(&json, "format")?, bytes: input(bytes, "the input", limits.input)? })
        }
        SideKind::ConvertWrite => {
            let format = format_field(&json, "format")?;
            let (model, source) = write_parts(&mut json, bytes, limits)?;
            Ok(ConvertCall::Write { format, model, source })
        }
        SideKind::ConvertText => {
            Ok(ConvertCall::Text { format: format_field(&json, "format")?, bytes: input(bytes, "the input", limits.input)? })
        }
        other => Err(unavailable_here(format!("{} is not a convert request", other.name()))),
    }
}

/// The warnings of an answer, as server code gets them.
fn warnings_json(warnings: Vec<(String, String)>) -> Value {
    warnings.into_iter().map(|(target, message)| json!({ "target": target, "message": message })).collect()
}

/// The answer of a conversion: `file` and `write` give the output as the buffer of the answer; `read` gives the model
/// and `text` the text in the JSON text. The model text of `read` goes into the answer as it is, with no parse: a model
/// over `model_limit` bytes (`MAX_JS_MODEL_BYTES`; a unit test gives a small one) is `convert_failed` with a fixed
/// message, and a text that is not one JSON value within `MAX_MODEL_DEPTH` is `convert_failed`.
fn reply_answer(kind: SideKind, reply: ConvertReply, model_limit: u64) -> (String, Option<Bytes>) {
    let warnings = warnings_json(reply.warnings).to_string();
    match kind {
        SideKind::ConvertRead => {
            let model = reply.model.unwrap_or_else(|| "null".to_string());
            if !within_limit(model.len(), model_limit) {
                // The sizes only: no part of the model goes into the log.
                tracing::warn!(model_bytes = model.len(), limit = model_limit, "the model of a read is over the limit of server code");
                return (error_message("convert_failed", MODEL_TOO_LARGE), None);
            }
            // The service checked the text; it is checked again, as it is put into the answer with no parse.
            if !depth_within(model.as_bytes(), MAX_MODEL_DEPTH) || !is_one_json_value(&model) {
                return (error_message("convert_failed", "the conversion failed"), None);
            }
            (format!(r#"{{"model":{model},"warnings":{warnings}}}"#), None)
        }
        SideKind::ConvertText => (format!(r#"{{"text":{},"warnings":{warnings}}}"#, Value::String(reply.text.unwrap_or_default())), None),
        _ => (format!(r#"{{"warnings":{warnings}}}"#), Some(Bytes::from(reply.bytes.unwrap_or_default()))),
    }
}

/// Checks the request `text` of the kind `kind` and its buffer `bytes`, and gives the work that answers it, or the
/// answer of a refusal.
pub(crate) fn prepare(kind: SideKind, text: &str, bytes: Option<Bytes>, context: &SideContext, taken: Taken) -> Result<Work, String> {
    let Some(convert) = context.convert.clone() else { return Err(unavailable_here("convert needs a server".to_string())) };
    let mut call = read_call(kind, text, bytes, LIMITS)?;
    // With `store`, the output goes to the files service as `files.put` sends bytes, so it never comes into the call. A
    // server with no files service refuses before the conversion runs.
    let store = match &mut call {
        ConvertCall::File { store, .. } => store.take(),
        _ => None,
    };
    let store = match store {
        Some(store) => Some((context.files.clone().ok_or_else(crate::files::unavailable)?, store)),
        None => None,
    };
    // A call has as many conversions in flight as it has fetches (the same permits, taken when the JS made the request): a
    // conversion can wait for a place of the service, so one past the cap is refused at once, and its input is not parked
    // in Rust outside the memory limit of the call.
    let permit = taken.ok_or_else(|| {
        error_message(
            "limit_exceeded",
            "a call has too many conversions, mails or fetches in flight: wait for one to end before the next conversion",
        )
    })?;
    // Ruling 27 of lane mail-gaps (G222): the wait comes from the wall end of the call, read now, never from the request.
    let wait = context.call_end.rest().saturating_sub(CONVERT_BUSY_MARGIN);
    Ok(Box::pin(async move {
        let _held = permit;
        match convert.convert(call, wait).await {
            Ok(reply) => match store {
                Some((files, store)) => {
                    let output = Bytes::from(reply.bytes.unwrap_or_default());
                    let answer = crate::files::store_output(&files, store.name.as_deref(), output, warnings_json(reply.warnings));
                    (answer.await, None)
                }
                None => reply_answer(kind, reply, LIMITS.model),
            },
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
        let over = refused(read_call(SideKind::ConvertWrite, &model(nested(MAX_MODEL_DEPTH + 1)), None, LIMITS));
        assert_eq!(over, ("invalid_request".to_string(), format!("the model is nested deeper than {MAX_MODEL_DEPTH} levels")));
        let at = read_call(SideKind::ConvertWrite, &model(nested(MAX_MODEL_DEPTH)), None, LIMITS);
        assert!(at.is_ok(), "the twin: a model at the limit passes: {:?}", at.err());
    }

    // The model of `write` stays the text that arrived: it is checked, not parsed into a tree.
    #[test]
    fn a_written_model_is_checked_text() {
        let model = |text: &str| json!({ "op": "convert.write", "h": 1, "format": "docx", "model": text, "source": false }).to_string();
        let kept = read_call(SideKind::ConvertWrite, &model(r#" {"a": [1.50, "x"]} "#), None, LIMITS);
        let expected = ConvertCall::Write { format: "docx".into(), model: r#" {"a": [1.50, "x"]} "#.into(), source: None };
        assert_eq!(kept.ok(), Some(expected));
        for bad in ["[1", "[1] [2]", "", "{]", "[1,]"] {
            let over = refused(read_call(SideKind::ConvertWrite, &model(bad), None, LIMITS));
            assert_eq!(over, ("invalid_request".to_string(), "model is the well-formed JSON text of one value".to_string()), "{bad:?}");
        }
    }

    // The model limit of server code is its own limit, apart from the input limit: 6 bytes of model text pass under a
    // model limit of 6 and an input limit of 4, and 7 bytes are refused under an input limit of 100.
    #[test]
    fn the_written_model_has_its_own_limit() {
        let model = |text: &str| json!({ "op": "convert.write", "h": 1, "format": "docx", "model": text, "source": false }).to_string();
        let at = read_call(SideKind::ConvertWrite, &model("[1,23]"), None, Limits { input: 4, model: 6 });
        assert!(at.is_ok(), "the twin: a model at its limit passes: {:?}", at.err());
        let over = refused(read_call(SideKind::ConvertWrite, &model("[1,234]"), None, Limits { input: 100, model: 6 }));
        assert_eq!(over, ("convert_failed".to_string(), "the model is over the limit of 6 bytes".to_string()));
    }

    /// The answer of `convert.read` for the model text `model` under a model limit of `limit`, as JSON.
    fn read_answer(model: &str, limit: u64) -> Value {
        let reply = ConvertReply { model: Some(model.to_string()), warnings: vec![("t".into(), "m".into())], ..ConvertReply::default() };
        let (text, buffer) = reply_answer(SideKind::ConvertRead, reply, limit);
        assert!(buffer.is_none());
        serde_json::from_str(&text).expect("the answer is JSON")
    }

    #[test]
    fn a_read_model_over_the_js_limit_is_convert_failed() {
        let over = read_answer("[1,234]", 6);
        assert_eq!(over, json!({ "error": { "code": "convert_failed", "message": MODEL_TOO_LARGE } }));
        // The twin: a model at the limit goes into the answer as it is.
        let (text, _) = reply_answer(SideKind::ConvertRead, ConvertReply { model: Some("[1,23]".into()), ..ConvertReply::default() }, 6);
        assert_eq!(text, r#"{"model":[1,23],"warnings":[]}"#);
        assert_eq!(read_answer("[1,23]", 6), json!({ "model": [1, 23], "warnings": [{ "target": "t", "message": "m" }] }));
    }

    // The model text goes into the answer with no parse, so a text that is not one value is refused, not spliced in.
    #[test]
    fn a_read_model_that_is_not_one_json_value_is_convert_failed() {
        let failed = json!({ "error": { "code": "convert_failed", "message": "the conversion failed" } });
        for bad in [r#"1,"error":{"code":"x"}"#, "[1", "", "1 2"] {
            assert_eq!(read_answer(bad, MAX_JS_MODEL_BYTES), failed, "{bad:?}");
        }
        assert_eq!(read_answer(&nested(MAX_MODEL_DEPTH + 1), MAX_JS_MODEL_BYTES), failed);
        assert_eq!(read_answer(&nested(2), MAX_JS_MODEL_BYTES)["model"], json!([[1]]), "the twin passes");
    }

    #[test]
    fn the_model_limit_is_half_the_memory_of_a_call() {
        let call_memory = u64::try_from(crate::PoolSettings::default().shared_call_memory_bytes).expect("fits");
        assert_eq!(MAX_JS_MODEL_BYTES * 2, call_memory);
        assert!(MODEL_TOO_LARGE.contains(&MAX_JS_MODEL_BYTES.to_string()));
        assert_eq!((LIMITS.input, LIMITS.model), (MAX_INPUT_BYTES, MAX_JS_MODEL_BYTES));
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
        const LIMIT: Limits = Limits { input: 4, model: 4 };
        let bytes = |count: usize| Some(Bytes::from(vec![7_u8; count]));
        let file = r#"{"op":"convert.file","h":1,"from":"docx","to":"pdf"}"#;
        for kind in [SideKind::ConvertFile, SideKind::ConvertRead, SideKind::ConvertText] {
            let text = match kind {
                SideKind::ConvertFile => file,
                SideKind::ConvertRead => r#"{"op":"convert.read","h":1,"format":"docx"}"#,
                _ => r#"{"op":"convert.text","h":1,"format":"docx"}"#,
            };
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
        let call = ConvertCall::Write { format: "docx".into(), model: r#"{"secret":"words"}"#.into(), source: Some(b"hidden".to_vec()) };
        let text = format!("{call:?}");
        assert!(!text.contains("secret") && !text.contains("words") && !text.contains("hidden"), "{text}");
        assert!(text.contains("docx") && text.contains('6'), "{text}");
        let file = ConvertCall::File { from: "docx".into(), to: "pdf".into(), bytes: b"hidden".to_vec(), store: None };
        assert!(!format!("{file:?}").contains("hidden"));
        let reply = ConvertReply {
            bytes: Some(b"hidden".to_vec()),
            text: Some("words".into()),
            model: Some(r#"{"secret":1}"#.into()),
            ..ConvertReply::default()
        };
        let text = format!("{reply:?}");
        assert!(!text.contains("hidden") && !text.contains("words") && !text.contains("secret"), "{text}");
    }

    // The two refusals of a model over the limit of server code (a written model, and the model of a read answer) each
    // write a WARN line with the sizes, and no part of the model.
    #[test]
    fn a_model_over_the_limit_of_server_code_is_logged_with_no_input() {
        const LIMIT: Limits = Limits { input: 64, model: 16 };
        let model = r#"["secret words"]"#.repeat(2);
        let model = format!("[{}]", model.replace("][", "],["));
        let request = json!({ "op": "convert.write", "h": 1, "format": "docx", "model": model, "source": false }).to_string();
        let (written, refused) = ferrobase_testlog::capture(|| read_call(SideKind::ConvertWrite, &request, None, LIMIT));
        assert!(refused.is_err(), "the model is over the limit");
        let reply = ConvertReply { model: Some(model.clone()), ..ConvertReply::default() };
        let (read, (answer, _)) = ferrobase_testlog::capture(|| reply_answer(SideKind::ConvertRead, reply, LIMIT.model));
        assert!(answer.contains(MODEL_TOO_LARGE), "{answer}");
        let length = model.len().to_string();
        for (logs, message) in [
            (written, "the model of a write is over the limit of server code"),
            (read, "the model of a read is over the limit of server code"),
        ] {
            let events = logs.events_named(message);
            assert_eq!(events.len(), 1, "{message}: {:?}", logs.events);
            assert_eq!(events[0].level, tracing::Level::WARN);
            assert_eq!(events[0].field("model_bytes"), Some(length.as_str()), "{message}");
            assert_eq!(events[0].field("limit"), Some("16"), "{message}");
            assert!(!format!("{:?}", logs.events).contains("secret"), "{message}: the log holds the model");
        }
        // The twin: a model at the limit writes no such line.
        let at = r#"["secret words"]"#;
        let reply = ConvertReply { model: Some(at.to_string()), ..ConvertReply::default() };
        let (logs, _) = ferrobase_testlog::capture(|| reply_answer(SideKind::ConvertRead, reply, LIMIT.model));
        assert!(logs.events.is_empty(), "{:?}", logs.events);
    }
}
