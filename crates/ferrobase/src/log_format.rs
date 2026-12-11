//! The fields of the text log format (review 4 of 3a, item 2). The message of an event of the runtime is a fixed text,
//! which `tracing` records as a formatted value (`record_debug`), and the text format writes it bare. The message of
//! server code (`log.info(context, message)`) is a field `message` with a text value (`record_str`): it is written as
//! a quoted field, `message="…"`, with its escapes, as `context` is, and never as the bare message of the line. So a
//! message of server code cannot forge the fields of a line. The JSON format reads the fields itself; this changes
//! nothing there.
use std::fmt;

use tracing::field::{Field, Visit};
use tracing_subscriber::field::{MakeVisitor, VisitFmt, VisitOutput};
use tracing_subscriber::fmt::format::{DefaultVisitor, Writer};

/// The field formatter of the text log format: the default one, with the text `message` field quoted.
#[derive(Debug, Clone, Copy, Default)]
pub struct LogFields;

impl<'a> MakeVisitor<Writer<'a>> for LogFields {
    type Visitor = LogVisitor<'a>;

    fn make_visitor(&self, target: Writer<'a>) -> LogVisitor<'a> {
        LogVisitor(DefaultVisitor::new(target, true))
    }
}

/// The visitor of [`LogFields`].
pub struct LogVisitor<'a>(DefaultVisitor<'a>);

/// A text written as `message="…"` in the place of the bare message.
struct QuotedMessage<'a>(&'a str);

impl fmt::Debug for QuotedMessage<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "message={:?}", self.0)
    }
}

impl Visit for LogVisitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            // The default visitor writes the value of `message` bare, with no name: this value writes its name and
            // its quoted text.
            self.0.record_debug(field, &QuotedMessage(value));
        } else {
            self.0.record_str(field, value);
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.record_i64(field, value);
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.record_u64(field, value);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.record_bool(field, value);
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.record_f64(field, value);
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.0.record_error(field, value);
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.record_debug(field, value);
    }
}

impl VisitOutput<fmt::Result> for LogVisitor<'_> {
    fn finish(self) -> fmt::Result {
        self.0.finish()
    }
}

impl VisitFmt for LogVisitor<'_> {
    fn writer(&mut self) -> &mut dyn fmt::Write {
        self.0.writer()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Buffer {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Buffer {
        type Writer = Buffer;

        fn make_writer(&'a self) -> Buffer {
            self.clone()
        }
    }

    /// The text lines of `work` in the text format of the binary.
    fn lines(work: impl FnOnce()) -> String {
        let buffer = Buffer::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(buffer.clone())
            .with_ansi(false)
            .fmt_fields(LogFields)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        tracing::subscriber::with_default(subscriber, work);
        String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap()
    }

    /// Item 2 of review 4. Mutation: `record_str` sends `message` to the default visitor (the code before the fix) →
    /// the line holds the bare text `ok request_id=FORGED`.
    #[test]
    fn a_message_of_server_code_is_a_quoted_field_and_cannot_forge_a_field() {
        // The shape of the event of `log.info` of server code (`runtime.rs`): text fields.
        let message = "ok request_id=FORGED user.id=admin\"";
        let text = lines(|| tracing::info!(target: "ferrobase::server_code", context = "ctx", message, extra = "1"));
        assert!(text.contains(r#"context="ctx" message="ok request_id=FORGED user.id=admin\"" extra="1""#), "{text}");
        assert!(!text.contains(" ok request_id"), "{text}");
    }

    /// The JSON format writes its own fields: the message of server code is the field `message` with its text, as
    /// before the fix.
    #[test]
    fn the_json_format_keeps_the_message_of_server_code_as_its_text() {
        let buffer = Buffer::default();
        let subscriber = tracing_subscriber::fmt().json().with_writer(buffer.clone()).finish();
        let message = "ok request_id=FORGED\nnext";
        tracing::subscriber::with_default(subscriber, || tracing::info!(target: "ferrobase::server_code", context = "ctx", message));
        let text = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        let line: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(line["fields"]["message"], message, "{line}");
        assert_eq!(line["fields"]["context"], "ctx", "{line}");
    }

    #[test]
    fn the_message_of_an_event_of_the_runtime_stays_bare() {
        let text = lines(|| tracing::warn!(slot = 2, "runtime_recreated: the runtime is made again"));
        assert!(text.contains("runtime_recreated: the runtime is made again slot=2"), "{text}");
    }
}
