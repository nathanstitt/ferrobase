//! The adapter between the mail extraction job and the convert worker of the app (plan mail-2, rulings 21, 23, 24).
//! mail has no worker, no sandbox and no parser of an attachment of its own: each file of an omnidoc format goes to the
//! background pool of the convert service, which parses it in a worker process under its sandbox. The server process
//! never parses an attachment.
use std::time::Duration;

use ferrobase_convert::service::ConvertError;
use ferrobase_packages::package_convert::PackageConvert;
use ferrobase_packages::rust_package::PackageFuture;

use crate::settings::MailSettings;

/// The MIME types that the convert worker reads, each with its omnidoc format name (`ConvertService::text` takes a
/// format name, not a MIME type). A type that is not here is never sent to the worker (ruling 21).
const FORMATS: [(&str, &str); 14] = [
    ("application/pdf", "pdf"),
    ("application/vnd.openxmlformats-officedocument.wordprocessingml.document", "docx"),
    ("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "xlsx"),
    ("application/vnd.ms-excel", "xls"),
    ("application/vnd.openxmlformats-officedocument.presentationml.presentation", "pptx"),
    ("application/epub+zip", "epub"),
    ("application/rtf", "rtf"),
    ("text/html", "html"),
    ("text/markdown", "md"),
    ("text/csv", "csv"),
    ("text/tab-separated-values", "tsv"),
    ("application/vnd.oasis.opendocument.text", "odt"),
    ("application/vnd.oasis.opendocument.spreadsheet", "ods"),
    ("application/vnd.oasis.opendocument.presentation", "odp"),
];

/// The omnidoc format name of a MIME type: the static table of 14 types; None for each other type. The type is read
/// with no parameter (`; name=…`) and in any case.
#[must_use]
pub fn format_of(mime: &str) -> Option<&'static str> {
    let essence = mime.split(';').next().unwrap_or_default().trim();
    FORMATS.iter().find(|(known, _)| known.eq_ignore_ascii_case(essence)).map(|(_, format)| *format)
}

/// `text` cut to at most `max` bytes, at a character boundary, so the result is valid UTF-8.
fn cut_text(mut text: String, max: u64) -> String {
    let max = usize::try_from(max).unwrap_or(usize::MAX);
    if text.len() > max {
        let end = text.floor_char_boundary(max);
        text.truncate(end);
    }
    text
}

/// The outcome of a failed call (ruling 21). The convert service gives `Failed` for a kill at the wall time too, so a
/// failure that came at or after the wall time `wall` is taken as the timeout: a best guess.
fn failure_outcome(error: &ConvertError, elapsed: Duration, wall: Duration) -> ExtractOutcome {
    match error {
        ConvertError::Busy => ExtractOutcome::Busy,
        ConvertError::InputTooLarge | ConvertError::TooLarge => ExtractOutcome::Failed(ExtractFailure::Output),
        ConvertError::UnsupportedFormat => ExtractOutcome::Failed(ExtractFailure::Refused),
        ConvertError::Failed if elapsed >= wall => ExtractOutcome::Failed(ExtractFailure::Timeout),
        ConvertError::Failed => ExtractOutcome::Failed(ExtractFailure::Crash),
    }
}

/// Why the convert worker gave no text for a part: the reason kinds of spec 10.6.1. A kind is a best guess (ruling 21).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractFailure {
    /// The worker did not end within `extract.timeout`, and the convert service killed it.
    Timeout,
    /// The input is over `extract.maxInputBytes` or a limit of the convert service, or the output passes a limit.
    Output,
    /// The worker failed, or ended with no answer.
    Crash,
    /// The converter does not read the file as its format.
    Refused,
}

/// The result of one extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractOutcome {
    /// The text of the part, at most `maxIndexedTextBytes` bytes.
    Text(String),
    /// No text, for the reason given.
    Failed(ExtractFailure),
    /// The background pool or the org gate is taken: try again after a rise of [`Extractor::freed`]. No text is lost.
    Busy,
    /// The type has no omnidoc format; no call was made.
    NotSupported,
}

/// The one door to the convert worker: a trait, so that Task 12 can give a fake.
pub trait Extractor: Send + Sync + 'static {
    /// The text of `bytes`, a part of the MIME type `mime`.
    fn extract<'a>(&'a self, mime: &'a str, bytes: Vec<u8>) -> PackageFuture<'a, ExtractOutcome>;
    /// A counter that rises each time a background place or the org gate is freed. A caller that got
    /// [`ExtractOutcome::Busy`] waits for a change of it, then tries again.
    fn freed(&self) -> tokio::sync::watch::Receiver<u64>;
}

/// The [`Extractor`] of the convert service of the app.
pub struct ExtractAdapter {
    convert: PackageConvert,
    max_input_bytes: u64,
    timeout: Duration,
    max_text_bytes: u64,
}

impl ExtractAdapter {
    /// The adapter over `convert`, with `extract.maxInputBytes`, `extract.timeout` and `maxIndexedTextBytes` of
    /// `settings`.
    #[must_use]
    pub fn new(convert: PackageConvert, settings: &MailSettings) -> ExtractAdapter {
        ExtractAdapter {
            convert,
            max_input_bytes: settings.extract_max_input_bytes,
            timeout: settings.extract_timeout,
            max_text_bytes: settings.max_indexed_text_bytes,
        }
    }
}

impl Extractor for ExtractAdapter {
    /// A type with no format is `NotSupported`, and a file over `extract.maxInputBytes` is `Failed(Output)`: in both
    /// cases no worker starts. Else the call goes to the background pool with the wall time `extract.timeout`; it
    /// never waits for a place.
    fn extract<'a>(&'a self, mime: &'a str, bytes: Vec<u8>) -> PackageFuture<'a, ExtractOutcome> {
        Box::pin(async move {
            let Some(format) = format_of(mime) else {
                return ExtractOutcome::NotSupported;
            };
            if u64::try_from(bytes.len()).map_or(true, |length| length > self.max_input_bytes) {
                return ExtractOutcome::Failed(ExtractFailure::Output);
            }
            let wall = self.timeout.min(self.convert.convert().settings().timeout);
            let started = tokio::time::Instant::now();
            match self.convert.text_background(bytes, format, self.timeout).await {
                Ok(converted) => ExtractOutcome::Text(cut_text(converted.text, self.max_text_bytes)),
                Err(error) => failure_outcome(&error, started.elapsed(), wall),
            }
        })
    }

    fn freed(&self) -> tokio::sync::watch::Receiver<u64> {
        self.convert.background_freed()
    }
}
