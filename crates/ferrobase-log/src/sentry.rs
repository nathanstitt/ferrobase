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

/// The text field names whose values go to Sentry, for the events of our own targets only (the controller's ruling
/// that replaced ruling 8). A name is on the list only when each live site writes a code, a name or an id there: not
/// `stack`, `reason` and `header`, which hold text that the app or a failure made.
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
    "route",
    "method",
    "limit",
    "build_id",
    "request_id",
    "user.id",
    "transport",
    "signal",
    "platform",
    "channel",
    // The full name of a JS listener, the id of its connection (not secret) and `connect` or `frame` (plan 3c-2,
    // ruling 18). The peer address is not on the list: it is in `debug` lines only.
    "listener",
    "connection",
    "call",
];

/// The value of a text field that is not on the list.
pub const REMOVED: &str = "[in the log database]";

/// The total time that a close of the client takes, whatever the transport does (the stop and a change of the DSN).
const CLOSE_DEADLINE: Duration = Duration::from_secs(5);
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

/// How long the transport waits to connect to the Sentry host.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long one request of the transport lasts in all. It bounds `close` and the flush of the panic hook, which wait
/// for the request in flight.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Our own factory: `sentry`'s reqwest transport around a client that we build. The client takes no proxy from the
/// environment (it would send the key and the envelope to the host that `HTTP_PROXY` names), follows no redirect (the
/// key header would go to the new host), has timeouts, and checks certificates against the roots of the system
/// (`rustls`). `sentry`'s own default client has none of these (fact F8 was wrong on the proxy).
struct OwnTransport {
    client: reqwest::Client,
}

impl TransportFactory for OwnTransport {
    fn create_transport_with_options(&self, options: sentry::TransportOptions) -> Arc<dyn sentry::Transport> {
        Arc::new(sentry::transports::ReqwestHttpTransportOptions::from(options).with_client(self.client.clone()).build())
    }
}

fn own_transport(connect: Duration, total: Duration) -> Result<Arc<dyn TransportFactory>, SentryError> {
    let builder = reqwest::Client::builder()
        .no_proxy()
        // HTTP/1.1 only: the workspace turns on `http2` for push (1e-7 ruling 2).
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect)
        .timeout(total);
    let client = ferrobase_client_tls::ring_tls(builder, &ferrobase_client_tls::Roots::System, ferrobase_client_tls::Alpn::Http1)
        .map_err(|_| SentryError::Transport)?
        .build()
        .map_err(|_| SentryError::Transport)?;
    Ok(Arc::new(OwnTransport { client }))
}

/// The transport of `serve` (fact B3): see `OwnTransport`. Nothing here reads the environment (fact F4).
///
/// # Errors
///
/// `Transport` when the HTTP client cannot be built (a host with no CA certificates): the caller logs a warning and
/// leaves Sentry off (ruling 11).
pub fn default_transport() -> Result<Arc<dyn TransportFactory>, SentryError> {
    own_transport(CONNECT_TIMEOUT, REQUEST_TIMEOUT)
}

/// `default_transport` with other timeouts, so that a test with a server that never answers ends soon.
///
/// # Errors
///
/// As `default_transport`.
#[cfg(feature = "test-support")]
pub fn transport_with_timeouts(connect: Duration, total: Duration) -> Result<Arc<dyn TransportFactory>, SentryError> {
    own_transport(connect, total)
}

/// How long the panic hook waits for the transport (ruling 13).
const PANIC_FLUSH: Duration = Duration::from_secs(2);
/// The fixed text of a panic report. The text of a panic can hold data (a value, an address): it never goes.
const PANIC_TEXT: &str = "panic";

/// The target of the `error` event that the panic hook writes (plan 9-1, ruling 17). Its fields are `location`
/// (`<file>:<line>`) and `thread`; its message is the text of the panic, which goes to the log database only.
pub const PANIC_TARGET: &str = "ferrobase::panic";

/// The Sentry event of the panic at `location` (`<file>:<line>`, the field of the event of [`PANIC_TARGET`]): the fixed
/// text and the location, never the text of the payload and no stack.
pub(crate) fn panic_event(location: Option<&str>) -> Event<'static> {
    let location = location.and_then(|location| location.rsplit_once(':')).and_then(|(file, line)| {
        let file = short_path(file);
        (is_plain(file) && line.parse::<u32>().is_ok()).then(|| format!("{PANIC_TEXT} {file}:{line}"))
    });
    Event {
        level: Level::Fatal,
        logger: Some(PANIC_TEXT.to_owned()),
        message: Some(location.unwrap_or_else(|| PANIC_TEXT.to_owned())),
        exception: vec![sentry::protocol::Exception {
            ty: PANIC_TEXT.to_owned(),
            value: Some(PANIC_TEXT.to_owned()),
            mechanism: Some(sentry::protocol::Mechanism { ty: PANIC_TEXT.to_owned(), handled: Some(false), ..Default::default() }),
            ..Default::default()
        }]
        .into(),
        ..Event::default()
    }
}

