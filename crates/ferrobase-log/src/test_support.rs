//! Test support of the crate (feature `test-support`).

use std::sync::{Arc, Condvar, Mutex, PoisonError};

use ferrobase_data::Clock;
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

use crate::line::{Line, SpanStore, line_of};

/// The layer that makes a line of each event.
struct Collect {
    clock: Arc<dyn Clock>,
    lines: Arc<Mutex<Vec<Line>>>,
}

impl<S: tracing::Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Collect {
    fn on_new_span(&self, attrs: &tracing::span::Attributes<'_>, id: &tracing::span::Id, ctx: Context<'_, S>) {
        SpanStore::on_new_span(attrs, id, &ctx);
    }

    fn on_record(&self, id: &tracing::span::Id, values: &tracing::span::Record<'_>, ctx: Context<'_, S>) {
        SpanStore::on_record(id, values, &ctx);
    }

    fn on_event(&self, event: &tracing::Event<'_>, ctx: Context<'_, S>) {
        let line = line_of(event, &ctx, self.clock.now_ms());
        self.lines.lock().unwrap_or_else(PoisonError::into_inner).push(line);
    }
}

/// A Sentry transport that keeps each envelope. `Arc<RecordingTransport>` is a `TransportFactory` (fact F7).
pub struct RecordingTransport {
    envelopes: Mutex<Vec<sentry::Envelope>>,
    arrived: Condvar,
}

impl RecordingTransport {
    /// An empty transport.
    #[must_use]
    pub fn new() -> Arc<RecordingTransport> {
        Arc::new(RecordingTransport { envelopes: Mutex::new(Vec::new()), arrived: Condvar::new() })
    }

    /// The envelopes that came so far.
    #[must_use]
    pub fn envelopes(&self) -> Vec<sentry::Envelope> {
        self.envelopes.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The bytes of each envelope as `to_writer` writes them, for a search of a marker.
    #[must_use]
    pub fn bytes(&self) -> Vec<Vec<u8>> {
        self.envelopes()
            .iter()
            .map(|envelope| {
                let mut bytes = Vec::new();
                // A write to a `Vec` cannot fail; an envelope that cannot be written is searched as empty.
                let _ = envelope.to_writer(&mut bytes);
                bytes
            })
            .collect()
    }

    /// Returns when at least `n` envelopes came.
    pub fn reach(&self, n: usize) {
        let mut envelopes = self.envelopes.lock().unwrap_or_else(PoisonError::into_inner);
        while envelopes.len() < n {
            envelopes = self.arrived.wait(envelopes).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl sentry::Transport for RecordingTransport {
    fn send_envelope(&self, envelope: sentry::Envelope) {
        self.envelopes.lock().unwrap_or_else(PoisonError::into_inner).push(envelope);
        self.arrived.notify_all();
    }
}

/// The most bytes of one envelope that the test server takes.
const ENVELOPE_LIMIT: usize = 1024 * 1024;

/// What the test Sentry server saw.
struct Seen {
    bodies: Vec<Vec<u8>>,
    /// False once a request came with no `X-Sentry-Auth` header.
    all_auth: bool,
}

/// The state that the routes and the test thread share.
struct ServerState {
    seen: Mutex<Seen>,
    arrived: Condvar,
}

impl ServerState {
    fn lock(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

async fn take_envelope(
    axum::extract::State(state): axum::extract::State<Arc<ServerState>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> &'static str {
    let mut seen = state.lock();
    seen.all_auth &= headers.contains_key("x-sentry-auth");
    seen.bodies.push(body.to_vec());
    drop(seen);
    state.arrived.notify_all();
    "{}"
}

/// An HTTP server on `127.0.0.1:0` that takes `POST /api/<project>/envelope/` and keeps each body (spec section 8: "a
/// test Sentry transport records each envelope"). It answers 200 `{}`. It owns a runtime with one worker thread, so it
/// works from a plain test and from a child-process test; its drop ends the runtime.
pub struct SentryServer {
    state: Arc<ServerState>,
    port: u16,
    runtime: Option<tokio::runtime::Runtime>,
}

impl SentryServer {
    /// Starts the server.
    ///
    /// # Panics
    ///
    /// When the runtime or the loopback listener cannot start (a test cannot go on).
    #[must_use]
    pub fn start() -> SentryServer {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("a runtime");
        let state = Arc::new(ServerState { seen: Mutex::new(Seen { bodies: Vec::new(), all_auth: true }), arrived: Condvar::new() });
        let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).expect("a loopback listener");
        let port = listener.local_addr().expect("a local address").port();
        let app = axum::Router::new()
            .route("/api/{project}/envelope/", axum::routing::post(take_envelope))
            .layer(axum::extract::DefaultBodyLimit::max(ENVELOPE_LIMIT))
            .with_state(Arc::clone(&state));
        runtime.spawn(async move {
            // A failed serve ends the task; the test then sees no body.
            let _ = axum::serve(listener, app).await;
        });
        SentryServer { state, port, runtime: Some(runtime) }
    }

    /// `http://<key>@127.0.0.1:<port>/<project>`; `key` is the marker of the test.
    #[must_use]
    pub fn dsn(&self, key: &str) -> String {
        format!("http://{key}@127.0.0.1:{}/1", self.port)
    }

    /// The port of the server.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The body of each request, in order.
    #[must_use]
    pub fn bodies(&self) -> Vec<Vec<u8>> {
        self.state.lock().bodies.clone()
    }

    /// The envelope of each body.
    ///
    /// # Panics
    ///
    /// When a body is no envelope.
    #[must_use]
    pub fn envelopes(&self) -> Vec<sentry::Envelope> {
        self.bodies().iter().map(|body| sentry::Envelope::from_slice(body).expect("an envelope")).collect()
    }

    /// Returns when at least `n` bodies came.
    pub fn reach(&self, n: usize) {
        let mut seen = self.state.lock();
        while seen.bodies.len() < n {
            seen = self.state.arrived.wait(seen).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// True when each request had a header `X-Sentry-Auth`.
    #[must_use]
    pub fn each_had_auth(&self) -> bool {
        self.state.lock().all_auth
    }
}

impl Drop for SentryServer {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Runs `work` on this thread with a subscriber whose one layer makes a line of each event (at each level) with the
/// clock `clock`, and gives the lines. It calls `ferrobase_testlog::keep_call_sites_open()` first (fact F20).
pub fn lines_of(clock: Arc<dyn Clock>, work: impl FnOnce()) -> Vec<Line> {
    ferrobase_testlog::keep_call_sites_open();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Collect { clock, lines: Arc::clone(&lines) });
    tracing::subscriber::with_default(subscriber, work);
    std::mem::take(&mut *lines.lock().unwrap_or_else(PoisonError::into_inner))
}
