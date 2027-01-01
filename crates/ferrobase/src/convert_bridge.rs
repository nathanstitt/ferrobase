//! The convert service of server code (plan 2d-4, Task 6): [`AppConvertService`] gives the one `Convert` of the app or
//! of the dev session to each pool, as `ferrobase_js::convert::AppConvert`.
//!
//! A failure reaches server code as its code and a fixed message: `unsupported_format` always has
//! `ferrobase_convert::service::UNSUPPORTED_MESSAGE`, and the text of a worker goes only to the log of the service.
use std::sync::Arc;
use std::time::Duration;

use ferrobase_convert::frame::MAX_INPUT_BYTES;
use ferrobase_convert::request::{Degradation, ModelFormat};
use ferrobase_convert::service::{Convert, ConvertError};
use ferrobase_js::convert::{AppConvert, ConvertCall, ConvertFuture, ConvertReply};

// The JS half and the service refuse an input at the same size.
const _: () = assert!(ferrobase_js::convert::MAX_INPUT_BYTES == MAX_INPUT_BYTES);
// The JS half and the service refuse a model at the same depth.
const _: () = assert!(ferrobase_js::convert::MAX_MODEL_DEPTH == ferrobase_convert::model_depth::MAX_MODEL_DEPTH);
// The model limit of server code is within the input limit of the service.
const _: () = assert!(ferrobase_js::convert::MAX_JS_MODEL_BYTES <= MAX_INPUT_BYTES);

/// The convert service of the pools: the one `Convert` of the app.
pub struct AppConvertService(pub Arc<Convert>);

impl AppConvert for AppConvertService {
    fn convert(&self, call: ConvertCall, wait: Duration) -> ConvertFuture {
        let convert = Arc::clone(&self.0);
        Box::pin(async move { run(&convert, call, wait).await.map_err(|error| refusal(&error)) })
    }
}

/// The model format of the name `name`: `docx` or `xlsx` (ruling 17); each other name is `unsupported_format`.
fn model_format(name: &str) -> Result<ModelFormat, ConvertError> {
    match name {
        "docx" => Ok(ModelFormat::Docx),
        "xlsx" => Ok(ModelFormat::Xlsx),
        _ => Err(ConvertError::UnsupportedFormat),
    }
}

fn warnings(degradations: Vec<Degradation>) -> Vec<(String, String)> {
    degradations.into_iter().map(|degradation| (degradation.target, degradation.message)).collect()
}

/// One conversion of server code, whose wait for a place is at most `wait` (and at most `convert.waitMs`).
async fn run(convert: &Convert, call: ConvertCall, wait: Duration) -> Result<ConvertReply, ConvertError> {
    match call {
        ConvertCall::File { from, to, bytes, store: _ } => {
            let converted = convert.file_within(bytes, &from, &to, wait).await?;
            Ok(ConvertReply { bytes: Some(converted.bytes), warnings: warnings(converted.warnings), ..ConvertReply::default() })
        }
        ConvertCall::Read { format, bytes } => {
            // The model stays the checked text of the worker: server code gets it with no tree in this process.
            let mut read = convert.read_within(bytes, model_format(&format)?, wait).await?;
            let warnings = warnings(std::mem::take(&mut read.warnings));
            Ok(ConvertReply { model: Some(read.into_text()), warnings, ..ConvertReply::default() })
        }
        ConvertCall::Write { format, model, source } => {
            let written = convert.write_text_within(model, model_format(&format)?, source, wait).await?;
            Ok(ConvertReply { bytes: Some(written.bytes), warnings: warnings(written.warnings), ..ConvertReply::default() })
        }
        ConvertCall::Text { format, bytes } => {
            let text = convert.text_within(bytes, &format, wait).await?;
            Ok(ConvertReply { text: Some(text.text), warnings: warnings(text.warnings), ..ConvertReply::default() })
        }
    }
}

