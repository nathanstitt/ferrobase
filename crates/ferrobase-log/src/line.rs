//! The line of an event: what the delivery keeps of one `tracing` event (rulings 2 and 17).

use std::fmt;

use serde_json::{Map, Value};
use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing_log::NormalizeEvent;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;

/// The longest message or text value of a line (ruling 17).
pub const MAX_TEXT_BYTES: usize = 8 * 1024;
/// The most fields of a line.
pub const MAX_FIELDS: usize = 64;
/// The most spans of a line (the innermost are kept).
pub const MAX_SPANS: usize = 16;

/// The end of a text that lost its tail.
const CUT_MARK: &str = " [cut]";
/// The field that tells a reader that the line lost text or fields.
const CUT_FIELD: &str = "log.cut";
/// The fields that the `log` bridge adds to each record (fact F15). The target of the line is the real target.
const BRIDGE_FIELDS: [&str; 4] = ["log.target", "log.module_path", "log.file", "log.line"];

/// One span of a line: its name and its fields (also the fields that it recorded after its start).
#[derive(Clone, PartialEq)]
pub struct SpanFields {
    /// The name of the span.
    pub name: String,
    /// The target of the span (the Sentry part sends the fields of our own spans only).
    pub target: String,
    /// The fields of the span.
    pub fields: Map<String, Value>,
}

impl fmt::Debug for SpanFields {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpanFields").field("name", &self.name).field("fields", &self.fields.keys().collect::<Vec<_>>()).finish()
    }
}

/// One event as the delivery keeps it (ruling 2 and 17). `Debug` prints the level, the target and the field names only.
#[derive(Clone, PartialEq)]
pub struct Line {
    /// Milliseconds since the Unix epoch, on the clock of the delivery.
    pub at_ms: i64,
    /// The level of the event.
    pub level: tracing::Level,
    /// The real target, also for a record of the `log` bridge (fact F15).
    pub target: String,
    /// The message.
    pub message: String,
    /// The fields other than the message.
    pub fields: Map<String, Value>,
    /// The outermost first.
    pub spans: Vec<SpanFields>,
    /// The field `request_id` of the event, else of its innermost span that has one.
    pub request_id: Option<String>,
    /// The source file of the call site (known at compile time; for a `log` record, the file of the record).
    pub file: Option<String>,
    /// The source line of the call site.
    pub source_line: Option<u32>,
}

/// The bytes that a value that is not a text takes in the queue.
const SCALAR_BYTES: usize = 24;
/// The fixed part of a line in the queue.
const LINE_BASE_BYTES: usize = 128;

fn fields_size(fields: &Map<String, Value>) -> usize {
    fields.iter().map(|(name, value)| name.len() + 16 + if let Value::String(text) = value { text.len() } else { SCALAR_BYTES }).sum()
}

impl Line {
    /// A close count of the bytes that the line holds in the queue (the queue has a budget in bytes, ruling 17).
    #[must_use]
    pub fn size(&self) -> usize {
        let spans: usize = self.spans.iter().map(|span| span.name.len() + 32 + fields_size(&span.fields)).sum();
        LINE_BASE_BYTES
            + self.target.len()
            + self.message.len()
            + self.request_id.as_ref().map_or(0, String::len)
            + fields_size(&self.fields)
            + spans
    }
}

impl fmt::Debug for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Line")
            .field("level", &self.level)
            .field("target", &self.target)
            .field("fields", &self.fields.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// `error`, `warn`, `info`, `debug`, `trace`.
#[must_use]
pub fn level_name(level: tracing::Level) -> &'static str {
    if level == tracing::Level::ERROR {
        "error"
    } else if level == tracing::Level::WARN {
        "warn"
    } else if level == tracing::Level::INFO {
        "info"
    } else if level == tracing::Level::DEBUG {
        "debug"
    } else {
        "trace"
    }
}

/// `off`, `error`, `warn`, `info`, `debug`, `trace` (lower case only); none for each other text.
#[must_use]
pub fn parse_level(text: &str) -> Option<LevelFilter> {
    match text {
        "off" => Some(LevelFilter::OFF),
        "error" => Some(LevelFilter::ERROR),
        "warn" => Some(LevelFilter::WARN),
        "info" => Some(LevelFilter::INFO),
        "debug" => Some(LevelFilter::DEBUG),
        "trace" => Some(LevelFilter::TRACE),
        _ => None,
    }
}

