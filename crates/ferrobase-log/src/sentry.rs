//! The Sentry part of the delivery: our own conversion of a line to a Sentry event, the allow list of text fields and
//! the client (rulings 6, 7, 8 and 11 of the plan).
//!
//! Nothing here reads the environment: `sentry::init` and `apply_defaults` are never called (fact F4), so the DSN, the
//! proxies and the certificate check come from the arguments only.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sentry::protocol::{Breadcrumb, Context, Event, Level, Map, Value};
use sentry::types::{Dsn, Scheme};
use sentry::{Client, ClientOptions, Hub, Scope, TransportFactory};
use zeroize::Zeroizing;

use crate::line::Line;

/// The text field names whose values go to Sentry (ruling 8).
pub const SENTRY_TEXT_FIELDS: &[&str] = &[
    "event",
    "code",
    "kind",
    "collection",
    "operation",
    "job",
    "job.id",
    "package",
    "context",
    "outcome",
    "reason",
    "route",
    "method",
    "limit",
    "build_id",
    "request_id",
    "user.id",
    "stack",
    "transport",
    "signal",
    "platform",
    "channel",
    "header",
];

/// The value of a text field that is not on the list.
pub const REMOVED: &str = "[in the log database]";

/// The longest text of an allowed field.
const MAX_TEXT_BYTES: usize = 256;
/// How long a close waits for the transport.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// The target of the events of server code (fact F17).
const SERVER_CODE_TARGET: &str = "ferrobase::server_code";
/// The context of the fields of a line, and of its spans.
const FIELDS_CONTEXT: &str = "fields";
const SPANS_CONTEXT: &str = "spans";
/// The most breadcrumbs that the hub keeps.
const MAX_BREADCRUMBS: usize = 50;

/// `ferrobase@<CARGO_PKG_VERSION>`.
#[must_use]
pub fn release() -> String {
    format!("ferrobase@{}", env!("CARGO_PKG_VERSION"))
}

/// What a client needs. `Debug` prints the environment and the rate, never the DSN.
#[derive(Clone)]
pub struct SentryConfig {
    /// The DSN holds the key of the project: it is erased on drop and never formatted.
    pub dsn: Zeroizing<String>,
    /// The environment of each event.
    pub environment: String,
    /// The share of events that go, in `0.0..=1.0`.
    pub sample_rate: f32,
    /// Makes the transport (the test's recording one, or the HTTP one).
    pub transport: Arc<dyn TransportFactory>,
}

impl fmt::Debug for SentryConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SentryConfig")
            .field("environment", &self.environment)
            .field("sample_rate", &self.sample_rate)
            .finish_non_exhaustive()
    }
}

/// Why a DSN or a rate is refused (ruling 11). The text is fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SentryError {
    /// The text is no DSN.
    #[error("not_a_dsn")]
    NotADsn,
    /// A DSN with plain `http` for a host that is not loopback.
    #[error("plain_http")]
    PlainHttp,
    /// A rate that is not in `0.0..=1.0`.
    #[error("sample_rate")]
    SampleRate,
}

/// True for `localhost`, an IPv4 address in `127.0.0.0/8` and `::1`. No DNS lookup: a name that merely starts with a
/// loopback address is not loopback.
fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let bare = host.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).unwrap_or(host);
    bare.parse::<std::net::IpAddr>().is_ok_and(|address| address.is_loopback())
}

/// One client with its own hub (ruling 7). `Debug` prints nothing of the DSN.
pub struct SentryClient {
    hub: Arc<Hub>,
    client: Arc<Client>,
}

impl fmt::Debug for SentryClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SentryClient").finish_non_exhaustive()
    }
}

impl SentryClient {
    /// A client for `config`, with options built by hand (ruling 6).
    ///
    /// # Errors
    ///
    /// The DSN does not parse (`NotADsn`), uses plain `http` for a host that is not loopback (`PlainHttp`), or the rate
    /// is not in `0.0..=1.0` (`SampleRate`). No error holds the DSN.
    pub fn new(config: SentryConfig) -> Result<SentryClient, SentryError> {
        let dsn = config.dsn.parse::<Dsn>().map_err(|_| SentryError::NotADsn)?;
        if dsn.scheme() == Scheme::Http && !is_loopback_host(dsn.host()) {
            return Err(SentryError::PlainHttp);
        }
        // `ClientOptions::sample_rate` panics outside this range (fact F6); NaN is outside it too.
        if !(0.0..=1.0).contains(&config.sample_rate) {
            return Err(SentryError::SampleRate);
        }
        let mut options = ClientOptions::default().sample_rate(config.sample_rate);
        options.dsn = Some(dsn);
        options.release = Some(release().into());
        options.environment = Some(config.environment.into());
        options.max_breadcrumbs = MAX_BREADCRUMBS;
        options.send_default_pii = false;
        options.attach_stacktrace = false;
        options.default_integrations = false;
        options.integrations = vec![
            Arc::new(sentry::integrations::contexts::ContextIntegration::new().add_os(true).add_rust(true).add_device(false)),
            Arc::new(sentry::integrations::backtrace::ProcessStacktraceIntegration::new()),
        ];
        options.before_send = Some(Arc::new(scrub_event));
        options.before_breadcrumb = Some(Arc::new(scrub_breadcrumb));
        options.transport = Some(config.transport);
        let client = Arc::new(Client::with_options(options));
        let hub = Arc::new(Hub::new(Some(Arc::clone(&client)), Arc::new(Scope::default())));
        Ok(SentryClient { hub, client })
    }

    /// Sends what waits, for at most 2 s, and ends the client. Blocking.
    pub fn close(&self) {
        self.client.close(Some(CLOSE_WAIT));
    }