/// The code and the fixed message of a failure, as server code sees them. Each message of `ConvertError` is fixed.
fn refusal(error: &ConvertError) -> (&'static str, String) {
    (error.code(), error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrobase_convert::service::UNSUPPORTED_MESSAGE;

    #[test]
    fn each_failure_has_its_code_and_a_fixed_message() {
        assert_eq!(ferrobase_js::convert::UNSUPPORTED_MESSAGE, UNSUPPORTED_MESSAGE);
        assert_eq!(refusal(&ConvertError::UnsupportedFormat), ("unsupported_format", UNSUPPORTED_MESSAGE.to_string()));
        assert_eq!(refusal(&ConvertError::Failed), ("convert_failed", "the conversion failed".to_string()));
        assert_eq!(refusal(&ConvertError::Busy), ("server_busy", "the server is busy".to_string()));
        assert_eq!(refusal(&ConvertError::InputTooLarge).0, "convert_failed");
        let too_large = ("convert_failed", ferrobase_convert::service::TOO_LARGE_MESSAGE.to_string());
        assert_eq!(refusal(&ConvertError::TooLarge), too_large);
        assert!(matches!(model_format("pdf"), Err(ConvertError::UnsupportedFormat)));
        assert_eq!(model_format("docx").ok(), Some(ModelFormat::Docx));
        assert_eq!(model_format("xlsx").ok(), Some(ModelFormat::Xlsx));
    }

    // G222 (ruling 28 of lane mail-gaps): with no flag, a conversion of server code that waits the whole of
    // `convert.waitMs` still answers `server_busy` at least the margin before the wall limit of its call.
    #[test]
    fn the_default_wait_ends_before_the_default_call_wall() {
        let wait = ferrobase_convert::service::ConvertSettings::default().wait;
        let call_wall = crate::server_code_settings::ServerCodeSettings::default().call_wall_limit;
        let latest = wait + ferrobase_js::convert::CONVERT_BUSY_MARGIN;
        assert!(latest < call_wall, "the default wait {wait:?} and the margin end at {latest:?}, not before the call wall {call_wall:?}");
    }

    /// `levels` nested arrays around one number.
    fn arrays(levels: usize) -> String {
        format!("{}1{}", "[".repeat(levels), "]".repeat(levels))
    }

    // The two depth scanners (the service's and the JS half's) give the same answer for each case: strings, escapes,
    // texts that are not JSON, and the edges of the limit.
    #[test]
    fn the_two_depth_scanners_agree() {
        use ferrobase_convert::model_depth::MAX_MODEL_DEPTH;
        let at_limit = arrays(MAX_MODEL_DEPTH);
        let over_limit = arrays(MAX_MODEL_DEPTH + 1);
        let cases: &[(&[u8], usize, bool)] = &[
            (b"1", 0, true),
            (b"[]", 0, false),
            (b"[]", 1, true),
            (br#"{"a":[1,{"b":[]}],"c":{}}"#, 4, true),
            (br#"{"a":[1,{"b":[]}],"c":{}}"#, 3, false),
            (b"[[1],[2],[[3]]]", 3, true),
            (b"[[1],[2],[[3]]]", 2, false),
            (br#"["[[[[{{{{"]"#, 1, true),
            (br#"{"[[[":"{{{"}"#, 1, true),
            (br#"["\"[[[[\"]"#, 1, true),
            (br#"["\\",[[1]]]"#, 2, false),
            (br#"["\\",[[1]]]"#, 3, true),
            (br#"["\\\"[[[["]"#, 1, true),
            (br#"["[[[["]"#, 1, true),
            (b"]]][[[", 2, false),
            (b"]]][[", 2, true),
            (b"\"", 0, true),
            (b"\"\\", 0, true),
            (b"\"[", 0, true),
            (b"", 0, true),
            (b"\xff\xfe[", 0, false),
            (b"\xff\xfe[", 1, true),
            (at_limit.as_bytes(), MAX_MODEL_DEPTH, true),
            (over_limit.as_bytes(), MAX_MODEL_DEPTH, false),
        ];
        assert!(!cases.is_empty());
        for (text, limit, expected) in cases {
            let shown = String::from_utf8_lossy(text);
            assert_eq!(ferrobase_convert::model_depth::depth_within(text, *limit), *expected, "service: {shown:?} at {limit}");
            assert_eq!(ferrobase_js::convert::depth_within(text, *limit), *expected, "JS half: {shown:?} at {limit}");
        }
    }
}