/// `text`, cut to `MAX_TEXT_BYTES` bytes at most with the mark `[cut]`, and whether it was cut.
fn cut_text(text: &str) -> (String, bool) {
    if text.len() <= MAX_TEXT_BYTES {
        return (text.to_owned(), false);
    }
    (with_cut_mark(text), true)
}

/// The first bytes of `text` (at most `MAX_TEXT_BYTES - CUT_MARK.len()`, at a character boundary) and the mark.
fn with_cut_mark(text: &str) -> String {
    let mut end = text.len().min(MAX_TEXT_BYTES - CUT_MARK.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{CUT_MARK}", &text[..end])
}

/// A writer that keeps at most `MAX_TEXT_BYTES + 1` bytes and then refuses more, so that a huge value is never built in
/// full: the formatting of the value stops at the first refusal.
#[derive(Default)]
struct Limited {
    text: String,
    refused: bool,
}

impl fmt::Write for Limited {
    fn write_str(&mut self, piece: &str) -> fmt::Result {
        let room = MAX_TEXT_BYTES + 1 - self.text.len();
        if piece.len() <= room {
            self.text.push_str(piece);
            return Ok(());
        }
        let mut end = room;
        while !piece.is_char_boundary(end) {
            end -= 1;
        }
        self.text.push_str(&piece[..end]);
        self.refused = true;
        Err(fmt::Error)
    }
}

impl Limited {
    /// The text, cut as `cut_text` cuts it, and whether it was cut.
    fn finish(self) -> (String, bool) {
        if self.refused {
            // The text holds at least `MAX_TEXT_BYTES - 2` bytes, more than the cut keeps.
            return (with_cut_mark(&self.text), true);
        }
        cut_text(&self.text)
    }
}

/// The text of an error and of its sources, joined with `: ` (the form of `log_format.rs`, fact F16), bounded.
fn error_text(error: &(dyn std::error::Error + 'static)) -> (String, bool) {
    use fmt::Write;
    let mut out = Limited::default();
    // An error of the writer is its refusal, which `finish` reports.
    let _ = write!(out, "{error}");
    let mut source = error.source();
    while let Some(next) = source {
        if out.refused {
            break;
        }
        let _ = write!(out, ": {next}");
        source = next.source();
    }
    out.finish()
}

/// The `Debug` text of `value`, bounded.
fn debug_text(value: &dyn fmt::Debug) -> (String, bool) {
    use fmt::Write;
    let mut out = Limited::default();
    let _ = write!(out, "{value:?}");
    out.finish()
}

/// Collects the fields of an event or a span into JSON values.
struct Collect {
    /// The message, for an event (a span has none: its `message` field stays a field).
    message: Option<String>,
    takes_message: bool,
    /// True for the fields of a record of the `log` bridge, which adds the fields of `BRIDGE_FIELDS`.
    bridged: bool,
    fields: Map<String, Value>,
    cut: bool,
}

impl Collect {
    fn new(fields: Map<String, Value>, takes_message: bool, bridged: bool) -> Collect {
        Collect { message: None, takes_message, bridged, fields, cut: false }
    }

    fn text(&mut self, field: &Field, text: &str) {
        let (text, cut) = cut_text(text);
        self.store_text(field, text, cut);
    }

    /// Keeps a text that is cut already as the message or as a field.
    fn store_text(&mut self, field: &Field, text: String, cut: bool) {
        self.cut |= cut;
        if self.takes_message && field.name() == "message" {
            self.message = Some(text);
        } else {
            self.put(field.name(), Value::String(text));
        }
    }

    fn put(&mut self, name: &str, value: Value) {
        if self.bridged && BRIDGE_FIELDS.contains(&name) {
            return;
        }
        let counted = self.fields.len() - usize::from(self.fields.contains_key(CUT_FIELD));
        if !self.fields.contains_key(name) && counted >= MAX_FIELDS {
            self.cut = true;
            return;
        }
        self.fields.insert(name.to_owned(), value);
    }

    /// The fields, with `log.cut` when something was cut.
    fn finish(mut self) -> (Option<String>, Map<String, Value>) {
        if self.cut {
            self.fields.insert(CUT_FIELD.to_owned(), Value::Bool(true));
        }
        (self.message, self.fields)
    }
}

impl Visit for Collect {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.text(field, value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field.name(), Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field.name(), Value::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field.name(), Value::Bool(value));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        match serde_json::Number::from_f64(value) {
            Some(number) => self.put(field.name(), Value::Number(number)),
            None => self.text(field, &value.to_string()),
        }
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        let (text, cut) = error_text(value);
        self.store_text(field, text, cut);
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let (text, cut) = debug_text(value);
        self.store_text(field, text, cut);
    }
}

/// The span extension that keeps the fields of a span for its lines; the layer of Task 2 and `lines_of` use it.
pub(crate) struct SpanStore;

impl SpanStore {
    /// Keeps the attributes of a new span.
    pub(crate) fn on_new_span<S: tracing::Subscriber + for<'a> LookupSpan<'a>>(
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        ctx: &Context<'_, S>,
    ) {
        let Some(span) = ctx.span(id) else { return };
        let mut collect = Collect::new(Map::new(), false, false);
        attrs.record(&mut collect);
        let (_, fields) = collect.finish();
        span.extensions_mut().insert(SpanFields { name: span.name().to_owned(), target: span.metadata().target().to_owned(), fields });
    }

    /// Adds or replaces the fields that a span records after its start.
    pub(crate) fn on_record<S: tracing::Subscriber + for<'a> LookupSpan<'a>>(
        id: &tracing::span::Id,
        values: &tracing::span::Record<'_>,
        ctx: &Context<'_, S>,
    ) {
        let Some(span) = ctx.span(id) else { return };
        let mut extensions = span.extensions_mut();
        let Some(stored) = extensions.get_mut::<SpanFields>() else { return };
        let mut collect = Collect::new(std::mem::take(&mut stored.fields), false, false);
        values.record(&mut collect);
        let (_, fields) = collect.finish();
        stored.fields = fields;
    }
}

/// The line of `event` at `at_ms`.
pub(crate) fn line_of<S: tracing::Subscriber + for<'a> LookupSpan<'a>>(
    event: &tracing::Event<'_>,
    ctx: &Context<'_, S>,
    at_ms: i64,
) -> Line {
    let normalized = event.normalized_metadata();
    let meta = normalized.as_ref().unwrap_or_else(|| event.metadata());
    let mut collect = Collect::new(Map::new(), true, normalized.is_some());
    event.record(&mut collect);
    // The target and the file of a record of the `log` bridge come from the caller of `log` and have no bound.
    let (target, target_cut) = cut_text(meta.target());
    let (file, file_cut) = meta.file().map_or((None, false), |file| {
        let (file, cut) = cut_text(file);
        (Some(file), cut)
    });
    collect.cut |= target_cut || file_cut;
    let (message, fields) = collect.finish();

    // The innermost spans first: only `MAX_SPANS` of them are cloned, and the search for the request id goes over the
    // whole scope.
    let mut request_id = match fields.get("request_id") {
        Some(Value::String(id)) => Some(id.clone()),
        _ => None,
    };
    let from_event = request_id.is_some();
    let mut spans = Vec::new();
    if let Some(scope) = ctx.event_scope(event) {
        for (depth, span) in scope.enumerate() {
            let extensions = span.extensions();
            let stored = extensions.get::<SpanFields>();
            if !from_event
                && request_id.is_none()
                && let Some(Value::String(id)) = stored.and_then(|stored| stored.fields.get("request_id"))
            {
                request_id = Some(id.clone());
            }
            if depth < MAX_SPANS {
                spans.push(stored.cloned().unwrap_or_else(|| SpanFields {
                    name: span.name().to_owned(),
                    target: span.metadata().target().to_owned(),
                    fields: Map::new(),
                }));
            }
        }
    }
    spans.reverse();
    Line {
        at_ms,
        level: *meta.level(),
        target,
        message: message.unwrap_or_default(),
        fields,
        spans,
        request_id,
        file,
        source_line: meta.line(),
    }
}
