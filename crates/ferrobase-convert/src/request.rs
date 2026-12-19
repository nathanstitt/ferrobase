//! The JSON header of a request and of an answer on the worker pipe.
use serde::{Deserialize, Serialize};

/// A format of a document model (`read` and `write`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelFormat {
    /// A Word document.
    Docx,
    /// A spreadsheet.
    Xlsx,
}

impl ModelFormat {
    /// The format of omnidoc that this model format reads and writes.
    pub fn omnidoc(self) -> omnidoc::Format {
        match self {
            ModelFormat::Docx => omnidoc::Format::Docx,
            ModelFormat::Xlsx => omnidoc::Format::Xlsx,
        }
    }
}

/// The operation of a request. A test build adds test operations under the feature `test-support`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Op {
    /// Convert one file format to another, bytes to bytes.
    File {
        /// The format of the input.
        from: String,
        /// The format of the output.
        to: String,
    },
    /// Read a file into its model (JSON).
    Read {
        /// The format of the input.
        format: ModelFormat,
    },
    /// Write a model into a file. The data frame holds the source file when `has_source` is true.
    #[serde(rename_all = "camelCase")]
    Write {
        /// The format of the output.
        format: ModelFormat,
        /// Whether a source file follows in the data frame.
        has_source: bool,
    },
    /// Extract the text of a file.
    Text {
        /// The format of the input.
        format: String,
    },
    /// Test operation: allocate `bytes` bytes and touch each page.
    #[cfg(feature = "test-support")]
    #[serde(rename = "test.alloc")]
    TestAlloc {
        /// The number of bytes.
        bytes: u64,
    },
    /// Test operation: run a loop that never ends.
    #[cfg(feature = "test-support")]
    #[serde(rename = "test.spin")]
    TestSpin,
    /// Test operation: read stdin until it ends.
    #[cfg(feature = "test-support")]
    #[serde(rename = "test.hang")]
    TestHang,
    /// Test operation: list the open descriptors.
    #[cfg(feature = "test-support")]
    #[serde(rename = "test.fds")]
    TestFds,
    /// Test operation: count the environment variables.
    #[cfg(feature = "test-support")]
    #[serde(rename = "test.env")]
    TestEnv,
    /// Test operation: read the three limits.
    #[cfg(feature = "test-support")]
    #[serde(rename = "test.limits")]
    TestLimits,
    /// Test operation: connect to `127.0.0.1:port` and answer the error kind and the raw OS error.
    #[cfg(feature = "test-support")]
    #[serde(rename = "test.connect")]
    TestConnect {
        /// The port of the listener on the loopback address.
        port: u16,
    },
    /// Test operation: abort the process.
    #[cfg(feature = "test-support")]
    #[serde(rename = "test.crash")]
    TestCrash,
}

/// The header frame of a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    /// What the worker must do.
    pub op: Op,
}

/// One degradation: a part of the document that the output does not keep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Degradation {
    /// The `tracing` target of the event.
    pub target: String,
    /// The message of the event.
    pub message: String,
}

/// The failure that a worker reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkerError {
    /// A format that the converter does not support.
    UnsupportedFormat {
        /// The text for the caller.
        message: String,
    },
    /// Any other failure.
    Failed {
        /// The text for the caller.
        message: String,
    },
}

/// The header frame of an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Answer {
    /// Whether the operation worked.
    pub ok: bool,
    /// The degradations of the conversion.
    pub warnings: Vec<Degradation>,
    /// The failure, when `ok` is false.
    pub error: Option<WorkerError>,
    /// Whether a data frame follows.
    pub has_data: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(json: &str) -> Result<Request, serde_json::Error> {
        serde_json::from_str(json)
    }

    // F4
    #[test]
    fn a_request_has_the_documented_json() {
        let cases = [
            (Op::File { from: "docx".into(), to: "pdf".into() }, r#"{"op":{"file":{"from":"docx","to":"pdf"}}}"#),
            (Op::Read { format: ModelFormat::Xlsx }, r#"{"op":{"read":{"format":"xlsx"}}}"#),
            (Op::Write { format: ModelFormat::Docx, has_source: true }, r#"{"op":{"write":{"format":"docx","hasSource":true}}}"#),
            (Op::Text { format: "pdf".into() }, r#"{"op":{"text":{"format":"pdf"}}}"#),
        ];
        for (op, json) in cases {
            let want = Request { op };
            assert_eq!(serde_json::to_string(&want).unwrap(), json);
            assert_eq!(request(json).unwrap(), want);
        }
    }

    #[test]
    fn a_model_format_name_is_an_omnidoc_format_name() {
        for (format, name) in [(ModelFormat::Docx, "docx"), (ModelFormat::Xlsx, "xlsx")] {
            assert_eq!(omnidoc::Format::parse(name).unwrap(), format.omnidoc());
            let json = serde_json::to_string(&format).unwrap();
            assert_eq!(json, format!("\"{name}\""));
        }
    }

    #[test]
    fn an_unknown_field_is_refused() {
        assert!(request(r#"{"op":{"read":{"format":"xlsx","extra":1}}}"#).is_err());
        assert!(request(r#"{"op":{"read":{"format":"xlsx"}},"extra":1}"#).is_err());
        assert!(request(r#"{"op":{"read":{"format":"pptx"}}}"#).is_err());
        assert!(request(r#"{"op":{"nothing":{}}}"#).is_err());
    }

    #[test]
    fn an_answer_has_the_documented_json() {
        let answer = Answer {
            ok: false,
            warnings: vec![Degradation { target: "omnidoc".into(), message: "lost".into() }],
            error: Some(WorkerError::UnsupportedFormat { message: "no".into() }),
            has_data: false,
        };
        let json = r#"{"ok":false,"warnings":[{"target":"omnidoc","message":"lost"}],"error":{"kind":"unsupported_format","message":"no"},"hasData":false}"#;
        assert_eq!(serde_json::to_string(&answer).unwrap(), json);
        assert_eq!(serde_json::from_str::<Answer>(json).unwrap(), answer);
        let failed = serde_json::to_string(&WorkerError::Failed { message: "x".into() }).unwrap();
        assert_eq!(failed, r#"{"kind":"failed","message":"x"}"#);
    }
}