/// Flushes `client` on a thread and waits for its message (`true`), or for a message `false` from `cut`, or for `limit`;
/// gives whether the flush ended. `Client::flush` sends into the bounded queue of the transport with a blocking send: with
/// a stalled server and a full queue it waits for the request in flight, up to the request timeout, before its own 2 s
/// wait starts. The thread ends on its own after the deadline.
pub(crate) fn flush_bounded(client: Arc<Client>, cut: impl FnOnce(std::sync::mpsc::Sender<bool>), limit: Option<Duration>) -> bool {
    let (events, wait) = std::sync::mpsc::channel();
    cut(events.clone());
    let flusher = crate::spawn::thread("sentry-flush").spawn(move || {
        client.flush(Some(PANIC_FLUSH));
        // The waiter may have gone: then nobody needs the message.
        let _ = events.send(true);
    });
    let done = match (flusher, limit) {
        (Err(_), _) => false,
        (Ok(_), Some(limit)) => wait.recv_timeout(limit).unwrap_or(false),
        (Ok(_), None) => wait.recv().unwrap_or(false),
    };
    if !done {
        tracing::warn!(target: "ferrobase::log", "sentry_flush_deadline");
    }
    done
}

/// Installs the panic hook of ruling 13 once for the process. The hook holds no delivery: it writes the panic as an
/// `error` event of the target [`PANIC_TARGET`] to the default dispatch of the thread that panics, in the current span
/// scope of that thread (plan 9-1, ruling 17), then runs the hook that was there. In a shard, the routing layer
/// ([`crate::route`]) gives the event to the delivery of the nearest `org` span of that scope (the helpers of
/// [`crate::spawn`](mod@crate::spawn) keep the span in the work of an app), else to the delivery of the process. In `serve`, the one
/// delivery takes it.
///
/// The delivery that takes the event keeps the event in its log database, and sends the event of `panic_event` on
/// the hub of its bound client and flushes for at most 2 s. It takes the lock of the client with `try_read`: a panic
/// while the lock is held is not sent. A panic inside a subscriber reaches no dispatch (`tracing` does not enter a
/// dispatch again on the same thread).
pub fn install_panic_hook() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let next = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            log_panic(info);
            next(info);
        }));
    });
}

/// The `error` event of a panic, on the default dispatch of this thread: the text of the payload as the message, the
/// location and the name of the thread as fields.
fn log_panic(info: &std::panic::PanicHookInfo<'_>) {
    let location = info.location().map(|location| format!("{}:{}", location.file(), location.line()));
    let current = std::thread::current();
    let thread = current.name().unwrap_or("unnamed");
    let message = info.payload_as_str().unwrap_or(PANIC_TEXT);
    tracing::error!(target: PANIC_TARGET, location = location.as_deref(), thread, "{message}");
}

