//! The convert service of server code (plan 2d-4, Task 6): [`AppConvertService`] gives the one `Convert` of the app or of
//! the dev session to each pool, as `ferrobase_js::convert::AppConvert`.
//!
//! A failure reaches server code as its code and a fixed message: `unsupported_format` always has
//! [`UNSUPPORTED_MESSAGE`], and the text of a worker goes only to the log of the service.
use std::sync::Arc;

use ferrobase_convert::frame::MAX_INPUT_BYTES;
use ferrobase_convert::request::{Degradation, ModelFormat};
use ferrobase_convert::service::{Convert, ConvertError, UNSUPPORTED_MESSAGE};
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
    fn convert(&self, call: ConvertCall) -> ConvertFuture {
        let convert = Arc::clone(&self.0);
        Box::pin(async move { run(&convert, call).await.map_err(|error| refusal(&error)) })
    }
}

/// The model format of the name `name`: `docx` or `xlsx` (ruling 17); each other name is `unsupported_format`.
fn model_format(name: &str) -> Result<ModelFormat, ConvertError> {
    match name {
        "docx" => Ok(ModelFormat::Docx),
        "xlsx" => Ok(ModelFormat::Xlsx),
        _ => Err(ConvertError::UnsupportedFormat(UNSUPPORTED_MESSAGE.to_string())),
    }
}

fn warnings(degradations: Vec<Degradation>) -> Vec<(String, String)> {
    degradations.into_iter().map(|degradation| (degradation.target, degradation.message)).collect()
}

async fn run(convert: &Convert, call: ConvertCall) -> Result<ConvertReply, ConvertError> {
    match call {
        ConvertCall::File { from, to, bytes } => {
            let converted = convert.file(bytes, &from, &to).await?;
            Ok(ConvertReply { bytes: Some(converted.bytes), warnings: warnings(converted.warnings), ..ConvertReply::default() })
        }
        ConvertCall::Read { format, bytes } => {
            // The model stays the checked text of the worker: server code gets it with no tree in this process.
            let mut read = convert.read(bytes, model_format(&format)?).await?;
            let warnings = warnings(std::mem::take(&mut read.warnings));
            Ok(ConvertReply { model: Some(read.into_text()), warnings, ..ConvertReply::default() })
        }
        ConvertCall::Write { format, model, source } => {
            let written = convert.write_text(model, model_format(&format)?, source).await?;
            Ok(ConvertReply { bytes: Some(written.bytes), warnings: warnings(written.warnings), ..ConvertReply::default() })
        }
        ConvertCall::Text { format, bytes } => {
            let text = convert.text(bytes, &format).await?;
            Ok(ConvertReply { text: Some(text.text), warnings: warnings(text.warnings), ..ConvertReply::default() })
        }
    }
}

/// The code and the fixed message of a failure, as server code sees them.
fn refusal(error: &ConvertError) -> (&'static str, String) {
    let message = match error {
        ConvertError::UnsupportedFormat(_) => UNSUPPORTED_MESSAGE.to_string(),
        ConvertError::Failed | ConvertError::Busy | ConvertError::TooLarge => error.to_string(),
    };
    (error.code(), message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_failure_has_its_code_and_a_fixed_message() {
        assert_eq!(ferrobase_js::convert::UNSUPPORTED_MESSAGE, UNSUPPORTED_MESSAGE);
        let worker_text = ConvertError::UnsupportedFormat("worker text: secret".to_string());
        assert_eq!(refusal(&worker_text), ("unsupported_format", UNSUPPORTED_MESSAGE.to_string()));
        assert_eq!(refusal(&ConvertError::Failed), ("convert_failed", "the conversion failed".to_string()));
        assert_eq!(refusal(&ConvertError::Busy), ("server_busy", "the server is busy".to_string()));
        assert_eq!(refusal(&ConvertError::TooLarge).0, "convert_failed");
        assert!(matches!(model_format("pdf"), Err(ConvertError::UnsupportedFormat(_))));
        assert_eq!(model_format("docx").ok(), Some(ModelFormat::Docx));
        assert_eq!(model_format("xlsx").ok(), Some(ModelFormat::Xlsx));
    }
}