    /// An event at `warn` or `error` is captured, an event at `info` is a breadcrumb; each other level goes nowhere.
    pub(crate) fn deliver(&self, line: &Line) {
        if line.level <= tracing::Level::WARN {
            self.hub.capture_event(event_of(line));
        } else if line.level == tracing::Level::INFO {
            self.hub.add_breadcrumb(breadcrumb_of(line));
        }
    }

    /// The options of the client (a test reads them).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn options_for_tests(&self) -> &ClientOptions {
        self.client.options()
    }
}

/// `text`, cut to `MAX_TEXT_BYTES` bytes at most, at a character boundary. No mark: a second cut changes nothing.
fn cut(text: &str) -> String {
    let mut end = text.len().min(MAX_TEXT_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// A value of the field `name` for Sentry: a number, a bool and a null stay; a text stays (cut) only when its name is
/// on the list; each other value is removed. With `nested`, an object is a set of fields itself (the context of the
/// spans: one object for each span name).
fn scrub_value(name: &str, value: &Value, nested: bool) -> Value {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
        Value::String(text) if SENTRY_TEXT_FIELDS.contains(&name) => Value::String(cut(text)),
        Value::Object(fields) if nested => Value::Object(scrub_pairs(fields, false).collect()),
        Value::String(_) | Value::Array(_) | Value::Object(_) => Value::String(REMOVED.to_owned()),
    }
}

fn scrub_pairs<'a>(pairs: impl IntoIterator<Item = (&'a String, &'a Value)>, nested: bool) -> impl Iterator<Item = (String, Value)> {
    pairs.into_iter().map(move |(name, value)| (name.clone(), scrub_value(name, value, nested)))
}

/// The fields of a line for Sentry. The message of server code is the app's text and is no field of the line, so it
/// shows here as a removed text, like `extra`.
fn fields_of(line: &Line) -> Map<String, Value> {
    let mut fields: Map<String, Value> = scrub_pairs(&line.fields, false).collect();
    if line.target == SERVER_CODE_TARGET {
        fields.entry("message".to_owned()).or_insert_with(|| Value::String(REMOVED.to_owned()));
    }
    fields
}

/// The message of the event or the breadcrumb of a line (ruling 8): never the app's text of server code.
fn message_of(line: &Line) -> String {
    if line.target != SERVER_CODE_TARGET {
        return line.message.clone();
    }
    match line.fields.get("context") {
        Some(Value::String(context)) => format!("server code: {}", cut(context)),
        _ => "server code".to_owned(),
    }
}

fn level_of(level: tracing::Level) -> Level {
    if level == tracing::Level::ERROR {
        Level::Error
    } else if level == tracing::Level::WARN {
        Level::Warning
    } else if level == tracing::Level::INFO {
        Level::Info
    } else {
        Level::Debug
    }
}

fn time_of(at_ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(at_ms).unwrap_or(0))
}

/// The innermost span of each name, with its fields by the list.
fn spans_of(line: &Line) -> Map<String, Value> {
    line.spans.iter().map(|span| (span.name.clone(), Value::Object(scrub_pairs(&span.fields, false).collect()))).collect()
}

/// The Sentry event of a line at `warn` or `error` (ruling 8).
#[must_use]
pub fn event_of(line: &Line) -> Event<'static> {
    let tags = line.request_id.iter().map(|id| ("request_id".to_owned(), cut(id))).collect();
    let contexts = Map::from([
        (FIELDS_CONTEXT.to_owned(), Context::Other(fields_of(line))),
        (SPANS_CONTEXT.to_owned(), Context::Other(spans_of(line))),
    ]);
    Event {
        level: level_of(line.level),
        logger: Some(line.target.clone()),
        message: Some(message_of(line)),
        timestamp: time_of(line.at_ms),
        tags,
        contexts,
        ..Event::default()
    }
}

/// The breadcrumb of a line at `info`.
#[must_use]
pub fn breadcrumb_of(line: &Line) -> Breadcrumb {
    Breadcrumb {
        timestamp: time_of(line.at_ms),
        category: Some(line.target.clone()),
        level: level_of(line.level),
        message: Some(message_of(line)),
        data: fields_of(line),
        ..Breadcrumb::default()
    }
}

/// A context of an event that `before_send` keeps, with its texts by the list.
fn scrub_context(name: &str, context: Context) -> Option<Context> {
    match (name, context) {
        (FIELDS_CONTEXT, Context::Other(map)) => Some(Context::Other(scrub_pairs(&map, false).collect())),
        (SPANS_CONTEXT, Context::Other(map)) => Some(Context::Other(scrub_pairs(&map, true).collect())),
        ("os", context @ Context::Os(_)) | ("rust", context @ Context::Runtime(_)) => Some(context),
        _ => None,
    }
}

/// `before_send`: the rules of ruling 8 again. A panic keeps its exception (ruling 13).
#[must_use]
pub fn scrub_event(mut event: Event<'static>) -> Option<Event<'static>> {
    event.request = None;
    event.user = None;
    event.extra.clear();
    event.modules.clear();
    event.contexts = std::mem::take(&mut event.contexts)
        .into_iter()
        .filter_map(|(name, context)| scrub_context(&name, context).map(|context| (name, context)))
        .collect();
    event.tags.retain(|name, _| name == "request_id");
    for value in event.tags.values_mut() {
        *value = cut(value);
    }
    event.breadcrumbs.values = std::mem::take(&mut event.breadcrumbs.values).into_iter().filter_map(scrub_breadcrumb).collect();
    Some(event)
}

/// `before_breadcrumb`.
#[must_use]
pub fn scrub_breadcrumb(mut crumb: Breadcrumb) -> Option<Breadcrumb> {
    crumb.data = scrub_pairs(&crumb.data, false).collect();
    Some(crumb)
}