/// Sends the panic event of `line` (an event of [`PANIC_TARGET`]) on `hub` and flushes `client` for at most 2 s. This
/// runs inside the dispatch of the event, so the `sentry_flush_deadline` line of a flush that passes its deadline reaches
/// no subscriber (`tracing` does not enter a dispatch again), and the `sentry-flush` thread starts with no dispatch.
pub(crate) fn deliver_panic(hub: &Hub, client: Arc<Client>, line: &Line) {
    let location = line.fields.get("location").and_then(Value::as_str);
    hub.capture_event(panic_event(location));
    flush_bounded(client, |_| {}, Some(PANIC_FLUSH));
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
    /// The HTTP client of the transport cannot be built.
    #[error("transport")]
    Transport,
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

    /// Sends what waits and ends the client, and returns after `CLOSE_DEADLINE` at the latest. Blocking.
    ///
    /// The close runs on a thread of its own: the end of a transport joins its thread, and a request in flight against
    /// a stalled server holds that join up to the request timeout, for each envelope that waits. When the deadline
    /// passes, this returns, the thread ends on its own, and one warn line says that the envelopes that were left are
    /// dropped.
    pub fn close(&self) {
        self.close_within(|_| {}, Some(CLOSE_DEADLINE));
    }

    /// `close` with a deadline that `cut` fires by sending `false` on the channel (a test, no time).
    #[cfg(feature = "test-support")]
    pub fn close_until(&self, cut: impl FnOnce(std::sync::mpsc::Sender<bool>)) {
        self.close_within(cut, None);
    }

    /// Closes on a thread and waits for its message (`true`), or for a message `false` from `cut`, or for `limit`.
    fn close_within(&self, cut: impl FnOnce(std::sync::mpsc::Sender<bool>), limit: Option<Duration>) {
        let (events, wait) = std::sync::mpsc::channel();
        cut(events.clone());
        let client = Arc::clone(&self.client);
        let closer = crate::spawn::thread("sentry-close").spawn(move || {
            client.close(Some(CLOSE_WAIT));
            // The waiter may have gone: then nobody needs the message.
            let _ = events.send(true);
        });
        let done = match (closer, limit) {
            (Err(_), _) => false,
            (Ok(_), Some(limit)) => wait.recv_timeout(limit).unwrap_or(false),
            (Ok(_), None) => wait.recv().unwrap_or(false),
        };
        if !done {
            tracing::warn!(target: "ferrobase::log", "sentry_close_deadline");
        }
    }

    /// The hub of the client. The layer takes a clone under its lock and captures after it let the lock go.
    pub(crate) fn hub(&self) -> Arc<Hub> {
        Arc::clone(&self.hub)
    }

    /// The client, for the flush of the panic hook.
    pub(crate) fn client(&self) -> Arc<Client> {
        Arc::clone(&self.client)
    }

    /// The options of the client (a test reads them). Its `Debug` prints no DSN.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn options_for_tests(&self) -> OptionsView<'_> {
        OptionsView(self.client.options())
    }
}

/// The options of a client for a test: `Deref` to the options, and a `Debug` that leaves out the DSN.
#[cfg(feature = "test-support")]
pub struct OptionsView<'a>(&'a ClientOptions);

#[cfg(feature = "test-support")]
impl std::ops::Deref for OptionsView<'_> {
    type Target = ClientOptions;

    fn deref(&self) -> &ClientOptions {
        self.0
    }
}

#[cfg(feature = "test-support")]
impl fmt::Debug for OptionsView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OptionsView").field("environment", &self.0.environment).finish_non_exhaustive()
    }
}

/// Hands `line` to `hub`: a line at `warn` or `error` is an event, a line at `info` a breadcrumb; each other level
/// goes nowhere.
pub(crate) fn deliver(hub: &Hub, line: &Line) {
    if line.level <= tracing::Level::WARN {
        hub.capture_event(event_of(line));
    } else if line.level == tracing::Level::INFO {
        hub.add_breadcrumb(breadcrumb_of(line));
    }
}

/// The methods that `method` may carry.
const HTTP_METHODS: &[&str] = &["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];

/// `^[a-z][a-z0-9_.-]{0,63}$`: the shape of a name that server code gives as `context`.
fn is_context_name(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && text.len() <= 64
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'))
}

/// A target or a path that looks like a static name: ASCII letters, digits and `_:-./`, at most 128 bytes. A `log`
/// record can carry any text at run time there.
fn is_plain(text: &str) -> bool {
    !text.is_empty() && text.len() <= 128 && text.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-' | '.' | '/'))
}

/// The target of a line as Sentry gets it: `log` when the target is not a plain name.
fn target_of(line: &Line) -> &str {
    if is_plain(&line.target) { &line.target } else { "log" }
}

/// True for the targets of this workspace: only their fields are sent.
fn is_ours(target: &str) -> bool {
    target.starts_with("ferrobase")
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
        // The `context` of server code is free app text: only a name goes. A client can send any method token.
        Value::String(text) if name == "context" => Value::String(if is_context_name(text) { text.clone() } else { REMOVED.to_owned() }),
        Value::String(text) if name == "method" => {
            Value::String(if HTTP_METHODS.contains(&text.as_str()) { text.clone() } else { "OTHER".to_owned() })
        }
        Value::String(text) if SENTRY_TEXT_FIELDS.contains(&name) => Value::String(cut(text)),
        Value::Object(fields) if nested => Value::Object(scrub_pairs(fields, false).collect()),
        Value::String(_) | Value::Array(_) | Value::Object(_) => Value::String(REMOVED.to_owned()),
    }
}

fn scrub_pairs<'a>(pairs: impl IntoIterator<Item = (&'a String, &'a Value)>, nested: bool) -> impl Iterator<Item = (String, Value)> {
    pairs.into_iter().map(move |(name, value)| (name.clone(), scrub_value(name, value, nested)))
}

/// The fields of a line for Sentry: none for an event of a dependency. The message of server code is the app's text and
/// is no field of the line, so it shows here as a removed text, like `extra`.
fn fields_of(line: &Line) -> Map<String, Value> {
    if !is_ours(&line.target) {
        return Map::new();
    }
    let mut fields: Map<String, Value> = scrub_pairs(&line.fields, false).collect();
    if line.target == SERVER_CODE_TARGET {
        fields.entry("message".to_owned()).or_insert_with(|| Value::String(REMOVED.to_owned()));
    }
    fields
}

/// The message of the event or the breadcrumb of a line: the call site `<target> <file>:<line>`, which is known at
/// compile time. Never the text of the line: a format argument can hold a value (a thrown text, an address, a path).
fn message_of(line: &Line) -> String {
    let file = line.file.as_deref().map(short_path).filter(|file| is_plain(file));
    match (file, line.source_line) {
        (Some(file), Some(number)) => format!("{} {file}:{number}", target_of(line)),
        _ => target_of(line).to_owned(),
    }
}

/// A relative path (a workspace file) stays. An absolute path (a dependency's source can have one, with the home
/// directory of the build user) keeps its last two parts: `src/<file>`.
fn short_path(path: &str) -> &str {
    let absolute = path.starts_with('/') || path.starts_with('\\') || path.as_bytes().get(1) == Some(&b':');
    if !absolute {
        return path;
    }
    let mut starts: Vec<usize> = path.match_indices(['/', '\\']).map(|(index, _)| index + 1).collect();
    starts.reverse();
    starts.get(1).or(starts.first()).map_or(path, |start| &path[*start..])
}

/// True when `message` is what `message_of` makes for the source `source`: the source alone, or the source, a plain
/// path and a line number (`<source> <path>:<digits>`).
fn is_call_site(message: &str, source: &str) -> bool {
    if !is_plain(source) {
        return false;
    }
    let Some(rest) = message.strip_prefix(source) else { return false };
    if rest.is_empty() {
        return true;
    }
    let Some((path, number)) = rest.strip_prefix(' ').and_then(|site| site.rsplit_once(':')) else { return false };
    is_plain(path)
        && !path.contains(':')
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && number.parse::<u32>().is_ok()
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
    line.spans
        .iter()
        .map(|span| {
            let fields = if is_ours(&span.target) { scrub_pairs(&span.fields, false).collect() } else { serde_json::Map::new() };
            (span.name.clone(), Value::Object(fields))
        })
        .collect()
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
        logger: Some(target_of(line).to_owned()),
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
        category: Some(target_of(line).to_owned()),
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

/// `before_send`: the rules again. The message stays only when it is the call site of the logger; `logentry`,
/// `culprit` and `transaction` go; the fields of a dependency go. A panic keeps its exception (ruling 13).
#[must_use]
pub fn scrub_event(mut event: Event<'static>) -> Option<Event<'static>> {
    event.request = None;
    event.user = None;
    event.extra.clear();
    event.modules.clear();
    event.logentry = None;
    event.culprit = None;
    event.transaction = None;
    let logger = event.logger.clone();
    if !event.message.as_deref().is_some_and(|message| logger.as_deref().is_some_and(|source| is_call_site(message, source))) {
        event.message = None;
    }
    let foreign = logger.as_deref().is_some_and(|source| !is_ours(source));
    event.contexts = std::mem::take(&mut event.contexts)
        .into_iter()
        .filter_map(|(name, context)| scrub_context(&name, context).map(|context| (name, context)))
        .collect();
    if foreign && let Some(Context::Other(fields)) = event.contexts.get_mut(FIELDS_CONTEXT) {
        fields.clear();
    }
    event.tags.retain(|name, _| name == "request_id");
    for value in event.tags.values_mut() {
        *value = cut(value);
    }
    event.breadcrumbs.values = std::mem::take(&mut event.breadcrumbs.values).into_iter().filter_map(scrub_breadcrumb).collect();
    Some(event)
}

/// `before_breadcrumb`: the message stays only as the call site of the category; the fields of a dependency go.
#[must_use]
pub fn scrub_breadcrumb(mut crumb: Breadcrumb) -> Option<Breadcrumb> {
    let category = crumb.category.clone();
    if !crumb.message.as_deref().is_some_and(|message| category.as_deref().is_some_and(|source| is_call_site(message, source))) {
        crumb.message = None;
    }
    if category.as_deref().is_some_and(|source| !is_ours(source)) {
        crumb.data.clear();
    }
    crumb.data = scrub_pairs(&crumb.data, false).collect();
    Some(crumb)
}
